//! Chat tools for moments: find them again, and propose saving one for the owner to approve.

use std::sync::Arc;

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    AddMomentOutcome, MAX_TEXT_BYTES, Moment, MomentError, NewMoment, Recall, Source, parse_date,
    store::MomentStore, validate_text,
};
use crate::{
    model::types::ToolDefinition,
    tools::{
        Tool, ToolContext, ToolError, ToolFuture, ToolGroup, ToolPreparation, ToolPrepareFuture,
        ToolRequestContext, ToolRisk,
    },
};

/// The most moments one recall returns.
const MAX_RECALLED: u64 = 10;

pub(crate) fn tools(ctx: &crate::app_context::AppContext) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(RecallMomentsTool(ctx.moments.clone())),
        Arc::new(SaveMomentTool(ctx.moments.clone())),
    ]
}

fn moment_json(moment: &Moment) -> Value {
    json!({"date": moment.happened_on.to_string(), "text": moment.text})
}

fn date_argument(value: Option<&str>) -> Result<Option<NaiveDate>, ToolError> {
    value
        .map(|value| parse_date(value).ok_or(ToolError::InvalidArguments))
        .transpose()
}

pub(crate) struct RecallMomentsTool(pub(crate) MomentStore);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecallArguments {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
}

fn parse_recall(arguments: &Value) -> Result<Recall, ToolError> {
    let arguments: RecallArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let query = arguments
        .query
        .map(|query| query.trim().to_owned())
        .filter(|query| !query.is_empty());
    let recall = Recall {
        query,
        from: date_argument(arguments.from.as_deref())?,
        to: date_argument(arguments.to.as_deref())?,
    };
    if recall == Recall::default() {
        return Err(ToolError::InvalidArguments);
    }
    Ok(recall)
}

impl Tool for RecallMomentsTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Companion
    }

    fn name(&self) -> &'static str {
        "recall_moments"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: "Find moments you and the owner saved, such as a trip or a talk, by words, by date, or both. Use it when the owner refers back to something that happened, and say when it was.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Words from the moment, such as \"hike Sam\"."},
                    "from": {"type": "string", "description": "Earliest date, YYYY-MM-DD."},
                    "to": {"type": "string", "description": "Latest date, YYYY-MM-DD."}
                },
                "minProperties": 1,
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_recall(arguments).map(|_| ())
    }

    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let recall = parse_recall(arguments)?;
            let moments = self
                .0
                .recall(context.user_id, &recall, MAX_RECALLED)
                .await
                .map_err(|_| ToolError::Execution)?;
            Ok(json!({"moments": moments.iter().map(moment_json).collect::<Vec<_>>()}))
        })
    }
}

pub(crate) struct SaveMomentTool(pub(crate) MomentStore);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveArguments {
    text: String,
    date: String,
}

fn parse_save(arguments: &Value) -> Result<(String, NaiveDate), ToolError> {
    let arguments: SaveArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let text = validate_text(&arguments.text).map_err(|_| ToolError::InvalidArguments)?;
    let date = parse_date(&arguments.date).ok_or(ToolError::InvalidArguments)?;
    Ok((text, date))
}

/// What the owner approves: the exact text and its date.
fn save_summary(text: &str, date: NaiveDate) -> String {
    format!("Remember this moment?\n{date}: {text}")
}

