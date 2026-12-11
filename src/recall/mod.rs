//! Finding memories, moments and messages by meaning as well as by words.
//!
//! Search starts out keyword-only. Unless `RECALL=keyword`, a local embedding model loads in the
//! background; once it is ready, each search also ranks items by how close their stored vectors
//! are to the query's, and the two rankings are fused. If the model never loads, search simply
//! stays keyword-only. `evals/recall-suite.json` measures the gain (see the README).

#[cfg(test)]
mod benchmark;
pub(crate) mod embedder;
#[cfg(test)]
mod evaluation;
pub(crate) mod fuse;
pub(crate) mod store;
pub(crate) mod vector;
pub(crate) mod worker;

use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};

use tokio::{sync::watch, time::sleep};
use tracing::{info, warn};

use embedder::{Embedder, LocalEmbedder};
use store::{EmbeddingStore, IndexProgress};

use crate::identity::UserId;

/// How search finds items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecallMode {
    /// Words only (SQLite FTS5 and phrase matching).
    Keyword,
    /// Words and meaning, once the local embedding model has loaded.
    Hybrid,
}

impl RecallMode {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "keyword" => Some(Self::Keyword),
            "hybrid" => Some(Self::Hybrid),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecallSettings {
    pub(crate) mode: RecallMode,
    /// Where the model's weights are downloaded to and loaded from.
    pub(crate) cache_dir: PathBuf,
}

/// The embedding model, once loaded. Cheap to clone; every clone sees the model as soon as any
/// loader sets it.
#[derive(Clone)]
pub(crate) struct Recall {
    embedder: Arc<OnceLock<Arc<dyn Embedder>>>,
    /// The similarity a hit found only by meaning needs; see [`fuse::MIN_SIMILARITY`].
    min_similarity: f32,
}

impl Default for Recall {
    fn default() -> Self {
        Self {
            embedder: Arc::default(),
            min_similarity: fuse::MIN_SIMILARITY,
        }
    }
}

impl std::fmt::Debug for Recall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Recall")
            .field(
                "model",
                &self
                    .embedder()
                    .map(|embedder| embedder.model_id().to_owned()),
            )
            .finish()
    }
}

impl Recall {
    /// The loaded model, or `None` while search is keyword-only.
    pub(crate) fn embedder(&self) -> Option<Arc<dyn Embedder>> {
        self.embedder.get().cloned()
    }

    fn set(&self, embedder: Arc<dyn Embedder>) {
        // Only the first load counts; there is never a second one.
        let _ = self.embedder.set(embedder);
    }

    #[cfg(test)]
    pub(crate) fn with_embedder(embedder: impl Embedder + 'static) -> Self {
        let recall = Self::default();
        recall.set(Arc::new(embedder));
        recall
    }

    /// The same model with another similarity floor, for measuring recall.
    #[cfg(test)]
    pub(crate) fn with_min_similarity(mut self, min_similarity: f32) -> Self {
        self.min_similarity = min_similarity;
        self
    }

    /// The query's vector, or `None` when there is no model or embedding fails, in which case
    /// the caller searches by keyword alone.
    pub(crate) async fn query_vector(&self, query: &str) -> Option<QueryVector> {
        let embedder = self.embedder()?;
        let model = embedder.model_id().to_owned();
        let min_similarity = self.min_similarity;
        let query = query.to_owned();
        match tokio::task::spawn_blocking(move || embedder.embed_query(&query)).await {
            Ok(Ok(vector)) => Some(QueryVector {
                model,
                vector,
                min_similarity,
            }),
            Ok(Err(error)) => {
                warn!(%error, "query embedding failed; searching by keyword");
                None
            }
            Err(error) => {
                warn!(%error, "query embedding task failed; searching by keyword");
                None
            }
        }
    }
}

/// A search query's embedding, and the model that made it; only vectors from the same model
/// are compared with it.
#[derive(Clone, Debug)]
pub(crate) struct QueryVector {
    pub(crate) model: String,
    pub(crate) vector: Vec<f32>,
    /// The similarity a hit found only by meaning needs to count.
    pub(crate) min_similarity: f32,
}

impl QueryVector {
    /// The similarity of a stored vector to this query, or `None` when it is unreadable or from
    /// another model's shape.
    pub(crate) fn similarity(&self, stored: &[u8]) -> Option<f32> {
        vector::similarity(&self.vector, &vector::decode(stored)?)
    }
}

/// What `/settings` says about recall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecallStatus {
    /// `RECALL=keyword`.
    KeywordOnly,
    /// Hybrid was chosen but the model has not loaded (yet).
    Loading,
    Ready(IndexProgress),
}

impl RecallStatus {
    pub(crate) fn describe(self) -> String {
        match self {
            Self::KeywordOnly => "Recall: by words only (RECALL=keyword).".to_owned(),
            Self::Loading => "Recall: by words only while the embedding model loads.".to_owned(),
            Self::Ready(progress) => format!(
                "Recall: by meaning and words ({} of {} indexed).",
                progress.indexed, progress.total
            ),
        }
    }
}

/// Everything needed to report [`RecallStatus`].
#[derive(Clone)]
pub(crate) struct RecallReporter {
    mode: RecallMode,
    recall: Recall,
    store: Option<EmbeddingStore>,
}

impl Default for RecallReporter {
    fn default() -> Self {
        Self {
            mode: RecallMode::Keyword,
            recall: Recall::default(),
            store: None,
        }
    }
}

