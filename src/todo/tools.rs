use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    model::types::ToolDefinition,
    todo::{
        CreateTodoRequest, MAX_NOTES_BYTES, MAX_TITLE_BYTES, NotificationUpdate, Todo, TodoDetails,
        TodoDueFilter, TodoError, TodoId, TodoListFilter, TodoMutationOutcome, TodoPatch,
        TodoPriority, TodoStatus, TodoStatusChange, TodoStatusFilter, service::TodoService,
    },
};

use crate::tools::{
    MAX_APPROVAL_SUMMARY_BYTES, Tool, ToolContext, ToolError, ToolFuture, ToolGroup,
    ToolPreparation, ToolPrepareFuture, ToolRequestContext, ToolRisk,
};

const DEFAULT_LIST_LIMIT: u32 = 10;
const MAX_TOOL_LIST_LIMIT: u32 = 20;
const LIST_NOTES_BYTES: usize = 256;
const DETAILS_NOTES_BYTES: usize = 2_048;
const SUMMARY_TEXT_BYTES: usize = 256;

#[derive(Clone)]
pub(crate) struct ListTodosTool {
    service: TodoService,
}

impl ListTodosTool {
    pub(crate) const fn new(service: TodoService) -> Self {
        Self { service }
    }
}

impl Tool for ListTodosTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Manage
    }

    fn name(&self) -> &'static str {
        "list_todos"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Read
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description:
                "List todos owned by the current user. Open todos are returned by default."
                    .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": ["open", "completed", "cancelled", "all"],
                        "description": "Defaults to open."
                    },
                    "priority": {
                        "type": "string",
                        "enum": ["none", "low", "medium", "high"]
                    },
                    "due": {
                        "type": "string",
                        "enum": ["any", "upcoming", "overdue", "none"],
                        "description": "Defaults to any; upcoming and overdue compare fixed UTC instants."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TOOL_LIST_LIMIT,
                        "description": "Defaults to 10."
                    }
                },
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_list(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_list(arguments)?;
            let todos = match self
                .service
                .list(
                    context.user_id,
                    TodoListFilter {
                        status: arguments.status.into(),
                        priority: arguments.priority.map(Into::into),
                        due: arguments.due.into(),
                    },
                    arguments.limit,
                    context.now,
                )
                .await
            {
                Ok(todos) => todos,
                Err(error) => return map_todo_error(error),
            };
            Ok(json!({
                "timezone": context.timezone.name(),
                "todos": todos
                    .iter()
                    .map(|todo| todo_value(todo, context.timezone, LIST_NOTES_BYTES))
                    .collect::<Vec<_>>()
            }))
        })
    }
}

#[derive(Clone)]
pub(crate) struct GetTodoTool {
    service: TodoService,
}

impl GetTodoTool {
    pub(crate) const fn new(service: TodoService) -> Self {
        Self { service }
    }
}

impl Tool for GetTodoTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Manage
    }

    fn name(&self) -> &'static str {
        "get_todo"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Read
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description:
                "Get one todo owned by the current user, including bounded status history."
                    .to_owned(),
            parameters: todo_id_schema(),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_todo_id(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let todo_id = parse_todo_id(arguments)?;
            match self.service.show(context.user_id, todo_id).await {
                Ok(details) => Ok(details_value(&details, context.timezone)),
                Err(error) => map_todo_error(error),
            }
        })
    }
}

#[derive(Clone)]
pub(crate) struct CreateTodoTool {
    service: TodoService,
}

impl CreateTodoTool {
    pub(crate) const fn new(service: TodoService) -> Self {
        Self { service }
    }
}

impl Tool for CreateTodoTool {
    fn name(&self) -> &'static str {
        "create_todo"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Write(crate::tools::RoutineArea::Todos)
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: concat!(
                "Create a todo. due_at is a fixed RFC3339 instant; call current_time first for ",
                "relative dates. A due notification needs a future due_at."
            )
            .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "title": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_TITLE_BYTES
                    },
                    "notes": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_NOTES_BYTES
                    },
                    "priority": {
                        "type": "string",
                        "enum": ["none", "low", "medium", "high"],
                        "description": "Defaults to none."
                    },
                    "due_at": {
                        "type": "string",
                        "format": "date-time",
                        "maxLength": 64,
                        "description": "A fixed RFC3339 instant."
                    },
                    "notify_due": {
                        "type": "boolean",
                        "description": "Notify at due_at."
                    }
                },
                "required": ["title", "notify_due"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_create(arguments).map(|_| ())
    }

    fn approval_summary(&self, arguments: &Value) -> Result<String, ToolError> {
        let arguments = parse_create(arguments)?;
        Ok(create_summary(&arguments, chrono_tz::UTC))
    }

    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let arguments = parse_create(arguments)?;
            if let Some(error) = create_notification_error(&arguments, context.now) {
                return Ok(ToolPreparation::ImmediateResult(error));
            }
            Ok(ToolPreparation::Ready {
                approval_summary: Some(create_summary(&arguments, context.timezone)),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_create(arguments)?;
            if let Some(error) = create_notification_error(&arguments, context.now) {
                return Ok(error);
            }
            let mut request = CreateTodoRequest::new(arguments.title);
            request.notes = arguments.notes;
            request.priority = arguments.priority.into();
            request.due_at = arguments.due_at;
            request.notification_target = arguments.notify_due.then_some(context.delivery_target);
            match self
                .service
                .create(
                    context.user_id,
                    &request,
                    &context.idempotency_key,
                    context.now,
                )
                .await
            {
                Ok(outcome) => mutation_value(outcome, context.timezone),
                Err(error) => map_todo_error(error),
            }
        })
    }
}

#[derive(Clone)]
pub(crate) struct UpdateTodoTool {
    service: TodoService,
}

impl UpdateTodoTool {
    pub(crate) const fn new(service: TodoService) -> Self {
        Self { service }
    }
}

