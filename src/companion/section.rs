//! Puts the companion's self in front of every turn, with or without tools. The empty self adds
//! nothing.

use super::store::CompanionStore;
use crate::conversation::sections::{ContextSection, SectionFuture, TurnInfo};

pub(crate) struct SelfSection(pub(crate) CompanionStore);

impl ContextSection for SelfSection {
    fn render<'a>(&'a self, turn: &'a TurnInfo<'a>) -> SectionFuture<'a> {
        Box::pin(async move { Ok(self.0.current(turn.user_id).await?.fields.prompt()) })
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::companion::{
        SelfFields, Source,
        store::tests::{now, test_store},
    };

    #[tokio::test]
    async fn renders_the_current_self_and_nothing_when_empty() {
        let (_directory, _pool, store, user) = test_store().await;
        let section = SelfSection(store.clone());
        let turn = TurnInfo {
            user_id: user,
            now: Utc::now(),
            tools_available: false,
            project: None,
        };
        assert_eq!(section.render(&turn).await.unwrap(), None);

        store
            .save(
                user,
                SelfFields {
                    name: Some("Juno".into()),
                    ..SelfFields::default()
                },
                0,
                Source::Owner,
                None,
                now(),
            )
            .await
            .unwrap();
        let text = section.render(&turn).await.unwrap().unwrap();
        assert!(text.contains(r#""your_name":"Juno""#), "{text}");
    }
}
