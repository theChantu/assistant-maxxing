use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use thiserror::Error;
use uuid::Uuid;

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
        let due_at_unix = reminder.due_at.timestamp();
        let created_at_unix = reminder.created_at.timestamp();

        sqlx::query!(
            r#"
            INSERT INTO reminders (
                id,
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
            VALUES (?, ?, ?, ?, 'pending', 0, ?, NULL, NULL, ?, NULL, NULL)
            "#,
            id,
            reminder.chat_id,
            reminder.content,
            due_at_unix,
            due_at_unix,
            created_at_unix,
        )
        .execute(&self.pool)
        .await?;

        self.find(reminder.id)
            .await?
            .ok_or(StoreError::InsertedReminderMissing(reminder.id))
    }

    pub(crate) async fn find(&self, id: Uuid) -> Result<Option<Reminder>, StoreError> {
        let id = id.to_string();
        let row = sqlx::query_as!(
            ReminderRow,
            r#"
            SELECT
                id,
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
            WHERE id = ?
            "#,
            id,
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(Reminder::try_from).transpose()
    }
}

#[derive(Debug)]
struct ReminderRow {
    id: String,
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
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;
    use tempfile::TempDir;

    use crate::storage::connect_with_options;

    use super::{NewReminder, ReminderStatus, ReminderStore, StoreError};

    #[tokio::test]
    async fn inserts_and_finds_reminder() {
        let (_directory, options) = test_database();
        let pool = connect_with_options(options)
            .await
            .expect("database should connect");
        let store = ReminderStore::new(pool);
        let reminder = new_reminder();

        let inserted = store
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        let found = store
            .find(reminder.id)
            .await
            .expect("reminder lookup should succeed")
            .expect("reminder should exist");

        assert_eq!(inserted, found);
        assert_eq!(found.id, reminder.id);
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
        let (_directory, options) = test_database();
        let reminder = new_reminder();
        let pool = connect_with_options(options.clone())
            .await
            .expect("database should connect");
        ReminderStore::new(pool.clone())
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        pool.close().await;

        let pool = connect_with_options(options)
            .await
            .expect("database should reconnect");
        let found = ReminderStore::new(pool)
            .find(reminder.id)
            .await
            .expect("reminder lookup should succeed");

        assert!(found.is_some());
    }

    #[tokio::test]
    async fn rejects_duplicate_id() {
        let (_directory, options) = test_database();
        let pool = connect_with_options(options)
            .await
            .expect("database should connect");
        let store = ReminderStore::new(pool);
        let reminder = new_reminder();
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

    fn test_database() -> (TempDir, SqliteConnectOptions) {
        let directory = tempfile::tempdir().expect("temp directory should be created");
        let path = directory.path().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);

        (directory, options)
    }

    fn new_reminder() -> NewReminder {
        let created_at = Utc
            .with_ymd_and_hms(2026, 8, 5, 12, 0, 0)
            .single()
            .expect("timestamp should be valid");

        NewReminder::new(
            123456789,
            "Call Mom",
            created_at + Duration::hours(1),
            created_at,
        )
        .expect("reminder should be valid")
    }
}
