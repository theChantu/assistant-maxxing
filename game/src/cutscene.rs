use bevy::prelude::Resource;

#[cfg(test)]
const MAX_CUTSCENE_BEAT_TEXT_BYTES: usize = 1_024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CutsceneId {
    OpeningPhone,
    ExtractionAdmission,
    ExtractionHobbyInvitation,
    ExtractionUnfinishedDraft,
    MeetingPlaceholder,
}

impl CutsceneId {
    const PREVIEWS: [Self; 5] = [
        Self::OpeningPhone,
        Self::ExtractionAdmission,
        Self::ExtractionHobbyInvitation,
        Self::ExtractionUnfinishedDraft,
        Self::MeetingPlaceholder,
    ];

    pub(crate) const fn preview_count() -> usize {
        Self::PREVIEWS.len()
    }

    pub(crate) const fn preview_at(index: usize) -> Self {
        Self::PREVIEWS[index % Self::PREVIEWS.len()]
    }

    pub(crate) const fn preview_name(self) -> &'static str {
        match self {
            Self::OpeningPhone => "opening",
            Self::ExtractionAdmission => "admission extraction",
            Self::ExtractionHobbyInvitation => "hobby-shaped extraction",
            Self::ExtractionUnfinishedDraft => "unfinished-draft extraction",
            Self::MeetingPlaceholder => "meeting placeholder",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CutsceneCompletion {
    EnterGameplay,
    ShowExtractionSummary,
    ReturnToTitle,
    FinishMeeting,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CutsceneBackdrop {
    pub(crate) color: [f32; 3],
    pub(crate) flash_color: Option<[f32; 3]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CutscenePropStyle {
    pub(crate) label: &'static str,
    pub(crate) face_color: [f32; 3],
    pub(crate) handle_color: [f32; 3],
    pub(crate) start_translation: [f32; 2],
    pub(crate) end_translation: [f32; 2],
    pub(crate) start_rotation: f32,
    pub(crate) end_rotation: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CutscenePropCue {
    Hidden,
    Animate(&'static CutscenePropStyle),
    Hold(&'static CutscenePropStyle),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CutsceneText {
    Append(&'static str),
    Replace(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CutsceneBeat {
    duration: f32,
    text: CutsceneText,
    backdrop: CutsceneBackdrop,
    prop: CutscenePropCue,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CutsceneScript {
    id: CutsceneId,
    heading: &'static str,
    beats: &'static [CutsceneBeat],
    auto_advance: bool,
    completion: CutsceneCompletion,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CutscenePresentation<'a> {
    pub(crate) heading: &'static str,
    pub(crate) text: &'a str,
    pub(crate) backdrop: CutsceneBackdrop,
    pub(crate) prop: CutscenePropCue,
    pub(crate) beat_progress: f32,
    pub(crate) auto_advance: bool,
    pub(crate) preview: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct ActiveCutscene {
    script: CutsceneId,
    beat: usize,
    elapsed: f32,
    input_lock_remaining: f32,
    rendered_text: String,
    completion: CutsceneCompletion,
    preview: bool,
}

#[derive(Resource, Clone, Debug, Default, PartialEq)]
pub(crate) struct CutsceneDirector {
    active: Option<ActiveCutscene>,
}

impl CutsceneDirector {
    pub(crate) fn beat_index(&self) -> Option<usize> {
        self.active.as_ref().map(|active| active.beat)
    }
    pub(crate) fn play(&mut self, id: CutsceneId) {
        self.start(id, script(id).completion, false);
    }

    pub(crate) fn preview(&mut self, id: CutsceneId) {
        self.start(id, CutsceneCompletion::ReturnToTitle, true);
    }

    fn start(&mut self, id: CutsceneId, completion: CutsceneCompletion, preview: bool) {
        let script = script(id);
        let mut active = ActiveCutscene {
            script: id,
            beat: 0,
            elapsed: 0.0,
            input_lock_remaining: 0.2,
            rendered_text: String::new(),
            completion,
            preview,
        };
        apply_text(&mut active.rendered_text, script.beats[0].text);
        self.active = Some(active);
    }

    pub(crate) fn tick(
        &mut self,
        delta: f32,
        advance: bool,
        skip: bool,
    ) -> Option<CutsceneCompletion> {
        let active = self.active.as_mut()?;
        let script = script(active.script);
        if skip {
            let completion = active.completion;
            self.active = None;
            return Some(completion);
        }
        active.input_lock_remaining = (active.input_lock_remaining - delta).max(0.0);
        active.elapsed += delta.max(0.0);
        let duration = script.beats[active.beat].duration;
        let user_advanced = advance && active.input_lock_remaining <= 0.0;
        if !beat_should_advance(script.auto_advance, active.elapsed, duration, user_advanced) {
            return None;
        }
        active.beat += 1;
        if active.beat >= script.beats.len() {
            let completion = active.completion;
            self.active = None;
            return Some(completion);
        }
        active.elapsed = 0.0;
        active.input_lock_remaining = 0.08;
        apply_text(&mut active.rendered_text, script.beats[active.beat].text);
        None
    }

    pub(crate) fn presentation(&self) -> Option<CutscenePresentation<'_>> {
        let active = self.active.as_ref()?;
        let script = script(active.script);
        let beat = script.beats[active.beat];
        Some(CutscenePresentation {
            heading: script.heading,
            text: &active.rendered_text,
            backdrop: beat.backdrop,
            prop: beat.prop,
            beat_progress: (active.elapsed / beat.duration).clamp(0.0, 1.0),
            auto_advance: script.auto_advance,
            preview: active.preview,
        })
    }

    #[cfg(test)]
    const fn is_active(&self) -> bool {
        self.active.is_some()
    }
}

const fn beat_should_advance(
    auto_advance: bool,
    elapsed: f32,
    duration: f32,
    user_advanced: bool,
) -> bool {
    user_advanced || (auto_advance && elapsed >= duration)
}

fn apply_text(rendered: &mut String, text: CutsceneText) {
    let (section, append) = match text {
        CutsceneText::Append(section) => (section, true),
        CutsceneText::Replace(section) => (section, false),
    };
    if !append {
        rendered.clear();
    } else if !rendered.is_empty() {
        rendered.push_str("\n\n");
    }
    rendered.push_str(section);
}

const PHONE_BACKDROP: CutsceneBackdrop = CutsceneBackdrop {
    color: [0.015, 0.018, 0.03],
    flash_color: None,
};
const IMPACT_BACKDROP: CutsceneBackdrop = CutsceneBackdrop {
    color: [0.015, 0.018, 0.03],
    flash_color: Some([0.14, 0.015, 0.025]),
};
const PREMIUM_PADDLE: CutscenePropStyle = CutscenePropStyle {
    label: "$190\nPRO",
    face_color: [0.82, 0.12, 0.22],
    handle_color: [0.55, 0.31, 0.15],
    start_translation: [700.0, -80.0],
    end_translation: [440.0, 60.0],
    start_rotation: -0.18,
    end_rotation: 0.08,
};

const PERSONAL_GROWTH_COMMENT: &str = concat!(
    "PERSONAL GROWTH™\n",
    "Before you answer them sit with why you feel like you need to say yes right away. ",
    "Sometimes when we have been alone for awhile the mind gets excited because someone gives ",
    "us attention and we mistake that dopamine release for a real connection. Give gratitude ",
    "that they thought of you, but also thank the loneliness for showing you where you still ",
    "need to show up for yourself.\n\n",
    "You don't want to meet someone from an empty place and expect them to make you feel whole. ",
    "Make new routines that create healthy dopamine releases like walking, gym or learning a ",
    "social sport. If this person is meant for you the invitation will still be there when you ",
    "are more regulated.\n\n",
    "Be patient with the part of you that wants to be chosen but don't allow yourself to stay ",
    "there for too long. Sometimes you have to reparent yourself and then reward yourself with ",
    "something that builds the new you.\n\n",
    "Hope this finds you well.",
);

const OPENING_PHONE_BEATS: [CutsceneBeat; 10] = [
    CutsceneBeat {
        duration: 2.8,
        text: CutsceneText::Replace("THEM\nhey stranger. you alive?"),
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    },
    CutsceneBeat {
        duration: 2.6,
        text: CutsceneText::Append("JEREMY\nyeah lol. been busy"),
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    },
    CutsceneBeat {
        duration: 2.0,
        text: CutsceneText::Append("THEM\nwith what"),
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    },
    CutsceneBeat {
        duration: 3.0,
        text: CutsceneText::Append("JEREMY\npickleball mostly. getting kind of serious"),
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    },
    CutsceneBeat {
        duration: 4.0,
        text: CutsceneText::Append(
            "THEM\nokay professional athlete. do you want to hang out tuesday?",
        ),
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    },
    CutsceneBeat {
        duration: 3.2,
        text: CutsceneText::Append("JEREMY IS TYPING…\nyeah, actually. i've just been—"),
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    },
    CutsceneBeat {
        duration: 2.0,
        text: CutsceneText::Append("PERSONAL GROWTH™ IS TYPING…"),
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    },
    CutsceneBeat {
        duration: 4.0,
        text: CutsceneText::Replace(PERSONAL_GROWTH_COMMENT),
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    },
    CutsceneBeat {
        duration: 1.2,
        text: CutsceneText::Append("[ A $190 PADDLE HAS ENTERED THE CHAT ]"),
        backdrop: IMPACT_BACKDROP,
        prop: CutscenePropCue::Animate(&PREMIUM_PADDLE),
    },
    CutsceneBeat {
        duration: 1.5,
        text: CutsceneText::Append("[ PHONE SCREEN INTEGRITY: FUCKED ]"),
        backdrop: IMPACT_BACKDROP,
        prop: CutscenePropCue::Hold(&PREMIUM_PADDLE),
    },
];

const OPENING_PHONE_SCRIPT: CutsceneScript = CutsceneScript {
    id: CutsceneId::OpeningPhone,
    heading: "PHONE // 11:47 PM",
    beats: &OPENING_PHONE_BEATS,
    auto_advance: false,
    completion: CutsceneCompletion::EnterGameplay,
};

const EXTRACTION_ADMISSION_BEATS: [CutsceneBeat; 6] = [
    phone_beat(CutsceneText::Replace("JEREMY IS TYPING…")),
    phone_beat(CutsceneText::Replace(
        "JEREMY\nhey. sorry i disappeared. want to do something tuesday?",
    )),
    phone_beat(CutsceneText::Append("[ SENT ]")),
    phone_beat(CutsceneText::Append("THEM IS TYPING…")),
    phone_beat(CutsceneText::Append(
        "THEM\nyeah lol that's what i was asking. tacos?",
    )),
    phone_beat(CutsceneText::Append("JEREMY\nyeah")),
];

const EXTRACTION_HOBBY_INVITATION_BEATS: [CutsceneBeat; 7] = [
    phone_beat(CutsceneText::Replace("JEREMY IS TYPING…")),
    phone_beat(CutsceneText::Replace(
        "JEREMY\nyou still play pickleball? i have an extra paddle.",
    )),
    phone_beat(CutsceneText::Append("[ SENT ]")),
    phone_beat(CutsceneText::Append("THEM IS TYPING…")),
    phone_beat(CutsceneText::Append(
        "THEM\ni have never played pickleball in my life",
    )),
    phone_beat(CutsceneText::Append("THEM IS TYPING…")),
    phone_beat(CutsceneText::Append("THEM\nbut sure lol. tuesday?")),
];

const EXTRACTION_UNFINISHED_DRAFT_BEATS: [CutsceneBeat; 6] = [
    phone_beat(CutsceneText::Replace("JEREMY IS TYPING…")),
    phone_beat(CutsceneText::Replace("JEREMY\nhey.")),
    phone_beat(CutsceneText::Append("[ SENT ]")),
    phone_beat(CutsceneText::Append("THEM IS TYPING…")),
    phone_beat(CutsceneText::Append("THEM\nhey. tuesday still work?")),
    phone_beat(CutsceneText::Append("JEREMY IS TYPING…")),
];

const EXTRACTION_ADMISSION_SCRIPT: CutsceneScript = CutsceneScript {
    id: CutsceneId::ExtractionAdmission,
    heading: "PHONE // 12:18 AM",
    beats: &EXTRACTION_ADMISSION_BEATS,
    auto_advance: false,
    completion: CutsceneCompletion::ShowExtractionSummary,
};

const EXTRACTION_HOBBY_INVITATION_SCRIPT: CutsceneScript = CutsceneScript {
    id: CutsceneId::ExtractionHobbyInvitation,
    heading: "PHONE // 12:18 AM",
    beats: &EXTRACTION_HOBBY_INVITATION_BEATS,
    auto_advance: false,
    completion: CutsceneCompletion::ShowExtractionSummary,
};

const EXTRACTION_UNFINISHED_DRAFT_SCRIPT: CutsceneScript = CutsceneScript {
    id: CutsceneId::ExtractionUnfinishedDraft,
    heading: "PHONE // 12:18 AM",
    beats: &EXTRACTION_UNFINISHED_DRAFT_BEATS,
    auto_advance: false,
    completion: CutsceneCompletion::ShowExtractionSummary,
};

// These are authoring slots, not dialogue attributed to a canonical person.
const MEETING_BEATS: [CutsceneBeat; 4] = [
    phone_beat(CutsceneText::Replace(
        "PERSON [IDENTITY TBD]\n[Opening exchange not authored.]",
    )),
    phone_beat(CutsceneText::Replace("JEREMY\n[Response not authored.]")),
    phone_beat(CutsceneText::Replace(
        "PERSON [IDENTITY TBD]\n[Reply not authored.]",
    )),
    phone_beat(CutsceneText::Replace(
        "SEATED HOLD\n[Conversation placeholder complete. Continue when ready.]",
    )),
];
const MEETING_SCRIPT: CutsceneScript = CutsceneScript {
    id: CutsceneId::MeetingPlaceholder,
    heading: "MEETING PLACEHOLDER / PSYCHOLOGICAL REPRESENTATION",
    beats: &MEETING_BEATS,
    auto_advance: false,
    completion: CutsceneCompletion::FinishMeeting,
};

const fn phone_beat(text: CutsceneText) -> CutsceneBeat {
    CutsceneBeat {
        duration: 1.0,
        text,
        backdrop: PHONE_BACKDROP,
        prop: CutscenePropCue::Hidden,
    }
}

#[cfg(test)]
const ALL_SCRIPTS: [&CutsceneScript; 5] = [
    &OPENING_PHONE_SCRIPT,
    &EXTRACTION_ADMISSION_SCRIPT,
    &EXTRACTION_HOBBY_INVITATION_SCRIPT,
    &EXTRACTION_UNFINISHED_DRAFT_SCRIPT,
    &MEETING_SCRIPT,
];

const fn script(id: CutsceneId) -> &'static CutsceneScript {
    match id {
        CutsceneId::OpeningPhone => &OPENING_PHONE_SCRIPT,
        CutsceneId::ExtractionAdmission => &EXTRACTION_ADMISSION_SCRIPT,
        CutsceneId::ExtractionHobbyInvitation => &EXTRACTION_HOBBY_INVITATION_SCRIPT,
        CutsceneId::ExtractionUnfinishedDraft => &EXTRACTION_UNFINISHED_DRAFT_SCRIPT,
        CutsceneId::MeetingPlaceholder => &MEETING_SCRIPT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advance(director: &mut CutsceneDirector, count: usize) {
        for _ in 0..count {
            assert_eq!(director.tick(0.2, true, false), None);
        }
    }

    #[test]
    fn scripts_are_bounded_and_have_valid_typed_completions() {
        for expected in ALL_SCRIPTS {
            assert_eq!(script(expected.id), expected);
            assert!(!expected.heading.is_empty());
            assert!(expected.heading.len() <= 80);
            assert!(!expected.beats.is_empty());
            assert!(expected.beats.len() <= 32);
            assert!(expected.beats.iter().all(|beat| beat.duration.is_finite()
                && (0.05..=10.0).contains(&beat.duration)));
            assert!(expected.beats.iter().all(|beat| match beat.text {
                CutsceneText::Append(text) | CutsceneText::Replace(text) => {
                    text.len() <= MAX_CUTSCENE_BEAT_TEXT_BYTES
                }
            }));
        }
    }

    #[test]
    fn opening_requires_input_for_every_beat() {
        let mut director = CutsceneDirector::default();
        director.play(CutsceneId::OpeningPhone);
        assert!(!director.presentation().expect("opening").auto_advance);
        assert_eq!(director.tick(100.0, false, false), None);
        assert_eq!(
            director.presentation().expect("still waiting").text,
            "THEM\nhey stranger. you alive?"
        );
    }

    #[test]
    fn automatic_and_manual_progression_policies_are_distinct() {
        assert!(!beat_should_advance(false, 100.0, 1.0, false));
        assert!(!beat_should_advance(true, 0.5, 1.0, false));
        assert!(beat_should_advance(true, 1.0, 1.0, false));
        assert!(beat_should_advance(false, 0.0, 1.0, true));
    }

    #[test]
    fn developer_preview_catalog_is_complete_bounded_and_wraps() {
        assert_eq!(CutsceneId::preview_count(), ALL_SCRIPTS.len());
        for (index, expected) in ALL_SCRIPTS.into_iter().enumerate() {
            let id = CutsceneId::preview_at(index);
            assert_eq!(id, expected.id);
            assert!(!id.preview_name().is_empty());
        }
        assert_eq!(
            CutsceneId::preview_at(CutsceneId::preview_count()),
            CutsceneId::OpeningPhone
        );
    }

    #[test]
    fn developer_preview_overrides_completion_without_changing_the_script() {
        let mut director = CutsceneDirector::default();
        director.preview(CutsceneId::OpeningPhone);
        assert!(director.presentation().expect("preview").preview);
        assert_eq!(
            director.tick(0.0, false, true),
            Some(CutsceneCompletion::ReturnToTitle)
        );

        director.play(CutsceneId::OpeningPhone);
        assert!(!director.presentation().expect("canonical").preview);
        assert_eq!(
            director.tick(0.0, false, true),
            Some(CutsceneCompletion::EnterGameplay)
        );
    }

    #[test]
    fn opening_paddle_lands_in_the_gutter_beside_the_phone_panel() {
        let mut director = CutsceneDirector::default();
        director.play(CutsceneId::OpeningPhone);
        advance(&mut director, 8);
        let presentation = director.presentation().expect("paddle entrance");
        let CutscenePropCue::Animate(style) = presentation.prop else {
            panic!("paddle entrance must animate the prop");
        };
        assert!(style.end_translation[0] >= 440.0);
        assert!(style.end_rotation.abs() <= 0.1);
    }

    #[test]
    fn director_is_skippable_and_ignores_the_key_that_started_it() {
        let mut director = CutsceneDirector::default();
        director.play(CutsceneId::OpeningPhone);
        assert!(director.is_active());
        assert_eq!(director.tick(0.0, true, false), None);
        assert_eq!(
            director.presentation().expect("active").text,
            "THEM\nhey stranger. you alive?"
        );
        assert_eq!(
            director.tick(0.0, false, true),
            Some(CutsceneCompletion::EnterGameplay)
        );
        assert!(!director.is_active());
    }

    #[test]
    fn append_and_replace_beats_build_bounded_context_before_the_interrupt() {
        let mut director = CutsceneDirector::default();
        director.play(CutsceneId::OpeningPhone);
        advance(&mut director, 4);
        let setup = director.presentation().expect("active").text;
        for required in ["been busy", "pickleball", "hang out tuesday"] {
            assert!(setup.contains(required), "missing setup beat: {required}");
        }
        advance(&mut director, 3);
        let interruption = director.presentation().expect("active").text;
        for required in ["dopamine release", "reparent yourself", "social sport"] {
            assert!(
                interruption.contains(required),
                "missing interruption: {required}"
            );
        }
        assert!(!interruption.contains("hey stranger"));
        assert!(!interruption.contains("$190"));
    }

    #[test]
    fn manual_timeline_finishes_only_after_every_beat_is_advanced() {
        let mut director = CutsceneDirector::default();
        director.play(CutsceneId::OpeningPhone);
        for _ in 0..OPENING_PHONE_BEATS.len() - 1 {
            let presentation = director.presentation().expect("active until completion");
            assert!((0.0..=1.0).contains(&presentation.beat_progress));
            assert_eq!(director.tick(0.2, true, false), None);
        }
        assert_eq!(
            director.tick(0.2, true, false),
            Some(CutsceneCompletion::EnterGameplay)
        );
        assert!(!director.is_active());
    }

    #[test]
    fn extraction_scripts_send_distinct_replies_and_return_to_the_summary() {
        for (id, required) in [
            (
                CutsceneId::ExtractionAdmission,
                ["sorry i disappeared", "that's what i was asking", "tacos?"],
            ),
            (
                CutsceneId::ExtractionHobbyInvitation,
                ["extra paddle", "never played pickleball", "but sure"],
            ),
            (
                CutsceneId::ExtractionUnfinishedDraft,
                ["JEREMY\nhey.", "tuesday still work", "JEREMY IS TYPING"],
            ),
        ] {
            let mut director = CutsceneDirector::default();
            director.play(id);
            let beat_count = script(id).beats.len();
            advance(&mut director, beat_count - 1);
            let final_text = director.presentation().expect("final extraction beat").text;
            for expected in required {
                assert!(
                    final_text.contains(expected),
                    "missing {expected} from {id:?}"
                );
            }
            assert_eq!(
                director.tick(0.2, true, false),
                Some(CutsceneCompletion::ShowExtractionSummary)
            );
        }
    }
}
