//! `/companion`: the tone profile, temporary low-energy mode, and the companion's self (name,
//! traits, interests, and the about-me / about-you notes) with its history and undo.

use chrono::TimeDelta;

use super::{CompanionError, SelfFields, presentation};
use crate::{
    behavior::{BehaviorError, CompanionProfile},
    command::{catalog::Args, prelude::*},
    proactive::commands::MAX_LOW_ENERGY_HOURS,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("companion", "/companion", ArgumentCount::Exactly(0), |_| {
        Command::Companion(CompanionCommand::Show { revision: None })
    }),
    spec(
        "companion show",
        "/companion show [revision]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Companion(CompanionCommand::Show {
                revision: args.first(),
            })
        },
    ),
    spec(
        "companion name",
        "/companion name <name|off>",
        ArgumentCount::Any,
        |args| edit(SelfField::Name, args),
    ),
    spec(
        "companion traits",
        "/companion traits <trait, trait, …|off>",
        ArgumentCount::Any,
        |args| edit(SelfField::Traits, args),
    ),
    spec(
        "companion interests",
        "/companion interests <interest, interest, …|off>",
        ArgumentCount::Any,
        |args| edit(SelfField::Interests, args),
    ),
    spec(
        "companion about me",
        "/companion about me <text|off>",
        ArgumentCount::Any,
        |args| edit(SelfField::AboutMe, args),
    ),
    spec(
        "companion about you",
        "/companion about you <text|off>",
        ArgumentCount::Any,
        |args| edit(SelfField::AboutYou, args),
    ),
    spec(
        "companion history",
        "/companion history",
        ArgumentCount::Exactly(0),
        |_| Command::Companion(CompanionCommand::History),
    ),
    spec(
        "companion undo",
        "/companion undo",
        ArgumentCount::Exactly(0),
        |_| Command::Companion(CompanionCommand::Undo),
    ),
    spec(
        "companion rollback",
        "/companion rollback <revision>",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Companion(CompanionCommand::Rollback {
                revision: args.first(),
            })
        },
    ),
    spec(
        "companion profile",
        "/companion profile <balanced|warm|direct>",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Companion(CompanionCommand::Profile {
                value: args.first(),
            })
        },
    ),
    spec(
        "companion low_energy",
        "/companion low_energy <1-168|off>",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Companion(CompanionCommand::LowEnergy {
                value: args.first(),
            })
        },
    ),
    spec(
        "companion reset",
        "/companion reset",
        ArgumentCount::Exactly(0),
        |_| Command::Companion(CompanionCommand::Reset),
    ),
];

fn edit(field: SelfField, args: &Args) -> Command {
    Command::Companion(CompanionCommand::Edit {
        field,
        value: args.text(),
    })
}

/// The part of the self an edit replaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelfField {
    Name,
    Traits,
    Interests,
    AboutMe,
    AboutYou,
}

