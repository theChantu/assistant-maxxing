use futures_util::StreamExt;
use tokio::sync::mpsc;

use super::*;

/// Work the event loop hands off so it never waits on the network between frames.
enum Background {
    Heartbeat(Result<(), LocalControlError>),
    ApprovalCount(Option<usize>),
    Tab(Tab, Box<TabData>),
}

/// Aborts the background tasks when the workspace closes.
struct BackgroundTasks(Vec<tokio::task::JoinHandle<()>>);

impl Drop for BackgroundTasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// Keeps the attachment alive and the approval count current.
fn spawn_heartbeat(
    client: LocalControlClient,
    sender: mpsc::UnboundedSender<Background>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut beat = tokio::time::interval(ATTACHMENT_HEARTBEAT);
        beat.tick().await;
        let mut count_refreshed = tokio::time::Instant::now();
        loop {
            beat.tick().await;
            let result = client.heartbeat().await;
            let failed = result.is_err();
            if sender.send(Background::Heartbeat(result)).is_err() || failed {
                return;
            }
            if count_refreshed.elapsed() >= TODAY_REFRESH {
                count_refreshed = tokio::time::Instant::now();
                let count = client.approval_count().await.ok();
                if sender.send(Background::ApprovalCount(count)).is_err() {
                    return;
                }
            }
        }
    })
}

/// How long the loop sleeps between frames when nothing animates.
const IDLE_WAKE: Duration = Duration::from_millis(250);

pub(super) async fn run_attached(client: &LocalControlClient) -> Result<Exit, TuiError> {
    theme::detect();
    let mut terminal = TerminalGuard::enter()?;
    let mut state = WorkspaceState::default();
    state.reload_transcript(client).await;
    state.approval_count = client.approval_count().await.ok();
    state.companion_name = client.companion_name().await.ok().flatten();
    refresh_current(client, &mut state).await;
    let (sender, mut background) = mpsc::unbounded_channel();
    let _tasks = BackgroundTasks(vec![spawn_heartbeat(client.clone(), sender.clone())]);
    let mut events = EventStream::new();
    let mut last_live_refresh = tokio::time::Instant::now();
    let mut refreshing = false;
    loop {
        finish_pending(client, &mut state).await?;
        state.refresh_completions(client).await;
        if !refreshing
            && state
                .tab
                .refresh_interval()
                .is_some_and(|interval| last_live_refresh.elapsed() >= interval)
        {
            refreshing = true;
            let (client, sender, tab) = (client.clone(), sender.clone(), state.tab);
            tokio::spawn(async move {
                let data = fetch_tab(&client, tab).await;
                let _ = sender.send(Background::Tab(tab, Box::new(data)));
            });
        }
        state.advance_frame();
        terminal.draw(|frame| draw(frame, &mut state))?;
        let wake = if state.animating() {
            motion::FRAME
        } else {
            IDLE_WAKE
        };
        let event = tokio::select! {
            event = events.next() => match event {
                Some(event) => event?,
                None => return Ok(Exit::Detach),
            },
            Some(message) = background.recv() => {
                match message {
                    Background::Heartbeat(result) => result?,
                    Background::ApprovalCount(count) => state.approval_count = count,
                    Background::Tab(tab, data) => {
                        refreshing = false;
                        last_live_refresh = tokio::time::Instant::now();
                        if tab == state.tab {
                            apply_tab(&mut state, tab, *data);
                        }
                    }
                }
                continue;
            }
            () = tokio::time::sleep(wake) => continue,
        };
        let key = match event {
            Event::Key(key) => key,
            Event::Mouse(mouse) => {
                handle_mouse(client, &mut state, mouse).await?;
                continue;
            }
            Event::Paste(text) => {
                state.paste(&text);
                continue;
            }
            _ => continue,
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
            drop(events);
            drop(terminal);
            let game_result = launch_game(client).await;
            terminal = TerminalGuard::enter()?;
            events = EventStream::new();
            record_game_result(&mut state, game_result);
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
pub(super) async fn scroll_view(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    delta: i16,
) {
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

pub(super) struct TerminalGuard {
    pub(super) terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Exit {
    Detach,
    Shutdown,
}

impl TerminalGuard {
    pub(super) fn enter() -> Result<Self, TuiError> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        ) {
            let _ = execute!(
                stdout,
                DisableBracketedPaste,
                DisableMouseCapture,
                LeaveAlternateScreen
            );
            let _ = disable_raw_mode();
            return Err(error.into());
        }
        match Terminal::new(CrosstermBackend::new(stdout)) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(error) => {
                let mut stdout = io::stdout();
                let _ = execute!(
                    stdout,
                    DisableBracketedPaste,
                    DisableMouseCapture,
                    LeaveAlternateScreen
                );
                let _ = disable_raw_mode();
                Err(error.into())
            }
        }
    }

    pub(super) fn draw(
        &mut self,
        draw: impl FnOnce(&mut ratatui::Frame<'_>),
    ) -> Result<(), TuiError> {
        self.terminal.draw(draw)?;
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = disable_raw_mode();
        let _ = self.terminal.show_cursor();
    }
}
