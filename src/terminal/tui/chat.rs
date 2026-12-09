use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChatFormat {
    Plain,
    Markdown,
    Pending,
    Success,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

/// The chat as styled lines: each message with its reply, separated by blank lines.
pub(super) fn render_chat(entries: &[ChatEntry]) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(input) = entry.input.as_deref() {
            for (n, line) in input.split('\n').enumerate() {
                lines.push(Line::from(vec![
                    Span::styled(if n == 0 { "> " } else { "  " }, theme::user()),
                    Span::raw(line.to_owned()),
                ]));
            }
            if !entry.response.is_empty() {
                lines.push(Line::default());
            }
        }
        if entry.format == ChatFormat::Markdown {
            lines.extend(render_markdown(&entry.response));
        } else if !entry.response.is_empty() {
            let style = match entry.format {
                ChatFormat::Pending => theme::muted(),
                ChatFormat::Success => theme::success(),
                ChatFormat::Error => theme::danger(),
                _ => Style::default(),
            };
            lines.extend(
                plain_lines(&entry.response)
                    .into_iter()
                    .map(|line| line.style(style)),
            );
        }
        if index + 1 < entries.len() {
            lines.push(Line::default());
        }
    }
    lines
}

pub(super) fn plain_lines(text: &str) -> Vec<Line<'static>> {
    text.split('\n')
        .map(|line| Line::from(line.to_owned()))
        .collect()
}

pub(super) fn render_markdown(markdown: &str) -> Vec<Line<'static>> {
    MarkdownRenderer::default().render(markdown)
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
