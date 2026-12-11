//! Revisioned storage for the companion's self. Revisions are append-only: an edit, an approved
//! proposal, a rollback, and an undo each add one, so history never loses text.

use chrono::{DateTime, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, SqliteTransactionMode,
    Statement, TransactionOptions, TransactionTrait, Value,
};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::SqlitePool;
use uuid::Uuid;

use super::{CompanionError, CompanionSelf, SaveOutcome, SelfFields, SelfRevision, Source};
use crate::identity::UserId;

const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;

#[derive(Clone, Debug)]
pub(crate) struct CompanionStore {
    db: DatabaseConnection,
}

#[derive(FromQueryResult)]
pub(super) struct RevisionRow {
    pub(super) revision: i64,
    pub(super) name: Option<String>,
    pub(super) traits_json: String,
    pub(super) interests_json: String,
    pub(super) about_me: Option<String>,
    pub(super) about_you: Option<String>,
    pub(super) source: String,
    pub(super) restored_from: Option<i64>,
    pub(super) created_at_unix: i64,
}

#[derive(FromQueryResult)]
struct ReceiptRow {
    revision: i64,
    payload_sha256: String,
}

#[derive(FromQueryResult)]
struct ActiveUser {
    id: i64,
}

const SELECT_REVISION: &str = "SELECT revision, name, traits_json, interests_json, about_me,
         about_you, source, restored_from, created_at_unix
     FROM companion_self_revisions";

impl CompanionStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    /// The current self, or the empty self at revision 0.
    pub(crate) async fn current(&self, user_id: UserId) -> Result<CompanionSelf, CompanionError> {
        require_active_user(&self.db, user_id).await?;
        current(&self.db, user_id).await
    }

    pub(crate) async fn revision(
        &self,
        user_id: UserId,
        revision: u64,
    ) -> Result<SelfRevision, CompanionError> {
        require_active_user(&self.db, user_id).await?;
        fetch_revision(&self.db, user_id, revision)
            .await?
            .ok_or(CompanionError::RevisionNotFound)
    }

    /// Every revision, newest first.
    pub(crate) async fn history(
        &self,
        user_id: UserId,
    ) -> Result<Vec<SelfRevision>, CompanionError> {
        require_active_user(&self.db, user_id).await?;
        all_revisions(&self.db, user_id, "DESC").await
    }

    /// Saves `fields` as the next revision when the current one is still `expected_revision`.
    /// Replaying an idempotency key returns the revision it saved instead of saving twice.
    pub(crate) async fn save(
        &self,
        user_id: UserId,
        fields: SelfFields,
        expected_revision: u64,
        source: Source,
        idempotency_key: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<SaveOutcome, CompanionError> {
        let fields = fields.validated()?;
        let key_hash = match idempotency_key {
            Some(key) if key.trim().is_empty() || key.len() > MAX_IDEMPOTENCY_KEY_BYTES => {
                return Err(CompanionError::InvalidIdempotencyKey);
            }
            Some(key) => hash(key.as_bytes()),
            None => hash(Uuid::new_v4().as_bytes()),
        };
        let payload_hash = hash(
            serde_json::to_string(&(&fields, expected_revision, source))
                .expect("companion fields serialize")
                .as_bytes(),
        );
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(receipt) = ReceiptRow::find_by_statement(statement(
            "SELECT revision, payload_sha256 FROM companion_self_revisions
             WHERE user_id = ? AND idempotency_key_sha256 = ?",
            [user_id.as_i64().into(), key_hash.clone().into()],
        ))
        .one(&transaction)
        .await?
        {
            if receipt.payload_sha256 != payload_hash {
                return Ok(SaveOutcome::IdempotencyConflict);
            }
            let saved = fetch_revision(&transaction, user_id, revision(receipt.revision)?)
                .await?
                .ok_or(CompanionError::InvalidStoredValue("replayed revision"))?;
            transaction.commit().await?;
            return Ok(SaveOutcome::Replayed(CompanionSelf {
                revision: saved.revision,
                fields: saved.fields,
            }));
        }
        let actual = current(&transaction, user_id).await?.revision;
        if actual != expected_revision {
            return Err(CompanionError::StaleRevision {
                expected: expected_revision,
                actual,
            });
        }
        let saved = CompanionSelf {
            revision: actual + 1,
            fields,
        };
        insert(
            &transaction,
            user_id,
            &saved,
            source,
            None,
            &key_hash,
            &payload_hash,
            now,
        )
        .await?;
        transaction.commit().await?;
        Ok(SaveOutcome::Applied(saved))
    }

    /// Makes an earlier revision (0 for the empty self) current again by copying it into a new
    /// owner revision, so history stays append-only.
    pub(crate) async fn rollback(
        &self,
        user_id: UserId,
        to_revision: u64,
        now: DateTime<Utc>,
    ) -> Result<CompanionSelf, CompanionError> {
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let current = fetch_latest(&transaction, user_id).await?;
        let restored = restore(&transaction, user_id, current, to_revision, now).await?;
        transaction.commit().await?;
        Ok(restored)
    }

    /// Restores the state before the latest change. Undoing an undo steps further back rather
    /// than redoing, so repeated undos walk back through history.
    pub(crate) async fn undo(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<CompanionSelf, CompanionError> {
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let current = fetch_latest(&transaction, user_id).await?;
        let target = current
            .as_ref()
            .map(|latest| latest.restored_from.unwrap_or(latest.revision))
            .and_then(|state| state.checked_sub(1))
            .ok_or(CompanionError::NothingToUndo)?;
        let restored = restore(&transaction, user_id, current, target, now).await?;
        transaction.commit().await?;
        Ok(restored)
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, CompanionError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
    }
}

async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    current: Option<SelfRevision>,
    to_revision: u64,
    now: DateTime<Utc>,
) -> Result<CompanionSelf, CompanionError> {
    let current_revision = current.as_ref().map_or(0, |latest| latest.revision);
    if to_revision > current_revision {
        return Err(CompanionError::RevisionNotFound);
    }
    if to_revision == current_revision {
        return Err(CompanionError::AlreadyCurrent);
    }
    let fields = if to_revision == 0 {
        SelfFields::default()
    } else {
        fetch_revision(connection, user_id, to_revision)
            .await?
            .ok_or(CompanionError::RevisionNotFound)?
            .fields
    };
    let restored = CompanionSelf {
        revision: current_revision + 1,
        fields,
    };
    let key_hash = hash(Uuid::new_v4().as_bytes());
    insert(
        connection,
        user_id,
        &restored,
        Source::Owner,
        Some(to_revision),
        &key_hash,
        &key_hash,
        now,
    )
    .await?;
    Ok(restored)
}

