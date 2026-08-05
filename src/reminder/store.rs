use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use thiserror::Error;
use uuid::Uuid;

use crate::identity::UserId;

use super::{NewReminder, Reminder, ReminderStatus, ReminderStatusError};

#[derive(Clone, Debug)]
pub(crate) struct ReminderStore {
    pool: SqlitePool,
}

impl ReminderStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn insert(&self, reminder: &NewReminder) -> Result<Reminder, StoreError> {
        let id = reminder.id.to_string();
        let user_id = reminder.user_id.as_i64();
        let due_at_unix = reminder.due_at.timestamp();
        let created_at_unix = reminder.created_at.timestamp();

        sqlx::query!(
            r#"
            INSERT INTO reminders (
                id,
                user_id,
                chat_id,
                content,
                due_at_unix,
                status,
                attempt_count,
                next_attempt_at_unix,
                claimed_at_unix,
                last_error,
                created_at_unix,
                delivered_at_unix,
                cancelled_at_unix
            )
            VALUES (?, ?, ?, ?, ?, 'pending', 0, ?, NULL, NULL, ?, NULL, NULL)
            "#,
            id,
            user_id,
            reminder.chat_id,
            reminder.content,
            due_at_unix,
            due_at_unix,
            created_at_unix,
        )
        .execute(&self.pool)
        .await?;

        self.find(reminder.user_id, reminder.id)
            .await?
            .ok_or(StoreError::InsertedReminderMissing(reminder.id))
    }

    pub(crate) async fn find(
        &self,
        user_id: UserId,
        id: Uuid,
    ) -> Result<Option<Reminder>, StoreError> {
        let id = id.to_string();
        let user_id = user_id.as_i64();
        let row = sqlx::query_as!(
            ReminderRow,
            r#"
            SELECT
                id,
                user_id,
                chat_id,
                content,
                due_at_unix,
                status,
                attempt_count,
                next_attempt_at_unix,
                claimed_at_unix,
                last_error,
                created_at_unix,
                delivered_at_unix,
                cancelled_at_unix
            FROM reminders
            WHERE id = ? AND user_id = ?
            "#,
            id,
            user_id,
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(Reminder::try_from).transpose()
    }

    pub(crate) async fn claim_due(
        &self,
        now: DateTime<Utc>,
        stale_before: DateTime<Utc>,
    ) -> Result<Option<Reminder>, StoreError> {
        let now_unix = now.timestamp();
        let stale_before_unix = stale_before.timestamp();

        sqlx::query!(
            r#"
            UPDATE reminders
            SET
                status = 'pending',
                next_attempt_at_unix = MIN(next_attempt_at_unix, ?),
                claimed_at_unix = NULL,
                last_error = 'claim_expired'
            WHERE status = 'processing'
                AND (claimed_at_unix IS NULL OR claimed_at_unix <= ?)
            "#,
            now_unix,
            stale_before_unix,
        )
        .execute(&self.pool)
        .await?;

        let row = sqlx::query_as!(
            ReminderRow,
            r#"
            UPDATE reminders
            SET
                status = 'processing',
                attempt_count = attempt_count + 1,
                claimed_at_unix = ?
            WHERE id = (
                SELECT id
                FROM reminders
                WHERE status = 'pending'
                    AND next_attempt_at_unix <= ?
                ORDER BY next_attempt_at_unix, created_at_unix, id
                LIMIT 1
            )
                AND status = 'pending'
            RETURNING
                id,
                user_id,
                chat_id,
                content,
                due_at_unix,
                status,
                attempt_count,
                next_attempt_at_unix,
                claimed_at_unix,
                last_error,
                created_at_unix,
                delivered_at_unix,
                cancelled_at_unix
            "#,
            now_unix,
            now_unix,
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(Reminder::try_from).transpose()
    }

    pub(crate) async fn mark_delivered(
        &self,
        reminder: &Reminder,
        delivered_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let id = reminder.id.to_string();
        let claimed_at_unix = claim_timestamp(reminder)?.timestamp();
        let delivered_at_unix = delivered_at.timestamp();
        let result = sqlx::query!(
            r#"
            UPDATE reminders
            SET
                status = 'delivered',
                claimed_at_unix = NULL,
                last_error = NULL,
                delivered_at_unix = ?
            WHERE id = ?
                AND status = 'processing'
                AND claimed_at_unix = ?
            "#,
            delivered_at_unix,
            id,
            claimed_at_unix,
        )
        .execute(&self.pool)
        .await?;

        ensure_transition(result.rows_affected(), reminder.id, "delivered")
    }

    pub(crate) async fn mark_failed(
        &self,
        reminder: &Reminder,
        next_attempt_at: DateTime<Utc>,
        failure: &str,
    ) -> Result<(), StoreError> {
        let id = reminder.id.to_string();
        let claimed_at_unix = claim_timestamp(reminder)?.timestamp();
        let next_attempt_at_unix = next_attempt_at.timestamp();
        let result = sqlx::query!(
            r#"
            UPDATE reminders
            SET
                status = 'pending',
                next_attempt_at_unix = ?,
                claimed_at_unix = NULL,
                last_error = ?
            WHERE id = ?
                AND status = 'processing'
                AND claimed_at_unix = ?
            "#,
            next_attempt_at_unix,
            failure,
            id,
            claimed_at_unix,
        )
        .execute(&self.pool)
        .await?;

        ensure_transition(result.rows_affected(), reminder.id, "pending")
    }
}

#[derive(Debug)]
struct ReminderRow {
    id: String,
    user_id: i64,
    chat_id: i64,
    content: String,
    due_at_unix: i64,
    status: String,
    attempt_count: i64,
    next_attempt_at_unix: i64,
    claimed_at_unix: Option<i64>,
    last_error: Option<String>,
    created_at_unix: i64,
    delivered_at_unix: Option<i64>,
    cancelled_at_unix: Option<i64>,
}

impl TryFrom<ReminderRow> for Reminder {
    type Error = StoreError;

    fn try_from(row: ReminderRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: Uuid::parse_str(&row.id)?,
            user_id: UserId::from_i64(row.user_id),
            chat_id: row.chat_id,
            content: row.content,
            due_at: timestamp("due_at_unix", row.due_at_unix)?,
            status: ReminderStatus::try_from(row.status.as_str())?,
            attempt_count: row
                .attempt_count
                .try_into()
                .map_err(|_| StoreError::InvalidAttemptCount(row.attempt_count))?,
            next_attempt_at: timestamp("next_attempt_at_unix", row.next_attempt_at_unix)?,
            claimed_at: optional_timestamp("claimed_at_unix", row.claimed_at_unix)?,
            last_error: row.last_error,
            created_at: timestamp("created_at_unix", row.created_at_unix)?,
            delivered_at: optional_timestamp("delivered_at_unix", row.delivered_at_unix)?,
            cancelled_at: optional_timestamp("cancelled_at_unix", row.cancelled_at_unix)?,
        })
    }
}

