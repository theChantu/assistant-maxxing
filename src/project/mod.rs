use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    identity::UserId,
    todo::{TodoId, TodoPriority},
};

pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod notes;
pub(crate) mod presentation;
pub(crate) mod section;
pub(crate) mod store;
pub(crate) mod tools;

pub(crate) const MAX_PROJECT_NAME_BYTES: usize = 120;
pub(crate) const MAX_ACTIVE_PROJECTS: u64 = 25;
pub(crate) const MAX_PROJECT_RESOURCES_PER_KIND: u64 = 100;
pub(crate) const PROJECT_STALLED_DAYS: i64 = 14;
pub(crate) const MAX_LIST_LIMIT: u32 = 100;
pub(crate) const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ProjectId(Uuid);

impl ProjectId {
    pub(crate) fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for ProjectId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl fmt::Debug for ProjectId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for ProjectId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectStatus {
    Active,
    Archived,
}

impl ProjectStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }
}

impl TryFrom<&str> for ProjectStatus {
    type Error = ProjectError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "active" => Ok(Self::Active),
            "archived" => Ok(Self::Archived),
            _ => Err(ProjectError::InvalidStoredValue("project status")),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Project {
    pub(crate) id: ProjectId,
    pub(crate) user_id: UserId,
    pub(crate) revision: u64,
    pub(crate) name: String,
    pub(crate) status: ProjectStatus,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) updated_at: DateTime<Utc>,
    pub(crate) archived_at: Option<DateTime<Utc>>,
}

impl fmt::Debug for Project {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Project")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("revision", &self.revision)
            .field("name", &"[REDACTED]")
            .field("status", &self.status)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("archived_at", &self.archived_at)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectListFilter {
    Active,
    Archived,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectResourceKind {
    Todo,
    Reminder,
    Memory,
    Routine,
    Conversation,
}

impl ProjectResourceKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::Reminder => "reminder",
            Self::Memory => "memory",
            Self::Routine => "routine",
            Self::Conversation => "conversation",
        }
    }

    pub(super) const fn table(self) -> &'static str {
        match self {
            Self::Todo => "project_todos",
            Self::Reminder => "project_reminders",
            Self::Memory => "project_memories",
            Self::Routine => "project_routines",
            Self::Conversation => "project_conversations",
        }
    }

    pub(super) const fn resource_column(self) -> &'static str {
        match self {
            Self::Todo => "todo_id",
            Self::Reminder => "reminder_id",
            Self::Memory => "memory_id",
            Self::Routine => "automation_id",
            Self::Conversation => "conversation_id",
        }
    }
}

impl FromStr for ProjectResourceKind {
    type Err = ProjectError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "todo" => Ok(Self::Todo),
            "reminder" => Ok(Self::Reminder),
            "memory" => Ok(Self::Memory),
            "routine" => Ok(Self::Routine),
            "conversation" => Ok(Self::Conversation),
            _ => Err(ProjectError::InvalidResourceKind),
        }
    }
}

