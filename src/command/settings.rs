//! Settings commands: one place to reach every setting, the time zone, and usage.

use crate::{
    command::{
        account::identity_error,
        prelude::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    observability::ObservabilityError,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("settings", "/settings", ArgumentCount::Exactly(0), |_| {
        Command::Settings(SettingsCommand::Overview)
    }),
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
    Overview,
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
            Self::Overview => "Settings",
            Self::Timezone { .. } => "Timezone",
            Self::Usage { .. } => "Usage",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::Overview | Self::Usage { .. } | Self::Timezone { value: None } => {
                CommandClass::Read
            }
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
        SettingsCommand::Overview => {
            let recall = services
                .recall_status(user)
                .await
                .map_err(CommandError::internal)?;
            Ok(overview(user.is_admin(), &recall.describe()))
        }
        SettingsCommand::Timezone { value } => {
            let Some(value) = value else {
                let current = format!("Your timezone is {}.", user.timezone.name());
                return Ok(CommandOutcome {
                    window: Some(timezone_window(user.timezone)),
                    ..display(current)
                });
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
            let text = if all_users {
                crate::command::presentation::reliability(&report)
            } else {
                crate::command::presentation::usage(&report)
            };
            Ok(CommandOutcome {
                window: Some(usage_window(&text, report.window.as_str(), all_users)),
                ..display(text)
            })
        }
    }
}

/// The settings, each a row that opens its own window.
const SETTINGS: [(&str, &str, &str); 8] = [
    (
        "Companion",
        "Name, personality, tone and low-energy mode",
        "/companion",
    ),
    (
        "Check-ins",
        "Whether and when your companion reaches out",
        "/proactive",
    ),
    ("Moments", "Moments worth remembering, by date", "/moment"),
    ("Mood", "How you've been feeling; only you see it", "/mood"),
    (
        "Timezone",
        "Used for reminders, quiet hours and dates",
        "/timezone",
    ),
    ("Model", "Which model answers", "/model"),
    ("Usage", "Tokens, cost and model calls", "/usage"),
    ("API tokens", "Access for scripts and other apps", "/token"),
];

/// The settings, after a line saying how search finds things.
fn overview(admin: bool, recall: &str) -> CommandOutcome {
    let mut window = Window::new("Settings", "/settings").intro(recall);
    let mut text = format!("{recall}\nSettings:");
    let admin_rows = admin.then_some(("System status", "Reliability across all users", "/status"));
    for (label, about, command) in SETTINGS.into_iter().chain(admin_rows) {
        text.push_str(&format!("\n{command} — {about}"));
        window = window.item(
            WindowItem::new(label)
                .meta(command)
                .detail(about)
                .action(WindowAction::new("Open", command, After::Open)),
        );
    }
    CommandOutcome {
        window: Some(window),
        ..display(text)
    }
}

fn timezone_window(timezone: chrono_tz::Tz) -> Window {
    Window::new("Timezone", "/timezone")
        .intro(format!("Your timezone is {}.", timezone.name()))
        .item(
            WindowItem::new("Change timezone")
                .meta(timezone.name())
                .action(
                    WindowAction::new("Change", "/timezone ", After::Refresh)
                        .asking("IANA timezone, such as Europe/London", timezone.name()),
                ),
        )
}

/// A usage report with its period to switch, for `/usage` or, across all users, `/status`.
fn usage_window(report: &str, period: &str, all_users: bool) -> Window {
    let (title, command) = if all_users {
        ("System status", "/status")
    } else {
        ("Usage", "/usage")
    };
    let mut window = Window::new(title, format!("{command} {period}")).intro(report);
    for period in ["24h", "7d", "30d"] {
        window = window.view(period, format!("{command} {period}"));
    }
    window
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_window_opens_each_setting_and_status_only_for_admins() {
        let outcome = overview(false, "Recall: by words only.");
        assert!(
            outcome
                .display
                .render()
                .starts_with("Recall: by words only.\nSettings:")
        );
        let owner = outcome.window.unwrap();
        crate::command::window::assert_commands_parse(&owner);
        assert_eq!(owner.items.len(), SETTINGS.len());
        assert!(
            owner
                .items
                .iter()
                .all(|item| item.actions[0].after == After::Open)
        );
        let admin = overview(true, "Recall").window.unwrap();
        assert_eq!(admin.items.last().unwrap().actions[0].command, "/status");

        let usage = usage_window("Usage (7d)", "7d", false);
        crate::command::window::assert_commands_parse(&usage);
        assert_eq!(usage.source, "/usage 7d");
        assert_eq!(usage.views[2], ("30d".into(), "/usage 30d".into()));

        let timezone = timezone_window(chrono_tz::Europe::London);
        crate::command::window::assert_commands_parse(&timezone);
        assert_eq!(
            timezone.items[0].actions[0].input.as_ref().unwrap().initial,
            "Europe/London"
        );
    }
}
