//! Keeps the embedding tables current in the background: new and edited memories, moments and
//! messages get a vector within seconds, and a model change re-indexes everything.

use std::{sync::Arc, time::Duration};

use sea_orm::DbErr;
use thiserror::Error;
use tokio::{sync::watch, time::sleep};
use tracing::{info, warn};

use super::{
    Recall,
    embedder::{EmbedError, Embedder},
    store::{EmbeddingStore, ItemKind},
};

/// Items embedded per batch: big enough to amortise the model call, small enough that a backlog
/// never holds the model for long.
const BATCH_SIZE: u32 = 32;
const IDLE_POLL: Duration = Duration::from_secs(2);
const FAILURE_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, Error)]
pub(crate) enum IndexError {
    #[error(transparent)]
    Database(#[from] DbErr),
    #[error(transparent)]
    Embed(#[from] EmbedError),
    #[error("the embedding task failed: {0}")]
    Task(String),
}

#[derive(Clone)]
pub(crate) struct IndexWorker {
    store: EmbeddingStore,
    recall: Recall,
}

impl IndexWorker {
    pub(crate) fn new(store: EmbeddingStore, recall: Recall) -> Self {
        Self { store, recall }
    }

    /// Indexes until shutdown. Waits quietly while the model is not loaded.
    pub(crate) async fn run(&self, mut shutdown: watch::Receiver<bool>) {
        let mut announced = false;
        while !*shutdown.borrow() {
            let pause = match self.recall.embedder() {
                None => IDLE_POLL,
                Some(embedder) => {
                    if !announced {
                        info!("embedding index worker started");
                        announced = true;
                    }
                    match self.index_once(embedder).await {
                        Ok(0) => IDLE_POLL,
                        Ok(_) => Duration::ZERO,
                        Err(error) => {
                            warn!(%error, "embedding index pass failed; retrying later");
                            FAILURE_BACKOFF
                        }
                    }
                }
            };
            tokio::select! {
                () = sleep(pause) => {}
                changed = shutdown.changed() => if changed.is_err() { return },
            }
        }
    }

    /// Embeds one batch of the first kind that has pending items. Returns how many it embedded.
    pub(crate) async fn index_once(
        &self,
        embedder: Arc<dyn Embedder>,
    ) -> Result<usize, IndexError> {
        for kind in ItemKind::INDEX_ORDER {
            let items = self
                .store
                .pending(kind, embedder.model_id(), BATCH_SIZE)
                .await?;
            if items.is_empty() {
                continue;
            }
            let texts: Vec<String> = items.iter().map(|item| item.text.clone()).collect();
            let model = Arc::clone(&embedder);
            let vectors = tokio::task::spawn_blocking(move || model.embed_documents(&texts))
                .await
                .map_err(|error| IndexError::Task(error.to_string()))??;
            self.store
                .save(kind, embedder.model_id(), &items, &vectors)
                .await?;
            return Ok(items.len());
        }
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeZone, Utc};
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
    use tempfile::TempDir;
    use uuid::Uuid;

    use super::*;
    use crate::{
        identity::{IdentityStore, UserId},
        memory::{CreateMemoryOutcome, MemoryCategory, MemoryScope, store::MemoryStore},
        moment::{NewMoment, Source, store::MomentStore},
        recall::embedder::FakeEmbedder,
        storage::connect_with_options,
        transport::test_principal,
    };

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
            .single()
            .unwrap()
    }

    struct Fixture {
        _directory: TempDir,
        pool: SqlitePool,
        user: UserId,
        worker: IndexWorker,
        store: EmbeddingStore,
    }

    async fn fixture() -> Fixture {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("owner"), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id;
        let store = EmbeddingStore::new(pool.clone());
        Fixture {
            _directory: directory,
            worker: IndexWorker::new(store.clone(), Recall::default()),
            store,
            pool,
            user,
        }
    }

    fn fake() -> Arc<dyn Embedder> {
        Arc::new(FakeEmbedder::new())
    }

    async fn index_all(worker: &IndexWorker, embedder: &Arc<dyn Embedder>) {
        while worker.index_once(Arc::clone(embedder)).await.unwrap() > 0 {}
    }

    async fn add_memory(pool: &SqlitePool, user: UserId, content: &str) -> String {
        match MemoryStore::new(pool.clone())
            .create_explicit(
                user,
                content,
                MemoryCategory::Fact,
                MemoryScope::General,
                content,
                None,
                now(),
            )
            .await
            .unwrap()
        {
            CreateMemoryOutcome::Created(memory) => memory.id.to_string(),
            _ => panic!("memory should be created"),
        }
    }

    async fn count(pool: &SqlitePool, kind: ItemKind) -> i64 {
        let sql = match kind {
            ItemKind::Memory => "SELECT COUNT(*) FROM memory_embeddings",
            ItemKind::Moment => "SELECT COUNT(*) FROM moment_embeddings",
            ItemKind::Message => "SELECT COUNT(*) FROM message_vectors",
        };
        sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
    }

    /// A conversation with one owner message, one assistant reply and one tool result.
    async fn add_exchange(pool: &SqlitePool, user: UserId) {
        let conversation = Uuid::new_v4().to_string();
        let message = Uuid::new_v4().to_string();
        let invocation = Uuid::new_v4().to_string();
        let at = now().timestamp();
        sqlx::query(
            "INSERT INTO conversations (id, user_id, status, created_at_unix, updated_at_unix)
             VALUES (?, ?, 'active', ?, ?)",
        )
        .bind(&conversation)
        .bind(user.as_i64())
        .bind(at)
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO messages (id, user_id, conversation_id, sequence, role, content,
                 source_transport, source_scope, source_operation_id, source_payload_sha256,
                 created_at_unix)
             VALUES (?, ?, ?, 1, 'user', 'My dog is sick', 'test', 'scope', 'op', ?, ?)",
        )
        .bind(&message)
        .bind(user.as_i64())
        .bind(&conversation)
        .bind("a".repeat(64))
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO model_invocations (id, user_id, conversation_id, input_message_id,
                 attempt_number, status, selected_model_alias, requested_model_id,
                 context_window_tokens, estimated_input_tokens, requested_output_tokens,
                 included_message_count, origin_transport, origin_scope, origin_operation_id,
                 origin_payload_sha256, delivery_transport, delivery_address, timezone,
                 started_at_unix)
             VALUES (?, ?, ?, ?, 1, 'running', 'default', 'model', 1000, 10, 10, 1, 'test',
                 'scope', 'op', ?, 'test', 'address', 'UTC', ?)",
        )
        .bind(&invocation)
        .bind(user.as_i64())
        .bind(&conversation)
        .bind(&message)
        .bind("b".repeat(64))
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
        for (sequence, role, content, tool_call) in [
            (
                2,
                "assistant",
                "I'm sorry, I hope your pup feels better",
                None,
            ),
            (3, "tool", "{\"ok\":true}", Some("call-1")),
        ] {
            sqlx::query(
                "INSERT INTO messages (id, user_id, conversation_id, model_invocation_id,
                     sequence, role, content, tool_call_id, created_at_unix)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(user.as_i64())
            .bind(&conversation)
            .bind(&invocation)
            .bind(sequence)
            .bind(role)
            .bind(content)
            .bind(tool_call)
            .bind(at)
            .execute(pool)
            .await
            .unwrap();
        }
    }

    #[tokio::test]
    async fn indexes_new_items_and_only_the_owners_and_assistants_words() {
        let fixture = fixture().await;
        let embedder = fake();
        add_memory(&fixture.pool, fixture.user, "Has flight anxiety").await;
        MomentStore::new(fixture.pool.clone())
            .add(
                &NewMoment::new(
                    fixture.user,
                    now().date_naive(),
                    "Hiked with Sam",
                    Source::Owner,
                    "hike",
                    now(),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        add_exchange(&fixture.pool, fixture.user).await;

        let before = fixture
            .store
            .progress(fixture.user, "fake-embedder")
            .await
            .unwrap();
        assert_eq!((before.indexed, before.total), (0, 4));

        index_all(&fixture.worker, &embedder).await;
        assert_eq!(count(&fixture.pool, ItemKind::Memory).await, 1);
        assert_eq!(count(&fixture.pool, ItemKind::Moment).await, 1);
        // The tool result is not embedded.
        assert_eq!(count(&fixture.pool, ItemKind::Message).await, 2);
        let after = fixture
            .store
            .progress(fixture.user, "fake-embedder")
            .await
            .unwrap();
        assert_eq!((after.indexed, after.total), (4, 4));
        assert_eq!(fixture.worker.index_once(embedder).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn an_edited_item_is_indexed_again() {
        let fixture = fixture().await;
        let embedder = fake();
        let id = add_memory(&fixture.pool, fixture.user, "Has flight anxiety").await;
        index_all(&fixture.worker, &embedder).await;

        sqlx::query("UPDATE memories SET updated_at_unix = updated_at_unix + 1 WHERE id = ?")
            .bind(&id)
            .execute(&fixture.pool)
            .await
            .unwrap();
        let progress = fixture
            .store
            .progress(fixture.user, "fake-embedder")
            .await
            .unwrap();
        assert_eq!(progress.indexed, 0);
        assert_eq!(fixture.worker.index_once(embedder).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn a_deleted_or_superseded_memory_leaves_no_vector() {
        let fixture = fixture().await;
        let embedder = fake();
        let deleted = add_memory(&fixture.pool, fixture.user, "Likes jazz").await;
        let superseded = add_memory(&fixture.pool, fixture.user, "Lives in Oakland").await;
        let replacement = add_memory(&fixture.pool, fixture.user, "Lives in Berkeley").await;
        index_all(&fixture.worker, &embedder).await;
        assert_eq!(count(&fixture.pool, ItemKind::Memory).await, 3);

        sqlx::query("DELETE FROM memories WHERE id = ?")
            .bind(&deleted)
            .execute(&fixture.pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE memories SET lifecycle_status = 'superseded', superseded_by_memory_id = ?
             WHERE id = ?",
        )
        .bind(&replacement)
        .bind(&superseded)
        .execute(&fixture.pool)
        .await
        .unwrap();
        // Only the replacement keeps its vector.
        assert_eq!(count(&fixture.pool, ItemKind::Memory).await, 1);
        assert_eq!(fixture.worker.index_once(embedder).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn deleting_a_conversation_deletes_its_message_vectors() {
        let fixture = fixture().await;
        add_exchange(&fixture.pool, fixture.user).await;
        index_all(&fixture.worker, &fake()).await;
        assert_eq!(count(&fixture.pool, ItemKind::Message).await, 2);

        sqlx::query("DELETE FROM conversations WHERE user_id = ?")
            .bind(fixture.user.as_i64())
            .execute(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(count(&fixture.pool, ItemKind::Message).await, 0);
        let recorded: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message_embeddings")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(recorded, 0);
    }

    #[tokio::test]
    async fn a_new_model_replaces_message_vectors() {
        let fixture = fixture().await;
        add_exchange(&fixture.pool, fixture.user).await;
        index_all(&fixture.worker, &fake()).await;
        let newer: Arc<dyn Embedder> = Arc::new(FakeEmbedder {
            model_id: "fake-embedder-2",
        });
        index_all(&fixture.worker, &newer).await;
        // Replaced, not duplicated.
        assert_eq!(count(&fixture.pool, ItemKind::Message).await, 2);
        let models: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT model FROM message_embeddings")
                .fetch_all(&fixture.pool)
                .await
                .unwrap();
        assert_eq!(models, vec!["fake-embedder-2".to_owned()]);
    }

    #[tokio::test]
    async fn a_new_model_indexes_everything_again() {
        let fixture = fixture().await;
        add_memory(&fixture.pool, fixture.user, "Has flight anxiety").await;
        index_all(&fixture.worker, &fake()).await;

        let newer: Arc<dyn Embedder> = Arc::new(FakeEmbedder {
            model_id: "fake-embedder-2",
        });
        assert_eq!(
            fixture.worker.index_once(Arc::clone(&newer)).await.unwrap(),
            1
        );
        let model: String = sqlx::query_scalar("SELECT model FROM memory_embeddings")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(model, "fake-embedder-2");
    }

    #[tokio::test]
    async fn waits_for_the_model_and_stops_on_shutdown() {
        let fixture = fixture().await;
        let (stop, shutdown) = watch::channel(false);
        let worker = fixture.worker.clone();
        let task = tokio::spawn(async move { worker.run(shutdown).await });
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }
}
