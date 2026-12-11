use chrono::{DateTime, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, SqliteTransactionMode, TransactionOptions, TransactionTrait,
    sea_query::{Expr, ExprTrait, Query},
};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::SqlitePool;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    entity::{
        delivery_outbox, query::active_user_ids, reminder as reminder_entity,
        reminder_snooze_receipt, todo_due_notification, user,
    },
    identity::UserId,
    transport::{DeliveryTarget, ExternalId, Transport},
};

use super::{
    CancelReminderOutcome, CreateReminderOutcome, NewReminder, Reminder, ReminderListFilter,
    ReminderStatus, ReminderStatusError, ReminderValidationError, SnoozeReminderOutcome,
    validate_idempotency_key,
};

pub(crate) const MAX_LIST_LIMIT: u32 = 100;

#[derive(Clone, Debug)]
pub(crate) struct ReminderStore {
    db: DatabaseConnection,
}

impl ReminderStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    pub(crate) async fn create_idempotent(
        &self,
        reminder: &NewReminder,
    ) -> Result<CreateReminderOutcome, StoreError> {
        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let outcome = Self::create_idempotent_on(&transaction, reminder).await?;
        transaction.commit().await?;
        Ok(outcome)
    }

    pub(crate) async fn create_idempotent_on<C: ConnectionTrait>(
        connection: &C,
        reminder: &NewReminder,
    ) -> Result<CreateReminderOutcome, StoreError> {
        let user_id = reminder.user_id.as_i64();
        let existing = key_lookup(connection, user_id, &reminder.idempotency_key).await?;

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
        if snooze_receipt_lookup(connection, user_id, &reminder.idempotency_key)
            .await?
            .is_some()
        {
            return Ok(CreateReminderOutcome::IdempotencyConflict);
        }

        let id = reminder.id.to_string();
        reminder_entity::Entity::insert(reminder_entity::ActiveModel {
            id: Set(id.clone()),
            user_id: Set(user_id),
            delivery_transport: Set(reminder.delivery_target.transport.as_str().to_owned()),
            delivery_address: Set(reminder.delivery_target.address.as_str().to_owned()),
            content: Set(reminder.content.clone()),
            creation_idempotency_key: Set(reminder.idempotency_key.clone()),
            cancellation_idempotency_key: Set(None),
            due_at_unix: Set(reminder.due_at.timestamp()),
            status: Set("pending".to_owned()),
            created_at_unix: Set(reminder.created_at.timestamp()),
            delivered_at_unix: Set(None),
            failed_at_unix: Set(None),
            cancelled_at_unix: Set(None),
        })
        .exec_without_returning(connection)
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
        let row = reminder_entity::Entity::find_by_id(id)
            .filter(reminder_entity::Column::UserId.eq(user_id))
            .one(&self.db)
            .await?;

        row.map(Reminder::try_from).transpose()
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        filter: ReminderListFilter,
        limit: u32,
    ) -> Result<Vec<Reminder>, StoreError> {
        self.list_matching(user_id, filter, limit, None).await
    }

    pub(crate) async fn list_matching(
        &self,
        user_id: UserId,
        filter: ReminderListFilter,
        limit: u32,
        phrase: Option<&str>,
    ) -> Result<Vec<Reminder>, StoreError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(StoreError::InvalidListLimit(limit));
        }
        let active = user::Entity::find_by_id(user_id.as_i64())
            .filter(user::Column::Status.eq("active"))
            .one(&self.db)
            .await?;
        if active.is_none() {
            return Err(StoreError::Forbidden);
        }

        let mut query = reminder_entity::Entity::find()
            .filter(reminder_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(reminder_entity::Column::UserId.in_subquery(active_user_ids()))
            .order_by_asc(reminder_entity::Column::DueAtUnix)
            .order_by_asc(reminder_entity::Column::CreatedAtUnix)
            .order_by_asc(reminder_entity::Column::Id)
            .limit(u64::from(limit));
        if matches!(filter, ReminderListFilter::Active) {
            query = query.filter(reminder_entity::Column::Status.is_in(["pending", "queued"]));
        }
        if let Some(phrase) = phrase {
            query = query.filter(Expr::cust_with_values(
                "instr(lower(content), lower(?)) > 0",
                [phrase],
            ));
        }
        let rows = query.all(&self.db).await?;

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

        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let outcome =
            Self::cancel_on(&transaction, user_id, id, idempotency_key, cancelled_at).await?;
        transaction.commit().await?;
        Ok(outcome)
    }

    pub(crate) async fn cancel_on<C: ConnectionTrait>(
        connection: &C,
        user_id: UserId,
        id: Uuid,
        idempotency_key: &str,
        cancelled_at: DateTime<Utc>,
    ) -> Result<CancelReminderOutcome, StoreError> {
        validate_idempotency_key(idempotency_key).map_err(StoreError::InvalidIdempotencyKey)?;
        let user_id_value = user_id.as_i64();
        let active = user::Entity::find_by_id(user_id_value)
            .filter(user::Column::Status.eq("active"))
            .one(connection)
            .await?;
        if active.is_none() {
            return Err(StoreError::Forbidden);
        }
        let id_value = id.to_string();
        let existing_key = key_lookup(connection, user_id_value, idempotency_key).await?;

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
        if snooze_receipt_lookup(connection, user_id_value, idempotency_key)
            .await?
            .is_some()
        {
            return Ok(CancelReminderOutcome::IdempotencyConflict);
        }

        delivery_outbox::Entity::update_many()
            .col_expr(delivery_outbox::Column::Status, Expr::value("cancelled"))
            .col_expr(
                delivery_outbox::Column::ClaimToken,
                Expr::value(None::<String>),
            )
            .col_expr(
                delivery_outbox::Column::ClaimedAtUnix,
                Expr::value(None::<i64>),
            )
            .col_expr(
                delivery_outbox::Column::TerminalAtUnix,
                Expr::value(cancelled_at.timestamp()),
            )
            .col_expr(
                delivery_outbox::Column::FailureKind,
                Expr::value(None::<String>),
            )
            .filter(delivery_outbox::Column::UserId.eq(user_id_value))
            .filter(delivery_outbox::Column::SourceKind.eq("reminder"))
            .filter(delivery_outbox::Column::ReminderId.eq(&id_value))
            .filter(delivery_outbox::Column::Status.eq("pending"))
            .exec(connection)
            .await?;

        let cancelled_outbox_ids = Query::select()
            .column(delivery_outbox::Column::ReminderId)
            .from(delivery_outbox::Entity)
            .and_where(Expr::col(delivery_outbox::Column::UserId).eq(user_id_value))
            .and_where(Expr::col(delivery_outbox::Column::SourceKind).eq("reminder"))
            .and_where(Expr::col(delivery_outbox::Column::Status).eq("cancelled"))
            .to_owned();
        let cancelled = reminder_entity::Entity::update_many()
            .col_expr(reminder_entity::Column::Status, Expr::value("cancelled"))
            .col_expr(
                reminder_entity::Column::CancellationIdempotencyKey,
                Expr::value(idempotency_key),
            )
            .col_expr(
                reminder_entity::Column::CancelledAtUnix,
                Expr::value(cancelled_at.timestamp()),
            )
            .filter(reminder_entity::Column::Id.eq(&id_value))
            .filter(reminder_entity::Column::UserId.eq(user_id_value))
            .filter(
                Condition::any()
                    .add(reminder_entity::Column::Status.eq("pending"))
                    .add(
                        Condition::all()
                            .add(reminder_entity::Column::Status.eq("queued"))
                            .add(reminder_entity::Column::Id.in_subquery(cancelled_outbox_ids)),
                    ),
            )
            .exec(connection)
            .await?;

        let outcome = if cancelled.rows_affected == 1 {
            let row = fetch_reminder(connection, user_id_value, &id_value)
                .await?
                .ok_or(StoreError::InsertedReminderMissing(id))?;
            // The status transition can trigger removal of a linked todo notification.
            debug_assert_eq!(row.status, ReminderStatus::Cancelled);
            CancelReminderOutcome::Cancelled
        } else {
            let status = fetch_reminder(connection, user_id_value, &id_value)
                .await?
                .map(|reminder| reminder.status);
            match status {
                Some(ReminderStatus::Queued) => CancelReminderOutcome::Processing,
                Some(ReminderStatus::Delivered) => CancelReminderOutcome::Delivered,
                Some(ReminderStatus::Failed) => CancelReminderOutcome::Failed,
                Some(ReminderStatus::Cancelled | ReminderStatus::Pending) => {
                    CancelReminderOutcome::IdempotencyConflict
                }
                None => CancelReminderOutcome::NotFound,
            }
        };

        Ok(outcome)
    }

    pub(crate) async fn snooze(
        &self,
        user_id: UserId,
        id: Uuid,
        snoozed_until: DateTime<Utc>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<SnoozeReminderOutcome, StoreError> {
        validate_idempotency_key(idempotency_key).map_err(StoreError::InvalidIdempotencyKey)?;
        let snooze_seconds = snoozed_until.timestamp().saturating_sub(now.timestamp());
        if snooze_seconds <= 0 || snooze_seconds > chrono::TimeDelta::days(30).num_seconds() {
            return Err(StoreError::InvalidSnoozeTime);
        }
        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let user_id_value = user_id.as_i64();
        let active = user::Entity::find_by_id(user_id_value)
            .filter(user::Column::Status.eq("active"))
            .one(&transaction)
            .await?;
        if active.is_none() {
            return Err(StoreError::Forbidden);
        }
        if key_lookup(&transaction, user_id_value, idempotency_key)
            .await?
            .is_some()
        {
            return Ok(SnoozeReminderOutcome::IdempotencyConflict);
        }
        let payload_hash = snooze_payload_hash(id, snoozed_until);
        if let Some(receipt) =
            snooze_receipt_lookup(&transaction, user_id_value, idempotency_key).await?
        {
            let outcome = if receipt.reminder_id == id.to_string()
                && receipt.payload_hash == payload_hash
                && receipt.snoozed_until_unix == snoozed_until.timestamp()
            {
                fetch_reminder(
                    &transaction,
                    user_id_value,
                    &receipt.replacement_reminder_id,
                )
                .await?
                .map(SnoozeReminderOutcome::Replayed)
                .ok_or(StoreError::InsertedReminderMissing(id))?
            } else {
                SnoozeReminderOutcome::IdempotencyConflict
            };
            transaction.commit().await?;
            return Ok(outcome);
        }
        let id_value = id.to_string();
        let Some(existing) = fetch_reminder(&transaction, user_id_value, &id_value).await? else {
            transaction.commit().await?;
            return Ok(SnoozeReminderOutcome::NotFound);
        };
        let terminal = match existing.status {
            ReminderStatus::Delivered => Some(SnoozeReminderOutcome::Delivered),
            ReminderStatus::Failed => Some(SnoozeReminderOutcome::Failed),
            ReminderStatus::Cancelled => Some(SnoozeReminderOutcome::Cancelled),
            ReminderStatus::Pending | ReminderStatus::Queued => None,
        };
        if let Some(outcome) = terminal {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let linked_todo = todo_due_notification::Entity::find()
            .filter(todo_due_notification::Column::UserId.eq(user_id_value))
            .filter(todo_due_notification::Column::ReminderId.eq(&id_value))
            .one(&transaction)
            .await?
            .is_some();
        if linked_todo {
            transaction.commit().await?;
            return Ok(SnoozeReminderOutcome::LinkedTodo);
        }
        if existing.status == ReminderStatus::Queued {
            let sending = delivery_outbox::Entity::find()
                .filter(delivery_outbox::Column::UserId.eq(user_id_value))
                .filter(delivery_outbox::Column::SourceKind.eq("reminder"))
                .filter(delivery_outbox::Column::ReminderId.eq(&id_value))
                .filter(delivery_outbox::Column::Status.eq("sending"))
                .one(&transaction)
                .await?
                .is_some();
            if sending {
                transaction.commit().await?;
                return Ok(SnoozeReminderOutcome::Processing);
            }
            delivery_outbox::Entity::update_many()
                .col_expr(delivery_outbox::Column::Status, Expr::value("cancelled"))
                .col_expr(
                    delivery_outbox::Column::ClaimToken,
                    Expr::value(None::<String>),
                )
                .col_expr(
                    delivery_outbox::Column::ClaimedAtUnix,
                    Expr::value(None::<i64>),
                )
                .col_expr(
                    delivery_outbox::Column::TerminalAtUnix,
                    Expr::value(now.timestamp()),
                )
                .col_expr(
                    delivery_outbox::Column::FailureKind,
                    Expr::value(None::<String>),
                )
                .filter(delivery_outbox::Column::UserId.eq(user_id_value))
                .filter(delivery_outbox::Column::SourceKind.eq("reminder"))
                .filter(delivery_outbox::Column::ReminderId.eq(&id_value))
                .filter(delivery_outbox::Column::Status.eq("pending"))
                .exec(&transaction)
                .await?;
        }

        let replacement_id = Uuid::new_v4();
        let internal_token = Uuid::new_v4();
        reminder_entity::Entity::insert(reminder_entity::ActiveModel {
            id: Set(replacement_id.to_string()),
            user_id: Set(user_id_value),
            delivery_transport: Set(existing.delivery_target.transport.as_str().to_owned()),
            delivery_address: Set(existing.delivery_target.address.as_str().to_owned()),
            content: Set(existing.content),
            creation_idempotency_key: Set(format!("snooze-create:{internal_token}")),
            cancellation_idempotency_key: Set(None),
            due_at_unix: Set(snoozed_until.timestamp()),
            status: Set("pending".to_owned()),
            created_at_unix: Set(now.timestamp()),
            delivered_at_unix: Set(None),
            failed_at_unix: Set(None),
            cancelled_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
        .await?;
        let cancelled = reminder_entity::Entity::update_many()
            .col_expr(reminder_entity::Column::Status, Expr::value("cancelled"))
            .col_expr(
                reminder_entity::Column::CancellationIdempotencyKey,
                Expr::value(format!("snooze-cancel:{internal_token}")),
            )
            .col_expr(
                reminder_entity::Column::CancelledAtUnix,
                Expr::value(now.timestamp()),
            )
            .filter(reminder_entity::Column::Id.eq(&id_value))
            .filter(reminder_entity::Column::UserId.eq(user_id_value))
            .filter(reminder_entity::Column::Status.eq(existing.status.as_str()))
            .exec(&transaction)
            .await?;
        if cancelled.rows_affected != 1 {
            return Err(StoreError::TransitionConflict);
        }
        reminder_snooze_receipt::Entity::insert(reminder_snooze_receipt::ActiveModel {
            user_id: Set(user_id_value),
            idempotency_key: Set(idempotency_key.to_owned()),
            payload_hash: Set(payload_hash),
            reminder_id: Set(id_value),
            replacement_reminder_id: Set(replacement_id.to_string()),
            snoozed_until_unix: Set(snoozed_until.timestamp()),
            created_at_unix: Set(now.timestamp()),
        })
        .exec_without_returning(&transaction)
        .await?;
        let replacement = fetch_reminder(&transaction, user_id_value, &replacement_id.to_string())
            .await?
            .ok_or(StoreError::InsertedReminderMissing(replacement_id))?;
        transaction.commit().await?;
        Ok(SnoozeReminderOutcome::Snoozed(replacement))
    }
}

impl TryFrom<reminder_entity::Model> for Reminder {
    type Error = StoreError;

    fn try_from(row: reminder_entity::Model) -> Result<Self, Self::Error> {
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

async fn fetch_reminder<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    id: &str,
) -> Result<Option<Reminder>, StoreError> {
    let row = reminder_entity::Entity::find_by_id(id)
        .filter(reminder_entity::Column::UserId.eq(user_id))
        .one(connection)
        .await?;
    row.map(Reminder::try_from).transpose()
}

async fn key_lookup<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    key: &str,
) -> Result<Option<reminder_entity::Model>, sea_orm::DbErr> {
    reminder_entity::Entity::find()
        .filter(reminder_entity::Column::UserId.eq(user_id))
        .filter(
            Condition::any()
                .add(reminder_entity::Column::CreationIdempotencyKey.eq(key))
                .add(reminder_entity::Column::CancellationIdempotencyKey.eq(key)),
        )
        .one(connection)
        .await
}

async fn snooze_receipt_lookup<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    key: &str,
) -> Result<Option<reminder_snooze_receipt::Model>, sea_orm::DbErr> {
    reminder_snooze_receipt::Entity::find_by_id((user_id, key.to_owned()))
        .one(connection)
        .await
}

fn snooze_payload_hash(id: Uuid, snoozed_until: DateTime<Utc>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(id.as_bytes());
    hasher.update(snoozed_until.timestamp().to_be_bytes());
    format!("{:x}", hasher.finalize())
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
    Database(#[from] sea_orm::DbErr),

    #[error("reminder operation requires an active user")]
    Forbidden,

    #[error("stored reminder ID is invalid")]
    InvalidId(#[from] uuid::Error),

    #[error(transparent)]
    InvalidDeliveryTarget(#[from] crate::transport::TransportValueError),

    #[error("reminder snooze time is invalid")]
    InvalidSnoozeTime,

    #[error("reminder state changed during snooze")]
    TransitionConflict,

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
            SnoozeReminderOutcome,
        },
        storage::connect_with_options,
        todo::{CreateTodoRequest, store::TodoStore},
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
    async fn snoozes_by_atomic_replacement_and_reserves_the_operation_key() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = ReminderStore::new(pool);
        let reminder = new_reminder(user_id);
        store.insert(&reminder).await.unwrap();
        let now = reminder.created_at + Duration::minutes(5);
        let snoozed_until = now + Duration::hours(1);

        assert!(matches!(
            store
                .snooze(user_id, reminder.id, now, "snooze-now", now)
                .await,
            Err(StoreError::InvalidSnoozeTime)
        ));
        assert!(matches!(
            store
                .snooze(
                    user_id,
                    reminder.id,
                    now + Duration::days(31),
                    "snooze-too-long",
                    now,
                )
                .await,
            Err(StoreError::InvalidSnoozeTime)
        ));

        let first = store
            .snooze(user_id, reminder.id, snoozed_until, "snooze-1", now)
            .await
            .unwrap();
        let SnoozeReminderOutcome::Snoozed(replacement) = first else {
            panic!("first snooze should create a replacement");
        };
        let replay = store
            .snooze(user_id, reminder.id, snoozed_until, "snooze-1", now)
            .await
            .unwrap();
        assert_eq!(replay, SnoozeReminderOutcome::Replayed(replacement.clone()));
        assert_eq!(replacement.due_at, snoozed_until);
        assert_eq!(replacement.content, reminder.content);
        assert_ne!(replacement.id, reminder.id);
        assert_eq!(
            store
                .find(user_id, reminder.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Cancelled
        );
        assert_eq!(
            store
                .snooze(
                    user_id,
                    reminder.id,
                    snoozed_until + Duration::hours(1),
                    "snooze-1",
                    now,
                )
                .await
                .unwrap(),
            SnoozeReminderOutcome::IdempotencyConflict
        );
        assert_eq!(
            store
                .create_idempotent(&new_reminder_with_key(user_id, "snooze-1"))
                .await
                .unwrap(),
            CreateReminderOutcome::IdempotencyConflict
        );
        assert_eq!(
            store
                .cancel(user_id, replacement.id, "snooze-1", now)
                .await
                .unwrap(),
            CancelReminderOutcome::IdempotencyConflict
        );
    }

    #[tokio::test]
    async fn snoozes_retry_waiting_delivery_but_refuses_an_active_send() {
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
        let snoozed = store
            .snooze(
                user_id,
                retrying.id,
                retrying.due_at + Duration::hours(1),
                "snooze-retry",
                retrying.due_at,
            )
            .await
            .unwrap();
        assert!(matches!(snoozed, SnoozeReminderOutcome::Snoozed(_)));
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
        delivery_store
            .claim_next(active.due_at, active.created_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            store
                .snooze(
                    user_id,
                    active.id,
                    active.due_at + Duration::hours(1),
                    "snooze-active",
                    active.due_at,
                )
                .await
                .unwrap(),
            SnoozeReminderOutcome::Processing
        );
        assert_eq!(
            store
                .find(user_id, active.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Queued
        );
    }

    #[tokio::test]
    async fn refuses_to_snooze_a_todo_notification_independently() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let now = Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).single().unwrap();
        let mut request = CreateTodoRequest::new("Linked reminder");
        request.due_at = Some(now + Duration::hours(1));
        request.notification_target = Some(test_delivery_target("123456789"));
        TodoStore::new(pool.clone())
            .create(user_id, &request, "linked-todo", now)
            .await
            .unwrap();
        let reminder_id: String =
            sqlx::query_scalar("SELECT reminder_id FROM todo_due_notifications WHERE user_id = ?")
                .bind(user_id.as_i64())
                .fetch_one(&pool)
                .await
                .unwrap();

        assert_eq!(
            ReminderStore::new(pool)
                .snooze(
                    user_id,
                    Uuid::parse_str(&reminder_id).unwrap(),
                    now + Duration::hours(2),
                    "snooze-linked",
                    now,
                )
                .await
                .unwrap(),
            SnoozeReminderOutcome::LinkedTodo
        );
    }

    #[tokio::test]
    async fn snooze_receipt_schema_rejects_invalid_hashes_keys_and_ownership() {
        let (_directory, _options, pool, owner_id) = test_database().await;
        let other_id = add_user(&pool).await;
        let store = ReminderStore::new(pool.clone());
        let original = new_reminder(owner_id);
        let replacement = new_reminder(owner_id);
        store.insert(&original).await.unwrap();
        store.insert(&replacement).await.unwrap();
        let sql = r#"
            INSERT INTO reminder_snooze_receipts (
                user_id, idempotency_key, payload_hash, reminder_id,
                replacement_reminder_id, snoozed_until_unix, created_at_unix
            ) VALUES (?, ?, ?, ?, ?, ?, ?)
        "#;
        let values = |user_id: UserId, key: &str, hash: &str| {
            (
                user_id.as_i64(),
                key.to_owned(),
                hash.to_owned(),
                original.id.to_string(),
                replacement.id.to_string(),
                replacement.due_at.timestamp(),
                replacement.created_at.timestamp(),
            )
        };

        let invalid_hash = values(owner_id, "invalid-hash", "not-a-hash");
        assert!(
            sqlx::query(sql)
                .bind(invalid_hash.0)
                .bind(invalid_hash.1)
                .bind(invalid_hash.2)
                .bind(invalid_hash.3)
                .bind(invalid_hash.4)
                .bind(invalid_hash.5)
                .bind(invalid_hash.6)
                .execute(&pool)
                .await
                .is_err()
        );

        let reused_key = values(owner_id, &original.idempotency_key, &"a".repeat(64));
        assert!(
            sqlx::query(sql)
                .bind(reused_key.0)
                .bind(reused_key.1)
                .bind(reused_key.2)
                .bind(reused_key.3)
                .bind(reused_key.4)
                .bind(reused_key.5)
                .bind(reused_key.6)
                .execute(&pool)
                .await
                .is_err()
        );

        let cross_owner = values(other_id, "cross-owner", &"b".repeat(64));
        assert!(
            sqlx::query(sql)
                .bind(cross_owner.0)
                .bind(cross_owner.1)
                .bind(cross_owner.2)
                .bind(cross_owner.3)
                .bind(cross_owner.4)
                .bind(cross_owner.5)
                .bind(cross_owner.6)
                .execute(&pool)
                .await
                .is_err()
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
        let unowned_snooze = store
            .snooze(
                other_id,
                reminder.id,
                reminder.created_at + Duration::hours(2),
                "snooze-unowned",
                reminder.created_at,
            )
            .await
            .expect("snooze lookup should be safe");

        assert_eq!(unowned, CancelReminderOutcome::NotFound);
        assert_eq!(missing, CancelReminderOutcome::NotFound);
        assert_eq!(unowned_snooze, SnoozeReminderOutcome::NotFound);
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
        let directory = crate::test_folders::tempdir().expect("temp directory should be created");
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
