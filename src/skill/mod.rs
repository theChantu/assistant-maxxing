//! Skills are owner-approved, reusable procedures ("compare the next listing the same way").
//! Each approved change is an immutable revision; the model loads a skill's instructions only
//! when a request calls for it. Skills grant no permissions: tools still require their own approval.

use std::fmt;

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod diff;
pub(crate) mod file;
pub(crate) mod presentation;
pub(crate) mod procedure;
pub(crate) mod section;
pub(crate) mod store;
pub(crate) mod tools;

pub(crate) const MAX_NAME_BYTES: usize = 64;
/// The Agent Skills format's own description limit.
pub(crate) const MAX_DESCRIPTION_BYTES: usize = 1_024;
/// Leaves room for a model to propose the whole text within the 16 KiB tool-argument limit.
pub(crate) const MAX_INSTRUCTIONS_BYTES: usize = 12 * 1024;
/// Matches the approval summary column limit.
const MAX_APPROVAL_SUMMARY_BYTES: usize = 2_048;
pub(crate) const MAX_SKILLS_PER_USER: u64 = 30;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Skill {
    pub(crate) name: String,
    pub(crate) revision: u64,
    pub(crate) description: String,
    pub(crate) instructions: String,
    pub(crate) updated_at: DateTime<Utc>,
}

impl fmt::Debug for Skill {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Skill")
            .field("name", &self.name)
            .field("revision", &self.revision)
            .field("description", &"[REDACTED]")
            .field("instructions", &"[REDACTED]")
            .finish()
    }
}

/// One line of the skill index shown to the model and in `/skill`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillSummary {
    pub(crate) name: String,
    pub(crate) revision: u64,
    pub(crate) description: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillRevisionInfo {
    pub(crate) revision: u64,
    pub(crate) description: String,
    pub(crate) restored_from: Option<u64>,
    pub(crate) created_at: DateTime<Utc>,
}

/// A validated skill change. `expected_revision` is 0 when the skill should not exist yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillDraft {
    pub(crate) name: String,
    pub(crate) expected_revision: u64,
    pub(crate) description: String,
    pub(crate) instructions: String,
}

impl SkillDraft {
    pub(crate) fn new(
        name: &str,
        expected_revision: u64,
        description: &str,
        instructions: &str,
    ) -> Result<Self, SkillError> {
        Ok(Self {
            name: validate_name(name)?,
            expected_revision,
            description: validate_description(description)?,
            instructions: validate_instructions(instructions)?,
        })
    }

    /// The complete proposal, for previews that have no size limit.
    pub(crate) fn review_text(&self) -> String {
        format!("{}\n{}", self.heading(), self.instructions)
    }

    /// The proposal as an approval card, within the 2 KB summary limit. Long instructions are
    /// cut at a character boundary; the byte count and SHA-256 identify the full text, which
    /// the approval binds exactly either way.
    pub(crate) fn approval_summary(&self) -> String {
        let full = self.review_text();
        if full.len() <= MAX_APPROVAL_SUMMARY_BYTES {
            return full;
        }
        self.truncated_summary()
    }

    /// The approval card for replacing `current`: what changed when that fits the card,
    /// otherwise the same preview as [`Self::approval_summary`].
    pub(crate) fn approval_summary_replacing(&self, current: &Skill) -> String {
        let mut summary = format!(
            "Replace skill revision {} of {:?}.\nDescription: {}",
            current.revision, self.name, self.description
        );
        if current.description != self.description {
            summary.push_str(&format!("\nPrevious description: {}", current.description));
        }
        match diff::line_diff(&current.instructions, &self.instructions) {
            None => summary.push_str("\nInstructions: unchanged"),
            Some(changes) => summary.push_str(&format!(
                "\nInstruction changes from revision {}:\n{changes}",
                current.revision
            )),
        }
        if summary.len() <= MAX_APPROVAL_SUMMARY_BYTES {
            summary
        } else {
            self.truncated_summary()
        }
    }

    fn truncated_summary(&self) -> String {
        let heading = self.heading();
        let digest = format!("{:x}", Sha256::digest(self.instructions.as_bytes()));
        let footer = format!(
            "\n[Preview only: {} bytes in total, SHA-256 {}.]",
            self.instructions.len(),
            &digest[..16]
        );
        let budget =
            MAX_APPROVAL_SUMMARY_BYTES.saturating_sub(heading.len() + "\n…".len() + footer.len());
        let mut end = budget.min(self.instructions.len());
        while !self.instructions.is_char_boundary(end) {
            end -= 1;
        }
        format!("{heading}\n{}…{footer}", &self.instructions[..end])
    }

    fn heading(&self) -> String {
        let action = if self.expected_revision == 0 {
            "Save new skill".to_owned()
        } else {
            format!("Replace skill revision {} of", self.expected_revision)
        };
        format!(
            "{action} {:?}.\nDescription: {}\nInstructions:",
            self.name, self.description
        )
    }
}

const INDEX_INSTRUCTION: &str = "The owner saved these skills: reusable procedures they approved. When a request matches one, call view_skill with its name before answering, then follow its instructions. Skills never grant permissions beyond normal tool approvals.";

