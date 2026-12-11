//! Portable user data archives: the envelope, the export and restore transactions, settings,
//! and the checks that span features. Each feature's `archive` module owns its own records.

use std::{collections::HashMap, fmt};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, FromQueryResult, SqliteTransactionMode,
    Statement, TransactionOptions, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    automation::archive::ArchivedAutomation,
    calendar::archive::ArchivedCalendarSource,
    companion::archive::ArchivedSelfRevision,
    conversation::archive::ArchivedConversation,
    follow_up::archive::{ArchivedFollowUp, MAX_SCHEDULED_FOLLOW_UPS},
    identity::UserId,
    memory::archive::ArchivedMemory,
    project::archive::ArchivedProject,
    reminder::archive::ArchivedReminder,
    skill::archive::ArchivedSkill,
    todo::archive::ArchivedTodo,
};

pub(crate) const ARCHIVE_SCHEMA: &str = "assistant-maxxing.user-data.v7";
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
                proactive.enabled AS proactive_enabled,
                proactive.quiet_start_local, proactive.quiet_end_local,
                proactive.daily_limit, proactive.snoozed_until_unix,
                proactive.delivery_transport AS proactive_delivery_transport
            FROM user_settings AS settings
            JOIN users ON users.id = settings.user_id AND users.status = 'active'
            LEFT JOIN model_profiles AS profiles ON profiles.id = settings.selected_model_profile_id
            JOIN proactive_settings AS proactive ON proactive.user_id = settings.user_id
            WHERE settings.user_id = ?
            "#,
            [user_id.into()],
        ))
        .one(&transaction)
        .await?
        .ok_or(UserDataError::NotFound)?;

        let conversations = crate::conversation::archive::export(&transaction, user_id).await?;
        let memories = crate::memory::archive::export(&transaction, user_id).await?;
        let reminders = crate::reminder::archive::export(&transaction, user_id).await?;
        let follow_ups = crate::follow_up::archive::export(&transaction, user_id).await?;
        let todos = crate::todo::archive::export(&transaction, user_id).await?;
        let automations = crate::automation::archive::export(&transaction, user_id).await?;
        let projects = crate::project::archive::export(&transaction, user_id).await?;
        let calendar_sources = crate::calendar::archive::export(&transaction, user_id).await?;
        let skills = crate::skill::archive::export(&transaction, user_id).await?;
        let companion = crate::companion::archive::export(&transaction, user_id).await?;
        let moments = crate::moment::archive::export(&transaction, user_id).await?;
        let moods = crate::mood::archive::export(&transaction, user_id).await?;
        transaction.commit().await?;

        let archive = UserDataArchive {
            schema: ARCHIVE_SCHEMA.to_owned(),
            exported_at_unix: now.timestamp(),
            settings: ArchivedSettings::from(settings),
            conversations,
            memories,
            reminders,
            follow_ups,
            todos,
            automations,
            projects,
            skills,
            calendar_sources,
            companion,
            moments,
            moods,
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
                SELECT archive_sha256, conversation_count, memory_count, reminder_count,
                    todo_count, automation_count, project_count, skill_count,
                    calendar_source_count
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
        let selected_model_id =
            if let Some(alias) = archive.settings.selected_model_alias.as_deref() {
                ScalarI64::find_by_statement(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT id AS value FROM model_profiles WHERE alias = ? AND enabled = 1",
                    [alias.into()],
                ))
                .one(&transaction)
                .await?
                .map(|row| row.value)
            } else {
                None
            };
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE user_settings SET timezone = ?, selected_model_profile_id = ?,
                memory_inference_enabled = ?, memory_inference_changed_at_unix = ?,
                companion_profile = ?, low_energy_until_unix = ?, updated_at_unix = ?
            WHERE user_id = ?
            "#,
                [
                    timezone.name().into(),
                    selected_model_id.into(),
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

        let archive_instance = Uuid::new_v4().to_string();
        let (conversation_map, message_map) = crate::conversation::archive::restore(
            &transaction,
            user_id_value,
            archive,
            &archive_instance,
            timezone,
        )
        .await?;
        let memory_map = crate::memory::archive::restore(
            &transaction,
            user_id_value,
            &archive.memories,
            &conversation_map,
            &message_map,
        )
        .await?;
        let reminder_map = crate::reminder::archive::restore(
            &transaction,
            user_id_value,
            &archive.reminders,
            &delivery_targets,
            &archive_instance,
        )
        .await?;
        crate::follow_up::archive::restore(
            &transaction,
            user_id_value,
            &archive.follow_ups,
            &archive_instance,
        )
        .await?;
        crate::moment::archive::restore(
            &transaction,
            user_id_value,
            &archive.moments,
            &archive_instance,
        )
        .await?;
        crate::mood::archive::restore(
            &transaction,
            user_id_value,
            &archive.moods,
            &archive_instance,
        )
        .await?;
        let todo_map = crate::todo::archive::restore(
            &transaction,
            user_id_value,
            &archive.todos,
            &reminder_map,
        )
        .await?;
        let automation_map = crate::automation::archive::restore(
            &transaction,
            user_id_value,
            &archive.automations,
            &delivery_targets,
        )
        .await?;
        crate::project::archive::restore(
            &transaction,
            user_id_value,
            &archive.projects,
            &todo_map,
            &reminder_map,
            &memory_map,
            &automation_map,
            &conversation_map,
            &message_map,
        )
        .await?;
        crate::skill::archive::restore(&transaction, user_id_value, &archive.skills).await?;
        crate::companion::archive::restore(&transaction, user_id_value, &archive.companion).await?;
        crate::calendar::archive::restore(&transaction, user_id_value, &archive.calendar_sources)
            .await?;
        restore_proactive(
            &transaction,
            user_id_value,
            &archive.settings,
            &delivery_targets,
            now,
        )
        .await?;
        let summary = RestoreSummary {
            conversations: archive.conversations.len(),
            memories: archive.memories.len(),
            reminders: archive.reminders.len(),
            todos: archive.todos.len(),
            automations: archive.automations.len(),
            projects: archive.projects.len(),
            skills: archive.skills.len(),
            calendar_sources: archive.calendar_sources.len(),
        };
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            INSERT INTO user_data_restore_receipts (
                user_id, idempotency_key_sha256, archive_sha256, conversation_count,
                memory_count, reminder_count, todo_count, automation_count, project_count,
                skill_count, calendar_source_count, restored_at_unix
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
                [
                    user_id_value.into(),
                    idempotency_key_sha256.into(),
                    archive_sha256.into(),
                    count_value(summary.conversations)?,
                    count_value(summary.memories)?,
                    count_value(summary.reminders)?,
                    count_value(summary.todos)?,
                    count_value(summary.automations)?,
                    count_value(summary.projects)?,
                    count_value(summary.skills)?,
                    count_value(summary.calendar_sources)?,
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
    pub(crate) conversations: Vec<ArchivedConversation>,
    pub(crate) memories: Vec<ArchivedMemory>,
    pub(crate) reminders: Vec<ArchivedReminder>,
    pub(crate) follow_ups: Vec<ArchivedFollowUp>,
    pub(crate) todos: Vec<ArchivedTodo>,
    pub(crate) automations: Vec<ArchivedAutomation>,
    pub(crate) projects: Vec<ArchivedProject>,
    pub(crate) skills: Vec<ArchivedSkill>,
    pub(crate) calendar_sources: Vec<ArchivedCalendarSource>,
    /// Every revision of the companion's self, oldest first.
    pub(crate) companion: Vec<ArchivedSelfRevision>,
    pub(crate) moments: Vec<crate::moment::archive::ArchivedMoment>,
    pub(crate) moods: Vec<crate::mood::archive::ArchivedMoodEntry>,
}

impl fmt::Debug for UserDataArchive {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UserDataArchive")
            .field("schema", &self.schema)
            .field("exported_at_unix", &self.exported_at_unix)
            .field("conversation_count", &self.conversations.len())
            .field("memory_count", &self.memories.len())
            .field("reminder_count", &self.reminders.len())
            .field("follow_up_count", &self.follow_ups.len())
            .field("todo_count", &self.todos.len())
            .field("automation_count", &self.automations.len())
            .field("project_count", &self.projects.len())
            .field("skill_count", &self.skills.len())
            .field("calendar_source_count", &self.calendar_sources.len())
            .field("companion_revision_count", &self.companion.len())
            .field("moment_count", &self.moments.len())
            .field("mood_count", &self.moods.len())
            .finish()
    }
}

impl UserDataArchive {
    fn validate(&self) -> Result<(), UserDataError> {
        if self.schema != ARCHIVE_SCHEMA {
            return Err(UserDataError::UnsupportedSchema);
        }
        for count in [
            self.conversations.len(),
            self.memories.len(),
            self.reminders.len(),
            self.follow_ups.len(),
            self.todos.len(),
            self.automations.len(),
            self.projects.len(),
            self.calendar_sources.len(),
            self.companion.len(),
            self.moments.len(),
            self.moods.len(),
        ] {
            if count > MAX_RECORDS_PER_SECTION {
                return Err(UserDataError::ArchiveTooLarge);
            }
        }
        if u64::try_from(self.skills.len()).unwrap_or(u64::MAX) > crate::skill::MAX_SKILLS_PER_USER
        {
            return Err(UserDataError::ArchiveTooLarge);
        }
        crate::companion::archive::validate(&self.companion)?;
        let mut skill_names = std::collections::HashSet::new();
        for skill in &self.skills {
            skill.validate()?;
            if !skill_names.insert(skill.name.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate skill"));
            }
        }
        let active = self
            .conversations
            .iter()
            .filter(|conversation| conversation.status == "active")
            .count();
        if active > 1 {
            return Err(UserDataError::InvalidArchive("active conversations"));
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
        let mut conversation_ids = std::collections::HashSet::new();
        let mut message_ids = std::collections::HashSet::new();
        let mut message_conversations = HashMap::new();
        for conversation in &self.conversations {
            conversation.validate()?;
            if !conversation_ids.insert(conversation.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate conversation"));
            }
            for message in &conversation.messages {
                if !message_ids.insert(message.archive_id.as_str()) {
                    return Err(UserDataError::InvalidArchive("duplicate message"));
                }
                message_conversations.insert(
                    message.archive_id.as_str(),
                    conversation.archive_id.as_str(),
                );
            }
        }
        let mut memory_ids = std::collections::HashSet::new();
        for memory in &self.memories {
            memory.validate()?;
            if !memory_ids.insert(memory.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate memory"));
            }
            if let (Some(conversation_id), Some(message_id)) = (
                memory.source_conversation_id.as_deref(),
                memory.source_message_id.as_deref(),
            ) && (!conversation_ids.contains(conversation_id)
                || message_conversations.get(message_id).copied() != Some(conversation_id))
            {
                return Err(UserDataError::InvalidArchive("memory source"));
            }
        }
        for memory in &self.memories {
            if memory
                .superseded_by_memory_id
                .as_deref()
                .is_some_and(|id| !memory_ids.contains(id))
            {
                return Err(UserDataError::InvalidArchive("memory supersession"));
            }
        }
        let mut moment_ids = std::collections::HashSet::new();
        for moment in &self.moments {
            moment.validate()?;
            if !moment_ids.insert(moment.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate moment"));
            }
        }
        if self.moments.len() > crate::moment::MAX_MOMENTS {
            return Err(UserDataError::InvalidArchive("moments"));
        }
        let mut mood_ids = std::collections::HashSet::new();
        for entry in &self.moods {
            entry.validate()?;
            if !mood_ids.insert(entry.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate mood entry"));
            }
        }
        let mut follow_up_ids = std::collections::HashSet::new();
        for follow_up in &self.follow_ups {
            follow_up.validate()?;
            if !follow_up_ids.insert(follow_up.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate follow-up"));
            }
        }
        if self
            .follow_ups
            .iter()
            .filter(|follow_up| follow_up.status == "scheduled")
            .count()
            > MAX_SCHEDULED_FOLLOW_UPS
        {
            return Err(UserDataError::InvalidArchive("scheduled follow-ups"));
        }
        let mut reminder_ids = std::collections::HashSet::new();
        let mut reminders_by_id = HashMap::new();
        for reminder in &self.reminders {
            reminder.validate()?;
            if !reminder_ids.insert(reminder.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate reminder"));
            }
            reminders_by_id.insert(reminder.archive_id.as_str(), reminder);
        }
        let mut todo_ids = std::collections::HashSet::new();
        for todo in &self.todos {
            todo.validate()?;
            if !todo_ids.insert(todo.archive_id.as_str())
                || todo
                    .notification_reminder_id
                    .as_deref()
                    .is_some_and(|id| !reminder_ids.contains(id))
            {
                return Err(UserDataError::InvalidArchive("todo relationship"));
            }
            if let Some(reminder_id) = todo.notification_reminder_id.as_deref() {
                let reminder = reminders_by_id
                    .get(reminder_id)
                    .expect("validated reminder relationship exists");
                if todo.status != "open"
                    || todo.due_at_unix != Some(reminder.due_at_unix)
                    || reminder.status != "pending"
                {
                    return Err(UserDataError::InvalidArchive("todo notification"));
                }
            }
        }
        let mut automation_ids = std::collections::HashSet::new();
        let mut today_delivery_count = 0;
        for automation in &self.automations {
            automation.validate()?;
            if automation.kind == "today" {
                today_delivery_count += 1;
            }
            if !automation_ids.insert(automation.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate automation"));
            }
        }
        if today_delivery_count > 1 {
            return Err(UserDataError::InvalidArchive("today delivery count"));
        }
        let routine_ids = self
            .automations
            .iter()
            .filter(|automation| automation.kind == "routine")
            .map(|automation| automation.archive_id.as_str())
            .collect::<std::collections::HashSet<_>>();
        let mut project_ids = std::collections::HashSet::new();
        let mut attached_todos = std::collections::HashSet::new();
        let mut attached_reminders = std::collections::HashSet::new();
        let mut attached_memories = std::collections::HashSet::new();
        let mut attached_routines = std::collections::HashSet::new();
        let mut attached_conversations = std::collections::HashSet::new();
        for project in &self.projects {
            project.validate()?;
            project.validate_notes(&message_ids)?;
            if !project_ids.insert(project.archive_id.as_str())
                || !project
                    .todo_ids
                    .iter()
                    .all(|id| todo_ids.contains(id.as_str()) && attached_todos.insert(id.as_str()))
                || !project.reminder_ids.iter().all(|id| {
                    reminder_ids.contains(id.as_str()) && attached_reminders.insert(id.as_str())
                })
                || !project.memory_ids.iter().all(|id| {
                    memory_ids.contains(id.as_str()) && attached_memories.insert(id.as_str())
                })
                || !project.routine_ids.iter().all(|id| {
                    routine_ids.contains(id.as_str()) && attached_routines.insert(id.as_str())
                })
                || !project.conversation_ids.iter().all(|id| {
                    conversation_ids.contains(id.as_str())
                        && attached_conversations.insert(id.as_str())
                })
            {
                return Err(UserDataError::InvalidArchive("project relationship"));
            }
        }
        let mut calendar_source_ids = std::collections::HashSet::new();
        let mut active_calendar_sources = 0;
        for source in &self.calendar_sources {
            source.validate()?;
            active_calendar_sources += usize::from(source.status == "active");
            if !calendar_source_ids.insert(source.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate calendar source"));
            }
        }
        if active_calendar_sources > crate::calendar::MAX_CALENDAR_SOURCES as usize {
            return Err(UserDataError::InvalidArchive("calendar source count"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RestoreSummary {
    pub(crate) conversations: usize,
    pub(crate) memories: usize,
    pub(crate) reminders: usize,
    pub(crate) todos: usize,
    pub(crate) automations: usize,
    pub(crate) projects: usize,
    pub(crate) skills: usize,
    pub(crate) calendar_sources: usize,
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

fn count_value(value: usize) -> Result<sea_orm::Value, UserDataError> {
    i64::try_from(value)
        .map(Into::into)
        .map_err(|_| UserDataError::ArchiveTooLarge)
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

#[derive(FromQueryResult)]
struct RestoreReceiptRow {
    archive_sha256: String,
    conversation_count: i64,
    memory_count: i64,
    reminder_count: i64,
    todo_count: i64,
    automation_count: i64,
    project_count: i64,
    skill_count: i64,
    calendar_source_count: i64,
}

impl TryFrom<RestoreReceiptRow> for RestoreSummary {
    type Error = UserDataError;

    fn try_from(row: RestoreReceiptRow) -> Result<Self, Self::Error> {
        Ok(Self {
            conversations: usize::try_from(row.conversation_count)
                .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?,
            memories: usize::try_from(row.memory_count)
                .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?,
            reminders: usize::try_from(row.reminder_count)
                .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?,
            todos: usize::try_from(row.todo_count)
                .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?,
            automations: usize::try_from(row.automation_count)
                .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?,
            projects: usize::try_from(row.project_count)
                .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?,
            skills: usize::try_from(row.skill_count)
                .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?,
            calendar_sources: usize::try_from(row.calendar_source_count)
                .map_err(|_| UserDataError::InvalidArchive("restore receipt"))?,
        })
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
    for table in [
        crate::companion::archive::TABLE,
        crate::moment::archive::TABLE,
        crate::mood::archive::TABLE,
        crate::skill::archive::TABLE,
        crate::calendar::archive::TABLE,
        crate::project::archive::TABLE,
        crate::automation::archive::TABLE,
        crate::todo::archive::TABLE,
        crate::reminder::archive::TABLE,
        crate::follow_up::archive::TABLE,
        crate::conversation::archive::TABLE,
        crate::memory::archive::TABLE,
    ] {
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

        assert_eq!(summary.conversations, 1);
        assert_eq!(summary.memories, 1);
        assert_eq!(summary.reminders, 1);
        assert_eq!(summary.todos, 1);
        assert_eq!(summary.automations, 1);
        assert_eq!(summary.projects, 1);
        assert_eq!(summary.calendar_sources, 1);
        assert_eq!(exported.conversations.len(), 1);
        assert_eq!(exported.conversations[0].messages.len(), 2);
        assert_eq!(
            exported.conversations[0].messages[0].content,
            "private question"
        );
        assert_eq!(
            exported.conversations[0].messages[1].content,
            "private answer"
        );
        assert_eq!(exported.memories[0].content, "private memory");
        assert_eq!(exported.reminders[0].content, "private reminder");
        let follow_ups = exported
            .follow_ups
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
        assert_eq!(exported.todos[0].title, "private todo");
        assert_eq!(exported.automations[0].content, "private automation");
        assert_eq!(exported.automations[0].kind, "routine");
        assert_eq!(exported.projects.len(), 1);
        assert_eq!(exported.projects[0].name, "private project");
        assert_eq!(exported.projects[0].todo_ids.len(), 1);
        assert_eq!(exported.projects[0].reminder_ids.len(), 1);
        assert_eq!(exported.projects[0].memory_ids.len(), 1);
        // The restored memory is still limited to its project.
        let restored_memory = crate::memory::store::MemoryStore::from_connection(store.db.clone())
            .show(user.id, exported.projects[0].memory_ids[0].parse().unwrap())
            .await
            .unwrap();
        assert_eq!(
            restored_memory.project.map(|project| project.name),
            Some("private project".to_owned())
        );
        assert_eq!(exported.projects[0].routine_ids.len(), 1);
        assert_eq!(
            exported.projects[0].conversation_ids,
            [exported.conversations[0].archive_id.clone()]
        );
        // Notes keep their source messages and the link from the decision to the suggestion.
        let notes = &exported.projects[0].notes;
        assert_eq!(notes.len(), 2);
        let messages = &exported.conversations[0].messages;
        assert_eq!(notes[0].kind, "suggestion");
        assert_eq!(notes[0].source_message_id, messages[1].archive_id);
        assert_eq!(notes[1].source_message_id, messages[0].archive_id);
        assert_eq!(
            notes[1].settles_note_id.as_ref(),
            Some(&notes[0].archive_id)
        );
        assert_eq!(notes[1].settlement.as_deref(), Some("rejected"));
        assert_eq!(exported.calendar_sources.len(), 1);
        assert_eq!(exported.calendar_sources[0].name, "private calendar");
        assert_eq!(summary.skills, 1);
        let skill = &exported.skills[0];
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
            exported
                .companion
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
            exported.automations[0].agent_model_alias.as_deref(),
            Some("companion")
        );
        assert_eq!(
            exported.automations[0].agent_action_policy.as_deref(),
            Some("external_write")
        );
        assert_eq!(
            exported.automations[0].agent_action_scope.as_deref(),
            Some("todos,reminders")
        );
        assert_eq!(
            (
                exported.automations[0].agent_skill_name.as_deref(),
                exported.automations[0].agent_skill_revision
            ),
            (Some("compare-listing"), Some(3))
        );
    }

    #[tokio::test]
    async fn today_delivery_round_trips_as_portable_user_state() {
        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let mut archive = populated_archive(&store, user.id, now).await;
        let automation = &mut archive.automations[0];
        automation.kind = "today".to_owned();
        automation.agent_model_alias = None;
        automation.agent_action_policy = None;
        automation.agent_action_scope = None;
        automation.agent_skill_name = None;
        automation.agent_skill_revision = None;
        archive.projects[0].routine_ids.clear();

        store
            .restore(user.id, &archive, "today-restore", now)
            .await
            .expect("today delivery should restore");
        let exported = store.export(user.id, now).await.unwrap();

        assert_eq!(exported.automations.len(), 1);
        assert_eq!(exported.automations[0].kind, "today");
    }

    #[tokio::test]
    async fn archived_notes_must_cite_archive_messages_and_settle_earlier_notes() {
        let (_directory, store, user) = test_store().await;
        let now = timestamp();
        let archive = populated_archive(&store, user.id, now).await;
        let rejected = |edit: fn(&mut Vec<ArchivedProjectNote>)| {
            let mut archive = archive.clone();
            edit(&mut archive.projects[0].notes);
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
        let ordered = settled_before_settling(vec![
            ArchivedProjectNote {
                settles_note_id: Some("a".to_owned()),
                ..archive.projects[0].notes[1].clone()
            },
            ArchivedProjectNote {
                archive_id: "a".to_owned(),
                ..archive.projects[0].notes[0].clone()
            },
        ]);
        assert_eq!(ordered[0].archive_id, "a");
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
        assert_eq!(replay.conversations, 1);
        assert_eq!(
            first.conversations[0].archive_id,
            second.conversations[0].archive_id
        );

        let mut changed = archive;
        changed.todos[0].title = "different todo".to_owned();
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
        invalid.memories.push(ArchivedMemory {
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
        let conversation_id = Uuid::new_v4().to_string();
        let user_message_id = Uuid::new_v4().to_string();
        let assistant_message_id = Uuid::new_v4().to_string();
        archive.conversations.push(ArchivedConversation {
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
        archive.memories.push(ArchivedMemory {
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
        archive.reminders.push(ArchivedReminder {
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
        archive.follow_ups.push(super::ArchivedFollowUp {
            archive_id: Uuid::new_v4().to_string(),
            topic: "private interview".to_owned(),
            note: "private note".to_owned(),
            check_in_at_unix: (now + TimeDelta::hours(30)).timestamp(),
            status: "scheduled".to_owned(),
            created_at_unix: now.timestamp(),
            settled_at_unix: None,
        });
        archive.follow_ups.push(super::ArchivedFollowUp {
            archive_id: Uuid::new_v4().to_string(),
            topic: "private exam".to_owned(),
            note: "private note".to_owned(),
            check_in_at_unix: (now + TimeDelta::hours(1)).timestamp(),
            status: "cancelled".to_owned(),
            created_at_unix: now.timestamp() + 1,
            settled_at_unix: Some(now.timestamp() + 1),
        });
        let todo_id = Uuid::new_v4().to_string();
        archive.todos.push(ArchivedTodo {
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
        archive.automations.push(ArchivedAutomation {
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
        archive.projects.push(ArchivedProject {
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
        archive.skills.push(ArchivedSkill {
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
        archive.companion = [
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
        archive.calendar_sources.push(ArchivedCalendarSource {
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
        archive
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 23, 12, 0, 0)
            .single()
            .unwrap()
    }
}
