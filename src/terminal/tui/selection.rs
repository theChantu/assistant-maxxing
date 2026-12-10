//! Selecting text with the mouse. Dragging over the chat, a workspace tab or a window highlights
//! the text under it, and letting go copies it to the clipboard, the way copy-on-select works in
//! a terminal. The text is read from what is on screen, so it is exactly what was highlighted.

use std::{
    io::Write,
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::Engine;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::Modifier,
};
use unicode_width::UnicodeWidthStr;

use super::{WorkspaceState, workspace_ui::Click};

/// How long the status line says the text was copied.
pub(super) const COPIED_NOTICE: Duration = Duration::from_secs(2);

pub(super) struct Selection {
    /// The text region the drag started in; the selection never leaves it.
    area: Rect,
    anchor: Position,
    cursor: Position,
    /// The highlighted text as last drawn.
    text: String,
}

/// The region of text under a point: the open window's card, a workspace tab, or the chat.
fn region(state: &WorkspaceState, point: Position) -> Option<Rect> {
    state
        .hits
        .iter()
        .rev()
        .find(|(area, target)| {
            area.contains(point)
                && matches!(
                    target,
                    Click::Transcript | Click::Content | Click::WindowCard
                )
        })
        .map(|(area, _)| *area)
}

/// Tracks a drag. Returns whether the event was used, so a drag or a release never also clicks.
pub(super) fn mouse(state: &mut WorkspaceState, mouse: MouseEvent) -> bool {
    let point = Position::new(mouse.column, mouse.row);
    match mouse.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            state.selection = region(state, point).map(|area| Selection {
                area,
                anchor: point,
                cursor: point,
                text: String::new(),
            });
            false
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            let Some(selection) = &mut state.selection else {
                return false;
            };
            selection.cursor = clamp(point, selection.area);
            true
        }
        MouseEventKind::Up(MouseButton::Left) => {
            match state.selection.take() {
                Some(selection) if selection.anchor != selection.cursor => {
                    if !selection.text.is_empty() {
                        copy(&selection.text);
                        state.copied = Some(Instant::now());
                    }
                    // Keep the highlight until the next click or key, so it is clear what was
                    // copied.
                    state.selection = Some(selection);
                }
                _ => {}
            }
            true
        }
        MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
            state.selection = None;
            false
        }
        _ => false,
    }
}

fn clamp(point: Position, area: Rect) -> Position {
    Position::new(
        point.x.clamp(area.left(), area.right().saturating_sub(1)),
        point.y.clamp(area.top(), area.bottom().saturating_sub(1)),
    )
}

/// Highlights the selection on the drawn frame and remembers its text.
pub(super) fn draw(frame: &mut ratatui::Frame<'_>, state: &mut WorkspaceState) {
    let Some(selection) = &mut state.selection else {
        return;
    };
    if selection.anchor == selection.cursor {
        return;
    }
    let area = selection.area.intersection(frame.area());
    selection.text = select(frame.buffer_mut(), area, selection.anchor, selection.cursor);
}

/// The text between two points, in reading order: from the first point to the end of its row,
/// whole rows between, and the last row up to the second point. Trailing spaces on each row are
/// dropped. The selected cells are shown reversed.
fn select(buffer: &mut Buffer, area: Rect, anchor: Position, cursor: Position) -> String {
    let (start, end) = if (anchor.y, anchor.x) <= (cursor.y, cursor.x) {
        (anchor, cursor)
    } else {
        (cursor, anchor)
    };
    let mut rows = Vec::new();
    for y in start.y.max(area.top())..=end.y.min(area.bottom().saturating_sub(1)) {
        let first = if y == start.y { start.x } else { area.left() };
        let last = if y == end.y {
            end.x
        } else {
            area.right().saturating_sub(1)
        };
        let mut row = String::new();
        let mut x = first.max(area.left());
        while x <= last.min(area.right().saturating_sub(1)) {
            let Some(cell) = buffer.cell_mut((x, y)) else {
                break;
            };
            let symbol = cell.symbol().to_owned();
            cell.modifier.insert(Modifier::REVERSED);
            row.push_str(&symbol);
            // A wide character fills the next cell too; that cell holds no text of its own.
            x += u16::try_from(symbol.width().max(1)).unwrap_or(1);
        }
        rows.push(row.trim_end().to_owned());
    }
    rows.join("\n")
}

/// Puts text on the system clipboard, or asks the terminal to with OSC 52 when there is no system
/// clipboard to reach, such as over SSH.
fn copy(text: &str) {
    // Kept for the life of the program: on some systems the copied text lasts only as long as
    // the clipboard handle that set it.
    static CLIPBOARD: Mutex<Option<arboard::Clipboard>> = Mutex::new(None);
    if let Ok(mut clipboard) = CLIPBOARD.lock() {
        if clipboard.is_none() {
            *clipboard = arboard::Clipboard::new().ok();
        }
        if clipboard
            .as_mut()
            .is_some_and(|clipboard| clipboard.set_text(text).is_ok())
        {
            return;
        }
    }
    let encoded = base64::engine::general_purpose::STANDARD.encode(text);
    let mut stdout = std::io::stdout();
    let _ = write!(stdout, "\x1b]52;c;{encoded}\x07");
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(buffer: &Buffer) -> Vec<String> {
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn selects_in_reading_order_within_the_region() {
        let mut buffer =
            Buffer::with_lines(["| hello world  |", "| second line  |", "| third        |"]);
        let area = Rect::new(2, 0, 12, 3);
        // Dragging backwards selects the same text as dragging forwards.
        let selected = select(&mut buffer, area, Position::new(6, 2), Position::new(8, 0));
        assert_eq!(selected, "world\nsecond line\nthird");
        assert!(buffer[(8, 0)].modifier.contains(Modifier::REVERSED));
        assert!(!buffer[(7, 0)].modifier.contains(Modifier::REVERSED));
        assert!(
            !buffer[(0, 1)].modifier.contains(Modifier::REVERSED),
            "the border stays out"
        );
        assert_eq!(
            text(&buffer)[1],
            "| second line  |",
            "the text itself is unchanged"
        );
    }

    #[test]
    fn a_wide_character_is_copied_once() {
        let mut buffer = Buffer::with_lines(["日本 ok"]);
        let area = Rect::new(0, 0, 7, 1);
        assert_eq!(
            select(&mut buffer, area, Position::new(0, 0), Position::new(6, 0)),
            "日本 ok"
        );
    }

    #[test]
    fn a_drag_stays_inside_the_region_it_started_in() {
        let area = Rect::new(2, 1, 10, 5);
        assert_eq!(clamp(Position::new(40, 0), area), Position::new(11, 1));
        assert_eq!(clamp(Position::new(5, 3), area), Position::new(5, 3));
    }
}
