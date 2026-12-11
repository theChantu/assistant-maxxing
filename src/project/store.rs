use std::cmp::Reverse;

use chrono::{DateTime, TimeDelta, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    FromQueryResult, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, SqliteTransactionMode,
    Statement, TransactionOptions, TransactionTrait, sea_query::Expr,
};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::SqlitePool;

use crate::{
    entity::project as project_entity,
    identity::UserId,
    todo::{TodoId, TodoPriority},
};

use super::{
    MAX_ACTIVE_PROJECTS, MAX_LIST_LIMIT, MAX_PROJECT_RESOURCES_PER_KIND, PROJECT_STALLED_DAYS,
    Project, ProjectDetails, ProjectError, ProjectHealth, ProjectId, ProjectListFilter,
    ProjectMutationOutcome, ProjectMutationReceipt, ProjectNextAction, ProjectResourceInfo,
    ProjectResourceKind, ProjectResources, ProjectReviewItem, ProjectReviewStatus, ProjectStatus,
    validate_idempotency_key, validate_name,
};

mod notes;

#[derive(Clone, Debug)]
pub(crate) struct ProjectStore {
    db: DatabaseConnection,
}

impl ProjectStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    /// The shared database connection, for stores that live alongside projects.
    pub(crate) fn connection(&self) -> DatabaseConnection {
        self.db.clone()
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, ProjectError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
    }

    pub(crate) async fn create(
        &self,
        user_id: UserId,
        name: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        let name = validate_name(name)?;
        validate_idempotency_key(idempotency_key)?;
        let key_hash = hash(idempotency_key.as_bytes());
        let payload_hash = payload_hash(&["create", &name]);
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, &payload_hash, "create").await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let count = project_entity::Entity::find()
            .filter(project_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(project_entity::Column::Status.eq("active"))
            .count(&transaction)
            .await?;
        if count >= MAX_ACTIVE_PROJECTS {
            return Err(ProjectError::ActiveLimit);
        }
        let id = ProjectId::new();
        project_entity::Entity::insert(project_entity::ActiveModel {
            id: Set(id.to_string()),
            user_id: Set(user_id.as_i64()),
            revision: Set(1),
            name: Set(name),
            status: Set("active".to_owned()),
            created_at_unix: Set(now.timestamp()),
            updated_at_unix: Set(now.timestamp()),
            archived_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
        .await?;
        insert_receipt(
            &transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "create",
            id,
            1,
            now,
        )
        .await?;
        let project = fetch_project(&transaction, user_id, id)
            .await?
            .ok_or(ProjectError::InvalidStoredValue("inserted project"))?;
        transaction.commit().await?;
        Ok(ProjectMutationOutcome::Applied(project))
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        filter: ProjectListFilter,
        limit: u32,
    ) -> Result<Vec<Project>, ProjectError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(ProjectError::InvalidListLimit);
        }
        require_active_user(&self.db, user_id).await?;
        let mut query = project_entity::Entity::find()
            .filter(project_entity::Column::UserId.eq(user_id.as_i64()))
            .order_by_desc(project_entity::Column::UpdatedAtUnix)
            .order_by_asc(project_entity::Column::Id)
            .limit(u64::from(limit));
        query = match filter {
            ProjectListFilter::Active => query.filter(project_entity::Column::Status.eq("active")),
            ProjectListFilter::Archived => {
                query.filter(project_entity::Column::Status.eq("archived"))
            }
            ProjectListFilter::All => query,
        };
        query
            .all(&self.db)
            .await?
            .into_iter()
            .map(project_from_model)
            .collect()
    }

    /// The active project a conversation is attached to. A conversation in an archived project
    /// belongs to no project: the project's memories no longer apply there.
    pub(crate) async fn conversation_project(
        &self,
        user_id: UserId,
        conversation_id: &str,
    ) -> Result<Option<Project>, ProjectError> {
        let attached = project_entity::Entity::find()
            .filter(project_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(project_entity::Column::Status.eq("active"))
            .filter(Expr::cust_with_values(
                "id IN (SELECT project_id FROM project_conversations \
                 WHERE user_id = ? AND conversation_id = ?)",
                [
                    sea_orm::Value::from(user_id.as_i64()),
                    conversation_id.into(),
                ],
            ))
            .one(&self.db)
            .await?;
        attached.map(project_from_model).transpose()
    }

    /// The project's most recently active attached conversation and when it was last active
    /// (its latest message, or when it was attached if it has none).
    pub(crate) async fn latest_conversation(
        &self,
        user_id: UserId,
        project_id: ProjectId,
    ) -> Result<Option<(String, DateTime<Utc>)>, ProjectError> {
        #[derive(FromQueryResult)]
        struct Row {
            conversation_id: String,
            active_at_unix: i64,
        }
        let row = Row::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT pc.conversation_id, \
             COALESCE(MAX(m.created_at_unix), pc.attached_at_unix) AS active_at_unix \
             FROM project_conversations pc \
             LEFT JOIN messages m ON m.conversation_id = pc.conversation_id \
                 AND m.user_id = pc.user_id AND m.role IN ('user', 'assistant') \
             WHERE pc.project_id = ? AND pc.user_id = ? \
             GROUP BY pc.conversation_id, pc.attached_at_unix \
             ORDER BY active_at_unix DESC, pc.conversation_id LIMIT 1",
            [project_id.to_string().into(), user_id.as_i64().into()],
        ))
        .one(&self.db)
        .await?;
        row.map(|row| Ok((row.conversation_id, timestamp(row.active_at_unix)?)))
            .transpose()
    }

    pub(crate) async fn show(
        &self,
        user_id: UserId,
        id: ProjectId,
    ) -> Result<ProjectDetails, ProjectError> {
        require_active_user(&self.db, user_id).await?;
        let project = fetch_project(&self.db, user_id, id)
            .await?
            .ok_or(ProjectError::NotFound)?;
        let resources = ProjectResources {
            todo_ids: resource_ids(&self.db, user_id, id, ProjectResourceKind::Todo).await?,
            reminder_ids: resource_ids(&self.db, user_id, id, ProjectResourceKind::Reminder)
                .await?,
            memory_ids: resource_ids(&self.db, user_id, id, ProjectResourceKind::Memory).await?,
            routine_ids: resource_ids(&self.db, user_id, id, ProjectResourceKind::Routine).await?,
            conversation_ids: resource_ids(
                &self.db,
                user_id,
                id,
                ProjectResourceKind::Conversation,
            )
            .await?,
        };
        Ok(ProjectDetails { project, resources })
    }

    pub(crate) async fn rename(
        &self,
        user_id: UserId,
        id: ProjectId,
        expected_revision: u64,
        name: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        let name = validate_name(name)?;
        self.mutate_project(
            user_id,
            id,
            expected_revision,
            idempotency_key,
            "rename",
            &payload_hash(&[
                "rename",
                &id.to_string(),
                &expected_revision.to_string(),
                &name,
            ]),
            now,
            |model| {
                model.name = Set(name);
            },
        )
        .await
    }

    pub(crate) async fn archive(
        &self,
        user_id: UserId,
        id: ProjectId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        self.mutate_project(
            user_id,
            id,
            expected_revision,
            idempotency_key,
            "archive",
            &payload_hash(&["archive", &id.to_string(), &expected_revision.to_string()]),
            now,
            |model| {
                model.status = Set("archived".to_owned());
                model.archived_at_unix = Set(Some(now.timestamp()));
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn mutate_project<F>(
        &self,
        user_id: UserId,
        id: ProjectId,
        expected_revision: u64,
        idempotency_key: &str,
        action: &'static str,
        payload_hash: &str,
        now: DateTime<Utc>,
        mutate: F,
    ) -> Result<ProjectMutationOutcome, ProjectError>
    where
        F: FnOnce(&mut project_entity::ActiveModel),
    {
        validate_idempotency_key(idempotency_key)?;
        let key_hash = hash(idempotency_key.as_bytes());
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, payload_hash, action).await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let current = fetch_project_model(&transaction, user_id, id)
            .await?
            .ok_or(ProjectError::NotFound)?;
        validate_mutable(&current, expected_revision)?;
        let next_revision = expected_revision
            .checked_add(1)
            .ok_or(ProjectError::InvalidStoredValue("project revision"))?;
        let mut active: project_entity::ActiveModel = current.into();
        active.revision = Set(i64::try_from(next_revision)
            .map_err(|_| ProjectError::InvalidStoredValue("project revision"))?);
        active.updated_at_unix = Set(now.timestamp());
        mutate(&mut active);
        project_entity::Entity::update(active)
            .exec(&transaction)
            .await?;
        insert_receipt(
            &transaction,
            user_id,
            &key_hash,
            payload_hash,
            action,
            id,
            next_revision,
            now,
        )
        .await?;
        let project = fetch_project(&transaction, user_id, id)
            .await?
            .ok_or(ProjectError::InvalidStoredValue("updated project"))?;
        transaction.commit().await?;
        Ok(ProjectMutationOutcome::Applied(project))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn attach(
        &self,
        user_id: UserId,
        project_id: ProjectId,
        expected_revision: u64,
        kind: ProjectResourceKind,
        resource_id: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        self.change_membership(
            user_id,
            project_id,
            expected_revision,
            kind,
            resource_id,
            idempotency_key,
            now,
            true,
        )
        .await
    }

    /// Describes one of the owner's resources for a confirmation: a short label and the project
    /// it is attached to, if any. `None` when the owner has no such resource.
    pub(crate) async fn resource(
        &self,
        user_id: UserId,
        kind: ProjectResourceKind,
        resource_id: &str,
    ) -> Result<Option<ProjectResourceInfo>, ProjectError> {
        let resource_id = resource_id.trim();
        if uuid::Uuid::parse_str(resource_id).is_err() {
            return Ok(None);
        }
        let label_sql = match kind {
            ProjectResourceKind::Todo => {
                "SELECT title AS value FROM todos WHERE user_id = ? AND id = ?"
            }
            ProjectResourceKind::Reminder => {
                "SELECT content AS value FROM reminders WHERE user_id = ? AND id = ?"
            }
            ProjectResourceKind::Memory => {
                "SELECT content AS value FROM memories WHERE user_id = ? AND id = ?"
            }
            ProjectResourceKind::Routine => {
                "SELECT automations.content AS value FROM agent_routines \
                 JOIN automations ON automations.id = agent_routines.automation_id \
                 AND automations.user_id = agent_routines.user_id \
                 WHERE agent_routines.user_id = ? AND agent_routines.automation_id = ?"
            }
            // The owner's first message, dated, so the card shows which conversation it is.
            ProjectResourceKind::Conversation => {
                "SELECT date(c.created_at_unix, 'unixepoch') || ': ' || COALESCE(( \
                 SELECT m.content FROM messages m WHERE m.conversation_id = c.id \
                 AND m.user_id = c.user_id AND m.role = 'user' ORDER BY m.sequence LIMIT 1), \
                 '(no messages yet)') AS value FROM conversations c WHERE c.user_id = ? AND c.id = ?"
            }
        };
        let values = [user_id.as_i64().into(), resource_id.into()];
        let Some(label) = ScalarString::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            label_sql,
            values.clone(),
        ))
        .one(&self.db)
        .await?
        else {
            return Ok(None);
        };
        let project_id = ScalarString::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!(
                "SELECT project_id AS value FROM {} WHERE user_id = ? AND {} = ?",
                kind.table(),
                kind.resource_column()
            ),
            values,
        ))
        .one(&self.db)
        .await?
        .map(|row| {
            row.value
                .parse()
                .map_err(|_| ProjectError::InvalidStoredValue("project resource project"))
        })
        .transpose()?;
        Ok(Some(ProjectResourceInfo {
            label: short_label(&label.value),
            project_id,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn detach(
        &self,
        user_id: UserId,
        project_id: ProjectId,
        expected_revision: u64,
        kind: ProjectResourceKind,
        resource_id: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        self.change_membership(
            user_id,
            project_id,
            expected_revision,
            kind,
            resource_id,
            idempotency_key,
            now,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn change_membership(
        &self,
        user_id: UserId,
        project_id: ProjectId,
        expected_revision: u64,
        kind: ProjectResourceKind,
        resource_id: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
        attach: bool,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        validate_idempotency_key(idempotency_key)?;
        let resource_id = resource_id.trim();
        if uuid::Uuid::parse_str(resource_id).is_err() {
            return Err(ProjectError::ResourceNotFound);
        }
        let action = if attach { "attach" } else { "detach" };
        let payload_hash = payload_hash(&[
            action,
            &project_id.to_string(),
            &expected_revision.to_string(),
            kind.as_str(),
            resource_id,
        ]);
        let key_hash = hash(idempotency_key.as_bytes());
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, &payload_hash, action).await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let current = fetch_project_model(&transaction, user_id, project_id)
            .await?
            .ok_or(ProjectError::NotFound)?;
        validate_mutable(&current, expected_revision)?;
        let table = kind.table();
        let column = kind.resource_column();
        let existing = ScalarString::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!("SELECT project_id AS value FROM {table} WHERE user_id = ? AND {column} = ?"),
            [user_id.as_i64().into(), resource_id.into()],
        ))
        .one(&transaction)
        .await?;
        if attach {
            if existing.is_some() {
                return Err(ProjectError::ResourceAlreadyAttached);
            }
            let count = ScalarI64::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!(
                    "SELECT COUNT(*) AS value FROM {table} WHERE project_id = ? AND user_id = ?"
                ),
                [project_id.to_string().into(), user_id.as_i64().into()],
            ))
            .one(&transaction)
            .await?
            .ok_or(ProjectError::InvalidStoredValue("project resource count"))?
            .value;
            if u64::try_from(count)
                .map_err(|_| ProjectError::InvalidStoredValue("project resource count"))?
                >= MAX_PROJECT_RESOURCES_PER_KIND
            {
                return Err(ProjectError::ResourceLimit);
            }
            let result = transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    format!("INSERT INTO {table} (project_id, user_id, {column}, attached_at_unix) VALUES (?, ?, ?, ?)"),
                    [
                        project_id.to_string().into(),
                        user_id.as_i64().into(),
                        resource_id.into(),
                        now.timestamp().into(),
                    ],
                ))
                .await;
            match result {
                Ok(_) => {}
                Err(error) if is_foreign_key_error(&error) => {
                    return Err(ProjectError::ResourceNotFound);
                }
                Err(error) if is_resource_limit_error(&error) => {
                    return Err(ProjectError::ResourceLimit);
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            match existing {
                Some(row) if row.value == project_id.to_string() => {}
                _ => return Err(ProjectError::ResourceNotAttached),
            }
            transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    format!(
                        "DELETE FROM {table} WHERE project_id = ? AND user_id = ? AND {column} = ?"
                    ),
                    [
                        project_id.to_string().into(),
                        user_id.as_i64().into(),
                        resource_id.into(),
                    ],
                ))
                .await?;
        }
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
            action,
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

    pub(crate) async fn dashboard(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<Vec<ProjectHealth>, ProjectError> {
        let projects = self
            .list(user_id, ProjectListFilter::Active, MAX_LIST_LIMIT)
            .await?;
        let mut output = Vec::with_capacity(projects.len());
        for project in projects {
            let row = HealthRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"SELECT
                    (SELECT COUNT(*) FROM project_todos pt JOIN todos t ON t.id = pt.todo_id AND t.user_id = pt.user_id WHERE pt.project_id = ? AND pt.user_id = ? AND t.status = 'open') AS open_todos,
                    (SELECT COUNT(*) FROM project_todos pt JOIN todos t ON t.id = pt.todo_id AND t.user_id = pt.user_id WHERE pt.project_id = ? AND pt.user_id = ? AND t.status = 'completed') AS completed_todos,
                    (SELECT COUNT(*) FROM project_todos pt JOIN todos t ON t.id = pt.todo_id AND t.user_id = pt.user_id WHERE pt.project_id = ? AND pt.user_id = ? AND t.status = 'open' AND t.due_at_unix < ?) AS overdue_todos,
                    (SELECT COUNT(*) FROM project_reminders pr JOIN reminders r ON r.id = pr.reminder_id AND r.user_id = pr.user_id WHERE pr.project_id = ? AND pr.user_id = ? AND r.status IN ('pending', 'retry_waiting', 'sending')) AS active_reminders,
                    (SELECT COUNT(*) FROM project_memories pm WHERE pm.project_id = ? AND pm.user_id = ?) AS memories,
                    (SELECT COUNT(*) FROM project_routines pr WHERE pr.project_id = ? AND pr.user_id = ?) AS routines,
                    (SELECT COUNT(*) FROM project_routines pr
                        JOIN automations a ON a.id = pr.automation_id AND a.user_id = pr.user_id
                        WHERE pr.project_id = ? AND pr.user_id = ? AND (
                            a.status = 'needs_attention'
                            OR (a.status = 'active' AND (
                                SELECT runs.status FROM agent_runs AS runs
                                WHERE runs.automation_id = a.id AND runs.user_id = a.user_id
                                ORDER BY runs.created_at_unix DESC, runs.id DESC LIMIT 1
                            ) = 'failed')
                        )) AS attention_routines"#,
                health_values(project.id, user_id, now),
            ))
            .one(&self.db)
            .await?
            .ok_or(ProjectError::InvalidStoredValue("project health"))?;
            output.push(ProjectHealth {
                project,
                open_todos: as_u64(row.open_todos, "open todo count")?,
                completed_todos: as_u64(row.completed_todos, "completed todo count")?,
                overdue_todos: as_u64(row.overdue_todos, "overdue todo count")?,
                active_reminders: as_u64(row.active_reminders, "active reminder count")?,
                memories: as_u64(row.memories, "memory count")?,
                routines: as_u64(row.routines, "routine count")?,
                attention_routines: as_u64(row.attention_routines, "attention routine count")?,
            });
        }
        Ok(output)
    }

    pub(crate) async fn review(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<Vec<ProjectReviewItem>, ProjectError> {
        let dashboard = self.dashboard(user_id, now).await?;
        let mut items = Vec::with_capacity(dashboard.len());
        for health in dashboard {
            let row = ReviewRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"WITH next_todo AS (
                    SELECT t.id AS todo_id, t.title AS todo_title, t.priority AS todo_priority,
                        t.due_at_unix AS todo_due_at_unix
                    FROM project_todos pt
                    JOIN todos t ON t.id = pt.todo_id AND t.user_id = pt.user_id
                    WHERE pt.project_id = ? AND pt.user_id = ? AND t.status = 'open'
                    ORDER BY CASE t.priority
                        WHEN 'high' THEN 0 WHEN 'medium' THEN 1
                        WHEN 'low' THEN 2 ELSE 3 END,
                        t.due_at_unix IS NULL, t.due_at_unix, t.updated_at_unix DESC, t.id
                    LIMIT 1
                )
                SELECT MAX(
                    p.updated_at_unix,
                    COALESCE((SELECT MAX(t.updated_at_unix) FROM project_todos pt JOIN todos t ON t.id = pt.todo_id AND t.user_id = pt.user_id WHERE pt.project_id = p.id AND pt.user_id = p.user_id), 0),
                    COALESCE((SELECT MAX(MAX(r.created_at_unix, COALESCE(r.delivered_at_unix, 0), COALESCE(r.failed_at_unix, 0), COALESCE(r.cancelled_at_unix, 0))) FROM project_reminders pr JOIN reminders r ON r.id = pr.reminder_id AND r.user_id = pr.user_id WHERE pr.project_id = p.id AND pr.user_id = p.user_id), 0),
                    COALESCE((SELECT MAX(m.updated_at_unix) FROM project_memories pm JOIN memories m ON m.id = pm.memory_id AND m.user_id = pm.user_id WHERE pm.project_id = p.id AND pm.user_id = p.user_id), 0),
                    COALESCE((SELECT MAX(a.updated_at_unix) FROM project_routines pr JOIN automations a ON a.id = pr.automation_id AND a.user_id = pr.user_id WHERE pr.project_id = p.id AND pr.user_id = p.user_id), 0),
                    COALESCE((SELECT MAX(MAX(runs.created_at_unix, COALESCE(runs.queued_at_unix, 0), COALESCE(runs.terminal_at_unix, 0))) FROM project_routines pr JOIN agent_runs runs ON runs.automation_id = pr.automation_id AND runs.user_id = pr.user_id WHERE pr.project_id = p.id AND pr.user_id = p.user_id), 0)
                ) AS latest_activity_unix,
                next_todo.todo_id, next_todo.todo_title, next_todo.todo_priority,
                next_todo.todo_due_at_unix
                FROM projects p LEFT JOIN next_todo ON 1 = 1
                WHERE p.id = ? AND p.user_id = ?"#,
                [
                    health.project.id.to_string().into(),
                    user_id.as_i64().into(),
                    health.project.id.to_string().into(),
                    user_id.as_i64().into(),
                ],
            ))
            .one(&self.db)
            .await?
            .ok_or(ProjectError::InvalidStoredValue("project review"))?;
            let latest_activity_at = timestamp(row.latest_activity_unix)?;
            let next_action = match (
                row.todo_id,
                row.todo_title,
                row.todo_priority,
                row.todo_due_at_unix,
            ) {
                (Some(id), Some(title), Some(priority), due_at) => Some(ProjectNextAction {
                    todo_id: id.parse::<TodoId>()?,
                    title,
                    priority: TodoPriority::try_from(priority.as_str())
                        .map_err(|_| ProjectError::InvalidStoredValue("todo priority"))?,
                    due_at: due_at.map(timestamp).transpose()?,
                }),
                (None, None, None, None) => None,
                _ => return Err(ProjectError::InvalidStoredValue("project next action")),
            };
            let status = review_status(&health, latest_activity_at, now);
            items.push(ProjectReviewItem {
                health,
                status,
                latest_activity_at,
                next_action,
            });
        }
        items.sort_by_key(|item| {
            (
                item.status.rank(),
                Reverse(item.health.overdue_todos),
                item.latest_activity_at,
                item.health.project.id.to_string(),
            )
        });
        Ok(items)
    }
}

