use chrono::{DateTime, NaiveDate, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, SqliteTransactionMode, TransactionOptions, TransactionTrait,
};
#[cfg(test)]
use sqlx::SqlitePool;

use crate::{entity::mood_entry as mood_entity, identity::UserId};

use super::{LogMoodOutcome, MoodEntry, MoodEntryId, MoodError, NewMoodEntry, Source};

const DATE_FORMAT: &str = "%Y-%m-%d";
/// The most entries one query returns: three a day for a month.
pub(crate) const MAX_LISTED: u64 = 93;

#[derive(Clone, Debug)]
pub(crate) struct MoodStore {
    db: DatabaseConnection,
}

impl MoodStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    /// Logs an entry. Repeating the same request with the same idempotency key returns the entry
    /// it logged; a different request with that key is a conflict.
    pub(crate) async fn log(&self, entry: &NewMoodEntry) -> Result<LogMoodOutcome, MoodError> {
        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let user_id = entry.user_id.as_i64();
        let existing = mood_entity::Entity::find()
            .filter(mood_entity::Column::UserId.eq(user_id))
            .filter(mood_entity::Column::IdempotencyKey.eq(&entry.idempotency_key))
            .one(&transaction)
            .await?;
        if let Some(row) = existing {
            let existing = MoodEntry::try_from(row)?;
            transaction.commit().await?;
            let same = existing.level == entry.level && existing.note == entry.note;
            return Ok(if same {
                LogMoodOutcome::Existing(existing)
            } else {
                LogMoodOutcome::IdempotencyConflict
            });
        }
        let id = MoodEntryId::new();
        let inserted = mood_entity::Entity::insert(mood_entity::ActiveModel {
            id: Set(id.to_string()),
            user_id: Set(user_id),
            level: Set(entry.level.as_str().to_owned()),
            note: Set(entry.note.clone()),
            local_date: Set(entry.local_date.format(DATE_FORMAT).to_string()),
            source: Set(entry.source.as_str().to_owned()),
            idempotency_key: Set(entry.idempotency_key.clone()),
            logged_at_unix: Set(entry.logged_at.timestamp()),
        })
        .exec_without_returning(&transaction)
        .await;
        if let Err(error) = inserted {
            return Err(if error.to_string().contains("mood daily limit reached") {
                MoodError::DailyLimit
            } else {
                error.into()
            });
        }
        let logged = fetch(&transaction, user_id, id)
            .await?
            .ok_or(MoodError::InvalidStoredValue("logged entry"))?;
        transaction.commit().await?;
        Ok(LogMoodOutcome::Created(logged))
    }

    /// Entries logged since `since`, newest first.
    pub(crate) async fn since(
        &self,
        user_id: UserId,
        since: DateTime<Utc>,
    ) -> Result<Vec<MoodEntry>, MoodError> {
        entries_since(&self.db, user_id, since).await
    }

    /// Deletes one entry for good. Returns whether there was one.
    pub(crate) async fn forget(&self, user_id: UserId, id: MoodEntryId) -> Result<bool, MoodError> {
        let deleted = mood_entity::Entity::delete_many()
            .filter(mood_entity::Column::Id.eq(id.to_string()))
            .filter(mood_entity::Column::UserId.eq(user_id.as_i64()))
            .exec(&self.db)
            .await?;
        Ok(deleted.rows_affected == 1)
    }

    /// Deletes every entry. Returns how many there were.
    pub(crate) async fn forget_all(&self, user_id: UserId) -> Result<u64, MoodError> {
        let deleted = mood_entity::Entity::delete_many()
            .filter(mood_entity::Column::UserId.eq(user_id.as_i64()))
            .exec(&self.db)
            .await?;
        Ok(deleted.rows_affected)
    }
}

/// Entries logged since `since`, newest first, on any connection, so a check-in claim can read
/// them inside its own transaction.
pub(crate) async fn entries_since<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    since: DateTime<Utc>,
) -> Result<Vec<MoodEntry>, MoodError> {
    mood_entity::Entity::find()
        .filter(mood_entity::Column::UserId.eq(user_id.as_i64()))
        .filter(mood_entity::Column::LoggedAtUnix.gt(since.timestamp()))
        .order_by_desc(mood_entity::Column::LoggedAtUnix)
        .limit(MAX_LISTED)
        .all(connection)
        .await?
        .into_iter()
        .map(MoodEntry::try_from)
        .collect()
}