#[allow(clippy::too_many_arguments)]
async fn insert<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    saved: &CompanionSelf,
    source: Source,
    restored_from: Option<u64>,
    key_hash: &str,
    payload_hash: &str,
    now: DateTime<Utc>,
) -> Result<(), CompanionError> {
    let fields = &saved.fields;
    connection
        .execute_raw(statement(
            "INSERT INTO companion_self_revisions (user_id, revision, name, traits_json,
                 interests_json, about_me, about_you, source, restored_from,
                 idempotency_key_sha256, payload_sha256, created_at_unix)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            [
                user_id.as_i64().into(),
                to_i64(saved.revision)?.into(),
                fields.name.clone().into(),
                list_json(&fields.traits).into(),
                list_json(&fields.interests).into(),
                fields.about_me.clone().into(),
                fields.about_you.clone().into(),
                source.as_str().into(),
                restored_from.map(to_i64).transpose()?.into(),
                key_hash.into(),
                payload_hash.into(),
                now.timestamp().into(),
            ],
        ))
        .await?;
    Ok(())
}

async fn current<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<CompanionSelf, CompanionError> {
    Ok(fetch_latest(connection, user_id)
        .await?
        .map(|latest| CompanionSelf {
            revision: latest.revision,
            fields: latest.fields,
        })
        .unwrap_or_default())
}

async fn fetch_latest<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<Option<SelfRevision>, CompanionError> {
    RevisionRow::find_by_statement(statement(
        &format!("{SELECT_REVISION} WHERE user_id = ? ORDER BY revision DESC LIMIT 1"),
        [user_id.as_i64().into()],
    ))
    .one(connection)
    .await?
    .map(revision_from_row)
    .transpose()
}

async fn fetch_revision<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    wanted: u64,
) -> Result<Option<SelfRevision>, CompanionError> {
    RevisionRow::find_by_statement(statement(
        &format!("{SELECT_REVISION} WHERE user_id = ? AND revision = ?"),
        [user_id.as_i64().into(), to_i64(wanted)?.into()],
    ))
    .one(connection)
    .await?
    .map(revision_from_row)
    .transpose()
}

