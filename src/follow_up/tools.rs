//! Chat tools for follow-ups: owner-approved check-ins after something that matters to them.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    follow_up::{
        CancelFollowUpOutcome, CreateFollowUpOutcome, FollowUp, FollowUpError, FollowUpId,
        FollowUpStatus, MAX_NOTE_BYTES, MAX_TOPIC_BYTES, NewFollowUp, store::FollowUpStore,
        validate_check_in_at,
    },
    identity::UserId,
    model::types::ToolDefinition,
    proactive::store::ProactiveStore,
};

use crate::reminder::tools::resolve_local_time;
use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolPreparation, ToolPrepareFuture,
    ToolRequestContext, ToolRisk,
};

/// How a follow-up's time is shown on cards and in lists, e.g. "Thu 10 Dec, 18:00".
pub(crate) fn local_label(at: DateTime<Utc>, timezone: Tz) -> String {
    at.with_timezone(&timezone)
        .format("%a %-d %b, %H:%M")
        .to_string()
}

#[derive(Clone)]
pub(crate) struct ScheduleFollowUpTool {
    pub(crate) store: FollowUpStore,
    pub(crate) proactive: ProactiveStore,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleArguments {
    topic: String,
    note: String,
    check_in_at_local: String,
    timezone: String,
    #[serde(default)]
    utc_offset: Option<String>,
}

fn parse_schedule(arguments: &Value) -> Result<ScheduleArguments, ToolError> {
    let arguments: ScheduleArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let topic = arguments.topic.trim();
    let note = arguments.note.trim();
    if topic.is_empty()
        || topic.len() > MAX_TOPIC_BYTES
        || topic.contains('\n')
        || note.is_empty()
        || note.len() > MAX_NOTE_BYTES
    {
        return Err(ToolError::InvalidArguments);
    }
    Ok(arguments)
}

impl ScheduleArguments {
    /// The check-in instant, or a result explaining why the local time can't be used.
    fn check_in_at(&self, timezone: Tz, now: DateTime<Utc>) -> Result<DateTime<Utc>, Value> {
        let check_in_at = resolve_local_time(
            &self.check_in_at_local,
            &self.timezone,
            self.utc_offset.as_deref(),
            timezone,
            now,
        )?;
        match validate_check_in_at(check_in_at, now) {
            Ok(()) => Ok(check_in_at),
            Err(FollowUpError::TooFar) => Err(error_result("follow_up_too_far")),
            Err(_) => Err(error_result("follow_up_too_soon")),
        }
    }
}

impl ScheduleFollowUpTool {
    async fn check_ins_enabled(&self, user_id: UserId) -> Result<bool, ToolError> {
        let settings = self
            .proactive
            .settings(user_id)
            .await
            .map_err(|_| ToolError::Execution)?;
        Ok(settings.enabled && settings.delivery_target.is_some())
    }
}

impl Tool for ScheduleFollowUpTool {
    fn name(&self) -> &'static str {
        "schedule_follow_up"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: concat!(
                "Offer to check in with the owner after something they mentioned that matters ",
                "to them, such as an interview, an exam, a difficult conversation, or seeing ",
                "family. Offer once per event, for a time shortly after it should be over, and ",
                "only when asking would feel caring rather than intrusive; never for routine ",
                "errands. The owner approves it on a card before it is saved. Call current_time ",
                "first for relative dates; if the time is ambiguous or nonexistent, ask."
            )
            .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "topic": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_TOPIC_BYTES,
                        "description": "The event as the owner would say it, e.g. \"the job interview\"."
                    },
                    "note": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_NOTE_BYTES,
                        "description": "What the owner said about it, as context for the later message."
                    },
                    "check_in_at_local": {
                        "type": "string",
                        "description": "When to check in, as local wall time YYYY-MM-DDTHH:MM:SS, between 10 minutes and 30 days from now."
                    },
                    "timezone": {
                        "type": "string",
                        "description": "The IANA timezone returned by current_time."
                    },
                    "utc_offset": {
                        "type": "string",
                        "description": "UTC offset such as -04:00, required only to select an ambiguous occurrence."
                    }
                },
                "required": ["topic", "note", "check_in_at_local", "timezone"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_schedule(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let arguments = parse_schedule(arguments)?;
            let check_in_at = match arguments.check_in_at(context.timezone, context.now) {
                Ok(check_in_at) => check_in_at,
                Err(result) => return Ok(ToolPreparation::ImmediateResult(result)),
            };
            let enabled = self.check_ins_enabled(context.user_id).await?;
            Ok(ToolPreparation::Ready {
                approval_summary: Some(schedule_summary(
                    arguments.topic.trim(),
                    check_in_at,
                    context.timezone,
                    enabled,
                )),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_schedule(arguments)?;
            let check_in_at = match arguments.check_in_at(context.timezone, context.now) {
                Ok(check_in_at) => check_in_at,
                Err(result) => return Ok(result),
            };
            let request = NewFollowUp::new(
                context.user_id,
                &arguments.topic,
                &arguments.note,
                check_in_at,
                &context.idempotency_key,
                context.now,
            )
            .map_err(|_| ToolError::InvalidArguments)?;
            match self.store.create_idempotent(&request).await {
                Ok(
                    CreateFollowUpOutcome::Created(follow_up)
                    | CreateFollowUpOutcome::Existing(follow_up),
                ) => Ok(json!({"follow_up": follow_up_value(&follow_up, context.timezone)})),
                Ok(CreateFollowUpOutcome::IdempotencyConflict) => {
                    Ok(error_result("idempotency_conflict"))
                }
                Err(FollowUpError::Limit) => Ok(error_result("follow_up_limit_reached")),
                Err(_) => Err(ToolError::Execution),
            }
        })
    }
}

