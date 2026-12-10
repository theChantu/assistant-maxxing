use super::*;

impl WorkspaceState {
    pub(super) async fn reload_transcript(&mut self, client: &LocalControlClient) {
        match client.active_transcript(None).await {
            Ok(page) => self.apply_transcript(page),
            Err(_) => {
                self.transcript_error = Some("Could not load conversation. Press F5 to retry.")
            }
        }
    }

    /// Replaces the chat with the newest page of the active conversation.
    pub(super) fn apply_transcript(&mut self, page: crate::conversation::TranscriptPage) {
        self.chat = page
            .messages
            .into_iter()
            .map(|message| {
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
            })
            .collect();
        self.transcript_error = None;
    }

    pub(super) fn active_approval(&self) -> Option<&crate::terminal::control::ControlApproval> {
        if self.pending.is_some() || self.provider_prompt.is_some() {
            return None;
        }
        self.approval_queue.front()
    }

    pub(super) fn queue_approvals(
        &mut self,
        approvals: &[crate::terminal::control::ControlApproval],
    ) {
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

    pub(super) fn clear_approval_prompts(&mut self) {
        self.approval_queue.clear();
        self.approval_scroll = 0;
        self.approval_selection = 0;
    }

    pub(super) fn take_approval_decision(&mut self) -> Option<String> {
        let approval = self.approval_queue.pop_front()?;
        self.approval_scroll = 0;
        match std::mem::take(&mut self.approval_selection) {
            1 => Some(format!("/approve {}", approval.id)),
            2 => Some(format!("/reject {}", approval.id)),
            _ => None,
        }
    }
    pub(super) fn append_chat(&mut self, entry: ChatEntry) {
        self.chat.push(entry);
        self.scroll = 0;
    }

    pub(super) fn show_chat_turn(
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

    /// The command for a message's action. A retry clears what followed the message and waits
    /// for the new reply in its place.
    pub(super) fn message_action_command(
        &mut self,
        index: usize,
        action: MessageAction,
    ) -> Option<(String, String)> {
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

    pub(super) fn start_message_action(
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
    pub(super) fn finish_revert(&mut self, message_id: &str, notice: String) {
        if let Some(index) = self
            .chat
            .iter()
            .position(|entry| entry.message_id.as_deref() == Some(message_id))
        {
            if let Some(input) = self.chat[index].input.take() {
                self.set_input(input);
                self.reset_history_navigation();
            }
            self.chat.truncate(index);
        }
        self.append_chat(ChatEntry {
            format: ChatFormat::Success,
            ..ChatEntry::notice(notice)
        });
    }
    pub(super) async fn refresh_completions(&mut self, client: &LocalControlClient) {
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

    pub(super) fn matching_arguments(&self) -> Vec<&CompletionValue> {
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

    pub(super) fn move_argument(&mut self, forward: bool) -> bool {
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

    pub(super) fn complete_argument(&mut self) -> bool {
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
    pub(super) fn accept_selected_suggestion(&mut self) -> bool {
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

    pub(super) fn picking_model(&self) -> bool {
        self.tab == Tab::Chat
            && !self.busy
            && self.input.is_empty()
            && !self.model_choices.is_empty()
    }
    pub(super) const fn history_navigation_active(&self) -> bool {
        self.history_index.is_some()
    }

    pub(super) fn record_input(&mut self, input: &str) {
        if self.input_history.last().is_none_or(|last| last != input) {
            if self.input_history.len() == MAX_INPUT_HISTORY {
                self.input_history.remove(0);
            }
            self.input_history.push(input.to_owned());
        }
        self.reset_history_navigation();
    }

    pub(super) fn recall_previous_input(&mut self) {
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
        self.set_input(self.input_history[index].clone());
        self.retry_operation_id = None;
        self.command_hint_index = 0;
    }

    pub(super) fn recall_next_input(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index + 1 < self.input_history.len() {
            let next = index + 1;
            self.history_index = Some(next);
            self.set_input(self.input_history[next].clone());
        } else {
            self.history_index = None;
            let draft = std::mem::take(&mut self.history_draft);
            self.set_input(draft);
        }
        self.retry_operation_id = None;
        self.command_hint_index = 0;
    }

    /// Scrolls the chat by `delta` rows: negative toward older messages, positive back toward
    /// the newest. Drawing keeps it within the conversation.
    pub(super) fn scroll_chat(&mut self, delta: isize) {
        self.chat_scroll = if delta < 0 {
            self.chat_scroll.saturating_add(delta.unsigned_abs())
        } else {
            self.chat_scroll.saturating_sub(delta.unsigned_abs())
        };
    }

    /// Rows a Page Up or Page Down moves the chat: a screenful, keeping two rows of context.
    pub(super) fn chat_page_rows(&self) -> isize {
        isize::try_from(self.chat_page.saturating_sub(2).max(1)).unwrap_or(1)
    }

    /// Replaces the composer's text, with the cursor at its end.
    pub(super) fn set_input(&mut self, input: String) {
        self.input = input;
        self.cursor_back = 0;
    }

    /// Changes the composer's text at the cursor. An edit ends history browsing and a pending
    /// retry, and starts the command hints over.
    pub(super) fn edit_input(&mut self, edit: impl FnOnce(&mut String, &mut usize)) {
        edit(&mut self.input, &mut self.cursor_back);
        self.retry_operation_id = None;
        self.command_hint_index = 0;
        self.reset_history_navigation();
    }

    /// Moves the composer's cursor without changing the text.
    pub(super) fn move_cursor(&mut self, motion: impl FnOnce(&str, &mut usize)) {
        motion(&self.input, &mut self.cursor_back);
    }

    /// Moves the cursor a line up or down in a message of several lines. `false` when there is
    /// no line that way, so Up and Down can recall history instead.
    pub(super) fn move_cursor_vertically(&mut self, down: bool) -> bool {
        composer::is_multiline(&self.input)
            && composer::vertical(&self.input, &mut self.cursor_back, down)
    }

    pub(super) fn reset_history_navigation(&mut self) {
        self.history_index = None;
        self.history_draft.clear();
    }

    pub(super) fn command_hints_active(&self) -> bool {
        command_hints(&self.input).is_some()
    }

    pub(super) fn select_previous_command_hint(&mut self) {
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

    pub(super) fn select_next_command_hint(&mut self) {
        let Some(hints) = command_hints(&self.input) else {
            self.command_hint_index = 0;
            return;
        };
        self.command_hint_index = (self.command_hint_index + 1) % hints.specs.len();
    }

    pub(super) fn complete_command_hint(&mut self) -> bool {
        let Some(hints) = command_hints(&self.input) else {
            return false;
        };
        if hints.argument_mode {
            return true;
        }
        let spec = hints.specs[self
            .command_hint_index
            .min(hints.specs.len().saturating_sub(1))];
        let mut completed = format!("/{}", spec.name);
        if opens_group(spec) || spec.usage.contains(' ') {
            completed.push(' ');
        }
        self.set_input(completed);
        self.retry_operation_id = None;
        self.command_hint_index = 0;
        self.reset_history_navigation();
        true
    }

    pub(super) fn content(&self) -> String {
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

    pub(super) fn start_command(
        &mut self,
        client: &LocalControlClient,
        input: String,
        operation_id: String,
        destination: Tab,
    ) {
        self.busy = true;
        if destination == Tab::Chat
            && self.panel.is_none()
            && let Some(view) = panel::view_for(&input)
        {
            self.panel = Some(panel::Panel::loading(view));
        }
        self.activity = Some(Activity {
            started: std::time::Instant::now(),
            verb: motion::verb(&operation_id),
        });
        let chat_turn = destination == Tab::Chat && !input.trim_start().starts_with('/');
        let mut watcher = None;
        if chat_turn {
            self.tab = Tab::Chat;
            self.scroll = 0;
            self.show_chat_turn(
                input.clone(),
                &operation_id,
                "Waiting for reply…".into(),
                ChatFormat::Pending,
            );
            let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
            self.live = Some(LiveReply::new(receiver));
            watcher = Some(sender);
        }
        let command_client = client.clone();
        self.pending = Some(tokio::spawn(async move {
            // Without the progress stream the reply still arrives whole, so a failure to watch
            // only loses the live view.
            let watching = match watcher {
                Some(sender) => command_client.watch_turn(&operation_id, sender).await.ok(),
                None => None,
            };
            let response = command_client
                .execute_with_operation_id(input.clone(), operation_id.clone())
                .await;
            if let Some(watching) = watching {
                watching.abort();
            }
            (input, operation_id, destination, response)
        }));
    }

    pub(super) fn selected_action(&self) -> Option<&RoutineActionControlItem> {
        self.actions.get(self.selected_action)
    }

    pub(super) fn selected_today(&self) -> Option<&TodayControlItem> {
        self.today_items.get(self.selected_today)
    }

    pub(super) fn select_previous_today(&mut self) {
        let previous = self.selected_today;
        self.selected_today = self.selected_today.saturating_sub(1);
        if self.selected_today != previous {
            self.today_notice = None;
        }
        self.align_today_scroll();
    }

    pub(super) fn select_next_today(&mut self) {
        let previous = self.selected_today;
        if self.selected_today + 1 < self.today_items.len() {
            self.selected_today += 1;
        }
        if self.selected_today != previous {
            self.today_notice = None;
        }
        self.align_today_scroll();
    }

    pub(super) fn replace_today_items(&mut self, items: Vec<TodayControlItem>) {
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

    pub(super) fn align_today_scroll(&mut self) {
        self.scroll = u16::try_from(self.selected_today.saturating_mul(2)).unwrap_or(u16::MAX);
    }

    pub(super) fn select_previous_action(&mut self) {
        self.selected_action = self.selected_action.saturating_sub(1);
        self.align_action_scroll();
    }

    pub(super) fn select_next_action(&mut self) {
        if self.selected_action + 1 < self.actions.len() {
            self.selected_action += 1;
        }
        self.align_action_scroll();
    }

    pub(super) fn replace_actions(&mut self, actions: Vec<RoutineActionControlItem>) {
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

    pub(super) fn align_action_scroll(&mut self) {
        self.scroll = u16::try_from(self.selected_action.saturating_mul(4)).unwrap_or(u16::MAX);
    }

    pub(super) fn selected_routine(&self) -> Option<&RoutineDashboardControlItem> {
        self.routines.get(self.selected_routine)
    }

    pub(super) fn select_previous_routine(&mut self) {
        let previous = self.selected_routine;
        self.selected_routine = self.selected_routine.saturating_sub(1);
        if self.selected_routine != previous {
            self.routine_notice = None;
        }
        self.align_routine_scroll();
    }

    pub(super) fn select_next_routine(&mut self) {
        let previous = self.selected_routine;
        if self.selected_routine + 1 < self.routines.len() {
            self.selected_routine += 1;
        }
        if self.selected_routine != previous {
            self.routine_notice = None;
        }
        self.align_routine_scroll();
    }

    pub(super) fn replace_routines(&mut self, routines: Vec<RoutineDashboardControlItem>) {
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

    pub(super) fn align_routine_scroll(&mut self) {
        self.scroll = u16::try_from(self.selected_routine.saturating_mul(4)).unwrap_or(u16::MAX);
    }

    pub(super) fn cancel_pending(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
        self.busy = false;
        self.activity = None;
        self.live = None;
    }

    /// Moves animations on by one frame: the live reply takes in what has streamed so far.
    pub(super) fn advance_frame(&mut self) {
        let Some(live) = &mut self.live else { return };
        live.advance();
        if live.is_empty() {
            return;
        }
        let markdown = live.markdown();
        if let Some(entry) = self
            .chat
            .iter_mut()
            .rev()
            .find(|entry| {
                entry.format == ChatFormat::Pending || entry.format == ChatFormat::Markdown
            })
            .filter(|entry| entry.operation_id.is_some())
            && entry.response != markdown
        {
            entry.response = markdown;
            entry.format = ChatFormat::Markdown;
        }
    }

    /// Whether anything on screen moves, so the loop redraws at the frame rate.
    /// How long the approval now on screen has been there, starting the clock for a new one.
    pub(super) fn approval_age(&mut self) -> std::time::Duration {
        let id = self.active_approval().map(|approval| approval.id.clone());
        match (&self.approval_seen, id) {
            (Some((seen, at)), Some(id)) if *seen == id => at.elapsed(),
            (_, Some(id)) => {
                self.approval_seen = Some((id, std::time::Instant::now()));
                std::time::Duration::ZERO
            }
            (_, None) => {
                self.approval_seen = None;
                std::time::Duration::ZERO
            }
        }
    }

    pub(super) fn animating(&self) -> bool {
        self.activity.is_some()
            || self
                .approval_seen
                .as_ref()
                .is_some_and(|(_, seen)| seen.elapsed() < motion::PULSE_LENGTH)
            || self
                .tab_slide
                .is_some_and(|(_, started)| started.elapsed() < motion::TAB_SLIDE)
            || self.completions.pending.is_some()
            || self
                .live
                .as_ref()
                .is_some_and(|live| !live.reveal.caught_up())
    }

    /// A paste arrives as one piece of text. The composer is a single line, so line breaks
    /// become spaces; the private-key prompt keeps only the first line.
    pub(super) fn paste(&mut self, text: &str) {
        if let Some(panel) = &mut self.panel {
            if let Some(field) = &mut panel.field {
                field.push_str(&text.split_whitespace().collect::<Vec<_>>().join(" "));
            }
            return;
        }
        if let Some(prompt) = &mut self.provider_prompt {
            prompt
                .key
                .push_str(text.lines().next().unwrap_or_default().trim());
        } else if self.active_approval().is_none() {
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            self.edit_input(|input, back| composer::insert(input, back, &text));
        }
    }
}
