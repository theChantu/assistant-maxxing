use std::time::Duration;

use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::LlmSettings;

#[derive(Clone, Debug)]
pub struct LlmClient {
    settings: LlmSettings,
    http_client: Client,
}

impl LlmClient {
    pub fn new(settings: LlmSettings) -> Self {
        Self {
            settings,
            http_client: Client::new(),
        }
    }

    pub async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, LlmError> {
        let endpoint = completion_url(&self.settings.base_url)?;
        let payload = ChatCompletionRequest {
            model: &self.settings.model,
            messages: &request.messages,
        };
        let mut request_builder = self
            .http_client
            .post(endpoint)
            .timeout(Duration::from_secs(120))
            .json(&payload);

        if let Some(api_key) = &self.settings.api_key {
            request_builder = request_builder.bearer_auth(api_key);
        }

        let response = request_builder.send().await?;
        let status = response.status();
        let body = response.text().await?;

        if !status.is_success() {
            return Err(LlmError::Api {
                status,
                message: api_error_message(&body),
            });
        }

        let response: ChatCompletionResponse =
            serde_json::from_str(&body).map_err(LlmError::InvalidResponse)?;
        let message = response
            .choices
            .into_iter()
            .next()
            .ok_or(LlmError::MissingChoice)?
            .message
            .content
            .filter(|content| !content.trim().is_empty())
            .ok_or(LlmError::EmptyMessage)?;

        Ok(CompletionResponse { message })
    }
}

fn completion_url(base_url: &Url) -> Result<Url, LlmError> {
    let mut url = base_url.clone();
    let mut segments = url
        .path_segments_mut()
        .map_err(|_| LlmError::InvalidBaseUrl)?;
    segments.pop_if_empty().push("chat").push("completions");
    drop(segments);

    Ok(url)
}

