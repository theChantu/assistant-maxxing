use std::{fmt, future::Future, io, time::Duration};

use sqlx::SqlitePool;
use thiserror::Error;
use tokio::{
    sync::watch,
    task::{JoinError, JoinSet},
    time::timeout,
};

use crate::{
    api_token::ApiTokenStore,
    application::ApplicationServices,
    assistant::Assistant,
    config::Config,
    conversation::{ConversationError, service::ConversationService, store::ConversationStore},
    http::{HttpServer, HttpServerError},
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

const SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(30);

pub struct App {
    pool: SqlitePool,
    services: ApplicationServices,
    telegram_bot: TelegramBot,
    http_server: HttpServer,
    reminder_worker: ReminderWorker<teloxide::Bot>,
}

impl App {
    pub async fn new(config: Config) -> Result<Self, AppError> {
        let pool = storage::connect(&config.storage).await?;
        let api_tokens = ApiTokenStore::new(pool.clone());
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
        let reminder_store = ReminderStore::new(pool.clone());
        let reminder_operation_locks = ReminderOperationLocks::default();
        let assistant = Assistant::new(ModelGateway::new(model_catalog.clone()));
        let conversations = ConversationService::new(
            conversation_store,
            assistant,
            ToolRegistry::with_reminders(reminder_store.clone())?,
        );
        let services = ApplicationServices::new(
            api_tokens,
            conversations,
            identities,
            model_catalog,
            reminder_store.clone(),
            reminder_operation_locks.clone(),
        );
        let telegram_bot = TelegramBot::new(
            config.telegram.bot_token,
            services.clone(),
            config.user_defaults.timezone,
        );
        let reminder_worker = ReminderWorker::with_operation_locks(
            reminder_store,
            telegram_bot.client(),
            reminder_operation_locks,
        );
        let http_server = HttpServer::bind(services.clone(), config.http.bind_address).await?;

        Ok(Self {
            pool,
            services,
            telegram_bot,
            http_server,
            reminder_worker,
        })
    }

    pub async fn run(self) -> Result<(), AppError> {
        let Self {
            pool,
            services,
            telegram_bot,
            http_server,
            reminder_worker,
        } = self;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = JoinSet::new();

        let telegram_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            (
                Component::Telegram,
                telegram_bot
                    .run(telegram_shutdown)
                    .await
                    .map_err(AppError::from),
            )
        });

        let mut http_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            let result = http_server
                .run(async move { shutdown_requested(&mut http_shutdown).await })
                .await
                .map_err(AppError::from);
            (Component::Http, result)
        });

        tasks.spawn(async move {
            reminder_worker.run(shutdown_rx).await;
            (Component::Reminder, Ok(()))
        });

        let result = supervise(
            tasks,
            shutdown_tx,
            tokio::signal::ctrl_c(),
            SHUTDOWN_GRACE_PERIOD,
        )
        .await;

        drop(services);
        pool.close().await;
        result
    }
}

#[derive(Clone, Copy, Debug)]
enum Component {
    Telegram,
    Http,
    Reminder,
}

impl fmt::Display for Component {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Telegram => formatter.write_str("Telegram adapter"),
            Self::Http => formatter.write_str("HTTP server"),
            Self::Reminder => formatter.write_str("reminder worker"),
        }
    }
}

type ComponentTaskResult = (Component, Result<(), AppError>);

async fn supervise<F>(
    mut tasks: JoinSet<ComponentTaskResult>,
    shutdown_tx: watch::Sender<bool>,
    shutdown: F,
    grace_period: Duration,
) -> Result<(), AppError>
where
    F: Future<Output = io::Result<()>>,
{
    let mut first_error = tokio::select! {
        biased;
        completed = tasks.join_next() => Some(unexpected_completion(completed)),
        signal = shutdown => signal.err().map(|error| AppError(AppErrorKind::Signal(error))),
    };

    let _ = shutdown_tx.send(true);
    let drain = async {
        while let Some(completed) = tasks.join_next().await {
            if first_error.is_none() {
                first_error = shutdown_error(completed);
            }
        }
    };

    if timeout(grace_period, drain).await.is_err() {
        tasks.abort_all();
        while let Some(completed) = tasks.join_next().await {
            if first_error.is_none() {
                first_error = shutdown_error_after_abort(completed);
            }
        }
        if first_error.is_none() {
            first_error = Some(AppError(AppErrorKind::ShutdownTimeout(grace_period)));
        }
    }

    first_error.map_or(Ok(()), Err)
}

