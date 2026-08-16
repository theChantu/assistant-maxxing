use teloxide::{
    RequestError,
    dispatching::{UpdateFilterExt, UpdateHandler},
    dptree,
    error_handlers::LoggingErrorHandler,
    payloads::SendMessageSetters,
    prelude::{Bot, Dispatcher, Message, Requester, Update},
    types::{CallbackQuery, ChatId, InlineKeyboardButton, InlineKeyboardMarkup, UserId},
};
use thiserror::Error;
use tracing::{error, info, warn};

mod conversation_commands;
mod model_commands;
mod reminder_commands;

use crate::{
    application::ApplicationServices,
    conversation::{
        ApprovalDecision, ApprovalProvenance, ApprovalSummary, ConversationError, InvocationOrigin,
        TurnOutcome,
    },
    identity::{IdentityError, User},
    model::{catalog::CatalogError, gateway::ModelFailureKind},
    reminder::{
        store::StoreError as ReminderStoreError,
        worker::{DeliveryFailure, DeliveryFailureKind, ReminderSender},
    },
    transport::{DeliveryTarget, ExternalId, OperationId, Principal, SourceEvent, Transport},
};

const TELEGRAM_MESSAGE_LIMIT: usize = 4096;
const ASSISTANT_FAILURE_MESSAGE: &str = "I couldn't reach the model just now. Please try again.";
const ACCESS_REQUIRED_MESSAGE: &str = "This assistant is invitation-only.";
const INVALID_INVITE_MESSAGE: &str = "That invitation is invalid or expired.";

pub(crate) struct TelegramBot {
    bot: Bot,
    services: ApplicationServices,
    default_timezone: chrono_tz::Tz,
}

impl TelegramBot {
    pub(crate) fn new(
        bot_token: String,
        services: ApplicationServices,
        default_timezone: chrono_tz::Tz,
    ) -> Self {
        Self {
            bot: Bot::new(bot_token),
            services,
            default_timezone,
        }
    }

    pub(crate) fn client(&self) -> Bot {
        self.bot.clone()
    }

    pub(crate) async fn run(&self) -> Result<(), TelegramError> {
        let bot = self.bot.clone();
        let bot_info = bot.get_me().await?;
        let bot_username = bot_info.username().to_owned();

        info!(bot_username, "connected to Telegram");

        Dispatcher::builder(bot, message_handler())
            .dependencies(dptree::deps![
                self.services.clone(),
                self.default_timezone,
                bot_username
            ])
            .error_handler(LoggingErrorHandler::with_custom_text(
                "Telegram update handler failed",
            ))
            .enable_ctrlc_handler()
            .build()
            .dispatch()
            .await;

        Ok(())
    }
}

fn message_handler() -> UpdateHandler<TelegramError> {
    dptree::entry()
        .branch(Update::filter_message().endpoint(receive_message))
        .branch(Update::filter_callback_query().endpoint(receive_callback))
}

fn reject_non_private_message(message: &Message) -> bool {
    if !message.chat.is_private() {
        warn!(
            chat_id = message.chat.id.0,
            telegram_user_id = ?message.from.as_ref().map(|user| user.id.0),
            message_id = message.id.0,
            "ignored non-private Telegram message"
        );
        return true;
    }

    false
}

