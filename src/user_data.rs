use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    FromQueryResult, QueryFilter, QueryOrder, QuerySelect, SqliteTransactionMode, Statement,
    TransactionOptions, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    entity::follow_up as follow_up_entity, identity::UserId,
    project::MAX_PROJECT_RESOURCES_PER_KIND,
};

pub(crate) const ARCHIVE_SCHEMA: &str = "assistant-maxxing.user-data.v6";
pub(crate) const MAX_ARCHIVE_BYTES: usize = 10 * 1024 * 1024;
const MAX_RECORDS_PER_SECTION: usize = 10_000;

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

        let conversation_rows = ConversationRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id, status, created_at_unix, updated_at_unix FROM conversations WHERE user_id = ? ORDER BY created_at_unix, id LIMIT ?",
            [user_id.into(), limit_value()],
        )).all(&transaction).await?;
        ensure_bounded(&conversation_rows)?;
        let mut conversations = Vec::with_capacity(conversation_rows.len());
        for conversation in conversation_rows {
            let messages = PortableMessageRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                SELECT messages.id, messages.sequence, messages.role, messages.content,
                    messages.created_at_unix, invocations.input_message_id AS reply_to_message_id
                FROM messages
                LEFT JOIN model_invocations AS invocations
                    ON invocations.output_message_id = messages.id
                    AND invocations.user_id = messages.user_id
                    AND invocations.conversation_id = messages.conversation_id
                    AND invocations.status = 'succeeded'
                WHERE messages.user_id = ? AND messages.conversation_id = ?
                    AND (messages.role = 'user' OR invocations.id IS NOT NULL)
                ORDER BY messages.sequence
                LIMIT ?
                "#,
                [
                    user_id.into(),
                    conversation.id.clone().into(),
                    limit_value(),
                ],
            ))
            .all(&transaction)
            .await?;
            ensure_bounded(&messages)?;
            let summary = SummaryRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT version, through_sequence, content, model_alias, requested_model_id, created_at_unix, updated_at_unix FROM conversation_summaries WHERE user_id = ? AND conversation_id = ?",
                [user_id.into(), conversation.id.clone().into()],
            )).one(&transaction).await?;
            conversations.push(ArchivedConversation {
                archive_id: conversation.id,
                status: conversation.status,
                created_at_unix: conversation.created_at_unix,
                updated_at_unix: conversation.updated_at_unix,
                summary: summary.map(ArchivedSummary::from),
                messages: messages.into_iter().map(ArchivedMessage::from).collect(),
            });
        }

        let memories = MemoryRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT memories.id AS archive_id, memories.current_origin, memories.created_origin,
                memories.category, memories.content, memories.lifecycle_status,
                memories.confidence_millis, memories.extractor_version,
                memories.extractor_model_alias, memories.superseded_by_memory_id,
                memories.expires_at_unix, memories.created_at_unix, memories.updated_at_unix,
                sources.conversation_id AS source_conversation_id,
                sources.message_id AS source_message_id
            FROM memories
            LEFT JOIN memory_sources AS sources ON sources.memory_id = memories.id
                AND sources.user_id = memories.user_id
            WHERE memories.user_id = ?
            ORDER BY memories.created_at_unix, memories.id
            LIMIT ?
            "#,
            [user_id.into(), limit_value()],
        ))
        .all(&transaction)
        .await?;
        ensure_bounded(&memories)?;

        let reminders = ReminderRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id AS archive_id, delivery_transport, content, due_at_unix, status, created_at_unix, delivered_at_unix, failed_at_unix, cancelled_at_unix FROM reminders WHERE user_id = ? ORDER BY created_at_unix, id LIMIT ?",
            [user_id.into(), limit_value()],
        )).all(&transaction).await?;
        ensure_bounded(&reminders)?;

        let follow_ups = follow_up_entity::Entity::find()
            .filter(follow_up_entity::Column::UserId.eq(user_id))
            .order_by_asc(follow_up_entity::Column::CreatedAtUnix)
            .order_by_asc(follow_up_entity::Column::Id)
            .limit(u64::try_from(MAX_RECORDS_PER_SECTION + 1).unwrap_or(u64::MAX))
            .all(&transaction)
            .await?;
        ensure_bounded(&follow_ups)?;

        let todo_rows = TodoRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id AS archive_id, title, notes, status, priority, due_at_unix, created_at_unix, updated_at_unix FROM todos WHERE user_id = ? ORDER BY created_at_unix, id LIMIT ?",
            [user_id.into(), limit_value()],
        )).all(&transaction).await?;
        ensure_bounded(&todo_rows)?;
        let mut todos = Vec::with_capacity(todo_rows.len());
        for todo in todo_rows {
            let transitions = TodoTransitionRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT from_status, to_status, changed_at_unix FROM todo_status_history WHERE user_id = ? AND todo_id = ? ORDER BY sequence LIMIT ?",
                [user_id.into(), todo.archive_id.clone().into(), limit_value()],
            )).all(&transaction).await?;
            ensure_bounded(&transitions)?;
            let notification_reminder_id = NotificationRow::find_by_statement(
                Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "SELECT reminder_id FROM todo_due_notifications WHERE user_id = ? AND todo_id = ?",
                    [user_id.into(), todo.archive_id.clone().into()],
                ),
            ).one(&transaction).await?.map(|row| row.reminder_id);
            todos.push(ArchivedTodo {
                archive_id: todo.archive_id,
                title: todo.title,
                notes: todo.notes,
                status: todo.status,
                priority: todo.priority,
                due_at_unix: todo.due_at_unix,
                created_at_unix: todo.created_at_unix,
                updated_at_unix: todo.updated_at_unix,
                transitions: transitions
                    .into_iter()
                    .map(ArchivedTodoTransition::from)
                    .collect(),
                notification_reminder_id,
            });
        }

        let automations = AutomationRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT automations.id AS archive_id, revision, content, delivery_transport, timezone,
                recurrence_kind, local_time, weekdays_mask, status, next_local_date,
                next_run_at_unix, attention_local_date, attention_reason,
                automations.created_at_unix, updated_at_unix, paused_at_unix, cancelled_at_unix,
                CASE
                    WHEN today_deliveries.automation_id IS NOT NULL THEN 'today'
                    WHEN agent_routines.automation_id IS NOT NULL THEN 'routine'
                    ELSE 'notification'
                END AS kind,
                agent_routines.model_alias AS agent_model_alias,
                agent_routines.action_policy AS agent_action_policy,
                agent_routines.action_scope AS agent_action_scope,
                agent_routines.skill_name AS agent_skill_name,
                agent_routines.skill_revision AS agent_skill_revision
            FROM automations
            LEFT JOIN agent_routines ON agent_routines.automation_id = automations.id
                AND agent_routines.user_id = automations.user_id
            LEFT JOIN today_deliveries ON today_deliveries.automation_id = automations.id
                AND today_deliveries.user_id = automations.user_id
            WHERE automations.user_id = ?
            ORDER BY automations.created_at_unix, automations.id LIMIT ?
            "#,
            [user_id.into(), limit_value()],
        ))
        .all(&transaction)
        .await?;
        ensure_bounded(&automations)?;
        let project_rows = ProjectRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT id AS archive_id, revision, name, status, created_at_unix, updated_at_unix, archived_at_unix FROM projects WHERE user_id = ? ORDER BY created_at_unix, id LIMIT ?",
            [user_id.into(), limit_value()],
        ))
        .all(&transaction)
        .await?;
        ensure_bounded(&project_rows)?;
        let mut projects = Vec::with_capacity(project_rows.len());
        for project in project_rows {
            projects.push(ArchivedProject {
                todo_ids: project_resource_ids(
                    &transaction,
                    "project_todos",
                    "todo_id",
                    user_id,
                    &project.archive_id,
                )
                .await?,
                reminder_ids: project_resource_ids(
                    &transaction,
                    "project_reminders",
                    "reminder_id",
                    user_id,
                    &project.archive_id,
                )
                .await?,
                memory_ids: project_resource_ids(
                    &transaction,
                    "project_memories",
                    "memory_id",
                    user_id,
                    &project.archive_id,
                )
                .await?,
                routine_ids: project_resource_ids(
                    &transaction,
                    "project_routines",
                    "automation_id",
                    user_id,
                    &project.archive_id,
                )
                .await?,
                conversation_ids: project_resource_ids(
                    &transaction,
                    "project_conversations",
                    "conversation_id",
                    user_id,
                    &project.archive_id,
                )
                .await?,
                notes: project_notes(&transaction, user_id, &project.archive_id).await?,
                archive_id: project.archive_id,
                revision: u64::try_from(project.revision)
                    .map_err(|_| UserDataError::InvalidArchive("project revision"))?,
                name: project.name,
                status: project.status,
                created_at_unix: project.created_at_unix,
                updated_at_unix: project.updated_at_unix,
                archived_at_unix: project.archived_at_unix,
            });
        }
        let calendar_sources =
            CalendarSourceRow::find_by_statement(Statement::from_sql_and_values(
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
            .all(&transaction)
            .await?;
        ensure_bounded(&calendar_sources)?;
        let skills = export_skills(&transaction, user_id).await?;
        transaction.commit().await?;

        let archive = UserDataArchive {
            schema: ARCHIVE_SCHEMA.to_owned(),
            exported_at_unix: now.timestamp(),
            settings: ArchivedSettings::from(settings),
            conversations,
            memories: memories.into_iter().map(ArchivedMemory::from).collect(),
            reminders: reminders.into_iter().map(ArchivedReminder::from).collect(),
            follow_ups: follow_ups.into_iter().map(ArchivedFollowUp::from).collect(),
            todos,
            automations: automations
                .into_iter()
                .map(ArchivedAutomation::from)
                .collect(),
            projects,
            skills,
            calendar_sources: calendar_sources
                .into_iter()
                .map(ArchivedCalendarSource::from)
                .collect(),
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
        let (conversation_map, message_map) = restore_conversations(
            &transaction,
            user_id_value,
            archive,
            &archive_instance,
            timezone,
        )
        .await?;
        let memory_map = restore_memories(
            &transaction,
            user_id_value,
            &archive.memories,
            &conversation_map,
            &message_map,
        )
        .await?;
        let reminder_map = restore_reminders(
            &transaction,
            user_id_value,
            &archive.reminders,
            &delivery_targets,
            &archive_instance,
        )
        .await?;
        restore_follow_ups(
            &transaction,
            user_id_value,
            &archive.follow_ups,
            &archive_instance,
        )
        .await?;
        let todo_map =
            restore_todos(&transaction, user_id_value, &archive.todos, &reminder_map).await?;
        let automation_map = restore_automations(
            &transaction,
            user_id_value,
            &archive.automations,
            &delivery_targets,
        )
        .await?;
        restore_projects(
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
        restore_skills(&transaction, user_id_value, &archive.skills).await?;
        restore_calendar_sources(&transaction, user_id_value, &archive.calendar_sources).await?;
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
        ] {
            if count > MAX_RECORDS_PER_SECTION {
                return Err(UserDataError::ArchiveTooLarge);
            }
        }
        if u64::try_from(self.skills.len()).unwrap_or(u64::MAX) > crate::skill::MAX_SKILLS_PER_USER
        {
            return Err(UserDataError::ArchiveTooLarge);
        }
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

fn limit_value() -> sea_orm::Value {
    i64::try_from(MAX_RECORDS_PER_SECTION + 1)
        .expect("record limit fits i64")
        .into()
}
fn ensure_bounded<T>(rows: &[T]) -> Result<(), UserDataError> {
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

fn hash_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn valid_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max_bytes
        && !value
            .chars()
            .any(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
}

fn valid_local_time(value: &str) -> bool {
    chrono::NaiveTime::parse_from_str(value, "%H:%M:%S").is_ok()
}

fn valid_local_date(value: &str) -> bool {
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

fn valid_transport(value: &str) -> bool {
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedConversation {
    pub(crate) archive_id: String,
    pub(crate) status: String,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) summary: Option<ArchivedSummary>,
    pub(crate) messages: Vec<ArchivedMessage>,
}

impl fmt::Debug for ArchivedConversation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedConversation")
            .field("archive_id", &self.archive_id)
            .field("status", &self.status)
            .field("has_summary", &self.summary.is_some())
            .field("message_count", &self.messages.len())
            .finish()
    }
}

impl ArchivedConversation {
    fn validate(&self) -> Result<(), UserDataError> {
        if Uuid::parse_str(&self.archive_id).is_err()
            || !matches!(self.status.as_str(), "active" | "archived")
            || self.updated_at_unix < self.created_at_unix
            || self.messages.len() > MAX_RECORDS_PER_SECTION
        {
            return Err(UserDataError::InvalidArchive("conversation"));
        }
        let mut last_sequence = 0_u32;
        let mut user_ids = std::collections::HashSet::new();
        for message in &self.messages {
            if message.sequence <= last_sequence
                || Uuid::parse_str(&message.archive_id).is_err()
                || !valid_text(&message.content, 1024 * 1024)
            {
                return Err(UserDataError::InvalidArchive("conversation message"));
            }
            last_sequence = message.sequence;
            match message.role.as_str() {
                "user" if message.reply_to_message_id.is_none() => {
                    user_ids.insert(message.archive_id.as_str());
                }
                "assistant"
                    if message
                        .reply_to_message_id
                        .as_deref()
                        .is_some_and(|id| user_ids.contains(id)) => {}
                _ => {
                    return Err(UserDataError::InvalidArchive(
                        "conversation message relationship",
                    ));
                }
            }
        }
        if let Some(summary) = &self.summary {
            summary.validate()?;
            if !self
                .messages
                .iter()
                .any(|message| message.sequence <= summary.through_sequence)
            {
                return Err(UserDataError::InvalidArchive("summary boundary"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedSummary {
    pub(crate) version: u32,
    pub(crate) through_sequence: u32,
    pub(crate) content: String,
    pub(crate) model_alias: String,
    pub(crate) requested_model_id: String,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
}

impl fmt::Debug for ArchivedSummary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedSummary")
            .field("version", &self.version)
            .field("through_sequence", &self.through_sequence)
            .field("content", &"[REDACTED]")
            .finish()
    }
}

impl ArchivedSummary {
    fn validate(&self) -> Result<(), UserDataError> {
        if self.version == 0
            || self.through_sequence == 0
            || !valid_text(&self.content, 8192)
            || !valid_text(&self.model_alias, 128)
            || !valid_text(&self.requested_model_id, 512)
            || self.updated_at_unix < self.created_at_unix
        {
            Err(UserDataError::InvalidArchive("conversation summary"))
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedMessage {
    pub(crate) archive_id: String,
    pub(crate) sequence: u32,
    pub(crate) role: String,
    pub(crate) content: String,
    pub(crate) reply_to_message_id: Option<String>,
    pub(crate) created_at_unix: i64,
}

impl fmt::Debug for ArchivedMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedMessage")
            .field("archive_id", &self.archive_id)
            .field("sequence", &self.sequence)
            .field("role", &self.role)
            .field("content", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedMemory {
    pub(crate) archive_id: String,
    pub(crate) current_origin: String,
    pub(crate) created_origin: String,
    pub(crate) category: String,
    pub(crate) content: String,
    pub(crate) lifecycle_status: String,
    pub(crate) confidence_millis: Option<u16>,
    pub(crate) extractor_version: Option<String>,
    pub(crate) extractor_model_alias: Option<String>,
    pub(crate) superseded_by_memory_id: Option<String>,
    pub(crate) expires_at_unix: Option<i64>,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) source_conversation_id: Option<String>,
    pub(crate) source_message_id: Option<String>,
}

impl fmt::Debug for ArchivedMemory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedMemory")
            .field("archive_id", &self.archive_id)
            .field("current_origin", &self.current_origin)
            .field("category", &self.category)
            .field("content", &"[REDACTED]")
            .field("lifecycle_status", &self.lifecycle_status)
            .finish()
    }
}

impl ArchivedMemory {
    fn validate(&self) -> Result<(), UserDataError> {
        let origins = matches!(self.current_origin.as_str(), "explicit" | "inferred")
            && matches!(self.created_origin.as_str(), "explicit" | "inferred");
        let source_pair = self.source_conversation_id.is_some() == self.source_message_id.is_some();
        let inferred_source =
            self.current_origin != "inferred" || source_pair && self.source_message_id.is_some();
        let extractor_metadata = match self.created_origin.as_str() {
            "inferred" => {
                self.confidence_millis.is_some_and(|value| value <= 1000)
                    && self
                        .extractor_version
                        .as_deref()
                        .is_some_and(|value| valid_text(value, 128))
                    && self
                        .extractor_model_alias
                        .as_deref()
                        .is_some_and(|value| valid_text(value, 128))
            }
            "explicit" => {
                self.confidence_millis.is_none()
                    && self.extractor_version.is_none()
                    && self.extractor_model_alias.is_none()
            }
            _ => false,
        };
        let supersession = match self.lifecycle_status.as_str() {
            "active" => self.superseded_by_memory_id.is_none(),
            "superseded" => self
                .superseded_by_memory_id
                .as_deref()
                .is_some_and(|id| id != self.archive_id),
            _ => false,
        };
        if Uuid::parse_str(&self.archive_id).is_err()
            || !origins
            || !matches!(
                self.category.as_str(),
                "preference" | "relationship" | "goal" | "fact" | "other"
            )
            || !valid_text(&self.content, 4096)
            || !matches!(self.lifecycle_status.as_str(), "active" | "superseded")
            || !source_pair
            || !inferred_source
            || !extractor_metadata
            || !supersession
            || self
                .expires_at_unix
                .is_some_and(|expires| expires <= self.created_at_unix)
            || self.updated_at_unix < self.created_at_unix
        {
            return Err(UserDataError::InvalidArchive("memory"));
        }
        Ok(())
    }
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
    fn validate(&self) -> Result<(), UserDataError> {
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

/// Mirrors the `follow_ups_limit` trigger.
const MAX_SCHEDULED_FOLLOW_UPS: usize = 20;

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
    fn validate(&self) -> Result<(), UserDataError> {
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
async fn restore_follow_ups<C: ConnectionTrait>(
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

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedTodo {
    pub(crate) archive_id: String,
    pub(crate) title: String,
    pub(crate) notes: Option<String>,
    pub(crate) status: String,
    pub(crate) priority: String,
    pub(crate) due_at_unix: Option<i64>,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) transitions: Vec<ArchivedTodoTransition>,
    pub(crate) notification_reminder_id: Option<String>,
}

impl fmt::Debug for ArchivedTodo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedTodo")
            .field("archive_id", &self.archive_id)
            .field("title", &"[REDACTED]")
            .field("status", &self.status)
            .field("transition_count", &self.transitions.len())
            .finish()
    }
}

impl ArchivedTodo {
    fn validate(&self) -> Result<(), UserDataError> {
        if Uuid::parse_str(&self.archive_id).is_err()
            || !valid_text(&self.title, 512)
            || self
                .notes
                .as_deref()
                .is_some_and(|value| !valid_text(value, 4096))
            || !matches!(self.status.as_str(), "open" | "completed" | "cancelled")
            || !matches!(self.priority.as_str(), "none" | "low" | "medium" | "high")
            || self.updated_at_unix < self.created_at_unix
            || self.transitions.len() > MAX_RECORDS_PER_SECTION
        {
            return Err(UserDataError::InvalidArchive("todo"));
        }
        let mut status = None;
        let mut changed_at = None;
        for transition in &self.transitions {
            if !matches!(
                transition.to_status.as_str(),
                "open" | "completed" | "cancelled"
            ) || transition
                .from_status
                .as_deref()
                .is_some_and(|value| !matches!(value, "open" | "completed" | "cancelled"))
                || changed_at.is_some_and(|previous| transition.changed_at_unix < previous)
                || transition.changed_at_unix < self.created_at_unix
                || transition.changed_at_unix > self.updated_at_unix
                || transition.from_status.as_deref() != status.as_deref()
            {
                return Err(UserDataError::InvalidArchive("todo transitions"));
            }
            status = Some(transition.to_status.clone());
            changed_at = Some(transition.changed_at_unix);
        }
        if status.as_deref() != Some(self.status.as_str()) {
            return Err(UserDataError::InvalidArchive("todo status"));
        }
        if self.transitions.first().is_none_or(|transition| {
            transition.from_status.is_some() || transition.to_status != "open"
        }) {
            return Err(UserDataError::InvalidArchive("todo initial status"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedTodoTransition {
    pub(crate) from_status: Option<String>,
    pub(crate) to_status: String,
    pub(crate) changed_at_unix: i64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedAutomation {
    pub(crate) archive_id: String,
    pub(crate) kind: String,
    pub(crate) revision: u32,
    pub(crate) content: String,
    pub(crate) delivery_transport: String,
    pub(crate) timezone: String,
    pub(crate) recurrence_kind: String,
    pub(crate) local_time: String,
    pub(crate) weekdays_mask: u8,
    pub(crate) status: String,
    pub(crate) next_local_date: Option<String>,
    pub(crate) next_run_at_unix: Option<i64>,
    pub(crate) attention_local_date: Option<String>,
    pub(crate) attention_reason: Option<String>,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) paused_at_unix: Option<i64>,
    pub(crate) cancelled_at_unix: Option<i64>,
    pub(crate) agent_model_alias: Option<String>,
    pub(crate) agent_action_policy: Option<String>,
    pub(crate) agent_action_scope: Option<String>,
    pub(crate) agent_skill_name: Option<String>,
    pub(crate) agent_skill_revision: Option<u64>,
}

impl fmt::Debug for ArchivedAutomation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedAutomation")
            .field("archive_id", &self.archive_id)
            .field("revision", &self.revision)
            .field("content", &"[REDACTED]")
            .field("status", &self.status)
            .finish()
    }
}

impl ArchivedAutomation {
    fn validate(&self) -> Result<(), UserDataError> {
        if !matches!(self.kind.as_str(), "notification" | "routine" | "today")
            || (self.kind == "routine") != self.agent_model_alias.is_some()
            || (self.kind == "today" && self.agent_model_alias.is_some())
        {
            return Err(UserDataError::InvalidArchive("automation kind"));
        }
        if self
            .agent_model_alias
            .as_deref()
            .is_some_and(|alias| alias.trim().is_empty() || alias.len() > 128)
        {
            return Err(UserDataError::InvalidArchive("automation model alias"));
        }
        if self.agent_skill_name.is_some() != self.agent_skill_revision.is_some()
            || (self.agent_skill_name.is_some() && self.agent_model_alias.is_none())
            || self.agent_skill_revision == Some(0)
            || self
                .agent_skill_name
                .as_deref()
                .is_some_and(|name| crate::skill::validate_name(name).ok().as_deref() != Some(name))
        {
            return Err(UserDataError::InvalidArchive("routine skill pin"));
        }
        if self.agent_model_alias.is_some() != self.agent_action_policy.is_some()
            || self.agent_model_alias.is_some() != self.agent_action_scope.is_some()
            || self.agent_action_policy.as_deref().is_some_and(|policy| {
                !matches!(
                    policy,
                    "read_only" | "internal_write" | "external_write" | "destructive"
                )
            })
        {
            return Err(UserDataError::InvalidArchive("automation action policy"));
        }
        if self.agent_action_scope.as_deref().is_some_and(|scope| {
            !matches!(
                scope,
                "todos"
                    | "reminders"
                    | "todos,reminders"
                    | "automations"
                    | "todos,automations"
                    | "reminders,automations"
                    | "all"
            )
        }) {
            return Err(UserDataError::InvalidArchive("automation action scope"));
        }
        let state_matches = match self.status.as_str() {
            "active" => {
                self.next_local_date.is_some()
                    && self.next_run_at_unix.is_some()
                    && self.attention_local_date.is_none()
                    && self.attention_reason.is_none()
                    && self.paused_at_unix.is_none()
                    && self.cancelled_at_unix.is_none()
            }
            "needs_attention" => {
                self.next_local_date.is_none()
                    && self.next_run_at_unix.is_none()
                    && self.attention_local_date.is_some()
                    && matches!(
                        self.attention_reason.as_deref(),
                        Some("ambiguous" | "nonexistent")
                    )
                    && self.paused_at_unix.is_none()
                    && self.cancelled_at_unix.is_none()
            }
            "paused" => {
                self.next_local_date.is_none()
                    && self.next_run_at_unix.is_none()
                    && self.attention_local_date.is_none()
                    && self.attention_reason.is_none()
                    && self.paused_at_unix.is_some()
                    && self.cancelled_at_unix.is_none()
            }
            "cancelled" => {
                self.next_local_date.is_none()
                    && self.next_run_at_unix.is_none()
                    && self.attention_local_date.is_none()
                    && self.attention_reason.is_none()
                    && self.paused_at_unix.is_none()
                    && self.cancelled_at_unix.is_some()
            }
            _ => false,
        };
        if Uuid::parse_str(&self.archive_id).is_err()
            || self.revision == 0
            || !valid_text(&self.content, 1500)
            || !valid_transport(&self.delivery_transport)
            || self.timezone.parse::<Tz>().is_err()
            || !matches!(self.recurrence_kind.as_str(), "daily" | "weekly")
            || !valid_local_time(&self.local_time)
            || (self.recurrence_kind == "daily" && self.weekdays_mask != 127)
            || self
                .next_local_date
                .as_deref()
                .is_some_and(|value| !valid_local_date(value))
            || self
                .attention_local_date
                .as_deref()
                .is_some_and(|value| !valid_local_date(value))
            || self.weekdays_mask == 0
            || self.weekdays_mask > 127
            || !matches!(
                self.status.as_str(),
                "active" | "paused" | "needs_attention" | "cancelled"
            )
            || !state_matches
            || self.updated_at_unix < self.created_at_unix
        {
            Err(UserDataError::InvalidArchive("automation"))
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedProject {
    pub(crate) archive_id: String,
    pub(crate) revision: u64,
    pub(crate) name: String,
    pub(crate) status: String,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) archived_at_unix: Option<i64>,
    pub(crate) todo_ids: Vec<String>,
    pub(crate) reminder_ids: Vec<String>,
    pub(crate) memory_ids: Vec<String>,
    pub(crate) routine_ids: Vec<String>,
    pub(crate) conversation_ids: Vec<String>,
    /// Notes, oldest first, so a note always comes after the note it settles.
    pub(crate) notes: Vec<ArchivedProjectNote>,
}

/// A project note citing a message in the archive's conversations.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedProjectNote {
    pub(crate) archive_id: String,
    pub(crate) kind: String,
    pub(crate) content: String,
    pub(crate) source_message_id: String,
    pub(crate) settles_note_id: Option<String>,
    pub(crate) settlement: Option<String>,
    pub(crate) created_at_unix: i64,
}

impl fmt::Debug for ArchivedProjectNote {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedProjectNote")
            .field("archive_id", &self.archive_id)
            .field("kind", &self.kind)
            .field("content", &"[REDACTED]")
            .field("settlement", &self.settlement)
            .finish()
    }
}

impl ArchivedProject {
    /// Notes have valid fields, cite a message in the archive, and only settle an earlier note
    /// of this project in a way that fits it, at most once.
    fn validate_notes(&self, message_ids: &HashSet<&str>) -> Result<(), UserDataError> {
        use crate::project::notes::{MAX_NOTE_BYTES, NoteKind, Settlement};

        let invalid = || UserDataError::InvalidArchive("project note");
        if self.notes.len() > crate::project::notes::MAX_NOTES_PER_PROJECT as usize {
            return Err(invalid());
        }
        let mut kinds: HashMap<&str, NoteKind> = HashMap::new();
        let mut settled = HashSet::new();
        for note in &self.notes {
            let kind: NoteKind = note.kind.parse().map_err(|_| invalid())?;
            if Uuid::parse_str(&note.archive_id).is_err()
                || !valid_text(&note.content, MAX_NOTE_BYTES)
                || !message_ids.contains(note.source_message_id.as_str())
                || note.created_at_unix < 0
            {
                return Err(invalid());
            }
            match (&note.settles_note_id, &note.settlement) {
                (_, None) => {
                    if note.settles_note_id.is_some() {
                        return Err(invalid());
                    }
                }
                (settles, Some(settlement)) => {
                    let settlement: Settlement = settlement.parse().map_err(|_| invalid())?;
                    if kind != NoteKind::Decision {
                        return Err(invalid());
                    }
                    if let Some(settles) = settles {
                        let settled_kind = kinds.get(settles.as_str()).ok_or_else(invalid)?;
                        if !settlement.applies_to(*settled_kind)
                            || !settled.insert(settles.as_str())
                        {
                            return Err(invalid());
                        }
                    }
                }
            }
            if kinds.insert(note.archive_id.as_str(), kind).is_some() {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

/// A skill with its full revision history, oldest first. The last revision is current.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedSkill {
    pub(crate) name: String,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) revisions: Vec<ArchivedSkillRevision>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedSkillRevision {
    pub(crate) revision: u64,
    pub(crate) description: String,
    pub(crate) instructions: String,
    pub(crate) restored_from: Option<u64>,
    pub(crate) created_at_unix: i64,
}

impl fmt::Debug for ArchivedSkill {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedSkill")
            .field("name", &self.name)
            .field("revision_count", &self.revisions.len())
            .finish()
    }
}

impl ArchivedSkill {
    /// Revisions must be numbered 1, 2, 3, … and each must pass the same checks as a new save.
    fn validate(&self) -> Result<(), UserDataError> {
        let invalid = || UserDataError::InvalidArchive("skill");
        if crate::skill::validate_name(&self.name).ok().as_deref() != Some(self.name.as_str())
            || self.revisions.is_empty()
            || self.created_at_unix < 0
            || self.updated_at_unix < self.created_at_unix
        {
            return Err(invalid());
        }
        for (index, revision) in self.revisions.iter().enumerate() {
            let expected = u64::try_from(index + 1).map_err(|_| invalid())?;
            let draft = crate::skill::SkillDraft::new(
                &self.name,
                0,
                &revision.description,
                &revision.instructions,
            )
            .map_err(|_| invalid())?;
            if revision.revision != expected
                || draft.description != revision.description
                || draft.instructions != revision.instructions
                || revision
                    .restored_from
                    .is_some_and(|from| from == 0 || from >= expected)
                || revision.created_at_unix < 0
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

impl fmt::Debug for ArchivedProject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedProject")
            .field("archive_id", &self.archive_id)
            .field("revision", &self.revision)
            .field("name", &"[REDACTED]")
            .field("status", &self.status)
            .field("todo_count", &self.todo_ids.len())
            .field("reminder_count", &self.reminder_ids.len())
            .field("memory_count", &self.memory_ids.len())
            .field("routine_count", &self.routine_ids.len())
            .field("conversation_count", &self.conversation_ids.len())
            .field("note_count", &self.notes.len())
            .finish()
    }
}

impl ArchivedProject {
    fn validate(&self) -> Result<(), UserDataError> {
        let state_matches = match self.status.as_str() {
            "active" => self.archived_at_unix.is_none(),
            "archived" => self
                .archived_at_unix
                .is_some_and(|value| value >= self.created_at_unix),
            _ => false,
        };
        if Uuid::parse_str(&self.archive_id).is_err()
            || self.revision == 0
            || !valid_text(&self.name, 120)
            || self.updated_at_unix < self.created_at_unix
            || !state_matches
            || [
                self.todo_ids.len(),
                self.reminder_ids.len(),
                self.memory_ids.len(),
                self.routine_ids.len(),
                self.conversation_ids.len(),
            ]
            .into_iter()
            .any(|count| count > MAX_PROJECT_RESOURCES_PER_KIND as usize)
        {
            Err(UserDataError::InvalidArchive("project"))
        } else {
            Ok(())
        }
    }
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
    fn validate(&self) -> Result<(), UserDataError> {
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
struct ConversationRow {
    id: String,
    status: String,
    created_at_unix: i64,
    updated_at_unix: i64,
}

#[derive(FromQueryResult)]
struct PortableMessageRow {
    id: String,
    sequence: i64,
    role: String,
    content: String,
    created_at_unix: i64,
    reply_to_message_id: Option<String>,
}

impl From<PortableMessageRow> for ArchivedMessage {
    fn from(row: PortableMessageRow) -> Self {
        Self {
            archive_id: row.id,
            sequence: u32::try_from(row.sequence).unwrap_or_default(),
            role: row.role,
            content: row.content,
            reply_to_message_id: row.reply_to_message_id,
            created_at_unix: row.created_at_unix,
        }
    }
}

#[derive(FromQueryResult)]
struct SummaryRow {
    version: i64,
    through_sequence: i64,
    content: String,
    model_alias: String,
    requested_model_id: String,
    created_at_unix: i64,
    updated_at_unix: i64,
}
impl From<SummaryRow> for ArchivedSummary {
    fn from(row: SummaryRow) -> Self {
        Self {
            version: u32::try_from(row.version).unwrap_or_default(),
            through_sequence: u32::try_from(row.through_sequence).unwrap_or_default(),
            content: row.content,
            model_alias: row.model_alias,
            requested_model_id: row.requested_model_id,
            created_at_unix: row.created_at_unix,
            updated_at_unix: row.updated_at_unix,
        }
    }
}

#[derive(FromQueryResult)]
struct MemoryRow {
    archive_id: String,
    current_origin: String,
    created_origin: String,
    category: String,
    content: String,
    lifecycle_status: String,
    confidence_millis: Option<i64>,
    extractor_version: Option<String>,
    extractor_model_alias: Option<String>,
    superseded_by_memory_id: Option<String>,
    expires_at_unix: Option<i64>,
    created_at_unix: i64,
    updated_at_unix: i64,
    source_conversation_id: Option<String>,
    source_message_id: Option<String>,
}
impl From<MemoryRow> for ArchivedMemory {
    fn from(row: MemoryRow) -> Self {
        Self {
            archive_id: row.archive_id,
            current_origin: row.current_origin,
            created_origin: row.created_origin,
            category: row.category,
            content: row.content,
            lifecycle_status: row.lifecycle_status,
            confidence_millis: row
                .confidence_millis
                .and_then(|value| u16::try_from(value).ok()),
            extractor_version: row.extractor_version,
            extractor_model_alias: row.extractor_model_alias,
            superseded_by_memory_id: row.superseded_by_memory_id,
            expires_at_unix: row.expires_at_unix,
            created_at_unix: row.created_at_unix,
            updated_at_unix: row.updated_at_unix,
            source_conversation_id: row.source_conversation_id,
            source_message_id: row.source_message_id,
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

#[derive(FromQueryResult)]
struct TodoRow {
    archive_id: String,
    title: String,
    notes: Option<String>,
    status: String,
    priority: String,
    due_at_unix: Option<i64>,
    created_at_unix: i64,
    updated_at_unix: i64,
}
#[derive(FromQueryResult)]
struct TodoTransitionRow {
    from_status: Option<String>,
    to_status: String,
    changed_at_unix: i64,
}
impl From<TodoTransitionRow> for ArchivedTodoTransition {
    fn from(row: TodoTransitionRow) -> Self {
        Self {
            from_status: row.from_status,
            to_status: row.to_status,
            changed_at_unix: row.changed_at_unix,
        }
    }
}
#[derive(FromQueryResult)]
struct NotificationRow {
    reminder_id: String,
}

#[derive(FromQueryResult)]
struct AutomationRow {
    archive_id: String,
    kind: String,
    revision: i64,
    content: String,
    delivery_transport: String,
    timezone: String,
    recurrence_kind: String,
    local_time: String,
    weekdays_mask: i64,
    status: String,
    next_local_date: Option<String>,
    next_run_at_unix: Option<i64>,
    attention_local_date: Option<String>,
    attention_reason: Option<String>,
    created_at_unix: i64,
    updated_at_unix: i64,
    paused_at_unix: Option<i64>,
    cancelled_at_unix: Option<i64>,
    agent_model_alias: Option<String>,
    agent_action_policy: Option<String>,
    agent_action_scope: Option<String>,
    agent_skill_name: Option<String>,
    agent_skill_revision: Option<i64>,
}

#[derive(FromQueryResult)]
struct ProjectRow {
    archive_id: String,
    revision: i64,
    name: String,
    status: String,
    created_at_unix: i64,
    updated_at_unix: i64,
    archived_at_unix: Option<i64>,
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

#[derive(FromQueryResult)]
struct StringValueRow {
    value: String,
}
impl From<AutomationRow> for ArchivedAutomation {
    fn from(row: AutomationRow) -> Self {
        Self {
            archive_id: row.archive_id,
            kind: row.kind,
            revision: u32::try_from(row.revision).unwrap_or_default(),
            content: row.content,
            delivery_transport: row.delivery_transport,
            timezone: row.timezone,
            recurrence_kind: row.recurrence_kind,
            local_time: row.local_time,
            weekdays_mask: u8::try_from(row.weekdays_mask).unwrap_or_default(),
            status: row.status,
            next_local_date: row.next_local_date,
            next_run_at_unix: row.next_run_at_unix,
            attention_local_date: row.attention_local_date,
            attention_reason: row.attention_reason,
            created_at_unix: row.created_at_unix,
            updated_at_unix: row.updated_at_unix,
            paused_at_unix: row.paused_at_unix,
            cancelled_at_unix: row.cancelled_at_unix,
            agent_model_alias: row.agent_model_alias,
            agent_action_policy: row.agent_action_policy,
            agent_action_scope: row.agent_action_scope,
            agent_skill_name: row.agent_skill_name,
            agent_skill_revision: row
                .agent_skill_revision
                .and_then(|revision| u64::try_from(revision).ok()),
        }
    }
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

async fn project_resource_ids<C: ConnectionTrait>(
    connection: &C,
    table: &str,
    column: &str,
    user_id: i64,
    project_id: &str,
) -> Result<Vec<String>, UserDataError> {
    let rows = StringValueRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        format!(
            "SELECT {column} AS value FROM {table} WHERE user_id = ? AND project_id = ? ORDER BY attached_at_unix, {column}"
        ),
        [user_id.into(), project_id.into()],
    ))
    .all(connection)
    .await?;
    ensure_bounded(&rows)?;
    Ok(rows.into_iter().map(|row| row.value).collect())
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
        "skills",
        "calendar_sources",
        "projects",
        "automations",
        "todos",
        "reminders",
        "follow_ups",
        "conversations",
        "memories",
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

async fn restore_conversations<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    archive: &UserDataArchive,
    archive_instance: &str,
    timezone: Tz,
) -> Result<(HashMap<String, String>, HashMap<String, String>), UserDataError> {
    let mut conversation_map: HashMap<String, String> = HashMap::new();
    let mut message_map: HashMap<String, String> = HashMap::new();
    for conversation in &archive.conversations {
        let conversation_id = Uuid::new_v4().to_string();
        connection.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO conversations (id, user_id, status, created_at_unix, updated_at_unix) VALUES (?, ?, ?, ?, ?)",
            [conversation_id.clone().into(), user_id.into(), conversation.status.clone().into(), conversation.created_at_unix.into(), conversation.updated_at_unix.into()],
        )).await?;
        conversation_map.insert(conversation.archive_id.clone(), conversation_id.clone());
        let mut attempts: HashMap<&str, i64> = HashMap::new();
        let mut sequence_map = Vec::new();
        for (next_sequence, message) in (1_i64..).zip(&conversation.messages) {
            let message_id = Uuid::new_v4().to_string();
            match message.role.as_str() {
                "user" => {
                    connection
                        .execute_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            r#"
                        INSERT INTO messages (
                            id, user_id, conversation_id, model_invocation_id, sequence, role,
                            content, tool_call_id, source_transport, source_scope,
                            source_operation_id, source_payload_sha256, created_at_unix
                        ) VALUES (?, ?, ?, NULL, ?, 'user', ?, NULL, 'restore', ?, ?, ?, ?)
                        "#,
                            [
                                message_id.clone().into(),
                                user_id.into(),
                                conversation_id.clone().into(),
                                next_sequence.into(),
                                message.content.clone().into(),
                                archive_instance.into(),
                                message.archive_id.clone().into(),
                                hash_hex(message.content.as_bytes()).into(),
                                message.created_at_unix.into(),
                            ],
                        ))
                        .await?;
                }
                "assistant" => {
                    let reply_to = message
                        .reply_to_message_id
                        .as_deref()
                        .ok_or(UserDataError::InvalidArchive("assistant reply"))?;
                    let input_message_id = message_map
                        .get(reply_to)
                        .ok_or(UserDataError::InvalidArchive("assistant reply"))?
                        .clone();
                    let attempt = attempts.entry(reply_to).or_default();
                    *attempt += 1;
                    let invocation_id = Uuid::new_v4().to_string();
                    connection
                        .execute_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            r#"
                        INSERT INTO model_invocations (
                            id, user_id, conversation_id, input_message_id, output_message_id,
                            attempt_number, status, selected_model_alias, requested_model_id,
                            context_window_tokens, estimated_input_tokens, requested_output_tokens,
                            included_message_count, origin_transport, origin_scope,
                            origin_operation_id, origin_payload_sha256, delivery_transport,
                            delivery_address, timezone, total_rounds, total_tool_calls,
                            failure_kind, started_at_unix, completed_at_unix
                        ) VALUES (?, ?, ?, ?, NULL, ?, 'running', 'archive', 'archive',
                            1, 1, 1, 1, 'restore', ?, ?, ?, 'restore', ?, ?, 0, 0, NULL, ?, NULL)
                        "#,
                            [
                                invocation_id.clone().into(),
                                user_id.into(),
                                conversation_id.clone().into(),
                                input_message_id.into(),
                                (*attempt).into(),
                                archive_instance.into(),
                                message.archive_id.clone().into(),
                                hash_hex(message.content.as_bytes()).into(),
                                archive_instance.into(),
                                timezone.name().into(),
                                message.created_at_unix.into(),
                            ],
                        ))
                        .await?;
                    connection
                        .execute_raw(Statement::from_sql_and_values(
                            DbBackend::Sqlite,
                            r#"
                        INSERT INTO messages (
                            id, user_id, conversation_id, model_invocation_id, sequence, role,
                            content, tool_call_id, source_transport, source_scope,
                            source_operation_id, source_payload_sha256, created_at_unix
                        ) VALUES (?, ?, ?, ?, ?, 'assistant', ?, NULL, NULL, NULL, NULL, NULL, ?)
                        "#,
                            [
                                message_id.clone().into(),
                                user_id.into(),
                                conversation_id.clone().into(),
                                invocation_id.clone().into(),
                                next_sequence.into(),
                                message.content.clone().into(),
                                message.created_at_unix.into(),
                            ],
                        ))
                        .await?;
                    connection.execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "UPDATE model_invocations SET output_message_id = ?, status = 'succeeded', completed_at_unix = ? WHERE id = ? AND user_id = ?",
                        [message_id.clone().into(), message.created_at_unix.into(), invocation_id.into(), user_id.into()],
                    )).await?;
                }
                _ => return Err(UserDataError::InvalidArchive("message role")),
            }
            message_map.insert(message.archive_id.clone(), message_id);
            sequence_map.push((message.sequence, next_sequence));
        }
        if let Some(summary) = &conversation.summary
            && let Some((_, through_sequence)) = sequence_map
                .iter()
                .rev()
                .find(|(old, _)| *old <= summary.through_sequence)
        {
            connection
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    r#"
                    INSERT INTO conversation_summaries (
                        conversation_id, user_id, version, through_sequence, content,
                        model_alias, requested_model_id, created_at_unix, updated_at_unix
                    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                    "#,
                    [
                        conversation_id.clone().into(),
                        user_id.into(),
                        i64::from(summary.version).into(),
                        (*through_sequence).into(),
                        summary.content.clone().into(),
                        summary.model_alias.clone().into(),
                        summary.requested_model_id.clone().into(),
                        summary.created_at_unix.into(),
                        summary.updated_at_unix.into(),
                    ],
                ))
                .await?;
        }
    }
    Ok((conversation_map, message_map))
}

async fn restore_memories<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    memories: &[ArchivedMemory],
    conversation_map: &HashMap<String, String>,
    message_map: &HashMap<String, String>,
) -> Result<HashMap<String, String>, UserDataError> {
    let memory_map = memories
        .iter()
        .map(|memory| (memory.archive_id.clone(), Uuid::new_v4().to_string()))
        .collect::<HashMap<_, _>>();
    for memory in memories {
        if let (Some(source_conversation), Some(source_message)) =
            (&memory.source_conversation_id, &memory.source_message_id)
        {
            let memory_id = memory_map
                .get(&memory.archive_id)
                .expect("memory map is complete");
            let conversation_id = conversation_map
                .get(source_conversation)
                .ok_or(UserDataError::InvalidArchive("memory source conversation"))?;
            let message_id = message_map
                .get(source_message)
                .ok_or(UserDataError::InvalidArchive("memory source message"))?;
            connection.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO memory_sources (memory_id, user_id, conversation_id, message_id, created_at_unix) VALUES (?, ?, ?, ?, ?)",
                [memory_id.clone().into(), user_id.into(), conversation_id.clone().into(), message_id.clone().into(), memory.created_at_unix.into()],
            )).await?;
        }
    }
    for memory in memories {
        let memory_id = memory_map
            .get(&memory.archive_id)
            .expect("memory map is complete");
        let has_source = memory.source_message_id.is_some();
        let superseded_by = memory
            .superseded_by_memory_id
            .as_ref()
            .map(|id| {
                memory_map
                    .get(id)
                    .cloned()
                    .ok_or(UserDataError::InvalidArchive("memory supersession"))
            })
            .transpose()?;
        let normalized = memory
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            INSERT INTO memories (
                id, user_id, current_origin, created_origin, category, content,
                normalized_content_sha256, lifecycle_status, confidence_millis,
                extractor_version, extractor_model_alias, source_memory_id,
                superseded_by_memory_id, expires_at_unix, created_at_unix, updated_at_unix
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
                [
                    memory_id.clone().into(),
                    user_id.into(),
                    memory.current_origin.clone().into(),
                    memory.created_origin.clone().into(),
                    memory.category.clone().into(),
                    memory.content.clone().into(),
                    hash_hex(normalized.as_bytes()).into(),
                    memory.lifecycle_status.clone().into(),
                    memory.confidence_millis.map(i64::from).into(),
                    memory.extractor_version.clone().into(),
                    memory.extractor_model_alias.clone().into(),
                    has_source.then(|| memory_id.clone()).into(),
                    superseded_by.into(),
                    memory.expires_at_unix.into(),
                    memory.created_at_unix.into(),
                    memory.updated_at_unix.into(),
                ],
            ))
            .await?;
    }
    Ok(memory_map)
}

async fn restore_reminders<C: ConnectionTrait>(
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

async fn restore_todos<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    todos: &[ArchivedTodo],
    reminder_map: &HashMap<String, String>,
) -> Result<HashMap<String, String>, UserDataError> {
    let todo_map = todos
        .iter()
        .map(|todo| (todo.archive_id.clone(), Uuid::new_v4().to_string()))
        .collect::<HashMap<_, _>>();
    for todo in todos {
        let todo_id = todo_map
            .get(&todo.archive_id)
            .expect("todo map is complete");
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            INSERT INTO todos (
                id, user_id, title, notes, status, revision, priority,
                due_at_unix, created_at_unix, updated_at_unix
            ) VALUES (?, ?, ?, ?, 'open', 1, ?, ?, ?, ?)
            "#,
                [
                    todo_id.clone().into(),
                    user_id.into(),
                    todo.title.clone().into(),
                    todo.notes.clone().into(),
                    todo.priority.clone().into(),
                    todo.due_at_unix.into(),
                    todo.created_at_unix.into(),
                    todo.created_at_unix.into(),
                ],
            ))
            .await?;
        let mut last_changed = todo.created_at_unix;
        for transition in todo.transitions.iter().skip(1) {
            connection.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE todos SET status = ?, revision = revision + 1, updated_at_unix = ? WHERE id = ? AND user_id = ?",
                [transition.to_status.clone().into(), transition.changed_at_unix.into(), todo_id.clone().into(), user_id.into()],
            )).await?;
            last_changed = transition.changed_at_unix;
        }
        if todo.updated_at_unix > last_changed {
            connection.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE todos SET revision = revision + 1, updated_at_unix = ? WHERE id = ? AND user_id = ?",
                [todo.updated_at_unix.into(), todo_id.clone().into(), user_id.into()],
            )).await?;
        }
    }
    for todo in todos {
        let Some(archive_reminder_id) = todo.notification_reminder_id.as_ref() else {
            continue;
        };
        let todo_id = todo_map
            .get(&todo.archive_id)
            .expect("todo map is complete");
        let reminder_id = reminder_map
            .get(archive_reminder_id)
            .ok_or(UserDataError::InvalidArchive("todo notification reminder"))?;
        connection.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO todo_due_notifications (todo_id, user_id, reminder_id) VALUES (?, ?, ?)",
            [todo_id.clone().into(), user_id.into(), reminder_id.clone().into()],
        )).await?;
    }
    Ok(todo_map)
}

