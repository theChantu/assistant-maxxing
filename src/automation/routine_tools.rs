//! Inspecting, pausing, resuming, and creating the owner's routines from chat. Every change is
//! previewed on the approval card: the schedule, next run, model, action limits, destination,
//! and delivery are shown before anything is saved.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    automation::presentation,
    automation::{
        AgentRoutine, AgentRunActivity, AutomationError, AutomationId, AutomationListFilter,
        AutomationStatus, CreateAutomationRequest, MAX_AUTOMATION_CONTENT_BYTES, RecurrenceRule,
        ResumeResolution, RoutineActionPolicy, RoutineActionScope, recurrence::first_after,
        service::AutomationService,
    },
    model::{catalog::ModelCatalogStore, types::ToolDefinition},
};

use crate::automation::tools::{
    Cadence, MutationKind, WeekdayName, bounded_summary, error_result, mutation_result, recurrence,
    schedule_properties, summary_text, truncate, valid_transition,
};
use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolGroup, ToolPreparation, ToolPrepareFuture,
    ToolRequestContext, ToolRisk,
};

const DEFAULT_LIST_LIMIT: u32 = 10;
const MAX_LIST_LIMIT: u32 = 20;
const RECENT_RUN_LIMIT: u32 = 5;
const GOAL_RESULT_BYTES: usize = 500;

/// Lists the owner's routines with their schedule, limits, skill pin, and latest run.
pub(crate) struct ListRoutinesTool(pub(crate) AutomationService);

/// Shows one routine with its recent runs.
pub(crate) struct GetRoutineTool(pub(crate) AutomationService);

/// Pauses or resumes a routine, bound to the revision shown on the approval card.
pub(crate) struct ChangeRoutineStateTool(pub(crate) AutomationService);

/// Creates a routine that runs on the owner's selected model and reports to this conversation.
pub(crate) struct CreateRoutineTool {
    pub(crate) service: AutomationService,
    pub(crate) models: ModelCatalogStore,
}

impl Tool for ListRoutinesTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Routines
    }

    fn name(&self) -> &'static str {
        "list_routines"
    }
    fn version(&self) -> u32 {
        1
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: "List the owner's routines: scheduled goals the assistant works on unattended. Shows each routine's ID, status, schedule, next run, model, action limits, pinned skill, and latest run.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "status": {"type": "string", "enum": ["active", "all"]},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MAX_LIST_LIMIT}
                },
                "additionalProperties": false
            }),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_list(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let (filter, limit) = parse_list(arguments)?;
            let routines = self
                .0
                .list_agent_routines(context.user_id, filter, limit)
                .await
                .map_err(|_| ToolError::Execution)?;
            Ok(json!({"routines": routines.iter().map(routine_value).collect::<Vec<_>>()}))
        })
    }
}

