use std::{io, time::Duration};

use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Tabs, Wrap},
};
use thiserror::Error;

use super::control::{InboxControlItem, LocalControlClient, LocalControlError};

const EVENT_POLL: Duration = Duration::from_millis(100);
const INBOX_REFRESH: Duration = Duration::from_secs(2);
const ATTACHMENT_HEARTBEAT: Duration = Duration::from_secs(2);
const TABS: &[&str] = &[
    "Chat",
    "Todos",
    "Schedule",
    "Approvals",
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
    let mut last_inbox_refresh = tokio::time::Instant::now();
    let mut last_heartbeat = tokio::time::Instant::now();
    loop {
        finish_pending(&mut state).await?;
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
            if state.tab == Tab::Inbox && last_inbox_refresh.elapsed() >= INBOX_REFRESH {
                refresh_current(client, &mut state).await;
                last_inbox_refresh = tokio::time::Instant::now();
            }
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        if let Some(exit) = handle_key(client, &mut state, key).await? {
            return Ok(exit);
        }
        if state.tab == Tab::Inbox {
            last_inbox_refresh = tokio::time::Instant::now();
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
        KeyCode::Esc => {
            state.cancel_pending();
            return Ok(Some(Exit::Detach));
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
        KeyCode::Up => state.scroll = state.scroll.saturating_sub(1),
        KeyCode::Down => state.scroll = state.scroll.saturating_add(1),
        KeyCode::PageUp => state.scroll = state.scroll.saturating_sub(10),
        KeyCode::PageDown => state.scroll = state.scroll.saturating_add(10),
        KeyCode::Backspace => {
            state.input.pop();
            state.retry_operation_id = None;
        }
        KeyCode::Enter => {
            if state.input.trim().is_empty() {
                refresh_current(client, state).await;
            } else if state.pending.is_none() {
                let input = std::mem::take(&mut state.input);
                let operation_id = state
                    .retry_operation_id
                    .take()
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                state.busy = true;
                let command_client = client.clone();
                state.pending = Some(tokio::spawn(async move {
                    let response = command_client
                        .execute_with_operation_id(input.clone(), operation_id.clone())
                        .await;
                    (input, operation_id, response)
                }));
            }
        }
        KeyCode::Char(character)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            state.input.push(character);
            state.retry_operation_id = None;
        }
        _ => {}
    }
    Ok(None)
}

async fn finish_pending(state: &mut WorkspaceState) -> Result<(), TuiError> {
    if !state
        .pending
        .as_ref()
        .is_some_and(|task| task.is_finished())
    {
        return Ok(());
    }
    let (input, operation_id, response) =
        state.pending.take().expect("pending task exists").await?;
    state.busy = false;
    let text = match response {
        Ok(response) => format_response(response),
        Err(error) => {
            state.input.clone_from(&input);
            state.retry_operation_id = Some(operation_id);
            format!("Error: {error}\nPress Enter to retry this exact operation.")
        }
    };
    state.chat.insert(0, format!("> {input}\n\n{text}"));
    state.tab = Tab::Chat;
    state.scroll = 0;
    Ok(())
}

fn format_response(response: super::control::ExecuteControlResponse) -> String {
    let mut text = response.text;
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
        Tab::Todos => Some(command_text(client, "/todos all any any").await),
        Tab::Schedule => {
            let reminders = command_text(client, "/reminders all").await;
            let automations = command_text(client, "/automations all").await;
            Some(format!(
                "REMINDERS\n\n{reminders}\n\nAUTOMATIONS\n\n{automations}"
            ))
        }
        Tab::Approvals => Some(command_text(client, "/approvals").await),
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

fn format_inbox_item(item: &InboxControlItem) -> String {
    let marker = if item.unread { "NEW" } else { "READ" };
    format!("[{marker}] {}\n{}", item.created_at, item.content)
}

fn draw(frame: &mut ratatui::Frame<'_>, state: &WorkspaceState) {
    let area = frame.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(4),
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
        Paragraph::new(state.content())
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(state.tab.title()),
            )
            .wrap(Wrap { trim: false })
            .scroll((state.scroll, 0)),
        chunks[1],
    );
    let input_title = if state.busy { "Working..." } else { "Command" };
    frame.render_widget(
        Paragraph::new(state.input.as_str())
            .block(Block::default().borders(Borders::ALL).title(input_title)),
        chunks[2],
    );
    frame.render_widget(
        Paragraph::new(
            "Tab: navigate  F5: refresh  Ctrl+R: read inbox  Esc: detach  Ctrl+C: shutdown",
        ),
        chunks[3],
    );
    if !state.busy {
        let input_width = chunks[2].width.saturating_sub(2);
        frame.set_cursor_position((
            chunks[2].x
                + 1
                + u16::try_from(state.input.chars().count())
                    .unwrap_or(u16::MAX)
                    .min(input_width.saturating_sub(1)),
            chunks[2].y + 1,
        ));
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
    Todos,
    Schedule,
    Approvals,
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
            Self::Chat => Self::Todos,
            Self::Todos => Self::Schedule,
            Self::Schedule => Self::Approvals,
            Self::Approvals => Self::Inbox,
            Self::Inbox => Self::Memory,
            Self::Memory => Self::Status,
            Self::Status => Self::Chat,
        }
    }

    const fn previous(self) -> Self {
        match self {
            Self::Chat => Self::Status,
            Self::Todos => Self::Chat,
            Self::Schedule => Self::Todos,
            Self::Approvals => Self::Schedule,
            Self::Inbox => Self::Approvals,
            Self::Memory => Self::Inbox,
            Self::Status => Self::Memory,
        }
    }
}

struct WorkspaceState {
    tab: Tab,
    input: String,
    chat: Vec<String>,
    panels: [String; TABS.len()],
    scroll: u16,
    busy: bool,
    pending: Option<tokio::task::JoinHandle<PendingCommandResult>>,
    retry_operation_id: Option<String>,
}

type PendingCommandResult = (
    String,
    String,
    Result<super::control::ExecuteControlResponse, LocalControlError>,
);

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            tab: Tab::default(),
            input: String::new(),
            chat: Vec::new(),
            panels: std::array::from_fn(|_| String::new()),
            scroll: 0,
            busy: false,
            pending: None,
            retry_operation_id: None,
        }
    }
}

impl WorkspaceState {
    fn content(&self) -> String {
        if self.tab == Tab::Chat {
            if self.chat.is_empty() {
                "Type a message or slash command below.".to_owned()
            } else {
                self.chat.join("\n\n")
            }
        } else {
            self.panels[self.tab.index()].clone()
        }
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
    use super::{Tab, WorkspaceState};

    #[test]
    fn tabs_cycle_in_both_directions() {
        assert_eq!(Tab::Chat.previous(), Tab::Status);
        assert_eq!(Tab::Status.next(), Tab::Chat);
        assert_eq!(Tab::Todos.previous(), Tab::Chat);
    }

    #[test]
    fn empty_chat_has_a_prompt() {
        assert!(
            WorkspaceState::default()
                .content()
                .contains("Type a message")
        );
    }
}
