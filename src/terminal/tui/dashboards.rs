use super::*;

/// A dashboard tab's text in sections. Sections that are items can be selected and clicked;
/// the selected one is drawn on a highlight.
#[derive(Default)]
pub(super) struct Dashboard {
    pub(super) sections: Vec<(String, Option<usize>)>,
    pub(super) selected: Option<usize>,
}

impl Dashboard {
    pub(super) fn section(&mut self, text: String, item: Option<usize>) {
        if !self.sections.is_empty() {
            self.sections.push((String::new(), None));
        }
        self.sections.push((text, item));
    }

    /// An item section directly under the one before it, with no blank line between.
    fn item(&mut self, text: String, index: usize) {
        self.sections.push((text, Some(index)));
    }

    /// The whole dashboard as plain text.
    pub(super) fn text(&self) -> String {
        self.sections
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The text of the selected item, if one is selected and shown.
    #[cfg(test)]
    pub(super) fn selected_text(&self) -> Option<&str> {
        self.sections
            .iter()
            .find(|(_, item)| item.is_some() && *item == self.selected)
            .map(|(text, _)| text.as_str())
    }

    /// The dashboard as styled lines: items indented, the selected one behind an accent bar
    /// on the subtle background.
    pub(super) fn lines(&self) -> Vec<Line<'static>> {
        self.sections
            .iter()
            .flat_map(|(text, item)| self.section_lines(text, *item))
            .collect()
    }

    pub(super) fn section_lines(&self, text: &str, item: Option<usize>) -> Vec<Line<'static>> {
        let selected = item.is_some() && item == self.selected;
        text.split('\n')
            .map(|line| match item {
                None => Line::from(line.to_owned()),
                Some(_) if selected => Line::from(vec![
                    Span::styled("▌ ", theme::fg(Role::Accent)),
                    Span::raw(line.to_owned()),
                ])
                .style(Style::default().bg(Role::SubtleBackground.color())),
                Some(_) => Line::from(vec![Span::raw("  "), Span::raw(line.to_owned())]),
            })
            .collect()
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
            output.item(format_today_item(item), index);
        }
    }
    output.selected = Some(state.selected_today);
    if let Some(notice) = state.today_notice.as_deref() {
        output.section(notice.into(), None);
    }
    output
}

pub(super) fn format_today_item(item: &TodayControlItem) -> String {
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
        "[{}] {} | {}\n  {}",
        item.kind.replace('_', " "),
        item.status,
        item.when
            .as_deref()
            .map_or_else(|| "no time".to_owned(), when),
        summary
    )
}

/// A time the control API sent, already in the owner's timezone, as the workspace shows times:
/// "Dec 11 15:36", with the year when it isn't this year. Anything unparseable is shown as is.
pub(super) fn when(value: &str) -> String {
    use chrono::Datelike;
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(value) else {
        return value.to_owned();
    };
    if at.year() == chrono::Utc::now().with_timezone(at.offset()).year() {
        at.format("%b %-d %H:%M").to_string()
    } else {
        at.format("%b %-d %Y %H:%M").to_string()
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
            sections.section(format_routine_dashboard_item(routine), Some(index));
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
                    .map(|run| {
                        let goal = state
                            .routines
                            .iter()
                            .find(|routine| routine.routine_id == run.routine_id)
                            .map(|routine| routine.goal.as_str());
                        format_routine_run(run, goal)
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n")
            ),
            None,
        );
    }
    sections.selected = Some(state.selected_routine);
    sections
}

pub(super) fn format_routine_dashboard_item(item: &RoutineDashboardControlItem) -> String {
    format!(
        "{} | {} | {}\nNext: {} | Latest: {}\nRecent: {} delivered, {} failed, {} total | Pending actions: {}",
        one_line_goal(&item.goal),
        item.health,
        item.routine_status,
        item.next_run_at
            .as_deref()
            .map_or_else(|| "none".to_owned(), when),
        item.latest_run_status.as_deref().unwrap_or("none"),
        item.recent_delivered_count,
        item.recent_failed_count,
        item.recent_run_count,
        item.pending_action_count
    )
}

/// A routine's goal on one line, short enough to lead a row.
fn one_line_goal(goal: &str) -> String {
    let line = goal.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = line.chars();
    let mut short = chars.by_ref().take(80).collect::<String>();
    if chars.next().is_some() {
        short.push_str("...");
    }
    short
}

/// One run, under the goal of the routine it belongs to (`routine` when it isn't listed).
pub(super) fn format_routine_run(run: &RoutineRunControlItem, routine: Option<&str>) -> String {
    format!(
        "{} | {} | {}\nScheduled: {} | Created: {} | Finished: {}\nAttempts: {} | Next retry: {} | Model requests: {} | Tool calls: {} | Proposals: {}\nDelivery: {} | Failure: {}",
        routine.map_or_else(|| "A routine".to_owned(), one_line_goal),
        run.trigger,
        run.status,
        when(&run.scheduled_for),
        when(&run.created_at),
        run.terminal_at
            .as_deref()
            .map_or_else(|| "not yet".to_owned(), when),
        run.attempt_count,
        run.next_retry_at
            .as_deref()
            .map_or_else(|| "none".to_owned(), when),
        run.model_request_count,
        run.tool_call_count,
        run.proposal_count,
        run.delivery_status.as_deref().unwrap_or("not_queued"),
        run.failure_kind.as_deref().unwrap_or("none")
    )
}

pub(super) fn format_inbox_item(item: &InboxControlItem) -> String {
    let marker = if item.unread { "NEW" } else { "READ" };
    format!("[{marker}] {}\n{}", when(&item.created_at), item.content)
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
            sections.section(format_action(action), Some(index));
        }
    }
    sections.selected = Some(state.selected_action);
    sections
}

pub(super) fn format_action(action: &RoutineActionControlItem) -> String {
    format!(
        "{}\n{} | {} | Tool: {} | Attempts: {} | Created: {} | Expires: {}",
        action.summary,
        action.status,
        action.risk,
        action.tool_name,
        action.attempt_count,
        when(&action.created_at),
        when(&action.expires_at),
    )
}
