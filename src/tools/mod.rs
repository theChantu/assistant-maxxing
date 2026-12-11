use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc, time::Duration};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    automation::{RoutineActionPolicy, RoutineActionScope},
    identity::UserId,
    memory::MemorySource,
    model::types::{ToolCall, ToolDefinition},
    transport::DeliveryTarget,
};

mod groups;
mod today;

pub(crate) use groups::ToolGroup;

const MAX_ARGUMENT_BYTES: usize = 16 * 1024;
const MAX_RESULT_BYTES: usize = 32 * 1024;
pub(crate) const MAX_APPROVAL_SUMMARY_BYTES: usize = 2_048;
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

/// Whether an unattended routine may use a tool. New tools default to [`RoutineAccess::Never`], so
/// a tool is only ever available to routines when it says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoutineAccess {
    Never,
    /// A read-only lookup with nothing private enough to keep from routines.
    Read,
    /// A write that the routine's action policy and scope must both allow.
    Write(RoutineArea),
}

/// The part of the owner's data a routine write touches, matched against the routine's scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoutineArea {
    Todos,
    Reminders,
    Automations,
}

pub(crate) trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn version(&self) -> u32;
    fn risk(&self) -> ToolRisk;
    fn routine_access(&self) -> RoutineAccess {
        RoutineAccess::Never
    }
    /// The group a chat turn must load before the tool is offered. Core tools are always offered.
    fn group(&self) -> ToolGroup {
        ToolGroup::Core
    }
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

/// A feature's tool list, built from the shared application context.
type FeatureTools = fn(&crate::app_context::AppContext) -> Vec<Arc<dyn Tool>>;

#[derive(Clone)]
pub(crate) struct ToolRegistry {
    tools: Arc<HashMap<String, Arc<dyn Tool>>>,
}

impl ToolRegistry {
    #[cfg(test)]
    pub(crate) fn standard() -> Result<Self, ToolError> {
        Self::new(vec![Arc::new(CurrentTimeTool)])
    }

