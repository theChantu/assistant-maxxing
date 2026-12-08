//! Recording project notes and reading a project's catch-up.

use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};

use super::{
    ProjectStore, ScalarI64, ScalarString, fetch_project, fetch_project_model, hash,
    insert_receipt, is_foreign_key_error, payload_hash, replay_receipt, require_active_user,
    timestamp, validate_mutable,
};
use crate::{
    identity::UserId,
    project::{
        MAX_PROJECT_RESOURCES_PER_KIND, ProjectError, ProjectId, ProjectMutationOutcome,
        notes::{
            Bounded, CATCH_UP_TODOS, CatchUpTodo, MAX_NOTES_PER_PROJECT, NewProjectNote, NoteKind,
            NoteLink, NoteSource, ProjectCatchUp, ProjectNote, Settlement, group_notes,
        },
        validate_idempotency_key,
    },
    todo::TodoPriority,
};

#[derive(FromQueryResult)]
struct NoteRow {
    id: String,
    kind: String,
    content: String,
    source_conversation_id: String,
    source_message_id: String,
    source_role: String,
    created_at_unix: i64,
    settles_note_id: Option<String>,
    settlement: Option<String>,
    settles_at_unix: Option<i64>,
    settled_by_id: Option<String>,
    settled_by_settlement: Option<String>,
    settled_by_at_unix: Option<i64>,
}

/// Every note with the links that still exist in both directions.
const NOTE_COLUMNS: &str = "SELECT n.id, n.kind, n.content, n.source_conversation_id, \
     n.source_message_id, m.role AS source_role, n.created_at_unix, \
     CASE WHEN settled.id IS NULL THEN NULL ELSE n.settles_note_id END AS settles_note_id, \
     n.settlement, n.created_at_unix AS settles_at_unix, \
     settler.id AS settled_by_id, settler.settlement AS settled_by_settlement, \
     settler.created_at_unix AS settled_by_at_unix \
     FROM project_notes n \
     JOIN messages m ON m.id = n.source_message_id AND m.user_id = n.user_id \
     LEFT JOIN project_notes settled ON settled.id = n.settles_note_id \
     LEFT JOIN project_notes settler ON settler.settles_note_id = n.id";

impl NoteRow {
    fn into_note(self) -> Result<ProjectNote, ProjectError> {
        let link = |id: Option<String>, settlement: Option<String>, at: Option<i64>| match (
            id, settlement, at,
        ) {
            (Some(note_id), Some(settlement), Some(at)) => Ok(Some(NoteLink {
                note_id,
                settlement: settlement.parse()?,
                at: timestamp(at)?,
            })),
            _ => Ok::<_, ProjectError>(None),
        };
        Ok(ProjectNote {
            kind: self.kind.parse()?,
            created_at: timestamp(self.created_at_unix)?,
            settles: link(self.settles_note_id, self.settlement, self.settles_at_unix)?,
            settled_by: link(
                self.settled_by_id,
                self.settled_by_settlement,
                self.settled_by_at_unix,
            )?,
            id: self.id,
            content: self.content,
            source_conversation_id: self.source_conversation_id,
            source_message_id: self.source_message_id,
            source_role: self.source_role,
        })
    }
}

#[derive(FromQueryResult)]
struct SourceRow {
    conversation_id: String,
    role: String,
    created_at_unix: i64,
    excerpt: String,
    attached_project: Option<String>,
}

#[derive(FromQueryResult)]
struct TodoRow {
    id: String,
    title: String,
    priority: Option<String>,
    due_at_unix: Option<i64>,
}

