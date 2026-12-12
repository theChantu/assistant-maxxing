use std::{env, sync::Arc, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::identity::UserId;

use super::{
    ProviderKind,
    catalog::{CatalogError, ModelCatalogStore},
    stream::{ChatStream, EventLines, TextListener},
    transcription::{Audio, Transcription},
    types::{
        ContentPart, FinishReason, MessageRole, ModelCapability, ModelMessage, ModelRequest,
        ModelResponse, ModelUsage, StructuredOutput, ToolCall, ToolDefinition,
    },
};

type SecretLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
const MAX_MODEL_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct ModelGateway {
    catalog: ModelCatalogStore,
    http_client: Client,
    secret_lookup: SecretLookup,
}

impl ModelGateway {
    pub(crate) fn new(catalog: ModelCatalogStore) -> Self {
        Self::with_secret_lookup(catalog, |key| env::var(key).ok())
    }

    fn with_secret_lookup(
        catalog: ModelCatalogStore,
        lookup: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            catalog,
            http_client: Client::new(),
            secret_lookup: Arc::new(lookup),
        }
    }

    #[cfg(test)]
    pub(crate) async fn complete(
        &self,
        user_id: UserId,
        request: ModelRequest,
    ) -> Result<ModelResponse, ModelError> {
        self.prepare(user_id).await?.complete(request).await
    }

    pub(crate) async fn prepare(&self, user_id: UserId) -> Result<PreparedModel, ModelError> {
        let profile = self.catalog.model_for_user(user_id).await?;

        Ok(self.prepared(user_id, profile))
    }

    pub(crate) async fn prepare_alias(
        &self,
        user_id: UserId,
        alias: &str,
    ) -> Result<PreparedModel, ModelError> {
        let profile = self.catalog.model_for_alias(user_id, alias).await?;

        Ok(self.prepared(user_id, profile))
    }

    /// The model the owner lets see their photos, while their choice can still see them. `None`
    /// means no model may: the photo goes nowhere.
    pub(crate) async fn prepare_vision(
        &self,
        user_id: UserId,
    ) -> Result<Option<PreparedModel>, ModelError> {
        let models = self.catalog.media_models(user_id).await?;

        Ok(models.vision.map(|profile| self.prepared(user_id, profile)))
    }

    /// Transcribes a voice note with the model the owner chose for them. `None` means they
    /// haven't chosen one that still can: the audio goes nowhere.
    pub(crate) async fn transcribe(
        &self,
        user_id: UserId,
        audio: Audio,
    ) -> Result<Option<Transcription>, ModelError> {
        let Some(transcriber) = self.catalog.media_models(user_id).await?.transcription else {
            return Ok(None);
        };
        let api_key = transcriber
            .provider
            .api_key(|key| (self.secret_lookup)(key))
            .await
            .map_err(|reason| ModelError::MissingCredential(reason.to_owned()))?;
        super::transcription::transcribe(&self.http_client, &transcriber, api_key.as_deref(), audio)
            .await
            .map(Some)
    }

    fn prepared(&self, user_id: UserId, profile: super::ModelProfile) -> PreparedModel {
        PreparedModel {
            profile,
            user_id,
            http_client: self.http_client.clone(),
            secret_lookup: Arc::clone(&self.secret_lookup),
        }
    }
}

#[derive(Clone)]
pub(crate) struct PreparedModel {
    profile: super::ModelProfile,
    user_id: UserId,
    http_client: Client,
    secret_lookup: SecretLookup,
}

impl PreparedModel {
    pub(crate) fn alias(&self) -> &str {
        &self.profile.alias
    }

    pub(crate) fn requested_model_id(&self) -> &str {
        &self.profile.model_id
    }

    pub(crate) const fn context_window(&self) -> u32 {
        self.profile.context_window
    }

    pub(crate) const fn max_output_tokens(&self) -> u32 {
        self.profile.max_output_tokens
    }

    pub(crate) const fn supports_tools(&self) -> bool {
        self.profile.capabilities.tools
    }

    pub(crate) const fn supports_parallel_tools(&self) -> bool {
        self.profile.capabilities.parallel_tools
    }

    pub(crate) const fn supports_structured_output(&self) -> bool {
        self.profile.capabilities.structured_output
    }

    pub(crate) async fn complete(
        &self,
        request: ModelRequest,
    ) -> Result<ModelResponse, ModelError> {
        self.complete_with(request, None).await
    }

    /// Like [`Self::complete`], but hands each piece of reply text to `on_text` as it streams in.
    /// The returned response is the same as a non-streamed one. Providers that answer with a
    /// plain JSON body instead of a stream still work; they just send no pieces.
    pub(crate) async fn complete_streaming(
        &self,
        request: ModelRequest,
        on_text: TextListener<'_>,
    ) -> Result<ModelResponse, ModelError> {
        self.complete_with(request, Some(on_text)).await
    }

