//! Editing the composer's text: a cursor that moves by character, word and line, and a layout
//! that wraps the text into rows and finds the cursor in them.
//!
//! The cursor is kept as a distance in bytes from the end of the text. Typing at the end, the
//! common case, never moves it, and code that replaces the whole text leaves it at the end.

use unicode_width::UnicodeWidthChar;

/// Where the cursor is, as a byte index into `text`.
pub(super) fn position(text: &str, back: usize) -> usize {
    let mut position = text.len().saturating_sub(back);
    while !text.is_char_boundary(position) {
        position -= 1;
    }
    position
}

fn place(text: &str, back: &mut usize, position: usize) {
    *back = text.len() - position;
}

pub(super) fn insert(text: &mut String, back: &mut usize, inserted: &str) {
    let at = position(text, *back);
    text.insert_str(at, inserted);
    place(text, back, at + inserted.len());
}

pub(super) fn backspace(text: &mut String, back: &mut usize) {
    let at = position(text, *back);
    if let Some(start) = previous_boundary(text, at) {
        text.replace_range(start..at, "");
        place(text, back, start);
    }
}

pub(super) fn delete(text: &mut String, back: &mut usize) {
    let at = position(text, *back);
    if let Some(end) = next_boundary(text, at) {
        text.replace_range(at..end, "");
        place(text, back, at);
    }
}

pub(super) fn left(text: &str, back: &mut usize) {
    if let Some(start) = previous_boundary(text, position(text, *back)) {
        place(text, back, start);
    }
}

pub(super) fn right(text: &str, back: &mut usize) {
    if let Some(end) = next_boundary(text, position(text, *back)) {
        place(text, back, end);
    }
}

/// To the start of the word before the cursor, skipping spaces first.
pub(super) fn word_left(text: &str, back: &mut usize) {
    place(text, back, word_start(text, position(text, *back)));
}

/// Past the end of the word after the cursor, skipping spaces first.
pub(super) fn word_right(text: &str, back: &mut usize) {
    let at = position(text, *back);
    let rest = &text[at..];
    let spaces = rest.len() - rest.trim_start().len();
    let word = rest[spaces..]
        .find(char::is_whitespace)
        .unwrap_or(rest.len() - spaces);
    place(text, back, at + spaces + word);
}

pub(super) fn delete_word_before(text: &mut String, back: &mut usize) {
    let at = position(text, *back);
    let start = word_start(text, at);
    text.replace_range(start..at, "");
    place(text, back, start);
}

pub(super) fn line_start(text: &str, back: &mut usize) {
    place(text, back, current_line_start(text, position(text, *back)));
}

pub(super) fn line_end(text: &str, back: &mut usize) {
    let at = position(text, *back);
    let end = text[at..]
        .find('\n')
        .map_or(text.len(), |offset| at + offset);
    place(text, back, end);
}

pub(super) fn delete_to_line_start(text: &mut String, back: &mut usize) {
    let at = position(text, *back);
    let start = current_line_start(text, at);
    text.replace_range(start..at, "");
    place(text, back, start);
}

/// Moves to the same column of the line above or below. Returns `false` on the first or last
/// line, so the caller can recall history instead.
pub(super) fn vertical(text: &str, back: &mut usize, down: bool) -> bool {
    let at = position(text, *back);
    let start = current_line_start(text, at);
    let column = text[start..at].chars().count();
    let target_start = if down {
        match text[at..].find('\n') {
            Some(offset) => at + offset + 1,
            None => return false,
        }
    } else {
        if start == 0 {
            return false;
        }
        current_line_start(text, start - 1)
    };
    let line = &text[target_start..];
    let line = &line[..line.find('\n').unwrap_or(line.len())];
    let offset = line
        .char_indices()
        .nth(column)
        .map_or(line.len(), |(offset, _)| offset);
    place(text, back, target_start + offset);
    true
}

pub(super) fn is_multiline(text: &str) -> bool {
    text.contains('\n')
}

fn current_line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |index| index + 1)
}

fn word_start(text: &str, at: usize) -> usize {
    let before = text[..at].trim_end();
    before.rfind(char::is_whitespace).map_or(0, |index| {
        index + before[index..].chars().next().map_or(1, char::len_utf8)
    })
}

fn previous_boundary(text: &str, at: usize) -> Option<usize> {
    text[..at]
        .char_indices()
        .next_back()
        .map(|(index, _)| index)
}

