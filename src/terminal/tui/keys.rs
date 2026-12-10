use super::*;

pub(super) async fn handle_key(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    key: KeyEvent,
) -> Result<Option<Exit>, TuiError> {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        state.cancel_pending();
        return Ok(Some(Exit::Shutdown));
    }
    if state.windows.is_open() {
        window::key(client, state, key);
        return Ok(None);
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('k') {
        window::open_palette(state);
        return Ok(None);
    }
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && key.code == KeyCode::Char('d')
        && state.input.is_empty()
        && state.provider_prompt.is_none()
    {
        state.cancel_pending();
        return Ok(Some(Exit::Detach));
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
    if state.rewind.is_some() {
        handle_rewind_key(client, state, key.code);
        return Ok(None);
    }
    if state.active_approval().is_some() {
        match key.code {
            KeyCode::Char('l') => state.approval_selection = 0,
            KeyCode::Char('a') => state.approval_selection = 1,
            KeyCode::Char('r') => state.approval_selection = 2,
            KeyCode::Left | KeyCode::Up => {
                state.approval_selection = (state.approval_selection + 2) % 3
            }
            KeyCode::Right | KeyCode::Down => {
                state.approval_selection = (state.approval_selection + 1) % 3
            }
            KeyCode::PageUp => scroll_view(state, -10),
            KeyCode::PageDown => scroll_view(state, 10),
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
    if state.tab == Tab::Chat && key.code == KeyCode::End && key.modifiers == KeyModifiers::CONTROL
    {
        state.chat_scroll = 0;
        return Ok(None);
    }
    if handle_editing_key(state, key) {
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
    let double_escape = key.code == KeyCode::Esc
        && state
            .last_escape
            .is_some_and(|at| at.elapsed() <= DOUBLE_ESCAPE);
    state.last_escape = (key.code == KeyCode::Esc && !double_escape).then(std::time::Instant::now);
    match key.code {
        KeyCode::F(2) if state.tab == Tab::Chat => {
            state.tab = state.workspace_tab;
            state.workspace_menu = Some(state.workspace_tab);
            state.scroll = 0;
            refresh_current(client, state).await;
        }
        KeyCode::F(2) => state.workspace_menu = Some(state.tab),
        KeyCode::Up if state.picking_model() => {
            state.model_index = state.model_index.saturating_sub(1);
        }
        KeyCode::Down if state.picking_model() => {
            state.model_index = (state.model_index + 1).min(state.model_choices.len() - 1);
        }
        KeyCode::Enter if state.picking_model() => {
            state.set_input(state.model_choices[state.model_index].1.clone());
            state.model_choices.clear();
            state.retry_operation_id = None;
            state.reset_history_navigation();
        }
        KeyCode::Esc if state.picking_model() => state.model_choices.clear(),
        KeyCode::Esc if state.tab != Tab::Chat => {
            state.workspace_tab = state.tab;
            state.tab = Tab::Chat;
        }
        KeyCode::Esc if double_escape && !state.input.is_empty() => {
            state.edit_input(|input, back| {
                input.clear();
                *back = 0;
            });
        }
        KeyCode::Esc if double_escape && !rewind_candidates(&state.chat).is_empty() => {
            state.rewind = Some(0);
        }
        KeyCode::Esc => {}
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
        KeyCode::Up if state.tab == Tab::Chat && state.move_cursor_vertically(false) => {}
        KeyCode::Down if state.tab == Tab::Chat && state.move_cursor_vertically(true) => {}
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
        KeyCode::PageUp if state.tab == Tab::Chat => state.scroll_chat(-state.chat_page_rows()),
        KeyCode::PageDown if state.tab == Tab::Chat => state.scroll_chat(state.chat_page_rows()),
        KeyCode::PageUp => scroll_view(state, -10),
        KeyCode::PageDown => scroll_view(state, 10),
        KeyCode::Backspace => state.edit_input(composer::backspace),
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
                state.cursor_back = 0;
                if !input.trim_start().starts_with('/') {
                    state.chat_scroll = 0;
                }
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
            state.edit_input(|input, back| {
                composer::insert(input, back, character.encode_utf8(&mut [0; 4]));
            });
        }
        _ => {}
    }
    Ok(None)
}

/// Keys that edit the composer or move its cursor, the same on every tab: Shift+Enter or
/// Ctrl+J for a new line, arrows, Home/End, word motion and the readline deletions. Returns
/// whether the key was one of them.
fn handle_editing_key(state: &mut WorkspaceState, key: KeyEvent) -> bool {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let word = control || key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
            state.edit_input(|input, back| composer::insert(input, back, "\n"));
        }
        KeyCode::Char('j') if control => {
            state.edit_input(|input, back| composer::insert(input, back, "\n"));
        }
        KeyCode::Char('w') if control => state.edit_input(composer::delete_word_before),
        KeyCode::Char('u') if control => state.edit_input(composer::delete_to_line_start),
        KeyCode::Char('a') if control => state.move_cursor(composer::line_start),
        KeyCode::Char('e') if control => state.move_cursor(composer::line_end),
        KeyCode::Left if word => state.move_cursor(composer::word_left),
        KeyCode::Right if word => state.move_cursor(composer::word_right),
        KeyCode::Left => state.move_cursor(composer::left),
        KeyCode::Right => state.move_cursor(composer::right),
        KeyCode::Home => state.move_cursor(composer::line_start),
        KeyCode::End => state.move_cursor(composer::line_end),
        KeyCode::Delete => state.edit_input(composer::delete),
        _ => return false,
    }
    true
}

/// How quickly a second Esc must follow the first to rewind or clear the composer.
const DOUBLE_ESCAPE: std::time::Duration = std::time::Duration::from_millis(600);

/// Keys while the rewind picker is open: move, retry, revert or close.
fn handle_rewind_key(client: &LocalControlClient, state: &mut WorkspaceState, code: KeyCode) {
    let candidates = rewind_candidates(&state.chat);
    let selected = state
        .rewind
        .unwrap_or_default()
        .min(candidates.len().saturating_sub(1));
    let action = match code {
        KeyCode::Up => {
            state.rewind = Some(selected.saturating_sub(1));
            None
        }
        KeyCode::Down => {
            state.rewind = Some((selected + 1).min(candidates.len().saturating_sub(1)));
            None
        }
        KeyCode::Char('r') | KeyCode::Enter => Some(MessageAction::Retry),
        KeyCode::Char('v') => Some(MessageAction::Revert),
        KeyCode::Esc => {
            state.rewind = None;
            None
        }
        _ => None,
    };
    let (Some(action), Some(&index)) = (action, candidates.get(selected)) else {
        return;
    };
    if action == MessageAction::Retry && !went_unanswered(&state.chat, index) {
        state.append_chat(ChatEntry::notice(
            "Only an unanswered message can be retried. Press v to revert it instead.",
        ));
        return;
    }
    state.rewind = None;
    state.start_message_action(client, index, action);
}
