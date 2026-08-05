use std::{collections::HashMap, sync::Arc};

use chrono::{DateTime, Utc};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::{
    assistant::Assistant,
    identity::UserId,
    model::{
        gateway::ModelFailureKind,
        types::{MessageRole, ModelMessage},
    },
};

use super::{
    ContextMessage, ConversationError, ConversationExport, ConversationRole, ConversationSummary,
    InvocationPlan, InvocationSuccess, TurnResult,
    context::{build_context, estimate_fixed_input, output_limit},
    store::ConversationStore,
};

type ScopeKey = (i64, i64);
type ScopeLocks = Arc<Mutex<HashMap<ScopeKey, Arc<Mutex<()>>>>>;

#[derive(Clone)]
pub(crate) struct ConversationService {
    store: ConversationStore,
    assistant: Assistant,
    locks: ScopeLocks,
}

impl ConversationService {
    pub(crate) fn new(store: ConversationStore, assistant: Assistant) -> Self {
        Self {
            store,
            assistant,
            locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(crate) async fn respond(
        &self,
        user_id: UserId,
        thread_id: i64,
        source_message_id: i64,
        content: &str,
        now: DateTime<Utc>,
    ) -> Result<TurnResult, ConversationError> {
        let _guard = self.scope_guard(user_id, thread_id).await;
        let inbound = self
            .store
            .append_inbound(user_id, thread_id, source_message_id, content, now)
            .await?;
        if let Some(text) = inbound.existing_response {
            return Ok(TurnResult { text, reused: true });
        }
        match inbound.existing_attempt_status.as_deref() {
            Some("running") => return Err(ConversationError::TurnInProgress),
            Some("failed") => return Err(ConversationError::PreviousTurnFailed),
            Some(_) => return Err(ConversationError::InvalidStoredValue("invocation status")),
            None => {}
        }

        let prepared = self.assistant.prepare(user_id).await?;
        let history = self
            .store
            .context_messages(user_id, &inbound.conversation_id, &inbound.message_id)
            .await?;
        let context = match build_context(
            self.assistant.system_prompt(),
            &history,
            prepared.context_window(),
            prepared.max_output_tokens(),
        ) {
            Ok(context) => context,
            Err(ConversationError::InputTooLarge) => {
                let current = history.last().ok_or(ConversationError::NotFound)?;
                let plan = InvocationPlan {
                    selected_model_alias: prepared.model_alias(),
                    requested_model_id: prepared.requested_model_id(),
                    context_window_tokens: prepared.context_window(),
                    estimated_input_tokens: estimate_fixed_input(
                        self.assistant.system_prompt(),
                        current,
                    ),
                    requested_output_tokens: output_limit(prepared.max_output_tokens()),
                    included_message_count: 2,
                };
                let invocation_id = self
                    .store
                    .begin_invocation(
                        user_id,
                        &inbound.conversation_id,
                        &inbound.message_id,
                        &plan,
                        now,
                    )
                    .await?;
                self.store
                    .fail_invocation(user_id, &invocation_id, "input_too_large", None, Utc::now())
                    .await?;
                return Err(ConversationError::InputTooLarge);
            }
            Err(error) => return Err(error),
        };
        let plan = InvocationPlan {
            selected_model_alias: prepared.model_alias(),
            requested_model_id: prepared.requested_model_id(),
            context_window_tokens: prepared.context_window(),
            estimated_input_tokens: context.estimated_input_tokens,
            requested_output_tokens: context.requested_output_tokens,
            included_message_count: context.messages.len() + 1,
        };
        let invocation_id = self
            .store
            .begin_invocation(
                user_id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan,
                now,
            )
            .await?;
        let messages = context
            .messages
            .into_iter()
            .map(model_message)
            .collect::<Vec<_>>();
        let reply = match prepared
            .respond(messages, context.requested_output_tokens)
            .await
        {
            Ok(reply) => reply,
            Err(error) => {
                self.store
                    .fail_invocation(
                        user_id,
                        &invocation_id,
                        error.kind().as_str(),
                        error.status().map(|status| status.as_u16()),
                        Utc::now(),
                    )
                    .await?;
                return Err(error.into());
            }
        };
        let usage = reply.usage.as_ref();
        self.store
            .complete_invocation(
                user_id,
                &invocation_id,
                &InvocationSuccess {
                    text: &reply.text,
                    actual_provider_model_id: reply.provider_model_id.as_deref(),
                    provider_request_id: reply.provider_request_id.as_deref(),
                    finish_reason: reply.finish_reason.as_str(),
                    prompt_tokens: usage.map(|usage| usage.prompt_tokens),
                    completion_tokens: usage.map(|usage| usage.completion_tokens),
                    total_tokens: usage.map(|usage| usage.total_tokens),
                    provider_cost: usage.and_then(|usage| usage.cost),
                },
                Utc::now(),
            )
            .await?;

        Ok(TurnResult {
            text: reply.text,
            reused: false,
        })
    }

    pub(crate) async fn new_conversation(
        &self,
        user_id: UserId,
        thread_id: i64,
        now: DateTime<Utc>,
    ) -> Result<String, ConversationError> {
        let _guard = self.scope_guard(user_id, thread_id).await;
        self.store.new_conversation(user_id, thread_id, now).await
    }

    pub(crate) async fn list_conversations(
        &self,
        user_id: UserId,
        thread_id: i64,
        limit: u32,
    ) -> Result<Vec<ConversationSummary>, ConversationError> {
        let _guard = self.scope_guard(user_id, thread_id).await;
        self.store
            .list_conversations(user_id, thread_id, limit)
            .await
    }

    pub(crate) async fn activate_conversation(
        &self,
        user_id: UserId,
        thread_id: i64,
        conversation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let _guard = self.scope_guard(user_id, thread_id).await;
        self.store
            .activate_conversation(user_id, thread_id, conversation_id, now)
            .await
    }

    pub(crate) async fn delete_conversation(
        &self,
        user_id: UserId,
        thread_id: i64,
        conversation_id: Option<&str>,
    ) -> Result<(), ConversationError> {
        let _guard = self.scope_guard(user_id, thread_id).await;
        self.store
            .delete_conversation(user_id, thread_id, conversation_id)
            .await
    }

    pub(crate) async fn export_conversations(
        &self,
        user_id: UserId,
        thread_id: i64,
        conversation_id: Option<&str>,
    ) -> Result<ConversationExport, ConversationError> {
        let _guard = self.scope_guard(user_id, thread_id).await;
        self.store
            .export_conversations(user_id, thread_id, conversation_id)
            .await
    }

    async fn scope_guard(&self, user_id: UserId, thread_id: i64) -> OwnedMutexGuard<()> {
        let key = (user_id.as_i64(), thread_id);
        let lock = {
            let mut locks = self.locks.lock().await;
            Arc::clone(locks.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
        };
        lock.lock_owned().await
    }
}

fn model_message(message: ContextMessage) -> ModelMessage {
    let role = match message.role {
        ConversationRole::User => MessageRole::User,
        ConversationRole::Assistant => MessageRole::Assistant,
    };
    ModelMessage::text(role, message.content)
}

pub(crate) fn model_failure_message(error: &ConversationError) -> Option<&'static str> {
    match error.model_failure_kind() {
        Some(ModelFailureKind::ModelUnavailable) => Some(
            "Your selected model is unavailable. Use /models to choose another, or /model_reset.",
        ),
        Some(_) => Some("I couldn't reach the model just now. Please try again."),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::{TimeZone, Utc};
    use reqwest::Url;
    use serde_json::json;
    use sqlx::sqlite::SqliteConnectOptions;
    use teloxide::types::UserId as TelegramUserId;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };

    use crate::{
        assistant::Assistant,
        config::InitialModelSettings,
        conversation::{ConversationError, store::ConversationStore},
        identity::IdentityStore,
        model::{ProviderKind, catalog::ModelCatalogStore, gateway::ModelGateway},
        storage::connect_with_options,
    };

    use super::ConversationService;

    #[tokio::test]
    async fn persists_and_reuses_multi_turn_context() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "My name is Ada"}
                ],
                "max_tokens": 2048
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(200))
                    .set_body_json(json!({
                        "id": "request-1",
                        "model": "actual-model",
                        "choices": [{"finish_reason": "stop", "message": {"content": "Hello Ada"}}],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "My name is Ada"},
                    {"role": "assistant", "content": "Hello Ada"},
                    {"role": "user", "content": "What is my name?"}
                ],
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "request-2",
                "model": "actual-model",
                "choices": [{"finish_reason": "stop", "message": {"content": "Ada"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (service, user_id) = service(&server).await;

        let first_service = service.clone();
        let first = tokio::spawn(async move {
            first_service
                .respond(user_id, 1, 10, "My name is Ada", timestamp())
                .await
        });
        for _ in 0..50 {
            if !server.received_requests().await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let second_service = service.clone();
        let second = tokio::spawn(async move {
            second_service
                .respond(user_id, 1, 11, "What is my name?", timestamp())
                .await
        });
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        let duplicate = service
            .respond(user_id, 1, 10, "My name is Ada", timestamp())
            .await
            .unwrap();
        let export = service
            .export_conversations(user_id, 1, None)
            .await
            .unwrap();

        assert_eq!(first.text, "Hello Ada");
        assert_eq!(second.text, "Ada");
        assert_eq!(duplicate.text, "Hello Ada");
        assert!(duplicate.reused);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
        assert_eq!(export.conversations[0].messages.len(), 4);
        assert_eq!(export.conversations[0].invocations.len(), 2);
        assert_eq!(
            export.conversations[0].invocations[0].selected_model_alias,
            "default"
        );
    }

    #[tokio::test]
    async fn keeps_inbound_and_records_safe_provider_failure() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("sensitive provider body"))
            .expect(1)
            .mount(&server)
            .await;
        let (service, user_id) = service(&server).await;

        let error = service
            .respond(user_id, 1, 10, "Hello", timestamp())
            .await
            .expect_err("provider request should fail");
        let duplicate = service
            .respond(user_id, 1, 10, "Hello", timestamp())
            .await
            .expect_err("failed Telegram update should not be reinvoked");
        let export = service
            .export_conversations(user_id, 1, None)
            .await
            .unwrap();

        assert!(!error.to_string().contains("sensitive provider body"));
        assert!(matches!(duplicate, ConversationError::PreviousTurnFailed));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        assert_eq!(export.conversations[0].messages.len(), 1);
        assert_eq!(export.conversations[0].invocations.len(), 1);
        assert_eq!(export.conversations[0].invocations[0].status, "failed");
    }

    async fn service(server: &MockServer) -> (ConversationService, crate::identity::UserId) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.keep().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(TelegramUserId(1), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let catalog = ModelCatalogStore::new(pool.clone());
        catalog
            .initialize(
                Some(&InitialModelSettings {
                    provider_kind: ProviderKind::OpenAiCompatible,
                    base_url: Url::parse(&format!("{}/v1", server.uri())).unwrap(),
                    api_key_env: None,
                    model: "local-model".to_owned(),
                    context_window: 8_192,
                    max_output_tokens: 2_048,
                }),
                timestamp(),
            )
            .await
            .unwrap();
        let assistant = Assistant::new(ModelGateway::new(catalog));
        (
            ConversationService::new(ConversationStore::new(pool), assistant),
            user.id,
        )
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).single().unwrap()
    }
}
