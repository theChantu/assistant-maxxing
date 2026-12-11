//! Formatters for the core commands (today, settings, approvals, tokens) and the text-bounding
//! helpers every feature's presentation module shares.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::{
    outcome::{PlainDisplay, PresentedApproval},
    window::{After, Window, WindowAction, WindowItem},
};
use crate::{
    api_token::ApiTokenMetadata,
    automation::{Automation, AutomationStatus},
    calendar::CalendarEvent,
    conversation::{ApprovalAuditEvent, ApprovalSummary},
    observability::{UsageGroup, UsageReport},
    today::{TodayAttention, TodaySnapshot},
    todo::Todo,
};

const TODAY_SECTION_LIMIT: usize = 5;

const TODAY_ATTENTION_LIMIT: usize = 8;

const TODAY_PREVIEW_CHARS: usize = 120;

const DELIVERY_CONTENT_BYTES: usize = 4_096;

pub(crate) fn today(snapshot: &TodaySnapshot, now: DateTime<Utc>) -> String {
    let attention = snapshot
        .attention
        .iter()
        .map(|item| match item {
            TodayAttention::Approval(approval) => format!(
                "Approval: {} | expires {}",
                today_preview(&approval.summary),
                expiry(approval.expires_at_unix, snapshot.timezone, now),
            ),
            TodayAttention::RoutineAction(action) => format!(
                "Routine action {} | {} | {} | {}",
                action.id,
                action.risk,
                action.tool_name,
                today_preview(&action.summary),
            ),
            TodayAttention::Routine(routine) => format!(
                "Routine {} | {}",
                routine.routine_id,
                routine.health.as_str(),
            ),
        })
        .collect::<Vec<_>>();
    let overdue = snapshot
        .overdue
        .iter()
        .map(|todo| today_todo(todo, snapshot.timezone))
        .collect::<Vec<_>>();
    let due_today = snapshot
        .due_today
        .iter()
        .map(|todo| today_todo(todo, snapshot.timezone))
        .collect::<Vec<_>>();
    let focus = snapshot
        .focus
        .iter()
        .map(|todo| today_todo(todo, snapshot.timezone))
        .collect::<Vec<_>>();
    let reminders = snapshot
        .reminders
        .iter()
        .map(|reminder| {
            format!(
                "{} | {} | {}",
                reminder.id,
                reminder
                    .due_at
                    .with_timezone(&snapshot.timezone)
                    .to_rfc3339(),
                today_preview(&reminder.content)
            )
        })
        .collect::<Vec<_>>();
    let completed = snapshot
        .completed
        .iter()
        .map(|completed| {
            format!(
                "{} | {} | {}",
                completed.todo.id,
                completed
                    .completed_at
                    .with_timezone(&snapshot.timezone)
                    .format("%H:%M"),
                today_preview(&completed.todo.title)
            )
        })
        .collect::<Vec<_>>();
    let projects = snapshot
        .projects
        .iter()
        .map(|item| {
            let next_action = item.next_action.as_ref().map_or_else(
                || "no next action".to_owned(),
                |todo| format!("next {} | {}", todo.todo_id, today_preview(&todo.title)),
            );
            format!(
                "{} | {} | overdue {} | routine attention {} | {} | {}",
                item.health.project.id,
                item.status.as_str(),
                item.health.overdue_todos,
                item.health.attention_routines,
                next_action,
                today_preview(&item.health.project.name),
            )
        })
        .collect::<Vec<_>>();
    let calendar = snapshot
        .calendar
        .events
        .iter()
        .map(|event| calendar_event_line(event, snapshot.timezone))
        .collect::<Vec<_>>();
    let calendar_conflicts = snapshot
        .calendar
        .conflicts
        .iter()
        .map(|conflict| {
            format!(
                "{} overlaps {} | {}–{}",
                conflict.first_event_id,
                conflict.second_event_id,
                conflict
                    .starts_at
                    .with_timezone(&snapshot.timezone)
                    .format("%H:%M"),
                conflict
                    .ends_at
                    .with_timezone(&snapshot.timezone)
                    .format("%H:%M"),
            )
        })
        .collect::<Vec<_>>();
    let calendar_sync = snapshot
        .calendar
        .sync_attention
        .iter()
        .map(|attention| {
            format!(
                "{} | {} | attempt {} | {}",
                attention.source_id,
                attention.status.as_str(),
                attention.attempt,
                today_preview(&attention.source_name),
            )
        })
        .collect::<Vec<_>>();

    let mut output = format!(
        "Today — {} ({})",
        snapshot.local_date,
        snapshot.timezone.name()
    );
    push_today_section(
        &mut output,
        "NEEDS ATTENTION",
        &attention,
        TODAY_ATTENTION_LIMIT,
    );
    push_today_section(&mut output, "OVERDUE", &overdue, TODAY_SECTION_LIMIT);
    push_today_section(&mut output, "DUE TODAY", &due_today, TODAY_SECTION_LIMIT);
    push_today_section(&mut output, "CALENDAR", &calendar, TODAY_SECTION_LIMIT);
    push_today_section(
        &mut output,
        "CALENDAR CONFLICTS",
        &calendar_conflicts,
        TODAY_SECTION_LIMIT,
    );
    push_today_section(
        &mut output,
        "CALENDAR SYNC ATTENTION",
        &calendar_sync,
        TODAY_SECTION_LIMIT,
    );
    push_today_section(
        &mut output,
        "PROJECT REVIEW",
        &projects,
        TODAY_SECTION_LIMIT,
    );
    push_today_section(
        &mut output,
        "HIGH-PRIORITY FOCUS",
        &focus,
        TODAY_SECTION_LIMIT,
    );
    push_today_section(
        &mut output,
        "REMINDERS — DUE OR NEXT 24 HOURS",
        &reminders,
        TODAY_SECTION_LIMIT,
    );
    push_today_section(
        &mut output,
        "COMPLETED TODAY",
        &completed,
        TODAY_SECTION_LIMIT,
    );
    output
}

