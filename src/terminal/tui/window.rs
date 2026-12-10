//! Windows over the chat: a command's result as items to filter, browse and act on.
//!
//! A window is modal. It takes keys and clicks while it is open, and its own commands run beside
//! the chat's, so a reply can keep streaming while a list is browsed. Opening a window from
//! another stacks it; Esc goes back one step at a time.

use super::*;
use crate::command::window::{After, Window, WindowAction};
use crate::terminal::control::{ExecuteControlResponse, LocalControlError};

type Response = Result<ExecuteControlResponse, LocalControlError>;

/// The open windows, newest last, and the command one of them is running.
#[derive(Default)]
pub(super) struct Windows {
    stack: Vec<OpenWindow>,
    task: Option<WindowTask>,
}

struct OpenWindow {
    window: Window,
    filter: String,
    filter_back: usize,
    /// The selected row among those the filter shows.
    selected: usize,
    intro_scroll: u16,
    mode: Mode,
    notice: Option<Notice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Notice {
    Done(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Mode {
    Browse,
    /// Choosing among the selected item's actions.
    Actions {
        selected: usize,
    },
    /// Typing the text an action needs.
    Prompt {
        action: WindowAction,
        text: String,
        back: usize,
    },
    /// Asking before a destructive command runs.
    Confirm {
        action: WindowAction,
        command: String,
    },
}

struct WindowTask {
    handle: tokio::task::JoinHandle<Response>,
    started: std::time::Instant,
    command: String,
    purpose: Purpose,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    Action(After),
    /// Refreshing the window after an action, keeping the filter and the selection.
    Reload,
}

impl OpenWindow {
    fn new(window: Window) -> Self {
        Self {
            window,
            filter: String::new(),
            filter_back: 0,
            selected: 0,
            intro_scroll: 0,
            mode: Mode::Browse,
            notice: None,
        }
    }

    /// The items the filter lets through, as indices into the window's items.
    fn visible(&self) -> Vec<usize> {
        self.window
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches_filter(&item.label, &self.filter))
            .map(|(index, _)| index)
            .collect()
    }

    fn selected_item(&self) -> Option<&crate::command::window::WindowItem> {
        let index = *self.visible().get(self.selected)?;
        self.window.items.get(index)
    }

    fn select(&mut self, selected: usize) {
        let count = self.visible().len();
        self.selected = selected.min(count.saturating_sub(1));
    }

    /// Which of the window's views it is showing.
    fn current_view(&self) -> Option<usize> {
        self.window
            .views
            .iter()
            .position(|(_, command)| command.trim() == self.window.source.trim())
    }
}

/// Whether `label` contains the letters of `filter` in order, ignoring case: "tdy" finds
/// "Today".
pub(super) fn matches_filter(label: &str, filter: &str) -> bool {
    let mut letters = label.chars().flat_map(char::to_lowercase);
    filter
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !c.is_whitespace())
        .all(|wanted| letters.any(|c| c == wanted))
}

impl Windows {
    pub(super) fn is_open(&self) -> bool {
        !self.stack.is_empty()
    }

    /// Opens `window` on its own, closing any others.
    pub(super) fn open(&mut self, window: Window) {
        self.abort();
        self.stack = vec![OpenWindow::new(window)];
    }

    pub(super) fn close(&mut self) {
        self.abort();
        self.stack.clear();
    }

    pub(super) fn busy(&self) -> bool {
        self.task.is_some()
    }

    fn top(&mut self) -> Option<&mut OpenWindow> {
        self.stack.last_mut()
    }

    fn abort(&mut self) {
        if let Some(task) = self.task.take() {
            task.handle.abort();
        }
    }

