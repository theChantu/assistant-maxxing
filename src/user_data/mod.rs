//! Portable user data archives: the envelope, the export and restore transactions, and settings.
//! Each feature's `archive` module owns its records, their checks and how they are restored, as
//! an archive section; `sections` lists them.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, FromQueryResult,
    SqliteTransactionMode, Statement, TransactionOptions, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::identity::UserId;

pub(crate) mod section;
mod sections;

use section::{ArchiveCheck, RestoreIds};
use sections::SECTIONS;

pub(crate) const ARCHIVE_SCHEMA: &str = "assistant-maxxing.user-data.v8";
pub(crate) const MAX_ARCHIVE_BYTES: usize = 10 * 1024 * 1024;
pub(crate) const MAX_RECORDS_PER_SECTION: usize = 10_000;

#[derive(Clone, Debug)]
pub(crate) struct UserDataStore {
    db: DatabaseConnection,
}

impl UserDataStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: sqlx::SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    pub(crate) async fn export(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<UserDataArchive, UserDataError> {
        let transaction = self.db.begin().await?;
        let user_id = user_id.as_i64();
        let settings = SettingsRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT settings.timezone, profiles.alias AS selected_model_alias,
                settings.memory_inference_enabled, settings.memory_inference_changed_at_unix,
                settings.companion_profile, settings.low_energy_until_unix,
                vision.alias AS vision_model_alias,
                transcription.name AS transcription_source,
                settings.transcription_model_id,
                proactive.enabled AS proactive_enabled,
                proactive.quiet_start_local, proactive.quiet_end_local,
                proactive.daily_limit, proactive.snoozed_until_unix,
                proactive.delivery_transport AS proactive_delivery_transport
            FROM user_settings AS settings
            JOIN users ON users.id = settings.user_id AND users.status = 'active'
            LEFT JOIN model_profiles AS profiles ON profiles.id = settings.selected_model_profile_id
            LEFT JOIN model_profiles AS vision ON vision.id = settings.vision_model_profile_id
            LEFT JOIN model_providers AS transcription
                ON transcription.id = settings.transcription_provider_id
            JOIN proactive_settings AS proactive ON proactive.user_id = settings.user_id
            WHERE settings.user_id = ?
            "#,
            [user_id.into()],
        ))
        .one(&transaction)
        .await?
        .ok_or(UserDataError::NotFound)?;

        let mut sections = BTreeMap::new();
        for section in SECTIONS {
            let records = section.export(&transaction, user_id).await?;
            sections.insert(section.name().to_owned(), records);
        }
        transaction.commit().await?;

        let archive = UserDataArchive {
            schema: ARCHIVE_SCHEMA.to_owned(),
            exported_at_unix: now.timestamp(),
            settings: ArchivedSettings::from(settings),
            sections,
        };
        let encoded = serde_json::to_vec(&archive)
            .map_err(|_| UserDataError::InvalidArchive("serialization"))?;
        if encoded.len() > MAX_ARCHIVE_BYTES {
            return Err(UserDataError::ArchiveTooLarge);
        }
        Ok(archive)
    }

    pub(crate) async fn restore(
        &self,
        user_id: UserId,
        archive: &UserDataArchive,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<RestoreSummary, UserDataError> {
        archive.validate()?;
        if idempotency_key.is_empty() || idempotency_key.len() > 128 {
            return Err(UserDataError::InvalidIdempotencyKey);
        }
        let archive_bytes = serde_json::to_vec(archive)
            .map_err(|_| UserDataError::InvalidArchive("serialization"))?;
        if archive_bytes.len() > MAX_ARCHIVE_BYTES {
            return Err(UserDataError::ArchiveTooLarge);
        }
        let archive_sha256 = hash_hex(&archive_bytes);
        let idempotency_key_sha256 = hash_hex(idempotency_key.as_bytes());
        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        transaction
            .execute_unprepared("PRAGMA defer_foreign_keys = ON")
            .await?;
        let user_id_value = user_id.as_i64();
        if let Some(receipt) = RestoreReceiptRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
                SELECT archive_sha256, counts_json
                FROM user_data_restore_receipts
                WHERE user_id = ? AND idempotency_key_sha256 = ?
                "#,
            [user_id_value.into(), idempotency_key_sha256.clone().into()],
        ))
        .one(&transaction)
        .await?
        {
            if receipt.archive_sha256 != archive_sha256 {
                return Err(UserDataError::IdempotencyConflict);
            }
            transaction.commit().await?;
            return receipt.try_into();
        }
        let identities = IdentityRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT transport, external_id FROM user_identities WHERE user_id = ? ORDER BY created_at_unix",
            [user_id_value.into()],
        )).all(&transaction).await?;
        if identities.is_empty() {
            return Err(UserDataError::NotFound);
        }
        let delivery_targets = identities
            .into_iter()
            .map(|row| (row.transport, row.external_id))
            .collect::<HashMap<_, _>>();
        require_active_user(&transaction, user_id_value).await?;
        clear_portable_state(&transaction, user_id_value).await?;

        let timezone: Tz = archive
            .settings
            .timezone
            .parse()
            .map_err(|_| UserDataError::InvalidArchive("timezone"))?;
        let selected_model_id = enabled_profile_id(
            &transaction,
            archive.settings.selected_model_alias.as_deref(),
            "",
        )
        .await?;
        // Media choices only come back where the model can still do the job; otherwise they're off.
        let vision_model_id = enabled_profile_id(
            &transaction,
            archive.settings.vision_model_alias.as_deref(),
            "AND supports_vision = 1",
        )
        .await?;
        let transcription = match (
            archive.settings.transcription_source.as_deref(),
            archive.settings.transcription_model_id.as_deref(),
        ) {
            (Some(source), Some(model_id)) => {
                ScalarI64::find_by_statement(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id AS value FROM model_providers \
                     WHERE name = ? AND enabled = 1 AND kind = 'openai_compatible'",
                    [source.into()],
                ))
                .one(&transaction)
                .await?
                .map(|row| (row.value, model_id.to_owned()))
            }
            _ => None,
        };
        let (transcription_provider_id, transcription_model_id) = transcription.unzip();
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE user_settings SET timezone = ?, selected_model_profile_id = ?,
                vision_model_profile_id = ?, transcription_provider_id = ?,
                transcription_model_id = ?,
                memory_inference_enabled = ?, memory_inference_changed_at_unix = ?,
                companion_profile = ?, low_energy_until_unix = ?, updated_at_unix = ?
            WHERE user_id = ?
            "#,
                [
                    timezone.name().into(),
                    selected_model_id.into(),
                    vision_model_id.into(),
                    transcription_provider_id.into(),
                    transcription_model_id.into(),
                    i64::from(archive.settings.memory_inference_enabled).into(),
                    archive.settings.memory_inference_changed_at_unix.into(),
                    archive.settings.companion_profile.clone().into(),
                    archive
                        .settings
                        .low_energy_until_unix
                        .filter(|until| *until > now.timestamp())
                        .into(),
                    now.timestamp().into(),
                    user_id_value.into(),
                ],
            ))
            .await?;

        let mut ids = RestoreIds::new(delivery_targets, Uuid::new_v4().to_string(), timezone);
        for section in SECTIONS {
            section
                .restore(&transaction, user_id_value, &archive.sections, &mut ids)
                .await?;
        }
        restore_proactive(
            &transaction,
            user_id_value,
            &archive.settings,
            &ids.delivery_targets,
            now,
        )
        .await?;
        let summary = archive.summary();
        let counts_json = serde_json::to_string(&summary.counts)
            .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            INSERT INTO user_data_restore_receipts (
                user_id, idempotency_key_sha256, archive_sha256, counts_json, restored_at_unix
            ) VALUES (?, ?, ?, ?, ?)
            "#,
                [
                    user_id_value.into(),
                    idempotency_key_sha256.into(),
                    archive_sha256.into(),
                    counts_json.into(),
                    now.timestamp().into(),
                ],
            ))
            .await?;
        transaction.commit().await?;
        Ok(summary)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UserDataArchive {
    pub(crate) schema: String,
    pub(crate) exported_at_unix: i64,
    pub(crate) settings: ArchivedSettings,
    /// Each feature's records, under its section's name.
    pub(crate) sections: BTreeMap<String, serde_json::Value>,
}

