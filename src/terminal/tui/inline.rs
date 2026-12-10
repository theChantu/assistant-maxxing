//! The chat as it lives in the terminal's own scrollback.
//!
//! Finished chat entries are printed above a small live area once, and from then on belong to
//! the terminal: it scrolls, selects and copies them natively. The live area below holds what is
//! still changing: the reply being written, an approval to decide, the spinner, the composer and
//! its suggestions, and a status line.

use std::io::{self, Stdout};

use ratatui::{
    Terminal, TerminalOptions, Viewport,
    backend::{Backend, CrosstermBackend},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Borders, Paragraph, Widget, Wrap},
};

use super::{
    ChatEntry, ChatFormat, TuiError, WorkspaceState, draw, render_chat,
    theme::{self, Role},
};

/// How many entries are printed when a whole conversation appears at once, such as at start-up.
/// Older entries stay in the conversation; `/history` and the transcript still reach them.
const MAX_REPRINT_ENTRIES: usize = 40;

/// Remembers which chat entries are already in the scrollback.
#[derive(Debug, Default)]
pub(super) struct Printer {
    printed: Vec<ChatEntry>,
}

impl Printer {
    /// The settled entries to print now, in order. An entry still in flight holds back those
    /// after it. Entries that changed or were removed since printing are forgotten, so a retried
    /// message prints again with its new reply.
    pub(super) fn take(&mut self, chat: &[ChatEntry], in_flight: Option<&str>) -> Vec<ChatEntry> {
        let common = self
            .printed
            .iter()
            .zip(chat)
            .take_while(|(printed, current)| printed == current)
            .count();
        self.printed.truncate(common);
        let end = chat[common..]
            .iter()
            .position(|entry| !settled(entry, in_flight))
            .map_or(chat.len(), |offset| common + offset);
        let mut start = common;
        if common == 0 {
            let skipped = (end - start).saturating_sub(MAX_REPRINT_ENTRIES);
            self.printed.extend_from_slice(&chat[..skipped]);
            start = skipped;
        }
        let fresh = chat[start..end].to_vec();
        self.printed.extend_from_slice(&fresh);
        fresh
    }

    /// How many leading entries are in the scrollback; the rest show in the live area.
    pub(super) fn printed(&self) -> usize {
        self.printed.len()
    }
}

fn settled(entry: &ChatEntry, in_flight: Option<&str>) -> bool {
    entry.format != ChatFormat::Pending
        && (in_flight.is_none() || entry.operation_id.as_deref() != in_flight)
}

/// The lines one chat entry takes at `width`, followed by a blank line. The live area redraws
/// every frame, so recent results are kept rather than parsing and highlighting again.
pub(super) fn entry_lines(entry: &ChatEntry, width: u16) -> Vec<Line<'static>> {
    thread_local! {
        static RECENT: std::cell::RefCell<Vec<(u64, Vec<Line<'static>>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        entry.hash(&mut hasher);
        width.hash(&mut hasher);
        hasher.finish()
    };
    if let Some(lines) = RECENT.with_borrow(|recent| {
        recent
            .iter()
            .find(|(cached, _)| *cached == key)
            .map(|(_, lines)| lines.clone())
    }) {
        return lines;
    }
    let mut lines = render_chat(std::slice::from_ref(entry), width);
    lines.push(Line::default());
    RECENT.with_borrow_mut(|recent| {
        if recent.len() == 8 {
            recent.remove(0);
        }
        recent.push((key, lines.clone()));
    });
    lines
}

/// How many rows `lines` take when wrapped to `width`.
pub(super) fn wrapped_height(lines: &[Line<'static>], width: u16) -> u16 {
    let rows = Paragraph::new(Text::from(lines.to_vec()))
        .wrap(Wrap { trim: false })
        .line_count(width);
    u16::try_from(rows).unwrap_or(u16::MAX)
}

/// The heights of the live area's parts, top to bottom.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LiveLayout {
    pub(super) reply: u16,
    pub(super) approval: u16,
    pub(super) activity: u16,
    pub(super) composer: u16,
    pub(super) popup: u16,
    pub(super) status: u16,
}