impl SelfField {
    const fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Traits => "Traits",
            Self::Interests => "Interests",
            Self::AboutMe => "About me",
            Self::AboutYou => "About you",
        }
    }

    const fn usage(self) -> &'static str {
        match self {
            Self::Name => "Usage: /companion name <name|off>",
            Self::Traits => "Usage: /companion traits <trait, trait, …|off>",
            Self::Interests => "Usage: /companion interests <interest, interest, …|off>",
            Self::AboutMe => "Usage: /companion about me <text|off>",
            Self::AboutYou => "Usage: /companion about you <text|off>",
        }
    }

    /// `fields` with this part replaced by `value`; `off` clears it.
    fn apply(self, fields: &SelfFields, value: &str) -> SelfFields {
        let value = value.trim();
        let text = (value != "off").then(|| value.to_owned());
        let list = || {
            text.as_deref()
                .map(|value| value.split(',').map(str::to_owned).collect())
                .unwrap_or_default()
        };
        let mut fields = fields.clone();
        match self {
            Self::Name => fields.name = text.clone(),
            Self::Traits => fields.traits = list(),
            Self::Interests => fields.interests = list(),
            Self::AboutMe => fields.about_me = text.clone(),
            Self::AboutYou => fields.about_you = text.clone(),
        }
        fields
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CompanionCommand {
    /// Settings and the current self, or one saved revision.
    Show {
        revision: Option<String>,
    },
    Edit {
        field: SelfField,
        value: String,
    },
    History,
    Undo,
    Rollback {
        revision: Option<String>,
    },
    Profile {
        value: Option<String>,
    },
    LowEnergy {
        value: Option<String>,
    },
    /// Resets the tone settings; the self is left alone.
    Reset,
}

impl CompanionCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Show { .. } => "CompanionShow",
            Self::Edit { .. } => "CompanionEdit",
            Self::History => "CompanionHistory",
            Self::Undo => "CompanionUndo",
            Self::Rollback { .. } => "CompanionRollback",
            Self::Profile { .. } => "CompanionProfile",
            Self::LowEnergy { .. } => "CompanionLowEnergy",
            Self::Reset => "CompanionReset",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::Show { .. } | Self::History => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: CompanionCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        CompanionCommand::Show { revision: None } => {
            let settings = match services.behavior_settings(user).await {
                Ok(settings) => settings,
                Err(error) => return behavior_failure(error),
            };
            let current = match services.companion_self(user).await {
                Ok(current) => current,
                Err(error) => return companion_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(presentation::companion_window(
                    &settings,
                    &current,
                    user.timezone,
                    context.now,
                )),
                ..display(presentation::overview(
                    &settings,
                    &current,
                    user.timezone,
                    context.now,
                ))
            })
        }
        CompanionCommand::Show {
            revision: Some(revision),
        } => {
            let Some(revision) = positive_u32(&revision) else {
                return Ok(validation("Usage: /companion show [revision]"));
            };
            match services.companion_revision(user, u64::from(revision)).await {
                Ok(saved) => Ok(display(presentation::revision(
                    &saved,
                    user.timezone,
                    context.now,
                ))),
                Err(error) => companion_failure(error),
            }
        }
        CompanionCommand::Edit { field, value } => {
            if value.trim().is_empty() {
                return Ok(validation(field.usage()));
            }
            let current = match services.companion_self(user).await {
                Ok(current) => current,
                Err(error) => return companion_failure(error),
            };
            let fields = field.apply(&current.fields, &value);
            if fields == current.fields {
                return Ok(display(format!("{} is unchanged.", field.label())));
            }
            match services
                .save_companion_self(user, fields, current.revision, context.now)
                .await
            {
                Ok(saved) => Ok(mutated(presentation::edited(field.label(), &saved))),
                Err(error) => companion_failure(error),
            }
        }
        CompanionCommand::History => match services.companion_history(user).await {
            Ok(history) => Ok(CommandOutcome {
                window: Some(presentation::history_window(
                    &history,
                    user.timezone,
                    context.now,
                )),
                ..display(presentation::history(&history, user.timezone, context.now))
            }),
            Err(error) => companion_failure(error),
        },
        CompanionCommand::Undo => match services.undo_companion_self(user, context.now).await {
            Ok(restored) => Ok(mutated(presentation::restored(&restored))),
            Err(error) => companion_failure(error),
        },
        CompanionCommand::Rollback { revision } => {
            let Some(revision) = revision
                .as_deref()
                .and_then(|value| value.parse::<u64>().ok())
            else {
                return Ok(validation("Usage: /companion rollback <revision>"));
            };
            match services
                .rollback_companion_self(user, revision, context.now)
                .await
            {
                Ok(restored) => Ok(mutated(presentation::restored(&restored))),
                Err(error) => companion_failure(error),
            }
        }
        CompanionCommand::Profile { value } => {
            let Some(profile) = value
                .as_deref()
                .and_then(|value| CompanionProfile::try_from(value).ok())
            else {
                return Ok(validation(
                    "Usage: /companion profile <balanced|warm|direct>",
                ));
            };
            match services
                .set_companion_profile(user, profile, context.now)
                .await
            {
                Ok(()) => Ok(mutated(format!(
                    "Companion profile set to {}.",
                    profile.as_str()
                ))),
                Err(error) => behavior_failure(error),
            }
        }
        CompanionCommand::LowEnergy { value } => {
            if value.as_deref() == Some("off") {
                return match services.set_low_energy_until(user, None, context.now).await {
                    Ok(()) => Ok(mutated("Low-energy mode turned off.")),
                    Err(error) => behavior_failure(error),
                };
            }
            let Some(hours) = value
                .as_deref()
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|hours| (1..=MAX_LOW_ENERGY_HOURS).contains(hours))
            else {
                return Ok(low_energy_usage());
            };
            let until = context.occurred_at + TimeDelta::hours(i64::from(hours));
            match services
                .set_low_energy_until(user, Some(until), context.now)
                .await
            {
                Ok(()) => Ok(mutated(format!(
                    "Low-energy mode enabled until {}.",
                    crate::command::readable::short_time(until, user.timezone, context.now)
                ))),
                Err(error) => behavior_failure(error),
            }
        }
        CompanionCommand::Reset => match services.reset_companion_behavior(user, context.now).await
        {
            Ok(()) => Ok(mutated("Companion behavior reset to balanced.")),
            Err(error) => behavior_failure(error),
        },
    }
}