impl fmt::Debug for UserDataArchive {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserDataArchive")
            .field("schema", &self.schema)
            .field("exported_at_unix", &self.exported_at_unix)
            .field("counts", &self.summary().counts)
            .finish()
    }
}

impl UserDataArchive {
    fn validate(&self) -> Result<(), UserDataError> {
        if self.schema != ARCHIVE_SCHEMA {
            return Err(UserDataError::UnsupportedSchema);
        }
        if !matches!(
            self.settings.companion_profile.as_str(),
            "balanced" | "warm" | "direct"
        ) || self.settings.timezone.parse::<Tz>().is_err()
            || !(1..=3).contains(&self.settings.daily_limit)
            || !valid_local_time(&self.settings.quiet_start_local)
            || !valid_local_time(&self.settings.quiet_end_local)
            || self.settings.quiet_start_local == self.settings.quiet_end_local
            || self
                .settings
                .proactive_delivery_transport
                .as_deref()
                .is_some_and(|value| !valid_transport(value))
        {
            return Err(UserDataError::InvalidArchive("settings"));
        }
        if self
            .sections
            .keys()
            .any(|name| !SECTIONS.iter().any(|section| section.name() == name))
        {
            return Err(UserDataError::InvalidArchive("unknown section"));
        }
        let check = ArchiveCheck::new(&self.sections);
        for section in SECTIONS {
            section.validate(&check)?;
        }
        Ok(())
    }

    /// How many records each section holds, in restore order.
    fn summary(&self) -> RestoreSummary {
        RestoreSummary {
            counts: SECTIONS
                .iter()
                .map(|section| {
                    let count = self
                        .sections
                        .get(section.name())
                        .and_then(serde_json::Value::as_array)
                        .map_or(0, Vec::len);
                    (section.name().to_owned(), count)
                })
                .collect(),
        }
    }

    /// The records of section `S`.
    #[cfg(test)]
    pub(crate) fn records<S: section::ArchiveSection>(&self) -> Vec<S::Record> {
        ArchiveCheck::new(&self.sections)
            .records::<S>()
            .expect("the section parses")
    }

