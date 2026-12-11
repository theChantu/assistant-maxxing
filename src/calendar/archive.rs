//! The calendar part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::fmt;

use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::user_data::{UserDataError, ensure_bounded, limit_value, valid_text};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "calendar_sources";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedCalendarSource>, UserDataError> {
    let calendar_sources = CalendarSourceRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"SELECT source.id AS archive_id, source.revision, source.name,
            source.source_kind, source.locator, source.status, source.created_at_unix,
            source.updated_at_unix, source.refreshed_at_unix, source.removed_at_unix,
            sync.cadence AS sync_cadence
            FROM calendar_sources source
            LEFT JOIN calendar_sync_schedules sync ON sync.source_id = source.id
                AND sync.user_id = source.user_id
            WHERE source.user_id = ? ORDER BY source.created_at_unix, source.id LIMIT ?"#,
        [user_id.into(), limit_value()],
    ))
    .all(connection)
    .await?;
    ensure_bounded(&calendar_sources)?;
    Ok(calendar_sources
        .into_iter()
        .map(ArchivedCalendarSource::from)
        .collect())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedCalendarSource {
    pub(crate) archive_id: String,
    pub(crate) revision: u64,
    pub(crate) name: String,
    pub(crate) source_kind: String,
    pub(crate) locator: String,
    pub(crate) status: String,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) refreshed_at_unix: Option<i64>,
    pub(crate) removed_at_unix: Option<i64>,
    pub(crate) sync_cadence: Option<String>,
}

impl fmt::Debug for ArchivedCalendarSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedCalendarSource")
            .field("archive_id", &self.archive_id)
            .field("revision", &self.revision)
            .field("name", &"[REDACTED]")
            .field("source_kind", &self.source_kind)
            .field("locator", &"[REDACTED]")
            .field("status", &self.status)
            .field("sync_cadence", &self.sync_cadence)
            .finish()
    }
}

impl ArchivedCalendarSource {
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
        let state_matches = match self.status.as_str() {
            "active" => self.removed_at_unix.is_none(),
            "removed" => self
                .removed_at_unix
                .is_some_and(|value| value >= self.created_at_unix),
            _ => false,
        };
        let locator_valid = match self.source_kind.as_str() {
            "file" => {
                let path = std::path::Path::new(&self.locator);
                path.is_absolute()
                    && !self.locator.starts_with("\\\\")
                    && !self.locator.contains("://")
            }
            "https" => crate::web::validate_public_url(&self.locator)
                .is_ok_and(|url| url.scheme() == "https"),
            _ => false,
        };
        if Uuid::parse_str(&self.archive_id).is_err()
            || self.revision == 0
            || !valid_text(&self.name, 120)
            || self.locator.is_empty()
            || self.locator.len() > 2_048
            || !locator_valid
            || self
                .sync_cadence
                .as_deref()
                .is_some_and(|value| !matches!(value, "hourly" | "six_hourly" | "daily"))
            || !state_matches
            || self.updated_at_unix < self.created_at_unix
        {
            Err(UserDataError::InvalidArchive("calendar source"))
        } else {
            Ok(())
        }
    }
}

#[derive(FromQueryResult)]
struct CalendarSourceRow {
    archive_id: String,
    revision: i64,
    name: String,
    source_kind: String,
    locator: String,
    status: String,
    created_at_unix: i64,
    updated_at_unix: i64,
    refreshed_at_unix: Option<i64>,
    removed_at_unix: Option<i64>,
    sync_cadence: Option<String>,
}

impl From<CalendarSourceRow> for ArchivedCalendarSource {
    fn from(row: CalendarSourceRow) -> Self {
        Self {
            archive_id: row.archive_id,
            revision: u64::try_from(row.revision).unwrap_or_default(),
            name: row.name,
            source_kind: row.source_kind,
            locator: row.locator,
            status: row.status,
            created_at_unix: row.created_at_unix,
            updated_at_unix: row.updated_at_unix,
            refreshed_at_unix: row.refreshed_at_unix,
            removed_at_unix: row.removed_at_unix,
            sync_cadence: row.sync_cadence,
        }
    }
}

pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    sources: &[ArchivedCalendarSource],
) -> Result<(), UserDataError> {
    for source in sources {
        let source_id = Uuid::new_v4().to_string();
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO calendar_sources (id, user_id, revision, name, source_kind, locator, status, created_at_unix, updated_at_unix, refreshed_at_unix, removed_at_unix) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                [
                    source_id.clone().into(),
                    user_id.into(),
                    i64::try_from(source.revision)
                        .map_err(|_| UserDataError::InvalidArchive("calendar revision"))?
                        .into(),
                    source.name.clone().into(),
                    source.source_kind.clone().into(),
                    source.locator.clone().into(),
                    source.status.clone().into(),
                    source.created_at_unix.into(),
                    source.updated_at_unix.into(),
                    source.refreshed_at_unix.into(),
                    source.removed_at_unix.into(),
                ],
            ))
            .await?;
        if let Some(cadence) = source.sync_cadence.as_deref() {
            connection
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO calendar_sync_schedules (source_id, user_id, cadence, status, next_refresh_at_unix, attempt, occurrence_id, expected_revision, updated_at_unix) VALUES (?, ?, ?, 'scheduled', ?, 0, ?, ?, ?)",
                    [
                        source_id.into(),
                        user_id.into(),
                        cadence.into(),
                        source.updated_at_unix.into(),
                        Uuid::new_v4().to_string().into(),
                        i64::try_from(source.revision)
                            .map_err(|_| UserDataError::InvalidArchive("calendar revision"))?
                            .into(),
                        source.updated_at_unix.into(),
                    ],
                ))
                .await?;
        }
    }
    Ok(())
}

/// Calendar sources in the archive.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedCalendarSource;
    const NAME: &'static str = "calendar_sources";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedCalendarSource>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        sources: &[ArchivedCalendarSource],
        _: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let mut seen = std::collections::HashSet::new();
        for record in sources {
            record.validate()?;
            if !seen.insert(record.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate calendar source"));
            }
        }
        let active = sources
            .iter()
            .filter(|source| source.status == "active")
            .count();
        if active > crate::calendar::MAX_CALENDAR_SOURCES as usize {
            return Err(UserDataError::InvalidArchive("calendar source count"));
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        sources: &'a [ArchivedCalendarSource],
        _: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move { restore(transaction, user_id, sources).await })
    }
}
