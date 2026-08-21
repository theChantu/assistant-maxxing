use chrono::{DateTime, Utc};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    identity::UserId,
    transport::{DeliveryTarget, ExternalId, Transport},
};

use super::{
    CancelReminderOutcome, CreateReminderOutcome, NewReminder, Reminder, ReminderListFilter,
    ReminderStatus, ReminderStatusError, ReminderValidationError, validate_idempotency_key,
};

pub(crate) const MAX_LIST_LIMIT: u32 = 100;

#[derive(Clone, Debug)]
pub(crate) struct ReminderStore {
    pool: SqlitePool,
}

impl ReminderStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn create_idempotent(
        &self,
        reminder: &NewReminder,
    ) -> Result<CreateReminderOutcome, StoreError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let outcome = Self::create_idempotent_on(&mut transaction, reminder).await?;
        transaction.commit().await?;
        Ok(outcome)
    }

    pub(crate) async fn create_idempotent_on(
        connection: &mut SqliteConnection,
        reminder: &NewReminder,
    ) -> Result<CreateReminderOutcome, StoreError> {
        let user_id = reminder.user_id.as_i64();
        let existing = sqlx::query_as::<_, ReminderRow>(
            r#"
            SELECT
                id, user_id, delivery_transport, delivery_address, content, creation_idempotency_key,
                cancellation_idempotency_key, due_at_unix, status, attempt_count,
                next_attempt_at_unix, claimed_at_unix, last_error, created_at_unix,
                delivered_at_unix, cancelled_at_unix
            FROM reminders
            WHERE user_id = ?
                AND (creation_idempotency_key = ? OR cancellation_idempotency_key = ?)
            LIMIT 1
            "#,
        )
        .bind(user_id)
        .bind(&reminder.idempotency_key)
        .bind(&reminder.idempotency_key)
        .fetch_optional(&mut *connection)
        .await?;

        if let Some(row) = existing {
            let existing = Reminder::try_from(row)?;
            let outcome = if existing.creation_idempotency_key == reminder.idempotency_key
                && same_creation(&existing, reminder)
            {
                CreateReminderOutcome::Existing(existing)
            } else {
                CreateReminderOutcome::IdempotencyConflict
            };
            return Ok(outcome);
        }

        let id = reminder.id.to_string();
        let due_at_unix = reminder.due_at.timestamp();
        let created_at_unix = reminder.created_at.timestamp();

        sqlx::query(
            r#"
            INSERT INTO reminders (
                id,
                user_id,
                delivery_transport,
                delivery_address,
                content,
                creation_idempotency_key,
                cancellation_idempotency_key,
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
            VALUES (?, ?, ?, ?, ?, ?, NULL, ?, 'pending', 0, ?, NULL, NULL, ?, NULL, NULL)
            "#,
        )
        .bind(&id)
        .bind(user_id)
        .bind(reminder.delivery_target.transport.as_str())
        .bind(reminder.delivery_target.address.as_str())
        .bind(&reminder.content)
        .bind(&reminder.idempotency_key)
        .bind(due_at_unix)
        .bind(due_at_unix)
        .bind(created_at_unix)
        .execute(&mut *connection)
        .await?;

        let inserted = fetch_reminder(connection, user_id, &id)
            .await?
            .ok_or(StoreError::InsertedReminderMissing(reminder.id))?;
        Ok(CreateReminderOutcome::Created(inserted))
    }

    pub(crate) async fn insert(&self, reminder: &NewReminder) -> Result<Reminder, StoreError> {
        match self.create_idempotent(reminder).await? {
            CreateReminderOutcome::Created(reminder)
            | CreateReminderOutcome::Existing(reminder) => Ok(reminder),
            CreateReminderOutcome::IdempotencyConflict => Err(StoreError::IdempotencyConflict),
        }
    }

    pub(crate) async fn find(
        &self,
        user_id: UserId,
        id: Uuid,
    ) -> Result<Option<Reminder>, StoreError> {
        let id = id.to_string();
        let user_id = user_id.as_i64();
        let row = sqlx::query_as::<_, ReminderRow>(
            r#"
            SELECT
                id, user_id, delivery_transport, delivery_address, content, creation_idempotency_key,
                cancellation_idempotency_key, due_at_unix, status, attempt_count,
                next_attempt_at_unix, claimed_at_unix, last_error, created_at_unix,
                delivered_at_unix, cancelled_at_unix
            FROM reminders
            WHERE id = ? AND user_id = ?
            "#,
        )
        .bind(id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;

        row.map(Reminder::try_from).transpose()
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        filter: ReminderListFilter,
        limit: u32,
    ) -> Result<Vec<Reminder>, StoreError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(StoreError::InvalidListLimit(limit));
        }
        let active = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id = ? AND status = 'active')",
        )
        .bind(user_id.as_i64())
        .fetch_one(&self.pool)
        .await?;
        if active == 0 {
            return Err(StoreError::Forbidden);
        }

        let active_only = i64::from(matches!(filter, ReminderListFilter::Active));
        let rows = sqlx::query_as::<_, ReminderRow>(
            r#"
            SELECT
                id, user_id, delivery_transport, delivery_address, content, creation_idempotency_key,
                cancellation_idempotency_key, due_at_unix, status, attempt_count,
                next_attempt_at_unix, claimed_at_unix, last_error, created_at_unix,
                delivered_at_unix, cancelled_at_unix
            FROM reminders
            WHERE user_id = ?
                AND (? = 0 OR status IN ('pending', 'processing'))
            ORDER BY due_at_unix, created_at_unix, id
            LIMIT ?
            "#,
        )
        .bind(user_id.as_i64())
        .bind(active_only)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(Reminder::try_from).collect()
    }

    pub(crate) async fn cancel(
        &self,
        user_id: UserId,
        id: Uuid,
        idempotency_key: &str,
        cancelled_at: DateTime<Utc>,
    ) -> Result<CancelReminderOutcome, StoreError> {
        validate_idempotency_key(idempotency_key).map_err(StoreError::InvalidIdempotencyKey)?;

        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let outcome =
            Self::cancel_on(&mut transaction, user_id, id, idempotency_key, cancelled_at).await?;
        transaction.commit().await?;
        Ok(outcome)
    }

    pub(crate) async fn cancel_on(
        connection: &mut SqliteConnection,
        user_id: UserId,
        id: Uuid,
        idempotency_key: &str,
        cancelled_at: DateTime<Utc>,
    ) -> Result<CancelReminderOutcome, StoreError> {
        validate_idempotency_key(idempotency_key).map_err(StoreError::InvalidIdempotencyKey)?;
        let user_id_value = user_id.as_i64();
        let active = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id = ? AND status = 'active')",
        )
        .bind(user_id_value)
        .fetch_one(&mut *connection)
        .await?;
        if active == 0 {
            return Err(StoreError::Forbidden);
        }
        let id_value = id.to_string();
        let existing_key = sqlx::query_as::<_, ReminderRow>(
            r#"
            SELECT
                id, user_id, delivery_transport, delivery_address, content, creation_idempotency_key,
                cancellation_idempotency_key, due_at_unix, status, attempt_count,
                next_attempt_at_unix, claimed_at_unix, last_error, created_at_unix,
                delivered_at_unix, cancelled_at_unix
            FROM reminders
            WHERE user_id = ?
                AND (creation_idempotency_key = ? OR cancellation_idempotency_key = ?)
            LIMIT 1
            "#,
        )
        .bind(user_id_value)
        .bind(idempotency_key)
        .bind(idempotency_key)
        .fetch_optional(&mut *connection)
        .await?;

        if let Some(row) = existing_key {
            let existing = Reminder::try_from(row)?;
            let outcome = if existing.id == id
                && existing.status == ReminderStatus::Cancelled
                && existing.cancellation_idempotency_key.as_deref() == Some(idempotency_key)
            {
                CancelReminderOutcome::Cancelled
            } else {
                CancelReminderOutcome::IdempotencyConflict
            };
            return Ok(outcome);
        }

        let cancelled = sqlx::query_as::<_, ReminderRow>(
            r#"
            UPDATE reminders
            SET
                status = 'cancelled',
                cancellation_idempotency_key = ?,
                cancelled_at_unix = ?,
                last_error = NULL
            WHERE id = ?
                AND user_id = ?
                AND status = 'pending'
            RETURNING
                id, user_id, delivery_transport, delivery_address, content, creation_idempotency_key,
                cancellation_idempotency_key, due_at_unix, status, attempt_count,
                next_attempt_at_unix, claimed_at_unix, last_error, created_at_unix,
                delivered_at_unix, cancelled_at_unix
            "#,
        )
        .bind(idempotency_key)
        .bind(cancelled_at.timestamp())
        .bind(&id_value)
        .bind(user_id_value)
        .fetch_optional(&mut *connection)
        .await?;

        let outcome = if let Some(row) = cancelled {
            Reminder::try_from(row)?;
            CancelReminderOutcome::Cancelled
        } else {
            let status = sqlx::query_scalar::<_, String>(
                "SELECT status FROM reminders WHERE id = ? AND user_id = ?",
            )
            .bind(&id_value)
            .bind(user_id_value)
            .fetch_optional(&mut *connection)
            .await?;
            match status.as_deref() {
                Some("processing") => CancelReminderOutcome::Processing,
                Some("delivered") => CancelReminderOutcome::Delivered,
                Some("cancelled" | "pending") => CancelReminderOutcome::IdempotencyConflict,
                None => CancelReminderOutcome::NotFound,
                Some(status) => {
                    return Err(StoreError::InvalidStatus(ReminderStatusError::new(status)));
                }
            }
        };

        Ok(outcome)
    }

    pub(crate) async fn claim_due(
        &self,
        now: DateTime<Utc>,
        stale_before: DateTime<Utc>,
    ) -> Result<Option<Reminder>, StoreError> {
        let now_unix = now.timestamp();
        let stale_before_unix = stale_before.timestamp();

        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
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
        )
        .bind(now_unix)
        .bind(stale_before_unix)
        .execute(&mut *transaction)
        .await?;

        let row = sqlx::query_as::<_, ReminderRow>(
            r#"
            WITH candidate AS (
                SELECT reminders.id, reminders.user_id
                FROM reminders
                JOIN users ON users.id = reminders.user_id
                WHERE reminders.status = 'pending'
                    AND reminders.next_attempt_at_unix <= ?
                    AND users.status = 'active'
                ORDER BY reminders.next_attempt_at_unix, reminders.created_at_unix, reminders.id
                LIMIT 1
            )
            UPDATE reminders
            SET
                status = 'processing',
                attempt_count = attempt_count + 1,
                claimed_at_unix = ?
            WHERE (id, user_id) = (SELECT id, user_id FROM candidate)
                AND status = 'pending'
            RETURNING
                id, user_id, delivery_transport, delivery_address, content, creation_idempotency_key,
                cancellation_idempotency_key, due_at_unix, status, attempt_count,
                next_attempt_at_unix, claimed_at_unix, last_error, created_at_unix,
                delivered_at_unix, cancelled_at_unix
            "#,
        )
        .bind(now_unix)
        .bind(now_unix)
        .fetch_optional(&mut *transaction)
        .await?;

        let reminder = row.map(Reminder::try_from).transpose()?;
        transaction.commit().await?;
        Ok(reminder)
    }

    pub(crate) async fn is_deliverable(&self, reminder: &Reminder) -> Result<bool, StoreError> {
        let id = reminder.id.to_string();
        let user_id = reminder.user_id.as_i64();
        let claimed_at_unix = claim_timestamp(reminder)?.timestamp();
        let deliverable = sqlx::query_scalar::<_, i64>(
            r#"
            SELECT EXISTS(
                SELECT 1
                FROM reminders
                JOIN users ON users.id = reminders.user_id
                WHERE reminders.id = ?
                    AND reminders.user_id = ?
                    AND reminders.status = 'processing'
                    AND reminders.claimed_at_unix = ?
                    AND users.status = 'active'
            )
            "#,
        )
        .bind(id)
        .bind(user_id)
        .bind(claimed_at_unix)
        .fetch_one(&self.pool)
        .await?;
        Ok(deliverable != 0)
    }

    pub(crate) async fn mark_delivered(
        &self,
        reminder: &Reminder,
        delivered_at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let id = reminder.id.to_string();
        let user_id = reminder.user_id.as_i64();
        let claimed_at_unix = claim_timestamp(reminder)?.timestamp();
        let delivered_at_unix = delivered_at.timestamp();
        let result = sqlx::query(
            r#"
            UPDATE reminders
            SET
                status = 'delivered',
                claimed_at_unix = NULL,
                last_error = NULL,
                delivered_at_unix = ?
            WHERE id = ?
                AND user_id = ?
                AND status = 'processing'
                AND claimed_at_unix = ?
            "#,
        )
        .bind(delivered_at_unix)
        .bind(id)
        .bind(user_id)
        .bind(claimed_at_unix)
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
        let user_id = reminder.user_id.as_i64();
        let claimed_at_unix = claim_timestamp(reminder)?.timestamp();
        let next_attempt_at_unix = next_attempt_at.timestamp();
        let result = sqlx::query(
            r#"
            UPDATE reminders
            SET
                status = 'pending',
                next_attempt_at_unix = ?,
                claimed_at_unix = NULL,
                last_error = ?
            WHERE id = ?
                AND user_id = ?
                AND status = 'processing'
                AND claimed_at_unix = ?
            "#,
        )
        .bind(next_attempt_at_unix)
        .bind(failure)
        .bind(id)
        .bind(user_id)
        .bind(claimed_at_unix)
        .execute(&self.pool)
        .await?;

        ensure_transition(result.rows_affected(), reminder.id, "pending")
    }
}