async fn receive_message(
    bot: Bot,
    message: Message,
    services: ApplicationServices,
    default_timezone: chrono_tz::Tz,
    bot_username: String,
) -> Result<(), TelegramError> {
    if reject_non_private_message(&message) {
        return Ok(());
    }

    let Some(sender) = message.from.as_ref() else {
        warn!(
            chat_id = message.chat.id.0,
            message_id = message.id.0,
            "ignored Telegram message without sender"
        );
        return Ok(());
    };
    if message.chat.id.0 != sender.id.0 as i64 {
        warn!(
            chat_id = message.chat.id.0,
            telegram_user_id = sender.id.0,
            message_id = message.id.0,
            "ignored private Telegram message with mismatched sender and chat"
        );
        return Ok(());
    }
    let Some(text) = message.text() else {
        return Ok(());
    };
    if command_targets_other_bot(text, &bot_username) {
        return Ok(());
    }
    let command = parse_command(text);

    if let Some(Command::Start(Some(token))) = command.as_ref() {
        return redeem_invite(
            &bot,
            &message,
            &services,
            sender.id,
            token,
            default_timezone,
        )
        .await;
    }

    let principal = telegram_principal(sender.id);
    let Some(user) = services.resolve_principal(&principal).await? else {
        warn!(
            chat_id = message.chat.id.0,
            telegram_user_id = sender.id.0,
            message_id = message.id.0,
            "ignored unregistered Telegram user"
        );
        bot.send_message(message.chat.id, ACCESS_REQUIRED_MESSAGE)
            .await?;
        return Ok(());
    };

    if !user.is_active() {
        warn!(
            user_id = user.id.as_i64(),
            telegram_user_id = sender.id.0,
            message_id = message.id.0,
            "ignored disabled Telegram user"
        );
        bot.send_message(message.chat.id, ACCESS_REQUIRED_MESSAGE)
            .await?;
        return Ok(());
    }

    match command {
        Some(Command::Start(_)) => {
            bot.send_message(message.chat.id, "Your account is already active.")
                .await?;
            return Ok(());
        }
        Some(Command::Invite) => {
            return create_invite(&bot, &message, &services, &user, &bot_username).await;
        }
        Some(Command::Disable(target)) => {
            return disable_user(&bot, &message, &services, &user, target).await;
        }
        Some(Command::New) => {
            return conversation_commands::new_conversation(&bot, &message, &services, &user).await;
        }
        Some(Command::History) => {
            return conversation_commands::history(&bot, &message, &services, &user).await;
        }
        Some(Command::HistoryOpen(id)) => {
            return conversation_commands::open(&bot, &message, &services, &user, id).await;
        }
        Some(Command::HistoryDelete(arguments)) => {
            return conversation_commands::delete(&bot, &message, &services, &user, arguments)
                .await;
        }
        Some(Command::HistoryExport(target)) => {
            return conversation_commands::export(&bot, &message, &services, &user, target).await;
        }
        Some(Command::Providers) => {
            return model_commands::list_providers(&bot, &message, &services, &user).await;
        }
        Some(Command::Models) => {
            return model_commands::list_models(&bot, &message, &services, &user).await;
        }
        Some(Command::Model(alias)) => {
            return model_commands::select_model(&bot, &message, &services, &user, alias).await;
        }
        Some(Command::ModelReset) => {
            return model_commands::reset_model_selection(&bot, &message, &services, &user).await;
        }
        Some(Command::ModelCatalog) => {
            return model_commands::list_model_catalog(&bot, &message, &services, &user).await;
        }
        Some(Command::ProviderAdd(arguments)) => {
            return model_commands::add_provider(&bot, &message, &services, &user, arguments).await;
        }
        Some(Command::ProviderDisable(name)) => {
            return model_commands::disable_provider(&bot, &message, &services, &user, name).await;
        }
        Some(Command::ModelAdd(arguments)) => {
            return model_commands::add_model(&bot, &message, &services, &user, arguments).await;
        }
        Some(Command::ModelDefault(alias)) => {
            return model_commands::set_default_model(&bot, &message, &services, &user, alias)
                .await;
        }
        Some(Command::ModelDisable(alias)) => {
            return model_commands::disable_model(&bot, &message, &services, &user, alias).await;
        }
        Some(Command::Approvals) => {
            return send_pending_approvals(&bot, message.chat.id, &services, &user).await;
        }
        Some(Command::Approve(id)) => {
            return handle_approval_decision(
                &bot,
                message.chat.id,
                &services,
                &user,
                id,
                ApprovalDecision::Approve,
                "command",
            )
            .await;
        }
        Some(Command::Reject(id)) => {
            return handle_approval_decision(
                &bot,
                message.chat.id,
                &services,
                &user,
                id,
                ApprovalDecision::Reject,
                "command",
            )
            .await;
        }
        Some(Command::Reminders(filter)) => {
            return reminder_commands::list(&bot, &message, &services, &user, filter).await;
        }
        Some(Command::ReminderCancel(arguments)) => {
            return reminder_commands::cancel(&bot, &message, &services, &user, arguments).await;
        }
        Some(Command::Timezone(value)) => {
            return reminder_commands::timezone(&bot, &message, &services, &user, value).await;
        }
        None => {}
    }

    if text.trim_start().starts_with('/') {
        bot.send_message(message.chat.id, "Unknown command.")
            .await?;
        return Ok(());
    }

    info!(
        user_id = user.id.as_i64(),
        chat_id = message.chat.id.0,
        telegram_user_id = sender.id.0,
        message_id = message.id.0,
        text_length = text.chars().count(),
        "received Telegram text message"
    );

    let transport = Transport::telegram();
    let origin = InvocationOrigin {
        source: SourceEvent::new(
            transport.clone(),
            ExternalId::new(message.chat.id.0.to_string()).expect("Telegram chat ID is valid"),
            OperationId::new(message.id.0.to_string()).expect("Telegram message ID is valid"),
            text.as_bytes(),
        ),
        delivery_target: DeliveryTarget::new(
            transport,
            ExternalId::new(message.chat.id.0.to_string()).expect("Telegram chat ID is valid"),
        ),
        timezone: user.timezone,
    };
    let response = match services
        .submit_turn(&user, origin, text, chrono::Utc::now())
        .await
    {
        Ok(TurnOutcome::Completed(response)) => {
            info!(
                user_id = user.id.as_i64(),
                reused_response = response.reused,
                "completed conversation turn"
            );
            response.text
        }
        Ok(TurnOutcome::AwaitingApproval(approvals)) => {
            return send_approvals(&bot, message.chat.id, approvals, user.timezone).await;
        }
        Err(failure) => {
            let failure_kind = failure.model_failure_kind();
            error!(
                chat_id = message.chat.id.0,
                message_id = message.id.0,
                failure_kind = ?failure_kind,
                http_status = ?failure.http_status().map(|status| status.as_u16()),
                "assistant response failed"
            );
            let response = match &failure {
                ConversationError::InputTooLarge => {
                    "That message is too large for the selected model's context window."
                }
                ConversationError::TurnInProgress => "That message is already being processed.",
                ConversationError::PreviousTurnFailed => {
                    "That message already failed. Send it again as a new message to retry."
                }
                ConversationError::ToolLimitExceeded => {
                    "The model requested too many tool calls. Please try again."
                }
                ConversationError::IdempotencyConflict => {
                    "That message identifier conflicts with an earlier request."
                }
                _ => match failure.model_failure_kind() {
                    Some(ModelFailureKind::ModelUnavailable) => {
                        "Your selected model is unavailable. Use /models to choose another, or /model_reset."
                    }
                    Some(_) => ASSISTANT_FAILURE_MESSAGE,
                    None => ASSISTANT_FAILURE_MESSAGE,
                },
            };
            bot.send_message(message.chat.id, response).await?;
            return Ok(());
        }
    };

    for chunk in split_message(&response, TELEGRAM_MESSAGE_LIMIT) {
        bot.send_message(message.chat.id, chunk).await?;
    }

    Ok(())
}

