use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, SqliteTransactionMode, TransactionOptions, TransactionTrait,
    sea_query::{Expr, ExprTrait, Func},
};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{
    entity::{
        query::active_user_ids, reminder as reminder_entity, todo as todo_entity,
        todo_due_notification, todo_mutation_receipt, todo_status_history, user, user_identity,
    },
    identity::UserId,
    reminder::{
        CancelReminderOutcome, CreateReminderOutcome, NewReminder, ReminderStatus,
        store::ReminderStore,
    },
    transport::DeliveryTarget,
};

use super::{
    CompletedTodo, CreateTodoRequest, MAX_LIST_LIMIT, NotificationUpdate, Todo, TodoDetails,
    TodoDueFilter, TodoDueNotification, TodoError, TodoId, TodoListFilter, TodoMutationOutcome,
    TodoPatch, TodoPriority, TodoStatus, TodoStatusChange, validate_idempotency_key,
    validate_notes, validate_title,
};

const MAX_STATUS_HISTORY: i64 = 100;

#[derive(Clone, Debug)]
pub(crate) struct TodoStore {
    db: DatabaseConnection,
}

impl TodoStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, TodoError> {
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
        request: &CreateTodoRequest,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        validate_idempotency_key(idempotency_key)?;
        let title = validate_title(&request.title)?;
        let notes = validate_notes(request.notes.as_deref())?;
        let key_hash = hash(idempotency_key.as_bytes());
        let payload_hash = create_payload_hash(request);
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, &payload_hash, "create").await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        validate_new_notification(request.due_at, request.notification_target.as_ref(), now)?;
        if let Some(target) = request.notification_target.as_ref() {
            require_owned_target(&transaction, user_id, target).await?;
        }

        let id = TodoId::new();
        let id_value = id.to_string();
        let user_id_value = user_id.as_i64();
        let now_unix = now.timestamp();
        todo_entity::Entity::insert(todo_entity::ActiveModel {
            id: Set(id_value.clone()),
            user_id: Set(user_id_value),
            title: Set(title.clone()),
            notes: Set(notes),
            status: Set("open".to_owned()),
            revision: Set(1),
            priority: Set(request.priority.as_str().to_owned()),
            due_at_unix: Set(request.due_at.map(|value| value.timestamp())),
            created_at_unix: Set(now_unix),
            updated_at_unix: Set(now_unix),
        })
        .exec_without_returning(&transaction)
        .await?;

        if let (Some(due_at), Some(target)) = (request.due_at, request.notification_target.as_ref())
        {
            create_notification(
                &transaction,
                user_id,
                &id_value,
                &title,
                due_at,
                target,
                &key_hash,
                now,
            )
            .await?;
        }
        let todo = fetch_todo(&transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue("inserted todo"))?;
        insert_receipt(
            &transaction,
            user_id,
            NewReceipt {
                key_hash: &key_hash,
                payload_hash: &payload_hash,
                action: "create",
                todo_id: &id_value,
                resulting_revision: todo.revision,
                now,
            },
        )
        .await?;
        transaction.commit().await?;
        Ok(TodoMutationOutcome::Applied(todo))
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        filter: TodoListFilter,
        limit: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<Todo>, TodoError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(TodoError::InvalidListLimit);
        }
        // Read the todos and their notification links from one snapshot. Reminder
        // completion can update a todo and delete its link in the same transaction.
        let transaction = self.db.begin().await?;
        require_active_user(&transaction, user_id).await?;
        let mut query = todo_entity::Entity::find()
            .filter(todo_entity::Column::UserId.eq(user_id.as_i64()))
            .order_by_asc(todo_entity::Column::DueAtUnix.is_null())
            .order_by_asc(todo_entity::Column::DueAtUnix)
            .order_by_desc(todo_entity::Column::UpdatedAtUnix)
            .order_by_asc(todo_entity::Column::Id)
            .limit(u64::from(limit));
        if let Some(status) = filter.status.status() {
            query = query.filter(todo_entity::Column::Status.eq(status.as_str()));
        }
        if let Some(priority) = filter.priority {
            query = query.filter(todo_entity::Column::Priority.eq(priority.as_str()));
        }
        query = match filter.due {
            TodoDueFilter::Upcoming => {
                query.filter(todo_entity::Column::DueAtUnix.gte(now.timestamp()))
            }
            TodoDueFilter::Overdue => {
                query.filter(todo_entity::Column::DueAtUnix.lt(now.timestamp()))
            }
            TodoDueFilter::None => query.filter(todo_entity::Column::DueAtUnix.is_null()),
            TodoDueFilter::Any => query,
        };
        let rows = query.all(&transaction).await?;
        let links = if rows.is_empty() {
            Vec::new()
        } else {
            todo_due_notification::Entity::find()
                .filter(todo_due_notification::Column::UserId.eq(user_id.as_i64()))
                .filter(
                    todo_due_notification::Column::TodoId
                        .is_in(rows.iter().map(|row| row.id.clone())),
                )
                .all(&transaction)
                .await?
        };
        let mut reminders = links
            .into_iter()
            .map(|link| (link.todo_id, link.reminder_id))
            .collect::<HashMap<_, _>>();
        let todos = rows
            .into_iter()
            .map(|row| {
                let reminder_id = reminders.remove(&row.id);
                todo_from_row(row, reminder_id)
            })
            .collect();
        transaction.commit().await?;
        todos
    }

    pub(crate) async fn show(&self, user_id: UserId, id: TodoId) -> Result<TodoDetails, TodoError> {
        let transaction = self.db.begin().await?;
        require_active_user(&transaction, user_id).await?;
        let id_value = id.to_string();
        let todo = fetch_todo(&transaction, user_id.as_i64(), &id_value)
            .await?
            .ok_or(TodoError::NotFound)?;
        let mut rows = todo_status_history::Entity::find()
            .filter(todo_status_history::Column::TodoId.eq(&id_value))
            .filter(todo_status_history::Column::UserId.eq(user_id.as_i64()))
            .order_by_desc(todo_status_history::Column::Sequence)
            .limit(MAX_STATUS_HISTORY as u64)
            .all(&transaction)
            .await?;
        rows.reverse();
        let status_history = rows
            .into_iter()
            .map(TodoStatusChange::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        let details = TodoDetails {
            todo,
            status_history,
        };
        transaction.commit().await?;
        Ok(details)
    }

    pub(crate) async fn recent_completed(
        &self,
        user_id: UserId,
        limit: u32,
    ) -> Result<Vec<CompletedTodo>, TodoError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(TodoError::InvalidListLimit);
        }
        let transaction = self.db.begin().await?;
        require_active_user(&transaction, user_id).await?;
        let history = todo_status_history::Entity::find()
            .filter(todo_status_history::Column::UserId.eq(user_id.as_i64()))
            .filter(todo_status_history::Column::ToStatus.eq("completed"))
            .order_by_desc(todo_status_history::Column::ChangedAtUnix)
            .order_by_desc(todo_status_history::Column::Sequence)
            .limit(u64::from(limit))
            .all(&transaction)
            .await?;
        let mut seen = HashSet::new();
        let completions = history
            .into_iter()
            .filter(|row| seen.insert(row.todo_id.clone()))
            .collect::<Vec<_>>();
        let rows = todo_entity::Entity::find()
            .filter(todo_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(todo_entity::Column::Status.eq("completed"))
            .filter(
                todo_entity::Column::Id.is_in(completions.iter().map(|row| row.todo_id.clone())),
            )
            .all(&transaction)
            .await?;
        let mut todos = rows
            .into_iter()
            .map(|row| (row.id.clone(), row))
            .collect::<HashMap<_, _>>();
        let mut result = Vec::with_capacity(todos.len());
        for completion in completions {
            let Some(row) = todos.remove(&completion.todo_id) else {
                continue;
            };
            result.push(CompletedTodo {
                todo: todo_from_row(row, None)?,
                completed_at: timestamp(completion.changed_at_unix)?,
            });
        }
        transaction.commit().await?;
        Ok(result)
    }

    pub(crate) async fn update(
        &self,
        user_id: UserId,
        id: TodoId,
        patch: &TodoPatch,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.update_internal(user_id, id, None, patch, idempotency_key, now)
            .await
    }

    pub(crate) async fn update_if_revision(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: u64,
        patch: &TodoPatch,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.update_internal(
            user_id,
            id,
            Some(expected_revision),
            patch,
            idempotency_key,
            now,
        )
        .await
    }

    async fn update_internal(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: Option<u64>,
        patch: &TodoPatch,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        validate_idempotency_key(idempotency_key)?;
        let title = patch.title.as_deref().map(validate_title).transpose()?;
        let notes = patch
            .notes
            .as_ref()
            .map(|notes| validate_notes(notes.as_deref()))
            .transpose()?;
        let key_hash = hash(idempotency_key.as_bytes());
        let payload_hash = update_payload_hash(id, expected_revision, patch);
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, &payload_hash, "update").await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let user_id_value = user_id.as_i64();
        let id_value = id.to_string();
        let existing = fetch_todo(&transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::NotFound)?;
        require_revision(&existing, expected_revision)?;
        let next_title = title.as_deref().unwrap_or(&existing.title);
        let next_notes = notes.as_ref().unwrap_or(&existing.notes);
        let next_priority = patch.priority.unwrap_or(existing.priority);
        let next_due_at = patch.due_at.unwrap_or(existing.due_at);
        let title_changed = next_title != existing.title;
        let due_changed = next_due_at != existing.due_at;
        if existing.notification.is_some()
            && (title_changed || due_changed)
            && matches!(patch.notification, NotificationUpdate::Unchanged)
        {
            return Err(TodoError::NotificationReplacementRequired);
        }
        let notification_target = match &patch.notification {
            NotificationUpdate::Replace(target) => Some(target),
            NotificationUpdate::Unchanged | NotificationUpdate::Disable => None,
        };
        if let Some(target) = notification_target {
            if existing.status != TodoStatus::Open
                || next_due_at.is_none_or(|due_at| due_at.timestamp() <= now.timestamp())
            {
                return Err(TodoError::InvalidNotificationDueTime);
            }
            require_owned_target(&transaction, user_id, target).await?;
        }

        if matches!(
            patch.notification,
            NotificationUpdate::Disable | NotificationUpdate::Replace(_)
        ) {
            remove_notification(&transaction, user_id, &existing, &key_hash, now).await?;
        }
        let revision = fetch_todo(&transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue("todo removed during update"))?
            .revision;
        let result = todo_entity::Entity::update_many()
            .col_expr(todo_entity::Column::Title, Expr::value(next_title))
            .col_expr(todo_entity::Column::Notes, Expr::value(next_notes.clone()))
            .col_expr(
                todo_entity::Column::Priority,
                Expr::value(next_priority.as_str()),
            )
            .col_expr(
                todo_entity::Column::DueAtUnix,
                Expr::value(next_due_at.map(|value| value.timestamp())),
            )
            .col_expr(
                todo_entity::Column::Revision,
                Expr::col(todo_entity::Column::Revision).add(1),
            )
            .col_expr(
                todo_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(todo_entity::Column::Id.eq(&id_value))
            .filter(todo_entity::Column::UserId.eq(user_id_value))
            .filter(todo_entity::Column::Revision.eq(revision_i64(revision)?))
            .exec(&transaction)
            .await?;
        if result.rows_affected != 1 {
            return Err(TodoError::InvalidStoredValue(
                "todo revision changed in transaction",
            ));
        }
        if let NotificationUpdate::Replace(target) = &patch.notification {
            create_notification(
                &transaction,
                user_id,
                &id_value,
                next_title,
                next_due_at.expect("replacement due time was validated"),
                target,
                &key_hash,
                now,
            )
            .await?;
        }
        let todo = fetch_todo(&transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue("updated todo"))?;
        insert_receipt(
            &transaction,
            user_id,
            NewReceipt {
                key_hash: &key_hash,
                payload_hash: &payload_hash,
                action: "update",
                todo_id: &id_value,
                resulting_revision: todo.revision,
                now,
            },
        )
        .await?;
        transaction.commit().await?;
        Ok(TodoMutationOutcome::Applied(todo))
    }

    pub(crate) async fn complete(
        &self,
        user_id: UserId,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.transition(
            user_id,
            id,
            TodoStatus::Completed,
            None,
            idempotency_key,
            now,
        )
        .await
    }

    pub(crate) async fn complete_if_revision(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.transition(
            user_id,
            id,
            TodoStatus::Completed,
            Some(expected_revision),
            idempotency_key,
            now,
        )
        .await
    }

    pub(crate) async fn reopen(
        &self,
        user_id: UserId,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.transition(user_id, id, TodoStatus::Open, None, idempotency_key, now)
            .await
    }

    pub(crate) async fn reopen_if_revision(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.transition(
            user_id,
            id,
            TodoStatus::Open,
            Some(expected_revision),
            idempotency_key,
            now,
        )
        .await
    }

    pub(crate) async fn cancel(
        &self,
        user_id: UserId,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.transition(
            user_id,
            id,
            TodoStatus::Cancelled,
            None,
            idempotency_key,
            now,
        )
        .await
    }

    pub(crate) async fn cancel_if_revision(
        &self,
        user_id: UserId,
        id: TodoId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.transition(
            user_id,
            id,
            TodoStatus::Cancelled,
            Some(expected_revision),
            idempotency_key,
            now,
        )
        .await
    }

    async fn transition(
        &self,
        user_id: UserId,
        id: TodoId,
        target: TodoStatus,
        expected_revision: Option<u64>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        validate_idempotency_key(idempotency_key)?;
        let action = match target {
            TodoStatus::Open => "reopen",
            TodoStatus::Completed => "complete",
            TodoStatus::Cancelled => "cancel",
        };
        let key_hash = hash(idempotency_key.as_bytes());
        let payload_hash = transition_payload_hash(id, target, expected_revision);
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, &payload_hash, action).await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let user_id_value = user_id.as_i64();
        let id_value = id.to_string();
        let existing = fetch_todo(&transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::NotFound)?;
        require_revision(&existing, expected_revision)?;
        let valid = matches!(
            (existing.status, target),
            (
                TodoStatus::Open,
                TodoStatus::Completed | TodoStatus::Cancelled
            ) | (
                TodoStatus::Completed | TodoStatus::Cancelled,
                TodoStatus::Open
            )
        );
        if !valid {
            return Err(TodoError::InvalidTransition);
        }
        if target != TodoStatus::Open {
            remove_notification(&transaction, user_id, &existing, &key_hash, now).await?;
        }
        let revision = fetch_todo(&transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue(
                "todo removed during transition",
            ))?
            .revision;
        let result = todo_entity::Entity::update_many()
            .col_expr(todo_entity::Column::Status, Expr::value(target.as_str()))
            .col_expr(
                todo_entity::Column::Revision,
                Expr::col(todo_entity::Column::Revision).add(1),
            )
            .col_expr(
                todo_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(todo_entity::Column::Id.eq(&id_value))
            .filter(todo_entity::Column::UserId.eq(user_id_value))
            .filter(todo_entity::Column::Status.eq(existing.status.as_str()))
            .filter(todo_entity::Column::Revision.eq(revision_i64(revision)?))
            .exec(&transaction)
            .await?;
        if result.rows_affected != 1 {
            return Err(TodoError::InvalidTransition);
        }
        let todo = fetch_todo(&transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue("transitioned todo"))?;
        insert_receipt(
            &transaction,
            user_id,
            NewReceipt {
                key_hash: &key_hash,
                payload_hash: &payload_hash,
                action,
                todo_id: &id_value,
                resulting_revision: todo.revision,
                now,
            },
        )
        .await?;
        transaction.commit().await?;
        Ok(TodoMutationOutcome::Applied(todo))
    }
}

