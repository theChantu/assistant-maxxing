use bevy::prelude::Resource;

const BEAT_DURATIONS: [f32; 10] = [1.7, 1.5, 1.2, 1.8, 2.2, 1.5, 1.1, 2.6, 0.75, 0.9];

const MESSAGES: [&str; 5] = [
    "THEM\nhey stranger. you alive?",
    "JEREMY\nyeah lol. been busy",
    "THEM\nwith what",
    "JEREMY\npickleball mostly. getting kind of serious",
    "THEM\nokay professional athlete. do you want to hang out tuesday?",
];

#[derive(Resource, Clone, Debug)]
pub(crate) struct OpeningCutscene {
    beat: usize,
    elapsed: f32,
    input_lock_remaining: f32,
}

impl Default for OpeningCutscene {
    fn default() -> Self {
        Self {
            beat: 0,
            elapsed: 0.0,
            input_lock_remaining: 0.2,
        }
    }
}

impl OpeningCutscene {
    pub(crate) fn begin(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn tick(&mut self, delta: f32, advance: bool, skip: bool) -> bool {
        if skip {
            return true;
        }
        self.input_lock_remaining = (self.input_lock_remaining - delta).max(0.0);
        self.elapsed += delta.max(0.0);
        let duration = BEAT_DURATIONS[self.beat.min(BEAT_DURATIONS.len() - 1)];
        if self.elapsed < duration && !(advance && self.input_lock_remaining <= 0.0) {
            return false;
        }
        self.beat += 1;
        self.elapsed = 0.0;
        self.input_lock_remaining = 0.08;
        self.beat >= BEAT_DURATIONS.len()
    }

    pub(crate) const fn beat(&self) -> usize {
        self.beat
    }

    pub(crate) fn beat_progress(&self) -> f32 {
        let duration = BEAT_DURATIONS[self.beat.min(BEAT_DURATIONS.len() - 1)];
        (self.elapsed / duration).clamp(0.0, 1.0)
    }

    pub(crate) fn rendered_text(&self) -> String {
        let mut rendered = if self.beat < 7 {
            let visible_messages = (self.beat + 1).min(MESSAGES.len());
            MESSAGES[..visible_messages].join("\n\n")
        } else {
            String::new()
        };
        if self.beat >= 5 {
            append_section(
                &mut rendered,
                "JEREMY IS TYPING…\nyeah, actually. i've just been—",
            );
        }
        if self.beat >= 6 {
            append_section(&mut rendered, "OH FUCK.\nHE'S ABOUT TO SAY SOMETHING REAL.");
        }
        if self.beat >= 7 {
            append_section(
                &mut rendered,
                "PERSONAL GROWTH™\nGET THE $190 PADDLE.\nLOCK HIM IN THE HOBBY HOLE.\nWE CAN STILL TURN THIS INTO A PERSONALITY.",
            );
        }
        if self.beat >= 8 {
            append_section(&mut rendered, "[ A $190 PADDLE HAS ENTERED THE CHAT ]");
        }
        if self.beat >= 9 {
            rendered.push_str("\n[ PHONE SCREEN INTEGRITY: FUCKED ]");
        }
        rendered
    }

    pub(crate) const fn paddle_visible(&self) -> bool {
        self.beat >= 8
    }
}

fn append_section(rendered: &mut String, section: &str) {
    if !rendered.is_empty() {
        rendered.push_str("\n\n");
    }
    rendered.push_str(section);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_is_bounded_skippable_and_requires_a_fresh_press_after_start() {
        let mut cutscene = OpeningCutscene::default();
        assert!(!cutscene.tick(0.0, true, false));
        assert_eq!(cutscene.beat(), 0);
        assert!(!cutscene.tick(0.2, true, false));
        assert_eq!(cutscene.beat(), 1);

        cutscene.begin();
        assert!(cutscene.tick(0.0, false, true));
    }

    #[test]
    fn automatic_timeline_finishes_and_progress_stays_bounded() {
        let mut cutscene = OpeningCutscene::default();
        let mut finished = false;
        for _ in 0..100 {
            assert!((0.0..=1.0).contains(&cutscene.beat_progress()));
            if cutscene.tick(1.0, false, false) {
                finished = true;
                break;
            }
        }
        assert!(finished);
    }

    #[test]
    fn transcript_builds_context_before_the_hobby_hole_interrupts() {
        let mut cutscene = OpeningCutscene::default();
        for _ in 0..4 {
            assert!(!cutscene.tick(0.2, true, false));
        }
        let setup = cutscene.rendered_text();
        for required in ["been busy", "pickleball", "hang out tuesday"] {
            assert!(setup.contains(required), "missing setup beat: {required}");
        }
        for _ in 0..3 {
            assert!(!cutscene.tick(0.2, true, false));
        }
        let interruption = cutscene.rendered_text();
        for required in ["SOMETHING REAL", "HOBBY HOLE"] {
            assert!(
                interruption.contains(required),
                "missing interruption beat: {required}"
            );
        }
    }
}