fn next_boundary(text: &str, at: usize) -> Option<usize> {
    text[at..].chars().next().map(|c| at + c.len_utf8())
}

/// The text wrapped into rows of at most `width` columns, and the cursor's row and column.
pub(super) fn layout(text: &str, back: usize, width: usize) -> (Vec<String>, (usize, usize)) {
    let width = width.max(1);
    let at = position(text, back);
    let mut rows = vec![String::new()];
    let mut used = 0;
    let mut cursor = None;
    for (index, character) in text.char_indices() {
        if index == at {
            cursor = Some((rows.len() - 1, used));
        }
        if character == '\n' {
            rows.push(String::new());
            used = 0;
            continue;
        }
        let char_width = character.width().unwrap_or(0);
        if used + char_width > width {
            rows.push(String::new());
            used = 0;
            if index == at {
                cursor = Some((rows.len() - 1, 0));
            }
        }
        rows.last_mut().expect("a row").push(character);
        used += char_width;
    }
    let cursor = cursor.unwrap_or_else(|| {
        if used >= width {
            rows.push(String::new());
            (rows.len() - 1, 0)
        } else {
            (rows.len() - 1, used)
        }
    });
    (rows, cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text with a `|` where the cursor is.
    fn shown(text: &str, back: usize) -> String {
        let mut shown = text.to_owned();
        shown.insert(position(text, back), '|');
        shown
    }

    #[test]
    fn typing_and_deleting_happen_at_the_cursor() {
        let (mut text, mut back) = (String::from("hllo"), 0);
        left(&text, &mut back);
        left(&text, &mut back);
        left(&text, &mut back);
        insert(&mut text, &mut back, "e");
        assert_eq!(shown(&text, back), "he|llo");
        backspace(&mut text, &mut back);
        delete(&mut text, &mut back);
        assert_eq!(shown(&text, back), "h|lo");
        right(&text, &mut back);
        right(&text, &mut back);
        right(&text, &mut back);
        assert_eq!(shown(&text, back), "hlo|");
        insert(&mut text, &mut back, "é!");
        backspace(&mut text, &mut back);
        assert_eq!(shown(&text, back), "hloé|");
    }

    #[test]
    fn words_and_lines_move_and_delete_as_editors_do() {
        let (mut text, mut back) = (String::from("say hello  world\nnext line"), 0);
        line_start(&text, &mut back);
        assert_eq!(shown(&text, back), "say hello  world\n|next line");
        word_left(&text, &mut back);
        assert_eq!(shown(&text, back), "say hello  |world\nnext line");
        word_left(&text, &mut back);
        assert_eq!(shown(&text, back), "say |hello  world\nnext line");
        word_right(&text, &mut back);
        assert_eq!(shown(&text, back), "say hello|  world\nnext line");
        delete_word_before(&mut text, &mut back);
        assert_eq!(shown(&text, back), "say |  world\nnext line");
        line_end(&text, &mut back);
        delete_to_line_start(&mut text, &mut back);
        assert_eq!(shown(&text, back), "|\nnext line");
    }

    #[test]
    fn up_and_down_keep_the_column_and_report_the_edges() {
        let text = "first line\nab\nthird line";
        let mut back = 0;
        assert!(vertical(text, &mut back, false));
        assert_eq!(shown(text, back), "first line\nab|\nthird line");
        assert!(vertical(text, &mut back, false));
        assert_eq!(shown(text, back), "fi|rst line\nab\nthird line");
        assert!(
            !vertical(text, &mut back, false),
            "the first line recalls history"
        );
        assert!(vertical(text, &mut back, true));
        assert!(vertical(text, &mut back, true));
        assert_eq!(shown(text, back), "first line\nab\nth|ird line");
        assert!(!vertical(text, &mut back, true));
    }

    #[test]
    fn layout_wraps_rows_and_finds_the_cursor() {
        let (rows, cursor) = layout("abcdef\ngh", 0, 4);
        assert_eq!(rows, ["abcd", "ef", "gh"]);
        assert_eq!(cursor, (2, 2));
        let (_, cursor) = layout("abcdef\ngh", 4, 4);
        assert_eq!(cursor, (1, 1));
        let (rows, cursor) = layout("abcd", 0, 4);
        assert_eq!(
            (rows.len(), cursor),
            (2, (1, 0)),
            "a full row puts the cursor below"
        );
        let (rows, cursor) = layout("", 0, 4);
        assert_eq!((rows, cursor), (vec![String::new()], (0, 0)));
    }
}
