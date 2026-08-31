use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use uuid::Uuid;

use crate::{
    identity::UserId,
    reminder::{
        CancelReminderOutcome, CreateReminderOutcome, NewReminder, ReminderStatus,
        store::ReminderStore,
    },
    transport::DeliveryTarget,
};

use super::{
    CreateTodoRequest, MAX_LIST_LIMIT, NotificationUpdate, Todo, TodoDetails, TodoDueNotification,
    TodoError, TodoId, TodoListFilter, TodoMutationOutcome, TodoPatch, TodoPriority, TodoStatus,
    TodoStatusChange, validate_idempotency_key, validate_notes, validate_title,
};

const MAX_STATUS_HISTORY: i64 = 100;
const TODO_SELECT: &str = r#"
    SELECT todos.id, todos.user_id, todos.revision, todos.title, todos.notes, todos.status, todos.priority,
        todos.due_at_unix, todos.created_at_unix, todos.updated_at_unix,
        todo_due_notifications.reminder_id
    FROM todos
    LEFT JOIN todo_due_notifications
        ON todo_due_notifications.todo_id = todos.id
        AND todo_due_notifications.user_id = todos.user_id
"#;

#[derive(Clone, Debug)]
pub(crate) struct TodoStore {
    pool: SqlitePool,
}

