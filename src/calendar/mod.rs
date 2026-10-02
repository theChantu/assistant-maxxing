use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    net::SocketAddr,
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

use chrono::{
    DateTime, Datelike, Days, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta,
    TimeZone, Utc, Weekday,
};
use chrono_tz::Tz;
use reqwest::{Client, StatusCode};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, SqliteTransactionMode,
    Statement, TransactionOptions, TransactionTrait,
};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::{identity::UserId, web::is_public_ip};

pub(crate) mod worker;

pub(crate) const MAX_CALENDAR_SOURCES: u64 = 10;
pub(crate) const MAX_CALENDAR_EVENTS: usize = 500;
pub(crate) const MAX_CALENDAR_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_AGENDA_DAYS: u32 = 31;
const SYNC_PAST_DAYS: i64 = 1;
const SYNC_FUTURE_DAYS: i64 = 90;
const MAX_NAME_BYTES: usize = 120;
const MAX_LOCATOR_BYTES: usize = 2_048;
const MAX_TITLE_BYTES: usize = 512;
const MAX_RECURRENCE_STEPS: usize = 20_000;
const HTTPS_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const MAX_SYNC_ATTEMPTS: u8 = 5;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct CalendarSourceId(Uuid);

impl CalendarSourceId {
    fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for CalendarSourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl fmt::Debug for CalendarSourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for CalendarSourceId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalendarSourceKind {
    File,
    Https,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalendarSyncCadence {
    Hourly,
    SixHourly,
    Daily,
}

impl CalendarSyncCadence {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Hourly => "hourly",
            Self::SixHourly => "six_hourly",
            Self::Daily => "daily",
        }
    }

    pub(crate) const fn seconds(self) -> i64 {
        match self {
            Self::Hourly => 60 * 60,
            Self::SixHourly => 6 * 60 * 60,
            Self::Daily => 24 * 60 * 60,
        }
    }
}

impl FromStr for CalendarSyncCadence {
    type Err = CalendarError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "hourly" => Ok(Self::Hourly),
            "6h" | "six_hourly" => Ok(Self::SixHourly),
            "daily" => Ok(Self::Daily),
            _ => Err(CalendarError::InvalidCadence),
        }
    }
}

impl TryFrom<&str> for CalendarSyncCadence {
    type Error = CalendarError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalendarSyncStatus {
    Off,
    Scheduled,
    Refreshing,
    RetryWait,
    Degraded,
    Stale,
}

impl CalendarSyncStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Scheduled => "scheduled",
            Self::Refreshing => "refreshing",
            Self::RetryWait => "retry_wait",
            Self::Degraded => "degraded",
            Self::Stale => "stale",
        }
    }

    const fn needs_attention(self) -> bool {
        matches!(self, Self::RetryWait | Self::Degraded | Self::Stale)
    }
}

impl CalendarSourceKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Https => "https",
        }
    }
}

impl TryFrom<&str> for CalendarSourceKind {
    type Error = CalendarError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "file" => Ok(Self::File),
            "https" => Ok(Self::Https),
            _ => Err(CalendarError::InvalidStoredValue),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CalendarSource {
    pub(crate) id: CalendarSourceId,
    pub(crate) user_id: UserId,
    pub(crate) revision: u64,
    pub(crate) name: String,
    pub(crate) kind: CalendarSourceKind,
    pub(crate) locator: String,
    pub(crate) refreshed_at: Option<DateTime<Utc>>,
    pub(crate) event_count: u64,
    pub(crate) sync_cadence: Option<CalendarSyncCadence>,
    pub(crate) sync_status: CalendarSyncStatus,
    pub(crate) next_refresh_at: Option<DateTime<Utc>>,
    pub(crate) sync_attempt: u8,
    pub(crate) last_sync_error: Option<String>,
}

impl fmt::Debug for CalendarSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CalendarSource")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("revision", &self.revision)
            .field("name", &"[REDACTED]")
            .field("kind", &self.kind)
            .field("locator", &"[REDACTED]")
            .field("refreshed_at", &self.refreshed_at)
            .field("event_count", &self.event_count)
            .field("sync_cadence", &self.sync_cadence)
            .field("sync_status", &self.sync_status)
            .field("next_refresh_at", &self.next_refresh_at)
            .field("sync_attempt", &self.sync_attempt)
            .field("last_sync_error", &self.last_sync_error)
            .finish()
    }
}

