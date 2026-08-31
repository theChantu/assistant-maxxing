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
                cancellation_idempotency_key, due_at_unix, status, created_at_unix,
                delivered_at_unix, failed_at_unix, cancelled_at_unix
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
                created_at_unix,
                delivered_at_unix,
                failed_at_unix,
                cancelled_at_unix
            )
            VALUES (?, ?, ?, ?, ?, ?, NULL, ?, 'pending', ?, NULL, NULL, NULL)
            "#,
        )
        .bind(&id)
        .bind(user_id)
        .bind(reminder.delivery_target.transport.as_str())
        .bind(reminder.delivery_target.address.as_str())
        .bind(&reminder.content)
        .bind(&reminder.idempotency_key)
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
                cancellation_idempotency_key, due_at_unix, status, created_at_unix,
                delivered_at_unix, failed_at_unix, cancelled_at_unix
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
                cancellation_idempotency_key, due_at_unix, status, created_at_unix,
                delivered_at_unix, failed_at_unix, cancelled_at_unix
            FROM reminders
            WHERE user_id = ?
                AND (? = 0 OR status IN ('pending', 'queued'))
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
                cancellation_idempotency_key, due_at_unix, status, created_at_unix,
                delivered_at_unix, failed_at_unix, cancelled_at_unix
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

        sqlx::query(
            r#"
            UPDATE delivery_outbox
            SET status = 'cancelled', claim_token = NULL, claimed_at_unix = NULL,
                terminal_at_unix = ?, failure_kind = NULL
            WHERE user_id = ? AND source_kind = 'reminder' AND reminder_id = ?
                AND status = 'pending'
            "#,
        )
        .bind(cancelled_at.timestamp())
        .bind(user_id_value)
        .bind(&id_value)
        .execute(&mut *connection)
        .await?;

        let cancelled = sqlx::query_as::<_, ReminderRow>(
            r#"
            UPDATE reminders
            SET
                status = 'cancelled',
                cancellation_idempotency_key = ?,
                cancelled_at_unix = ?
            WHERE id = ?
                AND user_id = ?
                AND (
                    status = 'pending'
                    OR (status = 'queued' AND EXISTS (
                        SELECT 1 FROM delivery_outbox
                        WHERE delivery_outbox.user_id = reminders.user_id
                            AND delivery_outbox.source_kind = 'reminder'
                            AND delivery_outbox.reminder_id = reminders.id
                            AND delivery_outbox.status = 'cancelled'
                    ))
                )
            RETURNING
                id, user_id, delivery_transport, delivery_address, content, creation_idempotency_key,
                cancellation_idempotency_key, due_at_unix, status, created_at_unix,
                delivered_at_unix, failed_at_unix, cancelled_at_unix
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
                Some("queued") => CancelReminderOutcome::Processing,
                Some("delivered") => CancelReminderOutcome::Delivered,
                Some("failed") => CancelReminderOutcome::Failed,
                Some("cancelled" | "pending") => CancelReminderOutcome::IdempotencyConflict,
                None => CancelReminderOutcome::NotFound,
                Some(status) => {
                    return Err(StoreError::InvalidStatus(ReminderStatusError::new(status)));
                }
            }
        };

        Ok(outcome)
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
    created_at_unix: i64,
    delivered_at_unix: Option<i64>,
    failed_at_unix: Option<i64>,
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
            created_at: timestamp("created_at_unix", row.created_at_unix)?,
            delivered_at: optional_timestamp("delivered_at_unix", row.delivered_at_unix)?,
            failed_at: optional_timestamp("failed_at_unix", row.failed_at_unix)?,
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
            cancellation_idempotency_key, due_at_unix, status, created_at_unix,
            delivered_at_unix, failed_at_unix, cancelled_at_unix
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

    #[error("reminder list limit must be between 1 and {MAX_LIST_LIMIT}")]
    InvalidListLimit(u32),

    #[error("invalid reminder idempotency key")]
    InvalidIdempotencyKey(#[source] ReminderValidationError),

    #[error("reminder idempotency key conflicts with an earlier action")]
    IdempotencyConflict,

    #[error("inserted reminder {0} could not be read back")]
    InsertedReminderMissing(Uuid),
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
        delivery::{DeliveryFailureKind, store::DeliveryStore},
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
        assert_eq!(found.created_at, reminder.created_at);
        assert_eq!(found.delivered_at, None);
        assert_eq!(found.failed_at, None);
        assert_eq!(found.cancelled_at, None);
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
        assert_eq!(stored.delivered_at, None);
        assert_eq!(stored.failed_at, None);
        assert_eq!(stored.cancelled_at, Some(cancelled_at));
        assert_eq!(
            stored.cancellation_idempotency_key.as_deref(),
            Some("cancel-1")
        );
        assert_eq!(changed_key, CancelReminderOutcome::IdempotencyConflict);
        assert_eq!(reused_key, CancelReminderOutcome::IdempotencyConflict);
    }

    #[tokio::test]
    async fn cancels_retry_backoff_but_not_an_active_delivery() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool.clone());
        let retrying = new_reminder(user_id);
        store.insert(&retrying).await.unwrap();
        delivery_store
            .queue_due_reminder(retrying.due_at)
            .await
            .unwrap();
        let retry_claim = delivery_store
            .claim_next(retrying.due_at, retrying.created_at)
            .await
            .unwrap()
            .unwrap();
        delivery_store
            .mark_failed(
                &retry_claim,
                retrying.due_at,
                DeliveryFailureKind::Network,
                Some(retrying.due_at + Duration::minutes(1)),
            )
            .await
            .unwrap();

        assert_eq!(
            store
                .cancel(user_id, retrying.id, "cancel-retry", retrying.due_at)
                .await
                .unwrap(),
            CancelReminderOutcome::Cancelled
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM delivery_outbox WHERE reminder_id = ?"
            )
            .bind(retrying.id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap(),
            "cancelled"
        );

        let active = new_reminder(user_id);
        store.insert(&active).await.unwrap();
        delivery_store
            .queue_due_reminder(active.due_at)
            .await
            .unwrap();
        let active_claim = delivery_store
            .claim_next(active.due_at, active.created_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            active_claim.source,
            crate::delivery::store::DeliverySource::Reminder(active.id)
        );
        assert_eq!(
            store
                .cancel(user_id, active.id, "cancel-active", active.due_at)
                .await
                .unwrap(),
            CancelReminderOutcome::Processing
        );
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
    async fn rejects_list_and_cancellation_for_disabled_users() {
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