async fn fetch<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    id: MoodEntryId,
) -> Result<Option<MoodEntry>, MoodError> {
    mood_entity::Entity::find_by_id(id.to_string())
        .filter(mood_entity::Column::UserId.eq(user_id))
        .one(connection)
        .await?
        .map(MoodEntry::try_from)
        .transpose()
}

impl TryFrom<mood_entity::Model> for MoodEntry {
    type Error = MoodError;

    fn try_from(row: mood_entity::Model) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row
                .id
                .parse()
                .map_err(|_| MoodError::InvalidStoredValue("id"))?,
            level: row
                .level
                .parse()
                .map_err(|_| MoodError::InvalidStoredValue("level"))?,
            note: row.note,
            local_date: NaiveDate::parse_from_str(&row.local_date, DATE_FORMAT)
                .map_err(|_| MoodError::InvalidStoredValue("local_date"))?,
            source: Source::try_from(row.source.as_str())?,
            logged_at: DateTime::from_timestamp(row.logged_at_unix, 0)
                .ok_or(MoodError::InvalidStoredValue("logged_at"))?,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use chrono::{TimeDelta, TimeZone};
    use sqlx::sqlite::SqliteConnectOptions;
    use tempfile::TempDir;

    use super::*;
    use crate::{
        identity::IdentityStore,
        mood::{MAX_PER_DAY, MoodLevel},
        storage::connect_with_options,
        transport::test_principal,
    };

    pub(crate) fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
            .single()
            .unwrap()
    }

    pub(crate) async fn test_store() -> (TempDir, SqlitePool, MoodStore, UserId, UserId) {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let owner = identities
            .bootstrap_admin(&test_principal("owner"), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id;
        let other = identities
            .bootstrap_admin(&test_principal("other"), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id;
        (directory, pool.clone(), MoodStore::new(pool), owner, other)
    }

    /// Logs `level` at `at`, with a key unique to that moment.
    pub(crate) async fn log(
        store: &MoodStore,
        user: UserId,
        level: MoodLevel,
        at: DateTime<Utc>,
    ) -> MoodEntry {
        let request = NewMoodEntry::new(
            user,
            level,
            Some("a note"),
            chrono_tz::UTC,
            Source::Owner,
            &format!("{}:{}", at.timestamp(), level.as_str()),
            at,
        )
        .unwrap();
        match store.log(&request).await.unwrap() {
            LogMoodOutcome::Created(entry) => entry,
            other => panic!("expected a new entry, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn logging_is_idempotent_capped_per_day_and_forgettable() {
        let (_directory, _pool, store, owner, other) = test_store().await;
        let request = NewMoodEntry::new(
            owner,
            MoodLevel::Low,
            Some("rough day"),
            chrono_tz::UTC,
            Source::Owner,
            "key",
            now(),
        )
        .unwrap();
        let LogMoodOutcome::Created(entry) = store.log(&request).await.unwrap() else {
            panic!("expected a new entry");
        };
        assert!(matches!(
            store.log(&request).await.unwrap(),
            LogMoodOutcome::Existing(existing) if existing.id == entry.id
        ));
        let changed = NewMoodEntry {
            level: MoodLevel::Great,
            ..request.clone()
        };
        assert!(matches!(
            store.log(&changed).await.unwrap(),
            LogMoodOutcome::IdempotencyConflict
        ));
        for index in 1..MAX_PER_DAY {
            log(
                &store,
                owner,
                MoodLevel::Okay,
                now() + TimeDelta::minutes(index as i64),
            )
            .await;
        }
        let one_more = NewMoodEntry {
            idempotency_key: "one more".into(),
            ..request
        };
        assert!(matches!(
            store.log(&one_more).await,
            Err(MoodError::DailyLimit)
        ));

        log(&store, other, MoodLevel::Great, now()).await;
        let mine = store
            .since(owner, now() - TimeDelta::days(1))
            .await
            .unwrap();
        assert_eq!(mine.len(), MAX_PER_DAY);
        assert_eq!(mine[0].level, MoodLevel::Okay, "newest first");

        assert!(!store.forget(other, entry.id).await.unwrap());
        assert!(store.forget(owner, entry.id).await.unwrap());
        assert_eq!(store.forget_all(owner).await.unwrap(), 2);
        assert_eq!(
            store
                .since(other, now() - TimeDelta::days(1))
                .await
                .unwrap()
                .len(),
            1
        );
    }
}
