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

use crate::identity::UserId;

use super::{
    MAX_SKILLS_PER_USER, Skill, SkillDraft, SkillError, SkillRevisionInfo, SkillSaveOutcome,
    SkillSummary, validate_name,
};

const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;

#[derive(Clone, Debug)]
pub(crate) struct SkillStore {
    db: DatabaseConnection,
}

#[derive(FromQueryResult)]
struct SkillRow {
    name: String,
    revision: i64,
    description: String,
    instructions: String,
    updated_at_unix: i64,
}

#[derive(FromQueryResult)]
struct SummaryRow {
    name: String,
    revision: i64,
    description: String,
}

#[derive(FromQueryResult)]
struct HistoryRow {
    revision: i64,
    description: String,
    restored_from: Option<i64>,
    created_at_unix: i64,
}

#[derive(FromQueryResult)]
struct CurrentRow {
    id: String,
    revision: i64,
}

#[derive(FromQueryResult)]
struct ReceiptRow {
    name: String,
    revision: i64,
    payload_sha256: String,
}

#[derive(FromQueryResult)]
struct Count {
    value: i64,
}

/// A new revision to append. `restored_from` marks a rollback.
struct NewRevision<'a> {
    skill_id: &'a str,
    revision: u64,
    description: &'a str,
    instructions: &'a str,
    restored_from: Option<u64>,
    key_hash: &'a str,
    payload_hash: &'a str,
}

