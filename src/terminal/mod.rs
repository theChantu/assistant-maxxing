use chrono::{DateTime, Utc};
use sqlx::{FromRow, SqlitePool};
use thiserror::Error;

use crate::{
    delivery::{DeliveryAdapter, DeliveryEnvelope, DeliveryFailure, DeliveryFailureKind},
    identity::UserId,
    transport::Transport,
};

pub(crate) mod control;
pub(crate) mod tui;

const MAX_INBOX_ITEMS: u32 = 100;

#[derive(Clone, Debug)]
pub(crate) struct TerminalInboxStore {
    pool: SqlitePool,
}

impl TerminalInboxStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    async fn deliver(&self, delivery: DeliveryEnvelope<'_>) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            INSERT INTO terminal_inbox (
                id, user_id, delivery_transport, delivery_address, content,
                status, created_at_unix, read_at_unix
            ) VALUES (?, ?, 'terminal', ?, ?, 'unread', ?, NULL)
            ON CONFLICT (id) DO NOTHING
            "#,
        )
        .bind(delivery.id.to_string())
        .bind(delivery.user_id.as_i64())
        .bind(delivery.target.address.as_str())
        .bind(delivery.content)
        .bind(Utc::now().timestamp())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        limit: u32,
    ) -> Result<Vec<TerminalInboxItem>, TerminalInboxError> {
        if limit == 0 || limit > MAX_INBOX_ITEMS {
            return Err(TerminalInboxError::InvalidLimit);
        }
        let rows = sqlx::query_as::<_, InboxRow>(
            r#"
            SELECT terminal_inbox.id, terminal_inbox.user_id, terminal_inbox.content,
                terminal_inbox.status, terminal_inbox.created_at_unix,
                terminal_inbox.read_at_unix
            FROM terminal_inbox
            JOIN users ON users.id = terminal_inbox.user_id
            WHERE terminal_inbox.user_id = ? AND users.status = 'active'
            ORDER BY terminal_inbox.created_at_unix DESC, terminal_inbox.id DESC
            LIMIT ?
            "#,
        )
        .bind(user_id.as_i64())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(TerminalInboxItem::try_from).collect()
    }

    pub(crate) async fn mark_read(
        &self,
        user_id: UserId,
        id: uuid::Uuid,
        now: DateTime<Utc>,
    ) -> Result<bool, TerminalInboxError> {
        let result = sqlx::query(
            r#"
            UPDATE terminal_inbox
            SET status = 'read', read_at_unix = MAX(created_at_unix, ?)
            WHERE id = ? AND user_id = ? AND status = 'unread'
                AND EXISTS (
                    SELECT 1 FROM users
                    WHERE users.id = terminal_inbox.user_id AND users.status = 'active'
                )
            "#,
        )
        .bind(now.timestamp())
        .bind(id.to_string())
        .bind(user_id.as_i64())
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TerminalDelivery {
    inbox: TerminalInboxStore,
}

impl TerminalDelivery {
    pub(crate) fn new(inbox: TerminalInboxStore) -> Self {
        Self { inbox }
    }
}

impl DeliveryAdapter for TerminalDelivery {
    async fn send(&self, delivery: DeliveryEnvelope<'_>) -> Result<(), DeliveryFailure> {
        if delivery.target.transport != Transport::terminal() {
            return Err(DeliveryFailure::new(
                DeliveryFailureKind::UnsupportedTransport,
            ));
        }
        self.inbox
            .deliver(delivery)
            .await
            .map_err(|_| DeliveryFailure::new(DeliveryFailureKind::Io))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TerminalInboxItem {
    pub(crate) id: uuid::Uuid,
    pub(crate) user_id: UserId,
    pub(crate) content: String,
    pub(crate) unread: bool,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) read_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct InboxRow {
    id: String,
    user_id: i64,
    content: String,
    status: String,
    created_at_unix: i64,
    read_at_unix: Option<i64>,
}

impl TryFrom<InboxRow> for TerminalInboxItem {
    type Error = TerminalInboxError;

    fn try_from(row: InboxRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id.parse()?,
            user_id: if row.user_id > 0 {
                UserId::from_i64(row.user_id)
            } else {
                return Err(TerminalInboxError::InvalidStoredValue);
            },
            content: row.content,
            unread: match row.status.as_str() {
                "unread" => true,
                "read" => false,
                _ => return Err(TerminalInboxError::InvalidStoredValue),
            },
            created_at: DateTime::from_timestamp(row.created_at_unix, 0)
                .ok_or(TerminalInboxError::InvalidTimestamp)?,
            read_at: row
                .read_at_unix
                .map(|value| {
                    DateTime::from_timestamp(value, 0).ok_or(TerminalInboxError::InvalidTimestamp)
                })
                .transpose()?,
        })
    }
}

#[derive(Debug, Error)]
pub(crate) enum TerminalInboxError {
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("terminal inbox limit is invalid")]
    InvalidLimit,
    #[error("terminal inbox contains an invalid timestamp")]
    InvalidTimestamp,
    #[error("terminal inbox contains an invalid value")]
    InvalidStoredValue,
    #[error("terminal inbox ID is invalid")]
    InvalidId(#[from] uuid::Error),
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        delivery::{DeliveryAdapter, DeliveryEnvelope, store::DeliveryStore},
        identity::IdentityStore,
        reminder::{NewReminder, store::ReminderStore},
        storage::connect_with_options,
        transport::{DeliveryTarget, ExternalId, Principal, Transport},
    };

    use super::{TerminalDelivery, TerminalInboxStore};

    #[tokio::test]
    async fn delivery_is_durable_idempotent_and_owner_scoped() {
        let directory = tempfile::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let now = Utc.with_ymd_and_hms(2026, 9, 1, 12, 0, 0).single().unwrap();
        let principal = terminal_principal("local_owner");
        let owner = identities
            .bootstrap_admin(&principal, chrono_tz::UTC, now)
            .await
            .unwrap();
        let other = identities
            .bootstrap_admin(&terminal_principal("other_owner"), chrono_tz::UTC, now)
            .await
            .unwrap();
        let reminder = NewReminder::new(
            owner.id,
            DeliveryTarget::new(principal.transport, principal.external_id),
            "Check the durable inbox",
            now + TimeDelta::hours(1),
            now,
            "terminal-inbox-test",
        )
        .unwrap();
        ReminderStore::new(pool.clone())
            .insert(&reminder)
            .await
            .unwrap();
        let delivery_store = DeliveryStore::new(pool.clone());
        delivery_store
            .queue_due_reminder(reminder.due_at)
            .await
            .unwrap();
        let claim = delivery_store
            .claim_next(reminder.due_at, now)
            .await
            .unwrap()
            .unwrap();
        let inbox = TerminalInboxStore::new(pool.clone());
        let adapter = TerminalDelivery::new(inbox.clone());
        let envelope = DeliveryEnvelope {
            id: claim.outbox_id,
            user_id: claim.user_id,
            target: &claim.delivery_target,
            content: &claim.content,
        };

        adapter.send(envelope).await.unwrap();
        adapter.send(envelope).await.unwrap();

        let items = inbox.list(owner.id, 100).await.unwrap();
        assert_eq!(items.len(), 1);
        assert!(items[0].unread);
        assert_eq!(items[0].content, "Check the durable inbox");
        assert!(inbox.list(other.id, 100).await.unwrap().is_empty());
        assert!(
            !inbox
                .mark_read(other.id, claim.outbox_id, now)
                .await
                .unwrap()
        );
        assert!(
            inbox
                .mark_read(owner.id, claim.outbox_id, now)
                .await
                .unwrap()
        );
        assert!(!inbox.list(owner.id, 100).await.unwrap()[0].unread);

        drop(adapter);
        drop(inbox);
        drop(delivery_store);
        drop(identities);
        pool.close().await;
        let reopened = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let persisted = TerminalInboxStore::new(reopened)
            .list(owner.id, 100)
            .await
            .unwrap();
        assert_eq!(persisted.len(), 1);
        assert!(!persisted[0].unread);
    }

    fn terminal_principal(id: &str) -> Principal {
        Principal::new(
            Transport::terminal(),
            ExternalId::new(id).expect("test terminal ID should be valid"),
        )
    }
}
