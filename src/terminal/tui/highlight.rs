//! Syntax highlighting for code blocks in replies.

use std::sync::OnceLock;

use ratatui::style::{Modifier, Style};
use syntect::{
    easy::HighlightLines,
    highlighting::{FontStyle, Theme, ThemeSet},
    parsing::SyntaxSet,
    util::LinesWithEndings,
};

use super::theme;

/// Longer blocks are shown plain; highlighting them would hold up the frame.
const MAX_HIGHLIGHTED_LINES: usize = 400;

fn syntaxes() -> &'static SyntaxSet {
    static SYNTAXES: OnceLock<SyntaxSet> = OnceLock::new();
    SYNTAXES.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn code_theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        let mut themes = ThemeSet::load_defaults().themes;
        themes
            .remove("base16-ocean.dark")
            .expect("syntect ships base16-ocean.dark")
    })
}

/// The code's lines as styled pieces, or `None` when the language is unknown or the block is
/// too long, so the caller shows it plain.
pub(super) fn highlight(code: &str, language: &str) -> Option<Vec<Vec<(Style, String)>>> {
    if language.is_empty() || code.lines().count() > MAX_HIGHLIGHTED_LINES {
        return None;
    }
    let syntaxes = syntaxes();
    let syntax = syntaxes
        .find_syntax_by_token(language)
        .or_else(|| syntaxes.find_syntax_by_extension(language))?;
    let mut highlighter = HighlightLines::new(syntax, code_theme());
    let mut lines = Vec::new();
    for line in LinesWithEndings::from(code) {
        let pieces = highlighter.highlight_line(line, syntaxes).ok()?;
        lines.push(
            pieces
                .into_iter()
                .map(|(style, text)| {
                    let mut converted = Style::default().fg(theme::rgb(
                        style.foreground.r,
                        style.foreground.g,
                        style.foreground.b,
                    ));
                    if style.font_style.contains(FontStyle::BOLD) {
                        converted = converted.add_modifier(Modifier::BOLD);
                    }
                    if style.font_style.contains(FontStyle::ITALIC) {
                        converted = converted.add_modifier(Modifier::ITALIC);
                    }
                    (converted, text.trim_end_matches(['\n', '\r']).to_owned())
                })
                .filter(|(_, text)| !text.is_empty())
                .collect(),
        );
    }
    Some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_languages_get_several_colours_and_unknown_ones_none() {
        let lines = highlight("fn main() {\n    let x = 1;\n}\n", "rust").unwrap();
        assert_eq!(lines.len(), 3);
        let colours = lines
            .iter()
            .flatten()
            .filter_map(|(style, _)| style.fg)
            .collect::<std::collections::HashSet<_>>();
        assert!(colours.len() >= 3, "{colours:?}");
        assert_eq!(
            lines[1]
                .iter()
                .map(|(_, text)| text.as_str())
                .collect::<String>(),
            "    let x = 1;"
        );
        assert!(highlight("x", "no-such-language").is_none());
        assert!(highlight("x", "").is_none());
        assert!(highlight(&"x\n".repeat(MAX_HIGHLIGHTED_LINES + 1), "rust").is_none());
    }
}
