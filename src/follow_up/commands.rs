//! Follow-up commands: list and cancel planned check-ins.

use crate::{
    command::prelude::*,
    follow_up::{CancelFollowUpOutcome, FollowUpError, FollowUpId},
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("followup", "/followup", ArgumentCount::Exactly(0), |_| {
        Command::FollowUp(FollowUpCommand::List)
    }),
    spec(
        "followup list",
        "/followup list",
        ArgumentCount::Exactly(0),
        |_| Command::FollowUp(FollowUpCommand::List),
    ),
    spec(
        "followup cancel",
        "/followup cancel <id>",
        ArgumentCount::AtMost(1),
        |args| Command::FollowUp(FollowUpCommand::Cancel { id: args.first() }),
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum FollowUpCommand {
    List,
    Cancel { id: Option<String> },
}

impl FollowUpCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::List => "ListFollowUps",
            Self::Cancel { .. } => "CancelFollowUp",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: FollowUpCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        FollowUpCommand::List => match services.follow_ups(user, context.now).await {
            Ok(follow_ups) => Ok(CommandOutcome {
                window: Some(crate::follow_up::presentation::follow_up_window(
                    &follow_ups,
                    user.timezone,
                )),
                ..display(crate::follow_up::presentation::follow_ups(
                    &follow_ups,
                    user.timezone,
                ))
            }),
            Err(error) => Err(CommandError::internal(error)),
        },
        FollowUpCommand::Cancel { id } => {
            let Some(Ok(id)) = id.as_deref().map(str::parse::<FollowUpId>) else {
                return Ok(validation("Usage: /followup cancel <id>"));
            };
            match services.cancel_follow_up(user, id, context.now).await {
                Ok(CancelFollowUpOutcome::Cancelled(follow_up)) => Ok(mutated(format!(
                    "I won't check in about \"{}\".",
                    follow_up.topic
                ))),
                Ok(CancelFollowUpOutcome::AlreadySettled(follow_up)) => Ok(validation(format!(
                    "That follow-up is already {}.",
                    follow_up.status.as_str()
                ))),
                Err(FollowUpError::NotFound) => Ok(not_found("Follow-up not found.")),
                Err(error) => Err(CommandError::internal(error)),
            }
        }
    }
}
