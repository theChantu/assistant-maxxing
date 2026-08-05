use teloxide::{
    dispatching::{UpdateFilterExt, UpdateHandler},
    prelude::{Bot, Dispatcher, Message, Requester, ResponseResult, Update},
};
use thiserror::Error;
use tracing::info;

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

        Dispatcher::builder(bot, message_handler())
            .enable_ctrlc_handler()
            .build()
            .dispatch()
            .await;

        Ok(())
    }
}

fn message_handler() -> UpdateHandler<teloxide::RequestError> {
    Update::filter_message().endpoint(receive_message)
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