fn health_values(
    project_id: ProjectId,
    user_id: UserId,
    now: DateTime<Utc>,
) -> Vec<sea_orm::Value> {
    let id = project_id.to_string();
    let user = user_id.as_i64();
    vec![
        id.clone().into(),
        user.into(),
        id.clone().into(),
        user.into(),
        id.clone().into(),
        user.into(),
        now.timestamp().into(),
        id.clone().into(),
        user.into(),
        id.clone().into(),
        user.into(),
        id.clone().into(),
        user.into(),
        id.into(),
        user.into(),
    ]
}

#[derive(FromQueryResult)]
struct ScalarI64 {
    value: i64,
}

/// The first line of a resource's text, cut to fit a one-line confirmation.
fn short_label(text: &str) -> String {
    const MAX_CHARS: usize = 80;
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= MAX_CHARS && !text.trim().contains('\n') {
        line.to_owned()
    } else {
        format!("{}…", line.chars().take(MAX_CHARS).collect::<String>())
    }
}

#[derive(FromQueryResult)]
struct ScalarString {
    value: String,
}

#[derive(FromQueryResult)]
struct ReceiptRow {
    payload_hash: String,
    action: String,
    project_id: String,
    resulting_revision: i64,
}

#[derive(FromQueryResult)]
struct HealthRow {
    open_todos: i64,
    completed_todos: i64,
    overdue_todos: i64,
    active_reminders: i64,
    memories: i64,
    routines: i64,
    attention_routines: i64,
}

