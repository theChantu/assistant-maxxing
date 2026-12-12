//! How the owner's media choices are shown.

use crate::{
    command::window::{After, Window, WindowAction, WindowItem},
    model::catalog::MediaModels,
};

/// What leaving a photo or voice note with a model means, said once wherever the choice is made.
const PRIVACY: &str = "Only these models receive your photos and voice notes, once each. Neither \
     is kept: what stays is the description or the transcript, as your message.";

fn vision(models: &MediaModels) -> String {
    match &models.vision {
        Some(profile) => format!("seen by {} ({})", profile.alias, profile.provider.label()),
        None => "off, so I decline them".to_owned(),
    }
}

fn voice(models: &MediaModels) -> String {
    match &models.transcription {
        Some(transcriber) => format!(
            "transcribed by {} on {}",
            transcriber.model_id,
            transcriber.provider.label()
        ),
        None => "off, so I decline them".to_owned(),
    }
}

/// `/media` as text.
pub(super) fn media(models: &MediaModels) -> String {
    format!(
        "Photos: {}\nVoice notes: {}\n{PRIVACY}",
        vision(models),
        voice(models)
    )
}

/// `/media` as a window: each choice with Change and, while on, Turn off. `vision_aliases` are
/// the enabled models that can see images.
pub(super) fn media_window(models: &MediaModels, vision_aliases: &[String]) -> Window {
    let photos = {
        let mut item = WindowItem::new("Photos").meta(vision(models));
        item = item.detail(if vision_aliases.is_empty() {
            "No enabled model can see images yet. Add one with the vision capability.".to_owned()
        } else {
            format!("Models that can see images: {}", vision_aliases.join(", "))
        });
        let current = models
            .vision
            .as_ref()
            .map(|profile| profile.alias.clone())
            .or_else(|| vision_aliases.first().cloned())
            .unwrap_or_default();
        item = item.action(
            WindowAction::new("Change", "/media vision ", After::Refresh)
                .asking("Model alias, one that can see images", current),
        );
        if models.vision.is_some() {
            item = item.action(WindowAction::new(
                "Turn off",
                "/media vision off",
                After::Refresh,
            ));
        }
        item
    };
    let voice_notes = {
        let mut item = WindowItem::new("Voice notes")
            .meta(voice(models))
            .detail("Needs an OpenAI-compatible source with a speech model, such as Groq's whisper-large-v3-turbo.");
        let current = models
            .transcription
            .as_ref()
            .map(|transcriber| format!("{} {}", transcriber.provider.name, transcriber.model_id))
            .unwrap_or_default();
        item = item.action(
            WindowAction::new("Change", "/media voice ", After::Refresh).asking(
                "Source and model, such as groq whisper-large-v3-turbo",
                current,
            ),
        );
        if models.transcription.is_some() {
            item = item.action(WindowAction::new(
                "Turn off",
                "/media voice off",
                After::Refresh,
            ));
        }
        item
    };
    Window::new("Photos and voice notes", "/media")
        .intro(PRIVACY)
        .item(photos)
        .item(voice_notes)
}

#[cfg(test)]
mod tests {
    use reqwest::Url;

    use super::*;
    use crate::{
        command::readable::{assert_readable, assert_window_readable},
        model::{
            ModelCapabilities, ModelProfile, ModelProvider, ProviderKind, catalog::Transcriber,
        },
    };

    fn groq() -> ModelProvider {
        ModelProvider {
            credential_id: None,
            name: "groq".to_owned(),
            kind: ProviderKind::OpenAiCompatible,
            base_url: Url::parse("https://api.groq.com/openai/v1").unwrap(),
            api_key_env: None,
            enabled: true,
        }
    }

    fn chosen() -> MediaModels {
        MediaModels {
            vision: Some(ModelProfile {
                alias: "eyes".to_owned(),
                provider: groq(),
                model_id: "llama-vision".to_owned(),
                capabilities: ModelCapabilities {
                    vision: true,
                    ..ModelCapabilities::default()
                },
                context_window: 8_192,
                max_output_tokens: 2_048,
                enabled: true,
            }),
            transcription: Some(Transcriber {
                provider: groq(),
                model_id: "whisper-large-v3-turbo".to_owned(),
            }),
        }
    }

    #[test]
    fn says_who_sees_photos_and_hears_voice_notes() {
        let text = media(&chosen());

        assert!(text.contains("Photos: seen by eyes"), "{text}");
        assert!(
            text.contains("Voice notes: transcribed by whisper-large-v3-turbo"),
            "{text}"
        );
        assert_readable(&text);
        let off = media(&MediaModels::default());
        assert!(off.contains("Photos: off"), "{off}");
        assert!(off.contains("Voice notes: off"), "{off}");
    }

    #[test]
    fn the_window_offers_turning_off_only_what_is_on() {
        let on = media_window(&chosen(), &["eyes".to_owned()]);
        let off = media_window(&MediaModels::default(), &[]);

        let turn_offs = |window: &Window| {
            window
                .items
                .iter()
                .flat_map(|item| &item.actions)
                .filter(|action| action.label == "Turn off")
                .count()
        };
        assert_eq!(turn_offs(&on), 2);
        assert_eq!(turn_offs(&off), 0);
        assert!(
            off.items[0]
                .detail
                .iter()
                .any(|line| line.contains("No enabled model can see images"))
        );
        assert_window_readable(&on);
        assert_window_readable(&off);
    }
}
