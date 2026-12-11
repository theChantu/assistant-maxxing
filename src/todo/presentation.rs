//! How todo command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    todo::{Todo, TodoDetails, TodoPriority, TodoStatus},
};

const TODO_PREVIEW_CHARS: usize = 96;

const MAX_TODO_LIST_BYTES: usize = 8 * 1024;
const MAX_TODO_DETAILS_BYTES: usize = 12 * 1024;

pub(crate) fn todos(todos: &[Todo], timezone: Tz, now: DateTime<Utc>) -> String {
    if todos.is_empty() {
        return "No matching todos.".to_owned();
    }
    let mut output = String::from("Todos:");
    for todo in todos {
        let title = todo.title.split_whitespace().collect::<Vec<_>>().join(" ");
        let due = match todo.due_at {
            Some(_) => format!("due {}", todo_due(todo, timezone, now)),
            None => "no due date".to_owned(),
        };
        let line = format!(
            "\n{} | {} | {} | {due}",
            truncate_chars(&safe_content(&title), TODO_PREVIEW_CHARS),
            todo.status.as_str(),
            todo.priority.as_str(),
        );
        if output.len().saturating_add(line.len()) > MAX_TODO_LIST_BYTES {
            return append_bounded_suffix(
                output,
                MAX_TODO_LIST_BYTES,
                "\nAdditional todos omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn todo(details: &TodoDetails, timezone: Tz, now: DateTime<Utc>) -> String {
    let todo = &details.todo;
    let mut output = format!(
        "Revision: {}\nStatus: {}\nPriority: {}\nDue: {}\nNotification: {}\nCreated: {}\nUpdated: {}\nTitle:\n{}",
        todo.revision,
        todo.status.as_str(),
        todo.priority.as_str(),
        todo_due(todo, timezone, now),
        if todo.notification.is_some() {
            "on"
        } else {
            "off"
        },
        short_time(todo.created_at, timezone, now),
        short_time(todo.updated_at, timezone, now),
        safe_content(&todo.title),
    );
    if let Some(notes) = &todo.notes {
        output.push_str("\nNotes:\n");
        output.push_str(&safe_content(notes));
    } else {
        output.push_str("\nNotes: none");
    }
    output.push_str("\nHistory:");
    for change in &details.status_history {
        let from = change.from.map_or("created", TodoStatus::as_str);
        let line = format!(
            "\n{} -> {} at {}",
            from,
            change.to.as_str(),
            short_time(change.changed_at, timezone, now),
        );
        if output.len().saturating_add(line.len()) > MAX_TODO_DETAILS_BYTES {
            output.push_str("\nAdditional history omitted.");
            break;
        }
        output.push_str(&line);
    }
    truncate_utf8_bytes(output, MAX_TODO_DETAILS_BYTES)
}

/// The views a todo window switches between, by the status argument each passes.
const TODO_VIEWS: [(&str, &str); 4] = [
    ("Open", "open"),
    ("Completed", "completed"),
    ("Cancelled", "cancelled"),
    ("All", "all"),
];

/// Todos to browse, from `/todo <arguments>`.
pub(crate) fn todo_window(
    todos: &[Todo],
    arguments: &str,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let arguments = if arguments.trim().is_empty() {
        "open"
    } else {
        arguments.trim()
    };
    let mut window = Window::new("Todos", format!("/todo {arguments}"))
        .empty("No todos here. Add one with /todo create <title>.");
    for (label, status) in TODO_VIEWS {
        window = window.view(label, format!("/todo {status}"));
    }
    for todo in todos {
        let mut meta = Vec::new();
        if todo.priority != TodoPriority::None {
            meta.push(todo.priority.as_str().to_owned());
        }
        if let Some(due_at) = todo.due_at {
            let overdue = todo.status == TodoStatus::Open && due_at < now;
            meta.push(format!(
                "{} {}",
                if overdue { "overdue" } else { "due" },
                short_time(due_at, timezone, now)
            ));
        }
        if todo.status != TodoStatus::Open {
            meta.push(todo.status.as_str().to_owned());
        }
        let mut item = WindowItem::new(one_line(&todo.title));
        if !meta.is_empty() {
            item = item.meta(meta.join(" · "));
        }
        if let Some(notes) = &todo.notes {
            item = item.detail(one_line(notes));
        }
        item.actions = todo_actions(todo, timezone);
        window = window.item(item);
    }
    window
}

/// One todo in full, from `/todo show`, with what can be done to it.
pub(crate) fn todo_detail_window(
    details: &TodoDetails,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let todo = &details.todo;
    let actions = todo_actions(todo, timezone)
        .into_iter()
        .filter(|action| action.label != "Details");
    Window::new(one_line(&todo.title), format!("/todo show {}", todo.id))
        .intro(self::todo(details, timezone, now))
        .actions(actions)
}

fn todo_actions(todo: &Todo, timezone: Tz) -> Vec<WindowAction> {
    let id = &todo.id;
    let details = WindowAction::new("Details", format!("/todo show {id}"), After::Open);
    if todo.status != TodoStatus::Open {
        return vec![
            WindowAction::new("Reopen", format!("/todo reopen {id}"), After::Refresh),
            details,
        ];
    }
    let update = |label: &str, field: &str, prompt: &str, initial: String| {
        WindowAction::new(label, format!("/todo update {id} {field} "), After::Refresh)
            .asking(prompt, initial)
    };
    vec![
        WindowAction::new("Complete", format!("/todo complete {id}"), After::Refresh),
        update("Rename", "title", "New title", one_line(&todo.title)),
        update(
            "Set due",
            "due_at",
            "Due, as 2026-08-20 09:00, or clear",
            todo.due_at
                .map(|at| crate::command::readable::typed_time(at, timezone))
                .unwrap_or_default(),
        ),
        update(
            "Set priority",
            "priority",
            "Priority: none, low, medium or high",
            todo.priority.as_str().to_owned(),
        ),
        update(
            "Edit notes",
            "notes",
            "Notes, or clear",
            todo.notes.as_deref().map(one_line).unwrap_or_default(),
        ),
        details,
        WindowAction::new(
            "Cancel",
            format!("/todo cancel {id} confirm"),
            After::Refresh,
        )
        .confirmed(),
    ]
}

fn todo_due(todo: &Todo, timezone: Tz, now: DateTime<Utc>) -> String {
    match todo.due_at {
        Some(due_at) => {
            let marker = if todo.status == TodoStatus::Open && due_at < now {
                " (overdue)"
            } else {
                ""
            };
            format!("{}{marker}", short_time(due_at, timezone, now))
        }
        None => "none".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use crate::{
        identity::UserId,
        todo::{
            Todo, TodoDetails, TodoDueNotification, TodoId, TodoPriority, TodoStatus,
            TodoStatusChange,
        },
    };

    use super::*;

    #[test]
    fn formats_todos_locally_with_overdue_marker_without_notification_ids() {
        let now = Utc
            .with_ymd_and_hms(2026, 8, 20, 12, 0, 0)
            .single()
            .unwrap();
        let reminder_id = uuid::Uuid::new_v4();
        let record = Todo {
            id: TodoId::new(),
            user_id: UserId::from_i64(1),
            revision: 1,
            title: format!("Private\n{}\u{1b}", "x".repeat(200)),
            notes: Some("Safe notes\u{1b}".into()),
            status: TodoStatus::Open,
            priority: TodoPriority::High,
            due_at: Some(now - chrono::TimeDelta::hours(1)),
            notification: Some(TodoDueNotification { reminder_id }),
            created_at: now,
            updated_at: now,
        };
        let details = TodoDetails {
            todo: record.clone(),
            status_history: vec![TodoStatusChange {
                sequence: 1,
                from: None,
                to: TodoStatus::Open,
                changed_at: now,
            }],
        };

        let list = todos(
            std::slice::from_ref(&record),
            chrono_tz::America::New_York,
            now,
        );
        crate::command::readable::assert_readable(&list);
        assert!(list.contains("| open | high | due Aug 20 07:00 (overdue)"));
        assert!(list.contains("..."));
        assert!(list.len() < 8 * 1024);
        assert!(!list.contains('\u{1b}'));

        let detail = todo(&details, chrono_tz::America::New_York, now);
        crate::command::readable::assert_readable(&detail);
        assert!(detail.contains("Notification: on"));
        assert!(detail.contains("created -> open"));
        assert!(!detail.contains(&reminder_id.to_string()));
        assert!(!detail.contains('\u{1b}'));
        assert!(detail.len() <= 12 * 1024);

        let window = todo_window(
            std::slice::from_ref(&record),
            "",
            chrono_tz::America::New_York,
            now,
        );
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert_eq!(window.source, "/todo open");
        assert_eq!(window.views[0], ("Open".into(), "/todo open".into()));
        let item = &window.items[0];
        assert!(!item.label.contains('\n') && !item.label.contains('\u{1b}'));
        assert_eq!(item.meta.as_deref(), Some("high · overdue Aug 20 07:00"));
        let labels = item
            .actions
            .iter()
            .map(|a| a.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            [
                "Complete",
                "Rename",
                "Set due",
                "Set priority",
                "Edit notes",
                "Details",
                "Cancel"
            ]
        );
        let cancel = item.actions.last().unwrap();
        assert!(cancel.confirm && cancel.command.ends_with(" confirm"));
        assert_eq!(item.actions[1].input.as_ref().unwrap().initial, item.label);

        let detail = todo_detail_window(&details, chrono_tz::America::New_York, now);
        crate::command::window::assert_commands_parse(&detail);
        assert!(detail.intro.unwrap().contains("created -> open"));
        assert!(detail.items.iter().all(|item| item.label != "Details"));
        assert_eq!(detail.items[0].actions[0].after, After::Refresh);

        let done = Todo {
            status: TodoStatus::Completed,
            ..record
        };
        let window = todo_window(&[done], "completed", chrono_tz::UTC, now);
        assert_eq!(window.items[0].actions[0].label, "Reopen");
        assert!(
            window.items[0]
                .meta
                .as_deref()
                .unwrap()
                .ends_with("completed")
        );
    }
}