impl ProjectStore {
    /// One of the owner's messages that a note may cite: a user or assistant message with text.
    pub(crate) async fn note_source(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<Option<NoteSource>, ProjectError> {
        require_active_user(&self.db, user_id).await?;
        let row = SourceRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT m.conversation_id, m.role, m.created_at_unix, substr(m.content, 1, 160) AS excerpt, \
             pc.project_id AS attached_project FROM messages m \
             LEFT JOIN project_conversations pc \
             ON pc.conversation_id = m.conversation_id AND pc.user_id = m.user_id \
             WHERE m.id = ? AND m.user_id = ? AND m.role IN ('user', 'assistant') \
             AND m.content IS NOT NULL AND m.content != ''",
            [message_id.into(), user_id.as_i64().into()],
        ))
        .one(&self.db)
        .await?;
        row.map(|row| {
            Ok(NoteSource {
                conversation_id: row.conversation_id,
                role: row.role,
                created_at: timestamp(row.created_at_unix)?,
                excerpt: row.excerpt,
                attached_project: row.attached_project.map(|id| id.parse()).transpose()?,
            })
        })
        .transpose()
    }

    /// One of the owner's notes, with its current links.
    pub(crate) async fn note(
        &self,
        user_id: UserId,
        note_id: &str,
    ) -> Result<Option<(ProjectId, ProjectNote)>, ProjectError> {
        #[derive(FromQueryResult)]
        struct ProjectOf {
            value: String,
        }
        require_active_user(&self.db, user_id).await?;
        let Some(project) = ProjectOf::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT project_id AS value FROM project_notes WHERE id = ? AND user_id = ?",
            [note_id.into(), user_id.as_i64().into()],
        ))
        .one(&self.db)
        .await?
        else {
            return Ok(None);
        };
        let note = NoteRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!("{NOTE_COLUMNS} WHERE n.id = ? AND n.user_id = ?"),
            [note_id.into(), user_id.as_i64().into()],
        ))
        .one(&self.db)
        .await?
        .ok_or(ProjectError::NoteNotFound)?
        .into_note()?;
        Ok(Some((project.value.parse()?, note)))
    }

    /// All of a project's notes, oldest first.
    pub(crate) async fn notes(
        &self,
        user_id: UserId,
        project_id: ProjectId,
    ) -> Result<Vec<ProjectNote>, ProjectError> {
        require_active_user(&self.db, user_id).await?;
        fetch_project_model(&self.db, user_id, project_id)
            .await?
            .ok_or(ProjectError::NotFound)?;
        project_notes(&self.db, user_id, project_id).await
    }

    /// Records an approved note. The source conversation is attached to the project when it
    /// belongs to no project yet, so the project's history search finds the exchange.
    pub(crate) async fn record_note(
        &self,
        user_id: UserId,
        project_id: ProjectId,
        expected_revision: u64,
        note: &NewProjectNote,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        validate_idempotency_key(idempotency_key)?;
        note.validate()?;
        let content = note.content.trim();
        let (settled_id, settlement) = match &note.settles {
            Some((id, settlement)) => (Some(id.as_str()), Some(*settlement)),
            None => (None, None),
        };
        let payload_hash = payload_hash(&[
            "note",
            &project_id.to_string(),
            &expected_revision.to_string(),
            note.kind.as_str(),
            content,
            &note.source_message_id,
            settled_id.unwrap_or(""),
            settlement.map_or("", Settlement::as_str),
        ]);
        let key_hash = hash(idempotency_key.as_bytes());
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, &payload_hash, "note").await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let current = fetch_project_model(&transaction, user_id, project_id)
            .await?
            .ok_or(ProjectError::NotFound)?;
        validate_mutable(&current, expected_revision)?;
        let conversation_id = ScalarString::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT conversation_id AS value FROM messages WHERE id = ? AND user_id = ? \
             AND role IN ('user', 'assistant') AND content IS NOT NULL AND content != ''",
            [
                note.source_message_id.clone().into(),
                user_id.as_i64().into(),
            ],
        ))
        .one(&transaction)
        .await?
        .ok_or(ProjectError::NoteSourceNotFound)?
        .value;
        if let (Some(id), Some(settlement)) = (settled_id, settlement) {
            check_settlement(&transaction, user_id, project_id, id, settlement).await?;
        }
        let count = count(
            &transaction,
            "SELECT COUNT(*) AS value FROM project_notes WHERE project_id = ? AND user_id = ?",
            project_id,
            user_id,
        )
        .await?;
        if count >= MAX_NOTES_PER_PROJECT {
            return Err(ProjectError::NoteLimit);
        }
        let inserted = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO project_notes (id, user_id, project_id, kind, content, \
                 source_conversation_id, source_message_id, settles_note_id, settlement, \
                 created_at_unix) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                [
                    uuid::Uuid::new_v4().to_string().into(),
                    user_id.as_i64().into(),
                    project_id.to_string().into(),
                    note.kind.as_str().into(),
                    content.into(),
                    conversation_id.clone().into(),
                    note.source_message_id.clone().into(),
                    settled_id.map(str::to_owned).into(),
                    settlement.map(|value| value.as_str().to_owned()).into(),
                    now.timestamp().into(),
                ],
            ))
            .await;
        match inserted {
            Ok(_) => {}
            Err(error) if error.to_string().contains("UNIQUE constraint failed") => {
                return Err(ProjectError::NoteAlreadySettled);
            }
            Err(error) if is_foreign_key_error(&error) => {
                return Err(ProjectError::NoteSourceNotFound);
            }
            Err(error) => return Err(error.into()),
        }
        attach_unclaimed_conversation(&transaction, user_id, project_id, &conversation_id, now)
            .await?;
        let next_revision = expected_revision
            .checked_add(1)
            .ok_or(ProjectError::InvalidStoredValue("project revision"))?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE projects SET revision = ?, updated_at_unix = ? WHERE id = ? AND user_id = ?",
                [
                    i64::try_from(next_revision)
                        .map_err(|_| ProjectError::InvalidStoredValue("project revision"))?
                        .into(),
                    now.timestamp().into(),
                    project_id.to_string().into(),
                    user_id.as_i64().into(),
                ],
            ))
            .await?;
        insert_receipt(
            &transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "note",
            project_id,
            next_revision,
            now,
        )
        .await?;
        let project = fetch_project(&transaction, user_id, project_id)
            .await?
            .ok_or(ProjectError::InvalidStoredValue("updated project"))?;
        transaction.commit().await?;
        Ok(ProjectMutationOutcome::Applied(project))
    }

    /// "Where did we leave off?" for one of the owner's projects.
    pub(crate) async fn catch_up(
        &self,
        user_id: UserId,
        project_id: ProjectId,
        now: DateTime<Utc>,
    ) -> Result<ProjectCatchUp, ProjectError> {
        require_active_user(&self.db, user_id).await?;
        let project = fetch_project(&self.db, user_id, project_id)
            .await?
            .ok_or(ProjectError::NotFound)?;
        let (decisions, open, settled) =
            group_notes(project_notes(&self.db, user_id, project_id).await?);
        let todo_rows = TodoRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT t.id, t.title, t.priority, t.due_at_unix FROM project_todos pt \
             JOIN todos t ON t.id = pt.todo_id AND t.user_id = pt.user_id \
             WHERE pt.project_id = ? AND pt.user_id = ? AND t.status = 'open' \
             ORDER BY CASE t.priority WHEN 'high' THEN 0 WHEN 'medium' THEN 1 \
             WHEN 'low' THEN 2 ELSE 3 END, t.due_at_unix IS NULL, t.due_at_unix, t.id",
            [project_id.to_string().into(), user_id.as_i64().into()],
        ))
        .all(&self.db)
        .await?;
        let mut todos = Vec::with_capacity(todo_rows.len());
        for row in todo_rows {
            let due_at = row.due_at_unix.map(timestamp).transpose()?;
            todos.push(CatchUpTodo {
                id: row.id,
                title: row.title,
                priority: row
                    .priority
                    .map(|value| {
                        TodoPriority::try_from(value.as_str())
                            .map_err(|_| ProjectError::InvalidStoredValue("todo priority"))
                    })
                    .transpose()?,
                overdue: due_at.is_some_and(|due| due < now),
                due_at,
            });
        }
        let latest = ScalarI64::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT MAX(m.created_at_unix) AS value FROM messages m \
             JOIN project_conversations pc \
             ON pc.conversation_id = m.conversation_id AND pc.user_id = m.user_id \
             WHERE pc.project_id = ? AND pc.user_id = ? AND m.role IN ('user', 'assistant') \
             HAVING MAX(m.created_at_unix) IS NOT NULL",
            [project_id.to_string().into(), user_id.as_i64().into()],
        ))
        .one(&self.db)
        .await?;
        Ok(ProjectCatchUp {
            project,
            decisions,
            open,
            settled,
            todos: Bounded::take(todos, CATCH_UP_TODOS),
            latest_exchange_at: latest.map(|row| timestamp(row.value)).transpose()?,
        })
    }
}