impl Tool for GetRoutineTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Routines
    }

    fn name(&self) -> &'static str {
        "get_routine"
    }
    fn version(&self) -> u32 {
        1
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: "Get one of the owner's routines with its recent runs. Get the ID from list_routines.".into(),
            parameters: id_schema(),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_id(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let id = parse_id(arguments)?;
            let routine = match self.0.show_agent_routine(context.user_id, id).await {
                Ok(routine) => routine,
                Err(AutomationError::NotFound) => return Ok(error_result("routine_not_found")),
                Err(_) => return Err(ToolError::Execution),
            };
            let runs = self
                .0
                .list_agent_runs(context.user_id, Some(id), RECENT_RUN_LIMIT)
                .await
                .map_err(|_| ToolError::Execution)?;
            let mut value = routine_value(&routine);
            value["attention_reason"] = json!(
                routine
                    .automation
                    .attention_reason
                    .map(|reason| reason.as_str())
            );
            value["recent_runs"] = runs.iter().map(run_value).collect();
            Ok(json!({"routine": value}))
        })
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum StateAction {
    Pause,
    Resume,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateArguments {
    routine_id: String,
    action: StateAction,
    #[serde(default)]
    resolution: Option<String>,
    // Added by preparation: the routine revision the approval is bound to.
    #[serde(default)]
    expected_revision: Option<u64>,
}

struct ParsedState {
    id: AutomationId,
    action: StateAction,
    resolution: Option<ResumeResolution>,
    expected_revision: Option<u64>,
}

fn parse_state(arguments: &Value) -> Result<ParsedState, ToolError> {
    let args: StateArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let resolution = args
        .resolution
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(|_| ToolError::InvalidArguments)?;
    if args.action == StateAction::Pause && resolution.is_some() {
        return Err(ToolError::InvalidArguments);
    }
    Ok(ParsedState {
        id: args
            .routine_id
            .parse()
            .map_err(|_| ToolError::InvalidArguments)?,
        action: args.action,
        resolution,
        expected_revision: args.expected_revision,
    })
}

impl ParsedState {
    const fn mutation(&self) -> MutationKind {
        match self.action {
            StateAction::Pause => MutationKind::Pause,
            StateAction::Resume => MutationKind::Resume,
        }
    }
}

/// What the owner approves when pausing or resuming a routine.
fn state_summary(args: &ParsedState, routine: &AgentRoutine, now: DateTime<Utc>) -> String {
    let automation = &routine.automation;
    let verb = match args.action {
        StateAction::Pause => "Pause",
        StateAction::Resume => "Resume",
    };
    let mut summary = format!(
        "{verb} routine \"{}\" ({}; revision {}).\nSchedule: {}.",
        summary_text(&automation.content),
        automation.id,
        automation.revision,
        presentation::schedule(automation.recurrence, automation.timezone)
    );
    match (args.action, args.resolution) {
        (StateAction::Resume, Some(resolution)) => {
            summary.push_str(&format!(
                "\nMissed time resolved as: {}.",
                resolution.as_str()
            ));
        }
        (StateAction::Resume, None) => {
            if let Ok(next) = first_after(automation.recurrence, automation.timezone, now) {
                summary.push_str(&format!(
                    "\nNext run: {}.",
                    local_time(next.instant, automation.timezone)
                ));
            }
        }
        (StateAction::Pause, _) => summary.push_str("\nNo runs until it is resumed."),
    }
    bounded_summary(summary)
}

impl Tool for ChangeRoutineStateTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Routines
    }

    fn name(&self) -> &'static str {
        "change_routine_state"
    }
    fn version(&self) -> u32 {
        1
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: "Propose pausing or resuming one of the owner's routines. Get the ID from list_routines. A routine that needs attention resumes only with a resolution for its missed local time: earlier, later, or skip.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "routine_id": {"type": "string", "format": "uuid"},
                    "action": {"type": "string", "enum": ["pause", "resume"]},
                    "resolution": {"type": "string", "enum": ["earlier", "later", "skip"]}
                },
                "required": ["routine_id", "action"],
                "additionalProperties": false
            }),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_state(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let args = parse_state(arguments)?;
            let routine = match self.0.show_agent_routine(context.user_id, args.id).await {
                Ok(routine) => routine,
                Err(AutomationError::NotFound) => {
                    return Ok(ToolPreparation::ImmediateResult(error_result(
                        "routine_not_found",
                    )));
                }
                Err(_) => return Err(ToolError::Execution),
            };
            let automation = &routine.automation;
            if args
                .expected_revision
                .is_some_and(|revision| revision != automation.revision)
            {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "stale_revision",
                )));
            }
            if args.action == StateAction::Resume
                && args.resolution.is_none()
                && automation.status == AutomationStatus::NeedsAttention
            {
                return Ok(ToolPreparation::ImmediateResult(json!({
                    "error": {
                        "code": "resolution_required",
                        "attention_reason": automation.attention_reason.map(|reason| reason.as_str()),
                        "attention_local_date": automation.attention_local_date.map(|date| date.to_string())
                    }
                })));
            }
            if !valid_transition(automation, args.mutation(), args.resolution) {
                return Ok(ToolPreparation::ImmediateResult(json!({
                    "error": {
                        "code": "invalid_routine_transition",
                        "status": automation.status.as_str()
                    }
                })));
            }
            Ok(ToolPreparation::Bound {
                arguments: json!({
                    "routine_id": automation.id.to_string(),
                    "action": args.action,
                    "resolution": args.resolution.map(ResumeResolution::as_str),
                    "expected_revision": automation.revision
                }),
                summary: state_summary(&args, &routine, context.now),
            })
        })
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = parse_state(arguments)?;
            let revision = args.expected_revision.ok_or(ToolError::InvalidArguments)?;
            let outcome = match args.action {
                StateAction::Pause => {
                    self.0
                        .pause(
                            context.user_id,
                            args.id,
                            Some(revision),
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
                StateAction::Resume => {
                    self.0
                        .resume(
                            context.user_id,
                            args.id,
                            Some(revision),
                            args.resolution,
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
            };
            match outcome {
                Err(AutomationError::NotFound) => Ok(error_result("routine_not_found")),
                outcome => mutation_result(outcome),
            }
        })
    }
}

