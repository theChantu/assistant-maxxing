//! `log_mood`: the companion proposes a mood entry after the owner says how they feel, and the
//! owner approves it. There is deliberately no tool to read mood back.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    LogMoodOutcome, MAX_NOTE_BYTES, MoodError, MoodLevel, NewMoodEntry, Source, validate_note,
};
use crate::{
    model::types::ToolDefinition,
    tools::{Tool, ToolContext, ToolError, ToolFuture, ToolGroup, ToolRisk},
};

pub(crate) fn tools(ctx: &crate::app_context::AppContext) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(LogMoodTool(ctx.moods.clone()))]
}

pub(crate) struct LogMoodTool(pub(crate) super::store::MoodStore);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    level: String,
    #[serde(default)]
    note: Option<String>,
}

fn parse(arguments: &Value) -> Result<(MoodLevel, Option<String>), ToolError> {
    let arguments: Arguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let level = arguments
        .level
        .parse()
        .map_err(|_| ToolError::InvalidArguments)?;
    let note = arguments
        .note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty())
        .map(validate_note)
        .transpose()
        .map_err(|_| ToolError::InvalidArguments)?;
    Ok((level, note))
}

impl Tool for LogMoodTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Companion
    }

    fn name(&self) -> &'static str {
        "log_mood"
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
            description: "Offer to note how the owner is feeling today, only after they tell you, such as \"rough day\" or \"feeling great\". Never ask them for it, and don't offer twice in a conversation. It stays private and only makes you gentler. The owner approves it.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "level": {"type": "string", "enum": MoodLevel::ALL.map(MoodLevel::as_str)},
                    "note": {"type": "string", "maxLength": MAX_NOTE_BYTES, "description": "A few words in the owner's terms, optional."}
                },
                "required": ["level"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse(arguments).map(|_| ())
    }

    fn approval_summary(&self, arguments: &Value) -> Result<String, ToolError> {
        let (level, note) = parse(arguments)?;
        Ok(match note {
            Some(note) => format!("Note your mood today as {}: {note}", level.as_str()),
            None => format!("Note your mood today as {}", level.as_str()),
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let (level, note) = parse(arguments)?;
            let request = NewMoodEntry::new(
                context.user_id,
                level,
                note.as_deref(),
                context.timezone,
                Source::Companion,
                &context.idempotency_key,
                context.now,
            )
            .map_err(|_| ToolError::InvalidArguments)?;
            match self.0.log(&request).await {
                Ok(LogMoodOutcome::Created(_) | LogMoodOutcome::Existing(_)) => {
                    Ok(json!({"status": "logged"}))
                }
                Ok(LogMoodOutcome::IdempotencyConflict) => {
                    Ok(json!({"error": {"code": "idempotency_conflict"}}))
                }
                Err(MoodError::DailyLimit) => Ok(json!({"error": {"code": "daily_limit"}})),
                Err(_) => Err(ToolError::Execution),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;
    use crate::{
        mood::store::tests::{now, test_store},
        tools::RoutineAccess,
        transport::test_delivery_target,
    };

    #[tokio::test]
    async fn logging_needs_approval_of_the_exact_level_and_note() {
        let (_directory, _pool, store, owner, _other) = test_store().await;
        let tool = LogMoodTool(store.clone());
        assert!(tool.risk().requires_approval());
        assert!(matches!(tool.routine_access(), RoutineAccess::Never));
        let arguments = json!({"level": "rough", "note": "long day at work"});
        assert_eq!(
            tool.approval_summary(&arguments).unwrap(),
            "Note your mood today as rough: long day at work"
        );
        assert!(tool.validate(&json!({"level": "meh"})).is_err());

        let context = ToolContext {
            user_id: owner,
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::UTC,
            now: now(),
            idempotency_key: "key".into(),
            source: None,
            user_web_urls: Default::default(),
        };
        tool.execute(context, &arguments).await.unwrap();
        let logged = store
            .since(owner, now() - TimeDelta::days(1))
            .await
            .unwrap();
        assert_eq!(logged[0].source, Source::Companion);
        assert_eq!(logged[0].note.as_deref(), Some("long day at work"));
    }
}
