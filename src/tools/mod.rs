use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    automation::{RoutineActionPolicy, RoutineActionScope, service::AutomationService},
    identity::UserId,
    memory::{MemorySource, store::MemoryStore},
    model::types::{ToolCall, ToolDefinition},
    project::store::ProjectStore,
    reminder::store::ReminderStore,
    todo::service::TodoService,
    transport::DeliveryTarget,
    web::WebService,
};

mod automations;
mod calendars;
pub(crate) mod follow_ups;
pub(crate) mod history;
mod memory;
mod project_notes;
mod project_resources;
mod projects;
mod reminders;
mod routines;
mod skills;
mod today;
mod todos;
mod web;

const MAX_ARGUMENT_BYTES: usize = 16 * 1024;
const MAX_RESULT_BYTES: usize = 32 * 1024;
const MAX_APPROVAL_SUMMARY_BYTES: usize = 2_048;
const TOOL_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) type ToolFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Value, ToolError>> + Send + 'a>>;
pub(crate) type ToolPrepareFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ToolPreparation, ToolError>> + Send + 'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "write risk classes are used by tools added after the initial read-only tool"
)]
pub(crate) enum ToolRisk {
    ReadOnly,
    InternalWrite,
    ExternalWrite,
    Destructive,
    Financial,
}

impl ToolRisk {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::InternalWrite => "internal_write",
            Self::ExternalWrite => "external_write",
            Self::Destructive => "destructive",
            Self::Financial => "financial",
        }
    }

    pub(crate) const fn requires_approval(self) -> bool {
        !matches!(self, Self::ReadOnly)
    }
}

#[derive(Clone)]
pub(crate) struct ToolContext {
    #[allow(dead_code, reason = "user-scoped tools use this ownership boundary")]
    pub(crate) user_id: UserId,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) timezone: Tz,
    pub(crate) now: DateTime<Utc>,
    #[allow(
        dead_code,
        reason = "write tools use this key to make external side effects idempotent"
    )]
    pub(crate) idempotency_key: String,
    pub(crate) source: Option<MemorySource>,
    pub(crate) user_web_urls: Arc<Vec<String>>,
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolContext")
            .field("user_id", &self.user_id)
            .field("timezone", &self.timezone)
            .field("has_source", &self.source.is_some())
            .field("user_web_url_count", &self.user_web_urls.len())
            .finish()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ToolRequestContext {
    pub(crate) user_id: UserId,
    pub(crate) timezone: Tz,
    pub(crate) now: DateTime<Utc>,
    /// The owner message this turn answers. `None` for routines, which have no conversation.
    pub(crate) source: Option<MemorySource>,
}

#[derive(Clone, PartialEq)]
pub(crate) enum ToolPreparation {
    Ready { approval_summary: Option<String> },
    Bound { arguments: Value, summary: String },
    ImmediateResult(Value),
}

impl std::fmt::Debug for ToolPreparation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready { approval_summary } => formatter
                .debug_struct("Ready")
                .field("has_approval_summary", &approval_summary.is_some())
                .finish(),
            Self::ImmediateResult(_) => formatter.write_str("ImmediateResult([REDACTED])"),
            Self::Bound { .. } => formatter.write_str("Bound([REDACTED])"),
        }
    }
}

pub(crate) trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn version(&self) -> u32;
    fn risk(&self) -> ToolRisk;
    fn definition(&self) -> ToolDefinition;
    fn validate(&self, arguments: &Value) -> Result<(), ToolError>;
    fn approval_summary(&self, arguments: &Value) -> Result<String, ToolError>;
    fn prepare<'a>(
        &'a self,
        _context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            self.validate(arguments)?;
            let approval_summary = self
                .risk()
                .requires_approval()
                .then(|| self.approval_summary(arguments))
                .transpose()?;
            Ok(ToolPreparation::Ready { approval_summary })
        })
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a>;
}

#[derive(Clone)]
pub(crate) struct ToolRegistry {
    tools: Arc<HashMap<String, Arc<dyn Tool>>>,
}

impl ToolRegistry {
    #[cfg(test)]
    pub(crate) fn standard() -> Result<Self, ToolError> {
        Self::new(vec![Arc::new(CurrentTimeTool)])
    }