#[derive(FromQueryResult)]
struct ReviewRow {
    latest_activity_unix: i64,
    todo_id: Option<String>,
    todo_title: Option<String>,
    todo_priority: Option<String>,
    todo_due_at_unix: Option<i64>,
}

fn review_status(
    health: &ProjectHealth,
    latest_activity_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> ProjectReviewStatus {
    if health.overdue_todos > 0 || health.attention_routines > 0 {
        ProjectReviewStatus::NeedsAttention
    } else if health.open_todos == 0 {
        ProjectReviewStatus::NoNextAction
    } else if latest_activity_at < now - TimeDelta::days(PROJECT_STALLED_DAYS) {
        ProjectReviewStatus::Stalled
    } else {
        ProjectReviewStatus::OnTrack
    }
}

fn validate_mutable(
    model: &project_entity::Model,
    expected_revision: u64,
) -> Result<(), ProjectError> {
    if model.status != "active" {
        return Err(ProjectError::Archived);
    }
    let actual = u64::try_from(model.revision)
        .map_err(|_| ProjectError::InvalidStoredValue("project revision"))?;
    if actual != expected_revision {
        return Err(ProjectError::StaleRevision {
            expected: expected_revision,
            actual,
        });
    }
    Ok(())
}

async fn fetch_project_model<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    id: ProjectId,
) -> Result<Option<project_entity::Model>, ProjectError> {
    Ok(project_entity::Entity::find_by_id(id.to_string())
        .filter(project_entity::Column::UserId.eq(user_id.as_i64()))
        .one(connection)
        .await?)
}

