//! The project part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    project::MAX_PROJECT_RESOURCES_PER_KIND,
    user_data::{StringValueRow, UserDataError, ensure_bounded, limit_value, valid_text},
};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "projects";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedProject>, UserDataError> {
    let project_rows = ProjectRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT id AS archive_id, revision, name, status, created_at_unix, updated_at_unix, archived_at_unix FROM projects WHERE user_id = ? ORDER BY created_at_unix, id LIMIT ?",
        [user_id.into(), limit_value()],
    ))
    .all(connection)
    .await?;
    ensure_bounded(&project_rows)?;
    let mut projects = Vec::with_capacity(project_rows.len());
    for project in project_rows {
        projects.push(ArchivedProject {
            todo_ids: project_resource_ids(
                connection,
                "project_todos",
                "todo_id",
                user_id,
                &project.archive_id,
            )
            .await?,
            reminder_ids: project_resource_ids(
                connection,
                "project_reminders",
                "reminder_id",
                user_id,
                &project.archive_id,
            )
            .await?,
            memory_ids: project_resource_ids(
                connection,
                "project_memories",
                "memory_id",
                user_id,
                &project.archive_id,
            )
            .await?,
            routine_ids: project_resource_ids(
                connection,
                "project_routines",
                "automation_id",
                user_id,
                &project.archive_id,
            )
            .await?,
            conversation_ids: project_resource_ids(
                connection,
                "project_conversations",
                "conversation_id",
                user_id,
                &project.archive_id,
            )
            .await?,
            notes: project_notes(connection, user_id, &project.archive_id).await?,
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
    Ok(projects)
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
    pub(crate) fn validate_notes(&self, message_ids: &HashSet<&str>) -> Result<(), UserDataError> {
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
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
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

pub(crate) async fn project_resource_ids<C: ConnectionTrait>(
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

#[allow(clippy::too_many_arguments)]
pub(crate) async fn restore<C: ConnectionTrait>(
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

pub(crate) async fn restore_project_notes<C: ConnectionTrait>(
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

pub(crate) async fn project_notes<C: ConnectionTrait>(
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
pub(crate) fn settled_before_settling(
    mut pending: Vec<ArchivedProjectNote>,
) -> Vec<ArchivedProjectNote> {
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

/// Projects in the archive, with what is attached to them and their notes.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedProject;
    const NAME: &'static str = "projects";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedProject>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        projects: &[ArchivedProject],
        archive: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        fn archive_ids<T>(records: &[T], id: impl Fn(&T) -> &str) -> HashSet<String> {
            records.iter().map(|record| id(record).to_owned()).collect()
        }
        let conversations = archive.records::<crate::conversation::archive::Section>()?;
        let message_ids = conversations
            .iter()
            .flat_map(|conversation| &conversation.messages)
            .map(|message| message.archive_id.as_str())
            .collect::<HashSet<_>>();
        let conversation_ids = archive_ids(&conversations, |c| &c.archive_id);
        let todo_ids = archive_ids(&archive.records::<crate::todo::archive::Section>()?, |t| {
            &t.archive_id
        });
        let reminder_ids = archive_ids(
            &archive.records::<crate::reminder::archive::Section>()?,
            |r| &r.archive_id,
        );
        let memory_ids = archive_ids(
            &archive.records::<crate::memory::archive::Section>()?,
            |m| &m.archive_id,
        );
        let routine_ids = archive
            .records::<crate::automation::archive::Section>()?
            .into_iter()
            .filter(|automation| automation.kind == "routine")
            .map(|automation| automation.archive_id)
            .collect::<HashSet<_>>();
        let mut project_ids = HashSet::new();
        let mut attached: [HashSet<&str>; 5] = Default::default();
        for project in projects {
            project.validate()?;
            project.validate_notes(&message_ids)?;
            let resources = [
                (&project.todo_ids, &todo_ids),
                (&project.reminder_ids, &reminder_ids),
                (&project.memory_ids, &memory_ids),
                (&project.routine_ids, &routine_ids),
                (&project.conversation_ids, &conversation_ids),
            ];
            let attachable =
                resources
                    .iter()
                    .zip(attached.iter_mut())
                    .all(|((wanted, known), taken)| {
                        wanted
                            .iter()
                            .all(|id| known.contains(id) && taken.insert(id.as_str()))
                    });
            if !project_ids.insert(project.archive_id.as_str()) || !attachable {
                return Err(UserDataError::InvalidArchive("project relationship"));
            }
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        projects: &'a [ArchivedProject],
        ids: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move {
            restore(
                transaction,
                user_id,
                projects,
                ids.map(crate::todo::archive::Section::NAME),
                ids.map(crate::reminder::archive::Section::NAME),
                ids.map(crate::memory::archive::Section::NAME),
                ids.map(crate::automation::archive::Section::NAME),
                ids.map(crate::conversation::archive::Section::NAME),
                ids.map(crate::conversation::archive::MESSAGES),
            )
            .await
        })
    }
}
