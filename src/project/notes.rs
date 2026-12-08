//! Project notes: owner-approved records of a project's decisions, suggestions, disagreements,
//! and open questions. Each note cites the message it came from. Notes are never edited; a later
//! decision settles an earlier note, and every status is derived from the notes that still
//! exist, so deleting a source conversation also withdraws what it established.

use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};

use super::{Project, ProjectError};
use crate::todo::TodoPriority;

pub(crate) const MAX_NOTE_BYTES: usize = 500;
pub(crate) const MAX_NOTES_PER_PROJECT: u64 = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoteKind {
    Decision,
    Suggestion,
    Disagreement,
    OpenQuestion,
}

impl NoteKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Suggestion => "suggestion",
            Self::Disagreement => "disagreement",
            Self::OpenQuestion => "open_question",
        }
    }

    /// How the owner reads the kind, such as "open question".
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Suggestion => "suggestion",
            Self::Disagreement => "disagreement",
            Self::OpenQuestion => "open question",
        }
    }
}

impl FromStr for NoteKind {
    type Err = ProjectError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "decision" => Ok(Self::Decision),
            "suggestion" => Ok(Self::Suggestion),
            "disagreement" => Ok(Self::Disagreement),
            "open_question" => Ok(Self::OpenQuestion),
            _ => Err(ProjectError::InvalidNote),
        }
    }
}

/// What a decision does to the earlier note it settles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settlement {
    Superseded,
    Accepted,
    Rejected,
    Resolved,
}

impl Settlement {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Superseded => "superseded",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Resolved => "resolved",
        }
    }

    /// A decision replaces a decision, accepts or rejects a suggestion, and resolves a
    /// disagreement or an open question.
    pub(crate) const fn applies_to(self, settled: NoteKind) -> bool {
        matches!(
            (settled, self),
            (NoteKind::Decision, Self::Superseded)
                | (NoteKind::Suggestion, Self::Accepted | Self::Rejected)
                | (
                    NoteKind::Disagreement | NoteKind::OpenQuestion,
                    Self::Resolved
                )
        )
    }

    /// The verb on an approval card, such as "Replaces".
    pub(crate) const fn verb(self) -> &'static str {
        match self {
            Self::Superseded => "Replaces",
            Self::Accepted => "Accepts",
            Self::Rejected => "Rejects",
            Self::Resolved => "Resolves",
        }
    }
}

impl FromStr for Settlement {
    type Err = ProjectError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "superseded" => Ok(Self::Superseded),
            "accepted" => Ok(Self::Accepted),
            "rejected" => Ok(Self::Rejected),
            "resolved" => Ok(Self::Resolved),
            _ => Err(ProjectError::InvalidNote),
        }
    }
}

/// A note's current standing, derived from the notes that settle it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoteStatus {
    /// A decision nothing has replaced.
    Current,
    /// A suggestion, disagreement, or question nothing has settled.
    Open,
    Settled(Settlement),
}

impl NoteStatus {
    pub(crate) const fn derive(kind: NoteKind, settled_as: Option<Settlement>) -> Self {
        match (settled_as, kind) {
            (Some(settlement), _) => Self::Settled(settlement),
            (None, NoteKind::Decision) => Self::Current,
            (None, _) => Self::Open,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Open => "open",
            Self::Settled(settlement) => settlement.as_str(),
        }
    }
}

/// A link between a settling decision and the note it settles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoteLink {
    pub(crate) note_id: String,
    pub(crate) settlement: Settlement,
    pub(crate) at: DateTime<Utc>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProjectNote {
    pub(crate) id: String,
    pub(crate) kind: NoteKind,
    pub(crate) content: String,
    pub(crate) source_conversation_id: String,
    pub(crate) source_message_id: String,
    /// "user" or "assistant".
    pub(crate) source_role: String,
    pub(crate) created_at: DateTime<Utc>,
    /// The earlier note this decision settles, while that note still exists.
    pub(crate) settles: Option<NoteLink>,
    /// The decision that settles this note, while that decision still exists.
    pub(crate) settled_by: Option<NoteLink>,
}

impl ProjectNote {
    pub(crate) fn status(&self) -> NoteStatus {
        NoteStatus::derive(
            self.kind,
            self.settled_by.as_ref().map(|link| link.settlement),
        )
    }
}