fn unexpected_completion(completed: Option<Result<ComponentTaskResult, JoinError>>) -> AppError {
    match completed {
        Some(Ok((_, Err(error)))) => error,
        Some(Ok((component, Ok(())))) => AppError(AppErrorKind::UnexpectedExit(component)),
        Some(Err(error)) => AppError(AppErrorKind::ComponentTask(error)),
        None => AppError(AppErrorKind::SupervisorStopped),
    }
}

fn shutdown_error(completed: Result<ComponentTaskResult, JoinError>) -> Option<AppError> {
    match completed {
        Ok((_, result)) => result.err(),
        Err(error) => Some(AppError(AppErrorKind::ComponentTask(error))),
    }
}

fn shutdown_error_after_abort(
    completed: Result<ComponentTaskResult, JoinError>,
) -> Option<AppError> {
    match completed {
        Err(error) if error.is_cancelled() => None,
        completed => shutdown_error(completed),
    }
}

async fn shutdown_requested(shutdown: &mut watch::Receiver<bool>) {
    if !*shutdown.borrow() {
        let _ = shutdown.changed().await;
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

    #[error(transparent)]
    Http(#[from] HttpServerError),

    #[error("failed to listen for Ctrl-C")]
    Signal(#[source] io::Error),

    #[error("{0} stopped unexpectedly")]
    UnexpectedExit(Component),

    #[error("application component task failed")]
    ComponentTask(#[source] JoinError),

    #[error("application supervisor stopped without a component result")]
    SupervisorStopped,

    #[error("application components did not stop within {0:?}")]
    ShutdownTimeout(Duration),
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

impl From<HttpServerError> for AppError {
    fn from(error: HttpServerError) -> Self {
        Self(AppErrorKind::Http(error))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;

    #[tokio::test]
    async fn external_cancellation_stops_all_components() {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let stopped = Arc::new(AtomicBool::new(false));
        let task_stopped = Arc::clone(&stopped);
        let mut tasks = JoinSet::new();
        tasks.spawn(async move {
            shutdown_requested(&mut shutdown_rx).await;
            task_stopped.store(true, Ordering::SeqCst);
            (Component::Http, Ok(()))
        });

        let result = supervise(tasks, shutdown_tx, async { Ok(()) }, Duration::from_secs(1)).await;

        assert!(result.is_ok());
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn component_failure_cancels_siblings() {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let sibling_stopped = Arc::new(AtomicBool::new(false));
        let task_stopped = Arc::clone(&sibling_stopped);
        let mut tasks = JoinSet::new();
        tasks.spawn(async {
            (
                Component::Telegram,
                Err(AppError(AppErrorKind::UnexpectedExit(Component::Telegram))),
            )
        });
        tasks.spawn(async move {
            shutdown_requested(&mut shutdown_rx).await;
            task_stopped.store(true, Ordering::SeqCst);
            (Component::Reminder, Ok(()))
        });

        let result = supervise(
            tasks,
            shutdown_tx,
            std::future::pending(),
            Duration::from_secs(1),
        )
        .await;

        assert_eq!(
            result
                .expect_err("component failure should be returned")
                .to_string(),
            "Telegram adapter stopped unexpectedly"
        );
        assert!(sibling_stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn grace_period_bounds_stuck_components() {
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let mut tasks = JoinSet::new();
        tasks.spawn(async {
            std::future::pending::<()>().await;
            (Component::Http, Ok(()))
        });

        let result = supervise(
            tasks,
            shutdown_tx,
            async { Ok(()) },
            Duration::from_millis(10),
        )
        .await;

        assert_eq!(
            result
                .expect_err("stuck component should time out")
                .to_string(),
            "application components did not stop within 10ms"
        );
    }
}
