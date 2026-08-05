use thiserror::Error;
use tokio::{sync::watch, task::JoinError};

use crate::{
    assistant::Assistant,
    config::Config,
    llm::LlmClient,
    reminder::{store::ReminderStore, worker::ReminderWorker},
    storage::{self, StorageError},
    telegram::{TelegramBot, TelegramError},
};

pub struct App {
    telegram_bot: TelegramBot,
    reminder_worker: ReminderWorker<teloxide::Bot>,
    _reminder_timezone: chrono_tz::Tz,
}

impl App {
    pub async fn new(config: Config) -> Result<Self, AppError> {
        let pool = storage::connect(&config.storage).await?;
        let reminder_store = ReminderStore::new(pool);
        let llm_client = LlmClient::new(config.llm);
        let assistant = Assistant::new(llm_client);
        let telegram_bot = TelegramBot::new(config.telegram, assistant);
        let reminder_worker = ReminderWorker::new(reminder_store, telegram_bot.client());

        Ok(Self {
            telegram_bot,
            reminder_worker,
            _reminder_timezone: config.reminder.timezone,
        })
    }

    pub async fn run(&self) -> Result<(), AppError> {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let reminder_worker = self.reminder_worker.clone();
        let worker_task = tokio::spawn(async move { reminder_worker.run(shutdown_rx).await });
        let telegram_result = self.telegram_bot.run().await;

        let _ = shutdown_tx.send(true);
        worker_task.await?;
        telegram_result?;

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

    #[error("reminder worker task failed")]
    Worker(#[source] JoinError),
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

impl From<JoinError> for AppError {
    fn from(error: JoinError) -> Self {
        Self(AppErrorKind::Worker(error))
    }
}