impl fmt::Debug for ProjectNote {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProjectNote")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("content", &"[REDACTED]")
            .field("source_message_id", &self.source_message_id)
            .field("status", &self.status())
            .finish()
    }
}

/// A note proposed for approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewProjectNote {
    pub(crate) kind: NoteKind,
    pub(crate) content: String,
    pub(crate) source_message_id: String,
    pub(crate) settles: Option<(String, Settlement)>,
}

impl NewProjectNote {
    /// Checks the note's own fields: bounded non-blank text, and only a decision settling
    /// another note.
    pub(crate) fn validate(&self) -> Result<(), ProjectError> {
        let content = self.content.trim();
        if content.is_empty()
            || content.len() > MAX_NOTE_BYTES
            || content.contains('\0')
            || uuid::Uuid::parse_str(&self.source_message_id).is_err()
        {
            return Err(ProjectError::InvalidNote);
        }
        match &self.settles {
            Some(_) if self.kind != NoteKind::Decision => Err(ProjectError::InvalidSettlement),
            Some((id, _)) if uuid::Uuid::parse_str(id).is_err() => Err(ProjectError::NoteNotFound),
            _ => Ok(()),
        }
    }
}

/// Where a note's source message is, and whether its conversation already belongs to a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoteSource {
    pub(crate) conversation_id: String,
    pub(crate) role: String,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) excerpt: String,
    pub(crate) attached_project: Option<super::ProjectId>,
}

/// Part of a list, with how many items there are in total.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bounded<T> {
    pub(crate) items: Vec<T>,
    pub(crate) total: usize,
}

impl<T> Bounded<T> {
    pub(crate) fn take(mut items: Vec<T>, limit: usize) -> Self {
        let total = items.len();
        items.truncate(limit);
        Self { items, total }
    }
}

/// An open todo as its record states it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CatchUpTodo {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) priority: Option<TodoPriority>,
    pub(crate) due_at: Option<DateTime<Utc>>,
    pub(crate) overdue: bool,
}

/// "Where did we leave off?": a project's standing decisions, what is still open, what was
/// recently settled, and its open todos.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProjectCatchUp {
    pub(crate) project: Project,
    /// Decisions nothing has replaced, newest first.
    pub(crate) decisions: Bounded<ProjectNote>,
    /// Suggestions, disagreements, and questions nothing has settled, newest first.
    pub(crate) open: Bounded<ProjectNote>,
    /// Settled notes, most recently settled first.
    pub(crate) settled: Bounded<ProjectNote>,
    pub(crate) todos: Bounded<CatchUpTodo>,
    /// The latest message in the project's attached conversations.
    pub(crate) latest_exchange_at: Option<DateTime<Utc>>,
}

pub(crate) const CATCH_UP_DECISIONS: usize = 15;
pub(crate) const CATCH_UP_OPEN: usize = 15;
pub(crate) const CATCH_UP_SETTLED: usize = 10;
pub(crate) const CATCH_UP_TODOS: usize = 15;