fn timestamp(field: &'static str, value: i64) -> Result<DateTime<Utc>, StoreError> {
    DateTime::from_timestamp(value, 0).ok_or(StoreError::InvalidTimestamp { field, value })
}

fn optional_timestamp(
    field: &'static str,
    value: Option<i64>,
) -> Result<Option<DateTime<Utc>>, StoreError> {
    value.map(|value| timestamp(field, value)).transpose()
}

fn claim_timestamp(reminder: &Reminder) -> Result<DateTime<Utc>, StoreError> {
    reminder
        .claimed_at
        .ok_or(StoreError::MissingClaim(reminder.id))
}

fn ensure_transition(rows_affected: u64, id: Uuid, target: &'static str) -> Result<(), StoreError> {
    if rows_affected == 1 {
        Ok(())
    } else {
        Err(StoreError::TransitionConflict { id, target })
    }
}

#[derive(Debug, Error)]
pub(crate) enum StoreError {
    #[error("reminder database operation failed")]
    Database(#[from] sqlx::Error),

    #[error("stored reminder ID is invalid")]
    InvalidId(#[from] uuid::Error),

    #[error(transparent)]
    InvalidStatus(#[from] ReminderStatusError),

    #[error("stored {field} timestamp {value} is invalid")]
    InvalidTimestamp { field: &'static str, value: i64 },

    #[error("stored reminder attempt count {0} is invalid")]
    InvalidAttemptCount(i64),

    #[error("inserted reminder {0} could not be read back")]
    InsertedReminderMissing(Uuid),

    #[error("reminder {0} has no active claim")]
    MissingClaim(Uuid),

    #[error("reminder {id} could not transition to {target}")]
    TransitionConflict { id: Uuid, target: &'static str },
}

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use chrono::{Duration, TimeZone, Utc};
    use sqlx::{
        SqlitePool,
        sqlite::{SqliteConnectOptions, SqliteJournalMode},
    };
    use teloxide::types::UserId as TelegramUserId;
    use tempfile::TempDir;

    use crate::{
        identity::{IdentityStore, UserId},
        storage::connect_with_options,
    };

    use super::{NewReminder, ReminderStatus, ReminderStore, StoreError};

    #[tokio::test]
    async fn inserts_and_finds_reminder() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(user_id);

        let inserted = store
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        let found = store
            .find(user_id, reminder.id)
            .await
            .expect("reminder lookup should succeed")
            .expect("reminder should exist");

        assert_eq!(inserted, found);
        assert_eq!(found.id, reminder.id);
        assert_eq!(found.user_id, user_id);
        assert_eq!(found.chat_id, reminder.chat_id);
        assert_eq!(found.content, reminder.content);
        assert_eq!(found.due_at, reminder.due_at);
        assert_eq!(found.status, ReminderStatus::Pending);
        assert_eq!(found.attempt_count, 0);
        assert_eq!(found.next_attempt_at, reminder.due_at);
        assert_eq!(found.created_at, reminder.created_at);
    }

    #[tokio::test]
    async fn persists_reminder_across_reconnect() {
        let (_directory, options, pool, user_id) = test_database().await;
        let reminder = new_reminder(user_id);
        ReminderStore::new(pool.clone())
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        pool.close().await;

        let pool = connect_with_options(options)
            .await
            .expect("database should reconnect");
        let found = ReminderStore::new(pool)
            .find(user_id, reminder.id)
            .await
            .expect("reminder lookup should succeed");

        assert!(found.is_some());
    }

    #[tokio::test]
    async fn rejects_duplicate_id() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(user_id);
        store
            .insert(&reminder)
            .await
            .expect("first insert should succeed");

        let error = store
            .insert(&reminder)
            .await
            .expect_err("duplicate insert should fail");

        assert!(matches!(error, StoreError::Database(_)));
    }

    #[tokio::test]
    async fn claims_due_reminders_in_order_and_only_once() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let mut later = new_reminder(user_id);
        let mut earlier = new_reminder(user_id);
        earlier.due_at -= Duration::minutes(30);
        later.due_at += Duration::minutes(30);
        store.insert(&later).await.expect("reminder should insert");
        store
            .insert(&earlier)
            .await
            .expect("reminder should insert");
        let now = later.due_at + Duration::hours(1);

        let first = store
            .claim_due(now, now - Duration::minutes(5))
            .await
            .expect("claim should succeed")
            .expect("oldest reminder should be claimed");
        let (competing_one, competing_two) = tokio::join!(
            store.claim_due(now, now - Duration::minutes(5)),
            store.claim_due(now, now - Duration::minutes(5)),
        );
        let competing_claims = [competing_one, competing_two]
            .into_iter()
            .filter_map(|result| result.expect("claim should succeed"))
            .collect::<Vec<_>>();

        assert_eq!(first.id, earlier.id);
        assert_eq!(first.status, ReminderStatus::Processing);
        assert_eq!(first.attempt_count, 1);
        assert_eq!(competing_claims.len(), 1);
        assert_eq!(competing_claims[0].id, later.id);
        assert_eq!(competing_claims[0].attempt_count, 1);
        assert!(
            store
                .claim_due(now, now - Duration::minutes(5))
                .await
                .expect("claim should succeed")
                .is_none()
        );
    }

    #[tokio::test]
    async fn does_not_claim_future_reminder() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(user_id);
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");

        let claimed = store
            .claim_due(reminder.due_at - Duration::seconds(1), reminder.created_at)
            .await
            .expect("claim should succeed");

        assert!(claimed.is_none());
    }

