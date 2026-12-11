use chrono::NaiveTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    automation::{
        Automation, AutomationError, AutomationId, AutomationListFilter, AutomationMutationOutcome,
        AutomationStatus, CreateAutomationRequest, MAX_AUTOMATION_CONTENT_BYTES, RecurrenceRule,
        ResumeResolution, recurrence::first_after, service::AutomationService,
    },
    model::types::ToolDefinition,
};

use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolGroup, ToolPreparation, ToolPrepareFuture,
    ToolRequestContext, ToolRisk,
};

const DEFAULT_LIST_LIMIT: u32 = 10;
const MAX_LIST_LIMIT: u32 = 20;
const RESULT_CONTENT_BYTES: usize = 500;

#[derive(Clone)]
pub(crate) struct CreateAutomationTool {
    service: AutomationService,
}

impl CreateAutomationTool {
    pub(crate) const fn new(service: AutomationService) -> Self {
        Self { service }
    }
}

impl Tool for CreateAutomationTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Routines
    }

    fn name(&self) -> &'static str {
        "create_automation"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Write(crate::tools::RoutineArea::Automations)
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: concat!(
                "Create a deterministic recurring notification in the user's configured ",
                "timezone. Supports daily or selected weekdays at one local wall time. ",
                "Call current_time first. Never guess when a DST error is returned."
            )
            .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_AUTOMATION_CONTENT_BYTES
                    },
                    "cadence": schedule_properties()["cadence"],
                    "local_time": schedule_properties()["local_time"],
                    "weekdays": schedule_properties()["weekdays"],
                    "timezone": {
                        "type": "string",
                        "description": "The IANA timezone returned by current_time."
                    }
                },
                "required": ["content", "cadence", "local_time", "timezone"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_create(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let arguments = parse_create(arguments)?;
            if arguments.timezone != context.timezone.name() {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "timezone_mismatch",
                )));
            }
            let recurrence = arguments.recurrence()?;
            match first_after(recurrence, context.timezone, context.now) {
                Ok(_) => {}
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
            Ok(ToolPreparation::Ready {
                approval_summary: Some(bounded_summary(format!(
                    "Create a {} recurring notification at {} in {}. Text: \"{}\".",
                    arguments.schedule_description(),
                    arguments.local_time,
                    context.timezone.name(),
                    summary_text(&arguments.content)
                ))),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_create(arguments)?;
            if arguments.timezone != context.timezone.name() {
                return Ok(error_result("timezone_mismatch"));
            }
            let recurrence = arguments.recurrence()?;
            let request = CreateAutomationRequest {
                content: arguments.content,
                delivery_target: context.delivery_target,
                timezone: context.timezone,
                recurrence,
                agent_model_alias: None,
                agent_action_policy: None,
                agent_action_scope: None,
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
            mutation_result(outcome)
        })
    }
}

#[derive(Clone)]
pub(crate) struct ListAutomationsTool {
    service: AutomationService,
}

impl ListAutomationsTool {
    pub(crate) const fn new(service: AutomationService) -> Self {
        Self { service }
    }
}

impl Tool for ListAutomationsTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Routines
    }

    fn name(&self) -> &'static str {
        "list_automations"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Read
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "List recurring notification automations owned by the current user."
                .to_owned(),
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

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_list(arguments)?;
            let filter = match arguments.status {
                ListStatus::Active => AutomationListFilter::Active,
                ListStatus::All => AutomationListFilter::All,
            };
            let values = self
                .service
                .list(context.user_id, filter, arguments.limit)
                .await
                .map_err(|_| ToolError::Execution)?
                .iter()
                .map(automation_value)
                .collect::<Vec<_>>();
            Ok(json!({"automations": values}))
        })
    }
}

#[derive(Clone)]
pub(crate) struct GetAutomationTool {
    service: AutomationService,
}

impl GetAutomationTool {
    pub(crate) const fn new(service: AutomationService) -> Self {
        Self { service }
    }
}