async fn receive_callback(
    bot: Bot,
    query: CallbackQuery,
    services: ApplicationServices,
) -> Result<(), TelegramError> {
    bot.answer_callback_query(query.id.clone()).await?;
    let Some((decision, approval_id)) = query.data.as_deref().and_then(parse_approval_callback)
    else {
        return Ok(());
    };
    let Some(message) = query.message.as_ref() else {
        return Ok(());
    };
    let chat = message.chat();
    if !chat.is_private() || chat.id.0 != query.from.id.0 as i64 {
        return Ok(());
    }
    let principal = telegram_principal(query.from.id);
    let Some(user) = services.resolve_principal(&principal).await? else {
        return Ok(());
    };
    if !user.is_active() {
        return Ok(());
    }

    handle_approval_decision(
        &bot,
        chat.id,
        &services,
        &user,
        Some(approval_id),
        decision,
        "callback",
    )
    .await
}

fn parse_approval_callback(value: &str) -> Option<(ApprovalDecision, &str)> {
    let (action, approval_id) = value.split_once(':')?;
    if uuid::Uuid::parse_str(approval_id).is_err() {
        return None;
    }
    match action {
        "approve" => Some((ApprovalDecision::Approve, approval_id)),
        "reject" => Some((ApprovalDecision::Reject, approval_id)),
        _ => None,
    }
}

async fn send_pending_approvals(
    bot: &Bot,
    chat_id: teloxide::types::ChatId,
    services: &ApplicationServices,
    user: &User,
) -> Result<(), TelegramError> {
    let approvals = services.pending_approvals(user, chrono::Utc::now()).await?;
    if approvals.is_empty() {
        bot.send_message(chat_id, "No actions are waiting for approval.")
            .await?;
        return Ok(());
    }
    send_approvals(bot, chat_id, approvals, user.timezone).await
}