async fn fetch_project<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    id: ProjectId,
) -> Result<Option<Project>, ProjectError> {
    fetch_project_model(connection, user_id, id)
        .await?
        .map(project_from_model)
        .transpose()
}

fn project_from_model(model: project_entity::Model) -> Result<Project, ProjectError> {
    Ok(Project {
        id: model.id.parse()?,
        user_id: UserId::from_i64(model.user_id),
        revision: u64::try_from(model.revision)
            .map_err(|_| ProjectError::InvalidStoredValue("project revision"))?,
        name: model.name,
        status: ProjectStatus::try_from(model.status.as_str())?,
        created_at: timestamp(model.created_at_unix)?,
        updated_at: timestamp(model.updated_at_unix)?,
        archived_at: model.archived_at_unix.map(timestamp).transpose()?,
    })
}

async fn resource_ids<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    project_id: ProjectId,
    kind: ProjectResourceKind,
) -> Result<Vec<String>, ProjectError> {
    let rows = ScalarString::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        format!(
            "SELECT {} AS value FROM {} WHERE project_id = ? AND user_id = ? ORDER BY attached_at_unix, {}",
            kind.resource_column(),
            kind.table(),
            kind.resource_column()
        ),
        [project_id.to_string().into(), user_id.as_i64().into()],
    ))
    .all(connection)
    .await?;
    Ok(rows.into_iter().map(|row| row.value).collect())
}