async fn restore_automations<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    automations: &[ArchivedAutomation],
    delivery_targets: &HashMap<String, String>,
) -> Result<HashMap<String, String>, UserDataError> {
    let mut automation_map = HashMap::new();
    for automation in automations {
        let address = delivery_targets.get(&automation.delivery_transport).ok_or(
            UserDataError::InvalidArchive("automation delivery transport"),
        )?;
        let automation_id = Uuid::new_v4().to_string();
        automation_map.insert(automation.archive_id.clone(), automation_id.clone());
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            INSERT INTO automations (
                id, user_id, revision, content, delivery_transport, delivery_address,
                timezone, recurrence_kind, local_time, weekdays_mask, status,
                next_local_date, next_run_at_unix, attention_local_date, attention_reason,
                created_at_unix, updated_at_unix, paused_at_unix, cancelled_at_unix
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
                [
                    automation_id.clone().into(),
                    user_id.into(),
                    i64::from(automation.revision).into(),
                    automation.content.clone().into(),
                    automation.delivery_transport.clone().into(),
                    address.clone().into(),
                    automation.timezone.clone().into(),
                    automation.recurrence_kind.clone().into(),
                    automation.local_time.clone().into(),
                    i64::from(automation.weekdays_mask).into(),
                    automation.status.clone().into(),
                    automation.next_local_date.clone().into(),
                    automation.next_run_at_unix.into(),
                    automation.attention_local_date.clone().into(),
                    automation.attention_reason.clone().into(),
                    automation.created_at_unix.into(),
                    automation.updated_at_unix.into(),
                    automation.paused_at_unix.into(),
                    automation.cancelled_at_unix.into(),
                ],
            ))
            .await?;
        if let Some(model_alias) = automation.agent_model_alias.as_deref() {
            connection
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO agent_routines (automation_id, user_id, model_alias, action_policy, action_scope, created_at_unix, skill_name, skill_revision) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    [
                        automation_id.into(),
                        user_id.into(),
                        model_alias.into(),
                        automation
                            .agent_action_policy
                            .as_deref()
                            .expect("validated routine policy")
                            .into(),
                        automation
                            .agent_action_scope
                            .as_deref()
                            .expect("validated routine action scope")
                            .into(),
                        automation.created_at_unix.into(),
                        automation.agent_skill_name.clone().into(),
                        automation
                            .agent_skill_revision
                            .map(i64::try_from)
                            .transpose()
                            .map_err(|_| UserDataError::InvalidArchive("routine skill pin"))?
                            .into(),
                    ],
                ))
                .await?;
        } else if automation.kind == "today" {
            connection
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO today_deliveries (user_id, automation_id, created_at_unix) VALUES (?, ?, ?)",
                    [
                        user_id.into(),
                        automation_id.into(),
                        automation.created_at_unix.into(),
                    ],
                ))
                .await?;
        }
    }
    Ok(automation_map)
}

