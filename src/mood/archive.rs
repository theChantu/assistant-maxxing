//! The mood part of a user data archive: its records and how they are exported, validated, and
//! restored.

use std::fmt;

use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    entity::mood_entry as mood_entity,
    user_data::{MAX_RECORDS_PER_SECTION, UserDataError, ensure_bounded},
};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "mood_entries";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedMoodEntry>, UserDataError> {
    let entries = mood_entity::Entity::find()
        .filter(mood_entity::Column::UserId.eq(user_id))
        .order_by_asc(mood_entity::Column::LoggedAtUnix)
        .order_by_asc(mood_entity::Column::Id)
        .limit(u64::try_from(MAX_RECORDS_PER_SECTION + 1).unwrap_or(u64::MAX))
        .all(connection)
        .await?;
    ensure_bounded(&entries)?;
    Ok(entries.into_iter().map(ArchivedMoodEntry::from).collect())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedMoodEntry {
    pub(crate) archive_id: String,
    pub(crate) level: String,
    pub(crate) note: Option<String>,
    pub(crate) local_date: String,
    pub(crate) source: String,
    pub(crate) logged_at_unix: i64,
}

impl fmt::Debug for ArchivedMoodEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedMoodEntry")
            .field("archive_id", &self.archive_id)
            .field("level", &"[REDACTED]")
            .field("note", &"[REDACTED]")
            .finish()
    }
}

impl ArchivedMoodEntry {
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
        let note_valid = self
            .note
            .as_deref()
            .is_none_or(|note| super::validate_note(note).ok().as_deref() == Some(note));
        if Uuid::parse_str(&self.archive_id).is_err()
            || self.level.parse::<super::MoodLevel>().is_err()
            || !note_valid
            || chrono::NaiveDate::parse_from_str(&self.local_date, "%Y-%m-%d").is_err()
            || super::Source::try_from(self.source.as_str()).is_err()
            || self.logged_at_unix < 0
        {
            Err(UserDataError::InvalidArchive("mood entry"))
        } else {
            Ok(())
        }
    }
}

impl From<mood_entity::Model> for ArchivedMoodEntry {
    fn from(row: mood_entity::Model) -> Self {
        Self {
            archive_id: row.id,
            level: row.level,
            note: row.note,
            local_date: row.local_date,
            source: row.source,
            logged_at_unix: row.logged_at_unix,
        }
    }
}

pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    entries: &[ArchivedMoodEntry],
    archive_instance: &str,
) -> Result<(), UserDataError> {
    for entry in entries {
        mood_entity::Entity::insert(mood_entity::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(user_id),
            level: Set(entry.level.clone()),
            note: Set(entry.note.clone()),
            local_date: Set(entry.local_date.clone()),
            source: Set(entry.source.clone()),
            idempotency_key: Set(format!("restore:{archive_instance}:{}", entry.archive_id)),
            logged_at_unix: Set(entry.logged_at_unix),
        })
        .exec_without_returning(connection)
        .await?;
    }
    Ok(())
}

/// Mood entries in the archive.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedMoodEntry;
    const NAME: &'static str = "moods";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedMoodEntry>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        entries: &[ArchivedMoodEntry],
        _: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let mut seen = std::collections::HashSet::new();
        for record in entries {
            record.validate()?;
            if !seen.insert(record.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate mood entry"));
            }
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        entries: &'a [ArchivedMoodEntry],
        ids: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move { restore(transaction, user_id, entries, &ids.archive_instance).await })
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::SqlxSqliteConnector;

    use super::*;
    use crate::mood::{
        MoodLevel,
        store::tests::{log, now, test_store},
    };

    #[tokio::test]
    async fn mood_entries_round_trip_through_an_archive() {
        let (_directory, pool, store, owner, other) = test_store().await;
        log(&store, owner, MoodLevel::Low, now()).await;
        let db = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool);
        let exported = export(&db, owner.as_i64()).await.unwrap();
        assert_eq!(exported.len(), 1);
        exported[0].validate().unwrap();
        assert!(!format!("{:?}", exported[0]).contains("low"));

        restore(&db, other.as_i64(), &exported, "instance")
            .await
            .unwrap();
        let restored = store
            .since(other, now() - chrono::TimeDelta::days(1))
            .await
            .unwrap();
        assert_eq!(restored[0].level, MoodLevel::Low);
        assert_eq!(restored[0].note.as_deref(), Some("a note"));

        let broken = ArchivedMoodEntry {
            level: "meh".into(),
            ..exported[0].clone()
        };
        assert!(broken.validate().is_err());
    }
}
