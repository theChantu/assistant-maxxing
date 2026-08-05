pub(crate) mod context;
pub(crate) mod service;
pub(crate) mod store;

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ConversationRole {
    User,
    Assistant,
}

impl TryFrom<&str> for ConversationRole {
    type Error = ConversationError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "user" => Ok(Self::User),
            "assistant" => Ok(Self::Assistant),
            _ => Err(ConversationError::InvalidStoredValue("message role")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContextMessage {
    pub(crate) role: ConversationRole,
    pub(crate) content: String,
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
pub(crate) struct InvocationSuccess<'a> {
    pub(crate) text: &'a str,
    pub(crate) actual_provider_model_id: Option<&'a str>,
    pub(crate) provider_request_id: Option<&'a str>,
    pub(crate) finish_reason: &'static str,
    pub(crate) prompt_tokens: Option<u64>,
    pub(crate) completion_tokens: Option<u64>,
    pub(crate) total_tokens: Option<u64>,
    pub(crate) provider_cost: Option<f64>,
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
    pub(crate) content: String,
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
