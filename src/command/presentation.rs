use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    api_token::ApiTokenMetadata,
    automation::{
        AgentActionSummary, AgentRoutine, AgentRoutineDashboardItem, AgentRoutineHealth,
        AgentRunActivity, AgentRunActivityDetail, Automation, AutomationStatus, RecurrenceKind,
        RecurrenceRule,
    },
    behavior::BehaviorSettings,
    calendar::{CalendarAgenda, CalendarEvent, CalendarSource},
    conversation::{ApprovalAuditEvent, ApprovalSummary, ConversationStatus, ConversationSummary},
    follow_up::FollowUp,
    memory::{MemoryOrigin, MemoryRecord},
    model::{ModelProfile, ModelProvider, catalog::SelectableModels},
    observability::{UsageGroup, UsageReport},
    proactive::ProactiveSettings,
    project::{Project, ProjectDetails, ProjectHealth, ProjectReviewItem},
    reminder::{Reminder, ReminderStatus},
    skill::{Skill, SkillRevisionInfo, SkillSummary},
    today::{TodayAttention, TodaySnapshot},
    todo::{Todo, TodoDetails, TodoStatus},
};

use super::outcome::{PlainDisplay, PresentedApproval};

const TODAY_SECTION_LIMIT: usize = 5;
const TODAY_ATTENTION_LIMIT: usize = 8;
const TODAY_PREVIEW_CHARS: usize = 120;
const DELIVERY_CONTENT_BYTES: usize = 4_096;

