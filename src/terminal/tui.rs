use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::Duration,
};

use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use pulldown_cmark::{Event as MarkdownEvent, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Paragraph, Tabs, Wrap},
};
use thiserror::Error;

use crate::command::catalog::{COMMANDS, CommandSpec};

use super::control::{
    GameSessionLaunch, InboxControlItem, LocalControlClient, LocalControlError,
    RoutineActionControlItem, RoutineDashboardControlItem, RoutineRunControlItem, TodayControlItem,
};

const EVENT_POLL: Duration = Duration::from_millis(100);
const LIVE_REFRESH: Duration = Duration::from_secs(2);
const TODAY_REFRESH: Duration = Duration::from_secs(30);
const ATTACHMENT_HEARTBEAT: Duration = Duration::from_secs(2);
const MAX_COMMAND_HINTS: usize = 6;
const MAX_INPUT_HISTORY: usize = 100;
const GAME_ENV_ALLOWLIST: &[&str] = &[
    "APPDATA",
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "HOME",
    "LANG",
    "LC_ALL",
    "LOCALAPPDATA",
    "PATH",
    "PULSE_SERVER",
    "SystemRoot",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USERPROFILE",
    "WAYLAND_DISPLAY",
    "WINDIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
];
const TABS: &[&str] = &[
    "Chat",
    "Today",
    "Todos",
    "Projects",
    "Schedule",
    "Approvals",
    "Actions",
    "Routines",
    "Inbox",
    "Memory",
    "Status",
];

pub(crate) async fn run(client: LocalControlClient) -> Result<(), TuiError> {
    client.attach().await?;
    let result = run_attached(&client).await;
    let detach_result = client.detach().await;
    match result {
        Ok(Exit::Detach) => detach_result.map_err(TuiError::from),
        Ok(Exit::Shutdown) => {
            detach_result?;
            client.shutdown().await?;
            Ok(())
        }
        Err(error) => {
            let _ = detach_result;
            Err(error)
        }
    }
}

async fn run_attached(client: &LocalControlClient) -> Result<Exit, TuiError> {
    let mut terminal = TerminalGuard::enter()?;
    let mut state = WorkspaceState::default();
    refresh_current(client, &mut state).await;
    let mut last_live_refresh = tokio::time::Instant::now();
    let mut last_heartbeat = tokio::time::Instant::now();
    loop {
        finish_pending(client, &mut state).await?;
        if last_heartbeat.elapsed() >= ATTACHMENT_HEARTBEAT {
            client.heartbeat().await?;
            last_heartbeat = tokio::time::Instant::now();
        }
        terminal.draw(|frame| draw(frame, &state))?;
        let event = tokio::task::spawn_blocking(|| {
            if event::poll(EVENT_POLL)? {
                event::read().map(Some)
            } else {
                Ok(None)
            }
        })
        .await
        .map_err(TuiError::Join)??;
        let Some(Event::Key(key)) = event else {
            if state
                .tab
                .refresh_interval()
                .is_some_and(|interval| last_live_refresh.elapsed() >= interval)
            {
                refresh_current(client, &mut state).await;
                last_live_refresh = tokio::time::Instant::now();
            }
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if key.code == KeyCode::F(9) {
            if state.pending.is_some() {
                state.chat.insert(
                    0,
                    ChatEntry::notice(
                        "Finish or cancel the current operation before launching the game.",
                    ),
                );
                state.tab = Tab::Chat;
                continue;
            }
            drop(terminal);
            let game_result = launch_game(client).await;
            terminal = TerminalGuard::enter()?;
            record_game_result(&mut state, game_result);
            last_heartbeat = tokio::time::Instant::now();
            last_live_refresh = tokio::time::Instant::now();
            continue;
        }
        if let Some(exit) = handle_key(client, &mut state, key).await? {
            return Ok(exit);
        }
        if state.tab.refresh_interval().is_some() {
            last_live_refresh = tokio::time::Instant::now();
        }
    }
}

async fn handle_key(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    key: KeyEvent,
) -> Result<Option<Exit>, TuiError> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        state.cancel_pending();
        return Ok(Some(Exit::Shutdown));
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('r') {
        if state.tab == Tab::Inbox {
            let response = client.inbox().await?;
            for item in response.items.into_iter().filter(|item| item.unread) {
                client.mark_inbox_read(&item.id).await?;
            }
            refresh_current(client, state).await;
        }
        return Ok(None);
    }
    match key.code {
        KeyCode::Up if state.picking_model() => {
            state.model_index = state.model_index.saturating_sub(1);
        }
        KeyCode::Down if state.picking_model() => {
            state.model_index = (state.model_index + 1).min(state.model_choices.len() - 1);
        }
        KeyCode::Enter if state.picking_model() => {
            state.input = state.model_choices[state.model_index].1.clone();
            state.model_choices.clear();
            state.retry_operation_id = None;
            state.reset_history_navigation();
        }
        KeyCode::Esc if state.picking_model() => state.model_choices.clear(),
        KeyCode::Esc => {
            state.cancel_pending();
            return Ok(Some(Exit::Detach));
        }
        KeyCode::Tab if state.complete_command_hint() => {}
        KeyCode::BackTab if state.command_hints_active() => {
            state.select_previous_command_hint();
        }
        KeyCode::Tab => {
            state.tab = state.tab.next();
            state.scroll = 0;
            refresh_current(client, state).await;
        }
        KeyCode::BackTab => {
            state.tab = state.tab.previous();
            state.scroll = 0;
            refresh_current(client, state).await;
        }
        KeyCode::F(5) => refresh_current(client, state).await,
        KeyCode::Up if state.history_navigation_active() => state.recall_previous_input(),
        KeyCode::Down if state.history_navigation_active() => state.recall_next_input(),
        KeyCode::Up if state.command_hints_active() => state.select_previous_command_hint(),
        KeyCode::Down if state.command_hints_active() => state.select_next_command_hint(),
        KeyCode::Up if state.tab == Tab::Chat => state.recall_previous_input(),
        KeyCode::Down if state.tab == Tab::Chat => state.recall_next_input(),
        KeyCode::F(6) if state.tab == Tab::Actions => {
            start_action_decision(client, state, true);
        }
        KeyCode::F(7) if state.tab == Tab::Actions => {
            start_action_decision(client, state, false);
        }
        KeyCode::F(6) if state.tab == Tab::Routines => {
            start_routine_operation(client, state, RoutineOperation::Run);
        }
        KeyCode::F(7) if state.tab == Tab::Routines => {
            start_routine_operation(client, state, RoutineOperation::Pause);
        }
        KeyCode::F(8) if state.tab == Tab::Routines => {
            start_routine_operation(client, state, RoutineOperation::Resume);
        }
        KeyCode::F(6) if state.tab == Tab::Today => {
            start_today_operation(client, state, TodayOperation::Primary);
        }
        KeyCode::F(7) if state.tab == Tab::Today => {
            start_today_operation(client, state, TodayOperation::Secondary);
        }
        KeyCode::F(8) if state.tab == Tab::Today => {
            start_today_delivery_toggle(client, state);
        }
        KeyCode::Up if state.tab == Tab::Actions => state.select_previous_action(),
        KeyCode::Down if state.tab == Tab::Actions => state.select_next_action(),
        KeyCode::Up if state.tab == Tab::Routines => state.select_previous_routine(),
        KeyCode::Down if state.tab == Tab::Routines => state.select_next_routine(),
        KeyCode::Up if state.tab == Tab::Today => state.select_previous_today(),
        KeyCode::Down if state.tab == Tab::Today => state.select_next_today(),
        KeyCode::Up => state.scroll = state.scroll.saturating_sub(1),
        KeyCode::Down => state.scroll = state.scroll.saturating_add(1),
        KeyCode::PageUp => state.scroll = state.scroll.saturating_sub(10),
        KeyCode::PageDown => state.scroll = state.scroll.saturating_add(10),
        KeyCode::Backspace => {
            state.input.pop();
            state.retry_operation_id = None;
            state.command_hint_index = 0;
            state.reset_history_navigation();
        }
        KeyCode::Enter => {
            if state.input.trim().is_empty() && state.tab == Tab::Routines {
                start_routine_operation(client, state, RoutineOperation::History);
            } else if state.input.trim().is_empty() && state.tab == Tab::Today {
                start_today_operation(client, state, TodayOperation::Open);
            } else if state.input.trim().is_empty() {
                refresh_current(client, state).await;
            } else if state.pending.is_none() {
                let input = std::mem::take(&mut state.input);
                state.command_hint_index = 0;
                state.record_input(&input);
                let operation_id = state
                    .retry_operation_id
                    .take()
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                state.start_command(client, input, operation_id, Tab::Chat);
            }
        }
        KeyCode::Char(character)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            state.input.push(character);
            state.retry_operation_id = None;
            state.command_hint_index = 0;
            state.reset_history_navigation();
        }
        _ => {}
    }
    Ok(None)
}