async fn project_notes<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    project_id: ProjectId,
) -> Result<Vec<ProjectNote>, ProjectError> {
    NoteRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        format!(
            "{NOTE_COLUMNS} WHERE n.project_id = ? AND n.user_id = ? ORDER BY n.created_at_unix, n.rowid"
        ),
        [project_id.to_string().into(), user_id.as_i64().into()],
    ))
    .all(connection)
    .await?
    .into_iter()
    .map(NoteRow::into_note)
    .collect()
}

/// A decision settles an existing, unsettled note of the same project in a way that fits it.
async fn check_settlement<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    project_id: ProjectId,
    note_id: &str,
    settlement: Settlement,
) -> Result<(), ProjectError> {
    #[derive(FromQueryResult)]
    struct Settled {
        kind: String,
        settled: i64,
    }
    let settled = Settled::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT n.kind, EXISTS (SELECT 1 FROM project_notes s WHERE s.settles_note_id = n.id) \
         AS settled FROM project_notes n WHERE n.id = ? AND n.user_id = ? AND n.project_id = ?",
        [
            note_id.into(),
            user_id.as_i64().into(),
            project_id.to_string().into(),
        ],
    ))
    .one(connection)
    .await?
    .ok_or(ProjectError::NoteNotFound)?;
    let kind: NoteKind = settled.kind.parse()?;
    if !settlement.applies_to(kind) {
        return Err(ProjectError::InvalidSettlement);
    }
    if settled.settled != 0 {
        return Err(ProjectError::NoteAlreadySettled);
    }
    Ok(())
}