#[allow(clippy::too_many_arguments)]
#[derive(FromQueryResult)]
struct SkillExportRow {
    name: String,
    skill_created_at_unix: i64,
    skill_updated_at_unix: i64,
    revision: i64,
    description: String,
    instructions: String,
    restored_from: Option<i64>,
    created_at_unix: i64,
}

async fn export_skills<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedSkill>, UserDataError> {
    let rows = SkillExportRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"
        SELECT s.name, s.created_at_unix AS skill_created_at_unix,
            s.updated_at_unix AS skill_updated_at_unix, r.revision, r.description,
            r.instructions, r.restored_from, r.created_at_unix
        FROM skills s JOIN skill_revisions r ON r.skill_id = s.id AND r.user_id = s.user_id
        WHERE s.user_id = ? ORDER BY s.name, r.revision
        "#,
        [user_id.into()],
    ))
    .all(connection)
    .await?;
    let invalid = || UserDataError::InvalidArchive("skill revision");
    let mut skills: Vec<ArchivedSkill> = Vec::new();
    for row in rows {
        let revision = ArchivedSkillRevision {
            revision: u64::try_from(row.revision).map_err(|_| invalid())?,
            description: row.description,
            instructions: row.instructions,
            restored_from: row
                .restored_from
                .map(|value| u64::try_from(value).map_err(|_| invalid()))
                .transpose()?,
            created_at_unix: row.created_at_unix,
        };
        match skills.last_mut() {
            Some(skill) if skill.name == row.name => skill.revisions.push(revision),
            _ => skills.push(ArchivedSkill {
                name: row.name,
                created_at_unix: row.skill_created_at_unix,
                updated_at_unix: row.skill_updated_at_unix,
                revisions: vec![revision],
            }),
        }
    }
    Ok(skills)
}