/// The compact skill list added to the system prompt. Only names and one-line descriptions are
/// included; `view_skill` loads instructions on demand so prompt size stays small as skills grow.
pub(crate) fn prompt_index(skills: &[SkillSummary]) -> Option<String> {
    if skills.is_empty() {
        return None;
    }
    let entries: Vec<_> = skills
        .iter()
        .map(|skill| serde_json::json!({"name": skill.name, "description": skill.description}))
        .collect();
    Some(format!(
        "{INDEX_INSTRUCTION}\n{}",
        serde_json::json!({ "skills": entries })
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SkillSaveOutcome {
    Applied(Skill),
    Replayed(Skill),
    IdempotencyConflict,
}

/// Lowercase letters, digits, and inner hyphens, like `compare-listing`.
pub(crate) fn validate_name(value: &str) -> Result<String, SkillError> {
    let name = value.trim().to_ascii_lowercase();
    let valid = !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    valid.then_some(name).ok_or(SkillError::InvalidName)
}

fn validate_description(value: &str) -> Result<String, SkillError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_DESCRIPTION_BYTES || value.contains(char::is_control) {
        Err(SkillError::InvalidDescription)
    } else {
        Ok(value.to_owned())
    }
}

fn validate_instructions(value: &str) -> Result<String, SkillError> {
    let value = value.trim();
    let control = value
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'));
    if value.is_empty() || value.len() > MAX_INSTRUCTIONS_BYTES || control {
        Err(SkillError::InvalidInstructions)
    } else {
        Ok(value.to_owned())
    }
}

#[derive(Error)]
pub(crate) enum SkillError {
    #[error("skill database operation failed")]
    Database(#[from] sea_orm::DbErr),
    #[error("skill operation requires an active user")]
    Forbidden,
    #[error("skill was not found")]
    NotFound,
    #[error("skill revision was not found")]
    RevisionNotFound,
    #[error("skill names use 1 to {MAX_NAME_BYTES} lowercase letters, digits, and inner hyphens")]
    InvalidName,
    #[error("skill description must be one line of 1 to {MAX_DESCRIPTION_BYTES} UTF-8 bytes")]
    InvalidDescription,
    #[error("skill instructions must contain 1 to {MAX_INSTRUCTIONS_BYTES} UTF-8 bytes")]
    InvalidInstructions,
    #[error("skill idempotency key is invalid")]
    InvalidIdempotencyKey,
    #[error("at most {MAX_SKILLS_PER_USER} skills are allowed")]
    Limit,
    #[error("skill revision changed (expected {expected}, found {actual})")]
    StaleRevision { expected: u64, actual: u64 },
    #[error("that revision is already the current one")]
    AlreadyCurrent,
    #[error("stored skill field is invalid: {0}")]
    InvalidStoredValue(&'static str),
}

impl fmt::Debug for SkillError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Database(_) => "Database",
            Self::Forbidden => "Forbidden",
            Self::NotFound => "NotFound",
            Self::RevisionNotFound => "RevisionNotFound",
            Self::InvalidName => "InvalidName",
            Self::InvalidDescription => "InvalidDescription",
            Self::InvalidInstructions => "InvalidInstructions",
            Self::InvalidIdempotencyKey => "InvalidIdempotencyKey",
            Self::Limit => "Limit",
            Self::StaleRevision { .. } => "StaleRevision",
            Self::AlreadyCurrent => "AlreadyCurrent",
            Self::InvalidStoredValue(_) => "InvalidStoredValue",
        };
        formatter.debug_tuple("SkillError").field(&kind).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_index_lists_names_and_descriptions_only() {
        assert_eq!(prompt_index(&[]), None);
        let index = prompt_index(&[SkillSummary {
            name: "compare-listing".into(),
            revision: 3,
            description: "Compare a \"rental\" listing".into(),
        }])
        .unwrap();
        assert!(index.starts_with(&format!("{INDEX_INSTRUCTION}\n")));
        assert!(index.ends_with(
            r#"{"skills":[{"description":"Compare a \"rental\" listing","name":"compare-listing"}]}"#
        ));
    }

    #[test]
    fn names_are_normalized_slugs() {
        assert_eq!(
            validate_name("  Compare-Listing ").unwrap(),
            "compare-listing"
        );
        for invalid in ["", "-lead", "trail-", "has space", "émoji", &"a".repeat(65)] {
            assert!(validate_name(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn descriptions_are_one_line_and_instructions_allow_layout() {
        assert!(SkillDraft::new("a", 0, "two\nlines", "steps").is_err());
        assert!(SkillDraft::new("a", 0, "ok", "1. step\n\t- detail").is_ok());
        assert!(SkillDraft::new("a", 0, "ok", "bell\u{7}").is_err());
        assert!(SkillDraft::new("a", 0, "ok", &"x".repeat(MAX_INSTRUCTIONS_BYTES + 1)).is_err());
    }

    #[test]
    fn short_drafts_are_approved_in_full() {
        let draft = SkillDraft::new("compare-listing", 2, "Compare", "Read it.").unwrap();
        assert_eq!(
            draft.approval_summary(),
            "Replace skill revision 2 of \"compare-listing\".\nDescription: Compare\nInstructions:\nRead it."
        );
        assert_eq!(draft.approval_summary(), draft.review_text());
    }

    #[test]
    fn long_drafts_show_a_preview_that_fits_and_identifies_the_full_text() {
        // Two-byte characters check that the cut lands on a character boundary.
        let instructions = "é".repeat(MAX_INSTRUCTIONS_BYTES / 2);
        let draft = SkillDraft::new(
            &"a".repeat(MAX_NAME_BYTES),
            u64::MAX,
            &"d".repeat(MAX_DESCRIPTION_BYTES),
            &instructions,
        )
        .unwrap();

        let summary = draft.approval_summary();

        assert!(summary.len() <= MAX_APPROVAL_SUMMARY_BYTES);
        assert!(summary.contains(&"d".repeat(MAX_DESCRIPTION_BYTES)));
        assert!(summary.contains("éé…\n[Preview only: 12288 bytes in total, SHA-256 "));
        assert!(draft.review_text().ends_with(&instructions));
    }
}
