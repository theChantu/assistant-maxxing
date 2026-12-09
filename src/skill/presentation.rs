//! How skill command results are shown to the owner.

use chrono_tz::Tz;

use crate::{
    command::presentation::*,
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

pub(crate) fn skill(skill: &Skill, timezone: Tz) -> String {
    format!(
        "Skill {}\nRevision: {}\nUpdated: {}\nDescription: {}\nInstructions:\n{}",
        skill.name,
        skill.revision,
        skill.updated_at.with_timezone(&timezone).to_rfc3339(),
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

pub(crate) fn skill_history(name: &str, revisions: &[SkillRevisionInfo], timezone: Tz) -> String {
    let mut output = format!("Skill {name} history (newest first):");
    for revision in revisions {
        let restored = revision
            .restored_from
            .map(|from| format!(" | restored from {from}"))
            .unwrap_or_default();
        output.push_str(&format!(
            "\nrevision {} | {}{restored} | {}",
            revision.revision,
            revision.created_at.with_timezone(&timezone).to_rfc3339(),
            safe_content(&revision.description)
        ));
    }
    output
}