/// Every revision in `order` ("ASC" or "DESC").
pub(super) async fn all_revisions<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    order: &'static str,
) -> Result<Vec<SelfRevision>, CompanionError> {
    RevisionRow::find_by_statement(statement(
        &format!("{SELECT_REVISION} WHERE user_id = ? ORDER BY revision {order}"),
        [user_id.as_i64().into()],
    ))
    .all(connection)
    .await?
    .into_iter()
    .map(revision_from_row)
    .collect()
}

pub(super) fn revision_from_row(row: RevisionRow) -> Result<SelfRevision, CompanionError> {
    let list = |json: &str| {
        serde_json::from_str::<Vec<String>>(json)
            .map_err(|_| CompanionError::InvalidStoredValue("list"))
    };
    Ok(SelfRevision {
        revision: revision(row.revision)?,
        fields: SelfFields {
            name: row.name,
            traits: list(&row.traits_json)?,
            interests: list(&row.interests_json)?,
            about_me: row.about_me,
            about_you: row.about_you,
        },
        source: Source::parse(&row.source).ok_or(CompanionError::InvalidStoredValue("source"))?,
        restored_from: row
            .restored_from
            .map(|value| {
                u64::try_from(value).map_err(|_| CompanionError::InvalidStoredValue("restored"))
            })
            .transpose()?,
        created_at: DateTime::from_timestamp(row.created_at_unix, 0)
            .ok_or(CompanionError::InvalidStoredValue("timestamp"))?,
    })
}

pub(super) fn list_json(items: &[String]) -> String {
    serde_json::to_string(items).expect("string lists serialize")
}

fn statement<const N: usize>(sql: &str, values: [Value; N]) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, sql, values)
}

async fn require_active_user<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), CompanionError> {
    ActiveUser::find_by_statement(statement(
        "SELECT id FROM users WHERE id = ? AND status = 'active'",
        [user_id.as_i64().into()],
    ))
    .one(connection)
    .await?
    .filter(|row| row.id == user_id.as_i64())
    .map(|_| ())
    .ok_or(CompanionError::Forbidden)
}

fn revision(value: i64) -> Result<u64, CompanionError> {
    u64::try_from(value)
        .ok()
        .filter(|value| *value >= 1)
        .ok_or(CompanionError::InvalidStoredValue("revision"))
}

fn to_i64(value: u64) -> Result<i64, CompanionError> {
    i64::try_from(value).map_err(|_| CompanionError::RevisionNotFound)
}

pub(super) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
pub(crate) mod tests {
    use chrono::TimeZone;
    use sqlx::sqlite::SqliteConnectOptions;

    use super::*;
    use crate::{
        identity::IdentityStore, storage::connect_with_options, transport::test_principal,
    };