pub(crate) fn today_delivery(snapshot: &TodaySnapshot, now: DateTime<Utc>) -> String {
    truncate_utf8_bytes(today(snapshot, now), DELIVERY_CONTENT_BYTES)
}

pub(crate) fn today_delivery_settings(delivery: Option<&Automation>) -> String {
    let Some(delivery) = delivery else {
        return "Scheduled Today delivery: off".to_owned();
    };
    let attention = if delivery.status == AutomationStatus::NeedsAttention {
        format!(
            "\nAttention: {} on {}. Resume with earlier, later, or skip.",
            delivery
                .attention_reason
                .map(|reason| reason.as_str())
                .unwrap_or("unknown"),
            delivery
                .attention_local_date
                .map(|date| date.to_string())
                .unwrap_or_else(|| "unknown date".to_owned()),
        )
    } else {
        String::new()
    };
    format!(
        "Scheduled Today delivery: {}\nSchedule: {}\nNext delivery: {}{}",
        if delivery.status == AutomationStatus::Cancelled {
            "off"
        } else {
            delivery.status.as_str()
        },
        crate::automation::presentation::recurrence(delivery),
        delivery
            .next_run_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "none".to_owned()),
        attention,
    )
}

fn today_todo(todo: &Todo, timezone: Tz) -> String {
    format!(
        "{} | {} | {} | {}",
        todo.id,
        todo.priority.as_str(),
        todo.due_at
            .map(|due| due.with_timezone(&timezone).to_rfc3339())
            .unwrap_or_else(|| "no due date".to_owned()),
        today_preview(&todo.title)
    )
}

pub(crate) fn today_preview(value: &str) -> String {
    let line = value.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&safe_content(&line), TODAY_PREVIEW_CHARS)
}

fn push_today_section(output: &mut String, title: &str, lines: &[String], limit: usize) {
    output.push_str("\n\n");
    output.push_str(title);
    if lines.is_empty() {
        output.push_str("\nNone.");
        return;
    }
    for line in lines.iter().take(limit) {
        output.push_str("\n- ");
        output.push_str(line);
    }
    if lines.len() > limit {
        output.push_str(&format!("\n- …and {} more", lines.len() - limit));
    }
}

