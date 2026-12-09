use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    calendar::{CalendarAgenda, CalendarError, CalendarService, MAX_AGENDA_DAYS},
    model::types::ToolDefinition,
};

use crate::tools::{Tool, ToolContext, ToolError, ToolFuture, ToolGroup, ToolRisk};

#[derive(Clone)]
pub(crate) struct ListCalendarSourcesTool {
    service: CalendarService,
}

impl ListCalendarSourcesTool {
    pub(crate) const fn new(service: CalendarService) -> Self {
        Self { service }
    }
}

impl Tool for ListCalendarSourcesTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Calendar
    }

    fn name(&self) -> &'static str {
        "list_calendar_sources"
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
            description: "List the current user's configured read-only calendar sources and refresh state. Source locations are never returned.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_empty(arguments)
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            parse_empty(arguments)?;
            let sources = self
                .service
                .list_sources(context.user_id)
                .await
                .map_err(map_error)?;
            Ok(json!({
                "sources": sources.iter().map(|source| json!({
                    "id": source.id.to_string(),
                    "revision": source.revision,
                    "name": source.name,
                    "kind": source.kind.as_str(),
                    "refreshed_at": source.refreshed_at.map(|value| value.to_rfc3339()),
                    "event_count": source.event_count,
                    "sync_cadence": source.sync_cadence.map(|cadence| cadence.as_str()),
                    "sync_status": source.effective_sync_status(context.now).as_str(),
                    "next_refresh_at": source.next_refresh_at.map(|value| value.to_rfc3339()),
                    "sync_attempt": source.sync_attempt,
                    "last_sync_error": source.last_sync_error,
                })).collect::<Vec<_>>()
            }))
        })
    }
}

#[derive(Clone)]
pub(crate) struct CalendarAgendaTool {
    service: CalendarService,
}

impl CalendarAgendaTool {
    pub(crate) const fn new(service: CalendarService) -> Self {
        Self { service }
    }
}

impl Tool for CalendarAgendaTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Calendar
    }

    fn name(&self) -> &'static str {
        "calendar_agenda"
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
            description: "Read the current user's deterministic calendar agenda, conflicts, and free windows. The range is 1 to 31 local calendar days. This tool never refreshes a source or changes an event.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "days": {"type": "integer", "minimum": 1, "maximum": MAX_AGENDA_DAYS}
                },
                "required": ["days"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_agenda(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_agenda(arguments)?;
            let agenda = self
                .service
                .agenda(
                    context.user_id,
                    context.timezone,
                    context.now,
                    arguments.days,
                )
                .await
                .map_err(map_error)?;
            Ok(agenda_value(&agenda, context.timezone))
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgendaArguments {
    days: u32,
}

fn parse_empty(arguments: &Value) -> Result<(), ToolError> {
    let object = arguments.as_object().ok_or(ToolError::InvalidArguments)?;
    if object.is_empty() {
        Ok(())
    } else {
        Err(ToolError::InvalidArguments)
    }
}

fn parse_agenda(arguments: &Value) -> Result<AgendaArguments, ToolError> {
    let arguments: AgendaArguments =
        serde_json::from_value(arguments.clone()).map_err(|_| ToolError::InvalidArguments)?;
    if (1..=MAX_AGENDA_DAYS).contains(&arguments.days) {
        Ok(arguments)
    } else {
        Err(ToolError::InvalidArguments)
    }
}

fn agenda_value(agenda: &CalendarAgenda, timezone: Tz) -> Value {
    json!({
        "timezone": timezone.name(),
        "events": agenda.events.iter().map(|event| json!({
            "id": event.id.to_string(),
            "source_id": event.source_id.to_string(),
            "source_name": event.source_name,
            "title": event.title,
            "location": event.location,
            "starts_at": event.starts_at.with_timezone(&timezone).to_rfc3339(),
            "ends_at": event.ends_at.with_timezone(&timezone).to_rfc3339(),
            "all_day": event.all_day,
        })).collect::<Vec<_>>(),
        "conflicts": agenda.conflicts.iter().map(|conflict| json!({
            "first_event_id": conflict.first_event_id.to_string(),
            "second_event_id": conflict.second_event_id.to_string(),
            "starts_at": conflict.starts_at.with_timezone(&timezone).to_rfc3339(),
            "ends_at": conflict.ends_at.with_timezone(&timezone).to_rfc3339(),
        })).collect::<Vec<_>>(),
        "free_windows": agenda.free_windows.iter().map(|window| json!({
            "starts_at": window.starts_at.with_timezone(&timezone).to_rfc3339(),
            "ends_at": window.ends_at.with_timezone(&timezone).to_rfc3339(),
        })).collect::<Vec<_>>(),
        "sync_attention": agenda.sync_attention.iter().map(|attention| json!({
            "source_id": attention.source_id.to_string(),
            "source_name": attention.source_name,
            "status": attention.status.as_str(),
            "attempt": attention.attempt,
            "next_refresh_at": attention.next_refresh_at.map(|value| value.with_timezone(&timezone).to_rfc3339()),
            "error_code": attention.error_code,
        })).collect::<Vec<_>>(),
    })
}

fn map_error(error: CalendarError) -> ToolError {
    match error {
        CalendarError::InvalidDays => ToolError::InvalidArguments,
        _ => ToolError::Execution,
    }
}

/// This feature's tools.
pub(crate) fn tools(
    ctx: &crate::app_context::AppContext,
) -> Vec<std::sync::Arc<dyn crate::tools::Tool>> {
    vec![
        std::sync::Arc::new(ListCalendarSourcesTool::new(ctx.calendars.clone())),
        std::sync::Arc::new(CalendarAgendaTool::new(ctx.calendars.clone())),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sea_orm::SqlxSqliteConnector;
    use serde_json::json;
    use sqlx::SqlitePool;

    use crate::{
        automation::{RoutineActionPolicy, RoutineActionScope},
        tools::{ToolRegistry, autonomous_tool_allowed},
    };

    use super::{CalendarAgendaTool, ListCalendarSourcesTool, parse_agenda, parse_empty};

    #[test]
    fn arguments_are_strict_and_bounded() {
        assert!(parse_empty(&json!({})).is_ok());
        assert!(parse_empty(&json!({"extra": true})).is_err());
        assert!(parse_agenda(&json!({"days": 7})).is_ok());
        assert!(parse_agenda(&json!({"days": 0})).is_err());
        assert!(parse_agenda(&json!({"days": 32})).is_err());
        assert!(parse_agenda(&json!({"days": 7, "extra": true})).is_err());
    }

    #[tokio::test]
    async fn calendar_reads_are_excluded_from_autonomous_routines() {
        let pool = SqlitePool::connect_lazy("sqlite::memory:").unwrap();
        let service = crate::calendar::CalendarService::from_connection(
            SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        );
        let tools: Vec<Arc<dyn crate::tools::Tool>> = vec![
            Arc::new(ListCalendarSourcesTool::new(service.clone())),
            Arc::new(CalendarAgendaTool::new(service)),
        ];
        for tool in &tools {
            assert!(!autonomous_tool_allowed(
                tool.as_ref(),
                RoutineActionPolicy::Destructive,
                RoutineActionScope::ALL,
            ));
        }
        let registry = ToolRegistry::new(tools).unwrap();
        assert!(
            registry
                .autonomous_definitions(RoutineActionPolicy::Destructive, RoutineActionScope::ALL,)
                .is_empty()
        );
    }
}