async fn finish_pending(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
) -> Result<(), TuiError> {
    if !state
        .pending
        .as_ref()
        .is_some_and(|task| task.is_finished())
    {
        return Ok(());
    }
    let (input, operation_id, destination, response) =
        state.pending.take().expect("pending task exists").await?;
    state.busy = false;
    let (text, render_markdown) = match response {
        Ok(mut response) => {
            state.model_choices = std::mem::take(&mut response.model_choices);
            state.model_index = 0;
            let render_markdown =
                destination == Tab::Chat && response.ok && !input.trim_start().starts_with('/');
            (format_response(response), render_markdown)
        }
        Err(error) => {
            if destination == Tab::Chat {
                state.input.clone_from(&input);
                state.retry_operation_id = Some(operation_id);
                (
                    format!("Error: {error}\nPress Enter to retry this exact operation."),
                    false,
                )
            } else {
                (
                    format!("Error: {error}\nRefresh this view before retrying."),
                    false,
                )
            }
        }
    };
    if destination == Tab::Actions {
        state.action_notice = Some(text);
        refresh_actions(client, state).await;
    } else if destination == Tab::Routines {
        state.routine_notice = Some(text);
        refresh_routines(client, state).await;
    } else if destination == Tab::Today {
        state.today_notice = Some(text);
        refresh_today(client, state).await;
    } else {
        state
            .chat
            .insert(0, ChatEntry::response(input, text, render_markdown));
        state.tab = Tab::Chat;
    }
    state.scroll = 0;
    Ok(())
}

fn start_action_decision(client: &LocalControlClient, state: &mut WorkspaceState, approve: bool) {
    if state.pending.is_some() {
        return;
    }
    let Some(action) = state.selected_action() else {
        state.action_notice = Some("No routine action is selected.".to_owned());
        return;
    };
    let Some(command) = action_decision_command(action, approve) else {
        state.action_notice = Some("Only actions awaiting a decision can be changed.".to_owned());
        return;
    };
    let action_id = action.id.clone();
    state.action_notice = Some(format!(
        "{} action {}...",
        if approve { "Approving" } else { "Rejecting" },
        action_id
    ));
    state.start_command(
        client,
        command,
        uuid::Uuid::new_v4().to_string(),
        Tab::Actions,
    );
}

fn action_decision_command(action: &RoutineActionControlItem, approve: bool) -> Option<String> {
    (action.status == "pending_decision").then(|| {
        format!(
            "/routine_action_{} {}",
            if approve { "approve" } else { "reject" },
            action.id
        )
    })
}

#[derive(Clone, Copy)]
enum RoutineOperation {
    Run,
    Pause,
    Resume,
    History,
}

impl RoutineOperation {
    const fn progress(self) -> &'static str {
        match self {
            Self::Run => "Queuing a run for",
            Self::Pause => "Pausing",
            Self::Resume => "Resuming",
            Self::History => "Loading history for",
        }
    }
}

fn start_routine_operation(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    operation: RoutineOperation,
) {
    if state.pending.is_some() {
        return;
    }
    let Some(routine) = state.selected_routine() else {
        state.routine_notice = Some("No routine is selected.".to_owned());
        return;
    };
    let command = match routine_operation_command(routine, operation) {
        Ok(command) => command,
        Err(message) => {
            state.routine_notice = Some(message.to_owned());
            return;
        }
    };
    let routine_id = routine.routine_id.clone();
    state.routine_notice = Some(format!("{} {}...", operation.progress(), routine_id));
    state.start_command(
        client,
        command,
        uuid::Uuid::new_v4().to_string(),
        Tab::Routines,
    );
}

fn routine_operation_command(
    routine: &RoutineDashboardControlItem,
    operation: RoutineOperation,
) -> Result<String, &'static str> {
    match operation {
        RoutineOperation::Run => Ok(format!("/routine_run {}", routine.routine_id)),
        RoutineOperation::Pause if routine.routine_status != "paused" => {
            Ok(format!("/routine_pause {}", routine.routine_id))
        }
        RoutineOperation::Pause => Err("The selected routine is already paused."),
        RoutineOperation::Resume if routine.routine_status == "paused" => {
            Ok(format!("/routine_resume {}", routine.routine_id))
        }
        RoutineOperation::Resume if routine.routine_status == "needs_attention" => Err(
            "This routine needs an explicit DST choice. Use /routine_resume <routine-id> earlier, later, or skip.",
        ),
        RoutineOperation::Resume => Err("Only paused routines can be resumed."),
        RoutineOperation::History => Ok(format!("/routine_runs {}", routine.routine_id)),
    }
}

#[derive(Clone, Copy)]
enum TodayOperation {
    Open,
    Primary,
    Secondary,
}

fn start_today_operation(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    operation: TodayOperation,
) {
    if state.pending.is_some() {
        return;
    }
    let Some(item) = state.selected_today() else {
        state.today_notice = Some("No Today item is selected.".to_owned());
        return;
    };
    let command = match today_operation_command(item, operation) {
        Ok(command) => command,
        Err(message) => {
            state.today_notice = Some(message.to_owned());
            return;
        }
    };
    state.today_notice = Some(format!("Working on {} {}...", item.kind, item.id));
    state.start_command(
        client,
        command,
        uuid::Uuid::new_v4().to_string(),
        Tab::Today,
    );
}

fn today_operation_command(
    item: &TodayControlItem,
    operation: TodayOperation,
) -> Result<String, &'static str> {
    match (item.kind.as_str(), operation) {
        ("todo" | "completed_todo", TodayOperation::Open) => Ok(format!("/todo_show {}", item.id)),
        ("routine_action", TodayOperation::Open) => Ok(format!("/routine_action_show {}", item.id)),
        ("routine", TodayOperation::Open) => Ok(format!("/routine_show {}", item.id)),
        ("project", TodayOperation::Open) => Ok(format!("/project_show {}", item.id)),
        ("todo", TodayOperation::Primary) => Ok(format!("/todo_complete {}", item.id)),
        ("reminder", TodayOperation::Primary) => {
            Ok(format!("/reminder_cancel {} confirm", item.id))
        }
        ("reminder", TodayOperation::Secondary) => Ok(format!("/reminder_snooze {} 1h", item.id)),
        ("approval", TodayOperation::Primary) => Ok(format!("/approve {}", item.id)),
        ("approval", TodayOperation::Secondary) => Ok(format!("/reject {}", item.id)),
        ("routine_action", TodayOperation::Primary) => {
            Ok(format!("/routine_action_approve {}", item.id))
        }
        ("routine_action", TodayOperation::Secondary) => {
            Ok(format!("/routine_action_reject {}", item.id))
        }
        ("approval", TodayOperation::Open) => {
            Err("The approval summary is already shown. Use F6 to approve or F7 to reject it.")
        }
        ("reminder", TodayOperation::Open) => {
            Err("Reminder details are already shown in the Today view.")
        }
        (_, TodayOperation::Open) => Err("The selected item has no detail view."),
        (_, TodayOperation::Primary) => Err("The selected item has no primary action."),
        (_, TodayOperation::Secondary) => Err("The selected item cannot be rejected."),
    }
}

fn start_today_delivery_toggle(client: &LocalControlClient, state: &mut WorkspaceState) {
    if state.pending.is_some() {
        return;
    }
    let command = match today_delivery_toggle_command(&state.today_delivery_status) {
        Ok(command) => command,
        Err(message) => {
            state.today_notice = Some(message.to_owned());
            return;
        }
    };
    state.today_notice = Some(format!(
        "{} scheduled Today delivery...",
        if state.today_delivery_status == "active" {
            "Pausing"
        } else {
            "Resuming"
        }
    ));
    state.start_command(
        client,
        command.to_owned(),
        uuid::Uuid::new_v4().to_string(),
        Tab::Today,
    );
}

fn today_delivery_toggle_command(status: &str) -> Result<&'static str, &'static str> {
    match status {
        "active" => Ok("/today_delivery pause"),
        "paused" => Ok("/today_delivery resume"),
        "needs_attention" => Err(
            "Scheduled delivery needs an explicit DST choice. Use /today_delivery resume earlier, later, or skip.",
        ),
        _ => Err(
            "Scheduled delivery is off. Use /today_delivery set daily <HH:MM> or set weekly <days> <HH:MM>.",
        ),
    }
}

fn format_response(response: super::control::ExecuteControlResponse) -> String {
    let mut text = if response.ok {
        response.text
    } else {
        format!("Error ({}): {}", response.status, response.text)
    };
    for approval in response.approvals {
        text.push_str(&format!(
            "\n\nApproval {}\n{}\n/approve {} | /reject {}",
            approval.id, approval.text, approval.id, approval.id
        ));
    }
    if let Some(artifact) = response.artifact {
        let artifact = crate::http::v1::Artifact {
            file_name: artifact.file_name,
            media_type: artifact.media_type,
            size_bytes: artifact.size_bytes,
            data_base64: artifact.data_base64,
        };
        match crate::cli::write_artifact(&artifact, None, false) {
            Ok(path) => text.push_str(&format!("\n\nArtifact: {}", path.display())),
            Err(error) => text.push_str(&format!("\n\nArtifact was not saved: {error}")),
        }
    }
    text
}

