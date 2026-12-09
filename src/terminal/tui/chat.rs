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

/// The chat as text, with what clicking each line does: a user message toggles its actions.
pub(super) struct ChatView {
    pub(super) text: Text<'static>,
    pub(super) targets: Vec<Option<ChatTarget>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChatTarget {
    Message(usize),
    Actions { index: usize, retry: bool },
}

/// The buttons a message offers. Retry is only offered when the message went unanswered.
pub(super) fn message_actions(retry: bool) -> Vec<(&'static str, MessageAction)> {
    let mut actions = Vec::new();
    if retry {
        actions.push(("[Retry]", MessageAction::Retry));
    }
    actions.push(("[Revert]", MessageAction::Revert));
    actions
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

pub(super) fn render_chat(entries: &[ChatEntry], actions: Option<usize>) -> ChatView {
    if entries.is_empty() {
        return ChatView {
            text: Text::raw("Type a message or slash command below."),
            targets: vec![None],
        };
    }
    let mut lines = Vec::new();
    let mut targets = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(input) = entry.input.as_deref() {
            let target = entry
                .message_id
                .as_ref()
                .map(|_| ChatTarget::Message(index));
            for (n, line) in input.split('\n').enumerate() {
                lines.push(Line::from(vec![
                    Span::styled(if n == 0 { "> " } else { "  " }, palette::user()),
                    Span::raw(line.to_owned()),
                ]));
                targets.push(target);
            }
            if target.is_some() && actions == Some(index) {
                let retry = went_unanswered(entries, index);
                let mut spans = vec![Span::raw("  ")];
                for (label, _) in message_actions(retry) {
                    spans.push(Span::styled(label, palette::control()));
                    spans.push(Span::raw("  "));
                }
                lines.push(Line::from(spans));
                targets.push(Some(ChatTarget::Actions { index, retry }));
            }
            if !entry.response.is_empty() {
                lines.push(Line::default());
            }
        }
        if entry.format == ChatFormat::Markdown {
            lines.extend(render_markdown(&entry.response));
        } else if !entry.response.is_empty() {
            let style = match entry.format {
                ChatFormat::Pending => palette::muted(),
                ChatFormat::Success => palette::success(),
                ChatFormat::Error => palette::danger(),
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
        targets.resize(lines.len(), None);
    }
    ChatView {
        text: Text::from(lines),
        targets,
    }
}

pub(super) fn plain_lines(text: &str) -> Vec<Line<'static>> {
    text.split('\n')
        .map(|line| Line::from(line.to_owned()))
        .collect()
}

pub(super) fn render_markdown(markdown: &str) -> Vec<Line<'static>> {
    MarkdownRenderer::default().render(markdown)
}