/// The action policies a routine created in chat may have. Broader policies are raised with
/// `/routine policy`, a direct owner action.
#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ChatActionPolicy {
    ReadOnly,
    #[default]
    InternalWrite,
}

impl ChatActionPolicy {
    const fn policy(self) -> RoutineActionPolicy {
        match self {
            Self::ReadOnly => RoutineActionPolicy::ReadOnly,
            Self::InternalWrite => RoutineActionPolicy::InternalWrite,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArguments {
    goal: String,
    cadence: Cadence,
    local_time: String,
    #[serde(default)]
    weekdays: Option<Vec<WeekdayName>>,
    #[serde(default)]
    actions: ChatActionPolicy,
    #[serde(default)]
    tools: Option<Vec<String>>,
    // Added by preparation: the model the approval names.
    #[serde(default)]
    model_alias: Option<String>,
}

struct ParsedCreate {
    goal: String,
    cadence: Cadence,
    local_time: String,
    weekdays: Option<Vec<WeekdayName>>,
    recurrence: RecurrenceRule,
    actions: ChatActionPolicy,
    scope: RoutineActionScope,
    model_alias: Option<String>,
}

fn parse_create(arguments: &Value) -> Result<ParsedCreate, ToolError> {
    let args: CreateArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let goal = args.goal.trim();
    if goal.is_empty() || goal.len() > MAX_AUTOMATION_CONTENT_BYTES {
        return Err(ToolError::InvalidArguments);
    }
    let recurrence = recurrence(args.cadence, &args.local_time, args.weekdays.as_deref())?;
    let scope = match &args.tools {
        None => RoutineActionScope::ALL,
        Some(tools) => tools
            .join(",")
            .parse()
            .map_err(|()| ToolError::InvalidArguments)?,
    };
    Ok(ParsedCreate {
        goal: goal.to_owned(),
        cadence: args.cadence,
        local_time: args.local_time,
        weekdays: args.weekdays,
        recurrence,
        actions: args.actions,
        scope,
        model_alias: args.model_alias,
    })
}

/// The scope's tool groups in canonical order.
fn scope_names(scope: RoutineActionScope) -> Vec<&'static str> {
    [
        (scope.allows_todos(), "todos"),
        (scope.allows_reminders(), "reminders"),
        (scope.allows_automations(), "automations"),
    ]
    .into_iter()
    .filter_map(|(allowed, name)| allowed.then_some(name))
    .collect()
}

/// What the owner approves before a routine is saved.
fn create_summary(
    args: &ParsedCreate,
    model_alias: &str,
    timezone: Tz,
    next: DateTime<Utc>,
) -> String {
    let actions = match args.actions {
        ChatActionPolicy::ReadOnly => {
            "Actions: read only; it can look things up but proposes no changes.".to_owned()
        }
        ChatActionPolicy::InternalWrite => format!(
            "Actions: may propose changes to {}; each waits for your approval.",
            scope_names(args.scope).join(", ")
        ),
    };
    bounded_summary(format!(
        "Create routine: \"{}\"\nSchedule: {}. Next run: {}.\nModel: {model_alias}\n{actions}\nSkill: none\nDestination: this conversation.\nDelivery: every run sends its result here.",
        summary_text(&args.goal),
        presentation::schedule(args.recurrence, timezone),
        local_time(next, timezone)
    ))
}

impl Tool for CreateRoutineTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Routines
    }