    async fn complete_with(
        &self,
        request: ModelRequest,
        on_text: Option<TextListener<'_>>,
    ) -> Result<ModelResponse, ModelError> {
        let profile = &self.profile;
        if let Some(capability) = request.required_capability(profile) {
            return Err(ModelError::UnsupportedCapability(capability));
        }
        if profile.provider.kind == ProviderKind::ChatGpt {
            return super::chatgpt::complete(
                &profile.provider,
                self.user_id,
                &profile.model_id,
                &request,
                on_text,
            )
            .await;
        }
        let api_key = profile
            .provider
            .api_key(|key| (self.secret_lookup)(key))
            .await
            .map_err(|reason| ModelError::MissingCredential(reason.to_owned()))?;
        let endpoint = completion_url(&profile.provider.base_url)?;
        let mut payload = WireRequest::new(
            &profile.model_id,
            &request,
            profile.provider.kind,
            self.user_id,
        )?;
        if on_text.is_some() {
            payload.stream = true;
            payload.stream_options = Some(StreamOptions {
                include_usage: true,
            });
        }
        let mut retries = 0;
        let response = loop {
            let mut request_builder = self
                .http_client
                .post(endpoint.clone())
                .timeout(Duration::from_secs(120))
                .json(&payload);
            if let Some(api_key) = api_key.as_deref() {
                request_builder = request_builder.bearer_auth(api_key);
            }
            if profile.provider.kind == ProviderKind::OpenRouter {
                request_builder = request_builder.header("X-OpenRouter-Title", "Assistant Maxxing");
            }

            let response = request_builder.send().await?;
            let status = response.status();
            if status.is_success() {
                break response;
            }
            let retry_after = (status == StatusCode::TOO_MANY_REQUESTS)
                .then(|| retry_after(response.headers()))
                .flatten();
            match retry_after {
                Some(delay) if retries < MAX_RATE_LIMIT_RETRIES && delay <= MAX_RATE_LIMIT_WAIT => {
                    retries += 1;
                    tokio::time::sleep(delay).await;
                }
                _ => {
                    return Err(ModelError::Api {
                        status,
                        retry_after,
                    });
                }
            }
        };
        if response
            .content_length()
            .is_some_and(|length| length > MAX_MODEL_RESPONSE_BYTES as u64)
        {
            return Err(ModelError::ResponseTooLarge);
        }
        if let Some(on_text) = on_text
            && is_event_stream(response.headers())
        {
            return read_stream(response, on_text).await;
        }
        parse_response(&read_body(response).await?)
    }
}

/// A provider's whole response body, refused once it passes the size limit.
pub(super) async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>, ModelError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_MODEL_RESPONSE_BYTES as u64)
    {
        return Err(ModelError::ResponseTooLarge);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len().saturating_add(chunk.len()) > MAX_MODEL_RESPONSE_BYTES {
            return Err(ModelError::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn is_event_stream(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"))
}

async fn read_stream(
    mut response: reqwest::Response,
    on_text: TextListener<'_>,
) -> Result<ModelResponse, ModelError> {
    let mut lines = EventLines::default();
    let mut stream = ChatStream::default();
    while let Some(chunk) = response.chunk().await? {
        for data in lines.push(&chunk) {
            if let Some(text) = stream.apply(&data)? {
                on_text(&text);
            }
        }
        if stream.size() > MAX_MODEL_RESPONSE_BYTES {
            return Err(ModelError::ResponseTooLarge);
        }
    }
    if let Some(data) = lines.finish()
        && let Some(text) = stream.apply(&data)?
    {
        on_text(&text);
    }
    stream.finish()
}

/// How many times a rate-limited request is resent, and the longest wait worth sitting through.
/// Longer waits fail the turn so the owner can retry it themselves.
const MAX_RATE_LIMIT_RETRIES: u32 = 2;
const MAX_RATE_LIMIT_WAIT: Duration = Duration::from_secs(10);

/// The provider's requested wait from a `retry-after` header given in (possibly fractional)
/// seconds. HTTP dates are ignored: providers that rate limit chat send seconds.
fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let seconds = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()?;
    (seconds.is_finite() && seconds >= 0.0).then(|| Duration::from_secs_f64(seconds))
}

fn completion_url(base_url: &Url) -> Result<Url, ModelError> {
    let mut url = base_url.clone();
    let mut segments = url
        .path_segments_mut()
        .map_err(|_| ModelError::InvalidBaseUrl)?;
    segments.pop_if_empty().push("chat").push("completions");
    drop(segments);
    Ok(url)
}

#[derive(Debug, Serialize)]
struct WireRequest<'a> {
    model: &'a str,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireToolDefinition<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<WireResponseFormat<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    provider: Option<OpenRouterPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
}

#[derive(Debug, Serialize)]
struct StreamOptions {
    include_usage: bool,
}

impl<'a> WireRequest<'a> {
    fn new(
        model: &'a str,
        request: &'a ModelRequest,
        kind: ProviderKind,
        user_id: UserId,
    ) -> Result<Self, ModelError> {
        let require_parameters = !request.tools.is_empty() || request.structured_output.is_some();

        Ok(Self {
            model,
            messages: request
                .messages
                .iter()
                .map(WireMessage::try_from)
                .collect::<Result<_, _>>()?,
            tools: request.tools.iter().map(WireToolDefinition::from).collect(),
            response_format: request
                .structured_output
                .as_ref()
                .map(WireResponseFormat::from),
            max_tokens: request.max_output_tokens,
            temperature: request.temperature,
            provider: (kind == ProviderKind::OpenRouter).then_some(OpenRouterPolicy {
                allow_fallbacks: true,
                require_parameters,
                data_collection: "deny",
            }),
            user: (kind == ProviderKind::OpenRouter)
                .then(|| format!("assistant-user-{}", user_id.as_i64())),
            stream: false,
            stream_options: None,
        })
    }
}

#[derive(Debug, Serialize)]
struct OpenRouterPolicy {
    allow_fallbacks: bool,
    require_parameters: bool,
    data_collection: &'static str,
}

#[derive(Debug, Serialize)]
struct WireMessage<'a> {
    role: MessageRole,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<WireContent>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCall<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
}

