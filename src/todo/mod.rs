use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::{identity::UserId, transport::DeliveryTarget};

pub(crate) mod service;
pub(crate) mod store;

pub(crate) const MAX_TITLE_BYTES: usize = 512;
pub(crate) const MAX_NOTES_BYTES: usize = 4096;
pub(crate) const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;
pub(crate) const MAX_LIST_LIMIT: u32 = 100;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TodoId(Uuid);

impl TodoId {
    pub(crate) fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for TodoId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl fmt::Debug for TodoId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for TodoId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TodoStatus {
    Open,
    Completed,
    Cancelled,
}

impl TodoStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl TryFrom<&str> for TodoStatus {
    type Error = TodoError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "open" => Ok(Self::Open),
            "completed" => Ok(Self::Completed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(TodoError::InvalidStoredValue("todo status")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TodoPriority {
    None,
    Low,
    Medium,
    High,
}

impl TodoPriority {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

impl TryFrom<&str> for TodoPriority {
    type Error = TodoError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "none" => Ok(Self::None),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            _ => Err(TodoError::InvalidStoredValue("todo priority")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TodoDueNotification {
    pub(crate) reminder_id: Uuid,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Todo {
    pub(crate) id: TodoId,
    pub(crate) user_id: UserId,
    pub(crate) revision: u64,
    pub(crate) title: String,
    pub(crate) notes: Option<String>,
    pub(crate) status: TodoStatus,
    pub(crate) priority: TodoPriority,
    pub(crate) due_at: Option<DateTime<Utc>>,
    pub(crate) notification: Option<TodoDueNotification>,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) updated_at: DateTime<Utc>,
}

impl fmt::Debug for Todo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Todo")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("revision", &self.revision)
            .field("title", &"[REDACTED]")
            .field("notes", &self.notes.as_ref().map(|_| "[REDACTED]"))
            .field("status", &self.status)
            .field("priority", &self.priority)
            .field("due_at", &self.due_at)
            .field("notification", &self.notification)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TodoStatusChange {
    pub(crate) sequence: u64,
    pub(crate) from: Option<TodoStatus>,
    pub(crate) to: TodoStatus,
    pub(crate) changed_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TodoDetails {
    pub(crate) todo: Todo,
    pub(crate) status_history: Vec<TodoStatusChange>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TodoStatusFilter {
    All,
    #[default]
    Open,
    Completed,
    Cancelled,
}

impl TodoStatusFilter {
    pub(super) const fn status(self) -> Option<TodoStatus> {
        match self {
            Self::All => None,
            Self::Open => Some(TodoStatus::Open),
            Self::Completed => Some(TodoStatus::Completed),
            Self::Cancelled => Some(TodoStatus::Cancelled),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TodoDueFilter {
    #[default]
    Any,
    Upcoming,
    Overdue,
    None,
}

impl TodoDueFilter {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Upcoming => "upcoming",
            Self::Overdue => "overdue",
            Self::None => "none",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TodoListFilter {
    pub(crate) status: TodoStatusFilter,
    pub(crate) priority: Option<TodoPriority>,
    pub(crate) due: TodoDueFilter,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CreateTodoRequest {
    pub(crate) title: String,
    pub(crate) notes: Option<String>,
    pub(crate) priority: TodoPriority,
    pub(crate) due_at: Option<DateTime<Utc>>,
    pub(crate) notification_target: Option<DeliveryTarget>,
}

impl CreateTodoRequest {
    pub(crate) fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            notes: None,
            priority: TodoPriority::None,
            due_at: None,
            notification_target: None,
        }
    }
}

impl fmt::Debug for CreateTodoRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CreateTodoRequest")
            .field("title", &"[REDACTED]")
            .field("notes", &self.notes.as_ref().map(|_| "[REDACTED]"))
            .field("priority", &self.priority)
            .field("due_at", &self.due_at)
            .field(
                "notification_target",
                &self.notification_target.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum NotificationUpdate {
    Unchanged,
    Disable,
    Replace(DeliveryTarget),
}

impl fmt::Debug for NotificationUpdate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unchanged => "Unchanged",
            Self::Disable => "Disable",
            Self::Replace(_) => "Replace([REDACTED])",
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TodoPatch {
    pub(crate) title: Option<String>,
    pub(crate) notes: Option<Option<String>>,
    pub(crate) priority: Option<TodoPriority>,
    pub(crate) due_at: Option<Option<DateTime<Utc>>>,
    pub(crate) notification: NotificationUpdate,
}

impl Default for TodoPatch {
    fn default() -> Self {
        Self {
            title: None,
            notes: None,
            priority: None,
            due_at: None,
            notification: NotificationUpdate::Unchanged,
        }
    }
}

impl fmt::Debug for TodoPatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TodoPatch")
            .field("title", &self.title.as_ref().map(|_| "[REDACTED]"))
            .field(
                "notes",
                &self
                    .notes
                    .as_ref()
                    .map(|notes| notes.as_ref().map(|_| "[REDACTED]")),
            )
            .field("priority", &self.priority)
            .field("due_at", &self.due_at)
            .field(
                "notification",
                &match self.notification {
                    NotificationUpdate::Unchanged => "Unchanged",
                    NotificationUpdate::Disable => "Disable",
                    NotificationUpdate::Replace(_) => "Replace([REDACTED])",
                },
            )
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TodoMutationOutcome {
    Applied(Todo),
    Replayed(Todo),
    PreviouslyHandled(TodoId),
    IdempotencyConflict,
}

pub(super) fn validate_title(value: &str) -> Result<String, TodoError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_TITLE_BYTES {
        return Err(TodoError::InvalidTitle);
    }
    Ok(value.to_owned())
}

pub(super) fn validate_notes(value: Option<&str>) -> Result<Option<String>, TodoError> {
    value
        .map(|value| {
            let value = value.trim();
            if value.is_empty() || value.len() > MAX_NOTES_BYTES {
                Err(TodoError::InvalidNotes)
            } else {
                Ok(value.to_owned())
            }
        })
        .transpose()
}

pub(super) fn validate_idempotency_key(value: &str) -> Result<(), TodoError> {
    if value.trim().is_empty() || value.len() > MAX_IDEMPOTENCY_KEY_BYTES {
        Err(TodoError::InvalidIdempotencyKey)
    } else {
        Ok(())
    }
}

#[derive(Error)]
pub(crate) enum TodoError {
    #[error("todo database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("todo operation requires an active user")]
    Forbidden,
    #[error("todo was not found")]
    NotFound,
    #[error("todo title must contain between 1 and {MAX_TITLE_BYTES} UTF-8 bytes")]
    InvalidTitle,
    #[error("todo notes must contain between 1 and {MAX_NOTES_BYTES} UTF-8 bytes when present")]
    InvalidNotes,
    #[error("todo idempotency key is invalid")]
    InvalidIdempotencyKey,
    #[error("todo list limit must be between 1 and {MAX_LIST_LIMIT}")]
    InvalidListLimit,
    #[error("a due notification requires a future UTC due time")]
    InvalidNotificationDueTime,
    #[error(
        "changing a notified todo's title or due time requires replacing or disabling its notification"
    )]
    NotificationReplacementRequired,
    #[error("a due notification is currently being delivered")]
    NotificationBusy,
    #[error("todo cannot transition from its current status")]
    InvalidTransition,
    #[error("todo revision changed (expected {expected}, found {actual})")]
    StaleRevision { expected: u64, actual: u64 },
    #[error("stored todo field is invalid: {0}")]
    InvalidStoredValue(&'static str),
    #[error("stored todo timestamp is invalid")]
    InvalidTimestamp,
    #[error("stored todo ID is invalid")]
    InvalidId(#[from] uuid::Error),
    #[error("todo reminder operation failed")]
    Reminder(#[from] crate::reminder::store::StoreError),
}

impl fmt::Debug for TodoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Database(_) => "Database",
            Self::Forbidden => "Forbidden",
            Self::NotFound => "NotFound",
            Self::InvalidTitle => "InvalidTitle",
            Self::InvalidNotes => "InvalidNotes",
            Self::InvalidIdempotencyKey => "InvalidIdempotencyKey",
            Self::InvalidListLimit => "InvalidListLimit",
            Self::InvalidNotificationDueTime => "InvalidNotificationDueTime",
            Self::NotificationReplacementRequired => "NotificationReplacementRequired",
            Self::NotificationBusy => "NotificationBusy",
            Self::InvalidTransition => "InvalidTransition",
            Self::StaleRevision { .. } => "StaleRevision",
            Self::InvalidStoredValue(_) => "InvalidStoredValue",
            Self::InvalidTimestamp => "InvalidTimestamp",
            Self::InvalidId(_) => "InvalidId",
            Self::Reminder(_) => "Reminder",
        };
        formatter.debug_tuple("TodoError").field(&kind).finish()
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::{
        CreateTodoRequest, MAX_NOTES_BYTES, Todo, TodoError, TodoId, TodoPriority, TodoStatus,
        validate_notes, validate_title,
    };
    use crate::identity::UserId;

    #[test]
    fn trims_and_bounds_user_text() {
        assert_eq!(validate_title("  Call Mom  ").unwrap(), "Call Mom");
        assert_eq!(
            validate_notes(Some("  details  ")).unwrap().as_deref(),
            Some("details")
        );
        assert!(matches!(
            validate_title("\n\t"),
            Err(TodoError::InvalidTitle)
        ));
        assert!(matches!(
            validate_notes(Some(&"x".repeat(MAX_NOTES_BYTES + 1))),
            Err(TodoError::InvalidNotes)
        ));
    }

    #[test]
    fn debug_redacts_user_text_and_delivery_target() {
        let request = CreateTodoRequest::new("private title");
        let todo = Todo {
            id: TodoId::new(),
            user_id: UserId::from_i64(1),
            revision: 1,
            title: "private title".to_owned(),
            notes: Some("private notes".to_owned()),
            status: TodoStatus::Open,
            priority: TodoPriority::High,
            due_at: None,
            notification: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let output = format!("{request:?} {todo:?}");
        assert!(!output.contains("private title"));
        assert!(!output.contains("private notes"));
        assert!(output.contains("[REDACTED]"));
    }
}