impl SkillStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    /// Current revision of every skill the owner has, ordered by name.
    pub(crate) async fn list(&self, user_id: UserId) -> Result<Vec<SkillSummary>, SkillError> {
        require_active_user(&self.db, user_id).await?;
        SummaryRow::find_by_statement(statement(
            "SELECT s.name, s.revision, r.description
             FROM skills s JOIN skill_revisions r ON r.skill_id = s.id AND r.revision = s.revision
             WHERE s.user_id = ? ORDER BY s.name",
            [user_id.as_i64().into()],
        ))
        .all(&self.db)
        .await?
        .into_iter()
        .map(|row| {
            Ok(SkillSummary {
                name: row.name,
                revision: revision(row.revision)?,
                description: row.description,
            })
        })
        .collect()
    }

    /// The current revision, or a specific one when `revision` is given.
    pub(crate) async fn get(
        &self,
        user_id: UserId,
        name: &str,
        revision: Option<u64>,
    ) -> Result<Skill, SkillError> {
        let name = validate_name(name)?;
        require_active_user(&self.db, user_id).await?;
        let wanted = match revision {
            Some(value) => Some(to_i64(value)?),
            None => None,
        };
        let row = fetch_skill(&self.db, user_id, &name, wanted).await?;
        match (row, revision) {
            (Some(row), _) => skill_from_row(row),
            (None, Some(_)) if self.exists(user_id, &name).await? => {
                Err(SkillError::RevisionNotFound)
            }
            (None, _) => Err(SkillError::NotFound),
        }
    }

    /// All revisions of a skill, newest first.
    pub(crate) async fn history(
        &self,
        user_id: UserId,
        name: &str,
    ) -> Result<Vec<SkillRevisionInfo>, SkillError> {
        let name = validate_name(name)?;
        require_active_user(&self.db, user_id).await?;
        let rows = HistoryRow::find_by_statement(statement(
            "SELECT r.revision, r.description, r.restored_from, r.created_at_unix
             FROM skill_revisions r JOIN skills s ON s.id = r.skill_id AND s.user_id = r.user_id
             WHERE s.user_id = ? AND s.name = ? ORDER BY r.revision DESC",
            [user_id.as_i64().into(), name.into()],
        ))
        .all(&self.db)
        .await?;
        if rows.is_empty() {
            return Err(SkillError::NotFound);
        }
        rows.into_iter()
            .map(|row| {
                Ok(SkillRevisionInfo {
                    revision: revision(row.revision)?,
                    description: row.description,
                    restored_from: row.restored_from.map(revision).transpose()?,
                    created_at: timestamp(row.created_at_unix)?,
                })
            })
            .collect()
    }

    /// Creates the skill (`expected_revision` 0) or appends a revision to it. Replaying the
    /// same idempotency key returns the saved revision instead of saving twice.
    pub(crate) async fn save(
        &self,
        user_id: UserId,
        draft: &SkillDraft,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<SkillSaveOutcome, SkillError> {
        if idempotency_key.trim().is_empty() || idempotency_key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
            return Err(SkillError::InvalidIdempotencyKey);
        }
        let key_hash = hash(idempotency_key.as_bytes());
        let payload_hash = hash(
            serde_json::to_string(&(
                &draft.name,
                draft.expected_revision,
                &draft.description,
                &draft.instructions,
            ))
            .expect("skill drafts serialize")
            .as_bytes(),
        );
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(receipt) = ReceiptRow::find_by_statement(statement(
            "SELECT s.name, r.revision, r.payload_sha256
             FROM skill_revisions r JOIN skills s ON s.id = r.skill_id
             WHERE r.user_id = ? AND r.idempotency_key_sha256 = ?",
            [user_id.as_i64().into(), key_hash.clone().into()],
        ))
        .one(&transaction)
        .await?
        {
            if receipt.payload_sha256 != payload_hash {
                return Ok(SkillSaveOutcome::IdempotencyConflict);
            }
            let row = fetch_skill(&transaction, user_id, &receipt.name, Some(receipt.revision))
                .await?
                .ok_or(SkillError::InvalidStoredValue("replayed skill"))?;
            transaction.commit().await?;
            return Ok(SkillSaveOutcome::Replayed(skill_from_row(row)?));
        }

        let current = fetch_current(&transaction, user_id, &draft.name).await?;
        let actual = current
            .as_ref()
            .map_or(Ok(0), |row| revision(row.revision))?;
        if actual != draft.expected_revision {
            return Err(SkillError::StaleRevision {
                expected: draft.expected_revision,
                actual,
            });
        }
        let skill_id = match current {
            Some(row) => {
                advance(&transaction, user_id, &row.id, now).await?;
                row.id
            }
            None => {
                let count = Count::find_by_statement(statement(
                    "SELECT COUNT(*) AS value FROM skills WHERE user_id = ?",
                    [user_id.as_i64().into()],
                ))
                .one(&transaction)
                .await?
                .map_or(0, |row| row.value);
                if u64::try_from(count).unwrap_or(u64::MAX) >= MAX_SKILLS_PER_USER {
                    return Err(SkillError::Limit);
                }
                let id = Uuid::new_v4().to_string();
                transaction
                    .execute_raw(statement(
                        "INSERT INTO skills (id, user_id, name, revision, created_at_unix, updated_at_unix)
                         VALUES (?, ?, ?, 1, ?, ?)",
                        [
                            id.clone().into(),
                            user_id.as_i64().into(),
                            draft.name.clone().into(),
                            now.timestamp().into(),
                            now.timestamp().into(),
                        ],
                    ))
                    .await?;
                id
            }
        };
        append_revision(
            &transaction,
            user_id,
            NewRevision {
                skill_id: &skill_id,
                revision: actual + 1,
                description: &draft.description,
                instructions: &draft.instructions,
                restored_from: None,
                key_hash: &key_hash,
                payload_hash: &payload_hash,
            },
            now,
        )
        .await?;
        let row = fetch_skill(&transaction, user_id, &draft.name, None)
            .await?
            .ok_or(SkillError::InvalidStoredValue("saved skill"))?;
        transaction.commit().await?;
        Ok(SkillSaveOutcome::Applied(skill_from_row(row)?))
    }

    /// Makes an earlier revision current again by copying it into a new revision,
    /// so history stays append-only.
    pub(crate) async fn rollback(
        &self,
        user_id: UserId,
        name: &str,
        to_revision: u64,
        now: DateTime<Utc>,
    ) -> Result<Skill, SkillError> {
        let name = validate_name(name)?;
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let current = fetch_current(&transaction, user_id, &name)
            .await?
            .ok_or(SkillError::NotFound)?;
        let current_revision = revision(current.revision)?;
        if to_revision == current_revision {
            return Err(SkillError::AlreadyCurrent);
        }
        let target = fetch_skill(&transaction, user_id, &name, Some(to_i64(to_revision)?))
            .await?
            .ok_or(SkillError::RevisionNotFound)?;
        advance(&transaction, user_id, &current.id, now).await?;
        let key_hash = hash(Uuid::new_v4().as_bytes());
        append_revision(
            &transaction,
            user_id,
            NewRevision {
                skill_id: &current.id,
                revision: current_revision + 1,
                description: &target.description,
                instructions: &target.instructions,
                restored_from: Some(to_revision),
                key_hash: &key_hash,
                payload_hash: &key_hash,
            },
            now,
        )
        .await?;
        let row = fetch_skill(&transaction, user_id, &name, None)
            .await?
            .ok_or(SkillError::InvalidStoredValue("restored skill"))?;
        transaction.commit().await?;
        skill_from_row(row)
    }

    /// Deletes the skill and all of its revisions.
    pub(crate) async fn delete(&self, user_id: UserId, name: &str) -> Result<(), SkillError> {
        let name = validate_name(name)?;
        require_active_user(&self.db, user_id).await?;
        let result = self
            .db
            .execute_raw(statement(
                "DELETE FROM skills WHERE user_id = ? AND name = ?",
                [user_id.as_i64().into(), name.into()],
            ))
            .await?;
        if result.rows_affected() == 0 {
            Err(SkillError::NotFound)
        } else {
            Ok(())
        }
    }

    async fn exists(&self, user_id: UserId, name: &str) -> Result<bool, SkillError> {
        Ok(fetch_current(&self.db, user_id, name).await?.is_some())
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, SkillError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
    }
}