impl<'a> TryFrom<&'a ModelMessage> for WireMessage<'a> {
    type Error = ModelError;

    fn try_from(message: &'a ModelMessage) -> Result<Self, Self::Error> {
        let content = match message.content.as_slice() {
            [] => None,
            [ContentPart::Text(text)] => Some(WireContent::Text(text.clone())),
            parts => Some(WireContent::Parts(
                parts
                    .iter()
                    .map(WireContentPart::try_from)
                    .collect::<Result<_, _>>()?,
            )),
        };

        Ok(Self {
            role: message.role,
            content,
            tool_calls: message.tool_calls.iter().map(WireToolCall::from).collect(),
            tool_call_id: message.tool_call_id.as_deref(),
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum WireContent {
    Text(String),
    Parts(Vec<WireContentPart>),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireContentPart {
    Text { text: String },
    ImageUrl { image_url: WireImageUrl },
}

impl TryFrom<&ContentPart> for WireContentPart {
    type Error = ModelError;

    fn try_from(part: &ContentPart) -> Result<Self, Self::Error> {
        match part {
            ContentPart::Text(text) => Ok(Self::Text { text: text.clone() }),
            ContentPart::Image(image) => {
                if !matches!(
                    image.media_type.as_str(),
                    "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                ) {
                    return Err(ModelError::InvalidImage);
                }
                let encoded = STANDARD.encode(&image.data);
                Ok(Self::ImageUrl {
                    image_url: WireImageUrl {
                        url: format!("data:{};base64,{encoded}", image.media_type),
                    },
                })
            }
        }
    }
}

#[derive(Debug, Serialize)]
struct WireImageUrl {
    url: String,
}

#[derive(Debug, Serialize)]
struct WireToolDefinition<'a> {
    r#type: &'static str,
    function: WireFunctionDefinition<'a>,
}

impl<'a> From<&'a ToolDefinition> for WireToolDefinition<'a> {
    fn from(tool: &'a ToolDefinition) -> Self {
        Self {
            r#type: "function",
            function: WireFunctionDefinition {
                name: &tool.name,
                description: &tool.description,
                parameters: &tool.parameters,
            },
        }
    }
}

#[derive(Debug, Serialize)]
struct WireFunctionDefinition<'a> {
    name: &'a str,
    description: &'a str,
    parameters: &'a Value,
}

#[derive(Debug, Serialize)]
struct WireToolCall<'a> {
    id: &'a str,
    r#type: &'static str,
    function: WireFunctionCall<'a>,
}

impl<'a> From<&'a ToolCall> for WireToolCall<'a> {
    fn from(call: &'a ToolCall) -> Self {
        Self {
            id: &call.id,
            r#type: "function",
            function: WireFunctionCall {
                name: &call.name,
                arguments: call.arguments.to_string(),
            },
        }
    }
}

#[derive(Debug, Serialize)]
struct WireFunctionCall<'a> {
    name: &'a str,
    arguments: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireResponseFormat<'a> {
    JsonSchema { json_schema: WireJsonSchema<'a> },
}

