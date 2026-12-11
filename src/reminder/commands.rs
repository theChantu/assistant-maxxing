//! Reminder commands: list, cancel, and snooze reminders.

use uuid::Uuid;

use crate::{
    command::{args::productivity_idempotency_key, prelude::*},
    reminder::{CancelReminderOutcome, ReminderListFilter, SnoozeReminderOutcome},
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "reminder",
        "/reminder [active|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Reminder(ReminderCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "reminder list",
        "/reminder list [active|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Reminder(ReminderCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "reminder cancel",
        "/reminder cancel <reminder-id> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Reminder(ReminderCommand::Cancel {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "reminder snooze",
        "/reminder snooze <reminder-id> <Nh|Nd>",
        ArgumentCount::Exactly(2),
        |args| {
            Command::Reminder(ReminderCommand::Snooze {
                arguments: args.text(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ReminderCommand {
    List { filter: Option<String> },
    Cancel { arguments: String },
    Snooze { arguments: String },
}

impl ReminderCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::List { .. } => "ListReminders",
            Self::Cancel { .. } => "CancelReminder",
            Self::Snooze { .. } => "SnoozeReminder",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List { .. } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: ReminderCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        ReminderCommand::List { filter } => {
            let filter_name = filter.as_deref();
            let filter = match filter_name {
                None | Some("active") => ReminderListFilter::Active,
                Some("all") => ReminderListFilter::All,
                Some(_) => return Ok(validation("Usage: /reminder [active|all]")),
            };
            let reminders = services
                .list_reminders(user, filter, REMINDER_LIST_LIMIT)
                .await
                .map_err(CommandError::internal)?;
            Ok(CommandOutcome {
                window: Some(crate::reminder::presentation::reminder_window(
                    &reminders,
                    filter_name,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::reminder::presentation::reminders(
                    &reminders,
                    user.timezone,
                    context.now,
                ))
            })
        }
        ReminderCommand::Cancel { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /reminder cancel <reminder-id> confirm"));
            };
            let Ok(id) = Uuid::parse_str(id) else {
                return Ok(validation("Usage: /reminder cancel <reminder-id> confirm"));
            };
            let idempotency_key = productivity_idempotency_key(
                "reminder",
                &context.origin.source,
                &format!("cancel:{id}"),
            );
            let outcome = match services
                .cancel_reminder(user, id, &idempotency_key, context.now)
                .await
                .map_err(CommandError::internal)?
            {
                CancelReminderOutcome::Cancelled => mutated("Reminder cancelled."),
                CancelReminderOutcome::Processing => {
                    conflict("That reminder is already being delivered and cannot be cancelled.")
                }
                CancelReminderOutcome::Delivered => {
                    conflict("That reminder was already delivered.")
                }
                CancelReminderOutcome::Failed => conflict("That reminder delivery already failed."),
                CancelReminderOutcome::NotFound => not_found("Reminder not found."),
                CancelReminderOutcome::IdempotencyConflict => {
                    conflict("That cancellation conflicts with an earlier action.")
                }
            };
            Ok(outcome)
        }
        ReminderCommand::Snooze { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, duration] = fields.as_slice() else {
                return Ok(reminder_snooze_usage());
            };
            let Ok(id) = Uuid::parse_str(id) else {
                return Ok(reminder_snooze_usage());
            };
            let Some(duration) = parse_snooze_duration(duration) else {
                return Ok(reminder_snooze_usage());
            };
            let snoozed_until = context.now + duration;
            let idempotency_key = productivity_idempotency_key(
                "reminder",
                &context.origin.source,
                &format!("snooze:{id}:{}", snoozed_until.timestamp()),
            );
            let outcome = services
                .snooze_reminder(user, id, snoozed_until, &idempotency_key, context.now)
                .await
                .map_err(CommandError::internal)?;
            Ok(match outcome {
                SnoozeReminderOutcome::Snoozed(reminder)
                | SnoozeReminderOutcome::Replayed(reminder) => mutated(format!(
                    "Reminder snoozed until {}.",
                    crate::command::readable::short_time(
                        reminder.due_at,
                        user.timezone,
                        context.now
                    )
                )),
                SnoozeReminderOutcome::Processing => {
                    conflict("That reminder is already being delivered and cannot be snoozed.")
                }
                SnoozeReminderOutcome::Delivered => {
                    conflict("That reminder was already delivered.")
                }
                SnoozeReminderOutcome::Failed => conflict("That reminder delivery already failed."),
                SnoozeReminderOutcome::Cancelled => {
                    conflict("That reminder was already cancelled.")
                }
                SnoozeReminderOutcome::LinkedTodo => validation(
                    "Todo notifications cannot be snoozed independently. Update the todo due time instead.",
                ),
                SnoozeReminderOutcome::NotFound => not_found("Reminder not found."),
                SnoozeReminderOutcome::IdempotencyConflict => {
                    conflict("That reminder snooze conflicts with an earlier request.")
                }
            })
        }
    }
}

pub(crate) const REMINDER_LIST_LIMIT: u32 = 20;

pub(crate) fn reminder_snooze_usage() -> CommandOutcome {
    validation("Usage: /reminder snooze <reminder-id> <Nh|Nd> (maximum 30 days)")
}

pub(crate) fn parse_snooze_duration(value: &str) -> Option<chrono::TimeDelta> {
    if let Some(number) = value.strip_suffix('h') {
        let number = number.parse::<i64>().ok()?;
        return (1..=720)
            .contains(&number)
            .then(|| chrono::TimeDelta::hours(number));
    }
    let number = value.strip_suffix('d')?.parse::<i64>().ok()?;
    (1..=30)
        .contains(&number)
        .then(|| chrono::TimeDelta::days(number))
}
