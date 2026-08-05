use thiserror::Error;

use crate::{
    assistant::Assistant,
    config::Config,
    llm::LlmClient,
    reminder::store::ReminderStore,
    storage::{self, StorageError},
    telegram::{TelegramBot, TelegramError},
};

#[derive(Debug)]
pub struct App {
    telegram_bot: TelegramBot,
    _reminder_store: ReminderStore,
    _reminder_timezone: chrono_tz::Tz,
}

impl App {
    pub async fn new(config: Config) -> Result<Self, AppError> {
        let pool = storage::connect(&config.storage).await?;
        let reminder_store = ReminderStore::new(pool);
        let llm_client = LlmClient::new(config.llm);
        let assistant = Assistant::new(llm_client);
        let telegram_bot = TelegramBot::new(config.telegram, assistant);

        Ok(Self {
            telegram_bot,
            _reminder_store: reminder_store,
            _reminder_timezone: config.reminder.timezone,
        })
    }

    pub async fn run(&self) -> Result<(), AppError> {
        self.telegram_bot.run().await?;

        Ok(())
    }
}

#[derive(Debug, Error)]
#[error(transparent)]
pub struct AppError(AppErrorKind);

#[derive(Debug, Error)]
enum AppErrorKind {
    #[error(transparent)]
    Storage(#[from] StorageError),

    #[error(transparent)]
    Telegram(#[from] TelegramError),
}

impl From<StorageError> for AppError {
    fn from(error: StorageError) -> Self {
        Self(AppErrorKind::Storage(error))
    }
}

impl From<TelegramError> for AppError {
    fn from(error: TelegramError) -> Self {
        Self(AppErrorKind::Telegram(error))
    }
}