    /// A command whose result goes to the chat can't be called back once sent, so the window
    /// waits for it rather than let Esc hide what happened.
    fn applying(&self) -> bool {
        self.task
            .as_ref()
            .is_some_and(|task| task.purpose == Purpose::Action(After::Close))
    }
}

/// Opens a window by running `command`, showing `title` while it loads. Used by buttons and the
/// palette, which know they open one.
pub(super) fn launch(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    title: &str,
    command: &str,
) {
    state
        .windows
        .open(Window::new(title, command).empty("Loading…"));
    run(
        client,
        state,
        command.to_owned(),
        Purpose::Action(After::Replace),
    );
}

fn run(client: &LocalControlClient, state: &mut WorkspaceState, command: String, purpose: Purpose) {
    state.windows.abort();
    let task_client = client.clone();
    let input = command.clone();
    state.windows.task = Some(WindowTask {
        handle: tokio::spawn(async move {
            task_client
                .execute_with_operation_id(input, uuid::Uuid::new_v4().to_string())
                .await
        }),
        started: std::time::Instant::now(),
        command,
        purpose,
    });
}

/// Runs `action` with `text` added, asking first when it is destructive.
fn perform(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    action: WindowAction,
    text: &str,
) {
    let command = format!("{}{}", action.command, text.trim());
    if action.after == After::Compose {
        state.windows.close();
        state.set_input(command);
        return;
    }
    if let Some(top) = state.windows.top() {
        top.notice = None;
        if action.confirm && !matches!(top.mode, Mode::Confirm { .. }) {
            top.mode = Mode::Confirm { action, command };
            return;
        }
        top.mode = Mode::Browse;
    }
    run(client, state, command, Purpose::Action(action.after));
}

/// Starts `action`: asks for its text first when it needs some.
fn trigger(client: &LocalControlClient, state: &mut WorkspaceState, action: WindowAction) {
    if let Some(input) = &action.input
        && let Some(top) = state.windows.top()
    {
        let text = input.initial.clone();
        top.mode = Mode::Prompt {
            action,
            text,
            back: 0,
        };
        return;
    }
    perform(client, state, action, "");
}

/// Enter on the selected item: its only action, or the list of them.
fn activate(client: &LocalControlClient, state: &mut WorkspaceState) {
    let Some(top) = state.windows.top() else {
        return;
    };
    let Some(item) = top.selected_item() else {
        return;
    };
    match item.actions.as_slice() {
        [] => {}
        [action] => {
            let action = action.clone();
            trigger(client, state, action);
        }
        _ => top.mode = Mode::Actions { selected: 0 },
    }
}

fn switch_view(client: &LocalControlClient, state: &mut WorkspaceState, forward: bool) {
    let Some(top) = state.windows.top() else {
        return;
    };
    let count = top.window.views.len();
    if count < 2 {
        return;
    }
    let current = top.current_view().unwrap_or(0);
    let next = if forward {
        (current + 1) % count
    } else {
        (current + count - 1) % count
    };
    let command = top.window.views[next].1.clone();
    run(client, state, command, Purpose::Action(After::Replace));
}

/// Esc: back out of the current step, then clear the filter, then go back a window.
fn back(state: &mut WorkspaceState) {
    if state.windows.applying() {
        return;
    }
    let Some(top) = state.windows.top() else {
        return;
    };
    match &top.mode {
        Mode::Prompt { .. } | Mode::Confirm { .. } | Mode::Actions { .. } => {
            top.mode = Mode::Browse;
            return;
        }
        Mode::Browse => {}
    }
    if state.windows.task.is_some() {
        state.windows.abort();
        if state.windows.stack.len() == 1 && state.windows.stack[0].window.items.is_empty() {
            state.windows.close();
        }
        return;
    }
    let top = state.windows.top().expect("an open window");
    if !top.filter.is_empty() {
        top.filter.clear();
        top.filter_back = 0;
        top.selected = 0;
        return;
    }
    state.windows.stack.pop();
}

/// Keys while a window is open. Every key stops here, so nothing reaches the chat behind it.
pub(super) fn key(client: &LocalControlClient, state: &mut WorkspaceState, key: KeyEvent) {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let word = control || key.modifiers.contains(KeyModifiers::ALT);
    if key.code == KeyCode::Esc {
        back(state);
        return;
    }
    let Some(top) = state.windows.top() else {
        return;
    };
    let actions = top
        .selected_item()
        .map(|item| item.actions.clone())
        .unwrap_or_default();
    match &mut top.mode {
        Mode::Confirm { action, command } => {
            if matches!(key.code, KeyCode::Enter | KeyCode::Char('y')) {
                let (action, command) = (action.clone(), command.clone());
                top.mode = Mode::Browse;
                top.notice = None;
                run(client, state, command, Purpose::Action(action.after));
            } else if key.code == KeyCode::Char('n') {
                top.mode = Mode::Browse;
            }
        }
        Mode::Prompt { action, text, back } => {
            if key.code == KeyCode::Enter {
                let (action, text) = (action.clone(), text.clone());
                perform(client, state, action, &text);
            } else {
                edit_line(text, back, key, control, word);
            }
        }
        Mode::Actions { selected } => match key.code {
            KeyCode::Up => *selected = selected.saturating_sub(1),
            KeyCode::Down => *selected = (*selected + 1).min(actions.len().saturating_sub(1)),
            KeyCode::Enter => {
                if let Some(action) = actions.get(*selected).cloned() {
                    top.mode = Mode::Browse;
                    trigger(client, state, action);
                }
            }
            _ => {}
        },
        Mode::Browse => match key.code {
            KeyCode::Up => top.select(top.selected.saturating_sub(1)),
            KeyCode::Down => top.select(top.selected + 1),
            KeyCode::Home if control => top.select(0),
            KeyCode::End if control => top.select(usize::MAX),
            KeyCode::PageUp => top.intro_scroll = top.intro_scroll.saturating_sub(5),
            KeyCode::PageDown => top.intro_scroll = top.intro_scroll.saturating_add(5),
            KeyCode::Left if top.window.views.len() > 1 => switch_view(client, state, false),
            KeyCode::Right if top.window.views.len() > 1 => switch_view(client, state, true),
            KeyCode::Tab => {
                if top
                    .selected_item()
                    .is_some_and(|item| !item.actions.is_empty())
                {
                    top.mode = Mode::Actions { selected: 0 };
                }
            }
            KeyCode::Enter => activate(client, state),
            _ => {
                let before = top.filter.clone();
                edit_line(&mut top.filter, &mut top.filter_back, key, control, word);
                if top.filter != before {
                    top.selected = 0;
                }
            }
        },
    }
}

/// One line of text edited with the composer's keys.
fn edit_line(text: &mut String, back: &mut usize, key: KeyEvent, control: bool, word: bool) {
    match key.code {
        KeyCode::Char('w') if control => composer::delete_word_before(text, back),
        KeyCode::Char('u') if control => composer::delete_to_line_start(text, back),
        KeyCode::Char('a') if control => composer::line_start(text, back),
        KeyCode::Char('e') if control => composer::line_end(text, back),
        KeyCode::Char(c) if !control && !key.modifiers.contains(KeyModifiers::ALT) => {
            composer::insert(text, back, c.encode_utf8(&mut [0; 4]));
        }
        KeyCode::Backspace => composer::backspace(text, back),
        KeyCode::Delete => composer::delete(text, back),
        KeyCode::Left if word => composer::word_left(text, back),
        KeyCode::Right if word => composer::word_right(text, back),
        KeyCode::Left => composer::left(text, back),
        KeyCode::Right => composer::right(text, back),
        KeyCode::Home => composer::line_start(text, back),
        KeyCode::End => composer::line_end(text, back),
        _ => {}
    }
}

/// A paste goes into the prompt, or the filter, as one line.
pub(super) fn paste(state: &mut WorkspaceState, pasted: &str) {
    let line = pasted.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(top) = state.windows.top() else {
        return;
    };
    match &mut top.mode {
        Mode::Prompt { text, back, .. } => composer::insert(text, back, &line),
        Mode::Browse => {
            composer::insert(&mut top.filter, &mut top.filter_back, &line);
            top.selected = 0;
        }
        _ => {}
    }
}

/// Takes in the result of the window's command once it has arrived.
pub(super) async fn finish(client: &LocalControlClient, state: &mut WorkspaceState) {
    if !state
        .windows
        .task
        .as_ref()
        .is_some_and(|task| task.handle.is_finished())
    {
        return;
    }
    let task = state.windows.task.take().expect("a finished task");
    let response = match task.handle.await {
        Ok(response) => response,
        // Aborted: the window that asked for it is gone.
        Err(_) => return,
    };
    receive(client, state, task.command, task.purpose, response).await;
}

async fn receive(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    command: String,
    purpose: Purpose,
    response: Response,
) {
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            if let Some(top) = state.windows.top() {
                top.notice = Some(Notice::Failed(format!("Error: {error}")));
            }
            return;
        }
    };
    state.queue_approvals(&response.approvals);
    if let Some(window) = response
        .window
        .clone()
        .filter(|_| response.ok)
        .map(|window| *window)
    {
        match purpose {
            Purpose::Action(After::Open) => state.windows.stack.push(OpenWindow::new(window)),
            Purpose::Reload => {
                if let Some(top) = state.windows.top() {
                    let selected = top.selected_item().map(|item| item.label.clone());
                    top.window = window;
                    let position = selected.and_then(|label| {
                        top.visible()
                            .iter()
                            .position(|&index| top.window.items[index].label == label)
                    });
                    top.select(position.unwrap_or(top.selected));
                }
            }
            Purpose::Action(_) => {
                if let Some(top) = state.windows.top() {
                    *top = OpenWindow::new(window);
                }
            }
        }
        return;
    }
    if !response.ok {
        if let Some(top) = state.windows.top() {
            top.notice = Some(Notice::Failed(response.text));
            if let Mode::Confirm { .. } = top.mode {
                top.mode = Mode::Browse;
            }
        }
        return;
    }
    match purpose {
        Purpose::Reload => {}
        Purpose::Action(After::Refresh) => {
            let source = state.windows.top().map(|top| {
                let summary = response.text.lines().next().unwrap_or("Done.").to_owned();
                top.notice = Some(Notice::Done(summary));
                top.window.source.clone()
            });
            if let Some(source) = source {
                run(client, state, source, Purpose::Reload);
            }
        }
        Purpose::Action(_) => {
            state.windows.close();
            let operation_id = uuid::Uuid::new_v4().to_string();
            apply_response(
                client,
                state,
                command,
                operation_id,
                Tab::Chat,
                Ok(response),
            )
            .await;
        }
    }
}