fn statement<const N: usize>(sql: &str, values: [Value; N]) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, sql, values)
}

async fn require_active_user<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), SkillError> {
    Count::find_by_statement(statement(
        "SELECT id AS value FROM users WHERE id = ? AND status = 'active'",
        [user_id.as_i64().into()],
    ))
    .one(connection)
    .await?
    .map(|_| ())
    .ok_or(SkillError::Forbidden)
}

async fn fetch_current<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    name: &str,
) -> Result<Option<CurrentRow>, SkillError> {
    Ok(CurrentRow::find_by_statement(statement(
        "SELECT id, revision FROM skills WHERE user_id = ? AND name = ?",
        [user_id.as_i64().into(), name.into()],
    ))
    .one(connection)
    .await?)
}

/// Reads one revision of a skill; `None` means the current one.
async fn fetch_skill<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    name: &str,
    revision: Option<i64>,
) -> Result<Option<SkillRow>, SkillError> {
    Ok(SkillRow::find_by_statement(statement(
        "SELECT s.name, r.revision, r.description, r.instructions, s.updated_at_unix
         FROM skills s JOIN skill_revisions r ON r.skill_id = s.id AND r.user_id = s.user_id
         WHERE s.user_id = ? AND s.name = ? AND r.revision = coalesce(?, s.revision)",
        [user_id.as_i64().into(), name.into(), revision.into()],
    ))
    .one(connection)
    .await?)
}

async fn advance<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    skill_id: &str,
    now: DateTime<Utc>,
) -> Result<(), SkillError> {
    connection
        .execute_raw(statement(
            "UPDATE skills SET revision = revision + 1, updated_at_unix = max(updated_at_unix, ?)
             WHERE id = ? AND user_id = ?",
            [
                now.timestamp().into(),
                skill_id.into(),
                user_id.as_i64().into(),
            ],
        ))
        .await?;
    Ok(())
}

async fn append_revision<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    new: NewRevision<'_>,
    now: DateTime<Utc>,
) -> Result<(), SkillError> {
    let restored_from = match new.restored_from {
        Some(value) => Some(to_i64(value)?),
        None => None,
    };
    connection
        .execute_raw(statement(
            "INSERT INTO skill_revisions (skill_id, user_id, revision, description, instructions,
                 restored_from, idempotency_key_sha256, payload_sha256, created_at_unix)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            [
                new.skill_id.into(),
                user_id.as_i64().into(),
                to_i64(new.revision)?.into(),
                new.description.into(),
                new.instructions.into(),
                restored_from.into(),
                new.key_hash.into(),
                new.payload_hash.into(),
                now.timestamp().into(),
            ],
        ))
        .await?;
    Ok(())
}

fn skill_from_row(row: SkillRow) -> Result<Skill, SkillError> {
    Ok(Skill {
        name: row.name,
        revision: revision(row.revision)?,
        description: row.description,
        instructions: row.instructions,
        updated_at: timestamp(row.updated_at_unix)?,
    })
}

fn revision(value: i64) -> Result<u64, SkillError> {
    u64::try_from(value)
        .ok()
        .filter(|value| *value >= 1)
        .ok_or(SkillError::InvalidStoredValue("revision"))
}

