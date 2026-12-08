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
}

/// The persona prompt followed by every non-empty section, in order, separated by blank lines.
pub(crate) async fn compose(
    base: String,
    sections: &[std::sync::Arc<dyn ContextSection>],
    turn: &TurnInfo<'_>,
) -> Result<String, ConversationError> {
    let mut prompt = base;
    for section in sections {
        if let Some(text) = section.render(turn).await? {
            prompt.push_str("\n\n");
            prompt.push_str(&text);
        }
    }
    Ok(prompt)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    struct Fixed(Option<&'static str>);

    impl ContextSection for Fixed {
        fn render<'a>(&'a self, _turn: &'a TurnInfo<'a>) -> SectionFuture<'a> {
            Box::pin(async move { Ok(self.0.map(str::to_owned)) })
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
            Arc::new(Fixed(Some("first"))),
            Arc::new(Fixed(None)),
            Arc::new(Fixed(Some("second"))),
        ];
        assert_eq!(
            compose("persona".into(), &sections, &turn).await.unwrap(),
            "persona\n\nfirst\n\nsecond"
        );
        assert_eq!(
            compose("persona".into(), &[], &turn).await.unwrap(),
            "persona"
        );
    }
}