/// Mouse use while a window is open: the wheel moves the selection, clicks select and act.
pub(super) fn mouse(
    client: &LocalControlClient,
    state: &mut WorkspaceState,
    mouse: MouseEvent,
    target: Option<Click>,
) {
    let Some(top) = state.windows.top() else {
        return;
    };
    match mouse.kind {
        MouseEventKind::ScrollUp => top.select(top.selected.saturating_sub(1)),
        MouseEventKind::ScrollDown => top.select(top.selected + 1),
        MouseEventKind::Down(MouseButton::Left) => match target {
            Some(Click::WindowRow(row)) => {
                if row == top.selected && top.mode == Mode::Browse {
                    activate(client, state);
                } else {
                    top.mode = Mode::Browse;
                    top.select(row);
                }
            }
            Some(Click::WindowAction(index)) => {
                let action = top
                    .selected_item()
                    .and_then(|item| item.actions.get(index))
                    .cloned();
                if let Some(action) = action {
                    top.mode = Mode::Browse;
                    trigger(client, state, action);
                }
            }
            Some(Click::WindowView(index)) => {
                if let Some((_, command)) = top.window.views.get(index).cloned() {
                    run(client, state, command, Purpose::Action(After::Replace));
                }
            }
            Some(Click::WindowBack) => back(state),
            _ => {}
        },
        _ => {}
    }
}

