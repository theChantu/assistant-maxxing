//! `/mood`: log how you feel, look back over it, and forget it.

use chrono::TimeDelta;

use super::{
    LogMoodOutcome, MAX_PER_DAY, MoodEntryId, MoodError, MoodLevel, NewMoodEntry, Source,
    presentation,
};
use crate::command::{args::productivity_idempotency_key, prelude::*};

const USAGE: &str = "Usage: /mood [great|good|okay|low|rough] [note], or /mood [7d|30d]";

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "mood",
        "/mood [great|good|okay|low|rough] [note]",
        ArgumentCount::Any,
        |args| {
            Command::Mood(MoodCommand::Mood {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "mood forget",
        "/mood forget <id|all> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Mood(MoodCommand::Forget {
                arguments: args.text(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum MoodCommand {
    /// Shows the last week or month, or logs a level with an optional note.
    Mood {
        arguments: String,
    },
    Forget {
        arguments: String,
    },
}

impl MoodCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Mood { .. } => "Mood",
            Self::Forget { .. } => "ForgetMood",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::Mood { arguments } if is_period(arguments) => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

/// Whether `/mood <arguments>` looks back rather than logging.
fn is_period(arguments: &str) -> bool {
    let arguments = arguments.trim();
    arguments.is_empty()
        || presentation::PERIODS
            .iter()
            .any(|(name, _)| *name == arguments)
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: MoodCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    let store = services.moods();
    match command {
        MoodCommand::Mood { arguments } if is_period(&arguments) => {
            let period = if arguments.trim().is_empty() {
                "7d"
            } else {
                arguments.trim()
            };
            let days = presentation::PERIODS
                .iter()
                .find(|(name, _)| *name == period)
                .map_or(7, |(_, days)| *days);
            let entries = store
                .since(user.id, context.now - TimeDelta::days(days))
                .await
                .map_err(CommandError::internal)?;
            Ok(CommandOutcome {
                window: Some(presentation::mood_window(
                    &entries,
                    period,
                    days,
                    user.timezone,
                    context.now,
                )),
                ..display(presentation::entries(
                    &entries,
                    days,
                    user.timezone,
                    context.now,
                ))
            })
        }
        MoodCommand::Mood { arguments } => {
            let arguments = arguments.trim();
            let (level, note) = arguments
                .split_once(char::is_whitespace)
                .map_or((arguments, None), |(level, note)| (level, Some(note)));
            let Ok(level) = level.parse::<MoodLevel>() else {
                return Ok(validation(USAGE));
            };
            let key = productivity_idempotency_key("mood", &context.origin.source, "log");
            let Ok(request) = NewMoodEntry::new(
                user.id,
                level,
                note,
                user.timezone,
                Source::Owner,
                &key,
                context.now,
            ) else {
                return Ok(validation("A note is one line of at most 200 bytes."));
            };
            match store.log(&request).await {
                Ok(LogMoodOutcome::Created(entry) | LogMoodOutcome::Existing(entry)) => {
                    Ok(mutated(format!(
                        "Logged: {}. Only you see it. Open /mood to look back or forget it.",
                        entry.level.as_str()
                    )))
                }
                Ok(LogMoodOutcome::IdempotencyConflict) => {
                    Ok(conflict("This request conflicts with an earlier one."))
                }
                Err(MoodError::DailyLimit) => Ok(conflict(format!(
                    "You've logged {MAX_PER_DAY} moods today already. Forget one with /mood forget <id> confirm to change it."
                ))),
                Err(error) => Err(CommandError::internal(error)),
            }
        }
        MoodCommand::Forget { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            match fields.as_slice() {
                ["all", "confirm"] => {
                    let forgotten = store
                        .forget_all(user.id)
                        .await
                        .map_err(CommandError::internal)?;
                    Ok(mutated(format!("Forgot {forgotten} mood entries.")))
                }
                [id, "confirm"] => {
                    let Ok(id) = id.parse::<MoodEntryId>() else {
                        return Ok(validation("Usage: /mood forget <id|all> confirm"));
                    };
                    if store
                        .forget(user.id, id)
                        .await
                        .map_err(CommandError::internal)?
                    {
                        Ok(mutated("Mood entry forgotten."))
                    } else {
                        Ok(not_found("Mood entry not found."))
                    }
                }
                _ => Ok(validation("Usage: /mood forget <id|all> confirm")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looking_back_reads_and_logging_writes() {
        let mood = |arguments: &str| MoodCommand::Mood {
            arguments: arguments.into(),
        };
        assert_eq!(mood("").class(), CommandClass::Read);
        assert_eq!(mood("30d").class(), CommandClass::Read);
        assert_eq!(mood("low rough day").class(), CommandClass::Mutation);
    }
}
