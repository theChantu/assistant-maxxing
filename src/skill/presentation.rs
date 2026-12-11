//! How skill command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    skill::{Skill, SkillRevisionInfo, SkillSummary},
};

pub(crate) fn skills(skills: &[SkillSummary]) -> String {
    if skills.is_empty() {
        return "No skills yet. Ask the assistant to save a way of doing something, like \"compare the next listing the same way\".".to_owned();
    }
    let mut output = String::from("Skills (run one with /skill run <name> [request]):");
    for skill in skills {
        output.push_str(&format!(
            "\n{} | revision {} | {}",
            skill.name,
            skill.revision,
            safe_content(&skill.description)
        ));
    }
    output
}

pub(crate) fn skill(skill: &Skill, timezone: Tz, now: DateTime<Utc>) -> String {
    format!(
        "Skill {}\nRevision: {}\nUpdated: {}\nDescription: {}\nInstructions:\n{}",
        skill.name,
        skill.revision,
        short_time(skill.updated_at, timezone, now),
        safe_content(&skill.description),
        safe_content(&skill.instructions),
    )
}

pub(crate) fn skill_diff(old: &Skill, new: &Skill) -> String {
    let mut text = format!(
        "Skill {}: revision {} → {}",
        new.name, old.revision, new.revision
    );
    if old.description != new.description {
        text.push_str(&format!(
            "\nDescription: {} → {}",
            old.description, new.description
        ));
    }
    match crate::skill::diff::line_diff(&old.instructions, &new.instructions) {
        Some(changes) => text.push_str(&format!("\n{changes}")),
        None => text.push_str("\nInstructions are identical."),
    }
    text
}

pub(crate) fn skill_history(
    name: &str,
    revisions: &[SkillRevisionInfo],
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let mut output = format!("Skill {name} history (newest first):");
    for revision in revisions {
        let restored = revision
            .restored_from
            .map(|from| format!(" | restored from {from}"))
            .unwrap_or_default();
        output.push_str(&format!(
            "\nrevision {} | {}{restored} | {}",
            revision.revision,
            short_time(revision.created_at, timezone, now),
            safe_content(&revision.description)
        ));
    }
    output
}

/// Skills to browse, from `/skill`.
pub(crate) fn skill_window(skills: &[SkillSummary]) -> Window {
    let mut window = Window::new("Skills", "/skill").empty(
        "No skills yet. Ask the assistant to save a way of doing something, like \"compare the next listing the same way\".",
    );
    for skill in skills {
        window = window.item(
            WindowItem::new(skill.name.clone())
                .meta(format!("revision {}", skill.revision))
                .detail(one_line(&skill.description))
                .action(run_skill(&skill.name))
                .action(WindowAction::new(
                    "Details",
                    format!("/skill show {}", skill.name),
                    After::Open,
                ))
                .action(WindowAction::new(
                    "History",
                    format!("/skill history {}", skill.name),
                    After::Open,
                ))
                .action(delete_skill(&skill.name)),
        );
    }
    window
}

/// One skill in full, from `/skill show`.
pub(crate) fn skill_detail_window(skill: &Skill, timezone: Tz, now: DateTime<Utc>) -> Window {
    Window::new(skill.name.clone(), format!("/skill show {}", skill.name))
        .intro(self::skill(skill, timezone, now))
        .actions([
            run_skill(&skill.name),
            WindowAction::new(
                "History",
                format!("/skill history {}", skill.name),
                After::Open,
            ),
            delete_skill(&skill.name),
        ])
}

/// A skill's revisions, from `/skill history`, each to look at or go back to.
pub(crate) fn skill_history_window(
    name: &str,
    revisions: &[SkillRevisionInfo],
    timezone: Tz,
    now: chrono::DateTime<chrono::Utc>,
) -> Window {
    let mut window = Window::new(format!("{name} history"), format!("/skill history {name}"));
    for (index, revision) in revisions.iter().enumerate() {
        let number = revision.revision;
        let mut item = WindowItem::new(format!("Revision {number}"))
            .meta(short_time(revision.created_at, timezone, now))
            .detail(one_line(&revision.description));
        if let Some(from) = revision.restored_from {
            item = item.detail(format!("Restored from revision {from}"));
        }
        item = item.action(WindowAction::new(
            "Details",
            format!("/skill show {name} {number}"),
            After::Open,
        ));
        // The newest revision is the current one; older ones can be compared and restored.
        if index > 0 {
            item = item
                .action(WindowAction::new(
                    "Compare with current",
                    format!("/skill diff {name} {number}"),
                    After::Close,
                ))
                .action(WindowAction::new(
                    "Restore",
                    format!("/skill rollback {name} {number}"),
                    After::Refresh,
                ));
        }
        window = window.item(item);
    }
    window
}

fn run_skill(name: &str) -> WindowAction {
    WindowAction::new("Run", format!("/skill run {name} "), After::Close)
        .asking("What to run it on, optional", "")
}

fn delete_skill(name: &str) -> WindowAction {
    WindowAction::new(
        "Delete",
        format!("/skill delete {name} confirm"),
        After::Refresh,
    )
    .confirmed()
}

#[cfg(test)]
mod window_tests {
    use chrono::{TimeZone, Utc};

    use super::*;

    #[test]
    fn skill_windows_offer_runs_history_and_restores() {
        let at = Utc.with_ymd_and_hms(2026, 8, 5, 16, 0, 0).single().unwrap();
        let window = skill_window(&[SkillSummary {
            name: "compare".into(),
            revision: 3,
            description: "Compare\nlistings".into(),
        }]);
        crate::command::window::assert_commands_parse(&window);
        let item = &window.items[0];
        assert_eq!(item.detail, ["Compare listings"]);
        assert_eq!(item.actions[0].after, After::Close);
        assert!(item.actions.last().unwrap().confirm);

        let skill = Skill {
            name: "compare".into(),
            revision: 3,
            description: "Compare listings".into(),
            instructions: "Use a table.".into(),
            updated_at: at,
        };
        let detail = skill_detail_window(&skill, chrono_tz::UTC, at);
        crate::command::window::assert_commands_parse(&detail);
        crate::command::readable::assert_window_readable(&detail);
        assert!(detail.intro.unwrap().contains("Updated: Aug 5 16:00"));

        let revision = |revision| SkillRevisionInfo {
            revision,
            description: "Compare listings".into(),
            restored_from: None,
            created_at: at,
        };
        let history_text = skill_history("compare", &[revision(3)], chrono_tz::UTC, at);
        crate::command::readable::assert_readable(&history_text);
        let history =
            skill_history_window("compare", &[revision(3), revision(2)], chrono_tz::UTC, at);
        crate::command::window::assert_commands_parse(&history);
        assert_eq!(
            history.items[0].actions.len(),
            1,
            "the current revision is only viewed"
        );
        assert_eq!(
            history.items[1].actions[2].command,
            "/skill rollback compare 2"
        );
    }
}