fn schedule_summary(
    topic: &str,
    check_in_at: DateTime<Utc>,
    timezone: Tz,
    enabled: bool,
) -> String {
    let mut summary = format!(
        "Check in with you about \"{topic}\" around {} ({}).\nI'll ask how it went. It counts toward your check-in limits and waits out quiet hours.",
        local_label(check_in_at, timezone),
        timezone.name()
    );
    if !enabled {
        summary.push_str(
            "\nCheck-ins are off, so this won't be sent until you turn them on with /proactive on.",
        );
    }
    summary
}

#[derive(Clone)]
pub(crate) struct ListFollowUpsTool(pub(crate) FollowUpStore);

impl Tool for ListFollowUpsTool {
    fn name(&self) -> &'static str {
        "list_follow_ups"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "List the owner's scheduled follow-ups, then the most recently asked, cancelled, or expired ones.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        no_arguments(arguments)
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            no_arguments(arguments)?;
            let follow_ups = self
                .0
                .list(context.user_id, context.now)
                .await
                .map_err(|_| ToolError::Execution)?;
            Ok(json!({
                "timezone": context.timezone.name(),
                "follow_ups": follow_ups
                    .iter()
                    .map(|follow_up| follow_up_value(follow_up, context.timezone))
                    .collect::<Vec<_>>()
            }))
        })
    }
}

#[derive(Clone)]
pub(crate) struct CancelFollowUpTool(pub(crate) FollowUpStore);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelArguments {
    follow_up_id: String,
}

fn parse_cancel(arguments: &Value) -> Result<FollowUpId, ToolError> {
    let arguments: CancelArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    arguments
        .follow_up_id
        .parse()
        .map_err(|_| ToolError::InvalidArguments)
}

