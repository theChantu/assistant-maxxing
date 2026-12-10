pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod context;
pub(crate) mod presentation;
pub(crate) mod progress;
pub(crate) mod search;
pub(crate) mod sections;
pub(crate) mod service;
pub(crate) mod store;
pub(crate) mod summary;
pub(crate) mod tools;

use crate::{
    memory::MemorySource,
    model::types::ToolCall,
    transport::{DeliveryTarget, ExternalId, SourceEvent, Transport},
};
use serde::Serialize;
use std::fmt;

/// Model rounds one turn may take. One may go to loading a tool group.
pub(crate) const MAX_TOOL_ROUNDS: u32 = 5;

#[derive(Clone, serde::Deserialize, Serialize)]
pub(crate) struct TranscriptCursor {
    pub(crate) conversation_id: String,
    pub(crate) before_sequence: i64,
}

#[derive(serde::Deserialize, Serialize, sea_orm::FromQueryResult)]
pub(crate) struct TranscriptMessage {
    pub(crate) id: String,
    pub(crate) sequence: i64,
    pub(crate) role: String,
    pub(crate) content: String,
}

#[derive(Default, serde::Deserialize, Serialize)]
pub(crate) struct TranscriptPage {
    pub(crate) conversation_id: Option<String>,
    pub(crate) messages: Vec<TranscriptMessage>,
    pub(crate) older: Option<TranscriptCursor>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConversationRole {
    User,
    Assistant,
    Tool,
}

impl TryFrom<&str> for ConversationRole {
    type Error = ConversationError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            "tool" => Ok(Self::Tool),
            _ => Err(ConversationError::InvalidStoredValue("message role")),
        }
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct ContextMessage {
    pub(crate) role: ConversationRole,
    pub(crate) content: Option<String>,
    pub(crate) tool_calls: Vec<ToolCall>,
    pub(crate) tool_call_id: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ContextSummary {
    pub(crate) content: String,
    pub(crate) through_sequence: u32,
    pub(crate) version: u32,
}

impl fmt::Debug for ContextSummary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContextSummary")
            .field("content", &"[REDACTED]")
            .field("through_sequence", &self.through_sequence)
            .field("version", &self.version)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConversationContext {
    pub(crate) summary: Option<ContextSummary>,
    pub(crate) messages: Vec<ContextMessage>,
}

impl fmt::Debug for ContextMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContextMessage")
            .field("role", &self.role)
            .field("content", &self.content.as_ref().map(|_| "[REDACTED]"))
            .field("tool_call_count", &self.tool_calls.len())
            .field("tool_call_id", &self.tool_call_id)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct StoredInbound {
    pub(crate) existing_invocation_id: Option<String>,
    pub(crate) conversation_id: String,
    pub(crate) message_id: String,
    pub(crate) existing_response: Option<String>,
    pub(crate) existing_attempt_status: Option<String>,
}

impl fmt::Debug for StoredInbound {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredInbound")
            .field("conversation_id", &self.conversation_id)
            .field("message_id", &self.message_id)
            .field(
                "existing_response",
                &self.existing_response.as_ref().map(|_| "[REDACTED]"),
            )
            .field("existing_attempt_status", &self.existing_attempt_status)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TurnResult {
    pub(crate) choices: Vec<(String, String)>,
    pub(crate) text: String,
    pub(crate) reused: bool,
}

impl fmt::Debug for TurnResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnResult")
            .field("text", &"[REDACTED]")
            .field("reused", &self.reused)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TurnOutcome {
    Completed(TurnResult),
    AwaitingApproval(Vec<ApprovalSummary>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InvocationOrigin {
    pub(crate) source: SourceEvent,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) timezone: chrono_tz::Tz,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ConversationSummary {
    pub(crate) id: String,
    pub(crate) status: ConversationStatus,
    pub(crate) message_count: u32,
    pub(crate) preview: Option<String>,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
}

impl fmt::Debug for ConversationSummary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConversationSummary")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("message_count", &self.message_count)
            .field("preview", &self.preview.as_ref().map(|_| "[REDACTED]"))
            .field("created_at_unix", &self.created_at_unix)
            .field("updated_at_unix", &self.updated_at_unix)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConversationStatus {
    Active,
    Archived,
}

impl TryFrom<&str> for ConversationStatus {
    type Error = ConversationError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "active" => Ok(Self::Active),
            "archived" => Ok(Self::Archived),
            _ => Err(ConversationError::InvalidStoredValue("conversation status")),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct InvocationPlan<'a> {
    pub(crate) selected_model_alias: &'a str,
    pub(crate) requested_model_id: &'a str,
    pub(crate) context_window_tokens: u32,
    pub(crate) estimated_input_tokens: u32,
    pub(crate) requested_output_tokens: u32,
    pub(crate) included_message_count: usize,
    pub(crate) summary: Option<&'a ContextSummary>,
}

#[derive(Clone)]
pub(crate) struct RoundSuccess<'a> {
    pub(crate) text: Option<&'a str>,
    pub(crate) tool_calls: &'a [crate::tools::PreparedToolCall],
    pub(crate) actual_provider_model_id: Option<&'a str>,
    pub(crate) provider_request_id: Option<&'a str>,
    pub(crate) finish_reason: &'static str,
    pub(crate) prompt_tokens: Option<u64>,
    pub(crate) completion_tokens: Option<u64>,
    pub(crate) total_tokens: Option<u64>,
    pub(crate) provider_cost: Option<f64>,
    pub(crate) cached_prompt_tokens: Option<u64>,
}

impl fmt::Debug for RoundSuccess<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RoundSuccess")
            .field("text", &self.text.map(|_| "[REDACTED]"))
            .field("tool_call_count", &self.tool_calls.len())
            .field("actual_provider_model_id", &self.actual_provider_model_id)
            .field("provider_request_id", &self.provider_request_id)
            .field("finish_reason", &self.finish_reason)
            .field("prompt_tokens", &self.prompt_tokens)
            .field("completion_tokens", &self.completion_tokens)
            .field("total_tokens", &self.total_tokens)
            .field("provider_cost", &self.provider_cost)
            .field("cached_prompt_tokens", &self.cached_prompt_tokens)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredRound {
    pub(crate) assistant_message_id: String,
    pub(crate) tool_runs: Vec<StoredToolRun>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredToolRun {
    pub(crate) id: String,
    pub(crate) provider_tool_call_id: String,
    pub(crate) idempotency_key: String,
}

#[derive(Clone)]
pub(crate) struct ToolRunOutcome {
    pub(crate) tool_run_id: String,
    pub(crate) provider_tool_call_id: String,
    pub(crate) result_json: String,
    pub(crate) failure_kind: Option<&'static str>,
}

impl fmt::Debug for ToolRunOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolRunOutcome")
            .field("tool_run_id", &self.tool_run_id)
            .field("provider_tool_call_id", &self.provider_tool_call_id)
            .field("result_json", &"[REDACTED]")
            .field("failure_kind", &self.failure_kind)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ApprovalSummary {
    pub(crate) id: String,
    pub(crate) summary: String,
    pub(crate) expires_at_unix: i64,
    pub(crate) status: String,
}

impl fmt::Debug for ApprovalSummary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ApprovalSummary")
            .field("id", &self.id)
            .field("summary", &"[REDACTED]")
            .field("expires_at_unix", &self.expires_at_unix)
            .field("status", &self.status)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalDecision {
    Approve,
    Reject,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalProvenance {
    pub(crate) identity_id: String,
    pub(crate) transport: Transport,
    pub(crate) method: ExternalId,
}

#[derive(Clone)]
pub(crate) struct ClaimedApproval {
    pub(crate) approval_id: String,
    pub(crate) invocation_id: String,
    pub(crate) tool_run_id: String,
    pub(crate) provider_tool_call_id: String,
    pub(crate) tool_name: String,
    pub(crate) tool_version: u32,
    pub(crate) risk: String,
    pub(crate) arguments: serde_json::Value,
    pub(crate) arguments_sha256: String,
    pub(crate) idempotency_key: String,
    pub(crate) origin: InvocationOrigin,
    pub(crate) source: MemorySource,
    pub(crate) approved: bool,
    pub(crate) execute: bool,
    pub(crate) claim_token: Option<String>,
    pub(crate) attempt_number: Option<u8>,
}

impl fmt::Debug for ClaimedApproval {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClaimedApproval")
            .field("approval_id", &self.approval_id)
            .field("invocation_id", &self.invocation_id)
            .field("tool_run_id", &self.tool_run_id)
            .field("provider_tool_call_id", &self.provider_tool_call_id)
            .field("tool_name", &self.tool_name)
            .field("tool_version", &self.tool_version)
            .field("risk", &self.risk)
            .field("arguments", &"[REDACTED]")
            .field("arguments_sha256", &self.arguments_sha256)
            .field("idempotency_key", &"[REDACTED]")
            .field("source", &"[REDACTED]")
            .field("approved", &self.approved)
            .field("execute", &self.execute)
            .field("attempt_number", &self.attempt_number)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalAuditEvent {
    pub(crate) sequence: i64,
    pub(crate) owner_id: i64,
    pub(crate) approval_id: String,
    pub(crate) tool_run_id: String,
    pub(crate) model_invocation_id: String,
    pub(crate) event_type: String,
    pub(crate) actor_transport: String,
    pub(crate) actor_method: String,
    pub(crate) attempt_number: Option<u8>,
    pub(crate) failure_kind: Option<String>,
    pub(crate) occurred_at_unix: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InvocationResume {
    pub(crate) id: String,
    pub(crate) selected_model_alias: String,
    pub(crate) requested_output_tokens: u32,
    pub(crate) conversation_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalResult {
    pub(crate) approved: bool,
    pub(crate) outcome: Option<TurnOutcome>,
}

#[derive(Clone, PartialEq, Serialize)]
pub(crate) struct ConversationExport {
    pub(crate) conversations: Vec<ExportedConversation>,
}

impl fmt::Debug for ConversationExport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConversationExport")
            .field("conversation_count", &self.conversations.len())
            .finish()
    }
}

#[derive(Clone, PartialEq, Serialize)]
pub(crate) struct ExportedConversation {
    pub(crate) id: String,
    pub(crate) status: ConversationStatus,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) summary: Option<ExportedConversationSummary>,
    pub(crate) messages: Vec<ExportedMessage>,
    pub(crate) invocations: Vec<ExportedInvocation>,
}

impl fmt::Debug for ExportedConversation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExportedConversation")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("has_summary", &self.summary.is_some())
            .field("message_count", &self.messages.len())
            .field("invocation_count", &self.invocations.len())
            .field("created_at_unix", &self.created_at_unix)
            .field("updated_at_unix", &self.updated_at_unix)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExportedConversationSummary {
    pub(crate) version: u32,
    pub(crate) through_sequence: u32,
    pub(crate) content: String,
    pub(crate) model_alias: String,
    pub(crate) requested_model_id: String,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
}

impl fmt::Debug for ExportedConversationSummary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExportedConversationSummary")
            .field("version", &self.version)
            .field("through_sequence", &self.through_sequence)
            .field("content", &"[REDACTED]")
            .field("model_alias", &self.model_alias)
            .field("requested_model_id", &self.requested_model_id)
            .field("created_at_unix", &self.created_at_unix)
            .field("updated_at_unix", &self.updated_at_unix)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExportedMessage {
    pub(crate) id: String,
    pub(crate) sequence: u32,
    pub(crate) role: ConversationRole,
    pub(crate) content: Option<String>,
    pub(crate) created_at_unix: i64,
}

impl fmt::Debug for ExportedMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExportedMessage")
            .field("id", &self.id)
            .field("sequence", &self.sequence)
            .field("role", &self.role)
            .field("content", &self.content.as_ref().map(|_| "[REDACTED]"))
            .field("created_at_unix", &self.created_at_unix)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ExportedInvocation {
    pub(crate) id: String,
    pub(crate) status: String,
    pub(crate) selected_model_alias: String,
    pub(crate) finish_reason: Option<String>,
    pub(crate) prompt_tokens: Option<u64>,
    pub(crate) completion_tokens: Option<u64>,
    pub(crate) total_tokens: Option<u64>,
    pub(crate) started_at_unix: i64,
    pub(crate) completed_at_unix: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ConversationError {
    #[error("conversation database operation failed")]
    Orm(#[from] sea_orm::DbErr),

    #[error("stored conversation field is invalid: {0}")]
    InvalidStoredValue(&'static str),

    #[error(transparent)]
    InvalidTransport(#[from] crate::transport::TransportValueError),

    #[error("the current message is too large for the selected model")]
    InputTooLarge,

    #[error("conversation was not found")]
    NotFound,

    #[error("conversation export exceeds the configured limit")]
    ExportTooLarge,

    #[error("this message is already being processed")]
    TurnInProgress,

    #[error("this message was already processed unsuccessfully")]
    PreviousTurnFailed,

    #[error("the operation identifier was reused with a different payload")]
    IdempotencyConflict,

    #[error("a pending approval blocks this conversation operation")]
    PendingApproval,

    #[error("the invocation origin does not belong to the authenticated principal")]
    InvalidOrigin,

    #[error(transparent)]
    Identity(#[from] crate::identity::IdentityError),

    #[error("the model exceeded the tool execution limits")]
    ToolLimitExceeded,

    #[error("the model returned an invalid tool call sequence")]
    InvalidToolCall,

    #[error("the approval is unavailable or was already decided")]
    ApprovalUnavailable,

    #[error("approval audit windows must be between 1 and 30 days")]
    InvalidAuditWindow,

    #[error(transparent)]
    Tool(#[from] crate::tools::ToolError),

    #[error(transparent)]
    Memory(#[from] crate::memory::MemoryError),

    #[error(transparent)]
    Behavior(#[from] crate::behavior::BehaviorError),

    #[error(transparent)]
    Skill(#[from] crate::skill::SkillError),

    #[error(transparent)]
    Companion(#[from] crate::companion::CompanionError),

    #[error(transparent)]
    Moment(#[from] crate::moment::MomentError),

    #[error(transparent)]
    Mood(#[from] crate::mood::MoodError),

    #[error(transparent)]
    CheckIns(#[from] crate::proactive::ProactiveError),

    #[error(transparent)]
    Assistant(#[from] crate::assistant::AssistantError),
}

impl ConversationError {
    pub(crate) fn model_failure_kind(&self) -> Option<crate::model::gateway::ModelFailureKind> {
        match self {
            Self::Assistant(error) => Some(error.kind()),
            _ => None,
        }
    }

    pub(crate) fn model_user_message(&self) -> Option<&'static str> {
        match self {
            Self::Assistant(error) => error.user_message(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{ApprovalSummary, ClaimedApproval, InvocationOrigin};
    use crate::{
        memory::MemorySource,
        transport::{OperationId, SourceEvent, test_delivery_target, test_principal},
    };

    #[test]
    fn approval_debug_redacts_summary_arguments_and_source_sensitive_values() {
        let sentinel = "sentinel-private-memory";
        let summary = ApprovalSummary {
            id: "approval-safe-id".to_owned(),
            summary: sentinel.to_owned(),
            expires_at_unix: 123,
            status: "pending_decision".to_owned(),
        };
        let principal = test_principal("safe-user-id");
        let claim = ClaimedApproval {
            approval_id: "approval-safe-id".to_owned(),
            invocation_id: "invocation-safe-id".to_owned(),
            tool_run_id: "run-safe-id".to_owned(),
            provider_tool_call_id: "call-safe-id".to_owned(),
            tool_name: "remember_memory".to_owned(),
            tool_version: 1,
            risk: "internal_write".to_owned(),
            arguments: json!({"content": sentinel}),
            arguments_sha256: "hash-safe".to_owned(),
            idempotency_key: sentinel.to_owned(),
            origin: InvocationOrigin {
                source: SourceEvent::new(
                    principal.transport,
                    principal.external_id,
                    OperationId::new("operation-safe-id").unwrap(),
                    sentinel.as_bytes(),
                ),
                delivery_target: test_delivery_target("delivery-safe-id"),
                timezone: chrono_tz::UTC,
            },
            source: MemorySource::new(sentinel, sentinel),
            approved: true,
            execute: true,
            claim_token: Some("claim-safe-id".to_owned()),
            attempt_number: Some(1),
        };

        let debug = format!("{summary:?} {claim:?}");
        assert!(!debug.contains(sentinel));
        assert!(debug.contains("approval-safe-id"));
        assert!(debug.contains("invocation-safe-id"));
    }
}