async fn refresh_current(client: &LocalControlClient, state: &mut WorkspaceState) {
    state.busy = true;
    let content = match state.tab {
        Tab::Chat => None,
        Tab::Today => {
            refresh_today(client, state).await;
            None
        }
        Tab::Todos => Some(command_text(client, "/todos all any any").await),
        Tab::Projects => Some(command_text(client, "/project_review").await),
        Tab::Schedule => {
            let calendar = command_text(client, "/calendar_agenda 7").await;
            let reminders = command_text(client, "/reminders all").await;
            let automations = command_text(client, "/automations all").await;
            Some(format!(
                "CALENDAR\n\n{calendar}\n\nREMINDERS\n\n{reminders}\n\nAUTOMATIONS\n\n{automations}"
            ))
        }
        Tab::Approvals => Some(command_text(client, "/approvals").await),
        Tab::Actions => {
            refresh_actions(client, state).await;
            None
        }
        Tab::Routines => {
            refresh_routines(client, state).await;
            None
        }
        Tab::Inbox => Some(inbox_text(client).await),
        Tab::Memory => Some(command_text(client, "/memories all").await),
        Tab::Status => {
            let models = command_text(client, "/models").await;
            let proactive = command_text(client, "/proactive show").await;
            Some(format!("MODELS\n\n{models}\n\nPROACTIVE\n\n{proactive}"))
        }
    };
    if let Some(content) = content {
        state.panels[state.tab.index()] = content;
    }
    state.busy = false;
}

async fn refresh_actions(client: &LocalControlClient, state: &mut WorkspaceState) {
    match client.routine_actions().await {
        Ok(response) => {
            if let Some(error) = response.error {
                state.actions.clear();
                state.selected_action = 0;
                state.action_error = Some(error);
            } else {
                state.action_error = None;
                state.replace_actions(response.items);
            }
        }
        Err(error) => {
            state.actions.clear();
            state.selected_action = 0;
            state.action_error = Some(format!("Error: {error}"));
        }
    }
}

async fn command_text(client: &LocalControlClient, command: &str) -> String {
    client
        .execute(command)
        .await
        .map(|response| response.text)
        .unwrap_or_else(|error| format!("Error: {error}"))
}

async fn inbox_text(client: &LocalControlClient) -> String {
    match client.inbox().await {
        Ok(response) => {
            if let Some(error) = response.error {
                return error;
            }
            if response.items.is_empty() {
                return "No terminal notifications.".to_owned();
            }
            response
                .items
                .iter()
                .map(format_inbox_item)
                .collect::<Vec<_>>()
                .join("\n\n")
        }
        Err(error) => format!("Error: {error}"),
    }
}

async fn refresh_today(client: &LocalControlClient, state: &mut WorkspaceState) {
    match client.today().await {
        Ok(response) => {
            if let Some(error) = response.error {
                state.today_items.clear();
                state.selected_today = 0;
                state.today_delivery_status = "off".to_owned();
                state.today_delivery_summary.clear();
                state.today_error = Some(error);
            } else {
                state.today_error = None;
                state.today_date = response.local_date;
                state.today_timezone = response.timezone;
                state.today_delivery_status = response.delivery_status;
                state.today_delivery_summary = response.delivery_summary;
                state.replace_today_items(response.items);
            }
        }
        Err(error) => {
            state.today_items.clear();
            state.selected_today = 0;
            state.today_delivery_status = "off".to_owned();
            state.today_delivery_summary.clear();
            state.today_error = Some(format!("Error: {error}"));
        }
    }
}

fn format_today(state: &WorkspaceState) -> String {
    if let Some(error) = state.today_error.as_deref() {
        return error.to_owned();
    }
    let mut output = format!("Today — {} ({})", state.today_date, state.today_timezone);
    if !state.today_delivery_summary.is_empty() {
        output.push_str("\n\n");
        output.push_str(&state.today_delivery_summary);
    }
    if state.today_items.is_empty() {
        output.push_str("\n\nNothing needs attention or is scheduled for today.");
    } else {
        let mut section = None;
        for (index, item) in state.today_items.iter().enumerate() {
            if section != Some(item.section.as_str()) {
                output.push_str("\n\n");
                output.push_str(&item.section);
                section = Some(item.section.as_str());
            }
            output.push('\n');
            output.push_str(&format_today_item(item, index == state.selected_today));
        }
    }
    if let Some(notice) = state.today_notice.as_deref() {
        output.push_str("\n\n");
        output.push_str(notice);
    }
    output
}

