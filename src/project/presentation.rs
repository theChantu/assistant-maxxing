//! How project command results are shown to the owner.

use chrono_tz::Tz;

use crate::{
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    project::{Project, ProjectDetails, ProjectHealth, ProjectReviewItem, ProjectStatus},
};

pub(crate) const MAX_PROJECT_OUTPUT_BYTES: usize = 8 * 1024;

pub(crate) fn projects(projects: &[Project]) -> String {
    if projects.is_empty() {
        return "No matching projects.".to_owned();
    }
    let mut output = String::from("Projects:");
    for project in projects {
        let line = format!(
            "\n{} | revision {} | {} | {}",
            project.id,
            project.revision,
            project.status.as_str(),
            safe_content(&project.name)
        );
        if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
            return append_bounded_suffix(
                output,
                MAX_PROJECT_OUTPUT_BYTES,
                "\nAdditional projects omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn project_resumed(
    resumed: &crate::application::ResumedProject,
    timezone: chrono_tz::Tz,
) -> String {
    let project = &resumed.project;
    let opened = match resumed.last_active_at {
        Some(at) => format!(
            "Resumed \"{}\" in its conversation last active {} ({}).",
            safe_content(&project.name),
            at.with_timezone(&timezone).format("%Y-%m-%d"),
            resumed.conversation_id
        ),
        None => format!(
            "Started a conversation for \"{}\" ({}); it is attached to the project.",
            safe_content(&project.name),
            resumed.conversation_id
        ),
    };
    format!(
        "{opened}\nThis project's memories apply here.\nCatch up: /project catchup {}",
        project.id
    )
}

/// One note line: its date, kind, status, quoted content, and where it came from.
fn project_note_line(note: &crate::project::notes::ProjectNote) -> String {
    let source = if note.source_role == "user" {
        "you"
    } else {
        "assistant"
    };
    let mut line = format!(
        "{} | {} | {} | “{}”\n  {} said it: /history exchange {}",
        note.created_at.format("%Y-%m-%d"),
        note.kind.label(),
        note.status().as_str(),
        safe_content(&note.content),
        source,
        note.source_message_id
    );
    if let Some(link) = &note.settles {
        line.push_str(&format!(
            "\n  {} note {}",
            link.settlement.verb(),
            link.note_id
        ));
    }
    if let Some(link) = &note.settled_by {
        line.push_str(&format!(
            "\n  {} on {} by note {}",
            link.settlement.as_str(),
            link.at.format("%Y-%m-%d"),
            link.note_id
        ));
    }
    line
}

pub(crate) fn project_notes(notes: &[crate::project::notes::ProjectNote]) -> String {
    if notes.is_empty() {
        return "No notes for this project yet.".to_owned();
    }
    let mut output = format!("Project notes ({})", notes.len());
    for note in notes {
        output.push_str(&format!("\n\n{} {}", note.id, project_note_line(note)));
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

/// "Where did we leave off?": current decisions, open items, recent settlements, and todos.
pub(crate) fn project_catch_up(catch_up: &crate::project::notes::ProjectCatchUp) -> String {
    use crate::project::notes::Bounded;

    fn heading<T>(title: &str, list: &Bounded<T>) -> String {
        if list.total > list.items.len() {
            format!("\n\n{title}: {} (showing {})", list.total, list.items.len())
        } else {
            format!("\n\n{title}: {}", list.total)
        }
    }

    let mut output = format!(
        "Where we left off: {}\nLast exchange: {}",
        safe_content(&catch_up.project.name),
        catch_up.latest_exchange_at.map_or_else(
            || "none attached".to_owned(),
            |at| at.format("%Y-%m-%d").to_string()
        )
    );
    for (title, notes) in [
        ("Current decisions", &catch_up.decisions),
        ("Open", &catch_up.open),
        ("Recently settled", &catch_up.settled),
    ] {
        output.push_str(&heading(title, notes));
        for note in &notes.items {
            output.push_str("\n- ");
            output.push_str(&project_note_line(note));
        }
    }
    output.push_str(&heading("Open todos", &catch_up.todos));
    for todo in &catch_up.todos.items {
        output.push_str(&format!(
            "\n- {}{}{} ({})",
            safe_content(&todo.title),
            todo.priority
                .map_or_else(String::new, |priority| format!(" | {}", priority.as_str())),
            todo.due_at.map_or_else(String::new, |due| format!(
                " | due {}{}",
                due.format("%Y-%m-%d"),
                if todo.overdue { ", overdue" } else { "" }
            )),
            todo.id
        ));
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

pub(crate) fn project(details: &ProjectDetails) -> String {
    let project = &details.project;
    let mut output = format!(
        "Project {}\nRevision: {}\nStatus: {}\nCreated: {}\nUpdated: {}\nName:\n{}",
        project.id,
        project.revision,
        project.status.as_str(),
        project.created_at.to_rfc3339(),
        project.updated_at.to_rfc3339(),
        safe_content(&project.name),
    );
    for (label, values) in [
        ("Todos", &details.resources.todo_ids),
        ("Reminders", &details.resources.reminder_ids),
        ("Memories", &details.resources.memory_ids),
        ("Routines", &details.resources.routine_ids),
        ("Conversations", &details.resources.conversation_ids),
    ] {
        output.push_str(&format!("\n{label} ({}):", values.len()));
        for value in values {
            output.push_str("\n- ");
            output.push_str(value);
        }
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

pub(crate) fn project_dashboard(items: &[ProjectHealth]) -> String {
    if items.is_empty() {
        return "No active projects.".to_owned();
    }
    let mut output = String::from("Project dashboard:");
    for item in items {
        let line = format!(
            "\n{} | rev {} | open {} | completed {} | overdue {} | reminders {} | memories {} | routines {} | routine attention {} | {}",
            item.project.id,
            item.project.revision,
            item.open_todos,
            item.completed_todos,
            item.overdue_todos,
            item.active_reminders,
            item.memories,
            item.routines,
            item.attention_routines,
            safe_content(&item.project.name),
        );
        if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
            return append_bounded_suffix(
                output,
                MAX_PROJECT_OUTPUT_BYTES,
                "\nAdditional projects omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn project_review(items: &[ProjectReviewItem], timezone: Tz) -> String {
    if items.is_empty() {
        return "No active projects to review.".to_owned();
    }
    let mut output = String::from("Project review:");
    for item in items {
        let next_action = item.next_action.as_ref().map_or_else(
            || "none".to_owned(),
            |todo| {
                format!(
                    "{} | {} | {} | {}",
                    todo.todo_id,
                    todo.priority.as_str(),
                    todo.due_at
                        .map(|value| value.with_timezone(&timezone).to_rfc3339())
                        .unwrap_or_else(|| "no due time".to_owned()),
                    today_preview(&todo.title),
                )
            },
        );
        let line = format!(
            "\n{} | {} | overdue {} | routine attention {} | latest activity {} | {}\n  Next action: {}",
            item.health.project.id,
            item.status.as_str(),
            item.health.overdue_todos,
            item.health.attention_routines,
            item.latest_activity_at
                .with_timezone(&timezone)
                .to_rfc3339(),
            today_preview(&item.health.project.name),
            next_action,
        );
        if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
            return append_bounded_suffix(
                output,
                MAX_PROJECT_OUTPUT_BYTES,
                "\nAdditional projects omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

/// Projects to browse, from `/project [active|archived|all]`.
pub(crate) fn project_window(projects: &[Project], filter: &str) -> Window {
    let mut window = Window::new("Projects", format!("/project {filter}"))
        .empty("No projects here. Start one with /project create <name>.")
        .view("Active", "/project active")
        .view("Archived", "/project archived")
        .view("All", "/project all");
    for project in projects {
        let mut item = WindowItem::new(one_line(&project.name)).detail(format!(
            "Project {} · revision {}",
            project.id, project.revision
        ));
        if project.status != ProjectStatus::Active {
            item = item.meta(project.status.as_str());
        }
        item.actions = project_actions(project);
        window = window.item(item);
    }
    window
}

/// One project in full, from `/project show`.
pub(crate) fn project_detail_window(details: &ProjectDetails) -> Window {
    let project = &details.project;
    let actions = project_actions(project)
        .into_iter()
        .filter(|action| action.label != "Details");
    Window::new(
        one_line(&project.name),
        format!("/project show {}", project.id),
    )
    .intro(self::project(details))
    .actions(actions)
}

fn project_actions(project: &Project) -> Vec<WindowAction> {
    let (id, revision) = (&project.id, project.revision);
    let details = WindowAction::new("Details", format!("/project show {id}"), After::Open);
    if project.status != ProjectStatus::Active {
        return vec![details];
    }
    vec![
        WindowAction::new("Resume", format!("/project resume {id}"), After::Close),
        details,
        WindowAction::new("Notes", format!("/project notes {id}"), After::Close),
        WindowAction::new("Catch up", format!("/project catchup {id}"), After::Close),
        WindowAction::new(
            "Rename",
            format!("/project rename {id} {revision} "),
            After::Refresh,
        )
        .asking("New name", one_line(&project.name)),
        WindowAction::new(
            "Archive",
            format!("/project archive {id} {revision} confirm"),
            After::Refresh,
        )
        .confirmed(),
    ]
}

#[cfg(test)]
mod window_tests {
    use chrono::Utc;

    use super::*;
    use crate::{identity::UserId, project::ProjectId};

    #[test]
    fn project_actions_carry_the_revision_they_were_shown_at() {
        let project = Project {
            id: ProjectId::new(),
            user_id: UserId::from_i64(1),
            revision: 4,
            name: "Move\nhouse".into(),
            status: ProjectStatus::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            archived_at: None,
        };
        let window = project_window(std::slice::from_ref(&project), "active");
        crate::command::window::assert_commands_parse(&window);
        let item = &window.items[0];
        assert_eq!(item.label, "Move house");
        let archive = item.actions.last().unwrap();
        assert!(archive.confirm);
        assert_eq!(
            archive.command,
            format!("/project archive {} 4 confirm", project.id)
        );
        assert!(item.actions[4].command.ends_with(" 4 "));

        let archived = Project {
            status: ProjectStatus::Archived,
            ..project
        };
        let window = project_window(&[archived], "archived");
        assert_eq!(window.items[0].meta.as_deref(), Some("archived"));
        assert_eq!(window.items[0].actions.len(), 1);
    }
}