impl Tool for CancelFollowUpTool {
    fn name(&self) -> &'static str {
        "cancel_follow_up"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Destructive
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: concat!(
                "Cancel a scheduled follow-up, for example when the event was called off or the ",
                "owner no longer wants to be asked. Use list_follow_ups first when the target is ",
                "unclear."
            )
            .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "follow_up_id": {"type": "string", "format": "uuid"}
                },
                "required": ["follow_up_id"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_cancel(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let id = parse_cancel(arguments)?;
            let follow_up = self
                .0
                .find(context.user_id, id)
                .await
                .map_err(|_| ToolError::Execution)?;
            let Some(follow_up) = follow_up else {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "follow_up_not_found",
                )));
            };
            if follow_up.status != FollowUpStatus::Scheduled {
                return Ok(ToolPreparation::ImmediateResult(settled_result(&follow_up)));
            }
            Ok(ToolPreparation::Ready {
                approval_summary: Some(format!(
                    "Cancel the check-in about \"{}\" planned for {} ({}).",
                    follow_up.topic,
                    local_label(follow_up.check_in_at, context.timezone),
                    context.timezone.name()
                )),
            })
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let id = parse_cancel(arguments)?;
            match self.0.cancel(context.user_id, id, context.now).await {
                Ok(CancelFollowUpOutcome::Cancelled(follow_up)) => {
                    Ok(json!({"follow_up": follow_up_value(&follow_up, context.timezone)}))
                }
                Ok(CancelFollowUpOutcome::AlreadySettled(follow_up)) => {
                    Ok(settled_result(&follow_up))
                }
                Err(FollowUpError::NotFound) => Ok(error_result("follow_up_not_found")),
                Err(_) => Err(ToolError::Execution),
            }
        })
    }
}

fn settled_result(follow_up: &FollowUp) -> Value {
    json!({"error": {"code": "follow_up_not_scheduled", "status": follow_up.status.as_str()}})
}

fn follow_up_value(follow_up: &FollowUp, timezone: Tz) -> Value {
    json!({
        "id": follow_up.id.to_string(),
        "topic": follow_up.topic,
        "note": follow_up.note,
        "check_in_at": follow_up.check_in_at.with_timezone(&timezone).to_rfc3339(),
        "status": follow_up.status.as_str(),
    })
}

fn no_arguments(arguments: &Value) -> Result<(), ToolError> {
    match arguments.as_object() {
        Some(object) if object.is_empty() => Ok(()),
        _ => Err(ToolError::InvalidArguments),
    }
}

fn error_result(code: &'static str) -> Value {
    json!({"error": {"code": code}})
}

