use thiserror::Error;

use reqwest::StatusCode;

use crate::{
    identity::UserId,
    model::{
        gateway::{ModelError, ModelFailureKind, ModelGateway, PreparedModel},
        stream::TextListener,
        types::{
            FinishReason, ImageContent, ModelMessage, ModelRequest, ModelUsage, StructuredOutput,
            ToolCall, ToolDefinition,
        },
    },
};
use crate::{
    media::{MediaError, transcribe::Heard},
    model::transcription::Audio,
};

#[derive(Clone)]
pub(crate) struct Assistant {
    model_gateway: ModelGateway,
}

impl Assistant {
    pub(crate) fn new(model_gateway: ModelGateway) -> Self {
        Self { model_gateway }
    }

    pub(crate) async fn prepare(
        &self,
        user_id: UserId,
    ) -> Result<PreparedAssistantTurn, AssistantError> {
        Ok(PreparedAssistantTurn {
            model: self.model_gateway.prepare(user_id).await?,
            cache_key: None,
        })
    }

    pub(crate) async fn prepare_alias(
        &self,
        user_id: UserId,
        alias: &str,
    ) -> Result<PreparedAssistantTurn, AssistantError> {
        Ok(PreparedAssistantTurn {
            model: self.model_gateway.prepare_alias(user_id, alias).await?,
            cache_key: None,
        })
    }

    /// Transcribes a voice note with the model the owner chose for them, and only that model.
    pub(crate) async fn transcribe_voice(
        &self,
        user_id: UserId,
        audio: Audio,
    ) -> Result<Heard, MediaError> {
        let transcription = self
            .model_gateway
            .transcribe(user_id, audio)
            .await?
            .ok_or(MediaError::NotChosen)?;
        Ok(Heard::from(&transcription))
    }

    /// Describes a photo with the model the owner lets see photos, and only that model.
    pub(crate) async fn describe_photo(
        &self,
        user_id: UserId,
        image: ImageContent,
    ) -> Result<String, MediaError> {
        let model = self
            .model_gateway
            .prepare_vision(user_id)
            .await?
            .ok_or(MediaError::NotChosen)?;
        let response = model
            .complete(crate::media::describe::request(image))
            .await?;
        crate::media::describe::description(response.text.as_deref()).ok_or(MediaError::Empty)
    }
}

#[derive(Clone)]
pub(crate) struct PreparedAssistantTurn {
    model: PreparedModel,
    /// Sent with every round of the turn; see [`crate::model::types::cache_key`].
    cache_key: Option<String>,
}

impl PreparedAssistantTurn {
    pub(crate) fn with_cache_key(mut self, key: String) -> Self {
        self.cache_key = Some(key);
        self
    }

    pub(crate) fn model_alias(&self) -> &str {
        self.model.alias()
    }

    pub(crate) fn requested_model_id(&self) -> &str {
        self.model.requested_model_id()
    }

    pub(crate) const fn context_window(&self) -> u32 {
        self.model.context_window()
    }

    pub(crate) const fn max_output_tokens(&self) -> u32 {
        self.model.max_output_tokens()
    }

    pub(crate) const fn supports_tools(&self) -> bool {
        self.model.supports_tools()
    }

    pub(crate) const fn supports_parallel_tools(&self) -> bool {
        self.model.supports_parallel_tools()
    }

    pub(crate) const fn supports_structured_output(&self) -> bool {
        self.model.supports_structured_output()
    }

    pub(crate) async fn respond(
        &self,
        messages: Vec<ModelMessage>,
        tools: Vec<ToolDefinition>,
        max_output_tokens: u32,
        on_text: Option<TextListener<'_>>,
    ) -> Result<AssistantStep, AssistantError> {
        let mut request = ModelRequest::text(messages);
        request.tools = tools;
        request.max_output_tokens = Some(max_output_tokens);
        request.cache_key = self.cache_key.clone();
        let response = match on_text {
            Some(on_text) => self.model.complete_streaming(request, on_text).await?,
            None => self.model.complete(request).await?,
        };

        Ok(AssistantStep {
            text: response.text,
            tool_calls: response.tool_calls,
            finish_reason: response.finish_reason,
            usage: response.usage,
            provider_request_id: response.provider_request_id,
            provider_model_id: response.provider_model_id,
        })
    }

    pub(crate) async fn respond_structured(
        &self,
        messages: Vec<ModelMessage>,
        structured_output: StructuredOutput,
        max_output_tokens: u32,
        temperature: f32,
    ) -> Result<AssistantStep, AssistantError> {
        let mut request = ModelRequest::text(messages);
        request.structured_output = Some(structured_output);
        request.max_output_tokens = Some(max_output_tokens);
        request.temperature = Some(temperature);
        let response = self.model.complete(request).await?;

        Ok(AssistantStep {
            text: response.text,
            tool_calls: response.tool_calls,
            finish_reason: response.finish_reason,
            usage: response.usage,
            provider_request_id: response.provider_request_id,
            provider_model_id: response.provider_model_id,
        })
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct AssistantStep {
    pub(crate) text: Option<String>,
    pub(crate) tool_calls: Vec<ToolCall>,
    pub(crate) finish_reason: FinishReason,
    pub(crate) usage: Option<ModelUsage>,
    pub(crate) provider_request_id: Option<String>,
    pub(crate) provider_model_id: Option<String>,
}

impl std::fmt::Debug for AssistantStep {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AssistantStep")
            .field("text", &self.text.as_ref().map(|_| "[REDACTED]"))
            .field("tool_call_count", &self.tool_calls.len())
            .field("finish_reason", &self.finish_reason)
            .field("usage", &self.usage)
            .field("provider_request_id", &self.provider_request_id)
            .field("provider_model_id", &self.provider_model_id)
            .finish()
    }
}

#[derive(Debug, Error)]
pub(crate) enum AssistantError {
    #[error(transparent)]
    Model(#[from] ModelError),
}

impl AssistantError {
    pub(crate) fn kind(&self) -> ModelFailureKind {
        match self {
            Self::Model(error) => error.kind(),
        }
    }

    pub(crate) fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Model(error) => error.status(),
        }
    }

    pub(crate) fn user_message(&self) -> Option<&'static str> {
        match self {
            Self::Model(error) => error.user_message(),
        }
    }
}