impl CalendarSource {
    pub(crate) fn effective_sync_status(&self, now: DateTime<Utc>) -> CalendarSyncStatus {
        if self.sync_status == CalendarSyncStatus::Scheduled
            && self
                .next_refresh_at
                .is_some_and(|due| due < now - TimeDelta::minutes(5))
        {
            CalendarSyncStatus::Stale
        } else {
            self.sync_status
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CalendarEvent {
    pub(crate) id: Uuid,
    pub(crate) source_id: CalendarSourceId,
    pub(crate) source_name: String,
    pub(crate) title: String,
    pub(crate) location: Option<String>,
    pub(crate) starts_at: DateTime<Utc>,
    pub(crate) ends_at: DateTime<Utc>,
    pub(crate) all_day: bool,
}

impl fmt::Debug for CalendarEvent {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CalendarEvent")
            .field("id", &self.id)
            .field("source_id", &self.source_id)
            .field("source_name", &"[REDACTED]")
            .field("title", &"[REDACTED]")
            .field("location", &self.location.as_ref().map(|_| "[REDACTED]"))
            .field("starts_at", &self.starts_at)
            .field("ends_at", &self.ends_at)
            .field("all_day", &self.all_day)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CalendarConflict {
    pub(crate) first_event_id: Uuid,
    pub(crate) second_event_id: Uuid,
    pub(crate) starts_at: DateTime<Utc>,
    pub(crate) ends_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FreeWindow {
    pub(crate) starts_at: DateTime<Utc>,
    pub(crate) ends_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CalendarAgenda {
    pub(crate) events: Vec<CalendarEvent>,
    pub(crate) conflicts: Vec<CalendarConflict>,
    pub(crate) free_windows: Vec<FreeWindow>,
    pub(crate) sync_attention: Vec<CalendarSyncAttention>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CalendarSyncAttention {
    pub(crate) source_id: CalendarSourceId,
    pub(crate) source_name: String,
    pub(crate) status: CalendarSyncStatus,
    pub(crate) attempt: u8,
    pub(crate) next_refresh_at: Option<DateTime<Utc>>,
    pub(crate) error_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CalendarSyncClaim {
    pub(crate) source_id: CalendarSourceId,
    pub(crate) user_id: UserId,
    pub(crate) timezone: Tz,
    pub(crate) expected_revision: u64,
    pub(crate) occurrence_id: Uuid,
    pub(crate) claim_token: String,
    pub(crate) attempt: u8,
}

#[derive(Clone)]
pub(crate) struct CalendarService {
    db: DatabaseConnection,
}

impl CalendarService {
    pub(crate) const fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    pub(crate) async fn add_source(
        &self,
        user_id: UserId,
        name: &str,
        locator: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CalendarSource, CalendarError> {
        let name = validate_name(name)?;
        let (kind, locator) = validate_locator(locator)?;
        validate_idempotency_key(idempotency_key)?;
        let source_id = CalendarSourceId::new();
        let payload_hash = hash_parts(&["add", &name, kind.as_str(), &locator]);
        let key_hash = hash_parts(&[idempotency_key]);
        let transaction = self.db.begin().await?;
        if let Some(receipt) = receipt(&transaction, user_id, &key_hash).await? {
            ensure_receipt(&receipt, "add", &payload_hash)?;
            let source = source_by_id(&transaction, user_id, &receipt.source_id).await?;
            transaction.commit().await?;
            return source.ok_or(CalendarError::NotFound);
        }
        let active = ScalarRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT COUNT(*) AS value FROM calendar_sources WHERE user_id = ? AND status = 'active'",
            [user_id.as_i64().into()],
        ))
        .one(&transaction)
        .await?
        .ok_or(CalendarError::InvalidStoredValue)?
        .value;
        if active >= i64::try_from(MAX_CALENDAR_SOURCES).expect("source limit fits i64") {
            return Err(CalendarError::SourceLimit);
        }
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO calendar_sources (id, user_id, revision, name, source_kind, locator, status, created_at_unix, updated_at_unix) VALUES (?, ?, 1, ?, ?, ?, 'active', ?, ?)",
                [
                    source_id.to_string().into(), user_id.as_i64().into(), name.into(),
                    kind.as_str().into(), locator.into(), now.timestamp().into(), now.timestamp().into(),
                ],
            ))
            .await
            .map_err(map_unique)?;
        insert_receipt(
            &transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "add",
            source_id,
            1,
            0,
            now,
        )
        .await?;
        let source = source_by_id(&transaction, user_id, &source_id.to_string())
            .await?
            .ok_or(CalendarError::InvalidStoredValue)?;
        transaction.commit().await?;
        Ok(source)
    }

    pub(crate) async fn list_sources(
        &self,
        user_id: UserId,
    ) -> Result<Vec<CalendarSource>, CalendarError> {
        let rows = SourceRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"SELECT s.id, s.user_id, s.revision, s.name, s.source_kind, s.locator,
                s.refreshed_at_unix, COUNT(e.id) AS event_count,
                sync.cadence AS sync_cadence, sync.status AS sync_status,
                sync.next_refresh_at_unix, COALESCE(sync.attempt, 0) AS sync_attempt,
                sync.last_error AS last_sync_error
                FROM calendar_sources s
                LEFT JOIN calendar_events e ON e.source_id = s.id AND e.user_id = s.user_id
                LEFT JOIN calendar_sync_schedules sync
                    ON sync.source_id = s.id AND sync.user_id = s.user_id
                WHERE s.user_id = ? AND s.status = 'active'
                GROUP BY s.id ORDER BY s.name, s.id"#,
            [user_id.as_i64().into()],
        ))
        .all(&self.db)
        .await?;
        rows.into_iter().map(source_from_row).collect()
    }

    pub(crate) async fn set_sync_cadence(
        &self,
        user_id: UserId,
        source_id: CalendarSourceId,
        expected_revision: u64,
        cadence: Option<CalendarSyncCadence>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CalendarSource, CalendarError> {
        validate_idempotency_key(idempotency_key)?;
        let cadence_value = cadence.map_or("off", CalendarSyncCadence::as_str);
        let payload_hash = hash_parts(&[
            "sync",
            &source_id.to_string(),
            &expected_revision.to_string(),
            cadence_value,
        ]);
        let key_hash = hash_parts(&[idempotency_key]);
        let transaction = self.db.begin().await?;
        if let Some(receipt) = receipt(&transaction, user_id, &key_hash).await? {
            ensure_receipt(&receipt, "sync", &payload_hash)?;
            let source = source_by_id(&transaction, user_id, &receipt.source_id).await?;
            transaction.commit().await?;
            return source.ok_or(CalendarError::NotFound);
        }
        let next_revision = expected_revision
            .checked_add(1)
            .ok_or(CalendarError::InvalidRevision)?;
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE calendar_sources SET revision = ?, updated_at_unix = ? WHERE id = ? AND user_id = ? AND status = 'active' AND revision = ?",
                [
                    revision_value(next_revision)?,
                    now.timestamp().into(),
                    source_id.to_string().into(),
                    user_id.as_i64().into(),
                    revision_value(expected_revision)?,
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            let actual = source_revision(&transaction, user_id, source_id).await?;
            return if actual == 0 {
                Err(CalendarError::NotFound)
            } else {
                Err(CalendarError::RevisionConflict {
                    expected: expected_revision,
                    actual,
                })
            };
        }
        if let Some(cadence) = cadence {
            transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    r#"INSERT INTO calendar_sync_schedules (
                        source_id, user_id, cadence, status, next_refresh_at_unix, attempt,
                        occurrence_id, expected_revision, claim_token, claimed_at_unix,
                        last_error, updated_at_unix
                    ) VALUES (?, ?, ?, 'scheduled', ?, 0, ?, ?, NULL, NULL, NULL, ?)
                    ON CONFLICT(source_id) DO UPDATE SET
                        cadence = excluded.cadence,
                        status = 'scheduled',
                        next_refresh_at_unix = excluded.next_refresh_at_unix,
                        attempt = 0,
                        occurrence_id = excluded.occurrence_id,
                        expected_revision = excluded.expected_revision,
                        claim_token = NULL,
                        claimed_at_unix = NULL,
                        last_error = NULL,
                        updated_at_unix = excluded.updated_at_unix"#,
                    [
                        source_id.to_string().into(),
                        user_id.as_i64().into(),
                        cadence.as_str().into(),
                        now.timestamp().into(),
                        Uuid::new_v4().to_string().into(),
                        revision_value(next_revision)?,
                        now.timestamp().into(),
                    ],
                ))
                .await?;
        } else {
            transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "DELETE FROM calendar_sync_schedules WHERE source_id = ? AND user_id = ?",
                    [source_id.to_string().into(), user_id.as_i64().into()],
                ))
                .await?;
        }
        insert_receipt(
            &transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "sync",
            source_id,
            next_revision,
            0,
            now,
        )
        .await?;
        let source = source_by_id(&transaction, user_id, &source_id.to_string())
            .await?
            .ok_or(CalendarError::InvalidStoredValue)?;
        transaction.commit().await?;
        Ok(source)
    }

    pub(crate) async fn claim_due_sync(
        &self,
        now: DateTime<Utc>,
        stale_before: DateTime<Utc>,
    ) -> Result<Option<CalendarSyncClaim>, CalendarError> {
        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"UPDATE calendar_sync_schedules SET
                    status = CASE WHEN attempt >= 5 THEN 'degraded' ELSE 'retry_wait' END,
                    next_refresh_at_unix = CASE WHEN attempt >= 5 THEN NULL ELSE ? END,
                    claim_token = NULL, claimed_at_unix = NULL,
                    last_error = 'interrupted', updated_at_unix = ?
                    WHERE status = 'claimed' AND claimed_at_unix <= ?"#,
                [
                    now.timestamp().into(),
                    now.timestamp().into(),
                    stale_before.timestamp().into(),
                ],
            ))
            .await?;
        let Some(row) = SyncClaimRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"SELECT sync.source_id, sync.user_id, settings.timezone,
                sync.expected_revision, sync.occurrence_id, sync.attempt
                FROM calendar_sync_schedules sync
                JOIN calendar_sources source ON source.id = sync.source_id
                    AND source.user_id = sync.user_id AND source.status = 'active'
                JOIN users ON users.id = sync.user_id AND users.status = 'active'
                JOIN user_settings settings ON settings.user_id = sync.user_id
                WHERE sync.status IN ('scheduled', 'retry_wait')
                    AND sync.next_refresh_at_unix <= ?
                ORDER BY sync.next_refresh_at_unix, sync.updated_at_unix, sync.source_id
                LIMIT 1"#,
            [now.timestamp().into()],
        ))
        .one(&transaction)
        .await?
        else {
            transaction.commit().await?;
            return Ok(None);
        };
        let claim_token = Uuid::new_v4().to_string();
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"UPDATE calendar_sync_schedules SET status = 'claimed', attempt = attempt + 1,
                    claim_token = ?, claimed_at_unix = ?, updated_at_unix = ?
                    WHERE source_id = ? AND user_id = ?
                        AND status IN ('scheduled', 'retry_wait')
                        AND next_refresh_at_unix <= ?"#,
                [
                    claim_token.clone().into(),
                    now.timestamp().into(),
                    now.timestamp().into(),
                    row.source_id.clone().into(),
                    row.user_id.into(),
                    now.timestamp().into(),
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            transaction.commit().await?;
            return Ok(None);
        }
        transaction.commit().await?;
        Ok(Some(CalendarSyncClaim {
            source_id: row
                .source_id
                .parse()
                .map_err(|_| CalendarError::InvalidStoredValue)?,
            user_id: UserId::from_i64(row.user_id),
            timezone: row
                .timezone
                .parse()
                .map_err(|_| CalendarError::InvalidStoredValue)?,
            expected_revision: u64::try_from(row.expected_revision)
                .map_err(|_| CalendarError::InvalidStoredValue)?,
            occurrence_id: row
                .occurrence_id
                .parse()
                .map_err(|_| CalendarError::InvalidStoredValue)?,
            claim_token,
            attempt: u8::try_from(row.attempt + 1)
                .map_err(|_| CalendarError::InvalidStoredValue)?,
        }))
    }

    pub(crate) async fn complete_sync_claim(
        &self,
        claim: &CalendarSyncClaim,
        resulting_revision: u64,
        now: DateTime<Utc>,
    ) -> Result<(), CalendarError> {
        let row = SyncCadenceRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT cadence FROM calendar_sync_schedules WHERE source_id = ? AND user_id = ? AND status = 'claimed' AND claim_token = ?",
            [
                claim.source_id.to_string().into(),
                claim.user_id.as_i64().into(),
                claim.claim_token.clone().into(),
            ],
        ))
        .one(&self.db)
        .await?
        .ok_or(CalendarError::StaleClaim)?;
        let cadence = CalendarSyncCadence::try_from(row.cadence.as_str())?;
        let next = now + TimeDelta::seconds(cadence.seconds());
        let result = self
            .db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"UPDATE calendar_sync_schedules SET status = 'scheduled',
                    next_refresh_at_unix = ?, attempt = 0, occurrence_id = ?,
                    expected_revision = ?, claim_token = NULL, claimed_at_unix = NULL,
                    last_error = NULL, updated_at_unix = ?
                    WHERE source_id = ? AND user_id = ? AND status = 'claimed' AND claim_token = ?"#,
                [
                    next.timestamp().into(),
                    Uuid::new_v4().to_string().into(),
                    revision_value(resulting_revision)?,
                    now.timestamp().into(),
                    claim.source_id.to_string().into(),
                    claim.user_id.as_i64().into(),
                    claim.claim_token.clone().into(),
                ],
            ))
            .await?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(CalendarError::StaleClaim)
        }
    }

    pub(crate) async fn fail_sync_claim(
        &self,
        claim: &CalendarSyncClaim,
        error_code: &str,
        retry_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<(), CalendarError> {
        let (status, next) = retry_at.map_or(("degraded", None), |value| {
            ("retry_wait", Some(value.timestamp()))
        });
        let result = self
            .db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"UPDATE calendar_sync_schedules SET status = ?, next_refresh_at_unix = ?,
                    claim_token = NULL, claimed_at_unix = NULL, last_error = ?, updated_at_unix = ?
                    WHERE source_id = ? AND user_id = ? AND status = 'claimed' AND claim_token = ?"#,
                [
                    status.into(),
                    next.into(),
                    error_code.into(),
                    now.timestamp().into(),
                    claim.source_id.to_string().into(),
                    claim.user_id.as_i64().into(),
                    claim.claim_token.clone().into(),
                ],
            ))
            .await?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(CalendarError::StaleClaim)
        }
    }

    pub(crate) async fn supersede_sync_claim(
        &self,
        claim: &CalendarSyncClaim,
        now: DateTime<Utc>,
    ) -> Result<(), CalendarError> {
        let actual = source_revision(&self.db, claim.user_id, claim.source_id).await?;
        if actual == 0 {
            return Err(CalendarError::StaleClaim);
        }
        let result = self
            .db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"UPDATE calendar_sync_schedules SET status = 'scheduled',
                    next_refresh_at_unix = ?, attempt = 0, occurrence_id = ?,
                    expected_revision = ?, claim_token = NULL, claimed_at_unix = NULL,
                    last_error = NULL, updated_at_unix = ?
                    WHERE source_id = ? AND user_id = ? AND status = 'claimed' AND claim_token = ?"#,
                [
                    now.timestamp().into(),
                    Uuid::new_v4().to_string().into(),
                    revision_value(actual)?,
                    now.timestamp().into(),
                    claim.source_id.to_string().into(),
                    claim.user_id.as_i64().into(),
                    claim.claim_token.clone().into(),
                ],
            ))
            .await?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(CalendarError::StaleClaim)
        }
    }

    pub(crate) async fn refresh(
        &self,
        user_id: UserId,
        source_id: CalendarSourceId,
        expected_revision: u64,
        timezone: Tz,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CalendarSource, CalendarError> {
        validate_idempotency_key(idempotency_key)?;
        let payload_hash = hash_parts(&[
            "refresh",
            &source_id.to_string(),
            &expected_revision.to_string(),
        ]);
        let key_hash = hash_parts(&[idempotency_key]);
        if let Some(receipt) = receipt(&self.db, user_id, &key_hash).await? {
            ensure_receipt(&receipt, "refresh", &payload_hash)?;
            return source_by_id(&self.db, user_id, &receipt.source_id)
                .await?
                .ok_or(CalendarError::NotFound);
        }
        let source = source_by_id(&self.db, user_id, &source_id.to_string())
            .await?
            .ok_or(CalendarError::NotFound)?;
        if source.revision != expected_revision {
            return Err(CalendarError::RevisionConflict {
                expected: expected_revision,
                actual: source.revision,
            });
        }
        let bytes = read_source(&source).await?;
        let events = parse_ics(&bytes, source.id, timezone, now)?;
        let next_revision = expected_revision
            .checked_add(1)
            .ok_or(CalendarError::InvalidRevision)?;
        let transaction = self.db.begin().await?;
        if let Some(receipt) = receipt(&transaction, user_id, &key_hash).await? {
            ensure_receipt(&receipt, "refresh", &payload_hash)?;
            let source = source_by_id(&transaction, user_id, &receipt.source_id).await?;
            transaction.commit().await?;
            return source.ok_or(CalendarError::NotFound);
        }
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE calendar_sources SET revision = ?, updated_at_unix = ?, refreshed_at_unix = ? WHERE id = ? AND user_id = ? AND status = 'active' AND revision = ?",
                [
                    revision_value(next_revision)?, now.timestamp().into(), now.timestamp().into(),
                    source_id.to_string().into(), user_id.as_i64().into(), revision_value(expected_revision)?,
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            return Err(CalendarError::RevisionConflict {
                expected: expected_revision,
                actual: source_revision(&transaction, user_id, source_id).await?,
            });
        }
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "DELETE FROM calendar_events WHERE source_id = ? AND user_id = ?",
                [source_id.to_string().into(), user_id.as_i64().into()],
            ))
            .await?;
        for event in &events {
            transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO calendar_events (id, source_id, user_id, event_key, title, location, starts_at_unix, ends_at_unix, all_day) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    [
                        event.id.to_string().into(), source_id.to_string().into(), user_id.as_i64().into(),
                        event.event_key.clone().into(), event.title.clone().into(), event.location.clone().into(),
                        event.starts_at.timestamp().into(), event.ends_at.timestamp().into(),
                        i64::from(event.all_day).into(),
                    ],
                ))
                .await?;
        }
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"UPDATE calendar_sync_schedules SET
                    status = 'scheduled',
                    next_refresh_at_unix = ? + CASE cadence
                        WHEN 'hourly' THEN 3600
                        WHEN 'six_hourly' THEN 21600
                        ELSE 86400 END,
                    attempt = 0, occurrence_id = ?, expected_revision = ?,
                    claim_token = NULL, claimed_at_unix = NULL, last_error = NULL,
                    updated_at_unix = ?
                    WHERE source_id = ? AND user_id = ? AND status != 'claimed'"#,
                [
                    now.timestamp().into(),
                    Uuid::new_v4().to_string().into(),
                    revision_value(next_revision)?,
                    now.timestamp().into(),
                    source_id.to_string().into(),
                    user_id.as_i64().into(),
                ],
            ))
            .await?;
        insert_receipt(
            &transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "refresh",
            source_id,
            next_revision,
            events.len(),
            now,
        )
        .await?;
        let result = source_by_id(&transaction, user_id, &source_id.to_string())
            .await?
            .ok_or(CalendarError::InvalidStoredValue)?;
        transaction.commit().await?;
        Ok(result)
    }

    pub(crate) async fn remove_source(
        &self,
        user_id: UserId,
        source_id: CalendarSourceId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CalendarSource, CalendarError> {
        validate_idempotency_key(idempotency_key)?;
        let payload_hash = hash_parts(&[
            "remove",
            &source_id.to_string(),
            &expected_revision.to_string(),
        ]);
        let key_hash = hash_parts(&[idempotency_key]);
        let transaction = self.db.begin().await?;
        if let Some(receipt) = receipt(&transaction, user_id, &key_hash).await? {
            ensure_receipt(&receipt, "remove", &payload_hash)?;
            let source = source_by_id(&transaction, user_id, &receipt.source_id).await?;
            transaction.commit().await?;
            return source.ok_or(CalendarError::NotFound);
        }
        let next_revision = expected_revision
            .checked_add(1)
            .ok_or(CalendarError::InvalidRevision)?;
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE calendar_sources SET revision = ?, status = 'removed', updated_at_unix = ?, removed_at_unix = ? WHERE id = ? AND user_id = ? AND status = 'active' AND revision = ?",
                [
                    revision_value(next_revision)?, now.timestamp().into(), now.timestamp().into(),
                    source_id.to_string().into(), user_id.as_i64().into(), revision_value(expected_revision)?,
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            let actual = source_revision(&transaction, user_id, source_id).await?;
            return if actual == 0 {
                Err(CalendarError::NotFound)
            } else {
                Err(CalendarError::RevisionConflict {
                    expected: expected_revision,
                    actual,
                })
            };
        }
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "DELETE FROM calendar_events WHERE source_id = ? AND user_id = ?",
                [source_id.to_string().into(), user_id.as_i64().into()],
            ))
            .await?;
        insert_receipt(
            &transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "remove",
            source_id,
            next_revision,
            0,
            now,
        )
        .await?;
        let source = source_by_id(&transaction, user_id, &source_id.to_string())
            .await?
            .ok_or(CalendarError::InvalidStoredValue)?;
        transaction.commit().await?;
        Ok(source)
    }

    pub(crate) async fn agenda(
        &self,
        user_id: UserId,
        timezone: Tz,
        now: DateTime<Utc>,
        days: u32,
    ) -> Result<CalendarAgenda, CalendarError> {
        if !(1..=MAX_AGENDA_DAYS).contains(&days) {
            return Err(CalendarError::InvalidDays);
        }
        let local_start = now.with_timezone(&timezone).date_naive();
        let start = local_midnight(local_start, timezone)?;
        let end_date = local_start
            .checked_add_days(Days::new(u64::from(days)))
            .ok_or(CalendarError::InvalidDateTime)?;
        let end = local_midnight(end_date, timezone)?;
        let rows = EventRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"SELECT e.id, e.source_id, s.name AS source_name, e.title, e.location,
                e.starts_at_unix, e.ends_at_unix, e.all_day
                FROM calendar_events e
                JOIN calendar_sources s ON s.id = e.source_id AND s.user_id = e.user_id
                WHERE e.user_id = ? AND s.status = 'active'
                    AND e.ends_at_unix > ? AND e.starts_at_unix < ?
                ORDER BY e.starts_at_unix, e.ends_at_unix, e.id LIMIT 501"#,
            [
                user_id.as_i64().into(),
                start.timestamp().into(),
                end.timestamp().into(),
            ],
        ))
        .all(&self.db)
        .await?;
        if rows.len() > MAX_CALENDAR_EVENTS {
            return Err(CalendarError::EventLimit);
        }
        let events = rows
            .into_iter()
            .map(event_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        let conflicts = find_conflicts(&events);
        let free_windows = find_free_windows(&events, timezone, local_start, days, now)?;
        let sync_attention = self
            .list_sources(user_id)
            .await?
            .into_iter()
            .filter(|source| source.effective_sync_status(now).needs_attention())
            .map(|source| {
                let status = source.effective_sync_status(now);
                CalendarSyncAttention {
                    source_id: source.id,
                    source_name: source.name,
                    status,
                    attempt: source.sync_attempt,
                    next_refresh_at: source.next_refresh_at,
                    error_code: source.last_sync_error,
                }
            })
            .collect();
        Ok(CalendarAgenda {
            events,
            conflicts,
            free_windows,
            sync_attention,
        })
    }
}

