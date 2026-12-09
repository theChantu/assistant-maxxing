//! How automation command results are shown to the owner.

use chrono_tz::Tz;

use crate::{
    automation::{
        AgentActionSummary, AgentRoutine, AgentRoutineDashboardItem, AgentRoutineHealth,
        AgentRunActivity, AgentRunActivityDetail, Automation, AutomationStatus, RecurrenceKind,
        RecurrenceRule,
    },
    command::presentation::*,
};

const AUTOMATION_PREVIEW_CHARS: usize = 96;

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
}
