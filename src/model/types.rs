use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ModelCapabilities, ModelProfile};

#[derive(Clone, PartialEq)]
pub(crate) struct ModelRequest {
    pub(crate) messages: Vec<ModelMessage>,
    pub(crate) tools: Vec<ToolDefinition>,
    pub(crate) structured_output: Option<StructuredOutput>,
    pub(crate) max_output_tokens: Option<u32>,
    pub(crate) temperature: Option<f32>,
    /// Groups requests that share a long prompt prefix, so a provider that caches prefixes can
    /// reuse its work. Opaque: see [`cache_key`].
    pub(crate) cache_key: Option<String>,
}

/// An opaque prompt-cache key for requests in one `scope`, such as a conversation. It is a hash,
/// so the provider learns nothing about the owner from it.
pub(crate) fn cache_key(scope: &str, user_id: crate::identity::UserId, id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{scope}:{}:{id}", user_id.as_i64()));
    digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl std::fmt::Debug for ModelRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelRequest")
            .field("message_count", &self.messages.len())
            .field("tool_count", &self.tools.len())
            .field("structured_output", &self.structured_output)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("temperature", &self.temperature)
            .finish()
    }
}

impl ModelRequest {
    pub(crate) fn text(messages: Vec<ModelMessage>) -> Self {
        Self {
            messages,
            tools: Vec::new(),
            structured_output: None,
            max_output_tokens: None,
            temperature: None,
            cache_key: None,
        }
    }

    pub(crate) fn required_capability(&self, profile: &ModelProfile) -> Option<ModelCapability> {
        let has_image = self
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .any(|part| matches!(part, ContentPart::Image(_)));

        if has_image && !profile.capabilities.vision {
            return Some(ModelCapability::Vision);
        }
        if !self.tools.is_empty() && !profile.capabilities.tools {
            return Some(ModelCapability::Tools);
        }
        if self.structured_output.is_some() && !profile.capabilities.structured_output {
            return Some(ModelCapability::StructuredOutput);
        }
        None
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct ModelMessage {
    pub(crate) role: MessageRole,
    pub(crate) content: Vec<ContentPart>,
    pub(crate) tool_calls: Vec<ToolCall>,
    pub(crate) tool_call_id: Option<String>,
}

impl std::fmt::Debug for ModelMessage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelMessage")
            .field("role", &self.role)
            .field("content", &"[REDACTED]")
            .field("tool_call_count", &self.tool_calls.len())
            .field("tool_call_id", &self.tool_call_id)
            .finish()
    }
}

impl ModelMessage {
    pub(crate) fn text(role: MessageRole, content: impl Into<String>) -> Self {
        Self {
            role,
            content: vec![ContentPart::Text(content.into())],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub(crate) fn assistant(text: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: MessageRole::Assistant,
            content: text.into_iter().map(ContentPart::Text).collect(),
            tool_calls,
            tool_call_id: None,
        }
    }

    pub(crate) fn tool(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: MessageRole::Tool,
            content: vec![ContentPart::Text(content.into())],
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.into()),
        }
    }
}

#[derive(Clone, PartialEq)]
pub(crate) enum ContentPart {
    Text(String),
    #[allow(dead_code, reason = "Telegram image ingestion is a later milestone")]
    Image(ImageContent),
}

impl std::fmt::Debug for ContentPart {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(_) => formatter.write_str("Text([REDACTED])"),
            Self::Image(image) => formatter
                .debug_struct("Image")
                .field("media_type", &image.media_type)
                .field("data", &"[REDACTED]")
                .finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ImageContent {
    pub(crate) media_type: String,
    pub(crate) data: Vec<u8>,
}

impl std::fmt::Debug for ImageContent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ImageContent")
            .field("media_type", &self.media_type)
            .field("data", &"[REDACTED]")
            .field("size_bytes", &self.data.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolDefinition {
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) parameters: Value,
}

#[derive(Clone, PartialEq)]
pub(crate) struct ToolCall {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) arguments: Value,
}

impl std::fmt::Debug for ToolCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolCall")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("arguments", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StructuredOutput {
    pub(crate) name: String,
    pub(crate) schema: Value,
    pub(crate) strict: bool,
}

#[derive(Clone, PartialEq)]
pub(crate) struct ModelResponse {
    pub(crate) text: Option<String>,
    pub(crate) tool_calls: Vec<ToolCall>,
    pub(crate) finish_reason: FinishReason,
    pub(crate) usage: Option<ModelUsage>,
    pub(crate) provider_request_id: Option<String>,
    pub(crate) provider_model_id: Option<String>,
}