fn format_today_item(item: &TodayControlItem, selected: bool) -> String {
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

async fn refresh_routines(client: &LocalControlClient, state: &mut WorkspaceState) {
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

fn format_routines(state: &WorkspaceState) -> String {
    let mut sections = Vec::new();
    if let Some(error) = state.routine_error.as_deref() {
        sections.push(error.to_owned());
    } else if state.routines.is_empty() {
        sections.push("No active routines.".to_owned());
    } else {
        sections.extend(state.routines.iter().enumerate().map(|(index, routine)| {
            format_routine_dashboard_item(routine, index == state.selected_routine)
        }));
    }
    if let Some(notice) = state.routine_notice.as_deref() {
        sections.push(notice.to_owned());
    }
    if !state.routine_runs.is_empty() {
        sections.push(format!(
            "RECENT RUNS\n\n{}",
            state
                .routine_runs
                .iter()
                .map(format_routine_run)
                .collect::<Vec<_>>()
                .join("\n\n")
        ));
    }
    sections.join("\n\n")
}

fn format_routine_dashboard_item(item: &RoutineDashboardControlItem, selected: bool) -> String {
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

fn format_routine_run(run: &RoutineRunControlItem) -> String {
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

fn format_inbox_item(item: &InboxControlItem) -> String {
    let marker = if item.unread { "NEW" } else { "READ" };
    format!("[{marker}] {}\n{}", item.created_at, item.content)
}

fn format_actions(state: &WorkspaceState) -> String {
    let mut sections = Vec::new();
    if let Some(notice) = state.action_notice.as_deref() {
        sections.push(notice.to_owned());
    }
    if let Some(error) = state.action_error.as_deref() {
        sections.push(error.to_owned());
    } else if state.actions.is_empty() {
        sections.push("No active routine actions.".to_owned());
    } else {
        sections.extend(
            state
                .actions
                .iter()
                .enumerate()
                .map(|(index, action)| format_action(action, index == state.selected_action)),
        );
    }
    sections.join("\n\n")
}

fn format_action(action: &RoutineActionControlItem, selected: bool) -> String {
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

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChatEntry {
    input: Option<String>,
    response: String,
    render_markdown: bool,
}

impl ChatEntry {
    fn response(input: String, response: String, render_markdown: bool) -> Self {
        Self {
            input: Some(input),
            response,
            render_markdown,
        }
    }

    fn notice(message: impl Into<String>) -> Self {
        Self {
            input: None,
            response: message.into(),
            render_markdown: false,
        }
    }

    fn plain_text(&self) -> String {
        self.input.as_ref().map_or_else(
            || self.response.clone(),
            |input| format!("> {input}\n\n{}", self.response),
        )
    }
}

fn render_chat(entries: &[ChatEntry]) -> Text<'static> {
    if entries.is_empty() {
        return Text::raw("Type a message or slash command below.");
    }
    let mut lines = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(input) = entry.input.as_deref() {
            lines.push(Line::from(vec![
                Span::styled("> ", Style::default().fg(Color::Cyan)),
                Span::raw(input.to_owned()),
            ]));
            lines.push(Line::default());
        }
        if entry.render_markdown {
            lines.extend(render_markdown(&entry.response));
        } else {
            lines.extend(plain_lines(&entry.response));
        }
        if index + 1 < entries.len() {
            lines.push(Line::default());
        }
    }
    Text::from(lines)
}

fn plain_lines(text: &str) -> Vec<Line<'static>> {
    text.split('\n')
        .map(|line| Line::from(line.to_owned()))
        .collect()
}

fn render_markdown(markdown: &str) -> Vec<Line<'static>> {
    MarkdownRenderer::default().render(markdown)
}

#[derive(Default)]
struct MarkdownRenderer {
    lines: Vec<Line<'static>>,
    spans: Vec<Span<'static>>,
    heading: Option<HeadingLevel>,
    strong_depth: usize,
    emphasis_depth: usize,
    strikethrough_depth: usize,
    quote_depth: usize,
    lists: Vec<Option<u64>>,
    links: Vec<String>,
    code_block: bool,
}

impl MarkdownRenderer {
    fn render(mut self, markdown: &str) -> Vec<Line<'static>> {
        let options =
            Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
        for event in Parser::new_ext(markdown, options) {
            self.event(event);
        }
        self.flush_line();
        while self.lines.last().is_some_and(|line| line.spans.is_empty()) {
            self.lines.pop();
        }
        self.lines
    }

    fn event(&mut self, event: MarkdownEvent<'_>) {
        match event {
            MarkdownEvent::Start(tag) => self.start(tag),
            MarkdownEvent::End(tag) => self.end(tag),
            MarkdownEvent::Text(text) => self.push_text(&text, self.text_style()),
            MarkdownEvent::Code(code) => self.push_text(
                &code,
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::DIM),
            ),
            MarkdownEvent::SoftBreak => self.push_text(" ", self.text_style()),
            MarkdownEvent::HardBreak => self.flush_line(),
            MarkdownEvent::Rule => {
                self.flush_line();
                self.spans.push(Span::styled(
                    "────────────────────────",
                    Style::default().fg(Color::DarkGray),
                ));
                self.flush_line();
            }
            MarkdownEvent::TaskListMarker(checked) => self.push_text(
                if checked { "[x] " } else { "[ ] " },
                Style::default().fg(Color::Cyan),
            ),
            MarkdownEvent::FootnoteReference(reference) => {
                self.push_text(&format!("[{reference}]"), Style::default().fg(Color::Blue))
            }
            MarkdownEvent::Html(html) | MarkdownEvent::InlineHtml(html) => self.push_text(
                &html,
                Style::default()
                    .fg(Color::DarkGray)
                    .add_modifier(Modifier::DIM),
            ),
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush_line();
                self.heading = Some(level);
            }
            Tag::BlockQuote(_) => {
                self.flush_line();
                self.quote_depth += 1;
            }
            Tag::CodeBlock(_) => {
                self.flush_line();
                self.code_block = true;
            }
            Tag::List(start) => {
                self.flush_line();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush_line();
                self.add_container_prefix();
                for _ in 1..self.lists.len() {
                    self.spans.push(Span::raw("  "));
                }
                let marker = match self.lists.last_mut() {
                    Some(Some(next)) => {
                        let marker = format!("{next}. ");
                        *next = next.saturating_add(1);
                        marker
                    }
                    _ => "• ".to_owned(),
                };
                self.spans
                    .push(Span::styled(marker, Style::default().fg(Color::Cyan)));
            }
            Tag::Strong => self.strong_depth += 1,
            Tag::Emphasis => self.emphasis_depth += 1,
            Tag::Strikethrough => self.strikethrough_depth += 1,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push(dest_url.into_string());
            }
            Tag::TableCell if !self.spans.is_empty() => {
                self.spans
                    .push(Span::styled(" │ ", Style::default().fg(Color::DarkGray)));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_line();
                if self.lists.is_empty() {
                    self.blank_line();
                }
            }
            TagEnd::Heading(_) => {
                self.flush_line();
                self.blank_line();
                self.heading = None;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_line();
                self.quote_depth = self.quote_depth.saturating_sub(1);
                self.blank_line();
            }
            TagEnd::CodeBlock => {
                self.flush_line();
                self.code_block = false;
                self.blank_line();
            }
            TagEnd::List(_) => {
                self.flush_line();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank_line();
                }
            }
            TagEnd::Item | TagEnd::TableRow => self.flush_line(),
            TagEnd::Strong => self.strong_depth = self.strong_depth.saturating_sub(1),
            TagEnd::Emphasis => self.emphasis_depth = self.emphasis_depth.saturating_sub(1),
            TagEnd::Strikethrough => {
                self.strikethrough_depth = self.strikethrough_depth.saturating_sub(1);
            }
            TagEnd::Link | TagEnd::Image => {
                if let Some(destination) = self.links.pop()
                    && !destination.is_empty()
                {
                    self.push_text(
                        &format!(" ({destination})"),
                        Style::default().fg(Color::Blue).add_modifier(Modifier::DIM),
                    );
                }
            }
            _ => {}
        }
    }

    fn text_style(&self) -> Style {
        let mut style = match self.heading {
            Some(HeadingLevel::H1) => Style::default().fg(Color::Cyan),
            Some(HeadingLevel::H2) => Style::default().fg(Color::Blue),
            Some(_) => Style::default().fg(Color::Magenta),
            None if self.code_block => Style::default().fg(Color::Yellow),
            None if !self.links.is_empty() => Style::default().fg(Color::Blue),
            None => Style::default(),
        };
        if self.heading.is_some() || self.strong_depth > 0 {
            style = style.add_modifier(Modifier::BOLD);
        }
        if self.emphasis_depth > 0 {
            style = style.add_modifier(Modifier::ITALIC);
        }
        if self.strikethrough_depth > 0 {
            style = style.add_modifier(Modifier::CROSSED_OUT);
        }
        if !self.links.is_empty() {
            style = style.add_modifier(Modifier::UNDERLINED);
        }
        style
    }

    fn push_text(&mut self, text: &str, style: Style) {
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                self.flush_line();
            }
            if !part.is_empty() {
                self.add_container_prefix();
                self.spans.push(Span::styled(part.to_owned(), style));
            }
        }
    }

    fn add_container_prefix(&mut self) {
        if self.spans.is_empty() && self.quote_depth > 0 {
            self.spans.push(Span::styled(
                "│ ".repeat(self.quote_depth),
                Style::default().fg(Color::DarkGray),
            ));
        }
    }

    fn flush_line(&mut self) {
        if !self.spans.is_empty() {
            self.lines.push(Line::from(std::mem::take(&mut self.spans)));
        }
    }

    fn blank_line(&mut self) {
        self.flush_line();
        if self.lines.last().is_some_and(|line| !line.spans.is_empty()) {
            self.lines.push(Line::default());
        }
    }
}

struct CommandHints {
    specs: Vec<&'static CommandSpec>,
    argument_mode: bool,
}

fn command_hints(input: &str) -> Option<CommandHints> {
    let command = input.strip_prefix('/')?;
    let argument_mode = command.chars().any(char::is_whitespace);
    let name = command.split_whitespace().next().unwrap_or_default();
    let specs: Vec<&'static CommandSpec> = if argument_mode {
        COMMANDS
            .iter()
            .filter(|spec| spec.name == name)
            .take(1)
            .collect()
    } else {
        COMMANDS
            .iter()
            .filter(|spec| spec.name.starts_with(name))
            .take(MAX_COMMAND_HINTS)
            .collect()
    };
    (!specs.is_empty()).then_some(CommandHints {
        specs,
        argument_mode,
    })
}

fn command_hint_lines(hints: &CommandHints, selected: usize) -> Vec<Line<'static>> {
    if hints.argument_mode {
        return vec![Line::from(vec![
            Span::styled("Usage: ", Style::default().fg(Color::DarkGray)),
            Span::styled(hints.specs[0].usage, Style::default().fg(Color::Cyan)),
        ])];
    }
    hints
        .specs
        .iter()
        .enumerate()
        .map(|(index, spec)| {
            let is_selected = index == selected.min(hints.specs.len().saturating_sub(1));
            Line::from(vec![
                Span::styled(
                    if is_selected { "> " } else { "  " },
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(
                    spec.usage,
                    if is_selected {
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(Color::Gray)
                    },
                ),
            ])
        })
        .collect()
}

fn draw(frame: &mut ratatui::Frame<'_>, state: &WorkspaceState) {
    let area = frame.area();
    let command_hints = command_hints(&state.input);
    let hint_height = if state.picking_model() {
        3
    } else {
        command_hints
            .as_ref()
            .map_or(0, |hints| u16::try_from(hints.specs.len()).unwrap_or(6) + 2)
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Length(hint_height),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(area);
    let titles = TABS
        .iter()
        .map(|title| Line::from(Span::styled(*title, Style::default().fg(Color::Gray))))
        .collect::<Vec<_>>();
    frame.render_widget(
        Tabs::new(titles)
            .select(state.tab.index())
            .highlight_style(
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Assistant Maxxing"),
            ),
        chunks[0],
    );
    frame.render_widget(
        Paragraph::new(state.rendered_content())
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(state.tab.title()),
            )
            .wrap(Wrap { trim: false })
            .scroll((state.scroll, 0)),
        chunks[1],
    );
    if state.picking_model() {
        frame.render_widget(
            Paragraph::new(format!(
                "{}/{}  {}",
                state.model_index + 1,
                state.model_choices.len(),
                state.model_choices[state.model_index].0
            ))
            .block(Block::default().borders(Borders::ALL).title("Model picker")),
            chunks[2],
        );
    } else if let Some(hints) = command_hints.as_ref() {
        frame.render_widget(
            Paragraph::new(command_hint_lines(hints, state.command_hint_index)).block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Command hints"),
            ),
            chunks[2],
        );
    }
    let input_title = if state.busy { "Working..." } else { "Command" };
    frame.render_widget(
        Paragraph::new(state.input.as_str())
            .block(Block::default().borders(Borders::ALL).title(input_title)),
        chunks[3],
    );
    let help = if state.picking_model() {
        "↑/↓: select  Enter: fill command  Esc: close picker"
    } else if state.history_navigation_active() {
        "↑/↓: history  Tab: complete command  Enter: run  PgUp/PgDn: scroll"
    } else if command_hints.is_some() {
        "↑/↓: select  Tab: complete  Enter: run  Esc: detach"
    } else if state.tab == Tab::Chat {
        "↑/↓: history  PgUp/PgDn: scroll  Tab: navigate  F9: play  Esc: detach  Ctrl+C: shutdown"
    } else if state.tab == Tab::Actions {
        "↑/↓: select  F6: approve  F7: reject  F5: refresh  F9: play  Tab: navigate"
    } else if state.tab == Tab::Today {
        today_help(state)
    } else if state.tab == Tab::Routines {
        "↑/↓: select  Enter: history  F6: run  F7: pause  F8: resume  F9: play  Tab: navigate"
    } else {
        "Tab: navigate  F5: refresh  F9: play  Ctrl+R: read inbox  Esc: detach  Ctrl+C: shutdown"
    };
    frame.render_widget(Paragraph::new(help), chunks[4]);
    if !state.busy {
        let input_width = chunks[3].width.saturating_sub(2);
        frame.set_cursor_position((
            chunks[3].x
                + 1
                + u16::try_from(state.input.chars().count())
                    .unwrap_or(u16::MAX)
                    .min(input_width.saturating_sub(1)),
            chunks[3].y + 1,
        ));
    }
}