    pub(crate) fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap()
    }

    pub(crate) async fn test_store() -> (tempfile::TempDir, SqlitePool, CompanionStore, UserId) {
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
            .bootstrap_admin(&test_principal("companion-owner"), chrono_tz::UTC, now())
            .await
            .unwrap();
        let store = CompanionStore::new(pool.clone());
        (directory, pool, store, user.id)
    }

    fn named(name: &str) -> SelfFields {
        SelfFields {
            name: Some(name.into()),
            ..SelfFields::default()
        }
    }

    fn applied(outcome: SaveOutcome) -> CompanionSelf {
        match outcome {
            SaveOutcome::Applied(saved) => saved,
            other => panic!("expected a new revision, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn saves_are_revisioned_idempotent_and_reject_stale_revisions() {
        let (_directory, _pool, store, user) = test_store().await;
        assert_eq!(store.current(user).await.unwrap(), CompanionSelf::default());

        let first = applied(
            store
                .save(user, named("Juno"), 0, Source::Owner, Some("k1"), now())
                .await
                .unwrap(),
        );
        assert_eq!(first.revision, 1);
        assert!(matches!(
            store
                .save(user, named("Juno"), 0, Source::Owner, Some("k1"), now())
                .await
                .unwrap(),
            SaveOutcome::Replayed(replayed) if replayed == first
        ));
        assert!(matches!(
            store
                .save(user, named("Other"), 0, Source::Owner, Some("k1"), now())
                .await
                .unwrap(),
            SaveOutcome::IdempotencyConflict
        ));
        assert!(matches!(
            store
                .save(user, named("Late"), 0, Source::Companion, None, now())
                .await,
            Err(CompanionError::StaleRevision {
                expected: 0,
                actual: 1
            })
        ));
        assert!(matches!(
            store
                .save(user, named(&"x".repeat(40)), 1, Source::Owner, None, now())
                .await,
            Err(CompanionError::InvalidName)
        ));

        applied(
            store
                .save(user, named("Vega"), 1, Source::Companion, None, now())
                .await
                .unwrap(),
        );
        let history = store.history(user).await.unwrap();
        assert_eq!(
            history
                .iter()
                .map(|entry| (entry.revision, entry.source, entry.fields.name.as_deref()))
                .collect::<Vec<_>>(),
            [
                (2, Source::Companion, Some("Vega")),
                (1, Source::Owner, Some("Juno"))
            ]
        );
    }

    #[tokio::test]
    async fn undo_walks_back_and_rollback_copies_an_earlier_revision() {
        let (_directory, _pool, store, user) = test_store().await;
        assert!(matches!(
            store.undo(user, now()).await,
            Err(CompanionError::NothingToUndo)
        ));
        for (expected, name) in ["Ada", "Bea", "Cy"].into_iter().enumerate() {
            applied(
                store
                    .save(
                        user,
                        named(name),
                        expected as u64,
                        Source::Owner,
                        None,
                        now(),
                    )
                    .await
                    .unwrap(),
            );
        }

        let undone = store.undo(user, now()).await.unwrap();
        assert_eq!(
            (undone.revision, undone.fields.name.as_deref()),
            (4, Some("Bea"))
        );
        let undone = store.undo(user, now()).await.unwrap();
        assert_eq!(
            (undone.revision, undone.fields.name.as_deref()),
            (5, Some("Ada"))
        );
        let undone = store.undo(user, now()).await.unwrap();
        assert_eq!(undone.fields, SelfFields::default());
        assert!(matches!(
            store.undo(user, now()).await,
            Err(CompanionError::NothingToUndo)
        ));

        let restored = store.rollback(user, 3, now()).await.unwrap();
        assert_eq!(restored.fields.name.as_deref(), Some("Cy"));
        let latest = store.revision(user, restored.revision).await.unwrap();
        assert_eq!(
            (latest.source, latest.restored_from),
            (Source::Owner, Some(3))
        );
        assert!(matches!(
            store.rollback(user, restored.revision, now()).await,
            Err(CompanionError::AlreadyCurrent)
        ));
        assert!(matches!(
            store.rollback(user, 99, now()).await,
            Err(CompanionError::RevisionNotFound)
        ));
    }

    #[tokio::test]
    async fn the_self_is_private_to_its_owner_and_the_database_enforces_limits() {
        let (_directory, pool, store, user) = test_store().await;
        applied(
            store
                .save(user, named("Juno"), 0, Source::Owner, None, now())
                .await
                .unwrap(),
        );
        let other = UserId::from_i64(user.as_i64() + 1);
        assert!(matches!(
            store.current(other).await,
            Err(CompanionError::Forbidden)
        ));

        let oversized = sqlx::query(
            "INSERT INTO companion_self_revisions (user_id, revision, traits_json, interests_json,
                 about_you, source, idempotency_key_sha256, payload_sha256, created_at_unix)
             VALUES (?, 2, '[]', '[]', ?, 'owner', ?, ?, 0)",
        )
        .bind(user.as_i64())
        .bind("y".repeat(601))
        .bind("a".repeat(64))
        .bind("b".repeat(64))
        .execute(&pool)
        .await;
        assert!(oversized.is_err());
        let out_of_order = sqlx::query(
            "INSERT INTO companion_self_revisions (user_id, revision, traits_json, interests_json,
                 source, idempotency_key_sha256, payload_sha256, created_at_unix)
             VALUES (?, 5, '[]', '[]', 'owner', ?, ?, 0)",
        )
        .bind(user.as_i64())
        .bind("c".repeat(64))
        .bind("d".repeat(64))
        .execute(&pool)
        .await;
        assert!(out_of_order.is_err());
        assert!(
            sqlx::query("UPDATE companion_self_revisions SET name = 'x'")
                .execute(&pool)
                .await
                .is_err()
        );
    }
}
