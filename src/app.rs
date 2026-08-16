use thiserror::Error;
use tokio::{sync::watch, task::JoinError};

use crate::{
    application::ApplicationServices,
    assistant::Assistant,
    config::Config,
    conversation::{ConversationError, service::ConversationService, store::ConversationStore},
    identity::{IdentityError, IdentityStore},
    model::{
        catalog::{CatalogError, ModelCatalogStore},
        gateway::ModelGateway,
    },
    reminder::{ReminderOperationLocks, store::ReminderStore, worker::ReminderWorker},
    storage::{self, StorageError},
    telegram::{TelegramBot, TelegramError},
    tools::{ToolError, ToolRegistry},
    transport::{ExternalId, Principal, Transport},
};

pub struct App {
    telegram_bot: TelegramBot,
    reminder_worker: ReminderWorker<teloxide::Bot>,
}

impl App {
    pub async fn new(config: Config) -> Result<Self, AppError> {
        let pool = storage::connect(&config.storage).await?;
        let identities = IdentityStore::new(pool.clone());
        let owner = Principal::new(
            Transport::telegram(),
            ExternalId::new(config.telegram.owner_id.to_string())
                .expect("configured Telegram owner ID is valid"),
        );
        identities
            .bootstrap_admin(&owner, config.user_defaults.timezone, chrono::Utc::now())
            .await?;
        let model_catalog = ModelCatalogStore::new(pool.clone());
        model_catalog
            .initialize(config.initial_model.as_ref(), chrono::Utc::now())
            .await?;
        let conversation_store = ConversationStore::new(pool.clone());
        conversation_store
            .recover_interrupted(chrono::Utc::now())
            .await?;
        let reminder_store = ReminderStore::new(pool);
        let reminder_operation_locks = ReminderOperationLocks::default();
        let assistant = Assistant::new(ModelGateway::new(model_catalog.clone()));
        let conversations = ConversationService::new(
            conversation_store,
            assistant,
            ToolRegistry::with_reminders(reminder_store.clone())?,
        );
        let services = ApplicationServices::new(
            conversations,
            identities,
            model_catalog,
            reminder_store.clone(),
            reminder_operation_locks.clone(),
        );
        let telegram_bot = TelegramBot::new(
            config.telegram.bot_token,
            services,
            config.user_defaults.timezone,
        );
        let reminder_worker = ReminderWorker::with_operation_locks(
            reminder_store,
            telegram_bot.client(),
            reminder_operation_locks,
        );

        Ok(Self {
            telegram_bot,
            reminder_worker,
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
    Identity(#[from] IdentityError),

    #[error(transparent)]
    Catalog(#[from] CatalogError),

    #[error(transparent)]
    Conversation(#[from] ConversationError),

    #[error(transparent)]
    Tool(#[from] ToolError),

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

impl From<IdentityError> for AppError {
    fn from(error: IdentityError) -> Self {
        Self(AppErrorKind::Identity(error))
    }
}

impl From<CatalogError> for AppError {
    fn from(error: CatalogError) -> Self {
        Self(AppErrorKind::Catalog(error))
    }
}

impl From<ConversationError> for AppError {
    fn from(error: ConversationError) -> Self {
        Self(AppErrorKind::Conversation(error))
    }
}

impl From<ToolError> for AppError {
    fn from(error: ToolError) -> Self {
        Self(AppErrorKind::Tool(error))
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
