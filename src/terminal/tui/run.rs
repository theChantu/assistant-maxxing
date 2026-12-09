use super::*;

pub(super) async fn run_attached(client: &LocalControlClient) -> Result<Exit, TuiError> {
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
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = disable_raw_mode();
        let _ = self.terminal.show_cursor();
    }
}