pub(crate) fn usage(report: &UsageReport) -> String {
    let cost = report
        .reported_cost_usd
        .map_or_else(|| "unavailable".to_owned(), |cost| format!("${cost:.6}"));
    format!(
        "Usage ({})\nInvocations: {} ({} succeeded, {} failed, {} active, {} retries)\nModel rounds: {}\nTool calls: {}\nTokens: {} input ({} cached) + {} output = {} total ({}/{} rounds reported usage)\nProvider-reported cost: {cost} ({}/{} rounds reported cost)\nModels: {}",
        report.window.as_str(),
        report.invocations,
        report.succeeded_invocations,
        report.failed_invocations,
        report.active_invocations,
        report.retry_attempts,
        report.rounds,
        report.tool_calls,
        report.prompt_tokens,
        report.cached_prompt_tokens,
        report.completion_tokens,
        report.total_tokens,
        report.usage_reported_rounds,
        report.rounds,
        report.costed_rounds,
        report.rounds,
        groups(&report.models),
    )
}

pub(crate) fn reliability(report: &UsageReport) -> String {
    let terminal = report.succeeded_invocations + report.failed_invocations;
    let success_rate = if terminal == 0 {
        "n/a".to_owned()
    } else {
        format!(
            "{:.1}%",
            report.succeeded_invocations as f64 * 100.0 / terminal as f64
        )
    };
    let average_latency = report
        .average_round_latency_ms
        .map_or_else(|| "n/a".to_owned(), |latency| format!("{latency:.0} ms"));
    let maximum_latency = report
        .maximum_round_latency_ms
        .map_or_else(|| "n/a".to_owned(), |latency| format!("{latency} ms"));
    format!(
        "Reliability status (all users, {})\nUsers with activity: {}\nInvocations: {} ({} succeeded, {} failed, {} active)\nSuccess rate: {success_rate}\nRetry attempts: {}\nModel rounds: {} ({} failed)\nRound latency: {average_latency} average, {maximum_latency} maximum\nFailures: {}\nModels: {}",
        report.window.as_str(),
        report.users,
        report.invocations,
        report.succeeded_invocations,
        report.failed_invocations,
        report.active_invocations,
        report.retry_attempts,
        report.rounds,
        report.failed_rounds,
        groups(&report.failures),
        groups(&report.models),
    )
}