    /// Replaces the records of section `S`.
    #[cfg(test)]
    pub(crate) fn set_records<S: section::ArchiveSection>(&mut self, records: Vec<S::Record>) {
        self.sections.insert(
            S::NAME.to_owned(),
            serde_json::to_value(records).expect("records serialize"),
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RestoreSummary {
    /// Each section's name and how many records it restored, in restore order.
    pub(crate) counts: Vec<(String, usize)>,
}

impl RestoreSummary {
    /// How many records the section called `name` restored.
    #[cfg(test)]
    pub(crate) fn count(&self, name: &str) -> usize {
        self.counts
            .iter()
            .find(|(section, _)| section == name)
            .map_or(0, |(_, count)| *count)
    }
}

#[derive(Debug, Error)]
pub(crate) enum UserDataError {
    #[error("user data database operation failed")]
    Database(#[from] sea_orm::DbErr),
    #[error("user data archive schema is unsupported")]
    UnsupportedSchema,
    #[error("user data archive is invalid: {0}")]
    InvalidArchive(&'static str),
    #[error("user data archive exceeds the configured limit")]
    ArchiveTooLarge,
    #[error("idempotency key is invalid")]
    InvalidIdempotencyKey,
    #[error("idempotency key was already used for different user data")]
    IdempotencyConflict,
    #[error("user was not found")]
    NotFound,
}

pub(crate) fn limit_value() -> sea_orm::Value {
    i64::try_from(MAX_RECORDS_PER_SECTION + 1)
        .expect("record limit fits i64")
        .into()
}
pub(crate) fn ensure_bounded<T>(rows: &[T]) -> Result<(), UserDataError> {
    if rows.len() > MAX_RECORDS_PER_SECTION {
        Err(UserDataError::ArchiveTooLarge)
    } else {
        Ok(())
    }
}

pub(crate) fn hash_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn valid_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max_bytes
        && !value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
}

pub(crate) fn valid_local_time(value: &str) -> bool {
    chrono::NaiveTime::parse_from_str(value, "%H:%M:%S").is_ok()
}

pub(crate) fn valid_local_date(value: &str) -> bool {
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

pub(crate) fn valid_transport(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedSettings {
    pub(crate) timezone: String,
    pub(crate) selected_model_alias: Option<String>,
    pub(crate) memory_inference_enabled: bool,
    pub(crate) memory_inference_changed_at_unix: i64,
    pub(crate) companion_profile: String,
    pub(crate) low_energy_until_unix: Option<i64>,
    pub(crate) vision_model_alias: Option<String>,
    pub(crate) transcription_source: Option<String>,
    pub(crate) transcription_model_id: Option<String>,
    pub(crate) proactive_enabled: bool,
    pub(crate) quiet_start_local: String,
    pub(crate) quiet_end_local: String,
    pub(crate) daily_limit: u8,
    pub(crate) snoozed_until_unix: Option<i64>,
    pub(crate) proactive_delivery_transport: Option<String>,
}

#[derive(FromQueryResult)]
struct SettingsRow {
    timezone: String,
    selected_model_alias: Option<String>,
    memory_inference_enabled: i64,
    memory_inference_changed_at_unix: i64,
    companion_profile: String,
    low_energy_until_unix: Option<i64>,
    vision_model_alias: Option<String>,
    transcription_source: Option<String>,
    transcription_model_id: Option<String>,
    proactive_enabled: i64,
    quiet_start_local: String,
    quiet_end_local: String,
    daily_limit: i64,
    snoozed_until_unix: Option<i64>,
    proactive_delivery_transport: Option<String>,
}

impl From<SettingsRow> for ArchivedSettings {
    fn from(row: SettingsRow) -> Self {
        Self {
            timezone: row.timezone,
            selected_model_alias: row.selected_model_alias,
            memory_inference_enabled: row.memory_inference_enabled != 0,
            memory_inference_changed_at_unix: row.memory_inference_changed_at_unix,
            companion_profile: row.companion_profile,
            low_energy_until_unix: row.low_energy_until_unix,
            vision_model_alias: row.vision_model_alias,
            transcription_source: row.transcription_source,
            transcription_model_id: row.transcription_model_id,
            proactive_enabled: row.proactive_enabled != 0,
            quiet_start_local: row.quiet_start_local,
            quiet_end_local: row.quiet_end_local,
            daily_limit: u8::try_from(row.daily_limit).unwrap_or_default(),
            snoozed_until_unix: row.snoozed_until_unix,
            proactive_delivery_transport: row.proactive_delivery_transport,
        }
    }
}

#[derive(FromQueryResult)]
pub(crate) struct StringValueRow {
    pub(crate) value: String,
}

#[derive(FromQueryResult)]
struct IdentityRow {
    transport: String,
    external_id: String,
}
#[derive(FromQueryResult)]
struct ScalarI64 {
    value: i64,
}

/// The id of the enabled model with `alias`, if there is one; `condition` narrows it further.
async fn enabled_profile_id(
    transaction: &DatabaseTransaction,
    alias: Option<&str>,
    condition: &'static str,
) -> Result<Option<i64>, UserDataError> {
    let Some(alias) = alias else {
        return Ok(None);
    };
    Ok(ScalarI64::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        format!(
            "SELECT id AS value FROM model_profiles WHERE alias = ? AND enabled = 1 {condition}"
        ),
        [alias.into()],
    ))
    .one(transaction)
    .await?
    .map(|row| row.value))
}

#[derive(FromQueryResult)]
struct RestoreReceiptRow {
    archive_sha256: String,
    counts_json: String,
}

impl TryFrom<RestoreReceiptRow> for RestoreSummary {
    type Error = UserDataError;

    fn try_from(row: RestoreReceiptRow) -> Result<Self, Self::Error> {
        let counts = serde_json::from_str(&row.counts_json)
            .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?;
        Ok(Self { counts })
    }
}

async fn require_active_user<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<(), UserDataError> {
    let row = ScalarI64::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT id AS value FROM users WHERE id = ? AND status = 'active'",
        [user_id.into()],
    ))
    .one(connection)
    .await?;
    if row.is_some() {
        Ok(())
    } else {
        Err(UserDataError::NotFound)
    }
}

async fn clear_portable_state<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<(), UserDataError> {
    for table in SECTIONS.iter().rev().map(|section| section.table()) {
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!("DELETE FROM {table} WHERE user_id = ?"),
                [user_id.into()],
            ))
            .await?;
    }
    Ok(())
}