/// Recreates skills with their full history. Restored revisions get fresh idempotency
/// receipts, so a save replayed after a restore cannot match an archived revision.
async fn restore_skills<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    skills: &[ArchivedSkill],
) -> Result<(), UserDataError> {
    let invalid = || UserDataError::InvalidArchive("skill revision");
    for skill in skills {
        let skill_id = Uuid::new_v4().to_string();
        let current = i64::try_from(skill.revisions.len()).map_err(|_| invalid())?;
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO skills (id, user_id, name, revision, created_at_unix, updated_at_unix) VALUES (?, ?, ?, ?, ?, ?)",
                [
                    skill_id.clone().into(),
                    user_id.into(),
                    skill.name.clone().into(),
                    current.into(),
                    skill.created_at_unix.into(),
                    skill.updated_at_unix.into(),
                ],
            ))
            .await?;
        for revision in &skill.revisions {
            let receipt = hash_hex(Uuid::new_v4().as_bytes());
            connection
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    r#"
                    INSERT INTO skill_revisions (skill_id, user_id, revision, description,
                        instructions, restored_from, idempotency_key_sha256, payload_sha256,
                        created_at_unix)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                    "#,
                    [
                        skill_id.clone().into(),
                        user_id.into(),
                        i64::try_from(revision.revision)
                            .map_err(|_| invalid())?
                            .into(),
                        revision.description.clone().into(),
                        revision.instructions.clone().into(),
                        revision
                            .restored_from
                            .map(i64::try_from)
                            .transpose()
                            .map_err(|_| invalid())?
                            .into(),
                        receipt.clone().into(),
                        receipt.into(),
                        revision.created_at_unix.into(),
                    ],
                ))
                .await?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn restore_projects<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    projects: &[ArchivedProject],
    todo_map: &HashMap<String, String>,
    reminder_map: &HashMap<String, String>,
    memory_map: &HashMap<String, String>,
    automation_map: &HashMap<String, String>,
    conversation_map: &HashMap<String, String>,
    message_map: &HashMap<String, String>,
) -> Result<(), UserDataError> {
    for project in projects {
        let project_id = Uuid::new_v4().to_string();
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO projects (id, user_id, revision, name, status, created_at_unix, updated_at_unix, archived_at_unix) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                [
                    project_id.clone().into(),
                    user_id.into(),
                    i64::try_from(project.revision)
                        .map_err(|_| UserDataError::InvalidArchive("project revision"))?
                        .into(),
                    project.name.clone().into(),
                    project.status.clone().into(),
                    project.created_at_unix.into(),
                    project.updated_at_unix.into(),
                    project.archived_at_unix.into(),
                ],
            ))
            .await?;
        for (table, column, archive_ids, map) in [
            ("project_todos", "todo_id", &project.todo_ids, todo_map),
            (
                "project_reminders",
                "reminder_id",
                &project.reminder_ids,
                reminder_map,
            ),
            (
                "project_memories",
                "memory_id",
                &project.memory_ids,
                memory_map,
            ),
            (
                "project_routines",
                "automation_id",
                &project.routine_ids,
                automation_map,
            ),
            (
                "project_conversations",
                "conversation_id",
                &project.conversation_ids,
                conversation_map,
            ),
        ] {
            for archive_id in archive_ids {
                let resource_id = map
                    .get(archive_id)
                    .ok_or(UserDataError::InvalidArchive("project resource"))?;
                connection
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        format!("INSERT INTO {table} (project_id, user_id, {column}, attached_at_unix) VALUES (?, ?, ?, ?)"),
                        [
                            project_id.clone().into(),
                            user_id.into(),
                            resource_id.clone().into(),
                            project.updated_at_unix.into(),
                        ],
                    ))
                    .await?;
            }
        }
        restore_project_notes(
            connection,
            user_id,
            &project_id,
            &project.notes,
            message_map,
        )
        .await?;
    }
    Ok(())
}