fn groups(groups: &[UsageGroup]) -> String {
    if groups.is_empty() {
        return "none".to_owned();
    }
    groups
        .iter()
        .map(|group| format!("{} ({})", group.label, group.count))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn api_tokens(tokens: &[ApiTokenMetadata], now: DateTime<Utc>) -> String {
    if tokens.is_empty() {
        return "No API tokens.".to_owned();
    }

    tokens
        .iter()
        .map(|token| {
            let status = token_status(token, now);
            format!(
                "{} | {} | {status} | created {} | expires {}",
                token.id,
                token.label,
                token.created_at.format("%Y-%m-%d"),
                token.expires_at.format("%Y-%m-%d")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn token_status(token: &ApiTokenMetadata, now: DateTime<Utc>) -> &'static str {
    if token.revoked_at.is_some() {
        "revoked"
    } else if token.expires_at <= now {
        "expired"
    } else {
        "active"
    }
}

/// API tokens to create or revoke, from `/token`.
pub(crate) fn api_token_window(
    tokens: &[ApiTokenMetadata],
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window = Window::new("API tokens", "/token").item(
        WindowItem::new("New token")
            .detail("The secret is shown once, in the chat.")
            .action(
                WindowAction::new("Create", "/token create ", After::Close)
                    .asking("Label, such as work laptop", ""),
            ),
    );
    for token in tokens {
        let status = token_status(token, now);
        let mut item = WindowItem::new(one_line(&token.label))
            .meta(if status == "active" {
                format!("expires {}", short_time(token.expires_at, timezone, now))
            } else {
                status.to_owned()
            })
            .detail(format!(
                "Created {} · Token {}",
                short_time(token.created_at, timezone, now),
                token.id
            ));
        if status == "active" {
            item = item.action(
                WindowAction::new(
                    "Revoke",
                    format!("/token revoke {} confirm", token.id),
                    After::Refresh,
                )
                .confirmed(),
            );
        }
        window = window.item(item);
    }
    window
}

pub(crate) fn calendar_event_line(event: &CalendarEvent, timezone: Tz) -> String {
    let when = if event.all_day {
        format!(
            "{} all day",
            event.starts_at.with_timezone(&timezone).date_naive()
        )
    } else {
        format!(
            "{} to {}",
            event.starts_at.with_timezone(&timezone).to_rfc3339(),
            event.ends_at.with_timezone(&timezone).to_rfc3339(),
        )
    };
    format!(
        "{} | {} | {} | {}",
        event.id,
        when,
        today_preview(&event.source_name),
        today_preview(&event.title),
    )
}

/// Approvals as the owner reads them: what would happen and until when it can be decided. The
/// id travels beside the text for buttons and commands; nobody needs to read it.
pub(crate) fn approvals(
    approvals: Vec<ApprovalSummary>,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Vec<PresentedApproval> {
    approvals
        .into_iter()
        .map(|approval| {
            let detail = if approval.status == "pending_decision" {
                format!(
                    "Expires {}",
                    expiry(approval.expires_at_unix, timezone, now)
                )
            } else {
                format!("Execution: {}", approval.status)
            };
            let text = format!("{}\n{}", approval.summary, detail);
            PresentedApproval {
                id: approval.id,
                display: PlainDisplay::one(text),
            }
        })
        .collect()
}

pub(crate) fn approval_audit(
    events: &[ApprovalAuditEvent],
    window: &str,
    all_users: bool,
    timezone: Tz,
) -> String {
    let scope = if all_users { "system" } else { "your account" };
    let mut output = format!("Approval events for {scope} ({window})");
    if events.is_empty() {
        output.push_str("\nNo approval events recorded.");
        return output;
    }
    for event in events {
        let occurred_at = DateTime::from_timestamp(event.occurred_at_unix, 0).map_or_else(
            || "unknown".to_owned(),
            |value| value.with_timezone(&timezone).to_rfc3339(),
        );
        let owner = if all_users {
            format!(" owner={}", event.owner_id)
        } else {
            String::new()
        };
        let attempt = event
            .attempt_number
            .map_or_else(String::new, |value| format!(" attempt={value}"));
        let failure = event
            .failure_kind
            .as_deref()
            .map_or_else(String::new, |value| {
                format!(" failure={}", safe_metadata(value))
            });
        output.push_str(&format!(
            "\n{occurred_at}{owner} approval={} run={} invocation={} event={} actor={}/{}{attempt}{failure}",
            safe_metadata(&event.approval_id),
            safe_metadata(&event.tool_run_id),
            safe_metadata(&event.model_invocation_id),
            safe_metadata(&event.event_type),
            safe_metadata(&event.actor_transport),
            safe_metadata(&event.actor_method),
        ));
    }
    output
}

/// Text for one row of a window: safe to show, on one line, and not too long.
pub(crate) fn one_line(value: &str) -> String {
    let joined = value.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&safe_content(&joined), 120)
}

/// When an approval stops waiting for a decision, read at a glance.
fn expiry(expires_at_unix: i64, timezone: Tz, now: DateTime<Utc>) -> String {
    DateTime::from_timestamp(expires_at_unix, 0)
        .map_or_else(|| "unknown".to_owned(), |at| short_time(at, timezone, now))
}

/// A time as the owner reads it at a glance: "Aug 20 07:00", with the year when it isn't this
/// year.
pub(crate) fn short_time(at: DateTime<Utc>, timezone: Tz, now: DateTime<Utc>) -> String {
    use chrono::Datelike;
    let local = at.with_timezone(&timezone);
    if local.year() == now.with_timezone(&timezone).year() {
        local.format("%b %-d %H:%M").to_string()
    } else {
        local.format("%b %-d %Y %H:%M").to_string()
    }
}

pub(crate) fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let preview = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

pub(crate) fn safe_metadata(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                '?'
            } else {
                character
            }
        })
        .collect()
}

pub(crate) fn safe_content(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '\n' => '\n',
            '\t' => ' ',
            character if character.is_control() => '?',
            character => character,
        })
        .collect()
}