/// Groups a project's notes for a catch-up.
pub(crate) fn group_notes(
    notes: Vec<ProjectNote>,
) -> (
    Bounded<ProjectNote>,
    Bounded<ProjectNote>,
    Bounded<ProjectNote>,
) {
    let mut decisions = Vec::new();
    let mut open = Vec::new();
    let mut settled = Vec::new();
    // Notes arrive in the order they were recorded. Walking them newest-first and sorting stably
    // keeps notes recorded in the same second in their real order, rather than by random ID.
    for note in notes.into_iter().rev() {
        match note.status() {
            NoteStatus::Current => decisions.push(note),
            NoteStatus::Open => open.push(note),
            NoteStatus::Settled(_) => settled.push(note),
        }
    }
    let newest = |left: &ProjectNote, right: &ProjectNote| right.created_at.cmp(&left.created_at);
    decisions.sort_by(newest);
    open.sort_by(newest);
    settled.sort_by(|left, right| {
        let at = |note: &ProjectNote| note.settled_by.as_ref().map(|link| link.at);
        at(right).cmp(&at(left)).then_with(|| newest(left, right))
    });
    (
        Bounded::take(decisions, CATCH_UP_DECISIONS),
        Bounded::take(open, CATCH_UP_OPEN),
        Bounded::take(settled, CATCH_UP_SETTLED),
    )
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn note(id: &str, kind: NoteKind, minute: u32, settled_by: Option<Settlement>) -> ProjectNote {
        let at = Utc.with_ymd_and_hms(2026, 8, 5, 12, minute, 0).unwrap();
        ProjectNote {
            id: id.to_owned(),
            kind,
            content: id.to_owned(),
            source_conversation_id: "c".to_owned(),
            source_message_id: "m".to_owned(),
            source_role: "user".to_owned(),
            created_at: at,
            settles: None,
            settled_by: settled_by.map(|settlement| NoteLink {
                note_id: "later".to_owned(),
                settlement,
                at: at + chrono::TimeDelta::minutes(30),
            }),
        }
    }

    #[test]
    fn only_matching_settlements_apply() {
        use NoteKind::*;
        use Settlement::*;
        assert!(Superseded.applies_to(Decision));
        assert!(Accepted.applies_to(Suggestion) && Rejected.applies_to(Suggestion));
        assert!(Resolved.applies_to(OpenQuestion) && Resolved.applies_to(Disagreement));
        assert!(!Superseded.applies_to(Suggestion));
        assert!(!Rejected.applies_to(Decision));
        assert!(!Resolved.applies_to(Decision));
        assert!(!Accepted.applies_to(OpenQuestion));
    }

    #[test]
    fn statuses_come_from_the_notes_that_still_settle_them() {
        assert_eq!(
            note("d", NoteKind::Decision, 0, None).status(),
            NoteStatus::Current
        );
        assert_eq!(
            note("q", NoteKind::OpenQuestion, 0, None).status(),
            NoteStatus::Open
        );
        assert_eq!(
            note("s", NoteKind::Suggestion, 0, Some(Settlement::Rejected)).status(),
            NoteStatus::Settled(Settlement::Rejected)
        );

        let (decisions, open, settled) = group_notes(vec![
            note(
                "old decision",
                NoteKind::Decision,
                0,
                Some(Settlement::Superseded),
            ),
            note("new decision", NoteKind::Decision, 5, None),
            note("newest decision", NoteKind::Decision, 9, None),
            note("question", NoteKind::OpenQuestion, 1, None),
            note(
                "suggestion",
                NoteKind::Suggestion,
                2,
                Some(Settlement::Rejected),
            ),
        ]);
        fn ids(bounded: &Bounded<ProjectNote>) -> Vec<&str> {
            bounded.items.iter().map(|note| note.id.as_str()).collect()
        }
        assert_eq!(ids(&decisions), ["newest decision", "new decision"]);
        assert_eq!(ids(&open), ["question"]);
        // The suggestion was settled later (minute 32) than the old decision (minute 30).
        assert_eq!(ids(&settled), ["suggestion", "old decision"]);
    }

    #[test]
    fn a_list_reports_its_total_when_shortened() {
        let bounded = Bounded::take((0..21).collect::<Vec<_>>(), 20);
        assert_eq!((bounded.items.len(), bounded.total), (20, 21));
    }

    #[test]
    fn a_new_note_is_bounded_and_only_decisions_settle() {
        let valid = NewProjectNote {
            kind: NoteKind::Decision,
            content: "Shortlist is Elm and Maple.".to_owned(),
            source_message_id: uuid::Uuid::new_v4().to_string(),
            settles: Some((uuid::Uuid::new_v4().to_string(), Settlement::Superseded)),
        };
        assert!(valid.validate().is_ok());
        let mut blank = valid.clone();
        blank.content = "  ".to_owned();
        assert!(matches!(blank.validate(), Err(ProjectError::InvalidNote)));
        let mut long = valid.clone();
        long.content = "x".repeat(MAX_NOTE_BYTES + 1);
        assert!(matches!(long.validate(), Err(ProjectError::InvalidNote)));
        let mut suggestion = valid;
        suggestion.kind = NoteKind::Suggestion;
        assert!(matches!(
            suggestion.validate(),
            Err(ProjectError::InvalidSettlement)
        ));
    }
}