    pub(crate) fn with_application_tools(
        reminder_store: ReminderStore,
        memory_store: MemoryStore,
        todo_service: TodoService,
        automation_service: AutomationService,
        project_store: ProjectStore,
        calendar_service: crate::calendar::CalendarService,
    ) -> Result<Self, ToolError> {
        Self::new(application_tools(
            reminder_store,
            memory_store,
            todo_service,
            automation_service,
            project_store,
            calendar_service,
        ))
    }

    pub(crate) fn with_web_application_tools(
        reminder_store: ReminderStore,
        memory_store: MemoryStore,
        todo_service: TodoService,
        automation_service: AutomationService,
        project_store: ProjectStore,
        calendar_service: crate::calendar::CalendarService,
        web_service: WebService,
    ) -> Result<Self, ToolError> {
        let mut tools = application_tools(
            reminder_store,
            memory_store,
            todo_service,
            automation_service,
            project_store,
            calendar_service,
        );
        tools.push(Arc::new(web::WebSearchTool::new(web_service.clone())));
        tools.push(Arc::new(web::WebFetchTool::new(web_service)));
        Self::new(tools)
    }

    pub(crate) fn new(tools: Vec<Arc<dyn Tool>>) -> Result<Self, ToolError> {
        let mut registry = Self {
            tools: Arc::new(HashMap::new()),
        };
        for tool in tools {
            registry.register(tool)?;
        }
        Ok(registry)
    }

    pub(crate) fn register(&mut self, tool: Arc<dyn Tool>) -> Result<(), ToolError> {
        validate_tool_name(tool.name())?;
        if tool.version() == 0 || self.tools.contains_key(tool.name()) {
            return Err(ToolError::InvalidRegistry);
        }
        Arc::make_mut(&mut self.tools).insert(tool.name().to_owned(), tool);
        Ok(())
    }

    pub(crate) fn register_snooze(
        &mut self,
        store: ReminderStore,
        locks: crate::delivery::DeliveryOperationLocks,
    ) -> Result<(), ToolError> {
        self.register(Arc::new(reminders::SnoozeReminderTool { store, locks }))
    }

    /// Adds the interactive project, project note, and Today tools. Routines don't get them:
    /// Today includes pending approvals, and routine action scopes don't cover project changes.
    pub(crate) fn register_project_chat(
        &mut self,
        projects: crate::project::store::ProjectStore,
        today: crate::today::TodayLoader,
    ) -> Result<(), ToolError> {
        self.register(Arc::new(project_resources::ChangeProjectResourceTool(
            projects.clone(),
        )))?;
        self.register(Arc::new(project_notes::RecordProjectNoteTool(
            projects.clone(),
        )))?;
        self.register(Arc::new(project_notes::ProjectCatchUpTool(projects)))?;
        self.register(Arc::new(today::GetTodayTool(today)))
    }

    /// Adds the interactive routine tools. Routines don't get them: a routine must not create,
    /// pause, or resume routines, and changes to routines stay with the owner.
    pub(crate) fn register_routine_chat(
        &mut self,
        automations: AutomationService,
        models: crate::model::catalog::ModelCatalogStore,
    ) -> Result<(), ToolError> {
        self.register(Arc::new(routines::ListRoutinesTool(automations.clone())))?;
        self.register(Arc::new(routines::GetRoutineTool(automations.clone())))?;
        self.register(Arc::new(routines::ChangeRoutineStateTool(
            automations.clone(),
        )))?;
        self.register(Arc::new(routines::CreateRoutineTool {
            service: automations,
            models,
        }))
    }

    /// Adds the tools that load and propose the owner's skills.
    pub(crate) fn register_skills(
        &mut self,
        store: crate::skill::store::SkillStore,
    ) -> Result<(), ToolError> {
        // Capabilities name the tools registered so far; skill tools themselves are not listed.
        let known_tools = self.tools.keys().cloned().collect();
        self.register(Arc::new(skills::ViewSkillTool(store.clone())))?;
        self.register(Arc::new(skills::ProposeSkillTool { store, known_tools }))
    }

