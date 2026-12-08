use std::{
    fmt,
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use sea_orm::DatabaseConnection;
use thiserror::Error;
use tokio::{
    sync::{mpsc, watch},
    task::{JoinError, JoinSet},
    time::timeout,
};

use crate::{
    api_token::ApiTokenStore,
    application::{
        ApplicationMemory, ApplicationProductivity, ApplicationServices, ApplicationUserServices,
    },
    assistant::Assistant,
    automation::{
        AutomationError,
        service::AutomationService,
        store::AutomationStore,
        worker::{
            AgentRoutineWorker, AgentRoutineWorkerError, AutomationWorker, AutomationWorkerError,
        },
    },
    calendar::worker::{CalendarSyncWorker, CalendarSyncWorkerError},
    config::Config,
    conversation::{
        ConversationError,
        service::ConversationService,
        store::ConversationStore,
        summary::{SummaryStore, SummaryWorker, SummaryWorkerError},
    },
    delivery::{
        DeliveryOperationLocks,
        router::DeliveryRouter,
        store::{DeliveryStore, DeliveryStoreError},
        worker::DeliveryWorker,
    },
    http::{HttpServer, HttpServerError},
    identity::{IdentityError, IdentityStore, User},
    memory::{
        EXTRACTOR_VERSION,
        store::MemoryStore,
        worker::{MemoryWorker, MemoryWorkerError},
    },
    model::{
        catalog::{CatalogError, ModelCatalogStore},
        gateway::ModelGateway,
    },
    proactive::{
        ProactiveError,
        store::ProactiveStore,
        worker::{ProactiveWorker, ProactiveWorkerError},
    },
    project::store::ProjectStore,
    reminder::{store::ReminderStore, worker::ReminderWorker},
    storage::{self, StorageError},
    telegram::{TelegramBot, TelegramError},
    terminal::{
        TerminalDelivery, TerminalInboxStore,
        control::{LocalControlClient, LocalControlError, LocalControlServer},
        tui::TuiError,
    },
    todo::{service::TodoService, store::TodoStore},
    tools::{ToolError, ToolRegistry},
    transport::{ExternalId, Principal, Transport},
    user_data::UserDataStore,
    web::WebService,
};

const SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(30);

pub struct App {
    db: DatabaseConnection,
    services: ApplicationServices,
    telegram_bot: Option<TelegramBot>,
    http_server: HttpServer,
    reminder_worker: ReminderWorker,
    automation_worker: AutomationWorker,
    agent_routine_worker: AgentRoutineWorker,
    delivery_worker: DeliveryWorker<DeliveryRouter>,
    memory_worker: Option<MemoryWorker>,
    summary_worker: Option<SummaryWorker>,
    proactive_worker: Option<ProactiveWorker>,
    calendar_sync_worker: CalendarSyncWorker,
    local_control_server: LocalControlServer,
    local_control_client: LocalControlClient,
    shutdown_request_tx: mpsc::Sender<()>,
    shutdown_request_rx: mpsc::Receiver<()>,
}

impl App {
    pub async fn new(config: Config) -> Result<Self, AppError> {
        let db = storage::connect(&config.storage).await?;
        let behavior_store = crate::behavior::BehaviorStore::from_connection(db.clone());
        let observability_store =
            crate::observability::ObservabilityStore::from_connection(db.clone());
        let user_data_store = UserDataStore::from_connection(db.clone());
        let api_tokens = ApiTokenStore::from_connection(db.clone());
        let identities = IdentityStore::from_connection(db.clone());
        let telegram_owner = config.telegram.as_ref().map(|telegram| {
            Principal::new(
                Transport::telegram(),
                ExternalId::new(telegram.owner_id.to_string())
                    .expect("configured Telegram owner ID is valid"),
            )
        });
        let admin = bootstrap_owner(
            &identities,
            telegram_owner.as_ref(),
            config.user_defaults.timezone,
            chrono::Utc::now(),
        )
        .await?;
        let model_catalog = ModelCatalogStore::from_connection(db.clone());
        model_catalog
            .initialize(config.initial_model.as_ref(), chrono::Utc::now())
            .await?;
        model_catalog
            .ensure_openrouter_source(chrono::Utc::now())
            .await?;
        model_catalog
            .ensure_chatgpt_source(chrono::Utc::now())
            .await?;
        model_catalog
            .ensure_api_key_sources(chrono::Utc::now())
            .await?;
        let conversation_store = ConversationStore::from_connection(db.clone());
        conversation_store
            .recover_interrupted(chrono::Utc::now())
            .await?;
        let reminder_store = ReminderStore::from_connection(db.clone());
        let delivery_store = DeliveryStore::from_connection(db.clone());
        let terminal_inbox = TerminalInboxStore::from_connection(db.clone());
        let memory_store = MemoryStore::from_connection(db.clone());
        let delivery_operation_locks = DeliveryOperationLocks::default();
        let todo_service = TodoService::with_operation_locks(
            TodoStore::from_connection(db.clone()),
            delivery_operation_locks.clone(),
        );
        let automation_store = AutomationStore::from_connection(db.clone());
        let proactive_store = ProactiveStore::from_connection(db.clone());
        let project_store = ProjectStore::from_connection(db.clone());
        let skill_store = crate::skill::store::SkillStore::from_connection(db.clone());
        let calendar_service = crate::calendar::CalendarService::from_connection(db.clone());
        let calendar_sync_worker = CalendarSyncWorker::new(calendar_service.clone());
        let automation_service =
            AutomationService::new(automation_store.clone(), delivery_operation_locks.clone());
        let model_gateway = ModelGateway::new(model_catalog.clone());
        let memory_alias =
            validated_memory_model_alias(&model_catalog, admin.id, config.memory.model_alias)
                .await?;
        let memory_worker = memory_alias.as_ref().map(|alias| {
            MemoryWorker::new(memory_store.clone(), model_gateway.clone(), alias.clone())
        });
        let summary_alias =
            validated_summary_model_alias(&model_catalog, admin.id, config.summary.model_alias)
                .await?;
        let summary_worker = summary_alias.as_ref().map(|alias| {
            SummaryWorker::new(
                SummaryStore::from_connection(db.clone()),
                model_gateway.clone(),
                alias.clone(),
            )
        });
        let proactive_alias =
            validated_proactive_model_alias(&model_catalog, admin.id, config.proactive.model_alias)
                .await?;
        let proactive_worker = proactive_alias.as_ref().map(|alias| {
            ProactiveWorker::new(
                proactive_store.clone(),
                model_gateway.clone(),
                alias.clone(),
            )
        });
        let inference_available = memory_alias.is_some();
        let assistant = Assistant::new(model_gateway.clone());
        let mut tools = if let Some(web_settings) = config.web {
            ToolRegistry::with_web_application_tools(
                reminder_store.clone(),
                memory_store.clone(),
                todo_service.clone(),
                automation_service.clone(),
                project_store.clone(),
                calendar_service.clone(),
                WebService::from_connection(db.clone(), web_settings),
            )?
        } else {
            ToolRegistry::with_application_tools(
                reminder_store.clone(),
                memory_store.clone(),
                todo_service.clone(),
                automation_service.clone(),
                project_store.clone(),
                calendar_service.clone(),
            )?
        };
        let routine_tools = tools.clone();
        tools.register_skills(skill_store.clone())?;
        tools.register_snooze(reminder_store.clone(), delivery_operation_locks.clone())?;
        tools.register_project_chat(
            project_store.clone(),
            crate::today::TodayLoader {
                todos: todo_service.clone(),
                reminders: reminder_store.clone(),
                conversations: conversation_store.clone(),
                automations: automation_service.clone(),
                projects: project_store.clone(),
                calendars: calendar_service.clone(),
            },
        )?;
        tools.register_routine_chat(automation_service.clone(), model_catalog.clone())?;
        tools.register(std::sync::Arc::new(
            crate::tools::history::SearchConversations {
                conversations: conversation_store.clone(),
                projects: project_store.clone(),
            },
        ))?;
        tools.register(std::sync::Arc::new(crate::tools::history::OpenExchange(
            conversation_store.clone(),
        )))?;
        let conversations = ConversationService::new(
            conversation_store,
            memory_store.clone(),
            behavior_store.clone(),
            assistant,
            tools,
            inference_available.then_some(EXTRACTOR_VERSION),
            summary_alias.is_some(),
        )
        .with_sections([
            Arc::new(crate::proactive::section::RecentCheckIns(
                proactive_store.clone(),
            )) as Arc<dyn crate::conversation::sections::ContextSection>,
            Arc::new(crate::skill::section::SkillIndex(skill_store.clone())),
        ]);
        let services = ApplicationServices::new(
            api_tokens,
            conversations,
            ApplicationUserServices::new(
                identities,
                behavior_store,
                observability_store,
                user_data_store,
            ),
            model_catalog,
            ApplicationMemory::new(memory_store, memory_alias),
            ApplicationProductivity::new(
                reminder_store.clone(),
                delivery_operation_locks.clone(),
                todo_service,
                automation_service,
                proactive_store,
                proactive_alias,
                terminal_inbox.clone(),
                project_store,
                skill_store.clone(),
                calendar_service,
            ),
        );
        let telegram_bot = config.telegram.map(|telegram| {
            TelegramBot::new(
                telegram.bot_token,
                services.clone(),
                config.user_defaults.timezone,
            )
        });
        let reminder_worker = ReminderWorker::new(delivery_store.clone());
        let automation_worker = AutomationWorker::new(
            automation_store.clone(),
            services.clone(),
            delivery_operation_locks.clone(),
        );
        let agent_routine_worker =
            AgentRoutineWorker::new(automation_store, model_gateway, routine_tools);
        let delivery_router = DeliveryRouter::new(
            telegram_bot.as_ref().map(TelegramBot::client),
            TerminalDelivery::new(terminal_inbox),
        );
        let delivery_worker = DeliveryWorker::with_operation_locks(
            delivery_store,
            delivery_router,
            delivery_operation_locks,
        );
        let http_server = HttpServer::bind(services.clone(), config.http.bind_address).await?;
        let game_api_url: Arc<str> = local_game_api_url(http_server.local_addr()?).into();
        let (shutdown_request_tx, shutdown_request_rx) = mpsc::channel(1);
        let (local_control_server, local_control_client) = LocalControlServer::bind(
            services.clone(),
            admin,
            config.local_ui.bind_address,
            game_api_url,
            shutdown_request_tx.clone(),
        )
        .await?;

        Ok(Self {
            db,
            services,
            telegram_bot,
            http_server,
            reminder_worker,
            automation_worker,
            agent_routine_worker,
            delivery_worker,
            memory_worker,
            summary_worker,
            proactive_worker,
            calendar_sync_worker,
            local_control_server,
            local_control_client,
            shutdown_request_tx,
            shutdown_request_rx,
        })
    }

    pub async fn run(self) -> Result<(), AppError> {
        self.run_inner(false).await
    }

    pub async fn run_with_tui(self) -> Result<(), AppError> {
        self.run_inner(true).await
    }

    async fn run_inner(self, show_tui: bool) -> Result<(), AppError> {
        let Self {
            db,
            services,
            telegram_bot,
            http_server,
            reminder_worker,
            automation_worker,
            agent_routine_worker,
            delivery_worker,
            memory_worker,
            summary_worker,
            proactive_worker,
            calendar_sync_worker,
            local_control_server,
            local_control_client,
            shutdown_request_tx,
            mut shutdown_request_rx,
        } = self;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut tasks = JoinSet::new();

        eprintln!(
            "Local TUI attach: {}  code: {}",
            local_control_client.address(),
            local_control_client.attach_code()
        );

        let mut tui_task = if show_tui {
            let tui_client = local_control_client.clone();
            Some(tokio::spawn(async move {
                let inner = tokio::spawn(crate::terminal::tui::run(tui_client));
                let result = match inner.await {
                    Ok(result) => result.map_err(AppError::from),
                    Err(error) => Err(AppError(AppErrorKind::ComponentTask(error))),
                };
                let attachment_lost = matches!(
                    &result,
                    Err(AppError(AppErrorKind::TerminalUi(error)))
                        if error.attachment_was_lost()
                );
                if result.is_err() && !attachment_lost {
                    let _ = shutdown_request_tx.send(()).await;
                }
                if attachment_lost { Ok(()) } else { result }
            }))
        } else {
            None
        };

        let mut control_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            let result = local_control_server
                .run(async move { shutdown_requested(&mut control_shutdown).await })
                .await
                .map_err(AppError::from);
            (Component::LocalControl, result)
        });

        if let Some(telegram_bot) = telegram_bot {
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
        }

        let mut http_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            let result = http_server
                .run(async move { shutdown_requested(&mut http_shutdown).await })
                .await
                .map_err(AppError::from);
            (Component::Http, result)
        });

        let reminder_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            (
                Component::Reminder,
                reminder_worker
                    .run(reminder_shutdown)
                    .await
                    .map_err(AppError::from),
            )
        });

        let delivery_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            (
                Component::Delivery,
                delivery_worker
                    .run(delivery_shutdown)
                    .await
                    .map_err(AppError::from),
            )
        });

        let automation_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            (
                Component::Automation,
                automation_worker
                    .run(automation_shutdown)
                    .await
                    .map_err(AppError::from),
            )
        });

        let agent_routine_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            (
                Component::AgentRoutine,
                agent_routine_worker
                    .run(agent_routine_shutdown)
                    .await
                    .map_err(AppError::from),
            )
        });

        if let Some(memory_worker) = memory_worker {
            let memory_shutdown = shutdown_rx.clone();
            tasks.spawn(async move {
                (
                    Component::Memory,
                    memory_worker
                        .run(memory_shutdown)
                        .await
                        .map_err(AppError::from),
                )
            });
        }

        if let Some(summary_worker) = summary_worker {
            let summary_shutdown = shutdown_rx.clone();
            tasks.spawn(async move {
                (
                    Component::Summary,
                    summary_worker
                        .run(summary_shutdown)
                        .await
                        .map_err(AppError::from),
                )
            });
        }

        if let Some(proactive_worker) = proactive_worker {
            let proactive_shutdown = shutdown_rx.clone();
            tasks.spawn(async move {
                (
                    Component::Proactive,
                    proactive_worker
                        .run(proactive_shutdown)
                        .await
                        .map_err(AppError::from),
                )
            });
        }

        let calendar_shutdown = shutdown_rx.clone();
        tasks.spawn(async move {
            (
                Component::CalendarSync,
                calendar_sync_worker
                    .run(calendar_shutdown)
                    .await
                    .map_err(AppError::from),
            )
        });

        let shutdown = async move {
            tokio::select! {
                signal = tokio::signal::ctrl_c() => signal,
                request = shutdown_request_rx.recv() => {
                    request.ok_or_else(|| io::Error::other("local shutdown channel closed"))
                }
            }
        };
        let runtime_result = supervise(tasks, shutdown_tx, shutdown, SHUTDOWN_GRACE_PERIOD).await;
        let tui_result = if let Some(task) = tui_task.as_mut() {
            let aborted = !task.is_finished();
            if aborted {
                task.abort();
            }
            match (&mut *task).await {
                Ok(result) => result,
                Err(error) if aborted && error.is_cancelled() => Ok(()),
                Err(error) => Err(AppError(AppErrorKind::ComponentTask(error))),
            }
        } else {
            Ok(())
        };

        drop(services);
        db.close().await.map_err(StorageError::from)?;
        runtime_result.and(tui_result)
    }
}