async fn restore_proactive<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    settings: &ArchivedSettings,
    delivery_targets: &HashMap<String, String>,
    now: DateTime<Utc>,
) -> Result<(), UserDataError> {
    let delivery = settings
        .proactive_delivery_transport
        .as_ref()
        .map(|transport| {
            delivery_targets
                .get(transport)
                .cloned()
                .map(|address| (transport.clone(), address))
                .ok_or(UserDataError::InvalidArchive(
                    "proactive delivery transport",
                ))
        })
        .transpose()?;
    if settings.proactive_enabled && delivery.is_none() {
        return Err(UserDataError::InvalidArchive("enabled proactive delivery"));
    }
    let (transport, address) = delivery.map_or((None, None), |(transport, address)| {
        (Some(transport), Some(address))
    });
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
        UPDATE proactive_settings SET enabled = ?, quiet_start_local = ?, quiet_end_local = ?,
            daily_limit = ?, snoozed_until_unix = ?, delivery_transport = ?, delivery_address = ?,
            last_policy_event_at_unix = 0, last_policy_event_source_rank = 0,
            last_telegram_event_at_unix = 0, last_telegram_event_sequence = 0,
            changed_at_unix = ? WHERE user_id = ?
        "#,
            [
                i64::from(settings.proactive_enabled).into(),
                settings.quiet_start_local.clone().into(),
                settings.quiet_end_local.clone().into(),
                i64::from(settings.daily_limit).into(),
                settings
                    .snoozed_until_unix
                    .filter(|until| *until > now.timestamp())
                    .into(),
                transport.into(),
                address.into(),
                now.timestamp().into(),
                user_id.into(),
            ],
        ))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone, Utc};
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use sqlx::sqlite::SqliteConnectOptions;
    use uuid::Uuid;

    use crate::{
        identity::IdentityStore,
        reminder::{ReminderListFilter, store::ReminderStore},
        storage::connect_with_options,
        transport::{ExternalId, Principal, Transport},
    };

    use super::{ARCHIVE_SCHEMA, UserDataError, UserDataStore};
    use crate::{
        automation::archive::ArchivedAutomation,
        calendar::archive::ArchivedCalendarSource,
        conversation::archive::{ArchivedConversation, ArchivedMessage, ArchivedSummary},
        memory::archive::ArchivedMemory,
        project::archive::{ArchivedProject, ArchivedProjectNote, settled_before_settling},
        reminder::archive::ArchivedReminder,
        skill::archive::{ArchivedSkill, ArchivedSkillRevision},
        todo::archive::{ArchivedTodo, ArchivedTodoTransition},
    };

    #[tokio::test]
    async fn restores_all_portable_sections_and_exports_them() {
        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let archive = populated_archive(&store, user.id, now).await;

        let summary = store
            .restore(user.id, &archive, "initial-restore", now)
            .await
            .expect("archive should restore");
        let exported = store
            .export(user.id, now)
            .await
            .expect("restored data should export");

        let conversations = exported.records::<crate::conversation::archive::Section>();
        let memories = exported.records::<crate::memory::archive::Section>();
        let reminders = exported.records::<crate::reminder::archive::Section>();
        let follow_ups = exported.records::<crate::follow_up::archive::Section>();
        let todos = exported.records::<crate::todo::archive::Section>();
        let automations = exported.records::<crate::automation::archive::Section>();
        let projects = exported.records::<crate::project::archive::Section>();
        let skills = exported.records::<crate::skill::archive::Section>();
        let companion = exported.records::<crate::companion::archive::Section>();
        let calendar_sources = exported.records::<crate::calendar::archive::Section>();
        assert_eq!(summary.count("conversations"), 1);
        assert_eq!(summary.count("memories"), 1);
        assert_eq!(summary.count("reminders"), 1);
        assert_eq!(summary.count("todos"), 1);
        assert_eq!(summary.count("automations"), 1);
        assert_eq!(summary.count("projects"), 1);
        assert_eq!(summary.count("calendar_sources"), 1);
        assert_eq!(conversations.len(), 1);
        assert_eq!(conversations[0].messages.len(), 2);
        assert_eq!(conversations[0].messages[0].content, "private question");
        assert_eq!(conversations[0].messages[1].content, "private answer");
        assert_eq!(memories[0].content, "private memory");
        assert_eq!(reminders[0].content, "private reminder");
        let follow_ups = follow_ups
            .iter()
            .map(|follow_up| (follow_up.topic.as_str(), follow_up.status.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(
            follow_ups,
            [
                ("private interview", "scheduled"),
                ("private exam", "cancelled")
            ]
        );
        assert_eq!(todos[0].title, "private todo");
        assert_eq!(automations[0].content, "private automation");
        assert_eq!(automations[0].kind, "routine");
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "private project");
        assert_eq!(projects[0].todo_ids.len(), 1);
        assert_eq!(projects[0].reminder_ids.len(), 1);
        assert_eq!(projects[0].memory_ids.len(), 1);
        // The restored memory is still limited to its project.
        let restored_memory = crate::memory::store::MemoryStore::from_connection(store.db.clone())
            .show(user.id, projects[0].memory_ids[0].parse().unwrap())
            .await
            .unwrap();
        assert_eq!(
            restored_memory.project.map(|project| project.name),
            Some("private project".to_owned())
        );
        assert_eq!(projects[0].routine_ids.len(), 1);
        assert_eq!(
            projects[0].conversation_ids,
            [conversations[0].archive_id.clone()]
        );
        // Notes keep their source messages and the link from the decision to the suggestion.
        let notes = &projects[0].notes;
        assert_eq!(notes.len(), 2);
        let messages = &conversations[0].messages;
        assert_eq!(notes[0].kind, "suggestion");
        assert_eq!(notes[0].source_message_id, messages[1].archive_id);
        assert_eq!(notes[1].source_message_id, messages[0].archive_id);
        assert_eq!(
            notes[1].settles_note_id.as_ref(),
            Some(&notes[0].archive_id)
        );
        assert_eq!(notes[1].settlement.as_deref(), Some("rejected"));
        assert_eq!(calendar_sources.len(), 1);
        assert_eq!(calendar_sources[0].name, "private calendar");
        assert_eq!(summary.count("skills"), 1);
        let skill = &skills[0];
        let history: Vec<_> = skill
            .revisions
            .iter()
            .map(|r| (r.revision, r.instructions.as_str(), r.restored_from))
            .collect();
        assert_eq!(
            history,
            [
                (1, "Compare rent.", None),
                (2, "Compare rent and fees.", None),
                (3, "Compare rent.", Some(1))
            ]
        );
        assert_eq!(
            companion
                .iter()
                .map(|r| (r.revision, r.source, r.restored_from))
                .collect::<Vec<_>>(),
            [
                (1, crate::companion::Source::Owner, None),
                (2, crate::companion::Source::Companion, None),
                (3, crate::companion::Source::Owner, Some(1))
            ]
        );
        let companion = crate::companion::store::CompanionStore::from_connection(store.db.clone())
            .current(user.id)
            .await
            .unwrap();
        assert_eq!(
            (companion.revision, companion.fields.name.as_deref()),
            (3, Some("Juno"))
        );
        let current = crate::skill::store::SkillStore::from_connection(store.db.clone())
            .get(user.id, "compare-listing", None)
            .await
            .unwrap();
        assert_eq!(
            (current.revision, current.instructions.as_str()),
            (3, "Compare rent.")
        );
        assert_eq!(
            automations[0].agent_model_alias.as_deref(),
            Some("companion")
        );
        assert_eq!(
            automations[0].agent_action_policy.as_deref(),
            Some("external_write")
        );
        assert_eq!(
            automations[0].agent_action_scope.as_deref(),
            Some("todos,reminders")
        );
        assert_eq!(
            (
                automations[0].agent_skill_name.as_deref(),
                automations[0].agent_skill_revision
            ),
            (Some("compare-listing"), Some(3))
        );
    }

    #[tokio::test]
    async fn today_delivery_round_trips_as_portable_user_state() {
        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let mut archive = populated_archive(&store, user.id, now).await;
        let mut automations = archive.records::<crate::automation::archive::Section>();
        let automation = &mut automations[0];
        automation.kind = "today".to_owned();
        automation.agent_model_alias = None;
        automation.agent_action_policy = None;
        automation.agent_action_scope = None;
        automation.agent_skill_name = None;
        automation.agent_skill_revision = None;
        archive.set_records::<crate::automation::archive::Section>(automations);
        let mut projects = archive.records::<crate::project::archive::Section>();
        projects[0].routine_ids.clear();
        archive.set_records::<crate::project::archive::Section>(projects);

        store
            .restore(user.id, &archive, "today-restore", now)
            .await
            .expect("today delivery should restore");
        let exported = store.export(user.id, now).await.unwrap();

        let automations = exported.records::<crate::automation::archive::Section>();
        assert_eq!(automations.len(), 1);
        assert_eq!(automations[0].kind, "today");
    }

    #[tokio::test]
    async fn media_choices_round_trip_and_turn_off_where_the_model_cannot_follow() {
        use crate::model::{
            ModelCapabilities, NewModelProfile, ProviderKind,
            catalog::{ModelCatalogStore, Transcriber},
        };

        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let catalog = ModelCatalogStore::from_connection(store.db.clone());
        let settings = crate::config::InitialModelSettings {
            provider_kind: ProviderKind::OpenAiCompatible,
            base_url: reqwest::Url::parse("http://localhost:8080/v1").unwrap(),
            api_key_env: None,
            model: "chat-model".to_owned(),
            context_window: 8_192,
            max_output_tokens: 2_048,
            capabilities: ModelCapabilities::default(),
        };
        catalog.initialize(Some(&settings), now).await.unwrap();
        let eyes = NewModelProfile::new(
            "eyes",
            "default",
            "eyes-model",
            ModelCapabilities {
                vision: true,
                ..ModelCapabilities::default()
            },
            8_192,
            2_048,
        )
        .unwrap();
        catalog.add_model(user.id, &eyes, now).await.unwrap();
        catalog
            .set_vision_model(user.id, Some("eyes"), now)
            .await
            .unwrap();
        catalog
            .set_transcription_model(user.id, Some(("default", "whisper-1")), now)
            .await
            .unwrap();

        let archive = store.export(user.id, now).await.unwrap();
        assert_eq!(archive.settings.vision_model_alias.as_deref(), Some("eyes"));
        assert_eq!(
            archive.settings.transcription_source.as_deref(),
            Some("default")
        );
        assert_eq!(
            archive.settings.transcription_model_id.as_deref(),
            Some("whisper-1")
        );

        catalog.set_vision_model(user.id, None, now).await.unwrap();
        catalog
            .set_transcription_model(user.id, None, now)
            .await
            .unwrap();
        store
            .restore(user.id, &archive, "media-restore", now)
            .await
            .unwrap();
        let restored = catalog.media_models(user.id).await.unwrap();
        assert_eq!(
            restored.vision.map(|profile| profile.alias),
            Some("eyes".to_owned())
        );
        assert!(matches!(
            restored.transcription,
            Some(Transcriber { ref model_id, .. }) if model_id == "whisper-1"
        ));

        let mut elsewhere = archive.clone();
        elsewhere.settings.vision_model_alias = Some("missing".to_owned());
        elsewhere.settings.transcription_source = Some("missing".to_owned());
        store
            .restore(user.id, &elsewhere, "media-restore-elsewhere", now)
            .await
            .unwrap();
        assert_eq!(
            catalog.media_models(user.id).await.unwrap(),
            crate::model::catalog::MediaModels::default()
        );
    }

    #[tokio::test]
    async fn archived_notes_must_cite_archive_messages_and_settle_earlier_notes() {
        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let archive = populated_archive(&store, user.id, now).await;
        let rejected = |edit: fn(&mut Vec<ArchivedProjectNote>)| {
            let mut archive = archive.clone();
            let mut projects = archive.records::<crate::project::archive::Section>();
            edit(&mut projects[0].notes);
            archive.set_records::<crate::project::archive::Section>(projects);
            archive
        };
        for (label, broken) in [
            (
                "unknown source",
                rejected(|notes| notes[0].source_message_id = Uuid::new_v4().to_string()),
            ),
            (
                "settlement that does not fit",
                rejected(|notes| notes[1].settlement = Some("superseded".to_owned())),
            ),
            ("settles a later note", rejected(|notes| notes.swap(0, 1))),
            (
                "suggestion that settles",
                rejected(|notes| notes[1].kind = "suggestion".to_owned()),
            ),
        ] {
            assert!(
                matches!(
                    store.restore(user.id, &broken, label, now).await,
                    Err(UserDataError::InvalidArchive("project note"))
                ),
                "{label}"
            );
        }

        // Notes from the same second are exported with the settled note first.
        let notes = &archive.records::<crate::project::archive::Section>()[0].notes;
        let ordered = settled_before_settling(vec![
            ArchivedProjectNote {
                settles_note_id: Some("a".to_owned()),
                ..notes[1].clone()
            },
            ArchivedProjectNote {
                archive_id: "a".to_owned(),
                ..notes[0].clone()
            },
        ]);
        assert_eq!(ordered[0].archive_id, "a");
    }

    #[tokio::test]
    async fn an_archive_must_hold_exactly_the_known_sections() {
        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let archive = store.export(user.id, now).await.unwrap();

        let mut unknown = archive.clone();
        unknown
            .sections
            .insert("gadgets".to_owned(), serde_json::json!([]));
        let mut missing = archive;
        missing.sections.remove("todos");

        for (broken, key) in [(unknown, "unknown"), (missing, "missing")] {
            assert!(
                matches!(
                    store.restore(user.id, &broken, key, now).await,
                    Err(UserDataError::InvalidArchive(_))
                ),
                "{key} section"
            );
        }
    }

    #[tokio::test]
    async fn restore_retry_is_idempotent_and_conflicts_on_different_archive() {
        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let archive = populated_archive(&store, user.id, now).await;
        store
            .restore(user.id, &archive, "retry-key", now)
            .await
            .unwrap();
        let first = store.export(user.id, now).await.unwrap();

        let replay = store
            .restore(user.id, &archive, "retry-key", now + TimeDelta::seconds(1))
            .await
            .unwrap();
        let second = store.export(user.id, now).await.unwrap();
        assert_eq!(replay.count("conversations"), 1);
        assert_eq!(
            first.records::<crate::conversation::archive::Section>()[0].archive_id,
            second.records::<crate::conversation::archive::Section>()[0].archive_id
        );

        let mut changed = archive;
        let mut todos = changed.records::<crate::todo::archive::Section>();
        todos[0].title = "different todo".to_owned();
        changed.set_records::<crate::todo::archive::Section>(todos);
        let error = store
            .restore(user.id, &changed, "retry-key", now)
            .await
            .unwrap_err();
        assert!(matches!(error, UserDataError::IdempotencyConflict));
    }

    #[tokio::test]
    async fn restore_rolls_back_replacement_when_a_constraint_fails() {
        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let archive = populated_archive(&store, user.id, now).await;
        store
            .restore(user.id, &archive, "valid", now)
            .await
            .unwrap();
        let mut before = store.export(user.id, now).await.unwrap();

        let mut invalid = archive;
        let mut memories = invalid.records::<crate::memory::archive::Section>();
        memories.push(ArchivedMemory {
            archive_id: Uuid::new_v4().to_string(),
            current_origin: "explicit".to_owned(),
            created_origin: "explicit".to_owned(),
            category: "other".to_owned(),
            content: "private memory".to_owned(),
            lifecycle_status: "active".to_owned(),
            confidence_millis: None,
            extractor_version: None,
            extractor_model_alias: None,
            superseded_by_memory_id: None,
            expires_at_unix: None,
            created_at_unix: now.timestamp(),
            updated_at_unix: now.timestamp(),
            source_conversation_id: None,
            source_message_id: None,
        });
        invalid.set_records::<crate::memory::archive::Section>(memories);
        let error = store
            .restore(user.id, &invalid, "invalid", now)
            .await
            .unwrap_err();
        assert!(matches!(error, UserDataError::Database(_)));

        let mut after = store.export(user.id, now).await.unwrap();
        before.exported_at_unix = 0;
        after.exported_at_unix = 0;
        assert_eq!(
            serde_json::to_value(before).unwrap(),
            serde_json::to_value(after).unwrap()
        );
    }

    #[tokio::test]
    async fn account_deletion_removes_every_owner_scoped_row() {
        let (_directory, store, admin) = test_store().await;
        let identities = IdentityStore::from_connection(store.db.clone());
        let now = timestamp();
        let invite = identities.create_invite(admin.id, now).await.unwrap();
        let member = identities
            .redeem_invite(
                &Principal::new(
                    Transport::telegram(),
                    ExternalId::new("deleting-member").unwrap(),
                ),
                &invite.token,
                chrono_tz::UTC,
                now,
            )
            .await
            .unwrap();
        let archive = populated_archive(&store, member.id, now).await;
        store
            .restore(member.id, &archive, "member-restore", now)
            .await
            .unwrap();
        let reminders = ReminderStore::from_connection(store.db.clone());
        let reminder = reminders
            .list(member.id, ReminderListFilter::Active, 10)
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        reminders
            .snooze(
                member.id,
                reminder.id,
                now + TimeDelta::hours(2),
                "private-snooze-operation-key",
                now,
            )
            .await
            .unwrap();
        let receipt_count: i64 = store
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT COUNT(*) AS count FROM reminder_snooze_receipts WHERE user_id = ?",
                [member.id.as_i64().into()],
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get("", "count")
            .unwrap();
        assert_eq!(receipt_count, 1);
        let portable = serde_json::to_string(&store.export(member.id, now).await.unwrap()).unwrap();
        assert!(!portable.contains("private-snooze-operation-key"));
        assert!(!portable.contains("reminder_snooze_receipts"));

        identities.delete_account(member.id).await.unwrap();

        let tables = store
            .db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'"
                    .to_owned(),
            ))
            .await
            .unwrap();
        for table in tables {
            let name = table.try_get::<String>("", "name").unwrap();
            let columns = store
                .db
                .query_all_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    format!("PRAGMA table_info(\"{}\")", name.replace('"', "\"\"")),
                ))
                .await
                .unwrap();
            if !columns
                .iter()
                .any(|column| column.try_get::<String>("", "name").unwrap() == "user_id")
            {
                continue;
            }
            let row = store
                .db
                .query_one_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    format!(
                        "SELECT COUNT(*) AS count FROM \"{}\" WHERE user_id = ?",
                        name.replace('"', "\"\"")
                    ),
                    [member.id.as_i64().into()],
                ))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.try_get::<i64>("", "count").unwrap(), 0, "{name}");
        }
        assert!(
            identities
                .resolve_principal(&member.principal)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn last_active_administrator_cannot_delete_account() {
        let (_directory, store, admin) = test_store().await;
        let identities = IdentityStore::from_connection(store.db.clone());

        let error = identities.delete_account(admin.id).await.unwrap_err();

        assert!(matches!(
            error,
            crate::identity::IdentityError::LastAdministrator
        ));
        assert!(
            identities
                .resolve_principal(&admin.principal)
                .await
                .unwrap()
                .is_some()
        );
    }

    async fn test_store() -> (tempfile::TempDir, UserDataStore, crate::identity::User) {
        let directory = crate::test_folders::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let identities = IdentityStore::new(pool.clone());
        let principal = Principal::new(
            Transport::telegram(),
            ExternalId::new("user-data-owner").unwrap(),
        );
        let user = identities
            .bootstrap_admin(&principal, chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        (directory, UserDataStore::new(pool), user)
    }

    async fn populated_archive(
        store: &UserDataStore,
        user_id: crate::identity::UserId,
        now: chrono::DateTime<Utc>,
    ) -> super::UserDataArchive {
        let mut archive = store.export(user_id, now).await.unwrap();
        archive.schema = ARCHIVE_SCHEMA.to_owned();
        let mut conversations = archive.records::<crate::conversation::archive::Section>();
        let mut memories = archive.records::<crate::memory::archive::Section>();
        let mut reminders = archive.records::<crate::reminder::archive::Section>();
        let mut follow_ups = archive.records::<crate::follow_up::archive::Section>();
        let mut todos = archive.records::<crate::todo::archive::Section>();
        let mut automations = archive.records::<crate::automation::archive::Section>();
        let mut projects = archive.records::<crate::project::archive::Section>();
        let mut skills = archive.records::<crate::skill::archive::Section>();
        let mut calendar_sources = archive.records::<crate::calendar::archive::Section>();
        let conversation_id = Uuid::new_v4().to_string();
        let user_message_id = Uuid::new_v4().to_string();
        let assistant_message_id = Uuid::new_v4().to_string();
        conversations.push(ArchivedConversation {
            archive_id: conversation_id.clone(),
            status: "active".to_owned(),
            created_at_unix: now.timestamp(),
            updated_at_unix: now.timestamp(),
            summary: Some(ArchivedSummary {
                version: 1,
                through_sequence: 2,
                content: "private summary".to_owned(),
                model_alias: "summary".to_owned(),
                requested_model_id: "provider/summary".to_owned(),
                created_at_unix: now.timestamp(),
                updated_at_unix: now.timestamp(),
            }),
            messages: vec![
                ArchivedMessage {
                    archive_id: user_message_id.clone(),
                    sequence: 1,
                    role: "user".to_owned(),
                    content: "private question".to_owned(),
                    reply_to_message_id: None,
                    created_at_unix: now.timestamp(),
                },
                ArchivedMessage {
                    archive_id: assistant_message_id.clone(),
                    sequence: 2,
                    role: "assistant".to_owned(),
                    content: "private answer".to_owned(),
                    reply_to_message_id: Some(user_message_id.clone()),
                    created_at_unix: now.timestamp(),
                },
            ],
        });
        let memory_id = Uuid::new_v4().to_string();
        memories.push(ArchivedMemory {
            archive_id: memory_id.clone(),
            current_origin: "explicit".to_owned(),
            created_origin: "explicit".to_owned(),
            category: "other".to_owned(),
            content: "private memory".to_owned(),
            lifecycle_status: "active".to_owned(),
            confidence_millis: None,
            extractor_version: None,
            extractor_model_alias: None,
            superseded_by_memory_id: None,
            expires_at_unix: None,
            created_at_unix: now.timestamp(),
            updated_at_unix: now.timestamp(),
            source_conversation_id: None,
            source_message_id: None,
        });
        let reminder_id = Uuid::new_v4().to_string();
        reminders.push(ArchivedReminder {
            archive_id: reminder_id.clone(),
            delivery_transport: "telegram".to_owned(),
            content: "private reminder".to_owned(),
            due_at_unix: (now + TimeDelta::hours(1)).timestamp(),
            status: "pending".to_owned(),
            created_at_unix: now.timestamp(),
            delivered_at_unix: None,
            failed_at_unix: None,
            cancelled_at_unix: None,
        });
        follow_ups.push(crate::follow_up::archive::ArchivedFollowUp {
            archive_id: Uuid::new_v4().to_string(),
            topic: "private interview".to_owned(),
            note: "private note".to_owned(),
            check_in_at_unix: (now + TimeDelta::hours(30)).timestamp(),
            status: "scheduled".to_owned(),
            created_at_unix: now.timestamp(),
            settled_at_unix: None,
        });
        follow_ups.push(crate::follow_up::archive::ArchivedFollowUp {
            archive_id: Uuid::new_v4().to_string(),
            topic: "private exam".to_owned(),
            note: "private note".to_owned(),
            check_in_at_unix: (now + TimeDelta::hours(1)).timestamp(),
            status: "cancelled".to_owned(),
            created_at_unix: now.timestamp() + 1,
            settled_at_unix: Some(now.timestamp() + 1),
        });
        let todo_id = Uuid::new_v4().to_string();
        todos.push(ArchivedTodo {
            archive_id: todo_id.clone(),
            title: "private todo".to_owned(),
            notes: Some("private notes".to_owned()),
            status: "open".to_owned(),
            priority: "high".to_owned(),
            due_at_unix: None,
            created_at_unix: now.timestamp(),
            updated_at_unix: now.timestamp(),
            transitions: vec![ArchivedTodoTransition {
                from_status: None,
                to_status: "open".to_owned(),
                changed_at_unix: now.timestamp(),
            }],
            notification_reminder_id: None,
        });
        let routine_id = Uuid::new_v4().to_string();
        automations.push(ArchivedAutomation {
            archive_id: routine_id.clone(),
            kind: "routine".to_owned(),
            revision: 1,
            content: "private automation".to_owned(),
            delivery_transport: "telegram".to_owned(),
            timezone: "UTC".to_owned(),
            recurrence_kind: "daily".to_owned(),
            local_time: "09:00:00".to_owned(),
            weekdays_mask: 127,
            status: "paused".to_owned(),
            next_local_date: None,
            next_run_at_unix: None,
            attention_local_date: None,
            attention_reason: None,
            created_at_unix: now.timestamp(),
            updated_at_unix: now.timestamp(),
            paused_at_unix: Some(now.timestamp()),
            cancelled_at_unix: None,
            agent_model_alias: Some("companion".to_owned()),
            agent_action_policy: Some("external_write".to_owned()),
            agent_action_scope: Some("todos,reminders".to_owned()),
            agent_skill_name: Some("compare-listing".to_owned()),
            agent_skill_revision: Some(3),
        });
        let suggestion_id = Uuid::new_v4().to_string();
        projects.push(ArchivedProject {
            archive_id: Uuid::new_v4().to_string(),
            revision: 5,
            name: "private project".to_owned(),
            status: "active".to_owned(),
            created_at_unix: now.timestamp(),
            updated_at_unix: now.timestamp(),
            archived_at_unix: None,
            todo_ids: vec![todo_id],
            reminder_ids: vec![reminder_id],
            memory_ids: vec![memory_id],
            routine_ids: vec![routine_id],
            conversation_ids: vec![conversation_id],
            notes: vec![
                ArchivedProjectNote {
                    archive_id: suggestion_id.clone(),
                    kind: "suggestion".to_owned(),
                    content: "Add Pine St to the shortlist.".to_owned(),
                    source_message_id: assistant_message_id,
                    settles_note_id: None,
                    settlement: None,
                    created_at_unix: now.timestamp(),
                },
                ArchivedProjectNote {
                    archive_id: Uuid::new_v4().to_string(),
                    kind: "decision".to_owned(),
                    content: "Shortlist is Elm and Oak, not Pine.".to_owned(),
                    source_message_id: user_message_id,
                    settles_note_id: Some(suggestion_id),
                    settlement: Some("rejected".to_owned()),
                    created_at_unix: now.timestamp(),
                },
            ],
        });
        skills.push(ArchivedSkill {
            name: "compare-listing".to_owned(),
            created_at_unix: now.timestamp(),
            updated_at_unix: now.timestamp(),
            revisions: [
                (1, "Compare rent.", None),
                (2, "Compare rent and fees.", None),
                (3, "Compare rent.", Some(1)),
            ]
            .into_iter()
            .map(
                |(revision, instructions, restored_from)| ArchivedSkillRevision {
                    revision,
                    description: "Compare a rental listing".to_owned(),
                    instructions: instructions.to_owned(),
                    restored_from,
                    created_at_unix: now.timestamp(),
                },
            )
            .collect(),
        });
        let companion = [
            (1, Some("Juno"), crate::companion::Source::Owner, None),
            (2, Some("Vega"), crate::companion::Source::Companion, None),
            (3, Some("Juno"), crate::companion::Source::Owner, Some(1)),
        ]
        .into_iter()
        .map(|(revision, name, source, restored_from)| {
            crate::companion::archive::ArchivedSelfRevision {
                revision,
                fields: crate::companion::SelfFields {
                    name: name.map(str::to_owned),
                    about_you: Some("Training for a marathon.".to_owned()),
                    ..crate::companion::SelfFields::default()
                },
                source,
                restored_from,
                created_at_unix: now.timestamp(),
            }
        })
        .collect();
        calendar_sources.push(ArchivedCalendarSource {
            archive_id: Uuid::new_v4().to_string(),
            revision: 2,
            name: "private calendar".to_owned(),
            source_kind: "file".to_owned(),
            locator: std::env::temp_dir()
                .join("private-calendar.ics")
                .to_string_lossy()
                .into_owned(),
            status: "active".to_owned(),
            created_at_unix: now.timestamp(),
            updated_at_unix: now.timestamp(),
            refreshed_at_unix: Some(now.timestamp()),
            removed_at_unix: None,
            sync_cadence: Some("hourly".to_owned()),
        });
        archive.set_records::<crate::conversation::archive::Section>(conversations);
        archive.set_records::<crate::memory::archive::Section>(memories);
        archive.set_records::<crate::reminder::archive::Section>(reminders);
        archive.set_records::<crate::follow_up::archive::Section>(follow_ups);
        archive.set_records::<crate::todo::archive::Section>(todos);
        archive.set_records::<crate::automation::archive::Section>(automations);
        archive.set_records::<crate::project::archive::Section>(projects);
        archive.set_records::<crate::skill::archive::Section>(skills);
        archive.set_records::<crate::companion::archive::Section>(companion);
        archive.set_records::<crate::calendar::archive::Section>(calendar_sources);
        archive
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 23, 12, 0, 0)
            .single()
            .unwrap()
    }
}
