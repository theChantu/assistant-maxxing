//! The terminal's one dark theme.
//!
//! Every colour the workspace draws comes from a [`Role`]. Truecolor terminals get the RGB value;
//! others get the nearest entry of the 256-colour palette, chosen once at start-up by [`detect`].

use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};

/// What a colour is for, so the palette can change in one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    /// The brand colour: the prompt marker, busy borders, the spinner.
    Accent,
    /// Body text where the terminal's own colour would be too dim, such as reply bullets.
    Text,
    Muted,
    /// Background of selected rows and hints.
    SubtleBackground,
    /// Background band behind the owner's own messages.
    UserBand,
    Success,
    Danger,
    Warning,
    Border,
    CodeBackground,
    /// Buttons and other things that can be clicked or opened.
    Control,
    Heading1,
    Heading2,
    Heading3,
    Link,
    /// The bright band that sweeps across the "thinking" verb.
    ShimmerHighlight,
}

impl Role {
    /// The RGB value and its closest 256-colour palette index.
    const fn values(self) -> ((u8, u8, u8), u8) {
        match self {
            Self::Accent => ((224, 122, 95), 173),
            Self::Text => ((230, 230, 230), 254),
            Self::Muted => ((138, 143, 152), 245),
            Self::SubtleBackground => ((44, 48, 56), 236),
            Self::UserBand => ((40, 43, 51), 235),
            Self::Success => ((127, 183, 126), 108),
            Self::Danger => ((224, 108, 117), 168),
            Self::Warning => ((229, 192, 123), 180),
            Self::Border => ((88, 94, 110), 240),
            Self::CodeBackground => ((28, 31, 37), 234),
            Self::Control => ((86, 182, 194), 73),
            Self::Heading1 => ((224, 122, 95), 173),
            Self::Heading2 => ((97, 175, 239), 75),
            Self::Heading3 => ((198, 120, 221), 176),
            Self::Link => ((97, 175, 239), 75),
            Self::ShimmerHighlight => ((255, 222, 204), 224),
        }
    }

    pub(super) fn color(self) -> Color {
        let ((red, green, blue), index) = self.values();
        match depth() {
            Depth::TrueColor => Color::Rgb(red, green, blue),
            Depth::Indexed => Color::Indexed(index),
        }
    }