impl Tool for UpdateTodoTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Manage
    }

    fn name(&self) -> &'static str {
        "update_todo"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Write(crate::tools::RoutineArea::Todos)
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: concat!(
                "Update a todo. due_at is a fixed RFC3339 instant. clear_notes and clear_due ",
                "remove values; due notifications are kept unless notify_due is false."
            )
            .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todo_id": {"type": "string", "format": "uuid", "maxLength": 36},
                    "expected_revision": {"type": "integer", "minimum": 1},
                    "title": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_TITLE_BYTES
                    },
                    "notes": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_NOTES_BYTES
                    },
                    "clear_notes": {"type": "boolean", "description": "Set true to remove notes."},
                    "priority": {
                        "type": "string",
                        "enum": ["none", "low", "medium", "high"]
                    },
                    "due_at": {
                        "type": "string",
                        "format": "date-time",
                        "maxLength": 64,
                        "description": "A fixed RFC3339 instant."
                    },
                    "clear_due": {"type": "boolean", "description": "Set true to remove due_at."},
                    "notify_due": {
                        "type": "boolean",
                        "description": "True enables or replaces the due notification; false disables it."
                    }
                },
                "required": ["todo_id", "expected_revision"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_update(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let arguments = parse_update(arguments)?;
            let existing = match self.service.show(context.user_id, arguments.todo_id).await {
                Ok(details) => details.todo,
                Err(error) => {
                    return Ok(ToolPreparation::ImmediateResult(map_todo_error(error)?));
                }
            };
            if arguments.expected_revision != existing.revision {
                return Ok(ToolPreparation::ImmediateResult(stale_revision_result(
                    arguments.expected_revision,
                    existing.revision,
                )));
            }
            if let Some(error) = update_notification_error(&arguments, &existing, context.now) {
                return Ok(ToolPreparation::ImmediateResult(error));
            }
            Ok(ToolPreparation::Ready {
                approval_summary: Some(update_summary(&arguments, &existing, context.timezone)),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_update(arguments)?;
            let existing = match self.service.show(context.user_id, arguments.todo_id).await {
                Ok(details) => details.todo,
                Err(error) => return map_todo_error(error),
            };
            let patch = todo_patch(&arguments, &existing, context.delivery_target);
            match self
                .service
                .update_if_revision(
                    context.user_id,
                    arguments.todo_id,
                    arguments.expected_revision,
                    &patch,
                    &context.idempotency_key,
                    context.now,
                )
                .await
            {
                Ok(outcome) => mutation_value(outcome, context.timezone),
                Err(error) => map_todo_error(error),
            }
        })
    }
}

#[derive(Clone, Copy)]
enum Transition {
    Complete,
    Reopen,
    Cancel,
}

impl Transition {
    const fn name(self) -> &'static str {
        match self {
            Self::Complete => "complete_todo",
            Self::Reopen => "reopen_todo",
            Self::Cancel => "cancel_todo",
        }
    }

    const fn verb(self) -> &'static str {
        match self {
            Self::Complete => "Complete",
            Self::Reopen => "Reopen",
            Self::Cancel => "Cancel",
        }
    }

    const fn risk(self) -> ToolRisk {
        match self {
            Self::Complete | Self::Reopen => ToolRisk::InternalWrite,
            Self::Cancel => ToolRisk::Destructive,
        }
    }

    const fn valid_from(self, status: TodoStatus) -> bool {
        match self {
            Self::Complete | Self::Cancel => matches!(status, TodoStatus::Open),
            Self::Reopen => matches!(status, TodoStatus::Completed | TodoStatus::Cancelled),
        }
    }
}

#[derive(Clone)]
pub(crate) struct TransitionTodoTool {
    service: TodoService,
    transition: Transition,
}

impl TransitionTodoTool {
    pub(crate) const fn complete(service: TodoService) -> Self {
        Self {
            service,
            transition: Transition::Complete,
        }
    }

    pub(crate) const fn reopen(service: TodoService) -> Self {
        Self {
            service,
            transition: Transition::Reopen,
        }
    }

    pub(crate) const fn cancel(service: TodoService) -> Self {
        Self {
            service,
            transition: Transition::Cancel,
        }
    }
}

