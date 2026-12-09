use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::Duration,
};

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use pulldown_cmark::{Event as MarkdownEvent, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use thiserror::Error;
mod palette;
mod workspace_ui;
use workspace_ui::{Click, Hit, MessageAction, handle_mouse};

use super::control::CompletionValue;
use crate::command::catalog::{CommandSpec, CompletionSource, commands};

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
    state.reload_transcript(client).await;
    state.approval_count = client.approval_count().await.ok();
    state.companion_name = client.companion_name().await.ok().flatten();
    let mut count_refreshed = tokio::time::Instant::now();
    refresh_current(client, &mut state).await;
    let mut last_live_refresh = tokio::time::Instant::now();
    let mut last_heartbeat = tokio::time::Instant::now();
    loop {
        finish_pending(client, &mut state).await?;
        state.refresh_completions(client).await;
        if last_heartbeat.elapsed() >= ATTACHMENT_HEARTBEAT {
            client.heartbeat().await?;
            last_heartbeat = tokio::time::Instant::now();
            if count_refreshed.elapsed() >= TODAY_REFRESH {
                state.approval_count = client.approval_count().await.ok();
                count_refreshed = tokio::time::Instant::now();
            }
        }
        terminal.draw(|frame| draw(frame, &mut state))?;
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
            if let Some(Event::Mouse(mouse)) = event {
                handle_mouse(client, &mut state, mouse).await?;
            }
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
        if key.code == KeyCode::F(9)
            && state.provider_prompt.is_none()
            && state.active_approval().is_none()
        {
            if state.pending.is_some() {
                state.append_chat(ChatEntry::notice(
                    "Finish or cancel the current operation before launching the game.",
                ));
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

// Negative deltas move toward the top, including in chat where the offset is bottom-relative.
async fn scroll_view(client: &LocalControlClient, state: &mut WorkspaceState, delta: i16) {
    if state.provider_prompt.is_some() {
        return;
    }
    if state.active_approval().is_some() {
        state.approval_scroll = state.approval_scroll.saturating_add_signed(delta);
    } else if state.tab == Tab::Chat {
        state.scroll = state.scroll.saturating_add_signed(-delta);
        if delta < 0
            && state.scroll >= state.chat_max_scroll
            && let Some(cursor) = state.older.clone()
        {
            match client.active_transcript(Some(&cursor)).await {
                Ok(page) => state.apply_transcript(page, Some(&cursor)),
                Err(_) => {
                    state.transcript_error =
                        Some("Could not load older messages. Scroll up to retry.")
                }
            }
        }
    } else {
        state.scroll = state.scroll.saturating_add_signed(delta);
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
    if let Some(prompt) = state.provider_prompt.as_mut() {
        match key.code {
            KeyCode::Esc => state.provider_prompt = None,
            KeyCode::Backspace => {
                prompt.key.pop();
            }
            KeyCode::Char(c)
                if c.is_ascii_graphic()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                prompt.key.push(c)
            }
            KeyCode::Enter if !prompt.key.is_empty() => {
                let prompt = state
                    .provider_prompt
                    .take()
                    .expect("active credential prompt");
                let (notice, format) = match client
                    .save_provider_key(prompt.source, prompt.key)
                    .await
                {
                    Ok(()) => (
                        "Provider key saved. It is ready for new requests.",
                        ChatFormat::Success,
                    ),
                    Err(_) => (
                        "Could not save the provider key. Check the source, administrator access and OS credential store, then run /setup again.",
                        ChatFormat::Error,
                    ),
                };
                state.append_chat(ChatEntry {
                    format,
                    ..ChatEntry::notice(notice)
                });
            }
            _ => {}
        }
        return Ok(None);
    }
    if let Some(tab) = state.workspace_menu {
        match key.code {
            KeyCode::Up | KeyCode::BackTab => state.workspace_menu = Some(tab.previous()),
            KeyCode::Down | KeyCode::Tab => state.workspace_menu = Some(tab.next()),
            KeyCode::Enter => workspace_ui::open_tab(client, state, tab).await,
            KeyCode::Esc | KeyCode::F(2) => state.workspace_menu = None,
            _ => {}
        }
        return Ok(None);
    }
    if state.active_approval().is_some() {
        match key.code {
            KeyCode::Left | KeyCode::Up => {
                state.approval_selection = (state.approval_selection + 2) % 3
            }
            KeyCode::Right | KeyCode::Down => {
                state.approval_selection = (state.approval_selection + 1) % 3
            }
            KeyCode::PageUp => scroll_view(client, state, -10).await,
            KeyCode::PageDown => scroll_view(client, state, 10).await,
            KeyCode::Esc => state.clear_approval_prompts(),
            KeyCode::Enter => {
                let command = state.take_approval_decision();
                if let Some(command) = command {
                    state.start_command(
                        client,
                        command,
                        uuid::Uuid::new_v4().to_string(),
                        Tab::Chat,
                    );
                }
            }
            _ => {}
        }
        return Ok(None);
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
        KeyCode::F(2) => state.workspace_menu = Some(state.tab),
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
        KeyCode::Esc if state.message_actions.is_some() => state.message_actions = None,
        KeyCode::Esc => {
            state.cancel_pending();
            return Ok(Some(Exit::Detach));
        }
        KeyCode::Tab if state.complete_argument() || state.complete_command_hint() => {}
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
        KeyCode::F(5) if state.tab == Tab::Chat => {
            if state.pending.is_none() {
                state.reload_transcript(client).await;
            }
        }
        KeyCode::F(5) => refresh_current(client, state).await,
        KeyCode::Up if state.move_argument(false) => {}
        KeyCode::Down if state.move_argument(true) => {}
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
        KeyCode::PageUp => scroll_view(client, state, -10).await,
        KeyCode::PageDown => scroll_view(client, state, 10).await,
        KeyCode::Backspace => {
            state.input.pop();
            state.retry_operation_id = None;
            state.command_hint_index = 0;
            state.reset_history_navigation();
        }
        KeyCode::Enter if state.accept_selected_suggestion() => {}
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
    let rewind = match crate::command::parse(&input) {
        crate::command::ParsedInput::Command(crate::command::Command::Conversation(command)) => {
            Some(command)
        }
        _ => None,
    };
    let retrying = matches!(
        rewind,
        Some(crate::conversation::commands::ConversationCommand::Retry { .. })
    );
    let mut message_id = None;
    let mut reverted = None;
    state.approval_count = client.approval_count().await.ok();
    state.companion_name = client.companion_name().await.ok().flatten();
    let (text, format) = match response {
        Ok(mut response) => {
            message_id = response.message_id.take();
            if response.ok
                && let Some(crate::conversation::commands::ConversationCommand::Revert {
                    message_id,
                }) = &rewind
            {
                reverted = Some(message_id.clone());
            }
            if response.ok {
                use crate::command::{Command, ParsedInput, parse};
                if matches!(
                    parse(&input),
                    ParsedInput::Command(
                        Command::Conversation(
                            crate::conversation::commands::ConversationCommand::New
                        ) | Command::Conversation(
                            crate::conversation::commands::ConversationCommand::Open { .. }
                        ) | Command::Conversation(
                            crate::conversation::commands::ConversationCommand::Delete { .. }
                        )
                    )
                ) {
                    state.chat.clear();
                    state.older = None;
                    state.clear_approval_prompts();
                    state.reload_transcript(client).await;
                }
                state.queue_approvals(&response.approvals);
            }
            if let Some(source) = response.credential_prompt.take() {
                state.provider_prompt = Some(ProviderPrompt {
                    source,
                    key: String::new(),
                });
            }
            state.model_choices = std::mem::take(&mut response.model_choices);
            state.model_index = 0;
            let format = if !response.ok {
                ChatFormat::Error
            } else if destination == Tab::Chat && (retrying || !input.trim_start().starts_with('/'))
            {
                ChatFormat::Markdown
            } else if response.mutation_performed
                && response.text.lines().count() == 1
                && response.approvals.is_empty()
                && response.artifact.is_none()
            {
                ChatFormat::Success
            } else {
                ChatFormat::Plain
            };
            let mut text = format_response(response);
            if format == ChatFormat::Error && (retrying || message_id.is_some()) {
                text.push_str("\nClick your message to retry.");
            }
            (text, format)
        }
        Err(error) => {
            if destination == Tab::Chat {
                state.input.clone_from(&input);
                state.retry_operation_id = Some(operation_id.clone());
                (
                    format!("Error: {error}\nPress Enter to retry this exact operation."),
                    ChatFormat::Error,
                )
            } else {
                (
                    format!("Error: {error}\nRefresh this view before retrying."),
                    ChatFormat::Error,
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
    } else if let Some(reverted) = reverted {
        state.finish_revert(&reverted, text);
        state.tab = Tab::Chat;
    } else {
        state.show_chat_turn(input, &operation_id, text, format);
        if let Some(message_id) = message_id
            && let Some(entry) = state
                .chat
                .iter_mut()
                .rev()
                .find(|entry| entry.operation_id.as_deref() == Some(&operation_id))
        {
            entry.message_id = Some(message_id);
        }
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
            "/routine action {} {}",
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
        RoutineOperation::Run => Ok(format!("/routine run {}", routine.routine_id)),
        RoutineOperation::Pause if routine.routine_status != "paused" => {
            Ok(format!("/routine pause {}", routine.routine_id))
        }
        RoutineOperation::Pause => Err("The selected routine is already paused."),
        RoutineOperation::Resume if routine.routine_status == "paused" => {
            Ok(format!("/routine resume {}", routine.routine_id))
        }
        RoutineOperation::Resume if routine.routine_status == "needs_attention" => Err(
            "This routine needs an explicit DST choice. Use /routine resume <routine-id> earlier, later, or skip.",
        ),
        RoutineOperation::Resume => Err("Only paused routines can be resumed."),
        RoutineOperation::History => Ok(format!("/routine runs {}", routine.routine_id)),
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
        ("todo" | "completed_todo", TodayOperation::Open) => Ok(format!("/todo show {}", item.id)),
        ("routine_action", TodayOperation::Open) => Ok(format!("/routine action show {}", item.id)),
        ("routine", TodayOperation::Open) => Ok(format!("/routine show {}", item.id)),
        ("project", TodayOperation::Open) => Ok(format!("/project show {}", item.id)),
        ("todo", TodayOperation::Primary) => Ok(format!("/todo complete {}", item.id)),
        ("reminder", TodayOperation::Primary) => {
            Ok(format!("/reminder cancel {} confirm", item.id))
        }
        ("reminder", TodayOperation::Secondary) => Ok(format!("/reminder snooze {} 1h", item.id)),
        ("approval", TodayOperation::Primary) => Ok(format!("/approve {}", item.id)),
        ("approval", TodayOperation::Secondary) => Ok(format!("/reject {}", item.id)),
        ("routine_action", TodayOperation::Primary) => {
            Ok(format!("/routine action approve {}", item.id))
        }
        ("routine_action", TodayOperation::Secondary) => {
            Ok(format!("/routine action reject {}", item.id))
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
        "active" => Ok("/today delivery pause"),
        "paused" => Ok("/today delivery resume"),
        "needs_attention" => Err(
            "Scheduled delivery needs an explicit DST choice. Use /today delivery resume earlier, later, or skip.",
        ),
        _ => Err(
            "Scheduled delivery is off. Use /today delivery set daily <HH:MM> or set weekly <days> <HH:MM>.",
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
        text.push_str(&format!("\n\nApproval {}\n{}", approval.id, approval.text));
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
        Tab::Todos => Some(command_text(client, "/todo all any any").await),
        Tab::Projects => Some(command_text(client, "/project review").await),
        Tab::Schedule => {
            let calendar = command_text(client, "/calendar agenda 7").await;
            let reminders = command_text(client, "/reminder all").await;
            let automations = command_text(client, "/automation all").await;
            Some(format!(
                "CALENDAR\n\n{calendar}\n\nREMINDERS\n\n{reminders}\n\nAUTOMATIONS\n\n{automations}"
            ))
        }
        Tab::Approvals => Some(match client.execute("/approval").await {
            Ok(response) => {
                state.clear_approval_prompts();
                if response.ok {
                    state.queue_approvals(&response.approvals);
                }
                format_response(response)
            }
            Err(error) => format!("Error: {error}"),
        }),
        Tab::Actions => {
            refresh_actions(client, state).await;
            None
        }
        Tab::Routines => {
            refresh_routines(client, state).await;
            None
        }
        Tab::Inbox => Some(inbox_text(client).await),
        Tab::Memory => Some(command_text(client, "/memory all").await),
        Tab::Status => {
            let models = command_text(client, "/model").await;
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

#[derive(Default)]
struct Dashboard(Vec<(String, Option<usize>)>);

impl Dashboard {
    fn section(&mut self, text: String, item: Option<usize>) {
        if !self.0.is_empty() {
            self.0.push((String::new(), None));
        }
        self.0.push((text, item));
    }
    fn text(&self) -> String {
        self.0
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn format_today(state: &WorkspaceState) -> Dashboard {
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

fn format_routines(state: &WorkspaceState) -> Dashboard {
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

fn format_actions(state: &WorkspaceState) -> Dashboard {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatFormat {
    Plain,
    Markdown,
    Pending,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChatEntry {
    operation_id: Option<String>,
    /// The stored user message, for chat turns that reached the assistant.
    message_id: Option<String>,
    input: Option<String>,
    response: String,
    format: ChatFormat,
}

impl ChatEntry {
    fn response(input: String, response: String, format: ChatFormat) -> Self {
        Self {
            operation_id: None,
            message_id: None,
            input: Some(input),
            response,
            format,
        }
    }

    fn notice(message: impl Into<String>) -> Self {
        Self {
            operation_id: None,
            message_id: None,
            input: None,
            response: message.into(),
            format: ChatFormat::Plain,
        }
    }

    fn plain_text(&self) -> String {
        self.input.as_ref().map_or_else(
            || self.response.clone(),
            |input| format!("> {input}\n\n{}", self.response),
        )
    }
}

/// The chat as text, with what clicking each line does: a user message toggles its actions.
struct ChatView {
    text: Text<'static>,
    targets: Vec<Option<ChatTarget>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatTarget {
    Message(usize),
    Actions { index: usize, retry: bool },
}

/// The buttons a message offers. Retry is only offered when the message went unanswered.
fn message_actions(retry: bool) -> Vec<(&'static str, MessageAction)> {
    let mut actions = Vec::new();
    if retry {
        actions.push(("[Retry]", MessageAction::Retry));
    }
    actions.push(("[Revert]", MessageAction::Revert));
    actions
}

/// Whether a message's turn failed. A message loaded from history that has no reply after it
/// also failed, since failures aren't stored as replies.
fn went_unanswered(entries: &[ChatEntry], index: usize) -> bool {
    let Some(entry) = entries.get(index) else {
        return false;
    };
    match entry.format {
        ChatFormat::Error => true,
        ChatFormat::Plain if entry.response.is_empty() => !entries
            .get(index + 1)
            .is_some_and(|next| next.input.is_none()),
        _ => false,
    }
}

fn render_chat(entries: &[ChatEntry], actions: Option<usize>) -> ChatView {
    if entries.is_empty() {
        return ChatView {
            text: Text::raw("Type a message or slash command below."),
            targets: vec![None],
        };
    }
    let mut lines = Vec::new();
    let mut targets = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(input) = entry.input.as_deref() {
            let target = entry
                .message_id
                .as_ref()
                .map(|_| ChatTarget::Message(index));
            for (n, line) in input.split('\n').enumerate() {
                lines.push(Line::from(vec![
                    Span::styled(if n == 0 { "> " } else { "  " }, palette::user()),
                    Span::raw(line.to_owned()),
                ]));
                targets.push(target);
            }
            if target.is_some() && actions == Some(index) {
                let retry = went_unanswered(entries, index);
                let mut spans = vec![Span::raw("  ")];
                for (label, _) in message_actions(retry) {
                    spans.push(Span::styled(label, palette::control()));
                    spans.push(Span::raw("  "));
                }
                lines.push(Line::from(spans));
                targets.push(Some(ChatTarget::Actions { index, retry }));
            }
            if !entry.response.is_empty() {
                lines.push(Line::default());
            }
        }
        if entry.format == ChatFormat::Markdown {
            lines.extend(render_markdown(&entry.response));
        } else if !entry.response.is_empty() {
            let style = match entry.format {
                ChatFormat::Pending => palette::muted(),
                ChatFormat::Success => palette::success(),
                ChatFormat::Error => palette::danger(),
                _ => Style::default(),
            };
            lines.extend(
                plain_lines(&entry.response)
                    .into_iter()
                    .map(|line| line.style(style)),
            );
        }
        if index + 1 < entries.len() {
            lines.push(Line::default());
        }
        targets.resize(lines.len(), None);
    }
    ChatView {
        text: Text::from(lines),
        targets,
    }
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

impl CommandHints {
    /// One row per hint: the command's full path, or its usage once arguments are being typed.
    fn labels(&self) -> Vec<String> {
        self.specs
            .iter()
            .map(|spec| {
                if self.argument_mode {
                    spec.usage.to_owned()
                } else {
                    format!("/{}", spec.name)
                }
            })
            .collect()
    }
}

fn command_hints(input: &str) -> Option<CommandHints> {
    let command = input.strip_prefix('/')?;
    if !command.contains(char::is_whitespace) {
        // Typing the first word: one hint per group or single command.
        let specs = crate::command::catalog::top_level()
            .into_iter()
            .filter(|name| name.starts_with(command))
            .filter_map(group_hint)
            .take(MAX_COMMAND_HINTS)
            .collect::<Vec<_>>();
        return (!specs.is_empty()).then_some(CommandHints {
            specs,
            argument_mode: false,
        });
    }
    // Inside a group: the actions whose path starts with what has been typed so far.
    let typed = command.split_whitespace().collect::<Vec<_>>().join(" ");
    let prefix = if command.ends_with(char::is_whitespace) {
        format!("{typed} ")
    } else {
        typed
    };
    let actions = commands()
        .iter()
        .filter(|spec| spec.name.starts_with(&prefix))
        .take(MAX_COMMAND_HINTS)
        .collect::<Vec<_>>();
    if !actions.is_empty() {
        return Some(CommandHints {
            specs: actions,
            argument_mode: false,
        });
    }
    // A complete command followed by its arguments: show its usage.
    let words = command.split_whitespace().collect::<Vec<_>>();
    let (spec, _) = crate::command::catalog::resolve(&words)?;
    Some(CommandHints {
        specs: vec![spec],
        argument_mode: true,
    })
}

/// The hint for a group or single command: the bare group's listing, else its first command.
fn group_hint(name: &'static str) -> Option<&'static CommandSpec> {
    crate::command::catalog::find(name).or_else(|| crate::command::catalog::in_group(name).next())
}

/// Whether completing `spec` from its first word should open the group's actions.
fn opens_group(spec: &CommandSpec) -> bool {
    !spec.name.contains(' ')
        && crate::command::catalog::in_group(spec.group())
            .nth(1)
            .is_some()
}

// The input cursor is always at the end. Keep everything preceding the current token verbatim.
fn argument_slot(input: &str) -> Option<(CompletionSource, usize)> {
    let Some(end) = input.rfind(char::is_whitespace) else {
        let name = input.strip_prefix('/')?;
        let spec = crate::command::catalog::find(name)?;
        let source = spec.completion_source(&[])?;
        // Keep command-name navigation for prefixes such as /model and /model browse.
        if commands()
            .iter()
            .any(|other| other.name != name && other.name.starts_with(name))
        {
            return None;
        }
        return Some((source, input.len()));
    };
    let start = end + input[end..].chars().next()?.len_utf8();
    let preceding = input[..end]
        .strip_prefix('/')?
        .split_whitespace()
        .collect::<Vec<_>>();
    let (spec, used) = crate::command::catalog::resolve(&preceding)?;
    Some((spec.completion_source(&preceding[used..])?, start))
}

#[derive(Default)]
struct ArgumentCompletions {
    source: Option<CompletionSource>,
    values: Vec<CompletionValue>,
    pending: Option<tokio::task::JoinHandle<Result<Vec<CompletionValue>, LocalControlError>>>,
}

impl Drop for ArgumentCompletions {
    fn drop(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
    }
}

fn draw(frame: &mut ratatui::Frame<'_>, state: &mut WorkspaceState) {
    let mut hits = Vec::new();
    if let Some(approval) = state.active_approval() {
        let areas = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(3)])
            .split(frame.area());
        let block = Block::default()
            .borders(Borders::ALL)
            .title(Span::styled("Approval requested", palette::attention()));
        let inner = block.inner(areas[0]);
        let review = Paragraph::new(format!("{}\n\nRequest: {}", approval.text, approval.id))
            .wrap(Wrap { trim: false });
        let max_scroll = review
            .line_count(inner.width)
            .saturating_sub(usize::from(inner.height));
        state.approval_scroll = state
            .approval_scroll
            .min(u16::try_from(max_scroll).unwrap_or(u16::MAX));
        frame.render_widget(
            review.block(block).scroll((state.approval_scroll, 0)),
            areas[0],
        );
        hits.push((areas[0], Click::Content));
        workspace_ui::approval_buttons(frame, areas[1], state.approval_selection, &mut hits);
        state.hits = hits;
        return;
    }
    let area = frame.area();
    let command_hints = command_hints(&state.input).filter(|h| !h.argument_mode);
    let arguments = state.matching_arguments();
    let hint_height = if state.picking_model() {
        state.model_choices.len().min(MAX_COMMAND_HINTS) as u16
    } else if !arguments.is_empty() {
        arguments.len().min(MAX_COMMAND_HINTS) as u16
    } else if matches!(
        &state.completions.source,
        Some(CompletionSource::CachedModels(_))
    ) {
        1
    } else {
        command_hints
            .as_ref()
            .map_or(0, |hints| hints.specs.len() as u16)
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(hint_height),
            Constraint::Length(2),
        ])
        .split(area);
    workspace_ui::header(frame, chunks[0], state, &mut hits);
    if let Some(selected) = state
        .workspace_menu
        .filter(|_| state.provider_prompt.is_none())
    {
        workspace_ui::workspace_list(frame, chunks[1], selected, &mut hits);
        state.hits = hits;
        return;
    }
    let error_title = match state.tab {
        Tab::Chat => state.transcript_error,
        Tab::Today if state.today_error.is_some() => Some("Today unavailable"),
        Tab::Actions if state.action_error.is_some() => Some("Actions unavailable"),
        Tab::Routines if state.routine_error.is_some() => Some("Routines unavailable"),
        _ => None,
    };
    let block = Block::default()
        .borders(Borders::TOP)
        .title(Span::styled(error_title.unwrap_or(""), palette::danger()));
    let inner = block.inner(chunks[1]);
    let dashboard = match state.tab {
        Tab::Today => Some(format_today(state)),
        Tab::Actions => Some(format_actions(state)),
        Tab::Routines => Some(format_routines(state)),
        _ => None,
    };
    let view = dashboard.as_ref().map_or_else(
        || state.rendered_content(),
        |d| ChatView {
            text: Text::raw(d.text()),
            targets: Vec::new(),
        },
    );
    let paragraph = Paragraph::new(view.text.clone()).wrap(Wrap { trim: false });
    let mut scroll = state.scroll;
    let mut chat_max_scroll = state.chat_max_scroll;
    let offset = if state.tab == Tab::Chat || scroll > 0 {
        let overflow = paragraph
            .line_count(inner.width)
            .saturating_sub(usize::from(inner.height));
        let bottom = u16::try_from(overflow).unwrap_or(u16::MAX);
        scroll = scroll.min(bottom);
        if state.tab == Tab::Chat {
            chat_max_scroll = bottom;
            bottom - scroll
        } else {
            scroll
        }
    } else {
        scroll
    };
    frame.render_widget(paragraph.block(block).scroll((offset, 0)), chunks[1]);
    hits.push((inner, Click::Content));
    workspace_ui::chat_rows(&view, inner, offset, &mut hits);
    if let Some(dashboard) = dashboard {
        workspace_ui::dashboard_rows(&dashboard, inner, offset, &mut hits);
    }
    if state.picking_model() {
        workspace_ui::choice_rows(
            frame,
            chunks[2],
            state.model_choices.iter().map(|(label, _)| label.as_str()),
            state.model_index,
            Click::Model,
            &mut hits,
        );
    } else if !arguments.is_empty() {
        let selected = state.command_hint_index.min(arguments.len() - 1);
        workspace_ui::choice_rows(
            frame,
            chunks[2],
            arguments
                .iter()
                .map(|v| v.label.as_deref().unwrap_or(&v.value)),
            selected,
            Click::Argument,
            &mut hits,
        );
    } else if let Some(CompletionSource::CachedModels(source)) = &state.completions.source {
        let message = if state.completions.pending.is_some() {
            "Reading cached models…".into()
        } else if state.completions.values.is_empty() {
            format!("No cached choices available. Browse with /model browse {source}")
        } else {
            "No matching cached models.".into()
        };
        frame.render_widget(Paragraph::new(message), chunks[2]);
    } else if let Some(hints) = command_hints.as_ref() {
        let labels = hints.labels();
        workspace_ui::choice_rows(
            frame,
            chunks[2],
            labels.iter().map(String::as_str),
            state.command_hint_index,
            Click::Command,
            &mut hits,
        );
    }
    let input_title = if state.provider_prompt.is_some() {
        "Private API key · Enter to save · Esc to cancel"
    } else if state.busy {
        "Working..."
    } else {
        ""
    };
    let input_display = match &state.provider_prompt {
        Some(prompt) if !prompt.key.is_empty() => "••••••••",
        Some(_) => "",
        None => state.input.as_str(),
    };
    let composer = Block::default().borders(Borders::TOP).title(input_title);
    let input_area = composer.inner(chunks[3]);
    let content = if input_display.is_empty() && state.provider_prompt.is_none() {
        Span::styled("Type a message or /command", palette::muted())
    } else {
        Span::raw(input_display)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("› ", palette::user()),
            content,
        ]))
        .block(composer),
        chunks[3],
    );
    if !state.busy && input_area.width > 2 && input_area.height > 0 {
        frame.set_cursor_position((
            input_area.x
                + 2
                + u16::try_from(Line::from(input_display).width())
                    .unwrap_or(u16::MAX)
                    .min(input_area.width - 3),
            input_area.y,
        ));
    }
    state.scroll = scroll;
    state.chat_max_scroll = chat_max_scroll;
    state.hits = hits;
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
    state.append_chat(ChatEntry::notice(message));
    state.tab = Tab::Chat;
    state.scroll = 0;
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
        if let Err(error) = execute!(stdout, EnterAlternateScreen, EnableMouseCapture) {
            let _ = execute!(stdout, DisableMouseCapture, LeaveAlternateScreen);
            let _ = disable_raw_mode();
            return Err(error.into());
        }
        match Terminal::new(CrosstermBackend::new(stdout)) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(error) => {
                let mut stdout = io::stdout();
                let _ = execute!(stdout, DisableMouseCapture, LeaveAlternateScreen);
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
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = disable_raw_mode();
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

struct ProviderPrompt {
    source: String,
    key: String,
}

struct WorkspaceState {
    hits: Vec<Hit>,
    workspace_menu: Option<Tab>,
    approval_count: Option<usize>,
    /// Shown in the header in place of "Assistant" once the owner names the companion.
    companion_name: Option<String>,
    older: Option<crate::conversation::TranscriptCursor>,
    chat_max_scroll: u16,
    transcript_error: Option<&'static str>,
    approval_queue: std::collections::VecDeque<super::control::ControlApproval>,
    approval_selection: usize,
    approval_scroll: u16,
    provider_prompt: Option<ProviderPrompt>,
    completions: ArgumentCompletions,
    model_choices: Vec<(String, String)>,
    model_index: usize,
    tab: Tab,
    input: String,
    chat: Vec<ChatEntry>,
    /// The chat entry whose Retry and Revert buttons are showing. Hidden until its message is
    /// clicked, so they don't clutter the chat.
    message_actions: Option<usize>,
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
            completions: ArgumentCompletions::default(),
            provider_prompt: None,
            hits: Vec::new(),
            workspace_menu: None,
            approval_count: None,
            companion_name: None,
            older: None,
            chat_max_scroll: 0,
            transcript_error: None,
            approval_queue: Default::default(),
            approval_selection: 0,
            approval_scroll: 0,
            model_choices: Vec::new(),
            model_index: 0,
            input: String::new(),
            chat: Vec::new(),
            message_actions: None,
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
    async fn reload_transcript(&mut self, client: &LocalControlClient) {
        match client.active_transcript(None).await {
            Ok(page) => self.apply_transcript(page, None),
            Err(_) => {
                self.transcript_error = Some("Could not load conversation. Press F5 to retry.")
            }
        }
    }

    fn apply_transcript(
        &mut self,
        page: crate::conversation::TranscriptPage,
        requested: Option<&crate::conversation::TranscriptCursor>,
    ) {
        let prepend =
            requested.is_some_and(|c| Some(&c.conversation_id) == page.conversation_id.as_ref());
        let entries = page.messages.into_iter().map(|message| {
            if message.role == "user" {
                ChatEntry {
                    message_id: Some(message.id),
                    ..ChatEntry::response(message.content, String::new(), ChatFormat::Plain)
                }
            } else {
                ChatEntry {
                    operation_id: None,
                    message_id: None,
                    input: None,
                    response: message.content,
                    format: ChatFormat::Markdown,
                }
            }
        });
        self.message_actions = None;
        if prepend {
            self.chat.splice(0..0, entries);
        } else {
            self.chat = entries.collect();
            self.scroll = 0;
        }
        self.older = page.older;
        self.transcript_error = None;
    }
    fn active_approval(&self) -> Option<&super::control::ControlApproval> {
        if self.pending.is_some() || self.provider_prompt.is_some() {
            return None;
        }
        self.approval_queue.front()
    }

    fn queue_approvals(&mut self, approvals: &[super::control::ControlApproval]) {
        for approval in approvals {
            if !self
                .approval_queue
                .iter()
                .any(|queued| queued.id == approval.id)
            {
                self.approval_queue.push_back(approval.clone());
            }
        }
    }

    fn clear_approval_prompts(&mut self) {
        self.approval_queue.clear();
        self.approval_scroll = 0;
        self.approval_selection = 0;
    }

    fn take_approval_decision(&mut self) -> Option<String> {
        let approval = self.approval_queue.pop_front()?;
        self.approval_scroll = 0;
        match std::mem::take(&mut self.approval_selection) {
            1 => Some(format!("/approve {}", approval.id)),
            2 => Some(format!("/reject {}", approval.id)),
            _ => None,
        }
    }
    fn append_chat(&mut self, entry: ChatEntry) {
        self.chat.push(entry);
        self.scroll = 0;
    }

    fn show_chat_turn(
        &mut self,
        input: String,
        operation_id: &str,
        response: String,
        format: ChatFormat,
    ) {
        if let Some(existing) = self
            .chat
            .iter_mut()
            .rev()
            .find(|entry| entry.operation_id.as_deref() == Some(operation_id))
        {
            existing.response = response;
            existing.format = format;
        } else {
            let mut turn = ChatEntry::response(input, response, format);
            turn.operation_id = Some(operation_id.to_owned());
            self.append_chat(turn);
        }
    }

    fn toggle_message_actions(&mut self, index: usize) {
        self.message_actions = (self.message_actions != Some(index)).then_some(index);
    }

    /// The command for a message's action. A retry clears what followed the message and waits
    /// for the new reply in its place.
    fn message_action_command(
        &mut self,
        index: usize,
        action: MessageAction,
    ) -> Option<(String, String)> {
        self.message_actions = None;
        if self.pending.is_some() {
            return None;
        }
        let message_id = self.chat.get(index)?.message_id.clone()?;
        if action == MessageAction::Retry && !went_unanswered(&self.chat, index) {
            return None;
        }
        let operation_id = uuid::Uuid::new_v4().to_string();
        match action {
            MessageAction::Retry => {
                self.chat.truncate(index + 1);
                let entry = &mut self.chat[index];
                entry.operation_id = Some(operation_id.clone());
                entry.response = "Waiting for reply…".into();
                entry.format = ChatFormat::Pending;
                self.scroll = 0;
                Some((format!("/retry {message_id}"), operation_id))
            }
            MessageAction::Revert => Some((format!("/revert {message_id}"), operation_id)),
        }
    }

    fn start_message_action(
        &mut self,
        client: &LocalControlClient,
        index: usize,
        action: MessageAction,
    ) {
        if let Some((command, operation_id)) = self.message_action_command(index, action) {
            self.retry_operation_id = None;
            self.start_command(client, command, operation_id, Tab::Chat);
        }
    }

    /// Removes a reverted message and what followed it, and puts its text back to edit.
    fn finish_revert(&mut self, message_id: &str, notice: String) {
        if let Some(index) = self
            .chat
            .iter()
            .position(|entry| entry.message_id.as_deref() == Some(message_id))
        {
            if let Some(input) = self.chat[index].input.take() {
                self.input = input;
                self.reset_history_navigation();
            }
            self.chat.truncate(index);
        }
        self.message_actions = None;
        self.append_chat(ChatEntry {
            format: ChatFormat::Success,
            ..ChatEntry::notice(notice)
        });
    }
    async fn refresh_completions(&mut self, client: &LocalControlClient) {
        let source = argument_slot(&self.input).map(|(source, _)| source);
        if source != self.completions.source {
            self.completions = ArgumentCompletions::default();
            self.completions.source = source.clone();
            if let Some(source) = source {
                let client = client.clone();
                self.completions.pending = Some(tokio::spawn(async move {
                    client.completion_values(source).await
                }));
            }
        }
        if self
            .completions
            .pending
            .as_ref()
            .is_some_and(|task| task.is_finished())
            && let Some(task) = self.completions.pending.take()
            && let Ok(Ok(values)) = task.await
        {
            self.completions.values = values;
        }
    }

    fn matching_arguments(&self) -> Vec<&CompletionValue> {
        let Some((source, start)) = argument_slot(&self.input) else {
            return Vec::new();
        };
        if Some(source) != self.completions.source {
            return Vec::new();
        }
        let prefix = self.input[start..].to_ascii_lowercase();
        self.completions
            .values
            .iter()
            .filter(|item| {
                prefix.is_empty()
                    || item.value.to_ascii_lowercase().starts_with(&prefix)
                    || item
                        .label
                        .as_ref()
                        .is_some_and(|label| label.to_ascii_lowercase().contains(&prefix))
            })
            .collect()
    }

    fn move_argument(&mut self, forward: bool) -> bool {
        let count = self.matching_arguments().len();
        if count == 0 {
            return false;
        }
        let current = self.command_hint_index.min(count - 1);
        self.command_hint_index = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        true
    }

    fn complete_argument(&mut self) -> bool {
        let Some((_, start)) = argument_slot(&self.input) else {
            return false;
        };
        let matches = self.matching_arguments();
        let Some(value) = matches.get(self.command_hint_index.min(matches.len().saturating_sub(1)))
        else {
            return false;
        };
        let separator = if self.input[..start].ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        let replacement = format!("{separator}{} ", value.value);
        self.input.replace_range(start.., &replacement);
        self.command_hint_index = 0;
        self.retry_operation_id = None;
        self.reset_history_navigation();
        true
    }
    /// Fills in the highlighted suggestion (the first one unless the arrow keys moved the
    /// selection), as Tab would. Returns false when Enter should submit the input instead:
    /// there is no suggestion, or the input already is the highlighted suggestion.
    fn accept_selected_suggestion(&mut self) -> bool {
        // A fully typed command name runs as typed rather than gaining an argument.
        if let Some(name) = self.input.strip_prefix('/')
            && !name.ends_with(char::is_whitespace)
            && crate::command::catalog::find(&name.split_whitespace().collect::<Vec<_>>().join(" "))
                .is_some()
        {
            return false;
        }
        if let Some((_, start)) = argument_slot(&self.input) {
            let typed = self.input[start..].trim();
            let matches = self.matching_arguments();
            if let Some(value) =
                matches.get(self.command_hint_index.min(matches.len().saturating_sub(1)))
            {
                return value.value != typed && self.complete_argument();
            }
        }
        match command_hints(&self.input) {
            Some(hints) if !hints.argument_mode => self.complete_command_hint(),
            _ => false,
        }
    }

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
        if opens_group(spec) || spec.usage.contains(' ') {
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
            format_actions(self).text()
        } else if self.tab == Tab::Today {
            format_today(self).text()
        } else if self.tab == Tab::Routines {
            format_routines(self).text()
        } else {
            self.panels[self.tab.index()].clone()
        }
    }

    fn rendered_content(&self) -> ChatView {
        if self.tab == Tab::Chat {
            render_chat(&self.chat, self.message_actions)
        } else {
            ChatView {
                text: Text::raw(self.content()),
                targets: Vec::new(),
            }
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
        if destination == Tab::Chat && !input.trim_start().starts_with('/') {
            self.tab = Tab::Chat;
            self.scroll = 0;
            self.show_chat_turn(
                input.clone(),
                &operation_id,
                "Waiting for reply…".into(),
                ChatFormat::Pending,
            );
        }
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
        action_decision_command, command_hints, configured_game_command, format_actions,
        format_response, format_routine_dashboard_item, format_routine_run, format_routines,
        format_today, game_executable_path, render_chat, render_markdown,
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

        let matching = command_hints("/model d").expect("prefix should match commands");
        assert_eq!(
            matching
                .specs
                .iter()
                .map(|spec| spec.usage)
                .collect::<Vec<_>>(),
            vec!["/model default <alias>", "/model disable <alias>"]
        );
        let arguments = command_hints("/model default ").expect("arguments should show usage");
        assert!(arguments.argument_mode);
        assert_eq!(arguments.specs[0].usage, "/model default <alias>");
        assert!(command_hints("ordinary text").is_none());
        assert!(command_hints("/not_a_command").is_none());
    }

    #[test]
    fn hints_show_groups_first_then_the_actions_inside_one() {
        let usages = |input: &str| {
            command_hints(input)
                .unwrap()
                .specs
                .iter()
                .map(|spec| spec.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(usages("/mem"), vec!["memory"]);
        assert_eq!(
            usages("/re"),
            vec!["retry", "revert", "remember", "reminder", "reject"]
        );
        assert_eq!(
            usages("/routine action "),
            vec![
                "routine action show",
                "routine action approve",
                "routine action reject"
            ]
        );
        let model = command_hints("/model ").unwrap().labels();
        assert!(model.contains(&"/model browse".to_owned()));
        assert!(model.contains(&"/model use".to_owned()));
        assert_eq!(
            model.len(),
            model.iter().collect::<std::collections::HashSet<_>>().len(),
            "each action gets its own row: {model:?}"
        );
        assert_eq!(command_hints("/mem").unwrap().labels(), vec!["/memory"]);
        assert_eq!(
            command_hints("/memory show abc").unwrap().labels(),
            vec!["/memory show <id>"]
        );
        let routine = command_hints("/routine ").unwrap();
        assert!(!routine.argument_mode);
        assert!(routine.specs.iter().all(|spec| spec.group() == "routine"));
        let arguments = command_hints("/memory show abc").unwrap();
        assert!(arguments.argument_mode);
        assert_eq!(arguments.specs[0].usage, "/memory show <id>");
    }

    #[test]
    fn argument_completion_scrolls_all_configured_values_and_fills_only_the_current_token() {
        let mut state = WorkspaceState::default();
        state.completions.source = Some(super::CompletionSource::Providers);
        state.completions.values = (0..10).map(|n| format!("Lab-{n}").into()).collect();
        state.input = "/model add   new-alias  la".into();
        for _ in 0..8 {
            assert!(state.move_argument(true));
        }
        assert!(state.complete_argument());
        assert_eq!(state.input, "/model add   new-alias  Lab-8 ");
        assert!(state.matching_arguments().is_empty());
        state.input = "/model browse ".into();
        assert!(state.move_argument(false));
        assert!(state.complete_argument());
        assert_eq!(state.input, "/model browse Lab-9 ");
    }

    #[test]
    fn enter_fills_the_highlighted_suggestion_unless_the_input_already_matches_it() {
        let mut state = WorkspaceState::default();
        state.completions.source = Some(super::CompletionSource::Providers);
        state.completions.values = ["chatgpt", "groq"].map(|s| s.to_owned().into()).into();

        state.input = "/model browse ".into();
        assert!(
            state.accept_selected_suggestion(),
            "the first suggestion is the default"
        );
        assert_eq!(state.input, "/model browse chatgpt ");
        assert!(
            !state.accept_selected_suggestion(),
            "a second Enter submits the completed command"
        );

        state.input = "/model browse ".into();
        assert!(state.move_argument(true));
        assert!(state.accept_selected_suggestion());
        assert_eq!(state.input, "/model browse groq ");

        state.input = "/model browse gr".into();
        assert!(state.accept_selected_suggestion());
        assert_eq!(state.input, "/model browse groq ");
        state.input = "/model browse groq".into();
        assert!(
            !state.accept_selected_suggestion(),
            "an exact value submits"
        );
        state.input = "/model browse local-lab".into();
        assert!(!state.accept_selected_suggestion(), "no match submits");

        state.input = "/model d".into();
        assert!(state.accept_selected_suggestion());
        assert_eq!(state.input, "/model default ");
        state.input = "/model disable".into();
        assert!(
            !state.accept_selected_suggestion(),
            "a typed command name runs"
        );
        state.input = "/model default ".into();
        assert!(
            !state.accept_selected_suggestion(),
            "usage hints for arguments are not completions"
        );
        state.input = "hello there".into();
        assert!(!state.accept_selected_suggestion(), "chat messages submit");
    }

    #[test]
    fn model_use_filters_cached_labels_and_inserts_the_source_specific_choice() {
        let mut state = WorkspaceState::default();
        state.input.push_str("/model use openrouter llama");
        state.completions.source = Some(super::CompletionSource::CachedModels("openrouter".into()));
        state.completions.values = vec![super::CompletionValue {
            value: "123456789abc".into(),
            label: Some("vendor/model (Llama Chat)".into()),
        }];
        assert!(state.complete_argument());
        assert_eq!(state.input, "/model use openrouter 123456789abc ");
        assert!(state.matching_arguments().is_empty());
        state.input = "/model use groq ".into();
        assert!(!state.complete_argument());
    }

    #[test]
    fn alias_completion_does_not_offer_provider_names_or_complete_new_aliases() {
        let mut state = WorkspaceState::default();
        state.completions.source = Some(super::CompletionSource::ModelAliases);
        state.completions.values = ["Work", "Personal"].map(|s| s.to_owned().into()).into();
        for input in [
            "/model browse ",
            "/model use lab key ",
            "/model add ",
            "/model nope",
        ] {
            state.input = input.into();
            assert!(!state.complete_argument());
        }
        state.input = "/routine model routine-id p".into();
        assert!(state.complete_argument());
        assert_eq!(state.input, "/routine model routine-id Personal ");
    }

    #[test]
    fn completed_setup_name_immediately_offers_configured_sources() {
        let mut state = WorkspaceState::default();
        state.input.push_str("/setup");
        state.completions.source = Some(super::CompletionSource::SetupTargets);
        state.completions.values = ["groq", "openrouter"].map(|s| s.to_owned().into()).into();
        assert_eq!(state.matching_arguments().len(), 2);
        assert!(state.move_argument(true));
        assert!(state.complete_argument());
        assert_eq!(state.input, "/setup openrouter ");
        assert!(super::argument_slot("/set").is_none());
        assert!(super::argument_slot("/model").is_none());
    }

    #[test]
    fn setup_and_browse_return_through_the_read_only_command_path() {
        use crate::command::{CommandClass, ParsedInput, parse};
        for input in ["/setup", "/setup openrouter", "/model browse openrouter"] {
            let ParsedInput::Command(command) = parse(input) else {
                panic!("expected a command")
            };
            assert_eq!(command.class(), CommandClass::Read);
        }
    }

    #[tokio::test]
    async fn private_key_input_bypasses_command_editor_and_history_and_can_be_cancelled() {
        let client =
            super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
        let mut state = WorkspaceState::default();
        state.provider_prompt = Some(super::ProviderPrompt {
            source: "fixture".into(),
            key: String::new(),
        });
        for c in "fixture-key".chars() {
            super::handle_key(
                &client,
                &mut state,
                super::KeyEvent::new(super::KeyCode::Char(c), super::KeyModifiers::NONE),
            )
            .await
            .unwrap();
        }
        assert_eq!(state.provider_prompt.as_ref().unwrap().key, "fixture-key");
        assert!(state.input.is_empty() && state.input_history.is_empty() && state.chat.is_empty());
        super::handle_key(
            &client,
            &mut state,
            super::KeyEvent::new(super::KeyCode::Esc, super::KeyModifiers::NONE),
        )
        .await
        .unwrap();
        assert!(state.provider_prompt.is_none() && state.input_history.is_empty());
    }

    #[test]
    fn command_hint_selection_wraps_and_tab_completes_names() {
        let mut state = WorkspaceState::default();
        state.input = "/model d".to_owned();
        state.select_previous_command_hint();
        assert_eq!(state.command_hint_index, 1);
        state.select_next_command_hint();
        assert_eq!(state.command_hint_index, 0);
        state.select_next_command_hint();
        assert!(state.complete_command_hint());
        assert_eq!(state.input, "/model disable ");

        state.input = "/model".to_owned();
        state.command_hint_index = 0;
        assert!(state.complete_command_hint());
        assert_eq!(state.input, "/model ", "a group opens its actions");
    }

    #[test]
    fn input_history_walks_commands_and_restores_the_unfinished_draft() {
        let mut state = WorkspaceState::default();
        state.record_input("first message");
        state.record_input("/model");
        state.record_input("third message");
        state.input = "unfinished draft".to_owned();

        state.recall_previous_input();
        assert_eq!(state.input, "third message");
        state.recall_previous_input();
        assert_eq!(state.input, "/model");
        assert!(state.history_navigation_active());
        state.recall_previous_input();
        state.recall_previous_input();
        assert_eq!(state.input, "first message");

        state.recall_next_input();
        assert_eq!(state.input, "/model");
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
    fn approval_prompt_decides_only_the_displayed_request_and_resets_to_later() {
        use super::super::control::ControlApproval;
        let approvals = ["first", "second", "third", "fourth"].map(|id| ControlApproval {
            id: id.into(),
            text: format!("Review {id}"),
        });
        let mut state = WorkspaceState::default();
        state.input.push_str("unfinished draft");
        state.queue_approvals(&approvals);
        state.queue_approvals(&approvals);
        assert_eq!(state.approval_queue.len(), 4);
        assert_eq!(state.active_approval().unwrap().text, "Review first");
        assert_eq!(state.take_approval_decision(), None);
        state.approval_selection = 1;
        assert_eq!(
            state.take_approval_decision().as_deref(),
            Some("/approve second")
        );
        assert_eq!(state.approval_selection, 0);
        state.approval_selection = 2;
        assert_eq!(
            state.take_approval_decision().as_deref(),
            Some("/reject third")
        );
        state.clear_approval_prompts();
        assert!(state.active_approval().is_none());
        assert_eq!(state.input, "unfinished draft");
    }

    #[test]
    fn loading_older_transcript_messages_preserves_scroll_and_a_switch_replaces_the_chat() {
        use crate::conversation::{TranscriptCursor, TranscriptMessage, TranscriptPage};
        let page = |id: &str, sequence, role: &str, text: &str| TranscriptPage {
            conversation_id: Some(id.into()),
            older: None,
            messages: vec![TranscriptMessage {
                id: format!("{id}-{sequence}"),
                sequence,
                role: role.into(),
                content: text.into(),
            }],
        };
        let cursor = TranscriptCursor {
            conversation_id: "first".into(),
            before_sequence: 2,
        };
        let mut state = WorkspaceState::default();
        state.apply_transcript(page("first", 2, "assistant", "Final **reply**"), None);
        state.scroll = 10;
        state.apply_transcript(page("first", 1, "user", "Original question"), Some(&cursor));
        assert_eq!(state.scroll, 10);
        assert_eq!(state.chat[0].input.as_deref(), Some("Original question"));
        assert!(
            state.chat[1].format == super::ChatFormat::Markdown && state.approval_queue.is_empty()
        );
        state.apply_transcript(
            page("second", 1, "user", "Another conversation"),
            Some(&cursor),
        );
        assert_eq!(state.chat.len(), 1);
        assert_eq!(state.scroll, 0);
    }

    #[tokio::test]
    async fn wheel_scrolls_chat_from_the_bottom_and_review_from_the_top() {
        let client =
            super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
        let mut state = WorkspaceState::default();
        super::scroll_view(&client, &mut state, -3).await;
        assert_eq!(state.scroll, 3);
        super::scroll_view(&client, &mut state, 3).await;
        assert_eq!(state.scroll, 0);
        state.queue_approvals(&[super::super::control::ControlApproval {
            id: "test".into(),
            text: "Review".into(),
        }]);
        super::scroll_view(&client, &mut state, 3).await;
        assert_eq!(state.approval_scroll, 3);
        assert_eq!(state.scroll, 0);
        assert_eq!(state.approval_selection, 0);
    }

    fn sent(id: &str, input: &str, reply: &str) -> ChatEntry {
        ChatEntry {
            message_id: Some(id.into()),
            ..ChatEntry::response(input.into(), reply.into(), super::ChatFormat::Markdown)
        }
    }

    #[test]
    fn retrying_a_message_drops_what_followed_and_waits_in_its_place() {
        let mut state = WorkspaceState::default();
        state.chat = vec![sent("one", "first", "a"), sent("two", "second", "b")];
        assert!(
            state
                .message_action_command(0, super::MessageAction::Retry)
                .is_none(),
            "an answered message can't be retried"
        );
        state.chat[0].format = super::ChatFormat::Error;
        state.message_actions = Some(0);

        let (command, operation_id) = state
            .message_action_command(0, super::MessageAction::Retry)
            .unwrap();

        assert_eq!(command, "/retry one");
        assert_eq!(state.message_actions, None);
        assert_eq!(state.chat.len(), 1);
        assert_eq!(state.chat[0].format, super::ChatFormat::Pending);
        state.show_chat_turn(
            command,
            &operation_id,
            "new reply".into(),
            super::ChatFormat::Markdown,
        );
        assert_eq!(state.chat.len(), 1);
        assert_eq!(state.chat[0].input.as_deref(), Some("first"));
        assert_eq!(state.chat[0].message_id.as_deref(), Some("one"));
        assert_eq!(state.chat[0].response, "new reply");
    }

    #[test]
    fn reverting_a_message_removes_it_and_what_followed_and_restores_its_text() {
        let mut state = WorkspaceState::default();
        state.chat = vec![sent("one", "first", "a"), sent("two", "second", "b")];

        let (command, _) = state
            .message_action_command(1, super::MessageAction::Revert)
            .unwrap();
        assert_eq!(command, "/revert two");
        assert_eq!(
            state.chat.len(),
            2,
            "nothing changes until the server agrees"
        );
        state.finish_revert("two", "Reverted.".into());

        assert_eq!(state.input, "second");
        assert_eq!(state.chat.len(), 2);
        assert_eq!(state.chat[0].input.as_deref(), Some("first"));
        assert_eq!(state.chat[1].response, "Reverted.");
        assert_eq!(state.chat[1].format, super::ChatFormat::Success);
    }

    #[test]
    fn a_history_message_without_a_reply_after_it_went_unanswered() {
        let user = |id: &str| ChatEntry {
            message_id: Some(id.into()),
            ..ChatEntry::response(id.into(), String::new(), super::ChatFormat::Plain)
        };
        let reply = ChatEntry {
            input: None,
            ..ChatEntry::notice("reply")
        };
        let chat = vec![user("answered"), reply, user("failed"), user("last")];
        assert!(!super::went_unanswered(&chat, 0));
        assert!(super::went_unanswered(&chat, 2));
        assert!(super::went_unanswered(&chat, 3));
    }

    #[test]
    fn messages_without_an_id_have_no_actions() {
        let mut state = WorkspaceState::default();
        state.chat = vec![ChatEntry::response(
            "/usage".into(),
            "Usage".into(),
            super::ChatFormat::Plain,
        )];
        assert!(
            state
                .message_action_command(0, super::MessageAction::Retry)
                .is_none()
        );
        let view = render_chat(&state.chat, Some(0));
        assert!(view.targets.iter().all(Option::is_none));
    }

    #[test]
    fn replies_update_their_own_turn_even_with_identical_inputs() {
        let mut state = WorkspaceState::default();
        for id in ["one", "two"] {
            state.show_chat_turn(
                "same message".into(),
                id,
                "Waiting for reply…".into(),
                super::ChatFormat::Pending,
            );
        }
        state.show_chat_turn(
            "same message".into(),
            "one",
            "first reply".into(),
            super::ChatFormat::Markdown,
        );
        assert_eq!(state.chat.len(), 2);
        assert_eq!(state.chat[0].response, "first reply");
        assert_eq!(state.chat[0].format, super::ChatFormat::Markdown);
        assert_eq!(state.chat[1].response, "Waiting for reply…");
    }

    #[tokio::test]
    async fn submission_shows_message_before_request_finishes_and_retry_reuses_turn() {
        let client =
            super::LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
        let mut state = WorkspaceState::default();
        state.start_command(&client, "hello".into(), "op-id".into(), Tab::Chat);
        assert_eq!(state.chat[0].input.as_deref(), Some("hello"));
        assert_eq!(state.chat[0].response, "Waiting for reply…");
        while !state.pending.as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
        super::finish_pending(&client, &mut state).await.unwrap();
        assert!(state.chat[0].response.contains("retry"));
        let retry = state.retry_operation_id.take().unwrap();
        let input = std::mem::take(&mut state.input);
        state.start_command(&client, input, retry, Tab::Chat);
        assert_eq!(state.chat.len(), 1);
        assert_eq!(state.chat[0].response, "Waiting for reply…");
    }

    #[test]
    fn chat_appends_turns_and_follows_the_bottom_after_wrapping() {
        use ratatui::{Terminal, backend::TestBackend};
        let mut state = WorkspaceState::default();
        state.tab = super::Tab::Chat;
        state.append_chat(ChatEntry::notice("oldest message"));
        state.append_chat(ChatEntry::response(
            "question".into(),
            format!("{}\n\nlatest reply", "wrapped words ".repeat(50)),
            super::ChatFormat::Markdown,
        ));
        let history = state.content();
        assert!(history.find("oldest message").unwrap() < history.find("question").unwrap());
        let mut terminal = Terminal::new(TestBackend::new(36, 16)).unwrap();
        let mut screen = |state: &mut WorkspaceState| {
            terminal.draw(|frame| super::draw(frame, state)).unwrap();
            terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert!(screen(&mut state).contains("latest reply"));
        state.scroll = u16::MAX;
        let top = screen(&mut state);
        assert!(top.contains("oldest message") && !top.contains("latest reply"));
        state.append_chat(ChatEntry::notice("newest notice"));
        assert!(screen(&mut state).contains("newest notice"));
    }

    #[test]
    fn chat_renders_markdown_only_for_assistant_responses() {
        let text = render_chat(
            &[
                ChatEntry::response(
                    "show **literally**".to_owned(),
                    "This is **styled**.".to_owned(),
                    super::ChatFormat::Markdown,
                ),
                ChatEntry::response(
                    "/command".to_owned(),
                    "Keep **plain** markers.".to_owned(),
                    super::ChatFormat::Plain,
                ),
            ],
            None,
        )
        .text;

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
            mutation_performed: false,
            credential_prompt: None,
            model_choices: Vec::new(),
            ok: false,
            status: "conflict".to_owned(),
            text: "The selected item changed.".to_owned(),
            approvals: Vec::new(),
            artifact: None,
            message_id: None,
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
        let text = format_today(&state).text();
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
            "/todo show todo-id"
        );
        assert_eq!(
            today_operation_command(&todo, TodayOperation::Primary).unwrap(),
            "/todo complete todo-id"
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
            "/routine action approve action-id"
        );
        assert_eq!(
            today_operation_command(&routine, TodayOperation::Open).unwrap(),
            "/routine show routine-id"
        );
        assert_eq!(
            today_operation_command(&project, TodayOperation::Open).unwrap(),
            "/project show project-id"
        );
        assert_eq!(
            today_operation_command(&reminder, TodayOperation::Primary).unwrap(),
            "/reminder cancel reminder-id confirm"
        );
        assert_eq!(
            today_operation_command(&reminder, TodayOperation::Secondary).unwrap(),
            "/reminder snooze reminder-id 1h"
        );
        assert!(today_operation_command(&routine, TodayOperation::Primary).is_err());
        assert_eq!(
            today_delivery_toggle_command("active").unwrap(),
            "/today delivery pause"
        );
        assert_eq!(
            today_delivery_toggle_command("paused").unwrap(),
            "/today delivery resume"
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
        let text = format_actions(&state).text();
        assert!(text.contains("> second | running | internal_write"));
        assert!(text.contains("Review the quarterly plan"));
        assert!(!text.contains("arguments"));
    }

    #[test]
    fn action_shortcuts_emit_only_shared_pending_decision_commands() {
        let pending = action("action-id", "pending_decision");
        assert_eq!(
            action_decision_command(&pending, true).as_deref(),
            Some("/routine action approve action-id")
        );
        assert_eq!(
            action_decision_command(&pending, false).as_deref(),
            Some("/routine action reject action-id")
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
        assert!(
            format_routines(&state)
                .text()
                .contains("> second | healthy | paused")
        );
    }

    #[test]
    fn routine_shortcuts_use_shared_commands_and_require_explicit_dst_resolution() {
        let active = routine("routine-id", "active");
        let paused = routine("routine-id", "paused");
        let attention = routine("routine-id", "needs_attention");

        assert_eq!(
            routine_operation_command(&active, RoutineOperation::Run).unwrap(),
            "/routine run routine-id"
        );
        assert_eq!(
            routine_operation_command(&active, RoutineOperation::Pause).unwrap(),
            "/routine pause routine-id"
        );
        assert_eq!(
            routine_operation_command(&paused, RoutineOperation::Resume).unwrap(),
            "/routine resume routine-id"
        );
        assert_eq!(
            routine_operation_command(&active, RoutineOperation::History).unwrap(),
            "/routine runs routine-id"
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