fn local_game_api_url(address: SocketAddr) -> String {
    let ip = match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    format!("http://{}", SocketAddr::new(ip, address.port()))
}

async fn bootstrap_owner(
    identities: &IdentityStore,
    telegram: Option<&Principal>,
    timezone: chrono_tz::Tz,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<User, IdentityError> {
    let terminal = Principal::new(
        Transport::terminal(),
        ExternalId::new("local_owner").expect("static terminal owner ID is valid"),
    );
    let owner = if identities.resolve_principal(&terminal).await?.is_some() {
        identities.bootstrap_admin(&terminal, timezone, now).await?
    } else if let Some(telegram) = telegram
        && identities.resolve_principal(telegram).await?.is_some()
    {
        let owner = identities.bootstrap_admin(telegram, timezone, now).await?;
        identities.link_principal(owner.id, &terminal, now).await?
    } else {
        identities.bootstrap_admin(&terminal, timezone, now).await?
    };
    if let Some(telegram) = telegram {
        identities.link_principal(owner.id, telegram, now).await?;
    }
    identities
        .resolve_principal(&terminal)
        .await?
        .ok_or(IdentityError::Forbidden)
}

async fn validated_memory_model_alias(
    catalog: &ModelCatalogStore,
    admin_id: crate::identity::UserId,
    alias: Option<String>,
) -> Result<Option<String>, AppError> {
    let Some(alias) = alias else {
        return Ok(None);
    };
    let profile = match catalog.model_for_alias(admin_id, &alias).await {
        Ok(profile) => profile,
        Err(source @ CatalogError::ModelUnavailable) => {
            return Err(AppError(AppErrorKind::MemoryModelUnavailable {
                alias,
                source,
            }));
        }
        Err(error) => return Err(error.into()),
    };
    if !profile.capabilities.structured_output {
        return Err(AppError(AppErrorKind::MemoryModelUnsupported(alias)));
    }
    Ok(Some(alias))
}

async fn validated_proactive_model_alias(
    catalog: &ModelCatalogStore,
    admin_id: crate::identity::UserId,
    alias: Option<String>,
) -> Result<Option<String>, AppError> {
    let Some(alias) = alias else {
        return Ok(None);
    };
    let profile = match catalog.model_for_alias(admin_id, &alias).await {
        Ok(profile) => profile,
        Err(source @ CatalogError::ModelUnavailable) => {
            return Err(AppError(AppErrorKind::ProactiveModelUnavailable {
                alias,
                source,
            }));
        }
        Err(error) => return Err(error.into()),
    };
    if !profile.capabilities.structured_output {
        return Err(AppError(AppErrorKind::ProactiveModelUnsupported(alias)));
    }
    Ok(Some(alias))
}

async fn validated_summary_model_alias(
    catalog: &ModelCatalogStore,
    admin_id: crate::identity::UserId,
    alias: Option<String>,
) -> Result<Option<String>, AppError> {
    let Some(alias) = alias else {
        return Ok(None);
    };
    let profile = match catalog.model_for_alias(admin_id, &alias).await {
        Ok(profile) => profile,
        Err(source @ CatalogError::ModelUnavailable) => {
            return Err(AppError(AppErrorKind::SummaryModelUnavailable {
                alias,
                source,
            }));
        }
        Err(error) => return Err(error.into()),
    };
    if !profile.capabilities.structured_output {
        return Err(AppError(AppErrorKind::SummaryModelUnsupported(alias)));
    }
    Ok(Some(alias))
}

#[derive(Clone, Copy, Debug)]
enum Component {
    Telegram,
    Http,
    Reminder,
    Automation,
    AgentRoutine,
    Delivery,
    Memory,
    Summary,
    Proactive,
    CalendarSync,
    LocalControl,
}

impl fmt::Display for Component {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Telegram => formatter.write_str("Telegram adapter"),
            Self::Http => formatter.write_str("HTTP server"),
            Self::Reminder => formatter.write_str("reminder worker"),
            Self::Automation => formatter.write_str("automation worker"),
            Self::AgentRoutine => formatter.write_str("autonomous routine worker"),
            Self::Delivery => formatter.write_str("delivery outbox worker"),
            Self::Memory => formatter.write_str("memory extraction worker"),
            Self::Summary => formatter.write_str("conversation summary worker"),
            Self::Proactive => formatter.write_str("proactive check-in worker"),
            Self::CalendarSync => formatter.write_str("calendar refresh worker"),
            Self::LocalControl => formatter.write_str("local UI control server"),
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

    #[error(transparent)]
    LocalControl(#[from] LocalControlError),

    #[error(transparent)]
    TerminalUi(#[from] TuiError),

    #[error("configured memory model alias '{alias}' is missing or disabled")]
    MemoryModelUnavailable {
        alias: String,
        #[source]
        source: CatalogError,
    },

    #[error("configured memory model alias '{0}' does not support structured output")]
    MemoryModelUnsupported(String),

    #[error(transparent)]
    MemoryWorker(#[from] MemoryWorkerError),

    #[error("configured summary model alias '{alias}' is missing or disabled")]
    SummaryModelUnavailable {
        alias: String,
        #[source]
        source: CatalogError,
    },

    #[error("configured summary model alias '{0}' does not support structured output")]
    SummaryModelUnsupported(String),

    #[error(transparent)]
    SummaryWorker(#[from] SummaryWorkerError),

    #[error("configured proactive model alias '{alias}' is missing or disabled")]
    ProactiveModelUnavailable {
        alias: String,
        #[source]
        source: CatalogError,
    },

    #[error("configured proactive model alias '{0}' does not support structured output")]
    ProactiveModelUnsupported(String),

    #[error(transparent)]
    ProactiveWorker(#[from] ProactiveWorkerError),

    #[error(transparent)]
    CalendarSyncWorker(#[from] CalendarSyncWorkerError),

    #[error(transparent)]
    Proactive(#[from] ProactiveError),

    #[error(transparent)]
    Automation(#[from] AutomationError),

    #[error(transparent)]
    AutomationWorker(#[from] AutomationWorkerError),

    #[error(transparent)]
    AgentRoutineWorker(#[from] AgentRoutineWorkerError),

    #[error(transparent)]
    DeliveryWorker(#[from] DeliveryStoreError),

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

impl From<DeliveryStoreError> for AppError {
    fn from(error: DeliveryStoreError) -> Self {
        Self(AppErrorKind::DeliveryWorker(error))
    }
}

impl From<AutomationError> for AppError {
    fn from(error: AutomationError) -> Self {
        Self(AppErrorKind::Automation(error))
    }
}

impl From<AutomationWorkerError> for AppError {
    fn from(error: AutomationWorkerError) -> Self {
        Self(AppErrorKind::AutomationWorker(error))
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

impl From<MemoryWorkerError> for AppError {
    fn from(error: MemoryWorkerError) -> Self {
        Self(AppErrorKind::MemoryWorker(error))
    }
}

impl From<SummaryWorkerError> for AppError {
    fn from(error: SummaryWorkerError) -> Self {
        Self(AppErrorKind::SummaryWorker(error))
    }
}

impl From<ProactiveWorkerError> for AppError {
    fn from(error: ProactiveWorkerError) -> Self {
        Self(AppErrorKind::ProactiveWorker(error))
    }
}

impl From<CalendarSyncWorkerError> for AppError {
    fn from(error: CalendarSyncWorkerError) -> Self {
        Self(AppErrorKind::CalendarSyncWorker(error))
    }
}

impl From<AgentRoutineWorkerError> for AppError {
    fn from(error: AgentRoutineWorkerError) -> Self {
        Self(AppErrorKind::AgentRoutineWorker(error))
    }
}

impl From<ProactiveError> for AppError {
    fn from(error: ProactiveError) -> Self {
        Self(AppErrorKind::Proactive(error))
    }
}

impl From<LocalControlError> for AppError {
    fn from(error: LocalControlError) -> Self {
        Self(AppErrorKind::LocalControl(error))
    }
}

impl From<TuiError> for AppError {
    fn from(error: TuiError) -> Self {
        Self(AppErrorKind::TerminalUi(error))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;

    #[test]
    fn automatic_game_api_url_uses_loopback_for_unspecified_listeners() {
        assert_eq!(
            local_game_api_url("0.0.0.0:4321".parse().unwrap()),
            "http://127.0.0.1:4321"
        );
        assert_eq!(
            local_game_api_url("127.0.0.1:4321".parse().unwrap()),
            "http://127.0.0.1:4321"
        );
        assert_eq!(
            local_game_api_url("[::]:4321".parse().unwrap()),
            "http://[::1]:4321"
        );
    }

    #[tokio::test]
    async fn terminal_only_bootstrap_links_a_later_telegram_principal() {
        let directory = tempfile::tempdir().unwrap();
        let pool = crate::storage::connect_with_options(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool);
        let now = chrono::Utc::now();

        let terminal_owner = bootstrap_owner(&identities, None, chrono_tz::UTC, now)
            .await
            .unwrap();
        assert_eq!(terminal_owner.principal.transport, Transport::terminal());

        let telegram = Principal::new(Transport::telegram(), ExternalId::new("123456789").unwrap());
        let linked_owner = bootstrap_owner(
            &identities,
            Some(&telegram),
            chrono_tz::UTC,
            now + chrono::TimeDelta::seconds(1),
        )
        .await
        .unwrap();

        assert_eq!(linked_owner.id, terminal_owner.id);
        assert_eq!(
            identities
                .resolve_principal(&telegram)
                .await
                .unwrap()
                .unwrap()
                .id,
            terminal_owner.id
        );
    }

    #[tokio::test]
    async fn background_model_startup_validation_is_local_exact_and_capability_checked() {
        let directory = tempfile::tempdir().unwrap();
        let pool = crate::storage::connect_with_options(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let admin = IdentityStore::new(pool.clone())
            .bootstrap_admin(
                &crate::transport::test_principal("app-memory-admin"),
                chrono_tz::UTC,
                chrono::Utc::now(),
            )
            .await
            .unwrap();
        let catalog = ModelCatalogStore::new(pool.clone());
        catalog
            .initialize(
                Some(&crate::config::InitialModelSettings {
                    provider_kind: crate::model::ProviderKind::OpenAiCompatible,
                    base_url: "http://127.0.0.1:9/v1".parse().unwrap(),
                    api_key_env: None,
                    model: "local-only".to_owned(),
                    context_window: 8_192,
                    max_output_tokens: 512,
                    capabilities: crate::model::ModelCapabilities::default(),
                }),
                chrono::Utc::now(),
            )
            .await
            .unwrap();

        assert_eq!(
            validated_memory_model_alias(&catalog, admin.id, None)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            validated_proactive_model_alias(&catalog, admin.id, None)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            validated_summary_model_alias(&catalog, admin.id, None)
                .await
                .unwrap(),
            None
        );
        let missing = validated_memory_model_alias(&catalog, admin.id, Some("missing".to_owned()))
            .await
            .unwrap_err();
        assert!(missing.to_string().contains("missing or disabled"));
        let missing =
            validated_proactive_model_alias(&catalog, admin.id, Some("missing".to_owned()))
                .await
                .unwrap_err();
        assert!(missing.to_string().contains("missing or disabled"));
        let missing = validated_summary_model_alias(&catalog, admin.id, Some("missing".to_owned()))
            .await
            .unwrap_err();
        assert!(missing.to_string().contains("missing or disabled"));
        let unsupported =
            validated_memory_model_alias(&catalog, admin.id, Some("default".to_owned()))
                .await
                .unwrap_err();
        assert!(unsupported.to_string().contains("structured output"));
        let unsupported =
            validated_proactive_model_alias(&catalog, admin.id, Some("default".to_owned()))
                .await
                .unwrap_err();
        assert!(unsupported.to_string().contains("structured output"));
        let unsupported =
            validated_summary_model_alias(&catalog, admin.id, Some("default".to_owned()))
                .await
                .unwrap_err();
        assert!(unsupported.to_string().contains("structured output"));

        sqlx::query("UPDATE model_profiles SET supports_structured_output = 1")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            validated_memory_model_alias(&catalog, admin.id, Some("default".to_owned()))
                .await
                .unwrap()
                .as_deref(),
            Some("default")
        );
        assert_eq!(
            validated_proactive_model_alias(&catalog, admin.id, Some("default".to_owned()))
                .await
                .unwrap()
                .as_deref(),
            Some("default")
        );
        assert_eq!(
            validated_summary_model_alias(&catalog, admin.id, Some("default".to_owned()))
                .await
                .unwrap()
                .as_deref(),
            Some("default")
        );
        sqlx::query("UPDATE model_profiles SET enabled = 0")
            .execute(&pool)
            .await
            .unwrap();
        let disabled = validated_memory_model_alias(&catalog, admin.id, Some("default".to_owned()))
            .await
            .unwrap_err();
        assert!(disabled.to_string().contains("missing or disabled"));
        let disabled =
            validated_proactive_model_alias(&catalog, admin.id, Some("default".to_owned()))
                .await
                .unwrap_err();
        assert!(disabled.to_string().contains("missing or disabled"));
        let disabled =
            validated_summary_model_alias(&catalog, admin.id, Some("default".to_owned()))
                .await
                .unwrap_err();
        assert!(disabled.to_string().contains("missing or disabled"));
    }

    #[test]
    fn background_components_have_supervision_identity() {
        assert_eq!(Component::Memory.to_string(), "memory extraction worker");
        assert_eq!(
            Component::Summary.to_string(),
            "conversation summary worker"
        );
        assert_eq!(
            Component::Proactive.to_string(),
            "proactive check-in worker"
        );
    }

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
                Component::Memory,
                Err(AppError(AppErrorKind::UnexpectedExit(Component::Memory))),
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
            "memory extraction worker stopped unexpectedly"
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