impl Tool for SaveMomentTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Companion
    }

    fn name(&self) -> &'static str {
        "save_moment"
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
            description: "Offer to remember a moment the owner shared that is worth recalling later: an outing, a milestone, a good talk. One line in the owner's words, on the day it happened; call current_time first for relative dates. Not for tasks or facts about the owner. The owner approves it.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {"type": "string", "minLength": 1, "maxLength": MAX_TEXT_BYTES, "description": "What happened, in one line."},
                    "date": {"type": "string", "description": "The day it happened, YYYY-MM-DD."}
                },
                "required": ["text", "date"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_save(arguments).map(|_| ())
    }

    fn approval_summary(&self, arguments: &Value) -> Result<String, ToolError> {
        let (text, date) = parse_save(arguments)?;
        Ok(save_summary(&text, date))
    }

    /// A moment can't be in the future; that is a follow-up or a reminder instead.
    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let (text, date) = parse_save(arguments)?;
            if date > context.now.with_timezone(&context.timezone).date_naive() {
                return Ok(ToolPreparation::ImmediateResult(
                    json!({"error": {"code": "moment_in_future"}}),
                ));
            }
            Ok(ToolPreparation::Ready {
                approval_summary: Some(save_summary(&text, date)),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let (text, date) = parse_save(arguments)?;
            let request = NewMoment::new(
                context.user_id,
                date,
                &text,
                Source::Companion,
                &context.idempotency_key,
                context.now,
            )
            .map_err(|_| ToolError::InvalidArguments)?;
            match self.0.add(&request).await {
                Ok(AddMomentOutcome::Created(moment) | AddMomentOutcome::Existing(moment)) => {
                    Ok(json!({"status": "saved", "moment": moment_json(&moment)}))
                }
                Ok(AddMomentOutcome::IdempotencyConflict) => {
                    Ok(json!({"error": {"code": "idempotency_conflict"}}))
                }
                Err(MomentError::Limit) => Ok(json!({"error": {"code": "moment_limit"}})),
                Err(_) => Err(ToolError::Execution),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        identity::UserId,
        moment::store::tests::{add, now, test_store},
        tools::RoutineAccess,
        transport::test_delivery_target,
    };

    fn context(user_id: UserId, key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::UTC,
            now: now(),
            idempotency_key: key.into(),
            source: None,
            user_web_urls: Default::default(),
        }
    }

    fn request(user_id: UserId) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: chrono_tz::UTC,
            now: now(),
            source: None,
        }
    }

    #[tokio::test]
    async fn recalling_returns_dates_and_reads_only_the_owner_s_moments() {
        let (_directory, _pool, store, owner, other) = test_store().await;
        add(&store, owner, "2026-11-15", "Hiked Mount Tam with Sam").await;
        add(&store, other, "2026-11-16", "Hiked alone").await;
        let tool = RecallMomentsTool(store);
        assert_eq!(tool.risk(), ToolRisk::ReadOnly);
        assert!(matches!(tool.routine_access(), RoutineAccess::Never));
        let arguments = json!({"query": "the hike with Sam"});
        let result = tool.execute(context(owner, "k"), &arguments).await.unwrap();
        assert_eq!(
            result,
            json!({"moments": [{"date": "2026-11-15", "text": "Hiked Mount Tam with Sam"}]})
        );
        assert!(tool.validate(&json!({})).is_err());
        assert!(tool.validate(&json!({"from": "last week"})).is_err());
    }

    #[tokio::test]
    async fn saving_needs_approval_of_the_exact_text_and_never_a_future_date() {
        let (_directory, _pool, store, owner, _other) = test_store().await;
        let tool = SaveMomentTool(store.clone());
        assert!(tool.risk().requires_approval());
        assert!(matches!(tool.routine_access(), RoutineAccess::Never));
        let arguments = json!({"text": "Hiked Mount Tam with Sam", "date": "2026-11-15"});
        assert_eq!(
            tool.prepare(request(owner), &arguments).await.unwrap(),
            ToolPreparation::Ready {
                approval_summary: Some(
                    "Remember this moment?\n2026-11-15: Hiked Mount Tam with Sam".into()
                )
            }
        );
        let future = json!({"text": "Trip", "date": "2026-12-25"});
        assert!(matches!(
            tool.prepare(request(owner), &future).await.unwrap(),
            ToolPreparation::ImmediateResult(_)
        ));

        tool.execute(context(owner, "key"), &arguments)
            .await
            .unwrap();
        tool.execute(context(owner, "key"), &arguments)
            .await
            .unwrap();
        let saved = store.list(owner).await.unwrap();
        assert_eq!(saved.len(), 1, "a replay saves nothing new");
        assert_eq!(saved[0].source, Source::Companion);
    }
}
