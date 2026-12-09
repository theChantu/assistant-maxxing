//! How todo command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    command::presentation::*,
    todo::{Todo, TodoDetails, TodoStatus},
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
        let line = format!(
            "\n{} | {} | {} | {} | {}",
            todo.id,
            todo.status.as_str(),
            todo.priority.as_str(),
            todo_due(todo, timezone, now),
            truncate_chars(&safe_content(&title), TODO_PREVIEW_CHARS),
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
        "Todo {}\nRevision: {}\nStatus: {}\nPriority: {}\nDue: {}\nNotification: {}\nCreated: {}\nUpdated: {}\nTitle:\n{}",
        todo.id,
        todo.revision,
        todo.status.as_str(),
        todo.priority.as_str(),
        todo_due(todo, timezone, now),
        if todo.notification.is_some() {
            "on"
        } else {
            "off"
        },
        todo.created_at.with_timezone(&timezone).to_rfc3339(),
        todo.updated_at.with_timezone(&timezone).to_rfc3339(),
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
            change.changed_at.with_timezone(&timezone).to_rfc3339(),
        );
        if output.len().saturating_add(line.len()) > MAX_TODO_DETAILS_BYTES {
            output.push_str("\nAdditional history omitted.");
            break;
        }
        output.push_str(&line);
    }
    truncate_utf8_bytes(output, MAX_TODO_DETAILS_BYTES)
}

fn todo_due(todo: &Todo, timezone: Tz, now: DateTime<Utc>) -> String {
    match todo.due_at {
        Some(due_at) => {
            let marker = if todo.status == TodoStatus::Open && due_at < now {
                " (overdue)"
            } else {
                ""
            };
            format!("{}{marker}", due_at.with_timezone(&timezone).to_rfc3339())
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
        assert!(list.contains("2026-08-20T07:00:00-04:00 (overdue)"));
        assert!(list.contains("..."));
        assert!(list.len() < 8 * 1024);
        assert!(!list.contains('\u{1b}'));

        let detail = todo(&details, chrono_tz::America::New_York, now);
        assert!(detail.contains("Notification: on"));
        assert!(detail.contains("created -> open"));
        assert!(!detail.contains(&reminder_id.to_string()));
        assert!(!detail.contains('\u{1b}'));
        assert!(detail.len() <= 12 * 1024);
    }
}