#[derive(Debug, Error)]
pub(crate) enum CalendarError {
    #[error("calendar database operation failed")]
    Database(#[from] sea_orm::DbErr),
    #[error("calendar source was not found")]
    NotFound,
    #[error("calendar source already exists")]
    AlreadyExists,
    #[error("calendar source limit reached")]
    SourceLimit,
    #[error("calendar event limit reached")]
    EventLimit,
    #[error("calendar feed is too large")]
    FeedTooLarge,
    #[error("calendar source name is invalid")]
    InvalidName,
    #[error("calendar source location is invalid")]
    InvalidLocator,
    #[error("calendar feed is invalid or unsupported")]
    InvalidFeed,
    #[error("calendar recurrence is unsupported")]
    UnsupportedRecurrence,
    #[error("calendar date or time is invalid")]
    InvalidDateTime,
    #[error("calendar agenda range is invalid")]
    InvalidDays,
    #[error("calendar refresh cadence is invalid")]
    InvalidCadence,
    #[error("calendar revision is invalid")]
    InvalidRevision,
    #[error("calendar source revision conflict (expected {expected}, actual {actual})")]
    RevisionConflict { expected: u64, actual: u64 },
    #[error("calendar idempotency key is invalid")]
    InvalidIdempotencyKey,
    #[error("calendar idempotency key was reused for another mutation")]
    IdempotencyConflict,
    #[error("calendar source could not be read")]
    SourceUnavailable,
    #[error("calendar stored value is invalid")]
    InvalidStoredValue,
    #[error("calendar refresh claim is stale")]
    StaleClaim,
}

#[derive(FromQueryResult)]
struct SourceRow {
    id: String,
    user_id: i64,
    revision: i64,
    name: String,
    source_kind: String,
    locator: String,
    refreshed_at_unix: Option<i64>,
    event_count: i64,
    sync_cadence: Option<String>,
    sync_status: Option<String>,
    next_refresh_at_unix: Option<i64>,
    sync_attempt: i64,
    last_sync_error: Option<String>,
}

#[derive(FromQueryResult)]
struct EventRow {
    id: String,
    source_id: String,
    source_name: String,
    title: String,
    location: Option<String>,
    starts_at_unix: i64,
    ends_at_unix: i64,
    all_day: i64,
}

#[derive(FromQueryResult)]
struct ReceiptRow {
    payload_hash: String,
    action: String,
    source_id: String,
}

#[derive(FromQueryResult)]
struct ScalarRow {
    value: i64,
}

#[derive(FromQueryResult)]
struct SyncClaimRow {
    source_id: String,
    user_id: i64,
    timezone: String,
    expected_revision: i64,
    occurrence_id: String,
    attempt: i64,
}

#[derive(FromQueryResult)]
struct SyncCadenceRow {
    cadence: String,
}

#[derive(Clone)]
struct ParsedEvent {
    id: Uuid,
    event_key: String,
    title: String,
    location: Option<String>,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    all_day: bool,
}

#[derive(Default)]
struct RawEvent {
    properties: HashMap<String, Vec<Property>>,
}

#[derive(Clone)]
struct Property {
    parameters: HashMap<String, String>,
    value: String,
}

#[derive(Clone, Copy)]
struct ParsedDateTime {
    value: DateTime<Utc>,
    all_day: bool,
    timezone: Tz,
}

#[derive(Default)]
struct Recurrence {
    frequency: Option<Frequency>,
    interval: u32,
    count: Option<u32>,
    until: Option<DateTime<Utc>>,
    weekdays: Vec<Weekday>,
}

#[derive(Clone, Copy)]
enum Frequency {
    Daily,
    Weekly,
}

fn validate_name(value: &str) -> Result<String, CalendarError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_NAME_BYTES || value.chars().any(char::is_control) {
        return Err(CalendarError::InvalidName);
    }
    Ok(value.to_owned())
}

