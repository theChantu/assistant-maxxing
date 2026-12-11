use chrono::{DateTime, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
    sea_query::{Alias, Expr, Func},
};
#[cfg(test)]
use sqlx::SqlitePool;
use thiserror::Error;

use crate::{
    delivery::{DeliveryAdapter, DeliveryEnvelope, DeliveryFailure, DeliveryFailureKind},
    entity::{query::active_user_ids, terminal_inbox},
    identity::UserId,
    transport::Transport,
};

pub(crate) mod control;
pub(crate) mod tui;

const MAX_INBOX_ITEMS: u32 = 100;

#[derive(Clone, Debug)]
pub(crate) struct TerminalInboxStore {
    db: DatabaseConnection,
}

impl TerminalInboxStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    async fn deliver(&self, delivery: DeliveryEnvelope<'_>) -> Result<(), sea_orm::DbErr> {
        terminal_inbox::Entity::insert(terminal_inbox::ActiveModel {
            id: Set(delivery.id.to_string()),
            user_id: Set(delivery.user_id.as_i64()),
            delivery_transport: Set(Transport::terminal().to_string()),
            delivery_address: Set(delivery.target.address.as_str().to_owned()),
            content: Set(delivery.content.to_owned()),
            status: Set("unread".to_owned()),
            created_at_unix: Set(Utc::now().timestamp()),
            read_at_unix: Set(None),
        })
        .on_conflict_do_nothing()
        .exec_without_returning(&self.db)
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
        let rows = terminal_inbox::Entity::find()
            .filter(terminal_inbox::Column::UserId.eq(user_id.as_i64()))
            .filter(terminal_inbox::Column::UserId.in_subquery(active_user_ids()))
            .order_by_desc(terminal_inbox::Column::CreatedAtUnix)
            .order_by_desc(terminal_inbox::Column::Id)
            .limit(u64::from(limit))
            .all(&self.db)
            .await?;
        rows.into_iter().map(TerminalInboxItem::try_from).collect()
    }

    pub(crate) async fn mark_read(
        &self,
        user_id: UserId,
        id: uuid::Uuid,
        now: DateTime<Utc>,
    ) -> Result<bool, TerminalInboxError> {
        let read_at = Func::cust(Alias::new("MAX"))
            .arg(Expr::col(terminal_inbox::Column::CreatedAtUnix))
            .arg(now.timestamp());
        let result = terminal_inbox::Entity::update_many()
            .col_expr(terminal_inbox::Column::Status, Expr::value("read"))
            .col_expr(terminal_inbox::Column::ReadAtUnix, read_at.into())
            .filter(terminal_inbox::Column::Id.eq(id.to_string()))
            .filter(terminal_inbox::Column::UserId.eq(user_id.as_i64()))
            .filter(terminal_inbox::Column::Status.eq("unread"))
            .filter(terminal_inbox::Column::UserId.in_subquery(active_user_ids()))
            .exec(&self.db)
            .await?;
        Ok(result.rows_affected == 1)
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

impl TryFrom<terminal_inbox::Model> for TerminalInboxItem {
    type Error = TerminalInboxError;

    fn try_from(row: terminal_inbox::Model) -> Result<Self, Self::Error> {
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
    Database(#[from] sea_orm::DbErr),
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
            interaction: None,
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