    fn name(&self) -> &'static str {
        "create_routine"
    }
    fn version(&self) -> u32 {
        1
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }
    fn definition(&self) -> ToolDefinition {
        let schedule = schedule_properties();
        ToolDefinition {
            name: self.name().into(),
            description: "Propose a routine: a goal the assistant works on unattended at a recurring local time in the owner's timezone, reporting each result to this conversation. Use it for recurring work that needs judgment, such as reviews or summaries; use create_automation for a fixed notification text. The owner sees a preview with the next run before anything is saved. Writes default to proposals for todos, reminders, and automations that the owner approves one by one; use actions read_only when the routine should only report.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "goal": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_AUTOMATION_CONTENT_BYTES,
                        "description": "What each run should do, in the owner's words."
                    },
                    "cadence": schedule["cadence"],
                    "local_time": schedule["local_time"],
                    "weekdays": schedule["weekdays"],
                    "actions": {"type": "string", "enum": ["read_only", "internal_write"]},
                    "tools": {
                        "type": "array",
                        "items": {"type": "string", "enum": ["todos", "reminders", "automations"]},
                        "minItems": 1,
                        "uniqueItems": true,
                        "description": "Which records the routine may propose changes to. Defaults to all three."
                    }
                },
                "required": ["goal", "cadence", "local_time"],
                "additionalProperties": false
            }),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_create(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let args = parse_create(arguments)?;
            let next = match first_after(args.recurrence, context.timezone, context.now) {
                Ok(next) => next,
                Err(AutomationError::AmbiguousLocalTime) => {
                    return Ok(ToolPreparation::ImmediateResult(error_result(
                        "ambiguous_local_time",
                    )));
                }
                Err(AutomationError::NonexistentLocalTime) => {
                    return Ok(ToolPreparation::ImmediateResult(error_result(
                        "nonexistent_local_time",
                    )));
                }
                Err(_) => return Err(ToolError::InvalidArguments),
            };
            let Ok(model) = self.models.model_for_user(context.user_id).await else {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "model_unavailable",
                )));
            };
            if args
                .model_alias
                .as_deref()
                .is_some_and(|alias| alias != model.alias)
            {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "model_changed",
                )));
            }
            Ok(ToolPreparation::Bound {
                arguments: json!({
                    "goal": args.goal,
                    "cadence": args.cadence,
                    "local_time": args.local_time,
                    "weekdays": args.weekdays,
                    "actions": args.actions,
                    "tools": scope_names(args.scope),
                    "model_alias": model.alias
                }),
                summary: create_summary(&args, &model.alias, context.timezone, next.instant),
            })
        })
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = parse_create(arguments)?;
            let model_alias = args.model_alias.ok_or(ToolError::InvalidArguments)?;
            match self.models.model_for_user(context.user_id).await {
                Ok(model) if model.alias == model_alias => {}
                Ok(_) => return Ok(error_result("model_changed")),
                Err(_) => return Ok(error_result("model_unavailable")),
            }
            let request = CreateAutomationRequest {
                content: args.goal,
                delivery_target: context.delivery_target,
                timezone: context.timezone,
                recurrence: args.recurrence,
                agent_model_alias: Some(model_alias),
                agent_action_policy: Some(args.actions.policy()),
                agent_action_scope: Some(args.scope),
            };
            let outcome = self
                .service
                .create(
                    context.user_id,
                    &request,
                    &context.idempotency_key,
                    context.now,
                )
                .await;
            match outcome {
                Err(AutomationError::AgentRoutineLimit) => {
                    Ok(error_result("routine_limit_reached"))
                }
                outcome => mutation_result(outcome),
            }
        })
    }
}

fn parse_list(arguments: &Value) -> Result<(AutomationListFilter, u32), ToolError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ListArguments {
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    }
    let args: ListArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let filter = match args.status.as_deref().unwrap_or("active") {
        "active" => AutomationListFilter::Active,
        "all" => AutomationListFilter::All,
        _ => return Err(ToolError::InvalidArguments),
    };
    let limit = args.limit.unwrap_or(DEFAULT_LIST_LIMIT);
    if limit == 0 || limit > MAX_LIST_LIMIT {
        return Err(ToolError::InvalidArguments);
    }
    Ok((filter, limit))
}

fn id_schema() -> Value {
    json!({
        "type": "object",
        "properties": {"routine_id": {"type": "string", "format": "uuid"}},
        "required": ["routine_id"],
        "additionalProperties": false
    })
}

fn parse_id(arguments: &Value) -> Result<AutomationId, ToolError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct IdArguments {
        routine_id: String,
    }
    let args: IdArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    args.routine_id
        .parse()
        .map_err(|_| ToolError::InvalidArguments)
}

