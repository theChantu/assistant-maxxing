use teloxide::{
    dispatching::{UpdateFilterExt, UpdateHandler},
    dptree,
    prelude::{Bot, Dispatcher, Message, Requester, ResponseResult, Update},
    types::UserId,
};
use thiserror::Error;
use tracing::{info, warn};

use crate::{
    config::Config,
    llm::{LlmClient, LlmConfig, LlmError},
    scheduler::Scheduler,
};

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
            .enable_ctrlc_handler()
            .build()
            .dispatch()
            .await;

        Ok(())
    }
}

fn message_handler(owner_id: UserId) -> UpdateHandler<teloxide::RequestError> {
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

async fn receive_message(bot: Bot, message: Message) -> ResponseResult<()> {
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

    bot.send_message(message.chat.id, "Message received.")
        .await?;

    Ok(())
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

    use super::is_authorized;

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
}
