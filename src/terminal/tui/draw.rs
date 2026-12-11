use super::*;

use ratatui::widgets::BorderType;

use super::chat_view::{approval_card, chat_view};

/// Everything on screen: the chat or a workspace tab, and any window open over it.
pub(super) fn draw_screen(frame: &mut ratatui::Frame<'_>, state: &mut WorkspaceState) {
    if state.tab == Tab::Chat {
        draw_chat(frame, state);
    } else {
        draw(frame, state);
    }
    window::draw(frame, state);
    highlight_hover(frame, state);
    super::selection::draw(frame, state);
}

/// Lights up the control under the mouse, so it is clear what a click would do.
fn highlight_hover(frame: &mut ratatui::Frame<'_>, state: &WorkspaceState) {
    let Some(position) = state.hover else {
        return;
    };
    let Some((area, _)) = state.hits.iter().rev().find(|(area, target)| {
        area.contains(position.into())
            && !matches!(
                target,
                Click::Content | Click::Transcript | Click::WindowCard
            )
    }) else {
        return;
    };
    let area = area.intersection(frame.area());
    let buffer = frame.buffer_mut();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buffer.cell_mut((x, y))
                && cell.bg == ratatui::style::Color::Reset
            {
                cell.set_bg(Role::UserBand.color());
            }
        }
    }
}

/// The full-screen workspace: every tab but the chat, which lives inline.
pub(super) fn draw(frame: &mut ratatui::Frame<'_>, state: &mut WorkspaceState) {
    let mut hits = Vec::new();
    if let Some(approval) = state.active_approval() {
        let areas = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(3)])
            .split(frame.area());
        let block = approval_card("Approval requested");
        let inner = block.inner(areas[0]);
        let review = Paragraph::new(format!("{}\n\nRequest: {}", approval.text, approval.id))
            .wrap(Wrap { trim: false });
        let max_scroll = review
            .line_count(inner.width)
            .saturating_sub(usize::from(inner.height));
        state.approval_scroll = state
            .approval_scroll
            .min(u16::try_from(max_scroll).unwrap_or(u16::MAX));
        frame.render_widget(
            review.block(block).scroll((state.approval_scroll, 0)),
            areas[0],
        );
        hits.push((areas[0], Click::Content));
        workspace_ui::approval_buttons(frame, areas[1], state.approval_selection, &mut hits);
        state.hits = hits;
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(popup_height(state)),
            Constraint::Length(composer_height(state, frame.area().width)),
        ])
        .split(frame.area());
    workspace_ui::header(frame, chunks[0], state, &mut hits);
    workspace_ui::tab_strip(frame, chunks[1], state, &mut hits);
    let chunks = [chunks[0], chunks[2], chunks[3], chunks[4]];
    if let Some(selected) = state
        .workspace_menu
        .filter(|_| state.provider_prompt.is_none())
    {
        workspace_ui::workspace_list(frame, chunks[1], selected, &mut hits);
        state.hits = hits;
        return;
    }
    let error_title = match state.tab {
        Tab::Today if state.today_error.is_some() => Some("Today unavailable"),
        Tab::Actions if state.action_error.is_some() => Some("Actions unavailable"),
        Tab::Routines if state.routine_error.is_some() => Some("Routines unavailable"),
        _ => None,
    };
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(theme::fg(Role::Border))
        .title(Span::styled(error_title.unwrap_or(""), theme::danger()))
        .title_alignment(ratatui::layout::Alignment::Right);
    let inner = block.inner(chunks[1]);
    let dashboard = match state.tab {
        Tab::Today => Some(format_today(state)),
        Tab::Actions => Some(format_actions(state)),
        Tab::Routines => Some(format_routines(state)),
        _ => None,
    };
    let text = dashboard.as_ref().map_or_else(
        || Text::from(state.content()),
        |dashboard| Text::from(dashboard.lines()),
    );
    let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
    let overflow = paragraph
        .line_count(inner.width)
        .saturating_sub(usize::from(inner.height));
    state.scroll = state
        .scroll
        .min(u16::try_from(overflow).unwrap_or(u16::MAX));
    frame.render_widget(paragraph.block(block).scroll((state.scroll, 0)), chunks[1]);
    workspace_ui::tab_underline(frame, chunks[1], state);
    hits.push((inner, Click::Content));
    if let Some(dashboard) = dashboard {
        workspace_ui::dashboard_rows(&dashboard, inner, state.scroll, &mut hits);
    }
    draw_popups(frame, chunks[2], state, &mut hits);
    let title = match &state.activity {
        Some(activity) if state.provider_prompt.is_none() => activity_line(
            activity,
            activity.started.elapsed(),
            state.live.as_ref().and_then(LiveReply::current_tool),
        ),
        _ => Line::default(),
    };
    draw_composer(frame, chunks[3], state, title);
    state.hits = hits;
}