/// A resource as shown in a confirmation, and the project it currently belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectResourceInfo {
    pub(crate) label: String,
    pub(crate) project_id: Option<ProjectId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectResources {
    pub(crate) todo_ids: Vec<String>,
    pub(crate) reminder_ids: Vec<String>,
    pub(crate) memory_ids: Vec<String>,
    pub(crate) routine_ids: Vec<String>,
    pub(crate) conversation_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectDetails {
    pub(crate) project: Project,
    pub(crate) resources: ProjectResources,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectHealth {
    pub(crate) project: Project,
    pub(crate) open_todos: u64,
    pub(crate) completed_todos: u64,
    pub(crate) overdue_todos: u64,
    pub(crate) active_reminders: u64,
    pub(crate) memories: u64,
    pub(crate) routines: u64,
    pub(crate) attention_routines: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProjectReviewStatus {
    NeedsAttention,
    NoNextAction,
    Stalled,
    OnTrack,
}

impl ProjectReviewStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::NeedsAttention => "needs_attention",
            Self::NoNextAction => "no_next_action",
            Self::Stalled => "stalled",
            Self::OnTrack => "on_track",
        }
    }

    pub(super) const fn rank(self) -> u8 {
        match self {
            Self::NeedsAttention => 0,
            Self::NoNextAction => 1,
            Self::Stalled => 2,
            Self::OnTrack => 3,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProjectNextAction {
    pub(crate) todo_id: TodoId,
    pub(crate) title: String,
    pub(crate) priority: TodoPriority,
    pub(crate) due_at: Option<DateTime<Utc>>,
}

impl fmt::Debug for ProjectNextAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProjectNextAction")
            .field("todo_id", &self.todo_id)
            .field("title", &"[REDACTED]")
            .field("priority", &self.priority)
            .field("due_at", &self.due_at)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectReviewItem {
    pub(crate) health: ProjectHealth,
    pub(crate) status: ProjectReviewStatus,
    pub(crate) latest_activity_at: DateTime<Utc>,
    pub(crate) next_action: Option<ProjectNextAction>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectMutationReceipt {
    pub(crate) project_id: ProjectId,
    pub(crate) resulting_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProjectMutationOutcome {
    Applied(Project),
    Replayed(ProjectMutationReceipt),
    IdempotencyConflict,
}

pub(crate) fn validate_name(value: &str) -> Result<String, ProjectError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_PROJECT_NAME_BYTES {
        Err(ProjectError::InvalidName)
    } else {
        Ok(value.to_owned())
    }
}

pub(super) fn validate_idempotency_key(value: &str) -> Result<(), ProjectError> {
    if value.trim().is_empty() || value.len() > MAX_IDEMPOTENCY_KEY_BYTES {
        Err(ProjectError::InvalidIdempotencyKey)
    } else {
        Ok(())
    }
}

#[derive(Error)]
pub(crate) enum ProjectError {
    #[error("project database operation failed")]
    Database(#[from] sea_orm::DbErr),
    #[error("project operation requires an active user")]
    Forbidden,
    #[error("project was not found")]
    NotFound,
    #[error("project name must contain between 1 and {MAX_PROJECT_NAME_BYTES} UTF-8 bytes")]
    InvalidName,
    #[error("project idempotency key is invalid")]
    InvalidIdempotencyKey,
    #[error("project list limit must be between 1 and {MAX_LIST_LIMIT}")]
    InvalidListLimit,
    #[error("at most {MAX_ACTIVE_PROJECTS} active projects are allowed")]
    ActiveLimit,
    #[error("archived projects cannot be changed")]
    Archived,
    #[error("project revision changed (expected {expected}, found {actual})")]
    StaleRevision { expected: u64, actual: u64 },
    #[error("project resource kind must be todo, reminder, memory, routine, or conversation")]
    InvalidResourceKind,
    #[error("project resource was not found")]
    ResourceNotFound,
    #[error("project resource already belongs to a project")]
    ResourceAlreadyAttached,
    #[error("a project can attach at most {MAX_PROJECT_RESOURCES_PER_KIND} resources of each kind")]
    ResourceLimit,
    #[error("project resource is not attached to this project")]
    ResourceNotAttached,
    #[error("project note must contain between 1 and 500 UTF-8 bytes")]
    InvalidNote,
    #[error("only a decision can settle a note, and only in a way that fits its kind")]
    InvalidSettlement,
    #[error("project note was not found")]
    NoteNotFound,
    #[error("a note's source must be one of the owner's messages")]
    NoteSourceNotFound,
    #[error("that note has already been settled")]
    NoteAlreadySettled,
    #[error("a project can have at most 200 notes")]
    NoteLimit,
    #[error("stored project field is invalid: {0}")]
    InvalidStoredValue(&'static str),
    #[error("stored project timestamp is invalid")]
    InvalidTimestamp,
    #[error("stored project ID is invalid")]
    InvalidId(#[from] uuid::Error),
}

impl fmt::Debug for ProjectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Database(_) => "Database",
            Self::Forbidden => "Forbidden",
            Self::NotFound => "NotFound",
            Self::InvalidName => "InvalidName",
            Self::InvalidIdempotencyKey => "InvalidIdempotencyKey",
            Self::InvalidListLimit => "InvalidListLimit",
            Self::ActiveLimit => "ActiveLimit",
            Self::Archived => "Archived",
            Self::StaleRevision { .. } => "StaleRevision",
            Self::InvalidResourceKind => "InvalidResourceKind",
            Self::ResourceNotFound => "ResourceNotFound",
            Self::ResourceAlreadyAttached => "ResourceAlreadyAttached",
            Self::ResourceLimit => "ResourceLimit",
            Self::ResourceNotAttached => "ResourceNotAttached",
            Self::InvalidNote => "InvalidNote",
            Self::InvalidSettlement => "InvalidSettlement",
            Self::NoteNotFound => "NoteNotFound",
            Self::NoteSourceNotFound => "NoteSourceNotFound",
            Self::NoteAlreadySettled => "NoteAlreadySettled",
            Self::NoteLimit => "NoteLimit",
            Self::InvalidStoredValue(_) => "InvalidStoredValue",
            Self::InvalidTimestamp => "InvalidTimestamp",
            Self::InvalidId(_) => "InvalidId",
        };
        formatter.debug_tuple("ProjectError").field(&kind).finish()
    }
}