    #[tokio::test]
    async fn reclaims_expired_processing_reminder() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(user_id);
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        let first_claim_at = reminder.due_at;
        store
            .claim_due(first_claim_at, first_claim_at - Duration::minutes(5))
            .await
            .expect("claim should succeed")
            .expect("reminder should be claimed");
        let second_claim_at = first_claim_at + Duration::minutes(6);

        let reclaimed = store
            .claim_due(second_claim_at, second_claim_at - Duration::minutes(5))
            .await
            .expect("claim should succeed")
            .expect("expired reminder should be reclaimed");

        assert_eq!(reclaimed.id, reminder.id);
        assert_eq!(reclaimed.attempt_count, 2);
        assert_eq!(reclaimed.claimed_at, Some(second_claim_at));
        assert_eq!(reclaimed.last_error.as_deref(), Some("claim_expired"));
    }

    #[tokio::test]
    async fn records_delivery_and_failed_retry_transitions() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let delivered = new_reminder(user_id);
        let failed = new_reminder(user_id);
        store
            .insert(&delivered)
            .await
            .expect("reminder should insert");
        store.insert(&failed).await.expect("reminder should insert");
        let claim_at = delivered.due_at + Duration::hours(1);
        let first = store
            .claim_due(claim_at, claim_at - Duration::minutes(5))
            .await
            .expect("claim should succeed")
            .expect("reminder should be claimed");
        let second = store
            .claim_due(claim_at, claim_at - Duration::minutes(5))
            .await
            .expect("claim should succeed")
            .expect("reminder should be claimed");
        let (delivered_claim, failed_claim) = if first.id == delivered.id {
            (first, second)
        } else {
            (second, first)
        };
        let delivered_at = claim_at + Duration::seconds(1);
        let retry_at = claim_at + Duration::seconds(30);

        store
            .mark_delivered(&delivered_claim, delivered_at)
            .await
            .expect("delivery should be recorded");
        store
            .mark_failed(&failed_claim, retry_at, "network")
            .await
            .expect("failure should be recorded");

        let delivered = store
            .find(user_id, delivered.id)
            .await
            .expect("lookup should succeed")
            .expect("reminder should exist");
        let failed = store
            .find(user_id, failed.id)
            .await
            .expect("lookup should succeed")
            .expect("reminder should exist");
        assert_eq!(delivered.status, ReminderStatus::Delivered);
        assert_eq!(delivered.delivered_at, Some(delivered_at));
        assert_eq!(delivered.claimed_at, None);
        assert_eq!(failed.status, ReminderStatus::Pending);
        assert_eq!(failed.next_attempt_at, retry_at);
        assert_eq!(failed.last_error.as_deref(), Some("network"));
        assert_eq!(failed.claimed_at, None);
    }

    #[tokio::test]
    async fn does_not_find_another_users_reminder() {
        let (_directory, _options, pool, owner_id) = test_database().await;
        let identities = IdentityStore::new(pool.clone());
        let other = identities
            .bootstrap_admin(TelegramUserId(987654321), chrono_tz::UTC, Utc::now())
            .await
            .expect("other user should be created");
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(owner_id);
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");

        let found = store
            .find(other.id, reminder.id)
            .await
            .expect("lookup should succeed");

        assert!(found.is_none());
    }

    async fn test_database() -> (TempDir, SqliteConnectOptions, SqlitePool, UserId) {
        let directory = tempfile::tempdir().expect("temp directory should be created");
        let path = directory.path().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(StdDuration::from_secs(5));
        let pool = connect_with_options(options.clone())
            .await
            .expect("database should connect");
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(TelegramUserId(123456789), chrono_tz::UTC, Utc::now())
            .await
            .expect("admin should bootstrap");

        (directory, options, pool, user.id)
    }

    fn new_reminder(user_id: UserId) -> NewReminder {
        let created_at = Utc
            .with_ymd_and_hms(2026, 8, 5, 12, 0, 0)
            .single()
            .expect("timestamp should be valid");

        NewReminder::new(
            user_id,
            123456789,
            "Call Mom",
            created_at + Duration::hours(1),
            created_at,
        )
        .expect("reminder should be valid")
    }
}
