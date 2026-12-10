use super::*;

/// Hit rectangles are rebuilt with each frame, including after wrapping, scrolling and resizing.
pub(super) type Hit = (Rect, Click);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Click {
    Switcher,
    Workspace(Tab),
    Docs,
    Models,
    PanelRow(usize),
    PanelActivate,
    PanelBack,
    Content,
    /// The conversation on the chat screen.
    Transcript,
    JumpToBottom,
    Dashboard(usize),
    Model(usize),
    Argument(usize),
    Command(usize),
    Approval(usize),
    Confirm,
    Action(KeyCode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MessageAction {
    Retry,
    Revert,
}

pub(super) fn button(
    frame: &mut ratatui::Frame<'_>,
    remaining: &mut Rect,
    label: &str,
    click: Click,
    style: Style,
    hits: &mut Vec<Hit>,
) {
    let width = Line::from(label).width() as u16;
    if remaining.height == 0 || remaining.width < width {
        return;
    }
    let area = Rect::new(remaining.x, remaining.y, width, 1);
    frame.render_widget(Paragraph::new(label).style(style), area);
    hits.push((area, click));
    let used = (width + 1).min(remaining.width);
    remaining.x += used;
    remaining.width -= used;
}

/// Where each tab's label sits in a strip starting at `x`: (tab, start, width). Tabs that
/// don't fit are left off.
pub(super) fn tab_positions(x: u16, width: u16) -> Vec<(Tab, u16, u16)> {
    let mut positions = Vec::new();
    let mut tab = Tab::Chat;
    let mut start = x;
    loop {
        let label = u16::try_from(tab.title().len()).unwrap_or(u16::MAX) + 2;
        if start + label > x + width {
            break;
        }
        positions.push((tab, start, label));
        start += label + 1;
        tab = tab.next();
        if tab == Tab::Chat {
            break;
        }
    }
    positions
}

/// The row of tab names under the header. Each can be clicked; the current one is bold.
pub(super) fn tab_strip(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    state: &mut WorkspaceState,
    hits: &mut Vec<Hit>,
) {
    if state.tab != state.drawn_tab {
        state.tab_slide = Some((state.drawn_tab, std::time::Instant::now()));
        state.drawn_tab = state.tab;
    }
    for (tab, start, width) in tab_positions(area.x, area.width) {
        let style = if tab == state.tab {
            theme::fg(Role::Accent).add_modifier(Modifier::BOLD)
        } else {
            theme::muted()
        };
        let rect = Rect::new(start, area.y, width, 1);
        frame.render_widget(
            Paragraph::new(format!(" {} ", tab.title())).style(style),
            rect,
        );
        hits.push((rect, Click::Workspace(tab)));
    }
}

/// The accent underline under the current tab, drawn over the top border of `area`. After a
/// switch it slides from the old tab with an ease-out.
pub(super) fn tab_underline(frame: &mut ratatui::Frame<'_>, area: Rect, state: &WorkspaceState) {
    let positions = tab_positions(area.x, area.width);
    let place = |tab: Tab| {
        positions
            .iter()
            .find(|(candidate, ..)| *candidate == tab)
            .map(|&(_, start, width)| (start, width))
    };
    let Some(target) = place(state.tab) else {
        return;
    };
    let (start, width) = match state.tab_slide {
        Some((from, started)) => match place(from) {
            Some(from) => motion::slide(
                from,
                target,
                motion::ease_out(motion::progress(started.elapsed(), motion::TAB_SLIDE)),
            ),
            None => target,
        },
        None => target,
    };
    let buffer = frame.buffer_mut();
    for x in start..(start + width).min(area.right()) {
        if let Some(cell) = buffer.cell_mut((x, area.y)) {
            cell.set_symbol("━").set_fg(Role::Accent.color());
        }
    }
}

/// "Juno / Chat ▾" (or "Assistant / …" before the companion has a name); just the tab when
/// the terminal is narrow.
fn header_title(name: Option<&str>, tab: &str, width: u16) -> String {
    if width >= 50 {
        format!("{} / {tab} ▾", name.unwrap_or("Assistant"))
    } else {
        format!("{tab} ▾")
    }
}

pub(super) fn header(
    frame: &mut ratatui::Frame<'_>,
    mut area: Rect,
    state: &WorkspaceState,
    hits: &mut Vec<Hit>,
) {
    let title = header_title(
        state.status.companion_name.as_deref(),
        state.tab.title(),
        area.width,
    );
    button(
        frame,
        &mut area,
        &title,
        Click::Switcher,
        theme::selected(theme::control(), state.workspace_menu.is_some()),
        hits,
    );
    let approvals = state
        .approval_count
        .map_or_else(|| "Approvals".into(), |n| format!("Approvals ({n})"));
    let right_width = (approvals.len() + 13) as u16;
    if area.width >= right_width {
        let mut right = Rect::new(area.right() - right_width, area.y, right_width, area.height);
        area.width -= right_width;
        button(
            frame,
            &mut right,
            &approvals,
            Click::Workspace(Tab::Approvals),
            if state.approval_count.unwrap_or_default() > 0 {
                theme::attention()
            } else {
                Style::default()
            },
            hits,
        );
        button(
            frame,
            &mut right,
            "Docs",
            Click::Docs,
            theme::control(),
            hits,
        );
        button(
            frame,
            &mut right,
            "Models",
            Click::Models,
            theme::control(),
            hits,
        );
    }
    if state.workspace_menu.is_some() || state.pending.is_some() {
        return;
    }
    let actions: &[(&str, KeyCode)] = match state.tab {
        Tab::Actions
            if state
                .selected_action()
                .is_some_and(|a| a.status == "pending_decision") =>
        {
            &[("Approve", KeyCode::F(6)), ("Reject", KeyCode::F(7))]
        }
        Tab::Routines if state.selected_routine().is_some() => &[
            ("History", KeyCode::Enter),
            ("Run", KeyCode::F(6)),
            ("Pause", KeyCode::F(7)),
            ("Resume", KeyCode::F(8)),
        ],
        Tab::Today => match state.selected_today().map(|i| i.kind.as_str()) {
            Some("todo") => &[("Details", KeyCode::Enter), ("Complete", KeyCode::F(6))],
            Some("reminder") => &[("Cancel", KeyCode::F(6)), ("Snooze", KeyCode::F(7))],
            Some("approval") => {
                button(
                    frame,
                    &mut area,
                    "Review",
                    Click::Workspace(Tab::Approvals),
                    theme::attention(),
                    hits,
                );
                &[]
            }
            Some("routine_action") => {
                button(
                    frame,
                    &mut area,
                    "Actions",
                    Click::Workspace(Tab::Actions),
                    theme::control(),
                    hits,
                );
                &[]
            }
            Some("routine" | "project" | "completed_todo") => &[("Details", KeyCode::Enter)],
            _ => &[],
        },
        _ => &[],
    };
    for &(label, key) in actions {
        let style = match (state.tab, key) {
            (Tab::Actions, KeyCode::F(7)) => theme::danger(),
            (Tab::Today, KeyCode::F(6))
                if state.selected_today().is_some_and(|i| i.kind == "reminder") =>
            {
                theme::danger()
            }
            _ => theme::control(),
        };
        button(frame, &mut area, label, Click::Action(key), style, hits);
    }
}

pub(super) fn approval_buttons(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    selected: usize,
    hits: &mut Vec<Hit>,
) {
    let block = Block::default().borders(Borders::TOP);
    let row = block.inner(area);
    frame.render_widget(block, area);
    approval_controls(frame, row, selected, hits);
}

pub(super) fn approval_controls(
    frame: &mut ratatui::Frame<'_>,
    mut row: Rect,
    selected: usize,
    hits: &mut Vec<Hit>,
) -> Rect {
    let labels = if row.width >= 34 {
        ["l Later", "a Approve", "r Reject"]
    } else if row.width >= 28 {
        ["Later", "Approve", "Reject"]
    } else {
        ["l", "a", "r"]
    };
    for (index, label) in labels.iter().enumerate() {
        button(
            frame,
            &mut row,
            label,
            Click::Approval(index),
            theme::selected(
                if index == 2 {
                    theme::danger()
                } else {
                    theme::control()
                },
                selected == index,
            ),
            hits,
        );
    }
    button(
        frame,
        &mut row,
        "Confirm",
        Click::Confirm,
        if selected == 2 {
            theme::danger()
        } else {
            theme::control()
        },
        hits,
    );
    row
}

pub(super) fn choice_rows<'a>(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    labels: impl Iterator<Item = &'a str>,
    selected: usize,
    target: impl Fn(usize) -> Click,
    hits: &mut Vec<Hit>,
) {
    let height = usize::from(area.height);
    let first = (selected + 1).saturating_sub(height);
    for (row, (i, label)) in labels.enumerate().skip(first).take(height).enumerate() {
        let rect = Rect::new(area.x, area.y + row as u16, area.width, 1);
        frame.render_widget(
            Paragraph::new(label).style(theme::selected(
                if i == selected {
                    theme::control()
                } else {
                    Style::default()
                },
                i == selected,
            )),
            rect,
        );
        hits.push((rect, target(i)));
    }
}

pub(super) fn workspace_list(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    selected: Tab,
    hits: &mut Vec<Hit>,
) {
    let block = Block::default().borders(Borders::TOP).title("Workspaces");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let tabs = std::iter::successors(Some(Tab::Chat), |tab| Some(tab.next()))
        .take(TABS.len())
        .collect::<Vec<_>>();
    choice_rows(
        frame,
        inner,
        tabs.iter().map(|t| t.title()),
        selected.index(),
        |i| Click::Workspace(tabs[i]),
        hits,
    );
}

pub(super) fn dashboard_rows(dashboard: &Dashboard, area: Rect, scroll: u16, hits: &mut Vec<Hit>) {
    let mut start = 0usize;
    let top = usize::from(scroll);
    let bottom = top + usize::from(area.height);
    for (text, item) in &dashboard.sections {
        let end = start
            + Paragraph::new(dashboard.section_lines(text, *item))
                .wrap(Wrap { trim: false })
                .line_count(area.width);
        if let Some(index) = item {
            let visible = start.max(top)..end.min(bottom);
            if !visible.is_empty() {
                hits.push((
                    Rect::new(
                        area.x,
                        area.y + (visible.start - top) as u16,
                        area.width,
                        visible.len() as u16,
                    ),
                    Click::Dashboard(*index),
                ));
            }
        }
        if end >= bottom {
            break;
        }
        start = end;
    }
}

pub(super) async fn open_tab(client: &LocalControlClient, state: &mut WorkspaceState, tab: Tab) {
    state.workspace_menu = None;
    state.tab = tab;
    state.scroll = 0;
    refresh_current(client, state).await;
}

pub(super) async fn handle_mouse(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    mouse: MouseEvent,
) -> Result<(), TuiError> {
    if state.provider_prompt.is_some() {
        return Ok(());
    }
    let target = state
        .hits
        .iter()
        .rev()
        .find(|(area, _)| area.contains((mouse.column, mouse.row).into()))
        .map(|(_, target)| *target);
    if state.panel.is_some() {
        match mouse.kind {
            MouseEventKind::ScrollUp => panel::key(client, state, KeyCode::Up),
            MouseEventKind::ScrollDown => panel::key(client, state, KeyCode::Down),
            MouseEventKind::Down(MouseButton::Left) => match target {
                Some(Click::PanelBack) => panel::key(client, state, KeyCode::Esc),
                Some(Click::PanelActivate) => panel::key(client, state, KeyCode::Enter),
                Some(Click::PanelRow(i)) if state.pending.is_none() => {
                    let panel = state.panel.as_mut().unwrap();
                    panel.select(i);
                    if panel.is_docs() {
                        panel::key(client, state, KeyCode::Enter);
                    }
                }
                _ => {}
            },
            _ => {}
        }
        return Ok(());
    }
    if matches!(
        mouse.kind,
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
    ) {
        let down = mouse.kind == MouseEventKind::ScrollDown;
        match target {
            Some(Click::Workspace(_)) if state.workspace_menu.is_some() => {
                state.workspace_menu = state
                    .workspace_menu
                    .map(|tab| if down { tab.next() } else { tab.previous() });
            }
            Some(Click::Argument(_)) => {
                state.move_argument(down);
            }
            Some(Click::Command(_)) => {
                if down {
                    state.select_next_command_hint()
                } else {
                    state.select_previous_command_hint()
                }
            }
            Some(Click::Model(_)) => {
                state.model_index = if down {
                    (state.model_index + 1).min(state.model_choices.len() - 1)
                } else {
                    state.model_index.saturating_sub(1)
                }
            }
            Some(Click::Transcript) => state.scroll_chat(if down {
                crate::terminal::tui::chat_view::WHEEL_ROWS
            } else {
                -crate::terminal::tui::chat_view::WHEEL_ROWS
            }),
            Some(Click::Content | Click::Dashboard(_)) => {
                scroll_view(state, if down { 3 } else { -3 })
            }
            _ => {}
        }
        return Ok(());
    }
    if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
        return Ok(());
    }
    if state.active_approval().is_some()
        && !matches!(target, Some(Click::Approval(_) | Click::Confirm))
    {
        return Ok(());
    }
    let key = match target {
        Some(Click::JumpToBottom) => {
            state.chat_scroll = 0;
            None
        }
        Some(Click::Switcher) => {
            state.workspace_menu = if state.workspace_menu.is_some() {
                None
            } else {
                Some(state.tab)
            };
            None
        }
        Some(Click::Workspace(tab)) => {
            open_tab(client, state, tab).await;
            None
        }
        Some(Click::Docs | Click::Models) if state.pending.is_none() => {
            state.workspace_menu = None;
            state.start_command(
                client,
                if target == Some(Click::Docs) {
                    "/docs"
                } else {
                    "/model"
                }
                .into(),
                uuid::Uuid::new_v4().to_string(),
                Tab::Chat,
            );
            None
        }
        Some(Click::Dashboard(i)) => {
            match state.tab {
                Tab::Today => state.selected_today = i,
                Tab::Actions => state.selected_action = i,
                Tab::Routines => state.selected_routine = i,
                _ => {}
            }
            None
        }
        Some(Click::Argument(i)) => {
            state.command_hint_index = i;
            state.complete_argument();
            None
        }
        Some(Click::Command(i)) => {
            state.command_hint_index = i;
            state.complete_command_hint();
            None
        }
        Some(Click::Model(i)) => {
            state.model_index = i;
            Some(KeyCode::Enter)
        }
        Some(Click::Approval(i)) => {
            state.approval_selection = i;
            None
        }
        Some(Click::Confirm) => Some(KeyCode::Enter),
        Some(Click::Action(KeyCode::Enter)) => {
            if state.tab == Tab::Today {
                start_today_operation(client, state, TodayOperation::Open);
            } else if state.tab == Tab::Routines {
                start_routine_operation(client, state, RoutineOperation::History);
            }
            None
        }
        Some(Click::Action(key)) => Some(key),
        _ => {
            state.workspace_menu = None;
            None
        }
    };
    if let Some(code) = key {
        handle_key(client, state, KeyEvent::new(code, KeyModifiers::NONE)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;

    #[test]
    fn the_header_uses_the_companions_name_once_it_has_one() {
        assert_eq!(header_title(Some("Juno"), "Chat", 80), "Juno / Chat ▾");
        assert_eq!(header_title(None, "Chat", 80), "Assistant / Chat ▾");
        assert_eq!(header_title(Some("Juno"), "Chat", 40), "Chat ▾");
    }

    async fn click(state: &mut WorkspaceState, target: Click, width: u16, height: u16) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, state)).unwrap();
        let rect = state
            .hits
            .iter()
            .find(|(_, hit)| *hit == target)
            .expect("target is visible")
            .0;
        let client =
            LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
        handle_mouse(
            &client,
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
    async fn switcher_and_suggestions_respect_the_visible_rows_and_preserve_drafts() {
        let mut state = WorkspaceState::default();
        state.input = "/model d".into();
        click(&mut state, Click::Switcher, 60, 18).await;
        assert_eq!(state.workspace_menu, Some(Tab::Chat));
        click(&mut state, Click::Workspace(Tab::Chat), 38, 12).await;
        assert_eq!(state.input, "/model d");
        click(&mut state, Click::Command(1), 38, 12).await;
        assert_eq!(state.input, "/model disable ");
        state.input.clear();
        state.model_choices = (0..10)
            .map(|i| (format!("model {i}"), format!("/model set m{i}")))
            .collect();
        state.model_index = 8;
        click(&mut state, Click::Model(7), 50, 12).await;
        assert_eq!(state.input, "/model set m7");
        assert!(state.pending.is_none());
    }

    #[tokio::test]
    async fn selecting_an_approval_by_mouse_does_not_confirm_it() {
        let mut state = WorkspaceState::default();
        state.queue_approvals(&[crate::terminal::control::ControlApproval {
            id: "pending".into(),
            text: "Review this".into(),
        }]);
        click(&mut state, Click::Approval(1), 50, 12).await;
        assert_eq!(state.approval_selection, 1);
        assert!(state.pending.is_none());
        assert!(state.active_approval().is_some());
        click(&mut state, Click::Confirm, 50, 12).await;
        assert!(state.pending.is_some());
        assert!(state.approval_queue.is_empty());
    }

    #[tokio::test]
    async fn chat_approval_clicks_follow_visible_labels_after_resizing() {
        let client =
            LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
        for width in [64, 30] {
            let mut state = WorkspaceState::default();
            state.queue_approvals(&[crate::terminal::control::ControlApproval {
                id: "pending".into(),
                text: "Review the proposed change before deciding on this request".into(),
            }]);
            for (label, selection) in [
                ("deciding", 0),
                ("Reject", 2),
                ("Later", 0),
                ("Approve", 1),
                ("Confirm", 1),
            ] {
                let buffer = super::super::chat_view::draw_chat_for_test(&mut state, width, 20);
                let (column, row) = buffer
                    .content
                    .chunks(usize::from(width))
                    .enumerate()
                    .find_map(|(y, row)| {
                        let line = row.iter().map(|cell| cell.symbol()).collect::<String>();
                        line.find(label)
                            .map(|offset| (line[..offset].chars().count() as u16, y as u16))
                    })
                    .expect("label should be visible");
                handle_mouse(
                    &client,
                    &mut state,
                    MouseEvent {
                        kind: MouseEventKind::Down(MouseButton::Left),
                        column,
                        row,
                        modifiers: KeyModifiers::NONE,
                    },
                )
                .await
                .unwrap();
                if label == "Confirm" {
                    assert!(state.pending.is_some());
                    assert!(state.approval_queue.is_empty());
                } else {
                    assert_eq!(state.approval_selection, selection);
                    assert!(state.active_approval().is_some());
                    assert!(state.pending.is_none());
                }
            }
        }
    }

    #[tokio::test]
    async fn chat_approval_shortcuts_only_select_until_enter() {
        let client =
            LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap();
        let mut state = WorkspaceState::default();
        state.queue_approvals(&[crate::terminal::control::ControlApproval {
            id: "pending".into(),
            text: "Review".into(),
        }]);
        for (key, index) in [('a', 1), ('r', 2), ('l', 0), ('a', 1)] {
            handle_key(
                &client,
                &mut state,
                KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE),
            )
            .await
            .unwrap();
            assert_eq!(state.approval_selection, index);
            assert!(state.active_approval().is_some());
            assert!(state.pending.is_none());
        }
        handle_key(
            &client,
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        )
        .await
        .unwrap();
        assert!(state.pending.is_some());
        assert!(state.approval_queue.is_empty());
    }

    #[test]
    fn theme_roles_colour_the_workspace_and_plain_text_keeps_the_terminal_colours() {
        let cell_for = |buffer: &ratatui::buffer::Buffer, needle: &str| {
            let width = usize::from(buffer.area.width);
            for row in buffer.content.chunks(width) {
                let line = row.iter().map(|cell| cell.symbol()).collect::<String>();
                if let Some(i) = line.find(needle) {
                    return row[line[..i].chars().count()].clone();
                }
            }
            panic!("missing text: {needle}");
        };
        let mut state = WorkspaceState::default();
        state.tab = Tab::Todos;
        state.approval_count = Some(1);
        let mut terminal = Terminal::new(TestBackend::new(70, 16)).unwrap();
        terminal.draw(|frame| draw(frame, &mut state)).unwrap();
        let workspace = terminal.backend().buffer().clone();
        assert_eq!(cell_for(&workspace, "Docs").fg, Role::Control.color());
        assert_eq!(
            cell_for(&workspace, "Approvals (1)").fg,
            Role::Warning.color()
        );

        let mut state = WorkspaceState::default();
        state.show_chat_turn(
            "question".into(),
            "op",
            "Waiting for reply…".into(),
            ChatFormat::Pending,
        );
        state.append_chat(ChatEntry::response(
            "other".into(),
            "Error: unavailable".into(),
            ChatFormat::Error,
        ));
        state.append_chat(ChatEntry {
            format: ChatFormat::Success,
            ..ChatEntry::notice("Key saved")
        });
        let chat = super::super::chat_view::draw_chat_for_test(&mut state, 70, 30);
        assert_eq!(cell_for(&chat, "› question").fg, Role::Accent.color());
        assert_eq!(cell_for(&chat, "question").fg, Color::Reset);
        assert_eq!(cell_for(&chat, "question").bg, Role::UserBand.color());
        assert_eq!(cell_for(&chat, "Waiting for reply").fg, Role::Muted.color());
        assert_eq!(
            cell_for(&chat, "Error: unavailable").fg,
            Role::Danger.color()
        );
        assert_eq!(cell_for(&chat, "Key saved").fg, Role::Success.color());

        let mut state = WorkspaceState::default();
        state.tab = Tab::Todos;
        state.queue_approvals(&[crate::terminal::control::ControlApproval {
            id: "test".into(),
            text: "Review".into(),
        }]);
        state.approval_selection = 2;
        terminal.draw(|frame| draw(frame, &mut state)).unwrap();
        let prompt = terminal.backend().buffer().clone();
        assert_eq!(
            cell_for(&prompt, "Approval requested").fg,
            Role::Warning.color()
        );
        let reject = cell_for(&prompt, "Reject");
        assert_eq!(reject.fg, Role::Danger.color());
        assert_eq!(reject.bg, Role::SubtleBackground.color());
    }

    #[test]
    fn dashboard_hit_regions_follow_wrapped_rows_and_exclude_the_separator() {
        let mut dashboard = Dashboard::default();
        dashboard.section("12345 67890".into(), Some(0));
        dashboard.section("other".into(), Some(1));
        let mut hits = Vec::new();
        dashboard_rows(&dashboard, Rect::new(1, 2, 7, 3), 1, &mut hits);
        assert_eq!(
            hits,
            vec![
                (Rect::new(1, 2, 7, 1), Click::Dashboard(0)),
                (Rect::new(1, 4, 7, 1), Click::Dashboard(1))
            ]
        );
    }

    #[test]
    fn the_selected_dashboard_item_sits_on_a_highlight_behind_a_bar() {
        let mut dashboard = Dashboard::default();
        dashboard.section("Heading".into(), None);
        dashboard.section("first".into(), Some(0));
        dashboard.section("second\ndetail".into(), Some(1));
        dashboard.selected = Some(1);
        let lines = dashboard.lines();
        let text = |line: &Line<'_>| -> String {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        };
        assert_eq!(
            lines.iter().map(text).collect::<Vec<_>>(),
            ["Heading", "", "  first", "", "▌ second", "▌ detail"]
        );
        assert_eq!(lines[4].style.bg, Some(Role::SubtleBackground.color()));
        assert_eq!(lines[2].style.bg, None);
        assert_eq!(dashboard.selected_text(), Some("second\ndetail"));
    }

    #[test]
    fn the_tab_underline_slides_from_the_old_tab_to_the_new_one() {
        let positions = tab_positions(0, 20);
        assert_eq!(positions, [(Tab::Chat, 0, 6), (Tab::Today, 7, 7)]);

        let underline = |state: &mut WorkspaceState| {
            let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
            terminal.draw(|frame| draw(frame, state)).unwrap();
            let buffer = terminal.backend().buffer().clone();
            (0..100)
                .filter(|&x| buffer[(x, 2)].symbol() == "━")
                .collect::<Vec<u16>>()
        };
        let place = |tab: Tab| {
            tab_positions(0, 100)
                .into_iter()
                .find(|(candidate, ..)| *candidate == tab)
                .map(|(_, start, width)| (start..start + width).collect::<Vec<u16>>())
                .unwrap()
        };
        let mut state = WorkspaceState::default();
        state.tab = Tab::Today;
        state.drawn_tab = Tab::Today;
        assert_eq!(underline(&mut state), place(Tab::Today));

        state.tab = Tab::Memory;
        assert_eq!(
            underline(&mut state),
            place(Tab::Today),
            "the switch starts where the old tab was"
        );
        assert_eq!(state.tab_slide.map(|(from, _)| from), Some(Tab::Today));
        assert!(state.animating());

        state.tab_slide = Some((Tab::Today, std::time::Instant::now() - motion::TAB_SLIDE));
        assert_eq!(underline(&mut state), place(Tab::Memory));
        assert!(!state.animating());
    }
}
