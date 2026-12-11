//! The /proactive command: show and change check-in settings.

use chrono::NaiveTime;

use crate::{
    command::{parser::shows_settings, prelude::*},
    proactive::ProactiveError,
};

pub(crate) const SPECS: &[CommandSpec] = &[spec(
    "proactive",
    "/proactive [show|on|off|quiet <start> <end>|limit <1-3>|snooze <duration|off>]",
    ArgumentCount::AtMost(3),
    |args| {
        Command::Proactive(ProactiveCommand::Settings {
            arguments: args.text(),
        })
    },
)];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ProactiveCommand {
    Settings { arguments: String },
}

impl ProactiveCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Settings { .. } => "Proactive",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        let Self::Settings { arguments } = self;
        if shows_settings(arguments) {
            CommandClass::Read
        } else {
            CommandClass::Mutation
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: ProactiveCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        ProactiveCommand::Settings { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            match fields.as_slice() {
                [] | ["show"] => {
                    let settings = match services.proactive_settings(user).await {
                        Ok(settings) => settings,
                        Err(error) => return proactive_failure(error),
                    };
                    let follow_ups = services
                        .scheduled_follow_ups(user)
                        .await
                        .map_err(CommandError::internal)?;
                    Ok(CommandOutcome {
                        window: Some(crate::proactive::presentation::proactive_window(
                            &settings,
                            follow_ups,
                            user.timezone,
                            context.now,
                        )),
                        ..display(crate::proactive::presentation::proactive(
                            &settings,
                            follow_ups,
                            user.timezone,
                            context.now,
                        ))
                    })
                }
                ["on"] => {
                    let applied = match services
                        .set_proactive_enabled(
                            user,
                            true,
                            &context.origin.delivery_target,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        "Proactive check-ins enabled.",
                    ))
                }
                ["off"] => {
                    let applied = match services
                        .set_proactive_enabled(
                            user,
                            false,
                            &context.origin.delivery_target,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        "Proactive check-ins disabled.",
                    ))
                }
                ["quiet", start, end] => {
                    let Some((start, end)) = parse_quiet_hours(start, end) else {
                        return Ok(proactive_usage());
                    };
                    let applied = match services
                        .set_proactive_quiet_hours(
                            user,
                            start,
                            end,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        format!(
                            "Proactive quiet hours updated to {}-{} {}.",
                            start.format("%H:%M"),
                            end.format("%H:%M"),
                            user.timezone.name()
                        ),
                    ))
                }
                ["limit", limit] => {
                    let Some(limit) = limit
                        .parse::<u8>()
                        .ok()
                        .filter(|value| (1..=3).contains(value))
                    else {
                        return Ok(proactive_usage());
                    };
                    let applied = match services
                        .set_proactive_daily_limit(
                            user,
                            limit,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        format!("Proactive daily limit updated to {limit}."),
                    ))
                }
                ["snooze", "off"] => {
                    let applied = match services
                        .set_proactive_snoozed_until(
                            user,
                            None,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        "Proactive snooze cleared.",
                    ))
                }
                ["snooze", duration] => {
                    let Some(duration) = crate::reminder::commands::parse_snooze_duration(duration)
                    else {
                        return Ok(proactive_usage());
                    };
                    let until = context.occurred_at + duration;
                    let applied = match services
                        .set_proactive_snoozed_until(
                            user,
                            Some(until),
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        format!(
                            "Proactive check-ins snoozed until {}.",
                            crate::command::readable::short_time(until, user.timezone, context.now)
                        ),
                    ))
                }
                _ => Ok(proactive_usage()),
            }
        }
    }
}

pub(crate) const MAX_LOW_ENERGY_HOURS: u32 = 168;

pub(crate) fn proactive_failure(error: ProactiveError) -> Result<CommandOutcome, CommandError> {
    match error {
        ProactiveError::Unavailable => Ok(conflict(
            "Proactive check-ins are unavailable because their configured model is missing, disabled, or unsupported.",
        )),
        ProactiveError::InvalidSetting => Ok(proactive_usage()),
        ProactiveError::Forbidden => Ok(forbidden("This proactive operation is not permitted.")),
        ProactiveError::TransitionConflict => Ok(conflict(
            "The proactive operation conflicts with its current state.",
        )),
        ProactiveError::Orm(_)
        | ProactiveError::Mood(_)
        | ProactiveError::Moment(_)
        | ProactiveError::Catalog(_)
        | ProactiveError::Identity(_)
        | ProactiveError::InvalidStoredValue(_)
        | ProactiveError::InvalidTimestamp
        | ProactiveError::InvalidId(_)
        | ProactiveError::InvalidDeliveryTarget(_) => Err(CommandError::internal(error)),
    }
}

pub(crate) fn proactive_mutation_outcome(
    applied: bool,
    message: impl Into<String>,
) -> CommandOutcome {
    if applied {
        mutated(message)
    } else {
        display("Ignored because a newer proactive policy change is already in effect.")
    }
}

pub(crate) fn proactive_usage() -> CommandOutcome {
    validation(
        "Usage: /proactive [show|on|off|quiet <HH:MM> <HH:MM>|limit <1-3>|snooze <Nh|Nd|off>]",
    )
}

pub(crate) fn parse_quiet_hours(start: &str, end: &str) -> Option<(NaiveTime, NaiveTime)> {
    let parse = |value| NaiveTime::parse_from_str(value, "%H:%M").ok();
    let start = parse(start)?;
    let end = parse(end)?;
    (start != end).then_some((start, end))
}
