//! `/media`: choose which models may see your photos and hear your voice notes.

use super::presentation;
use crate::{
    command::{
        catalog::{complete_model_alias, complete_provider},
        prelude::*,
    },
    model::commands::catalog_failure,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("media", "/media", ArgumentCount::Exactly(0), |_| {
        Command::Media(MediaCommand::Show)
    }),
    spec(
        "media vision",
        "/media vision <alias|off>",
        ArgumentCount::Exactly(1),
        |args| {
            Command::Media(MediaCommand::Vision {
                choice: args.text(),
            })
        },
    )
    .with_completion(complete_model_alias),
    spec(
        "media voice",
        "/media voice <source> <model-id>, or /media voice off",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Media(MediaCommand::Voice {
                arguments: args.text(),
            })
        },
    )
    .with_completion(complete_provider),
];

const VOICE_USAGE: &str = "Usage: /media voice <source> <model-id>, or /media voice off";

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum MediaCommand {
    Show,
    Vision { choice: String },
    Voice { arguments: String },
}

impl MediaCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Show => "ShowMedia",
            Self::Vision { .. } => "SetVisionModel",
            Self::Voice { .. } => "SetTranscriptionModel",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::Show => CommandClass::Read,
            Self::Vision { .. } | Self::Voice { .. } => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: MediaCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        MediaCommand::Show => {
            let models = match services.media_models(user).await {
                Ok(models) => models,
                Err(error) => return catalog_failure(error),
            };
            let vision_aliases = match services.selectable_models(user).await {
                Ok(selectable) => selectable
                    .models
                    .into_iter()
                    .filter(|model| model.capabilities.vision)
                    .map(|model| model.alias)
                    .collect::<Vec<_>>(),
                Err(error) => return catalog_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(presentation::media_window(&models, &vision_aliases)),
                ..display(presentation::media(&models))
            })
        }
        MediaCommand::Vision { choice } => {
            let alias = (choice != "off").then_some(choice.as_str());
            match services.set_vision_model(user, alias, context.now).await {
                Ok(()) => Ok(mutated(match alias {
                    Some(alias) => format!(
                        "Photos go to {alias} now. It sees each one once, to describe it; the photo isn't kept."
                    ),
                    None => "Photos are off. I'll decline them.".to_owned(),
                })),
                Err(error) => catalog_failure(error),
            }
        }
        MediaCommand::Voice { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let choice = match fields.as_slice() {
                ["off"] => None,
                [source, model_id] => Some((*source, *model_id)),
                _ => return Ok(validation(VOICE_USAGE)),
            };
            match services
                .set_transcription_model(user, choice, context.now)
                .await
            {
                Ok(()) => Ok(mutated(match choice {
                    Some((source, model_id)) => format!(
                        "Voice notes go to {model_id} on {source} now. Each is transcribed once and isn't kept."
                    ),
                    None => "Voice notes are off. I'll decline them.".to_owned(),
                })),
                Err(error) => catalog_failure(error),
            }
        }
    }
}
