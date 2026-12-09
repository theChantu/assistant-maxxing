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
    let mut screens = Screens::enter()?;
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
        screens.render(&mut state)?;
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
            // The conversation stays in the scrollback while the game runs; keep track of it so
            // returning doesn't print it again.
            let printer = std::mem::take(&mut screens.chat.printer);
            drop(screens);
            let game_result = launch_game(client).await;
            screens = Screens::enter()?;
            screens.chat.printer = printer;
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

pub(super) fn scroll_view(state: &mut WorkspaceState, delta: i16) {
    if state.provider_prompt.is_some() {
        return;
    }
    if state.active_approval().is_some() {
        state.approval_scroll = state.approval_scroll.saturating_add_signed(delta);
    } else {
        state.scroll = state.scroll.saturating_add_signed(delta);
    }
}

/// The terminal while the workspace is attached: the inline chat on the main screen, and the
/// full-screen workspace on the alternate screen while a workspace tab is open.
pub(super) struct Screens {
    chat: ChatScreen,
    workspace: Option<Terminal<CrosstermBackend<io::Stdout>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Exit {
    Detach,
    Shutdown,
}

impl Screens {
    pub(super) fn enter() -> Result<Self, TuiError> {
        enable_raw_mode()?;
        if let Err(error) = execute!(io::stdout(), EnableBracketedPaste) {
            let _ = disable_raw_mode();
            return Err(error.into());
        }
        match ChatScreen::new() {
            Ok(chat) => Ok(Self {
                chat,
                workspace: None,
            }),
            Err(error) => {
                let _ = execute!(io::stdout(), DisableBracketedPaste);
                let _ = disable_raw_mode();
                Err(error)
            }
        }
    }

    /// Draws the chat inline, or the workspace full-screen when a workspace tab is open,
    /// switching screens when the tab moves between them.
    pub(super) fn render(&mut self, state: &mut WorkspaceState) -> Result<(), TuiError> {
        if state.tab == Tab::Chat {
            if let Some(mut workspace) = self.workspace.take() {
                execute!(
                    workspace.backend_mut(),
                    DisableMouseCapture,
                    LeaveAlternateScreen
                )?;
                self.chat.redraw()?;
            }
            return self.chat.render(state);
        }
        if self.workspace.is_none() {
            let mut stdout = io::stdout();
            execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
            self.workspace = Some(Terminal::new(CrosstermBackend::new(stdout))?);
        }
        if let Some(workspace) = &mut self.workspace {
            workspace.draw(|frame| draw(frame, state))?;
        }
        Ok(())
    }
}

impl Drop for Screens {
    fn drop(&mut self) {
        if let Some(mut workspace) = self.workspace.take() {
            let _ = execute!(
                workspace.backend_mut(),
                DisableMouseCapture,
                LeaveAlternateScreen
            );
        }
        let _ = self.chat.clear();
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        let _ = disable_raw_mode();
    }
}