fn api_error_message(body: &str) -> String {
    serde_json::from_str::<ApiErrorResponse>(body)
        .ok()
        .map(|response| response.error.message)
        .filter(|message| !message.trim().is_empty())
        .unwrap_or_else(|| {
            let message: String = body.trim().chars().take(500).collect();
            if message.is_empty() {
                "unknown API error".to_owned()
            } else {
                message
            }
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionRequest {
    pub messages: Vec<ChatMessage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionResponse {
    pub message: String,
}

#[derive(Debug, Serialize)]
struct ChatCompletionRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
}

#[derive(Debug, Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatCompletionChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatCompletionChoice {
    message: AssistantMessage,
}

#[derive(Debug, Deserialize)]
struct AssistantMessage {
    content: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiErrorResponse {
    error: ApiError,
}

#[derive(Debug, Deserialize)]
struct ApiError {
    message: String,
}

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("LLM request failed")]
    Request(#[from] reqwest::Error),

    #[error("LLM API returned {status}: {message}")]
    Api { status: StatusCode, message: String },

    #[error("LLM API returned invalid JSON")]
    InvalidResponse(#[source] serde_json::Error),

    #[error("LLM API response contained no choices")]
    MissingChoice,

    #[error("LLM API response contained no assistant message")]
    EmptyMessage,

    #[error("LLM base URL cannot be used as a hierarchical URL")]
    InvalidBaseUrl,
}

impl LlmError {
    pub(crate) fn kind(&self) -> LlmFailureKind {
        match self {
            Self::Request(error) if error.is_timeout() => LlmFailureKind::Timeout,
            Self::Request(_) => LlmFailureKind::Network,
            Self::Api { status, .. }
                if *status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() =>
            {
                LlmFailureKind::Unavailable
            }
            Self::Api { .. } => LlmFailureKind::Rejected,
            Self::InvalidResponse(_) => LlmFailureKind::InvalidResponse,
            Self::MissingChoice | Self::EmptyMessage => LlmFailureKind::EmptyResponse,
            Self::InvalidBaseUrl => LlmFailureKind::Configuration,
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
pub(crate) enum LlmFailureKind {
    Network,
    Timeout,
    Unavailable,
    Rejected,
    InvalidResponse,
    EmptyResponse,
    Configuration,
}

#[cfg(test)]
mod tests {
    use reqwest::{StatusCode, Url};
    use serde_json::json;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{bearer_token, body_json, method, path},
    };

    use crate::config::LlmSettings;

    use super::{ChatMessage, ChatRole, CompletionRequest, LlmClient, LlmError};

    #[tokio::test]
    async fn sends_chat_completion_request_and_parses_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(bearer_token("test-key"))
            .and(body_json(json!({
                "model": "test-model",
                "messages": [
                    { "role": "system", "content": "Be helpful." },
                    { "role": "user", "content": "Hello" }
                ]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "message": { "role": "assistant", "content": "Hello back" }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let response = client(&format!("{}/v1", server.uri()), Some("test-key"))
            .complete(completion_request())
            .await
            .expect("completion should succeed");

        assert_eq!(response.message, "Hello back");
    }

    #[tokio::test]
    async fn supports_trailing_slash_and_missing_api_key() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{ "message": { "content": "Local response" } }]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let response = client(&format!("{}/v1/", server.uri()), None)
            .complete(completion_request())
            .await
            .expect("completion should succeed");
        let requests = server
            .received_requests()
            .await
            .expect("requests should be available");

        assert_eq!(response.message, "Local response");
        assert!(!requests[0].headers.contains_key("authorization"));
    }

    #[tokio::test]
    async fn returns_api_error_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({
                "error": { "message": "invalid API key" }
            })))
            .mount(&server)
            .await;

        let error = client(&format!("{}/v1", server.uri()), Some("bad-key"))
            .complete(completion_request())
            .await
            .expect_err("completion should fail");

        match error {
            LlmError::Api { status, message } => {
                assert_eq!(status, StatusCode::UNAUTHORIZED);
                assert_eq!(message, "invalid API key");
            }
            error => panic!("expected API error, got {error:?}"),
        }
    }

    #[tokio::test]
    async fn rejects_invalid_json_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;

        let error = client(&server.uri(), None)
            .complete(completion_request())
            .await
            .expect_err("completion should fail");

        assert!(matches!(error, LlmError::InvalidResponse(_)));
    }

    #[tokio::test]
    async fn rejects_response_without_choices() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "choices": [] })))
            .mount(&server)
            .await;

        let error = client(&server.uri(), None)
            .complete(completion_request())
            .await
            .expect_err("completion should fail");

        assert!(matches!(error, LlmError::MissingChoice));
    }

    #[tokio::test]
    async fn rejects_empty_assistant_message() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{ "message": { "content": "   " } }]
            })))
            .mount(&server)
            .await;

        let error = client(&server.uri(), None)
            .complete(completion_request())
            .await
            .expect_err("completion should fail");

        assert!(matches!(error, LlmError::EmptyMessage));
    }

    #[test]
    fn classifies_api_failures_without_exposing_provider_messages() {
        let unavailable = LlmError::Api {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "sensitive provider details".to_owned(),
        };
        let rejected = LlmError::Api {
            status: StatusCode::UNAUTHORIZED,
            message: "invalid key".to_owned(),
        };

        assert_eq!(unavailable.kind(), super::LlmFailureKind::Unavailable);
        assert_eq!(unavailable.status(), Some(StatusCode::SERVICE_UNAVAILABLE));
        assert_eq!(rejected.kind(), super::LlmFailureKind::Rejected);
        assert_eq!(rejected.status(), Some(StatusCode::UNAUTHORIZED));
    }

    fn client(base_url: &str, api_key: Option<&str>) -> LlmClient {
        LlmClient::new(LlmSettings {
            base_url: Url::parse(base_url).expect("base URL should parse"),
            api_key: api_key.map(ToOwned::to_owned),
            model: "test-model".to_owned(),
        })
    }

    fn completion_request() -> CompletionRequest {
        CompletionRequest {
            messages: vec![
                ChatMessage {
                    role: ChatRole::System,
                    content: "Be helpful.".to_owned(),
                },
                ChatMessage {
                    role: ChatRole::User,
                    content: "Hello".to_owned(),
                },
            ],
        }
    }
}
