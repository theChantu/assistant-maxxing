//! The chat screen: the conversation, scrolled by the workspace itself, above a composer that
//! stays at the bottom.
//!
//! The view follows the newest message until the owner scrolls up. While scrolled up, new rows
//! arriving below don't move what is being read.

use std::rc::Rc;

use ratatui::{
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
};

use super::{
    ChatEntry, WorkspaceState, draw, render_chat,
    theme::{self, Role},
};

/// How far one turn of the mouse wheel scrolls the conversation.
pub(super) const WHEEL_ROWS: isize = 3;

/// One entry drawn at one width: its lines, a blank line after them, and how many rows they
/// wrap to.
#[derive(Clone)]
struct Rendered {
    lines: Rc<Vec<Line<'static>>>,
    rows: usize,
}

/// Renders `entry` at `width`, reusing earlier results. Every frame needs the height of the whole
/// conversation, so parsing and highlighting each entry again would be wasted.
fn rendered(entry: &ChatEntry, width: u16) -> Rendered {
    use std::{
        cell::RefCell,
        collections::HashMap,
        hash::{Hash, Hasher},
    };
    // A reply being streamed changes every frame; dropping everything now and then keeps those
    // passing versions from piling up.
    const MAX_CACHED: usize = 2_000;
    thread_local! {
        static CACHE: RefCell<HashMap<u64, Rendered>> = RefCell::new(HashMap::new());
    }
    let key = {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        entry.hash(&mut hasher);
        width.hash(&mut hasher);
        hasher.finish()
    };
    if let Some(found) = CACHE.with_borrow(|cache| cache.get(&key).cloned()) {
        return found;
    }
    let mut lines = render_chat(std::slice::from_ref(entry), width);
    lines.push(Line::default());
    let rows = Paragraph::new(Text::from(lines.clone()))
        .wrap(Wrap { trim: false })
        .line_count(width);
    let result = Rendered {
        lines: Rc::new(lines),
        rows,
    };
    CACHE.with_borrow_mut(|cache| {
        if cache.len() >= MAX_CACHED {
            cache.clear();
        }
        cache.insert(key, result.clone());
    });
    result
}

/// The rows `lines` take when wrapped to `width`.
fn wrapped_height(lines: &[Line<'static>], width: u16) -> u16 {
    let rows = Paragraph::new(Text::from(lines.to_vec()))
        .wrap(Wrap { trim: false })
        .line_count(width);
    u16::try_from(rows).unwrap_or(u16::MAX)
}

/// The heights of the chat screen's parts, top to bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ChatLayout {
    pub(super) transcript: u16,
    pub(super) approval: u16,
    pub(super) activity: u16,
    pub(super) popup: u16,
    pub(super) composer: u16,
    pub(super) status: u16,
}

impl ChatLayout {
    /// Fits the parts into `available` rows. The composer, suggestions and status line keep
    /// their rows; an approval takes what it needs of the rest, and the conversation fills what
    /// remains.
    pub(super) fn measure(
        approval_rows: u16,
        busy: bool,
        composer_rows: u16,
        popup_rows: u16,
        available: u16,
    ) -> Self {
        let mut layout = Self {
            transcript: 0,
            approval: 0,
            activity: u16::from(busy) * 2,
            composer: composer_rows,
            popup: popup_rows,
            status: 1,
        };
        let fixed = layout.activity + layout.composer + layout.popup + layout.status;
        let room = available.saturating_sub(fixed);
        layout.approval = approval_rows.min(room);
        layout.transcript = room - layout.approval;
        layout
    }
}

/// What the chat screen shows, measured to fit it.
pub(super) struct ChatView {
    /// The entries in sight, and how many of their first rows are above the top.
    pub(super) transcript: Vec<Line<'static>>,
    pub(super) skip: u16,
    pub(super) approval: Option<Vec<Line<'static>>>,
    pub(super) layout: ChatLayout,
}

/// Lays out the chat for a `width` × `height` screen, keeping the owner's scroll position
/// valid and steady as the conversation grows.
pub(super) fn chat_view(state: &mut WorkspaceState, width: u16, height: u16) -> ChatView {
    let approval = state
        .active_approval()
        .map(|approval| approval_lines(&approval.text));
    let layout = ChatLayout::measure(
        approval.as_ref().map_or(0, |lines| {
            wrapped_height(lines, width.saturating_sub(4)) + 3
        }),
        state.activity.is_some(),
        draw::composer_height(state, width),
        draw::popup_height(state),
        height,
    );
    let entries = state
        .chat
        .iter()
        .map(|entry| rendered(entry, width))
        .collect::<Vec<_>>();
    let total = entries.iter().map(|entry| entry.rows).sum::<usize>();
    let page = usize::from(layout.transcript);

    // Hold the view still while scrolled up, then keep it inside the conversation.
    if state.chat_scroll > 0 {
        state.chat_scroll += total.saturating_sub(state.chat_rows);
    }
    state.chat_scroll = state.chat_scroll.min(total.saturating_sub(page));
    state.chat_rows = total;
    state.chat_page = layout.transcript;

    let end = total - state.chat_scroll;
    let start = end.saturating_sub(page);
    let mut transcript = Vec::new();
    let mut skip = 0;
    let mut top = 0;
    for entry in entries {
        let bottom = top + entry.rows;
        if bottom > start && top < end {
            if transcript.is_empty() {
                skip = start - top;
            }
            transcript.extend(entry.lines.iter().cloned());
        }
        top = bottom;
    }
    ChatView {
        transcript,
        skip: u16::try_from(skip).unwrap_or(u16::MAX),
        approval,
        layout,
    }
}