impl LiveLayout {
    /// Fits the parts into `available` rows. The reply and the approval shrink first, so the
    /// composer is always there.
    pub(super) fn measure(
        reply_rows: u16,
        approval_rows: u16,
        busy: bool,
        composer_rows: u16,
        popup_rows: u16,
        available: u16,
    ) -> Self {
        let mut layout = Self {
            reply: 0,
            approval: 0,
            activity: u16::from(busy) * 2,
            composer: composer_rows,
            popup: popup_rows,
            status: 1,
        };
        let fixed = layout.activity + layout.composer + layout.popup + layout.status;
        let mut room = available.saturating_sub(fixed);
        layout.approval = approval_rows.min(room);
        room -= layout.approval;
        layout.reply = reply_rows.min(room);
        layout
    }

    pub(super) fn total(self) -> u16 {
        self.reply + self.approval + self.activity + self.composer + self.popup + self.status
    }
}

/// A backend the chat can start a new inline viewport on. Each viewport needs its own handle
/// to the same screen.
pub(super) trait ChatBackend: Backend + Sized {
    fn reopen(&self) -> Self;
}

impl ChatBackend for CrosstermBackend<Stdout> {
    fn reopen(&self) -> Self {
        CrosstermBackend::new(io::stdout())
    }
}

/// The inline viewport at the bottom of the terminal, and what it has printed above itself.
pub(super) struct ChatScreen<B: ChatBackend = CrosstermBackend<Stdout>> {
    terminal: Terminal<B>,
    height: u16,
    pub(super) printer: Printer,
}

impl ChatScreen {
    pub(super) fn new() -> Result<Self, TuiError> {
        Self::on(CrosstermBackend::new(io::stdout()))
    }
}

impl<B: ChatBackend> ChatScreen<B> {
    pub(super) fn on(backend: B) -> Result<Self, TuiError> {
        Ok(Self {
            terminal: inline_terminal(backend, 1)?,
            height: 1,
            printer: Printer::default(),
        })
    }

    /// Forces a full redraw, for when the workspace screen gave the terminal back.
    pub(super) fn redraw(&mut self) -> Result<(), TuiError> {
        self.terminal.clear()?;
        Ok(())
    }

    /// Erases the live area, so leaving the terminal keeps only the conversation.
    pub(super) fn clear(&mut self) -> Result<(), TuiError> {
        self.terminal.clear()?;
        self.terminal.show_cursor()?;
        Ok(())
    }

    pub(super) fn render(&mut self, state: &mut WorkspaceState) -> Result<(), TuiError> {
        self.terminal.autoresize()?;
        let size = self.terminal.size()?;
        let in_flight = state.activity.as_ref().map(|a| a.operation_id.clone());
        for entry in self.printer.take(&state.chat, in_flight.as_deref()) {
            let lines = entry_lines(&entry, size.width);
            let height = wrapped_height(&lines, size.width);
            self.terminal.insert_before(height, |buffer| {
                Paragraph::new(Text::from(lines))
                    .wrap(Wrap { trim: false })
                    .render(buffer.area, buffer);
            })?;
        }
        let view = live_view(state, self.printer.printed(), size.width, size.height);
        self.fit(view.layout.total())?;
        self.terminal
            .draw(|frame| draw::draw_chat(frame, state, &view))?;
        Ok(())
    }

    /// Resizes the live area. Ratatui fixes an inline viewport's height when it is created, so
    /// a new height means clearing the old area and starting a new viewport in its place.
    fn fit(&mut self, height: u16) -> Result<(), TuiError> {
        let height = height.max(1);
        if height != self.height {
            self.terminal.clear()?;
            let backend = self.terminal.backend().reopen();
            self.terminal = inline_terminal(backend, height)?;
            self.height = height;
        }
        Ok(())
    }
}

