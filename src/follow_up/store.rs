use chrono::{DateTime, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, SqliteTransactionMode, Statement,
    TransactionOptions, TransactionTrait, sea_query::Expr,
};
#[cfg(test)]
use sqlx::SqlitePool;

use crate::{entity::follow_up as follow_up_entity, identity::UserId};

use super::{
    CancelFollowUpOutcome, CreateFollowUpOutcome, EXPIRY, FollowUp, FollowUpError, FollowUpId,
    FollowUpStatus, MAX_SETTLED_LISTED, NewFollowUp,
};

#[derive(Clone, Debug)]
pub(crate) struct FollowUpStore {
    db: DatabaseConnection,
}

impl FollowUpStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, FollowUpError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
    }

    /// Schedules a follow-up. Repeating the same request with the same idempotency key returns
    /// the follow-up it created; a different request with that key is a conflict.
    pub(crate) async fn create_idempotent(
        &self,
        follow_up: &NewFollowUp,
    ) -> Result<CreateFollowUpOutcome, FollowUpError> {
        let transaction = self.begin_immediate().await?;
        let user_id = follow_up.user_id.as_i64();
        let existing = follow_up_entity::Entity::find()
            .filter(follow_up_entity::Column::UserId.eq(user_id))
            .filter(follow_up_entity::Column::CreationIdempotencyKey.eq(&follow_up.idempotency_key))
            .one(&transaction)
            .await?;
        if let Some(row) = existing {
            let existing = FollowUp::try_from(row)?;
            transaction.commit().await?;
            let same = existing.topic == follow_up.topic
                && existing.note == follow_up.note
                && existing.check_in_at.timestamp() == follow_up.check_in_at.timestamp();
            return Ok(if same {
                CreateFollowUpOutcome::Existing(existing)
            } else {
                CreateFollowUpOutcome::IdempotencyConflict
            });
        }

        let id = FollowUpId::new();
        let inserted = follow_up_entity::Entity::insert(follow_up_entity::ActiveModel {
            id: Set(id.to_string()),
            user_id: Set(user_id),
            topic: Set(follow_up.topic.clone()),
            note: Set(follow_up.note.clone()),
            check_in_at_unix: Set(follow_up.check_in_at.timestamp()),
            status: Set(FollowUpStatus::Scheduled.as_str().to_owned()),
            creation_idempotency_key: Set(follow_up.idempotency_key.clone()),
            created_at_unix: Set(follow_up.created_at.timestamp()),
            terminal_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
        .await;
        if let Err(error) = inserted {
            return Err(if error.to_string().contains("follow-up limit reached") {
                FollowUpError::Limit
            } else {
                error.into()
            });
        }
        let created = fetch(&transaction, user_id, id)
            .await?
            .ok_or(FollowUpError::NotFound)?;
        transaction.commit().await?;
        Ok(CreateFollowUpOutcome::Created(created))
    }

    /// Scheduled follow-ups, soonest first, then the most recently settled ones.
    pub(crate) async fn list(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<Vec<FollowUp>, FollowUpError> {
        let transaction = self.begin_immediate().await?;
        expire_overdue(&transaction, Some(user_id), now).await?;
        let scheduled = follow_up_entity::Entity::find()
            .filter(follow_up_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(follow_up_entity::Column::Status.eq(FollowUpStatus::Scheduled.as_str()))
            .order_by_asc(follow_up_entity::Column::CheckInAtUnix)
            .order_by_asc(follow_up_entity::Column::Id)
            .all(&transaction)
            .await?;
        let settled = follow_up_entity::Entity::find()
            .filter(follow_up_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(follow_up_entity::Column::Status.ne(FollowUpStatus::Scheduled.as_str()))
            .order_by_desc(follow_up_entity::Column::TerminalAtUnix)
            .order_by_asc(follow_up_entity::Column::Id)
            .limit(MAX_SETTLED_LISTED)
            .all(&transaction)
            .await?;
        transaction.commit().await?;
        scheduled
            .into_iter()
            .chain(settled)
            .map(FollowUp::try_from)
            .collect()
    }

    pub(crate) async fn scheduled_count(&self, user_id: UserId) -> Result<u64, FollowUpError> {
        Ok(follow_up_entity::Entity::find()
            .filter(follow_up_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(follow_up_entity::Column::Status.eq(FollowUpStatus::Scheduled.as_str()))
            .count(&self.db)
            .await?)
    }

    pub(crate) async fn find(
        &self,
        user_id: UserId,
        id: FollowUpId,
    ) -> Result<Option<FollowUp>, FollowUpError> {
        fetch(&self.db, user_id.as_i64(), id).await
    }

    /// Cancels a scheduled follow-up. A run already generating its message notices the
    /// cancellation before delivery and is suppressed.
    pub(crate) async fn cancel(
        &self,
        user_id: UserId,
        id: FollowUpId,
        now: DateTime<Utc>,
    ) -> Result<CancelFollowUpOutcome, FollowUpError> {
        let transaction = self.begin_immediate().await?;
        expire_overdue(&transaction, Some(user_id), now).await?;
        let updated = follow_up_entity::Entity::update_many()
            .col_expr(
                follow_up_entity::Column::Status,
                Expr::value(FollowUpStatus::Cancelled.as_str()),
            )
            .col_expr(
                follow_up_entity::Column::TerminalAtUnix,
                Expr::value(now.timestamp()),
            )
            .filter(follow_up_entity::Column::Id.eq(id.to_string()))
            .filter(follow_up_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(follow_up_entity::Column::Status.eq(FollowUpStatus::Scheduled.as_str()))
            .exec(&transaction)
            .await?;
        let follow_up = fetch(&transaction, user_id.as_i64(), id)
            .await?
            .ok_or(FollowUpError::NotFound)?;
        transaction.commit().await?;
        Ok(if updated.rows_affected == 1 {
            CancelFollowUpOutcome::Cancelled(follow_up)
        } else {
            CancelFollowUpOutcome::AlreadySettled(follow_up)
        })
    }
}

/// Marks follow-ups that could not be asked within [`EXPIRY`] of their time as expired, unless a
/// check-in about them is still being generated or delivered.
pub(crate) async fn expire_overdue<C: ConnectionTrait>(
    connection: &C,
    user_id: Option<UserId>,
    now: DateTime<Utc>,
) -> Result<(), sea_orm::DbErr> {
    let user_id = user_id.map(UserId::as_i64);
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            UPDATE follow_ups
            SET status = 'expired', terminal_at_unix = ?
            WHERE status = 'scheduled' AND check_in_at_unix <= ?
                AND (? IS NULL OR user_id = ?)
                AND NOT EXISTS (
                    SELECT 1 FROM proactive_runs
                    WHERE proactive_runs.follow_up_id = follow_ups.id
                        AND proactive_runs.user_id = follow_ups.user_id
                        AND proactive_runs.status IN ('pending', 'running', 'queued')
                )
            "#,
            [
                now.timestamp().into(),
                (now - EXPIRY).timestamp().into(),
                user_id.into(),
                user_id.into(),
            ],
        ))
        .await?;
    Ok(())
}

async fn fetch<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    id: FollowUpId,
) -> Result<Option<FollowUp>, FollowUpError> {
    follow_up_entity::Entity::find_by_id(id.to_string())
        .filter(follow_up_entity::Column::UserId.eq(user_id))
        .one(connection)
        .await?
        .map(FollowUp::try_from)
        .transpose()
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, FollowUpError> {
    DateTime::from_timestamp(value, 0).ok_or(FollowUpError::InvalidStoredValue("timestamp"))
}

impl TryFrom<follow_up_entity::Model> for FollowUp {
    type Error = FollowUpError;

    fn try_from(row: follow_up_entity::Model) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row
                .id
                .parse()
                .map_err(|_| FollowUpError::InvalidStoredValue("id"))?,
            topic: row.topic,
            note: row.note,
            check_in_at: timestamp(row.check_in_at_unix)?,
            status: FollowUpStatus::try_from(row.status.as_str())?,
            created_at: timestamp(row.created_at_unix)?,
            settled_at: row.terminal_at_unix.map(timestamp).transpose()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone};
    use sqlx::sqlite::SqliteConnectOptions;
    use tempfile::TempDir;

    use super::*;
    use crate::{
        follow_up::{MAX_SCHEDULED, NewFollowUp},
        identity::IdentityStore,
        storage::connect_with_options,
        transport::test_principal,
    };

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0)
            .single()
            .unwrap()
    }

    async fn test_store() -> (TempDir, SqlitePool, FollowUpStore, UserId, UserId) {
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
            .unwrap();
        let other = identities
            .bootstrap_admin(&test_principal("other"), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id;
        (
            directory,
            pool.clone(),
            FollowUpStore::new(pool),
            owner.id,
            other,
        )
    }

    fn new_follow_up(user_id: UserId, topic: &str, key: &str, hours: i64) -> NewFollowUp {
        NewFollowUp::new(
            user_id,
            topic,
            "Big interview Thursday at 2.",
            now() + TimeDelta::hours(hours),
            key,
            now(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn scheduling_is_idempotent_and_bounded() {
        let (_directory, _pool, store, owner, _other) = test_store().await;
        let request = new_follow_up(owner, "the interview", "key-1", 26);
        let CreateFollowUpOutcome::Created(created) =
            store.create_idempotent(&request).await.unwrap()
        else {
            panic!("expected a new follow-up");
        };
        assert_eq!(created.status, FollowUpStatus::Scheduled);
        assert!(matches!(
            store.create_idempotent(&request).await.unwrap(),
            CreateFollowUpOutcome::Existing(existing) if existing.id == created.id
        ));
        assert!(matches!(
            store
                .create_idempotent(&new_follow_up(owner, "something else", "key-1", 26))
                .await
                .unwrap(),
            CreateFollowUpOutcome::IdempotencyConflict
        ));

        for index in 1..MAX_SCHEDULED {
            store
                .create_idempotent(&new_follow_up(owner, "event", &format!("more-{index}"), 30))
                .await
                .unwrap();
        }
        assert!(matches!(
            store
                .create_idempotent(&new_follow_up(owner, "one too many", "last", 30))
                .await,
            Err(FollowUpError::Limit)
        ));
        assert_eq!(store.scheduled_count(owner).await.unwrap(), 20);
    }

    #[tokio::test]
    async fn only_the_owner_can_cancel_and_cancelling_twice_reports_it_settled() {
        let (_directory, _pool, store, owner, other) = test_store().await;
        let CreateFollowUpOutcome::Created(created) = store
            .create_idempotent(&new_follow_up(owner, "the interview", "key", 26))
            .await
            .unwrap()
        else {
            panic!("expected a new follow-up");
        };
        assert!(matches!(
            store.cancel(other, created.id, now()).await,
            Err(FollowUpError::NotFound)
        ));
        assert!(matches!(
            store.cancel(owner, created.id, now()).await.unwrap(),
            CancelFollowUpOutcome::Cancelled(cancelled)
                if cancelled.status == FollowUpStatus::Cancelled
        ));
        assert!(matches!(
            store.cancel(owner, created.id, now()).await.unwrap(),
            CancelFollowUpOutcome::AlreadySettled(_)
        ));
    }

    #[tokio::test]
    async fn a_follow_up_not_asked_within_two_days_of_its_time_expires() {
        let (_directory, _pool, store, owner, _other) = test_store().await;
        let CreateFollowUpOutcome::Created(created) = store
            .create_idempotent(&new_follow_up(owner, "the interview", "key", 1))
            .await
            .unwrap()
        else {
            panic!("expected a new follow-up");
        };
        let just_before = created.check_in_at + EXPIRY - TimeDelta::seconds(1);
        assert_eq!(
            store.list(owner, just_before).await.unwrap()[0].status,
            FollowUpStatus::Scheduled
        );
        let listed = store
            .list(owner, created.check_in_at + EXPIRY)
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].status, FollowUpStatus::Expired);
    }
}