async fn attach_unclaimed_conversation<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    project_id: ProjectId,
    conversation_id: &str,
    now: DateTime<Utc>,
) -> Result<(), ProjectError> {
    let attached = count_where(
        connection,
        "SELECT COUNT(*) AS value FROM project_conversations WHERE user_id = ? AND conversation_id = ?",
        [user_id.as_i64().into(), conversation_id.into()],
    )
    .await?;
    let in_project = count(
        connection,
        "SELECT COUNT(*) AS value FROM project_conversations WHERE project_id = ? AND user_id = ?",
        project_id,
        user_id,
    )
    .await?;
    if attached == 0 && in_project < MAX_PROJECT_RESOURCES_PER_KIND {
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO project_conversations (project_id, user_id, conversation_id, attached_at_unix) \
                 VALUES (?, ?, ?, ?)",
                [
                    project_id.to_string().into(),
                    user_id.as_i64().into(),
                    conversation_id.into(),
                    now.timestamp().into(),
                ],
            ))
            .await?;
    }
    Ok(())
}

async fn count<C: ConnectionTrait>(
    connection: &C,
    sql: &str,
    project_id: ProjectId,
    user_id: UserId,
) -> Result<u64, ProjectError> {
    count_where(
        connection,
        sql,
        [project_id.to_string().into(), user_id.as_i64().into()],
    )
    .await
}

async fn count_where<C: ConnectionTrait>(
    connection: &C,
    sql: &str,
    values: [sea_orm::Value; 2],
) -> Result<u64, ProjectError> {
    let row = ScalarI64::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        sql,
        values,
    ))
    .one(connection)
    .await?
    .ok_or(ProjectError::InvalidStoredValue("count"))?;
    u64::try_from(row.value).map_err(|_| ProjectError::InvalidStoredValue("count"))
}