async fn require_active_user<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), ProjectError> {
    let row = ScalarI64::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT id AS value FROM users WHERE id = ? AND status = 'active'",
        [user_id.as_i64().into()],
    ))
    .one(connection)
    .await?;
    if row.map(|row| row.value).is_some() {
        Ok(())
    } else {
        Err(ProjectError::Forbidden)
    }
}

async fn replay_receipt<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    key_hash: &str,
    payload_hash: &str,
    action: &str,
) -> Result<Option<ProjectMutationOutcome>, ProjectError> {
    let row = ReceiptRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT payload_hash, action, project_id, resulting_revision FROM project_mutation_receipts WHERE user_id = ? AND key_hash = ?",
        [user_id.as_i64().into(), key_hash.into()],
    ))
    .one(connection)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.payload_hash != payload_hash || row.action != action {
        return Ok(Some(ProjectMutationOutcome::IdempotencyConflict));
    }
    Ok(Some(ProjectMutationOutcome::Replayed(
        ProjectMutationReceipt {
            project_id: row.project_id.parse()?,
            resulting_revision: u64::try_from(row.resulting_revision)
                .map_err(|_| ProjectError::InvalidStoredValue("receipt revision"))?,
        },
    )))
}

#[allow(clippy::too_many_arguments)]
async fn insert_receipt<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    key_hash: &str,
    payload_hash: &str,
    action: &str,
    project_id: ProjectId,
    resulting_revision: u64,
    now: DateTime<Utc>,
) -> Result<(), ProjectError> {
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO project_mutation_receipts (user_id, key_hash, payload_hash, action, project_id, resulting_revision, created_at_unix) VALUES (?, ?, ?, ?, ?, ?, ?)",
            [
                user_id.as_i64().into(), key_hash.into(), payload_hash.into(), action.into(),
                project_id.to_string().into(),
                i64::try_from(resulting_revision)
                    .map_err(|_| ProjectError::InvalidStoredValue("receipt revision"))?.into(),
                now.timestamp().into(),
            ],
        ))
        .await?;
    Ok(())
}