async fn send_approvals(
    bot: &Bot,
    chat_id: teloxide::types::ChatId,
    approvals: Vec<ApprovalSummary>,
    timezone: chrono_tz::Tz,
) -> Result<(), TelegramError> {
    for approval in approvals {
        send_approval(bot, chat_id, approval, timezone).await?;
    }
    Ok(())
}

async fn send_approval(
    bot: &Bot,
    chat_id: teloxide::types::ChatId,
    approval: ApprovalSummary,
    timezone: chrono_tz::Tz,
) -> Result<(), TelegramError> {
    let keyboard = InlineKeyboardMarkup::new([[
        InlineKeyboardButton::callback("Approve", format!("approve:{}", approval.id)),
        InlineKeyboardButton::callback("Reject", format!("reject:{}", approval.id)),
    ]]);
    let text = format!(
        "Approval {}\n{}\nExpires: {}",
        approval.id,
        approval.summary,
        chrono::DateTime::from_timestamp(approval.expires_at_unix, 0).map_or_else(
            || "unknown".to_owned(),
            |value| value.with_timezone(&timezone).to_rfc3339(),
        )
    );
    bot.send_message(chat_id, text)
        .reply_markup(keyboard)
        .await?;
    Ok(())
}

async fn handle_approval_decision(
    bot: &Bot,
    chat_id: teloxide::types::ChatId,
    services: &ApplicationServices,
    user: &User,
    approval_id: Option<&str>,
    decision: ApprovalDecision,
    method: &str,
) -> Result<(), TelegramError> {
    let Some(approval_id) = approval_id.filter(|id| uuid::Uuid::parse_str(id).is_ok()) else {
        bot.send_message(
            chat_id,
            "Usage: /approve <approval-id> or /reject <approval-id>",
        )
        .await?;
        return Ok(());
    };
    let result = match services
        .decide_approval(
            user,
            approval_id,
            decision,
            ApprovalProvenance {
                identity_id: user.identity_id.clone(),
                transport: Transport::telegram(),
                method: ExternalId::new(method).expect("Telegram approval method is valid"),
            },
            chrono::Utc::now(),
        )
        .await
    {
        Ok(result) => result,
        Err(ConversationError::ApprovalUnavailable) => {
            bot.send_message(
                chat_id,
                "That approval is unavailable or was already decided.",
            )
            .await?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let status = if result.approved {
        "Action approved."
    } else {
        "Action rejected or expired."
    };
    bot.send_message(chat_id, status).await?;
    if let Some(outcome) = result.outcome {
        match outcome {
            TurnOutcome::Completed(response) => {
                for chunk in split_message(&response.text, TELEGRAM_MESSAGE_LIMIT) {
                    bot.send_message(chat_id, chunk).await?;
                }
            }
            TurnOutcome::AwaitingApproval(approvals) => {
                send_approvals(bot, chat_id, approvals, user.timezone).await?;
            }
        }
    }
    Ok(())
}

async fn redeem_invite(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    telegram_id: UserId,
    token: &str,
    default_timezone: chrono_tz::Tz,
) -> Result<(), TelegramError> {
    match services
        .redeem_invite(
            &telegram_principal(telegram_id),
            token,
            default_timezone,
            chrono::Utc::now(),
        )
        .await
    {
        Ok(user) => {
            info!(
                user_id = user.id.as_i64(),
                telegram_user_id = telegram_id.0,
                "Telegram user accepted invitation"
            );
            bot.send_message(message.chat.id, "Welcome. Your account is now active.")
                .await?;
        }
        Err(IdentityError::InvalidInvite) => {
            bot.send_message(message.chat.id, INVALID_INVITE_MESSAGE)
                .await?;
        }
        Err(IdentityError::AlreadyRegistered) => {
            bot.send_message(message.chat.id, "Your account is already registered.")
                .await?;
        }
        Err(error) => return Err(error.into()),
    }

    Ok(())
}

async fn create_invite(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    user: &User,
    bot_username: &str,
) -> Result<(), TelegramError> {
    if !user.is_admin() {
        bot.send_message(
            message.chat.id,
            "Only administrators can create invitations.",
        )
        .await?;
        return Ok(());
    }

    let invite = services.create_invite(user, chrono::Utc::now()).await?;
    let link = format!("https://t.me/{bot_username}?start={}", invite.token);
    let response = format!(
        "One-time invitation (expires {}):\n{link}",
        invite.expires_at.to_rfc3339()
    );
    bot.send_message(message.chat.id, response).await?;

    Ok(())
}

async fn disable_user(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    user: &User,
    target: Option<&str>,
) -> Result<(), TelegramError> {
    if !user.is_admin() {
        bot.send_message(message.chat.id, "Only administrators can disable users.")
            .await?;
        return Ok(());
    }

    let Some(target) = target
        .and_then(|value| value.parse::<u64>().ok())
        .map(UserId)
    else {
        bot.send_message(message.chat.id, "Usage: /disable <telegram-user-id>")
            .await?;
        return Ok(());
    };
    let Some(target_user) = services
        .resolve_principal(&telegram_principal(target))
        .await?
    else {
        bot.send_message(message.chat.id, "No registered user has that Telegram ID.")
            .await?;
        return Ok(());
    };
    match services
        .disable_user(user, &target_user, chrono::Utc::now())
        .await
    {
        Ok(()) => {
            info!(
                actor_user_id = user.id.as_i64(),
                disabled_user_id = target_user.id.as_i64(),
                "disabled assistant user"
            );
            bot.send_message(message.chat.id, "User disabled.").await?;
        }
        Err(IdentityError::Forbidden) => {
            bot.send_message(message.chat.id, "That user cannot be disabled.")
                .await?;
        }
        Err(error) => return Err(error.into()),
    }

    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Command<'a> {
    Start(Option<&'a str>),
    Invite,
    Disable(Option<&'a str>),
    New,
    History,
    HistoryOpen(Option<&'a str>),
    HistoryDelete(&'a str),
    HistoryExport(Option<&'a str>),
    Providers,
    Models,
    Model(Option<&'a str>),
    ModelReset,
    ModelCatalog,
    ProviderAdd(&'a str),
    ProviderDisable(Option<&'a str>),
    ModelAdd(&'a str),
    ModelDefault(Option<&'a str>),
    ModelDisable(Option<&'a str>),
    Approvals,
    Approve(Option<&'a str>),
    Reject(Option<&'a str>),
    Reminders(Option<&'a str>),
    ReminderCancel(&'a str),
    Timezone(Option<&'a str>),
}

fn parse_command(text: &str) -> Option<Command<'_>> {
    let text = text.trim();
    let split_at = text.find(char::is_whitespace).unwrap_or(text.len());
    let command = text[..split_at].split('@').next()?;
    let arguments = text[split_at..].trim();
    let first_argument = (!arguments.is_empty())
        .then(|| arguments.split_whitespace().next())
        .flatten();
    let argument_count = arguments.split_whitespace().count();

    match command {
        "/start" => Some(Command::Start(first_argument)),
        "/invite" if arguments.is_empty() => Some(Command::Invite),
        "/disable" => Some(Command::Disable(first_argument)),
        "/new" if arguments.is_empty() => Some(Command::New),
        "/history" if arguments.is_empty() => Some(Command::History),
        "/history_open" if argument_count <= 1 => Some(Command::HistoryOpen(first_argument)),
        "/history_delete" => Some(Command::HistoryDelete(arguments)),
        "/history_export" if argument_count <= 1 => Some(Command::HistoryExport(first_argument)),
        "/providers" if arguments.is_empty() => Some(Command::Providers),
        "/models" if arguments.is_empty() => Some(Command::Models),
        "/model" => Some(Command::Model(first_argument)),
        "/model_reset" if arguments.is_empty() => Some(Command::ModelReset),
        "/model_catalog" if arguments.is_empty() => Some(Command::ModelCatalog),
        "/provider_add" => Some(Command::ProviderAdd(arguments)),
        "/provider_disable" => Some(Command::ProviderDisable(first_argument)),
        "/model_add" => Some(Command::ModelAdd(arguments)),
        "/model_default" => Some(Command::ModelDefault(first_argument)),
        "/model_disable" => Some(Command::ModelDisable(first_argument)),
        "/approvals" if arguments.is_empty() => Some(Command::Approvals),
        "/approve" if argument_count <= 1 => Some(Command::Approve(first_argument)),
        "/reject" if argument_count <= 1 => Some(Command::Reject(first_argument)),
        "/reminders" if argument_count <= 1 => Some(Command::Reminders(first_argument)),
        "/reminder_cancel" => Some(Command::ReminderCancel(arguments)),
        "/timezone" if argument_count <= 1 => Some(Command::Timezone(first_argument)),
        _ => None,
    }
}

fn command_targets_other_bot(text: &str, bot_username: &str) -> bool {
    text.split_whitespace()
        .next()
        .filter(|command| command.starts_with('/'))
        .and_then(|command| command.split_once('@'))
        .is_some_and(|(_, target)| !target.eq_ignore_ascii_case(bot_username))
}

fn split_message(message: &str, max_chars: usize) -> Vec<&str> {
    assert!(max_chars > 0, "message chunk size must be positive");

    let mut chunks = Vec::new();
    let mut remaining = message;

    while !remaining.is_empty() {
        let mut hard_split = None;
        let mut preferred_split = None;

        for (char_index, (byte_index, character)) in remaining.char_indices().enumerate() {
            if char_index == max_chars {
                hard_split = Some(byte_index);
                break;
            }

            if character.is_whitespace() && char_index + 1 >= max_chars / 2 {
                preferred_split = Some(byte_index + character.len_utf8());
            }
        }

        let Some(hard_split) = hard_split else {
            chunks.push(remaining);
            break;
        };
        let split_at = preferred_split.unwrap_or(hard_split);

        chunks.push(&remaining[..split_at]);
        remaining = &remaining[split_at..];
    }

    chunks
}

fn telegram_principal(user_id: UserId) -> Principal {
    Principal::new(
        Transport::telegram(),
        ExternalId::new(user_id.0.to_string()).expect("Telegram user ID is valid"),
    )
}

impl ReminderSender for Bot {
    async fn send(&self, target: &DeliveryTarget, content: &str) -> Result<(), DeliveryFailure> {
        if target.transport != Transport::telegram() {
            return Err(DeliveryFailure::new(DeliveryFailureKind::Provider));
        }
        let chat_id = target
            .address
            .as_str()
            .parse::<i64>()
            .map_err(|_| DeliveryFailure::new(DeliveryFailureKind::AddressChanged))?;
        self.send_message(ChatId(chat_id), content)
            .await
            .map(|_| ())
            .map_err(telegram_delivery_failure)
    }
}

fn telegram_delivery_failure(error: RequestError) -> DeliveryFailure {
    match error {
        RequestError::RetryAfter(seconds) => {
            DeliveryFailure::retry_after(DeliveryFailureKind::RateLimited, seconds.duration())
        }
        RequestError::Network(error) if error.is_timeout() => {
            DeliveryFailure::new(DeliveryFailureKind::Timeout)
        }
        RequestError::Network(_) => DeliveryFailure::new(DeliveryFailureKind::Network),
        RequestError::Api(_) => DeliveryFailure::new(DeliveryFailureKind::Provider),
        RequestError::MigrateToChatId(_) => {
            DeliveryFailure::new(DeliveryFailureKind::AddressChanged)
        }
        RequestError::InvalidJson { .. } => {
            DeliveryFailure::new(DeliveryFailureKind::InvalidResponse)
        }
        RequestError::Io(_) => DeliveryFailure::new(DeliveryFailureKind::Io),
    }
}

#[derive(Debug, Error)]
pub(crate) enum TelegramError {
    #[error("Telegram request failed")]
    Request(#[from] teloxide::RequestError),

    #[error(transparent)]
    Identity(#[from] IdentityError),

    #[error(transparent)]
    Catalog(#[from] CatalogError),

    #[error(transparent)]
    Reminder(#[from] ReminderStoreError),

    #[error(transparent)]
    Conversation(#[from] ConversationError),

    #[error("conversation export serialization failed")]
    Serialization(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::{
        ApprovalDecision, Command, command_targets_other_bot, parse_approval_callback,
        parse_command, split_message,
    };

    #[test]
    fn parses_identity_commands() {
        assert_eq!(
            parse_command("/start abc123"),
            Some(Command::Start(Some("abc123")))
        );
        assert_eq!(
            parse_command("/invite@assistant_bot"),
            Some(Command::Invite)
        );
        assert_eq!(
            parse_command("/disable 123456789"),
            Some(Command::Disable(Some("123456789")))
        );
        assert_eq!(parse_command("hello"), None);
    }

    #[test]
    fn parses_model_catalog_commands() {
        assert_eq!(parse_command("/providers"), Some(Command::Providers));
        assert_eq!(parse_command("/models"), Some(Command::Models));
        assert_eq!(
            parse_command("/model@assistant_bot companion"),
            Some(Command::Model(Some("companion")))
        );
        assert_eq!(parse_command("/model"), Some(Command::Model(None)));
        assert_eq!(parse_command("/model_reset"), Some(Command::ModelReset));
        assert_eq!(parse_command("/model_catalog"), Some(Command::ModelCatalog));
        assert_eq!(
            parse_command(
                "/provider_add router openrouter https://openrouter.ai/api/v1 OPENROUTER_API_KEY"
            ),
            Some(Command::ProviderAdd(
                "router openrouter https://openrouter.ai/api/v1 OPENROUTER_API_KEY"
            ))
        );
        assert_eq!(
            parse_command("/model_default companion"),
            Some(Command::ModelDefault(Some("companion")))
        );
    }

    #[test]
    fn parses_conversation_commands() {
        assert_eq!(parse_command("/new"), Some(Command::New));
        assert_eq!(parse_command("/history"), Some(Command::History));
        assert_eq!(
            parse_command("/history_open 550e8400-e29b-41d4-a716-446655440000"),
            Some(Command::HistoryOpen(Some(
                "550e8400-e29b-41d4-a716-446655440000"
            )))
        );
        assert_eq!(
            parse_command("/history_delete current confirm"),
            Some(Command::HistoryDelete("current confirm"))
        );
        assert_eq!(
            parse_command("/history_export all"),
            Some(Command::HistoryExport(Some("all")))
        );
        assert_eq!(parse_command("/new accidental"), None);
        assert_eq!(parse_command("/history_export all extra"), None);
        assert!(command_targets_other_bot("/new@other_bot", "assistant_bot"));
        assert!(!command_targets_other_bot(
            "/new@assistant_bot",
            "assistant_bot"
        ));
        assert!(!command_targets_other_bot(
            "alice@example.com is my email",
            "assistant_bot"
        ));
        assert!(!command_targets_other_bot(
            "@alice please summarize this",
            "assistant_bot"
        ));
    }

    #[test]
    fn parses_approval_commands_and_callbacks() {
        let id = "550e8400-e29b-41d4-a716-446655440000";
        assert_eq!(parse_command("/approvals"), Some(Command::Approvals));
        assert_eq!(
            parse_command(&format!("/approve {id}")),
            Some(Command::Approve(Some(id)))
        );
        assert_eq!(
            parse_command(&format!("/reject {id}")),
            Some(Command::Reject(Some(id)))
        );
        assert_eq!(
            parse_approval_callback(&format!("approve:{id}")),
            Some((ApprovalDecision::Approve, id))
        );
        assert_eq!(parse_approval_callback("approve:not-a-uuid"), None);
    }

    #[test]
    fn parses_reminder_and_timezone_commands() {
        assert_eq!(parse_command("/reminders"), Some(Command::Reminders(None)));
        assert_eq!(
            parse_command("/reminders all"),
            Some(Command::Reminders(Some("all")))
        );
        assert_eq!(
            parse_command("/reminder_cancel 550e8400-e29b-41d4-a716-446655440000 confirm"),
            Some(Command::ReminderCancel(
                "550e8400-e29b-41d4-a716-446655440000 confirm"
            ))
        );
        assert_eq!(parse_command("/timezone"), Some(Command::Timezone(None)));
        assert_eq!(
            parse_command("/timezone America/New_York"),
            Some(Command::Timezone(Some("America/New_York")))
        );
    }

    #[test]
    fn keeps_short_message_in_one_chunk() {
        assert_eq!(split_message("hello", 10), vec!["hello"]);
    }

    #[test]
    fn keeps_message_at_exact_limit_in_one_chunk() {
        assert_eq!(split_message("12345", 5), vec!["12345"]);
    }

    #[test]
    fn splits_at_natural_boundary() {
        assert_eq!(split_message("abcd efgh", 6), vec!["abcd ", "efgh"]);
    }

    #[test]
    fn splits_long_word_at_hard_limit() {
        assert_eq!(split_message("abcdefgh", 3), vec!["abc", "def", "gh"]);
    }

    #[test]
    fn preserves_unicode_and_complete_response() {
        let message = "🙂🙂🙂 hello 世界世界";
        let chunks = split_message(message, 4);

        assert_eq!(chunks.concat(), message);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 4));
    }
}