/// A moment in the routine's own timezone, such as "Fri 11 Dec 2026 09:00 EST".
fn local_time(instant: DateTime<Utc>, timezone: Tz) -> String {
    instant
        .with_timezone(&timezone)
        .format("%a %-d %b %Y %H:%M %Z")
        .to_string()
}

fn routine_value(routine: &AgentRoutine) -> Value {
    let automation = &routine.automation;
    json!({
        "id": automation.id.to_string(),
        "revision": automation.revision,
        "status": automation.status.as_str(),
        "goal": truncate(&automation.content, GOAL_RESULT_BYTES),
        "schedule": presentation::schedule(automation.recurrence, automation.timezone),
        "next_run": automation.next_run_at.map(|next| local_time(next, automation.timezone)),
        "next_run_at": automation.next_run_at.map(|next| next.to_rfc3339()),
        "model": routine.model_alias,
        "actions": routine.action_policy.as_str(),
        "tools": routine.action_scope.as_str(),
        "skill": routine.skill.as_ref().map(|pin| json!({"name": pin.name, "revision": pin.revision})),
        "latest_run": routine.latest_run.as_ref().map(|run| json!({
            "status": run.status,
            "scheduled_for": run.scheduled_for.to_rfc3339(),
            "failure": run.failure_kind
        }))
    })
}

fn run_value(run: &AgentRunActivity) -> Value {
    json!({
        "id": run.id,
        "trigger": run.trigger.as_str(),
        "status": run.status,
        "scheduled_for": run.scheduled_for.to_rfc3339(),
        "failure": run.failure_kind,
        "proposed_actions": run.proposal_count,
        "delivery": run.delivery_status
    })
}