/// The chat's live area, under what the scrollback already holds.
pub(super) fn draw_chat(frame: &mut ratatui::Frame<'_>, state: &mut WorkspaceState) {
    let view = chat_view(state, frame.area().width, frame.area().height);
    let layout = view.layout;
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(layout.transcript),
            Constraint::Length(layout.approval),
            Constraint::Length(layout.activity),
            Constraint::Length(layout.popup),
            Constraint::Length(layout.composer),
            Constraint::Length(layout.status),
        ])
        .split(frame.area());
    let mut hits = vec![(areas[0], Click::Transcript)];
    frame.render_widget(
        Paragraph::new(Text::from(view.transcript))
            .wrap(Wrap { trim: false })
            .scroll((view.skip, 0)),
        areas[0],
    );
    if let Some(lines) = view.approval.as_ref().filter(|_| layout.approval > 0) {
        draw_approval_card(frame, areas[1], state, lines, &mut hits);
    }
    if let Some(activity) = &state.activity {
        let line = activity_line(
            activity,
            activity.started.elapsed(),
            state.live.as_ref().and_then(LiveReply::current_tool),
        );
        let row = Rect::new(
            areas[2].x,
            areas[2].bottom().saturating_sub(1),
            areas[2].width,
            1,
        );
        frame.render_widget(Paragraph::new(line), row);
    }
    // Suggestions sit just above the composer, where the eye already is.
    draw_popups(frame, areas[3], state, &mut hits);
    draw_composer(frame, areas[4], state, Line::default());
    let mut status = areas[5];
    if state.chat_scroll > 0
        && state.active_approval().is_none()
        && state.provider_prompt.is_none()
        && state.rewind.is_none()
        && state.workspace_menu.is_none()
    {
        let label = [
            "↓ Jump to bottom (Ctrl+End)",
            "↓ Jump to bottom",
            "↓ Bottom",
            "↓",
        ]
        .into_iter()
        .find(|s| Line::from(*s).width() <= usize::from(status.width))
        .unwrap_or("↓");
        workspace_ui::button(
            frame,
            &mut status,
            label,
            Click::JumpToBottom,
            theme::control(),
            &mut hits,
        );
    }
    if status.width >= 54
        && state.active_approval().is_none()
        && state.provider_prompt.is_none()
        && state.workspace_menu.is_none()
        && state.rewind.is_none()
    {
        let mut controls = Rect::new(status.right() - 12, status.y, 12, status.height);
        status.width -= 12;
        workspace_ui::button(
            frame,
            &mut controls,
            "Docs",
            Click::Docs,
            theme::control(),
            &mut hits,
        );
        workspace_ui::button(
            frame,
            &mut controls,
            "Models",
            Click::Models,
            theme::control(),
            &mut hits,
        );
    }
    frame.render_widget(Paragraph::new(status_line(state, status.width)), status);
    state.hits = hits;
}