async fn restore_project_notes<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    project_id: &str,
    notes: &[ArchivedProjectNote],
    message_map: &HashMap<String, String>,
) -> Result<(), UserDataError> {
    let mut note_map: HashMap<&str, String> = HashMap::new();
    for note in notes {
        let invalid = || UserDataError::InvalidArchive("project note");
        let message_id = message_map
            .get(&note.source_message_id)
            .ok_or_else(invalid)?;
        let conversation_id = StringValueRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT conversation_id AS value FROM messages WHERE id = ? AND user_id = ?",
            [message_id.clone().into(), user_id.into()],
        ))
        .one(connection)
        .await?
        .ok_or_else(invalid)?
        .value;
        let settles = match &note.settles_note_id {
            None => None,
            Some(id) => Some(note_map.get(id.as_str()).ok_or_else(invalid)?.clone()),
        };
        let note_id = Uuid::new_v4().to_string();
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO project_notes (id, user_id, project_id, kind, content, \
                 source_conversation_id, source_message_id, settles_note_id, settlement, \
                 created_at_unix) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                [
                    note_id.clone().into(),
                    user_id.into(),
                    project_id.into(),
                    note.kind.clone().into(),
                    note.content.clone().into(),
                    conversation_id.into(),
                    message_id.clone().into(),
                    settles.into(),
                    note.settlement.clone().into(),
                    note.created_at_unix.into(),
                ],
            ))
            .await?;
        note_map.insert(note.archive_id.as_str(), note_id);
    }
    Ok(())
}