async fn launch_game(client: &LocalControlClient) -> Result<ExitStatus, GameLaunchError> {
    let executable = game_executable_path(
        &std::env::current_exe().map_err(GameLaunchError::CurrentExecutable)?,
        std::env::var_os("ASSISTANT_MAXXING_GAME_EXECUTABLE"),
    )?;
    if !executable.is_file() {
        return Err(GameLaunchError::NotInstalled);
    }
    let game_session = client
        .create_game_session()
        .await
        .map_err(GameLaunchError::Control)?;
    let mut command = configured_game_command(&executable, &game_session);
    let result = match command.spawn() {
        Ok(mut child) => {
            let mut heartbeat = tokio::time::interval(ATTACHMENT_HEARTBEAT);
            loop {
                tokio::select! {
                    status = child.wait() => break status.map_err(GameLaunchError::Wait),
                    _ = heartbeat.tick() => {
                        if let Err(error) = client.heartbeat().await {
                            break Err(GameLaunchError::Control(error));
                        }
                        if let Err(error) = client
                            .refresh_game_session(&game_session.session_id)
                            .await
                        {
                            break Err(GameLaunchError::Control(error));
                        }
                    },
                }
            }
        }
        Err(error) => Err(GameLaunchError::Start(error)),
    };
    let revoke_result = client
        .revoke_game_session(&game_session.session_id)
        .await
        .map_err(GameLaunchError::Control);
    match (result, revoke_result) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(status), Ok(())) => Ok(status),
    }
}

fn configured_game_command(
    executable: &Path,
    game_session: &GameSessionLaunch,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(executable);
    command.env_clear();
    for key in GAME_ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    if let Some(directory) = executable.parent() {
        command.current_dir(directory);
    }
    command
        .env("ASSISTANT_API_URL", &game_session.api_url)
        .env("ASSISTANT_API_TOKEN", &game_session.credential)
        .kill_on_drop(true);
    command
}

fn game_executable_path(
    assistant_executable: &Path,
    configured: Option<OsString>,
) -> Result<PathBuf, GameLaunchError> {
    if let Some(configured) = configured {
        let path = PathBuf::from(configured);
        return path
            .is_absolute()
            .then_some(path)
            .ok_or(GameLaunchError::ConfiguredPathNotAbsolute);
    }
    let directory = assistant_executable
        .parent()
        .ok_or(GameLaunchError::MissingExecutableDirectory)?;
    Ok(directory.join(format!("assistant-game{}", std::env::consts::EXE_SUFFIX)))
}

fn record_game_result(state: &mut WorkspaceState, result: Result<ExitStatus, GameLaunchError>) {
    let message = match result {
        Ok(status) if status.success() => "Game closed. Welcome back.".to_owned(),
        Ok(status) => format!(
            "The game exited unsuccessfully ({}).",
            status
                .code()
                .map_or_else(|| "terminated".to_owned(), |code| format!("code {code}"))
        ),
        Err(error) => format!("Game launch failed: {error}"),
    };
    state.chat.insert(0, ChatEntry::notice(message));
    state.tab = Tab::Chat;
    state.scroll = 0;
}

fn today_help(state: &WorkspaceState) -> &'static str {
    match state.selected_today().map(|item| item.kind.as_str()) {
        Some("todo") => {
            "↑/↓: select  Enter: details  F6: complete  F8: delivery  F9: play  F5: refresh"
        }
        Some("reminder") => {
            "↑/↓: select  F6: cancel  F7: snooze  F8: delivery  F9: play  F5: refresh"
        }
        Some("approval" | "routine_action") => {
            "↑/↓: select  F6: approve  F7: reject  F8: delivery  F9: play  F5: refresh"
        }
        Some("routine" | "project" | "completed_todo") => {
            "↑/↓: select  Enter: details  F8: delivery  F9: play  F5: refresh"
        }
        _ => "↑/↓: select  F8: delivery  F9: play  F5: refresh  Tab: navigate",
    }
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exit {
    Detach,
    Shutdown,
}

impl TerminalGuard {
    fn enter() -> Result<Self, TuiError> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(error.into());
        }
        match Terminal::new(CrosstermBackend::new(stdout)) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(error) => {
                let mut stdout = io::stdout();
                let _ = execute!(stdout, LeaveAlternateScreen);
                let _ = disable_raw_mode();
                Err(error.into())
            }
        }
    }

    fn draw(&mut self, draw: impl FnOnce(&mut ratatui::Frame<'_>)) -> Result<(), TuiError> {
        self.terminal.draw(draw)?;
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Chat,
    Today,
    Todos,
    Projects,
    Schedule,
    Approvals,
    Actions,
    Routines,
    Inbox,
    Memory,
    Status,
}

impl Tab {
    const fn index(self) -> usize {
        self as usize
    }

    const fn title(self) -> &'static str {
        TABS[self.index()]
    }

    const fn next(self) -> Self {
        match self {
            Self::Chat => Self::Today,
            Self::Today => Self::Todos,
            Self::Todos => Self::Projects,
            Self::Projects => Self::Schedule,
            Self::Schedule => Self::Approvals,
            Self::Approvals => Self::Actions,
            Self::Actions => Self::Routines,
            Self::Routines => Self::Inbox,
            Self::Inbox => Self::Memory,
            Self::Memory => Self::Status,
            Self::Status => Self::Chat,
        }
    }

    const fn previous(self) -> Self {
        match self {
            Self::Chat => Self::Status,
            Self::Today => Self::Chat,
            Self::Todos => Self::Today,
            Self::Projects => Self::Todos,
            Self::Schedule => Self::Projects,
            Self::Approvals => Self::Schedule,
            Self::Actions => Self::Approvals,
            Self::Routines => Self::Actions,
            Self::Inbox => Self::Routines,
            Self::Memory => Self::Inbox,
            Self::Status => Self::Memory,
        }
    }

    const fn refresh_interval(self) -> Option<Duration> {
        match self {
            Self::Today => Some(TODAY_REFRESH),
            Self::Actions | Self::Routines | Self::Inbox => Some(LIVE_REFRESH),
            _ => None,
        }
    }
}

struct WorkspaceState {
    model_choices: Vec<(String, String)>,
    model_index: usize,
    tab: Tab,
    input: String,
    chat: Vec<ChatEntry>,
    today_items: Vec<TodayControlItem>,
    selected_today: usize,
    today_date: String,
    today_timezone: String,
    today_delivery_status: String,
    today_delivery_summary: String,
    today_notice: Option<String>,
    today_error: Option<String>,
    actions: Vec<RoutineActionControlItem>,
    selected_action: usize,
    action_notice: Option<String>,
    action_error: Option<String>,
    routines: Vec<RoutineDashboardControlItem>,
    routine_runs: Vec<RoutineRunControlItem>,
    selected_routine: usize,
    routine_notice: Option<String>,
    routine_error: Option<String>,
    panels: [String; TABS.len()],
    scroll: u16,
    busy: bool,
    pending: Option<tokio::task::JoinHandle<PendingCommandResult>>,
    retry_operation_id: Option<String>,
    command_hint_index: usize,
    input_history: Vec<String>,
    history_index: Option<usize>,
    history_draft: String,
}