impl RecallReporter {
    pub(crate) fn new(mode: RecallMode, recall: Recall, store: EmbeddingStore) -> Self {
        Self {
            mode,
            recall,
            store: Some(store),
        }
    }

    /// The model handle, for searches that should use it.
    pub(crate) fn recall(&self) -> &Recall {
        &self.recall
    }

    pub(crate) async fn status(&self, user_id: UserId) -> Result<RecallStatus, sea_orm::DbErr> {
        if self.mode == RecallMode::Keyword {
            return Ok(RecallStatus::KeywordOnly);
        }
        let (Some(embedder), Some(store)) = (self.recall.embedder(), &self.store) else {
            return Ok(RecallStatus::Loading);
        };
        let progress = store.progress(user_id, embedder.model_id()).await?;
        Ok(RecallStatus::Ready(progress))
    }
}

const FIRST_RETRY: Duration = Duration::from_secs(60);
const MAX_RETRY: Duration = Duration::from_secs(60 * 60);

/// Loads the local model into `recall`, retrying with backoff (for example while offline), then
/// waits for shutdown. Search stays keyword-only until the load succeeds.
pub(crate) async fn load(
    recall: Recall,
    settings: RecallSettings,
    mut shutdown: watch::Receiver<bool>,
) {
    if settings.mode == RecallMode::Keyword {
        info!("recall is keyword-only (RECALL=keyword)");
        return wait_for_shutdown(&mut shutdown).await;
    }
    let mut retry = FIRST_RETRY;
    loop {
        info!(
            model = LocalEmbedder::MODEL_ID,
            "loading the embedding model; the first run downloads it (about 130 MB)"
        );
        let cache_dir = settings.cache_dir.clone();
        match tokio::task::spawn_blocking(move || LocalEmbedder::load(cache_dir)).await {
            Ok(Ok(embedder)) => {
                recall.set(Arc::new(embedder));
                info!("embedding model loaded; recall now matches meaning as well as words");
                return wait_for_shutdown(&mut shutdown).await;
            }
            Ok(Err(error)) => warn!(%error, ?retry, "embedding model failed to load; retrying"),
            Err(error) => warn!(%error, ?retry, "embedding model load task failed; retrying"),
        }
        tokio::select! {
            () = sleep(retry) => {}
            () = wait_for_shutdown(&mut shutdown) => return,
        }
        retry = (retry * 2).min(MAX_RETRY);
    }
}

async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    while !*shutdown.borrow() {
        if shutdown.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedder::FakeEmbedder;

    #[test]
    fn recall_mode_parses_case_insensitively() {
        assert_eq!(RecallMode::parse("Hybrid"), Some(RecallMode::Hybrid));
        assert_eq!(RecallMode::parse("keyword"), Some(RecallMode::Keyword));
        assert_eq!(RecallMode::parse("semantic"), None);
    }

    #[tokio::test]
    async fn without_a_model_there_is_no_query_vector() {
        assert!(Recall::default().query_vector("anything").await.is_none());
        let recall = Recall::with_embedder(FakeEmbedder::new());
        let query = recall.query_vector("anything").await.unwrap();
        assert_eq!(query.model, "fake-embedder");
        assert!((query.similarity(&vector::encode(&query.vector)).unwrap() - 1.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn keyword_mode_never_loads_a_model_and_stops_on_shutdown() {
        let recall = Recall::default();
        let (stop, shutdown) = watch::channel(false);
        let settings = RecallSettings {
            mode: RecallMode::Keyword,
            cache_dir: PathBuf::from("unused"),
        };
        let task = tokio::spawn(load(recall.clone(), settings, shutdown));
        stop.send(true).unwrap();
        task.await.unwrap();
        assert!(recall.embedder().is_none());
    }

    #[test]
    fn the_status_says_how_search_works() {
        assert!(
            RecallStatus::KeywordOnly
                .describe()
                .contains("RECALL=keyword")
        );
        assert!(RecallStatus::Loading.describe().contains("loads"));
        let ready = RecallStatus::Ready(IndexProgress {
            indexed: 412,
            total: 430,
        });
        assert_eq!(
            ready.describe(),
            "Recall: by meaning and words (412 of 430 indexed)."
        );
    }

    #[tokio::test]
    async fn the_reporter_follows_the_mode_and_the_model() {
        let keyword = RecallReporter::default();
        assert_eq!(
            keyword.status(UserId::from_i64(1)).await.unwrap(),
            RecallStatus::KeywordOnly
        );
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = crate::storage::connect_with_options(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let recall = Recall::default();
        let reporter = RecallReporter::new(
            RecallMode::Hybrid,
            recall.clone(),
            EmbeddingStore::new(pool),
        );
        assert_eq!(
            reporter.status(UserId::from_i64(1)).await.unwrap(),
            RecallStatus::Loading
        );
        recall.set(Arc::new(FakeEmbedder::new()));
        assert_eq!(
            reporter.status(UserId::from_i64(1)).await.unwrap(),
            RecallStatus::Ready(IndexProgress::default())
        );
    }

    #[test]
    fn clones_share_the_loaded_model() {
        let recall = Recall::default();
        let clone = recall.clone();
        recall.set(Arc::new(FakeEmbedder::new()));
        assert_eq!(clone.embedder().unwrap().model_id(), "fake-embedder");
    }
}
