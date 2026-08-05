use thiserror::Error;

use reqwest::StatusCode;

use crate::llm::{ChatMessage, ChatRole, CompletionRequest, LlmClient, LlmError, LlmFailureKind};

const SYSTEM_PROMPT: &str = "You are a helpful personal assistant. Respond clearly and concisely.";

#[derive(Clone, Debug)]
pub(crate) struct Assistant {
    llm_client: LlmClient,
}

impl Assistant {
    pub(crate) fn new(llm_client: LlmClient) -> Self {
        Self { llm_client }
    }

    pub(crate) async fn respond(&self, input: &str) -> Result<String, AssistantError> {
        let response = self.llm_client.complete(completion_request(input)).await?;

        Ok(response.message)
    }
}

fn completion_request(input: &str) -> CompletionRequest {
    CompletionRequest {
        messages: vec![
            ChatMessage {
                role: ChatRole::System,
                content: SYSTEM_PROMPT.to_owned(),
            },
            ChatMessage {
                role: ChatRole::User,
                content: input.to_owned(),
            },
        ],
    }
}

#[derive(Debug, Error)]
pub(crate) enum AssistantError {
    #[error(transparent)]
    Llm(#[from] LlmError),
}

impl AssistantError {
    pub(crate) fn kind(&self) -> LlmFailureKind {
        match self {
            Self::Llm(error) => error.kind(),
        }
    }

    pub(crate) fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Llm(error) => error.status(),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::llm::{ChatMessage, ChatRole};

    use super::{SYSTEM_PROMPT, completion_request};

    #[test]
    fn builds_system_and_user_messages() {
        let request = completion_request("Hello");

        assert_eq!(
            request.messages,
            vec![
                ChatMessage {
                    role: ChatRole::System,
                    content: SYSTEM_PROMPT.to_owned(),
                },
                ChatMessage {
                    role: ChatRole::User,
                    content: "Hello".to_owned(),
                },
            ]
        );
    }
}