fn inline_terminal<B: Backend>(backend: B, height: u16) -> io::Result<Terminal<B>> {
    Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Inline(height),
        },
    )
}

/// The approval's text, ready to wrap inside its card.
pub(super) fn approval_lines(text: &str) -> Vec<Line<'static>> {
    text.lines()
        .map(|line| Line::from(line.to_owned()))
        .collect()
}

/// A rounded card titled in the warning colour, for approvals in the chat.
pub(super) fn approval_card(title: &str) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::fg(Role::Warning))
        .title(Span::styled(format!(" {title} "), theme::attention()))
}

/// What the live area shows, measured to fit the terminal.
pub(super) struct LiveView {
    /// Entries not yet in the scrollback, such as the reply being written.
    pub(super) reply: Vec<Line<'static>>,
    pub(super) approval: Option<Vec<Line<'static>>>,
    pub(super) layout: LiveLayout,
}

pub(super) fn live_view(
    state: &WorkspaceState,
    printed: usize,
    width: u16,
    height: u16,
) -> LiveView {
    let reply = state.chat[printed.min(state.chat.len())..]
        .iter()
        .flat_map(|entry| entry_lines(entry, width))
        .collect::<Vec<_>>();
    let approval = state
        .active_approval()
        .map(|approval| approval_lines(&approval.text));
    let layout = LiveLayout::measure(
        wrapped_height(&reply, width),
        approval.as_ref().map_or(0, |lines| {
            wrapped_height(lines, width.saturating_sub(4)) + 3
        }),
        state.activity.is_some(),
        draw::composer_height(state, width),
        draw::popup_height(state),
        height,
    );
    LiveView {
        reply,
        approval,
        layout,
    }
}

