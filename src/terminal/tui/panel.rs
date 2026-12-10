use super::*;
use crate::command::{Command, ParsedInput, outcome::TerminalView, parse};
use crate::model::commands::ModelCommand;

pub(super) fn view_for(input: &str) -> Option<TerminalView> {
    match parse(input) {
        ParsedInput::Command(Command::Docs { .. }) => Some(TerminalView::Docs),
        ParsedInput::Command(Command::Model(ModelCommand::List | ModelCommand::Browse { .. })) => {
            Some(TerminalView::Models)
        }
        _ => None,
    }
}

pub(super) struct Panel {
    view: TerminalView,
    pub(super) message: String,
    choices: Vec<(String, String)>,
    selected: usize,
    scroll: u16,
    pub(super) field: Option<String>,
    /// An applied model change must finish before leaving the panel.
    applying: bool,
    docs_topic: bool,
}

impl Panel {
    pub(super) fn loading(view: TerminalView) -> Self {
        Self {
            view,
            message: String::new(),
            choices: vec![],
            selected: 0,
            scroll: 0,
            field: None,
            applying: false,
            docs_topic: false,
        }
    }

    pub(super) fn is_docs(&self) -> bool {
        self.view == TerminalView::Docs
    }

    pub(super) fn set_docs_topic(&mut self, input: &str) {
        self.docs_topic = matches!(
            parse(input),
            ParsedInput::Command(Command::Docs { topic: Some(_) })
        );
    }

    pub(super) fn select(&mut self, index: usize) {
        if index != self.selected {
            self.selected = index;
            self.field = None;
        }
        if self.field.is_none() && self.command().is_some_and(|c| c.ends_with(' ')) {
            self.field = Some(String::new());
        }
    }

    fn command(&self) -> Option<&str> {
        self.choices.get(self.selected).map(|(_, c)| c.as_str())
    }

    fn is_model_choice(&self) -> bool {
        self.command()
            .is_some_and(|c| c.starts_with("/model use ") || c.starts_with("/model set "))
    }
}

pub(super) fn receive(
    state: &mut WorkspaceState,
    response: &crate::terminal::control::ExecuteControlResponse,
) -> bool {
    match response.terminal_view {
        TerminalView::Confirmation if response.ok => {
            state.panel = None;
            state.append_chat(ChatEntry {
                format: ChatFormat::Success,
                ..ChatEntry::notice(&response.text)
            });
        }
        view @ (TerminalView::Models | TerminalView::Docs) if response.ok => {
            let mut panel = Panel::loading(view);
            panel.message = response.text.clone();
            panel.choices = response.model_choices.clone();
            panel.select(0);
            state.panel = Some(panel);
        }
        _ if !response.ok && state.panel.is_some() => {
            let panel = state.panel.as_mut().unwrap();
            panel.applying = false;
            panel.message = response.text.clone();
            panel.scroll = 0;
        }
        _ => {
            state.panel = None;
            return false;
        }
    }
    true
}

pub(super) fn key(client: &LocalControlClient, state: &mut WorkspaceState, key: KeyCode) {
    let busy = state.pending.is_some();
    let panel = state.panel.as_mut().expect("active command panel");
    let command = match key {
        KeyCode::Esc if !busy && panel.docs_topic => "/docs".to_owned(),
        KeyCode::Esc if !busy || !panel.applying => {
            state.cancel_pending();
            state.panel = None;
            return;
        }
        _ if busy => return,
        KeyCode::Up | KeyCode::Down if !panel.choices.is_empty() => {
            let index = if key == KeyCode::Down {
                (panel.selected + 1).min(panel.choices.len() - 1)
            } else {
                panel.selected.saturating_sub(1)
            };
            panel.select(index);
            return;
        }
        KeyCode::Up | KeyCode::PageUp | KeyCode::Down | KeyCode::PageDown => {
            let delta = match key {
                KeyCode::Up => -1,
                KeyCode::PageUp => -5,
                KeyCode::Down => 1,
                _ => 5,
            };
            panel.scroll = panel.scroll.saturating_add_signed(delta);
            return;
        }
        KeyCode::Char(c) if panel.field.is_some() => {
            panel.field.as_mut().unwrap().push(c);
            return;
        }
        KeyCode::Backspace if panel.field.is_some() => {
            panel.field.as_mut().unwrap().pop();
            return;
        }
        KeyCode::Enter => {
            let Some(command) = panel.command() else {
                return;
            };
            let command = format!("{}{}", command, panel.field.as_deref().unwrap_or(""));
            panel.applying = panel.is_model_choice() || command.starts_with("/setup ");
            command
        }
        _ => return,
    };
    state.start_command(client, command, uuid::Uuid::new_v4().to_string(), Tab::Chat);
}

