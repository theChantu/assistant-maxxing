//! Measures recall on `evals/recall-suite.json` with the real embedding model: keyword search
//! against hybrid search at several similarity floors, with and without BGE's query instruction.
//!
//! It downloads the model on first run, so it is ignored by default:
//! `cargo test --lib recall_evaluation -- --ignored --nocapture`.

use std::{collections::HashMap, path::PathBuf, sync::Arc};

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde::Deserialize;
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

use super::{
    Recall,
    embedder::{Embedder, LocalEmbedder},
    store::EmbeddingStore,
    worker::IndexWorker,
};
use crate::{
    conversation::{search::HistorySearch, store::ConversationStore},
    identity::{IdentityStore, UserId},
    memory::{CreateMemoryOutcome, MemoryCategory, MemoryScope, store::MemoryStore},
    moment::{AddMomentOutcome, NewMoment, Source, store::MomentStore},
    storage::connect_with_options,
    transport::{ExternalId, OperationId, SourceEvent, Transport, test_principal},
};

/// Results considered per search, as in a turn's context.
const TOP: usize = 5;
const FLOORS: [f32; 6] = [0.55, 0.6, 0.65, 0.7, 0.75, 0.8];
/// BGE's suggested instruction for short queries looking for longer passages.
const BGE_QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";

#[derive(Deserialize)]
struct Suite {
    memories: Vec<Item>,
    moments: Vec<Item>,
    messages: Vec<Item>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Item {
    id: String,
    #[serde(alias = "content")]
    text: String,
    /// A moment's date, as YYYY-MM-DD.
    on: Option<String>,
}

#[derive(Deserialize)]
struct Case {
    kind: String,
    #[serde(rename = "type")]
    case_type: String,
    query: String,
    relevant: Vec<String>,
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
        .single()
        .unwrap()
}

/// The suite's data in a fresh database, and the stored id of each suite id.
struct Corpus {
    _directory: tempfile::TempDir,
    pool: SqlitePool,
    user: UserId,
    names: HashMap<String, String>,
}

async fn corpus(suite: &Suite) -> Corpus {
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
    let mut names = HashMap::new();
    let memories = MemoryStore::new(pool.clone());
    for item in &suite.memories {
        let CreateMemoryOutcome::Created(memory) = memories
            .create_explicit(
                user,
                &item.text,
                MemoryCategory::Fact,
                MemoryScope::General,
                &item.id,
                None,
                now(),
            )
            .await
            .unwrap()
        else {
            panic!("memory {} should be created", item.id);
        };
        names.insert(memory.id.to_string(), item.id.clone());
    }
    let moments = MomentStore::new(pool.clone());
    for item in &suite.moments {
        let moment = NewMoment::new(
            user,
            NaiveDate::parse_from_str(item.on.as_deref().expect("a moment has a date"), "%Y-%m-%d")
                .unwrap(),
            &item.text,
            Source::Owner,
            &item.id,
            now(),
        )
        .unwrap();
        let AddMomentOutcome::Created(moment) = moments.add(&moment).await.unwrap() else {
            panic!("moment {} should be created", item.id);
        };
        names.insert(moment.id.to_string(), item.id.clone());
    }
    let conversations = ConversationStore::new(pool.clone());
    for (index, item) in suite.messages.iter().enumerate() {
        let source = SourceEvent::new(
            Transport::new("eval").unwrap(),
            ExternalId::new("scope").unwrap(),
            OperationId::new(item.id.clone()).unwrap(),
            item.text.as_bytes(),
        );
        let at = now() - chrono::Duration::days(30) + chrono::Duration::minutes(index as i64);
        let stored = conversations
            .append_inbound(user, &source, &item.text, at)
            .await
            .unwrap();
        names.insert(stored.message_id.clone(), item.id.clone());
    }
    Corpus {
        _directory: directory,
        pool,
        user,
        names,
    }
}

/// The suite ids one search returns, best first.
async fn search(corpus: &Corpus, recall: &Recall, case: &Case) -> Vec<String> {
    let found: Vec<String> = match case.kind.as_str() {
        "memory" => MemoryStore::new(corpus.pool.clone())
            .with_recall(recall.clone())
            .search_context(corpus.user, &case.query, None, TOP, now())
            .await
            .unwrap()
            .into_iter()
            .map(|memory| memory.id.to_string())
            .collect(),
        "moment" => {
            let query = crate::moment::Recall {
                query: Some(case.query.clone()),
                ..Default::default()
            };
            MomentStore::new(corpus.pool.clone())
                .with_recall(recall.clone())
                .recall(corpus.user, &query, TOP as u64)
                .await
                .unwrap()
                .into_iter()
                .map(|moment| moment.id.to_string())
                .collect()
        }
        "history" => {
            let search =
                HistorySearch::new(Some(&case.query), None, None, None, chrono_tz::UTC).unwrap();
            ConversationStore::new(corpus.pool.clone())
                .with_recall(recall.clone())
                .search_history(corpus.user, &search, None)
                .await
                .unwrap()
                .into_iter()
                .map(|hit| hit.message_id)
                .collect()
        }
        other => panic!("unknown case kind {other}"),
    };
    found
        .into_iter()
        .take(TOP)
        .map(|id| corpus.names[&id].clone())
        .collect()
}

/// Totals for one group of cases.
#[derive(Default)]
struct Score {
    cases: usize,
    /// Cases with a relevant item in the top results (for no-answer cases: with no results).
    hits: usize,
    reciprocal_rank: f64,
    /// Irrelevant items returned, over all cases.
    extra: usize,
}

impl Score {
    fn add(&mut self, case: &Case, found: &[String]) {
        self.cases += 1;
        let rank = found.iter().position(|id| case.relevant.contains(id));
        if case.relevant.is_empty() {
            self.hits += usize::from(found.is_empty());
        } else if let Some(rank) = rank {
            self.hits += 1;
            self.reciprocal_rank += 1.0 / (rank as f64 + 1.0);
        }
        self.extra += found
            .iter()
            .filter(|id| !case.relevant.contains(id))
            .count();
    }

