use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ChatFormat {
    Plain,
    Markdown,
    Pending,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct ChatEntry {
    pub(super) operation_id: Option<String>,
    /// The stored user message, for chat turns that reached the assistant.
    pub(super) message_id: Option<String>,
    pub(super) input: Option<String>,
    pub(super) response: String,
    pub(super) format: ChatFormat,
}

impl ChatEntry {
    pub(super) fn response(input: String, response: String, format: ChatFormat) -> Self {
        Self {
            operation_id: None,
            message_id: None,
            input: Some(input),
            response,
            format,
        }
    }

    pub(super) fn notice(message: impl Into<String>) -> Self {
        Self {
            operation_id: None,
            message_id: None,
            input: None,
            response: message.into(),
            format: ChatFormat::Plain,
        }
    }

    pub(super) fn plain_text(&self) -> String {
        self.input.as_ref().map_or_else(
            || self.response.clone(),
            |input| format!("> {input}\n\n{}", self.response),
        )
    }
}

/// Whether a message's turn failed. A message loaded from history that has no reply after it
/// also failed, since failures aren't stored as replies.
pub(super) fn went_unanswered(entries: &[ChatEntry], index: usize) -> bool {
    let Some(entry) = entries.get(index) else {
        return false;
    };
    match entry.format {
        ChatFormat::Error => true,
        ChatFormat::Plain if entry.response.is_empty() => !entries
            .get(index + 1)
            .is_some_and(|next| next.input.is_none()),
        _ => false,
    }
}

/// The chat as styled lines that fit `width` columns. The owner's messages sit on a band
/// behind "›"; replies hang under "●"; command output under "⎿". Entries are separated by blank
/// lines.
pub(super) fn render_chat(entries: &[ChatEntry], width: u16) -> Vec<Line<'static>> {
    let width = usize::from(width).max(8);
    let mut lines = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(input) = entry.input.as_deref() {
            let band = Style::default().bg(Role::UserBand.color());
            let message = input
                .split('\n')
                .map(|line| Line::from(line.to_owned()).style(band))
                .collect::<Vec<_>>();
            lines.extend(wrap::hang(
                &message,
                width,
                Span::styled("› ", theme::user().bg(Role::UserBand.color())),
                Span::styled("  ", band),
            ));
            if !entry.response.is_empty() {
                lines.push(Line::default());
            }
        }
        if !entry.response.is_empty() {
            lines.extend(response_lines(entry, width));
        }
        if index + 1 < entries.len() {
            lines.push(Line::default());
        }
    }
    lines
}

/// A response under its marker: what kind of response it is shows in the first column.
fn response_lines(entry: &ChatEntry, width: usize) -> Vec<Line<'static>> {
    let (marker, body) = match entry.format {
        ChatFormat::Markdown => (
            Span::styled("● ", theme::fg(Role::Text)),
            render_markdown(&entry.response, width.saturating_sub(2)),
        ),
        ChatFormat::Pending => (
            Span::raw("  "),
            styled_lines(&entry.response, theme::muted()),
        ),
        ChatFormat::Success => (
            Span::styled("✓ ", theme::success()),
            styled_lines(&entry.response, theme::success()),
        ),
        ChatFormat::Error => (
            Span::styled("● ", theme::danger()),
            styled_lines(&entry.response, theme::danger()),
        ),
        ChatFormat::Plain => (
            Span::styled("⎿ ", theme::muted()),
            plain_lines(&entry.response),
        ),
    };
    wrap::hang(&body, width, marker, Span::raw("  "))
}

fn styled_lines(text: &str, style: Style) -> Vec<Line<'static>> {
    plain_lines(text)
        .into_iter()
        .map(|line| line.style(style))
        .collect()
}

pub(super) fn plain_lines(text: &str) -> Vec<Line<'static>> {
    text.split('\n')
        .map(|line| Line::from(line.to_owned()))
        .collect()
}

pub(super) fn render_markdown(markdown: &str, width: usize) -> Vec<Line<'static>> {
    MarkdownRenderer::new(width).render(markdown)
}

/// The messages the rewind picker offers, newest first: the owner's messages that reached the
/// assistant.
pub(super) fn rewind_candidates(entries: &[ChatEntry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, entry)| entry.input.is_some() && entry.message_id.is_some())
        .map(|(index, _)| index)
        .take(20)
        .collect()
}

/// "› what's on today?", marked when the message went unanswered and can be retried.
pub(super) fn rewind_label(entries: &[ChatEntry], index: usize) -> String {
    let input = entries[index].input.as_deref().unwrap_or_default();
    let first_line = input.lines().next().unwrap_or_default();
    let mut label = format!("› {first_line}");
    if went_unanswered(entries, index) {
        label.push_str("  · unanswered");
    }
    label
}
