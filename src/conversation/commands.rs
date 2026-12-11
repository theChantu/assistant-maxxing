//! Conversation commands: start a new conversation, retry or revert a message, and search, open,
//! delete, or export history.

use crate::{
    command::{export::serialize_export, outcome::NeutralArtifact, prelude::*, presentation},
    conversation::{ConversationError, TurnOutcome},
    model::gateway::ModelFailureKind,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("new", "/new", ArgumentCount::Exactly(0), |_| {
        Command::Conversation(ConversationCommand::New)
    }),
    spec(
        "retry",
        "/retry [message-id]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Conversation(ConversationCommand::Retry {
                message_id: args.first(),
            })
        },
    ),
    spec(
        "revert",
        "/revert <message-id>",
        ArgumentCount::Exactly(1),
        |args| {
            Command::Conversation(ConversationCommand::Revert {
                message_id: args.first().unwrap_or_default(),
            })
        },
    ),
    spec("history", "/history", ArgumentCount::Exactly(0), |_| {
        Command::Conversation(ConversationCommand::List)
    }),
    spec(
        "history list",
        "/history list",
        ArgumentCount::Exactly(0),
        |_| Command::Conversation(ConversationCommand::List),
    ),
    spec(
        "history search",
        "/history search [project=<id>] [from=YYYY-MM-DD] [to=YYYY-MM-DD] [phrase]",
        ArgumentCount::Any,
        |args| Command::Conversation(ConversationCommand::Search { query: args.text() }),
    ),
    spec(
        "history exchange",
        "/history exchange <message-id>",
        ArgumentCount::Exactly(1),
        |args| {
            Command::Conversation(ConversationCommand::Exchange {
                message_id: args.first(),
            })
        },
    ),
    spec(
        "history open",
        "/history open [conversation-id]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Conversation(ConversationCommand::Open {
                conversation_id: args.first(),
            })
        },
    ),
    spec(
        "history delete",
        "/history delete <conversation-id|current> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Conversation(ConversationCommand::Delete {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "history export",
        "/history export [conversation-id|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Conversation(ConversationCommand::Export {
                target: args.first(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ConversationCommand {
    New,
    Retry { message_id: Option<String> },
    Revert { message_id: String },
    List,
    Open { conversation_id: Option<String> },
    Search { query: String },
    Exchange { message_id: Option<String> },
    Delete { arguments: String },
    Export { target: Option<String> },
}

impl ConversationCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::New => "NewConversation",
            Self::Retry { .. } => "RetryTurn",
            Self::Revert { .. } => "RevertTurn",
            Self::List => "ListHistory",
            Self::Open { .. } => "OpenHistory",
            Self::Search { .. } => "SearchHistory",
            Self::Exchange { .. } => "OpenExchange",
            Self::Delete { .. } => "DeleteHistory",
            Self::Export { .. } => "ExportHistory",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List | Self::Export { .. } | Self::Exchange { .. } => CommandClass::Read,
            Self::Retry { .. } => CommandClass::Turn,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: ConversationCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        ConversationCommand::New => {
            services
                .new_conversation(user, context.now)
                .await
                .map_err(conversation_error)?;
            Ok(mutated("Started a new conversation."))
        }
        ConversationCommand::Retry { message_id } => {
            let turn = services
                .retry_turn(user, context.origin, message_id.as_deref(), context.now)
                .await
                .map_err(conversation_error)?;
            let mut outcome = CommandOutcome::default();
            append_turn_outcome(&mut outcome, turn, user.timezone, context.now);
            Ok(outcome)
        }
        ConversationCommand::Revert { message_id } => {
            services
                .revert_turn(user, &message_id)
                .await
                .map_err(conversation_error)?;
            Ok(mutated(
                "Reverted that message and everything after it. Actions already taken were kept.",
            ))
        }
        ConversationCommand::List => {
            let history = services
                .list_conversations(user, HISTORY_LIMIT)
                .await
                .map_err(conversation_error)?;
            Ok(CommandOutcome {
                window: Some(crate::conversation::presentation::history_window(
                    &history,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::conversation::presentation::history(
                    &history,
                    user.timezone,
                    context.now,
                ))
            })
        }
        ConversationCommand::Search { query } => {
            let Some(search) =
                crate::conversation::search::HistorySearch::from_command(&query, user.timezone)
            else {
                return Ok(validation(
                    "Usage: /history search [project=<id>] [from=YYYY-MM-DD] [to=YYYY-MM-DD] [phrase] \
                     (at least one filter; phrases are 1–100 characters)",
                ));
            };
            let matches = services
                .search_history(user, &search)
                .await
                .map_err(conversation_error)?;
            Ok(CommandOutcome {
                window: Some(crate::conversation::presentation::history_matches_window(
                    query.trim(),
                    &matches,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::conversation::presentation::history_matches(
                    &matches,
                    user.timezone,
                    context.now,
                ))
            })
        }
        ConversationCommand::Exchange { message_id } => {
            let Some(id) = message_id.filter(|id| valid_uuid(id)) else {
                return Ok(validation("Usage: /history exchange <message-id>"));
            };
            let exchange = services
                .conversation_exchange(user, &id)
                .await
                .map_err(conversation_error)?;
            Ok(CommandOutcome {
                window: Some(crate::conversation::presentation::exchange_window(
                    &exchange,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::conversation::presentation::exchange(
                    &exchange,
                    user.timezone,
                    context.now,
                ))
            })
        }
        ConversationCommand::Open { conversation_id } => {
            let Some(id) = conversation_id.filter(|id| valid_uuid(id)) else {
                return Ok(validation("/history open <conversation-id>"));
            };
            match services.activate_conversation(user, &id, context.now).await {
                Ok(()) => Ok(mutated("Resumed that conversation.")),
                Err(ConversationError::NotFound) => Ok(not_found("Conversation not found.")),
                Err(error) => Err(conversation_error(error)),
            }
        }
        ConversationCommand::Delete { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [target, "confirm"] = fields.as_slice() else {
                return Ok(validation(
                    "/history delete <conversation-id|current> confirm",
                ));
            };
            let target = if *target == "current" {
                None
            } else if valid_uuid(target) {
                Some(*target)
            } else {
                return Ok(validation(
                    "/history delete <conversation-id|current> confirm",
                ));
            };
            match services.delete_conversation(user, target).await {
                Ok(()) => Ok(mutated("Conversation permanently deleted.")),
                Err(ConversationError::NotFound) => Ok(not_found("Conversation not found.")),
                Err(error) => Err(conversation_error(error)),
            }
        }
        ConversationCommand::Export { target } => {
            let target = match target.as_deref() {
                None | Some("all") => None,
                Some(id) if valid_uuid(id) => Some(id),
                Some(_) => return Ok(validation("/history export [conversation-id|all]")),
            };
            let export = match services.export_conversations(user, target).await {
                Ok(export) => export,
                Err(ConversationError::NotFound) => {
                    return Ok(not_found("Conversation history is empty."));
                }
                Err(ConversationError::ExportTooLarge) => {
                    return Ok(input_too_large(
                        "Conversation export exceeds the export limit.",
                    ));
                }
                Err(error) => return Err(conversation_error(error)),
            };
            let Some(bytes) = serialize_export(&export).map_err(CommandError::internal)? else {
                return Ok(input_too_large(
                    "Conversation export exceeds the 10 MiB export limit.",
                ));
            };
            let file_name = target
                .map(|id| format!("conversation-{id}.json"))
                .unwrap_or_else(|| "conversation-history.json".to_owned());
            Ok(CommandOutcome {
                artifact: Some(NeutralArtifact {
                    file_name,
                    media_type: "application/json".to_owned(),
                    bytes,
                }),
                ..CommandOutcome::default()
            })
        }
    }
}

pub(crate) const HISTORY_LIMIT: u32 = 10;

pub(crate) const ASSISTANT_FAILURE_MESSAGE: &str =
    "I couldn't reach the model just now. Please try again.";

pub(crate) fn conversation_error(error: ConversationError) -> CommandError {
    if matches!(error, ConversationError::InputTooLarge) {
        return CommandError::input_too_large(
            "That message is too large for the selected model's context window.",
            error,
        );
    }
    if matches!(error, ConversationError::NotFound) {
        return CommandError::not_found("Conversation not found.", error);
    }
    if matches!(error, ConversationError::InvalidOrigin) {
        return CommandError::forbidden("This operation is not permitted.", error);
    }
    let message = match &error {
        ConversationError::TurnInProgress => "That message is already being processed.",
        ConversationError::PreviousTurnFailed => {
            "That message already failed. Use /retry to try it again."
        }
        ConversationError::ToolLimitExceeded => {
            "The model requested too many tool calls. Please try again."
        }
        ConversationError::IdempotencyConflict => {
            "That message identifier conflicts with an earlier request."
        }
        _ if error.model_failure_kind() == Some(ModelFailureKind::RateLimited) => {
            "The model provider is rate limiting requests. Wait a moment, then retry."
        }
        _ if error.model_failure_kind() == Some(ModelFailureKind::ModelUnavailable) => {
            "Your selected model is unavailable. Use /model to choose another, or /model reset. Administrators can refresh the source with /model browse <source> --refresh."
        }
        _ => error
            .model_user_message()
            .unwrap_or(ASSISTANT_FAILURE_MESSAGE),
    };
    if matches!(
        error,
        ConversationError::TurnInProgress
            | ConversationError::PreviousTurnFailed
            | ConversationError::IdempotencyConflict
            | ConversationError::PendingApproval
            | ConversationError::ApprovalUnavailable
    ) {
        CommandError::conflict(message, error)
    } else if error.model_failure_kind().is_some()
        || matches!(
            error,
            ConversationError::ToolLimitExceeded | ConversationError::InvalidToolCall
        )
    {
        CommandError::unavailable(message, error)
    } else {
        CommandError::internal(error)
    }
}

pub(crate) fn append_turn_outcome(
    outcome: &mut CommandOutcome,
    turn: TurnOutcome,
    timezone: chrono_tz::Tz,
    now: chrono::DateTime<chrono::Utc>,
) {
    match turn {
        TurnOutcome::Completed(response) => {
            outcome.display.messages.push(response.text);
            outcome.model_choices.extend(response.choices);
        }
        TurnOutcome::AwaitingApproval(approvals) => {
            outcome
                .approvals
                .extend(presentation::approvals(approvals, timezone, now));
        }
    }
}
