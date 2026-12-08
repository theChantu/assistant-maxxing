use chrono::{LocalResult, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    model::types::ToolDefinition,
    reminder::{
        CancelReminderOutcome, CreateReminderOutcome, MAX_REMINDER_CONTENT_BYTES, NewReminder,
        Reminder, ReminderListFilter, ReminderStatus, store::ReminderStore,
    },
};

use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolPreparation, ToolPrepareFuture,
    ToolRequestContext, ToolRisk,
};

const MAX_LIST_LIMIT: u32 = 20;
const DEFAULT_LIST_LIMIT: u32 = 10;
const RESULT_CONTENT_BYTES: usize = 500;

#[derive(Clone)]
pub(crate) struct ScheduleReminderTool {
    store: ReminderStore,
}

impl ScheduleReminderTool {
    pub(crate) const fn new(store: ReminderStore) -> Self {
        Self { store }
    }
}

impl Tool for ScheduleReminderTool {
    fn name(&self) -> &'static str {
        "schedule_reminder"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Write(crate::tools::RoutineArea::Reminders)
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: concat!(
                "Schedule a reminder in the user's configured timezone. Call current_time first ",
                "for relative dates. If the result reports an ambiguous or nonexistent local ",
                "time, ask the user to clarify instead of guessing."
            )
            .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "content": {
                        "type": "string",
                        "minLength": 1,
                        "maxLength": MAX_REMINDER_CONTENT_BYTES,
                        "description": "Text to send when the reminder is due."
                    },
                    "due_at_local": {
                        "type": "string",
                        "description": "Local wall time formatted as YYYY-MM-DDTHH:MM:SS."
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
                "required": ["content", "due_at_local", "timezone"],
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
            match resolve_due_at(&arguments, context.timezone, context.now) {
                Ok(due_at) => {
                    let local = due_at.with_timezone(&context.timezone);
                    Ok(ToolPreparation::Ready {
                        approval_summary: Some(format!(
                            "Schedule reminder \"{}\" for {} in {}.",
                            arguments.content,
                            local.to_rfc3339(),
                            context.timezone.name()
                        )),
                    })
                }
                Err(result) => Ok(ToolPreparation::ImmediateResult(result)),
            }
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_schedule(arguments)?;
            let due_at = match resolve_due_at(&arguments, context.timezone, context.now) {
                Ok(due_at) => due_at,
                Err(result) => return Ok(result),
            };
            let reminder = NewReminder::new(
                context.user_id,
                context.delivery_target,
                arguments.content,
                due_at,
                context.now,
                context.idempotency_key,
            )
            .map_err(|_| ToolError::InvalidArguments)?;
            match self
                .store
                .create_idempotent(&reminder)
                .await
                .map_err(|_| ToolError::Execution)?
            {
                CreateReminderOutcome::Created(reminder)
                | CreateReminderOutcome::Existing(reminder) => {
                    Ok(json!({"reminder": reminder_value(&reminder, context.timezone)}))
                }
                CreateReminderOutcome::IdempotencyConflict => {
                    Ok(error_result("idempotency_conflict"))
                }
            }
        })
    }
}

#[derive(Clone)]
pub(crate) struct ListRemindersTool {
    store: ReminderStore,
}

impl ListRemindersTool {
    pub(crate) const fn new(store: ReminderStore) -> Self {
        Self { store }
    }
}

impl Tool for ListRemindersTool {
    fn name(&self) -> &'static str {
        "list_reminders"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Read
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "List reminders owned by the current user. Active reminders are returned by default."
                .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "phrase": {"type":"string","minLength":1,"maxLength":100,"description":"Optional literal text to find within the owner's reminders. Ask which reminder if several fit."},
                    "status": {
                        "type": "string",
                        "enum": ["active", "all"],
                        "description": "Defaults to active."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_LIST_LIMIT,
                        "description": "Defaults to 10."
                    }
                },
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_list(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_list(arguments)?;
            let filter = match arguments.status {
                ListStatus::Active => ReminderListFilter::Active,
                ListStatus::All => ReminderListFilter::All,
            };
            let reminders = self
                .store
                .list_matching(
                    context.user_id,
                    filter,
                    arguments.limit,
                    arguments.phrase.as_deref(),
                )
                .await
                .map_err(|_| ToolError::Execution)?;
            let reminders = reminders
                .iter()
                .map(|reminder| reminder_value(reminder, context.timezone))
                .collect::<Vec<_>>();
            Ok(json!({
                "timezone": context.timezone.name(),
                "reminders": reminders
            }))
        })
    }
}

