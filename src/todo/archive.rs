//! The todo part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::{collections::HashMap, fmt};

use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::user_data::{
    MAX_RECORDS_PER_SECTION, UserDataError, ensure_bounded, limit_value, valid_text,
};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "todos";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedTodo>, UserDataError> {
    let todo_rows = TodoRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT id AS archive_id, title, notes, status, priority, due_at_unix, created_at_unix, updated_at_unix FROM todos WHERE user_id = ? ORDER BY created_at_unix, id LIMIT ?",
        [user_id.into(), limit_value()],
    )).all(connection).await?;
    ensure_bounded(&todo_rows)?;
    let mut todos = Vec::with_capacity(todo_rows.len());
    for todo in todo_rows {
        let transitions = TodoTransitionRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT from_status, to_status, changed_at_unix FROM todo_status_history WHERE user_id = ? AND todo_id = ? ORDER BY sequence LIMIT ?",
            [user_id.into(), todo.archive_id.clone().into(), limit_value()],
        )).all(connection).await?;
        ensure_bounded(&transitions)?;
        let notification_reminder_id =
            NotificationRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT reminder_id FROM todo_due_notifications WHERE user_id = ? AND todo_id = ?",
                [user_id.into(), todo.archive_id.clone().into()],
            ))
            .one(connection)
            .await?
            .map(|row| row.reminder_id);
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
    Ok(todos)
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
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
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

pub(crate) async fn restore<C: ConnectionTrait>(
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

/// Todos in the archive, whose due-date notification is one of the archived reminders.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedTodo;
    const NAME: &'static str = "todos";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedTodo>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        todos: &[ArchivedTodo],
        archive: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let reminders = archive.records::<crate::reminder::archive::Section>()?;
        let reminders_by_id = reminders
            .iter()
            .map(|reminder| (reminder.archive_id.as_str(), reminder))
            .collect::<HashMap<_, _>>();
        let mut seen = std::collections::HashSet::new();
        for todo in todos {
            todo.validate()?;
            if !seen.insert(todo.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("todo relationship"));
            }
            if let Some(reminder_id) = todo.notification_reminder_id.as_deref() {
                let reminder = reminders_by_id
                    .get(reminder_id)
                    .ok_or(UserDataError::InvalidArchive("todo relationship"))?;
                if todo.status != "open"
                    || todo.due_at_unix != Some(reminder.due_at_unix)
                    || reminder.status != "pending"
                {
                    return Err(UserDataError::InvalidArchive("todo notification"));
                }
            }
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        todos: &'a [ArchivedTodo],
        ids: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move {
            let map = restore(
                transaction,
                user_id,
                todos,
                ids.map(crate::reminder::archive::Section::NAME),
            )
            .await?;
            ids.record(Self::NAME, map);
            Ok(())
        })
    }
}