    /// Every feature's tools. Unattended routines use the same registry: each tool declares
    /// whether routines may use it.
    pub(crate) fn from_features(ctx: &crate::app_context::AppContext) -> Result<Self, ToolError> {
        let features: [FeatureTools; 14] = [
            crate::follow_up::tools::tools,
            crate::moment::tools::tools,
            crate::mood::tools::tools,
            crate::memory::tools::tools,
            crate::reminder::tools::tools,
            crate::todo::tools::tools,
            crate::automation::tools::tools,
            crate::automation::routine_tools::tools,
            crate::project::tools::tools,
            crate::calendar::tools::tools,
            crate::conversation::tools::tools,
            today::tools,
            crate::web::tools::tools,
            crate::companion::tools::tools,
        ];
        let mut registry = Self::new(vec![Arc::new(CurrentTimeTool)])?;
        for tools in features {
            for tool in tools(ctx) {
                registry.register(tool)?;
            }
        }
        // A skill's capabilities name existing tools, so the skill tools come last.
        let known_tools = registry.tools.keys().cloned().collect();
        registry.register(Arc::new(crate::skill::tools::ViewSkillTool(
            ctx.skills.clone(),
        )))?;
        registry.register(Arc::new(crate::skill::tools::ProposeSkillTool {
            store: ctx.skills.clone(),
            known_tools,
        }))?;
        let grouped = registry
            .tools
            .values()
            .map(|tool| (tool.group(), tool.name()))
            .collect::<Vec<_>>();
        if let Some(use_tools) = groups::UseToolsTool::new(grouped) {
            registry.register(Arc::new(use_tools))?;
        }
        Ok(registry)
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

    /// The tools a chat round offers: core tools, `preload`ed groups, and any group the model
    /// loaded with `use_tools` since the owner's latest message.
    pub(crate) fn offered(
        &self,
        messages: &[crate::model::types::ModelMessage],
        preload: &[ToolGroup],
    ) -> Vec<ToolDefinition> {
        let mut groups = groups::requested_groups(messages);
        groups.insert(ToolGroup::Core);
        groups.extend(preload);
        let mut offered = self
            .tools
            .values()
            .filter(|tool| groups.contains(&tool.group()))
            .map(|tool| (tool.group(), tool.definition()))
            .collect::<Vec<_>>();
        // Core tools first and always in the same order, so loading a group only appends to the
        // list and the prompt prefix a provider cached stays the same.
        offered.sort_by(|(left_group, left), (right_group, right)| {
            (left_group, &left.name).cmp(&(right_group, &right.name))
        });
        offered
            .into_iter()
            .map(|(_, definition)| definition)
            .collect()
    }

    /// Every tool's definition, whatever its group.
    #[cfg(test)]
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

pub(crate) fn autonomous_tool_allowed(
    tool: &dyn Tool,
    policy: RoutineActionPolicy,
    scope: RoutineActionScope,
) -> bool {
    match tool.routine_access() {
        RoutineAccess::Never => false,
        RoutineAccess::Read => tool.risk() == ToolRisk::ReadOnly,
        RoutineAccess::Write(area) => {
            policy_allows(policy, tool.risk())
                && match area {
                    RoutineArea::Todos => scope.allows_todos(),
                    RoutineArea::Reminders => scope.allows_reminders(),
                    RoutineArea::Automations => scope.allows_automations(),
                }
        }
    }
}

fn policy_allows(policy: RoutineActionPolicy, risk: ToolRisk) -> bool {
    matches!(
        (policy, risk),
        (RoutineActionPolicy::InternalWrite, ToolRisk::InternalWrite)
            | (
                RoutineActionPolicy::ExternalWrite,
                ToolRisk::InternalWrite | ToolRisk::ExternalWrite
            )
            | (
                RoutineActionPolicy::Destructive,
                ToolRisk::InternalWrite | ToolRisk::ExternalWrite | ToolRisk::Destructive,
            )
    )
}

#[cfg(test)]
pub(crate) fn test_automation_service(
    pool: &sqlx::SqlitePool,
) -> crate::automation::service::AutomationService {
    crate::automation::service::AutomationService::new(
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

    fn routine_access(&self) -> RoutineAccess {
        RoutineAccess::Read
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

    /// The tools a routine may use, by name, under `policy` and `scope`.
    async fn routine_tools(policy: &str, scope: &str) -> Vec<String> {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = crate::storage::connect_with_options(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        ToolRegistry::from_features(&crate::app_context::AppContext::for_tests(&pool))
            .unwrap()
            .autonomous_definitions(policy.parse().unwrap(), scope.parse().unwrap())
            .into_iter()
            .map(|definition| definition.name)
            .collect()
    }

    #[tokio::test]
    async fn routines_get_only_the_tools_that_allow_them() {
        let reads = [
            "current_time",
            "get_automation",
            "get_todo",
            "list_automations",
            "list_reminders",
            "list_todos",
        ];
        assert_eq!(routine_tools("read_only", "all").await, reads);

        let mut everything = reads.to_vec();
        everything.extend([
            "cancel_automation",
            "cancel_reminder",
            "cancel_todo",
            "complete_todo",
            "create_automation",
            "create_todo",
            "pause_automation",
            "reopen_todo",
            "resume_automation",
            "schedule_reminder",
            "update_todo",
        ]);
        everything.sort();
        assert_eq!(routine_tools("destructive", "all").await, everything);

        let mut todos_only = reads.to_vec();
        todos_only.extend(["create_todo", "update_todo", "complete_todo", "reopen_todo"]);
        todos_only.sort();
        assert_eq!(
            routine_tools("internal_write", "todos").await,
            todos_only,
            "cancelling is destructive and other areas are out of scope"
        );
    }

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