async fn todo_from_model<C: ConnectionTrait>(
    connection: &C,
    row: todo_entity::Model,
) -> Result<Todo, TodoError> {
    let reminder_id = todo_due_notification::Entity::find_by_id(&row.id)
        .filter(todo_due_notification::Column::UserId.eq(row.user_id))
        .one(connection)
        .await?
        .map(|link| link.reminder_id);
    todo_from_row(row, reminder_id)
}

fn todo_from_row(row: todo_entity::Model, reminder_id: Option<String>) -> Result<Todo, TodoError> {
    let notification = reminder_id
        .map(|id| Uuid::parse_str(&id).map(|reminder_id| TodoDueNotification { reminder_id }))
        .transpose()?;
    Ok(Todo {
        id: row.id.parse()?,
        user_id: UserId::from_i64(row.user_id),
        revision: row
            .revision
            .try_into()
            .map_err(|_| TodoError::InvalidStoredValue("todo revision"))?,
        title: row.title,
        notes: row.notes,
        status: TodoStatus::try_from(row.status.as_str())?,
        priority: TodoPriority::try_from(row.priority.as_str())?,
        due_at: optional_timestamp(row.due_at_unix)?,
        notification,
        created_at: timestamp(row.created_at_unix)?,
        updated_at: timestamp(row.updated_at_unix)?,
    })
}