#[derive(Clone)]
pub(crate) struct CancelReminderTool {
    store: ReminderStore,
}

impl CancelReminderTool {
    pub(crate) const fn new(store: ReminderStore) -> Self {
        Self { store }
    }
}

impl Tool for CancelReminderTool {
    fn name(&self) -> &'static str {
        "cancel_reminder"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Destructive
    }

    fn routine_access(&self) -> crate::tools::RoutineAccess {
        crate::tools::RoutineAccess::Write(crate::tools::RoutineArea::Reminders)
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: concat!(
                "Cancel a pending reminder owned by the current user. Use list_reminders first ",
                "when the target is unclear."
            )
            .to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "reminder_id": {
                        "type": "string",
                        "format": "uuid"
                    }
                },
                "required": ["reminder_id"],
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
            let arguments = parse_cancel(arguments)?;
            let reminder = self
                .store
                .find(context.user_id, arguments.reminder_id)
                .await
                .map_err(|_| ToolError::Execution)?;
            let Some(reminder) = reminder else {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "reminder_not_found",
                )));
            };
            match reminder.status {
                ReminderStatus::Pending => {
                    let local = reminder.due_at.with_timezone(&context.timezone);
                    Ok(ToolPreparation::Ready {
                        approval_summary: Some(format!(
                            "Cancel reminder \"{}\", due {} in {}.",
                            reminder.content,
                            local.to_rfc3339(),
                            context.timezone.name()
                        )),
                    })
                }
                ReminderStatus::Queued => Ok(ToolPreparation::ImmediateResult(error_result(
                    "reminder_delivery_in_progress",
                ))),
                ReminderStatus::Delivered => Ok(ToolPreparation::ImmediateResult(error_result(
                    "reminder_already_delivered",
                ))),
                ReminderStatus::Failed => Ok(ToolPreparation::ImmediateResult(error_result(
                    "reminder_delivery_failed",
                ))),
                ReminderStatus::Cancelled => Ok(ToolPreparation::ImmediateResult(error_result(
                    "reminder_already_cancelled",
                ))),
            }
        })
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_cancel(arguments)?;
            let outcome = self
                .store
                .cancel(
                    context.user_id,
                    arguments.reminder_id,
                    &context.idempotency_key,
                    context.now,
                )
                .await
                .map_err(|_| ToolError::Execution)?;
            let result = match outcome {
                CancelReminderOutcome::Cancelled => json!({
                    "reminder": {
                        "id": arguments.reminder_id.to_string(),
                        "status": "cancelled",
                        "cancelled_at": context.now.to_rfc3339()
                    }
                }),
                CancelReminderOutcome::Processing => error_result("reminder_delivery_in_progress"),
                CancelReminderOutcome::Delivered => error_result("reminder_already_delivered"),
                CancelReminderOutcome::Failed => error_result("reminder_delivery_failed"),
                CancelReminderOutcome::NotFound => error_result("reminder_not_found"),
                CancelReminderOutcome::IdempotencyConflict => error_result("idempotency_conflict"),
            };
            Ok(result)
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleArguments {
    content: String,
    due_at_local: String,
    timezone: String,
    #[serde(default)]
    utc_offset: Option<String>,
}

