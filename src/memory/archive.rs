//! The memory part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::{collections::HashMap, fmt};

use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::user_data::{UserDataError, ensure_bounded, hash_hex, limit_value, valid_text};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "memories";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedMemory>, UserDataError> {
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
    .all(connection)
    .await?;
    ensure_bounded(&memories)?;
    Ok(memories.into_iter().map(ArchivedMemory::from).collect())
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
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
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

pub(crate) async fn restore<C: ConnectionTrait>(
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

/// Memories in the archive, which may cite the message they came from.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedMemory;
    const NAME: &'static str = "memories";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedMemory>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        memories: &[ArchivedMemory],
        archive: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let mut seen = std::collections::HashSet::new();
        for record in memories {
            record.validate()?;
            if !seen.insert(record.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate memory"));
            }
        }
        let conversations = archive.records::<crate::conversation::archive::Section>()?;
        let message_conversations =
            crate::conversation::archive::message_conversations(&conversations);
        let conversation_ids = conversations
            .iter()
            .map(|conversation| conversation.archive_id.as_str())
            .collect::<std::collections::HashSet<_>>();
        for memory in memories {
            if let (Some(conversation_id), Some(message_id)) = (
                memory.source_conversation_id.as_deref(),
                memory.source_message_id.as_deref(),
            ) && (!conversation_ids.contains(conversation_id)
                || message_conversations.get(message_id).map(String::as_str)
                    != Some(conversation_id))
            {
                return Err(UserDataError::InvalidArchive("memory source"));
            }
            if memory
                .superseded_by_memory_id
                .as_deref()
                .is_some_and(|id| !seen.contains(id))
            {
                return Err(UserDataError::InvalidArchive("memory supersession"));
            }
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        memories: &'a [ArchivedMemory],
        ids: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move {
            let map = restore(
                transaction,
                user_id,
                memories,
                ids.map(crate::conversation::archive::Section::NAME),
                ids.map(crate::conversation::archive::MESSAGES),
            )
            .await?;
            ids.record(Self::NAME, map);
            Ok(())
        })
    }
}
