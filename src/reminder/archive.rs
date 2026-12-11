//! The reminder part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::{collections::HashMap, fmt};

use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::user_data::{UserDataError, ensure_bounded, limit_value, valid_text, valid_transport};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "reminders";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedReminder>, UserDataError> {
    let reminders = ReminderRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT id AS archive_id, delivery_transport, content, due_at_unix, status, created_at_unix, delivered_at_unix, failed_at_unix, cancelled_at_unix FROM reminders WHERE user_id = ? ORDER BY created_at_unix, id LIMIT ?",
        [user_id.into(), limit_value()],
    )).all(connection).await?;
    ensure_bounded(&reminders)?;
    Ok(reminders.into_iter().map(ArchivedReminder::from).collect())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedReminder {
    pub(crate) archive_id: String,
    pub(crate) delivery_transport: String,
    pub(crate) content: String,
    pub(crate) due_at_unix: i64,
    pub(crate) status: String,
    pub(crate) created_at_unix: i64,
    pub(crate) delivered_at_unix: Option<i64>,
    pub(crate) failed_at_unix: Option<i64>,
    pub(crate) cancelled_at_unix: Option<i64>,
}

impl fmt::Debug for ArchivedReminder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedReminder")
            .field("archive_id", &self.archive_id)
            .field("delivery_transport", &self.delivery_transport)
            .field("content", &"[REDACTED]")
            .field("status", &self.status)
            .finish()
    }
}

impl ArchivedReminder {
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
        let timestamps_match = match self.status.as_str() {
            "pending" | "queued" => {
                self.delivered_at_unix.is_none()
                    && self.failed_at_unix.is_none()
                    && self.cancelled_at_unix.is_none()
            }
            "delivered" => {
                self.delivered_at_unix
                    .is_some_and(|at| at >= self.due_at_unix)
                    && self.failed_at_unix.is_none()
                    && self.cancelled_at_unix.is_none()
            }
            "failed" => {
                self.failed_at_unix.is_some_and(|at| at >= self.due_at_unix)
                    && self.delivered_at_unix.is_none()
                    && self.cancelled_at_unix.is_none()
            }
            "cancelled" => {
                self.cancelled_at_unix
                    .is_some_and(|at| at >= self.created_at_unix)
                    && self.delivered_at_unix.is_none()
                    && self.failed_at_unix.is_none()
            }
            _ => false,
        };
        if Uuid::parse_str(&self.archive_id).is_err()
            || !valid_transport(&self.delivery_transport)
            || !valid_text(&self.content, 1500)
            || self.due_at_unix <= self.created_at_unix
            || !matches!(
                self.status.as_str(),
                "pending" | "queued" | "delivered" | "failed" | "cancelled"
            )
            || !timestamps_match
        {
            Err(UserDataError::InvalidArchive("reminder"))
        } else {
            Ok(())
        }
    }
}

#[derive(FromQueryResult)]
struct ReminderRow {
    archive_id: String,
    delivery_transport: String,
    content: String,
    due_at_unix: i64,
    status: String,
    created_at_unix: i64,
    delivered_at_unix: Option<i64>,
    failed_at_unix: Option<i64>,
    cancelled_at_unix: Option<i64>,
}

impl From<ReminderRow> for ArchivedReminder {
    fn from(row: ReminderRow) -> Self {
        Self {
            archive_id: row.archive_id,
            delivery_transport: row.delivery_transport,
            content: row.content,
            due_at_unix: row.due_at_unix,
            status: row.status,
            created_at_unix: row.created_at_unix,
            delivered_at_unix: row.delivered_at_unix,
            failed_at_unix: row.failed_at_unix,
            cancelled_at_unix: row.cancelled_at_unix,
        }
    }
}

pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    reminders: &[ArchivedReminder],
    delivery_targets: &HashMap<String, String>,
    archive_instance: &str,
) -> Result<HashMap<String, String>, UserDataError> {
    let mut reminder_map = HashMap::new();
    for reminder in reminders {
        let address = delivery_targets
            .get(&reminder.delivery_transport)
            .ok_or(UserDataError::InvalidArchive("reminder delivery transport"))?;
        let reminder_id = Uuid::new_v4().to_string();
        let status = if reminder.status == "queued" {
            "pending"
        } else {
            reminder.status.as_str()
        };
        let cancellation_key = (status == "cancelled")
            .then(|| format!("restore-cancel:{archive_instance}:{}", reminder.archive_id));
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            INSERT INTO reminders (
                id, user_id, delivery_transport, delivery_address, content,
                creation_idempotency_key, cancellation_idempotency_key, due_at_unix,
                status, created_at_unix, delivered_at_unix, failed_at_unix, cancelled_at_unix
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
                [
                    reminder_id.clone().into(),
                    user_id.into(),
                    reminder.delivery_transport.clone().into(),
                    address.clone().into(),
                    reminder.content.clone().into(),
                    format!("restore:{archive_instance}:{}", reminder.archive_id).into(),
                    cancellation_key.into(),
                    reminder.due_at_unix.into(),
                    status.into(),
                    reminder.created_at_unix.into(),
                    reminder.delivered_at_unix.into(),
                    reminder.failed_at_unix.into(),
                    reminder.cancelled_at_unix.into(),
                ],
            ))
            .await?;
        reminder_map.insert(reminder.archive_id.clone(), reminder_id);
    }
    Ok(reminder_map)
}

/// Reminders in the archive.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedReminder;
    const NAME: &'static str = "reminders";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedReminder>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        reminders: &[ArchivedReminder],
        _: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let mut seen = std::collections::HashSet::new();
        for record in reminders {
            record.validate()?;
            if !seen.insert(record.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate reminder"));
            }
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        reminders: &'a [ArchivedReminder],
        ids: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move {
            let map = restore(
                transaction,
                user_id,
                reminders,
                &ids.delivery_targets,
                &ids.archive_instance,
            )
            .await?;
            ids.record(Self::NAME, map);
            Ok(())
        })
    }
}