async fn project_notes<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    project_id: &str,
) -> Result<Vec<ArchivedProjectNote>, UserDataError> {
    #[derive(FromQueryResult)]
    struct NoteRow {
        archive_id: String,
        kind: String,
        content: String,
        source_message_id: String,
        settles_note_id: Option<String>,
        settlement: Option<String>,
        created_at_unix: i64,
    }
    let rows = NoteRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT id AS archive_id, kind, content, source_message_id, settles_note_id, settlement, \
         created_at_unix FROM project_notes WHERE user_id = ? AND project_id = ? \
         ORDER BY created_at_unix, id",
        [user_id.into(), project_id.into()],
    ))
    .all(connection)
    .await?;
    let notes = rows
        .into_iter()
        .map(|row| ArchivedProjectNote {
            archive_id: row.archive_id,
            kind: row.kind,
            content: row.content,
            source_message_id: row.source_message_id,
            settles_note_id: row.settles_note_id,
            settlement: row.settlement,
            created_at_unix: row.created_at_unix,
        })
        .collect();
    Ok(settled_before_settling(notes))
}

/// Orders notes so each note comes after the note it settles, keeping the time order otherwise.
/// Notes recorded in the same second could otherwise appear in either order.
fn settled_before_settling(mut pending: Vec<ArchivedProjectNote>) -> Vec<ArchivedProjectNote> {
    let mut ordered: Vec<ArchivedProjectNote> = Vec::with_capacity(pending.len());
    while !pending.is_empty() {
        let ready = pending
            .iter()
            .position(|note| {
                note.settles_note_id.as_ref().is_none_or(|settled| {
                    ordered.iter().any(|placed| &placed.archive_id == settled)
                        || !pending.iter().any(|other| &other.archive_id == settled)
                })
            })
            .unwrap_or(0);
        ordered.push(pending.remove(ready));
    }
    ordered
}

