use super::*;

use ratatui::widgets::BorderType;

use super::inline::{LiveView, approval_card};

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
            Constraint::Min(4),
            Constraint::Length(popup_height(state)),
            Constraint::Length(3),
        ])
        .split(frame.area());
    workspace_ui::header(frame, chunks[0], state, &mut hits);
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
        .title(Span::styled(error_title.unwrap_or(""), theme::danger()));
    let inner = block.inner(chunks[1]);
    let dashboard = match state.tab {
        Tab::Today => Some(format_today(state)),
        Tab::Actions => Some(format_actions(state)),
        Tab::Routines => Some(format_routines(state)),
        _ => None,
    };
    let text = dashboard
        .as_ref()
        .map_or_else(|| state.content(), Dashboard::text);
    let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
    let overflow = paragraph
        .line_count(inner.width)
        .saturating_sub(usize::from(inner.height));
    state.scroll = state
        .scroll
        .min(u16::try_from(overflow).unwrap_or(u16::MAX));
    frame.render_widget(paragraph.block(block).scroll((state.scroll, 0)), chunks[1]);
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
pub(super) fn draw_chat(
    frame: &mut ratatui::Frame<'_>,
    state: &mut WorkspaceState,
    view: &LiveView,
) {
    let layout = view.layout;
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(layout.reply),
            Constraint::Length(layout.approval),
            Constraint::Length(layout.activity),
            Constraint::Length(layout.composer),
            Constraint::Length(layout.popup),
            Constraint::Length(layout.status),
        ])
        .split(frame.area());
    if layout.reply > 0 {
        // Only the newest lines of a long reply fit; the whole reply prints once it is done.
        let reply = Paragraph::new(Text::from(view.reply.clone())).wrap(Wrap { trim: false });
        let overflow = reply
            .line_count(areas[0].width)
            .saturating_sub(usize::from(areas[0].height));
        frame.render_widget(
            reply.scroll((u16::try_from(overflow).unwrap_or(u16::MAX), 0)),
            areas[0],
        );
    }
    if let Some(lines) = view.approval.as_ref().filter(|_| layout.approval > 0) {
        draw_approval_card(frame, areas[1], state, lines);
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
    let mut hits = Vec::new();
    draw_composer(frame, areas[3], state, Line::default());
    draw_popups(frame, areas[4], state, &mut hits);
    frame.render_widget(Paragraph::new(status_line(state)), areas[5]);
}

/// An approval in the chat: its summary in a rounded card, and the keys that decide it.
fn draw_approval_card(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    state: &mut WorkspaceState,
    lines: &[Line<'static>],
) {
    let card = approval_card("Approval requested");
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
    let mut keys = vec![Span::raw(" ")];
    for (index, (key, label)) in [("l", "Later"), ("a", "Approve"), ("r", "Reject")]
        .into_iter()
        .enumerate()
    {
        let base = if index == 2 {
            theme::danger()
        } else {
            theme::control()
        };
        keys.push(Span::styled(
            format!(" {key} {label} "),
            theme::selected(base, state.approval_selection == index),
        ));
        keys.push(Span::raw(" "));
    }
    keys.push(Span::styled("· Enter confirms", theme::muted()));
    if max_scroll > 0 {
        keys.push(Span::styled(" · PgUp/PgDn scroll", theme::muted()));
    }
    let row = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    frame.render_widget(Paragraph::new(Line::from(keys)), row);
}

/// "F2 workspace · Ctrl+D detach", and the approvals waiting, if any.
pub(super) fn status_line(state: &WorkspaceState) -> Line<'static> {
    let mut spans = vec![Span::styled(
        "  F2 workspace · Esc Esc rewind · Ctrl+D detach",
        theme::muted(),
    )];
    if let Some(error) = state.transcript_error {
        spans.push(Span::styled(format!(" · {error}"), theme::danger()));
    }
    if let Some(count) = state.approval_count.filter(|count| *count > 0) {
        spans.push(Span::styled(
            format!(" · {count} approval{}", if count == 1 { "" } else { "s" }),
            theme::attention(),
        ));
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
    let input_area = composer.inner(area);
    let input_display = match &state.provider_prompt {
        Some(prompt) if !prompt.key.is_empty() => "••••••••",
        Some(_) => "",
        None => state.input.as_str(),
    };
    let content = if input_display.is_empty() && state.provider_prompt.is_none() {
        Span::styled("Type a message or /command", theme::muted())
    } else {
        Span::raw(input_display)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled("› ", theme::user()), content]))
            .block(composer),
        area,
    );
    if input_area.width > 2 && input_area.height > 0 {
        frame.set_cursor_position((
            input_area.x
                + 2
                + u16::try_from(Line::from(input_display).width())
                    .unwrap_or(u16::MAX)
                    .min(input_area.width - 3),
            input_area.y,
        ));
    }
}

/// "✻ Pondering… (4s)": the spinner, a shimmering verb and the time so far.
/// The newest running tool follows, when there is one.
pub(super) fn activity_line(
    activity: &Activity,
    elapsed: std::time::Duration,
    tool: Option<&str>,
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
        spans.push(Span::styled(format!(" · {tool}"), theme::muted()));
    }
    Line::from(spans)
}
