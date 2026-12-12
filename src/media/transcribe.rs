//! What a voice note becomes: the transcript as the owner's message, and when to check it first.

use crate::model::transcription::Transcription;

/// Whisper's own thresholds for a segment it probably got wrong: likely silence, low
/// confidence, or text that repeats itself.
const MAX_NO_SPEECH_PROB: f64 = 0.6;
const MIN_AVG_LOGPROB: f64 = -1.0;
const MAX_COMPRESSION_RATIO: f64 = 2.4;

/// A voice note, heard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Heard {
    /// The transcript on one line.
    pub(crate) text: String,
    /// Whether to show it to the owner before acting on it.
    pub(crate) uncertain: bool,
}

impl Heard {
    pub(crate) fn from(transcription: &Transcription) -> Self {
        let text = transcription
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let doubtful = transcription.segments.iter().any(|segment| {
            segment
                .no_speech_prob
                .is_some_and(|prob| prob > MAX_NO_SPEECH_PROB)
                || segment
                    .avg_logprob
                    .is_some_and(|logprob| logprob < MIN_AVG_LOGPROB)
                || segment
                    .compression_ratio
                    .is_some_and(|ratio| ratio > MAX_COMPRESSION_RATIO)
        });
        Self {
            uncertain: text.is_empty() || doubtful,
            text,
        }
    }

    /// The owner's message, as the conversation keeps it.
    pub(crate) fn message(&self) -> String {
        format!("[Voice note] {}", self.text)
    }

    /// Shown above the reply and on each approval card, so the owner sees what was acted on.
    pub(crate) fn line(&self) -> String {
        format!("🎙 Heard: “{}”", self.text)
    }

    /// Asks the owner to check a transcript before anything runs.
    pub(crate) fn check(&self) -> String {
        if self.text.is_empty() {
            "🎙 I couldn't make out any words in that voice note.".to_owned()
        } else {
            format!(
                "🎙 I might have misheard: “{}”\nShall I go ahead with that?",
                self.text
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::transcription::Segment;

    fn heard(text: &str, segments: Vec<Segment>) -> Heard {
        Heard::from(&Transcription {
            text: text.to_owned(),
            segments,
        })
    }

    fn confident() -> Segment {
        Segment {
            avg_logprob: Some(-0.2),
            no_speech_prob: Some(0.01),
            compression_ratio: Some(1.3),
        }
    }

    #[test]
    fn clear_speech_is_acted_on() {
        let clear = heard(
            " Remind me to\ncall mum at 6. ",
            vec![confident(), confident()],
        );

        assert_eq!(clear.text, "Remind me to call mum at 6.");
        assert!(!clear.uncertain);
        assert_eq!(clear.message(), "[Voice note] Remind me to call mum at 6.");
        assert_eq!(clear.line(), "🎙 Heard: “Remind me to call mum at 6.”");
    }

    #[test]
    fn any_doubtful_segment_asks_first() {
        let doubts = [
            Segment {
                no_speech_prob: Some(0.8),
                ..confident()
            },
            Segment {
                avg_logprob: Some(-1.4),
                ..confident()
            },
            Segment {
                compression_ratio: Some(3.0),
                ..confident()
            },
        ];
        for doubt in doubts {
            assert!(heard("call mum", vec![confident(), doubt]).uncertain);
        }
    }

    #[test]
    fn without_segments_only_silence_asks_first() {
        assert!(!heard("call mum", Vec::new()).uncertain);
        assert!(heard("  ", Vec::new()).uncertain);
        assert!(heard("", Vec::new()).check().contains("couldn't make out"));
        assert!(
            heard("call mum", vec![Segment::default()])
                .check()
                .contains("“call mum”")
        );
    }
}
