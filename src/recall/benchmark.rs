//! How long a history search by meaning takes as the history grows: the current scan, which
//! reads every message vector into Rust, against a sqlite-vec `vec0` KNN query that scans inside
//! SQLite. Synthetic messages with random unit vectors; one owner; a year of history.
//!
//! Slow to build, so it is ignored by default. Run it optimised:
//! `cargo test --release --lib history_search -- --ignored --nocapture`.

use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
use uuid::Uuid;

use super::{QueryVector, vector};
use crate::{
    conversation::{search::HistorySearch, store::ConversationStore},
    identity::{IdentityStore, UserId},
    storage::connect_with_options,
    transport::test_principal,
};

const DIMENSIONS: usize = 384;
const SIZES: [usize; 4] = [10_000, 50_000, 100_000, 200_000];
const RUNS: usize = 5;
const MODEL: &str = "benchmark";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
        .single()
        .unwrap()
}

/// A deterministic xorshift generator, so every run measures the same data.
struct Random(u64);

impl Random {
    fn unit_vector(&mut self) -> Vec<f32> {
        let values = (0..DIMENSIONS)
            .map(|_| {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                (self.0 % 2_000) as f32 / 1_000.0 - 1.0
            })
            .collect();
        vector::normalized(values)
    }
}

/// Adds messages, with vectors in both the current table and a `vec0` table, until there are
/// `total`.
async fn grow(
    pool: &SqlitePool,
    user: UserId,
    conversation: &str,
    random: &mut Random,
    from: usize,
    total: usize,
) {
    let year = 365 * 24 * 60 * 60;
    let mut transaction = pool.begin().await.unwrap();
    for index in from..total {
        let id = Uuid::new_v4().to_string();
        let at = now().timestamp() - year + (index as i64 * year / SIZES[3] as i64);
        let rowid: i64 = sqlx::query_scalar(
            "INSERT INTO messages (id, user_id, conversation_id, sequence, role, content,
                 source_transport, source_scope, source_operation_id, source_payload_sha256,
                 created_at_unix)
             VALUES (?, ?, ?, ?, 'user', 'A message long enough to be a real one, more or less.',
                 'bench', 'scope', ?, ?, ?)
             RETURNING rowid",
        )
        .bind(&id)
        .bind(user.as_i64())
        .bind(conversation)
        .bind(index as i64 + 1)
        .bind(&id)
        .bind("a".repeat(64))
        .bind(at)
        .fetch_one(&mut *transaction)
        .await
        .unwrap();
        let bytes = vector::encode(&random.unit_vector());
        sqlx::query(
            "INSERT INTO message_embeddings (message_id, user_id, model, vector) VALUES (?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(user.as_i64())
        .bind(MODEL)
        .bind(&bytes)
        .execute(&mut *transaction)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO bench_vectors (rowid, user_id, created_at_unix, embedding)
             VALUES (?, ?, ?, ?)",
        )
        .bind(rowid)
        .bind(user.as_i64())
        .bind(at)
        .bind(&bytes)
        .execute(&mut *transaction)
        .await
        .unwrap();
    }
    transaction.commit().await.unwrap();
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

#[tokio::test]
#[ignore = "builds 200,000 synthetic messages"]
async fn history_search() {
    let directory = tempfile::tempdir().unwrap();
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
    let conversations = ConversationStore::new(pool.clone());
    let conversation = conversations.new_conversation(user, now()).await.unwrap();
    sqlx::query(
        "CREATE VIRTUAL TABLE bench_vectors USING vec0(
             user_id integer partition key,
             created_at_unix integer,
             embedding float[384] distance_metric=cosine
         )",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let query = QueryVector {
        model: MODEL.to_owned(),
        vector: random.unit_vector(),
        min_similarity: 0.0,
    };
    let search = HistorySearch {
        phrase: Some("anything".to_owned()),
        ..HistorySearch::default()
    };
    let (from, to) = (
        now().timestamp() - 400 * 24 * 60 * 60,
        now().timestamp() + 1,
    );

    println!(
        "\n{:>9} | {:>12} | {:>12} | speed-up",
        "messages", "scan", "vec0 KNN"
    );
    let mut built = 0;
    for size in SIZES {
        grow(&pool, user, &conversation, &mut random, built, size).await;
        built = size;

        let mut scan = Vec::new();
        let mut knn = Vec::new();
        for _ in 0..RUNS {
            let started = Instant::now();
            let scored = conversations
                .similar_messages(user, &search, None, &query)
                .await
                .unwrap();
            scan.push(started.elapsed());
            assert_eq!(scored.len(), size);

            let started = Instant::now();
            let nearest: Vec<(String, f64)> = sqlx::query_as(
                "WITH nearest AS (
                     SELECT rowid, distance FROM bench_vectors
                     WHERE embedding MATCH ? AND k = 50 AND user_id = ?
                         AND created_at_unix >= ? AND created_at_unix < ?
                 )
                 SELECT m.id, nearest.distance FROM nearest
                 JOIN messages m ON m.rowid = nearest.rowid
                 WHERE m.role IN ('user', 'assistant') AND m.content IS NOT NULL
                 ORDER BY nearest.distance",
            )
            .bind(vector::encode(&query.vector))
            .bind(user.as_i64())
            .bind(from)
            .bind(to)
            .fetch_all(&pool)
            .await
            .unwrap();
            knn.push(started.elapsed());
            assert_eq!(nearest.len(), 50);
        }
        let (scan, knn) = (median(scan), median(knn));
        println!(
            "{size:>9} | {:>9.1} ms | {:>9.1} ms | {:.1}x",
            scan.as_secs_f64() * 1e3,
            knn.as_secs_f64() * 1e3,
            scan.as_secs_f64() / knn.as_secs_f64()
        );
    }
}