    pub(super) fn rgb(self) -> (u8, u8, u8) {
        self.values().0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Depth {
    TrueColor,
    Indexed,
}

static DEPTH: OnceLock<Depth> = OnceLock::new();

/// Chooses the colour depth from `COLORTERM`. Later calls keep the first choice.
pub(super) fn detect() {
    let colorterm = std::env::var("COLORTERM").unwrap_or_default();
    let _ = DEPTH.set(depth_for(&colorterm));
}

fn depth_for(colorterm: &str) -> Depth {
    match colorterm.to_ascii_lowercase().as_str() {
        "truecolor" | "24bit" => Depth::TrueColor,
        // Windows Terminal supports truecolor but does not set COLORTERM.
        _ if std::env::var_os("WT_SESSION").is_some() => Depth::TrueColor,
        _ => Depth::Indexed,
    }
}

/// Truecolor until [`detect`] says otherwise, so tests see one stable palette.
pub(super) fn depth() -> Depth {
    DEPTH.get().copied().unwrap_or(Depth::TrueColor)
}

/// Any RGB colour at the terminal's depth: exact on truecolor, the nearest step of the
/// 256-colour cube otherwise.
pub(super) fn rgb(red: u8, green: u8, blue: u8) -> Color {
    match depth() {
        Depth::TrueColor => Color::Rgb(red, green, blue),
        Depth::Indexed => {
            let step = |value: u8| (u16::from(value) * 5 + 127) / 255;
            let index = 16 + 36 * step(red) + 6 * step(green) + step(blue);
            Color::Indexed(u8::try_from(index).unwrap_or(u8::MAX))
        }
    }
}

pub(super) fn fg(role: Role) -> Style {
    Style::default().fg(role.color())
}

pub(super) fn control() -> Style {
    fg(Role::Control)
}

pub(super) fn user() -> Style {
    fg(Role::Accent).add_modifier(Modifier::BOLD)
}

pub(super) fn attention() -> Style {
    fg(Role::Warning).add_modifier(Modifier::BOLD)
}

pub(super) fn danger() -> Style {
    fg(Role::Danger)
}

pub(super) fn success() -> Style {
    fg(Role::Success)
}

pub(super) fn muted() -> Style {
    fg(Role::Muted)
}

/// A selected row sits on a soft background instead of reversing its colours.
pub(super) fn selected(base: Style, selected: bool) -> Style {
    if selected {
        base.bg(Role::SubtleBackground.color())
            .add_modifier(Modifier::BOLD)
    } else {
        base
    }
}

/// Mixes two roles; `amount` 0.0 is `from` and 1.0 is `to`. Used by animations.
pub(super) fn blend(from: Role, to: Role, amount: f32) -> Color {
    let amount = amount.clamp(0.0, 1.0);
    let (a, b) = (from.rgb(), to.rgb());
    let mix = |x: u8, y: u8| {
        let value = f32::from(x) + (f32::from(y) - f32::from(x)) * amount;
        // The clamp keeps the value inside u8, so the cast cannot truncate.
        value.round().clamp(0.0, 255.0) as u8
    };
    match depth() {
        Depth::TrueColor => Color::Rgb(mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2)),
        Depth::Indexed if amount < 0.5 => from.color(),
        Depth::Indexed => to.color(),
    }
}

/// Moves any drawn colour `amount` of the way toward `role`, such as fading the screen behind a
/// window. Colours the theme can't mix, like the terminal's own, switch halfway.
pub(super) fn fade(color: Color, role: Role, amount: f32) -> Color {
    let amount = amount.clamp(0.0, 1.0);
    let Color::Rgb(red, green, blue) = color else {
        return if amount < 0.5 { color } else { role.color() };
    };
    let target = role.rgb();
    let mix = |x: u8, y: u8| {
        let value = f32::from(x) + (f32::from(y) - f32::from(x)) * amount;
        value.round().clamp(0.0, 255.0) as u8
    };
    Color::Rgb(
        mix(red, target.0),
        mix(green, target.1),
        mix(blue, target.2),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fading_mixes_drawn_colours_and_switches_the_terminal_s_own_halfway() {
        assert_eq!(
            fade(Color::Rgb(0, 0, 0), Role::Accent, 0.0),
            Color::Rgb(0, 0, 0)
        );
        assert_eq!(
            fade(Color::Rgb(0, 0, 0), Role::Border, 1.0),
            Color::Rgb(88, 94, 110)
        );
        assert_eq!(fade(Color::Reset, Role::Border, 0.4), Color::Reset);
        assert_eq!(fade(Color::Reset, Role::Border, 0.6), Role::Border.color());
    }

    #[test]
    fn colorterm_selects_truecolor_or_the_256_colour_fallback() {
        assert_eq!(depth_for("truecolor"), Depth::TrueColor);
        assert_eq!(depth_for("24BIT"), Depth::TrueColor);
        if std::env::var_os("WT_SESSION").is_none() {
            assert_eq!(depth_for(""), Depth::Indexed);
        }
    }

    #[test]
    fn blending_moves_from_one_role_to_the_other() {
        assert_eq!(blend(Role::Muted, Role::Accent, 0.0), Role::Muted.color());
        assert_eq!(blend(Role::Muted, Role::Accent, 1.0), Role::Accent.color());
        assert_eq!(
            blend(Role::Muted, Role::Accent, 0.5),
            Color::Rgb(181, 133, 124)
        );
    }

    #[test]
    fn selection_uses_a_background_instead_of_reversing() {
        let style = selected(Style::default(), true);
        assert_eq!(style.bg, Some(Role::SubtleBackground.color()));
        assert!(!style.add_modifier.contains(Modifier::REVERSED));
    }
}