impl Tool for TransitionTodoTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Manage
    }

    fn name(&self) -> &'static str {
        self.transition.name()
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        self.transition.risk()
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Write(crate::tools::RoutineArea::Todos)
    }

    fn definition(&self) -> ToolDefinition {
        let description = match self.transition {
            Transition::Complete => "Mark an open todo owned by the current user as completed.",
            Transition::Reopen => "Reopen a completed or cancelled todo owned by the current user.",
            Transition::Cancel => "Cancel an open todo owned by the current user.",
        };
        ToolDefinition {
            name: self.name().to_owned(),
            description: description.to_owned(),
            parameters: revisioned_todo_schema(),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_revisioned_todo(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let arguments = parse_revisioned_todo(arguments)?;
            let todo_id = arguments.todo_id;
            let todo = match self.service.show(context.user_id, todo_id).await {
                Ok(details) => details.todo,
                Err(error) => {
                    return Ok(ToolPreparation::ImmediateResult(map_todo_error(error)?));
                }
            };
            if arguments.expected_revision != todo.revision {
                return Ok(ToolPreparation::ImmediateResult(stale_revision_result(
                    arguments.expected_revision,
                    todo.revision,
                )));
            }
            if !self.transition.valid_from(todo.status) {
                return Ok(ToolPreparation::ImmediateResult(invalid_transition_result(
                    todo.status,
                )));
            }
            Ok(ToolPreparation::Ready {
                approval_summary: Some(transition_summary(self.transition, &todo)),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_revisioned_todo(arguments)?;
            let todo_id = arguments.todo_id;
            let outcome = match self.transition {
                Transition::Complete => {
                    self.service
                        .complete_if_revision(
                            context.user_id,
                            todo_id,
                            arguments.expected_revision,
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
                Transition::Reopen => {
                    self.service
                        .reopen_if_revision(
                            context.user_id,
                            todo_id,
                            arguments.expected_revision,
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
                Transition::Cancel => {
                    self.service
                        .cancel_if_revision(
                            context.user_id,
                            todo_id,
                            arguments.expected_revision,
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
            };
            match outcome {
                Ok(outcome) => mutation_value(outcome, context.timezone),
                Err(error) => map_todo_error(error),
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    #[serde(default)]
    status: ListStatus,
    #[serde(default)]
    priority: Option<PriorityArgument>,
    #[serde(default)]
    due: ListDue,
    #[serde(default = "default_list_limit")]
    limit: u32,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ListStatus {
    #[default]
    Open,
    Completed,
    Cancelled,
    All,
}

impl From<ListStatus> for TodoStatusFilter {
    fn from(value: ListStatus) -> Self {
        match value {
            ListStatus::Open => Self::Open,
            ListStatus::Completed => Self::Completed,
            ListStatus::Cancelled => Self::Cancelled,
            ListStatus::All => Self::All,
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ListDue {
    #[default]
    Any,
    Upcoming,
    Overdue,
    None,
}

impl From<ListDue> for TodoDueFilter {
    fn from(value: ListDue) -> Self {
        match value {
            ListDue::Any => Self::Any,
            ListDue::Upcoming => Self::Upcoming,
            ListDue::Overdue => Self::Overdue,
            ListDue::None => Self::None,
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum PriorityArgument {
    #[default]
    None,
    Low,
    Medium,
    High,
}

impl From<PriorityArgument> for TodoPriority {
    fn from(value: PriorityArgument) -> Self {
        match value {
            PriorityArgument::None => Self::None,
            PriorityArgument::Low => Self::Low,
            PriorityArgument::Medium => Self::Medium,
            PriorityArgument::High => Self::High,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TodoIdArguments {
    todo_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRevisionedTodoArguments {
    todo_id: String,
    expected_revision: u64,
}

struct RevisionedTodoArguments {
    todo_id: TodoId,
    expected_revision: u64,
}

struct CreateArguments {
    title: String,
    notes: Option<String>,
    priority: PriorityArgument,
    due_at: Option<DateTime<Utc>>,
    notify_due: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCreateArguments {
    title: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    priority: PriorityArgument,
    #[serde(default)]
    due_at: Option<String>,
    notify_due: bool,
}

struct UpdateArguments {
    todo_id: TodoId,
    expected_revision: u64,
    title: Option<String>,
    notes: Option<String>,
    clear_notes: bool,
    priority: Option<PriorityArgument>,
    due_at: Option<DateTime<Utc>>,
    clear_due: bool,
    notify_due: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUpdateArguments {
    todo_id: String,
    expected_revision: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    clear_notes: bool,
    #[serde(default)]
    priority: Option<PriorityArgument>,
    #[serde(default)]
    due_at: Option<String>,
    #[serde(default)]
    clear_due: bool,
    #[serde(default)]
    notify_due: Option<bool>,
}

fn parse_list(arguments: &Value) -> Result<ListArguments, ToolError> {
    reject_null_fields(arguments, &["status", "priority", "due", "limit"])?;
    let arguments: ListArguments = parse_json(arguments)?;
    if arguments.limit == 0 || arguments.limit > MAX_TOOL_LIST_LIMIT {
        return Err(ToolError::InvalidArguments);
    }
    Ok(arguments)
}

fn parse_todo_id(arguments: &Value) -> Result<TodoId, ToolError> {
    let arguments: TodoIdArguments = parse_json(arguments)?;
    arguments
        .todo_id
        .parse()
        .map_err(|_| ToolError::InvalidArguments)
}

fn parse_revisioned_todo(arguments: &Value) -> Result<RevisionedTodoArguments, ToolError> {
    let arguments: RawRevisionedTodoArguments = parse_json(arguments)?;
    if arguments.expected_revision == 0 {
        return Err(ToolError::InvalidArguments);
    }
    Ok(RevisionedTodoArguments {
        todo_id: arguments
            .todo_id
            .parse()
            .map_err(|_| ToolError::InvalidArguments)?,
        expected_revision: arguments.expected_revision,
    })
}

fn parse_create(arguments: &Value) -> Result<CreateArguments, ToolError> {
    reject_null_fields(arguments, &["notes", "priority", "due_at"])?;
    let arguments: RawCreateArguments = parse_json(arguments)?;
    Ok(CreateArguments {
        title: bounded_text(&arguments.title, MAX_TITLE_BYTES)?,
        notes: arguments
            .notes
            .as_deref()
            .map(|notes| bounded_text(notes, MAX_NOTES_BYTES))
            .transpose()?,
        priority: arguments.priority,
        due_at: arguments.due_at.as_deref().map(parse_due_at).transpose()?,
        notify_due: arguments.notify_due,
    })
}

fn parse_update(arguments: &Value) -> Result<UpdateArguments, ToolError> {
    reject_null_fields(
        arguments,
        &[
            "title",
            "notes",
            "clear_notes",
            "priority",
            "due_at",
            "clear_due",
            "notify_due",
        ],
    )?;
    let arguments: RawUpdateArguments = parse_json(arguments)?;
    if arguments.expected_revision == 0 {
        return Err(ToolError::InvalidArguments);
    }
    if (arguments.notes.is_some() && arguments.clear_notes)
        || (arguments.due_at.is_some() && arguments.clear_due)
    {
        return Err(ToolError::InvalidArguments);
    }
    if arguments.title.is_none()
        && arguments.notes.is_none()
        && !arguments.clear_notes
        && arguments.priority.is_none()
        && arguments.due_at.is_none()
        && !arguments.clear_due
        && arguments.notify_due.is_none()
    {
        return Err(ToolError::InvalidArguments);
    }
    Ok(UpdateArguments {
        todo_id: arguments
            .todo_id
            .parse()
            .map_err(|_| ToolError::InvalidArguments)?,
        expected_revision: arguments.expected_revision,
        title: arguments
            .title
            .as_deref()
            .map(|title| bounded_text(title, MAX_TITLE_BYTES))
            .transpose()?,
        notes: arguments
            .notes
            .as_deref()
            .map(|notes| bounded_text(notes, MAX_NOTES_BYTES))
            .transpose()?,
        clear_notes: arguments.clear_notes,
        priority: arguments.priority,
        due_at: arguments.due_at.as_deref().map(parse_due_at).transpose()?,
        clear_due: arguments.clear_due,
        notify_due: arguments.notify_due,
    })
}

fn parse_json<T>(arguments: &Value) -> Result<T, ToolError>
where
    T: for<'de> Deserialize<'de>,
{
    serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)
}

fn reject_null_fields(arguments: &Value, fields: &[&str]) -> Result<(), ToolError> {
    let object = arguments.as_object().ok_or(ToolError::InvalidArguments)?;
    if fields
        .iter()
        .any(|field| object.get(*field).is_some_and(Value::is_null))
    {
        Err(ToolError::InvalidArguments)
    } else {
        Ok(())
    }
}

fn bounded_text(value: &str, max_bytes: usize) -> Result<String, ToolError> {
    let value = value.trim();
    if value.is_empty() || value.len() > max_bytes {
        Err(ToolError::InvalidArguments)
    } else {
        Ok(value.to_owned())
    }
}

fn parse_due_at(value: &str) -> Result<DateTime<Utc>, ToolError> {
    if value.len() > 64 {
        return Err(ToolError::InvalidArguments);
    }
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.with_timezone(&Utc))
        .map_err(|_| ToolError::InvalidArguments)
}

fn create_notification_error(arguments: &CreateArguments, now: DateTime<Utc>) -> Option<Value> {
    if !arguments.notify_due {
        return None;
    }
    match arguments.due_at {
        None => Some(error_result("notification_requires_due_time")),
        Some(due_at) if due_at.timestamp() <= now.timestamp() => {
            Some(error_result("notified_due_time_passed"))
        }
        Some(_) => None,
    }
}

fn update_notification_error(
    arguments: &UpdateArguments,
    existing: &Todo,
    now: DateTime<Utc>,
) -> Option<Value> {
    if !will_enable_notification(arguments, existing) {
        return None;
    }
    if existing.status != TodoStatus::Open {
        return Some(error_result("notification_requires_open_todo"));
    }
    match next_due_at(arguments, existing) {
        None => Some(error_result("notification_requires_due_time")),
        Some(due_at) if due_at.timestamp() <= now.timestamp() => {
            Some(error_result("notified_due_time_passed"))
        }
        Some(_) => None,
    }
}

fn will_enable_notification(arguments: &UpdateArguments, existing: &Todo) -> bool {
    match arguments.notify_due {
        Some(value) => value,
        None => {
            existing.notification.is_some()
                && (arguments.title.is_some() || arguments.due_at.is_some() || arguments.clear_due)
        }
    }
}

fn next_due_at(arguments: &UpdateArguments, existing: &Todo) -> Option<DateTime<Utc>> {
    if arguments.clear_due {
        None
    } else {
        arguments.due_at.or(existing.due_at)
    }
}

fn todo_patch(
    arguments: &UpdateArguments,
    existing: &Todo,
    delivery_target: crate::transport::DeliveryTarget,
) -> TodoPatch {
    let notification = match arguments.notify_due {
        Some(true) => NotificationUpdate::Replace(delivery_target),
        Some(false) => NotificationUpdate::Disable,
        None if existing.notification.is_some()
            && (arguments.title.is_some() || arguments.due_at.is_some() || arguments.clear_due) =>
        {
            NotificationUpdate::Replace(delivery_target)
        }
        None => NotificationUpdate::Unchanged,
    };
    TodoPatch {
        title: arguments.title.clone(),
        notes: if arguments.clear_notes {
            Some(None)
        } else {
            arguments.notes.clone().map(Some)
        },
        priority: arguments.priority.map(Into::into),
        due_at: if arguments.clear_due {
            Some(None)
        } else {
            arguments.due_at.map(Some)
        },
        notification,
    }
}

fn map_todo_error(error: TodoError) -> Result<Value, ToolError> {
    match error {
        TodoError::NotFound => Ok(error_result("todo_not_found")),
        TodoError::Forbidden => Ok(error_result("todo_operation_forbidden")),
        TodoError::InvalidTransition => Ok(error_result("invalid_transition")),
        TodoError::StaleRevision { expected, actual } => {
            Ok(stale_revision_result(expected, actual))
        }
        TodoError::InvalidNotificationDueTime => {
            Ok(error_result("notification_requires_future_due_time"))
        }
        TodoError::NotificationReplacementRequired => {
            Ok(error_result("notification_replacement_required"))
        }
        TodoError::NotificationBusy => Ok(error_result("notification_delivery_in_progress")),
        TodoError::InvalidTitle
        | TodoError::InvalidNotes
        | TodoError::InvalidIdempotencyKey
        | TodoError::InvalidListLimit => Err(ToolError::InvalidArguments),
        TodoError::Database(_)
        | TodoError::InvalidStoredValue(_)
        | TodoError::InvalidTimestamp
        | TodoError::InvalidId(_)
        | TodoError::Reminder(_) => Err(ToolError::Execution),
    }
}

fn mutation_value(outcome: TodoMutationOutcome, timezone: Tz) -> Result<Value, ToolError> {
    match outcome {
        TodoMutationOutcome::Applied(todo) => Ok(json!({
            "outcome": "applied",
            "todo": todo_value(&todo, timezone, DETAILS_NOTES_BYTES)
        })),
        TodoMutationOutcome::Replayed(todo) => Ok(json!({
            "outcome": "replayed",
            "todo": todo_value(&todo, timezone, DETAILS_NOTES_BYTES)
        })),
        TodoMutationOutcome::PreviouslyHandled(todo_id) => Ok(json!({
            "outcome": "previously_handled",
            "todo_id": todo_id.to_string()
        })),
        TodoMutationOutcome::IdempotencyConflict => Ok(error_result("idempotency_conflict")),
    }
}

fn todo_value(todo: &Todo, timezone: Tz, notes_limit: usize) -> Value {
    json!({
        "id": todo.id.to_string(),
        "revision": todo.revision,
        "title": truncate(&todo.title, MAX_TITLE_BYTES),
        "notes": todo.notes.as_deref().map(|notes| truncate(notes, notes_limit)),
        "status": todo.status.as_str(),
        "priority": todo.priority.as_str(),
        "due_at": todo.due_at.map(|value| value.to_rfc3339()),
        "due_at_local": todo.due_at.map(|value| value.with_timezone(&timezone).to_rfc3339()),
        "timezone": timezone.name(),
        "notify_due": todo.notification.is_some(),
        "created_at": todo.created_at.to_rfc3339(),
        "updated_at": todo.updated_at.to_rfc3339()
    })
}

fn details_value(details: &TodoDetails, timezone: Tz) -> Value {
    json!({
        "todo": todo_value(&details.todo, timezone, DETAILS_NOTES_BYTES),
        "status_history": details.status_history
            .iter()
            .map(|change| history_value(change, timezone))
            .collect::<Vec<_>>()
    })
}

fn history_value(change: &TodoStatusChange, timezone: Tz) -> Value {
    json!({
        "sequence": change.sequence,
        "from": change.from.map(TodoStatus::as_str),
        "to": change.to.as_str(),
        "changed_at": change.changed_at.to_rfc3339(),
        "local_time": change.changed_at.with_timezone(&timezone).to_rfc3339(),
        "timezone": timezone.name()
    })
}

fn create_summary(arguments: &CreateArguments, timezone: Tz) -> String {
    let notes = arguments.notes.as_deref().map_or_else(
        || "none".to_owned(),
        |notes| format!("\"{}\"", summary_text(notes)),
    );
    let due = due_summary(arguments.due_at, timezone);
    let notification = if arguments.notify_due {
        "enabled"
    } else {
        "disabled"
    };
    bounded_summary(format!(
        "Create todo: title \"{}\"; priority {}; notes {notes}; due {due}; due notification {notification}.",
        summary_text(&arguments.title),
        TodoPriority::from(arguments.priority).as_str(),
    ))
}

fn update_summary(arguments: &UpdateArguments, todo: &Todo, timezone: Tz) -> String {
    let title = arguments.title.as_deref().unwrap_or(&todo.title);
    let notes = if let Some(notes) = arguments.notes.as_deref() {
        format!("set to \"{}\"", summary_text(notes))
    } else if arguments.clear_notes {
        "cleared (none)".to_owned()
    } else {
        todo.notes.as_deref().map_or_else(
            || "unchanged (none)".to_owned(),
            |notes| format!("unchanged (\"{}\")", summary_text(notes)),
        )
    };
    let priority = arguments
        .priority
        .map(TodoPriority::from)
        .unwrap_or(todo.priority);
    let due = due_summary(next_due_at(arguments, todo), timezone);
    let notification = if arguments.notify_due.unwrap_or(todo.notification.is_some()) {
        "enabled"
    } else {
        "disabled"
    };
    bounded_summary(format!(
        "Update todo ({}): resulting title \"{}\"; notes {notes}; resulting priority {}; resulting due {due}; resulting due notification {notification}.",
        todo.id,
        summary_text(title),
        priority.as_str(),
    ))
}

fn transition_summary(transition: Transition, todo: &Todo) -> String {
    bounded_summary(format!(
        "{} todo \"{}\" ({}).",
        transition.verb(),
        safe_summary_text(&todo.title),
        todo.id
    ))
}

fn safe_summary_text(value: &str) -> String {
    let mut safe = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => safe.push_str("\\\""),
            '\\' => safe.push_str("\\\\"),
            character if character.is_control() => safe.push(' '),
            _ => safe.push(character),
        }
    }
    safe
}

fn summary_text(value: &str) -> String {
    safe_summary_text(&truncate(value, SUMMARY_TEXT_BYTES))
}

fn due_summary(due_at: Option<DateTime<Utc>>, timezone: Tz) -> String {
    due_at.map_or_else(
        || "none".to_owned(),
        |due_at| {
            format!(
                "{} (local {} in {})",
                due_at.to_rfc3339(),
                due_at.with_timezone(&timezone).to_rfc3339(),
                timezone.name()
            )
        },
    )
}

fn bounded_summary(mut value: String) -> String {
    if value.len() <= MAX_APPROVAL_SUMMARY_BYTES {
        return value;
    }
    let mut end = MAX_APPROVAL_SUMMARY_BYTES - 3;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value.push_str("...");
    value
}

fn truncate(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes.saturating_sub(3);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &value[..end])
}

fn invalid_transition_result(status: TodoStatus) -> Value {
    json!({"error": {"code": "invalid_transition", "current_status": status.as_str()}})
}

fn stale_revision_result(expected_revision: u64, actual_revision: u64) -> Value {
    json!({
        "error": {
            "code": "stale_todo_revision",
            "expected_revision": expected_revision,
            "actual_revision": actual_revision
        }
    })
}

fn error_result(code: &'static str) -> Value {
    json!({"error": {"code": code}})
}

fn todo_id_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "todo_id": {"type": "string", "format": "uuid", "maxLength": 36}
        },
        "required": ["todo_id"],
        "additionalProperties": false
    })
}

fn revisioned_todo_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "todo_id": {"type": "string", "format": "uuid", "maxLength": 36},
            "expected_revision": {"type": "integer", "minimum": 1}
        },
        "required": ["todo_id", "expected_revision"],
        "additionalProperties": false
    })
}

const fn default_list_limit() -> u32 {
    DEFAULT_LIST_LIMIT
}

/// This feature's tools.
pub(crate) fn tools(
    ctx: &crate::app_context::AppContext,
) -> Vec<std::sync::Arc<dyn crate::tools::Tool>> {
    vec![
        std::sync::Arc::new(ListTodosTool::new(ctx.todos.clone())),
        std::sync::Arc::new(GetTodoTool::new(ctx.todos.clone())),
        std::sync::Arc::new(CreateTodoTool::new(ctx.todos.clone())),
        std::sync::Arc::new(UpdateTodoTool::new(ctx.todos.clone())),
        std::sync::Arc::new(TransitionTodoTool::complete(ctx.todos.clone())),
        std::sync::Arc::new(TransitionTodoTool::reopen(ctx.todos.clone())),
        std::sync::Arc::new(TransitionTodoTool::cancel(ctx.todos.clone())),
    ]
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone, Utc};
    use serde_json::{Value, json};
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

    use crate::{
        identity::{IdentityStore, UserId},
        model::types::ToolCall,
        storage::connect_with_options,
        tools::{ToolContext, ToolError, ToolRegistry, ToolRequestContext, ToolRisk},
        transport::{test_delivery_target, test_principal},
    };

    use super::{
        MAX_TOOL_LIST_LIMIT, parse_create, parse_list, parse_revisioned_todo, parse_update,
    };

    #[tokio::test]
    async fn registers_exact_todo_tools_with_expected_risks_and_strict_schemas() {
        let fixture = fixture().await;
        let expected = [
            ("list_todos", ToolRisk::ReadOnly),
            ("get_todo", ToolRisk::ReadOnly),
            ("create_todo", ToolRisk::InternalWrite),
            ("update_todo", ToolRisk::InternalWrite),
            ("complete_todo", ToolRisk::InternalWrite),
            ("reopen_todo", ToolRisk::InternalWrite),
            ("cancel_todo", ToolRisk::Destructive),
        ];
        let definitions = fixture.registry.definitions();

        for (name, risk) in expected {
            let definition = definitions.iter().find(|value| value.name == name).unwrap();
            assert_eq!(definition.parameters["additionalProperties"], false);
            let arguments = match name {
                "list_todos" => json!({}),
                "create_todo" => json!({"title": "Test", "notify_due": false}),
                "get_todo" => json!({"todo_id": missing_id()}),
                "update_todo" => {
                    json!({"todo_id": missing_id(), "expected_revision": 1, "priority": "low"})
                }
                _ => json!({"todo_id": missing_id(), "expected_revision": 1}),
            };
            let prepared = prepare(&fixture, name, arguments).await.unwrap();
            assert_eq!(prepared.declared_risk, risk);
        }

        let list = definitions
            .iter()
            .find(|value| value.name == "list_todos")
            .unwrap();
        assert_eq!(
            list.parameters["properties"]["limit"]["maximum"],
            MAX_TOOL_LIST_LIMIT
        );
        for name in ["update_todo", "complete_todo", "reopen_todo", "cancel_todo"] {
            let definition = definitions.iter().find(|value| value.name == name).unwrap();
            assert_eq!(
                definition.parameters["properties"]["expected_revision"]["minimum"],
                1
            );
            assert!(
                definition.parameters["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("expected_revision"))
            );
        }
        let get = definitions
            .iter()
            .find(|value| value.name == "get_todo")
            .unwrap();
        assert_eq!(get.parameters["required"], json!(["todo_id"]));
        assert!(
            get.parameters["properties"]
                .get("expected_revision")
                .is_none()
        );
    }

    #[test]
    fn rejects_unknown_null_malformed_unbounded_and_conflicting_arguments() {
        assert!(parse_list(&json!({"extra": true})).is_err());
        assert!(parse_list(&json!({"status": null})).is_err());
        assert!(parse_list(&json!({"limit": 0})).is_err());
        assert!(parse_list(&json!({"limit": MAX_TOOL_LIST_LIMIT + 1})).is_err());
        assert!(parse_list(&json!({"priority": "urgent"})).is_err());

        for arguments in [
            json!({"title": "Task"}),
            json!({"title": " ", "notify_due": false}),
            json!({"title": "Task", "notify_due": false, "notes": null}),
            json!({"title": "Task", "notify_due": false, "due_at": "tomorrow"}),
            json!({"title": "Task", "notify_due": false, "extra": true}),
            json!({"title": "x".repeat(513), "notify_due": false}),
        ] {
            assert!(parse_create(&arguments).is_err(), "accepted {arguments}");
        }

        for arguments in [
            json!({"todo_id": missing_id()}),
            json!({"todo_id": missing_id(), "expected_revision": 0, "priority": "low"}),
            json!({"todo_id": missing_id(), "expected_revision": -1, "priority": "low"}),
            json!({"todo_id": missing_id(), "expected_revision": 1.5, "priority": "low"}),
            json!({"todo_id": missing_id(), "expected_revision": 1, "clear_notes": false}),
            json!({"todo_id": missing_id(), "expected_revision": 1, "notes": "set", "clear_notes": true}),
            json!({"todo_id": missing_id(), "expected_revision": 1, "due_at": timestamp().to_rfc3339(), "clear_due": true}),
            json!({"todo_id": missing_id(), "expected_revision": 1, "title": null}),
            json!({"todo_id": "not-a-uuid", "expected_revision": 1, "priority": "high"}),
            json!({"todo_id": missing_id(), "expected_revision": 1, "priority": "high", "extra": 1}),
        ] {
            assert!(parse_update(&arguments).is_err(), "accepted {arguments}");
        }

        for arguments in [
            json!({"todo_id": missing_id()}),
            json!({"todo_id": missing_id(), "expected_revision": 0}),
            json!({"todo_id": missing_id(), "expected_revision": -1}),
            json!({"todo_id": missing_id(), "expected_revision": 1.5}),
            json!({"todo_id": missing_id(), "expected_revision": 1, "extra": true}),
        ] {
            assert!(
                parse_revisioned_todo(&arguments).is_err(),
                "accepted {arguments}"
            );
        }
        assert!(
            parse_revisioned_todo(&json!({
                "todo_id": missing_id(),
                "expected_revision": u64::MAX
            }))
            .is_ok()
        );
    }

    #[tokio::test]
    async fn approval_summaries_escape_and_bound_text_while_showing_empty_values() {
        let fixture = fixture().await;
        let title = format!("Say \"hello\" {}", "x".repeat(490));
        let prepared = prepare(
            &fixture,
            "create_todo",
            json!({"title": title, "notify_due": false}),
        )
        .await
        .unwrap();
        let summary = prepared.approval_summary.as_deref().unwrap();

        assert!(summary.contains(r#"Say \"hello\""#), "{summary}");
        assert!(summary.contains("priority none"), "{summary}");
        assert!(summary.contains("notes none"), "{summary}");
        assert!(summary.contains("due none"), "{summary}");
        assert!(summary.contains("due notification disabled"), "{summary}");
        assert!(summary.len() <= 2_048);
    }

    #[tokio::test]
    async fn runs_full_lifecycle_with_bounded_localized_results_and_approvals() {
        let fixture = fixture().await;
        let create = prepare(
            &fixture,
            "create_todo",
            json!({
                "title": "  Call Mom  ",
                "notes": "  Ask about dinner  ",
                "priority": "high",
                "due_at": "2026-08-21T16:00:00+00:00",
                "notify_due": false
            }),
        )
        .await
        .unwrap();
        assert_eq!(create.risk, ToolRisk::InternalWrite);
        assert!(
            create
                .approval_summary
                .as_deref()
                .unwrap()
                .contains("America/New_York")
        );
        let create_summary = create.approval_summary.as_deref().unwrap();
        for expected in [
            "title \"Call Mom\"",
            "priority high",
            "notes \"Ask about dinner\"",
            "2026-08-21T16:00:00+00:00",
            "2026-08-21T12:00:00-04:00",
            "due notification disabled",
        ] {
            assert!(
                create_summary.contains(expected),
                "missing {expected}: {create_summary}"
            );
        }
        assert!(create.approval_summary.as_deref().unwrap().len() <= 2_048);
        let created = execute(&fixture, &create, "create-1").await;
        let todo_id = created["todo"]["id"].as_str().unwrap().to_owned();
        assert_eq!(created["todo"]["revision"], 1);
        assert_eq!(created["todo"]["title"], "Call Mom");
        assert_eq!(created["todo"]["due_at_local"], "2026-08-21T12:00:00-04:00");
        assert_eq!(created["todo"]["timezone"], "America/New_York");
        assert_private_fields_absent(&created);

        let list = prepare(
            &fixture,
            "list_todos",
            json!({"status": "open", "priority": "high", "due": "upcoming"}),
        )
        .await
        .unwrap();
        assert_eq!(list.risk, ToolRisk::ReadOnly);
        let listed = execute(&fixture, &list, "list").await;
        assert_eq!(listed["todos"].as_array().unwrap().len(), 1);
        assert_eq!(listed["todos"][0]["revision"], 1);

        let update = prepare(
            &fixture,
            "update_todo",
            json!({
                "todo_id": todo_id,
                "expected_revision": 1,
                "notes": "Bring flowers",
                "priority": "medium"
            }),
        )
        .await
        .unwrap();
        let update_summary = update.approval_summary.as_deref().unwrap();
        for expected in [
            "resulting title \"Call Mom\"",
            "notes set to \"Bring flowers\"",
            "resulting priority medium",
            "2026-08-21T16:00:00+00:00",
            "2026-08-21T12:00:00-04:00",
            "resulting due notification disabled",
        ] {
            assert!(
                update_summary.contains(expected),
                "missing {expected}: {update_summary}"
            );
        }
        assert!(update_summary.len() <= 2_048);
        let updated = execute(&fixture, &update, "update-1").await;
        assert_eq!(updated["todo"]["notes"], "Bring flowers");
        assert_eq!(updated["todo"]["revision"], 2);

        let complete = prepare(
            &fixture,
            "complete_todo",
            json!({"todo_id": updated["todo"]["id"], "expected_revision": 2}),
        )
        .await
        .unwrap();
        assert_eq!(complete.risk, ToolRisk::InternalWrite);
        let completed = execute(&fixture, &complete, "complete-1").await;
        assert_eq!(completed["todo"]["status"], "completed");
        assert_eq!(completed["todo"]["revision"], 3);
        let complete_replay = execute(&fixture, &complete, "complete-1").await;
        assert_eq!(complete_replay["outcome"], "replayed");
        assert_eq!(complete_replay["todo"]["revision"], 3);

        let reopen = prepare(
            &fixture,
            "reopen_todo",
            json!({"todo_id": completed["todo"]["id"], "expected_revision": 3}),
        )
        .await
        .unwrap();
        let reopened = execute(&fixture, &reopen, "reopen-1").await;
        assert_eq!(reopened["todo"]["status"], "open");
        assert_eq!(reopened["todo"]["revision"], 4);
        let previously_handled = execute(&fixture, &complete, "complete-1").await;
        assert_eq!(
            previously_handled,
            json!({"outcome": "previously_handled", "todo_id": todo_id})
        );

        let cancel = prepare(
            &fixture,
            "cancel_todo",
            json!({"todo_id": reopened["todo"]["id"], "expected_revision": 4}),
        )
        .await
        .unwrap();
        assert_eq!(cancel.risk, ToolRisk::Destructive);
        let cancelled = execute(&fixture, &cancel, "cancel-1").await;
        assert_eq!(cancelled["todo"]["status"], "cancelled");
        assert_eq!(cancelled["todo"]["revision"], 5);

        let get = prepare(
            &fixture,
            "get_todo",
            json!({"todo_id": cancelled["todo"]["id"]}),
        )
        .await
        .unwrap();
        let details = execute(&fixture, &get, "get").await;
        assert_eq!(details["todo"]["revision"], 5);
        assert_eq!(details["status_history"].as_array().unwrap().len(), 4);
        assert_eq!(details["status_history"][0]["timezone"], "America/New_York");
        assert_private_fields_absent(&details);
    }

    #[tokio::test]
    async fn prepares_semantic_errors_without_approval_and_scopes_existing_todos_to_owner() {
        let fixture = fixture().await;
        let created = create_todo(&fixture, "Owner task", false, None, "owner-create").await;
        let todo_id = created["todo"]["id"].as_str().unwrap();

        let invalid = prepare(
            &fixture,
            "reopen_todo",
            json!({"todo_id": todo_id, "expected_revision": 1}),
        )
        .await
        .unwrap();
        assert_eq!(invalid.risk, ToolRisk::ReadOnly);
        assert_eq!(invalid.declared_risk, ToolRisk::InternalWrite);
        assert_eq!(invalid.approval_summary, None);
        assert_eq!(
            execute(&fixture, &invalid, "invalid").await["error"]["code"],
            "invalid_transition"
        );

        let missing = prepare(
            &fixture,
            "cancel_todo",
            json!({"todo_id": missing_id(), "expected_revision": 1}),
        )
        .await
        .unwrap();
        assert_eq!(missing.risk, ToolRisk::ReadOnly);
        assert_eq!(
            execute(&fixture, &missing, "missing").await["error"]["code"],
            "todo_not_found"
        );

        let other = add_user(&fixture.pool, "other").await;
        let isolated = fixture
            .registry
            .prepare(
                ToolCall {
                    id: "other-update".to_owned(),
                    name: "update_todo".to_owned(),
                    arguments: json!({
                        "todo_id": todo_id,
                        "expected_revision": 1,
                        "priority": "low"
                    }),
                },
                request_context(other),
            )
            .await
            .unwrap();
        assert_eq!(isolated.risk, ToolRisk::ReadOnly);
        assert_eq!(
            execute_as(&fixture, &isolated, other, "other-update").await["error"]["code"],
            "todo_not_found"
        );

        let update = prepare(
            &fixture,
            "update_todo",
            json!({"todo_id": todo_id, "expected_revision": 1, "priority": "medium"}),
        )
        .await
        .unwrap();
        let updated = execute(&fixture, &update, "owner-update").await;
        assert_eq!(updated["todo"]["revision"], 2);

        let stale = prepare(
            &fixture,
            "cancel_todo",
            json!({"todo_id": todo_id, "expected_revision": 1}),
        )
        .await
        .unwrap();
        assert_eq!(stale.risk, ToolRisk::ReadOnly);
        assert_eq!(stale.approval_summary, None);
        assert_eq!(
            execute(&fixture, &stale, "stale-prepare").await,
            json!({
                "error": {
                    "code": "stale_todo_revision",
                    "expected_revision": 1,
                    "actual_revision": 2
                }
            })
        );

        let stale_execution = execute(&fixture, &update, "different-update-key").await;
        assert_eq!(stale_execution["error"]["code"], "stale_todo_revision");
        assert_eq!(stale_execution["error"]["expected_revision"], 1);
        assert_eq!(stale_execution["error"]["actual_revision"], 2);
    }

    #[tokio::test]
    async fn requires_future_notified_due_and_preserves_or_disables_notifications_on_update() {
        let fixture = fixture().await;
        for due_at in [None, Some(timestamp() - TimeDelta::seconds(1))] {
            let mut arguments = json!({
                "title": "Invalid notification",
                "notify_due": true
            });
            if let Some(due_at) = due_at {
                arguments["due_at"] = json!(due_at.to_rfc3339());
            }
            let prepared = prepare(&fixture, "create_todo", arguments).await.unwrap();
            assert_eq!(prepared.risk, ToolRisk::ReadOnly);
            let code = execute(&fixture, &prepared, "invalid-due").await["error"]["code"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(matches!(
                code.as_str(),
                "notification_requires_due_time" | "notified_due_time_passed"
            ));
        }

        let due_at = timestamp() + TimeDelta::hours(2);
        let created = create_todo(&fixture, "Notify me", true, Some(due_at), "notify-create").await;
        let todo_id = created["todo"]["id"].as_str().unwrap().to_owned();
        assert_eq!(created["todo"]["notify_due"], true);

        let replace = prepare(
            &fixture,
            "update_todo",
            json!({"todo_id": todo_id, "expected_revision": 1, "title": "Changed title"}),
        )
        .await
        .unwrap();
        let replaced = execute(&fixture, &replace, "replace-notification").await;
        let replayed = execute(&fixture, &replace, "replace-notification").await;
        assert_eq!(replaced["todo"]["notify_due"], true);
        assert_eq!(replaced["todo"]["title"], "Changed title");
        assert_eq!(replayed["outcome"], "replayed");

        let disable = prepare(
            &fixture,
            "update_todo",
            json!({
                "todo_id": todo_id,
                "expected_revision": 2,
                "clear_due": true,
                "notify_due": false
            }),
        )
        .await
        .unwrap();
        let disabled = execute(&fixture, &disable, "disable-notification").await;
        assert_eq!(disabled["todo"]["notify_due"], false);
        assert_eq!(disabled["todo"]["due_at"], Value::Null);
        assert_private_fields_absent(&disabled);

        let silent = create_todo(
            &fixture,
            "Enable later",
            false,
            Some(due_at),
            "silent-create",
        )
        .await;
        let enable = prepare(
            &fixture,
            "update_todo",
            json!({
                "todo_id": silent["todo"]["id"],
                "expected_revision": 1,
                "notify_due": true
            }),
        )
        .await
        .unwrap();
        let enabled = execute(&fixture, &enable, "enable-notification").await;
        let enable_replay = execute(&fixture, &enable, "enable-notification").await;
        assert_eq!(enabled["todo"]["notify_due"], true);
        assert_eq!(enable_replay["outcome"], "replayed");
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        pool: SqlitePool,
        registry: ToolRegistry,
        user_id: UserId,
    }

    async fn fixture() -> Fixture {
        let directory = crate::test_folders::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let user_id = add_user(&pool, "owner").await;
        let registry =
            ToolRegistry::from_features(&crate::app_context::AppContext::for_tests(&pool)).unwrap();
        Fixture {
            _directory: directory,
            pool,
            registry,
            user_id,
        }
    }

    async fn add_user(pool: &SqlitePool, external_id: &str) -> UserId {
        IdentityStore::new(pool.clone())
            .bootstrap_admin(
                &test_principal(external_id),
                chrono_tz::America::New_York,
                timestamp(),
            )
            .await
            .unwrap()
            .id
    }

    async fn prepare(
        fixture: &Fixture,
        name: &str,
        arguments: Value,
    ) -> Result<crate::tools::PreparedToolCall, ToolError> {
        fixture
            .registry
            .prepare(
                ToolCall {
                    id: format!("{name}-call"),
                    name: name.to_owned(),
                    arguments,
                },
                request_context(fixture.user_id),
            )
            .await
    }

    async fn execute(fixture: &Fixture, call: &crate::tools::PreparedToolCall, key: &str) -> Value {
        execute_as(fixture, call, fixture.user_id, key).await
    }

    async fn execute_as(
        fixture: &Fixture,
        call: &crate::tools::PreparedToolCall,
        user_id: UserId,
        key: &str,
    ) -> Value {
        fixture
            .registry
            .execute(call, execution_context(user_id, key))
            .await
            .unwrap()
    }

    async fn create_todo(
        fixture: &Fixture,
        title: &str,
        notify_due: bool,
        due_at: Option<chrono::DateTime<Utc>>,
        key: &str,
    ) -> Value {
        let mut arguments = json!({"title": title, "notify_due": notify_due});
        if let Some(due_at) = due_at {
            arguments["due_at"] = json!(due_at.to_rfc3339());
        }
        let call = prepare(fixture, "create_todo", arguments).await.unwrap();
        execute(fixture, &call, key).await
    }

    fn request_context(user_id: UserId) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: chrono_tz::America::New_York,
            now: timestamp(),
            source: None,
        }
    }

    fn execution_context(user_id: UserId, key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target(if user_id.as_i64() == 1 {
                "owner"
            } else {
                "other"
            }),
            timezone: chrono_tz::America::New_York,
            now: timestamp(),
            idempotency_key: key.to_owned(),
            source: None,
            user_web_urls: std::sync::Arc::new(Vec::new()),
        }
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 20, 12, 0, 0)
            .single()
            .unwrap()
    }

    fn missing_id() -> &'static str {
        "00000000-0000-4000-8000-000000000000"
    }

    fn assert_private_fields_absent(value: &Value) {
        let encoded = value.to_string();
        for field in [
            "user_id",
            "delivery_target",
            "reminder_id",
            "idempotency_key",
        ] {
            assert!(
                !encoded.contains(field),
                "result exposed {field}: {encoded}"
            );
        }
    }
}