fn validate_locator(value: &str) -> Result<(CalendarSourceKind, String), CalendarError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_LOCATOR_BYTES || value.chars().any(char::is_control) {
        return Err(CalendarError::InvalidLocator);
    }
    if value.starts_with("https://") {
        let url =
            crate::web::validate_public_url(value).map_err(|_| CalendarError::InvalidLocator)?;
        if url.scheme() != "https" {
            return Err(CalendarError::InvalidLocator);
        }
        Ok((CalendarSourceKind::Https, url.to_string()))
    } else if value.contains("://") {
        Err(CalendarError::InvalidLocator)
    } else {
        let path = Path::new(value);
        if !path.is_absolute() || value.starts_with("\\\\") {
            return Err(CalendarError::InvalidLocator);
        }
        Ok((
            CalendarSourceKind::File,
            path.as_os_str().to_string_lossy().into_owned(),
        ))
    }
}

fn validate_idempotency_key(value: &str) -> Result<(), CalendarError> {
    if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        Err(CalendarError::InvalidIdempotencyKey)
    } else {
        Ok(())
    }
}

async fn read_source(source: &CalendarSource) -> Result<Vec<u8>, CalendarError> {
    match source.kind {
        CalendarSourceKind::File => read_file(PathBuf::from(&source.locator)).await,
        CalendarSourceKind::Https => read_https(&source.locator).await,
    }
}

async fn read_file(path: PathBuf) -> Result<Vec<u8>, CalendarError> {
    tokio::task::spawn_blocking(move || {
        let metadata = std::fs::metadata(&path).map_err(|_| CalendarError::SourceUnavailable)?;
        if !metadata.is_file() || metadata.len() > MAX_CALENDAR_BYTES as u64 {
            return Err(if metadata.len() > MAX_CALENDAR_BYTES as u64 {
                CalendarError::FeedTooLarge
            } else {
                CalendarError::SourceUnavailable
            });
        }
        let bytes = std::fs::read(path).map_err(|_| CalendarError::SourceUnavailable)?;
        if bytes.len() > MAX_CALENDAR_BYTES {
            Err(CalendarError::FeedTooLarge)
        } else {
            Ok(bytes)
        }
    })
    .await
    .map_err(|_| CalendarError::SourceUnavailable)?
}

