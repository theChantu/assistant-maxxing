//! `propose_companion_update`: the companion's only way to change its self. It may propose new
//! "about me" / "about you" text; the owner approves the exact text before it is saved. The name,
//! traits, and interests stay owner-only.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    CompanionError, MAX_ABOUT_ME_BYTES, MAX_ABOUT_YOU_BYTES, SaveOutcome, SelfFields, Source,
    store::CompanionStore,
};
use crate::{
    model::types::ToolDefinition,
    tools::{
        MAX_APPROVAL_SUMMARY_BYTES, Tool, ToolContext, ToolError, ToolFuture, ToolGroup,
        ToolPreparation, ToolPrepareFuture, ToolRequestContext, ToolRisk,
    },
};

pub(crate) fn tools(ctx: &crate::app_context::AppContext) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(ProposeCompanionUpdateTool(ctx.companions.clone()))]
}

pub(crate) struct ProposeCompanionUpdateTool(pub(crate) CompanionStore);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    #[serde(default)]
    about_me: Option<String>,
    #[serde(default)]
    about_you: Option<String>,
    /// Set by `prepare`; the model never sends it.
    #[serde(default)]
    expected_revision: Option<u64>,
}

impl Proposal {
    fn parse(arguments: &Value) -> Result<Self, ToolError> {
        let proposal: Self =
            serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
        let blank =
            |text: &Option<String>| text.as_ref().is_some_and(|text| text.trim().is_empty());
        if (proposal.about_me.is_none() && proposal.about_you.is_none())
            || blank(&proposal.about_me)
            || blank(&proposal.about_you)
        {
            return Err(ToolError::InvalidArguments);
        }
        Ok(proposal)
    }

    /// `current` with the proposed notes replacing the old ones, validated.
    fn apply(&self, current: &SelfFields) -> Result<SelfFields, ToolError> {
        let mut fields = current.clone();
        if let Some(text) = &self.about_me {
            fields.about_me = Some(text.clone());
        }
        if let Some(text) = &self.about_you {
            fields.about_you = Some(text.clone());
        }
        fields.validated().map_err(map_error)
    }
}

impl Tool for ProposeCompanionUpdateTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Companion
    }

    fn name(&self) -> &'static str {
        "propose_companion_update"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: "Propose new text for your \"about yourself\" or \"about the owner\" note when the owner shares something lasting about themself, or asks you to see yourself differently. Send the full replacement text, keeping what still holds. Never secrets. The owner approves the exact text.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "about_me": {
                        "type": "string",
                        "maxLength": MAX_ABOUT_ME_BYTES,
                        "description": "How you see yourself."
                    },
                    "about_you": {
                        "type": "string",
                        "maxLength": MAX_ABOUT_YOU_BYTES,
                        "description": "What you hold about the owner."
                    }
                },
                "minProperties": 1,
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        let proposal = Proposal::parse(arguments)?;
        proposal.apply(&SelfFields::default()).map(|_| ())
    }

    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    /// Binds the proposal to the current revision, so approving it later cannot overwrite a
    /// change made in the meantime.
    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let proposal = Proposal::parse(arguments)?;
            let current = self.0.current(context.user_id).await.map_err(map_error)?;
            let proposed = proposal.apply(&current.fields)?;
            if proposed == current.fields {
                return Ok(ToolPreparation::ImmediateResult(
                    json!({"status": "unchanged", "revision": current.revision}),
                ));
            }
            let changed = |before: &Option<String>, after: &Option<String>| {
                (before != after).then(|| after.clone()).flatten()
            };
            let about_me = changed(&current.fields.about_me, &proposed.about_me);
            let about_you = changed(&current.fields.about_you, &proposed.about_you);
            Ok(ToolPreparation::Bound {
                summary: approval_summary(&current.fields, &proposed),
                arguments: json!({
                    "about_me": about_me,
                    "about_you": about_you,
                    "expected_revision": current.revision,
                }),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let proposal: Proposal = serde_json::from_value(arguments.clone())
                .map_err(|_| ToolError::InvalidArguments)?;
            let expected = proposal
                .expected_revision
                .ok_or(ToolError::InvalidArguments)?;
            let current = self.0.current(context.user_id).await.map_err(map_error)?;
            if current.revision != expected {
                return Ok(json!({"error": "stale_revision"}));
            }
            let fields = proposal.apply(&current.fields)?;
            match self
                .0
                .save(
                    context.user_id,
                    fields,
                    expected,
                    Source::Companion,
                    Some(&context.idempotency_key),
                    context.now,
                )
                .await
            {
                Ok(SaveOutcome::Applied(saved) | SaveOutcome::Replayed(saved)) => {
                    Ok(json!({"status": "saved", "revision": saved.revision}))
                }
                Ok(SaveOutcome::IdempotencyConflict) => {
                    Ok(json!({"error": "idempotency_conflict"}))
                }
                Err(CompanionError::StaleRevision { .. }) => Ok(json!({"error": "stale_revision"})),
                Err(error) => Err(map_error(error)),
            }
        })
    }
}

/// Each changed note, before and after. When both versions don't fit, the old text is left out:
/// the owner approves the new text, and `/companion` still shows the old one.
fn approval_summary(before: &SelfFields, after: &SelfFields) -> String {
    let notes = [
        ("About yourself", &before.about_me, &after.about_me),
        ("About the owner", &before.about_you, &after.about_you),
    ];
    let render = |with_before: bool| {
        let mut text = "Update the companion's notes:".to_owned();
        for (label, old, new) in notes {
            if old == new {
                continue;
            }
            let new = new.as_deref().unwrap_or("(empty)");
            if with_before {
                let old = old.as_deref().unwrap_or("(empty)");
                text.push_str(&format!("\n\n{label}\nBefore: {old}\nAfter: {new}"));
            } else {
                text.push_str(&format!("\n\n{label}\nNew text: {new}"));
            }
        }
        text
    };
    let full = render(true);
    if full.len() <= MAX_APPROVAL_SUMMARY_BYTES {
        full
    } else {
        render(false)
    }
}