async fn restore_calendar_sources<C: ConnectionTrait>(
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

    use super::{
        ARCHIVE_SCHEMA, ArchivedAutomation, ArchivedCalendarSource, ArchivedConversation,
        ArchivedMemory, ArchivedMessage, ArchivedProject, ArchivedProjectNote, ArchivedReminder,
        ArchivedSkill, ArchivedSkillRevision, ArchivedSummary, ArchivedTodo,
        ArchivedTodoTransition, UserDataError, UserDataStore, settled_before_settling,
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

    #[test]
    fn archived_skills_need_numbered_history_and_valid_text() {
        let revision = |revision, restored_from| ArchivedSkillRevision {
            revision,
            description: "Compare a rental listing".to_owned(),
            instructions: "Compare rent.".to_owned(),
            restored_from,
            created_at_unix: 0,
        };
        let skill = |name: &str, revisions| ArchivedSkill {
            name: name.to_owned(),
            created_at_unix: 0,
            updated_at_unix: 0,
            revisions,
        };
        assert!(
            skill(
                "compare-listing",
                vec![revision(1, None), revision(2, Some(1))]
            )
            .validate()
            .is_ok()
        );
        for invalid in [
            skill("compare-listing", vec![]),
            skill("Compare-Listing", vec![revision(1, None)]),
            skill("compare-listing", vec![revision(2, None)]),
            skill(
                "compare-listing",
                vec![revision(1, None), revision(2, Some(2))],
            ),
            skill(
                "compare-listing",
                vec![ArchivedSkillRevision {
                    instructions: " padded ".to_owned(),
                    ..revision(1, None)
                }],
            ),
        ] {
            assert!(invalid.validate().is_err(), "{invalid:?}");
        }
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
        let directory = tempfile::tempdir().unwrap();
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