async fn read_https(value: &str) -> Result<Vec<u8>, CalendarError> {
    let url = crate::web::validate_public_url(value).map_err(|_| CalendarError::InvalidLocator)?;
    if url.scheme() != "https" {
        return Err(CalendarError::InvalidLocator);
    }
    let host = url.host_str().ok_or(CalendarError::InvalidLocator)?;
    let port = url
        .port_or_known_default()
        .ok_or(CalendarError::InvalidLocator)?;
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| CalendarError::SourceUnavailable)?
        .collect::<Vec<SocketAddr>>();
    if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
        return Err(CalendarError::InvalidLocator);
    }
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|_| CalendarError::SourceUnavailable)?;
    let mut response = client
        .get(url)
        .timeout(HTTPS_TIMEOUT)
        .send()
        .await
        .map_err(|_| CalendarError::SourceUnavailable)?;
    if response.status() != StatusCode::OK {
        return Err(CalendarError::SourceUnavailable);
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_CALENDAR_BYTES as u64)
    {
        return Err(CalendarError::FeedTooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| CalendarError::SourceUnavailable)?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_CALENDAR_BYTES {
            return Err(CalendarError::FeedTooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn parse_ics(
    bytes: &[u8],
    source_id: CalendarSourceId,
    default_timezone: Tz,
    now: DateTime<Utc>,
) -> Result<Vec<ParsedEvent>, CalendarError> {
    let text = std::str::from_utf8(bytes).map_err(|_| CalendarError::InvalidFeed)?;
    if !text.contains("BEGIN:VCALENDAR") || !text.contains("END:VCALENDAR") {
        return Err(CalendarError::InvalidFeed);
    }
    let lines = unfold_lines(text)?;
    let mut raw_events = Vec::new();
    let mut current = None;
    for line in lines {
        match line.as_str() {
            "BEGIN:VEVENT" => {
                if current.is_some() {
                    return Err(CalendarError::InvalidFeed);
                }
                current = Some(RawEvent::default());
            }
            "END:VEVENT" => {
                let event = current.take().ok_or(CalendarError::InvalidFeed)?;
                raw_events.push(event);
            }
            _ => {
                if let Some(event) = current.as_mut() {
                    let (name, property) = parse_property(&line)?;
                    event.properties.entry(name).or_default().push(property);
                }
            }
        }
    }
    if current.is_some() {
        return Err(CalendarError::InvalidFeed);
    }
    let horizon_start = now - TimeDelta::days(SYNC_PAST_DAYS);
    let horizon_end = now + TimeDelta::days(SYNC_FUTURE_DAYS);
    let mut output = BTreeMap::new();
    for raw in raw_events {
        expand_event(
            raw,
            source_id,
            default_timezone,
            horizon_start,
            horizon_end,
            &mut output,
        )?;
        if output.len() > MAX_CALENDAR_EVENTS {
            return Err(CalendarError::EventLimit);
        }
    }
    Ok(output.into_values().collect())
}

fn unfold_lines(text: &str) -> Result<Vec<String>, CalendarError> {
    let mut output: Vec<String> = Vec::new();
    for raw in text.replace("\r\n", "\n").split('\n') {
        if raw.len() > 16 * 1024 {
            return Err(CalendarError::InvalidFeed);
        }
        if raw.starts_with([' ', '\t']) {
            let previous = output.last_mut().ok_or(CalendarError::InvalidFeed)?;
            previous.push_str(&raw[1..]);
        } else if !raw.is_empty() {
            output.push(raw.trim_end_matches('\r').to_owned());
        }
    }
    Ok(output)
}

fn parse_property(line: &str) -> Result<(String, Property), CalendarError> {
    let (left, value) = line.split_once(':').ok_or(CalendarError::InvalidFeed)?;
    let mut fields = left.split(';');
    let name = fields
        .next()
        .ok_or(CalendarError::InvalidFeed)?
        .to_ascii_uppercase();
    let mut parameters = HashMap::new();
    for field in fields {
        let (key, value) = field.split_once('=').ok_or(CalendarError::InvalidFeed)?;
        parameters.insert(key.to_ascii_uppercase(), value.trim_matches('"').to_owned());
    }
    Ok((
        name,
        Property {
            parameters,
            value: value.to_owned(),
        },
    ))
}

fn expand_event(
    raw: RawEvent,
    source_id: CalendarSourceId,
    default_timezone: Tz,
    horizon_start: DateTime<Utc>,
    horizon_end: DateTime<Utc>,
    output: &mut BTreeMap<String, ParsedEvent>,
) -> Result<(), CalendarError> {
    if first_value(&raw, "STATUS").is_some_and(|value| value.eq_ignore_ascii_case("CANCELLED")) {
        return Ok(());
    }
    let uid = first_value(&raw, "UID").ok_or(CalendarError::InvalidFeed)?;
    if uid.is_empty() || uid.len() > 256 {
        return Err(CalendarError::InvalidFeed);
    }
    let title = decode_text(first_value(&raw, "SUMMARY").unwrap_or("(untitled)"));
    if title.is_empty() || title.len() > MAX_TITLE_BYTES {
        return Err(CalendarError::InvalidFeed);
    }
    let location = first_value(&raw, "LOCATION")
        .map(decode_text)
        .filter(|value| !value.is_empty());
    if location.as_ref().is_some_and(|value| value.len() > 512) {
        return Err(CalendarError::InvalidFeed);
    }
    let start_property = first_property(&raw, "DTSTART").ok_or(CalendarError::InvalidFeed)?;
    let start = parse_datetime(start_property, default_timezone)?;
    let end = if let Some(property) = first_property(&raw, "DTEND") {
        parse_datetime(property, default_timezone)?.value
    } else if let Some(duration) = first_value(&raw, "DURATION") {
        start.value + parse_duration(duration)?
    } else if start.all_day {
        local_midnight(
            start
                .value
                .with_timezone(&start.timezone)
                .date_naive()
                .checked_add_days(Days::new(1))
                .ok_or(CalendarError::InvalidDateTime)?,
            start.timezone,
        )?
    } else {
        start.value + TimeDelta::hours(1)
    };
    if end <= start.value {
        return Err(CalendarError::InvalidFeed);
    }
    let duration = end - start.value;
    let all_day_days = if start.all_day {
        let days = (end.with_timezone(&start.timezone).date_naive()
            - start.value.with_timezone(&start.timezone).date_naive())
        .num_days();
        if days <= 0 {
            return Err(CalendarError::InvalidFeed);
        }
        Some(days)
    } else {
        None
    };
    let excluded = raw
        .properties
        .get("EXDATE")
        .into_iter()
        .flatten()
        .flat_map(|property| {
            property
                .value
                .split(',')
                .map(move |value| (property, value))
        })
        .map(|(property, value)| {
            let mut property = property.clone();
            property.value = value.to_owned();
            parse_datetime(&property, default_timezone).map(|value| value.value.timestamp())
        })
        .collect::<Result<HashSet<_>, _>>()?;
    let recurrence = match first_value(&raw, "RRULE")
        .map(|value| parse_recurrence(value, default_timezone))
        .transpose()
    {
        Err(CalendarError::UnsupportedRecurrence) => return Ok(()),
        result => result?,
    };
    let mut occurrences = if let Some(recurrence) = recurrence {
        recurrence_occurrences(start.value, start.timezone, &recurrence, horizon_end)?
    } else {
        vec![start.value]
    };
    occurrences.retain(|occurrence| !excluded.contains(&occurrence.timestamp()));
    for occurrence in occurrences {
        let occurrence_end = if let Some(days) = all_day_days {
            local_midnight(
                occurrence
                    .with_timezone(&start.timezone)
                    .date_naive()
                    .checked_add_days(Days::new(
                        u64::try_from(days).map_err(|_| CalendarError::InvalidDateTime)?,
                    ))
                    .ok_or(CalendarError::InvalidDateTime)?,
                start.timezone,
            )?
        } else {
            occurrence + duration
        };
        if occurrence_end <= horizon_start || occurrence >= horizon_end {
            continue;
        }
        let event_key = format!("{}:{}", hash_short(uid.as_bytes()), occurrence.timestamp());
        output.insert(
            event_key.clone(),
            ParsedEvent {
                id: deterministic_event_id(source_id, &event_key),
                event_key,
                title: title.clone(),
                location: location.clone(),
                starts_at: occurrence,
                ends_at: occurrence_end,
                all_day: start.all_day,
            },
        );
    }
    Ok(())
}

fn parse_datetime(
    property: &Property,
    default_timezone: Tz,
) -> Result<ParsedDateTime, CalendarError> {
    let is_date = property
        .parameters
        .get("VALUE")
        .is_some_and(|value| value == "DATE")
        || (property.value.len() == 8 && !property.value.contains('T'));
    if is_date {
        let date = NaiveDate::parse_from_str(&property.value, "%Y%m%d")
            .map_err(|_| CalendarError::InvalidDateTime)?;
        let timezone = property_timezone(property, default_timezone)?;
        return Ok(ParsedDateTime {
            value: local_midnight(date, timezone)?,
            all_day: true,
            timezone,
        });
    }
    if let Some(value) = property.value.strip_suffix('Z') {
        let naive = parse_naive_datetime(value)?;
        return Ok(ParsedDateTime {
            value: Utc.from_utc_datetime(&naive),
            all_day: false,
            timezone: chrono_tz::UTC,
        });
    }
    let naive = parse_naive_datetime(&property.value)?;
    let timezone = property_timezone(property, default_timezone)?;
    Ok(ParsedDateTime {
        value: resolve_local(timezone, naive)?,
        all_day: false,
        timezone,
    })
}

fn property_timezone(property: &Property, default: Tz) -> Result<Tz, CalendarError> {
    property
        .parameters
        .get("TZID")
        .map_or(Ok(default), |value| {
            value
                .trim_start_matches('/')
                .parse::<Tz>()
                .map_err(|_| CalendarError::InvalidDateTime)
        })
}

fn parse_naive_datetime(value: &str) -> Result<NaiveDateTime, CalendarError> {
    for format in ["%Y%m%dT%H%M%S", "%Y%m%dT%H%M"] {
        if let Ok(value) = NaiveDateTime::parse_from_str(value, format) {
            return Ok(value);
        }
    }
    Err(CalendarError::InvalidDateTime)
}

fn parse_duration(value: &str) -> Result<TimeDelta, CalendarError> {
    let value = value.strip_prefix('P').ok_or(CalendarError::InvalidFeed)?;
    let (date, time) = value.split_once('T').unwrap_or((value, ""));
    let days = number_before(date, 'D').unwrap_or(0);
    let hours = number_before(time, 'H').unwrap_or(0);
    let minutes = number_before(time, 'M').unwrap_or(0);
    let seconds = number_before(time, 'S').unwrap_or(0);
    if days == 0 && hours == 0 && minutes == 0 && seconds == 0 {
        return Err(CalendarError::InvalidFeed);
    }
    TimeDelta::try_seconds(
        i64::from(days) * 86_400
            + i64::from(hours) * 3_600
            + i64::from(minutes) * 60
            + i64::from(seconds),
    )
    .ok_or(CalendarError::InvalidFeed)
}

fn number_before(value: &str, suffix: char) -> Option<u32> {
    let end = value.find(suffix)?;
    let start = value[..end]
        .rfind(|character: char| !character.is_ascii_digit())
        .map_or(0, |index| index + 1);
    value[start..end].parse().ok()
}

fn parse_recurrence(value: &str, timezone: Tz) -> Result<Recurrence, CalendarError> {
    let mut recurrence = Recurrence {
        interval: 1,
        ..Recurrence::default()
    };
    for field in value.split(';') {
        let (key, value) = field.split_once('=').ok_or(CalendarError::InvalidFeed)?;
        match key {
            "FREQ" => {
                recurrence.frequency = Some(match value {
                    "DAILY" => Frequency::Daily,
                    "WEEKLY" => Frequency::Weekly,
                    _ => return Err(CalendarError::UnsupportedRecurrence),
                });
            }
            "INTERVAL" => {
                recurrence.interval = value.parse().map_err(|_| CalendarError::InvalidFeed)?;
                if !(1..=365).contains(&recurrence.interval) {
                    return Err(CalendarError::InvalidFeed);
                }
            }
            "COUNT" => {
                let count = value.parse().map_err(|_| CalendarError::InvalidFeed)?;
                if !(1..=10_000).contains(&count) {
                    return Err(CalendarError::InvalidFeed);
                }
                recurrence.count = Some(count);
            }
            "UNTIL" => {
                recurrence.until = Some(
                    parse_datetime(
                        &Property {
                            parameters: HashMap::new(),
                            value: value.to_owned(),
                        },
                        timezone,
                    )?
                    .value,
                );
            }
            "BYDAY" => {
                recurrence.weekdays = value
                    .split(',')
                    .map(parse_weekday)
                    .collect::<Result<Vec<_>, _>>()?;
            }
            "WKST" => {}
            _ => return Err(CalendarError::UnsupportedRecurrence),
        }
    }
    if recurrence.frequency.is_none() {
        return Err(CalendarError::InvalidFeed);
    }
    Ok(recurrence)
}

fn recurrence_occurrences(
    start: DateTime<Utc>,
    timezone: Tz,
    recurrence: &Recurrence,
    horizon_end: DateTime<Utc>,
) -> Result<Vec<DateTime<Utc>>, CalendarError> {
    let mut output = Vec::new();
    let mut candidate = start;
    let mut candidate_local = start.with_timezone(&timezone).naive_local();
    let start_date = candidate_local.date();
    let mut emitted = 0_u32;
    for _ in 0..MAX_RECURRENCE_STEPS {
        if candidate >= horizon_end
            || recurrence.until.is_some_and(|until| candidate > until)
            || recurrence.count.is_some_and(|count| emitted >= count)
        {
            break;
        }
        let selected = match recurrence.frequency.ok_or(CalendarError::InvalidFeed)? {
            Frequency::Daily => true,
            Frequency::Weekly => {
                let weekdays = if recurrence.weekdays.is_empty() {
                    vec![start.weekday()]
                } else {
                    recurrence.weekdays.clone()
                };
                let days = (candidate_local.date() - start_date).num_days();
                let week = days.div_euclid(7);
                week.rem_euclid(i64::from(recurrence.interval)) == 0
                    && weekdays.contains(&candidate.weekday())
            }
        };
        if selected {
            output.push(candidate);
            emitted += 1;
        }
        let days = match recurrence.frequency.ok_or(CalendarError::InvalidFeed)? {
            Frequency::Daily => i64::from(recurrence.interval),
            Frequency::Weekly => 1,
        };
        candidate_local = candidate_local
            .checked_add_signed(TimeDelta::days(days))
            .ok_or(CalendarError::InvalidDateTime)?;
        candidate = resolve_local(timezone, candidate_local)?;
    }
    if candidate < horizon_end
        && recurrence.until.is_none_or(|until| candidate <= until)
        && recurrence.count.is_none_or(|count| emitted < count)
    {
        return Err(CalendarError::InvalidFeed);
    }
    Ok(output)
}

fn parse_weekday(value: &str) -> Result<Weekday, CalendarError> {
    if value.len() != 2 {
        return Err(CalendarError::UnsupportedRecurrence);
    }
    match value {
        "MO" => Ok(Weekday::Mon),
        "TU" => Ok(Weekday::Tue),
        "WE" => Ok(Weekday::Wed),
        "TH" => Ok(Weekday::Thu),
        "FR" => Ok(Weekday::Fri),
        "SA" => Ok(Weekday::Sat),
        "SU" => Ok(Weekday::Sun),
        _ => Err(CalendarError::InvalidFeed),
    }
}

fn first_property<'a>(event: &'a RawEvent, name: &str) -> Option<&'a Property> {
    event.properties.get(name)?.first()
}

fn first_value<'a>(event: &'a RawEvent, name: &str) -> Option<&'a str> {
    first_property(event, name).map(|property| property.value.as_str())
}