#[derive(Debug, FromRow)]
struct ReminderRow {
    id: String,
    user_id: i64,
    delivery_transport: String,
    delivery_address: String,
    content: String,
    creation_idempotency_key: String,
    cancellation_idempotency_key: Option<String>,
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
            delivery_target: DeliveryTarget::new(
                Transport::new(row.delivery_transport)?,
                ExternalId::new(row.delivery_address)?,
            ),
            content: row.content,
            creation_idempotency_key: row.creation_idempotency_key,
            cancellation_idempotency_key: row.cancellation_idempotency_key,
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

async fn fetch_reminder(
    connection: &mut SqliteConnection,
    user_id: i64,
    id: &str,
) -> Result<Option<Reminder>, StoreError> {
    let row = sqlx::query_as::<_, ReminderRow>(
        r#"
        SELECT
            id, user_id, delivery_transport, delivery_address, content, creation_idempotency_key,
            cancellation_idempotency_key, due_at_unix, status, attempt_count,
            next_attempt_at_unix, claimed_at_unix, last_error, created_at_unix,
            delivered_at_unix, cancelled_at_unix
        FROM reminders
        WHERE id = ? AND user_id = ?
        "#,
    )
    .bind(id)
    .bind(user_id)
    .fetch_optional(connection)
    .await?;
    row.map(Reminder::try_from).transpose()
}

fn same_creation(existing: &Reminder, requested: &NewReminder) -> bool {
    existing.user_id == requested.user_id
        && existing.delivery_target == requested.delivery_target
        && existing.content == requested.content
        && existing.due_at.timestamp() == requested.due_at.timestamp()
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

    #[error("reminder operation requires an active user")]
    Forbidden,

    #[error("stored reminder ID is invalid")]
    InvalidId(#[from] uuid::Error),

    #[error(transparent)]
    InvalidDeliveryTarget(#[from] crate::transport::TransportValueError),

    #[error(transparent)]
    InvalidStatus(#[from] ReminderStatusError),

    #[error("stored {field} timestamp {value} is invalid")]
    InvalidTimestamp { field: &'static str, value: i64 },

    #[error("stored reminder attempt count {0} is invalid")]
    InvalidAttemptCount(i64),

    #[error("reminder list limit must be between 1 and {MAX_LIST_LIMIT}")]
    InvalidListLimit(u32),

    #[error("invalid reminder idempotency key")]
    InvalidIdempotencyKey(#[source] ReminderValidationError),

    #[error("reminder idempotency key conflicts with an earlier action")]
    IdempotencyConflict,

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
    use tempfile::TempDir;
    use uuid::Uuid;

    use crate::{
        identity::{IdentityStore, UserId},
        reminder::{
            CancelReminderOutcome, CreateReminderOutcome, ReminderListFilter, ReminderStatus,
        },
        storage::connect_with_options,
        transport::{test_delivery_target, test_principal},
    };

    use super::{MAX_LIST_LIMIT, NewReminder, ReminderStore, StoreError};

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
        assert_eq!(found.delivery_target, reminder.delivery_target);
        assert_eq!(found.content, reminder.content);
        assert_eq!(found.creation_idempotency_key, reminder.idempotency_key);
        assert_eq!(found.cancellation_idempotency_key, None);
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
    async fn creates_idempotently_for_the_same_user_and_request() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let first_request = new_reminder_with_key(user_id, "tool-call-1");
        let mut retry = new_reminder_with_key(user_id, "tool-call-1");
        retry.created_at += Duration::minutes(1);

        let created = store
            .create_idempotent(&first_request)
            .await
            .expect("first create should succeed");
        let existing = store
            .create_idempotent(&retry)
            .await
            .expect("retry should succeed");

        let CreateReminderOutcome::Created(created) = created else {
            panic!("first request should create");
        };
        let CreateReminderOutcome::Existing(existing) = existing else {
            panic!("retry should return existing reminder");
        };
        assert_eq!(created, existing);
        assert_eq!(existing.id, first_request.id);
        assert_ne!(existing.id, retry.id);
    }

    #[tokio::test]
    async fn rejects_conflicting_creation_key_and_cross_action_key() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let first = new_reminder_with_key(user_id, "shared-key");
        store.insert(&first).await.expect("reminder should insert");
        let mut conflicting = new_reminder_with_key(user_id, "shared-key");
        conflicting.content = "Different action".to_owned();

        let outcome = store
            .create_idempotent(&conflicting)
            .await
            .expect("conflict should be typed");
        let cancellation = store
            .cancel(user_id, first.id, "shared-key", first.created_at)
            .await
            .expect("conflict should be typed");

        assert_eq!(outcome, CreateReminderOutcome::IdempotencyConflict);
        assert_eq!(cancellation, CancelReminderOutcome::IdempotencyConflict);
    }

    #[tokio::test]
    async fn lists_in_due_order_with_bounds_filters_and_user_isolation() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let other_id = add_user(&pool).await;
        let store = ReminderStore::new(pool);
        let mut first = new_reminder(user_id);
        first.due_at -= Duration::minutes(30);
        let second = new_reminder(user_id);
        let mut third = new_reminder(user_id);
        third.due_at += Duration::minutes(30);
        let other = new_reminder(other_id);
        for reminder in [&third, &first, &second, &other] {
            store
                .insert(reminder)
                .await
                .expect("reminder should insert");
        }
        store
            .cancel(user_id, second.id, "cancel-list-item", second.created_at)
            .await
            .expect("cancellation should succeed");

        let active = store
            .list(user_id, ReminderListFilter::Active, 10)
            .await
            .expect("active list should succeed");
        let all = store
            .list(user_id, ReminderListFilter::All, 2)
            .await
            .expect("bounded list should succeed");

        assert_eq!(
            active.iter().map(|item| item.id).collect::<Vec<_>>(),
            [first.id, third.id]
        );
        assert_eq!(
            all.iter().map(|item| item.id).collect::<Vec<_>>(),
            [first.id, second.id]
        );
        assert!(active.iter().all(|item| item.user_id == user_id));
        assert!(matches!(
            store.list(user_id, ReminderListFilter::All, 0).await,
            Err(StoreError::InvalidListLimit(0))
        ));
        assert!(matches!(
            store
                .list(user_id, ReminderListFilter::All, MAX_LIST_LIMIT + 1)
                .await,
            Err(StoreError::InvalidListLimit(_))
        ));
    }

    #[tokio::test]
    async fn cancels_pending_idempotently_and_rejects_key_conflicts() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(user_id);
        let other = new_reminder(user_id);
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        store.insert(&other).await.expect("reminder should insert");
        let cancelled_at = reminder.created_at + Duration::minutes(1);

        let first = store
            .cancel(user_id, reminder.id, "cancel-1", cancelled_at)
            .await
            .expect("cancellation should succeed");
        let retry = store
            .cancel(
                user_id,
                reminder.id,
                "cancel-1",
                cancelled_at + Duration::minutes(1),
            )
            .await
            .expect("idempotent cancellation should succeed");
        let changed_key = store
            .cancel(user_id, reminder.id, "cancel-2", cancelled_at)
            .await
            .expect("conflict should be typed");
        let reused_key = store
            .cancel(user_id, other.id, "cancel-1", cancelled_at)
            .await
            .expect("conflict should be typed");

        assert_eq!(first, CancelReminderOutcome::Cancelled);
        assert_eq!(retry, CancelReminderOutcome::Cancelled);
        let stored = store
            .find(user_id, reminder.id)
            .await
            .expect("lookup should succeed")
            .expect("reminder should exist");
        assert_eq!(stored.status, ReminderStatus::Cancelled);
        assert_eq!(stored.cancelled_at, Some(cancelled_at));
        assert_eq!(
            stored.cancellation_idempotency_key.as_deref(),
            Some("cancel-1")
        );
        assert_eq!(changed_key, CancelReminderOutcome::IdempotencyConflict);
        assert_eq!(reused_key, CancelReminderOutcome::IdempotencyConflict);
    }

    #[tokio::test]
    async fn cancellation_is_user_scoped_and_hides_missing_ownership() {
        let (_directory, _options, pool, owner_id) = test_database().await;
        let other_id = add_user(&pool).await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(owner_id);
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");

        let unowned = store
            .cancel(other_id, reminder.id, "cancel-unowned", reminder.created_at)
            .await
            .expect("lookup should be safe");
        let missing = store
            .cancel(
                other_id,
                Uuid::new_v4(),
                "cancel-missing",
                reminder.created_at,
            )
            .await
            .expect("lookup should be safe");

        assert_eq!(unowned, CancelReminderOutcome::NotFound);
        assert_eq!(missing, CancelReminderOutcome::NotFound);
        assert_eq!(
            store
                .find(owner_id, reminder.id)
                .await
                .expect("lookup should succeed")
                .expect("reminder should exist")
                .status,
            ReminderStatus::Pending
        );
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
    async fn claim_and_cancel_only_transition_pending_once() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let claimed_reminder = new_reminder(user_id);
        let cancelled_reminder = new_reminder(user_id);
        store
            .insert(&claimed_reminder)
            .await
            .expect("reminder should insert");
        store
            .insert(&cancelled_reminder)
            .await
            .expect("reminder should insert");
        let now = claimed_reminder.due_at + Duration::hours(1);
        let claimed = store
            .claim_due(now, now - Duration::minutes(5))
            .await
            .expect("claim should succeed")
            .expect("reminder should be claimed");
        let processing_cancel = store
            .cancel(user_id, claimed.id, "cancel-processing", now)
            .await
            .expect("processing result should be typed");

        let remaining_id = if claimed.id == claimed_reminder.id {
            cancelled_reminder.id
        } else {
            claimed_reminder.id
        };
        let cancelled = store
            .cancel(user_id, remaining_id, "cancel-before-claim", now)
            .await
            .expect("cancellation should succeed");
        let next_claim = store
            .claim_due(now, now - Duration::minutes(5))
            .await
            .expect("claim should succeed");

        assert_eq!(processing_cancel, CancelReminderOutcome::Processing);
        assert_eq!(cancelled, CancelReminderOutcome::Cancelled);
        assert!(next_claim.is_none());
    }

    #[tokio::test]
    async fn does_not_claim_reminders_for_disabled_users() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool.clone());
        let reminder = new_reminder(user_id);
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        sqlx::query("UPDATE users SET status = 'disabled' WHERE id = ?")
            .bind(user_id.as_i64())
            .execute(&pool)
            .await
            .expect("user should disable");

        let claimed = store
            .claim_due(reminder.due_at + Duration::hours(1), reminder.created_at)
            .await
            .expect("claim should succeed");

        assert!(claimed.is_none());
        assert!(matches!(
            store.list(user_id, ReminderListFilter::Active, 10).await,
            Err(StoreError::Forbidden)
        ));
        assert!(matches!(
            store
                .cancel(user_id, reminder.id, "disabled-cancel", reminder.created_at,)
                .await,
            Err(StoreError::Forbidden)
        ));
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

        let delivered_cancel = store
            .cancel(user_id, delivered.id, "cancel-delivered", retry_at)
            .await
            .expect("delivered result should be typed");
        assert_eq!(delivered_cancel, CancelReminderOutcome::Delivered);
    }