    pub(crate) fn definitions(&self) -> Vec<ToolDefinition> {
        let mut definitions = self
            .tools
            .values()
            .map(|tool| tool.definition())
            .collect::<Vec<_>>();
        definitions.sort_by(|left, right| left.name.cmp(&right.name));
        definitions
    }

    pub(crate) fn autonomous_definitions(
        &self,
        policy: RoutineActionPolicy,
        scope: RoutineActionScope,
    ) -> Vec<ToolDefinition> {
        let mut definitions = self
            .tools
            .values()
            .filter(|tool| autonomous_tool_allowed(tool.as_ref(), policy, scope))
            .map(|tool| tool.definition())
            .collect::<Vec<_>>();
        definitions.sort_by(|left, right| left.name.cmp(&right.name));
        definitions
    }

    pub(crate) async fn prepare_autonomous(
        &self,
        call: ToolCall,
        context: ToolRequestContext,
        policy: RoutineActionPolicy,
        scope: RoutineActionScope,
    ) -> Result<PreparedToolCall, ToolError> {
        let tool = self.tools.get(&call.name).ok_or(ToolError::UnknownTool)?;
        if !autonomous_tool_allowed(tool.as_ref(), policy, scope) {
            return Err(ToolError::ApprovalRequired);
        }
        self.prepare(call, context).await
    }

    pub(crate) async fn prepare(
        &self,
        call: ToolCall,
        context: ToolRequestContext,
    ) -> Result<PreparedToolCall, ToolError> {
        if call.id.is_empty() || call.id.len() > 256 {
            return Err(ToolError::InvalidCall);
        }
        let tool = Arc::clone(self.tools.get(&call.name).ok_or(ToolError::UnknownTool)?);
        let mut canonical_arguments =
            serde_json::to_string(&call.arguments).map_err(|_| ToolError::InvalidArguments)?;
        if canonical_arguments.len() > MAX_ARGUMENT_BYTES {
            return Err(ToolError::ArgumentsTooLarge);
        }
        let declared_risk = tool.risk();
        let preparation = tool.prepare(context, &call.arguments).await?;
        let mut arguments = call.arguments;
        let (risk, approval_summary, execution) = match preparation {
            ToolPreparation::Bound {
                arguments: bound,
                summary,
            } => {
                canonical_arguments =
                    serde_json::to_string(&bound).map_err(|_| ToolError::InvalidArguments)?;
                if canonical_arguments.len() > MAX_ARGUMENT_BYTES {
                    return Err(ToolError::ArgumentsTooLarge);
                }
                arguments = bound;
                (
                    declared_risk,
                    Some(summary),
                    PreparedExecution::Tool(Arc::clone(&tool)),
                )
            }
            ToolPreparation::Ready { approval_summary } => (
                declared_risk,
                approval_summary,
                PreparedExecution::Tool(Arc::clone(&tool)),
            ),
            ToolPreparation::ImmediateResult(result) => (
                ToolRisk::ReadOnly,
                None,
                PreparedExecution::Immediate(result),
            ),
        };
        if let Some(summary) = approval_summary.as_deref()
            && (summary.trim().is_empty() || summary.len() > MAX_APPROVAL_SUMMARY_BYTES)
        {
            return Err(ToolError::InvalidApprovalSummary);
        }

        Ok(PreparedToolCall {
            provider_call_id: call.id,
            name: call.name,
            version: tool.version(),
            risk,
            declared_risk,
            arguments,
            arguments_hash: sha256_hex(canonical_arguments.as_bytes()),
            canonical_arguments,
            approval_summary,
            execution,
        })
    }

    pub(crate) async fn execute(
        &self,
        call: &PreparedToolCall,
        context: ToolContext,
    ) -> Result<Value, ToolError> {
        let result = match &call.execution {
            PreparedExecution::Tool(tool) => {
                tokio::time::timeout(TOOL_TIMEOUT, tool.execute(context, &call.arguments))
                    .await
                    .map_err(|_| ToolError::Timeout)??
            }
            PreparedExecution::Immediate(result) => result.clone(),
        };
        let encoded = serde_json::to_vec(&result).map_err(|_| ToolError::InvalidResult)?;
        if encoded.len() > MAX_RESULT_BYTES {
            return Err(ToolError::ResultTooLarge);
        }
        Ok(result)
    }
}