impl<'a> From<&'a StructuredOutput> for WireResponseFormat<'a> {
    fn from(output: &'a StructuredOutput) -> Self {
        Self::JsonSchema {
            json_schema: WireJsonSchema {
                name: &output.name,
                strict: output.strict,
                schema: &output.schema,
            },
        }
    }
}

#[derive(Debug, Serialize)]
struct WireJsonSchema<'a> {
    name: &'a str,
    strict: bool,
    schema: &'a Value,
}

#[derive(Debug, Deserialize)]
struct WireResponse {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    choices: Vec<WireChoice>,
    #[serde(default)]
    usage: Option<ModelUsage>,
}

#[derive(Debug, Deserialize)]
struct WireChoice {
    #[serde(default)]
    finish_reason: Option<String>,
    message: WireAssistantMessage,
}

#[derive(Debug, Deserialize)]
struct WireAssistantMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Vec<WireResponseToolCall>,
}

#[derive(Debug, Deserialize)]
struct WireResponseToolCall {
    id: String,
    function: WireResponseFunctionCall,
}

#[derive(Debug, Deserialize)]
struct WireResponseFunctionCall {
    name: String,
    arguments: String,
}

fn parse_response(body: &[u8]) -> Result<ModelResponse, ModelError> {
    let response: WireResponse =
        serde_json::from_slice(body).map_err(ModelError::InvalidResponse)?;
    let choice = response
        .choices
        .into_iter()
        .next()
        .ok_or(ModelError::MissingChoice)?;
    let text = choice
        .message
        .content
        .filter(|content| !content.trim().is_empty());
    let tool_calls = choice
        .message
        .tool_calls
        .into_iter()
        .map(|call| {
            Ok(ToolCall {
                id: call.id,
                name: call.function.name,
                arguments: serde_json::from_str(&call.function.arguments)
                    .map_err(ModelError::InvalidToolArguments)?,
            })
        })
        .collect::<Result<Vec<_>, ModelError>>()?;

    if text.is_none() && tool_calls.is_empty() {
        return Err(ModelError::EmptyResponse);
    }

    Ok(ModelResponse {
        text,
        tool_calls,
        finish_reason: FinishReason::from(choice.finish_reason.as_deref()),
        usage: response.usage,
        provider_request_id: response.id,
        provider_model_id: response.model,
    })
}

