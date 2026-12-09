//! Settings commands: time zone, companion profile, and usage.

use chrono::TimeDelta;

use crate::{
    application::ApplicationServices,
    behavior::{BehaviorError, CompanionProfile},
    observability::ObservabilityError,
};

use crate::command::account::identity_error;
use crate::command::{
    CommandContext,
    catalog::{ArgumentCount, CommandSpec, spec},
    executor::*,
    outcome::*,
    parser::{Command, CommandClass, shows_settings},
};
use crate::proactive::commands::MAX_LOW_ENERGY_HOURS;

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "timezone",
        "/timezone [iana-timezone]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Settings(SettingsCommand::Timezone {
                value: args.first(),
            })
        },
    ),
    spec(
        "companion",
        "/companion [show|profile <balanced|warm|direct>|low_energy <hours|off>|reset]",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Settings(SettingsCommand::Companion {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "usage",
        "/usage [24h|7d|30d]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Settings(SettingsCommand::Usage {
                window: args.first(),
                all_users: false,
            })
        },
    ),
    spec(
        "status",
        "/status [24h|7d|30d]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Settings(SettingsCommand::Usage {
                window: args.first(),
                all_users: true,
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum SettingsCommand {
    Timezone {
        value: Option<String>,
    },
    Companion {
        arguments: String,
    },
    Usage {
        window: Option<String>,
        all_users: bool,
    },
}

impl SettingsCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Timezone { .. } => "Timezone",
            Self::Companion { .. } => "Companion",
            Self::Usage { .. } => "Usage",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::Usage { .. } | Self::Timezone { value: None } => CommandClass::Read,
            Self::Companion { arguments } if shows_settings(arguments) => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: SettingsCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        SettingsCommand::Timezone { value } => {
            let Some(value) = value else {
                return Ok(display(format!(
                    "Your timezone is {}.",
                    user.timezone.name()
                )));
            };
            let Ok(timezone) = value.parse::<chrono_tz::Tz>() else {
                return Ok(validation(
                    "Invalid IANA timezone. Example: /timezone America/New_York",
                ));
            };
            services
                .update_timezone(user, timezone, context.now)
                .await
                .map_err(identity_error)?;
            Ok(mutated(format!("Timezone updated to {}.", timezone.name())))
        }
        SettingsCommand::Companion { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            match fields.as_slice() {
                [] | ["show"] => {
                    let settings = match services.behavior_settings(user).await {
                        Ok(settings) => settings,
                        Err(error) => return behavior_failure(error),
                    };
                    Ok(display(crate::command::presentation::companion(
                        &settings,
                        context.now,
                    )))
                }
                ["profile", profile] => {
                    let Ok(profile) = CompanionProfile::try_from(*profile) else {
                        return Ok(companion_usage());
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
                ["low_energy", "off"] => {
                    match services.set_low_energy_until(user, None, context.now).await {
                        Ok(()) => Ok(mutated("Low-energy mode turned off.")),
                        Err(error) => behavior_failure(error),
                    }
                }
                ["low_energy", hours] => {
                    let Some(hours) = hours
                        .parse::<u32>()
                        .ok()
                        .filter(|hours| (1..=MAX_LOW_ENERGY_HOURS).contains(hours))
                    else {
                        return Ok(companion_usage());
                    };
                    let until = context.occurred_at + TimeDelta::hours(i64::from(hours));
                    match services
                        .set_low_energy_until(user, Some(until), context.now)
                        .await
                    {
                        Ok(()) => Ok(mutated(format!(
                            "Low-energy mode enabled until {}.",
                            until.with_timezone(&user.timezone).to_rfc3339()
                        ))),
                        Err(error) => behavior_failure(error),
                    }
                }
                ["reset"] => match services.reset_companion_behavior(user, context.now).await {
                    Ok(()) => Ok(mutated("Companion behavior reset to balanced.")),
                    Err(error) => behavior_failure(error),
                },
                _ => Ok(companion_usage()),
            }
        }
        SettingsCommand::Usage { window, all_users } => {
            if all_users && !user.is_admin() {
                return Ok(forbidden(
                    "Only administrators can view system reliability.",
                ));
            }
            let window = match window.as_deref().unwrap_or("7d").try_into() {
                Ok(window) => window,
                Err(ObservabilityError::InvalidWindow) => {
                    return Ok(observability_usage(all_users));
                }
                Err(error) => return Err(observability_error(error)),
            };
            let report = match services
                .usage_report(user, window, all_users, context.now)
                .await
            {
                Ok(report) => report,
                Err(ObservabilityError::Forbidden) => {
                    return Ok(forbidden(if all_users {
                        "Only administrators can view system reliability."
                    } else {
                        "Usage is unavailable."
                    }));
                }
                Err(error) => return Err(observability_error(error)),
            };
            if all_users {
                Ok(display(crate::command::presentation::reliability(&report)))
            } else {
                Ok(display(crate::command::presentation::usage(&report)))
            }
        }
    }
}

pub(crate) fn companion_usage() -> CommandOutcome {
    validation(
        "Usage: /companion [show|profile <balanced|warm|direct>|low_energy <1-168|off>|reset]",
    )
}

pub(crate) fn behavior_failure(error: BehaviorError) -> Result<CommandOutcome, CommandError> {
    match error {
        BehaviorError::InvalidDuration => Ok(companion_usage()),
        BehaviorError::Forbidden => Ok(forbidden("Companion settings are unavailable.")),
        BehaviorError::Orm(_) | BehaviorError::InvalidProfile | BehaviorError::InvalidTimestamp => {
            Err(CommandError::internal(error))
        }
    }
}

pub(crate) fn observability_usage(all_users: bool) -> CommandOutcome {
    validation(if all_users {
        "Usage: /status [24h|7d|30d]"
    } else {
        "Usage: /usage [24h|7d|30d]"
    })
}
