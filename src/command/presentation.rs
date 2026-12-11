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

/// Who reads the Today text. The owner sees what things are and when; the model also needs each
/// item's id to act on it through its tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reader {
    Owner,
    Model,
}

impl Reader {
    /// `line`, led by `id` when the model is reading.
    fn line(self, id: impl std::fmt::Display, line: String) -> String {
        match self {
            Self::Owner => line,
            Self::Model => format!("{id} | {line}"),
        }
    }
}

pub(crate) fn today(snapshot: &TodaySnapshot, reader: Reader, now: DateTime<Utc>) -> String {
    let timezone = snapshot.timezone;
    let time = |at: DateTime<Utc>| short_time(at, timezone, now);
    let clock = |at: DateTime<Utc>| at.with_timezone(&timezone).format("%H:%M").to_string();
    let attention = snapshot
        .attention
        .iter()
        .map(|item| match item {
            TodayAttention::Approval(approval) => format!(
                "Approval: {} | expires {}",
                today_preview(&approval.summary),
                short_unix_time(approval.expires_at_unix, timezone, now),
            ),
            TodayAttention::RoutineAction(action) => reader.line(
                &action.id,
                format!(
                    "Routine action: {} | {} | {}",
                    today_preview(&action.summary),
                    action.tool_name,
                    action.risk,
                ),
            ),
            TodayAttention::Routine(routine) => reader.line(
                &routine.routine_id,
                format!(
                    "Routine: {} | {}",
                    today_preview(&routine.goal),
                    routine.health.as_str()
                ),
            ),
        })
        .collect::<Vec<_>>();
    let todo_line = |todo: &Todo| {
        let due = todo.due_at.map_or_else(
            || "no due date".to_owned(),
            |due| format!("due {}", time(due)),
        );
        reader.line(
            todo.id,
            format!(
                "{} | {} | {due}",
                today_preview(&todo.title),
                todo.priority.as_str()
            ),
        )
    };
    let overdue = snapshot.overdue.iter().map(todo_line).collect::<Vec<_>>();
    let due_today = snapshot.due_today.iter().map(todo_line).collect::<Vec<_>>();
    let focus = snapshot.focus.iter().map(todo_line).collect::<Vec<_>>();
    let reminders = snapshot
        .reminders
        .iter()
        .map(|reminder| {
            reader.line(
                reminder.id,
                format!(
                    "{} | {}",
                    time(reminder.due_at),
                    today_preview(&reminder.content)
                ),
            )
        })
        .collect::<Vec<_>>();
    let completed = snapshot
        .completed
        .iter()
        .map(|completed| {
            reader.line(
                completed.todo.id,
                format!(
                    "{} | {}",
                    clock(completed.completed_at),
                    today_preview(&completed.todo.title)
                ),
            )
        })
        .collect::<Vec<_>>();
    let projects = snapshot
        .projects
        .iter()
        .map(|item| {
            let next_action = item.next_action.as_ref().map_or_else(
                || "no next action".to_owned(),
                |todo| match reader {
                    Reader::Owner => format!("next: {}", today_preview(&todo.title)),
                    Reader::Model => {
                        format!("next {} | {}", todo.todo_id, today_preview(&todo.title))
                    }
                },
            );
            reader.line(
                item.health.project.id,
                format!(
                    "{} | {} | overdue {} | routine attention {} | {}",
                    today_preview(&item.health.project.name),
                    item.status.as_str(),
                    item.health.overdue_todos,
                    item.health.attention_routines,
                    next_action,
                ),
            )
        })
        .collect::<Vec<_>>();
    let calendar = snapshot
        .calendar
        .events
        .iter()
        .map(|event| reader.line(event.id, calendar_event_line(event, timezone, now)))
        .collect::<Vec<_>>();
    let event_title = |id: uuid::Uuid| {
        snapshot
            .calendar
            .events
            .iter()
            .find(|event| event.id == id)
            .map_or_else(
                || "an event".to_owned(),
                |event| today_preview(&event.title),
            )
    };
    let calendar_conflicts = snapshot
        .calendar
        .conflicts
        .iter()
        .map(|conflict| {
            format!(
                "{} overlaps {} | {}–{}",
                event_title(conflict.first_event_id),
                event_title(conflict.second_event_id),
                clock(conflict.starts_at),
                clock(conflict.ends_at),
            )
        })
        .collect::<Vec<_>>();
    let calendar_sync = snapshot
        .calendar
        .sync_attention
        .iter()
        .map(|attention| {
            reader.line(
                attention.source_id,
                format!(
                    "{} | {} | attempt {}",
                    today_preview(&attention.source_name),
                    attention.status.as_str(),
                    attention.attempt,
                ),
            )
        })
        .collect::<Vec<_>>();

    let mut output = format!(
        "Today — {} ({})",
        snapshot.local_date.format("%A, %b %-d"),
        timezone.name()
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
    truncate_utf8_bytes(today(snapshot, Reader::Owner, now), DELIVERY_CONTENT_BYTES)
}

pub(crate) fn today_delivery_settings(
    delivery: Option<&Automation>,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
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
                .map(|date| short_date(date, now.with_timezone(&timezone).date_naive()))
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
            .map(|at| short_time(at, timezone, now))
            .unwrap_or_else(|| "none".to_owned()),
        attention,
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

pub(crate) fn api_tokens(tokens: &[ApiTokenMetadata], timezone: Tz, now: DateTime<Utc>) -> String {
    if tokens.is_empty() {
        return "No API tokens.".to_owned();
    }

    tokens
        .iter()
        .map(|token| {
            let status = token_status(token, now);
            format!(
                "{} | {status} | created {} | expires {}",
                one_line(&token.label),
                short_time(token.created_at, timezone, now),
                short_time(token.expires_at, timezone, now),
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
                "Created {}",
                short_time(token.created_at, timezone, now)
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

/// One calendar event: when, which calendar, and what.
pub(crate) fn calendar_event_line(
    event: &CalendarEvent,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let starts = event.starts_at.with_timezone(&timezone);
    let when = if event.all_day {
        format!(
            "{} all day",
            short_date(
                starts.date_naive(),
                now.with_timezone(&timezone).date_naive()
            )
        )
    } else {
        format!(
            "{} to {}",
            short_time(event.starts_at, timezone, now),
            event.ends_at.with_timezone(&timezone).format("%H:%M"),
        )
    };
    format!(
        "{} | {} | {}",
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
                    short_unix_time(approval.expires_at_unix, timezone, now)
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

/// Approval execution events, grouped by approval. The audit is content-free, so approvals are
/// numbered in the order they first appear rather than named.
pub(crate) fn approval_audit(
    events: &[ApprovalAuditEvent],
    window: &str,
    all_users: bool,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let scope = if all_users { "system" } else { "your account" };
    let mut output = format!("Approval events for {scope} ({window})");
    if events.is_empty() {
        output.push_str("\nNo approval events recorded.");
        return output;
    }
    let mut approvals: Vec<(&str, Vec<&ApprovalAuditEvent>)> = Vec::new();
    for event in events {
        match approvals
            .iter_mut()
            .find(|(approval, _)| *approval == event.approval_id)
        {
            Some((_, grouped)) => grouped.push(event),
            None => approvals.push((&event.approval_id, vec![event])),
        }
    }
    for (number, (_, grouped)) in approvals.iter().enumerate() {
        let owner = if all_users {
            format!(" (owner {})", grouped[0].owner_id)
        } else {
            String::new()
        };
        output.push_str(&format!("\n\nApproval {}{owner}", number + 1));
        for event in grouped {
            let attempt = event
                .attempt_number
                .map_or_else(String::new, |value| format!(" | attempt {value}"));
            let failure = event
                .failure_kind
                .as_deref()
                .map_or_else(String::new, |value| {
                    format!(" | failure {}", safe_metadata(value))
                });
            output.push_str(&format!(
                "\n- {} | {} | by {}/{}{attempt}{failure}",
                short_unix_time(event.occurred_at_unix, timezone, now),
                safe_metadata(&event.event_type),
                safe_metadata(&event.actor_transport),
                safe_metadata(&event.actor_method),
            ));
        }
    }
    output
}

/// Text for one row of a window: safe to show, on one line, and not too long.
pub(crate) fn one_line(value: &str) -> String {
    let joined = value.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&safe_content(&joined), 120)
}

pub(crate) use super::readable::{short_date, short_time, short_unix_time};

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
            chrono_tz::UTC,
            now,
        );

        crate::command::readable::assert_readable(&output);
        assert!(
            output.contains("work laptop | active | created Aug 5 12:00 | expires Nov 3 12:00")
        );
        assert!(output.contains("old token | revoked"));
        assert!(!output.contains("amx_v1"));
        assert_eq!(api_tokens(&[], chrono_tz::UTC, now), "No API tokens.");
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
    fn approval_audit_groups_content_free_events_by_numbered_approval() {
        let event = |approval_id: &str, event_type: &str, at: i64| ApprovalAuditEvent {
            sequence: 7,
            owner_id: 42,
            approval_id: approval_id.into(),
            tool_run_id: "6f1c1c55-34a5-4c39-9a59-3a8f0a7c2b10".into(),
            model_invocation_id: "8d0b1e55-34a5-4c39-9a59-3a8f0a7c2b10".into(),
            event_type: event_type.into(),
            actor_transport: "system".into(),
            actor_method: "executor\u{1b}".into(),
            attempt_number: Some(1),
            failure_kind: Some("rate_limited".into()),
            occurred_at_unix: at,
        };
        let first = "a2915a85-2bb1-41bd-a705-10fdfc85b7d6";
        let second = "b2915a85-2bb1-41bd-a705-10fdfc85b7d6";
        let at = 1_786_000_000;
        let now = DateTime::from_timestamp(at, 0).unwrap();
        let text = approval_audit(
            &[
                event(first, "retry_scheduled", at),
                event(second, "executed", at),
                event(first, "executed", at + 60),
            ],
            "7d",
            true,
            chrono_tz::America::New_York,
            now,
        );

        crate::command::readable::assert_readable(&text);
        assert!(text.contains(
            "\n\nApproval 1 (owner 42)\n- Aug 6 03:06 | retry_scheduled | by system/executor? | attempt 1 | failure rate_limited\n- Aug 6 03:07 | executed"
        ));
        assert!(text.contains("\n\nApproval 2 (owner 42)\n- Aug 6 03:06 | executed"));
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
            goal: "Check the news".to_owned(),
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
        let snapshot = TodaySnapshot::build(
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
        );
        let output = today(&snapshot, Reader::Owner, now);

        crate::command::readable::assert_readable(&output);
        assert!(output.starts_with("Today — Thursday, Aug 20 (America/New_York)"));
        assert!(output.contains("Approval: Send update | expires Aug 20 "));
        assert!(!output.contains("approval-id"));
        assert!(output.contains("Routine: Check the news | degraded"));
        assert!(!output.contains("routine-id"));
        assert!(output.contains("OVERDUE\n- "));
        assert!(output.contains("DUE TODAY\n- "));
        assert!(output.contains("Call the dentist"));
        assert!(output.contains("Shipped feature"));

        // The model reads the same items with the ids it needs to act on them.
        let for_model = today(&snapshot, Reader::Model, now);
        assert!(for_model.contains("routine-id | Routine: Check the news | degraded"));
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