/// The card's size and place on a screen of `area`: most of it, centred.
pub(super) fn card_area(area: Rect) -> Rect {
    let width = (area.width * 7 / 10)
        .max(64)
        .min(area.width.saturating_sub(4))
        .max(1);
    let height = (area.height * 8 / 10)
        .max(12)
        .min(area.height.saturating_sub(2))
        .max(1);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

/// Fades everything already drawn, so the window stands out from what is behind it.
fn dim(frame: &mut ratatui::Frame<'_>) {
    let area = frame.area();
    let buffer = frame.buffer_mut();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y)) {
                cell.set_fg(Role::Border.color());
                cell.set_bg(ratatui::style::Color::Reset);
                cell.modifier = Modifier::empty();
            }
        }
    }
}

/// Draws the top window over what is on screen. Its controls replace the screen's.
pub(super) fn draw(frame: &mut ratatui::Frame<'_>, state: &mut WorkspaceState) {
    let busy = state
        .windows
        .task
        .as_ref()
        .map(|task| task.started.elapsed());
    let titles = state
        .windows
        .stack
        .iter()
        .map(|open| open.window.title.clone())
        .collect::<Vec<_>>();
    let Some(top) = state.windows.top() else {
        return;
    };
    dim(frame);
    let card = card_area(frame.area());
    let mut hits = vec![(card, Click::WindowCard)];
    frame.render_widget(ratatui::widgets::Clear, card);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(theme::fg(Role::Border))
        .title(Line::from(breadcrumb(&titles)));
    let inner = block.inner(card).inner(ratatui::layout::Margin::new(1, 0));
    frame.render_widget(block, card);

    let visible = top.visible();
    top.select(top.selected);
    let detail_rows = match &top.mode {
        Mode::Actions { .. } => top.selected_item().map_or(0, |item| item.actions.len() + 2),
        _ => top.selected_item().map_or(0, |item| {
            if item.detail.is_empty() {
                0
            } else {
                item.detail.len().min(6) + 1
            }
        }),
    };
    let intro_rows = top.window.intro.as_ref().map_or(0, |intro| {
        let lines = Paragraph::new(intro.as_str())
            .wrap(Wrap { trim: false })
            .line_count(inner.width);
        if top.window.items.is_empty() {
            usize::from(inner.height)
        } else {
            lines.min(usize::from(inner.height / 4).max(2))
        }
    });
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(u16::from(!top.window.views.is_empty())),
            Constraint::Length(1),
            Constraint::Length(u16::try_from(intro_rows).unwrap_or(u16::MAX)),
            Constraint::Min(1),
            Constraint::Length(u16::try_from(detail_rows).unwrap_or(u16::MAX)),
            Constraint::Length(1),
        ])
        .split(inner);

    draw_input_line(frame, areas[0], top);
    if !top.window.views.is_empty() {
        let current = top.current_view();
        let mut row = areas[1];
        for (index, (label, _)) in top.window.views.iter().enumerate() {
            let style = if Some(index) == current {
                theme::fg(Role::Accent).add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                theme::muted()
            };
            let width = u16::try_from(label.chars().count()).unwrap_or(u16::MAX);
            if row.width < width {
                break;
            }
            let rect = Rect::new(row.x, row.y, width, 1);
            frame.render_widget(Paragraph::new(label.as_str()).style(style), rect);
            hits.push((rect, Click::WindowView(index)));
            let used = (width + 2).min(row.width);
            row.x += used;
            row.width -= used;
        }
    }
    rule(frame, areas[2]);
    if let Some(intro) = &top.window.intro {
        let paragraph = Paragraph::new(intro.as_str()).wrap(Wrap { trim: false });
        let overflow = paragraph
            .line_count(areas[3].width)
            .saturating_sub(usize::from(areas[3].height));
        top.intro_scroll = top
            .intro_scroll
            .min(u16::try_from(overflow).unwrap_or(u16::MAX));
        frame.render_widget(paragraph.scroll((top.intro_scroll, 0)), areas[3]);
    }

    let list = areas[4];
    if visible.is_empty() {
        let message = if top.window.items.is_empty() {
            top.window.empty.as_str()
        } else {
            "Nothing matches the filter."
        };
        if !(top.window.items.is_empty() && top.window.intro.is_some()) {
            frame.render_widget(Paragraph::new(message).style(theme::muted()), list);
        }
    }
    let rows = usize::from(list.height);
    let first = (top.selected + 1).saturating_sub(rows);
    for (offset, &index) in visible.iter().enumerate().skip(first).take(rows) {
        let item = &top.window.items[index];
        let rect = Rect::new(
            list.x,
            list.y + u16::try_from(offset - first).unwrap_or(0),
            list.width,
            1,
        );
        frame.render_widget(
            Paragraph::new(item_line(item, offset == top.selected, rect.width)),
            rect,
        );
        hits.push((rect, Click::WindowRow(offset)));
    }

    if detail_rows > 0 {
        let area = areas[5];
        rule(frame, Rect::new(area.x, area.y, area.width, 1));
        let body = Rect::new(
            area.x,
            area.y + 1,
            area.width,
            area.height.saturating_sub(1),
        );
        match &top.mode {
            Mode::Actions { selected } => {
                let actions = top
                    .selected_item()
                    .map(|item| item.actions.clone())
                    .unwrap_or_default();
                frame.render_widget(
                    Paragraph::new("Actions").style(theme::muted()),
                    Rect::new(body.x, body.y, body.width, 1),
                );
                for (index, action) in actions.iter().enumerate() {
                    let rect = Rect::new(body.x, body.y + 1 + index as u16, body.width, 1);
                    if rect.y >= body.bottom() {
                        break;
                    }
                    let chosen = index == *selected;
                    let line = Line::from(vec![
                        Span::styled(if chosen { "▌ " } else { "  " }, theme::fg(Role::Accent)),
                        Span::styled(
                            action_label(action),
                            if action.confirm {
                                theme::danger()
                            } else {
                                Style::default()
                            },
                        ),
                    ]);
                    frame.render_widget(Paragraph::new(line).style(highlight(chosen)), rect);
                    hits.push((rect, Click::WindowAction(index)));
                }
            }
            _ => {
                if let Some(item) = top.selected_item() {
                    let lines = item
                        .detail
                        .iter()
                        .take(6)
                        .map(|line| Line::from(Span::styled(line.clone(), theme::muted())))
                        .collect::<Vec<_>>();
                    frame.render_widget(Paragraph::new(lines), body);
                }
            }
        }
    }

    let footer = areas[6];
    let status = match (&top.notice, busy) {
        (_, Some(elapsed)) => Line::from(vec![
            Span::styled(motion::spinner(elapsed), theme::fg(Role::Accent)),
            Span::styled(" Working…", theme::muted()),
        ]),
        (Some(Notice::Done(text)), None) => {
            Line::from(Span::styled(format!("✓ {text}"), theme::success()))
        }
        (Some(Notice::Failed(text)), None) => Line::from(Span::styled(
            text.lines().next().unwrap_or_default().to_owned(),
            theme::danger(),
        )),
        (None, None) => Line::default(),
    };
    let hints = hints(top);
    let hint_width = u16::try_from(wrap::width(&hints))
        .unwrap_or(u16::MAX)
        .min(footer.width);
    frame.render_widget(Paragraph::new(status), footer);
    let hint_area = Rect::new(footer.right() - hint_width, footer.y, hint_width, 1);
    frame.render_widget(Paragraph::new(hints).style(theme::muted()), hint_area);
    let back = Rect::new(hint_area.x, footer.y, 3.min(hint_width), 1);
    hits.push((back, Click::WindowBack));
    state.hits = hits;
}