pub(crate) struct SnoozeReminderTool {
    pub(crate) store: ReminderStore,
    pub(crate) locks: crate::delivery::DeliveryOperationLocks,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnoozeArguments {
    reminder_id: String,
    due_at_local: String,
    timezone: String,
    utc_offset: Option<String>,
}

fn parse_snooze(value: &Value) -> Result<(Uuid, SnoozeArguments), ToolError> {
    let args: SnoozeArguments =
        serde_json::from_value(value.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let id = Uuid::parse_str(&args.reminder_id).map_err(|_| ToolError::InvalidArguments)?;
    Ok((id, args))
}

impl SnoozeArguments {
    fn until(
        &self,
        timezone: Tz,
        now: chrono::DateTime<Utc>,
    ) -> Result<chrono::DateTime<Utc>, Value> {
        let until = resolve_local_time(
            &self.due_at_local,
            &self.timezone,
            self.utc_offset.as_deref(),
            timezone,
            now,
        )?;
        if until.timestamp() - now.timestamp() > chrono::TimeDelta::days(30).num_seconds() {
            return Err(error_result("snooze_exceeds_30_days"));
        }
        Ok(until)
    }
}

impl Tool for SnoozeReminderTool {
    fn name(&self) -> &'static str {
        "snooze_reminder"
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
            description: "Propose snoozing one owned reminder. Use list_reminders to identify it; if multiple reminders fit, ask which one instead of guessing. For relative times use current_time and supply the fixed local timestamp. Ask for clarification for ambiguous or nonexistent times.".into(),
            parameters: json!({"type":"object","properties":{
                "reminder_id":{"type":"string","format":"uuid"},
                "due_at_local":{"type":"string","description":"YYYY-MM-DDTHH:MM:SS; within the next 30 days"},
                "timezone":{"type":"string","description":"Owner's configured IANA timezone"},
                "utc_offset":{"type":"string","description":"User-selected offset for an ambiguous local time"}
            },"required":["reminder_id","due_at_local","timezone"],"additionalProperties":false}),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_snooze(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let (id, args) = parse_snooze(arguments)?;
            let until = match args.until(context.timezone, context.now) {
                Ok(time) => time.with_timezone(&context.timezone),
                Err(result) => return Ok(ToolPreparation::ImmediateResult(result)),
            };
            let Some(reminder) = self
                .store
                .find(context.user_id, id)
                .await
                .map_err(|_| ToolError::Execution)?
            else {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "reminder_not_found",
                )));
            };
            let error = match reminder.status {
                ReminderStatus::Pending | ReminderStatus::Queued => {
                    return Ok(ToolPreparation::Ready {
                        approval_summary: Some(format!(
                            "Snooze reminder {:?} ({id}) from {} to {} in {}.",
                            truncate(&reminder.content, RESULT_CONTENT_BYTES),
                            reminder
                                .due_at
                                .with_timezone(&context.timezone)
                                .to_rfc3339(),
                            until.to_rfc3339(),
                            context.timezone
                        )),
                    });
                }
                ReminderStatus::Delivered => "reminder_already_delivered",
                ReminderStatus::Failed => "reminder_delivery_failed",
                ReminderStatus::Cancelled => "reminder_already_cancelled",
            };
            Ok(ToolPreparation::ImmediateResult(error_result(error)))
        })
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        use crate::reminder::SnoozeReminderOutcome;
        Box::pin(async move {
            let (id, args) = parse_snooze(arguments)?;
            let until = match args.until(context.timezone, context.now) {
                Ok(time) => time,
                Err(result) => return Ok(result),
            };
            let _guard = self.locks.guard(context.user_id).await;
            let outcome = self
                .store
                .snooze(
                    context.user_id,
                    id,
                    until,
                    &context.idempotency_key,
                    context.now,
                )
                .await
                .map_err(|_| ToolError::Execution)?;
            Ok(match outcome {
                SnoozeReminderOutcome::Snoozed(r) | SnoozeReminderOutcome::Replayed(r) => {
                    json!({"reminder": reminder_value(&r, context.timezone)})
                }
                SnoozeReminderOutcome::Processing => error_result("reminder_delivery_in_progress"),
                SnoozeReminderOutcome::Delivered => error_result("reminder_already_delivered"),
                SnoozeReminderOutcome::Cancelled => error_result("reminder_already_cancelled"),
                SnoozeReminderOutcome::Failed => error_result("reminder_delivery_failed"),
                SnoozeReminderOutcome::NotFound => error_result("reminder_not_found"),
                SnoozeReminderOutcome::LinkedTodo => {
                    error_result("linked_todo_update_due_time_instead")
                }
                SnoozeReminderOutcome::IdempotencyConflict => error_result("idempotency_conflict"),
            })
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    phrase: Option<String>,
    #[serde(default)]
    status: ListStatus,
    #[serde(default = "default_list_limit")]
    limit: u32,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ListStatus {
    #[default]
    Active,
    All,
}

struct CancelArguments {
    reminder_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCancelArguments {
    reminder_id: String,
}

fn parse_schedule(arguments: &Value) -> Result<ScheduleArguments, ToolError> {
    let arguments: ScheduleArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    if arguments.content.trim().is_empty()
        || arguments.content.len() > MAX_REMINDER_CONTENT_BYTES
        || arguments.timezone.trim().is_empty()
    {
        return Err(ToolError::InvalidArguments);
    }
    Ok(arguments)
}

fn parse_list(arguments: &Value) -> Result<ListArguments, ToolError> {
    let arguments: ListArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    if arguments.limit == 0
        || arguments.limit > MAX_LIST_LIMIT
        || arguments.phrase.as_deref().is_some_and(|phrase| {
            phrase.trim().is_empty() || phrase.chars().count() > 100 || phrase.contains('\0')
        })
    {
        return Err(ToolError::InvalidArguments);
    }
    Ok(arguments)
}

fn parse_cancel(arguments: &Value) -> Result<CancelArguments, ToolError> {
    let arguments: RawCancelArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    Ok(CancelArguments {
        reminder_id: Uuid::parse_str(&arguments.reminder_id)
            .map_err(|_| ToolError::InvalidArguments)?,
    })
}

fn resolve_due_at(
    arguments: &ScheduleArguments,
    user_timezone: Tz,
    now: chrono::DateTime<Utc>,
) -> Result<chrono::DateTime<Utc>, Value> {
    resolve_local_time(
        &arguments.due_at_local,
        &arguments.timezone,
        arguments.utc_offset.as_deref(),
        user_timezone,
        now,
    )
}

pub(crate) fn resolve_local_time(
    due_at_local: &str,
    timezone: &str,
    utc_offset: Option<&str>,
    user_timezone: Tz,
    now: chrono::DateTime<Utc>,
) -> Result<chrono::DateTime<Utc>, Value> {
    if timezone != user_timezone.name() {
        return Err(error_result("timezone_mismatch"));
    }
    let local = match NaiveDateTime::parse_from_str(due_at_local, "%Y-%m-%dT%H:%M:%S") {
        Ok(local) => local,
        Err(_) => return Err(error_result("invalid_local_time")),
    };
    let due_at = match user_timezone.from_local_datetime(&local) {
        LocalResult::Single(value) => {
            if utc_offset.is_some_and(|offset| offset != value.format("%:z").to_string()) {
                return Err(error_result("invalid_utc_offset"));
            }
            value.with_timezone(&Utc)
        }
        LocalResult::Ambiguous(first, second) => {
            let Some(offset) = utc_offset else {
                return Err(json!({
                    "error": {
                        "code": "ambiguous_local_time",
                        "timezone": user_timezone.name(),
                        "local_time": due_at_local,
                        "choices": [
                            {"utc_offset": first.format("%:z").to_string(), "instant": first.with_timezone(&Utc).to_rfc3339()},
                            {"utc_offset": second.format("%:z").to_string(), "instant": second.with_timezone(&Utc).to_rfc3339()}
                        ]
                    }
                }));
            };
            if offset == first.format("%:z").to_string() {
                first.with_timezone(&Utc)
            } else if offset == second.format("%:z").to_string() {
                second.with_timezone(&Utc)
            } else {
                return Err(error_result("invalid_utc_offset"));
            }
        }
        LocalResult::None => {
            return Err(json!({
                "error": {
                    "code": "nonexistent_local_time",
                    "timezone": user_timezone.name(),
                    "local_time": due_at_local
                }
            }));
        }
    };
    if due_at <= now {
        Err(error_result("due_time_passed"))
    } else {
        Ok(due_at)
    }
}

fn reminder_value(reminder: &Reminder, timezone: Tz) -> Value {
    json!({
        "id": reminder.id.to_string(),
        "content": truncate(&reminder.content, RESULT_CONTENT_BYTES),
        "due_at": reminder.due_at.to_rfc3339(),
        "local_time": reminder.due_at.with_timezone(&timezone).to_rfc3339(),
        "timezone": timezone.name(),
        "status": reminder.status.as_str(),
        "cancellable": reminder.status == ReminderStatus::Pending
    })
}

fn error_result(code: &'static str) -> Value {
    json!({"error": {"code": code}})
}

const fn default_list_limit() -> u32 {
    DEFAULT_LIST_LIMIT
}

fn truncate(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &value[..end])
}

/// This feature's tools.
pub(crate) fn tools(
    ctx: &crate::app_context::AppContext,
) -> Vec<std::sync::Arc<dyn crate::tools::Tool>> {
    vec![
        std::sync::Arc::new(ScheduleReminderTool::new(ctx.reminders.clone())),
        std::sync::Arc::new(ListRemindersTool::new(ctx.reminders.clone())),
        std::sync::Arc::new(CancelReminderTool::new(ctx.reminders.clone())),
        std::sync::Arc::new(SnoozeReminderTool {
            store: ctx.reminders.clone(),
            locks: ctx.delivery_locks.clone(),
        }),
    ]
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::json;
    use sqlx::sqlite::SqliteConnectOptions;

    use super::{ScheduleArguments, resolve_due_at};
    use crate::{
        identity::{IdentityStore, UserId},
        model::types::ToolCall,
        storage::connect_with_options,
        tools::{ToolContext, ToolRegistry, ToolRequestContext, ToolRisk},
        transport::{test_delivery_target, test_principal},
    };

    #[test]
    fn rejects_nonexistent_dst_time() {
        let arguments = ScheduleArguments {
            content: "test".to_owned(),
            due_at_local: "2026-03-08T02:30:00".to_owned(),
            timezone: "America/New_York".to_owned(),
            utc_offset: None,
        };

        let result = resolve_due_at(
            &arguments,
            chrono_tz::America::New_York,
            Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).single().unwrap(),
        )
        .unwrap_err();

        assert_eq!(result["error"]["code"], "nonexistent_local_time");
    }

    #[test]
    fn requires_offset_for_ambiguous_dst_time() {
        let arguments = ScheduleArguments {
            content: "test".to_owned(),
            due_at_local: "2026-11-01T01:30:00".to_owned(),
            timezone: "America/New_York".to_owned(),
            utc_offset: None,
        };

        let result = resolve_due_at(
            &arguments,
            chrono_tz::America::New_York,
            Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).single().unwrap(),
        )
        .unwrap_err();

        assert_eq!(result["error"]["code"], "ambiguous_local_time");
        assert_eq!(result["error"]["choices"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn selects_ambiguous_occurrence_by_offset() {
        let arguments = ScheduleArguments {
            content: "test".to_owned(),
            due_at_local: "2026-11-01T01:30:00".to_owned(),
            timezone: "America/New_York".to_owned(),
            utc_offset: Some("-05:00".to_owned()),
        };

        let due_at = resolve_due_at(
            &arguments,
            chrono_tz::America::New_York,
            Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).single().unwrap(),
        )
        .unwrap();

        assert_eq!(due_at.to_rfc3339(), "2026-11-01T06:30:00+00:00");
    }

    #[tokio::test]
    async fn schedules_lists_and_cancels_idempotently() {
        let (registry, user_id) = registry().await;
        let schedule = registry
            .prepare(
                ToolCall {
                    id: "schedule-1".to_owned(),
                    name: "schedule_reminder".to_owned(),
                    arguments: json!({
                        "content": "Call Mom",
                        "due_at_local": "2026-08-06T09:00:00",
                        "timezone": "America/New_York"
                    }),
                },
                request_context(user_id),
            )
            .await
            .unwrap();
        assert_eq!(schedule.risk, ToolRisk::InternalWrite);
        assert!(
            schedule
                .approval_summary
                .as_deref()
                .unwrap()
                .contains("America/New_York")
        );
        let first = registry
            .execute(&schedule, execution_context(user_id, "create-1"))
            .await
            .unwrap();
        let retry = registry
            .execute(&schedule, execution_context(user_id, "create-1"))
            .await
            .unwrap();
        assert_eq!(first["reminder"]["id"], retry["reminder"]["id"]);

        let list = registry
            .prepare(
                ToolCall {
                    id: "list-1".to_owned(),
                    name: "list_reminders".to_owned(),
                    arguments: json!({}),
                },
                request_context(user_id),
            )
            .await
            .unwrap();
        assert_eq!(list.risk, ToolRisk::ReadOnly);
        let listed = registry
            .execute(&list, execution_context(user_id, "list-1"))
            .await
            .unwrap();
        assert_eq!(listed["reminders"].as_array().unwrap().len(), 1);

        let cancel = registry
            .prepare(
                ToolCall {
                    id: "cancel-1".to_owned(),
                    name: "cancel_reminder".to_owned(),
                    arguments: json!({"reminder_id": first["reminder"]["id"]}),
                },
                request_context(user_id),
            )
            .await
            .unwrap();
        assert_eq!(cancel.risk, ToolRisk::Destructive);
        let cancelled = registry
            .execute(&cancel, execution_context(user_id, "cancel-1"))
            .await
            .unwrap();
        assert_eq!(cancelled["reminder"]["status"], "cancelled");
    }

    #[tokio::test]
    async fn returns_semantic_time_errors_without_approval() {
        let (registry, user_id) = registry().await;
        let prepared = registry
            .prepare(
                ToolCall {
                    id: "schedule-1".to_owned(),
                    name: "schedule_reminder".to_owned(),
                    arguments: json!({
                        "content": "Test",
                        "due_at_local": "2026-11-01T01:30:00",
                        "timezone": "America/New_York"
                    }),
                },
                ToolRequestContext {
                    user_id,
                    timezone: chrono_tz::America::New_York,
                    now: Utc.with_ymd_and_hms(2026, 10, 1, 0, 0, 0).single().unwrap(),
                    source: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(prepared.risk, ToolRisk::ReadOnly);
        assert_eq!(prepared.declared_risk, ToolRisk::InternalWrite);
        assert_eq!(prepared.approval_summary, None);
        let result = registry
            .execute(&prepared, execution_context(user_id, "schedule-1"))
            .await
            .unwrap();
        assert_eq!(result["error"]["code"], "ambiguous_local_time");
    }

    async fn registry() -> (ToolRegistry, UserId) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.keep().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(
                &test_principal("1"),
                chrono_tz::America::New_York,
                timestamp(),
            )
            .await
            .unwrap();
        (
            ToolRegistry::from_features(&crate::app_context::AppContext::for_tests(&pool)).unwrap(),
            user.id,
        )
    }

    fn request_context(user_id: UserId) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: chrono_tz::America::New_York,
            now: timestamp(),
            source: None,
        }
    }

    fn execution_context(user_id: UserId, idempotency_key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target("1"),
            timezone: chrono_tz::America::New_York,
            now: timestamp(),
            idempotency_key: idempotency_key.to_owned(),
            source: None,
            user_web_urls: std::sync::Arc::new(Vec::new()),
        }
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).single().unwrap()
    }
}