fn autonomous_tool_allowed(
    tool: &dyn Tool,
    policy: RoutineActionPolicy,
    scope: RoutineActionScope,
) -> bool {
    if matches!(
        tool.name(),
        "remember_memory"
            | "search_conversations"
            | "open_exchange"
            | "list_projects"
            | "get_project"
            | "project_dashboard"
            | "project_review"
            | "list_calendar_sources"
            | "calendar_agenda"
            // Routines follow only the revision pinned with /routine skill.
            | "view_skill"
            | "get_today"
            | "change_project_resource"
            | "record_project_note"
            | "project_catch_up"
            | "why_memories"
            | "list_routines"
            | "get_routine"
            | "change_routine_state"
            | "create_routine"
            | "schedule_follow_up"
            | "list_follow_ups"
            | "cancel_follow_up"
    ) {
        return false;
    }
    if tool.risk() == ToolRisk::ReadOnly {
        return true;
    }
    let risk_allowed = matches!(
        (policy, tool.risk()),
        (RoutineActionPolicy::InternalWrite, ToolRisk::InternalWrite)
            | (
                RoutineActionPolicy::ExternalWrite,
                ToolRisk::InternalWrite | ToolRisk::ExternalWrite
            )
            | (
                RoutineActionPolicy::Destructive,
                ToolRisk::InternalWrite | ToolRisk::ExternalWrite | ToolRisk::Destructive,
            )
    );
    risk_allowed
        && match tool.name() {
            "create_todo" | "update_todo" | "complete_todo" | "reopen_todo" | "cancel_todo" => {
                scope.allows_todos()
            }
            "schedule_reminder" | "cancel_reminder" => scope.allows_reminders(),
            "create_automation" | "pause_automation" | "resume_automation"
            | "cancel_automation" => scope.allows_automations(),
            _ => false,
        }
}

fn application_tools(
    reminder_store: ReminderStore,
    memory_store: MemoryStore,
    todo_service: TodoService,
    automation_service: AutomationService,
    project_store: ProjectStore,
    calendar_service: crate::calendar::CalendarService,
) -> Vec<Arc<dyn Tool>> {
    // Follow-ups and check-in settings live in the same database as projects.
    let follow_up_store =
        crate::follow_up::store::FollowUpStore::from_connection(project_store.connection());
    let proactive_store =
        crate::proactive::store::ProactiveStore::from_connection(project_store.connection());
    let tools: Vec<Arc<dyn Tool>> = vec![
        Arc::new(CurrentTimeTool),
        Arc::new(follow_ups::ScheduleFollowUpTool {
            store: follow_up_store.clone(),
            proactive: proactive_store,
        }),
        Arc::new(follow_ups::ListFollowUpsTool(follow_up_store.clone())),
        Arc::new(follow_ups::CancelFollowUpTool(follow_up_store)),
        Arc::new(memory::RememberMemoryTool::new(
            memory_store.clone(),
            project_store.clone(),
        )),
        Arc::new(memory::WhyMemoriesTool(memory_store)),
        Arc::new(reminders::ScheduleReminderTool::new(reminder_store.clone())),
        Arc::new(reminders::ListRemindersTool::new(reminder_store.clone())),
        Arc::new(reminders::CancelReminderTool::new(reminder_store)),
        Arc::new(todos::ListTodosTool::new(todo_service.clone())),
        Arc::new(todos::GetTodoTool::new(todo_service.clone())),
        Arc::new(todos::CreateTodoTool::new(todo_service.clone())),
        Arc::new(todos::UpdateTodoTool::new(todo_service.clone())),
        Arc::new(todos::TransitionTodoTool::complete(todo_service.clone())),
        Arc::new(todos::TransitionTodoTool::reopen(todo_service.clone())),
        Arc::new(todos::TransitionTodoTool::cancel(todo_service)),
        Arc::new(automations::ListAutomationsTool::new(
            automation_service.clone(),
        )),
        Arc::new(automations::GetAutomationTool::new(
            automation_service.clone(),
        )),
        Arc::new(automations::CreateAutomationTool::new(
            automation_service.clone(),
        )),
        Arc::new(automations::MutateAutomationTool::pause(
            automation_service.clone(),
        )),
        Arc::new(automations::MutateAutomationTool::resume(
            automation_service.clone(),
        )),
        Arc::new(automations::MutateAutomationTool::cancel(
            automation_service,
        )),
        Arc::new(projects::ListProjectsTool::new(project_store.clone())),
        Arc::new(projects::CreateProjectTool(project_store.clone())),
        Arc::new(projects::RenameProjectTool(project_store.clone())),
        Arc::new(projects::GetProjectTool::new(project_store.clone())),
        Arc::new(projects::ProjectDashboardTool::new(project_store.clone())),
        Arc::new(projects::ProjectReviewTool::new(project_store)),
        Arc::new(calendars::ListCalendarSourcesTool::new(
            calendar_service.clone(),
        )),
        Arc::new(calendars::CalendarAgendaTool::new(calendar_service)),
    ];
    tools
}

