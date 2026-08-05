use teloxide::{
    dispatching::{UpdateFilterExt, UpdateHandler},
    dptree,
    prelude::{Bot, Dispatcher, Message, Requester, Update},
    types::UserId,
};
use thiserror::Error;
use tracing::{info, warn};

use crate::{
    config::Config,
    llm::{ChatMessage, ChatRole, CompletionRequest, LlmClient, LlmConfig, LlmError},
    scheduler::Scheduler,
};

const SYSTEM_PROMPT: &str = "You are a helpful personal assistant. Respond clearly and concisely.";
const TELEGRAM_MESSAGE_LIMIT: usize = 4096;

#[derive(Debug)]
pub struct BotApp {
    config: Config,
    llm_client: LlmClient,
    scheduler: Scheduler,
}

impl BotApp {
    pub fn new(config: Config) -> Self {
        let llm_client = LlmClient::new(LlmConfig::from(&config));

        Self {
            config,
            llm_client,
            scheduler: Scheduler::new(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn llm_client(&self) -> &LlmClient {
        &self.llm_client
    }

    pub fn scheduler(&self) -> &Scheduler {
        &self.scheduler
    }

    pub async fn run(&self) -> Result<(), BotError> {
        let bot = Bot::new(&self.config.telegram_bot_token);
        let bot_info = bot.get_me().await?;

        info!(bot_username = bot_info.username(), "connected to Telegram");

        Dispatcher::builder(bot, message_handler(self.config.telegram_owner_id))
            .dependencies(dptree::deps![self.llm_client.clone()])
            .enable_ctrlc_handler()
            .build()
            .dispatch()
            .await;

        Ok(())
    }
}

fn message_handler(owner_id: UserId) -> UpdateHandler<BotError> {
    Update::filter_message().branch(
        dptree::filter(move |message: Message| authorize_message(owner_id, &message))
            .endpoint(receive_message),
    )
}

fn authorize_message(owner_id: UserId, message: &Message) -> bool {
    let sender_id = message.from.as_ref().map(|user| user.id);
    let authorized = is_authorized(owner_id, sender_id, message.chat.is_private());

    if !authorized {
        warn!(
            chat_id = message.chat.id.0,
            user_id = ?sender_id.map(|id| id.0),
            message_id = message.id.0,
            "ignored unauthorized Telegram message"
        );
    }

    authorized
}

fn is_authorized(owner_id: UserId, sender_id: Option<UserId>, is_private_chat: bool) -> bool {
    is_private_chat && sender_id == Some(owner_id)
}

async fn receive_message(
    bot: Bot,
    message: Message,
    llm_client: LlmClient,
) -> Result<(), BotError> {
    let Some(text) = message.text() else {
        return Ok(());
    };

    info!(
        chat_id = message.chat.id.0,
        user_id = ?message.from.as_ref().map(|user| user.id.0),
        message_id = message.id.0,
        text_length = text.chars().count(),
        "received Telegram text message"
    );

    let response = llm_client
        .complete(CompletionRequest {
            messages: vec![
                ChatMessage {
                    role: ChatRole::System,
                    content: SYSTEM_PROMPT.to_owned(),
                },
                ChatMessage {
                    role: ChatRole::User,
                    content: text.to_owned(),
                },
            ],
        })
        .await?;

    for chunk in split_message(&response.message, TELEGRAM_MESSAGE_LIMIT) {
        bot.send_message(message.chat.id, chunk).await?;
    }

    Ok(())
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
pub enum BotError {
    #[error("Telegram request failed")]
    Telegram(#[from] teloxide::RequestError),

    #[error(transparent)]
    Llm(#[from] LlmError),
}

#[cfg(test)]
mod tests {
    use teloxide::types::UserId;

    use super::{is_authorized, split_message};

    const OWNER_ID: UserId = UserId(123456789);

    #[test]
    fn allows_owner_in_private_chat() {
        assert!(is_authorized(OWNER_ID, Some(OWNER_ID), true));
    }

    #[test]
    fn rejects_different_user() {
        assert!(!is_authorized(OWNER_ID, Some(UserId(987654321)), true));
    }

    #[test]
    fn rejects_owner_in_group_chat() {
        assert!(!is_authorized(OWNER_ID, Some(OWNER_ID), false));
    }

    #[test]
    fn rejects_message_without_sender() {
        assert!(!is_authorized(OWNER_ID, None, true));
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
