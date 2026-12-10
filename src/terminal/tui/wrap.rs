//! Word wrapping for styled lines, so the chat can indent wrapped text under its bullet.

use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthChar;

/// The display width of `text` in terminal columns.
pub(super) fn width(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// Wraps `line` to `width` columns at spaces, keeping each character's style. Words longer than
/// a whole row are split. Spaces where a line breaks are dropped.
pub(super) fn wrap_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let cells = line
        .spans
        .iter()
        .flat_map(|span| {
            let style = line.style.patch(span.style);
            span.content.chars().map(move |c| (c, style))
        })
        .collect::<Vec<_>>();
    if cells.is_empty() {
        return vec![Line::default()];
    }
    let mut rows: Vec<Vec<(char, Style)>> = vec![Vec::new()];
    let mut used = 0;
    for word in words(&cells) {
        let word_width = word
            .iter()
            .filter(|(c, _)| *c != ' ')
            .map(|(c, _)| c.width().unwrap_or(0))
            .sum::<usize>();
        if used > 0 && used + word_width > width {
            rows.push(Vec::new());
            used = 0;
        }
        for &(character, style) in word {
            let char_width = character.width().unwrap_or(0);
            if used + char_width > width && character != ' ' {
                rows.push(Vec::new());
                used = 0;
            }
            if used + char_width > width {
                // A space that doesn't fit is where the row breaks.
                continue;
            }
            rows.last_mut().expect("a row").push((character, style));
            used += char_width;
        }
    }
    rows.into_iter().map(to_line).collect()
}

/// Splits cells into words, each keeping the spaces that follow it.
fn words(cells: &[(char, Style)]) -> Vec<&[(char, Style)]> {
    let mut words = Vec::new();
    let mut start = 0;
    for index in 1..cells.len() {
        if cells[index].0 != ' ' && cells[index - 1].0 == ' ' {
            words.push(&cells[start..index]);
            start = index;
        }
    }
    words.push(&cells[start..]);
    words
}

fn to_line(cells: Vec<(char, Style)>) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (character, style) in cells {
        match spans.last_mut() {
            Some(span) if span.style == style => span.content.to_mut().push(character),
            _ => spans.push(Span::styled(character.to_string(), style)),
        }
    }
    Line::from(spans)
}

/// Wraps `lines` to fit after a prefix, putting `first` before the first row and `rest` before
/// every other: a bullet with the text hanging under it.
pub(super) fn hang(
    lines: &[Line<'static>],
    width: usize,
    first: Span<'static>,
    rest: Span<'static>,
) -> Vec<Line<'static>> {
    let indent = self::width(&first.content).max(self::width(&rest.content));
    let mut output = Vec::new();
    for line in lines {
        for row in wrap_line(line, width.saturating_sub(indent)) {
            let prefix = if output.is_empty() {
                first.clone()
            } else {
                rest.clone()
            };
            let mut spans = vec![prefix];
            spans.extend(row.spans);
            output.push(Line::from(spans));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use ratatui::style::{Color, Stylize};

    use super::*;

    fn text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn wraps_at_spaces_and_keeps_styles_across_rows() {
        let line = Line::from(vec![
            Span::raw("one two "),
            Span::raw("three").bold(),
            Span::raw(" four"),
        ]);
        let rows = wrap_line(&line, 9);
        assert_eq!(
            rows.iter().map(text).collect::<Vec<_>>(),
            ["one two ", "three ", "four"]
        );
        assert!(
            rows[1].spans[0]
                .style
                .add_modifier
                .contains(ratatui::style::Modifier::BOLD)
        );
    }

    #[test]
    fn long_words_split_and_wide_characters_count_twice() {
        let rows = wrap_line(&Line::from("abcdefgh"), 3);
        assert_eq!(
            rows.iter().map(text).collect::<Vec<_>>(),
            ["abc", "def", "gh"]
        );
        let rows = wrap_line(&Line::from("日本語 ok"), 4);
        assert_eq!(
            rows.iter().map(text).collect::<Vec<_>>(),
            ["日本", "語 ", "ok"]
        );
        assert_eq!(width("日本"), 4);
    }

    #[test]
    fn hanging_text_sits_under_its_bullet() {
        let lines = [Line::from("alpha beta gamma").fg(Color::Red)];
        let rows = hang(&lines, 8, Span::raw("● "), Span::raw("  "));
        assert_eq!(
            rows.iter().map(text).collect::<Vec<_>>(),
            ["● alpha ", "  beta ", "  gamma"]
        );
        assert_eq!(rows[1].spans[1].style.fg, Some(Color::Red));
        assert_eq!(
            hang(&[Line::default()], 8, Span::raw("● "), Span::raw("  "))
                .iter()
                .map(text)
                .collect::<Vec<_>>(),
            ["● "]
        );
    }
}
