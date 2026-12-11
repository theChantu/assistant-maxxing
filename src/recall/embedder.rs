//! Turning text into embedding vectors on this machine.

use std::{path::PathBuf, sync::Mutex};

use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};
use thiserror::Error;

use super::vector::normalized;

/// Texts longer than this are cut before embedding. The model reads at most 512 tokens anyway,
/// and a shorter input is faster to tokenize.
pub(crate) const MAX_INPUT_CHARS: usize = 2_000;

/// Threads one embedding call may use, so indexing in the background leaves the rest of the CPU
/// to the owner.
const INTRA_THREADS: usize = 2;

#[derive(Debug, Error)]
#[error("embedding failed: {0}")]
pub(crate) struct EmbedError(String);

/// A text embedding model. Calls block while the model runs, so async code calls them through
/// [`super::Recall`], which moves them off the async threads.
pub(crate) trait Embedder: Send + Sync {
    /// Names the model, so vectors from another model are re-indexed rather than compared.
    fn model_id(&self) -> &str;

    /// Unit-length vectors for stored texts, in order.
    fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError>;

    /// A unit-length vector for a search query.
    fn embed_query(&self, query: &str) -> Result<Vec<f32>, EmbedError>;
}

/// `bge-small-en-v1.5` run through ONNX Runtime on the CPU. Its weights are downloaded once
/// into the cache folder; no text ever leaves the machine.
pub(crate) struct LocalEmbedder {
    model: Mutex<TextEmbedding>,
    query_prefix: &'static str,
}

impl LocalEmbedder {
    pub(crate) const MODEL_ID: &'static str = "bge-small-en-v1.5";

    /// Loads the model, downloading it into `cache_dir` the first time. Blocks.
    pub(crate) fn load(cache_dir: PathBuf) -> Result<Self, EmbedError> {
        let model = TextEmbedding::try_new(
            TextInitOptions::new(EmbeddingModel::BGESmallENV15)
                .with_cache_dir(cache_dir)
                .with_intra_threads(INTRA_THREADS)
                .with_show_download_progress(false),
        )
        .map_err(|error| EmbedError(error.to_string()))?;
        // BGE suggests an instruction before short queries, but on the recall evaluation it
        // found fewer paraphrases (21 of 29 against 25), so queries are embedded as they are.
        Ok(Self {
            model: Mutex::new(model),
            query_prefix: "",
        })
    }

    /// The same model with an instruction before each query, for measuring recall.
    #[cfg(test)]
    pub(crate) fn with_query_prefix(mut self, query_prefix: &'static str) -> Self {
        self.query_prefix = query_prefix;
        self
    }

    fn embed(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>, EmbedError> {
        let mut model = self
            .model
            .lock()
            .map_err(|_| EmbedError("the model lock was poisoned".to_owned()))?;
        let vectors = model
            .embed(texts, None)
            .map_err(|error| EmbedError(error.to_string()))?;
        Ok(vectors.into_iter().map(normalized).collect())
    }
}

impl Embedder for LocalEmbedder {
    fn model_id(&self) -> &str {
        Self::MODEL_ID
    }

    fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed(
            texts
                .iter()
                .map(|text| truncated(text).to_owned())
                .collect(),
        )
    }

    fn embed_query(&self, query: &str) -> Result<Vec<f32>, EmbedError> {
        let text = format!("{}{}", self.query_prefix, truncated(query));
        self.embed(vec![text])?
            .pop()
            .ok_or_else(|| EmbedError("the model returned no vector".to_owned()))
    }
}

/// `text` up to [`MAX_INPUT_CHARS`] characters.
fn truncated(text: &str) -> &str {
    match text.char_indices().nth(MAX_INPUT_CHARS) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

/// A deterministic stand-in for tests: words other than stop words are hashed into a small
/// vector, and words in the same synonym group share a slot, so paraphrases built from them are
/// similar.
#[cfg(test)]
pub(crate) struct FakeEmbedder {
    pub(crate) model_id: &'static str,
}

#[cfg(test)]
impl FakeEmbedder {
    /// The real model's size, which the `message_vectors` table expects.
    const DIMENSIONS: usize = 384;
    const SYNONYMS: &'static [&'static [&'static str]] = &[
        &["anxious", "anxiety", "nervous", "worried", "scared"],
        &["flight", "flights", "flying", "fly", "plane"],
        &["dog", "puppy", "pup"],
        &["sad", "down", "upset"],
        &["walk", "walked", "walking"],
    ];
    const STOP_WORDS: &'static [&'static str] = &[
        "about", "any", "has", "how", "is", "my", "our", "the", "was", "with",
    ];

    pub(crate) fn new() -> Self {
        Self {
            model_id: "fake-embedder",
        }
    }

    fn vector(text: &str) -> Vec<f32> {
        let mut vector = vec![0.0; Self::DIMENSIONS];
        let words = text
            .split(|character: char| !character.is_alphanumeric())
            .map(str::to_lowercase)
            .filter(|word| word.len() > 2 && !Self::STOP_WORDS.contains(&word.as_str()));
        for word in words {
            let key = Self::SYNONYMS
                .iter()
                .find(|group| group.contains(&word.as_str()))
                .map_or(word.clone(), |group| group[0].to_owned());
            let slot = key.bytes().fold(2_166_136_261_u32, |hash, byte| {
                (hash ^ u32::from(byte)).wrapping_mul(16_777_619)
            }) as usize
                % Self::DIMENSIONS;
            vector[slot] += 1.0;
        }
        normalized(vector)
    }
}

#[cfg(test)]
impl Embedder for FakeEmbedder {
    fn model_id(&self) -> &str {
        self.model_id
    }

    fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        Ok(texts.iter().map(|text| Self::vector(text)).collect())
    }

    fn embed_query(&self, query: &str) -> Result<Vec<f32>, EmbedError> {
        Ok(Self::vector(query))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recall::vector::similarity;

    #[test]
    fn long_texts_are_cut_on_a_character_boundary() {
        let text = "é".repeat(MAX_INPUT_CHARS + 5);
        assert_eq!(truncated(&text).chars().count(), MAX_INPUT_CHARS);
        assert_eq!(truncated("short"), "short");
    }

    #[test]
    fn the_fake_embedder_finds_paraphrases_and_not_unrelated_text() {
        let embedder = FakeEmbedder::new();
        let query = embedder.embed_query("nervous about flying").unwrap();
        let documents = embedder
            .embed_documents(&["Has flight anxiety".to_owned(), "Likes jazz".to_owned()])
            .unwrap();
        assert!(similarity(&query, &documents[0]).unwrap() >= crate::recall::fuse::MIN_SIMILARITY);
        assert!(similarity(&query, &documents[1]).unwrap() < 0.1);
    }

    /// Downloads the real model on first run (about 130 MB), so it is skipped by default:
    /// `cargo test --lib local_model -- --ignored`.
    #[test]
    #[ignore = "downloads the embedding model"]
    fn the_local_model_embeds_paraphrases_close_together() {
        let embedder = LocalEmbedder::load(PathBuf::from(".fastembed_cache")).unwrap();
        let query = embedder.embed_query("I'm nervous about my trip").unwrap();
        let documents = embedder
            .embed_documents(&["Has flight anxiety".to_owned(), "Likes jazz".to_owned()])
            .unwrap();
        assert_eq!(query.len(), 384);
        let related = similarity(&query, &documents[0]).unwrap();
        let unrelated = similarity(&query, &documents[1]).unwrap();
        println!("related {related:.3}, unrelated {unrelated:.3}");
        assert!(related > unrelated);
    }
}