impl TryFrom<todo_status_history::Model> for TodoStatusChange {
    type Error = TodoError;

    fn try_from(row: todo_status_history::Model) -> Result<Self, Self::Error> {
        Ok(Self {
            sequence: row
                .sequence
                .try_into()
                .map_err(|_| TodoError::InvalidStoredValue("todo history sequence"))?,
            from: row
                .from_status
                .as_deref()
                .map(TodoStatus::try_from)
                .transpose()?,
            to: TodoStatus::try_from(row.to_status.as_str())?,
            changed_at: timestamp(row.changed_at_unix)?,
        })
    }
}

struct NewReceipt<'a> {
    key_hash: &'a str,
    payload_hash: &'a str,
    action: &'a str,
    todo_id: &'a str,
    resulting_revision: u64,
    now: DateTime<Utc>,
}

async fn replay_receipt<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    key_hash: &str,
    payload_hash: &str,
    action: &str,
) -> Result<Option<TodoMutationOutcome>, TodoError> {
    let receipt =
        todo_mutation_receipt::Entity::find_by_id((user_id.as_i64(), key_hash.to_owned()))
            .one(connection)
            .await?;
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if receipt.payload_sha256 != payload_hash || receipt.action != action {
        return Ok(Some(TodoMutationOutcome::IdempotencyConflict));
    }
    let resulting_revision = receipt
        .resulting_revision
        .try_into()
        .map_err(|_| TodoError::InvalidStoredValue("todo receipt revision"))?;
    let todo = fetch_todo(connection, user_id.as_i64(), &receipt.todo_id)
        .await?
        .ok_or(TodoError::InvalidStoredValue("todo mutation receipt"))?;
    match todo.revision.cmp(&resulting_revision) {
        std::cmp::Ordering::Equal => Ok(Some(TodoMutationOutcome::Replayed(todo))),
        std::cmp::Ordering::Greater => Ok(Some(TodoMutationOutcome::PreviouslyHandled(
            receipt.todo_id.parse()?,
        ))),
        std::cmp::Ordering::Less => Err(TodoError::InvalidStoredValue("todo receipt revision")),
    }
}

async fn insert_receipt<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    receipt: NewReceipt<'_>,
) -> Result<(), TodoError> {
    todo_mutation_receipt::Entity::insert(todo_mutation_receipt::ActiveModel {
        user_id: Set(user_id.as_i64()),
        idempotency_key_sha256: Set(receipt.key_hash.to_owned()),
        payload_sha256: Set(receipt.payload_hash.to_owned()),
        action: Set(receipt.action.to_owned()),
        todo_id: Set(receipt.todo_id.to_owned()),
        resulting_revision: Set(revision_i64(receipt.resulting_revision)?),
        handled_at_unix: Set(receipt.now.timestamp()),
    })
    .exec_without_returning(connection)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn create_notification<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    todo_id: &str,
    title: &str,
    due_at: DateTime<Utc>,
    target: &DeliveryTarget,
    key_hash: &str,
    now: DateTime<Utc>,
) -> Result<(), TodoError> {
    let reminder = NewReminder::new(
        user_id,
        target.clone(),
        title,
        due_at,
        now,
        format!("todo:{key_hash}:notification"),
    )
    .map_err(|_| TodoError::InvalidNotificationDueTime)?;
    let reminder = match ReminderStore::create_idempotent_on(connection, &reminder).await? {
        CreateReminderOutcome::Created(reminder) | CreateReminderOutcome::Existing(reminder) => {
            reminder
        }
        CreateReminderOutcome::IdempotencyConflict => {
            return Err(TodoError::InvalidStoredValue("todo reminder idempotency"));
        }
    };
    todo_due_notification::Entity::insert(todo_due_notification::ActiveModel {
        todo_id: Set(todo_id.to_owned()),
        user_id: Set(user_id.as_i64()),
        reminder_id: Set(reminder.id.to_string()),
    })
    .exec_without_returning(connection)
    .await?;
    Ok(())
}