pub(crate) fn today(snapshot: &TodaySnapshot) -> String {
    let attention = snapshot
        .attention
        .iter()
        .map(|item| match item {
            TodayAttention::Approval(approval) => format!(
                "Approval {} | expires {} | {}",
                approval.id,
                DateTime::from_timestamp(approval.expires_at_unix, 0)
                    .map(|value| value.with_timezone(&snapshot.timezone).to_rfc3339())
                    .unwrap_or_else(|| "invalid".to_owned()),
                today_preview(&approval.summary),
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

pub(crate) fn today_delivery(snapshot: &TodaySnapshot) -> String {
    truncate_utf8_bytes(today(snapshot), DELIVERY_CONTENT_BYTES)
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
        recurrence(delivery),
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

fn today_preview(value: &str) -> String {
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

pub(crate) fn companion(settings: &BehaviorSettings, now: DateTime<Utc>) -> String {
    let low_energy = settings.low_energy_until.map_or_else(
        || "off".to_owned(),
        |until| {
            if settings.low_energy_active(now) {
                format!("on until {}", until.to_rfc3339())
            } else {
                "off".to_owned()
            }
        },
    );
    format!(
        "Companion profile: {}\nLow-energy mode: {low_energy}",
        settings.profile.as_str()
    )
}

pub(crate) fn usage(report: &UsageReport) -> String {
    let cost = report
        .reported_cost_usd
        .map_or_else(|| "unavailable".to_owned(), |cost| format!("${cost:.6}"));
    format!(
        "Usage ({})\nInvocations: {} ({} succeeded, {} failed, {} active, {} retries)\nModel rounds: {}\nTool calls: {}\nTokens: {} input + {} output = {} total ({}/{} rounds reported usage)\nProvider-reported cost: {cost} ({}/{} rounds reported cost)\nModels: {}",
        report.window.as_str(),
        report.invocations,
        report.succeeded_invocations,
        report.failed_invocations,
        report.active_invocations,
        report.retry_attempts,
        report.rounds,
        report.tool_calls,
        report.prompt_tokens,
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

const REMINDER_PREVIEW_CHARS: usize = 80;
const MEMORY_PREVIEW_CHARS: usize = 96;
const MAX_MEMORY_LIST_BYTES: usize = 8 * 1024;
const TODO_PREVIEW_CHARS: usize = 96;
const MAX_TODO_LIST_BYTES: usize = 8 * 1024;
const MAX_PROJECT_OUTPUT_BYTES: usize = 8 * 1024;
const MAX_TODO_DETAILS_BYTES: usize = 12 * 1024;
const AUTOMATION_PREVIEW_CHARS: usize = 96;

pub(crate) fn api_tokens(tokens: &[ApiTokenMetadata], now: DateTime<Utc>) -> String {
    if tokens.is_empty() {
        return "No API tokens.".to_owned();
    }

    tokens
        .iter()
        .map(|token| {
            let status = if token.revoked_at.is_some() {
                "revoked"
            } else if token.expires_at <= now {
                "expired"
            } else {
                "active"
            };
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

pub(crate) fn history_matches(matches: &[crate::conversation::search::HistoryMatch]) -> String {
    if matches.is_empty() {
        return "No matching conversation messages.".to_owned();
    }
    matches
        .iter()
        .map(|hit| {
            let excerpt = hit.excerpt.replace(char::is_control, " ");
            format!(
                "{} UTC | {}\n“{}”\n/history exchange {}\n/history open {}",
                hit.date_utc, hit.role, excerpt, hit.message_id, hit.conversation_id
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// An opened exchange, quoted, with the selected message marked.
pub(crate) fn exchange(exchange: &crate::conversation::search::Exchange) -> String {
    let mut output = format!("Conversation {}", exchange.conversation_id);
    for message in &exchange.messages {
        let marker = if message.message_id == exchange.message_id {
            "> "
        } else {
            ""
        };
        output.push_str(&format!(
            "\n\n{marker}{} UTC | {}\n“{}”",
            message.date_utc,
            message.role,
            safe_content(&message.content)
        ));
    }
    output.push_str(&format!("\n\n/history open {}", exchange.conversation_id));
    output
}

pub(crate) fn history(conversations: &[ConversationSummary]) -> String {
    if conversations.is_empty() {
        return "No conversation history yet.".to_owned();
    }

    let lines = conversations
        .iter()
        .map(|conversation| {
            let status = match conversation.status {
                ConversationStatus::Active => "active",
                ConversationStatus::Archived => "archived",
            };
            let timestamp = DateTime::<Utc>::from_timestamp(conversation.updated_at_unix, 0)
                .map(|value| value.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| "invalid timestamp".to_owned());
            let preview = conversation
                .preview
                .as_deref()
                .map(|preview| preview.replace(['\r', '\n'], " "))
                .unwrap_or_else(|| "(empty)".to_owned());
            format!(
                "{}\n{timestamp} | {status} | {} messages\n{preview}",
                conversation.id, conversation.message_count
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    format!("Recent conversations:\n\n{lines}")
}

pub(crate) fn providers(providers: &[ModelProvider]) -> String {
    if providers.is_empty() {
        return "No model providers are configured.".to_owned();
    }
    providers
        .iter()
        .map(|provider| {
            format!(
                "{}: {} {} ({})",
                provider.name,
                provider.kind.as_str(),
                provider.base_url,
                if provider.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn selectable_models(models: &SelectableModels) -> String {
    let choices = models
        .models
        .iter()
        .map(selectable_model)
        .collect::<Vec<_>>()
        .join("\n");
    format!("{}\n{choices}", selectable_models_heading(models))
}

pub(crate) const fn selectable_models_heading(models: &SelectableModels) -> &'static str {
    if models.selection_unavailable {
        "Your selected model is unavailable. Choose another with /model set <alias>, or use /model reset."
    } else if models.follows_default {
        "Available models (following administrator default):"
    } else {
        "Available models:"
    }
}

/// One model as listed by /model: alias, capabilities, and status markers.
pub(crate) fn selectable_model(model: &crate::model::catalog::SelectableModel) -> String {
    let mut markers = Vec::new();
    if model.unlisted {
        markers.push("not in latest provider list");
    }
    if model.is_current {
        markers.push("current");
    }
    if model.is_default {
        markers.push("default");
    }
    let marker = if markers.is_empty() {
        String::new()
    } else {
        format!(" ({})", markers.join(", "))
    };
    format!(
        "{} [{}]{marker}",
        model.alias,
        model.capabilities.names().join(",")
    )
}

pub(crate) fn discovered_models(
    source: &str,
    list: &crate::model::discovery::BrowseResult,
    query: &str,
    tools: bool,
    page: usize,
    enabled: &SelectableModels,
) -> super::outcome::CommandOutcome {
    let query = query.to_lowercase();
    let matches: Vec<_> = list
        .models
        .iter()
        .filter(|m| {
            (!tools
                || m.capabilities
                    .as_deref()
                    .is_some_and(|s| s.split(',').any(|c| c == "tools")))
                && (m.id.to_lowercase().contains(&query)
                    || m.name
                        .as_ref()
                        .is_some_and(|n| n.to_lowercase().contains(&query)))
        })
        .collect();
    const PAGE_SIZE: usize = 6;
    let date = DateTime::<Utc>::from_timestamp(list.fetched_at, 0)
        .map(|d| d.to_rfc3339())
        .unwrap_or_default();
    let mut lines = vec![format!(
        "{source} · {} matches · page {page}/{} · fetched {date}",
        matches.len(),
        matches.len().div_ceil(PAGE_SIZE).max(1)
    )];
    if let Some(warning) = list.warning {
        lines.push(format!(
            "Showing cached results: {warning} Retry: /model browse {source} --refresh"
        ));
    }
    let pages = matches.len().div_ceil(PAGE_SIZE);
    // A menu shows the summary lines and lists the models itself.
    let mut menu_lines = lines.clone();
    let mut choices = Vec::new();
    for m in matches
        .into_iter()
        .skip((page - 1).saturating_mul(PAGE_SIZE))
        .take(PAGE_SIZE)
    {
        let limit = |v: Option<u32>| {
            v.map(|n| n.to_string())
                .unwrap_or_else(|| "required".into())
        };
        let key = m.choice(source);
        let existing = enabled
            .models
            .iter()
            .find(|profile| profile.source == source && profile.model_id == m.id);
        let action = existing.map(|profile| format!("/model set {}", profile.alias));
        let details = format!(
            "{}{} | context={} output={} | {}",
            m.id,
            m.name
                .as_ref()
                .filter(|n| *n != &m.id)
                .map(|n| format!(" ({n})"))
                .unwrap_or_default(),
            limit(m.context),
            limit(m.output),
            m.capabilities
                .as_deref()
                .unwrap_or("capabilities unreported; defaults to text"),
        );
        choices.push((
            format!(
                "{details}{}",
                if action.is_some() { " | enabled" } else { "" }
            ),
            action
                .clone()
                .unwrap_or_else(|| format!("/model use {source} {key} ")),
        ));
        lines.push(format!(
            "{key}  {details}{}",
            action
                .map(|cmd| format!(" | already enabled: {cmd}"))
                .unwrap_or_default()
        ));
    }
    let usage = format!(
        "Enable and use: /model use {source} <model-id|choice> [alias] [context=N] [output=N] [caps=...]"
    );
    lines.push(usage.clone());
    menu_lines.push(usage);
    let filter = if tools { " --tools" } else { "" };
    if page < pages {
        choices.push((
            "Next page".into(),
            format!("/model browse {source}{filter} page={} {query}", page + 1),
        ));
    }
    if page > 1 {
        choices.push((
            "Previous page".into(),
            format!("/model browse {source}{filter} page={} {query}", page - 1),
        ));
    }
    choices.push((
        "Search this source".into(),
        format!("/model browse {source}{filter} "),
    ));
    choices.push((
        "Refresh from provider".into(),
        format!("/model browse {source}{filter} --refresh page={page} {query}"),
    ));
    let mut outcome = super::outcome::CommandOutcome::display(lines.join("\n"));
    choices.push((
        "Set up provider credentials".into(),
        format!("/setup {source}"),
    ));
    outcome.model_choices = choices;
    outcome.menu_text = Some(menu_lines.join("\n"));
    outcome
}

pub(crate) fn model_catalog(default: &ModelProfile, models: &[ModelProfile]) -> String {
    models
        .iter()
        .map(|model| {
            let marker = if model.alias == default.alias {
                "default"
            } else if model.enabled && model.provider.enabled {
                "enabled"
            } else {
                "disabled"
            };
            format!(
                "{}: {}/{} [{}] ({marker})",
                model.alias,
                model.provider.name,
                model.model_id,
                model.capabilities.names().join(",")
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn reminders(reminders: &[Reminder], timezone: Tz) -> String {
    if reminders.is_empty() {
        return "No matching reminders.".to_owned();
    }
    reminders
        .iter()
        .map(|reminder| {
            let status = match reminder.status {
                ReminderStatus::Pending => "pending",
                ReminderStatus::Queued => "queued for delivery",
                ReminderStatus::Delivered => "delivered",
                ReminderStatus::Failed => "delivery failed",
                ReminderStatus::Cancelled => "cancelled",
            };
            format!(
                "{} | {} | {} | {}",
                reminder.id,
                reminder.due_at.with_timezone(&timezone).to_rfc3339(),
                status,
                truncate_chars(&reminder.content, REMINDER_PREVIEW_CHARS)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn follow_ups(follow_ups: &[FollowUp], timezone: Tz) -> String {
    if follow_ups.is_empty() {
        return "No follow-ups. Mention something coming up that matters to you and I can offer to check in afterwards.".to_owned();
    }
    let lines = follow_ups
        .iter()
        .map(|follow_up| {
            format!(
                "{} | {} | {} | {}",
                follow_up.id,
                crate::tools::follow_ups::local_label(follow_up.check_in_at, timezone),
                follow_up.topic,
                follow_up.status.as_str()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{lines}\nCancel a scheduled one with /followup cancel <id>.")
}

pub(crate) fn proactive(
    settings: &ProactiveSettings,
    scheduled_follow_ups: u64,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let snooze = settings.snoozed_until.map_or_else(
        || "not snoozed".to_owned(),
        |until| {
            if until <= now {
                "not snoozed".to_owned()
            } else {
                format!(
                    "snoozed until {}",
                    until.with_timezone(&timezone).to_rfc3339()
                )
            }
        },
    );
    format!(
        "Proactive check-ins: {}\nQuiet hours: {}-{} {}\nDaily limit: {}\n{}\nFollow-ups scheduled: {} (see /followup)",
        if settings.enabled { "on" } else { "off" },
        settings.quiet_start.format("%H:%M"),
        settings.quiet_end.format("%H:%M"),
        timezone.name(),
        settings.daily_limit,
        snooze,
        scheduled_follow_ups,
    )
}

pub(crate) fn automations(automations: &[Automation]) -> String {
    if automations.is_empty() {
        return "No matching automations.".to_owned();
    }
    automations
        .iter()
        .map(|automation| {
            format!(
                "{} | r{} | {} | {} | {} | {}",
                automation.id,
                automation.revision,
                automation.status.as_str(),
                recurrence(automation),
                automation
                    .next_run_at
                    .map(|value| value.to_rfc3339())
                    .unwrap_or_else(|| "no next run".to_owned()),
                safe_metadata(&truncate_chars(
                    &automation.content,
                    AUTOMATION_PREVIEW_CHARS,
                ))
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn automation(automation: &Automation) -> String {
    let attention = if automation.status == AutomationStatus::NeedsAttention {
        format!(
            "\nAttention: {} on {}. Resume with earlier, later, or skip.",
            automation
                .attention_reason
                .map(|reason| reason.as_str())
                .unwrap_or("unknown"),
            automation
                .attention_local_date
                .map(|date| date.to_string())
                .unwrap_or_else(|| "unknown date".to_owned())
        )
    } else {
        String::new()
    };
    format!(
        "{}\nRevision: {}\nStatus: {}\nSchedule: {}\nNext run: {}\nText: {}{}",
        automation.id,
        automation.revision,
        automation.status.as_str(),
        recurrence(automation),
        automation
            .next_run_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "none".to_owned()),
        safe_content(&automation.content),
        attention
    )
}

pub(crate) fn agent_routines(routines: &[AgentRoutine]) -> String {
    if routines.is_empty() {
        return "No matching autonomous routines.".to_owned();
    }
    let mut output = String::from("Autonomous routines:");
    for routine in routines {
        let automation = &routine.automation;
        output.push_str(&format!(
            "\n{} | {} | {} | model {} | actions {} | tools {} | last run {} | {}",
            automation.id,
            automation.status.as_str(),
            recurrence(automation),
            routine.model_alias,
            routine.action_policy.as_str(),
            routine.action_scope.as_str(),
            routine
                .latest_run
                .as_ref()
                .map_or("never", |run| run.status.as_str()),
            truncate_chars(&safe_content(&automation.content), 120)
        ));
    }
    output
}

pub(crate) fn agent_routine(routine: &AgentRoutine) -> String {
    let latest_run = routine.latest_run.as_ref().map_or_else(
        || "Last run: never".to_owned(),
        |run| {
            format!(
                "Last run: {} | scheduled {} | attempts {} | model requests {} | tools {}{}",
                run.status,
                run.scheduled_for.to_rfc3339(),
                run.attempt_count,
                run.model_request_count,
                run.tool_call_count,
                run.failure_kind
                    .as_deref()
                    .map_or_else(String::new, |kind| format!(" | failure {kind}"))
            )
        },
    );
    let skill = routine.skill.as_ref().map_or_else(
        || "none".to_owned(),
        |pin| format!("{} (revision {})", pin.name, pin.revision),
    );
    format!(
        "Autonomous routine\nModel: {}\nAction policy: {}\nAction tools: {}\nSkill: {skill}\n{}\n{}",
        routine.model_alias,
        routine.action_policy.as_str(),
        routine.action_scope.as_str(),
        latest_run,
        automation(&routine.automation)
    )
}

pub(crate) fn agent_runs(runs: &[AgentRunActivity]) -> String {
    if runs.is_empty() {
        return "No routine runs.".to_owned();
    }
    let mut output = format!("Routine runs ({})", runs.len());
    for run in runs {
        output.push_str(&format!(
            "\n{} | {} | {} | scheduled {} | attempts {} | proposals {} | delivery {}",
            run.id,
            run.trigger.as_str(),
            run.status,
            run.scheduled_for.to_rfc3339(),
            run.attempt_count,
            run.proposal_count,
            run.delivery_status.as_deref().unwrap_or("not_queued")
        ));
    }
    output
}

pub(crate) fn agent_run(detail: &AgentRunActivityDetail) -> String {
    let run = &detail.run;
    let mut output = format!(
        "Routine run\nID: {}\nRoutine: {}\nTrigger: {}\nStatus: {}\nScheduled: {}\nCreated: {}\nTerminal: {}\nAttempts: {}\nNext retry: {}\nModel requests: {}\nTool calls: {}\nProposals: {}\nDelivery: {}\nFailure: {}",
        run.id,
        run.automation_id,
        run.trigger.as_str(),
        run.status,
        run.scheduled_for.to_rfc3339(),
        run.created_at.to_rfc3339(),
        run.terminal_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "none".to_owned()),
        run.attempt_count,
        run.next_retry_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "none".to_owned()),
        run.model_request_count,
        run.tool_call_count,
        run.proposal_count,
        run.delivery_status.as_deref().unwrap_or("not_queued"),
        run.failure_kind.as_deref().unwrap_or("none")
    );
    if !detail.actions.is_empty() {
        output.push_str("\nActions:");
        for action in &detail.actions {
            output.push_str(&format!(
                "\n{} | {} | {} | {} | attempts {} | failure {}",
                action.id,
                action.tool_name,
                action.risk,
                action.status,
                action.attempt_count,
                action.failure_kind.as_deref().unwrap_or("none")
            ));
        }
    }
    output
}

pub(crate) fn agent_routine_dashboard(items: &[AgentRoutineDashboardItem]) -> String {
    if items.is_empty() {
        return "No active routines.".to_owned();
    }
    let healthy = items
        .iter()
        .filter(|item| {
            matches!(
                item.health,
                AgentRoutineHealth::Ready | AgentRoutineHealth::Healthy
            )
        })
        .count();
    let active = items
        .iter()
        .filter(|item| item.health == AgentRoutineHealth::ActiveRun)
        .count();
    let attention = items.len().saturating_sub(healthy + active);
    let pending_actions: u32 = items.iter().map(|item| item.pending_action_count).sum();
    let mut output = format!(
        "Routine dashboard\n{} healthy | {} running | {} attention | {} pending actions",
        healthy, active, attention, pending_actions
    );
    for item in items {
        output.push_str(&format!(
            "\n\n{} | {} | {}\nNext: {}\nLatest: {} | recent: {} delivered, {} failed, {} total | pending actions: {}",
            item.routine_id,
            item.health.as_str(),
            item.routine_status.as_str(),
            item.next_run_at
                .map(|value| value.to_rfc3339())
                .unwrap_or_else(|| "none".to_owned()),
            match (
                item.latest_run_id.as_deref(),
                item.latest_run_status.as_deref(),
                item.latest_run_trigger,
                item.latest_run_at,
            ) {
                (Some(id), Some(status), Some(trigger), Some(created_at)) => format!(
                    "{id} | {} | {status} | {}",
                    trigger.as_str(),
                    created_at.to_rfc3339()
                ),
                _ => "none".to_owned(),
            },
            item.recent_delivered_count,
            item.recent_failed_count,
            item.recent_run_count,
            item.pending_action_count
        ));
    }
    output
}

pub(crate) fn agent_actions(actions: &[AgentActionSummary], timezone: Tz) -> String {
    if actions.is_empty() {
        return "No matching routine actions.".to_owned();
    }
    let mut output = String::from("Routine actions:");
    for action in actions {
        output.push_str(&format!(
            "\n{} | {} | {} | {} | expires {}",
            action.id,
            action.status,
            action.risk,
            action.tool_name,
            action.expires_at.with_timezone(&timezone).to_rfc3339()
        ));
    }
    output
}

pub(crate) fn agent_action(action: &AgentActionSummary, timezone: Tz) -> String {
    format!(
        "Routine action\nID: {}\nStatus: {}\nTool: {}\nRisk: {}\nAttempts: {}\nCreated: {}\nExpires: {}\nFailure: {}\n\n{}",
        action.id,
        action.status,
        action.tool_name,
        action.risk,
        action.attempt_count,
        action.created_at.with_timezone(&timezone).to_rfc3339(),
        action.expires_at.with_timezone(&timezone).to_rfc3339(),
        action.failure_kind.as_deref().unwrap_or("none"),
        safe_content(&action.summary)
    )
}

fn recurrence(automation: &Automation) -> String {
    schedule(automation.recurrence, automation.timezone)
}

/// A schedule as the owner reads it, such as "daily at 09:00 UTC" or "Mon,Fri at 09:00 UTC".
pub(crate) fn schedule(rule: RecurrenceRule, timezone: Tz) -> String {
    let time = rule.local_time.format("%H:%M");
    match rule.kind {
        RecurrenceKind::Daily => format!("daily at {time} {}", timezone.name()),
        RecurrenceKind::Weekly => {
            let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
                .into_iter()
                .enumerate()
                .filter(|(index, _)| rule.weekdays_mask & (1 << index) != 0)
                .map(|(_, name)| name)
                .collect::<Vec<_>>()
                .join(",");
            format!("{names} at {time} {}", timezone.name())
        }
    }
}

pub(crate) fn memories(memories: &[MemoryRecord], now: DateTime<Utc>) -> String {
    if memories.is_empty() {
        return "No matching memories.".to_owned();
    }
    let mut output = String::from("Recent memories:");
    for memory in memories {
        let preview = memory
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let preview = safe_content(&preview);
        let scope = memory.project.as_ref().map_or_else(String::new, |project| {
            format!(
                " | project {}",
                truncate_chars(&safe_content(&project.name), MEMORY_PREVIEW_CHARS)
            )
        });
        let line = format!(
            "\n{} | {} | {} | {}{scope} | updated {} | {}",
            memory.id,
            memory.state_at(now).as_str(),
            memory.current_origin.as_str(),
            memory.category.as_str(),
            memory.updated_at.to_rfc3339(),
            truncate_chars(&preview, MEMORY_PREVIEW_CHARS)
        );
        if output.len().saturating_add(line.len()) > MAX_MEMORY_LIST_BYTES {
            output.push_str("\nAdditional memories omitted.");
            break;
        }
        output.push_str(&line);
    }
    output
}

/// Why each memory was given to the model for the latest answer.
pub(crate) fn answer_memories(
    answer: Option<&crate::memory::AnswerMemories>,
    timezone: chrono_tz::Tz,
) -> String {
    use crate::memory::{MemoryReason, MemoryState};

    let Some(answer) = answer else {
        return "Nothing has been answered in this conversation yet.".to_owned();
    };
    let answered = answer
        .answered_at
        .with_timezone(&timezone)
        .format("%Y-%m-%d %H:%M");
    if answer.memories.is_empty() {
        return format!("No memories were used for the answer of {answered}.");
    }
    let mut output = format!("Memories used for the answer of {answered}:");
    for memory in &answer.memories {
        let why = match (memory.reason, &memory.project) {
            (MemoryReason::Project, Some(project)) => format!(
                "standing preference of project \"{}\"",
                safe_content(&project.name)
            ),
            (MemoryReason::Project, None) => "standing preference of a project".to_owned(),
            (MemoryReason::Matched, Some(project)) => format!(
                "matched your message; limited to project \"{}\"",
                safe_content(&project.name)
            ),
            (MemoryReason::Matched, None) => "matched your message; general".to_owned(),
        };
        let since = match memory.state {
            MemoryState::Active => "",
            MemoryState::Superseded => " (since replaced)",
            MemoryState::Expired => " (since expired)",
        };
        let preview = memory
            .content
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        output.push_str(&format!(
            "\n- {} | {why}{since} | remembered {} | {}",
            memory.id,
            memory
                .created_at
                .with_timezone(&timezone)
                .format("%Y-%m-%d"),
            truncate_chars(&safe_content(&preview), MEMORY_PREVIEW_CHARS)
        ));
    }
    output.push_str("\nInspect one with /memory show <id>; undo a mistaken correction with /memory undo <id> confirm.");
    truncate_utf8_bytes(output, MAX_MEMORY_LIST_BYTES)
}

pub(crate) fn undone_correction(
    id: crate::memory::MemoryId,
    undone: &crate::memory::UndoneCorrection,
) -> String {
    match undone.restored.as_slice() {
        [] => format!("Deleted memory {id}. It replaced no earlier memory."),
        restored => format!(
            "Deleted memory {id}. These memories apply again: {}",
            restored
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Where a memory applies: everywhere, or only in conversations of its project.
fn memory_applies(memory: &MemoryRecord) -> String {
    match &memory.project {
        None => "Applies: everywhere".to_owned(),
        Some(project) if project.active => format!(
            "Applies: only in project \"{}\" ({})",
            safe_content(&project.name),
            project.id
        ),
        Some(project) => format!(
            "Applies: nowhere while project \"{}\" ({}) is archived",
            safe_content(&project.name),
            project.id
        ),
    }
}

pub(crate) fn memory(memory: &MemoryRecord, now: DateTime<Utc>) -> String {
    let mut fields = vec![
        format!("Memory {}", memory.id),
        format!("Current origin: {}", memory.current_origin.as_str()),
        format!("Created origin: {}", memory.created_origin.as_str()),
        format!("Category: {}", memory.category.as_str()),
        format!("State: {}", memory.state_at(now).as_str()),
        memory_applies(memory),
    ];
    if memory.current_origin == MemoryOrigin::Explicit {
        fields.push("Confidence: user-confirmed".to_owned());
    } else if let Some(confidence) = memory.confidence_millis {
        fields.push(format!(
            "Confidence: {}.{:03}",
            confidence / 1000,
            confidence % 1000
        ));
    }
    if memory.created_origin == MemoryOrigin::Inferred {
        if memory.current_origin == MemoryOrigin::Explicit
            && let Some(confidence) = memory.confidence_millis
        {
            fields.push(format!(
                "Initial inference confidence: {}.{:03}",
                confidence / 1000,
                confidence % 1000
            ));
        }
        if let Some(alias) = &memory.extractor_model_alias {
            fields.push(format!("Extractor alias: {}", safe_metadata(alias)));
        }
        if let Some(version) = &memory.extractor_version {
            fields.push(format!("Extractor version: {}", safe_metadata(version)));
        }
    }
    if let Some(source) = &memory.source {
        fields.push(format!("Source conversation: {}", source.conversation_id));
        fields.push(format!("Source message: {}", source.message_id));
    }
    if let Some(replacement) = memory.superseded_by {
        fields.push(format!("Superseded by: {replacement}"));
    }
    if let Some(expires_at) = memory.expires_at {
        fields.push(format!("Expires: {}", expires_at.to_rfc3339()));
    }
    fields.push(format!("Created: {}", memory.created_at.to_rfc3339()));
    fields.push(format!("Updated: {}", memory.updated_at.to_rfc3339()));
    fields.push(format!("Content:\n{}", safe_content(&memory.content)));
    fields.join("\n")
}

pub(crate) fn todos(todos: &[Todo], timezone: Tz, now: DateTime<Utc>) -> String {
    if todos.is_empty() {
        return "No matching todos.".to_owned();
    }
    let mut output = String::from("Todos:");
    for todo in todos {
        let title = todo.title.split_whitespace().collect::<Vec<_>>().join(" ");
        let line = format!(
            "\n{} | {} | {} | {} | {}",
            todo.id,
            todo.status.as_str(),
            todo.priority.as_str(),
            todo_due(todo, timezone, now),
            truncate_chars(&safe_content(&title), TODO_PREVIEW_CHARS),
        );
        if output.len().saturating_add(line.len()) > MAX_TODO_LIST_BYTES {
            return append_bounded_suffix(
                output,
                MAX_TODO_LIST_BYTES,
                "\nAdditional todos omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn todo(details: &TodoDetails, timezone: Tz, now: DateTime<Utc>) -> String {
    let todo = &details.todo;
    let mut output = format!(
        "Todo {}\nRevision: {}\nStatus: {}\nPriority: {}\nDue: {}\nNotification: {}\nCreated: {}\nUpdated: {}\nTitle:\n{}",
        todo.id,
        todo.revision,
        todo.status.as_str(),
        todo.priority.as_str(),
        todo_due(todo, timezone, now),
        if todo.notification.is_some() {
            "on"
        } else {
            "off"
        },
        todo.created_at.with_timezone(&timezone).to_rfc3339(),
        todo.updated_at.with_timezone(&timezone).to_rfc3339(),
        safe_content(&todo.title),
    );
    if let Some(notes) = &todo.notes {
        output.push_str("\nNotes:\n");
        output.push_str(&safe_content(notes));
    } else {
        output.push_str("\nNotes: none");
    }
    output.push_str("\nHistory:");
    for change in &details.status_history {
        let from = change.from.map_or("created", TodoStatus::as_str);
        let line = format!(
            "\n{} -> {} at {}",
            from,
            change.to.as_str(),
            change.changed_at.with_timezone(&timezone).to_rfc3339(),
        );
        if output.len().saturating_add(line.len()) > MAX_TODO_DETAILS_BYTES {
            output.push_str("\nAdditional history omitted.");
            break;
        }
        output.push_str(&line);
    }
    truncate_utf8_bytes(output, MAX_TODO_DETAILS_BYTES)
}

pub(crate) fn projects(projects: &[Project]) -> String {
    if projects.is_empty() {
        return "No matching projects.".to_owned();
    }
    let mut output = String::from("Projects:");
    for project in projects {
        let line = format!(
            "\n{} | revision {} | {} | {}",
            project.id,
            project.revision,
            project.status.as_str(),
            safe_content(&project.name)
        );
        if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
            return append_bounded_suffix(
                output,
                MAX_PROJECT_OUTPUT_BYTES,
                "\nAdditional projects omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn skills(skills: &[SkillSummary]) -> String {
    if skills.is_empty() {
        return "No skills yet. Ask the assistant to save a way of doing something, like \"compare the next listing the same way\".".to_owned();
    }
    let mut output = String::from("Skills (run one with /skill run <name> [request]):");
    for skill in skills {
        output.push_str(&format!(
            "\n{} | revision {} | {}",
            skill.name,
            skill.revision,
            safe_content(&skill.description)
        ));
    }
    output
}

pub(crate) fn skill(skill: &Skill, timezone: Tz) -> String {
    format!(
        "Skill {}\nRevision: {}\nUpdated: {}\nDescription: {}\nInstructions:\n{}",
        skill.name,
        skill.revision,
        skill.updated_at.with_timezone(&timezone).to_rfc3339(),
        safe_content(&skill.description),
        safe_content(&skill.instructions),
    )
}

pub(crate) fn skill_diff(old: &Skill, new: &Skill) -> String {
    let mut text = format!(
        "Skill {}: revision {} → {}",
        new.name, old.revision, new.revision
    );
    if old.description != new.description {
        text.push_str(&format!(
            "\nDescription: {} → {}",
            old.description, new.description
        ));
    }
    match crate::skill::diff::line_diff(&old.instructions, &new.instructions) {
        Some(changes) => text.push_str(&format!("\n{changes}")),
        None => text.push_str("\nInstructions are identical."),
    }
    text
}

pub(crate) fn skill_history(name: &str, revisions: &[SkillRevisionInfo], timezone: Tz) -> String {
    let mut output = format!("Skill {name} history (newest first):");
    for revision in revisions {
        let restored = revision
            .restored_from
            .map(|from| format!(" | restored from {from}"))
            .unwrap_or_default();
        output.push_str(&format!(
            "\nrevision {} | {}{restored} | {}",
            revision.revision,
            revision.created_at.with_timezone(&timezone).to_rfc3339(),
            safe_content(&revision.description)
        ));
    }
    output
}

pub(crate) fn project_resumed(
    resumed: &crate::application::ResumedProject,
    timezone: chrono_tz::Tz,
) -> String {
    let project = &resumed.project;
    let opened = match resumed.last_active_at {
        Some(at) => format!(
            "Resumed \"{}\" in its conversation last active {} ({}).",
            safe_content(&project.name),
            at.with_timezone(&timezone).format("%Y-%m-%d"),
            resumed.conversation_id
        ),
        None => format!(
            "Started a conversation for \"{}\" ({}); it is attached to the project.",
            safe_content(&project.name),
            resumed.conversation_id
        ),
    };
    format!(
        "{opened}\nThis project's memories apply here.\nCatch up: /project catchup {}",
        project.id
    )
}

/// One note line: its date, kind, status, quoted content, and where it came from.
fn project_note_line(note: &crate::project::notes::ProjectNote) -> String {
    let source = if note.source_role == "user" {
        "you"
    } else {
        "assistant"
    };
    let mut line = format!(
        "{} | {} | {} | “{}”\n  {} said it: /history exchange {}",
        note.created_at.format("%Y-%m-%d"),
        note.kind.label(),
        note.status().as_str(),
        safe_content(&note.content),
        source,
        note.source_message_id
    );
    if let Some(link) = &note.settles {
        line.push_str(&format!(
            "\n  {} note {}",
            link.settlement.verb(),
            link.note_id
        ));
    }
    if let Some(link) = &note.settled_by {
        line.push_str(&format!(
            "\n  {} on {} by note {}",
            link.settlement.as_str(),
            link.at.format("%Y-%m-%d"),
            link.note_id
        ));
    }
    line
}

pub(crate) fn project_notes(notes: &[crate::project::notes::ProjectNote]) -> String {
    if notes.is_empty() {
        return "No notes for this project yet.".to_owned();
    }
    let mut output = format!("Project notes ({})", notes.len());
    for note in notes {
        output.push_str(&format!("\n\n{} {}", note.id, project_note_line(note)));
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

/// "Where did we leave off?": current decisions, open items, recent settlements, and todos.
pub(crate) fn project_catch_up(catch_up: &crate::project::notes::ProjectCatchUp) -> String {
    use crate::project::notes::Bounded;

    fn heading<T>(title: &str, list: &Bounded<T>) -> String {
        if list.total > list.items.len() {
            format!("\n\n{title}: {} (showing {})", list.total, list.items.len())
        } else {
            format!("\n\n{title}: {}", list.total)
        }
    }

    let mut output = format!(
        "Where we left off: {}\nLast exchange: {}",
        safe_content(&catch_up.project.name),
        catch_up.latest_exchange_at.map_or_else(
            || "none attached".to_owned(),
            |at| at.format("%Y-%m-%d").to_string()
        )
    );
    for (title, notes) in [
        ("Current decisions", &catch_up.decisions),
        ("Open", &catch_up.open),
        ("Recently settled", &catch_up.settled),
    ] {
        output.push_str(&heading(title, notes));
        for note in &notes.items {
            output.push_str("\n- ");
            output.push_str(&project_note_line(note));
        }
    }
    output.push_str(&heading("Open todos", &catch_up.todos));
    for todo in &catch_up.todos.items {
        output.push_str(&format!(
            "\n- {}{}{} ({})",
            safe_content(&todo.title),
            todo.priority
                .map_or_else(String::new, |priority| format!(" | {}", priority.as_str())),
            todo.due_at.map_or_else(String::new, |due| format!(
                " | due {}{}",
                due.format("%Y-%m-%d"),
                if todo.overdue { ", overdue" } else { "" }
            )),
            todo.id
        ));
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

pub(crate) fn project(details: &ProjectDetails) -> String {
    let project = &details.project;
    let mut output = format!(
        "Project {}\nRevision: {}\nStatus: {}\nCreated: {}\nUpdated: {}\nName:\n{}",
        project.id,
        project.revision,
        project.status.as_str(),
        project.created_at.to_rfc3339(),
        project.updated_at.to_rfc3339(),
        safe_content(&project.name),
    );
    for (label, values) in [
        ("Todos", &details.resources.todo_ids),
        ("Reminders", &details.resources.reminder_ids),
        ("Memories", &details.resources.memory_ids),
        ("Routines", &details.resources.routine_ids),
        ("Conversations", &details.resources.conversation_ids),
    ] {
        output.push_str(&format!("\n{label} ({}):", values.len()));
        for value in values {
            output.push_str("\n- ");
            output.push_str(value);
        }
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

pub(crate) fn project_dashboard(items: &[ProjectHealth]) -> String {
    if items.is_empty() {
        return "No active projects.".to_owned();
    }
    let mut output = String::from("Project dashboard:");
    for item in items {
        let line = format!(
            "\n{} | rev {} | open {} | completed {} | overdue {} | reminders {} | memories {} | routines {} | routine attention {} | {}",
            item.project.id,
            item.project.revision,
            item.open_todos,
            item.completed_todos,
            item.overdue_todos,
            item.active_reminders,
            item.memories,
            item.routines,
            item.attention_routines,
            safe_content(&item.project.name),
        );
        if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
            return append_bounded_suffix(
                output,
                MAX_PROJECT_OUTPUT_BYTES,
                "\nAdditional projects omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn project_review(items: &[ProjectReviewItem], timezone: Tz) -> String {
    if items.is_empty() {
        return "No active projects to review.".to_owned();
    }
    let mut output = String::from("Project review:");
    for item in items {
        let next_action = item.next_action.as_ref().map_or_else(
            || "none".to_owned(),
            |todo| {
                format!(
                    "{} | {} | {} | {}",
                    todo.todo_id,
                    todo.priority.as_str(),
                    todo.due_at
                        .map(|value| value.with_timezone(&timezone).to_rfc3339())
                        .unwrap_or_else(|| "no due time".to_owned()),
                    today_preview(&todo.title),
                )
            },
        );
        let line = format!(
            "\n{} | {} | overdue {} | routine attention {} | latest activity {} | {}\n  Next action: {}",
            item.health.project.id,
            item.status.as_str(),
            item.health.overdue_todos,
            item.health.attention_routines,
            item.latest_activity_at
                .with_timezone(&timezone)
                .to_rfc3339(),
            today_preview(&item.health.project.name),
            next_action,
        );
        if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
            return append_bounded_suffix(
                output,
                MAX_PROJECT_OUTPUT_BYTES,
                "\nAdditional projects omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn calendar_source_added(source: &CalendarSource) -> String {
    format!(
        "Calendar source added: {} | revision {} | {} | {}\nRefresh with /calendar refresh {} {}",
        source.id,
        source.revision,
        source.kind.as_str(),
        today_preview(&source.name),
        source.id,
        source.revision,
    )
}

pub(crate) fn calendar_source_refreshed(source: &CalendarSource) -> String {
    format!(
        "Calendar refreshed: {} | revision {} | {} events | {}",
        source.id,
        source.revision,
        source.event_count,
        today_preview(&source.name),
    )
}

pub(crate) fn calendar_sync_updated(source: &CalendarSource) -> String {
    format!(
        "Calendar refresh schedule updated: {} | revision {} | {} | next {}",
        source.id,
        source.revision,
        source
            .sync_cadence
            .map(|cadence| cadence.as_str())
            .unwrap_or("off"),
        source
            .next_refresh_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "none".to_owned()),
    )
}

pub(crate) fn calendar_sources(sources: &[CalendarSource], now: DateTime<Utc>) -> String {
    if sources.is_empty() {
        return "No active calendar sources.".to_owned();
    }
    let mut output = String::from("Calendar sources:");
    for source in sources {
        let line = format!(
            "\n{} | rev {} | {} | events {} | refreshed {} | sync {} | next {} | {}",
            source.id,
            source.revision,
            source.kind.as_str(),
            source.event_count,
            source
                .refreshed_at
                .map(|value| value.to_rfc3339())
                .unwrap_or_else(|| "never".to_owned()),
            source.effective_sync_status(now).as_str(),
            source
                .next_refresh_at
                .map(|value| value.to_rfc3339())
                .unwrap_or_else(|| "none".to_owned()),
            today_preview(&source.name),
        );
        if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
            return append_bounded_suffix(
                output,
                MAX_PROJECT_OUTPUT_BYTES,
                "\nAdditional calendar sources omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn calendar_agenda(agenda: &CalendarAgenda, timezone: Tz, days: u32) -> String {
    let mut output = format!("Calendar agenda — next {days} day(s):");
    if agenda.events.is_empty() {
        output.push_str("\nNo events.");
    } else {
        for event in &agenda.events {
            let line = format!("\n{}", calendar_event_line(event, timezone));
            if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
                return append_bounded_suffix(
                    output,
                    MAX_PROJECT_OUTPUT_BYTES,
                    "\nAdditional calendar details omitted.",
                );
            }
            output.push_str(&line);
        }
    }
    output.push_str(&format!("\n\nConflicts: {}", agenda.conflicts.len()));
    for conflict in &agenda.conflicts {
        output.push_str(&format!(
            "\n{} overlaps {} | {} to {}",
            conflict.first_event_id,
            conflict.second_event_id,
            conflict.starts_at.with_timezone(&timezone).to_rfc3339(),
            conflict.ends_at.with_timezone(&timezone).to_rfc3339(),
        ));
    }
    output.push_str(&format!(
        "\n\nCalendar sync attention: {}",
        agenda.sync_attention.len()
    ));
    for attention in &agenda.sync_attention {
        let next = attention
            .next_refresh_at
            .map(|value| value.with_timezone(&timezone).to_rfc3339())
            .unwrap_or_else(|| "none".to_owned());
        output.push_str(&format!(
            "\n{} | {} | attempt {} | next {} | {}",
            attention.source_id,
            attention.status.as_str(),
            attention.attempt,
            next,
            today_preview(&attention.source_name),
        ));
    }
    output.push_str("\n\nFree windows (08:00–18:00, minimum 30 minutes):");
    if agenda.free_windows.is_empty() {
        output.push_str("\nNone.");
    } else {
        for window in &agenda.free_windows {
            output.push_str(&format!(
                "\n{} to {}",
                window.starts_at.with_timezone(&timezone).to_rfc3339(),
                window.ends_at.with_timezone(&timezone).to_rfc3339(),
            ));
        }
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

fn calendar_event_line(event: &CalendarEvent, timezone: Tz) -> String {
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

fn todo_due(todo: &Todo, timezone: Tz, now: DateTime<Utc>) -> String {
    match todo.due_at {
        Some(due_at) => {
            let marker = if todo.status == TodoStatus::Open && due_at < now {
                " (overdue)"
            } else {
                ""
            };
            format!("{}{marker}", due_at.with_timezone(&timezone).to_rfc3339())
        }
        None => "none".to_owned(),
    }
}

pub(crate) fn approvals(approvals: Vec<ApprovalSummary>, timezone: Tz) -> Vec<PresentedApproval> {
    approvals
        .into_iter()
        .map(|approval| {
            let detail = if approval.status == "pending_decision" {
                format!(
                    "Expires: {}",
                    DateTime::from_timestamp(approval.expires_at_unix, 0).map_or_else(
                        || "unknown".to_owned(),
                        |value| value.with_timezone(&timezone).to_rfc3339(),
                    )
                )
            } else {
                format!("Execution: {}", approval.status)
            };
            let text = format!("Approval {}\n{}\n{}", approval.id, approval.summary, detail);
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

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let preview = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

fn safe_metadata(value: &str) -> String {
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

fn safe_content(value: &str) -> String {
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

fn truncate_utf8_bytes(mut value: String, maximum: usize) -> String {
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

fn append_bounded_suffix(mut value: String, maximum: usize, suffix: &str) -> String {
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
        calendar::{CalendarAgenda, CalendarSyncAttention, CalendarSyncStatus},
        conversation::{
            ApprovalAuditEvent, ApprovalSummary, ConversationStatus, ConversationSummary,
        },
        identity::UserId,
        memory::{
            MemoryCategory, MemoryId, MemoryLifecycle, MemoryOrigin, MemoryRecord, MemorySource,
        },
        model::{
            ModelCapabilities,
            catalog::{SelectableModel, SelectableModels},
        },
        reminder::{Reminder, ReminderStatus},
        today::{TodaySnapshot, TodaySources},
        todo::{
            CompletedTodo, Todo, TodoDetails, TodoDueNotification, TodoId, TodoPriority,
            TodoStatus, TodoStatusChange,
        },
        transport::test_delivery_target,
    };

    use super::{
        agent_routine_dashboard, api_tokens, approval_audit, approvals, calendar_agenda, history,
        memories, memory, reminders, selectable_models, today, todo, todos, truncate_chars,
    };

    #[test]
    fn calendar_agenda_surfaces_degraded_sync_health() {
        let next = Utc
            .with_ymd_and_hms(2026, 10, 1, 13, 0, 0)
            .single()
            .unwrap();
        let output = calendar_agenda(
            &CalendarAgenda {
                events: Vec::new(),
                conflicts: Vec::new(),
                free_windows: Vec::new(),
                sync_attention: vec![CalendarSyncAttention {
                    source_id: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
                    source_name: "Work".to_owned(),
                    status: CalendarSyncStatus::RetryWait,
                    attempt: 2,
                    next_refresh_at: Some(next),
                    error_code: Some("source_unavailable".to_owned()),
                }],
            },
            chrono_tz::UTC,
            7,
        );

        assert!(output.contains("Calendar sync attention: 1"));
        assert!(output.contains("retry_wait | attempt 2"));
        assert!(output.contains("Work"));
    }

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
    fn formats_content_free_routine_health_dashboard() {
        let now = Utc
            .with_ymd_and_hms(2026, 9, 25, 12, 0, 0)
            .single()
            .unwrap();
        let output = agent_routine_dashboard(&[AgentRoutineDashboardItem {
            routine_id: "routine-id".to_owned(),
            routine_status: AutomationStatus::Active,
            health: AgentRoutineHealth::Healthy,
            next_run_at: Some(now),
            latest_run_id: Some("run-id".to_owned()),
            latest_run_status: Some("delivered".to_owned()),
            latest_run_trigger: Some(AgentRunTrigger::Scheduled),
            latest_run_at: Some(now),
            recent_run_count: 4,
            recent_delivered_count: 3,
            recent_failed_count: 1,
            pending_action_count: 2,
        }]);

        assert!(output.contains("1 healthy | 0 running | 0 attention | 2 pending actions"));
        assert!(output.contains("routine-id | healthy | active"));
        assert!(output.contains("3 delivered, 1 failed, 4 total"));
        assert!(!output.contains("goal"));
        assert!(!output.contains("arguments"));
        assert_eq!(agent_routine_dashboard(&[]), "No active routines.");
    }

    #[test]
    fn formats_history_without_internal_model_details() {
        let output = history(&[ConversationSummary {
            id: "550e8400-e29b-41d4-a716-446655440000".into(),
            status: ConversationStatus::Active,
            message_count: 2,
            preview: Some("Hello\nthere".into()),
            created_at_unix: 1_786_000_000,
            updated_at_unix: 1_786_000_000,
        }]);

        assert!(output.contains("active | 2 messages"));
        assert!(output.contains("Hello there"));
        assert!(!output.contains("provider"));
        assert_eq!(history(&[]), "No conversation history yet.");
    }

    #[test]
    fn model_picker_filters_by_source_metadata_and_reuses_enabled_aliases() {
        use crate::model::discovery::{BrowseResult, Candidate};
        let supported = Candidate {
            id: "vendor/chat".into(),
            name: Some("Friendly model".into()),
            context: Some(8192),
            output: Some(512),
            capabilities: Some("text,tools".into()),
        };
        let list = BrowseResult {
            fetched_at: 0,
            models: vec![
                Candidate {
                    id: "unknown".into(),
                    capabilities: None,
                    ..supported.clone()
                },
                supported.clone(),
            ],
            warning: Some("Provider rate limited the request."),
        };
        let enabled = SelectableModels {
            models: vec![SelectableModel {
                source: "elsewhere".into(),
                model_id: supported.id.clone(),
                alias: "already".into(),
                capabilities: Default::default(),
                unlisted: false,
                is_current: true,
                is_default: true,
            }],
            follows_default: true,
            selection_unavailable: false,
        };
        let result = super::discovered_models("here", &list, "FRIENDLY", true, 1, &enabled);
        assert!(result.display.render().contains("1 matches"));
        assert!(result.display.render().contains("Showing cached results"));
        assert_eq!(
            result.model_choices[0].1,
            format!("/model use here {} ", supported.choice("here"))
        );
        assert_eq!(
            result.model_choices[0].0,
            "vendor/chat (Friendly model) | context=8192 output=512 | text,tools"
        );
        let menu = result
            .menu_text
            .expect("browse results have a menu heading");
        assert!(menu.contains("1 matches") && menu.contains("Showing cached results"));
        assert!(
            !menu.contains("vendor/chat"),
            "the menu lists models itself"
        );
        let result = super::discovered_models("elsewhere", &list, "chat", true, 1, &enabled);
        assert_eq!(result.model_choices[0].1, "/model set already");
        assert!(result.model_choices[0].0.ends_with(" | enabled"));
    }

    #[test]
    fn formats_only_safe_selectable_model_details() {
        let output = selectable_models(&SelectableModels {
            models: vec![SelectableModel {
                unlisted: false,
                alias: "companion".into(),
                source: "default".into(),
                model_id: "example".into(),
                capabilities: ModelCapabilities {
                    tools: true,
                    vision: true,
                    ..Default::default()
                },
                is_default: true,
                is_current: true,
            }],
            follows_default: true,
            selection_unavailable: false,
        });

        assert_eq!(
            output,
            "Available models (following administrator default):\ncompanion [text,tools,vision] (current, default)"
        );
        assert!(!output.contains("http"));
    }

    #[test]
    fn formats_reminders_in_the_users_timezone_and_bounds_unicode() {
        let due_at = Utc.with_ymd_and_hms(2026, 8, 5, 16, 0, 0).single().unwrap();
        let reminder = Reminder {
            id: uuid::Uuid::nil(),
            user_id: UserId::from_i64(1),
            delivery_target: test_delivery_target("1"),
            content: "Call Mom".into(),
            creation_idempotency_key: "create".into(),
            cancellation_idempotency_key: None,
            due_at,
            status: ReminderStatus::Pending,
            created_at: due_at,
            delivered_at: None,
            failed_at: None,
            cancelled_at: None,
        };

        let output = reminders(&[reminder], chrono_tz::America::New_York);
        assert!(output.contains("2026-08-05T12:00:00-04:00"));
        assert!(output.contains("Call Mom"));
        assert_eq!(truncate_chars("🙂🙂🙂", 2), "🙂🙂...");
    }

    #[test]
    fn explains_why_each_memory_applied_and_what_undo_restored() {
        use crate::memory::{
            AnswerMemories, AppliedMemory, MemoryProject, MemoryReason, MemoryState,
            UndoneCorrection,
        };

        let at = Utc
            .with_ymd_and_hms(2026, 8, 16, 12, 30, 0)
            .single()
            .unwrap();
        let parking: MemoryId = "550e8400-e29b-41d4-a716-446655440000".parse().unwrap();
        let balcony: MemoryId = "550e8400-e29b-41d4-a716-446655440001".parse().unwrap();
        let answer = AnswerMemories {
            answered_at: at,
            memories: vec![
                AppliedMemory {
                    id: balcony,
                    content: "Prefers a\nbalcony".into(),
                    reason: MemoryReason::Matched,
                    project: None,
                    state: MemoryState::Superseded,
                    created_at: at,
                },
                AppliedMemory {
                    id: parking,
                    content: "Parking matters".into(),
                    reason: MemoryReason::Project,
                    project: Some(MemoryProject {
                        id: "550e8400-e29b-41d4-a716-446655440002".parse().unwrap(),
                        name: "Apartment search".into(),
                        active: true,
                    }),
                    state: MemoryState::Active,
                    created_at: at,
                },
            ],
        };
        assert_eq!(
            super::answer_memories(Some(&answer), chrono_tz::Europe::London),
            format!(
                "Memories used for the answer of 2026-08-16 13:30:\n\
                 - {balcony} | matched your message; general (since replaced) | remembered 2026-08-16 | Prefers a balcony\n\
                 - {parking} | standing preference of project \"Apartment search\" | remembered 2026-08-16 | Parking matters\n\
                 Inspect one with /memory show <id>; undo a mistaken correction with /memory undo <id> confirm."
            )
        );
        assert_eq!(
            super::answer_memories(None, chrono_tz::UTC),
            "Nothing has been answered in this conversation yet."
        );
        assert_eq!(
            super::undone_correction(
                parking,
                &UndoneCorrection {
                    restored: vec![balcony]
                }
            ),
            format!("Deleted memory {parking}. These memories apply again: {balcony}")
        );
    }

    #[test]
    fn formats_bounded_memory_lists_and_full_safe_details() {
        let now = Utc
            .with_ymd_and_hms(2026, 8, 16, 12, 0, 0)
            .single()
            .unwrap();
        let record = MemoryRecord {
            id: "550e8400-e29b-41d4-a716-446655440000"
                .parse::<MemoryId>()
                .unwrap(),
            current_origin: MemoryOrigin::Inferred,
            created_origin: MemoryOrigin::Inferred,
            category: MemoryCategory::Preference,
            content: format!("A full line\n{}\u{1b}", "🙂".repeat(120)),
            lifecycle: MemoryLifecycle::Active,
            confidence_millis: Some(875),
            extractor_version: Some("v1\nunsafe".into()),
            extractor_model_alias: Some("memory-model".into()),
            source: Some(MemorySource::new("conversation-1", "message-1")),
            superseded_by: None,
            expires_at: None,
            created_at: now,
            updated_at: now,
            project: None,
        };

        let list = memories(std::slice::from_ref(&record), now);
        assert!(
            list.contains("550e8400-e29b-41d4-a716-446655440000 | active | inferred | preference")
        );
        assert!(list.contains("updated 2026-08-16T12:00:00+00:00"));
        assert!(list.contains("..."));
        assert!(list.len() < 8 * 1024);
        assert!(!list.contains('\u{1b}'));

        let detail = memory(&record, now);
        assert!(detail.contains(&"🙂".repeat(120)));
        assert!(!detail.contains('\u{1b}'));
        assert!(detail.contains("Confidence: 0.875"));
        assert!(detail.contains("Source conversation: conversation-1"));
        assert!(detail.contains("Source message: message-1"));
        assert!(detail.contains("Extractor version: v1?unsafe"));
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
        );

        assert_eq!(values[0].id, "approval-1");
        assert!(values[0].display.render().contains("Expires: 2026-08-06T"));
        assert!(values[0].display.render().contains("-04:00"));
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
    fn formats_todos_locally_with_overdue_marker_without_notification_ids() {
        let now = Utc
            .with_ymd_and_hms(2026, 8, 20, 12, 0, 0)
            .single()
            .unwrap();
        let reminder_id = uuid::Uuid::new_v4();
        let record = Todo {
            id: TodoId::new(),
            user_id: UserId::from_i64(1),
            revision: 1,
            title: format!("Private\n{}\u{1b}", "x".repeat(200)),
            notes: Some("Safe notes\u{1b}".into()),
            status: TodoStatus::Open,
            priority: TodoPriority::High,
            due_at: Some(now - chrono::TimeDelta::hours(1)),
            notification: Some(TodoDueNotification { reminder_id }),
            created_at: now,
            updated_at: now,
        };
        let details = TodoDetails {
            todo: record.clone(),
            status_history: vec![TodoStatusChange {
                sequence: 1,
                from: None,
                to: TodoStatus::Open,
                changed_at: now,
            }],
        };

        let list = todos(
            std::slice::from_ref(&record),
            chrono_tz::America::New_York,
            now,
        );
        assert!(list.contains("2026-08-20T07:00:00-04:00 (overdue)"));
        assert!(list.contains("..."));
        assert!(list.len() < 8 * 1024);
        assert!(!list.contains('\u{1b}'));

        let detail = todo(&details, chrono_tz::America::New_York, now);
        assert!(detail.contains("Notification: on"));
        assert!(detail.contains("created -> open"));
        assert!(!detail.contains(&reminder_id.to_string()));
        assert!(!detail.contains('\u{1b}'));
        assert!(detail.len() <= 12 * 1024);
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
        let output = today(&TodaySnapshot::build(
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
        ));

        assert!(output.starts_with("Today — 2026-08-20 (America/New_York)"));
        assert!(output.contains("Approval approval-id"));
        assert!(output.contains("Routine routine-id | degraded"));
        assert!(output.contains("OVERDUE\n- "));
        assert!(output.contains("DUE TODAY\n- "));
        assert!(output.contains("Call the dentist"));
        assert!(output.contains("Shipped feature"));
    }
}
