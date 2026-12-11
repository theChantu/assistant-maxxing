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

/// Moves every input event that has already arrived into `queued`, without waiting for more.
/// The loop handles them all before drawing, so a burst of keys costs one frame rather than one
/// each.
///
/// The stream is polled with this task's own waker. crossterm keeps the waker from the first poll
/// that finds nothing and wakes only that one when the next key arrives, so polling with a
/// throwaway waker (as `now_or_never` does) leaves keys unnoticed until something else wakes
/// the loop.
async fn take_ready<S>(
    events: &mut S,
    queued: &mut std::collections::VecDeque<Event>,
) -> std::io::Result<()>
where
    S: futures_util::Stream<Item = std::io::Result<Event>> + Unpin,
{
    std::future::poll_fn(|context| {
        loop {
            match events.poll_next_unpin(context) {
                std::task::Poll::Ready(Some(Ok(event))) => queued.push_back(event),
                std::task::Poll::Ready(Some(Err(error))) => {
                    return std::task::Poll::Ready(Err(error));
                }
                std::task::Poll::Ready(None) | std::task::Poll::Pending => {
                    return std::task::Poll::Ready(Ok(()));
                }
            }
        }
    })
    .await
}

/// Whether handling `event` can't change the screen, so it needs no frame of its own: a key's
/// release, which Windows reports after every press.
fn changes_nothing(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.kind == KeyEventKind::Release)
}

pub(super) async fn run_attached(client: &LocalControlClient) -> Result<Exit, TuiError> {
    theme::detect();
    let mut screen = Screen::enter()?;
    let mut state = WorkspaceState::default();
    state.reload_transcript(client).await;
    state.approval_count = client.approval_count().await.ok();
    state.status = client.status().await.unwrap_or_default();
    refresh_current(client, &mut state).await;
    let (sender, mut background) = mpsc::unbounded_channel();
    let _tasks = BackgroundTasks(vec![spawn_heartbeat(client.clone(), sender.clone())]);
    let mut events = EventStream::new();
    let mut last_live_refresh = tokio::time::Instant::now();
    let mut refreshing = false;
    // Events that arrived together with one being handled, waiting their turn.
    let mut queued = std::collections::VecDeque::new();
    let mut last_paste = None;
    // Set after an event that left the screen as it was, so the next pass doesn't draw it again.
    let mut unchanged = false;
    loop {
        finish_pending(client, &mut state).await?;
        window::finish(client, &mut state).await;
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
        take_ready(&mut events, &mut queued).await?;
        // Input already waiting is handled first; the frame after it shows all of it at once.
        if queued.is_empty() && !unchanged {
            state.advance_frame();
            screen.render(&mut state)?;
        }
        unchanged = false;
        let wake = if state.animating() {
            motion::FRAME
        } else {
            IDLE_WAKE
        };
        let event = if let Some(event) = queued.pop_front() {
            event
        } else {
            tokio::select! {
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
            }
        };
        if paste::is_text(&event) {
            take_ready(&mut events, &mut queued).await?;
            let now = std::time::Instant::now();
            if let Some((text, used)) =
                paste::burst(std::iter::once(&event).chain(&queued), last_paste, now)
            {
                queued.drain(..used - 1);
                last_paste = Some(now);
                state.selection = None;
                state.paste(&text);
                continue;
            }
        }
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
            unchanged = changes_nothing(&Event::Key(key));
            continue;
        }
        state.selection = None;
        if key.code == KeyCode::F(9)
            && !state.windows.is_open()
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
            drop(screen);
            let game_result = launch_game(client).await;
            screen = Screen::enter()?;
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

/// The terminal while the workspace is attached: the full screen, with the chat or a workspace
/// tab drawn on it, and the mouse reporting clicks and the wheel.
pub(super) struct Screen {
    terminal: Terminal<CrosstermBackend<io::Stdout>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Exit {
    Detach,
    Shutdown,
}

impl Screen {
    pub(super) fn enter() -> Result<Self, TuiError> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(error) = execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste
        ) {
            restore_terminal();
            return Err(error.into());
        }
        match Terminal::new(CrosstermBackend::new(stdout)) {
            Ok(terminal) => Ok(Self { terminal }),
            Err(error) => {
                restore_terminal();
                Err(error.into())
            }
        }
    }

    pub(super) fn render(&mut self, state: &mut WorkspaceState) -> Result<(), TuiError> {
        self.terminal.draw(|frame| draw_screen(frame, state))?;
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.terminal.show_cursor();
        restore_terminal();
    }
}