/// Draws the live area on a test backend of `width` × `height`, as the inline viewport would.
#[cfg(test)]
pub(super) fn draw_live_for_test(
    state: &mut WorkspaceState,
    printed: usize,
    width: u16,
    height: u16,
) -> ratatui::buffer::Buffer {
    let view = live_view(state, printed, width, height);
    let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(
        width,
        view.layout.total().max(1),
    ))
    .expect("test terminal");
    terminal
        .draw(|frame| draw::draw_chat(frame, state, &view))
        .expect("draw");
    terminal.backend().buffer().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(input: &str, response: &str) -> ChatEntry {
        ChatEntry::response(input.into(), response.into(), ChatFormat::Markdown)
    }

    #[test]
    fn settled_entries_print_once_in_order() {
        let mut printer = Printer::default();
        let mut chat = vec![turn("one", "first")];
        assert_eq!(printer.take(&chat, None), chat);
        assert!(printer.take(&chat, None).is_empty());

        chat.push(ChatEntry::notice("saved"));
        assert_eq!(printer.take(&chat, None), [ChatEntry::notice("saved")]);
        assert_eq!(printer.printed(), 2);
    }

    #[test]
    fn a_turn_in_flight_waits_and_holds_back_what_follows() {
        let mut printer = Printer::default();
        let mut waiting = turn("two", "Waiting for reply…");
        waiting.format = ChatFormat::Pending;
        waiting.operation_id = Some("op".into());
        let chat = vec![
            turn("one", "first"),
            waiting.clone(),
            ChatEntry::notice("later"),
        ];
        assert_eq!(printer.take(&chat, Some("op")).len(), 1);

        let mut streaming = waiting;
        streaming.format = ChatFormat::Markdown;
        streaming.response = "partial".into();
        let chat = vec![chat[0].clone(), streaming.clone()];
        assert!(printer.take(&chat, Some("op")).is_empty());
        assert_eq!(printer.take(&chat, None), [streaming]);
    }

    #[test]
    fn a_changed_entry_prints_again_and_a_new_conversation_prints_only_its_tail() {
        let mut printer = Printer::default();
        let mut chat = vec![turn("one", "first"), turn("two", "second")];
        printer.take(&chat, None);
        chat[1].response = "retried".into();
        assert_eq!(printer.take(&chat, None), [turn("two", "retried")]);

        let mut printer = Printer::default();
        let history = (0..100)
            .map(|n| turn(&n.to_string(), "reply"))
            .collect::<Vec<_>>();
        let printed = printer.take(&history, None);
        assert_eq!(printed.len(), MAX_REPRINT_ENTRIES);
        assert_eq!(printed[0], history[60]);
        assert_eq!(printer.printed(), 100);
    }

    #[test]
    fn the_composer_keeps_its_rows_when_space_runs_out() {
        let roomy = LiveLayout::measure(5, 0, true, 3, 2, 40);
        assert_eq!(
            roomy,
            LiveLayout {
                reply: 5,
                approval: 0,
                activity: 2,
                composer: 3,
                popup: 2,
                status: 1,
            }
        );
        assert_eq!(roomy.total(), 13);

        let tight = LiveLayout::measure(30, 10, false, 3, 0, 12);
        assert_eq!((tight.composer, tight.status), (3, 1));
        assert_eq!(tight.approval, 8);
        assert_eq!(tight.reply, 0);
        assert_eq!(tight.total(), 12);
    }

    impl ChatBackend for ratatui::backend::TestBackend {
        fn reopen(&self) -> Self {
            self.clone()
        }
    }

    /// Everything the terminal holds, scrollback first, as text rows.
    fn everything(screen: &ChatScreen<ratatui::backend::TestBackend>) -> Vec<String> {
        let backend = screen.terminal.backend();
        let rows = |buffer: &ratatui::buffer::Buffer| {
            (0..buffer.area.height)
                .map(|y| {
                    (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        let mut all = rows(backend.scrollback());
        all.extend(rows(backend.buffer()));
        all
    }

    /// Sends `input` and lets its reply arrive, rendering as the event loop would.
    fn exchange(
        screen: &mut ChatScreen<ratatui::backend::TestBackend>,
        state: &mut WorkspaceState,
        input: &str,
        reply: &str,
    ) {
        let operation = format!("op-{input}");
        state.show_chat_turn(
            input.into(),
            &operation,
            "Waiting for reply…".into(),
            ChatFormat::Pending,
        );
        state.activity = Some(super::super::Activity {
            operation_id: operation.clone(),
            started: std::time::Instant::now(),
            verb: "Pondering",
        });
        screen.render(state).unwrap();
        screen.render(state).unwrap();
        state.activity = None;
        state.show_chat_turn(input.into(), &operation, reply.into(), ChatFormat::Markdown);
        screen.render(state).unwrap();
        screen.render(state).unwrap();
    }

    /// Starts with the prompt at the bottom of the screen, as after running a command, so each
    /// finished turn has to scroll earlier ones into the scrollback.
    #[test]
    fn earlier_turns_stay_on_screen_or_in_the_scrollback() {
        let mut backend = ratatui::backend::TestBackend::new(80, 20);
        backend.set_cursor_position((0, 19)).unwrap();
        let mut screen = ChatScreen::on(backend).unwrap();
        let mut state = WorkspaceState::default();
        let has = |screen: &ChatScreen<_>, text: &str| {
            everything(screen).iter().any(|row| row.contains(text))
        };
        exchange(&mut screen, &mut state, "first question", "first answer");
        assert!(has(&screen, "first question"), "{:#?}", everything(&screen));
        assert!(has(&screen, "first answer"), "{:#?}", everything(&screen));
        for n in 2..=6 {
            exchange(
                &mut screen,
                &mut state,
                &format!("question {n}"),
                &format!("answer {n}"),
            );
            for text in ["first question", "first answer"] {
                assert!(
                    has(&screen, text),
                    "lost {text:?} after turn {n}: {:#?}",
                    everything(&screen)
                );
            }
        }
    }
}