impl std::fmt::Debug for ModelResponse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelResponse")
            .field("text", &self.text.as_ref().map(|_| "[REDACTED]"))
            .field("tool_call_count", &self.tool_calls.len())
            .field("finish_reason", &self.finish_reason)
            .field("usage", &self.usage)
            .field("provider_request_id", &self.provider_request_id)
            .field("provider_model_id", &self.provider_model_id)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FinishReason {
    Stop,
    ToolCalls,
    Length,
    ContentFilter,
    Error,
    Other,
}

impl FinishReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::ToolCalls => "tool_calls",
            Self::Length => "length",
            Self::ContentFilter => "content_filter",
            Self::Error => "error",
            Self::Other => "other",
        }
    }
}

impl From<Option<&str>> for FinishReason {
    fn from(value: Option<&str>) -> Self {
        match value {
            Some("stop") => Self::Stop,
            Some("tool_calls") => Self::ToolCalls,
            Some("length") => Self::Length,
            Some("content_filter") => Self::ContentFilter,
            Some("error") => Self::Error,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub(crate) struct ModelUsage {
    pub(crate) prompt_tokens: u64,
    pub(crate) completion_tokens: u64,
    pub(crate) total_tokens: u64,
    #[serde(default)]
    pub(crate) cost: Option<f64>,
    /// Prompt tokens served from the provider's prompt cache, when it says.
    #[serde(
        default,
        rename = "prompt_tokens_details",
        deserialize_with = "cached_tokens"
    )]
    pub(crate) cached_prompt_tokens: Option<u64>,
}

/// Reads `cached_tokens` out of OpenAI-compatible `prompt_tokens_details`.
fn cached_tokens<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    struct Details {
        cached_tokens: Option<u64>,
    }
    Ok(Option::<Details>::deserialize(deserializer)?.and_then(|details| details.cached_tokens))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelCapability {
    Tools,
    Vision,
    StructuredOutput,
}

impl From<ModelCapabilities> for Vec<&'static str> {
    fn from(capabilities: ModelCapabilities) -> Self {
        capabilities.names()
    }
}

#[cfg(test)]
mod tests {
    use reqwest::Url;

    use super::{
        ContentPart, ImageContent, MessageRole, ModelCapability, ModelMessage, ModelRequest,
    };
    use crate::model::{ModelCapabilities, ModelProfile, ModelProvider, ProviderKind};

    #[test]
    fn identifies_missing_request_capability() {
        let request = ModelRequest::text(vec![ModelMessage {
            role: MessageRole::User,
            content: vec![ContentPart::Image(ImageContent {
                media_type: "image/png".to_owned(),
                data: vec![1, 2, 3],
            })],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }]);
        let profile = ModelProfile {
            alias: "text".to_owned(),
            provider: ModelProvider {
                credential_id: None,
                name: "local".to_owned(),
                kind: ProviderKind::OpenAiCompatible,
                base_url: Url::parse("http://localhost:11434/v1").unwrap(),
                api_key_env: None,
                enabled: true,
            },
            model_id: "model".to_owned(),
            capabilities: ModelCapabilities::default(),
            context_window: 8_192,
            max_output_tokens: 2_048,
            enabled: true,
        };

        assert_eq!(
            request.required_capability(&profile),
            Some(ModelCapability::Vision)
        );
    }

    #[test]
    fn request_and_response_debug_redact_content() {
        let request = ModelRequest::text(vec![ModelMessage::text(
            MessageRole::User,
            "private source content",
        )]);
        let response = super::ModelResponse {
            text: Some("private response content".to_owned()),
            tool_calls: Vec::new(),
            finish_reason: super::FinishReason::Stop,
            usage: None,
            provider_request_id: None,
            provider_model_id: None,
        };

        assert!(!format!("{request:?}").contains("private source content"));
        assert!(!format!("{:?}", request.messages[0]).contains("private source content"));
        assert!(!format!("{response:?}").contains("private response content"));
    }
}

#[cfg(test)]
mod cache_key_tests {
    use super::cache_key;
    use crate::identity::UserId;

    #[test]
    fn a_cache_key_is_stable_per_scope_and_reveals_nothing() {
        let owner = UserId::from_i64(42);
        let key = cache_key("conversation", owner, "conversation-1");
        assert_eq!(key, cache_key("conversation", owner, "conversation-1"));
        assert_ne!(key, cache_key("conversation", owner, "conversation-2"));
        assert_ne!(
            key,
            cache_key("conversation", UserId::from_i64(43), "conversation-1")
        );
        assert_ne!(key, cache_key("checkin", owner, "conversation-1"));
        assert_eq!(key.len(), 32);
        assert!(key.chars().all(|character| character.is_ascii_hexdigit()));
    }
}
