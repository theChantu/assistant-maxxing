//! How project command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    project::{
        Project, ProjectDetails, ProjectHealth, ProjectReviewItem, ProjectStatus,
        notes::{ProjectCatchUp, ProjectNote},
    },
};

pub(crate) const MAX_PROJECT_OUTPUT_BYTES: usize = 8 * 1024;

pub(crate) fn projects(projects: &[Project]) -> String {
    if projects.is_empty() {
        return "No matching projects.".to_owned();
    }
    let mut output = String::from("Projects:");
    for project in projects {
        let line = format!(
            "\n{} | {}",
            safe_content(&project.name),
            project.status.as_str(),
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
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let project = &resumed.project;
    let opened = match resumed.last_active_at {
        Some(at) => format!(
            "Resumed \"{}\" in its conversation last active {}.",
            safe_content(&project.name),
            short_time(at, timezone, now),
        ),
        None => format!(
            "Started a conversation for \"{}\"; it is attached to the project.",
            safe_content(&project.name),
        ),
    };
    format!("{opened}\nThis project's memories apply here. Ask me where we left off to catch up.")
}

/// A day as the owner reads it, from a time.
fn day(at: DateTime<Utc>, timezone: Tz, now: DateTime<Utc>) -> String {
    short_date(
        at.with_timezone(&timezone).date_naive(),
        now.with_timezone(&timezone).date_naive(),
    )
}

/// What a note is: its kind and status, when it was made, and by whom.
fn note_meta(note: &ProjectNote, timezone: Tz, now: DateTime<Utc>) -> String {
    let source = if note.source_role == "user" {
        "you"
    } else {
        "assistant"
    };
    format!(
        "{} · {} · {} · {source}",
        note.kind.label(),
        note.status().as_str(),
        day(note.created_at, timezone, now),
    )
}

/// How a note settles another, or was settled by one.
fn note_links(note: &ProjectNote, timezone: Tz, now: DateTime<Utc>) -> Vec<String> {
    let mut links = Vec::new();
    if let Some(link) = &note.settles {
        links.push(format!("{} an earlier note", link.settlement.verb()));
    }
    if let Some(link) = &note.settled_by {
        links.push(format!(
            "{} on {} by a later decision",
            capitalized(link.settlement.as_str()),
            day(link.at, timezone, now),
        ));
    }
    links
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// One note line: its quoted content, what it is, and how it settles or was settled.
fn project_note_line(note: &ProjectNote, timezone: Tz, now: DateTime<Utc>) -> String {
    let mut line = format!(
        "“{}” | {}",
        safe_content(&note.content),
        note_meta(note, timezone, now)
    );
    for link in note_links(note, timezone, now) {
        line.push_str("\n  ");
        line.push_str(&link);
    }
    line
}

pub(crate) fn project_notes(notes: &[ProjectNote], timezone: Tz, now: DateTime<Utc>) -> String {
    if notes.is_empty() {
        return NO_NOTES.to_owned();
    }
    let mut output = format!("Project notes ({})", notes.len());
    for note in notes {
        output.push_str("\n\n");
        output.push_str(&project_note_line(note, timezone, now));
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

const NO_NOTES: &str = "No notes for this project yet.";

/// A project's notes, from `/project notes`, each a click from where it was said.
pub(crate) fn project_notes_window(
    project: &Project,
    notes: &[ProjectNote],
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window = Window::new(
        format!("Notes: {}", one_line(&project.name)),
        format!("/project notes {}", project.id),
    )
    .empty(NO_NOTES);
    for note in notes {
        let mut item =
            WindowItem::new(one_line(&note.content)).meta(note_meta(note, timezone, now));
        for link in note_links(note, timezone, now) {
            item = item.detail(link);
        }
        item = item.action(WindowAction::new(
            "Where it was said",
            format!("/history exchange {}", note.source_message_id),
            After::Close,
        ));
        window = window.item(item);
    }
    window
}

/// "Where did we leave off?": current decisions, open items, recent settlements, and todos.
pub(crate) fn project_catch_up(
    catch_up: &ProjectCatchUp,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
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
            |at| short_time(at, timezone, now)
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
            output.push_str(&project_note_line(note, timezone, now));
        }
    }
    output.push_str(&heading("Open todos", &catch_up.todos));
    for todo in &catch_up.todos.items {
        output.push_str(&format!(
            "\n- {}{}{}",
            safe_content(&todo.title),
            todo.priority
                .map_or_else(String::new, |priority| format!(" | {}", priority.as_str())),
            todo.due_at.map_or_else(String::new, |due| format!(
                " | due {}{}",
                short_time(due, timezone, now),
                if todo.overdue { ", overdue" } else { "" }
            )),
        ));
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

pub(crate) fn project(details: &ProjectDetails, timezone: Tz, now: DateTime<Utc>) -> String {
    let project = &details.project;
    let resources = &details.resources;
    let attached = [
        ("todo", "todos", resources.todo_ids.len()),
        ("reminder", "reminders", resources.reminder_ids.len()),
        ("memory", "memories", resources.memory_ids.len()),
        ("routine", "routines", resources.routine_ids.len()),
        (
            "conversation",
            "conversations",
            resources.conversation_ids.len(),
        ),
    ]
    .map(|(one, many, count)| format!("{count} {}", if count == 1 { one } else { many }))
    .join(", ");
    let output = format!(
        "Revision: {}\nStatus: {}\nCreated: {}\nUpdated: {}\nAttached: {attached}\nName:\n{}",
        project.revision,
        project.status.as_str(),
        short_time(project.created_at, timezone, now),
        short_time(project.updated_at, timezone, now),
        safe_content(&project.name),
    );
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

pub(crate) fn project_dashboard(items: &[ProjectHealth]) -> String {
    if items.is_empty() {
        return "No active projects.".to_owned();
    }
    let mut output = String::from("Project dashboard:");
    for item in items {
        let line = format!(
            "\n{} | open {} | completed {} | overdue {} | reminders {} | memories {} | routines {} | routine attention {}",
            safe_content(&item.project.name),
            item.open_todos,
            item.completed_todos,
            item.overdue_todos,
            item.active_reminders,
            item.memories,
            item.routines,
            item.attention_routines,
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

pub(crate) fn project_review(
    items: &[ProjectReviewItem],
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    if items.is_empty() {
        return "No active projects to review.".to_owned();
    }
    let mut output = String::from("Project review:");
    for item in items {
        let next_action = item.next_action.as_ref().map_or_else(
            || "none".to_owned(),
            |todo| {
                format!(
                    "{} | {} | {}",
                    today_preview(&todo.title),
                    todo.priority.as_str(),
                    todo.due_at.map_or_else(
                        || "no due time".to_owned(),
                        |due| format!("due {}", short_time(due, timezone, now))
                    ),
                )
            },
        );
        let line = format!(
            "\n{} | {} | overdue {} | routine attention {} | latest activity {}\n  Next action: {}",
            today_preview(&item.health.project.name),
            item.status.as_str(),
            item.health.overdue_todos,
            item.health.attention_routines,
            short_time(item.latest_activity_at, timezone, now),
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
        let mut item = WindowItem::new(one_line(&project.name));
        if project.status != ProjectStatus::Active {
            item = item.meta(project.status.as_str());
        }
        item.actions = project_actions(project);
        window = window.item(item);
    }
    window
}

/// One project in full, from `/project show`.
pub(crate) fn project_detail_window(
    details: &ProjectDetails,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let project = &details.project;
    let actions = project_actions(project)
        .into_iter()
        .filter(|action| action.label != "Details");
    Window::new(
        one_line(&project.name),
        format!("/project show {}", project.id),
    )
    .intro(self::project(details, timezone, now))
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
        WindowAction::new("Notes", format!("/project notes {id}"), After::Open),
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
        crate::command::readable::assert_window_readable(&window);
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

    #[test]
    fn notes_name_what_settles_them_and_link_to_where_they_were_said() {
        use chrono::TimeZone;

        use crate::project::notes::{NoteKind, NoteLink, Settlement};

        let at = Utc.with_ymd_and_hms(2026, 12, 10, 18, 0, 0).unwrap();
        let note = |id: &str, kind, settles, settled_by| ProjectNote {
            id: id.to_owned(),
            kind,
            content: format!("Note {id}"),
            source_conversation_id: "6f1c1c55-34a5-4c39-9a59-3a8f0a7c2b10".to_owned(),
            source_message_id: "8d0b1e55-34a5-4c39-9a59-3a8f0a7c2b10".to_owned(),
            source_role: "user".to_owned(),
            created_at: at,
            settles,
            settled_by,
        };
        let link = |note_id: &str| NoteLink {
            note_id: note_id.to_owned(),
            settlement: Settlement::Resolved,
            at,
        };
        let notes = [
            note(
                "question",
                NoteKind::OpenQuestion,
                None,
                Some(link("answer")),
            ),
            note("answer", NoteKind::Decision, Some(link("question")), None),
        ];
        let new_york = chrono_tz::America::New_York;

        let text = project_notes(&notes, new_york, at);
        crate::command::readable::assert_readable(&text);
        assert!(text.contains(
            "“Note question” | open question · resolved · Dec 10 · you\n  Resolved on Dec 10 by a later decision"
        ));
        assert!(text.contains(
            "“Note answer” | decision · current · Dec 10 · you\n  Resolves an earlier note"
        ));

        let project = Project {
            id: ProjectId::new(),
            user_id: UserId::from_i64(1),
            revision: 1,
            name: "Move house".into(),
            status: ProjectStatus::Active,
            created_at: at,
            updated_at: at,
            archived_at: None,
        };
        let window = project_notes_window(&project, &notes, new_york, at);
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert_eq!(
            window.items[0].actions[0].command,
            "/history exchange 8d0b1e55-34a5-4c39-9a59-3a8f0a7c2b10"
        );
    }
}