impl Tool for GetAutomationTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Routines
    }

    fn name(&self) -> &'static str {
        "get_automation"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Read
    }

    fn definition(&self) -> ToolDefinition {
        id_definition(
            self.name(),
            "Get one owned recurring notification automation.",
            IdSchema::Read,
        )
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_id(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let id = parse_id(arguments)?;
            match self.service.show(context.user_id, id).await {
                Ok(automation) => Ok(json!({"automation": automation_value(&automation)})),
                Err(AutomationError::NotFound) => Ok(error_result("automation_not_found")),
                Err(_) => Err(ToolError::Execution),
            }
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum MutationKind {
    Pause,
    Resume,
    Cancel,
}

#[derive(Clone)]
pub(crate) struct MutateAutomationTool {
    service: AutomationService,
    kind: MutationKind,
}

impl MutateAutomationTool {
    pub(crate) const fn pause(service: AutomationService) -> Self {
        Self {
            service,
            kind: MutationKind::Pause,
        }
    }

    pub(crate) const fn resume(service: AutomationService) -> Self {
        Self {
            service,
            kind: MutationKind::Resume,
        }
    }

    pub(crate) const fn cancel(service: AutomationService) -> Self {
        Self {
            service,
            kind: MutationKind::Cancel,
        }
    }
}

impl Tool for MutateAutomationTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Routines
    }

    fn name(&self) -> &'static str {
        match self.kind {
            MutationKind::Pause => "pause_automation",
            MutationKind::Resume => "resume_automation",
            MutationKind::Cancel => "cancel_automation",
        }
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        match self.kind {
            MutationKind::Cancel => ToolRisk::Destructive,
            MutationKind::Pause | MutationKind::Resume => ToolRisk::InternalWrite,
        }
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Write(crate::tools::RoutineArea::Automations)
    }

    fn definition(&self) -> ToolDefinition {
        let description = match self.kind {
            MutationKind::Pause => "Pause an owned recurring notification automation.",
            MutationKind::Resume => {
                "Resume an owned automation. A needs-attention automation requires earlier, later, or skip."
            }
            MutationKind::Cancel => {
                "Permanently cancel an owned recurring notification automation."
            }
        };
        let schema = match self.kind {
            MutationKind::Resume => IdSchema::Resume,
            MutationKind::Pause | MutationKind::Cancel => IdSchema::Revisioned,
        };
        id_definition(self.name(), description, schema)
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_mutation(arguments, self.kind).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let arguments = parse_mutation(arguments, self.kind)?;
            let automation = match self.service.show(context.user_id, arguments.id).await {
                Ok(automation) => automation,
                Err(AutomationError::NotFound) => {
                    return Ok(ToolPreparation::ImmediateResult(error_result(
                        "automation_not_found",
                    )));
                }
                Err(_) => return Err(ToolError::Execution),
            };
            if automation.revision != arguments.expected_revision {
                return Ok(ToolPreparation::ImmediateResult(json!({
                    "error": {
                        "code": "stale_automation_revision",
                        "expected_revision": arguments.expected_revision,
                        "actual_revision": automation.revision
                    }
                })));
            }
            if !valid_transition(&automation, self.kind, arguments.resolution) {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "invalid_automation_transition",
                )));
            }
            Ok(ToolPreparation::Ready {
                approval_summary: Some(bounded_summary(format!(
                    "{} recurring notification {} (revision {}): \"{}\".",
                    match self.kind {
                        MutationKind::Pause => "Pause",
                        MutationKind::Resume => "Resume",
                        MutationKind::Cancel => "Cancel",
                    },
                    automation.id,
                    automation.revision,
                    summary_text(&automation.content)
                ))),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_mutation(arguments, self.kind)?;
            let outcome = match self.kind {
                MutationKind::Pause => {
                    self.service
                        .pause(
                            context.user_id,
                            arguments.id,
                            Some(arguments.expected_revision),
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
                MutationKind::Resume => {
                    self.service
                        .resume(
                            context.user_id,
                            arguments.id,
                            Some(arguments.expected_revision),
                            arguments.resolution,
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
                MutationKind::Cancel => {
                    self.service
                        .cancel(
                            context.user_id,
                            arguments.id,
                            Some(arguments.expected_revision),
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
            };
            mutation_result(outcome)
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateArguments {
    content: String,
    cadence: Cadence,
    local_time: String,
    #[serde(default)]
    weekdays: Option<Vec<WeekdayName>>,
    timezone: String,
}

impl CreateArguments {
    fn recurrence(&self) -> Result<RecurrenceRule, ToolError> {
        recurrence(self.cadence, &self.local_time, self.weekdays.as_deref())
    }

    fn schedule_description(&self) -> String {
        match &self.weekdays {
            None => "daily".to_owned(),
            Some(values) => values
                .iter()
                .map(|weekday| weekday.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        }
    }
}

/// JSON schemas for the `cadence`, `local_time`, and `weekdays` arguments of the tools that
/// create recurring work.
pub(crate) fn schedule_properties() -> Value {
    json!({
        "cadence": {"type": "string", "enum": ["daily", "weekly"]},
        "local_time": {
            "type": "string",
            "description": "Local wall time as HH:MM:SS."
        },
        "weekdays": {
            "type": "array",
            "items": {
                "type": "string",
                "enum": ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"]
            },
            "minItems": 1,
            "maxItems": 7,
            "uniqueItems": true,
            "description": "Required for weekly cadence and forbidden for daily cadence."
        }
    })
}

/// Builds the recurrence rule from the schedule arguments described by `schedule_properties`.
pub(crate) fn recurrence(
    cadence: Cadence,
    local_time: &str,
    weekdays: Option<&[WeekdayName]>,
) -> Result<RecurrenceRule, ToolError> {
    let local_time = NaiveTime::parse_from_str(local_time, "%H:%M:%S")
        .map_err(|_| ToolError::InvalidArguments)?;
    match (cadence, weekdays) {
        (Cadence::Daily, None) => Ok(RecurrenceRule::daily(local_time)),
        (Cadence::Weekly, Some(weekdays)) if !weekdays.is_empty() => {
            let mask = weekdays
                .iter()
                .fold(0_u8, |mask, weekday| mask | weekday.bit());
            if mask.count_ones() as usize != weekdays.len() {
                return Err(ToolError::InvalidArguments);
            }
            RecurrenceRule::weekly(local_time, mask).map_err(|_| ToolError::InvalidArguments)
        }
        _ => Err(ToolError::InvalidArguments),
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Cadence {
    Daily,
    Weekly,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum WeekdayName {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl WeekdayName {
    const fn bit(self) -> u8 {
        1 << self as u8
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Monday => "Monday",
            Self::Tuesday => "Tuesday",
            Self::Wednesday => "Wednesday",
            Self::Thursday => "Thursday",
            Self::Friday => "Friday",
            Self::Saturday => "Saturday",
            Self::Sunday => "Sunday",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    #[serde(default)]
    status: ListStatus,
    #[serde(default = "default_list_limit")]
    limit: u32,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ListStatus {
    #[default]
    Active,
    All,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawIdArguments {
    automation_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMutationArguments {
    automation_id: String,
    expected_revision: u64,
    #[serde(default)]
    resolution: Option<String>,
}

struct MutationArguments {
    id: AutomationId,
    expected_revision: u64,
    resolution: Option<ResumeResolution>,
}

fn parse_create(arguments: &Value) -> Result<CreateArguments, ToolError> {
    let arguments: CreateArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    if arguments.content.trim().is_empty()
        || arguments.content.len() > MAX_AUTOMATION_CONTENT_BYTES
        || arguments.timezone.trim().is_empty()
    {
        return Err(ToolError::InvalidArguments);
    }
    arguments.recurrence()?;
    Ok(arguments)
}

fn parse_list(arguments: &Value) -> Result<ListArguments, ToolError> {
    let arguments: ListArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    if arguments.limit == 0 || arguments.limit > MAX_LIST_LIMIT {
        Err(ToolError::InvalidArguments)
    } else {
        Ok(arguments)
    }
}

fn parse_id(arguments: &Value) -> Result<AutomationId, ToolError> {
    let arguments: RawIdArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    arguments
        .automation_id
        .parse()
        .map_err(|_| ToolError::InvalidArguments)
}

fn parse_mutation(arguments: &Value, kind: MutationKind) -> Result<MutationArguments, ToolError> {
    let arguments: RawMutationArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    if arguments.expected_revision == 0 {
        return Err(ToolError::InvalidArguments);
    }
    let resolution = arguments
        .resolution
        .as_deref()
        .map(str::parse)
        .transpose()
        .map_err(|_| ToolError::InvalidArguments)?;
    if !matches!(kind, MutationKind::Resume) && resolution.is_some() {
        return Err(ToolError::InvalidArguments);
    }
    Ok(MutationArguments {
        id: arguments
            .automation_id
            .parse()
            .map_err(|_| ToolError::InvalidArguments)?,
        expected_revision: arguments.expected_revision,
        resolution,
    })
}

pub(crate) fn valid_transition(
    automation: &Automation,
    kind: MutationKind,
    resolution: Option<ResumeResolution>,
) -> bool {
    match kind {
        MutationKind::Pause => {
            matches!(
                automation.status,
                AutomationStatus::Active | AutomationStatus::NeedsAttention
            ) && resolution.is_none()
        }
        MutationKind::Resume => match automation.status {
            AutomationStatus::Paused => resolution.is_none(),
            AutomationStatus::NeedsAttention => match automation.attention_reason {
                Some(crate::automation::AttentionReason::Ambiguous) => resolution.is_some(),
                Some(crate::automation::AttentionReason::Nonexistent) => {
                    resolution == Some(ResumeResolution::Skip)
                }
                None => false,
            },
            AutomationStatus::Active | AutomationStatus::Cancelled => false,
        },
        MutationKind::Cancel => {
            automation.status != AutomationStatus::Cancelled && resolution.is_none()
        }
    }
}

pub(crate) fn mutation_result(
    outcome: Result<AutomationMutationOutcome, AutomationError>,
) -> Result<Value, ToolError> {
    match outcome {
        Ok(AutomationMutationOutcome::Applied(value)) => Ok(json!({
            "outcome": "applied",
            "automation": automation_value(&value)
        })),
        Ok(AutomationMutationOutcome::Replayed(value)) => Ok(json!({
            "outcome": "replayed",
            "automation": automation_value(&value)
        })),
        Ok(AutomationMutationOutcome::PreviouslyHandled(id)) => {
            Ok(json!({"outcome": "previously_handled", "automation_id": id.to_string()}))
        }
        Ok(AutomationMutationOutcome::IdempotencyConflict) => {
            Ok(error_result("idempotency_conflict"))
        }
        Err(AutomationError::NotFound) => Ok(error_result("automation_not_found")),
        Err(AutomationError::StaleRevision { expected, actual }) => Ok(json!({
            "error": {
                "code": "stale_automation_revision",
                "expected_revision": expected,
                "actual_revision": actual
            }
        })),
        Err(AutomationError::InvalidTransition | AutomationError::InvalidResolution) => {
            Ok(error_result("invalid_automation_transition"))
        }
        Err(AutomationError::DeliveryBusy) => Ok(error_result("automation_delivery_in_progress")),
        Err(AutomationError::AmbiguousLocalTime) => Ok(error_result("ambiguous_local_time")),
        Err(AutomationError::NonexistentLocalTime) => Ok(error_result("nonexistent_local_time")),
        Err(AutomationError::ActiveLimit) => Ok(error_result("automation_limit_reached")),
        Err(
            AutomationError::InvalidContent
            | AutomationError::InvalidRecurrence
            | AutomationError::InvalidIdempotencyKey
            | AutomationError::InvalidListLimit,
        ) => Ok(error_result("invalid_automation_input")),
        Err(_) => Err(ToolError::Execution),
    }
}

fn automation_value(automation: &Automation) -> Value {
    json!({
        "id": automation.id.to_string(),
        "revision": automation.revision,
        "content": truncate(&automation.content, RESULT_CONTENT_BYTES),
        "status": automation.status.as_str(),
        "timezone": automation.timezone.name(),
        "cadence": automation.recurrence.kind.as_str(),
        "local_time": automation.recurrence.local_time.format("%H:%M:%S").to_string(),
        "weekdays": weekday_names(automation.recurrence.weekdays_mask),
        "next_run_at": automation.next_run_at.map(|value| value.to_rfc3339()),
        "attention_local_date": automation.attention_local_date.map(|value| value.to_string()),
        "attention_reason": automation.attention_reason.map(|value| value.as_str())
    })
}

fn weekday_names(mask: u8) -> Vec<&'static str> {
    [
        WeekdayName::Monday,
        WeekdayName::Tuesday,
        WeekdayName::Wednesday,
        WeekdayName::Thursday,
        WeekdayName::Friday,
        WeekdayName::Saturday,
        WeekdayName::Sunday,
    ]
    .into_iter()
    .filter(|weekday| mask & weekday.bit() != 0)
    .map(WeekdayName::as_str)
    .collect()
}

#[derive(Clone, Copy)]
enum IdSchema {
    Read,
    Revisioned,
    Resume,
}

fn id_definition(name: &str, description: &str, schema: IdSchema) -> ToolDefinition {
    let mut properties = serde_json::Map::from_iter([(
        "automation_id".to_owned(),
        json!({"type": "string", "format": "uuid"}),
    )]);
    let mut required = vec!["automation_id"];
    if !matches!(schema, IdSchema::Read) {
        properties.insert(
            "expected_revision".to_owned(),
            json!({"type": "integer", "minimum": 1}),
        );
        required.push("expected_revision");
    }
    if matches!(schema, IdSchema::Resume) {
        properties.insert(
            "resolution".to_owned(),
            json!({"type": "string", "enum": ["earlier", "later", "skip"]}),
        );
    }
    ToolDefinition {
        name: name.to_owned(),
        description: description.to_owned(),
        parameters: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }),
    }
}

pub(crate) fn error_result(code: &'static str) -> Value {
    json!({"error": {"code": code}})
}

pub(crate) fn summary_text(value: &str) -> String {
    let value = truncate(value, RESULT_CONTENT_BYTES);
    let mut safe = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => safe.push_str("\\\""),
            '\\' => safe.push_str("\\\\"),
            character if character.is_control() => safe.push(' '),
            _ => safe.push(character),
        }
    }
    safe
}

pub(crate) fn bounded_summary(mut value: String) -> String {
    const MAX_BYTES: usize = 2_048;
    if value.len() <= MAX_BYTES {
        return value;
    }
    let mut end = MAX_BYTES - 3;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value.push_str("...");
    value
}

const fn default_list_limit() -> u32 {
    DEFAULT_LIST_LIMIT
}

pub(crate) fn truncate(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &value[..end])
}

/// This feature's tools.
pub(crate) fn tools(
    ctx: &crate::app_context::AppContext,
) -> Vec<std::sync::Arc<dyn crate::tools::Tool>> {
    vec![
        std::sync::Arc::new(ListAutomationsTool::new(ctx.automations.clone())),
        std::sync::Arc::new(GetAutomationTool::new(ctx.automations.clone())),
        std::sync::Arc::new(CreateAutomationTool::new(ctx.automations.clone())),
        std::sync::Arc::new(MutateAutomationTool::pause(ctx.automations.clone())),
        std::sync::Arc::new(MutateAutomationTool::resume(ctx.automations.clone())),
        std::sync::Arc::new(MutateAutomationTool::cancel(ctx.automations.clone())),
    ]
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::json;
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

    use crate::{
        automation::{
            RoutineActionPolicy, RoutineActionScope, service::AutomationService,
            store::AutomationStore,
        },
        delivery::DeliveryOperationLocks,
        identity::{IdentityStore, UserId},
        storage::connect_with_options,
        transport::{test_delivery_target, test_principal},
    };

    use crate::model::types::ToolCall;
    use crate::tools::{ToolContext, ToolRegistry, ToolRequestContext, ToolRisk};

    #[tokio::test]
    async fn autonomous_view_exposes_reads_and_prepares_writes_without_execution() {
        let (_directory, registry, user_id, _) = registry().await;
        let names = registry
            .autonomous_definitions(RoutineActionPolicy::InternalWrite, RoutineActionScope::ALL)
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        assert!(names.contains(&"list_automations".to_owned()));
        assert!(names.contains(&"create_automation".to_owned()));
        assert!(!names.contains(&"cancel_automation".to_owned()));

        let read_only_names = registry
            .autonomous_definitions(RoutineActionPolicy::ReadOnly, RoutineActionScope::ALL)
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        assert!(read_only_names.contains(&"list_automations".to_owned()));
        assert!(!read_only_names.contains(&"create_automation".to_owned()));
        let external_write_names = registry
            .autonomous_definitions(RoutineActionPolicy::ExternalWrite, RoutineActionScope::ALL)
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        assert!(external_write_names.contains(&"create_automation".to_owned()));
        assert!(!external_write_names.contains(&"cancel_automation".to_owned()));
        let destructive_names = registry
            .autonomous_definitions(RoutineActionPolicy::Destructive, RoutineActionScope::ALL)
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        assert!(destructive_names.contains(&"cancel_automation".to_owned()));
        assert!(!destructive_names.contains(&"remember_memory".to_owned()));

        let todo_names = registry
            .autonomous_definitions(RoutineActionPolicy::InternalWrite, "todos".parse().unwrap())
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        assert!(todo_names.contains(&"create_todo".to_owned()));
        assert!(todo_names.contains(&"list_automations".to_owned()));
        assert!(!todo_names.contains(&"create_automation".to_owned()));
        assert!(!todo_names.contains(&"schedule_reminder".to_owned()));

        let reminder_names = registry
            .autonomous_definitions(
                RoutineActionPolicy::InternalWrite,
                "reminders".parse().unwrap(),
            )
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        assert!(reminder_names.contains(&"schedule_reminder".to_owned()));
        assert!(!reminder_names.contains(&"create_todo".to_owned()));
        assert!(!reminder_names.contains(&"create_automation".to_owned()));

        let automation_names = registry
            .autonomous_definitions(
                RoutineActionPolicy::InternalWrite,
                "automations".parse().unwrap(),
            )
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        assert!(automation_names.contains(&"create_automation".to_owned()));
        assert!(!automation_names.contains(&"create_todo".to_owned()));
        assert!(!automation_names.contains(&"schedule_reminder".to_owned()));

        let prepared = registry
            .prepare_autonomous(
                ToolCall {
                    id: "write".to_owned(),
                    name: "create_automation".to_owned(),
                    arguments: json!({
                        "content": "Review the plan",
                        "cadence": "daily",
                        "local_time": "09:00:00",
                        "timezone": "America/New_York"
                    }),
                },
                request_context(user_id, timestamp()),
                RoutineActionPolicy::InternalWrite,
                RoutineActionScope::ALL,
            )
            .await
            .unwrap();
        assert_eq!(prepared.risk, ToolRisk::InternalWrite);
        assert!(prepared.approval_summary.is_some());

        let blocked = registry
            .prepare_autonomous(
                ToolCall {
                    id: "blocked-write".to_owned(),
                    name: "create_automation".to_owned(),
                    arguments: json!({
                        "content": "Review the plan",
                        "cadence": "daily",
                        "local_time": "09:00:00",
                        "timezone": "America/New_York"
                    }),
                },
                request_context(user_id, timestamp()),
                RoutineActionPolicy::ReadOnly,
                RoutineActionScope::ALL,
            )
            .await;
        assert!(matches!(
            blocked,
            Err(crate::tools::ToolError::ApprovalRequired)
        ));

        let scope_blocked = registry
            .prepare_autonomous(
                ToolCall {
                    id: "scope-blocked-write".to_owned(),
                    name: "create_automation".to_owned(),
                    arguments: json!({
                        "content": "Review the plan",
                        "cadence": "daily",
                        "local_time": "09:00:00",
                        "timezone": "America/New_York"
                    }),
                },
                request_context(user_id, timestamp()),
                RoutineActionPolicy::InternalWrite,
                "todos".parse().unwrap(),
            )
            .await;
        assert!(matches!(
            scope_blocked,
            Err(crate::tools::ToolError::ApprovalRequired)
        ));
    }

    #[tokio::test]
    async fn creates_lists_and_pauses_with_revision_approval() {
        let (_directory, registry, user_id, _) = registry().await;
        let create = registry
            .prepare(
                ToolCall {
                    id: "create".to_owned(),
                    name: "create_automation".to_owned(),
                    arguments: json!({
                        "content": "Prepare \"weekly\"\nreport",
                        "cadence": "weekly",
                        "local_time": "09:00:00",
                        "weekdays": ["monday", "friday"],
                        "timezone": "America/New_York"
                    }),
                },
                request_context(user_id, timestamp()),
            )
            .await
            .unwrap();
        assert_eq!(create.risk, ToolRisk::InternalWrite);
        assert!(
            create
                .approval_summary
                .as_deref()
                .unwrap()
                .contains("Monday, Friday")
        );
        let summary = create.approval_summary.as_deref().unwrap();
        assert!(summary.contains(r#"Prepare \"weekly\" report"#));
        assert!(!summary.contains('\n'));
        assert!(summary.len() <= 2_048);
        let created = registry
            .execute(&create, execution_context(user_id, "create"))
            .await
            .unwrap();
        assert_eq!(created["outcome"], "applied");
        assert_eq!(created["automation"]["revision"], 1);
        let replayed = registry
            .execute(&create, execution_context(user_id, "create"))
            .await
            .unwrap();
        assert_eq!(replayed["outcome"], "replayed");
        assert_eq!(replayed["automation"]["id"], created["automation"]["id"]);

        let list = registry
            .prepare(
                ToolCall {
                    id: "list".to_owned(),
                    name: "list_automations".to_owned(),
                    arguments: json!({}),
                },
                request_context(user_id, timestamp()),
            )
            .await
            .unwrap();
        assert_eq!(list.risk, ToolRisk::ReadOnly);
        let listed = registry
            .execute(&list, execution_context(user_id, "list"))
            .await
            .unwrap();
        assert_eq!(listed["automations"].as_array().unwrap().len(), 1);

        let pause = registry
            .prepare(
                ToolCall {
                    id: "pause".to_owned(),
                    name: "pause_automation".to_owned(),
                    arguments: json!({
                        "automation_id": created["automation"]["id"],
                        "expected_revision": 1
                    }),
                },
                request_context(user_id, timestamp()),
            )
            .await
            .unwrap();
        assert_eq!(pause.risk, ToolRisk::InternalWrite);
        let paused = registry
            .execute(&pause, execution_context(user_id, "pause"))
            .await
            .unwrap();
        assert_eq!(paused["outcome"], "applied");
        assert_eq!(paused["automation"]["status"], "paused");
        assert_eq!(paused["automation"]["revision"], 2);
        let previously_handled = registry
            .execute(&create, execution_context(user_id, "create"))
            .await
            .unwrap();
        assert_eq!(previously_handled["outcome"], "previously_handled");
        assert_eq!(
            previously_handled["automation_id"],
            created["automation"]["id"]
        );
    }

    #[tokio::test]
    async fn reports_dst_and_timezone_errors_without_approval() {
        let (_directory, registry, user_id, _) = registry().await;
        let after_first_occurrence = Utc.with_ymd_and_hms(2026, 10, 31, 12, 0, 0).unwrap();
        let ambiguous = registry
            .prepare(
                ToolCall {
                    id: "dst".to_owned(),
                    name: "create_automation".to_owned(),
                    arguments: json!({
                        "content": "DST",
                        "cadence": "daily",
                        "local_time": "01:30:00",
                        "timezone": "America/New_York"
                    }),
                },
                request_context(user_id, after_first_occurrence),
            )
            .await
            .unwrap();
        assert_eq!(ambiguous.risk, ToolRisk::ReadOnly);
        assert_eq!(ambiguous.approval_summary, None);
        assert_eq!(
            registry
                .execute(&ambiguous, execution_context(user_id, "dst"))
                .await
                .unwrap()["error"]["code"],
            "ambiguous_local_time"
        );

        let mismatch = registry
            .prepare(
                ToolCall {
                    id: "mismatch".to_owned(),
                    name: "create_automation".to_owned(),
                    arguments: json!({
                        "content": "Wrong zone",
                        "cadence": "daily",
                        "local_time": "09:00:00",
                        "timezone": "UTC"
                    }),
                },
                request_context(user_id, timestamp()),
            )
            .await
            .unwrap();
        assert_eq!(mismatch.risk, ToolRisk::ReadOnly);
        assert_eq!(
            registry
                .execute(&mismatch, execution_context(user_id, "mismatch"))
                .await
                .unwrap()["error"]["code"],
            "timezone_mismatch"
        );
    }

    #[tokio::test]
    async fn rejects_nonexistent_time_choices_before_approval() {
        let (_directory, registry, user_id, pool) = registry().await;
        let store = AutomationStore::new(pool);
        let before = Utc.with_ymd_and_hms(2026, 3, 7, 6, 0, 0).unwrap();
        let request = crate::automation::CreateAutomationRequest {
            content: "DST".to_owned(),
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::America::New_York,
            recurrence: crate::automation::RecurrenceRule::daily(
                chrono::NaiveTime::from_hms_opt(2, 30, 0).unwrap(),
            ),
            agent_model_alias: None,
            agent_action_policy: None,
            agent_action_scope: None,
        };
        let created = store
            .create(user_id, &request, "dst-create", before)
            .await
            .unwrap();
        let id = match created {
            crate::automation::AutomationMutationOutcome::Applied(value) => value.id,
            _ => panic!("creation should apply"),
        };
        let after = Utc.with_ymd_and_hms(2026, 3, 8, 12, 0, 0).unwrap();
        assert!(store.queue_due(after).await.unwrap());
        let attention = store.show(user_id, id).await.unwrap();

        let prepared = registry
            .prepare(
                ToolCall {
                    id: "invalid-resolution".to_owned(),
                    name: "resume_automation".to_owned(),
                    arguments: json!({
                        "automation_id": id.to_string(),
                        "expected_revision": attention.revision,
                        "resolution": "earlier"
                    }),
                },
                request_context(user_id, after),
            )
            .await
            .unwrap();
        assert_eq!(prepared.risk, ToolRisk::ReadOnly);
        assert_eq!(prepared.approval_summary, None);
        assert_eq!(
            registry
                .execute(&prepared, execution_context(user_id, "invalid-resolution"))
                .await
                .unwrap()["error"]["code"],
            "invalid_automation_transition"
        );
    }

    #[tokio::test]
    async fn publishes_resolution_only_for_resume() {
        let (_directory, registry, _, _) = registry().await;
        let definitions = registry.definitions();
        for name in ["pause_automation", "cancel_automation"] {
            let definition = definitions.iter().find(|value| value.name == name).unwrap();
            assert!(
                definition.parameters["properties"]
                    .get("expected_revision")
                    .is_some()
            );
            assert!(
                definition.parameters["properties"]
                    .get("resolution")
                    .is_none()
            );
        }
        let resume = definitions
            .iter()
            .find(|value| value.name == "resume_automation")
            .unwrap();
        assert!(resume.parameters["properties"].get("resolution").is_some());
    }

    async fn registry() -> (tempfile::TempDir, ToolRegistry, UserId, SqlitePool) {
        let directory = crate::test_folders::tempdir().unwrap();
        let path = directory.path().join("assistant.db");
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(
                &test_principal("owner"),
                chrono_tz::America::New_York,
                timestamp(),
            )
            .await
            .unwrap();
        let _automation_service = AutomationService::new(
            AutomationStore::new(pool.clone()),
            DeliveryOperationLocks::default(),
        );
        let registry =
            ToolRegistry::from_features(&crate::app_context::AppContext::for_tests(&pool)).unwrap();
        (directory, registry, user.id, pool)
    }

    fn request_context(user_id: UserId, now: chrono::DateTime<Utc>) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: chrono_tz::America::New_York,
            now,
            source: None,
        }
    }

    fn execution_context(user_id: UserId, key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::America::New_York,
            now: timestamp(),
            idempotency_key: key.to_owned(),
            source: None,
            user_web_urls: std::sync::Arc::new(Vec::new()),
        }
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 20, 12, 0, 0).unwrap()
    }
}
