//! One line asking the model to be gentle when the owner's week has been hard. Mood entries and
//! notes never reach the model; only this fixed line does, decided by [`super::hard_week`].

use super::{WEEK, hard_week, store::MoodStore};
use crate::conversation::sections::{ContextSection, SectionFuture, TurnInfo};

pub(crate) const HINT: &str = "The owner's week has been hard. Be gentle and patient; don't mention their mood unless they bring it up.";

pub(crate) struct MoodHint(pub(crate) MoodStore);

impl ContextSection for MoodHint {
    fn render<'a>(&'a self, turn: &'a TurnInfo<'a>) -> SectionFuture<'a> {
        Box::pin(async move {
            let entries = self.0.since(turn.user_id, turn.now - WEEK).await?;
            Ok(hard_week(&entries, turn.now).then(|| HINT.to_owned()))
        })
    }

    fn volatile(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::{
        identity::UserId,
        mood::{
            MoodLevel,
            store::tests::{log, now, test_store},
        },
    };

    fn turn(user_id: UserId) -> TurnInfo<'static> {
        TurnInfo {
            user_id,
            now: now(),
            tools_available: false,
            project: None,
        }
    }

    #[tokio::test]
    async fn the_hint_appears_only_in_a_hard_week_and_carries_no_notes() {
        let (_directory, _pool, store, owner, _other) = test_store().await;
        let section = MoodHint(store.clone());
        log(&store, owner, MoodLevel::Rough, now() - TimeDelta::days(1)).await;
        assert_eq!(
            section.render(&turn(owner)).await.unwrap(),
            None,
            "one bad day"
        );
        log(&store, owner, MoodLevel::Low, now() - TimeDelta::days(2)).await;
        let hint = section.render(&turn(owner)).await.unwrap().unwrap();
        assert_eq!(hint, HINT);
        assert!(!hint.contains("a note") && !hint.contains("low"));
    }
}