fn decode_text(value: &str) -> String {
    value
        .replace("\\n", " ")
        .replace("\\N", " ")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn deterministic_event_id(source_id: CalendarSourceId, key: &str) -> Uuid {
    let digest = Sha256::digest(format!("{source_id}:{key}").as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn hash_short(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))[..32].to_owned()
}

fn find_conflicts(events: &[CalendarEvent]) -> Vec<CalendarConflict> {
    let mut conflicts = Vec::new();
    for (index, first) in events.iter().enumerate() {
        if first.all_day {
            continue;
        }
        for second in events.iter().skip(index + 1) {
            if second.starts_at >= first.ends_at {
                break;
            }
            if second.all_day || first.source_id == second.source_id && first.id == second.id {
                continue;
            }
            let starts_at = first.starts_at.max(second.starts_at);
            let ends_at = first.ends_at.min(second.ends_at);
            if starts_at < ends_at {
                conflicts.push(CalendarConflict {
                    first_event_id: first.id,
                    second_event_id: second.id,
                    starts_at,
                    ends_at,
                });
            }
        }
    }
    conflicts
}

fn find_free_windows(
    events: &[CalendarEvent],
    timezone: Tz,
    start_date: NaiveDate,
    days: u32,
    floor: DateTime<Utc>,
) -> Result<Vec<FreeWindow>, CalendarError> {
    let mut output = Vec::new();
    for offset in 0..days {
        let date = start_date
            .checked_add_days(Days::new(u64::from(offset)))
            .ok_or(CalendarError::InvalidDateTime)?;
        let work_start = resolve_local(
            timezone,
            date.and_time(NaiveTime::from_hms_opt(8, 0, 0).expect("valid time")),
        )?
        .max(floor);
        let work_end = resolve_local(
            timezone,
            date.and_time(NaiveTime::from_hms_opt(18, 0, 0).expect("valid time")),
        )?;
        let mut busy = events
            .iter()
            .filter(|event| {
                !event.all_day && event.ends_at > work_start && event.starts_at < work_end
            })
            .map(|event| (event.starts_at.max(work_start), event.ends_at.min(work_end)))
            .collect::<Vec<_>>();
        busy.sort_by_key(|(start, end)| (*start, *end));
        let mut cursor = work_start;
        for (start, end) in busy {
            if start - cursor >= TimeDelta::minutes(30) {
                output.push(FreeWindow {
                    starts_at: cursor,
                    ends_at: start,
                });
            }
            cursor = cursor.max(end);
        }
        if work_end - cursor >= TimeDelta::minutes(30) {
            output.push(FreeWindow {
                starts_at: cursor,
                ends_at: work_end,
            });
        }
    }
    Ok(output)
}

fn local_midnight(date: NaiveDate, timezone: Tz) -> Result<DateTime<Utc>, CalendarError> {
    resolve_local(
        timezone,
        date.and_time(NaiveTime::from_hms_opt(0, 0, 0).expect("valid time")),
    )
}

fn resolve_local(timezone: Tz, value: NaiveDateTime) -> Result<DateTime<Utc>, CalendarError> {
    match timezone.from_local_datetime(&value) {
        LocalResult::Single(value) => Ok(value.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, _) => Ok(first.with_timezone(&Utc)),
        LocalResult::None => Err(CalendarError::InvalidDateTime),
    }
}

async fn source_by_id<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    source_id: &str,
) -> Result<Option<CalendarSource>, CalendarError> {
    SourceRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"SELECT s.id, s.user_id, s.revision, s.name, s.source_kind, s.locator,
            s.refreshed_at_unix, COUNT(e.id) AS event_count,
            sync.cadence AS sync_cadence, sync.status AS sync_status,
            sync.next_refresh_at_unix, COALESCE(sync.attempt, 0) AS sync_attempt,
            sync.last_error AS last_sync_error
            FROM calendar_sources s
            LEFT JOIN calendar_events e ON e.source_id = s.id AND e.user_id = s.user_id
            LEFT JOIN calendar_sync_schedules sync
                ON sync.source_id = s.id AND sync.user_id = s.user_id
            WHERE s.id = ? AND s.user_id = ? GROUP BY s.id"#,
        [source_id.into(), user_id.as_i64().into()],
    ))
    .one(connection)
    .await?
    .map(source_from_row)
    .transpose()
}