#[cfg(test)]
pub(crate) fn test_automation_service(pool: &sqlx::SqlitePool) -> AutomationService {
    AutomationService::new(
        crate::automation::store::AutomationStore::new(pool.clone()),
        crate::delivery::DeliveryOperationLocks::default(),
    )
}

#[derive(Clone)]
pub(crate) struct PreparedToolCall {
    pub(crate) provider_call_id: String,
    pub(crate) name: String,
    pub(crate) version: u32,
    pub(crate) risk: ToolRisk,
    pub(crate) declared_risk: ToolRisk,
    pub(crate) arguments: Value,
    pub(crate) canonical_arguments: String,
    pub(crate) arguments_hash: String,
    pub(crate) approval_summary: Option<String>,
    execution: PreparedExecution,
}

#[derive(Clone)]
enum PreparedExecution {
    Tool(Arc<dyn Tool>),
    Immediate(Value),
}

impl std::fmt::Debug for PreparedToolCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedToolCall")
            .field("provider_call_id", &self.provider_call_id)
            .field("name", &self.name)
            .field("version", &self.version)
            .field("risk", &self.risk)
            .field("declared_risk", &self.declared_risk)
            .field("arguments", &"[REDACTED]")
            .field("arguments_hash", &self.arguments_hash)
            .finish()
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum ToolError {
    #[error("tool registry is invalid")]
    InvalidRegistry,
    #[error("tool call is invalid")]
    InvalidCall,
    #[error("tool is not registered")]
    UnknownTool,
    #[error("tool arguments are invalid")]
    InvalidArguments,
    #[error("tool arguments exceed the size limit")]
    ArgumentsTooLarge,
    #[error("tool approval summary is invalid")]
    InvalidApprovalSummary,
    #[error("tool execution timed out")]
    Timeout,
    #[error("tool result is invalid")]
    InvalidResult,
    #[error("tool result exceeds the size limit")]
    ResultTooLarge,
    #[error("tool request is rate limited")]
    RateLimited,
    #[error("tool requires explicit approval")]
    ApprovalRequired,
    #[error("web fetch URL is not authorized")]
    UrlNotAuthorized,
    #[error("tool execution failed")]
    #[allow(dead_code, reason = "fallible tools use this generic safe failure")]
    Execution,
}

impl ToolError {
    pub(crate) const fn code(&self) -> &'static str {
        match self {
            Self::InvalidRegistry => "invalid_registry",
            Self::InvalidCall => "invalid_call",
            Self::UnknownTool => "unknown_tool",
            Self::InvalidArguments => "invalid_arguments",
            Self::ArgumentsTooLarge => "arguments_too_large",
            Self::InvalidApprovalSummary => "invalid_approval_summary",
            Self::Timeout => "timeout",
            Self::InvalidResult => "invalid_result",
            Self::ResultTooLarge => "result_too_large",
            Self::RateLimited => "rate_limited",
            Self::ApprovalRequired => "approval_required",
            Self::UrlNotAuthorized => "url_not_authorized",
            Self::Execution => "execution_failed",
        }
    }

    pub(crate) const fn is_retryable(&self) -> bool {
        matches!(self, Self::RateLimited)
    }
}

