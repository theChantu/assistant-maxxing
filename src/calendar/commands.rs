//! Calendar commands: add, refresh, sync, remove, and read calendar sources.

use crate::{
    calendar::{CalendarError, CalendarSourceId, CalendarSyncCadence, MAX_AGENDA_DAYS},
    command::{args::productivity_idempotency_key, prelude::*},
    transport::SourceEvent,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "calendar add",
        "/calendar add <name> | <absolute-path-or-https-url>",
        ArgumentCount::Any,
        |args| {
            Command::Calendar(CalendarCommand::Add {
                arguments: args.text(),
            })
        },
    ),
    spec("calendar", "/calendar", ArgumentCount::Exactly(0), |_| {
        Command::Calendar(CalendarCommand::List)
    }),
    spec(
        "calendar list",
        "/calendar list",
        ArgumentCount::Exactly(0),
        |_| Command::Calendar(CalendarCommand::List),
    ),
    spec(
        "calendar refresh",
        "/calendar refresh <calendar-id> <revision>",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Calendar(CalendarCommand::Refresh {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "calendar sync",
        "/calendar sync <calendar-id> <revision> <off|hourly|6h|daily>",
        ArgumentCount::AtMost(3),
        |args| {
            Command::Calendar(CalendarCommand::Sync {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "calendar remove",
        "/calendar remove <calendar-id> <revision> confirm",
        ArgumentCount::AtMost(3),
        |args| {
            Command::Calendar(CalendarCommand::Remove {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "calendar agenda",
        "/calendar agenda [days]",
        ArgumentCount::AtMost(1),
        |args| Command::Calendar(CalendarCommand::Agenda { days: args.first() }),
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CalendarCommand {
    Add { arguments: String },
    List,
    Refresh { arguments: String },
    Sync { arguments: String },
    Remove { arguments: String },
    Agenda { days: Option<String> },
}

impl CalendarCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Add { .. } => "AddCalendar",
            Self::List => "ListCalendars",
            Self::Refresh { .. } => "RefreshCalendar",
            Self::Sync { .. } => "SetCalendarSync",
            Self::Remove { .. } => "RemoveCalendar",
            Self::Agenda { .. } => "ShowCalendarAgenda",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List | Self::Agenda { .. } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: CalendarCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        CalendarCommand::Add { arguments } => {
            let Some((name, locator)) = arguments.split_once('|') else {
                return Ok(calendar_add_usage());
            };
            let key = calendar_idempotency_key(&context.origin.source, "add");
            let source = match services
                .add_calendar_source(user, name, locator, &key, context.now)
                .await
            {
                Ok(source) => source,
                Err(error) => return calendar_failure(error),
            };
            Ok(mutated(
                crate::calendar::presentation::calendar_source_added(&source),
            ))
        }
        CalendarCommand::List => {
            let sources = match services.calendar_sources(user).await {
                Ok(sources) => sources,
                Err(error) => return calendar_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::calendar::presentation::calendar_window(
                    &sources,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::calendar::presentation::calendar_sources(
                    &sources,
                    user.timezone,
                    context.now,
                ))
            })
        }
        CalendarCommand::Refresh { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, revision] = fields.as_slice() else {
                return Ok(calendar_refresh_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<CalendarSourceId>(), revision.parse::<u64>())
            else {
                return Ok(calendar_refresh_usage());
            };
            let key = calendar_idempotency_key(&context.origin.source, "refresh");
            let source = match services
                .refresh_calendar_source(user, id, revision, &key, context.now)
                .await
            {
                Ok(source) => source,
                Err(error) => return calendar_failure(error),
            };
            Ok(mutated(
                crate::calendar::presentation::calendar_source_refreshed(&source),
            ))
        }
        CalendarCommand::Sync { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, revision, cadence] = fields.as_slice() else {
                return Ok(calendar_sync_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<CalendarSourceId>(), revision.parse::<u64>())
            else {
                return Ok(calendar_sync_usage());
            };
            let cadence = if *cadence == "off" {
                None
            } else {
                let Ok(cadence) = cadence.parse::<CalendarSyncCadence>() else {
                    return Ok(calendar_sync_usage());
                };
                Some(cadence)
            };
            let key = calendar_idempotency_key(&context.origin.source, "sync");
            let source = match services
                .set_calendar_sync(user, id, revision, cadence, &key, context.now)
                .await
            {
                Ok(source) => source,
                Err(error) => return calendar_failure(error),
            };
            Ok(mutated(
                crate::calendar::presentation::calendar_sync_updated(
                    &source,
                    user.timezone,
                    context.now,
                ),
            ))
        }
        CalendarCommand::Remove { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, revision, "confirm"] = fields.as_slice() else {
                return Ok(calendar_remove_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<CalendarSourceId>(), revision.parse::<u64>())
            else {
                return Ok(calendar_remove_usage());
            };
            let key = calendar_idempotency_key(&context.origin.source, "remove");
            let source = match services
                .remove_calendar_source(user, id, revision, &key, context.now)
                .await
            {
                Ok(source) => source,
                Err(error) => return calendar_failure(error),
            };
            Ok(mutated(format!(
                "Calendar removed: {}",
                crate::command::presentation::today_preview(&source.name)
            )))
        }
        CalendarCommand::Agenda { days } => {
            let days = match days.as_deref().unwrap_or("7").parse::<u32>() {
                Ok(days) if (1..=MAX_AGENDA_DAYS).contains(&days) => days,
                _ => return Ok(calendar_agenda_usage()),
            };
            let agenda = match services.calendar_agenda(user, days, context.now).await {
                Ok(agenda) => agenda,
                Err(error) => return calendar_failure(error),
            };
            Ok(display(crate::calendar::presentation::calendar_agenda(
                &agenda,
                user.timezone,
                days,
                context.now,
            )))
        }
    }
}

pub(crate) fn calendar_failure(error: CalendarError) -> Result<CommandOutcome, CommandError> {
    match error {
        CalendarError::InvalidName
        | CalendarError::InvalidLocator
        | CalendarError::InvalidFeed
        | CalendarError::UnsupportedRecurrence
        | CalendarError::InvalidDateTime
        | CalendarError::InvalidDays
        | CalendarError::InvalidCadence
        | CalendarError::InvalidRevision
        | CalendarError::InvalidIdempotencyKey => {
            Ok(validation("Calendar input is invalid or unsupported."))
        }
        CalendarError::NotFound => Ok(not_found("Calendar source not found.")),
        CalendarError::AlreadyExists => {
            Ok(conflict("A calendar source with that name already exists."))
        }
        CalendarError::SourceLimit => Ok(conflict(
            "The active calendar source limit has been reached.",
        )),
        CalendarError::EventLimit | CalendarError::FeedTooLarge => Ok(conflict(
            "The calendar feed exceeds its bounded import limit.",
        )),
        CalendarError::RevisionConflict { .. } | CalendarError::IdempotencyConflict => Ok(
            conflict("The calendar operation conflicts with its current state."),
        ),
        CalendarError::SourceUnavailable => {
            Ok(conflict("The calendar source could not be read safely."))
        }
        CalendarError::StaleClaim => Ok(conflict("The calendar refresh is no longer active.")),
        CalendarError::Database(_) | CalendarError::InvalidStoredValue => {
            Err(CommandError::internal(error))
        }
    }
}

pub(crate) fn calendar_add_usage() -> CommandOutcome {
    validation("Usage: /calendar add <name> | <absolute-path-or-https-url>")
}

pub(crate) fn calendar_refresh_usage() -> CommandOutcome {
    validation("Usage: /calendar refresh <calendar-id> <revision>")
}

pub(crate) fn calendar_sync_usage() -> CommandOutcome {
    validation("Usage: /calendar sync <calendar-id> <revision> <off|hourly|6h|daily>")
}

pub(crate) fn calendar_remove_usage() -> CommandOutcome {
    validation("Usage: /calendar remove <calendar-id> <revision> confirm")
}

pub(crate) fn calendar_agenda_usage() -> CommandOutcome {
    validation("Usage: /calendar agenda [1-31]")
}

pub(crate) fn calendar_idempotency_key(source: &SourceEvent, action: &str) -> String {
    productivity_idempotency_key("calendar", source, action)
}