/// This feature's tools.
pub(crate) fn tools(
    ctx: &crate::app_context::AppContext,
) -> Vec<std::sync::Arc<dyn crate::tools::Tool>> {
    vec![
        std::sync::Arc::new(ListRoutinesTool(ctx.automations.clone())),
        std::sync::Arc::new(GetRoutineTool(ctx.automations.clone())),
        std::sync::Arc::new(ChangeRoutineStateTool(ctx.automations.clone())),
        std::sync::Arc::new(CreateRoutineTool {
            service: ctx.automations.clone(),
            models: ctx.model_catalog.clone(),
        }),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{NaiveTime, TimeZone};
    use reqwest::Url;
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

    use crate::{
        automation::{AutomationMutationOutcome, store::AutomationStore},
        config::InitialModelSettings,
        delivery::DeliveryOperationLocks,
        identity::{IdentityStore, UserId},
        model::ProviderKind,
        storage::connect_with_options,
        transport::{test_delivery_target, test_principal},
    };

    use super::*;

    const TIMEZONE: Tz = chrono_tz::America::New_York;

    /// Thursday 10 December 2026, 07:00 in New York.
    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
    }

    struct Fixture {
        /// Holds the database's folder, so it is deleted when the test ends.
        _directory: tempfile::TempDir,
        pool: SqlitePool,
        service: AutomationService,
        models: ModelCatalogStore,
        owner: UserId,
        other: UserId,
    }

    async fn fixture() -> Fixture {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let owner = identities
            .bootstrap_admin(&test_principal("owner"), TIMEZONE, now())
            .await
            .unwrap()
            .id;
        let other = identities
            .bootstrap_admin(&test_principal("other"), TIMEZONE, now())
            .await
            .unwrap()
            .id;
        let models = ModelCatalogStore::new(pool.clone());
        models
            .initialize(
                Some(&InitialModelSettings {
                    provider_kind: ProviderKind::OpenAiCompatible,
                    base_url: Url::parse("http://127.0.0.1:9/v1").unwrap(),
                    api_key_env: None,
                    model: "local-model".to_owned(),
                    context_window: 32_768,
                    max_output_tokens: 2_048,
                    capabilities: crate::model::ModelCapabilities {
                        tools: true,
                        ..Default::default()
                    },
                }),
                now(),
            )
            .await
            .unwrap();
        let service = AutomationService::new(
            AutomationStore::new(pool.clone()),
            DeliveryOperationLocks::default(),
        );
        Fixture {
            _directory: directory,
            pool,
            service,
            models,
            owner,
            other,
        }
    }

    fn request_at(user_id: UserId, now: DateTime<Utc>) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: TIMEZONE,
            now,
            source: None,
        }
    }

    fn request(user_id: UserId) -> ToolRequestContext {
        request_at(user_id, now())
    }

    fn context(user_id: UserId, key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target(if key.starts_with("other") {
                "other"
            } else {
                "owner"
            }),
            timezone: TIMEZONE,
            now: now(),
            idempotency_key: key.to_owned(),
            source: None,
            user_web_urls: Arc::new(Vec::new()),
        }
    }

    async fn add(
        fixture: &Fixture,
        user_id: UserId,
        content: &str,
        routine: bool,
        key: &str,
    ) -> AutomationId {
        let request = CreateAutomationRequest {
            content: content.to_owned(),
            delivery_target: context(user_id, key).delivery_target,
            timezone: TIMEZONE,
            recurrence: RecurrenceRule::weekly(NaiveTime::from_hms_opt(9, 0, 0).unwrap(), 1 << 4)
                .unwrap(),
            agent_model_alias: routine.then(|| "local".to_owned()),
            agent_action_policy: None,
            agent_action_scope: None,
        };
        match fixture
            .service
            .create(user_id, &request, key, now())
            .await
            .unwrap()
        {
            AutomationMutationOutcome::Applied(automation) => automation.id,
            _ => panic!("creation should apply"),
        }
    }

    #[tokio::test]
    async fn create_previews_the_effective_routine_and_saves_only_what_was_shown() {
        let fixture = fixture().await;
        let alias = fixture
            .models
            .model_for_user(fixture.owner)
            .await
            .unwrap()
            .alias;
        let tool = CreateRoutineTool {
            service: fixture.service.clone(),
            models: fixture.models.clone(),
        };
        let proposal = json!({
            "goal": "Review overdue todos",
            "cadence": "weekly",
            "local_time": "09:00:00",
            "weekdays": ["friday"],
            "tools": ["reminders", "todos"]
        });

        let ToolPreparation::Bound { arguments, summary } = tool
            .prepare(request(fixture.owner), &proposal)
            .await
            .unwrap()
        else {
            panic!("a valid routine should bind");
        };
        assert_eq!(
            summary,
            format!(
                "Create routine: \"Review overdue todos\"\n\
                 Schedule: Fri at 09:00 America/New_York. Next run: Fri 11 Dec 2026 09:00 EST.\n\
                 Model: {alias}\n\
                 Actions: may propose changes to todos, reminders; each waits for your approval.\n\
                 Skill: none\n\
                 Destination: this conversation.\n\
                 Delivery: every run sends its result here."
            )
        );
        assert_eq!(arguments["model_alias"], alias);
        assert_eq!(arguments["tools"], json!(["todos", "reminders"]));
        // Approval re-prepares the bound arguments; they must bind identically.
        let ToolPreparation::Bound {
            arguments: rebound, ..
        } = tool
            .prepare(request(fixture.owner), &arguments)
            .await
            .unwrap()
        else {
            panic!("bound arguments should bind again");
        };
        assert_eq!(rebound, arguments);

        // A model other than the one shown is never used.
        let mut switched = arguments.clone();
        switched["model_alias"] = json!("another-model");
        assert_eq!(
            tool.prepare(request(fixture.owner), &switched)
                .await
                .unwrap(),
            ToolPreparation::ImmediateResult(error_result("model_changed"))
        );
        assert_eq!(
            tool.execute(context(fixture.owner, "switched"), &switched)
                .await
                .unwrap(),
            error_result("model_changed")
        );

        let saved = tool
            .execute(context(fixture.owner, "create"), &arguments)
            .await
            .unwrap();
        assert_eq!(saved["outcome"], "applied");
        let routines = fixture
            .service
            .list_agent_routines(fixture.owner, AutomationListFilter::Active, 10)
            .await
            .unwrap();
        assert_eq!(routines.len(), 1);
        assert_eq!(routines[0].model_alias, alias);
        assert_eq!(
            routines[0].action_policy,
            RoutineActionPolicy::InternalWrite
        );
        assert_eq!(routines[0].action_scope.as_str(), "todos,reminders");
        assert_eq!(routines[0].automation.content, "Review overdue todos");

        // A read-only routine says it proposes nothing.
        let ToolPreparation::Bound { summary, .. } = tool
            .prepare(
                request(fixture.owner),
                &json!({"goal": "Summarize my week", "cadence": "daily", "local_time": "18:00:00", "actions": "read_only"}),
            )
            .await
            .unwrap()
        else {
            panic!("a read-only routine should bind");
        };
        assert!(
            summary.contains("Actions: read only; it can look things up but proposes no changes.")
        );
        assert!(summary.contains(
            "Schedule: daily at 18:00 America/New_York. Next run: Thu 10 Dec 2026 18:00 EST."
        ));

        // Broader policies stay slash commands, and DST gaps are reported instead of guessed.
        let mut external = proposal.clone();
        external["actions"] = json!("external_write");
        assert!(tool.validate(&external).is_err());
        let mut repeated = proposal.clone();
        repeated["weekdays"] = json!(["friday", "friday"]);
        assert!(tool.validate(&repeated).is_err());
        let before_fall_back = Utc.with_ymd_and_hms(2026, 10, 31, 12, 0, 0).unwrap();
        assert_eq!(
            tool.prepare(
                request_at(fixture.owner, before_fall_back),
                &json!({"goal": "Night check", "cadence": "daily", "local_time": "01:30:00"}),
            )
            .await
            .unwrap(),
            ToolPreparation::ImmediateResult(error_result("ambiguous_local_time"))
        );
    }

    #[tokio::test]
    async fn pause_and_resume_bind_the_revision_and_only_reach_owned_routines() {
        let fixture = fixture().await;
        let routine = add(
            &fixture,
            fixture.owner,
            "Review overdue todos",
            true,
            "routine",
        )
        .await;
        let notification = add(&fixture, fixture.owner, "Water the plants", false, "plain").await;
        let foreign = add(
            &fixture,
            fixture.other,
            "Other review",
            true,
            "other-routine",
        )
        .await;
        let tool = ChangeRoutineStateTool(fixture.service.clone());
        let pause = json!({"routine_id": routine.to_string(), "action": "pause"});

        let ToolPreparation::Bound { arguments, summary } =
            tool.prepare(request(fixture.owner), &pause).await.unwrap()
        else {
            panic!("an active routine can be paused");
        };
        assert_eq!(
            summary,
            format!(
                "Pause routine \"Review overdue todos\" ({routine}; revision 1).\n\
                 Schedule: Fri at 09:00 America/New_York.\n\
                 No runs until it is resumed."
            )
        );
        assert_eq!(arguments["expected_revision"], 1);
        assert_eq!(
            tool.execute(context(fixture.owner, "pause"), &arguments)
                .await
                .unwrap()["outcome"],
            "applied"
        );
        // The approved proposal is now stale, and pausing again is not a valid change.
        assert_eq!(
            tool.prepare(request(fixture.owner), &arguments)
                .await
                .unwrap(),
            ToolPreparation::ImmediateResult(error_result("stale_revision"))
        );
        let ToolPreparation::ImmediateResult(invalid) =
            tool.prepare(request(fixture.owner), &pause).await.unwrap()
        else {
            panic!("a paused routine can't be paused");
        };
        assert_eq!(invalid["error"]["code"], "invalid_routine_transition");

        let resume = json!({"routine_id": routine.to_string(), "action": "resume"});
        let ToolPreparation::Bound { arguments, summary } =
            tool.prepare(request(fixture.owner), &resume).await.unwrap()
        else {
            panic!("a paused routine can be resumed");
        };
        assert!(summary.ends_with("Next run: Fri 11 Dec 2026 09:00 EST."));
        tool.execute(context(fixture.owner, "resume"), &arguments)
            .await
            .unwrap();

        // Plain notifications and other owners' routines are not routines here.
        for id in [notification, foreign] {
            assert_eq!(
                tool.prepare(
                    request(fixture.owner),
                    &json!({"routine_id": id.to_string(), "action": "pause"})
                )
                .await
                .unwrap(),
                ToolPreparation::ImmediateResult(error_result("routine_not_found"))
            );
        }

        // A routine waiting on an ambiguous local time resumes only with a resolution.
        sqlx::query(
            "UPDATE automations SET status = 'needs_attention', next_local_date = NULL, \
             next_run_at_unix = NULL, attention_local_date = '2026-11-01', \
             attention_reason = 'ambiguous', revision = revision + 1 WHERE id = ?",
        )
        .bind(routine.to_string())
        .execute(&fixture.pool)
        .await
        .unwrap();
        let ToolPreparation::ImmediateResult(required) =
            tool.prepare(request(fixture.owner), &resume).await.unwrap()
        else {
            panic!("a resolution is required");
        };
        assert_eq!(required["error"]["code"], "resolution_required");
        assert_eq!(required["error"]["attention_reason"], "ambiguous");
        let ToolPreparation::Bound { summary, .. } = tool
            .prepare(
                request(fixture.owner),
                &json!({"routine_id": routine.to_string(), "action": "resume", "resolution": "later"}),
            )
            .await
            .unwrap()
        else {
            panic!("a resolution lets it resume");
        };
        assert!(summary.ends_with("Missed time resolved as: later."));
        assert!(
            tool.validate(
                &json!({"routine_id": routine.to_string(), "action": "pause", "resolution": "skip"})
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn routines_never_see_the_routine_tools() {
        let fixture = fixture().await;
        let registry = crate::tools::ToolRegistry::new(vec![
            std::sync::Arc::new(ListRoutinesTool(fixture.service.clone())),
            std::sync::Arc::new(GetRoutineTool(fixture.service.clone())),
            std::sync::Arc::new(ChangeRoutineStateTool(fixture.service.clone())),
            std::sync::Arc::new(CreateRoutineTool {
                service: fixture.service.clone(),
                models: fixture.models.clone(),
            }),
        ])
        .unwrap();
        let interactive = registry
            .definitions()
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        let routine_tools = [
            "list_routines",
            "get_routine",
            "change_routine_state",
            "create_routine",
        ];
        assert!(
            routine_tools
                .iter()
                .all(|name| interactive.contains(&(*name).to_owned()))
        );
        for policy in [
            RoutineActionPolicy::ReadOnly,
            RoutineActionPolicy::InternalWrite,
            RoutineActionPolicy::ExternalWrite,
            RoutineActionPolicy::Destructive,
        ] {
            let autonomous = registry.autonomous_definitions(policy, RoutineActionScope::ALL);
            assert!(
                autonomous
                    .iter()
                    .all(|definition| !routine_tools.contains(&definition.name.as_str()))
            );
        }
    }

    #[tokio::test]
    async fn inspection_is_owner_scoped_and_shows_limits_and_runs() {
        let fixture = fixture().await;
        let routine = add(
            &fixture,
            fixture.owner,
            "Review overdue todos",
            true,
            "routine",
        )
        .await;
        add(&fixture, fixture.owner, "Water the plants", false, "plain").await;
        let foreign = add(
            &fixture,
            fixture.other,
            "Other review",
            true,
            "other-routine",
        )
        .await;

        let listed = ListRoutinesTool(fixture.service.clone())
            .execute(context(fixture.owner, "list"), &json!({}))
            .await
            .unwrap();
        let routines = listed["routines"].as_array().unwrap();
        assert_eq!(routines.len(), 1);
        assert_eq!(routines[0]["id"], routine.to_string());
        assert_eq!(routines[0]["schedule"], "Fri at 09:00 America/New_York");
        assert_eq!(routines[0]["next_run"], "Fri 11 Dec 2026 09:00 EST");
        assert_eq!(routines[0]["actions"], "internal_write");
        assert_eq!(routines[0]["tools"], "all");
        assert_eq!(routines[0]["skill"], Value::Null);
        assert_eq!(routines[0]["latest_run"], Value::Null);

        let get = GetRoutineTool(fixture.service.clone());
        let shown = get
            .execute(
                context(fixture.owner, "get"),
                &json!({"routine_id": routine.to_string()}),
            )
            .await
            .unwrap();
        assert_eq!(shown["routine"]["goal"], "Review overdue todos");
        assert_eq!(shown["routine"]["recent_runs"], json!([]));
        assert_eq!(
            get.execute(
                context(fixture.owner, "get-foreign"),
                &json!({"routine_id": foreign.to_string()})
            )
            .await
            .unwrap(),
            error_result("routine_not_found")
        );
    }
}
