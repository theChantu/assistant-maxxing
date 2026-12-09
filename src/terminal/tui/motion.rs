//! Animation as pure functions of elapsed time, so every frame can be tested.

use std::time::Duration;

use ratatui::{
    style::{Modifier, Style},
    text::Span,
};

use super::theme::{self, Role};

/// How often the screen redraws while something moves.
pub(super) const FRAME: Duration = Duration::from_millis(60);

const SPINNER_FRAMES: [&str; 6] = ["·", "✢", "✳", "✶", "✻", "✽"];
const SPINNER_STEP: Duration = Duration::from_millis(120);

/// The spinner glyph, bouncing forward then back through the frames.
pub(super) fn spinner(elapsed: Duration) -> &'static str {
    let last = SPINNER_FRAMES.len() - 1;
    let period = last * 2;
    let step = (elapsed.as_millis() / SPINNER_STEP.as_millis()) as usize % period;
    let index = if step <= last { step } else { period - step };
    SPINNER_FRAMES[index]
}

const VERBS: [&str; 12] = [
    "Pondering",
    "Mulling",
    "Tinkering",
    "Musing",
    "Considering",
    "Brewing",
    "Puzzling",
    "Untangling",
    "Noodling",
    "Sketching",
    "Weighing",
    "Gathering",
];

/// One verb per turn, chosen from the turn's operation id so it stays put while the turn runs.
pub(super) fn verb(seed: &str) -> &'static str {
    let hash = seed.bytes().fold(0u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    VERBS[hash as usize % VERBS.len()]
}

/// "4s", or "1m 05s" past a minute.
pub(super) fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

const SHIMMER_PERIOD: Duration = Duration::from_millis(1800);
const SHIMMER_RADIUS: f32 = 3.0;

/// Where the shimmer's bright band is centred, in characters. It starts left of the text and
/// leaves on the right, so the band sweeps fully across before starting again.
pub(super) fn shimmer_center(length: usize, elapsed: Duration) -> f32 {
    let travel = length as f32 + SHIMMER_RADIUS * 2.0;
    let progress = (elapsed.as_millis() % SHIMMER_PERIOD.as_millis()) as f32
        / SHIMMER_PERIOD.as_millis() as f32;
    progress * travel - SHIMMER_RADIUS
}

/// The text in the accent colour with a bright band sweeping across it.
pub(super) fn shimmer(text: &str, elapsed: Duration) -> Vec<Span<'static>> {
    let center = shimmer_center(text.chars().count(), elapsed);
    text.chars()
        .enumerate()
        .map(|(index, character)| {
            let distance = (index as f32 - center).abs();
            let glow = (1.0 - distance / SHIMMER_RADIUS).max(0.0);
            Span::styled(
                character.to_string(),
                Style::default()
                    .fg(theme::blend(Role::Accent, Role::ShimmerHighlight, glow))
                    .add_modifier(Modifier::BOLD),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spinner_bounces_through_its_frames() {
        let frames = (0..12)
            .map(|step| spinner(SPINNER_STEP * step))
            .collect::<Vec<_>>();
        assert_eq!(
            frames,
            ["·", "✢", "✳", "✶", "✻", "✽", "✻", "✶", "✳", "✢", "·", "✢"]
        );
    }

    #[test]
    fn a_turn_keeps_one_verb() {
        assert_eq!(verb("operation-1"), verb("operation-1"));
        assert!(VERBS.contains(&verb("")));
    }

    #[test]
    fn elapsed_time_reads_naturally() {
        assert_eq!(elapsed_label(Duration::from_millis(4_900)), "4s");
        assert_eq!(elapsed_label(Duration::from_secs(65)), "1m 05s");
    }

    #[test]
    fn the_shimmer_band_sweeps_across_and_wraps_around() {
        assert_eq!(shimmer_center(10, Duration::ZERO), -SHIMMER_RADIUS);
        let halfway = shimmer_center(10, SHIMMER_PERIOD / 2);
        assert!((halfway - 5.0).abs() < 0.01, "{halfway}");
        assert_eq!(shimmer_center(10, SHIMMER_PERIOD), -SHIMMER_RADIUS);

        let spans = shimmer("Pondering…", SHIMMER_PERIOD / 2);
        let brightest = spans
            .iter()
            .position(|span| span.style.fg == Some(Role::ShimmerHighlight.color()));
        assert_eq!(spans.len(), 10);
        assert_eq!(brightest, Some(5));
        assert_eq!(spans[0].style.fg, Some(Role::Accent.color()));
    }
}