#[derive(Debug, Error)]
pub(crate) enum ModelError {
    #[error("{0}")]
    ChatGpt(&'static str),
    #[error("model catalog failed")]
    Catalog(#[from] CatalogError),

    #[error("model request failed")]
    Request(#[from] reqwest::Error),

    #[error("model API returned HTTP {status}")]
    Api {
        status: StatusCode,
        /// How long the provider asked us to wait, when it rate limited the request.
        retry_after: Option<Duration>,
    },

    #[error("model API returned invalid JSON")]
    InvalidResponse(#[source] serde_json::Error),

    #[error("model API stream ended early or reported an error")]
    StreamFailed,

    #[error("model API response exceeded the size limit")]
    ResponseTooLarge,

    #[error("model API returned invalid tool arguments")]
    InvalidToolArguments(#[source] serde_json::Error),

    #[error("model API response contained no choices")]
    MissingChoice,

    #[error("model API response contained no content or tool calls")]
    EmptyResponse,

    #[error("selected model does not support {0:?}")]
    UnsupportedCapability(ModelCapability),

    #[error("{0}")]
    MissingCredential(String),

    #[error("model provider base URL is invalid")]
    InvalidBaseUrl,

    #[error("image content is invalid or unsupported")]
    InvalidImage,
}

impl ModelError {
    /// A safe, static explanation the user can act on, when the provider supplied one.
    pub(crate) fn user_message(&self) -> Option<&'static str> {
        match self {
            Self::ChatGpt(message) => Some(message),
            _ => None,
        }
    }

    pub(crate) fn kind(&self) -> ModelFailureKind {
        match self {
            Self::Request(error) if error.is_timeout() => ModelFailureKind::Timeout,
            Self::Request(_) => ModelFailureKind::Network,
            Self::ChatGpt(_) | Self::StreamFailed => ModelFailureKind::Unavailable,
            Self::Api {
                status: StatusCode::TOO_MANY_REQUESTS,
                ..
            } => ModelFailureKind::RateLimited,
            Self::Api { status, .. }
                if matches!(*status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_EARLY)
                    || status.is_server_error() =>
            {
                ModelFailureKind::Unavailable
            }
            Self::Api {
                status: StatusCode::NOT_FOUND,
                ..
            } => ModelFailureKind::ModelUnavailable,
            Self::Api { .. } => ModelFailureKind::Rejected,
            Self::InvalidResponse(_) | Self::InvalidToolArguments(_) | Self::ResponseTooLarge => {
                ModelFailureKind::InvalidResponse
            }
            Self::MissingChoice | Self::EmptyResponse => ModelFailureKind::EmptyResponse,
            Self::UnsupportedCapability(_) => ModelFailureKind::UnsupportedCapability,
            Self::Catalog(CatalogError::ModelUnavailable) => ModelFailureKind::ModelUnavailable,
            Self::Catalog(_)
            | Self::MissingCredential(_)
            | Self::InvalidBaseUrl
            | Self::InvalidImage => ModelFailureKind::Configuration,
        }
    }

    pub(crate) fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Api { status, .. } => Some(*status),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelFailureKind {
    Network,
    Timeout,
    Unavailable,
    RateLimited,
    Rejected,
    InvalidResponse,
    EmptyResponse,
    UnsupportedCapability,
    ModelUnavailable,
    Configuration,
}

impl ModelFailureKind {
    /// Failures worth retrying later without changing anything.
    pub(crate) const fn is_transient(self) -> bool {
        matches!(
            self,
            Self::Network | Self::Timeout | Self::Unavailable | Self::RateLimited
        )
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Timeout => "timeout",
            Self::Unavailable => "unavailable",
            Self::RateLimited => "rate_limited",
            Self::Rejected => "rejected",
            Self::InvalidResponse => "invalid_response",
            Self::EmptyResponse => "empty_response",
            Self::UnsupportedCapability => "unsupported_capability",
            Self::ModelUnavailable => "model_unavailable",
            Self::Configuration => "configuration",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use chrono::{TimeZone, Utc};
    use reqwest::Url;
    use serde_json::json;
    use sqlx::sqlite::SqliteConnectOptions;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, body_partial_json, header, method, path},
    };

    use crate::{
        config::InitialModelSettings,
        identity::IdentityStore,
        model::{ModelCapabilities, NewModelProfile, NewProvider, ProviderKind},
        storage::connect_with_options,
        transport::test_principal,
    };

    use std::time::Duration;

    use super::{
        ContentPart, MAX_MODEL_RESPONSE_BYTES, MessageRole, ModelError, ModelFailureKind,
        ModelGateway, ModelMessage, ModelRequest,
    };
    use crate::model::{
        catalog::{CatalogError, ModelCatalogStore},
        types::{ImageContent, ToolDefinition},
    };

    #[tokio::test]
    async fn sends_local_text_request_and_parses_usage() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "Be helpful."},
                    {"role": "user", "content": "Hello"}
                ]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "request-1",
                "model": "local-model",
                "choices": [{"finish_reason": "stop", "message": {"content": "Hello back"}}],
                "usage": {
                    "prompt_tokens": 5,
                    "completion_tokens": 2,
                    "total_tokens": 7,
                    "prompt_tokens_details": {"cached_tokens": 3}
                }
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, gateway, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;

        let response = gateway
            .complete(user_id, text_request())
            .await
            .expect("completion should succeed");

        assert_eq!(response.text.as_deref(), Some("Hello back"));
        let usage = response.usage.expect("usage should exist");
        assert_eq!(usage.total_tokens, 7);
        assert_eq!(usage.cached_prompt_tokens, Some(3));
    }

    #[tokio::test]
    async fn streams_text_pieces_and_returns_the_same_response() {
        let server = MockServer::start().await;
        let events = [
            json!({"id":"request-1","model":"local-model","choices":[{"delta":{"content":"Hello"}}]}),
            json!({"choices":[{"delta":{"content":" back"},"finish_reason":"stop"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2,"total_tokens":7}}),
        ]
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>()
            + "data: [DONE]\n\n";
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_partial_json(
                json!({"stream": true, "stream_options": {"include_usage": true}}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_raw(events, "text/event-stream"))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, gateway, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        let pieces = std::sync::Mutex::new(Vec::new());
        let listener = |text: &str| pieces.lock().unwrap().push(text.to_owned());

        let response = gateway
            .prepare(user_id)
            .await
            .unwrap()
            .complete_streaming(text_request(), &listener)
            .await
            .expect("streamed completion should succeed");

        assert_eq!(*pieces.lock().unwrap(), ["Hello", " back"]);
        assert_eq!(response.text.as_deref(), Some("Hello back"));
        assert_eq!(response.usage.unwrap().total_tokens, 7);
        assert_eq!(response.provider_request_id.as_deref(), Some("request-1"));
    }

    #[tokio::test]
    async fn a_provider_that_ignores_streaming_still_answers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "Whole reply"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, gateway, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        let listener = |_: &str| panic!("no pieces expected");

        let response = gateway
            .prepare(user_id)
            .await
            .unwrap()
            .complete_streaming(text_request(), &listener)
            .await
            .unwrap();

        assert_eq!(response.text.as_deref(), Some("Whole reply"));
    }

    #[tokio::test]
    async fn rejects_oversized_provider_responses_before_parsing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![
                b'x';
                MAX_MODEL_RESPONSE_BYTES
                    + 1
            ]))
            .mount(&server)
            .await;
        let (_directory, gateway, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;

        let error = gateway
            .complete(user_id, text_request())
            .await
            .expect_err("oversized responses must be rejected");

        assert!(matches!(error, ModelError::ResponseTooLarge));
    }

