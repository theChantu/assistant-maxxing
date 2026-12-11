//! The follow up part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::fmt;

use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    entity::follow_up as follow_up_entity,
    user_data::{MAX_RECORDS_PER_SECTION, UserDataError, ensure_bounded, valid_text},
};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "follow_ups";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedFollowUp>, UserDataError> {
    let follow_ups = follow_up_entity::Entity::find()
        .filter(follow_up_entity::Column::UserId.eq(user_id))
        .order_by_asc(follow_up_entity::Column::CreatedAtUnix)
        .order_by_asc(follow_up_entity::Column::Id)
        .limit(u64::try_from(MAX_RECORDS_PER_SECTION + 1).unwrap_or(u64::MAX))
        .all(connection)
        .await?;
    ensure_bounded(&follow_ups)?;
    Ok(follow_ups.into_iter().map(ArchivedFollowUp::from).collect())
}

/// Mirrors the `follow_ups_limit` trigger.
pub(crate) const MAX_SCHEDULED_FOLLOW_UPS: usize = 20;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedFollowUp {
    pub(crate) archive_id: String,
    pub(crate) topic: String,
    pub(crate) note: String,
    pub(crate) check_in_at_unix: i64,
    pub(crate) status: String,
    pub(crate) created_at_unix: i64,
    pub(crate) settled_at_unix: Option<i64>,
}

impl fmt::Debug for ArchivedFollowUp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedFollowUp")
            .field("archive_id", &self.archive_id)
            .field("topic", &"[REDACTED]")
            .field("note", &"[REDACTED]")
            .field("status", &self.status)
            .finish()
    }
}

impl ArchivedFollowUp {
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
        let settled_matches = match self.status.as_str() {
            "scheduled" => self.settled_at_unix.is_none(),
            "asked" | "cancelled" | "expired" => self
                .settled_at_unix
                .is_some_and(|at| at >= self.created_at_unix),
            _ => false,
        };
        if Uuid::parse_str(&self.archive_id).is_err()
            || !valid_text(&self.topic, crate::follow_up::MAX_TOPIC_BYTES)
            || self.topic.contains('\n')
            || !valid_text(&self.note, crate::follow_up::MAX_NOTE_BYTES)
            || self.check_in_at_unix <= self.created_at_unix
            || !settled_matches
        {
            Err(UserDataError::InvalidArchive("follow-up"))
        } else {
            Ok(())
        }
    }
}

impl From<follow_up_entity::Model> for ArchivedFollowUp {
    fn from(row: follow_up_entity::Model) -> Self {
        Self {
            archive_id: row.id,
            topic: row.topic,
            note: row.note,
            check_in_at_unix: row.check_in_at_unix,
            status: row.status,
            created_at_unix: row.created_at_unix,
            settled_at_unix: row.terminal_at_unix,
        }
    }
}

/// Restores follow-ups with their status. A scheduled follow-up whose time has passed is
/// expired by the next check-in sweep, as it would have been in the original account.
pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    follow_ups: &[ArchivedFollowUp],
    archive_instance: &str,
) -> Result<(), UserDataError> {
    for follow_up in follow_ups {
        follow_up_entity::Entity::insert(follow_up_entity::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(user_id),
            topic: Set(follow_up.topic.clone()),
            note: Set(follow_up.note.clone()),
            check_in_at_unix: Set(follow_up.check_in_at_unix),
            status: Set(follow_up.status.clone()),
            creation_idempotency_key: Set(format!(
                "restore:{archive_instance}:{}",
                follow_up.archive_id
            )),
            created_at_unix: Set(follow_up.created_at_unix),
            terminal_at_unix: Set(follow_up.settled_at_unix),
        })
        .exec_without_returning(connection)
        .await?;
    }
    Ok(())
}

/// Follow-ups in the archive.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedFollowUp;
    const NAME: &'static str = "follow_ups";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedFollowUp>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        follow_ups: &[ArchivedFollowUp],
        _: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let mut seen = std::collections::HashSet::new();
        for record in follow_ups {
            record.validate()?;
            if !seen.insert(record.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate follow-up"));
            }
        }
        if follow_ups
            .iter()
            .filter(|follow_up| follow_up.status == "scheduled")
            .count()
            > MAX_SCHEDULED_FOLLOW_UPS
        {
            return Err(UserDataError::InvalidArchive("scheduled follow-ups"));
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        follow_ups: &'a [ArchivedFollowUp],
        ids: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(
            async move { restore(transaction, user_id, follow_ups, &ids.archive_instance).await },
        )
    }
}