type PendingCommandResult = (
    String,
    String,
    Tab,
    Result<super::control::ExecuteControlResponse, LocalControlError>,
);

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            tab: Tab::default(),
            model_choices: Vec::new(),
            model_index: 0,
            input: String::new(),
            chat: Vec::new(),
            today_items: Vec::new(),
            selected_today: 0,
            today_date: String::new(),
            today_timezone: String::new(),
            today_delivery_status: "off".to_owned(),
            today_delivery_summary: String::new(),
            today_notice: None,
            today_error: None,
            actions: Vec::new(),
            selected_action: 0,
            action_notice: None,
            action_error: None,
            routines: Vec::new(),
            routine_runs: Vec::new(),
            selected_routine: 0,
            routine_notice: None,
            routine_error: None,
            panels: std::array::from_fn(|_| String::new()),
            scroll: 0,
            busy: false,
            pending: None,
            retry_operation_id: None,
            command_hint_index: 0,
            input_history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
        }
    }
}

impl WorkspaceState {
    fn picking_model(&self) -> bool {
        self.tab == Tab::Chat
            && !self.busy
            && self.input.is_empty()
            && !self.model_choices.is_empty()
    }
    const fn history_navigation_active(&self) -> bool {
        self.history_index.is_some()
    }

    fn record_input(&mut self, input: &str) {
        if self.input_history.last().is_none_or(|last| last != input) {
            if self.input_history.len() == MAX_INPUT_HISTORY {
                self.input_history.remove(0);
            }
            self.input_history.push(input.to_owned());
        }
        self.reset_history_navigation();
    }

    fn recall_previous_input(&mut self) {
        if self.input_history.is_empty() {
            return;
        }
        let index = match self.history_index {
            Some(index) => index.saturating_sub(1),
            None => {
                self.history_draft.clone_from(&self.input);
                self.input_history.len() - 1
            }
        };
        self.history_index = Some(index);
        self.input.clone_from(&self.input_history[index]);
        self.retry_operation_id = None;
        self.command_hint_index = 0;
    }

    fn recall_next_input(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index + 1 < self.input_history.len() {
            let next = index + 1;
            self.history_index = Some(next);
            self.input.clone_from(&self.input_history[next]);
        } else {
            self.history_index = None;
            self.input = std::mem::take(&mut self.history_draft);
        }
        self.retry_operation_id = None;
        self.command_hint_index = 0;
    }

    fn reset_history_navigation(&mut self) {
        self.history_index = None;
        self.history_draft.clear();
    }

    fn command_hints_active(&self) -> bool {
        command_hints(&self.input).is_some()
    }

    fn select_previous_command_hint(&mut self) {
        let Some(hints) = command_hints(&self.input) else {
            self.command_hint_index = 0;
            return;
        };
        self.command_hint_index = if self.command_hint_index == 0 {
            hints.specs.len().saturating_sub(1)
        } else {
            self.command_hint_index - 1
        };
    }

    fn select_next_command_hint(&mut self) {
        let Some(hints) = command_hints(&self.input) else {
            self.command_hint_index = 0;
            return;
        };
        self.command_hint_index = (self.command_hint_index + 1) % hints.specs.len();
    }

    fn complete_command_hint(&mut self) -> bool {
        let Some(hints) = command_hints(&self.input) else {
            return false;
        };
        if hints.argument_mode {
            return true;
        }
        let spec = hints.specs[self
            .command_hint_index
            .min(hints.specs.len().saturating_sub(1))];
        self.input = format!("/{}", spec.name);
        if spec.usage.contains(' ') {
            self.input.push(' ');
        }
        self.retry_operation_id = None;
        self.command_hint_index = 0;
        self.reset_history_navigation();
        true
    }

    fn content(&self) -> String {
        if self.tab == Tab::Chat {
            if self.chat.is_empty() {
                "Type a message or slash command below.".to_owned()
            } else {
                self.chat
                    .iter()
                    .map(ChatEntry::plain_text)
                    .collect::<Vec<_>>()
                    .join("\n\n")
            }
        } else if self.tab == Tab::Actions {
            format_actions(self)
        } else if self.tab == Tab::Today {
            format_today(self)
        } else if self.tab == Tab::Routines {
            format_routines(self)
        } else {
            self.panels[self.tab.index()].clone()
        }
    }

    fn rendered_content(&self) -> Text<'static> {
        if self.tab == Tab::Chat {
            render_chat(&self.chat)
        } else {
            Text::raw(self.content())
        }
    }

    fn start_command(
        &mut self,
        client: &LocalControlClient,
        input: String,
        operation_id: String,
        destination: Tab,
    ) {
        self.busy = true;
        let command_client = client.clone();
        self.pending = Some(tokio::spawn(async move {
            let response = command_client
                .execute_with_operation_id(input.clone(), operation_id.clone())
                .await;
            (input, operation_id, destination, response)
        }));
    }

    fn selected_action(&self) -> Option<&RoutineActionControlItem> {
        self.actions.get(self.selected_action)
    }

    fn selected_today(&self) -> Option<&TodayControlItem> {
        self.today_items.get(self.selected_today)
    }

    fn select_previous_today(&mut self) {
        let previous = self.selected_today;
        self.selected_today = self.selected_today.saturating_sub(1);
        if self.selected_today != previous {
            self.today_notice = None;
        }
        self.align_today_scroll();
    }

    fn select_next_today(&mut self) {
        let previous = self.selected_today;
        if self.selected_today + 1 < self.today_items.len() {
            self.selected_today += 1;
        }
        if self.selected_today != previous {
            self.today_notice = None;
        }
        self.align_today_scroll();
    }

    fn replace_today_items(&mut self, items: Vec<TodayControlItem>) {
        let selected = self
            .selected_today()
            .map(|item| (item.kind.clone(), item.id.clone()));
        self.today_items = items;
        self.selected_today = selected
            .and_then(|selected| {
                self.today_items
                    .iter()
                    .position(|item| item.kind == selected.0 && item.id == selected.1)
            })
            .unwrap_or_else(|| {
                self.selected_today
                    .min(self.today_items.len().saturating_sub(1))
            });
        self.align_today_scroll();
    }

    fn align_today_scroll(&mut self) {
        self.scroll = u16::try_from(self.selected_today.saturating_mul(2)).unwrap_or(u16::MAX);
    }

    fn select_previous_action(&mut self) {
        self.selected_action = self.selected_action.saturating_sub(1);
        self.align_action_scroll();
    }

    fn select_next_action(&mut self) {
        if self.selected_action + 1 < self.actions.len() {
            self.selected_action += 1;
        }
        self.align_action_scroll();
    }

    fn replace_actions(&mut self, actions: Vec<RoutineActionControlItem>) {
        let selected_id = self.selected_action().map(|action| action.id.clone());
        self.actions = actions;
        self.selected_action = selected_id
            .and_then(|id| self.actions.iter().position(|action| action.id == id))
            .unwrap_or_else(|| {
                self.selected_action
                    .min(self.actions.len().saturating_sub(1))
            });
        self.align_action_scroll();
    }

    fn align_action_scroll(&mut self) {
        self.scroll = u16::try_from(self.selected_action.saturating_mul(4)).unwrap_or(u16::MAX);
    }

    fn selected_routine(&self) -> Option<&RoutineDashboardControlItem> {
        self.routines.get(self.selected_routine)
    }

    fn select_previous_routine(&mut self) {
        let previous = self.selected_routine;
        self.selected_routine = self.selected_routine.saturating_sub(1);
        if self.selected_routine != previous {
            self.routine_notice = None;
        }
        self.align_routine_scroll();
    }

    fn select_next_routine(&mut self) {
        let previous = self.selected_routine;
        if self.selected_routine + 1 < self.routines.len() {
            self.selected_routine += 1;
        }
        if self.selected_routine != previous {
            self.routine_notice = None;
        }
        self.align_routine_scroll();
    }

    fn replace_routines(&mut self, routines: Vec<RoutineDashboardControlItem>) {
        let selected_id = self
            .selected_routine()
            .map(|routine| routine.routine_id.clone());
        self.routines = routines;
        self.selected_routine = selected_id
            .and_then(|id| {
                self.routines
                    .iter()
                    .position(|routine| routine.routine_id == id)
            })
            .unwrap_or_else(|| {
                self.selected_routine
                    .min(self.routines.len().saturating_sub(1))
            });
        self.align_routine_scroll();
    }

    fn align_routine_scroll(&mut self) {
        self.scroll = u16::try_from(self.selected_routine.saturating_mul(4)).unwrap_or(u16::MAX);
    }

    fn cancel_pending(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
        self.busy = false;
    }
}

impl Drop for WorkspaceState {
    fn drop(&mut self) {
        self.cancel_pending();
    }
}

