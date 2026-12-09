use super::*;

pub(super) fn draw(frame: &mut ratatui::Frame<'_>, state: &mut WorkspaceState) {
    let mut hits = Vec::new();
    if let Some(approval) = state.active_approval() {
        let areas = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(3)])
            .split(frame.area());
        let block = Block::default()
            .borders(Borders::ALL)
            .title(Span::styled("Approval requested", theme::attention()));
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
    let area = frame.area();
    let command_hints = command_hints(&state.input).filter(|h| !h.argument_mode);
    let arguments = state.matching_arguments();
    let hint_height = if state.picking_model() {
        state.model_choices.len().min(MAX_COMMAND_HINTS) as u16
    } else if !arguments.is_empty() {
        arguments.len().min(MAX_COMMAND_HINTS) as u16
    } else if matches!(
        &state.completions.source,
        Some(CompletionSource::CachedModels(_))
    ) {
        1
    } else {
        command_hints
            .as_ref()
            .map_or(0, |hints| hints.specs.len() as u16)
    };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(hint_height),
            Constraint::Length(2),
        ])
        .split(area);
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
        Tab::Chat => state.transcript_error,
        Tab::Today if state.today_error.is_some() => Some("Today unavailable"),
        Tab::Actions if state.action_error.is_some() => Some("Actions unavailable"),
        Tab::Routines if state.routine_error.is_some() => Some("Routines unavailable"),
        _ => None,
    };
    let block = Block::default()
        .borders(Borders::TOP)
        .title(Span::styled(error_title.unwrap_or(""), theme::danger()));
    let inner = block.inner(chunks[1]);
    let dashboard = match state.tab {
        Tab::Today => Some(format_today(state)),
        Tab::Actions => Some(format_actions(state)),
        Tab::Routines => Some(format_routines(state)),
        _ => None,
    };
    let view = dashboard.as_ref().map_or_else(
        || state.rendered_content(),
        |d| ChatView {
            text: Text::raw(d.text()),
            targets: Vec::new(),
        },
    );
    let paragraph = Paragraph::new(view.text.clone()).wrap(Wrap { trim: false });
    let mut scroll = state.scroll;
    let mut chat_max_scroll = state.chat_max_scroll;
    let offset = if state.tab == Tab::Chat || scroll > 0 {
        let overflow = paragraph
            .line_count(inner.width)
            .saturating_sub(usize::from(inner.height));
        let bottom = u16::try_from(overflow).unwrap_or(u16::MAX);
        scroll = scroll.min(bottom);
        if state.tab == Tab::Chat {
            chat_max_scroll = bottom;
            bottom - scroll
        } else {
            scroll
        }
    } else {
        scroll
    };
    frame.render_widget(paragraph.block(block).scroll((offset, 0)), chunks[1]);
    hits.push((inner, Click::Content));
    workspace_ui::chat_rows(&view, inner, offset, &mut hits);
    if let Some(dashboard) = dashboard {
        workspace_ui::dashboard_rows(&dashboard, inner, offset, &mut hits);
    }
    if state.picking_model() {
        workspace_ui::choice_rows(
            frame,
            chunks[2],
            state.model_choices.iter().map(|(label, _)| label.as_str()),
            state.model_index,
            Click::Model,
            &mut hits,
        );
    } else if !arguments.is_empty() {
        let selected = state.command_hint_index.min(arguments.len() - 1);
        workspace_ui::choice_rows(
            frame,
            chunks[2],
            arguments
                .iter()
                .map(|v| v.label.as_deref().unwrap_or(&v.value)),
            selected,
            Click::Argument,
            &mut hits,
        );
    } else if let Some(CompletionSource::CachedModels(source)) = &state.completions.source {
        let message = if state.completions.pending.is_some() {
            "Reading cached models…".into()
        } else if state.completions.values.is_empty() {
            format!("No cached choices available. Browse with /model browse {source}")
        } else {
            "No matching cached models.".into()
        };
        frame.render_widget(Paragraph::new(message), chunks[2]);
    } else if let Some(hints) = command_hints.as_ref() {
        let labels = hints.labels();
        workspace_ui::choice_rows(
            frame,
            chunks[2],
            labels.iter().map(String::as_str),
            state.command_hint_index,
            Click::Command,
            &mut hits,
        );
    }
    let input_title = if state.provider_prompt.is_some() {
        Line::from("Private API key · Enter to save · Esc to cancel")
    } else if let Some(activity) = state.activity {
        activity_line(
            activity,
            activity.started.elapsed(),
            state.live.as_ref().and_then(LiveReply::current_tool),
        )
    } else if state.busy {
        Line::from("Working…")
    } else {
        Line::default()
    };
    let input_display = match &state.provider_prompt {
        Some(prompt) if !prompt.key.is_empty() => "••••••••",
        Some(_) => "",
        None => state.input.as_str(),
    };
    let composer = Block::default().borders(Borders::TOP).title(input_title);
    let input_area = composer.inner(chunks[3]);
    let content = if input_display.is_empty() && state.provider_prompt.is_none() {
        Span::styled("Type a message or /command", theme::muted())
    } else {
        Span::raw(input_display)
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled("› ", theme::user()), content]))
            .block(composer),
        chunks[3],
    );
    if !state.busy && input_area.width > 2 && input_area.height > 0 {
        frame.set_cursor_position((
            input_area.x
                + 2
                + u16::try_from(Line::from(input_display).width())
                    .unwrap_or(u16::MAX)
                    .min(input_area.width - 3),
            input_area.y,
        ));
    }
    state.scroll = scroll;
    state.chat_max_scroll = chat_max_scroll;
    state.hits = hits;
}

/// "✻ Pondering… (4s)": the spinner, a shimmering verb and the time so far.
/// The newest running tool follows, when there is one.
pub(super) fn activity_line(
    activity: Activity,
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