/// An approval in the chat: its summary in a rounded card, and the keys that decide it.
fn draw_approval_card(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    state: &mut WorkspaceState,
    lines: &[Line<'static>],
    hits: &mut Vec<Hit>,
) {
    let card = approval_card("Approval requested").border_style(Style::default().fg(theme::blend(
        Role::Warning,
        Role::Border,
        motion::pulse(state.approval_age()) * 0.7,
    )));
    let inner = card.inner(area);
    frame.render_widget(card, area);
    let body = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(1),
    );
    let review = Paragraph::new(Text::from(lines.to_vec())).wrap(Wrap { trim: false });
    let max_scroll = review
        .line_count(body.width)
        .saturating_sub(usize::from(body.height));
    state.approval_scroll = state
        .approval_scroll
        .min(u16::try_from(max_scroll).unwrap_or(u16::MAX));
    frame.render_widget(review.scroll((state.approval_scroll, 0)), body);
    hits.push((body, Click::Content));
    let row = Rect::new(
        inner.x,
        inner.bottom().saturating_sub(1),
        inner.width,
        inner.height.min(1),
    );
    let remaining = workspace_ui::approval_controls(frame, row, state.approval_selection, hits);
    let hint = if max_scroll > 0 {
        "Enter confirms · PgUp/PgDn scroll"
    } else {
        "Enter confirms"
    };
    frame.render_widget(Paragraph::new(hint).style(theme::muted()), remaining);
}

/// "F2 workspace · Ctrl+D detach", and the approvals waiting, if any.
pub(super) fn status_line(state: &WorkspaceState, width: u16) -> Line<'static> {
    let mut parts = Vec::new();
    if let Some(name) = &state.status.companion_name {
        parts.push(StatusPart::new(name.clone(), theme::user(), 0));
    }
    if state
        .copied
        .is_some_and(|at| at.elapsed() < super::selection::COPIED_NOTICE)
    {
        parts.push(StatusPart::new("Copied".to_owned(), theme::user(), 0));
    }
    if let Some(error) = state.transcript_error {
        parts.push(StatusPart::new(error.to_owned(), theme::danger(), 0));
    }
    if let Some(count) = state.approval_count.filter(|count| *count > 0) {
        parts.push(StatusPart::new(
            format!("{count} approval{}", if count == 1 { "" } else { "s" }),
            theme::attention(),
            0,
        ));
    }
    if let Some(model) = &state.status.model {
        parts.push(StatusPart::new(model.clone(), theme::muted(), 2));
    }
    if let Some(project) = &state.status.project {
        parts.push(StatusPart::new(
            format!("project: {project}"),
            theme::muted(),
            3,
        ));
    }
    parts.push(StatusPart::new(
        "Ctrl+K commands · F2 workspace".to_owned(),
        theme::muted(),
        1,
    ));
    parts.push(StatusPart::new(
        "PgUp scroll · Esc Esc rewind · Ctrl+D detach".to_owned(),
        theme::muted(),
        4,
    ));
    fit_status(parts, usize::from(width))
}

/// One piece of the status line. Pieces with a higher `drop_order` go first when it is too
/// narrow.
struct StatusPart {
    text: String,
    style: Style,
    drop_order: u8,
}

impl StatusPart {
    fn new(text: String, style: Style, drop_order: u8) -> Self {
        Self {
            text,
            style,
            drop_order,
        }
    }
}

/// The parts that fit in `width`, separated by dots, dropping the least useful first.
fn fit_status(mut parts: Vec<StatusPart>, width: usize) -> Line<'static> {
    const LEAD: &str = "  ";
    const SEPARATOR: &str = " · ";
    let total = |parts: &[StatusPart]| {
        LEAD.len()
            + parts
                .iter()
                .map(|part| wrap::width(&part.text))
                .sum::<usize>()
            + SEPARATOR.chars().count() * parts.len().saturating_sub(1)
    };
    while total(&parts) > width
        && let Some(index) = parts
            .iter()
            .enumerate()
            .filter(|(_, part)| part.drop_order > 0)
            .max_by_key(|(_, part)| part.drop_order)
            .map(|(index, _)| index)
    {
        parts.remove(index);
    }
    let mut spans = vec![Span::raw(LEAD)];
    for (index, part) in parts.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(SEPARATOR, theme::muted()));
        }
        spans.push(Span::styled(part.text, part.style));
    }
    Line::from(spans)
}