async fn remove_notification<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    todo: &Todo,
    key_hash: &str,
    now: DateTime<Utc>,
) -> Result<(), TodoError> {
    cancel_linked_notification(connection, user_id, todo, key_hash, now).await?;
    todo_due_notification::Entity::delete_many()
        .filter(todo_due_notification::Column::TodoId.eq(todo.id.to_string()))
        .filter(todo_due_notification::Column::UserId.eq(user_id.as_i64()))
        .exec(connection)
        .await?;
    Ok(())
}

async fn cancel_linked_notification<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    todo: &Todo,
    key_hash: &str,
    now: DateTime<Utc>,
) -> Result<(), TodoError> {
    let Some(notification) = todo.notification.as_ref() else {
        return Ok(());
    };
    let status = reminder_entity::Entity::find_by_id(notification.reminder_id.to_string())
        .filter(reminder_entity::Column::UserId.eq(user_id.as_i64()))
        .one(connection)
        .await?
        .ok_or(TodoError::InvalidStoredValue("linked todo reminder"))?;
    let status = ReminderStatus::try_from(status.status.as_str())
        .map_err(|_| TodoError::InvalidStoredValue("linked todo reminder status"))?;
    match status {
        ReminderStatus::Pending | ReminderStatus::Queued => {
            // The enclosing todo mutation advances the revision after cancelling the reminder.
            todo_due_notification::Entity::delete_many()
                .filter(todo_due_notification::Column::TodoId.eq(todo.id.to_string()))
                .filter(todo_due_notification::Column::UserId.eq(user_id.as_i64()))
                .exec(connection)
                .await?;
            let cancellation_key = format!("todo:{key_hash}:cancel:{}", notification.reminder_id);
            match ReminderStore::cancel_on(
                connection,
                user_id,
                notification.reminder_id,
                &cancellation_key,
                now,
            )
            .await?
            {
                CancelReminderOutcome::Cancelled => Ok(()),
                CancelReminderOutcome::Processing => Err(TodoError::NotificationBusy),
                CancelReminderOutcome::Delivered
                | CancelReminderOutcome::Failed
                | CancelReminderOutcome::NotFound => Ok(()),
                CancelReminderOutcome::IdempotencyConflict => {
                    Err(TodoError::InvalidStoredValue("todo reminder cancellation"))
                }
            }
        }
        ReminderStatus::Delivered | ReminderStatus::Failed | ReminderStatus::Cancelled => Ok(()),
    }
}

fn validate_new_notification(
    due_at: Option<DateTime<Utc>>,
    target: Option<&DeliveryTarget>,
    now: DateTime<Utc>,
) -> Result<(), TodoError> {
    if target.is_some() && due_at.is_none_or(|due_at| due_at.timestamp() <= now.timestamp()) {
        Err(TodoError::InvalidNotificationDueTime)
    } else {
        Ok(())
    }
}

async fn require_owned_target<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    target: &DeliveryTarget,
) -> Result<(), TodoError> {
    let owned = user_identity::Entity::find()
        .filter(user_identity::Column::UserId.eq(user_id.as_i64()))
        .filter(user_identity::Column::Transport.eq(target.transport.as_str()))
        .filter(user_identity::Column::ExternalId.eq(target.address.as_str()))
        .filter(user_identity::Column::UserId.in_subquery(active_user_ids()))
        .one(connection)
        .await?;
    if owned.is_none() {
        Err(TodoError::Forbidden)
    } else {
        Ok(())
    }
}

async fn require_active_user<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), TodoError> {
    let active = user::Entity::find_by_id(user_id.as_i64())
        .filter(user::Column::Status.eq("active"))
        .one(connection)
        .await?;
    if active.is_none() {
        Err(TodoError::Forbidden)
    } else {
        Ok(())
    }
}

async fn fetch_todo<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    id: &str,
) -> Result<Option<Todo>, TodoError> {
    let row = todo_entity::Entity::find_by_id(id)
        .filter(todo_entity::Column::UserId.eq(user_id))
        .one(connection)
        .await?;
    match row {
        Some(row) => todo_from_model(connection, row).await.map(Some),
        None => Ok(None),
    }
}

