use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    memory::{
        CreateMemoryOutcome, MAX_CONTENT_BYTES, MemoryCategory, MemoryError, MemoryId,
        MemoryOrigin, SupersedeMemoryOutcome, store::MemoryStore, validate_content,
    },
    model::types::ToolDefinition,
};

use super::{MAX_APPROVAL_SUMMARY_BYTES, Tool, ToolContext, ToolError, ToolFuture, ToolRisk};

const APPROVAL_PREFIX: &str = "Remember \"";
const APPROVAL_SUFFIX: &str = "\".";

#[derive(Clone)]
pub(super) struct RememberMemoryTool {
    store: MemoryStore,
}

impl RememberMemoryTool {
    pub(super) const fn new(store: MemoryStore) -> Self {
        Self { store }
    }
}

impl Tool for RememberMemoryTool {
    fn name(&self) -> &'static str {
        "remember_memory"
    }

    fn version(&self) -> u32 {
        2
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: concat!(
                "Use only when the user explicitly asks the assistant to remember a durable ",
                "preference, relationship, goal, or important fact. Never use for inferred ",
                "facts or secrets. Set supersedes_memory_id only when the user explicitly corrects ",
                "or replaces that exact owned memory."
            )
            .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_CONTENT_BYTES
                    },
                    "supersedes_memory_id": {
                        "type": "string",
                        "minLength": 36,
                        "maxLength": 36,
                        "description": "Optional ID of an existing memory that this explicit correction replaces."
                    }
                },
                "required": ["content"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_arguments(arguments).map(|_| ())
    }

    fn approval_summary(&self, arguments: &Value) -> Result<String, ToolError> {
        let arguments = parse_arguments(arguments)?;
        Ok(bounded_approval_summary(
            &arguments.content,
            arguments.supersedes_memory_id,
        ))
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_arguments(arguments)?;
            let source = context.source.as_ref().ok_or(ToolError::Execution)?;
            if let Some(superseded_id) = arguments.supersedes_memory_id {
                let outcome = self
                    .store
                    .supersede(
                        context.user_id,
                        superseded_id,
                        &arguments.content,
                        &context.idempotency_key,
                        Some(source),
                        context.now,
                    )
                    .await
                    .map_err(map_memory_error)?;
                return Ok(match outcome {
                    SupersedeMemoryOutcome::Superseded {
                        replaced_id,
                        replacement,
                    } => json!({
                        "memory_id": replacement.id,
                        "superseded_memory_id": replaced_id,
                        "status": "superseded",
                        "origin": MemoryOrigin::Explicit.as_str()
                    }),
                    SupersedeMemoryOutcome::AlreadySuperseded(replacement) => {
                        memory_result(replacement, "existing")
                    }
                    SupersedeMemoryOutcome::NotFound => {
                        json!({"error": {"code": "memory_not_found"}})
                    }
                    SupersedeMemoryOutcome::ContentConflict => {
                        json!({"error": {"code": "replacement_content_conflict"}})
                    }
                    SupersedeMemoryOutcome::PreviouslyHandled => previously_handled_result(),
                    SupersedeMemoryOutcome::IdempotencyConflict => {
                        json!({"error": {"code": "idempotency_conflict"}})
                    }
                });
            }
            let outcome = self
                .store
                .create_explicit(
                    context.user_id,
                    &arguments.content,
                    MemoryCategory::Other,
                    &context.idempotency_key,
                    Some(source),
                    context.now,
                )
                .await
                .map_err(map_memory_error)?;
            Ok(match outcome {
                CreateMemoryOutcome::Created(memory) => memory_result(memory.id, "created"),
                CreateMemoryOutcome::Existing(memory) => memory_result(memory.id, "existing"),
                CreateMemoryOutcome::Reactivated(memory) => memory_result(memory.id, "reactivated"),
                CreateMemoryOutcome::Promoted(memory) => memory_result(memory.id, "promoted"),
                CreateMemoryOutcome::PreviouslyHandled => previously_handled_result(),
                CreateMemoryOutcome::IdempotencyConflict => {
                    json!({"error": {"code": "idempotency_conflict"}})
                }
            })
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RememberArguments {
    content: String,
    supersedes_memory_id: Option<String>,
}

struct ParsedRememberArguments {
    content: String,
    supersedes_memory_id: Option<MemoryId>,
}

fn parse_arguments(arguments: &Value) -> Result<ParsedRememberArguments, ToolError> {
    let arguments: RememberArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let content = validate_content(&arguments.content).map_err(map_memory_error)?;
    let supersedes_memory_id = arguments
        .supersedes_memory_id
        .map(|id| id.parse().map_err(|_| ToolError::InvalidArguments))
        .transpose()?;
    Ok(ParsedRememberArguments {
        content,
        supersedes_memory_id,
    })
}

fn map_memory_error(error: MemoryError) -> ToolError {
    match error {
        MemoryError::InvalidContent | MemoryError::ObviousSecret => ToolError::InvalidArguments,
        _ => ToolError::Execution,
    }
}

fn memory_result(id: crate::memory::MemoryId, status: &'static str) -> Value {
    json!({
        "memory_id": id,
        "status": status,
        "origin": MemoryOrigin::Explicit.as_str()
    })
}

fn previously_handled_result() -> Value {
    json!({
        "memory_id": null,
        "status": "previously_handled",
        "origin": MemoryOrigin::Explicit.as_str()
    })
}

fn bounded_approval_summary(content: &str, supersedes_memory_id: Option<MemoryId>) -> String {
    let prefix = supersedes_memory_id.map_or_else(
        || APPROVAL_PREFIX.to_owned(),
        |id| format!("Replace memory {id} with \""),
    );
    let content_budget = MAX_APPROVAL_SUMMARY_BYTES - prefix.len() - APPROVAL_SUFFIX.len();
    let mut safe = String::with_capacity(content.len().min(MAX_CONTENT_BYTES * 2));
    for character in content.chars() {
        match character {
            '"' => safe.push_str("\\\""),
            '\\' => safe.push_str("\\\\"),
            character if character.is_control() => safe.push(' '),
            _ => safe.push(character),
        }
    }

    if safe.len() > content_budget {
        let mut end = content_budget - 3;
        while !safe.is_char_boundary(end) {
            end -= 1;
        }
        let trailing_backslashes = safe[..end]
            .bytes()
            .rev()
            .take_while(|byte| *byte == b'\\')
            .count();
        if !trailing_backslashes.is_multiple_of(2) {
            end -= 1;
        }
        safe.truncate(end);
        safe.push_str("...");
    }
    format!("{prefix}{safe}{APPROVAL_SUFFIX}")
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::json;
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        conversation::store::ConversationStore,
        identity::{IdentityStore, UserId},
        memory::{CreateMemoryOutcome, MemoryCategory, MemorySource, store::MemoryStore},
        model::types::ToolCall,
        reminder::store::ReminderStore,
        storage::connect_with_options,
        tools::{ToolContext, ToolError, ToolRegistry, ToolRequestContext, ToolRisk},
        transport::{
            ExternalId, OperationId, SourceEvent, Transport, test_delivery_target, test_principal,
        },
    };

    #[tokio::test]
    async fn exposes_exact_contract_and_rejects_invalid_content() {
        let fixture = fixture().await;
        let definition = fixture
            .registry
            .definitions()
            .into_iter()
            .find(|definition| definition.name == "remember_memory")
            .unwrap();
        assert_eq!(
            definition.parameters,
            json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": 4096
                    },
                    "supersedes_memory_id": {
                        "type": "string",
                        "minLength": 36,
                        "maxLength": 36,
                        "description": "Optional ID of an existing memory that this explicit correction replaces."
                    }
                },
                "required": ["content"],
                "additionalProperties": false
            })
        );
        assert!(definition.description.contains("explicitly asks"));
        assert!(
            definition
                .description
                .contains("Never use for inferred facts or secrets")
        );

        let valid = prepare(&fixture, json!({"content": "Prefers tea"}))
            .await
            .unwrap();
        assert_eq!(valid.version, 2);
        assert_eq!(valid.risk, ToolRisk::InternalWrite);
        assert!(valid.risk.requires_approval());

        for arguments in [
            json!({}),
            json!({"content": 1}),
            json!({"content": "ok", "extra": true}),
            json!({"content": "  "}),
            json!({"content": "🙂".repeat(1025)}),
            json!({"content": "password = extremely-secret-value"}),
            json!({"content": "ok", "supersedes_memory_id": "not-a-memory-id"}),
        ] {
            assert!(matches!(
                prepare(&fixture, arguments).await,
                Err(ToolError::InvalidArguments)
            ));
        }
    }

    #[tokio::test]
    async fn bounds_unicode_summary_and_redacts_prepared_debug() {
        let fixture = fixture().await;
        let content = format!("private value \"{}", "🙂".repeat(1019));
        let prepared = prepare(&fixture, json!({"content": content}))
            .await
            .unwrap();
        let summary = prepared.approval_summary.as_deref().unwrap();

        assert!(summary.starts_with("Remember \"private value \\\""));
        assert!(summary.ends_with("...\"."));
        assert!(summary.len() <= 2048);
        assert!(!format!("{prepared:?}").contains("private value"));
    }

    #[tokio::test]
    async fn explicit_tool_accepts_user_controlled_sensitive_non_secret_text() {
        let fixture = fixture().await;
        let content = "I am Sikh, take insulin, and support Labour";
        let prepared = prepare(&fixture, json!({"content": content}))
            .await
            .unwrap();

        let result = fixture
            .registry
            .execute(&prepared, fixture.context("explicit-sensitive-tool"))
            .await
            .unwrap();

        assert_eq!(result["status"], "created");
        assert_eq!(result["origin"], "explicit");
        let id = result["memory_id"].as_str().unwrap().parse().unwrap();
        assert_eq!(
            fixture
                .store
                .show(fixture.user_id, id)
                .await
                .unwrap()
                .content,
            content
        );
    }

    #[tokio::test]
    async fn creates_deduplicates_promotes_and_handles_idempotency_without_echoing_content() {
        let fixture = fixture().await;
        let prepared = prepare(&fixture, json!({"content": "Prefers jasmine tea"}))
            .await
            .unwrap();
        let created = fixture
            .registry
            .execute(&prepared, fixture.context("tool-run-1"))
            .await
            .unwrap();
        let existing = fixture
            .registry
            .execute(&prepared, fixture.context("tool-run-1"))
            .await
            .unwrap();
        assert_eq!(created["status"], "created");
        assert_eq!(existing["status"], "existing");
        assert_eq!(created["memory_id"], existing["memory_id"]);
        assert_eq!(created["origin"], "explicit");
        assert!(!created.to_string().contains("jasmine"));

        let id = created["memory_id"].as_str().unwrap().parse().unwrap();
        let stored = fixture.store.show(fixture.user_id, id).await.unwrap();
        assert_eq!(stored.source.as_ref(), Some(&fixture.source));

        let conflict = prepare(&fixture, json!({"content": "Prefers oolong tea"}))
            .await
            .unwrap();
        let conflict = fixture
            .registry
            .execute(&conflict, fixture.context("tool-run-1"))
            .await
            .unwrap();
        assert_eq!(conflict, json!({"error": {"code": "idempotency_conflict"}}));

        fixture.store.forget(fixture.user_id, id).await.unwrap();
        let handled = fixture
            .registry
            .execute(&prepared, fixture.context("tool-run-1"))
            .await
            .unwrap();
        assert_eq!(
            handled,
            json!({
                "memory_id": null,
                "status": "previously_handled",
                "origin": "explicit"
            })
        );

        fixture
            .store
            .set_inference_enabled(fixture.user_id, true, timestamp())
            .await
            .unwrap();
        let inferred = fixture
            .store
            .create_inferred(
                fixture.user_id,
                "Plans to learn Rust",
                MemoryCategory::Goal,
                900,
                "test-v1",
                "test-model",
                "extraction-1",
                &fixture.source,
                timestamp(),
            )
            .await
            .unwrap();
        assert!(matches!(inferred, CreateMemoryOutcome::Created(_)));
        let promote = prepare(&fixture, json!({"content": "Plans to learn Rust"}))
            .await
            .unwrap();
        let promoted = fixture
            .registry
            .execute(&promote, fixture.context("tool-run-2"))
            .await
            .unwrap();
        assert_eq!(promoted["status"], "promoted");
        assert_eq!(promoted["origin"], "explicit");
    }

    #[tokio::test]
    async fn approval_gated_tool_can_supersede_an_owned_memory() {
        let fixture = fixture().await;
        let old = match fixture
            .store
            .create_explicit(
                fixture.user_id,
                "Prefers jasmine tea",
                MemoryCategory::Preference,
                "supersede-old",
                Some(&fixture.source),
                timestamp(),
            )
            .await
            .unwrap()
        {
            CreateMemoryOutcome::Created(memory) => memory,
            _ => panic!("old memory should be created"),
        };
        let prepared = prepare(
            &fixture,
            json!({
                "content": "Prefers coffee",
                "supersedes_memory_id": old.id
            }),
        )
        .await
        .unwrap();
        assert!(
            prepared
                .approval_summary
                .as_deref()
                .unwrap()
                .starts_with(&format!("Replace memory {} with \"", old.id))
        );

        let result = fixture
            .registry
            .execute(&prepared, fixture.context("supersede-tool-run"))
            .await
            .unwrap();

        assert_eq!(result["status"], "superseded");
        assert_eq!(result["superseded_memory_id"], old.id.to_string());
        let replacement_id = result["memory_id"].as_str().unwrap().parse().unwrap();
        let archived = fixture.store.show(fixture.user_id, old.id).await.unwrap();
        assert_eq!(archived.superseded_by, Some(replacement_id));
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        registry: ToolRegistry,
        store: MemoryStore,
        user_id: UserId,
        source: MemorySource,
    }

    impl Fixture {
        fn context(&self, idempotency_key: &str) -> ToolContext {
            ToolContext {
                user_id: self.user_id,
                delivery_target: test_delivery_target("1"),
                timezone: chrono_tz::UTC,
                now: timestamp(),
                idempotency_key: idempotency_key.to_owned(),
                source: Some(self.source.clone()),
                user_web_urls: std::sync::Arc::new(Vec::new()),
            }
        }
    }

    async fn fixture() -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("1"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let inbound = ConversationStore::new(pool.clone())
            .append_inbound(
                user.id,
                &SourceEvent::new(
                    Transport::new("test").unwrap(),
                    ExternalId::new("scope").unwrap(),
                    OperationId::new("message-1").unwrap(),
                    b"Remember this",
                ),
                "Remember this",
                timestamp(),
            )
            .await
            .unwrap();
        let store = MemoryStore::new(pool.clone());
        Fixture {
            registry: ToolRegistry::with_application_tools(
                ReminderStore::new(pool.clone()),
                store.clone(),
                crate::todo::service::TodoService::new(crate::todo::store::TodoStore::new(
                    pool.clone(),
                )),
                crate::tools::test_automation_service(&pool),
                crate::project::store::ProjectStore::new(pool.clone()),
                crate::calendar::CalendarService::from_connection(
                    sea_orm::SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
                ),
            )
            .unwrap(),
            store,
            user_id: user.id,
            source: MemorySource::new(inbound.conversation_id, inbound.message_id),
            _directory: directory,
        }
    }

    async fn prepare(
        fixture: &Fixture,
        arguments: serde_json::Value,
    ) -> Result<crate::tools::PreparedToolCall, ToolError> {
        fixture
            .registry
            .prepare(
                ToolCall {
                    id: "remember-1".to_owned(),
                    name: "remember_memory".to_owned(),
                    arguments,
                },
                ToolRequestContext {
                    user_id: fixture.user_id,
                    timezone: chrono_tz::UTC,
                    now: timestamp(),
                    source: None,
                },
            )
            .await
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 16, 12, 0, 0)
            .single()
            .unwrap()
    }
}