fn to_i64(value: u64) -> Result<i64, SkillError> {
    i64::try_from(value).map_err(|_| SkillError::RevisionNotFound)
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, SkillError> {
    DateTime::from_timestamp(value, 0).ok_or(SkillError::InvalidStoredValue("timestamp"))
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        identity::IdentityStore,
        storage::connect_with_options,
        transport::{ExternalId, Principal, Transport},
    };

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap()
    }

    fn draft(expected_revision: u64, instructions: &str) -> SkillDraft {
        SkillDraft::new(
            "compare-listing",
            expected_revision,
            "Compare a rental listing",
            instructions,
        )
        .unwrap()
    }

    fn applied(outcome: SkillSaveOutcome) -> Skill {
        match outcome {
            SkillSaveOutcome::Applied(skill) => skill,
            other => panic!("expected applied, got {other:?}"),
        }
    }

    async fn test_store() -> (tempfile::TempDir, SqlitePool, SkillStore, UserId) {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let owner = add_user(&pool, "owner").await;
        (directory, pool.clone(), SkillStore::new(pool), owner)
    }

    async fn add_user(pool: &SqlitePool, external_id: &str) -> UserId {
        IdentityStore::new(pool.clone())
            .bootstrap_admin(
                &Principal::new(Transport::telegram(), ExternalId::new(external_id).unwrap()),
                chrono_tz::UTC,
                now(),
            )
            .await
            .unwrap()
            .id
    }

    #[tokio::test]
    async fn saves_are_revisioned_idempotent_and_reject_stale_revisions() {
        let (_dir, _pool, store, owner) = test_store().await;
        let first = applied(
            store
                .save(owner, &draft(0, "Rent"), "k1", now())
                .await
                .unwrap(),
        );
        assert_eq!(first.revision, 1);

        let replay = store
            .save(owner, &draft(0, "Rent"), "k1", now())
            .await
            .unwrap();
        assert_eq!(replay, SkillSaveOutcome::Replayed(first.clone()));
        assert_eq!(
            store
                .save(owner, &draft(0, "Other"), "k1", now())
                .await
                .unwrap(),
            SkillSaveOutcome::IdempotencyConflict
        );

        assert!(matches!(
            store
                .save(owner, &draft(0, "Rent, fees"), "k2", now())
                .await,
            Err(SkillError::StaleRevision {
                expected: 0,
                actual: 1
            })
        ));
        let second = applied(
            store
                .save(owner, &draft(1, "Rent, fees"), "k3", now())
                .await
                .unwrap(),
        );
        assert_eq!(second.revision, 2);
        assert_eq!(
            store
                .get(owner, "compare-listing", Some(1))
                .await
                .unwrap()
                .instructions,
            "Rent"
        );
        assert_eq!(
            store
                .get(owner, "Compare-Listing", None)
                .await
                .unwrap()
                .instructions,
            "Rent, fees"
        );
        assert!(matches!(
            store.get(owner, "compare-listing", Some(9)).await,
            Err(SkillError::RevisionNotFound)
        ));
    }

    #[tokio::test]
    async fn rollback_appends_a_copy_and_history_records_it() {
        let (_dir, _pool, store, owner) = test_store().await;
        store
            .save(owner, &draft(0, "Rent"), "k1", now())
            .await
            .unwrap();
        store
            .save(owner, &draft(1, "Rent, fees"), "k2", now())
            .await
            .unwrap();
        assert!(matches!(
            store.rollback(owner, "compare-listing", 2, now()).await,
            Err(SkillError::AlreadyCurrent)
        ));
        let restored = store
            .rollback(owner, "compare-listing", 1, now())
            .await
            .unwrap();
        assert_eq!(
            (restored.revision, restored.instructions.as_str()),
            (3, "Rent")
        );

        let history = store.history(owner, "compare-listing").await.unwrap();
        let revisions: Vec<_> = history
            .iter()
            .map(|r| (r.revision, r.restored_from))
            .collect();
        assert_eq!(revisions, [(3, Some(1)), (2, None), (1, None)]);
    }

    #[tokio::test]
    async fn skills_are_private_to_their_owner_and_deletable() {
        let (_dir, pool, store, owner) = test_store().await;
        let other = add_user(&pool, "other").await;
        store
            .save(owner, &draft(0, "Rent"), "k1", now())
            .await
            .unwrap();

        assert!(store.list(other).await.unwrap().is_empty());
        assert!(matches!(
            store.get(other, "compare-listing", None).await,
            Err(SkillError::NotFound)
        ));
        assert!(matches!(
            store.delete(other, "compare-listing").await,
            Err(SkillError::NotFound)
        ));
        // The same name and idempotency key are independent per owner.
        applied(
            store
                .save(other, &draft(0, "Commute"), "k1", now())
                .await
                .unwrap(),
        );

        let listed = store.list(owner).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].description, "Compare a rental listing");
        store.delete(owner, "compare-listing").await.unwrap();
        assert!(store.list(owner).await.unwrap().is_empty());
        assert_eq!(store.list(other).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn the_per_owner_limit_is_enforced() {
        let (_dir, _pool, store, owner) = test_store().await;
        for index in 0..MAX_SKILLS_PER_USER {
            let draft = SkillDraft::new(&format!("skill-{index}"), 0, "d", "i").unwrap();
            applied(
                store
                    .save(owner, &draft, &format!("k{index}"), now())
                    .await
                    .unwrap(),
            );
        }
        let extra = SkillDraft::new("one-more", 0, "d", "i").unwrap();
        assert!(matches!(
            store.save(owner, &extra, "extra", now()).await,
            Err(SkillError::Limit)
        ));
    }
}
