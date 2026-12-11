//! Today commands: what needs the owner today, and where the daily summary goes.

use crate::{
    automation::{
        AutomationStatus, ResumeResolution,
        commands::{
            automation_failure, automation_idempotency_key, automation_mutation_outcome,
            parse_recurrence_rule,
        },
    },
    calendar::commands::calendar_failure,
    command::{parser::shows_settings, prelude::*},
    conversation::commands::conversation_error,
    project::commands::project_failure,
    today::TodayError,
    todo::commands::todo_failure,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("today", "/today", ArgumentCount::Exactly(0), |_| {
        Command::Today(TodayCommand::Show)
    }),
    spec(
        "today delivery",
        "/today delivery [show|set daily <time>|set weekly <days> <time>|pause|resume [earlier|later|skip]|off confirm]",
        ArgumentCount::AtMost(4),
        |args| {
            Command::Today(TodayCommand::Delivery {
                arguments: args.text(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum TodayCommand {
    Show,
    Delivery { arguments: String },
}

impl TodayCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Show => "Today",
            Self::Delivery { .. } => "TodayDelivery",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::Show => CommandClass::Read,
            Self::Delivery { arguments } if shows_settings(arguments) => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: TodayCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        TodayCommand::Show => {
            let snapshot = match services.today(user, context.now).await {
                Ok(snapshot) => snapshot,
                Err(error) => return today_failure(error),
            };
            Ok(display(crate::command::presentation::today(
                &snapshot,
                crate::command::presentation::Reader::Owner,
                context.now,
            )))
        }
        TodayCommand::Delivery { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            match fields.as_slice() {
                [] | ["show"] => {
                    let delivery = match services.today_delivery(user).await {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(display(
                        crate::command::presentation::today_delivery_settings(
                            delivery.as_ref(),
                            user.timezone,
                            context.now,
                        ),
                    ))
                }
                ["set", "daily", time] => {
                    let Some(recurrence) = parse_recurrence_rule(time, None) else {
                        return Ok(today_delivery_usage());
                    };
                    let delivery = match services
                        .set_today_delivery(
                            user,
                            &context.origin.delivery_target,
                            recurrence,
                            context.now,
                        )
                        .await
                    {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(mutated(format!(
                        "Scheduled Today delivery updated. Next delivery: {}.",
                        delivery.next_run_at.map_or_else(
                            || "needs attention".to_owned(),
                            |at| crate::command::readable::short_time(
                                at,
                                user.timezone,
                                context.now
                            )
                        )
                    )))
                }
                ["set", "weekly", weekdays, time] => {
                    let Some(recurrence) = parse_recurrence_rule(time, Some(weekdays)) else {
                        return Ok(today_delivery_usage());
                    };
                    let delivery = match services
                        .set_today_delivery(
                            user,
                            &context.origin.delivery_target,
                            recurrence,
                            context.now,
                        )
                        .await
                    {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(mutated(format!(
                        "Scheduled Today delivery updated. Next delivery: {}.",
                        delivery.next_run_at.map_or_else(
                            || "needs attention".to_owned(),
                            |at| crate::command::readable::short_time(
                                at,
                                user.timezone,
                                context.now
                            )
                        )
                    )))
                }
                ["pause"] => {
                    let Some(delivery) = (match services.today_delivery(user).await {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    }) else {
                        return Ok(not_found("Scheduled Today delivery is off."));
                    };
                    let key = automation_idempotency_key(&context.origin.source, "today-pause");
                    let outcome = match services
                        .pause_automation(
                            user,
                            delivery.id,
                            Some(delivery.revision),
                            &key,
                            context.now,
                        )
                        .await
                    {
                        Ok(outcome) => outcome,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(automation_mutation_outcome(
                        outcome,
                        "Scheduled Today delivery paused",
                    ))
                }
                ["resume"] | ["resume", "earlier" | "later" | "skip"] => {
                    let resolution = fields.get(1).map(|value| {
                        value
                            .parse::<ResumeResolution>()
                            .expect("matched resolution")
                    });
                    let Some(delivery) = (match services.today_delivery(user).await {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    }) else {
                        return Ok(not_found("Scheduled Today delivery is off."));
                    };
                    let key = automation_idempotency_key(&context.origin.source, "today-resume");
                    let outcome = match services
                        .resume_automation(
                            user,
                            delivery.id,
                            Some(delivery.revision),
                            resolution,
                            &key,
                            context.now,
                        )
                        .await
                    {
                        Ok(outcome) => outcome,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(automation_mutation_outcome(
                        outcome,
                        "Scheduled Today delivery resumed",
                    ))
                }
                ["off", "confirm"] => {
                    let Some(delivery) = (match services.today_delivery(user).await {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    }) else {
                        return Ok(mutated("Scheduled Today delivery is already off."));
                    };
                    if delivery.status == AutomationStatus::Cancelled {
                        return Ok(mutated("Scheduled Today delivery is already off."));
                    }
                    let key = automation_idempotency_key(&context.origin.source, "today-off");
                    let outcome = match services
                        .cancel_automation(
                            user,
                            delivery.id,
                            Some(delivery.revision),
                            &key,
                            context.now,
                        )
                        .await
                    {
                        Ok(outcome) => outcome,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(automation_mutation_outcome(
                        outcome,
                        "Scheduled Today delivery turned off",
                    ))
                }
                _ => Ok(today_delivery_usage()),
            }
        }
    }
}

pub(crate) fn today_delivery_usage() -> CommandOutcome {
    validation(
        "Usage: /today delivery [show|set daily <HH:MM>|set weekly <mon,tue,...> <HH:MM>|pause|resume [earlier|later|skip]|off confirm]",
    )
}

pub(crate) fn today_failure(error: TodayError) -> Result<CommandOutcome, CommandError> {
    match error {
        TodayError::Todo(error) => todo_failure(error),
        TodayError::Reminder(error) => Err(CommandError::internal(error)),
        TodayError::Conversation(error) => Err(conversation_error(error)),
        TodayError::Automation(error) => automation_failure(error),
        TodayError::Project(error) => project_failure(error),
        TodayError::Calendar(error) => calendar_failure(error),
    }
}
