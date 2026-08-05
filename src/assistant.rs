use thiserror::Error;

use reqwest::StatusCode;

use crate::{
    identity::UserId,
    model::{
        gateway::{ModelError, ModelFailureKind, ModelGateway},
        types::{MessageRole, ModelMessage, ModelRequest},
    },
};

const SYSTEM_PROMPT: &str = "You are a helpful personal assistant. Respond clearly and concisely.";

#[derive(Clone)]
pub(crate) struct Assistant {
    model_gateway: ModelGateway,
}

impl Assistant {
    pub(crate) fn new(model_gateway: ModelGateway) -> Self {
        Self { model_gateway }
    }

    pub(crate) async fn respond(
        &self,
        user_id: UserId,
        input: &str,
    ) -> Result<String, AssistantError> {
        let response = self
            .model_gateway
            .complete(user_id, completion_request(input))
            .await?;

        response.text.ok_or(AssistantError::MissingText)
    }
}

fn completion_request(input: &str) -> ModelRequest {
    ModelRequest::text(vec![
        ModelMessage::text(MessageRole::System, SYSTEM_PROMPT),
        ModelMessage::text(MessageRole::User, input),
    ])
}

#[derive(Debug, Error)]
pub(crate) enum AssistantError {
    #[error(transparent)]
    Model(#[from] ModelError),

    #[error("model response did not contain text")]
    MissingText,
}

impl AssistantError {
    pub(crate) fn kind(&self) -> ModelFailureKind {
        match self {
            Self::Model(error) => error.kind(),
            Self::MissingText => ModelFailureKind::EmptyResponse,
        }
    }

    pub(crate) fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Model(error) => error.status(),
            Self::MissingText => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::model::types::{MessageRole, ModelMessage};

    use super::{SYSTEM_PROMPT, completion_request};

    #[test]
    fn builds_system_and_user_messages() {
        let request = completion_request("Hello");

        assert_eq!(
            request.messages,
            vec![
                ModelMessage::text(MessageRole::System, SYSTEM_PROMPT),
                ModelMessage::text(MessageRole::User, "Hello"),
            ]
        );
    }
}