fn payload_hash(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part.len().to_be_bytes());
        digest.update(part.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, ProjectError> {
    DateTime::from_timestamp(value, 0).ok_or(ProjectError::InvalidTimestamp)
}

fn as_u64(value: i64, field: &'static str) -> Result<u64, ProjectError> {
    u64::try_from(value).map_err(|_| ProjectError::InvalidStoredValue(field))
}

fn is_foreign_key_error(error: &sea_orm::DbErr) -> bool {
    error.to_string().contains("FOREIGN KEY constraint failed")
}

fn is_resource_limit_error(error: &sea_orm::DbErr) -> bool {
    error.to_string().contains("project resource limit reached")
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone};
    use sqlx::sqlite::SqliteConnectOptions;
    use uuid::Uuid;

    use crate::{
        identity::IdentityStore,
        storage::connect_with_options,
        transport::{ExternalId, Principal, Transport},
    };

    use super::*;

    #[tokio::test]
    async fn mutations_are_idempotent_revisioned_and_archive_is_terminal() {
        let (_directory, pool, owner) = test_database().await;
        let store = ProjectStore::new(pool);
        let created = applied(
            store
                .create(owner, "Launch", "create-key", now())
                .await
                .unwrap(),
        );
        assert_eq!(created.revision, 1);
        assert_eq!(created.name, "Launch");

        let replayed = store
            .create(owner, "Launch", "create-key", now())
            .await
            .unwrap();
        assert!(matches!(
            replayed,
            ProjectMutationOutcome::Replayed(ProjectMutationReceipt {
                project_id,
                resulting_revision: 1
            }) if project_id == created.id
        ));
        assert_eq!(
            store
                .create(owner, "Different", "create-key", now())
                .await
                .unwrap(),
            ProjectMutationOutcome::IdempotencyConflict
        );

        let renamed = applied(
            store
                .rename(owner, created.id, 1, "Launch v2", "rename-key", now())
                .await
                .unwrap(),
        );
        assert_eq!(renamed.revision, 2);
        assert!(matches!(
            store
                .rename(owner, created.id, 1, "stale", "stale-key", now())
                .await,
            Err(ProjectError::StaleRevision {
                expected: 1,
                actual: 2
            })
        ));
        let archived = applied(
            store
                .archive(owner, created.id, 2, "archive-key", now())
                .await
                .unwrap(),
        );
        assert_eq!(archived.status, ProjectStatus::Archived);
        assert!(matches!(
            store
                .rename(owner, created.id, 3, "No", "after-archive", now())
                .await,
            Err(ProjectError::Archived)
        ));
    }

    #[tokio::test]
    async fn attachments_are_owner_scoped_unique_and_feed_dashboard() {
        let (_directory, pool, owner) = test_database().await;
        let other = add_user(&pool, "other").await;
        let store = ProjectStore::new(pool.clone());
        let first = applied(store.create(owner, "First", "first", now()).await.unwrap());
        let second = applied(
            store
                .create(owner, "Second", "second", now())
                .await
                .unwrap(),
        );
        let todo_id = add_todo(&pool, owner, now() - TimeDelta::hours(1)).await;
        let other_todo_id = add_todo(&pool, other, now() - TimeDelta::hours(1)).await;

        let attached = applied(
            store
                .attach(
                    owner,
                    first.id,
                    1,
                    ProjectResourceKind::Todo,
                    &todo_id,
                    "attach",
                    now(),
                )
                .await
                .unwrap(),
        );
        assert_eq!(attached.revision, 2);
        assert!(matches!(
            store
                .attach(
                    owner,
                    second.id,
                    1,
                    ProjectResourceKind::Todo,
                    &todo_id,
                    "attach-second",
                    now(),
                )
                .await,
            Err(ProjectError::ResourceAlreadyAttached)
        ));
        assert!(matches!(
            store
                .attach(
                    owner,
                    first.id,
                    2,
                    ProjectResourceKind::Todo,
                    &other_todo_id,
                    "cross-owner",
                    now(),
                )
                .await,
            Err(ProjectError::ResourceNotFound)
        ));

        let details = store.show(owner, first.id).await.unwrap();
        assert_eq!(details.resources.todo_ids, vec![todo_id.clone()]);
        let dashboard = store.dashboard(owner, now()).await.unwrap();
        let health = dashboard
            .iter()
            .find(|item| item.project.id == first.id)
            .unwrap();
        assert_eq!(health.open_todos, 1);
        assert_eq!(health.overdue_todos, 1);

        let detached = applied(
            store
                .detach(
                    owner,
                    first.id,
                    2,
                    ProjectResourceKind::Todo,
                    &todo_id,
                    "detach",
                    now(),
                )
                .await
                .unwrap(),
        );
        assert_eq!(detached.revision, 3);
        assert!(
            store
                .show(owner, first.id)
                .await
                .unwrap()
                .resources
                .todo_ids
                .is_empty()
        );
    }

    #[tokio::test]
    async fn list_and_show_do_not_leak_cross_owner_projects() {
        let (_directory, pool, owner) = test_database().await;
        let other = add_user(&pool, "other").await;
        let store = ProjectStore::new(pool);
        let private = applied(
            store
                .create(other, "Private", "private", now())
                .await
                .unwrap(),
        );

        assert!(
            store
                .list(owner, ProjectListFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store.show(owner, private.id).await,
            Err(ProjectError::NotFound)
        ));
    }

    #[tokio::test]
    async fn membership_limit_is_enforced_by_store_and_schema() {
        let (_directory, pool, owner) = test_database().await;
        let store = ProjectStore::new(pool.clone());
        let project = applied(
            store
                .create(owner, "Bounded", "bounded", now())
                .await
                .unwrap(),
        );
        let mut todo_ids = Vec::new();
        for index in 0..=MAX_PROJECT_RESOURCES_PER_KIND {
            todo_ids.push(add_todo(&pool, owner, now() + TimeDelta::hours(index as i64)).await);
        }
        for todo_id in todo_ids
            .iter()
            .take(MAX_PROJECT_RESOURCES_PER_KIND as usize)
        {
            sqlx::query("INSERT INTO project_todos (project_id, user_id, todo_id, attached_at_unix) VALUES (?, ?, ?, ?)")
                .bind(project.id.to_string())
                .bind(owner.as_i64())
                .bind(todo_id)
                .bind(now().timestamp())
                .execute(&pool)
                .await
                .unwrap();
        }

        assert!(matches!(
            store
                .attach(
                    owner,
                    project.id,
                    1,
                    ProjectResourceKind::Todo,
                    todo_ids.last().unwrap(),
                    "over-limit",
                    now(),
                )
                .await,
            Err(ProjectError::ResourceLimit)
        ));
        assert!(
            sqlx::query("INSERT INTO project_todos (project_id, user_id, todo_id, attached_at_unix) VALUES (?, ?, ?, ?)")
                .bind(project.id.to_string())
                .bind(owner.as_i64())
                .bind(todo_ids.last().unwrap())
                .bind(now().timestamp())
                .execute(&pool)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn review_prioritizes_attention_missing_actions_and_stalled_projects() {
        let (_directory, pool, owner) = test_database().await;
        let store = ProjectStore::new(pool.clone());
        let old = now() - TimeDelta::days(PROJECT_STALLED_DAYS + 1);
        let attention = applied(
            store
                .create(owner, "Attention", "attention", now())
                .await
                .unwrap(),
        );
        let no_action = applied(
            store
                .create(owner, "No action", "no-action", now())
                .await
                .unwrap(),
        );
        let stalled = applied(
            store
                .create(owner, "Stalled", "stalled", old)
                .await
                .unwrap(),
        );
        let on_track = applied(
            store
                .create(owner, "On track", "on-track", now())
                .await
                .unwrap(),
        );
        let overdue = add_todo_with_activity(
            &pool,
            owner,
            Some(now() - TimeDelta::hours(1)),
            TodoPriority::High,
            now(),
            "Overdue",
        )
        .await;
        store
            .attach(
                owner,
                attention.id,
                1,
                ProjectResourceKind::Todo,
                &overdue,
                "attach-overdue",
                now(),
            )
            .await
            .unwrap();
        let stale_todo = add_todo_with_activity(
            &pool,
            owner,
            None,
            TodoPriority::Medium,
            old,
            "Old next action",
        )
        .await;
        attach_todo_direct(&pool, owner, stalled.id, &stale_todo, old).await;
        let low = add_todo_with_activity(
            &pool,
            owner,
            Some(now() + TimeDelta::days(1)),
            TodoPriority::Low,
            now(),
            "Low action",
        )
        .await;
        let high =
            add_todo_with_activity(&pool, owner, None, TodoPriority::High, now(), "High action")
                .await;
        attach_todo_direct(&pool, owner, on_track.id, &low, now()).await;
        attach_todo_direct(&pool, owner, on_track.id, &high, now()).await;

        let review = store.review(owner, now()).await.unwrap();

        assert_eq!(
            review.iter().map(|item| item.status).collect::<Vec<_>>(),
            vec![
                ProjectReviewStatus::NeedsAttention,
                ProjectReviewStatus::NoNextAction,
                ProjectReviewStatus::Stalled,
                ProjectReviewStatus::OnTrack,
            ]
        );
        assert_eq!(review[0].health.project.id, attention.id);
        assert_eq!(review[1].health.project.id, no_action.id);
        assert_eq!(review[2].health.project.id, stalled.id);
        assert_eq!(review[3].health.project.id, on_track.id);
        assert_eq!(review[3].next_action.as_ref().unwrap().title, "High action");
        assert!(review[1].next_action.is_none());
    }

    fn applied(outcome: ProjectMutationOutcome) -> Project {
        match outcome {
            ProjectMutationOutcome::Applied(project) => project,
            _ => panic!("mutation should apply"),
        }
    }

    async fn test_database() -> (tempfile::TempDir, SqlitePool, UserId) {
        let directory = crate::test_folders::tempdir().unwrap();
        let path = directory.path().join("assistant.db");
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let owner = add_user(&pool, "owner").await;
        (directory, pool, owner)
    }

    async fn add_user(pool: &SqlitePool, external_id: &str) -> UserId {
        IdentityStore::new(pool.clone())
            .bootstrap_admin(
                &Principal::new(Transport::telegram(), ExternalId::new(external_id).unwrap()),
                chrono_tz::UTC,
                now(),
            )
            .await
            .unwrap()
            .id
    }

    async fn add_todo(pool: &SqlitePool, user_id: UserId, due_at: DateTime<Utc>) -> String {
        add_todo_with_activity(
            pool,
            user_id,
            Some(due_at),
            TodoPriority::None,
            now(),
            "Task",
        )
        .await
    }

    async fn add_todo_with_activity(
        pool: &SqlitePool,
        user_id: UserId,
        due_at: Option<DateTime<Utc>>,
        priority: TodoPriority,
        activity_at: DateTime<Utc>,
        title: &str,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO todos (id, user_id, title, status, revision, priority, due_at_unix, created_at_unix, updated_at_unix) VALUES (?, ?, ?, 'open', 1, ?, ?, ?, ?)")
            .bind(&id)
            .bind(user_id.as_i64())
            .bind(title)
            .bind(priority.as_str())
            .bind(due_at.map(|value| value.timestamp()))
            .bind(activity_at.timestamp())
            .bind(activity_at.timestamp())
            .execute(pool)
            .await
            .unwrap();
        id
    }

    async fn attach_todo_direct(
        pool: &SqlitePool,
        user_id: UserId,
        project_id: ProjectId,
        todo_id: &str,
        attached_at: DateTime<Utc>,
    ) {
        sqlx::query("INSERT INTO project_todos (project_id, user_id, todo_id, attached_at_unix) VALUES (?, ?, ?, ?)")
            .bind(project_id.to_string())
            .bind(user_id.as_i64())
            .bind(todo_id)
            .bind(attached_at.timestamp())
            .execute(pool)
            .await
            .unwrap();
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 27, 12, 0, 0)
            .single()
            .unwrap()
    }

    /// Sends one owner message and returns its (conversation, message) IDs.
    async fn say(
        conversations: &crate::conversation::store::ConversationStore,
        user_id: UserId,
        text: &str,
        at: DateTime<Utc>,
    ) -> (String, String) {
        let inbound = conversations
            .append_inbound(
                user_id,
                &crate::transport::SourceEvent::new(
                    Transport::new("test").unwrap(),
                    ExternalId::new("scope").unwrap(),
                    crate::transport::OperationId::new(Uuid::new_v4().to_string()).unwrap(),
                    text.as_bytes(),
                ),
                text,
                at,
            )
            .await
            .unwrap();
        (inbound.conversation_id, inbound.message_id)
    }

    #[tokio::test]
    async fn notes_settle_once_derive_status_and_follow_their_sources() {
        use crate::project::notes::{NewProjectNote, NoteKind, NoteStatus, Settlement};

        let (_directory, pool, owner) = test_database().await;
        let other = add_user(&pool, "other").await;
        let store = ProjectStore::new(pool.clone());
        let conversations = crate::conversation::store::ConversationStore::new(pool.clone());
        let apartment = applied(store.create(owner, "Apartment", "p1", now()).await.unwrap());
        let moving = applied(store.create(owner, "Moving", "p2", now()).await.unwrap());
        let mut revision = 1;
        let mut record = async |kind, content: &str, source: &str, settles, key: &str| {
            let note = NewProjectNote {
                kind,
                content: content.to_owned(),
                source_message_id: source.to_owned(),
                settles,
            };
            let outcome = store
                .record_note(owner, apartment.id, revision, &note, key, now())
                .await;
            if let Ok(ProjectMutationOutcome::Applied(project)) = &outcome {
                revision = project.revision;
            }
            outcome
        };
        let note_id = |notes: &[crate::project::notes::ProjectNote], content: &str| {
            notes
                .iter()
                .find(|note| note.content == content)
                .unwrap()
                .id
                .clone()
        };

        let (first, pine) = say(&conversations, owner, "What about Pine St?", now()).await;
        let (_, elm_oak) = say(&conversations, owner, "Elm and Oak, not Pine.", now()).await;
        record(NoteKind::Suggestion, "Add Pine St.", &pine, None, "s")
            .await
            .unwrap();
        let notes = store.notes(owner, apartment.id).await.unwrap();
        let suggestion = note_id(&notes, "Add Pine St.");
        // The first note attaches its conversation to the project.
        assert_eq!(
            store
                .show(owner, apartment.id)
                .await
                .unwrap()
                .resources
                .conversation_ids,
            [first]
        );

        // A decision cannot "supersede" a suggestion, and only a decision settles.
        assert!(matches!(
            record(
                NoteKind::Decision,
                "Elm and Oak.",
                &elm_oak,
                Some((suggestion.clone(), Settlement::Superseded)),
                "bad"
            )
            .await,
            Err(ProjectError::InvalidSettlement)
        ));
        record(
            NoteKind::Decision,
            "Shortlist is Elm and Oak.",
            &elm_oak,
            Some((suggestion.clone(), Settlement::Rejected)),
            "d1",
        )
        .await
        .unwrap();
        assert!(matches!(
            record(
                NoteKind::Decision,
                "Pine after all.",
                &elm_oak,
                Some((suggestion.clone(), Settlement::Accepted)),
                "again"
            )
            .await,
            Err(ProjectError::NoteAlreadySettled)
        ));
        // A note of another project cannot be settled from this one.
        let (_, moving_message) = say(&conversations, owner, "Book a van.", now()).await;
        applied(
            store
                .record_note(
                    owner,
                    moving.id,
                    1,
                    &NewProjectNote {
                        kind: NoteKind::OpenQuestion,
                        content: "Which van company?".to_owned(),
                        source_message_id: moving_message,
                        settles: None,
                    },
                    "q",
                    now(),
                )
                .await
                .unwrap(),
        );
        let moving_question = note_id(
            &store.notes(owner, moving.id).await.unwrap(),
            "Which van company?",
        );
        assert!(matches!(
            record(
                NoteKind::Decision,
                "Use the cheap van.",
                &elm_oak,
                Some((moving_question, Settlement::Resolved)),
                "cross"
            )
            .await,
            Err(ProjectError::NoteNotFound)
        ));
        assert!(matches!(
            store
                .record_note(
                    owner,
                    apartment.id,
                    1,
                    &NewProjectNote {
                        kind: NoteKind::Decision,
                        content: "Stale.".to_owned(),
                        source_message_id: elm_oak.clone(),
                        settles: None,
                    },
                    "stale",
                    now(),
                )
                .await,
            Err(ProjectError::StaleRevision { .. })
        ));

        // A week later, in a new conversation, the decision changes.
        let later = now() + TimeDelta::days(7);
        conversations.new_conversation(owner, later).await.unwrap();
        let (second, maple) = say(&conversations, owner, "Drop Oak; add Maple.", later).await;
        let first_decision = note_id(
            &store.notes(owner, apartment.id).await.unwrap(),
            "Shortlist is Elm and Oak.",
        );
        record(
            NoteKind::Decision,
            "Shortlist is Elm and Maple.",
            &maple,
            Some((first_decision.clone(), Settlement::Superseded)),
            "d2",
        )
        .await
        .unwrap();

        let catch_up = store.catch_up(owner, apartment.id, later).await.unwrap();
        let contents =
            |notes: &crate::project::notes::Bounded<crate::project::notes::ProjectNote>| {
                notes
                    .items
                    .iter()
                    .map(|note| (note.content.clone(), note.status()))
                    .collect::<Vec<_>>()
            };
        assert_eq!(
            contents(&catch_up.decisions),
            [(
                "Shortlist is Elm and Maple.".to_owned(),
                NoteStatus::Current
            )]
        );
        assert_eq!(catch_up.decisions.items[0].source_conversation_id, second);
        assert_eq!(
            contents(&catch_up.settled),
            [
                (
                    "Shortlist is Elm and Oak.".to_owned(),
                    NoteStatus::Settled(Settlement::Superseded)
                ),
                (
                    "Add Pine St.".to_owned(),
                    NoteStatus::Settled(Settlement::Rejected)
                ),
            ]
        );
        assert!(catch_up.open.items.is_empty());
        assert_eq!(catch_up.latest_exchange_at, Some(later));

        // Other owners can neither read nor write the project, nor cite the owner's messages.
        assert!(matches!(
            store.catch_up(other, apartment.id, later).await,
            Err(ProjectError::NotFound)
        ));
        let theirs = applied(store.create(other, "Theirs", "p3", now()).await.unwrap());
        assert!(matches!(
            store
                .record_note(
                    other,
                    theirs.id,
                    1,
                    &NewProjectNote {
                        kind: NoteKind::Decision,
                        content: "Copy.".to_owned(),
                        source_message_id: maple.clone(),
                        settles: None,
                    },
                    "theirs",
                    now(),
                )
                .await,
            Err(ProjectError::NoteSourceNotFound)
        ));

        // Deleting the second conversation withdraws the decision it recorded.
        conversations
            .delete_conversation(owner, Some(&second), later)
            .await
            .unwrap();
        let catch_up = store.catch_up(owner, apartment.id, later).await.unwrap();
        assert_eq!(
            contents(&catch_up.decisions),
            [("Shortlist is Elm and Oak.".to_owned(), NoteStatus::Current)]
        );
        assert_eq!(
            contents(&catch_up.settled),
            [(
                "Add Pine St.".to_owned(),
                NoteStatus::Settled(Settlement::Rejected)
            )]
        );
    }
}