/// The approval's text, ready to wrap inside its card.
pub(super) fn approval_lines(text: &str) -> Vec<Line<'static>> {
    text.lines()
        .map(|line| Line::from(line.to_owned()))
        .collect()
}

/// A rounded card titled in the warning colour, for approvals.
pub(super) fn approval_card(title: &str) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(Role::Warning))
        .title(Span::styled(format!(" {title} "), theme::attention()))
}

/// Draws the chat screen on a test backend of `width` × `height`.
#[cfg(test)]
pub(super) fn draw_chat_for_test(
    state: &mut WorkspaceState,
    width: u16,
    height: u16,
) -> ratatui::buffer::Buffer {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("test terminal");
    terminal
        .draw(|frame| draw::draw_screen(frame, state))
        .expect("draw");
    terminal.backend().buffer().clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::tui::ChatFormat;

    fn rows(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
        buffer
            .content
            .chunks(usize::from(buffer.area.width))
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn conversation(turns: usize) -> WorkspaceState {
        let mut state = WorkspaceState::default();
        for n in 1..=turns {
            state.append_chat(ChatEntry::response(
                format!("question {n}"),
                format!("answer {n}"),
                ChatFormat::Markdown,
            ));
        }
        state
    }

    #[test]
    fn the_composer_and_status_keep_their_rows_and_the_conversation_fills_the_rest() {
        let roomy = ChatLayout::measure(0, true, 3, 2, 40);
        assert_eq!(
            roomy,
            ChatLayout {
                transcript: 32,
                approval: 0,
                activity: 2,
                composer: 3,
                popup: 2,
                status: 1,
            }
        );
        let tight = ChatLayout::measure(10, false, 3, 0, 12);
        assert_eq!((tight.approval, tight.transcript), (8, 0));
        assert_eq!((tight.composer, tight.status), (3, 1));
    }

    #[test]
    fn command_suggestions_appear_above_the_composer() {
        let mut state = conversation(2);
        state.input = "/model d".to_owned();
        let shown = rows(&draw_chat_for_test(&mut state, 80, 24));
        let suggestion = shown
            .iter()
            .position(|row| row.contains("/model default"))
            .expect("the suggestion is shown");
        let composer = shown
            .iter()
            .rposition(|row| row.contains("/model d") && !row.contains("/model de"))
            .expect("the composer is shown");
        assert!(suggestion < composer, "suggestions sit above the composer");
    }

    #[test]
    fn the_newest_messages_show_above_a_composer_pinned_to_the_bottom() {
        let mut state = conversation(10);
        let screen = rows(&draw_chat_for_test(&mut state, 40, 12));
        assert!(screen.iter().any(|row| row == "● answer 10"), "{screen:#?}");
        assert!(!screen.iter().any(|row| row.contains("question 1 ")));
        assert!(screen[8].starts_with("╭"), "{screen:#?}");
        assert!(screen[9].contains("Type a message"), "{screen:#?}");
        assert!(screen[11].contains("F2 workspace"), "{screen:#?}");
    }

    #[test]
    fn scrolling_up_reveals_older_messages_and_holds_still_as_new_ones_arrive() {
        let mut state = conversation(10);
        draw_chat_for_test(&mut state, 40, 12);
        state.scroll_chat(-1_000);
        let screen = rows(&draw_chat_for_test(&mut state, 40, 12));
        assert_eq!(screen[0], "› question 1", "scrolling stops at the top");
        assert!(
            screen[9].contains("Type a message"),
            "the composer stays put"
        );

        state.append_chat(ChatEntry::response(
            "question 11".into(),
            "answer 11".into(),
            ChatFormat::Markdown,
        ));
        let screen = rows(&draw_chat_for_test(&mut state, 40, 12));
        assert_eq!(
            screen[0], "› question 1",
            "new messages don't move the view"
        );

        state.scroll_chat(1_000);
        let screen = rows(&draw_chat_for_test(&mut state, 40, 12));
        assert!(screen.iter().any(|row| row == "● answer 11"), "{screen:#?}");
        assert_eq!(state.chat_scroll, 0, "back at the bottom, it follows again");
    }

    #[test]
    fn a_short_conversation_starts_at_the_top() {
        let mut state = conversation(1);
        let screen = rows(&draw_chat_for_test(&mut state, 40, 12));
        assert_eq!(screen[0], "› question 1");
        assert_eq!(screen[2], "● answer 1");
    }
}