pub(crate) fn truncate_utf8_bytes(mut value: String, maximum: usize) -> String {
    if value.len() <= maximum {
        return value;
    }
    let suffix = "\nAdditional details omitted.";
    let mut end = maximum.saturating_sub(suffix.len()).min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value.push_str(suffix);
    value
}

pub(crate) fn append_bounded_suffix(mut value: String, maximum: usize, suffix: &str) -> String {
    let mut end = maximum.saturating_sub(suffix.len()).min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    value.push_str(suffix);
    value
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use crate::{
        api_token::{ApiTokenId, ApiTokenMetadata},
        automation::{
            AgentRoutineDashboardItem, AgentRoutineHealth, AgentRunTrigger, AutomationStatus,
        },
        conversation::{ApprovalAuditEvent, ApprovalSummary},
        identity::UserId,
        reminder::{Reminder, ReminderStatus},
        today::{TodaySnapshot, TodaySources},
        todo::{CompletedTodo, Todo, TodoId, TodoPriority, TodoStatus},
        transport::test_delivery_target,
    };

    use super::*;

    #[test]
    fn formats_api_token_metadata_without_credentials() {
        let now = Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).single().unwrap();
        let id = ApiTokenId::try_from("550e8400-e29b-41d4-a716-446655440000").unwrap();
        let output = api_tokens(
            &[
                ApiTokenMetadata {
                    id,
                    label: "work laptop".into(),
                    created_at: now,
                    expires_at: now + chrono::TimeDelta::days(90),
                    revoked_at: None,
                },
                ApiTokenMetadata {
                    id,
                    label: "old token".into(),
                    created_at: now,
                    expires_at: now,
                    revoked_at: Some(now),
                },
            ],
            now,
        );

        assert!(output.contains("work laptop | active"));
        assert!(output.contains("old token | revoked"));
        assert!(!output.contains("amx_v1"));
        assert_eq!(api_tokens(&[], now), "No API tokens.");
    }

    #[test]
    fn presents_approval_expiry_in_the_users_timezone() {
        let values = approvals(
            vec![ApprovalSummary {
                id: "approval-1".into(),
                summary: "Cancel reminder".into(),
                expires_at_unix: 1_786_000_000,
                status: "pending_decision".into(),
            }],
            chrono_tz::America::New_York,
            DateTime::from_timestamp(1_785_990_000, 0).unwrap(),
        );

        assert_eq!(values[0].id, "approval-1");
        assert_eq!(
            values[0].display.render(),
            "Cancel reminder\nExpires Aug 6 03:06",
            "readable, in the owner's timezone, without the id"
        );
    }

    #[test]
    fn formats_content_free_approval_audit_metadata() {
        let text = approval_audit(
            &[ApprovalAuditEvent {
                sequence: 7,
                owner_id: 42,
                approval_id: "approval-1".into(),
                tool_run_id: "run-1".into(),
                model_invocation_id: "invocation-1".into(),
                event_type: "retry_scheduled".into(),
                actor_transport: "system".into(),
                actor_method: "executor\u{1b}".into(),
                attempt_number: Some(1),
                failure_kind: Some("rate_limited".into()),
                occurred_at_unix: 1_786_000_000,
            }],
            "7d",
            true,
            chrono_tz::America::New_York,
        );

        assert!(text.contains("owner=42"));
        assert!(text.contains("approval=approval-1"));
        assert!(text.contains("event=retry_scheduled"));
        assert!(text.contains("failure=rate_limited"));
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn today_groups_bounded_local_work_without_a_model() {
        let now = Utc
            .with_ymd_and_hms(2026, 8, 20, 12, 0, 0)
            .single()
            .unwrap();
        let base = Todo {
            id: TodoId::new(),
            user_id: UserId::from_i64(1),
            revision: 1,
            title: "Finish report".to_owned(),
            notes: None,
            status: TodoStatus::Open,
            priority: TodoPriority::High,
            due_at: Some(now + chrono::TimeDelta::hours(1)),
            notification: None,
            created_at: now,
            updated_at: now,
        };
        let mut overdue = base.clone();
        overdue.id = TodoId::new();
        overdue.title = "Overdue task".to_owned();
        overdue.due_at = Some(now - chrono::TimeDelta::hours(1));
        let mut completed_todo = base.clone();
        completed_todo.id = TodoId::new();
        completed_todo.title = "Shipped feature".to_owned();
        completed_todo.status = TodoStatus::Completed;
        let reminder = Reminder {
            id: uuid::Uuid::new_v4(),
            user_id: UserId::from_i64(1),
            delivery_target: test_delivery_target("owner"),
            content: "Call the dentist".to_owned(),
            creation_idempotency_key: "create".to_owned(),
            cancellation_idempotency_key: None,
            due_at: now + chrono::TimeDelta::hours(2),
            status: ReminderStatus::Pending,
            created_at: now,
            delivered_at: None,
            failed_at: None,
            cancelled_at: None,
        };
        let approvals = [ApprovalSummary {
            id: "approval-id".to_owned(),
            summary: "Send update".to_owned(),
            expires_at_unix: (now + chrono::TimeDelta::hours(1)).timestamp(),
            status: "pending".to_owned(),
        }];
        let routines = [AgentRoutineDashboardItem {
            routine_id: "routine-id".to_owned(),
            routine_status: AutomationStatus::Active,
            health: AgentRoutineHealth::Degraded,
            next_run_at: None,
            latest_run_id: None,
            latest_run_status: Some("failed".to_owned()),
            latest_run_trigger: Some(AgentRunTrigger::Scheduled),
            latest_run_at: Some(now),
            recent_run_count: 1,
            recent_delivered_count: 0,
            recent_failed_count: 1,
            pending_action_count: 0,
        }];
        let output = today(
            &TodaySnapshot::build(
                TodaySources {
                    todos: vec![base, overdue],
                    completed: vec![CompletedTodo {
                        todo: completed_todo,
                        completed_at: now,
                    }],
                    reminders: vec![reminder],
                    approvals: approvals.into(),
                    routine_actions: Vec::new(),
                    routines: routines.into(),
                    projects: Vec::new(),
                    calendar: crate::calendar::CalendarAgenda {
                        events: Vec::new(),
                        conflicts: Vec::new(),
                        free_windows: Vec::new(),
                        sync_attention: Vec::new(),
                    },
                },
                chrono_tz::America::New_York,
                now,
            ),
            now,
        );

        assert!(output.starts_with("Today — 2026-08-20 (America/New_York)"));
        assert!(output.contains("Approval: Send update | expires Aug 20 "));
        assert!(!output.contains("approval-id"));
        assert!(output.contains("Routine routine-id | degraded"));
        assert!(output.contains("OVERDUE\n- "));
        assert!(output.contains("DUE TODAY\n- "));
        assert!(output.contains("Call the dentist"));
        assert!(output.contains("Shipped feature"));
    }

    #[test]
    fn token_windows_create_and_revoke_only_active_tokens() {
        use crate::api_token::{ApiTokenId, ApiTokenMetadata};
        let now = Utc::now();
        let token = |revoked: bool| ApiTokenMetadata {
            id: ApiTokenId::try_from(uuid::Uuid::new_v4().to_string().as_str()).unwrap(),
            label: "laptop".into(),
            created_at: now,
            expires_at: now + chrono::TimeDelta::days(30),
            revoked_at: revoked.then_some(now),
        };
        let window = api_token_window(&[token(false), token(true)], chrono_tz::UTC, now);
        crate::command::window::assert_commands_parse(&window);
        assert_eq!(window.items[0].actions[0].after, After::Close);
        assert!(window.items[1].actions[0].confirm);
        assert_eq!(window.items[2].meta.as_deref(), Some("revoked"));
        assert!(window.items[2].actions.is_empty());
    }
}