fn source_from_row(row: SourceRow) -> Result<CalendarSource, CalendarError> {
    Ok(CalendarSource {
        id: row
            .id
            .parse()
            .map_err(|_| CalendarError::InvalidStoredValue)?,
        user_id: UserId::from_i64(row.user_id),
        revision: u64::try_from(row.revision).map_err(|_| CalendarError::InvalidStoredValue)?,
        name: row.name,
        kind: CalendarSourceKind::try_from(row.source_kind.as_str())?,
        locator: row.locator,
        refreshed_at: row.refreshed_at_unix.map(timestamp).transpose()?,
        event_count: u64::try_from(row.event_count)
            .map_err(|_| CalendarError::InvalidStoredValue)?,
        sync_cadence: row
            .sync_cadence
            .as_deref()
            .map(CalendarSyncCadence::try_from)
            .transpose()?,
        sync_status: match row.sync_status.as_deref() {
            None => CalendarSyncStatus::Off,
            Some("scheduled") => CalendarSyncStatus::Scheduled,
            Some("claimed") => CalendarSyncStatus::Refreshing,
            Some("retry_wait") => CalendarSyncStatus::RetryWait,
            Some("degraded") => CalendarSyncStatus::Degraded,
            Some(_) => return Err(CalendarError::InvalidStoredValue),
        },
        next_refresh_at: row.next_refresh_at_unix.map(timestamp).transpose()?,
        sync_attempt: u8::try_from(row.sync_attempt)
            .map_err(|_| CalendarError::InvalidStoredValue)?,
        last_sync_error: row.last_sync_error,
    })
}

fn event_from_row(row: EventRow) -> Result<CalendarEvent, CalendarError> {
    Ok(CalendarEvent {
        id: row
            .id
            .parse()
            .map_err(|_| CalendarError::InvalidStoredValue)?,
        source_id: row
            .source_id
            .parse()
            .map_err(|_| CalendarError::InvalidStoredValue)?,
        source_name: row.source_name,
        title: row.title,
        location: row.location,
        starts_at: timestamp(row.starts_at_unix)?,
        ends_at: timestamp(row.ends_at_unix)?,
        all_day: match row.all_day {
            0 => false,
            1 => true,
            _ => return Err(CalendarError::InvalidStoredValue),
        },
    })
}

async fn source_revision<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    source_id: CalendarSourceId,
) -> Result<u64, CalendarError> {
    let row = ScalarRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT revision AS value FROM calendar_sources WHERE id = ? AND user_id = ?",
        [source_id.to_string().into(), user_id.as_i64().into()],
    ))
    .one(connection)
    .await?;
    row.map_or(Ok(0), |row| {
        u64::try_from(row.value).map_err(|_| CalendarError::InvalidStoredValue)
    })
}

async fn receipt<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    key_hash: &str,
) -> Result<Option<ReceiptRow>, CalendarError> {
    Ok(ReceiptRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT payload_hash, action, source_id FROM calendar_mutation_receipts WHERE user_id = ? AND key_hash = ?",
        [user_id.as_i64().into(), key_hash.into()],
    ))
    .one(connection)
    .await?)
}

fn ensure_receipt(
    receipt: &ReceiptRow,
    action: &str,
    payload_hash: &str,
) -> Result<(), CalendarError> {
    if receipt.action == action && receipt.payload_hash == payload_hash {
        Ok(())
    } else {
        Err(CalendarError::IdempotencyConflict)
    }
}

#[allow(clippy::too_many_arguments)]
async fn insert_receipt<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    key_hash: &str,
    payload_hash: &str,
    action: &str,
    source_id: CalendarSourceId,
    revision: u64,
    event_count: usize,
    now: DateTime<Utc>,
) -> Result<(), CalendarError> {
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO calendar_mutation_receipts (user_id, key_hash, payload_hash, action, source_id, resulting_revision, event_count, created_at_unix) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            [
                user_id.as_i64().into(), key_hash.into(), payload_hash.into(), action.into(),
                source_id.to_string().into(), revision_value(revision)?,
                i64::try_from(event_count).map_err(|_| CalendarError::EventLimit)?.into(),
                now.timestamp().into(),
            ],
        ))
        .await?;
    Ok(())
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, CalendarError> {
    DateTime::from_timestamp(value, 0).ok_or(CalendarError::InvalidStoredValue)
}

fn revision_value(value: u64) -> Result<sea_orm::Value, CalendarError> {
    i64::try_from(value)
        .map(Into::into)
        .map_err(|_| CalendarError::InvalidRevision)
}

