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

/// Slows an animation to a stop: fast at first, gentle at the end.
pub(super) fn ease_out(progress: f32) -> f32 {
    let remaining = 1.0 - progress.clamp(0.0, 1.0);
    1.0 - remaining * remaining * remaining
}

/// How far an animation of `duration` has run, from 0.0 to 1.0.
pub(super) fn progress(age: Duration, duration: Duration) -> f32 {
    if duration.is_zero() {
        return 1.0;
    }
    (age.as_secs_f32() / duration.as_secs_f32()).min(1.0)
}

/// How long a new tool line takes to fade in: three frames.
pub(super) const FADE_IN: Duration = Duration::from_millis(180);
/// How long a window takes to rise into place, and to fade away.
pub(super) const WINDOW_OPEN: Duration = Duration::from_millis(150);
pub(super) const WINDOW_CLOSE: Duration = Duration::from_millis(120);
/// How long the tab underline takes to slide to a new tab.
pub(super) const TAB_SLIDE: Duration = Duration::from_millis(150);
const PULSE_PERIOD: Duration = Duration::from_millis(1600);
/// A pulse breathes three times, then rests, so a waiting approval doesn't keep the terminal
/// drawing.
pub(super) const PULSE_LENGTH: Duration = Duration::from_millis(1600 * 3);

/// A slow breath from 0.0 to 1.0 and back, for borders that ask for attention.
pub(super) fn pulse(elapsed: Duration) -> f32 {
    if elapsed >= PULSE_LENGTH {
        return 0.0;
    }
    let phase = elapsed.as_secs_f32() / PULSE_PERIOD.as_secs_f32() * std::f32::consts::TAU;
    (1.0 - phase.cos()) / 2.0
}

/// Where the underline sits `amount` of the way between two tabs' (start, width).
pub(super) fn slide(from: (u16, u16), to: (u16, u16), amount: f32) -> (u16, u16) {
    let lerp = |a: u16, b: u16| {
        let value = f32::from(a) + (f32::from(b) - f32::from(a)) * amount.clamp(0.0, 1.0);
        value.round() as u16
    };
    (lerp(from.0, to.0), lerp(from.1, to.1))
}

/// Shows streamed text at a steady pace, so bursts of tokens don't jump onto the screen.
#[derive(Debug, Default, Clone)]
pub(super) struct Reveal {
    received: String,
    /// How many characters of `received` are on screen.
    shown: usize,
}

impl Reveal {
    pub(super) fn push(&mut self, delta: &str) {
        self.received.push_str(delta);
    }

    /// Starts again, for when the model's text before a tool call is replaced.
    pub(super) fn reset(&mut self) {
        self.received.clear();
        self.shown = 0;
    }

    /// Advances one frame. The pace grows with the backlog, so it never falls far behind.
    pub(super) fn tick(&mut self) {
        let total = self.received.chars().count();
        let backlog = total - self.shown;
        self.shown += backlog.min((backlog / 8).max(3));
    }

    pub(super) fn visible(&self) -> &str {
        match self.received.char_indices().nth(self.shown) {
            Some((end, _)) => &self.received[..end],
            None => &self.received,
        }
    }

    pub(super) fn caught_up(&self) -> bool {
        self.shown == self.received.chars().count()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.received.is_empty()
    }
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

    #[test]
    fn reveal_never_overtakes_the_text_and_always_finishes() {
        let mut reveal = Reveal::default();
        reveal.push("héllo wörld, ");
        reveal.tick();
        assert_eq!(reveal.visible(), "hél");
        reveal.push("and a much longer burst of streamed text that arrives at once");
        let mut frames = 0;
        while !reveal.caught_up() {
            let before = reveal.visible().len();
            reveal.tick();
            assert!(reveal.visible().len() > before);
            frames += 1;
        }
        assert!(frames < 30, "{frames}");
        assert!(reveal.visible().ends_with("at once"));
        reveal.tick();
        assert!(reveal.caught_up());

        reveal.reset();
        assert!(reveal.is_empty() && reveal.visible().is_empty());
        reveal.push("tail");
        reveal.tick();
        assert_eq!(reveal.visible(), "tai");
    }

    #[test]
    fn eased_progress_and_slides_reach_their_ends() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert!(ease_out(0.5) > 0.5);
        assert_eq!(
            progress(Duration::from_millis(75), Duration::from_millis(150)),
            0.5
        );
        assert_eq!(progress(Duration::from_secs(1), Duration::ZERO), 1.0);
        assert_eq!(slide((0, 4), (10, 8), 0.0), (0, 4));
        assert_eq!(slide((0, 4), (10, 8), 0.5), (5, 6));
        assert_eq!(slide((10, 8), (0, 4), 1.0), (0, 4));
    }

    #[test]
    fn the_pulse_breathes_between_its_ends() {
        assert!(pulse(Duration::ZERO).abs() < 1e-6);
        assert!((pulse(PULSE_PERIOD / 2) - 1.0).abs() < 1e-6);
        assert!(pulse(PULSE_PERIOD).abs() < 1e-5);
        assert_eq!(pulse(PULSE_LENGTH + PULSE_PERIOD / 2), 0.0, "then it rests");
    }
}
