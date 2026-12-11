//! The conversation part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::{collections::HashMap, fmt};

use chrono_tz::Tz;
use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::user_data::{
    MAX_RECORDS_PER_SECTION, UserDataError, ensure_bounded, hash_hex, limit_value,
    section::{ArchiveCheck, ArchiveSection, RestoreIds, SectionFuture},
    valid_text,
};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "conversations";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedConversation>, UserDataError> {
    let conversation_rows = ConversationRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT id, status, created_at_unix, updated_at_unix FROM conversations WHERE user_id = ? ORDER BY created_at_unix, id LIMIT ?",
        [user_id.into(), limit_value()],
    )).all(connection).await?;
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
        .all(connection)
        .await?;
        ensure_bounded(&messages)?;
        let summary = SummaryRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT version, through_sequence, content, model_alias, requested_model_id, created_at_unix, updated_at_unix FROM conversation_summaries WHERE user_id = ? AND conversation_id = ?",
            [user_id.into(), conversation.id.clone().into()],
        )).one(connection).await?;
        conversations.push(ArchivedConversation {
            archive_id: conversation.id,
            status: conversation.status,
            created_at_unix: conversation.created_at_unix,
            updated_at_unix: conversation.updated_at_unix,
            summary: summary.map(ArchivedSummary::from),
            messages: messages.into_iter().map(ArchivedMessage::from).collect(),
        });
    }
    Ok(conversations)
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
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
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
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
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

pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    conversations: &[ArchivedConversation],
    archive_instance: &str,
    timezone: Tz,
) -> Result<(HashMap<String, String>, HashMap<String, String>), UserDataError> {
    let mut conversation_map: HashMap<String, String> = HashMap::new();
    let mut message_map: HashMap<String, String> = HashMap::new();
    for conversation in conversations {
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

/// What the restore maps message ids under, for the sections that cite messages.
pub(crate) const MESSAGES: &str = "messages";

/// Conversations and their messages in the archive.
pub(crate) struct Section;

impl ArchiveSection for Section {
    type Record = ArchivedConversation;
    const NAME: &'static str = "conversations";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> SectionFuture<'a, Vec<ArchivedConversation>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        conversations: &[ArchivedConversation],
        _: &ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let mut conversation_ids = std::collections::HashSet::new();
        let mut message_ids = std::collections::HashSet::new();
        for conversation in conversations {
            conversation.validate()?;
            if !conversation_ids.insert(conversation.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate conversation"));
            }
            for message in &conversation.messages {
                if !message_ids.insert(message.archive_id.as_str()) {
                    return Err(UserDataError::InvalidArchive("duplicate message"));
                }
            }
        }
        let active = conversations
            .iter()
            .filter(|conversation| conversation.status == "active")
            .count();
        if active > 1 {
            return Err(UserDataError::InvalidArchive("active conversations"));
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        conversations: &'a [ArchivedConversation],
        ids: &'a mut RestoreIds,
    ) -> SectionFuture<'a, ()> {
        Box::pin(async move {
            let (conversation_map, message_map) = restore(
                transaction,
                user_id,
                conversations,
                &ids.archive_instance,
                ids.timezone,
            )
            .await?;
            ids.record(Self::NAME, conversation_map);
            ids.record(MESSAGES, message_map);
            Ok(())
        })
    }
}

/// Each archived message's conversation, for sections that cite a message in its conversation.
pub(crate) fn message_conversations(
    conversations: &[ArchivedConversation],
) -> HashMap<String, String> {
    conversations
        .iter()
        .flat_map(|conversation| {
            conversation
                .messages
                .iter()
                .map(|message| (message.archive_id.clone(), conversation.archive_id.clone()))
        })
        .collect()
}