impl TodoStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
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
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        if let Some(outcome) = replay_receipt(
            &mut transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "create",
        )
        .await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        validate_new_notification(request.due_at, request.notification_target.as_ref(), now)?;
        if let Some(target) = request.notification_target.as_ref() {
            require_owned_target(&mut transaction, user_id, target).await?;
        }

        let id = TodoId::new();
        let id_value = id.to_string();
        let user_id_value = user_id.as_i64();
        let now_unix = now.timestamp();
        sqlx::query(
            r#"INSERT INTO todos (
                   id, user_id, title, notes, status, priority, due_at_unix,
                   created_at_unix, updated_at_unix
               ) VALUES (?, ?, ?, ?, 'open', ?, ?, ?, ?)"#,
        )
        .bind(&id_value)
        .bind(user_id_value)
        .bind(&title)
        .bind(&notes)
        .bind(request.priority.as_str())
        .bind(request.due_at.map(|value| value.timestamp()))
        .bind(now_unix)
        .bind(now_unix)
        .execute(&mut *transaction)
        .await?;

        if let (Some(due_at), Some(target)) = (request.due_at, request.notification_target.as_ref())
        {
            create_notification(
                &mut transaction,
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
        let todo = fetch_todo(&mut transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue("inserted todo"))?;
        insert_receipt(
            &mut transaction,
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
        require_active_user_pool(&self.pool, user_id).await?;
        let status = filter.status.status().map(TodoStatus::as_str);
        let priority = filter.priority.map(TodoPriority::as_str);
        let due = filter.due.as_str();
        let query = format!(
            "{TODO_SELECT} WHERE todos.user_id = ? \
             AND (? IS NULL OR todos.status = ?) \
             AND (? IS NULL OR todos.priority = ?) \
             AND (? = 'any' \
                 OR (? = 'upcoming' AND todos.due_at_unix >= ?) \
                 OR (? = 'overdue' AND todos.due_at_unix < ?) \
                 OR (? = 'none' AND todos.due_at_unix IS NULL)) \
             ORDER BY CASE WHEN todos.due_at_unix IS NULL THEN 1 ELSE 0 END, \
             todos.due_at_unix, todos.updated_at_unix DESC, todos.id LIMIT ?"
        );
        let rows = sqlx::query_as::<_, TodoRow>(sqlx::AssertSqlSafe(query))
            .bind(user_id.as_i64())
            .bind(status)
            .bind(status)
            .bind(priority)
            .bind(priority)
            .bind(due)
            .bind(due)
            .bind(now.timestamp())
            .bind(due)
            .bind(now.timestamp())
            .bind(due)
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(Todo::try_from).collect()
    }

    pub(crate) async fn show(&self, user_id: UserId, id: TodoId) -> Result<TodoDetails, TodoError> {
        let mut transaction = self.pool.begin().await?;
        require_active_user(&mut transaction, user_id).await?;
        let id_value = id.to_string();
        let todo = fetch_todo(&mut transaction, user_id.as_i64(), &id_value)
            .await?
            .ok_or(TodoError::NotFound)?;
        let rows = sqlx::query_as::<_, HistoryRow>(
            r#"SELECT sequence, from_status, to_status, changed_at_unix
               FROM (
                   SELECT sequence, from_status, to_status, changed_at_unix
                   FROM todo_status_history
                   WHERE todo_id = ? AND user_id = ?
                   ORDER BY sequence DESC LIMIT ?
               ) ORDER BY sequence"#,
        )
        .bind(&id_value)
        .bind(user_id.as_i64())
        .bind(MAX_STATUS_HISTORY)
        .fetch_all(&mut *transaction)
        .await?;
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
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        if let Some(outcome) = replay_receipt(
            &mut transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "update",
        )
        .await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let user_id_value = user_id.as_i64();
        let id_value = id.to_string();
        let existing = fetch_todo(&mut transaction, user_id_value, &id_value)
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
            require_owned_target(&mut transaction, user_id, target).await?;
        }

        if matches!(
            patch.notification,
            NotificationUpdate::Disable | NotificationUpdate::Replace(_)
        ) {
            remove_notification(&mut transaction, user_id, &existing, &key_hash, now).await?;
        }
        let revision = fetch_todo(&mut transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue("todo removed during update"))?
            .revision;
        let result = sqlx::query(
            r#"UPDATE todos
               SET title = ?, notes = ?, priority = ?, due_at_unix = ?,
                    revision = revision + 1, updated_at_unix = MAX(updated_at_unix, ?)
                WHERE id = ? AND user_id = ? AND revision = ?"#,
        )
        .bind(next_title)
        .bind(next_notes)
        .bind(next_priority.as_str())
        .bind(next_due_at.map(|value| value.timestamp()))
        .bind(now.timestamp())
        .bind(&id_value)
        .bind(user_id_value)
        .bind(revision_i64(revision)?)
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() != 1 {
            return Err(TodoError::InvalidStoredValue(
                "todo revision changed in transaction",
            ));
        }
        if let NotificationUpdate::Replace(target) = &patch.notification {
            create_notification(
                &mut transaction,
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
        let todo = fetch_todo(&mut transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue("updated todo"))?;
        insert_receipt(
            &mut transaction,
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
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&mut transaction, user_id, &key_hash, &payload_hash, action).await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let user_id_value = user_id.as_i64();
        let id_value = id.to_string();
        let existing = fetch_todo(&mut transaction, user_id_value, &id_value)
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
            remove_notification(&mut transaction, user_id, &existing, &key_hash, now).await?;
        }
        let revision = fetch_todo(&mut transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue(
                "todo removed during transition",
            ))?
            .revision;
        let result = sqlx::query(
            r#"UPDATE todos
               SET status = ?, revision = revision + 1,
                   updated_at_unix = MAX(updated_at_unix, ?)
               WHERE id = ? AND user_id = ? AND status = ? AND revision = ?"#,
        )
        .bind(target.as_str())
        .bind(now.timestamp())
        .bind(&id_value)
        .bind(user_id_value)
        .bind(existing.status.as_str())
        .bind(revision_i64(revision)?)
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() != 1 {
            return Err(TodoError::InvalidTransition);
        }
        let todo = fetch_todo(&mut transaction, user_id_value, &id_value)
            .await?
            .ok_or(TodoError::InvalidStoredValue("transitioned todo"))?;
        insert_receipt(
            &mut transaction,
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

#[derive(FromRow)]
struct TodoRow {
    id: String,
    user_id: i64,
    revision: i64,
    title: String,
    notes: Option<String>,
    status: String,
    priority: String,
    due_at_unix: Option<i64>,
    created_at_unix: i64,
    updated_at_unix: i64,
    reminder_id: Option<String>,
}

impl TryFrom<TodoRow> for Todo {
    type Error = TodoError;

    fn try_from(row: TodoRow) -> Result<Self, Self::Error> {
        Ok(Self {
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
            notification: row
                .reminder_id
                .map(|id| {
                    Uuid::parse_str(&id).map(|reminder_id| TodoDueNotification { reminder_id })
                })
                .transpose()?,
            created_at: timestamp(row.created_at_unix)?,
            updated_at: timestamp(row.updated_at_unix)?,
        })
    }
}

#[derive(FromRow)]
struct HistoryRow {
    sequence: i64,
    from_status: Option<String>,
    to_status: String,
    changed_at_unix: i64,
}

impl TryFrom<HistoryRow> for TodoStatusChange {
    type Error = TodoError;

    fn try_from(row: HistoryRow) -> Result<Self, Self::Error> {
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

#[derive(FromRow)]
struct ReceiptRow {
    payload_sha256: String,
    action: String,
    todo_id: String,
    resulting_revision: i64,
}

struct NewReceipt<'a> {
    key_hash: &'a str,
    payload_hash: &'a str,
    action: &'a str,
    todo_id: &'a str,
    resulting_revision: u64,
    now: DateTime<Utc>,
}

async fn replay_receipt(
    connection: &mut SqliteConnection,
    user_id: UserId,
    key_hash: &str,
    payload_hash: &str,
    action: &str,
) -> Result<Option<TodoMutationOutcome>, TodoError> {
    let receipt = sqlx::query_as::<_, ReceiptRow>(
        r#"SELECT payload_sha256, action, todo_id, resulting_revision
           FROM todo_mutation_receipts
           WHERE user_id = ? AND idempotency_key_sha256 = ?"#,
    )
    .bind(user_id.as_i64())
    .bind(key_hash)
    .fetch_optional(&mut *connection)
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

async fn insert_receipt(
    connection: &mut SqliteConnection,
    user_id: UserId,
    receipt: NewReceipt<'_>,
) -> Result<(), TodoError> {
    sqlx::query(
        r#"INSERT INTO todo_mutation_receipts (
               user_id, idempotency_key_sha256, payload_sha256, action, todo_id,
               resulting_revision, handled_at_unix
           ) VALUES (?, ?, ?, ?, ?, ?, ?)"#,
    )
    .bind(user_id.as_i64())
    .bind(receipt.key_hash)
    .bind(receipt.payload_hash)
    .bind(receipt.action)
    .bind(receipt.todo_id)
    .bind(revision_i64(receipt.resulting_revision)?)
    .bind(receipt.now.timestamp())
    .execute(connection)
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn create_notification(
    connection: &mut SqliteConnection,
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
    sqlx::query(
        "INSERT INTO todo_due_notifications (todo_id, user_id, reminder_id) VALUES (?, ?, ?)",
    )
    .bind(todo_id)
    .bind(user_id.as_i64())
    .bind(reminder.id.to_string())
    .execute(connection)
    .await?;
    Ok(())
}

async fn remove_notification(
    connection: &mut SqliteConnection,
    user_id: UserId,
    todo: &Todo,
    key_hash: &str,
    now: DateTime<Utc>,
) -> Result<(), TodoError> {
    cancel_linked_notification(connection, user_id, todo, key_hash, now).await?;
    sqlx::query("DELETE FROM todo_due_notifications WHERE todo_id = ? AND user_id = ?")
        .bind(todo.id.to_string())
        .bind(user_id.as_i64())
        .execute(connection)
        .await?;
    Ok(())
}

async fn cancel_linked_notification(
    connection: &mut SqliteConnection,
    user_id: UserId,
    todo: &Todo,
    key_hash: &str,
    now: DateTime<Utc>,
) -> Result<(), TodoError> {
    let Some(notification) = todo.notification.as_ref() else {
        return Ok(());
    };
    let status = sqlx::query_scalar::<_, String>(
        "SELECT status FROM reminders WHERE id = ? AND user_id = ?",
    )
    .bind(notification.reminder_id.to_string())
    .bind(user_id.as_i64())
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(TodoError::InvalidStoredValue("linked todo reminder"))?;
    let status = ReminderStatus::try_from(status.as_str())
        .map_err(|_| TodoError::InvalidStoredValue("linked todo reminder status"))?;
    match status {
        ReminderStatus::Pending | ReminderStatus::Queued => {
            // The enclosing todo mutation advances the revision after cancelling the reminder.
            sqlx::query("DELETE FROM todo_due_notifications WHERE todo_id = ? AND user_id = ?")
                .bind(todo.id.to_string())
                .bind(user_id.as_i64())
                .execute(&mut *connection)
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

async fn require_owned_target(
    connection: &mut SqliteConnection,
    user_id: UserId,
    target: &DeliveryTarget,
) -> Result<(), TodoError> {
    let owned = sqlx::query_scalar::<_, i64>(
        r#"SELECT EXISTS(
               SELECT 1 FROM user_identities
               JOIN users ON users.id = user_identities.user_id AND users.status = 'active'
               WHERE user_identities.user_id = ? AND user_identities.transport = ?
                   AND user_identities.external_id = ?
           )"#,
    )
    .bind(user_id.as_i64())
    .bind(target.transport.as_str())
    .bind(target.address.as_str())
    .fetch_one(connection)
    .await?;
    if owned == 0 {
        Err(TodoError::Forbidden)
    } else {
        Ok(())
    }
}

async fn require_active_user(
    connection: &mut SqliteConnection,
    user_id: UserId,
) -> Result<(), TodoError> {
    let active = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id = ? AND status = 'active')",
    )
    .bind(user_id.as_i64())
    .fetch_one(connection)
    .await?;
    if active == 0 {
        Err(TodoError::Forbidden)
    } else {
        Ok(())
    }
}

async fn require_active_user_pool(pool: &SqlitePool, user_id: UserId) -> Result<(), TodoError> {
    let active = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id = ? AND status = 'active')",
    )
    .bind(user_id.as_i64())
    .fetch_one(pool)
    .await?;
    if active == 0 {
        Err(TodoError::Forbidden)
    } else {
        Ok(())
    }
}

async fn fetch_todo(
    connection: &mut SqliteConnection,
    user_id: i64,
    id: &str,
) -> Result<Option<Todo>, TodoError> {
    let query = format!("{TODO_SELECT} WHERE todos.id = ? AND todos.user_id = ?");
    sqlx::query_as::<_, TodoRow>(sqlx::AssertSqlSafe(query))
        .bind(id)
        .bind(user_id)
        .fetch_optional(connection)
        .await?
        .map(Todo::try_from)
        .transpose()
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
    async fn creates_lists_and_reads_only_owner_todos_with_receipts() {
        let (pool, owner) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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
        let (pool, user_id) = test_database().await;
        let store = TodoStore::new(pool.clone());
        let todo = applied(
            store
                .create(user_id, &CreateTodoRequest::new("Task"), "create", now())
                .await
                .unwrap(),
        );

        let completed = applied(
            store
                .complete(user_id, todo.id, "complete", now() + TimeDelta::minutes(1))
                .await
                .unwrap(),
        );
        assert_eq!(completed.status, TodoStatus::Completed);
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
        let (pool, user_id) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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
        let (pool, owner) = test_database().await;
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
        let (pool, user_id) = test_database().await;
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

    async fn test_database() -> (SqlitePool, UserId) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.keep().join("assistant.db");
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let user_id = add_user(&pool, "owner").await;
        (pool, user_id)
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