    #[tokio::test]
    async fn applies_openrouter_privacy_and_identity_policy() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("authorization", "Bearer router-key"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "Be helpful."},
                    {"role": "user", "content": "Hello"}
                ],
                "provider": {
                    "allow_fallbacks": true,
                    "require_parameters": false,
                    "data_collection": "deny"
                },
                "user": "assistant-user-1"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "Hi"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, gateway, user_id, _pool) =
            gateway(&server, ProviderKind::OpenRouter, true).await;

        gateway
            .complete(user_id, text_request())
            .await
            .expect("completion should succeed");
    }

    #[tokio::test]
    async fn routes_each_user_to_their_selected_model_without_fallback() {
        let default_server = MockServer::start().await;
        let alternate_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "Be helpful."},
                    {"role": "user", "content": "Hello"}
                ]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "Default"}}]
            })))
            .expect(2)
            .mount(&default_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "alternate-model",
                "messages": [
                    {"role": "system", "content": "Be helpful."},
                    {"role": "user", "content": "Hello"}
                ]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "Alternate"}}]
            })))
            .expect(1)
            .mount(&alternate_server)
            .await;
        let (_directory, gateway, admin_id, pool) =
            gateway(&default_server, ProviderKind::OpenAiCompatible, false).await;
        let prepared = gateway.prepare(admin_id).await.unwrap();
        let identities = IdentityStore::new(pool.clone());
        let invite = identities
            .create_invite(admin_id, timestamp())
            .await
            .unwrap();
        let member = identities
            .redeem_invite(
                &test_principal("2"),
                &invite.token,
                chrono_tz::UTC,
                timestamp(),
            )
            .await
            .unwrap();
        let catalog = ModelCatalogStore::new(pool);
        let provider = NewProvider::new(
            "alternate",
            ProviderKind::OpenAiCompatible,
            Url::parse(&format!("{}/v1", alternate_server.uri())).unwrap(),
            None,
        )
        .unwrap();
        catalog
            .add_provider(admin_id, &provider, timestamp())
            .await
            .unwrap();
        let model = NewModelProfile::new(
            "alternate",
            "alternate",
            "alternate-model",
            ModelCapabilities::default(),
            8_192,
            2_048,
        )
        .unwrap();
        catalog
            .add_model(admin_id, &model, timestamp())
            .await
            .unwrap();
        catalog
            .select_model(admin_id, "alternate", timestamp())
            .await
            .unwrap();

        let pinned = prepared.complete(text_request()).await.unwrap();
        let selected = gateway.complete(admin_id, text_request()).await.unwrap();
        let default = gateway.complete(member.id, text_request()).await.unwrap();
        catalog
            .disable_model(admin_id, "alternate", timestamp())
            .await
            .unwrap();
        let unavailable = gateway
            .complete(admin_id, text_request())
            .await
            .expect_err("disabled explicit selection should not fall back");

        assert_eq!(pinned.text.as_deref(), Some("Default"));
        assert_eq!(selected.text.as_deref(), Some("Alternate"));
        assert_eq!(default.text.as_deref(), Some("Default"));
        assert!(matches!(
            unavailable,
            ModelError::Catalog(CatalogError::ModelUnavailable)
        ));
        assert_eq!(default_server.received_requests().await.unwrap().len(), 2);
        assert_eq!(alternate_server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_photo_goes_only_to_the_model_its_owner_chose() {
        let chat_server = MockServer::start().await;
        let vision_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_partial_json(json!({"model": "eyes-model", "max_tokens": 300})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": " A dog\non a beach. "}}]
            })))
            .expect(1)
            .mount(&vision_server)
            .await;
        let (_directory, gateway, owner, pool) =
            gateway(&chat_server, ProviderKind::OpenAiCompatible, false).await;
        let catalog = ModelCatalogStore::new(pool);
        let provider = NewProvider::new(
            "vision",
            ProviderKind::OpenAiCompatible,
            Url::parse(&format!("{}/v1", vision_server.uri())).unwrap(),
            None,
        )
        .unwrap();
        catalog
            .add_provider(owner, &provider, timestamp())
            .await
            .unwrap();
        let seeing = ModelCapabilities {
            vision: true,
            ..ModelCapabilities::default()
        };
        let model =
            NewModelProfile::new("eyes", "vision", "eyes-model", seeing, 8_192, 2_048).unwrap();
        catalog.add_model(owner, &model, timestamp()).await.unwrap();
        let assistant = crate::assistant::Assistant::new(gateway);
        let photo = || ImageContent {
            media_type: "image/jpeg".to_owned(),
            data: vec![0xFF, 0xD8, 0xFF],
        };

        let unchosen = assistant
            .describe_photo(owner, photo())
            .await
            .expect_err("no model may see photos until one is chosen");
        catalog
            .set_vision_model(owner, Some("eyes"), timestamp())
            .await
            .unwrap();
        let described = assistant.describe_photo(owner, photo()).await.unwrap();

        assert!(matches!(unchosen, crate::media::MediaError::NotChosen));
        assert_eq!(described, "A dog on a beach.");
        assert!(chat_server.received_requests().await.unwrap().is_empty());
        let sent = vision_server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&sent[0].body).unwrap();
        assert_eq!(
            body["messages"][1]["content"][0]["image_url"]["url"],
            "data:image/jpeg;base64,/9j/"
        );
    }

    #[tokio::test]
    async fn a_voice_note_goes_only_to_the_transcriber_its_owner_chose() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "text": " Remind me to call mum at 6. ",
                "segments": [
                    {"avg_logprob": -0.2, "no_speech_prob": 0.01, "compression_ratio": 1.2},
                    {"avg_logprob": -1.5, "no_speech_prob": 0.02, "compression_ratio": 1.1}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, gateway, owner, pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        let catalog = ModelCatalogStore::new(pool);
        let assistant = crate::assistant::Assistant::new(gateway);
        let voice = || crate::model::transcription::Audio {
            file_name: "voice.ogg".to_owned(),
            media_type: "audio/ogg".to_owned(),
            data: b"OggS-voice".to_vec(),
        };

        let unchosen = assistant
            .transcribe_voice(owner, voice())
            .await
            .expect_err("no model may hear voice notes until one is chosen");
        assert!(server.received_requests().await.unwrap().is_empty());
        catalog
            .set_transcription_model(
                owner,
                Some(("default", "whisper-large-v3-turbo")),
                timestamp(),
            )
            .await
            .unwrap();
        let heard = assistant.transcribe_voice(owner, voice()).await.unwrap();

        assert!(matches!(unchosen, crate::media::MediaError::NotChosen));
        assert_eq!(heard.text, "Remind me to call mum at 6.");
        assert!(heard.uncertain, "the second segment is low confidence");
        let sent = server.received_requests().await.unwrap();
        let body = String::from_utf8_lossy(&sent[0].body);
        assert!(
            sent[0].headers["content-type"]
                .to_str()
                .unwrap()
                .starts_with("multipart/form-data")
        );
        for part in [
            "name=\"model\"\r\n\r\nwhisper-large-v3-turbo",
            "name=\"response_format\"\r\n\r\nverbose_json",
            "filename=\"voice.ogg\"",
            "Content-Type: audio/ogg",
            "OggS-voice",
        ] {
            assert!(body.contains(part), "{part} missing from the request");
        }
    }

    #[tokio::test]
    async fn rejects_unsupported_image_without_request() {
        let server = MockServer::start().await;
        let (_directory, gateway, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        let request = ModelRequest::text(vec![ModelMessage {
            role: MessageRole::User,
            content: vec![ContentPart::Image(ImageContent {
                media_type: "image/png".to_owned(),
                data: vec![1, 2, 3],
            })],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }]);

        let error = gateway
            .complete(user_id, request)
            .await
            .expect_err("vision should be rejected");

        assert!(matches!(error, ModelError::UnsupportedCapability(_)));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn normalizes_tool_calls() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "content": null,
                        "tool_calls": [{
                            "id": "call-1",
                            "type": "function",
                            "function": {
                                "name": "search_web",
                                "arguments": "{\"query\":\"rust\"}"
                            }
                        }]
                    }
                }]
            })))
            .mount(&server)
            .await;
        let (_directory, gateway, user_id, pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        sqlx::query("UPDATE model_profiles SET supports_tools = 1")
            .execute(&pool)
            .await
            .unwrap();
        let mut request = text_request();
        request.tools.push(ToolDefinition {
            name: "search_web".to_owned(),
            description: "Search the web".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"query": {"type": "string"}},
                "required": ["query"]
            }),
        });

        let response = gateway.complete(user_id, request).await.unwrap();

        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].name, "search_web");
        assert_eq!(response.tool_calls[0].arguments, json!({"query": "rust"}));
    }

    #[tokio::test]
    async fn encodes_image_as_data_url() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "An image"}}]
            })))
            .mount(&server)
            .await;
        let (_directory, gateway, user_id, pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        sqlx::query("UPDATE model_profiles SET supports_vision = 1")
            .execute(&pool)
            .await
            .unwrap();
        let request = ModelRequest::text(vec![ModelMessage {
            role: MessageRole::User,
            content: vec![
                ContentPart::Text("Describe this".to_owned()),
                ContentPart::Image(ImageContent {
                    media_type: "image/png".to_owned(),
                    data: vec![1, 2, 3],
                }),
            ],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }]);

        gateway.complete(user_id, request).await.unwrap();
        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();

        assert_eq!(
            body.pointer("/messages/0/content/1/image_url/url")
                .and_then(serde_json::Value::as_str),
            Some("data:image/png;base64,AQID")
        );
    }

    #[tokio::test]
    async fn does_not_expose_provider_error_body_or_retry() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("sensitive provider body"))
            .expect(1)
            .mount(&server)
            .await;
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_lookup = Arc::clone(&calls);
        let (_directory, mut gateway, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        gateway.secret_lookup = Arc::new(move |_| {
            calls_for_lookup.fetch_add(1, Ordering::Relaxed);
            None
        });

        let error = gateway
            .complete(user_id, text_request())
            .await
            .expect_err("request should fail");
        let display = error.to_string();

        assert!(!display.contains("sensitive provider body"));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn waits_out_a_short_rate_limit_and_resends() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0.01"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "Hi"}}]
            })))
            .mount(&server)
            .await;
        let (_directory, gateway, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;

        gateway
            .complete(user_id, text_request())
            .await
            .expect("the resent request should succeed");
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_long_or_repeated_rate_limit_fails_as_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "60"))
            .mount(&server)
            .await;
        let (_directory, limited, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        let started = std::time::Instant::now();
        let error = limited
            .complete(user_id, text_request())
            .await
            .expect_err("a long wait should not be sat through");
        assert_eq!(error.kind(), ModelFailureKind::RateLimited);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "0"))
            .mount(&server)
            .await;
        let (_directory, repeated, user_id, _pool) =
            gateway(&server, ProviderKind::OpenAiCompatible, false).await;
        let error = repeated
            .complete(user_id, text_request())
            .await
            .expect_err("repeated rate limits should give up");
        assert_eq!(error.kind(), ModelFailureKind::RateLimited);
        assert_eq!(server.received_requests().await.unwrap().len(), 3);
    }

    #[test]
    fn reads_retry_after_seconds_only() {
        let header = |value: &str| {
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(reqwest::header::RETRY_AFTER, value.parse().unwrap());
            super::retry_after(&headers)
        };
        assert_eq!(header("2"), Some(Duration::from_secs(2)));
        assert_eq!(header(" 0.5 "), Some(Duration::from_millis(500)));
        assert_eq!(header("Wed, 21 Oct 2015 07:28:00 GMT"), None);
        assert_eq!(header("-1"), None);
        assert_eq!(super::retry_after(&reqwest::header::HeaderMap::new()), None);
    }

    async fn gateway(
        server: &MockServer,
        kind: ProviderKind,
        with_key: bool,
    ) -> (
        tempfile::TempDir,
        ModelGateway,
        crate::identity::UserId,
        sqlx::SqlitePool,
    ) {
        let directory = crate::test_folders::tempdir().expect("temp directory should be created");
        let path = directory.path().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("1"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let settings = InitialModelSettings {
            provider_kind: ProviderKind::OpenAiCompatible,
            base_url: Url::parse(&format!("{}/v1", server.uri())).unwrap(),
            api_key_env: with_key.then(|| "LLM_API_KEY".to_owned()),
            model: "local-model".to_owned(),
            context_window: 8_192,
            max_output_tokens: 2_048,
            capabilities: ModelCapabilities::default(),
        };
        let catalog = ModelCatalogStore::new(pool.clone());
        catalog
            .initialize(Some(&settings), timestamp())
            .await
            .unwrap();
        if kind == ProviderKind::OpenRouter {
            sqlx::query("UPDATE model_providers SET kind = 'openrouter'")
                .execute(&pool)
                .await
                .unwrap();
        }
        let gateway = ModelGateway::with_secret_lookup(catalog, move |key| {
            (with_key && key == "LLM_API_KEY").then(|| "router-key".to_owned())
        });

        (directory, gateway, user.id, pool)
    }

    fn text_request() -> ModelRequest {
        ModelRequest::text(vec![
            ModelMessage::text(MessageRole::System, "Be helpful."),
            ModelMessage::text(MessageRole::User, "Hello"),
        ])
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).single().unwrap()
    }
}
