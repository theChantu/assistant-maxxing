use thiserror::Error;

use crate::{
    assistant::Assistant,
    config::Config,
    llm::LlmClient,
    telegram::{TelegramBot, TelegramError},
};

#[derive(Debug)]
pub struct App {
    telegram_bot: TelegramBot,
}

impl App {
    pub fn new(config: Config) -> Self {
        let llm_client = LlmClient::new(config.llm);
        let assistant = Assistant::new(llm_client);
        let telegram_bot = TelegramBot::new(config.telegram, assistant);

        Self { telegram_bot }
    }

    pub async fn run(&self) -> Result<(), AppError> {
        self.telegram_bot.run().await?;

        Ok(())
    }
}

#[derive(Debug, Error)]
#[error(transparent)]
pub struct AppError(#[from] TelegramError);