/// Rows of suggestions under the composer: models, argument values, commands or messages to
/// rewind to.
pub(super) fn popup_height(state: &WorkspaceState) -> u16 {
    let rows = if state.rewind.is_some() {
        rewind_candidates(&state.chat).len().min(MAX_COMMAND_HINTS) + 1
    } else if state.picking_model() {
        state.model_choices.len().min(MAX_COMMAND_HINTS)
    } else if !state.matching_arguments().is_empty() {
        state.matching_arguments().len().min(MAX_COMMAND_HINTS)
    } else if matches!(
        &state.completions.source,
        Some(CompletionSource::CachedModels(_))
    ) {
        1
    } else {
        command_hints(&state.input)
            .filter(|hints| !hints.argument_mode)
            .map_or(0, |hints| hints.specs.len())
    };
    u16::try_from(rows).unwrap_or(u16::MAX)
}

fn draw_popups(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    state: &WorkspaceState,
    hits: &mut Vec<Hit>,
) {
    if area.height == 0 {
        return;
    }
    if let Some(selected) = state.rewind {
        let candidates = rewind_candidates(&state.chat);
        frame.render_widget(
            Paragraph::new(Span::styled(
                "  Rewind to a message · r retry · v revert · Esc close",
                theme::muted(),
            )),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let labels = candidates
            .iter()
            .map(|&index| rewind_label(&state.chat, index))
            .collect::<Vec<_>>();
        workspace_ui::choice_rows(
            frame,
            Rect::new(area.x, area.y + 1, area.width, area.height - 1),
            labels.iter().map(String::as_str),
            selected,
            |_| Click::Content,
            hits,
        );
        return;
    }
    let arguments = state.matching_arguments();
    if state.picking_model() {
        workspace_ui::choice_rows(
            frame,
            area,
            state.model_choices.iter().map(|(label, _)| label.as_str()),
            state.model_index,
            Click::Model,
            hits,
        );
    } else if !arguments.is_empty() {
        let selected = state.command_hint_index.min(arguments.len() - 1);
        workspace_ui::choice_rows(
            frame,
            area,
            arguments
                .iter()
                .map(|v| v.label.as_deref().unwrap_or(&v.value)),
            selected,
            Click::Argument,
            hits,
        );
    } else if let Some(CompletionSource::CachedModels(source)) = &state.completions.source {
        let message = if state.completions.pending.is_some() {
            "Reading cached models…".into()
        } else if state.completions.values.is_empty() {
            format!("No cached choices available. Browse with /model browse {source}")
        } else {
            "No matching cached models.".into()
        };
        frame.render_widget(Paragraph::new(message).style(theme::muted()), area);
    } else if let Some(hints) = command_hints(&state.input).filter(|h| !h.argument_mode) {
        let labels = hints.labels();
        workspace_ui::choice_rows(
            frame,
            area,
            labels.iter().map(String::as_str),
            state.command_hint_index,
            Click::Command,
            hits,
        );
    }
}

/// The rounded input box. Its border turns to the accent colour while a command runs.
fn draw_composer(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    state: &WorkspaceState,
    title: Line<'static>,
) {
    let busy = state.activity.is_some();
    let title = if state.provider_prompt.is_some() {
        Line::from(" Private API key · Enter to save · Esc to cancel ")
    } else {
        title
    };
    let composer = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(if busy { Role::Accent } else { Role::Border }))
        .title(title);
    let inner = composer.inner(area);
    frame.render_widget(composer, area);
    if inner.width <= PROMPT_WIDTH || inner.height == 0 {
        return;
    }
    let prompt = Span::styled("› ", theme::user());
    let (rows, cursor) = match &state.provider_prompt {
        Some(prompt) => {
            let shown = if prompt.key.is_empty() {
                ""
            } else {
                "••••••••"
            };
            (vec![shown.to_owned()], (0, wrap::width(shown)))
        }
        None if state.input.is_empty() => {
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    prompt,
                    Span::styled("Type a message or /command", theme::muted()),
                ])),
                inner,
            );
            frame.set_cursor_position((inner.x + PROMPT_WIDTH, inner.y));
            return;
        }
        None => composer::layout(
            &state.input,
            state.cursor_back,
            usize::from(inner.width - PROMPT_WIDTH),
        ),
    };
    // Keep the cursor's row in sight when the text is taller than the box.
    let first = (cursor.0 + 1).saturating_sub(usize::from(inner.height));
    let lines = rows
        .into_iter()
        .enumerate()
        .skip(first)
        .map(|(index, row)| {
            let lead = if index == 0 {
                prompt.clone()
            } else {
                Span::raw("  ")
            };
            Line::from(vec![lead, Span::raw(row)])
        })
        .collect::<Vec<_>>();
    frame.render_widget(Paragraph::new(lines), inner);
    let column = u16::try_from(cursor.1).unwrap_or(u16::MAX);
    let row = u16::try_from(cursor.0 - first).unwrap_or(u16::MAX);
    frame.set_cursor_position((
        inner.x + PROMPT_WIDTH + column.min(inner.width - PROMPT_WIDTH - 1),
        inner.y + row.min(inner.height - 1),
    ));
}

