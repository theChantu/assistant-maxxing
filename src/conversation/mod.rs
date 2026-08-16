pub(crate) mod context;
pub(crate) mod service;
pub(crate) mod store;

use crate::{
    model::types::ToolCall,
    transport::{DeliveryTarget, ExternalId, SourceEvent, Transport},
};
use serde::Serialize;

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

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContextMessage {
    pub(crate) role: ConversationRole,
    pub(crate) content: Option<String>,
    pub(crate) tool_calls: Vec<ToolCall>,
    pub(crate) tool_call_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StoredInbound {
    pub(crate) conversation_id: String,
    pub(crate) message_id: String,
    pub(crate) existing_response: Option<String>,
    pub(crate) existing_attempt_status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TurnResult {
    pub(crate) text: String,
    pub(crate) reused: bool,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConversationSummary {
    pub(crate) id: String,
    pub(crate) status: ConversationStatus,
    pub(crate) message_count: u32,
    pub(crate) preview: Option<String>,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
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
}

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug)]
pub(crate) struct ToolRunOutcome {
    pub(crate) tool_run_id: String,
    pub(crate) provider_tool_call_id: String,
    pub(crate) result_json: String,
    pub(crate) failure_kind: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApprovalSummary {
    pub(crate) id: String,
    pub(crate) summary: String,
    pub(crate) expires_at_unix: i64,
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

#[derive(Clone, Debug)]
pub(crate) struct ClaimedApproval {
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
    pub(crate) approved: bool,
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

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ConversationExport {
    pub(crate) conversations: Vec<ExportedConversation>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ExportedConversation {
    pub(crate) id: String,
    pub(crate) status: ConversationStatus,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) messages: Vec<ExportedMessage>,
    pub(crate) invocations: Vec<ExportedInvocation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ExportedMessage {
    pub(crate) id: String,
    pub(crate) sequence: u32,
    pub(crate) role: ConversationRole,
    pub(crate) content: Option<String>,
    pub(crate) created_at_unix: i64,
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
    Database(#[from] sqlx::Error),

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

    #[error("the model exceeded the tool execution limits")]
    ToolLimitExceeded,

    #[error("the model returned an invalid tool call sequence")]
    InvalidToolCall,

    #[error("the approval is unavailable or was already decided")]
    ApprovalUnavailable,

    #[error(transparent)]
    Tool(#[from] crate::tools::ToolError),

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

    pub(crate) fn http_status(&self) -> Option<reqwest::StatusCode> {
        match self {
            Self::Assistant(error) => error.status(),
            _ => None,
        }
    }
}