fn max_updated_at(now_unix: i64) -> Expr {
    Func::cust(sea_orm::sea_query::Alias::new("MAX"))
        .arg(Expr::col(todo_entity::Column::UpdatedAtUnix))
        .arg(now_unix)
        .into()
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, TodoError> {
    DateTime::from_timestamp(value, 0).ok_or(TodoError::InvalidTimestamp)
}

fn optional_timestamp(value: Option<i64>) -> Result<Option<DateTime<Utc>>, TodoError> {
    value.map(timestamp).transpose()
}

fn require_revision(todo: &Todo, expected_revision: Option<u64>) -> Result<(), TodoError> {
    if let Some(expected) = expected_revision
        && todo.revision != expected
    {
        return Err(TodoError::StaleRevision {
            expected,
            actual: todo.revision,
        });
    }
    Ok(())
}

fn revision_i64(revision: u64) -> Result<i64, TodoError> {
    revision
        .try_into()
        .map_err(|_| TodoError::InvalidStoredValue("todo revision"))
}

fn hash(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

struct PayloadHasher(Sha256);

impl PayloadHasher {
    fn new(action: &str) -> Self {
        let mut value = Self(Sha256::new());
        value.field(action.as_bytes());
        value
    }

    fn field(&mut self, value: &[u8]) {
        self.0.update(value.len().to_be_bytes());
        self.0.update(value);
    }

    fn optional(&mut self, value: Option<&[u8]>) {
        match value {
            Some(value) => {
                self.0.update([1]);
                self.field(value);
            }
            None => self.0.update([0]),
        }
    }

    fn finish(self) -> String {
        format!("{:x}", self.0.finalize())
    }
}

fn create_payload_hash(request: &CreateTodoRequest) -> String {
    let mut hash = PayloadHasher::new("create");
    hash.field(request.title.as_bytes());
    hash.optional(request.notes.as_deref().map(str::as_bytes));
    hash.field(request.priority.as_str().as_bytes());
    let due_at = request.due_at.map(|value| value.timestamp().to_be_bytes());
    hash.optional(due_at.as_ref().map(|value| value.as_slice()));
    target_hash_field(&mut hash, request.notification_target.as_ref());
    hash.finish()
}

fn update_payload_hash(id: TodoId, expected_revision: Option<u64>, patch: &TodoPatch) -> String {
    let mut hash = PayloadHasher::new("update");
    hash.field(id.to_string().as_bytes());
    revision_hash_field(&mut hash, expected_revision);
    hash.optional(patch.title.as_deref().map(str::as_bytes));
    match patch.notes.as_ref() {
        None => hash.field(b"unchanged"),
        Some(None) => hash.field(b"clear"),
        Some(Some(notes)) => {
            hash.field(b"set");
            hash.field(notes.as_bytes());
        }
    }
    hash.optional(patch.priority.map(|value| value.as_str().as_bytes()));
    match patch.due_at {
        None => hash.field(b"unchanged"),
        Some(None) => hash.field(b"clear"),
        Some(Some(due_at)) => {
            hash.field(b"set");
            hash.field(&due_at.timestamp().to_be_bytes());
        }
    }
    match &patch.notification {
        NotificationUpdate::Unchanged => hash.field(b"unchanged"),
        NotificationUpdate::Disable => hash.field(b"disable"),
        NotificationUpdate::Replace(target) => {
            hash.field(b"replace");
            target_hash_field(&mut hash, Some(target));
        }
    }
    hash.finish()
}

fn transition_payload_hash(
    id: TodoId,
    target: TodoStatus,
    expected_revision: Option<u64>,
) -> String {
    let mut hash = PayloadHasher::new(target.as_str());
    hash.field(id.to_string().as_bytes());
    revision_hash_field(&mut hash, expected_revision);
    hash.finish()
}

fn revision_hash_field(hash: &mut PayloadHasher, expected_revision: Option<u64>) {
    match expected_revision {
        Some(revision) => {
            hash.field(b"revision");
            hash.field(&revision.to_be_bytes());
        }
        None => hash.field(b"unconditional"),
    }
}

fn target_hash_field(hash: &mut PayloadHasher, target: Option<&DeliveryTarget>) {
    if let Some(target) = target {
        hash.field(b"target");
        hash.field(target.transport.as_str().as_bytes());
        hash.field(target.address.as_str().as_bytes());
    } else {
        hash.field(b"silent");
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone, Utc};
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

    use crate::{
        delivery::store::DeliveryStore,
        identity::{IdentityStore, UserId},
        reminder::{ReminderStatus, store::ReminderStore},
        storage::connect_with_options,
        todo::{TodoDueFilter, TodoStatusFilter},
        transport::{test_delivery_target, test_principal},
    };

    use super::{
        CreateTodoRequest, NotificationUpdate, TodoError, TodoListFilter, TodoMutationOutcome,
        TodoPatch, TodoPriority, TodoStatus, TodoStore,
    };

    #[tokio::test]
    async fn lists_due_todos_before_undated_todos_with_owner_scoped_filters() {
        let (_directory, pool, user_id) = test_database().await;
        let other = add_user(&pool, "other-list").await;
        let store = TodoStore::new(pool);
        let mut overdue = CreateTodoRequest::new("Overdue");
        overdue.due_at = Some(now() - TimeDelta::hours(1));
        overdue.priority = TodoPriority::High;
        let overdue = applied(
            store
                .create(user_id, &overdue, "overdue", now())
                .await
                .unwrap(),
        );
        let mut upcoming = CreateTodoRequest::new("Upcoming");
        upcoming.due_at = Some(now() + TimeDelta::hours(1));
        upcoming.priority = TodoPriority::High;
        upcoming.notification_target = Some(test_delivery_target("owner"));
        let upcoming = applied(
            store
                .create(user_id, &upcoming, "upcoming", now())
                .await
                .unwrap(),
        );
        let undated = applied(
            store
                .create(
                    user_id,
                    &CreateTodoRequest::new("Undated"),
                    "undated",
                    now(),
                )
                .await
                .unwrap(),
        );
        store
            .create(
                other,
                &CreateTodoRequest::new("Other owner"),
                "other",
                now(),
            )
            .await
            .unwrap();

        let all = TodoListFilter {
            status: TodoStatusFilter::All,
            ..Default::default()
        };
        let listed = store.list(user_id, all, 10, now()).await.unwrap();
        assert_eq!(
            listed.iter().map(|todo| todo.id).collect::<Vec<_>>(),
            [overdue.id, upcoming.id, undated.id]
        );
        assert_eq!(listed[1].notification, upcoming.notification);
        assert_eq!(store.list(user_id, all, 2, now()).await.unwrap().len(), 2);
        for (due, expected) in [
            (TodoDueFilter::Overdue, overdue.id),
            (TodoDueFilter::Upcoming, upcoming.id),
            (TodoDueFilter::None, undated.id),
        ] {
            let filtered = store
                .list(user_id, TodoListFilter { due, ..all }, 10, now())
                .await
                .unwrap();
            assert_eq!(
                filtered.iter().map(|todo| todo.id).collect::<Vec<_>>(),
                [expected]
            );
        }
        assert_eq!(
            store
                .list(
                    user_id,
                    TodoListFilter {
                        priority: Some(TodoPriority::High),
                        ..all
                    },
                    10,
                    now()
                )
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn creates_lists_and_reads_only_owner_todos_with_receipts() {
        let (_directory, pool, owner) = test_database().await;
        let other = add_user(&pool, "other").await;
        let store = TodoStore::new(pool.clone());
        let mut request = CreateTodoRequest::new("  Call Mom  ");
        request.notes = Some("  Ask about dinner  ".to_owned());
        request.priority = TodoPriority::High;
        request.due_at = Some(now() - TimeDelta::hours(1));

        let created = store
            .create(owner, &request, "create-one", now())
            .await
            .unwrap();
        let todo = applied(created);
        let replay = store
            .create(owner, &request, "create-one", now() + TimeDelta::days(1))
            .await
            .unwrap();
        let mut conflict_request = request.clone();
        conflict_request.title = "Different".to_owned();
        let conflict = store
            .create(owner, &conflict_request, "create-one", now())
            .await
            .unwrap();

        assert_eq!(todo.title, "Call Mom");
        assert_eq!(todo.notes.as_deref(), Some("Ask about dinner"));
        assert_eq!(todo.priority, TodoPriority::High);
        assert_eq!(todo.status, TodoStatus::Open);
        assert_eq!(todo.revision, 1);
        assert!(matches!(replay, TodoMutationOutcome::Replayed(ref value) if value.id == todo.id));
        assert_eq!(conflict, TodoMutationOutcome::IdempotencyConflict);
        assert!(matches!(
            store.show(other, todo.id).await,
            Err(TodoError::NotFound)
        ));
        assert_eq!(
            store
                .list(
                    owner,
                    TodoListFilter {
                        status: TodoStatusFilter::Open,
                        ..Default::default()
                    },
                    10,
                    now(),
                )
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            store
                .list(other, TodoListFilter::default(), 10, now())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store.list(owner, TodoListFilter::default(), 0, now()).await,
            Err(TodoError::InvalidListLimit)
        ));

        let overdue = store
            .list(
                owner,
                TodoListFilter {
                    status: TodoStatusFilter::All,
                    priority: Some(TodoPriority::High),
                    due: TodoDueFilter::Overdue,
                },
                10,
                now(),
            )
            .await
            .unwrap();
        assert_eq!(overdue.len(), 1);

        let persisted = sqlx::query_scalar::<_, String>(
            "SELECT idempotency_key_sha256 || payload_sha256 FROM todo_mutation_receipts WHERE user_id = ?",
        )
        .bind(owner.as_i64())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!persisted.contains("create-one"));
    }

    #[tokio::test]
    async fn enforces_revisions_after_receipt_replay_checks() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool.clone());
        let todo = applied(
            store
                .create(user_id, &CreateTodoRequest::new("Task"), "create", now())
                .await
                .unwrap(),
        );
        let patch = TodoPatch {
            title: Some("First edit".to_owned()),
            ..Default::default()
        };

        let updated = applied(
            store
                .update_if_revision(user_id, todo.id, 1, &patch, "first-edit", now())
                .await
                .unwrap(),
        );
        assert_eq!(updated.revision, 2);
        assert!(matches!(
            store
                .update_if_revision(user_id, todo.id, 1, &patch, "first-edit", now())
                .await
                .unwrap(),
            TodoMutationOutcome::Replayed(ref replayed) if replayed.revision == 2
        ));

        let intervening = applied(
            store
                .update(
                    user_id,
                    todo.id,
                    &TodoPatch {
                        notes: Some(Some("Later change".to_owned())),
                        ..Default::default()
                    },
                    "later-edit",
                    now(),
                )
                .await
                .unwrap(),
        );
        assert_eq!(intervening.revision, 3);
        assert_eq!(
            store
                .create(user_id, &CreateTodoRequest::new("Task"), "create", now(),)
                .await
                .unwrap(),
            TodoMutationOutcome::PreviouslyHandled(todo.id)
        );
        assert_eq!(
            store
                .update_if_revision(user_id, todo.id, 1, &patch, "first-edit", now())
                .await
                .unwrap(),
            TodoMutationOutcome::PreviouslyHandled(todo.id)
        );
        assert!(matches!(
            store
                .update_if_revision(user_id, todo.id, 1, &patch, "stale-edit", now())
                .await,
            Err(TodoError::StaleRevision {
                expected: 1,
                actual: 3
            })
        ));
        assert_eq!(
            store
                .update_if_revision(
                    user_id,
                    todo.id,
                    1,
                    &TodoPatch {
                        title: Some("Different payload".to_owned()),
                        ..Default::default()
                    },
                    "first-edit",
                    now(),
                )
                .await
                .unwrap(),
            TodoMutationOutcome::IdempotencyConflict
        );

        let stored_revision = sqlx::query_scalar::<_, i64>(
            "SELECT MIN(resulting_revision) FROM todo_mutation_receipts WHERE todo_id = ? AND action = 'update'",
        )
        .bind(todo.id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored_revision, 2);
    }

    #[tokio::test]
    async fn revision_aware_status_methods_reject_stale_state() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool);
        let todo = applied(
            store
                .create(user_id, &CreateTodoRequest::new("Task"), "create", now())
                .await
                .unwrap(),
        );
        let completed = applied(
            store
                .complete_if_revision(user_id, todo.id, 1, "complete", now())
                .await
                .unwrap(),
        );
        assert_eq!(completed.revision, 2);
        let reopened = applied(
            store
                .reopen_if_revision(user_id, todo.id, 2, "reopen", now())
                .await
                .unwrap(),
        );
        assert_eq!(reopened.revision, 3);
        assert!(matches!(
            store
                .cancel_if_revision(user_id, todo.id, 2, "cancel-stale", now())
                .await,
            Err(TodoError::StaleRevision {
                expected: 2,
                actual: 3
            })
        ));
    }

    #[tokio::test]
    async fn records_complete_cancel_and_both_reopen_paths_append_only() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool.clone());
        let todo = applied(
            store
                .create(user_id, &CreateTodoRequest::new("Task"), "create", now())
                .await
                .unwrap(),
        );
        assert!(
            store
                .recent_completed(user_id, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store.recent_completed(user_id, 0).await,
            Err(TodoError::InvalidListLimit)
        ));

        let completed = applied(
            store
                .complete(user_id, todo.id, "complete", now() + TimeDelta::minutes(1))
                .await
                .unwrap(),
        );
        assert_eq!(completed.status, TodoStatus::Completed);
        let recent = store.recent_completed(user_id, 10).await.unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].todo.id, todo.id);
        assert_eq!(recent[0].completed_at, now() + TimeDelta::minutes(1));
        assert!(matches!(
            store
                .complete(user_id, todo.id, "complete-again", now())
                .await,
            Err(TodoError::InvalidTransition)
        ));
        let reopened_completed = applied(
            store
                .reopen(
                    user_id,
                    todo.id,
                    "reopen-completed",
                    now() + TimeDelta::minutes(2),
                )
                .await
                .unwrap(),
        );
        assert_eq!(reopened_completed.status, TodoStatus::Open);
        assert!(
            store
                .recent_completed(user_id, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let cancelled = applied(
            store
                .cancel(user_id, todo.id, "cancel", now() + TimeDelta::minutes(3))
                .await
                .unwrap(),
        );
        assert_eq!(cancelled.status, TodoStatus::Cancelled);
        let reopened_cancelled = applied(
            store
                .reopen(
                    user_id,
                    todo.id,
                    "reopen-cancelled",
                    now() + TimeDelta::minutes(4),
                )
                .await
                .unwrap(),
        );
        assert_eq!(reopened_cancelled.status, TodoStatus::Open);

        let details = store.show(user_id, todo.id).await.unwrap();
        let transitions = details
            .status_history
            .iter()
            .map(|change| (change.from, change.to))
            .collect::<Vec<_>>();
        assert_eq!(
            transitions,
            [
                (None, TodoStatus::Open),
                (Some(TodoStatus::Open), TodoStatus::Completed),
                (Some(TodoStatus::Completed), TodoStatus::Open),
                (Some(TodoStatus::Open), TodoStatus::Cancelled),
                (Some(TodoStatus::Cancelled), TodoStatus::Open),
            ]
        );
        assert!(
            sqlx::query("UPDATE todo_status_history SET to_status = 'cancelled' WHERE todo_id = ?")
                .bind(todo.id.to_string())
                .execute(&pool)
                .await
                .is_err()
        );
        assert!(
            sqlx::query("DELETE FROM todo_status_history WHERE todo_id = ?")
                .bind(todo.id.to_string())
                .execute(&pool)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn creates_replaces_and_cancels_due_notifications_transactionally() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool.clone());
        let reminder_store = ReminderStore::new(pool.clone());
        let due_at = now() + TimeDelta::hours(1);
        let mut request = CreateTodoRequest::new("Notify me");
        request.due_at = Some(due_at);
        request.notification_target = Some(test_delivery_target("owner"));
        let todo = applied(
            store
                .create(user_id, &request, "create", now())
                .await
                .unwrap(),
        );
        let first_reminder_id = todo.notification.as_ref().unwrap().reminder_id;
        assert_eq!(
            reminder_store
                .find(user_id, first_reminder_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Pending
        );

        let completed = applied(
            store
                .complete(user_id, todo.id, "complete", now() + TimeDelta::minutes(1))
                .await
                .unwrap(),
        );
        assert_eq!(completed.status, TodoStatus::Completed);
        assert_eq!(
            reminder_store
                .find(user_id, first_reminder_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Cancelled
        );
        let reopened = applied(
            store
                .reopen(user_id, todo.id, "reopen", now() + TimeDelta::minutes(2))
                .await
                .unwrap(),
        );
        assert!(reopened.notification.is_none());
        assert_eq!(
            reminder_store
                .find(user_id, first_reminder_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Cancelled
        );

        let replacement_due = due_at + TimeDelta::hours(1);
        let patch = TodoPatch {
            title: Some("Changed notification".to_owned()),
            due_at: Some(Some(replacement_due)),
            notification: NotificationUpdate::Replace(test_delivery_target("owner")),
            ..Default::default()
        };
        let replaced = applied(
            store
                .update(
                    user_id,
                    todo.id,
                    &patch,
                    "replace",
                    now() + TimeDelta::minutes(3),
                )
                .await
                .unwrap(),
        );
        let second_reminder_id = replaced.notification.unwrap().reminder_id;
        assert_ne!(first_reminder_id, second_reminder_id);
        let second = reminder_store
            .find(user_id, second_reminder_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.status, ReminderStatus::Pending);
        assert_eq!(second.due_at, replacement_due);
        assert_eq!(second.content, "Changed notification");

        applied(
            store
                .cancel(user_id, todo.id, "cancel", now() + TimeDelta::minutes(4))
                .await
                .unwrap(),
        );
        assert_eq!(
            reminder_store
                .find(user_id, second_reminder_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn generic_reminder_completion_removes_links_without_recreating_them() {
        let (_directory, pool, user_id) = test_database().await;
        let todo_store = TodoStore::new(pool.clone());
        let reminder_store = ReminderStore::new(pool.clone());
        let due_at = now() + TimeDelta::hours(1);
        let mut cancelled_request = CreateTodoRequest::new("Cancel reminder");
        cancelled_request.due_at = Some(due_at);
        cancelled_request.notification_target = Some(test_delivery_target("owner"));
        let cancelled_todo = applied(
            todo_store
                .create(user_id, &cancelled_request, "create-cancelled", now())
                .await
                .unwrap(),
        );
        let cancelled_reminder_id = cancelled_todo.notification.unwrap().reminder_id;

        assert_eq!(
            reminder_store
                .cancel(user_id, cancelled_reminder_id, "generic-cancel", now(),)
                .await
                .unwrap(),
            crate::reminder::CancelReminderOutcome::Cancelled
        );
        let cancelled_after_cleanup = todo_store
            .show(user_id, cancelled_todo.id)
            .await
            .unwrap()
            .todo;
        assert_eq!(cancelled_after_cleanup.revision, 2);
        assert!(cancelled_after_cleanup.notification.is_none());
        assert_eq!(
            todo_store
                .create(user_id, &cancelled_request, "create-cancelled", now(),)
                .await
                .unwrap(),
            TodoMutationOutcome::PreviouslyHandled(cancelled_todo.id)
        );
        let edited_after_cancel = applied(
            todo_store
                .update(
                    user_id,
                    cancelled_todo.id,
                    &TodoPatch {
                        title: Some("Edited after cancellation".to_owned()),
                        due_at: Some(Some(due_at + TimeDelta::hours(1))),
                        ..Default::default()
                    },
                    "edit-after-cancel",
                    now(),
                )
                .await
                .unwrap(),
        );
        assert!(edited_after_cancel.notification.is_none());

        let mut delivered_request = CreateTodoRequest::new("Deliver reminder");
        delivered_request.due_at = Some(due_at);
        delivered_request.notification_target = Some(test_delivery_target("owner"));
        let delivered_todo = applied(
            todo_store
                .create(user_id, &delivered_request, "create-delivered", now())
                .await
                .unwrap(),
        );
        let delivered_reminder_id = delivered_todo.notification.unwrap().reminder_id;
        let delivery_store = DeliveryStore::new(pool.clone());
        delivery_store.queue_due_reminder(due_at).await.unwrap();
        let claim = delivery_store
            .claim_next(due_at, now())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            claim.source,
            crate::delivery::store::DeliverySource::Reminder(delivered_reminder_id)
        );
        delivery_store.mark_sent(&claim, due_at).await.unwrap();
        let delivered_after_cleanup = todo_store
            .show(user_id, delivered_todo.id)
            .await
            .unwrap()
            .todo;
        assert_eq!(delivered_after_cleanup.revision, 2);
        assert!(delivered_after_cleanup.notification.is_none());
        let edited_after_delivery = applied(
            todo_store
                .update(
                    user_id,
                    delivered_todo.id,
                    &TodoPatch {
                        title: Some("Edited after delivery".to_owned()),
                        ..Default::default()
                    },
                    "edit-after-delivery",
                    due_at,
                )
                .await
                .unwrap(),
        );
        assert!(edited_after_delivery.notification.is_none());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM todo_due_notifications WHERE user_id = ?",
            )
            .bind(user_id.as_i64())
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn rejects_notified_past_due_but_allows_silent_past_due() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool);
        let mut silent = CreateTodoRequest::new("Past but silent");
        silent.due_at = Some(now() - TimeDelta::seconds(1));
        assert!(
            store
                .create(user_id, &silent, "silent", now())
                .await
                .is_ok()
        );

        let mut notified = silent.clone();
        notified.notification_target = Some(test_delivery_target("owner"));
        assert!(matches!(
            store.create(user_id, &notified, "notified", now()).await,
            Err(TodoError::InvalidNotificationDueTime)
        ));
    }

    #[tokio::test]
    async fn enables_and_disables_an_existing_todos_notification() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool.clone());
        let reminder_store = ReminderStore::new(pool.clone());
        let mut request = CreateTodoRequest::new("Enable later");
        request.due_at = Some(now() + TimeDelta::hours(1));
        let todo = applied(
            store
                .create(user_id, &request, "create", now())
                .await
                .unwrap(),
        );
        assert!(todo.notification.is_none());
        let patch = TodoPatch {
            notification: NotificationUpdate::Replace(test_delivery_target("owner")),
            ..Default::default()
        };

        let enabled = applied(
            store
                .update(user_id, todo.id, &patch, "enable", now())
                .await
                .unwrap(),
        );
        let reminder_id = enabled.notification.unwrap().reminder_id;
        assert_eq!(
            reminder_store
                .find(user_id, reminder_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Pending
        );
        let disabled = applied(
            store
                .update(
                    user_id,
                    todo.id,
                    &TodoPatch {
                        notification: NotificationUpdate::Disable,
                        ..Default::default()
                    },
                    "disable",
                    now(),
                )
                .await
                .unwrap(),
        );
        assert!(disabled.notification.is_none());
        assert_eq!(
            reminder_store
                .find(user_id, reminder_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn rolls_back_terminal_transition_while_notification_is_processing() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool.clone());
        let reminder_store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool);
        let mut request = CreateTodoRequest::new("In flight");
        request.due_at = Some(now() + TimeDelta::hours(1));
        request.notification_target = Some(test_delivery_target("owner"));
        let todo = applied(
            store
                .create(user_id, &request, "create", now())
                .await
                .unwrap(),
        );
        let reminder_id = todo.notification.as_ref().unwrap().reminder_id;
        delivery_store
            .queue_due_reminder(now() + TimeDelta::hours(2))
            .await
            .unwrap();
        delivery_store
            .claim_next(now() + TimeDelta::hours(2), now())
            .await
            .unwrap()
            .unwrap();

        assert!(matches!(
            store
                .complete(user_id, todo.id, "complete", now() + TimeDelta::hours(2))
                .await,
            Err(TodoError::NotificationBusy)
        ));
        assert_eq!(
            store.show(user_id, todo.id).await.unwrap().todo.status,
            TodoStatus::Open
        );
        assert_eq!(
            reminder_store
                .find(user_id, reminder_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Queued
        );
    }

    #[tokio::test]
    async fn terminal_transition_cancels_a_notification_waiting_to_retry() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool.clone());
        let reminder_store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool);
        let mut request = CreateTodoRequest::new("Retrying");
        request.due_at = Some(now() + TimeDelta::hours(1));
        request.notification_target = Some(test_delivery_target("owner"));
        let todo = applied(
            store
                .create(user_id, &request, "create-retrying", now())
                .await
                .unwrap(),
        );
        let reminder_id = todo.notification.as_ref().unwrap().reminder_id;
        let due_at = now() + TimeDelta::hours(2);
        delivery_store.queue_due_reminder(due_at).await.unwrap();
        let claim = delivery_store
            .claim_next(due_at, now())
            .await
            .unwrap()
            .unwrap();
        delivery_store
            .mark_failed(
                &claim,
                due_at,
                crate::delivery::DeliveryFailureKind::Network,
                Some(due_at + TimeDelta::minutes(1)),
            )
            .await
            .unwrap();

        let completed = applied(
            store
                .complete(user_id, todo.id, "complete-retrying", due_at)
                .await
                .unwrap(),
        );

        assert_eq!(completed.status, TodoStatus::Completed);
        assert!(completed.notification.is_none());
        assert_eq!(
            reminder_store
                .find(user_id, reminder_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn requires_explicit_notification_replacement_for_due_or_title_changes() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool);
        let mut request = CreateTodoRequest::new("Original");
        request.due_at = Some(now() + TimeDelta::hours(1));
        request.notification_target = Some(test_delivery_target("owner"));
        let todo = applied(
            store
                .create(user_id, &request, "create", now())
                .await
                .unwrap(),
        );
        let patch = TodoPatch {
            title: Some("Changed".to_owned()),
            ..Default::default()
        };

        assert!(matches!(
            store
                .update(user_id, todo.id, &patch, "update", now())
                .await,
            Err(TodoError::NotificationReplacementRequired)
        ));
        assert_eq!(
            store.show(user_id, todo.id).await.unwrap().todo.title,
            "Original"
        );
    }

    #[tokio::test]
    async fn schema_rejects_cross_owner_notification_links() {
        let (_directory, pool, owner) = test_database().await;
        let other = add_user(&pool, "other").await;
        let store = TodoStore::new(pool.clone());
        let mut owner_request = CreateTodoRequest::new("Owner");
        owner_request.due_at = Some(now() + TimeDelta::hours(1));
        owner_request.notification_target = Some(test_delivery_target("owner"));
        let owner_todo = applied(
            store
                .create(owner, &owner_request, "owner", now())
                .await
                .unwrap(),
        );
        let mut other_request = CreateTodoRequest::new("Other");
        other_request.due_at = owner_request.due_at;
        let other_todo = applied(
            store
                .create(other, &other_request, "other", now())
                .await
                .unwrap(),
        );

        let result = sqlx::query(
            "INSERT INTO todo_due_notifications (todo_id, user_id, reminder_id) VALUES (?, ?, ?)",
        )
        .bind(other_todo.id.to_string())
        .bind(other.as_i64())
        .bind(owner_todo.notification.unwrap().reminder_id.to_string())
        .execute(&pool)
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn schema_rejects_invalid_notification_lifecycle_states() {
        let (_directory, pool, user_id) = test_database().await;
        let store = TodoStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool.clone());
        let due_at = now() + TimeDelta::hours(1);
        let mut request = CreateTodoRequest::new("Linked task");
        request.due_at = Some(due_at);
        request.notification_target = Some(test_delivery_target("owner"));
        let linked = applied(
            store
                .create(user_id, &request, "linked", now())
                .await
                .unwrap(),
        );
        let reminder_id = linked.notification.unwrap().reminder_id;

        assert!(
            sqlx::query(
                "UPDATE todos SET status = 'completed', revision = revision + 1 WHERE id = ? AND user_id = ?",
            )
            .bind(linked.id.to_string())
            .bind(user_id.as_i64())
            .execute(&pool)
            .await
            .is_err()
        );

        sqlx::query("DELETE FROM todo_due_notifications WHERE todo_id = ? AND user_id = ?")
            .bind(linked.id.to_string())
            .bind(user_id.as_i64())
            .execute(&pool)
            .await
            .unwrap();
        delivery_store.queue_due_reminder(due_at).await.unwrap();
        assert!(
            sqlx::query(
                "INSERT INTO todo_due_notifications (todo_id, user_id, reminder_id) VALUES (?, ?, ?)",
            )
            .bind(linked.id.to_string())
            .bind(user_id.as_i64())
            .bind(reminder_id.to_string())
            .execute(&pool)
            .await
            .is_err()
        );

        sqlx::query(
            "UPDATE todos SET status = 'completed', revision = revision + 1 WHERE id = ? AND user_id = ?",
        )
        .bind(linked.id.to_string())
        .bind(user_id.as_i64())
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            sqlx::query(
                "INSERT INTO todo_due_notifications (todo_id, user_id, reminder_id) VALUES (?, ?, ?)",
            )
            .bind(linked.id.to_string())
            .bind(user_id.as_i64())
            .bind(reminder_id.to_string())
            .execute(&pool)
            .await
            .is_err()
        );
    }

    fn applied(outcome: TodoMutationOutcome) -> super::Todo {
        match outcome {
            TodoMutationOutcome::Applied(todo) => todo,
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
        let user_id = add_user(&pool, "owner").await;
        (directory, pool, user_id)
    }

    async fn add_user(pool: &SqlitePool, external_id: &str) -> UserId {
        IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal(external_id), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id
    }

    fn now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 20, 12, 0, 0)
            .single()
            .unwrap()
    }
}