fn hash_parts(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part.len().to_le_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn map_unique(error: sea_orm::DbErr) -> CalendarError {
    if error.to_string().contains("UNIQUE constraint failed") {
        CalendarError::AlreadyExists
    } else {
        CalendarError::Database(error)
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Timelike};
    use sea_orm::SqlxSqliteConnector;
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        identity::IdentityStore,
        storage::connect_with_options,
        transport::{ExternalId, Principal, Transport},
    };

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 1, 12, 0, 0)
            .single()
            .unwrap()
    }

    #[test]
    fn parses_bounded_events_recurrence_exclusions_and_timezones() {
        let source_id = CalendarSourceId::new();
        let feed = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:daily\r\nSUMMARY:Daily\\, focus\r\nDTSTART;TZID=America/New_York:20261001T090000\r\nDTEND;TZID=America/New_York:20261001T100000\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEXDATE;TZID=America/New_York:20261002T090000\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:all-day\r\nSUMMARY:Conference\r\nDTSTART;VALUE=DATE:20261003\r\nDTEND;VALUE=DATE:20261005\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

        let events = parse_ics(feed, source_id, chrono_tz::UTC, now()).unwrap();

        assert_eq!(events.len(), 3);
        assert_eq!(events[0].title, "Daily, focus");
        assert_eq!(events[0].starts_at.hour(), 13);
        assert!(events.iter().any(|event| event.all_day));
        assert!(
            !events.iter().any(|event| event.starts_at.date_naive()
                == NaiveDate::from_ymd_opt(2026, 10, 2).unwrap())
        );
    }

    #[test]
    fn recurring_local_times_do_not_drift_across_dst() {
        let feed = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:dst\r\nSUMMARY:Standup\r\nDTSTART;TZID=America/New_York:20261030T090000\r\nDTEND;TZID=America/New_York:20261030T093000\r\nRRULE:FREQ=DAILY;COUNT=5\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

        let events = parse_ics(feed, CalendarSourceId::new(), chrono_tz::UTC, now()).unwrap();

        assert_eq!(events.len(), 5);
        assert!(events.iter().all(|event| {
            event
                .starts_at
                .with_timezone(&chrono_tz::America::New_York)
                .hour()
                == 9
        }));
        assert_eq!(events.first().unwrap().starts_at.hour(), 13);
        assert_eq!(events.last().unwrap().starts_at.hour(), 14);
    }

    #[test]
    fn detects_conflicts_and_returns_workday_free_windows() {
        let source_id = CalendarSourceId::new();
        let event = |hour, end| CalendarEvent {
            id: Uuid::new_v4(),
            source_id,
            source_name: "Work".to_owned(),
            title: "Private".to_owned(),
            location: None,
            starts_at: Utc
                .with_ymd_and_hms(2026, 10, 1, hour, 0, 0)
                .single()
                .unwrap(),
            ends_at: Utc
                .with_ymd_and_hms(2026, 10, 1, end, 0, 0)
                .single()
                .unwrap(),
            all_day: false,
        };
        let events = vec![event(9, 11), event(10, 12)];

        assert_eq!(find_conflicts(&events).len(), 1);
        let windows = find_free_windows(
            &events,
            chrono_tz::UTC,
            NaiveDate::from_ymd_opt(2026, 10, 1).unwrap(),
            1,
            Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).single().unwrap(),
        )
        .unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].ends_at.hour(), 9);
        assert_eq!(windows[1].starts_at.hour(), 12);
    }

    #[tokio::test]
    async fn sources_are_owner_scoped_revisioned_idempotent_and_atomically_refreshed() {
        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("assistant.db");
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(database_path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let owner = identities
            .bootstrap_admin(
                &Principal::new(Transport::telegram(), ExternalId::new("owner").unwrap()),
                chrono_tz::UTC,
                now(),
            )
            .await
            .unwrap();
        let other = identities
            .bootstrap_admin(
                &Principal::new(Transport::telegram(), ExternalId::new("other").unwrap()),
                chrono_tz::UTC,
                now(),
            )
            .await
            .unwrap();
        let calendar_path = directory.path().join("calendar.ics");
        std::fs::write(
            &calendar_path,
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:event\r\nSUMMARY:Planning\r\nDTSTART:20261001T130000Z\r\nDTEND:20261001T140000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let service = CalendarService::from_connection(SqlxSqliteConnector::from_sqlx_sqlite_pool(
            pool.clone(),
        ));
        let source = service
            .add_source(
                owner.id,
                "Work",
                &calendar_path.to_string_lossy(),
                "add-key",
                now(),
            )
            .await
            .unwrap();
        let replay = service
            .add_source(
                owner.id,
                "Work",
                &calendar_path.to_string_lossy(),
                "add-key",
                now(),
            )
            .await
            .unwrap();
        assert_eq!(source.id, replay.id);
        assert!(service.list_sources(other.id).await.unwrap().is_empty());

        let refreshed = service
            .refresh(owner.id, source.id, 1, chrono_tz::UTC, "refresh-key", now())
            .await
            .unwrap();
        assert_eq!(refreshed.revision, 2);
        assert_eq!(refreshed.event_count, 1);
        let replayed = service
            .refresh(owner.id, source.id, 1, chrono_tz::UTC, "refresh-key", now())
            .await
            .unwrap();
        assert_eq!(replayed.revision, 2);
        assert!(matches!(
            service
                .refresh(other.id, source.id, 2, chrono_tz::UTC, "other-key", now())
                .await,
            Err(CalendarError::NotFound)
        ));
        let agenda = service
            .agenda(owner.id, chrono_tz::UTC, now(), 1)
            .await
            .unwrap();
        assert_eq!(agenda.events.len(), 1);

        std::fs::write(
            &calendar_path,
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:replacement\r\nSUMMARY:Replacement\r\nDTSTART:20261001T150000Z\r\nDTEND:20261001T160000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let refreshed = service
            .refresh(
                owner.id,
                source.id,
                2,
                chrono_tz::UTC,
                "refresh-key-2",
                now(),
            )
            .await
            .unwrap();
        assert_eq!(refreshed.event_count, 1);
        let agenda = service
            .agenda(owner.id, chrono_tz::UTC, now(), 1)
            .await
            .unwrap();
        assert_eq!(agenda.events[0].title, "Replacement");

        let scheduled = service
            .set_sync_cadence(
                owner.id,
                source.id,
                3,
                Some(CalendarSyncCadence::Hourly),
                "sync-key",
                now(),
            )
            .await
            .unwrap();
        assert_eq!(scheduled.revision, 4);
        assert_eq!(scheduled.sync_status, CalendarSyncStatus::Scheduled);
        assert_eq!(scheduled.next_refresh_at, Some(now()));

        let first_claim = service
            .claim_due_sync(now(), now() - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first_claim.attempt, 1);
        service
            .fail_sync_claim(
                &first_claim,
                "source_unavailable",
                Some(now() + TimeDelta::minutes(1)),
                now(),
            )
            .await
            .unwrap();
        let attention = service
            .agenda(owner.id, chrono_tz::UTC, now(), 1)
            .await
            .unwrap();
        assert_eq!(attention.sync_attention.len(), 1);
        assert_eq!(
            attention.sync_attention[0].status,
            CalendarSyncStatus::RetryWait
        );

        let retry_time = now() + TimeDelta::minutes(1);
        let second_claim = service
            .claim_due_sync(retry_time, retry_time - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second_claim.attempt, 2);
        let automatically_refreshed = service
            .refresh(
                owner.id,
                source.id,
                second_claim.expected_revision,
                second_claim.timezone,
                &format!("calendar-auto:v1:{}", second_claim.occurrence_id),
                retry_time,
            )
            .await
            .unwrap();
        service
            .complete_sync_claim(&second_claim, automatically_refreshed.revision, retry_time)
            .await
            .unwrap();
        let sources = service.list_sources(owner.id).await.unwrap();
        assert_eq!(sources[0].sync_status, CalendarSyncStatus::Scheduled);
        assert_eq!(sources[0].sync_attempt, 0);
        assert_eq!(
            sources[0].next_refresh_at,
            Some(retry_time + TimeDelta::hours(1))
        );

        let next_due = retry_time + TimeDelta::hours(1);
        assert_eq!(
            sources[0].effective_sync_status(next_due + TimeDelta::minutes(6)),
            CalendarSyncStatus::Stale
        );
        let interrupted = service
            .claim_due_sync(next_due, next_due - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        let recovered_at = next_due + TimeDelta::minutes(6);
        let recovered = service
            .claim_due_sync(recovered_at, recovered_at - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recovered.occurrence_id, interrupted.occurrence_id);
        assert_ne!(recovered.claim_token, interrupted.claim_token);
        assert_eq!(recovered.attempt, 2);
        let disabled = service
            .set_sync_cadence(
                owner.id,
                source.id,
                automatically_refreshed.revision,
                None,
                "sync-off-key",
                recovered_at,
            )
            .await
            .unwrap();
        assert_eq!(disabled.sync_status, CalendarSyncStatus::Off);
        assert!(matches!(
            service
                .fail_sync_claim(&recovered, "interrupted", None, recovered_at)
                .await,
            Err(CalendarError::StaleClaim)
        ));
    }
}