fn low_energy_usage() -> CommandOutcome {
    validation("Usage: /companion low_energy <1-168|off>")
}

fn behavior_failure(error: BehaviorError) -> Result<CommandOutcome, CommandError> {
    match error {
        BehaviorError::InvalidDuration => Ok(low_energy_usage()),
        BehaviorError::Forbidden => Ok(forbidden("Companion settings are unavailable.")),
        BehaviorError::Orm(_) | BehaviorError::InvalidProfile | BehaviorError::InvalidTimestamp => {
            Err(CommandError::internal(error))
        }
    }
}

fn companion_failure(error: CompanionError) -> Result<CommandOutcome, CommandError> {
    match error {
        CompanionError::InvalidName
        | CompanionError::InvalidTraits
        | CompanionError::InvalidInterests
        | CompanionError::InvalidAboutMe
        | CompanionError::InvalidAboutYou => Ok(validation(format!("{}.", capitalized(&error)))),
        CompanionError::RevisionNotFound => Ok(not_found("That revision was not found.")),
        CompanionError::AlreadyCurrent => Ok(display("That revision is already current.")),
        CompanionError::NothingToUndo => Ok(display("There is nothing to undo.")),
        CompanionError::StaleRevision { .. } => Ok(conflict(
            "The companion's self changed meanwhile. Check /companion and try again.",
        )),
        CompanionError::Forbidden => Ok(forbidden("Companion settings are unavailable.")),
        CompanionError::Database(_)
        | CompanionError::InvalidIdempotencyKey
        | CompanionError::InvalidStoredValue(_) => Err(CommandError::internal(error)),
    }
}

fn capitalized(error: &CompanionError) -> String {
    let message = error.to_string();
    let mut characters = message.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_replaces_one_field_and_off_clears_it() {
        let fields = SelfFields {
            name: Some("Juno".into()),
            traits: vec!["curious".into()],
            ..SelfFields::default()
        };
        let edited = SelfField::Traits.apply(&fields, "warm, dry humour");
        assert_eq!(edited.traits, ["warm", " dry humour"]);
        assert_eq!(edited.name.as_deref(), Some("Juno"));
        assert_eq!(SelfField::Name.apply(&fields, "off").name, None);
        assert!(SelfField::Traits.apply(&fields, " off ").traits.is_empty());
        assert_eq!(
            SelfField::AboutYou
                .apply(&fields, "Training for a marathon.")
                .about_you
                .as_deref(),
            Some("Training for a marathon.")
        );
    }

    #[test]
    fn validation_messages_read_as_sentences() {
        assert_eq!(
            capitalized(&CompanionError::InvalidName),
            "A name is one line of at most 32 characters"
        );
    }
}
