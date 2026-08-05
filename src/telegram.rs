use teloxide::{
    dispatching::{UpdateFilterExt, UpdateHandler},
    dptree,
    error_handlers::LoggingErrorHandler,
    prelude::{Bot, Dispatcher, Message, Requester, Update},
    types::UserId,
};
use thiserror::Error;
use tracing::{error, info, warn};

mod model_commands;

use crate::{
    assistant::Assistant,
    identity::{IdentityError, IdentityStore, User},
    model::{
        catalog::{CatalogError, ModelCatalogStore},
        gateway::ModelFailureKind,
    },
};

const TELEGRAM_MESSAGE_LIMIT: usize = 4096;
const ASSISTANT_FAILURE_MESSAGE: &str = "I couldn't reach the model just now. Please try again.";
const MODEL_UNAVAILABLE_MESSAGE: &str =
    "Your selected model is unavailable. Use /models to choose another, or /model_reset.";
const ACCESS_REQUIRED_MESSAGE: &str = "This assistant is invitation-only.";
const INVALID_INVITE_MESSAGE: &str = "That invitation is invalid or expired.";

pub(crate) struct TelegramBot {
    bot: Bot,
    assistant: Assistant,
    identities: IdentityStore,
    model_catalog: ModelCatalogStore,
    default_timezone: chrono_tz::Tz,
}

impl TelegramBot {
    pub(crate) fn new(
        bot_token: String,
        assistant: Assistant,
        identities: IdentityStore,
        model_catalog: ModelCatalogStore,
        default_timezone: chrono_tz::Tz,
    ) -> Self {
        Self {
            bot: Bot::new(bot_token),
            assistant,
            identities,
            model_catalog,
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
                self.assistant.clone(),
                self.identities.clone(),
                self.model_catalog.clone(),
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
    Update::filter_message().endpoint(receive_message)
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
    assistant: Assistant,
    identities: IdentityStore,
    model_catalog: ModelCatalogStore,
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
    let Some(text) = message.text() else {
        return Ok(());
    };
    let command = parse_command(text);

    if let Some(Command::Start(Some(token))) = command.as_ref() {
        return redeem_invite(
            &bot,
            &message,
            &identities,
            sender.id,
            token,
            default_timezone,
        )
        .await;
    }

    let Some(user) = identities.resolve_telegram_user(sender.id).await? else {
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
            return create_invite(&bot, &message, &identities, &user, &bot_username).await;
        }
        Some(Command::Disable(target)) => {
            return disable_user(&bot, &message, &identities, &user, target).await;
        }
        Some(Command::Providers) => {
            return model_commands::list_providers(&bot, &message, &model_catalog, &user).await;
        }
        Some(Command::Models) => {
            return model_commands::list_models(&bot, &message, &model_catalog, &user).await;
        }
        Some(Command::Model(alias)) => {
            return model_commands::select_model(&bot, &message, &model_catalog, &user, alias)
                .await;
        }
        Some(Command::ModelReset) => {
            return model_commands::reset_model_selection(&bot, &message, &model_catalog, &user)
                .await;
        }
        Some(Command::ModelCatalog) => {
            return model_commands::list_model_catalog(&bot, &message, &model_catalog, &user).await;
        }
        Some(Command::ProviderAdd(arguments)) => {
            return model_commands::add_provider(&bot, &message, &model_catalog, &user, arguments)
                .await;
        }
        Some(Command::ProviderDisable(name)) => {
            return model_commands::disable_provider(&bot, &message, &model_catalog, &user, name)
                .await;
        }
        Some(Command::ModelAdd(arguments)) => {
            return model_commands::add_model(&bot, &message, &model_catalog, &user, arguments)
                .await;
        }
        Some(Command::ModelDefault(alias)) => {
            return model_commands::set_default_model(&bot, &message, &model_catalog, &user, alias)
                .await;
        }
        Some(Command::ModelDisable(alias)) => {
            return model_commands::disable_model(&bot, &message, &model_catalog, &user, alias)
                .await;
        }
        None => {}
    }

    info!(
        user_id = user.id.as_i64(),
        chat_id = message.chat.id.0,
        telegram_user_id = sender.id.0,
        message_id = message.id.0,
        text_length = text.chars().count(),
        "received Telegram text message"
    );

    let response = match assistant.respond(user.id, text).await {
        Ok(response) => response,
        Err(failure) => {
            let failure_kind = failure.kind();
            error!(
                chat_id = message.chat.id.0,
                message_id = message.id.0,
                failure_kind = ?failure_kind,
                http_status = ?failure.status().map(|status| status.as_u16()),
                "assistant response failed"
            );
            let response = if failure_kind == ModelFailureKind::ModelUnavailable {
                MODEL_UNAVAILABLE_MESSAGE
            } else {
                ASSISTANT_FAILURE_MESSAGE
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

async fn redeem_invite(
    bot: &Bot,
    message: &Message,
    identities: &IdentityStore,
    telegram_id: UserId,
    token: &str,
    default_timezone: chrono_tz::Tz,
) -> Result<(), TelegramError> {
    match identities
        .redeem_invite(telegram_id, token, default_timezone, chrono::Utc::now())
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
    identities: &IdentityStore,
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

    let invite = identities
        .create_invite(user.id, chrono::Utc::now())
        .await?;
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
    identities: &IdentityStore,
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
    let Some(target_user) = identities.resolve_telegram_user(target).await? else {
        bot.send_message(message.chat.id, "No registered user has that Telegram ID.")
            .await?;
        return Ok(());
    };

    match identities
        .disable_user(user.id, target_user.id, chrono::Utc::now())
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
}

fn parse_command(text: &str) -> Option<Command<'_>> {
    let text = text.trim();
    let split_at = text.find(char::is_whitespace).unwrap_or(text.len());
    let command = text[..split_at].split('@').next()?;
    let arguments = text[split_at..].trim();
    let first_argument = (!arguments.is_empty())
        .then(|| arguments.split_whitespace().next())
        .flatten();

    match command {
        "/start" => Some(Command::Start(first_argument)),
        "/invite" => Some(Command::Invite),
        "/disable" => Some(Command::Disable(first_argument)),
        "/providers" => Some(Command::Providers),
        "/models" => Some(Command::Models),
        "/model" => Some(Command::Model(first_argument)),
        "/model_reset" => Some(Command::ModelReset),
        "/model_catalog" => Some(Command::ModelCatalog),
        "/provider_add" => Some(Command::ProviderAdd(arguments)),
        "/provider_disable" => Some(Command::ProviderDisable(first_argument)),
        "/model_add" => Some(Command::ModelAdd(arguments)),
        "/model_default" => Some(Command::ModelDefault(first_argument)),
        "/model_disable" => Some(Command::ModelDisable(first_argument)),
        _ => None,
    }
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

#[derive(Debug, Error)]
pub(crate) enum TelegramError {
    #[error("Telegram request failed")]
    Request(#[from] teloxide::RequestError),

    #[error(transparent)]
    Identity(#[from] IdentityError),

    #[error(transparent)]
    Catalog(#[from] CatalogError),
}

#[cfg(test)]
mod tests {
    use super::{Command, parse_command, split_message};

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
