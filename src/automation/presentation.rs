//! How automation command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    automation::{
        AgentActionSummary, AgentRoutine, AgentRoutineDashboardItem, AgentRoutineHealth,
        AgentRunActivity, AgentRunActivityDetail, Automation, AutomationStatus, RecurrenceKind,
        RecurrenceRule,
    },
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
};

const AUTOMATION_PREVIEW_CHARS: usize = 96;

/// When an automation next runs, in its own timezone.
fn next_run(automation: &Automation, now: DateTime<Utc>, none: &str) -> String {
    automation.next_run_at.map_or_else(
        || none.to_owned(),
        |at| short_time(at, automation.timezone, now),
    )
}

/// Why an automation needs attention, and on which day, for a line of its own.
fn attention(automation: &Automation, now: DateTime<Utc>) -> Option<String> {
    (automation.status == AutomationStatus::NeedsAttention).then(|| {
        format!(
            "Attention: {} on {}.",
            automation
                .attention_reason
                .map(|reason| reason.as_str())
                .unwrap_or("unknown"),
            automation.attention_local_date.map_or_else(
                || "an unknown date".to_owned(),
                |date| short_date(date, now.with_timezone(&automation.timezone).date_naive())
            )
        )
    })
}

pub(crate) fn automations(automations: &[Automation], now: DateTime<Utc>) -> String {
    if automations.is_empty() {
        return "No matching automations.".to_owned();
    }
    automations
        .iter()
        .map(|automation| {
            format!(
                "{} | {} | {} | next {}",
                truncate_chars(&one_line(&automation.content), AUTOMATION_PREVIEW_CHARS),
                automation.status.as_str(),
                recurrence(automation),
                next_run(automation, now, "none"),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn automation(automation: &Automation, now: DateTime<Utc>) -> String {
    let attention = attention(automation, now).map_or_else(String::new, |attention| {
        format!("\n{attention} Resume it earlier or later, or skip that run.")
    });
    format!(
        "Revision: {}\nStatus: {}\nSchedule: {}\nNext run: {}\nText: {}{}",
        automation.revision,
        automation.status.as_str(),
        recurrence(automation),
        next_run(automation, now, "none"),
        safe_content(&automation.content),
        attention
    )
}

/// Recurring notifications to pause, resume or cancel, from `/automation [active|all]`.
pub(crate) fn automation_window(
    automations: &[Automation],
    filter: &str,
    now: DateTime<Utc>,
) -> Window {
    let mut window = Window::new("Automations", format!("/automation {filter}"))
        .empty("No automations here. Ask in the chat for a recurring notification.")
        .view("Active", "/automation active")
        .view("All", "/automation all");
    for automation in automations {
        let mut meta = recurrence(automation);
        if automation.status != AutomationStatus::Active {
            meta = format!("{meta} · {}", automation.status.as_str());
        }
        let mut item = WindowItem::new(one_line(&automation.content))
            .meta(meta)
            .detail(format!("Next {}", next_run(automation, now, "run: none")));
        if let Some(attention) = attention(automation, now) {
            item = item.detail(attention);
        }
        item.actions = automation_actions(automation);
        window = window.item(item);
    }
    window
}

fn automation_actions(automation: &Automation) -> Vec<WindowAction> {
    let id = &automation.id;
    let resume = |label: &str, choice: &str| {
        WindowAction::new(
            label,
            format!("/automation resume {id}{choice}"),
            After::Refresh,
        )
    };
    let cancel = WindowAction::new(
        "Cancel",
        format!("/automation cancel {id} confirm"),
        After::Refresh,
    )
    .confirmed();
    match automation.status {
        AutomationStatus::Cancelled => Vec::new(),
        AutomationStatus::Active => vec![
            WindowAction::new("Pause", format!("/automation pause {id}"), After::Refresh),
            cancel,
        ],
        AutomationStatus::Paused => vec![resume("Resume", ""), cancel],
        AutomationStatus::NeedsAttention => vec![
            resume("Run earlier", " earlier"),
            resume("Run later", " later"),
            resume("Skip that run", " skip"),
            cancel,
        ],
    }
}

pub(crate) fn agent_routines(routines: &[AgentRoutine]) -> String {
    if routines.is_empty() {
        return "No matching autonomous routines.".to_owned();
    }
    let mut output = String::from("Autonomous routines:");
    for routine in routines {
        let automation = &routine.automation;
        output.push_str(&format!(
            "\n{} | {} | {} | model {} | actions {} | tools {} | last run {}",
            truncate_chars(&safe_content(&automation.content), 120),
            automation.status.as_str(),
            recurrence(automation),
            routine.model_alias,
            routine.action_policy.as_str(),
            routine.action_scope.as_str(),
            routine
                .latest_run
                .as_ref()
                .map_or("never", |run| run.status.as_str()),
        ));
    }
    output
}

pub(crate) fn agent_routine(routine: &AgentRoutine, now: DateTime<Utc>) -> String {
    let timezone = routine.automation.timezone;
    let latest_run = routine.latest_run.as_ref().map_or_else(
        || "Last run: never".to_owned(),
        |run| {
            format!(
                "Last run: {} | scheduled {} | attempts {} | model requests {} | tools {}{}",
                run.status,
                short_time(run.scheduled_for, timezone, now),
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
        automation(&routine.automation, now)
    )
}

/// A run at a glance: how it started, how it stands, and when it was due.
fn run_summary(run: &AgentRunActivity, timezone: Tz, now: DateTime<Utc>) -> String {
    format!(
        "{} run | {} | scheduled {}",
        run.trigger.as_str(),
        run.status,
        short_time(run.scheduled_for, timezone, now),
    )
}

pub(crate) fn agent_runs(runs: &[AgentRunActivity], timezone: Tz, now: DateTime<Utc>) -> String {
    if runs.is_empty() {
        return NO_RUNS.to_owned();
    }
    let mut output = format!("Routine runs ({})", runs.len());
    for run in runs {
        output.push_str(&format!(
            "\n{} | attempts {} | proposals {} | delivery {}",
            run_summary(run, timezone, now),
            run.attempt_count,
            run.proposal_count,
            run.delivery_status.as_deref().unwrap_or("not_queued")
        ));
    }
    output
}

const NO_RUNS: &str = "No routine runs.";

/// A routine's recent runs, from `/routine runs`, each a click from its details.
pub(crate) fn agent_runs_window(
    routine_id: &str,
    runs: &[AgentRunActivity],
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window =
        Window::new("Routine runs", format!("/routine runs {routine_id}")).empty(NO_RUNS);
    for run in runs {
        let mut item = WindowItem::new(format!("{} run", capitalized(run.trigger.as_str())))
            .meta(format!(
                "{} · {}",
                run.status,
                short_time(run.scheduled_for, timezone, now)
            ))
            .detail(format!(
                "Attempts {} · proposals {} · delivery {}",
                run.attempt_count,
                run.proposal_count,
                run.delivery_status.as_deref().unwrap_or("not_queued")
            ));
        if let Some(failure) = &run.failure_kind {
            item = item.detail(format!("Failure: {failure}"));
        }
        window = window.item(item.action(WindowAction::new(
            "Details",
            format!("/routine runs show {}", run.id),
            After::Close,
        )));
    }
    window
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

pub(crate) fn agent_run(
    detail: &AgentRunActivityDetail,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let run = &detail.run;
    let time = |at: Option<DateTime<Utc>>, none: &str| {
        at.map_or_else(|| none.to_owned(), |at| short_time(at, timezone, now))
    };
    let mut output = format!(
        "Routine run\nTrigger: {}\nStatus: {}\nScheduled: {}\nCreated: {}\nFinished: {}\nAttempts: {}\nNext retry: {}\nModel requests: {}\nTool calls: {}\nProposals: {}\nDelivery: {}\nFailure: {}",
        run.trigger.as_str(),
        run.status,
        short_time(run.scheduled_for, timezone, now),
        short_time(run.created_at, timezone, now),
        time(run.terminal_at, "not yet"),
        run.attempt_count,
        time(run.next_retry_at, "none"),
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
                "\n{} | {} | {} | attempts {} | failure {}",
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

pub(crate) fn agent_routine_dashboard(
    items: &[AgentRoutineDashboardItem],
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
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
            truncate_chars(&one_line(&item.goal), AUTOMATION_PREVIEW_CHARS),
            item.health.as_str(),
            item.routine_status.as_str(),
            item.next_run_at
                .map_or_else(|| "none".to_owned(), |at| short_time(at, timezone, now)),
            match (
                item.latest_run_status.as_deref(),
                item.latest_run_trigger,
                item.latest_run_at,
            ) {
                (Some(status), Some(trigger), Some(created_at)) => format!(
                    "{} | {status} | {}",
                    trigger.as_str(),
                    short_time(created_at, timezone, now)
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

pub(crate) fn agent_actions(
    actions: &[AgentActionSummary],
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    if actions.is_empty() {
        return "No matching routine actions.".to_owned();
    }
    let mut output = String::from("Routine actions:");
    for action in actions {
        output.push_str(&format!(
            "\n{} | {} | {} | {} | expires {}",
            truncate_chars(&one_line(&action.summary), AUTOMATION_PREVIEW_CHARS),
            action.status,
            action.risk,
            action.tool_name,
            short_time(action.expires_at, timezone, now)
        ));
    }
    output
}

pub(crate) fn agent_action(
    action: &AgentActionSummary,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    format!(
        "Routine action\nStatus: {}\nTool: {}\nRisk: {}\nAttempts: {}\nCreated: {}\nExpires: {}\nFailure: {}\n\n{}",
        action.status,
        action.tool_name,
        action.risk,
        action.attempt_count,
        short_time(action.created_at, timezone, now),
        short_time(action.expires_at, timezone, now),
        action.failure_kind.as_deref().unwrap_or("none"),
        safe_content(&action.summary)
    )
}

/// Routines to browse, from `/routine [active|all]`.
pub(crate) fn routine_window(routines: &[AgentRoutine], filter: &str) -> Window {
    let mut window = Window::new("Routines", format!("/routine {filter}"))
        .empty("No routines here. Ask in the chat for something to be done on a schedule.")
        .view("Active", "/routine active")
        .view("All", "/routine all");
    for routine in routines {
        let automation = &routine.automation;
        let mut meta = recurrence(automation);
        if automation.status != AutomationStatus::Active {
            meta = format!("{meta} · {}", automation.status.as_str());
        }
        let mut item = WindowItem::new(one_line(&automation.content))
            .meta(meta)
            .detail(format!(
                "Model {} · actions {} · tools {}",
                routine.model_alias,
                routine.action_policy.as_str(),
                routine.action_scope.as_str()
            ))
            .detail(format!(
                "Last run {}",
                routine
                    .latest_run
                    .as_ref()
                    .map_or("never", |run| run.status.as_str())
            ));
        item.actions = routine_actions(
            &automation.id.to_string(),
            automation.status,
            &automation.content,
        );
        window = window.item(item);
    }
    window
}

/// One routine in full, from `/routine show`.
pub(crate) fn routine_detail_window(routine: &AgentRoutine, now: DateTime<Utc>) -> Window {
    let automation = &routine.automation;
    let actions = routine_actions(
        &automation.id.to_string(),
        automation.status,
        &automation.content,
    )
    .into_iter()
    .filter(|action| action.label != "Details");
    Window::new(
        truncate_chars(&one_line(&automation.content), 48),
        format!("/routine show {}", automation.id),
    )
    .intro(agent_routine(routine, now))
    .actions(actions)
}

fn routine_actions(id: &str, status: AutomationStatus, goal: &str) -> Vec<WindowAction> {
    let details = WindowAction::new("Details", format!("/routine show {id}"), After::Open);
    let runs = WindowAction::new("Recent runs", format!("/routine runs {id}"), After::Open);
    let cancel = WindowAction::new(
        "Cancel",
        format!("/routine cancel {id} confirm"),
        After::Refresh,
    )
    .confirmed();
    match status {
        AutomationStatus::Cancelled => vec![details, runs],
        AutomationStatus::Paused | AutomationStatus::NeedsAttention => vec![
            WindowAction::new("Resume", format!("/routine resume {id}"), After::Refresh),
            details,
            runs,
            cancel,
        ],
        AutomationStatus::Active => vec![
            WindowAction::new("Run now", format!("/routine run {id}"), After::Refresh),
            details,
            runs,
            WindowAction::new(
                "Change goal",
                format!("/routine goal {id} "),
                After::Refresh,
            )
            .asking("Goal", one_line(goal)),
            WindowAction::new(
                "Reschedule",
                format!("/routine schedule {id} "),
                After::Refresh,
            )
            .asking("When, as daily 08:00 or weekly mon,wed 18:30", ""),
            WindowAction::new("Pause", format!("/routine pause {id}"), After::Refresh),
            cancel,
        ],
    }
}

/// Actions routines want to take, from `/routine actions [pending|all]`, to approve or reject.
pub(crate) fn routine_action_window(
    actions: &[AgentActionSummary],
    filter: &str,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window = Window::new("Routine actions", format!("/routine actions {filter}"))
        .empty("No routine actions are waiting.")
        .view("Pending", "/routine actions pending")
        .view("All", "/routine actions all");
    for action in actions {
        let id = &action.id;
        let mut item = WindowItem::new(one_line(&action.summary))
            .meta(format!("{} · {}", action.risk, action.status))
            .detail(format!(
                "{} · expires {}",
                safe_metadata(&action.tool_name),
                short_time(action.expires_at, timezone, now)
            ));
        if action.status == "pending_decision" {
            item = item
                .action(WindowAction::new(
                    "Approve",
                    format!("/routine action approve {id}"),
                    After::Refresh,
                ))
                .action(WindowAction::new(
                    "Reject",
                    format!("/routine action reject {id}"),
                    After::Refresh,
                ));
        }
        window = window.item(item.action(WindowAction::new(
            "Details",
            format!("/routine action show {id}"),
            After::Close,
        )));
    }
    window
}

pub(crate) fn recurrence(automation: &Automation) -> String {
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

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use crate::automation::{
        AgentRoutineDashboardItem, AgentRoutineHealth, AgentRunTrigger, AutomationStatus,
    };

    use super::*;

    #[test]
    fn the_routine_dashboard_names_routines_by_their_goal() {
        let now = Utc
            .with_ymd_and_hms(2026, 9, 25, 12, 0, 0)
            .single()
            .unwrap();
        let output = agent_routine_dashboard(
            &[AgentRoutineDashboardItem {
                routine_id: "routine-id".to_owned(),
                goal: "Check the news".to_owned(),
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
            }],
            chrono_tz::UTC,
            now,
        );

        crate::command::readable::assert_readable(&output);
        assert!(output.contains("1 healthy | 0 running | 0 attention | 2 pending actions"));
        assert!(output.contains("Check the news | healthy | active\nNext: Sep 25 12:00"));
        assert!(output.contains("Latest: scheduled | delivered | Sep 25 12:00"));
        assert!(output.contains("3 delivered, 1 failed, 4 total"));
        assert!(!output.contains("routine-id") && !output.contains("run-id"));
        assert_eq!(
            agent_routine_dashboard(&[], chrono_tz::UTC, now),
            "No active routines."
        );
    }

    #[test]
    fn routine_windows_offer_what_each_status_allows() {
        let id = uuid::Uuid::nil().to_string();
        let labels = |status| {
            routine_actions(&id, status, "Plan\nmeals")
                .into_iter()
                .map(|action| action.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(AutomationStatus::Active),
            [
                "Run now",
                "Details",
                "Recent runs",
                "Change goal",
                "Reschedule",
                "Pause",
                "Cancel"
            ]
        );
        assert_eq!(labels(AutomationStatus::Paused)[0], "Resume");
        assert_eq!(
            labels(AutomationStatus::Cancelled),
            ["Details", "Recent runs"]
        );
        let window = Window::new("Routines", "/routine").actions(routine_actions(
            &id,
            AutomationStatus::Active,
            "Plan\nmeals",
        ));
        crate::command::window::assert_commands_parse(&window);
        let goal = &window.items[3].actions[0];
        assert_eq!(goal.input.as_ref().unwrap().initial, "Plan meals");
        assert!(window.items[6].actions[0].confirm);

        let now = Utc
            .with_ymd_and_hms(2026, 9, 25, 12, 0, 0)
            .single()
            .unwrap();
        let action = |status: &str| AgentActionSummary {
            id: uuid::Uuid::nil().to_string(),
            tool_name: "create_todo".into(),
            risk: "internal_write".into(),
            summary: "Add a todo".into(),
            status: status.into(),
            attempt_count: 0,
            failure_kind: None,
            expires_at: now,
            created_at: now,
        };
        let window = routine_action_window(
            &[action("pending_decision"), action("pending_execution")],
            "pending",
            chrono_tz::UTC,
            now,
        );
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert_eq!(window.items[0].actions[0].label, "Approve");
        assert_eq!(window.items[1].actions.len(), 1);
    }

    #[test]
    fn automations_and_runs_open_windows_that_act_without_showing_ids() {
        use crate::automation::{AttentionReason, AutomationId, RecurrenceRule};

        let now = Utc.with_ymd_and_hms(2026, 9, 25, 12, 0, 0).unwrap();
        let made = |status| Automation {
            id: AutomationId::new(),
            user_id: crate::identity::UserId::from_i64(1),
            revision: 2,
            content: "Water the\nplants".into(),
            delivery_target: crate::transport::test_delivery_target("1"),
            timezone: chrono_tz::UTC,
            recurrence: RecurrenceRule::daily(chrono::NaiveTime::from_hms_opt(8, 0, 0).unwrap()),
            status,
            next_local_date: None,
            next_run_at: Some(now),
            attention_local_date: Some(now.date_naive()),
            attention_reason: Some(AttentionReason::Nonexistent),
            created_at: now,
            updated_at: now,
        };
        let listed = [
            made(AutomationStatus::Active),
            made(AutomationStatus::NeedsAttention),
        ];
        let text = automations(&listed, now);
        crate::command::readable::assert_readable(&text);
        assert!(
            text.starts_with("Water the plants | active | daily at 08:00 UTC | next Sep 25 12:00")
        );
        crate::command::readable::assert_readable(&automation(&listed[1], now));

        let window = automation_window(&listed, "active", now);
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert_eq!(window.items[0].actions[0].label, "Pause");
        let attention = &window.items[1];
        assert!(
            attention
                .detail
                .iter()
                .any(|line| line.starts_with("Attention: "))
        );
        assert!(attention.actions[2].command.ends_with(" skip"));

        let run = AgentRunActivity {
            id: uuid::Uuid::nil().to_string(),
            automation_id: uuid::Uuid::nil().to_string(),
            trigger: AgentRunTrigger::Manual,
            status: "delivered".into(),
            scheduled_for: now,
            created_at: now,
            terminal_at: None,
            attempt_count: 1,
            next_retry_at: None,
            failure_kind: None,
            model_request_count: 2,
            tool_call_count: 1,
            proposal_count: 0,
            delivery_status: Some("delivered".into()),
        };
        let text = agent_runs(std::slice::from_ref(&run), chrono_tz::UTC, now);
        crate::command::readable::assert_readable(&text);
        assert!(text.contains("manual run | delivered | scheduled Sep 25 12:00"));
        let window = agent_runs_window("routine", std::slice::from_ref(&run), chrono_tz::UTC, now);
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert_eq!(window.items[0].label, "Manual run");
        let detail = AgentRunActivityDetail {
            run,
            actions: Vec::new(),
        };
        let text = agent_run(&detail, chrono_tz::UTC, now);
        crate::command::readable::assert_readable(&text);
        assert!(text.contains("Finished: not yet"));
    }
}
