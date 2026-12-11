//! Context sections: what the model sees after the persona prompt. Each feature that wants the
//! model to know something every turn (the conversation's project, recent check-ins, the skill
//! index) supplies one section, so the conversation service never has to know about the feature.

use std::{future::Future, pin::Pin};

use chrono::{DateTime, Utc};

use super::ConversationError;
use crate::{identity::UserId, project::ProjectId};

/// What a section may use to decide what to show for this turn.
pub(crate) struct TurnInfo<'a> {
    pub(crate) user_id: UserId,
    pub(crate) now: DateTime<Utc>,
    /// Whether the model can call tools this turn. Sections that only make sense alongside tools
    /// show nothing otherwise.
    pub(crate) tools_available: bool,
    /// The project the conversation belongs to, as `(id, name)`.
    pub(crate) project: Option<&'a (ProjectId, String)>,
}

pub(crate) type SectionFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<String>, ConversationError>> + Send + 'a>>;

pub(crate) trait ContextSection: Send + Sync {
    /// The section's text for this turn, or `None` to add nothing. Owner data must be passed as
    /// JSON data, never as instructions.
    fn render<'a>(&'a self, turn: &'a TurnInfo<'a>) -> SectionFuture<'a>;

    /// Whether the section changes from turn to turn on its own, such as a list of recent events.
    /// Such sections go after the history instead of in the system prompt, so a change doesn't
    /// invalidate the cached prompt prefix.
    fn volatile(&self) -> bool {
        false
    }
}

/// The system prompt, and the context that changes between turns, for one turn.
pub(crate) struct ComposedPrompt {
    pub(crate) system: String,
    pub(crate) current_context: Option<String>,
}

impl ComposedPrompt {
    /// A prompt with nothing that changes between turns.
    #[cfg(test)]
    pub(crate) fn system_only(system: impl Into<String>) -> Self {
        Self {
            system: system.into(),
            current_context: None,
        }
    }
}

/// The persona prompt followed by every non-empty stable section, and the non-empty volatile
/// sections apart, each in order and separated by blank lines.
pub(crate) async fn compose(
    base: String,
    sections: &[std::sync::Arc<dyn ContextSection>],
    turn: &TurnInfo<'_>,
) -> Result<ComposedPrompt, ConversationError> {
    let mut system = base;
    let mut current: Vec<String> = Vec::new();
    for section in sections {
        let Some(text) = section.render(turn).await? else {
            continue;
        };
        if section.volatile() {
            current.push(text);
        } else {
            system.push_str("\n\n");
            system.push_str(&text);
        }
    }
    Ok(ComposedPrompt {
        system,
        current_context: (!current.is_empty()).then(|| current.join("\n\n")),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    struct Fixed(Option<&'static str>, bool);

    impl ContextSection for Fixed {
        fn render<'a>(&'a self, _turn: &'a TurnInfo<'a>) -> SectionFuture<'a> {
            Box::pin(async move { Ok(self.0.map(str::to_owned)) })
        }

        fn volatile(&self) -> bool {
            self.1
        }
    }

    #[tokio::test]
    async fn sections_follow_the_persona_in_order_and_empty_ones_add_nothing() {
        let turn = TurnInfo {
            user_id: UserId::from_i64(1),
            now: Utc::now(),
            tools_available: true,
            project: None,
        };
        let sections: Vec<Arc<dyn ContextSection>> = vec![
            Arc::new(Fixed(Some("first"), false)),
            Arc::new(Fixed(Some("recent"), true)),
            Arc::new(Fixed(None, false)),
            Arc::new(Fixed(Some("second"), false)),
            Arc::new(Fixed(Some("latest"), true)),
        ];
        let composed = compose("persona".into(), &sections, &turn).await.unwrap();
        assert_eq!(composed.system, "persona\n\nfirst\n\nsecond");
        assert_eq!(
            composed.current_context.as_deref(),
            Some("recent\n\nlatest"),
            "sections that change on their own stay out of the system prompt"
        );
        let bare = compose("persona".into(), &[], &turn).await.unwrap();
        assert_eq!(bare.system, "persona");
        assert!(bare.current_context.is_none());
    }
}
