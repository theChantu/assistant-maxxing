//! Todo commands: create, list, inspect, update, and settle todos.

use crate::{
    command::{args::productivity_idempotency_key, prelude::*},
    todo::{
        CreateTodoRequest, NotificationUpdate, TodoDueFilter, TodoError, TodoId, TodoListFilter,
        TodoMutationOutcome, TodoPatch, TodoPriority, TodoStatusFilter,
    },
    transport::SourceEvent,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "todo create",
        "/todo create <title>",
        ArgumentCount::Any,
        |args| Command::Todo(TodoCommand::Create { title: args.text() }),
    ),
    spec(
        "todo",
        "/todo [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
        ArgumentCount::AtMost(3),
        |args| {
            Command::Todo(TodoCommand::List {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "todo list",
        "/todo list [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
        ArgumentCount::AtMost(3),
        |args| {
            Command::Todo(TodoCommand::List {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "todo show",
        "/todo show <todo-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Todo(TodoCommand::Show { id: args.first() }),
    ),
    spec(
        "todo update",
        "/todo update <todo-id> <title|notes|priority|due_at|notification> <value>",
        ArgumentCount::Any,
        |args| {
            Command::Todo(TodoCommand::Update {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "todo complete",
        "/todo complete <todo-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Todo(TodoCommand::Complete { id: args.first() }),
    ),
    spec(
        "todo reopen",
        "/todo reopen <todo-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Todo(TodoCommand::Reopen { id: args.first() }),
    ),
    spec(
        "todo cancel",
        "/todo cancel <todo-id> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Todo(TodoCommand::Cancel {
                arguments: args.text(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum TodoCommand {
    Create { title: String },
    List { arguments: String },
    Show { id: Option<String> },
    Update { arguments: String },
    Complete { id: Option<String> },
    Reopen { id: Option<String> },
    Cancel { arguments: String },
}

impl TodoCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Create { .. } => "CreateTodo",
            Self::List { .. } => "ListTodos",
            Self::Show { .. } => "ShowTodo",
            Self::Update { .. } => "UpdateTodo",
            Self::Complete { .. } => "CompleteTodo",
            Self::Reopen { .. } => "ReopenTodo",
            Self::Cancel { .. } => "CancelTodo",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List { .. } | Self::Show { .. } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: TodoCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        TodoCommand::Create { title } => {
            if title.is_empty() {
                return Ok(validation("Usage: /todo create <title>"));
            }
            let request = CreateTodoRequest::new(title);
            let key = todo_idempotency_key(&context.origin.source, "create");
            let outcome = match services
                .create_todo(user, &request, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo created"))
        }
        TodoCommand::List { arguments } => {
            let Some(filter) = parse_todo_filter(&arguments) else {
                return Ok(validation(
                    "Usage: /todo [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
                ));
            };
            let todos = match services
                .list_todos(user, filter, TODO_LIST_LIMIT, context.now)
                .await
            {
                Ok(todos) => todos,
                Err(error) => return todo_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::todo::presentation::todo_window(
                    &todos,
                    &arguments,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::todo::presentation::todos(
                    &todos,
                    user.timezone,
                    context.now,
                ))
            })
        }
        TodoCommand::Show { id } => {
            let Some(id) = id.and_then(|value| value.parse::<TodoId>().ok()) else {
                return Ok(validation("Usage: /todo show <todo-id>"));
            };
            let details = match services.show_todo(user, id).await {
                Ok(details) => details,
                Err(error) => return todo_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::todo::presentation::todo_detail_window(
                    &details,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::todo::presentation::todo(
                    &details,
                    user.timezone,
                    context.now,
                ))
            })
        }
        TodoCommand::Update { arguments } => {
            let Some((id, remainder)) = split_argument(&arguments) else {
                return Ok(todo_update_usage());
            };
            let Some((field, value)) = split_argument(remainder) else {
                return Ok(todo_update_usage());
            };
            let Ok(id) = id.parse::<TodoId>() else {
                return Ok(todo_update_usage());
            };
            let existing = match services.show_todo(user, id).await {
                Ok(details) => details.todo,
                Err(error) => return todo_failure(error),
            };
            let target = context.origin.delivery_target.clone();
            let mut patch = TodoPatch::default();
            match field {
                "title" => {
                    patch.title = Some(value.to_owned());
                    if existing.notification.is_some() {
                        patch.notification = NotificationUpdate::Replace(target);
                    }
                }
                "notes" => {
                    patch.notes = Some(if value == "clear" {
                        None
                    } else {
                        Some(value.to_owned())
                    });
                }
                "priority" => {
                    patch.priority = match value {
                        "none" => Some(TodoPriority::None),
                        "low" => Some(TodoPriority::Low),
                        "medium" => Some(TodoPriority::Medium),
                        "high" => Some(TodoPriority::High),
                        _ => return Ok(todo_update_usage()),
                    };
                }
                "due_at" => {
                    let due_at = if value == "clear" {
                        None
                    } else {
                        let Some(due_at) =
                            crate::command::readable::parse_typed_time(value, user.timezone)
                        else {
                            return Ok(validation(
                                "Give the due time as 2026-08-20 09:00, or clear.",
                            ));
                        };
                        Some(due_at)
                    };
                    if due_at.is_none() {
                        patch.notification = NotificationUpdate::Disable;
                    } else if existing.notification.is_some() {
                        patch.notification = NotificationUpdate::Replace(target);
                    }
                    patch.due_at = Some(due_at);
                }
                "notification" => {
                    patch.notification = match value {
                        "on" => NotificationUpdate::Replace(target),
                        "off" => NotificationUpdate::Disable,
                        _ => return Ok(todo_update_usage()),
                    };
                }
                _ => return Ok(todo_update_usage()),
            }
            let key = todo_idempotency_key(&context.origin.source, "update");
            let outcome = match services
                .update_todo(user, id, &patch, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo updated"))
        }
        TodoCommand::Complete { id } => {
            let Some(id) = id.and_then(|value| value.parse::<TodoId>().ok()) else {
                return Ok(validation("Usage: /todo complete <todo-id>"));
            };
            let key = todo_idempotency_key(&context.origin.source, "complete");
            let outcome = match services.complete_todo(user, id, &key, context.now).await {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo completed"))
        }
        TodoCommand::Reopen { id } => {
            let Some(id) = id.and_then(|value| value.parse::<TodoId>().ok()) else {
                return Ok(validation("Usage: /todo reopen <todo-id>"));
            };
            let key = todo_idempotency_key(&context.origin.source, "reopen");
            let outcome = match services.reopen_todo(user, id, &key, context.now).await {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo reopened"))
        }
        TodoCommand::Cancel { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /todo cancel <todo-id> confirm"));
            };
            let Ok(id) = id.parse::<TodoId>() else {
                return Ok(validation("Usage: /todo cancel <todo-id> confirm"));
            };
            let key = todo_idempotency_key(&context.origin.source, "cancel");
            let outcome = match services.cancel_todo(user, id, &key, context.now).await {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo cancelled"))
        }
    }
}

pub(crate) const TODO_LIST_LIMIT: u32 = 20;

pub(crate) fn todo_failure(error: TodoError) -> Result<CommandOutcome, CommandError> {
    match error {
        TodoError::InvalidTitle
        | TodoError::InvalidNotes
        | TodoError::InvalidIdempotencyKey
        | TodoError::InvalidListLimit
        | TodoError::InvalidNotificationDueTime => {
            Ok(validation("Todo input is invalid or exceeds its limit."))
        }
        TodoError::NotFound => Ok(not_found("Todo not found.")),
        TodoError::Forbidden => Ok(forbidden("This todo operation is not permitted.")),
        TodoError::NotificationReplacementRequired
        | TodoError::NotificationBusy
        | TodoError::InvalidTransition
        | TodoError::StaleRevision { .. } => Ok(conflict(
            "The todo operation conflicts with its current state.",
        )),
        TodoError::Database(_)
        | TodoError::InvalidStoredValue(_)
        | TodoError::InvalidTimestamp
        | TodoError::InvalidId(_)
        | TodoError::Reminder(_) => Err(CommandError::internal(error)),
    }
}

pub(crate) fn todo_mutation_outcome(outcome: TodoMutationOutcome, message: &str) -> CommandOutcome {
    match outcome {
        TodoMutationOutcome::Applied(todo) | TodoMutationOutcome::Replayed(todo) => {
            mutated(format!(
                "{message}: {}",
                crate::command::presentation::truncate_chars(
                    &crate::command::presentation::one_line(&todo.title),
                    96
                )
            ))
        }
        TodoMutationOutcome::PreviouslyHandled(id) => {
            mutated(format!("Todo request was previously handled: {id}"))
        }
        TodoMutationOutcome::IdempotencyConflict => {
            conflict("This todo request conflicts with an earlier request.")
        }
    }
}

pub(crate) fn parse_todo_filter(arguments: &str) -> Option<TodoListFilter> {
    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    if fields.len() > 3 {
        return None;
    }
    let status = match fields.first().copied().unwrap_or("open") {
        "open" => TodoStatusFilter::Open,
        "completed" => TodoStatusFilter::Completed,
        "cancelled" => TodoStatusFilter::Cancelled,
        "all" => TodoStatusFilter::All,
        _ => return None,
    };
    let priority = match fields.get(1).copied().unwrap_or("any") {
        "any" => None,
        "none" => Some(TodoPriority::None),
        "low" => Some(TodoPriority::Low),
        "medium" => Some(TodoPriority::Medium),
        "high" => Some(TodoPriority::High),
        _ => return None,
    };
    let due = match fields.get(2).copied().unwrap_or("any") {
        "any" => TodoDueFilter::Any,
        "upcoming" => TodoDueFilter::Upcoming,
        "overdue" => TodoDueFilter::Overdue,
        "no_due" => TodoDueFilter::None,
        _ => return None,
    };
    Some(TodoListFilter {
        status,
        priority,
        due,
    })
}

pub(crate) fn todo_update_usage() -> CommandOutcome {
    validation("Usage: /todo update <todo-id> <title|notes|priority|due_at|notification> <value>")
}

pub(crate) fn todo_idempotency_key(source: &SourceEvent, action: &str) -> String {
    productivity_idempotency_key("todo", source, action)
}
