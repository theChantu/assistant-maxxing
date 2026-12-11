//! Finding memories, moments and messages by meaning as well as by words.
//!
//! Search starts out keyword-only. When `RECALL=hybrid`, a local embedding model loads in the
//! background; once it is ready, each search also ranks items by how close their stored vectors
//! are to the query's, and the two rankings are fused. If the model never loads, search simply
//! stays keyword-only.

pub(crate) mod embedder;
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
#[derive(Clone, Default)]
pub(crate) struct Recall {
    embedder: Arc<OnceLock<Arc<dyn Embedder>>>,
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

    /// The query's vector, or `None` when there is no model or embedding fails, in which case
    /// the caller searches by keyword alone.
    pub(crate) async fn embed_query(&self, query: &str) -> Option<Vec<f32>> {
        let embedder = self.embedder()?;
        let query = query.to_owned();
        match tokio::task::spawn_blocking(move || embedder.embed_query(&query)).await {
            Ok(Ok(vector)) => Some(vector),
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
        assert!(Recall::default().embed_query("anything").await.is_none());
        let recall = Recall::with_embedder(FakeEmbedder::new());
        assert!(recall.embed_query("anything").await.is_some());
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
    fn clones_share_the_loaded_model() {
        let recall = Recall::default();
        let clone = recall.clone();
        recall.set(Arc::new(FakeEmbedder::new()));
        assert_eq!(clone.embedder().unwrap().model_id(), "fake-embedder");
    }
}