pub(super) fn draw(frame: &mut ratatui::Frame<'_>, state: &mut WorkspaceState) -> bool {
    let Some(panel) = state.panel.as_mut() else {
        return false;
    };
    let mut hits = vec![];
    let title = if panel.is_docs() {
        " Docs "
    } else {
        " Models "
    };
    let block = Block::default().borders(Borders::ALL).title(title);
    let area = block.inner(frame.area());
    frame.render_widget(block, frame.area());
    let message = Paragraph::new(panel.message.as_str()).wrap(Wrap { trim: false });
    let lines = u16::try_from(message.line_count(area.width.max(1))).unwrap_or(u16::MAX);
    let has_choices = !panel.choices.is_empty();
    let height = if has_choices {
        lines.min((area.height / 3).max(1))
    } else {
        area.height.saturating_sub(1)
    };
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(height),
            Constraint::Min(0),
            Constraint::Length(u16::from(panel.field.is_some())),
            Constraint::Length(1),
        ])
        .split(area);
    panel.scroll = panel.scroll.min(lines.saturating_sub(areas[0].height));
    frame.render_widget(message.scroll((panel.scroll, 0)), areas[0]);
    let visible = usize::from(areas[1].height);
    let first = (panel.selected + 1).saturating_sub(visible);
    for (offset, (label, _)) in panel.choices.iter().skip(first).take(visible).enumerate() {
        let index = first + offset;
        let row = Rect::new(areas[1].x, areas[1].y + offset as u16, areas[1].width, 1);
        frame.render_widget(
            Paragraph::new(label.as_str())
                .style(theme::selected(theme::control(), index == panel.selected)),
            row,
        );
        hits.push((row, Click::PanelRow(index)));
    }
    if let Some(value) = &panel.field {
        let label = if panel.is_model_choice() {
            "Model options (optional)"
        } else {
            "Search"
        };
        frame.render_widget(Paragraph::new(format!("{label}: {value}")), areas[2]);
    }
    let mut footer = areas[3];
    if !state.busy || !panel.applying {
        workspace_ui::button(
            frame,
            &mut footer,
            "Esc",
            Click::PanelBack,
            theme::control(),
            &mut hits,
        );
    }
    if state.busy {
        frame.render_widget(Paragraph::new("Loading…"), footer);
    } else if has_choices {
        let action = if panel.is_model_choice() {
            "Use model"
        } else {
            "Open"
        };
        workspace_ui::button(
            frame,
            &mut footer,
            action,
            Click::PanelActivate,
            theme::control(),
            &mut hits,
        );
        frame.render_widget(
            Paragraph::new("↑↓ select · Enter applies · PgUp/PgDn read"),
            footer,
        );
    }
    state.hits = hits;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::control::ExecuteControlResponse;

    fn response(
        view: TerminalView,
        text: &str,
        choices: &[(&str, &str)],
    ) -> ExecuteControlResponse {
        ExecuteControlResponse {
            terminal_view: view,
            ok: true,
            status: "success".into(),
            text: text.into(),
            model_choices: choices
                .iter()
                .map(|(l, c)| (l.to_string(), c.to_string()))
                .collect(),
            approvals: vec![],
            message_id: None,
            credential_prompt: None,
            artifact: None,
            mutation_performed: view == TerminalView::Confirmation,
        }
    }

    fn client() -> LocalControlClient {
        LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap()
    }

    async fn click(
        client: &LocalControlClient,
        state: &mut WorkspaceState,
        target: Click,
        width: u16,
    ) {
        chat_view::draw_chat_for_test(state, width, 16);
        let rect = state
            .hits
            .iter()
            .find(|(_, t)| *t == target)
            .expect("visible control")
            .0;
        handle_mouse(
            client,
            state,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: rect.x,
                row: rect.y,
                modifiers: KeyModifiers::NONE,
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dismissing_a_loading_picker_discards_its_task_but_preserves_the_draft() {
        let client = client();
        let mut state = WorkspaceState::default();
        state.set_input("keep this".into());
        state.cursor_back = 2;
        click(&client, &mut state, Click::Models, 80).await;
        assert!(state.pending.is_some());
        state.paste("ignored while loading");
        key(&client, &mut state, KeyCode::Esc);
        finish_pending(&client, &mut state).await.unwrap();
        assert!(state.pending.is_none() && state.panel.is_none() && state.chat.is_empty());
        assert_eq!((&*state.input, state.cursor_back), ("keep this", 2));
    }

    #[tokio::test]
    async fn topic_browsing_keeps_scroll_and_returns_to_index_before_closing() {
        let client = client();
        let mut state = WorkspaceState::default();
        state.chat_scroll = 12;
        state.set_input("/docs".into());
        handle_key(
            &client,
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .unwrap();
        assert!(state.panel.as_ref().unwrap().is_docs());
        state.cancel_pending();
        let index = response(TerminalView::Docs, "Commands", &[("model", "/docs model")]);
        receive(&mut state, &index);
        click(&client, &mut state, Click::PanelRow(0), 25).await;
        assert!(state.pending.is_some());
        state.cancel_pending();
        receive(
            &mut state,
            &response(TerminalView::Docs, "Model usage", &[]),
        );
        state.panel.as_mut().unwrap().set_docs_topic("/docs model");
        key(&client, &mut state, KeyCode::Esc);
        assert!(state.pending.is_some());
        state.cancel_pending();
        receive(&mut state, &index);
        key(&client, &mut state, KeyCode::Esc);
        assert!(state.panel.is_none() && state.chat.is_empty());
        assert_eq!(state.chat_scroll, 12);
    }

    #[tokio::test]
    async fn model_choice_is_explicit_retryable_and_posts_one_confirmation() {
        let mut state = WorkspaceState::default();
        let client = client();
        receive(
            &mut state,
            &response(
                TerminalView::Models,
                "Models",
                &[
                    ("first", "/model set first"),
                    ("second", "/model use source second "),
                ],
            ),
        );
        click(&client, &mut state, Click::PanelRow(1), 24).await;
        assert!(state.pending.is_none() && state.chat.is_empty());
        state.paste("context=8192");
        click(&client, &mut state, Click::PanelActivate, 24).await;
        key(&client, &mut state, KeyCode::Esc);
        assert!(state.panel.is_some() && state.pending.is_some());
        state.cancel_pending();
        let mut failure = response(TerminalView::Chat, "Missing output limit", &[]);
        failure.ok = false;
        receive(&mut state, &failure);
        let panel = state.panel.as_ref().unwrap();
        assert_eq!(panel.selected, 1);
        assert_eq!(panel.field.as_deref(), Some("context=8192"));
        assert!(state.chat.is_empty());
        key(&client, &mut state, KeyCode::Enter);
        assert!(state.pending.is_some());
        state.cancel_pending();
        receive(
            &mut state,
            &response(TerminalView::Confirmation, "Switched to second.", &[]),
        );
        assert!(state.panel.is_none());
        assert_eq!(state.chat.len(), 1);
        assert!(state.chat[0].plain_text().contains("Switched to second."));
    }
}
