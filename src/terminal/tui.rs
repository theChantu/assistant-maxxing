//! The attached terminal workspace.
//!
//! This file holds the shared state types. Behaviour lives in submodules: `run` (event loop and
//! terminal guard), `keys` (key handling), `operations` (commands sent to the control server),
//! `refresh` (tab reloads), `dashboards`, `chat`, `markdown`, `completion`, `draw`, `game`,
//! `state` (`WorkspaceState` methods) and `workspace_ui` (header, buttons and mouse hits).

use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::ExitStatus,
    time::Duration,
};

use crossterm::{
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
        MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use pulldown_cmark::{Event as MarkdownEvent, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use thiserror::Error;
mod chat;
mod chat_view;
mod completion;
mod composer;
mod dashboards;
mod draw;
mod game;
mod highlight;
mod keys;
mod live;
mod markdown;
mod motion;
mod operations;
mod paste;
mod theme;
use theme::Role;
mod refresh;
mod run;
mod selection;
mod state;
mod window;
mod workspace_ui;
mod wrap;
use chat::*;
use completion::*;
use dashboards::*;
use draw::*;
use game::*;
use keys::*;
use live::LiveReply;
use markdown::*;
use operations::*;
use refresh::*;
use run::*;
use workspace_ui::{Click, Hit, MessageAction, handle_mouse};

use super::control::CompletionValue;
use crate::command::catalog::{CommandSpec, CompletionSource, commands};

use super::control::{
    GameSessionLaunch, InboxControlItem, LocalControlClient, LocalControlError,
    RoutineActionControlItem, RoutineDashboardControlItem, RoutineRunControlItem, TodayControlItem,
};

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

#[derive(Clone, Debug)]
struct Activity {
    started: std::time::Instant,
    verb: &'static str,
}

struct ProviderPrompt {
    source: String,
    key: String,
}

struct WorkspaceState {
    /// Windows open over the screen, such as a list to browse.
    windows: window::Windows,
    /// Where the mouse is, to light up the control under it.
    hover: Option<(u16, u16)>,
    hits: Vec<Hit>,
    workspace_menu: Option<Tab>,
    approval_count: Option<usize>,
    /// Shown in the header in place of "Assistant" once the owner names the companion.
    /// The companion's name, model and project, for the header and status line.
    status: super::control::StatusControlResponse,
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
    /// When the in-flight command started and the verb its spinner shows.
    activity: Option<Activity>,
    /// The chat reply as it streams in, until the final reply replaces it.
    live: Option<LiveReply>,
    /// The rewind picker's selection, among recent messages newest first, while it is open.
    rewind: Option<usize>,
    /// When Esc was last pressed in the chat, so a second press can open the rewind picker.
    last_escape: Option<std::time::Instant>,
    /// The workspace tab F2 opens from the chat.
    workspace_tab: Tab,
    retry_operation_id: Option<String>,
    command_hint_index: usize,
    input_history: Vec<String>,
    history_index: Option<usize>,
    history_draft: String,
    /// The composer's cursor, as a distance in bytes from the end of `input`.
    cursor_back: usize,
    /// How many rows the chat is scrolled up from the newest message; 0 follows new messages.
    chat_scroll: usize,
    /// The conversation's height in rows when last drawn, and the rows it had to show it in.
    chat_rows: usize,
    chat_page: u16,
    /// The tab the workspace last drew, and the tab its underline is sliding away from.
    drawn_tab: Tab,
    tab_slide: Option<(Tab, std::time::Instant)>,
    /// The approval in the chat's card and when it appeared, so its border pulses a few times
    /// and then rests.
    approval_seen: Option<(String, std::time::Instant)>,
    /// Text being or just selected with the mouse.
    selection: Option<selection::Selection>,
    /// When a selection was last copied, for the status line.
    copied: Option<std::time::Instant>,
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
            windows: Default::default(),
            hover: None,
            workspace_menu: None,
            approval_count: None,
            status: Default::default(),
            transcript_error: None,
            approval_queue: Default::default(),
            approval_selection: 0,
            approval_scroll: 0,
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
            activity: None,
            live: None,
            rewind: None,
            last_escape: None,
            workspace_tab: Tab::Today,
            retry_operation_id: None,
            command_hint_index: 0,
            input_history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
            cursor_back: 0,
            chat_scroll: 0,
            chat_rows: 0,
            chat_page: 0,
            drawn_tab: Tab::Chat,
            tab_slide: None,
            approval_seen: None,
            selection: None,
            copied: None,
        }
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

impl TuiError {
    pub(crate) fn attachment_was_lost(&self) -> bool {
        matches!(
            self,
            Self::Control(LocalControlError::AlreadyAttached | LocalControlError::Unauthorized)
        )
    }
}

#[cfg(test)]
mod tests;
