use super::*;

#[derive(Default)]
pub(super) struct Dashboard(pub(super) Vec<(String, Option<usize>)>);

impl Dashboard {
    pub(super) fn section(&mut self, text: String, item: Option<usize>) {
        if !self.0.is_empty() {
            self.0.push((String::new(), None));
        }
        self.0.push((text, item));
    }
    pub(super) fn text(&self) -> String {
        self.0
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub(super) fn format_today(state: &WorkspaceState) -> Dashboard {
    let mut output = Dashboard::default();
    if let Some(error) = state.today_error.as_deref() {
        output.section(error.to_owned(), None);
        return output;
    }
    output.section(
        format!("Today — {} ({})", state.today_date, state.today_timezone),
        None,
    );
    if !state.today_delivery_summary.is_empty() {
        output.section(state.today_delivery_summary.clone(), None);
    }
    if state.today_items.is_empty() {
        output.section(
            "Nothing needs attention or is scheduled for today.".into(),
            None,
        );
    } else {
        let mut section = None;
        for (index, item) in state.today_items.iter().enumerate() {
            if section != Some(item.section.as_str()) {
                output.section(item.section.clone(), None);
                section = Some(item.section.as_str());
            }
            output.0.push((
                format_today_item(item, index == state.selected_today),
                Some(index),
            ));
        }
    }
    if let Some(notice) = state.today_notice.as_deref() {
        output.section(notice.into(), None);
    }
    output
}

pub(super) fn format_today_item(item: &TodayControlItem, selected: bool) -> String {
    let summary = item
        .summary
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .map(|character| {
            if character.is_control() {
                '?'
            } else {
                character
            }
        })
        .collect::<String>();
    let mut chars = summary.chars();
    let mut summary = chars.by_ref().take(120).collect::<String>();
    if chars.next().is_some() {
        summary.push_str("...");
    }
    format!(
        "{} [{}] {} | {} | {}\n  {}",
        if selected { ">" } else { " " },
        item.kind,
        item.id,
        item.status,
        item.when.as_deref().unwrap_or("no time"),
        summary
    )
}

pub(super) async fn refresh_routines(client: &LocalControlClient, state: &mut WorkspaceState) {
    match client.routine_dashboard().await {
        Ok(response) => {
            if let Some(error) = response.error {
                state.routines.clear();
                state.routine_runs.clear();
                state.selected_routine = 0;
                state.routine_error = Some(error);
            } else {
                state.routine_error = None;
                state.replace_routines(response.routines);
                state.routine_runs = response.recent_runs;
            }
        }
        Err(error) => {
            state.routines.clear();
            state.routine_runs.clear();
            state.selected_routine = 0;
            state.routine_error = Some(format!("Error: {error}"));
        }
    }
}

pub(super) fn format_routines(state: &WorkspaceState) -> Dashboard {
    let mut sections = Dashboard::default();
    if let Some(error) = state.routine_error.as_deref() {
        sections.section(error.to_owned(), None);
    } else if state.routines.is_empty() {
        sections.section("No active routines.".to_owned(), None);
    } else {
        for (index, routine) in state.routines.iter().enumerate() {
            sections.section(
                format_routine_dashboard_item(routine, index == state.selected_routine),
                Some(index),
            );
        }
    }
    if let Some(notice) = state.routine_notice.as_deref() {
        sections.section(notice.to_owned(), None);
    }
    if !state.routine_runs.is_empty() {
        sections.section(
            format!(
                "RECENT RUNS\n\n{}",
                state
                    .routine_runs
                    .iter()
                    .map(format_routine_run)
                    .collect::<Vec<_>>()
                    .join("\n\n")
            ),
            None,
        );
    }
    sections
}

pub(super) fn format_routine_dashboard_item(
    item: &RoutineDashboardControlItem,
    selected: bool,
) -> String {
    format!(
        "{} {} | {} | {}\nNext: {} | Latest: {}\nRecent: {} delivered, {} failed, {} total | Pending actions: {}",
        if selected { ">" } else { " " },
        item.routine_id,
        item.health,
        item.routine_status,
        item.next_run_at.as_deref().unwrap_or("none"),
        item.latest_run_status.as_deref().unwrap_or("none"),
        item.recent_delivered_count,
        item.recent_failed_count,
        item.recent_run_count,
        item.pending_action_count
    )
}

pub(super) fn format_routine_run(run: &RoutineRunControlItem) -> String {
    format!(
        "{} | {} | {}\nRoutine: {} | Scheduled: {} | Created: {} | Terminal: {}\nAttempts: {} | Next retry: {} | Model requests: {} | Tool calls: {} | Proposals: {}\nDelivery: {} | Failure: {}",
        run.id,
        run.trigger,
        run.status,
        run.routine_id,
        run.scheduled_for,
        run.created_at,
        run.terminal_at.as_deref().unwrap_or("none"),
        run.attempt_count,
        run.next_retry_at.as_deref().unwrap_or("none"),
        run.model_request_count,
        run.tool_call_count,
        run.proposal_count,
        run.delivery_status.as_deref().unwrap_or("not_queued"),
        run.failure_kind.as_deref().unwrap_or("none")
    )
}

pub(super) fn format_inbox_item(item: &InboxControlItem) -> String {
    let marker = if item.unread { "NEW" } else { "READ" };
    format!("[{marker}] {}\n{}", item.created_at, item.content)
}

pub(super) fn format_actions(state: &WorkspaceState) -> Dashboard {
    let mut sections = Dashboard::default();
    if let Some(notice) = state.action_notice.as_deref() {
        sections.section(notice.to_owned(), None);
    }
    if let Some(error) = state.action_error.as_deref() {
        sections.section(error.to_owned(), None);
    } else if state.actions.is_empty() {
        sections.section("No active routine actions.".to_owned(), None);
    } else {
        for (index, action) in state.actions.iter().enumerate() {
            sections.section(
                format_action(action, index == state.selected_action),
                Some(index),
            );
        }
    }
    sections
}

pub(super) fn format_action(action: &RoutineActionControlItem, selected: bool) -> String {
    format!(
        "{} {} | {} | {}\nTool: {} | Attempts: {} | Created: {} | Expires: {}\n{}",
        if selected { ">" } else { " " },
        action.id,
        action.status,
        action.risk,
        action.tool_name,
        action.attempt_count,
        action.created_at,
        action.expires_at,
        action.summary
    )
}
