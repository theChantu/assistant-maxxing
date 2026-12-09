//! Settings commands: time zone and usage.

use crate::{
    command::{account::identity_error, prelude::*},
    observability::ObservabilityError,
};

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
            Self::Usage { .. } => "Usage",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::Usage { .. } | Self::Timezone { value: None } => CommandClass::Read,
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

pub(crate) fn observability_usage(all_users: bool) -> CommandOutcome {
    validation(if all_users {
        "Usage: /status [24h|7d|30d]"
    } else {
        "Usage: /usage [24h|7d|30d]"
    })
}

pub(crate) fn observability_error(error: ObservabilityError) -> CommandError {
    CommandError::internal(error)
}
