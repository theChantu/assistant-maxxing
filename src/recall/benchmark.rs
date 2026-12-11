//! How long a history search by meaning takes as the history grows: reading every message
//! vector into Rust and scoring it there (how search worked before sqlite-vec, and how a project's
//! search still works), against the real search, a sqlite-vec nearest-neighbour query inside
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

/// Adds indexed messages until there are `total`.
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
        sqlx::query("INSERT INTO message_embeddings (message_id, user_id, model) VALUES (?, ?, ?)")
            .bind(&id)
            .bind(user.as_i64())
            .bind(MODEL)
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query("INSERT INTO bench_blobs (message_id, vector) VALUES (?, ?)")
            .bind(&id)
            .bind(&bytes)
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO message_vectors (rowid, user_id, created_at_unix, embedding)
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
    let conversations = ConversationStore::new(pool.clone());
    let conversation = conversations.new_conversation(user, now()).await.unwrap();
    sqlx::query(
        // The vectors as a plain table, as message vectors were stored before sqlite-vec.
        "CREATE TABLE bench_blobs (message_id TEXT PRIMARY KEY NOT NULL, vector BLOB NOT NULL)",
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
        from: Some(now() - chrono::Duration::days(400)),
        to: Some(now() + chrono::Duration::seconds(1)),
        ..HistorySearch::default()
    };
    let (from, to) = (
        search.from.unwrap().timestamp(),
        search.to.unwrap().timestamp(),
    );

    println!(
        "\n{:>9} | {:>12} | {:>12} | speed-up",
        "messages", "Rust scan", "sqlite-vec"
    );
    let mut built = 0;
    for size in SIZES {
        grow(&pool, user, &conversation, &mut random, built, size).await;
        built = size;

        let mut scan = Vec::new();
        let mut knn = Vec::new();
        for _ in 0..RUNS {
            let started = Instant::now();
            let rows: Vec<(String, Vec<u8>)> = sqlx::query_as(
                "SELECT m.id, b.vector FROM messages m
                 JOIN bench_blobs b ON b.message_id = m.id
                 WHERE m.user_id = ? AND m.role IN ('user', 'assistant')
                     AND m.content IS NOT NULL
                     AND m.created_at_unix >= ? AND m.created_at_unix < ?",
            )
            .bind(user.as_i64())
            .bind(from)
            .bind(to)
            .fetch_all(&pool)
            .await
            .unwrap();
            let scored = rows
                .iter()
                .filter_map(|(id, bytes)| Some((id, query.similarity(bytes)?)))
                .count();
            scan.push(started.elapsed());
            assert_eq!(scored, size);

            let started = Instant::now();
            let nearest = conversations
                .similar_messages(user, &search, None, &query)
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