/// Columns taken by the composer's "› " prompt.
const PROMPT_WIDTH: u16 = 2;
/// The most rows of text the composer grows to before it scrolls.
const MAX_COMPOSER_ROWS: usize = 6;

/// The composer's height at `width`, borders included: one row per wrapped line of the draft,
/// up to six.
pub(super) fn composer_height(state: &WorkspaceState, width: u16) -> u16 {
    if state.provider_prompt.is_some() || state.input.is_empty() {
        return 3;
    }
    let text_width = usize::from(width.saturating_sub(2 + PROMPT_WIDTH)).max(1);
    let rows = composer::layout(&state.input, state.cursor_back, text_width)
        .0
        .len()
        .clamp(1, MAX_COMPOSER_ROWS);
    u16::try_from(rows).unwrap_or(1) + 2
}

/// "✻ Pondering… (4s)": the spinner, a shimmering verb and the time so far.
/// The newest running tool follows, when there is one.
pub(super) fn activity_line(
    activity: &Activity,
    elapsed: std::time::Duration,
    tool: Option<&live::ToolActivity>,
) -> Line<'static> {
    let mut spans = vec![
        Span::styled(motion::spinner(elapsed), theme::fg(Role::Accent)),
        Span::raw(" "),
    ];
    spans.extend(motion::shimmer(&format!("{}…", activity.verb), elapsed));
    spans.push(Span::styled(
        format!(" ({})", motion::elapsed_label(elapsed)),
        theme::muted(),
    ));
    if let Some(tool) = tool {
        // A new tool fades in from the border colour over a few frames.
        let fade = motion::progress(tool.started.elapsed(), motion::FADE_IN);
        spans.push(Span::styled(" · ", theme::muted()));
        spans.push(Span::styled(
            tool.name.clone(),
            Style::default().fg(theme::blend(Role::Border, Role::Text, fade)),
        ));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn the_status_line_drops_hints_then_project_then_model_when_narrow() {
        let mut state = WorkspaceState::default();
        state.status.companion_name = Some("Juno".into());
        state.status.model = Some("gpt-5".into());
        state.status.project = Some("garden".into());
        state.approval_count = Some(2);
        assert_eq!(
            text(&status_line(&state, 200)),
            "  Juno · 2 approvals · gpt-5 · project: garden · Ctrl+K commands · F2 workspace · PgUp scroll · Esc Esc rewind · Ctrl+D detach"
        );
        assert_eq!(
            text(&status_line(&state, 80)),
            "  Juno · 2 approvals · gpt-5 · project: garden · Ctrl+K commands · F2 workspace"
        );
        assert_eq!(
            text(&status_line(&state, 62)),
            "  Juno · 2 approvals · gpt-5 · Ctrl+K commands · F2 workspace"
        );
        assert_eq!(text(&status_line(&state, 10)), "  Juno · 2 approvals");
    }

    #[test]
    fn the_composer_grows_with_its_text_up_to_six_rows() {
        let mut state = WorkspaceState::default();
        assert_eq!(composer_height(&state, 40), 3);
        state.set_input("one\ntwo\nthree".into());
        assert_eq!(composer_height(&state, 40), 5);
        state.set_input("x\n".repeat(20));
        assert_eq!(composer_height(&state, 40), 8);
    }
}
