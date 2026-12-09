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