    fn cell(&self, no_answer: bool) -> String {
        if no_answer {
            format!("{}/{} quiet, {} extra", self.hits, self.cases, self.extra)
        } else {
            format!(
                "{}/{} found, MRR {:.2}, {} extra",
                self.hits,
                self.cases,
                self.reciprocal_rank / self.cases.max(1) as f64,
                self.extra
            )
        }
    }
}

async fn score(suite: &Suite, corpus: &Corpus, recall: &Recall) -> HashMap<String, Score> {
    let mut scores: HashMap<String, Score> = HashMap::new();
    for case in &suite.cases {
        let found = search(corpus, recall, case).await;
        for group in [
            format!("{} {}", case.kind, case.case_type),
            format!("all {}", case.case_type),
        ] {
            scores.entry(group).or_default().add(case, &found);
        }
    }
    scores
}

fn print(label: &str, scores: &HashMap<String, Score>) {
    println!("\n{label}");
    for kind in ["memory", "moment", "history", "all"] {
        let row: Vec<String> = ["paraphrase", "keyword", "none"]
            .iter()
            .map(|case_type| {
                scores
                    .get(&format!("{kind} {case_type}"))
                    .map_or_else(String::new, |score| score.cell(*case_type == "none"))
            })
            .collect();
        println!(
            "  {kind:<8} paraphrase: {:<34} keyword: {:<34} none: {}",
            row[0], row[1], row[2]
        );
    }
}

#[tokio::test]
#[ignore = "downloads the embedding model"]
async fn recall_evaluation() {
    let suite: Suite = serde_json::from_str(include_str!("../../evals/recall-suite.json")).unwrap();
    let corpus = corpus(&suite).await;

    print(
        "keyword only",
        &score(&suite, &corpus, &Recall::default()).await,
    );

    let cache = PathBuf::from(".fastembed_cache");
    let without_prefix: Arc<dyn Embedder> = Arc::new(LocalEmbedder::load(cache.clone()).unwrap());
    let with_prefix: Arc<dyn Embedder> = Arc::new(
        LocalEmbedder::load(cache)
            .unwrap()
            .with_query_prefix(BGE_QUERY_PREFIX),
    );
    // Stored vectors are the same either way; only queries differ.
    let indexing = Recall::default();
    indexing.set(Arc::clone(&without_prefix));
    let worker = IndexWorker::new(EmbeddingStore::new(corpus.pool.clone()), indexing);
    while worker
        .index_once(Arc::clone(&without_prefix))
        .await
        .unwrap()
        > 0
    {}

    for (name, embedder) in [
        ("without the query instruction", &without_prefix),
        ("with the query instruction", &with_prefix),
    ] {
        for floor in FLOORS {
            let recall = Recall::default().with_min_similarity(floor);
            recall.set(Arc::clone(embedder));
            let label = format!("hybrid, {name}, floor {floor:.2}");
            print(&label, &score(&suite, &corpus, &recall).await);
        }
    }
}