    #[tokio::test]
    async fn does_not_find_another_users_reminder() {
        let (_directory, _options, pool, owner_id) = test_database().await;
        let other_id = add_user(&pool).await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(owner_id);
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");

        let found = store
            .find(other_id, reminder.id)
            .await
            .expect("lookup should succeed");

        assert!(found.is_none());
    }

    #[tokio::test]
    async fn tenant_scoped_delivery_rejects_a_forged_owner() {
        let (_directory, _options, pool, owner_id) = test_database().await;
        let other_id = add_user(&pool).await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(owner_id);
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        let now = reminder.due_at + Duration::minutes(1);
        let mut claim = store
            .claim_due(now, reminder.created_at)
            .await
            .expect("claim should succeed")
            .expect("reminder should claim");
        claim.user_id = other_id;

        let result = store.mark_delivered(&claim, now).await;

        assert!(matches!(result, Err(StoreError::TransitionConflict { .. })));
        assert_eq!(
            store
                .find(owner_id, reminder.id)
                .await
                .expect("lookup should succeed")
                .expect("reminder should exist")
                .status,
            ReminderStatus::Processing
        );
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
            .bootstrap_admin(&test_principal("123456789"), chrono_tz::UTC, Utc::now())
            .await
            .expect("admin should bootstrap");

        (directory, options, pool, user.id)
    }

    fn new_reminder(user_id: UserId) -> NewReminder {
        new_reminder_with_key(user_id, format!("create-{}", Uuid::new_v4()))
    }

    fn new_reminder_with_key(user_id: UserId, idempotency_key: impl Into<String>) -> NewReminder {
        let created_at = Utc
            .with_ymd_and_hms(2026, 8, 5, 12, 0, 0)
            .single()
            .expect("timestamp should be valid");

        NewReminder::new(
            user_id,
            test_delivery_target("123456789"),
            "Call Mom",
            created_at + Duration::hours(1),
            created_at,
            idempotency_key,
        )
        .expect("reminder should be valid")
    }

    async fn add_user(pool: &SqlitePool) -> UserId {
        let now = Utc::now().timestamp();
        let result = sqlx::query(
            "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('member', 'active', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(pool)
        .await
        .expect("user should insert");
        UserId::from_i64(result.last_insert_rowid())
    }
}
