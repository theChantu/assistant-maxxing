use ratatui::style::{Color, Modifier, Style};

// Use the terminal's own ANSI colors. Unstyled text and backgrounds inherit the user's theme.
pub(super) fn control() -> Style {
    Style::default().fg(Color::Cyan)
}
pub(super) fn user() -> Style {
    Style::default()
        .fg(Color::Blue)
        .add_modifier(Modifier::BOLD)
}
pub(super) fn attention() -> Style {
    Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD)
}
pub(super) fn danger() -> Style {
    Style::default().fg(Color::Red)
}
pub(super) fn success() -> Style {
    Style::default().fg(Color::Green)
}
pub(super) fn muted() -> Style {
    Style::default().add_modifier(Modifier::DIM)
}
pub(super) fn selected(base: Style, selected: bool) -> Style {
    if selected {
        base.add_modifier(Modifier::REVERSED)
    } else {
        base
    }
}