/// Gives the terminal back as it was before the workspace attached.
fn restore_terminal() {
    let _ = execute!(
        io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    let _ = disable_raw_mode();
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        pin::Pin,
        sync::{Arc, Mutex},
        task::{Context, Poll, Waker},
    };

    use crossterm::event::{KeyCode, KeyEvent, KeyEventState, KeyModifiers};
    use futures_util::stream;

    use super::*;

    fn key(character: char, kind: KeyEventKind) -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Char(character),
            modifiers: KeyModifiers::NONE,
            kind,
            state: KeyEventState::NONE,
        })
    }

    #[tokio::test]
    async fn takes_what_has_arrived_and_stops_at_what_has_not() {
        let arrived = vec![
            Ok(key('a', KeyEventKind::Press)),
            Ok(key('a', KeyEventKind::Release)),
            Ok(key('b', KeyEventKind::Press)),
        ];
        let mut events = stream::iter(arrived).chain(stream::pending());
        let mut queued = std::collections::VecDeque::new();
        take_ready(&mut events, &mut queued).await.unwrap();
        assert_eq!(queued.len(), 3);
        // Nothing more has arrived, so a second call returns at once with nothing new.
        take_ready(&mut events, &mut queued).await.unwrap();
        assert_eq!(queued.len(), 3);
    }

    /// Input that, like crossterm's, remembers only the waker of the first poll that finds
    /// nothing, and wakes that one when a key arrives.
    #[derive(Clone, Default)]
    struct FirstWakerInput(Arc<Mutex<(VecDeque<Event>, Option<Waker>)>>);

    impl FirstWakerInput {
        fn arrive(&self, event: Event) {
            let mut inner = self.0.lock().unwrap();
            inner.0.push_back(event);
            if let Some(waker) = inner.1.take() {
                waker.wake();
            }
        }
    }

    impl futures_util::Stream for FirstWakerInput {
        type Item = std::io::Result<Event>;

        fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let mut inner = self.0.lock().unwrap();
            if let Some(event) = inner.0.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }
            if inner.1.is_none() {
                inner.1 = Some(context.waker().clone());
            }
            Poll::Pending
        }
    }

    #[tokio::test]
    async fn a_key_arriving_after_a_check_wakes_the_loop() {
        let mut input = FirstWakerInput::default();
        let mut queued = VecDeque::new();
        take_ready(&mut input, &mut queued).await.unwrap();
        assert!(queued.is_empty());
        let typist = input.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            typist.arrive(key('a', KeyEventKind::Press));
        });
        let waiting = std::time::Instant::now();
        let next = tokio::time::timeout(Duration::from_secs(2), input.next()).await;
        assert!(matches!(next, Ok(Some(Ok(_)))));
        assert!(
            waiting.elapsed() < Duration::from_secs(1),
            "the key should wake the waiting loop at once, not sit unnoticed"
        );
    }

    #[test]
    fn only_key_releases_skip_a_frame() {
        assert!(changes_nothing(&key('a', KeyEventKind::Release)));
        assert!(!changes_nothing(&key('a', KeyEventKind::Press)));
        assert!(!changes_nothing(&key('a', KeyEventKind::Repeat)));
        assert!(!changes_nothing(&Event::Resize(80, 24)));
    }
}