struct CurrentTimeTool;

impl Tool for CurrentTimeTool {
    fn name(&self) -> &'static str {
        "current_time"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Get the current date and time in the user's configured timezone."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        if arguments.as_object().is_some_and(serde_json::Map::is_empty) {
            Ok(())
        } else {
            Err(ToolError::InvalidArguments)
        }
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, _arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let local = context.now.with_timezone(&context.timezone);
            Ok(json!({
                "local_time": local.to_rfc3339(),
                "timezone": context.timezone.name()
            }))
        })
    }
}

fn validate_tool_name(name: &str) -> Result<(), ToolError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        Err(ToolError::InvalidRegistry)
    } else {
        Ok(())
    }
}

fn sha256_hex(value: &[u8]) -> String {
    let digest = Sha256::digest(value);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::json;

    use super::{ToolContext, ToolError, ToolRegistry, ToolRequestContext};
    use crate::{identity::UserId, model::types::ToolCall, transport::test_delivery_target};

    #[tokio::test]
    async fn validates_and_executes_current_time_without_exposing_arguments() {
        let registry = ToolRegistry::standard().unwrap();
        let prepared = registry
            .prepare(
                ToolCall {
                    id: "call-1".to_owned(),
                    name: "current_time".to_owned(),
                    arguments: json!({}),
                },
                request_context(),
            )
            .await
            .unwrap();
        let result = registry
            .execute(
                &prepared,
                ToolContext {
                    user_id: UserId::from_i64(1),
                    delivery_target: test_delivery_target("1"),
                    timezone: chrono_tz::America::New_York,
                    now: Utc.with_ymd_and_hms(2026, 8, 5, 16, 0, 0).single().unwrap(),
                    idempotency_key: "test-call".to_owned(),
                    source: None,
                    user_web_urls: std::sync::Arc::new(Vec::new()),
                },
            )
            .await
            .unwrap();

        assert_eq!(prepared.risk.as_str(), "read_only");
        assert_eq!(result["timezone"], "America/New_York");
        assert_eq!(result["local_time"], "2026-08-05T12:00:00-04:00");
        assert!(format!("{prepared:?}").contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn rejects_unknown_and_invalid_arguments() {
        let registry = ToolRegistry::standard().unwrap();
        let unknown = registry
            .prepare(
                ToolCall {
                    id: "call-1".to_owned(),
                    name: "missing".to_owned(),
                    arguments: json!({}),
                },
                request_context(),
            )
            .await;
        let invalid = registry
            .prepare(
                ToolCall {
                    id: "call-2".to_owned(),
                    name: "current_time".to_owned(),
                    arguments: json!({"timezone": "UTC"}),
                },
                request_context(),
            )
            .await;

        assert!(matches!(unknown, Err(ToolError::UnknownTool)));
        assert!(matches!(invalid, Err(ToolError::InvalidArguments)));
    }

    #[test]
    fn tool_context_debug_redacts_user_urls_and_execution_values() {
        let context = ToolContext {
            user_id: UserId::from_i64(1),
            delivery_target: test_delivery_target("private-destination"),
            timezone: chrono_tz::UTC,
            now: Utc::now(),
            idempotency_key: "private-idempotency-key".to_owned(),
            source: None,
            user_web_urls: std::sync::Arc::new(vec![
                "https://example.com/private-value".to_owned(),
            ]),
        };

        let debug = format!("{context:?}");
        assert!(!debug.contains("private-destination"));
        assert!(!debug.contains("private-idempotency-key"));
        assert!(!debug.contains("private-value"));
        assert!(debug.contains("user_web_url_count: 1"));
    }

    fn request_context() -> ToolRequestContext {
        ToolRequestContext {
            user_id: UserId::from_i64(1),
            timezone: chrono_tz::America::New_York,
            now: Utc.with_ymd_and_hms(2026, 8, 5, 16, 0, 0).single().unwrap(),
            source: None,
        }
    }
}