#[derive(Debug, Error)]
pub(crate) enum TuiError {
    #[error("terminal UI I/O failed")]
    Io(#[from] io::Error),
    #[error("terminal UI input task failed")]
    Join(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Control(#[from] LocalControlError),
}

#[derive(Debug, Error)]
enum GameLaunchError {
    #[error("could not locate the running assistant executable")]
    CurrentExecutable(#[source] io::Error),
    #[error("the configured game executable path must be absolute")]
    ConfiguredPathNotAbsolute,
    #[error("the assistant executable has no parent directory")]
    MissingExecutableDirectory,
    #[error(
        "the game executable is not installed; build or install assistant-game beside assistant-maxxing"
    )]
    NotInstalled,
    #[error("the game process could not be started")]
    Start(#[source] io::Error),
    #[error("the game process could not be observed")]
    Wait(#[source] io::Error),
    #[error("the assistant connection was lost while the game was running")]
    Control(#[source] LocalControlError),
}

impl TuiError {
    pub(crate) fn attachment_was_lost(&self) -> bool {
        matches!(
            self,
            Self::Control(LocalControlError::AlreadyAttached | LocalControlError::Unauthorized)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ChatEntry, RoutineActionControlItem, RoutineDashboardControlItem, RoutineOperation,
        RoutineRunControlItem, Tab, TodayControlItem, TodayOperation, WorkspaceState,
        action_decision_command, command_hint_lines, command_hints, configured_game_command,
        format_actions, format_response, format_routine_dashboard_item, format_routine_run,
        format_routines, format_today, game_executable_path, render_chat, render_markdown,
        routine_operation_command, today_delivery_toggle_command, today_operation_command,
    };
    use crate::terminal::control::GameSessionLaunch;
    use ratatui::style::{Color, Modifier};

    #[test]
    fn tabs_cycle_in_both_directions() {
        assert_eq!(Tab::Chat.previous(), Tab::Status);
        assert_eq!(Tab::Status.next(), Tab::Chat);
        assert_eq!(Tab::Chat.next(), Tab::Today);
        assert_eq!(Tab::Todos.previous(), Tab::Today);
        assert_eq!(Tab::Approvals.next(), Tab::Actions);
        assert_eq!(Tab::Actions.next(), Tab::Routines);
        assert_eq!(Tab::Inbox.previous(), Tab::Routines);
    }

    #[test]
    fn game_executable_defaults_to_a_sibling_and_requires_absolute_override() {
        let assistant = if cfg!(windows) {
            std::path::Path::new(r"C:\apps\assistant-maxxing.exe")
        } else {
            std::path::Path::new("/apps/assistant-maxxing")
        };
        let expected = assistant
            .parent()
            .unwrap()
            .join(format!("assistant-game{}", std::env::consts::EXE_SUFFIX));
        assert_eq!(game_executable_path(assistant, None).unwrap(), expected);
        assert!(game_executable_path(assistant, Some("relative-game".into())).is_err());
    }

    #[test]
    fn game_command_receives_only_the_ephemeral_api_handoff() {
        let session = GameSessionLaunch {
            session_id: "session-id".to_owned(),
            api_url: "http://127.0.0.1:3000".to_owned(),
            credential: "temporary-game-credential".to_owned(),
        };
        let command = configured_game_command(std::path::Path::new("assistant-game"), &session);
        let environment = command
            .as_std()
            .get_envs()
            .map(|(key, value)| {
                (
                    key.to_string_lossy().into_owned(),
                    value.map(|value| value.to_string_lossy().into_owned()),
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(
            environment.get("ASSISTANT_API_URL"),
            Some(&Some("http://127.0.0.1:3000".to_owned()))
        );
        assert_eq!(
            environment.get("ASSISTANT_API_TOKEN"),
            Some(&Some("temporary-game-credential".to_owned()))
        );
        assert!(!environment.contains_key("OPENAI_API_KEY"));
        assert!(!environment.contains_key("OPENROUTER_API_KEY"));
    }

    #[test]
    fn empty_chat_has_a_prompt() {
        assert!(
            WorkspaceState::default()
                .content()
                .contains("Type a message")
        );
    }

    #[test]
    fn command_hints_use_catalog_usage_and_are_bounded() {
        let all = command_hints("/").expect("slash should show commands");
        assert_eq!(all.specs.len(), super::MAX_COMMAND_HINTS);
        assert!(!all.argument_mode);

        let matching = command_hints("/model_d").expect("prefix should match commands");
        assert_eq!(
            matching
                .specs
                .iter()
                .map(|spec| spec.usage)
                .collect::<Vec<_>>(),
            vec!["/model_default <alias>", "/model_disable <alias>"]
        );
        let arguments = command_hints("/model_default ").expect("arguments should show usage");
        assert!(arguments.argument_mode);
        assert_eq!(arguments.specs[0].usage, "/model_default <alias>");
        assert!(command_hints("ordinary text").is_none());
        assert!(command_hints("/not_a_command").is_none());
    }

    #[test]
    fn command_hint_selection_wraps_and_tab_completes_names() {
        let mut state = WorkspaceState::default();
        state.input = "/model_d".to_owned();
        state.select_previous_command_hint();
        assert_eq!(state.command_hint_index, 1);
        state.select_next_command_hint();
        assert_eq!(state.command_hint_index, 0);
        state.select_next_command_hint();
        assert!(state.complete_command_hint());
        assert_eq!(state.input, "/model_disable ");

        state.input = "/models".to_owned();
        state.command_hint_index = 0;
        assert!(state.complete_command_hint());
        assert_eq!(state.input, "/models");
    }

    #[test]
    fn input_history_walks_commands_and_restores_the_unfinished_draft() {
        let mut state = WorkspaceState::default();
        state.record_input("first message");
        state.record_input("/models");
        state.record_input("third message");
        state.input = "unfinished draft".to_owned();

        state.recall_previous_input();
        assert_eq!(state.input, "third message");
        state.recall_previous_input();
        assert_eq!(state.input, "/models");
        assert!(state.history_navigation_active());
        state.recall_previous_input();
        state.recall_previous_input();
        assert_eq!(state.input, "first message");

        state.recall_next_input();
        assert_eq!(state.input, "/models");
        state.recall_next_input();
        assert_eq!(state.input, "third message");
        state.recall_next_input();
        assert_eq!(state.input, "unfinished draft");
        assert!(!state.history_navigation_active());
    }

    #[test]
    fn input_history_is_bounded_and_deduplicates_adjacent_submissions() {
        let mut state = WorkspaceState::default();
        for index in 0..super::MAX_INPUT_HISTORY + 2 {
            state.record_input(&format!("input {index}"));
        }
        state.record_input("input 101");

        assert_eq!(state.input_history.len(), super::MAX_INPUT_HISTORY);
        assert_eq!(state.input_history.first().unwrap(), "input 2");
        assert_eq!(state.input_history.last().unwrap(), "input 101");
    }

    #[test]
    fn selected_command_hint_is_visually_distinct() {
        let hints = command_hints("/model_d").unwrap();
        let lines = command_hint_lines(&hints, 1);

        assert_eq!(lines[1].spans[0].content, "> ");
        assert!(
            lines[1].spans[1]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
        assert!(
            !lines[0].spans[1]
                .style
                .add_modifier
                .contains(Modifier::BOLD)
        );
    }

    #[test]
    fn markdown_renderer_styles_common_chat_blocks() {
        let lines = render_markdown(
            "# Heading\n\nUse **bold**, *care*, and `code`.\n\n- first\n- second\n\n[site](https://example.com)",
        );
        let spans = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .collect::<Vec<_>>();

        assert!(spans.iter().any(|span| {
            span.content == "Heading"
                && span.style.fg == Some(Color::Cyan)
                && span.style.add_modifier.contains(Modifier::BOLD)
        }));
        assert!(spans.iter().any(|span| {
            span.content == "bold" && span.style.add_modifier.contains(Modifier::BOLD)
        }));
        assert!(spans.iter().any(|span| {
            span.content == "care" && span.style.add_modifier.contains(Modifier::ITALIC)
        }));
        assert!(
            spans
                .iter()
                .any(|span| { span.content == "code" && span.style.fg == Some(Color::Yellow) })
        );
        assert_eq!(
            spans
                .iter()
                .filter(|span| span.content.as_ref() == "• ")
                .count(),
            2
        );
        assert!(spans.iter().any(|span| {
            span.content == "site" && span.style.add_modifier.contains(Modifier::UNDERLINED)
        }));
        assert!(
            spans
                .iter()
                .any(|span| span.content.contains("https://example.com"))
        );
    }

    #[test]
    fn chat_renders_markdown_only_for_assistant_responses() {
        let text = render_chat(&[
            ChatEntry::response(
                "show **literally**".to_owned(),
                "This is **styled**.".to_owned(),
                true,
            ),
            ChatEntry::response(
                "/command".to_owned(),
                "Keep **plain** markers.".to_owned(),
                false,
            ),
        ]);

        assert!(
            text.lines[0]
                .spans
                .iter()
                .any(|span| span.content.contains("**literally**")
                    && !span.style.add_modifier.contains(Modifier::BOLD))
        );
        assert!(text.lines.iter().flat_map(|line| &line.spans).any(|span| {
            span.content == "styled" && span.style.add_modifier.contains(Modifier::BOLD)
        }));
        assert!(text.lines.iter().flat_map(|line| &line.spans).any(|span| {
            span.content.contains("**plain**") && !span.style.add_modifier.contains(Modifier::BOLD)
        }));
    }

    #[test]
    fn semantic_command_failures_are_visibly_errors() {
        let text = format_response(super::super::control::ExecuteControlResponse {
            model_choices: Vec::new(),
            ok: false,
            status: "conflict".to_owned(),
            text: "The selected item changed.".to_owned(),
            approvals: Vec::new(),
            artifact: None,
        });

        assert_eq!(text, "Error (conflict): The selected item changed.");
    }

    #[test]
    fn today_selection_survives_refresh_and_bounds_single_line_content() {
        let mut state = WorkspaceState::default();
        state.tab = Tab::Today;
        state.today_date = "2026-09-26".to_owned();
        state.today_timezone = "UTC".to_owned();
        state.today_delivery_status = "active".to_owned();
        state.today_delivery_summary =
            "Scheduled Today delivery: active\nSchedule: daily at 08:00 UTC".to_owned();
        state.replace_today_items(vec![
            today_item("todo", "first"),
            today_item("approval", "second"),
        ]);
        state.select_next_today();
        state.replace_today_items(vec![
            today_item("approval", "second"),
            today_item("todo", "third"),
        ]);

        assert_eq!(state.selected_today().unwrap().id, "second");
        let text = format_today(&state);
        assert!(text.contains("> [approval] second"));
        assert!(text.contains("Scheduled Today delivery: active"));
        assert!(!text.contains("unsafe\nline"));
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn today_shortcuts_emit_only_existing_shared_commands() {
        let todo = today_item("todo", "todo-id");
        let approval = today_item("approval", "approval-id");
        let action = today_item("routine_action", "action-id");
        let routine = today_item("routine", "routine-id");
        let project = today_item("project", "project-id");
        let reminder = today_item("reminder", "reminder-id");

        assert_eq!(
            today_operation_command(&todo, TodayOperation::Open).unwrap(),
            "/todo_show todo-id"
        );
        assert_eq!(
            today_operation_command(&todo, TodayOperation::Primary).unwrap(),
            "/todo_complete todo-id"
        );
        assert_eq!(
            today_operation_command(&approval, TodayOperation::Primary).unwrap(),
            "/approve approval-id"
        );
        assert_eq!(
            today_operation_command(&approval, TodayOperation::Secondary).unwrap(),
            "/reject approval-id"
        );
        assert_eq!(
            today_operation_command(&action, TodayOperation::Primary).unwrap(),
            "/routine_action_approve action-id"
        );
        assert_eq!(
            today_operation_command(&routine, TodayOperation::Open).unwrap(),
            "/routine_show routine-id"
        );
        assert_eq!(
            today_operation_command(&project, TodayOperation::Open).unwrap(),
            "/project_show project-id"
        );
        assert_eq!(
            today_operation_command(&reminder, TodayOperation::Primary).unwrap(),
            "/reminder_cancel reminder-id confirm"
        );
        assert_eq!(
            today_operation_command(&reminder, TodayOperation::Secondary).unwrap(),
            "/reminder_snooze reminder-id 1h"
        );
        assert!(today_operation_command(&routine, TodayOperation::Primary).is_err());
        assert_eq!(
            today_delivery_toggle_command("active").unwrap(),
            "/today_delivery pause"
        );
        assert_eq!(
            today_delivery_toggle_command("paused").unwrap(),
            "/today_delivery resume"
        );
        assert!(today_delivery_toggle_command("needs_attention").is_err());
        assert!(today_delivery_toggle_command("off").is_err());
    }

    #[test]
    fn action_review_preserves_selection_and_formats_safe_metadata() {
        let mut state = WorkspaceState::default();
        state.tab = Tab::Actions;
        state.replace_actions(vec![
            action("first", "pending_decision"),
            action("second", "running"),
        ]);
        state.select_next_action();
        state.replace_actions(vec![
            action("second", "running"),
            action("third", "retry_wait"),
        ]);

        assert_eq!(state.selected_action().unwrap().id, "second");
        let text = format_actions(&state);
        assert!(text.contains("> second | running | internal_write"));
        assert!(text.contains("Review the quarterly plan"));
        assert!(!text.contains("arguments"));
    }

    #[test]
    fn action_shortcuts_emit_only_shared_pending_decision_commands() {
        let pending = action("action-id", "pending_decision");
        assert_eq!(
            action_decision_command(&pending, true).as_deref(),
            Some("/routine_action_approve action-id")
        );
        assert_eq!(
            action_decision_command(&pending, false).as_deref(),
            Some("/routine_action_reject action-id")
        );
        assert!(action_decision_command(&action("action-id", "running"), true).is_none());
    }

    #[test]
    fn routine_runs_format_only_status_metadata() {
        let text = format_routine_run(&RoutineRunControlItem {
            id: "run-id".to_owned(),
            routine_id: "routine-id".to_owned(),
            trigger: "manual".to_owned(),
            status: "queued".to_owned(),
            scheduled_for: "2026-09-25T12:00:00Z".to_owned(),
            created_at: "2026-09-25T12:00:00Z".to_owned(),
            terminal_at: None,
            attempt_count: 1,
            next_retry_at: None,
            failure_kind: None,
            model_request_count: 2,
            tool_call_count: 1,
            proposal_count: 1,
            delivery_status: Some("pending".to_owned()),
        });

        assert!(text.contains("run-id | manual | queued"));
        assert!(text.contains("Model requests: 2 | Tool calls: 1 | Proposals: 1"));
        assert!(!text.contains("goal"));
        assert!(!text.contains("arguments"));
        assert!(!text.contains("result"));
    }

    #[test]
    fn routine_dashboard_formats_health_without_content() {
        let text = format_routine_dashboard_item(&routine("routine-id", "active"), true);

        assert!(text.contains("> routine-id | healthy | active"));
        assert!(text.contains("3 delivered, 1 failed, 4 total"));
        assert!(!text.contains("goal"));
        assert!(!text.contains("output"));
    }

    #[test]
    fn routine_selection_survives_refresh_and_formats_the_selected_item() {
        let mut state = WorkspaceState::default();
        state.tab = Tab::Routines;
        state.replace_routines(vec![
            routine("first", "active"),
            routine("second", "paused"),
        ]);
        state.select_next_routine();
        state.replace_routines(vec![
            routine("second", "paused"),
            routine("third", "active"),
        ]);

        assert_eq!(state.selected_routine().unwrap().routine_id, "second");
        assert!(format_routines(&state).contains("> second | healthy | paused"));
    }

    #[test]
    fn routine_shortcuts_use_shared_commands_and_require_explicit_dst_resolution() {
        let active = routine("routine-id", "active");
        let paused = routine("routine-id", "paused");
        let attention = routine("routine-id", "needs_attention");

        assert_eq!(
            routine_operation_command(&active, RoutineOperation::Run).unwrap(),
            "/routine_run routine-id"
        );
        assert_eq!(
            routine_operation_command(&active, RoutineOperation::Pause).unwrap(),
            "/routine_pause routine-id"
        );
        assert_eq!(
            routine_operation_command(&paused, RoutineOperation::Resume).unwrap(),
            "/routine_resume routine-id"
        );
        assert_eq!(
            routine_operation_command(&active, RoutineOperation::History).unwrap(),
            "/routine_runs routine-id"
        );
        assert!(routine_operation_command(&attention, RoutineOperation::Resume).is_err());
        assert!(routine_operation_command(&active, RoutineOperation::Resume).is_err());
        assert!(routine_operation_command(&paused, RoutineOperation::Pause).is_err());
    }

    fn routine(id: &str, status: &str) -> RoutineDashboardControlItem {
        RoutineDashboardControlItem {
            routine_id: id.to_owned(),
            routine_status: status.to_owned(),
            health: "healthy".to_owned(),
            next_run_at: Some("2026-09-26T12:00:00Z".to_owned()),
            latest_run_status: Some("delivered".to_owned()),
            recent_run_count: 4,
            recent_delivered_count: 3,
            recent_failed_count: 1,
            pending_action_count: 2,
        }
    }

    fn today_item(kind: &str, id: &str) -> TodayControlItem {
        TodayControlItem {
            kind: kind.to_owned(),
            section: "NEEDS ATTENTION".to_owned(),
            id: id.to_owned(),
            status: "pending".to_owned(),
            summary: format!("\u{1b}{} unsafe\nline", "x".repeat(140)),
            when: None,
        }
    }

    fn action(id: &str, status: &str) -> RoutineActionControlItem {
        RoutineActionControlItem {
            id: id.to_owned(),
            tool_name: "update_todo".to_owned(),
            risk: "internal_write".to_owned(),
            summary: "Review the quarterly plan".to_owned(),
            status: status.to_owned(),
            attempt_count: 0,
            expires_at: "2026-09-25T12:00:00Z".to_owned(),
            created_at: "2026-09-24T12:00:00Z".to_owned(),
        }
    }
}