/// This feature's tools.
pub(crate) fn tools(
    ctx: &crate::app_context::AppContext,
) -> Vec<std::sync::Arc<dyn crate::tools::Tool>> {
    vec![
        std::sync::Arc::new(ScheduleFollowUpTool {
            store: ctx.follow_ups.clone(),
            proactive: ctx.proactive.clone(),
        }),
        std::sync::Arc::new(ListFollowUpsTool(ctx.follow_ups.clone())),
        std::sync::Arc::new(CancelFollowUpTool(ctx.follow_ups.clone())),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::TimeZone;
    use sqlx::sqlite::SqliteConnectOptions;
    use tempfile::TempDir;

    use super::*;
    use crate::{
        identity::IdentityStore,
        storage::connect_with_options,
        transport::{test_delivery_target, test_principal},
    };

    fn now() -> DateTime<Utc> {
        // Tuesday 8 December 2026, 12:00 in London.
        Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0)
            .single()
            .unwrap()
    }

    struct Fixture {
        _directory: TempDir,
        schedule: ScheduleFollowUpTool,
        cancel: CancelFollowUpTool,
        proactive: ProactiveStore,
        owner: UserId,
    }

    async fn fixture() -> Fixture {
        let directory = tempfile::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let owner = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("owner"), chrono_tz::Europe::London, now())
            .await
            .unwrap()
            .id;
        let store = FollowUpStore::new(pool.clone());
        let proactive = ProactiveStore::new(pool);
        Fixture {
            _directory: directory,
            schedule: ScheduleFollowUpTool {
                store: store.clone(),
                proactive: proactive.clone(),
            },
            cancel: CancelFollowUpTool(store),
            proactive,
            owner,
        }
    }

    fn request(user_id: UserId) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: chrono_tz::Europe::London,
            now: now(),
            source: None,
        }
    }

    fn context(user_id: UserId, key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::Europe::London,
            now: now(),
            idempotency_key: key.to_owned(),
            source: None,
            user_web_urls: Arc::new(Vec::new()),
        }
    }

    fn interview(local: &str) -> Value {
        json!({
            "topic": "the job interview",
            "note": "Big interview Thursday at 2, wish me luck.",
            "check_in_at_local": local,
            "timezone": "Europe/London"
        })
    }

    #[tokio::test]
    async fn the_card_names_the_event_and_time_and_warns_when_check_ins_are_off() {
        let fixture = fixture().await;
        let arguments = interview("2026-12-10T18:00:00");
        let ToolPreparation::Ready {
            approval_summary: Some(off),
        } = fixture
            .schedule
            .prepare(request(fixture.owner), &arguments)
            .await
            .unwrap()
        else {
            panic!("scheduling should need approval");
        };
        assert_eq!(
            off,
            "Check in with you about \"the job interview\" around Thu 10 Dec, 18:00 (Europe/London).\nI'll ask how it went. It counts toward your check-in limits and waits out quiet hours.\nCheck-ins are off, so this won't be sent until you turn them on with /proactive on."
        );

        fixture
            .proactive
            .set_enabled(
                fixture.owner,
                true,
                Some(&test_delivery_target("owner")),
                now(),
            )
            .await
            .unwrap();
        let ToolPreparation::Ready {
            approval_summary: Some(on),
        } = fixture
            .schedule
            .prepare(request(fixture.owner), &arguments)
            .await
            .unwrap()
        else {
            panic!("scheduling should need approval");
        };
        assert!(on.ends_with("waits out quiet hours."));

        let result = fixture
            .schedule
            .execute(context(fixture.owner, "schedule"), &arguments)
            .await
            .unwrap();
        assert_eq!(result["follow_up"]["status"], "scheduled");
        assert_eq!(
            result["follow_up"]["check_in_at"],
            "2026-12-10T18:00:00+00:00"
        );
    }

    #[tokio::test]
    async fn times_must_be_valid_local_times_between_ten_minutes_and_thirty_days_away() {
        let fixture = fixture().await;
        for (local, code) in [
            ("2026-12-08T12:05:00", "follow_up_too_soon"),
            ("2027-01-08T12:00:01", "follow_up_too_far"),
            ("2026-12-08T11:00:00", "due_time_passed"),
            ("Thursday", "invalid_local_time"),
        ] {
            let ToolPreparation::ImmediateResult(result) = fixture
                .schedule
                .prepare(request(fixture.owner), &interview(local))
                .await
                .unwrap()
            else {
                panic!("{local} should be refused");
            };
            assert_eq!(result["error"]["code"], code, "{local}");
        }
        let mut wrong_zone = interview("2026-12-10T18:00:00");
        wrong_zone["timezone"] = json!("America/New_York");
        let ToolPreparation::ImmediateResult(result) = fixture
            .schedule
            .prepare(request(fixture.owner), &wrong_zone)
            .await
            .unwrap()
        else {
            panic!("a different timezone should be refused");
        };
        assert_eq!(result["error"]["code"], "timezone_mismatch");

        let mut multiline = interview("2026-12-10T18:00:00");
        multiline["topic"] = json!("the\ninterview");
        assert!(fixture.schedule.validate(&multiline).is_err());
    }

    #[tokio::test]
    async fn cancelling_quotes_the_follow_up_and_refuses_one_already_settled() {
        let fixture = fixture().await;
        let created = fixture
            .schedule
            .execute(
                context(fixture.owner, "schedule"),
                &interview("2026-12-10T18:00:00"),
            )
            .await
            .unwrap();
        let arguments = json!({"follow_up_id": created["follow_up"]["id"]});
        let ToolPreparation::Ready {
            approval_summary: Some(summary),
        } = fixture
            .cancel
            .prepare(request(fixture.owner), &arguments)
            .await
            .unwrap()
        else {
            panic!("cancelling should need approval");
        };
        assert_eq!(
            summary,
            "Cancel the check-in about \"the job interview\" planned for Thu 10 Dec, 18:00 (Europe/London)."
        );
        let result = fixture
            .cancel
            .execute(context(fixture.owner, "cancel"), &arguments)
            .await
            .unwrap();
        assert_eq!(result["follow_up"]["status"], "cancelled");
        let ToolPreparation::ImmediateResult(again) = fixture
            .cancel
            .prepare(request(fixture.owner), &arguments)
            .await
            .unwrap()
        else {
            panic!("a cancelled follow-up cannot be cancelled again");
        };
        assert_eq!(again["error"]["status"], "cancelled");
    }
}