fn map_error(error: CompanionError) -> ToolError {
    match error {
        CompanionError::InvalidName
        | CompanionError::InvalidTraits
        | CompanionError::InvalidInterests
        | CompanionError::InvalidAboutMe
        | CompanionError::InvalidAboutYou
        | CompanionError::InvalidIdempotencyKey => ToolError::InvalidArguments,
        _ => ToolError::Execution,
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::{
        companion::store::tests::{now, test_store},
        identity::UserId,
        transport::test_delivery_target,
    };

    fn request(user_id: UserId) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: chrono_tz::UTC,
            now: now(),
            source: None,
        }
    }

    fn context(user_id: UserId, key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::UTC,
            now: Utc::now(),
            idempotency_key: key.into(),
            source: None,
            user_web_urls: Default::default(),
        }
    }

    async fn bind(tool: &ProposeCompanionUpdateTool, user: UserId, arguments: &Value) -> Value {
        match tool.prepare(request(user), arguments).await.unwrap() {
            ToolPreparation::Bound { arguments, summary } => {
                assert!(!summary.is_empty());
                arguments
            }
            other => panic!("expected a bound proposal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_proposal_shows_old_and_new_text_and_saves_only_when_executed() {
        let (_directory, _pool, store, user) = test_store().await;
        store
            .save(
                user,
                SelfFields {
                    name: Some("Juno".into()),
                    about_you: Some("Likes tea.".into()),
                    ..SelfFields::default()
                },
                0,
                Source::Owner,
                None,
                now(),
            )
            .await
            .unwrap();
        let tool = ProposeCompanionUpdateTool(store.clone());
        let proposal = json!({"about_you": "Likes tea. Training for a marathon in May."});

        let ToolPreparation::Bound { arguments, summary } =
            tool.prepare(request(user), &proposal).await.unwrap()
        else {
            panic!("expected a bound proposal");
        };
        assert_eq!(
            summary,
            "Update the companion's notes:\n\nAbout the owner\nBefore: Likes tea.\n\
             After: Likes tea. Training for a marathon in May."
        );
        assert_eq!(arguments["expected_revision"], 1);
        assert_eq!(arguments["about_me"], Value::Null);
        assert_eq!(
            store.current(user).await.unwrap().revision,
            1,
            "nothing is saved before approval"
        );

        let result = tool
            .execute(context(user, "approved-1"), &arguments)
            .await
            .unwrap();
        assert_eq!(result, json!({"status": "saved", "revision": 2}));
        let latest = store.revision(user, 2).await.unwrap();
        assert_eq!(latest.source, Source::Companion);
        assert_eq!(latest.fields.name.as_deref(), Some("Juno"));
        assert_eq!(
            latest.fields.about_you.as_deref(),
            Some("Likes tea. Training for a marathon in May.")
        );

        assert_eq!(
            tool.prepare(request(user), &proposal).await.unwrap(),
            ToolPreparation::ImmediateResult(json!({"status": "unchanged", "revision": 2}))
        );
    }

    #[tokio::test]
    async fn an_approval_after_another_change_is_stale() {
        let (_directory, _pool, store, user) = test_store().await;
        let tool = ProposeCompanionUpdateTool(store.clone());
        let arguments = bind(&tool, user, &json!({"about_me": "I like slow mornings."})).await;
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
        assert_eq!(
            tool.execute(context(user, "late"), &arguments)
                .await
                .unwrap(),
            json!({"error": "stale_revision"})
        );
        assert_eq!(store.current(user).await.unwrap().revision, 1);
    }

    #[tokio::test]
    async fn proposals_need_text_for_a_note_and_nothing_else() {
        let (_directory, _pool, store, _user) = test_store().await;
        let tool = ProposeCompanionUpdateTool(store);
        assert_eq!(tool.routine_access(), crate::tools::RoutineAccess::Never);
        assert!(tool.risk().requires_approval());
        assert!(tool.validate(&json!({"about_me": "Curious."})).is_ok());
        for invalid in [
            json!({}),
            json!({"about_you": "  "}),
            json!({"name": "Vega"}),
            json!({"about_you": "x".repeat(MAX_ABOUT_YOU_BYTES + 1)}),
        ] {
            assert_eq!(
                tool.validate(&invalid),
                Err(ToolError::InvalidArguments),
                "{invalid}"
            );
        }
    }

    #[test]
    fn a_long_proposal_leaves_out_the_old_text_to_fit_the_approval_card() {
        let before = SelfFields {
            about_me: Some("m".repeat(MAX_ABOUT_ME_BYTES)),
            about_you: Some("y".repeat(MAX_ABOUT_YOU_BYTES)),
            ..SelfFields::default()
        };
        let after = SelfFields {
            about_me: Some("n".repeat(MAX_ABOUT_ME_BYTES)),
            about_you: Some("z".repeat(MAX_ABOUT_YOU_BYTES)),
            ..SelfFields::default()
        };
        let summary = approval_summary(&before, &after);
        assert!(summary.len() <= MAX_APPROVAL_SUMMARY_BYTES);
        assert!(summary.contains(&"z".repeat(MAX_ABOUT_YOU_BYTES)));
        assert!(!summary.contains("Before:"));
    }
}