fn breadcrumb(titles: &[String]) -> Vec<Span<'static>> {
    let mut spans = vec![Span::raw(" ")];
    for (index, title) in titles.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(" › ", theme::muted()));
        }
        let style = if index + 1 == titles.len() {
            theme::fg(Role::Accent).add_modifier(Modifier::BOLD)
        } else {
            theme::muted()
        };
        spans.push(Span::styled(title.clone(), style));
    }
    spans.push(Span::raw(" "));
    spans
}

/// The top line: the filter, the text an action asks for, or the question before a destructive
/// action.
fn draw_input_line(frame: &mut ratatui::Frame<'_>, area: Rect, top: &OpenWindow) {
    let (prompt, text, back) = match &top.mode {
        Mode::Confirm { action, .. } => {
            let target = top
                .selected_item()
                .map(|item| item.label.clone())
                .unwrap_or_default();
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(format!("{} {target}? ", action.label), theme::attention()),
                    Span::styled("Enter confirms · Esc goes back", theme::muted()),
                ])),
                area,
            );
            return;
        }
        Mode::Prompt { action, text, back } => (
            action
                .input
                .as_ref()
                .map_or_else(String::new, |input| format!("{}: ", input.prompt)),
            text.as_str(),
            *back,
        ),
        _ => ("› ".to_owned(), top.filter.as_str(), top.filter_back),
    };
    let mut spans = vec![Span::styled(prompt.clone(), theme::user())];
    if text.is_empty() && matches!(top.mode, Mode::Browse | Mode::Actions { .. }) {
        spans.push(Span::styled("Type to filter", theme::muted()));
    } else {
        spans.push(Span::raw(text.to_owned()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    if matches!(top.mode, Mode::Browse | Mode::Prompt { .. }) {
        let before = wrap::width(&text[..composer::position(text, back)]) + wrap::width(&prompt);
        let column = u16::try_from(before)
            .unwrap_or(u16::MAX)
            .min(area.width.saturating_sub(1));
        frame.set_cursor_position((area.x + column, area.y));
    }
}

fn rule(frame: &mut ratatui::Frame<'_>, area: Rect) {
    frame.render_widget(
        Paragraph::new("─".repeat(usize::from(area.width))).style(theme::fg(Role::Border)),
        area,
    );
}

fn highlight(selected: bool) -> Style {
    if selected {
        Style::default().bg(Role::SubtleBackground.color())
    } else {
        Style::default()
    }
}

/// An item's row: its label, and its meta on the right.
fn item_line(
    item: &crate::command::window::WindowItem,
    selected: bool,
    width: u16,
) -> Line<'static> {
    let width = usize::from(width);
    let meta = item.meta.clone().unwrap_or_default();
    let meta_width = wrap::width(&meta);
    let room = width.saturating_sub(2 + meta_width + usize::from(meta_width > 0) * 2);
    let mut label = String::new();
    for c in item.label.chars() {
        if wrap::width(&label) + wrap::width(c.encode_utf8(&mut [0; 4])) > room {
            label.pop();
            label.push('…');
            break;
        }
        label.push(c);
    }
    let gap = width.saturating_sub(2 + wrap::width(&label) + meta_width);
    let label_style = if selected {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    Line::from(vec![
        Span::styled(if selected { "▌ " } else { "  " }, theme::fg(Role::Accent)),
        Span::styled(label, label_style),
        Span::raw(" ".repeat(gap)),
        Span::styled(meta, theme::muted()),
    ])
    .style(highlight(selected))
}

fn action_label(action: &WindowAction) -> String {
    if action.input.is_some() {
        format!("{}…", action.label)
    } else {
        action.label.clone()
    }
}

/// The keys that do something now.
fn hints(top: &OpenWindow) -> String {
    match &top.mode {
        Mode::Confirm { .. } => "Enter confirm · Esc back".into(),
        Mode::Prompt { .. } => "Enter run · Esc back".into(),
        Mode::Actions { .. } => "↑↓ choose · Enter run · Esc back".into(),
        Mode::Browse => {
            let enter = match top.selected_item().map(|item| item.actions.as_slice()) {
                Some([action]) => format!(" · Enter {}", action.label.to_lowercase()),
                Some([_, _, ..]) => " · Enter actions".into(),
                _ => String::new(),
            };
            let views = if top.window.views.len() > 1 {
                " · ←→ view"
            } else {
                ""
            };
            format!("Esc · ↑↓ select{enter}{views}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::window::{WindowAction, WindowItem};

    fn client() -> LocalControlClient {
        LocalControlClient::new("127.0.0.1:1".parse().unwrap(), "test".into()).unwrap()
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn todos() -> Window {
        Window::new("Todos", "/todo")
            .view("Open", "/todo")
            .view("All", "/todo list all")
            .item(
                WindowItem::new("Buy milk")
                    .meta("due today")
                    .detail("Notes: semi-skimmed")
                    .action(WindowAction::new(
                        "Complete",
                        "/todo complete t1",
                        After::Refresh,
                    ))
                    .action(
                        WindowAction::new("Rename", "/todo update t1 title ", After::Refresh)
                            .asking("New title", "Buy milk"),
                    )
                    .action(
                        WindowAction::new("Cancel", "/todo cancel t1 confirm", After::Refresh)
                            .confirmed(),
                    ),
            )
            .item(WindowItem::new("Call Sam").action(WindowAction::new(
                "Complete",
                "/todo complete t2",
                After::Refresh,
            )))
    }

    fn response(text: &str, window: Option<Box<Window>>) -> ExecuteControlResponse {
        ExecuteControlResponse {
            window,
            ok: true,
            mutation_performed: true,
            status: "success".into(),
            text: text.into(),
            credential_prompt: None,
            model_choices: vec![],
            approvals: vec![],
            artifact: None,
            message_id: None,
        }
    }

    fn running(state: &WorkspaceState) -> Option<(&str, Purpose)> {
        state
            .windows
            .task
            .as_ref()
            .map(|task| (task.command.as_str(), task.purpose))
    }

    fn open(state: &mut WorkspaceState) {
        state.windows.open(todos());
    }

    #[test]
    fn the_filter_matches_letters_in_order_ignoring_case() {
        assert!(matches_filter("Today", "tdy"));
        assert!(matches_filter("Buy milk", "BM"));
        assert!(!matches_filter("Buy milk", "mb"));
        assert!(matches_filter("anything", ""));
    }

    #[tokio::test]
    async fn typing_filters_and_enter_runs_the_only_action() {
        let client = client();
        let mut state = WorkspaceState::default();
        open(&mut state);
        for c in "sam".chars() {
            key(&client, &mut state, press(KeyCode::Char(c)));
        }
        let top = state.windows.stack.last().unwrap();
        assert_eq!(top.visible(), [1]);
        key(&client, &mut state, press(KeyCode::Enter));
        assert_eq!(
            running(&state),
            Some(("/todo complete t2", Purpose::Action(After::Refresh)))
        );
    }

    #[tokio::test]
    async fn several_actions_open_a_menu_and_inputs_and_confirms_come_first() {
        let client = client();
        let mut state = WorkspaceState::default();
        open(&mut state);
        key(&client, &mut state, press(KeyCode::Enter));
        assert_eq!(state.windows.stack[0].mode, Mode::Actions { selected: 0 });

        key(&client, &mut state, press(KeyCode::Down));
        key(&client, &mut state, press(KeyCode::Enter));
        assert!(matches!(state.windows.stack[0].mode, Mode::Prompt { .. }));
        for _ in 0.."milk".len() {
            key(&client, &mut state, press(KeyCode::Backspace));
        }
        for c in "bread".chars() {
            key(&client, &mut state, press(KeyCode::Char(c)));
        }
        key(&client, &mut state, press(KeyCode::Enter));
        assert_eq!(
            running(&state),
            Some((
                "/todo update t1 title Buy bread",
                Purpose::Action(After::Refresh)
            ))
        );

        state.windows.abort();
        key(&client, &mut state, press(KeyCode::Enter));
        key(&client, &mut state, press(KeyCode::Down));
        key(&client, &mut state, press(KeyCode::Down));
        key(&client, &mut state, press(KeyCode::Enter));
        assert!(running(&state).is_none(), "a destructive action asks first");
        assert!(matches!(state.windows.stack[0].mode, Mode::Confirm { .. }));
        key(&client, &mut state, press(KeyCode::Enter));
        assert_eq!(
            running(&state).map(|(command, _)| command),
            Some("/todo cancel t1 confirm")
        );
    }

    #[tokio::test]
    async fn esc_steps_back_through_menus_the_filter_and_windows() {
        let client = client();
        let mut state = WorkspaceState::default();
        open(&mut state);
        state
            .windows
            .stack
            .push(OpenWindow::new(Window::new("Detail", "/todo show t1")));
        key(&client, &mut state, press(KeyCode::Char('x')));
        key(&client, &mut state, press(KeyCode::Esc));
        assert_eq!(state.windows.stack.len(), 2, "first the filter clears");
        key(&client, &mut state, press(KeyCode::Esc));
        assert_eq!(state.windows.stack.len(), 1, "then the window goes back");
        key(&client, &mut state, press(KeyCode::Enter));
        key(&client, &mut state, press(KeyCode::Esc));
        assert_eq!(
            state.windows.stack[0].mode,
            Mode::Browse,
            "a menu closes first"
        );
        key(&client, &mut state, press(KeyCode::Esc));
        assert!(!state.windows.is_open());
    }

    #[tokio::test]
    async fn a_refresh_action_reports_and_reloads_keeping_the_selection() {
        let client = client();
        let mut state = WorkspaceState::default();
        open(&mut state);
        state.windows.stack[0].select(1);
        receive(
            &client,
            &mut state,
            "/todo complete t2".into(),
            Purpose::Action(After::Refresh),
            Ok(response("Todo completed.", None)),
        )
        .await;
        assert_eq!(
            state.windows.stack[0].notice,
            Some(Notice::Done("Todo completed.".into()))
        );
        assert_eq!(running(&state), Some(("/todo", Purpose::Reload)));
        state.windows.abort();

        let reloaded = Window::new("Todos", "/todo")
            .item(WindowItem::new("New one"))
            .item(WindowItem::new("Call Sam"));
        receive(
            &client,
            &mut state,
            "/todo".into(),
            Purpose::Reload,
            Ok(response("", Some(Box::new(reloaded)))),
        )
        .await;
        let top = &state.windows.stack[0];
        assert_eq!(top.selected_item().unwrap().label, "Call Sam");
        assert!(top.notice.is_some(), "the notice stays after the reload");
        assert!(state.chat.is_empty(), "nothing lands in the chat");
    }

    #[tokio::test]
    async fn failures_stay_in_the_window_and_a_close_action_posts_to_the_chat() {
        let client = client();
        let mut state = WorkspaceState::default();
        open(&mut state);
        let mut failure = response("That todo is already done.", None);
        failure.ok = false;
        receive(
            &client,
            &mut state,
            "/todo complete t1".into(),
            Purpose::Action(After::Refresh),
            Ok(failure),
        )
        .await;
        assert_eq!(
            state.windows.stack[0].notice,
            Some(Notice::Failed("That todo is already done.".into()))
        );
        assert!(state.chat.is_empty());

        receive(
            &client,
            &mut state,
            "/model set fast".into(),
            Purpose::Action(After::Close),
            Ok(response("Model selected: fast", None)),
        )
        .await;
        assert!(!state.windows.is_open());
        assert_eq!(state.chat.len(), 1);
        assert!(state.chat[0].plain_text().contains("Model selected: fast"));
    }

    #[tokio::test]
    async fn opening_stacks_a_window_and_a_view_switch_replaces_it() {
        let client = client();
        let mut state = WorkspaceState::default();
        open(&mut state);
        receive(
            &client,
            &mut state,
            "/todo show t1".into(),
            Purpose::Action(After::Open),
            Ok(response(
                "",
                Some(Box::new(Window::new("Buy milk", "/todo show t1"))),
            )),
        )
        .await;
        assert_eq!(state.windows.stack.len(), 2);
        state.windows.stack.pop();

        key(&client, &mut state, press(KeyCode::Right));
        assert_eq!(
            running(&state),
            Some(("/todo list all", Purpose::Action(After::Replace)))
        );
    }

    #[tokio::test]
    async fn a_loading_window_closes_on_esc_and_leaves_the_draft_alone() {
        let client = client();
        let mut state = WorkspaceState::default();
        state.set_input("keep this".into());
        launch(&client, &mut state, "Docs", "/docs");
        assert!(state.windows.busy());
        key(&client, &mut state, press(KeyCode::Esc));
        assert!(!state.windows.is_open() && !state.windows.busy());
        assert_eq!(state.input, "keep this");
    }

    #[tokio::test]
    async fn compose_actions_fill_the_composer_instead_of_running() {
        let client = client();
        let mut state = WorkspaceState::default();
        state.windows.open(Window::new("/todo", "/docs todo").item(
            WindowItem::new("/todo create").action(WindowAction::new(
                "Write",
                "/todo create ",
                After::Compose,
            )),
        ));
        key(&client, &mut state, press(KeyCode::Enter));
        assert!(!state.windows.is_open());
        assert_eq!(state.input, "/todo create ");
        assert!(running(&state).is_none());
    }

    #[test]
    fn the_card_sits_in_the_middle_of_the_screen() {
        let card = card_area(Rect::new(0, 0, 100, 40));
        assert_eq!(card, Rect::new(15, 4, 70, 32));
        let small = card_area(Rect::new(0, 0, 50, 14));
        assert_eq!(small, Rect::new(2, 1, 46, 12));
    }

    #[test]
    fn the_window_draws_its_rows_details_and_hints_over_a_dimmed_chat() {
        let mut state = WorkspaceState::default();
        state.append_chat(ChatEntry::notice("behind the window"));
        open(&mut state);
        let buffer = chat_view::draw_chat_for_test(&mut state, 90, 30);
        let text = buffer
            .content
            .chunks(90)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Todos"), "{text}");
        assert!(text.contains("▌ Buy milk"), "{text}");
        assert!(text.contains("due today"), "{text}");
        assert!(text.contains("Notes: semi-skimmed"), "{text}");
        assert!(text.contains("Enter actions"), "{text}");
        let behind = buffer
            .content
            .iter()
            .position(|cell| cell.symbol() == "b")
            .unwrap();
        assert_eq!(buffer.content[behind].fg, Role::Border.color());
        assert!(
            state
                .hits
                .iter()
                .any(|(_, hit)| *hit == Click::WindowRow(1))
        );
    }
}
