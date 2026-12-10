use std::{
    convert::Infallible,
    fmt,
    future::Future,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, Request, StatusCode},
    middleware::{self, Next},
    response::{
        Response,
        sse::{Event as SseEvent, KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures_util::Stream;

use crate::conversation::progress::TurnEvent;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{net::TcpListener, sync::mpsc};
use uuid::Uuid;

use crate::{
    application::ApplicationServices,
    command::{
        Command, CommandClass, CommandContext, ParsedInput, execute,
        outcome::{CommandOutcome, CommandStatus},
        parse, presentation,
    },
    conversation::InvocationOrigin,
    game_session::GameSessionId,
    identity::{ExecutionClaim, User},
    today::TodayAttention,
    transport::{DeliveryTarget, ExternalId, OperationId, SourceEvent, Transport},
};

const MAX_CONTROL_BODY_BYTES: usize = 64 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(130);
/// A turn with several tool rounds can outlast one request; its progress stream may too.
const TURN_EVENTS_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const ATTACHMENT_LEASE: Duration = Duration::from_secs(5);
const HEALTH_MARKER: &str = "assistant-maxxing-local-v1";
const SESSION_HEADER: &str = "x-assistant-session";

#[derive(Clone)]
struct ControlState {
    services: ApplicationServices,
    principal: crate::transport::Principal,
    token: Arc<str>,
    shutdown: mpsc::Sender<()>,
    tui_attachment: AttachmentLease,
    game_api_url: Arc<str>,
}

#[derive(Clone, Default)]
struct AttachmentLease(Arc<Mutex<Option<AttachedSession>>>);

struct AttachedSession {
    id: Arc<str>,
    touched_at: Instant,
}

impl AttachmentLease {
    fn attach(&self, now: Instant) -> Option<Arc<str>> {
        let mut attached = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if attached
            .as_ref()
            .is_some_and(|session| now.duration_since(session.touched_at) < ATTACHMENT_LEASE)
        {
            return None;
        }
        let id: Arc<str> = Uuid::new_v4().simple().to_string().into();
        *attached = Some(AttachedSession {
            id: Arc::clone(&id),
            touched_at: now,
        });
        Some(id)
    }

    fn touch(&self, id: &str, now: Instant) -> bool {
        let mut attached = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let Some(session) = attached.as_mut() else {
            return false;
        };
        if now.duration_since(session.touched_at) >= ATTACHMENT_LEASE {
            *attached = None;
            return false;
        }
        if session.id.as_ref() != id {
            return false;
        }
        session.touched_at = now;
        true
    }

    fn detach(&self, id: &str) -> bool {
        let mut attached = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if attached
            .as_ref()
            .is_none_or(|session| session.id.as_ref() != id)
        {
            return false;
        }
        *attached = None;
        true
    }
}

pub(crate) struct LocalControlServer {
    listener: TcpListener,
    state: ControlState,
}

impl LocalControlServer {
    pub(crate) async fn bind(
        services: ApplicationServices,
        user: User,
        address: SocketAddr,
        game_api_url: Arc<str>,
        shutdown: mpsc::Sender<()>,
    ) -> Result<(Self, LocalControlClient), LocalControlError> {
        if !address.ip().is_loopback() {
            return Err(LocalControlError::NonLoopbackAddress);
        }
        let listener = TcpListener::bind(address).await?;
        let address = listener.local_addr()?;
        let token: Arc<str> =
            format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into();
        let state = ControlState {
            services,
            principal: user.principal,
            token: Arc::clone(&token),
            shutdown,
            tui_attachment: AttachmentLease::default(),
            game_api_url,
        };
        let client = LocalControlClient::new(address, token)?;
        Ok((Self { listener, state }, client))
    }

    pub(crate) async fn run(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), LocalControlError> {
        let active_session = Router::new()
            .route("/execute", post(execute_input))
            .route("/approval-count", get(approval_count))
            .route("/status", get(status))
            .route("/turn-events/{operation_id}", get(turn_events))
            .route("/transcript", post(active_transcript))
            .route("/completion-values", post(completion_values))
            .route("/provider-key", post(save_provider_key))
            .route("/inbox", get(inbox))
            .route("/today", get(today))
            .route("/routine-actions", get(routine_actions))
            .route("/routine-dashboard", get(routine_dashboard))
            .route("/game-session", post(create_game_session))
            .route(
                "/game-session/{id}",
                post(refresh_game_session).delete(revoke_game_session),
            )
            .route("/inbox/{id}/read", post(mark_inbox_read))
            .route("/shutdown", post(request_shutdown))
            .route_layer(middleware::from_fn_with_state(
                self.state.clone(),
                authenticate_session,
            ));
        let protected = Router::new()
            .route(
                "/session",
                post(attach_session)
                    .get(heartbeat_session)
                    .delete(detach_session),
            )
            .merge(active_session)
            .route_layer(middleware::from_fn_with_state(
                self.state.clone(),
                authenticate,
            ));
        let router = Router::new()
            .route("/health", get(health))
            .nest("/control/v1", protected)
            .layer(DefaultBodyLimit::max(MAX_CONTROL_BODY_BYTES))
            .with_state(self.state);
        axum::serve(self.listener, router)
            .with_graceful_shutdown(shutdown)
            .await?;
        Ok(())
    }
}

async fn health() -> &'static str {
    HEALTH_MARKER
}

async fn authenticate(
    State(state): State<ControlState>,
    headers: HeaderMap,
    request: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if !has_valid_credential(&headers, &state.token) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(request).await)
}

fn has_valid_credential(headers: &HeaderMap, token: &str) -> bool {
    let credential = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    credential == Some(token)
}

async fn authenticate_session(
    State(state): State<ControlState>,
    headers: HeaderMap,
    request: Request<Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if !touch_session(&state, &headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(request).await)
}

async fn attach_session(
    State(state): State<ControlState>,
) -> Result<Json<SessionControlResponse>, StatusCode> {
    state
        .tui_attachment
        .attach(Instant::now())
        .map(|session_id| {
            Json(SessionControlResponse {
                session_id: session_id.to_string(),
            })
        })
        .ok_or(StatusCode::CONFLICT)
}

async fn heartbeat_session(State(state): State<ControlState>, headers: HeaderMap) -> StatusCode {
    if touch_session(&state, &headers) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}

async fn detach_session(State(state): State<ControlState>, headers: HeaderMap) -> StatusCode {
    let Some(session_id) = session_id(&headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    if state.tui_attachment.detach(session_id) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    }
}

fn touch_session(state: &ControlState, headers: &HeaderMap) -> bool {
    session_id(headers)
        .is_some_and(|session_id| state.tui_attachment.touch(session_id, Instant::now()))
}

fn session_id(headers: &HeaderMap) -> Option<&str> {
    headers.get(SESSION_HEADER)?.to_str().ok()
}

async fn execute_input(
    State(state): State<ControlState>,
    Json(request): Json<ExecuteControlRequest>,
) -> Json<ExecuteControlResponse> {
    if request.input.len() > 64 * 1024 {
        return Json(ExecuteControlResponse::error("Input is too large."));
    }
    let command = match parse(&request.input) {
        ParsedInput::Command(command) | ParsedInput::Text(command) => command,
        ParsedInput::UnknownCommand => {
            return Json(ExecuteControlResponse::error("Unknown command."));
        }
    };
    let idempotency_key = request.operation_id;
    let operation_id = match OperationId::new(idempotency_key.clone()) {
        Ok(operation_id) => operation_id,
        Err(_) => {
            return Json(ExecuteControlResponse::error(
                "The terminal operation ID is invalid.",
            ));
        }
    };
    let user = match state.services.resolve_principal(&state.principal).await {
        Ok(Some(user)) => user,
        Ok(None) | Err(_) => {
            return Json(ExecuteControlResponse::error(
                "The local terminal identity is unavailable.",
            ));
        }
    };
    let now = Utc::now();
    let transport = Transport::terminal();
    let scope = user.principal.external_id.clone();
    let source = SourceEvent::new(
        transport.clone(),
        scope.clone(),
        operation_id,
        request.input.as_bytes(),
    );
    let payload_sha256 = source.payload_sha256().to_owned();
    let class = command.class();
    let chat_source = matches!(command, Command::SubmitText { .. }).then(|| source.clone());
    match state
        .services
        .claim_execution(
            &user,
            &idempotency_key,
            &payload_sha256,
            class.as_str(),
            now,
        )
        .await
    {
        Ok(ExecutionClaim::Claimed) => {}
        Ok(ExecutionClaim::Replay) if class == CommandClass::Mutation => {
            return Json(ExecuteControlResponse::error(
                "This mutation was already completed. Refresh the workspace before continuing.",
            ));
        }
        Ok(ExecutionClaim::Replay) => {}
        Ok(ExecutionClaim::Conflict) => {
            return Json(ExecuteControlResponse::error(
                "That operation ID was already used for different input.",
            ));
        }
        Err(_) => {
            return Json(ExecuteControlResponse::error(
                "Unable to reserve the terminal operation.",
            ));
        }
    }
    let context = CommandContext {
        user: &user,
        origin: InvocationOrigin {
            source,
            delivery_target: DeliveryTarget::new(transport, scope),
            timezone: user.timezone,
        },
        approval_method: ExternalId::new("terminal_command")
            .expect("static terminal approval method is valid"),
        occurred_at: now,
        event_sequence: -1,
        now,
    };
    let result = execute(&state.services, command, context).await;
    state
        .services
        .turn_events()
        .finish(user.id, &idempotency_key);
    if matches!(
        &result,
        Ok(outcome)
            if class == CommandClass::Mutation
                && outcome.status == CommandStatus::Success
                && !outcome.mutation_performed
    ) {
        let _ = state
            .services
            .fail_execution(&user, &idempotency_key, Utc::now())
            .await;
        return Json(ExecuteControlResponse::error(
            "The terminal mutation did not produce a durable result.",
        ));
    }
    let receipt_result = match &result {
        Ok(outcome)
            if class == CommandClass::Mutation
                && !outcome.mutation_performed
                && outcome.status.permits_mutation_retry() =>
        {
            state
                .services
                .release_execution(&user, &idempotency_key)
                .await
        }
        Ok(_) => {
            state
                .services
                .complete_execution(&user, &idempotency_key, Utc::now())
                .await
        }
        Err(_) => {
            state
                .services
                .fail_execution(&user, &idempotency_key, Utc::now())
                .await
        }
    };
    if receipt_result.is_err() {
        return Json(ExecuteControlResponse::error(
            "Unable to finalize the terminal operation.",
        ));
    }
    let mut response = match result {
        Ok(outcome) => ExecuteControlResponse::from_outcome(outcome),
        Err(error) => ExecuteControlResponse::error(error.safe_message()),
    };
    if let Some(source) = chat_source {
        response.message_id = state
            .services
            .inbound_message_id(&user, &source)
            .await
            .ok()
            .flatten();
    }
    Json(response)
}

async fn inbox(State(state): State<ControlState>) -> Json<InboxControlResponse> {
    let user = match state.services.resolve_principal(&state.principal).await {
        Ok(Some(user)) => user,
        Ok(None) | Err(_) => {
            return Json(InboxControlResponse {
                error: Some("The local terminal identity is unavailable.".to_owned()),
                items: Vec::new(),
            });
        }
    };
    match state.services.terminal_inbox(&user, 100).await {
        Ok(items) => Json(InboxControlResponse {
            error: None,
            items: items
                .into_iter()
                .map(|item| InboxControlItem {
                    id: item.id.to_string(),
                    content: item.content,
                    unread: item.unread,
                    created_at: item.created_at.to_rfc3339(),
                })
                .collect(),
        }),
        Err(_) => Json(InboxControlResponse {
            error: Some("Unable to load the terminal inbox.".to_owned()),
            items: Vec::new(),
        }),
    }
}

async fn routine_actions(State(state): State<ControlState>) -> Json<RoutineActionsControlResponse> {
    let user = match state.services.resolve_principal(&state.principal).await {
        Ok(Some(user)) => user,
        Ok(None) | Err(_) => {
            return Json(RoutineActionsControlResponse {
                error: Some("The local terminal identity is unavailable.".to_owned()),
                items: Vec::new(),
            });
        }
    };
    match state
        .services
        .list_agent_actions(&user, true, 100, Utc::now())
        .await
    {
        Ok(actions) => Json(RoutineActionsControlResponse {
            error: None,
            items: actions
                .into_iter()
                .map(|action| RoutineActionControlItem {
                    id: action.id,
                    tool_name: action.tool_name,
                    risk: action.risk,
                    summary: action.summary,
                    status: action.status,
                    attempt_count: action.attempt_count,
                    expires_at: action.expires_at.to_rfc3339(),
                    created_at: action.created_at.to_rfc3339(),
                })
                .collect(),
        }),
        Err(_) => Json(RoutineActionsControlResponse {
            error: Some("Unable to load routine actions.".to_owned()),
            items: Vec::new(),
        }),
    }
}

async fn routine_dashboard(
    State(state): State<ControlState>,
) -> Json<RoutineDashboardControlResponse> {
    let user = match state.services.resolve_principal(&state.principal).await {
        Ok(Some(user)) => user,
        Ok(None) | Err(_) => {
            return Json(RoutineDashboardControlResponse {
                error: Some("The local terminal identity is unavailable.".to_owned()),
                routines: Vec::new(),
                recent_runs: Vec::new(),
            });
        }
    };
    let routines = match state
        .services
        .agent_routine_dashboard(&user, Utc::now())
        .await
    {
        Ok(routines) => routines,
        Err(_) => {
            return Json(RoutineDashboardControlResponse {
                error: Some("Unable to load the routine dashboard.".to_owned()),
                routines: Vec::new(),
                recent_runs: Vec::new(),
            });
        }
    };
    match state.services.list_agent_runs(&user, None, 20).await {
        Ok(runs) => Json(RoutineDashboardControlResponse {
            error: None,
            routines: routines
                .into_iter()
                .map(|routine| RoutineDashboardControlItem {
                    routine_id: routine.routine_id,
                    routine_status: routine.routine_status.as_str().to_owned(),
                    health: routine.health.as_str().to_owned(),
                    next_run_at: routine.next_run_at.map(|value| value.to_rfc3339()),
                    latest_run_status: routine.latest_run_status,
                    recent_run_count: routine.recent_run_count,
                    recent_delivered_count: routine.recent_delivered_count,
                    recent_failed_count: routine.recent_failed_count,
                    pending_action_count: routine.pending_action_count,
                })
                .collect(),
            recent_runs: runs
                .into_iter()
                .map(|run| RoutineRunControlItem {
                    id: run.id,
                    routine_id: run.automation_id,
                    trigger: run.trigger.as_str().to_owned(),
                    status: run.status,
                    scheduled_for: run.scheduled_for.to_rfc3339(),
                    created_at: run.created_at.to_rfc3339(),
                    terminal_at: run.terminal_at.map(|value| value.to_rfc3339()),
                    attempt_count: run.attempt_count,
                    next_retry_at: run.next_retry_at.map(|value| value.to_rfc3339()),
                    failure_kind: run.failure_kind,
                    model_request_count: run.model_request_count,
                    tool_call_count: run.tool_call_count,
                    proposal_count: run.proposal_count,
                    delivery_status: run.delivery_status,
                })
                .collect(),
        }),
        Err(_) => Json(RoutineDashboardControlResponse {
            error: Some("Unable to load recent routine runs.".to_owned()),
            routines: Vec::new(),
            recent_runs: Vec::new(),
        }),
    }
}

#[derive(Serialize, Deserialize)]
struct ProviderKeyInput {
    source: String,
    key: String,
}

async fn save_provider_key(
    State(state): State<ControlState>,
    Json(input): Json<ProviderKeyInput>,
) -> Result<Json<()>, StatusCode> {
    let user = state
        .services
        .resolve_principal(&state.principal)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::FORBIDDEN)?;
    state
        .services
        .save_provider_key(&user, &input.source, input.key)
        .await
        .map_err(|error| match error {
            crate::model::catalog::CatalogError::Forbidden => StatusCode::FORBIDDEN,
            crate::model::catalog::CatalogError::NotFound => StatusCode::NOT_FOUND,
            _ => StatusCode::BAD_REQUEST,
        })?;
    Ok(Json(()))
}

#[derive(Serialize, Deserialize)]
pub(crate) struct CompletionValue {
    pub(crate) value: String,
    pub(crate) label: Option<String>,
}

impl From<String> for CompletionValue {
    fn from(value: String) -> Self {
        Self { value, label: None }
    }
}

async fn active_transcript(
    State(state): State<ControlState>,
    Json(cursor): Json<Option<crate::conversation::TranscriptCursor>>,
) -> Result<Json<crate::conversation::TranscriptPage>, StatusCode> {
    let user = state
        .services
        .resolve_principal(&state.principal)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::FORBIDDEN)?;
    state
        .services
        .active_transcript(&user, cursor.as_ref())
        .await
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn approval_count(State(state): State<ControlState>) -> Result<Json<usize>, StatusCode> {
    let user = state
        .services
        .resolve_principal(&state.principal)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::FORBIDDEN)?;
    let approvals = state
        .services
        .pending_approvals(&user, Utc::now())
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        approvals
            .iter()
            .filter(|a| a.status == "pending_decision")
            .count(),
    ))
}

/// Who and what the terminal is talking to, for its header and status line. A part that can't
/// be read is left out rather than failing the rest.
async fn status(
    State(state): State<ControlState>,
) -> Result<Json<StatusControlResponse>, StatusCode> {
    let user = state
        .services
        .resolve_principal(&state.principal)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::FORBIDDEN)?;
    Ok(Json(StatusControlResponse {
        companion_name: state
            .services
            .companion_self(&user)
            .await
            .ok()
            .and_then(|current| current.fields.name),
        model: state.services.selected_model_alias(&user).await.ok(),
        project: state
            .services
            .active_project_name(&user)
            .await
            .ok()
            .flatten(),
    }))
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StatusControlResponse {
    pub(crate) companion_name: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) project: Option<String>,
}

/// Streams the progress of the chat turn the terminal is about to send with `operation_id`.
/// The terminal opens this before it posts the message, so no event is missed; the stream ends
/// when the turn's command finishes.
async fn turn_events(
    State(state): State<ControlState>,
    Path(operation_id): Path<String>,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, Infallible>>>, StatusCode> {
    if OperationId::new(operation_id.clone()).is_err() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let user = state
        .services
        .resolve_principal(&state.principal)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::FORBIDDEN)?;
    let subscription = state
        .services
        .turn_events()
        .subscribe(user.id, &operation_id);
    let stream = futures_util::stream::unfold(subscription, |mut subscription| async move {
        let event = subscription.next().await?;
        let event = SseEvent::default()
            .json_data(&event)
            .unwrap_or_else(|_| SseEvent::default().comment("unencodable event"));
        Some((Ok(event), subscription))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

async fn completion_values(
    State(state): State<ControlState>,
    Json(source): Json<crate::command::catalog::CompletionSource>,
) -> Result<Json<Vec<CompletionValue>>, StatusCode> {
    use crate::command::catalog::CompletionSource;
    let user = state
        .services
        .resolve_principal(&state.principal)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::FORBIDDEN)?;
    let values = match source {
        CompletionSource::CachedModels(source) => {
            if !user.is_admin() {
                return Err(StatusCode::FORBIDDEN);
            }
            state
                .services
                .cached_candidates(&user, &source)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .into_iter()
                .map(|model| {
                    let value = model.choice(&source);
                    let label = match model.name {
                        Some(name) if name != model.id => format!("{} ({name})", model.id),
                        _ => model.id,
                    };
                    CompletionValue {
                        value,
                        label: Some(label),
                    }
                })
                .collect()
        }
        CompletionSource::Providers | CompletionSource::SetupTargets => {
            if !user.is_admin() {
                return Err(StatusCode::FORBIDDEN);
            }
            let providers = state
                .services
                .list_providers(&user)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            if source == CompletionSource::SetupTargets {
                crate::model::ModelProvider::setup_targets(&providers)
                    .into_iter()
                    .map(|(name, provider)| CompletionValue {
                        label: Some(provider.setup_label(name)),
                        value: name.to_owned(),
                    })
                    .collect()
            } else {
                providers
                    .into_iter()
                    .filter(|p| p.enabled)
                    .map(|p| CompletionValue {
                        label: Some(p.label()),
                        value: p.name,
                    })
                    .collect()
            }
        }
        CompletionSource::ModelAliases => state
            .services
            .selectable_models(&user)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .models
            .into_iter()
            .map(|m| m.alias.into())
            .collect(),
        CompletionSource::Skills => state
            .services
            .list_skills(&user)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .into_iter()
            .map(|skill| CompletionValue {
                label: Some(format!("{} ({})", skill.name, skill.description)),
                value: skill.name,
            })
            .collect(),
    };
    Ok(Json(values))
}

async fn today(State(state): State<ControlState>) -> Json<TodayControlResponse> {
    let user = match state.services.resolve_principal(&state.principal).await {
        Ok(Some(user)) => user,
        Ok(None) | Err(_) => {
            return Json(TodayControlResponse {
                error: Some("The local terminal identity is unavailable.".to_owned()),
                local_date: String::new(),
                timezone: String::new(),
                delivery_status: "off".to_owned(),
                delivery_summary: String::new(),
                items: Vec::new(),
            });
        }
    };
    let delivery = match state.services.today_delivery(&user).await {
        Ok(delivery) => delivery,
        Err(_) => {
            return Json(TodayControlResponse {
                error: Some("Unable to load scheduled Today delivery.".to_owned()),
                local_date: String::new(),
                timezone: user.timezone.name().to_owned(),
                delivery_status: "off".to_owned(),
                delivery_summary: String::new(),
                items: Vec::new(),
            });
        }
    };
    let delivery_status = delivery.as_ref().map_or("off", |delivery| {
        if delivery.status == crate::automation::AutomationStatus::Cancelled {
            "off"
        } else {
            delivery.status.as_str()
        }
    });
    let delivery_summary = presentation::today_delivery_settings(delivery.as_ref());
    let snapshot = match state.services.today(&user, Utc::now()).await {
        Ok(snapshot) => snapshot,
        Err(_) => {
            return Json(TodayControlResponse {
                error: Some("Unable to load today's briefing.".to_owned()),
                local_date: String::new(),
                timezone: user.timezone.name().to_owned(),
                delivery_status: delivery_status.to_owned(),
                delivery_summary,
                items: Vec::new(),
            });
        }
    };
    let mut items = snapshot
        .attention
        .into_iter()
        .map(|item| match item {
            TodayAttention::Approval(approval) => TodayControlItem {
                kind: "approval".to_owned(),
                section: "NEEDS ATTENTION".to_owned(),
                id: approval.id,
                status: approval.status,
                summary: approval.summary,
                when: DateTime::from_timestamp(approval.expires_at_unix, 0)
                    .map(|value| value.with_timezone(&snapshot.timezone).to_rfc3339()),
            },
            TodayAttention::RoutineAction(action) => TodayControlItem {
                kind: "routine_action".to_owned(),
                section: "NEEDS ATTENTION".to_owned(),
                id: action.id,
                status: action.status,
                summary: action.summary,
                when: Some(
                    action
                        .expires_at
                        .with_timezone(&snapshot.timezone)
                        .to_rfc3339(),
                ),
            },
            TodayAttention::Routine(routine) => TodayControlItem {
                kind: "routine".to_owned(),
                section: "NEEDS ATTENTION".to_owned(),
                id: routine.routine_id,
                status: routine.health.as_str().to_owned(),
                summary: "Routine health needs attention.".to_owned(),
                when: routine
                    .next_run_at
                    .map(|value| value.with_timezone(&snapshot.timezone).to_rfc3339()),
            },
        })
        .collect::<Vec<_>>();
    items.extend(
        snapshot
            .overdue
            .into_iter()
            .map(|todo| today_todo_control_item(todo, "OVERDUE", snapshot.timezone)),
    );
    items.extend(
        snapshot
            .due_today
            .into_iter()
            .map(|todo| today_todo_control_item(todo, "DUE TODAY", snapshot.timezone)),
    );
    items.extend(
        snapshot
            .focus
            .into_iter()
            .map(|todo| today_todo_control_item(todo, "HIGH-PRIORITY FOCUS", snapshot.timezone)),
    );
    items.extend(snapshot.reminders.into_iter().map(|reminder| {
        TodayControlItem {
            kind: "reminder".to_owned(),
            section: "REMINDERS — DUE OR NEXT 24 HOURS".to_owned(),
            id: reminder.id.to_string(),
            status: reminder.status.as_str().to_owned(),
            summary: reminder.content,
            when: Some(
                reminder
                    .due_at
                    .with_timezone(&snapshot.timezone)
                    .to_rfc3339(),
            ),
        }
    }));
    items.extend(snapshot.completed.into_iter().map(|completed| {
        TodayControlItem {
            kind: "completed_todo".to_owned(),
            section: "COMPLETED TODAY".to_owned(),
            id: completed.todo.id.to_string(),
            status: "completed".to_owned(),
            summary: completed.todo.title,
            when: Some(
                completed
                    .completed_at
                    .with_timezone(&snapshot.timezone)
                    .to_rfc3339(),
            ),
        }
    }));
    items.extend(
        snapshot
            .projects
            .into_iter()
            .map(|project| TodayControlItem {
                kind: "project".to_owned(),
                section: "PROJECT REVIEW".to_owned(),
                id: project.health.project.id.to_string(),
                status: project.status.as_str().to_owned(),
                summary: project.next_action.as_ref().map_or_else(
                    || project.health.project.name.clone(),
                    |todo| format!("{} — next: {}", project.health.project.name, todo.title),
                ),
                when: None,
            }),
    );
    items.extend(snapshot.calendar.events.into_iter().map(|event| {
        TodayControlItem {
            kind: "calendar_event".to_owned(),
            section: "CALENDAR".to_owned(),
            id: event.id.to_string(),
            status: if event.all_day {
                "all_day".to_owned()
            } else {
                "scheduled".to_owned()
            },
            summary: event.title,
            when: Some(
                event
                    .starts_at
                    .with_timezone(&snapshot.timezone)
                    .to_rfc3339(),
            ),
        }
    }));
    items.extend(snapshot.calendar.conflicts.into_iter().map(|conflict| {
        TodayControlItem {
            kind: "calendar_conflict".to_owned(),
            section: "CALENDAR CONFLICTS".to_owned(),
            id: format!("{}:{}", conflict.first_event_id, conflict.second_event_id),
            status: "conflict".to_owned(),
            summary: "Calendar events overlap.".to_owned(),
            when: Some(
                conflict
                    .starts_at
                    .with_timezone(&snapshot.timezone)
                    .to_rfc3339(),
            ),
        }
    }));
    items.extend(
        snapshot
            .calendar
            .sync_attention
            .into_iter()
            .map(|attention| TodayControlItem {
                kind: "calendar_sync".to_owned(),
                section: "CALENDAR SYNC ATTENTION".to_owned(),
                id: attention.source_id.to_string(),
                status: attention.status.as_str().to_owned(),
                summary: attention.source_name,
                when: attention
                    .next_refresh_at
                    .map(|value| value.with_timezone(&snapshot.timezone).to_rfc3339()),
            }),
    );
    Json(TodayControlResponse {
        error: None,
        local_date: snapshot.local_date.to_string(),
        timezone: snapshot.timezone.name().to_owned(),
        delivery_status: delivery_status.to_owned(),
        delivery_summary,
        items,
    })
}

fn today_todo_control_item(
    todo: crate::todo::Todo,
    section: &str,
    timezone: chrono_tz::Tz,
) -> TodayControlItem {
    TodayControlItem {
        kind: "todo".to_owned(),
        section: section.to_owned(),
        id: todo.id.to_string(),
        status: todo.priority.as_str().to_owned(),
        summary: todo.title,
        when: todo
            .due_at
            .map(|value| value.with_timezone(&timezone).to_rfc3339()),
    }
}

async fn mark_inbox_read(State(state): State<ControlState>, Path(id): Path<String>) -> StatusCode {
    let Ok(id) = id.parse() else {
        return StatusCode::BAD_REQUEST;
    };
    let Ok(Some(user)) = state.services.resolve_principal(&state.principal).await else {
        return StatusCode::UNAUTHORIZED;
    };
    match state
        .services
        .mark_terminal_inbox_read(&user, id, Utc::now())
        .await
    {
        Ok(true) => StatusCode::NO_CONTENT,
        Ok(false) => StatusCode::NOT_FOUND,
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn request_shutdown(State(state): State<ControlState>) -> StatusCode {
    match state.shutdown.try_send(()) {
        Ok(()) | Err(mpsc::error::TrySendError::Full(())) => StatusCode::ACCEPTED,
        Err(mpsc::error::TrySendError::Closed(())) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn create_game_session(
    State(state): State<ControlState>,
) -> Result<Json<GameSessionControlResponse>, StatusCode> {
    let user = state
        .services
        .resolve_principal(&state.principal)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let issued = state
        .services
        .issue_game_session(&user, Instant::now())
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(GameSessionControlResponse {
        session_id: issued.id.to_string(),
        api_url: state.game_api_url.to_string(),
        credential: issued.credential.expose().to_owned(),
    }))
}

async fn refresh_game_session(
    State(state): State<ControlState>,
    Path(id): Path<String>,
) -> StatusCode {
    let Ok(id) = GameSessionId::try_from(id.as_str()) else {
        return StatusCode::NOT_FOUND;
    };
    let Ok(Some(user)) = state.services.resolve_principal(&state.principal).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if state
        .services
        .refresh_game_session(&user, id, Instant::now())
    {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn revoke_game_session(
    State(state): State<ControlState>,
    Path(id): Path<String>,
) -> StatusCode {
    let Ok(id) = GameSessionId::try_from(id.as_str()) else {
        return StatusCode::NOT_FOUND;
    };
    let Ok(Some(user)) = state.services.resolve_principal(&state.principal).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if state.services.revoke_game_session(&user, id) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

#[derive(Clone)]
pub(crate) struct LocalControlClient {
    client: reqwest::Client,
    base_url: Url,
    token: Arc<str>,
    session: Arc<Mutex<Option<Arc<str>>>>,
}

impl LocalControlClient {
    pub(crate) fn new(address: SocketAddr, token: Arc<str>) -> Result<Self, LocalControlError> {
        let base_url = Url::parse(&format!("http://{address}/control/v1/"))
            .map_err(|_| LocalControlError::InvalidUrl)?;
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()?;
        Ok(Self {
            client,
            base_url,
            token,
            session: Arc::new(Mutex::new(None)),
        })
    }

    pub(crate) fn attach_code(&self) -> &str {
        &self.token
    }

    pub(crate) fn address(&self) -> SocketAddr {
        self.base_url
            .socket_addrs(|| None)
            .expect("local control URL has a socket address")[0]
    }

    pub(crate) async fn is_available(address: SocketAddr) -> bool {
        let Ok(client) = reqwest::Client::builder()
            .timeout(Duration::from_millis(500))
            .build()
        else {
            return false;
        };
        let Ok(response) = client.get(format!("http://{address}/health")).send().await else {
            return false;
        };
        response.status().is_success()
            && response
                .text()
                .await
                .is_ok_and(|body| body == HEALTH_MARKER)
    }

    pub(crate) async fn attach(&self) -> Result<(), LocalControlError> {
        let response = self
            .client
            .post(self.url("session")?)
            .bearer_auth(self.token.as_ref())
            .send()
            .await?;
        if response.status() == reqwest::StatusCode::CONFLICT {
            return Err(LocalControlError::AlreadyAttached);
        }
        let attached: SessionControlResponse = decode(response).await?;
        *self
            .session
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(attached.session_id.into());
        Ok(())
    }

    pub(crate) async fn detach(&self) -> Result<(), LocalControlError> {
        let response = self
            .authenticated(self.client.delete(self.url("session")?))?
            .send()
            .await?;
        require_success(response)?;
        *self
            .session
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
        Ok(())
    }

    pub(crate) async fn heartbeat(&self) -> Result<(), LocalControlError> {
        let response = self
            .authenticated(self.client.get(self.url("session")?))?
            .send()
            .await?;
        match require_success(response) {
            Ok(_) => Ok(()),
            Err(LocalControlError::Unauthorized) => {
                *self
                    .session
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = None;
                self.attach().await
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn execute(
        &self,
        input: impl Into<String>,
    ) -> Result<ExecuteControlResponse, LocalControlError> {
        self.execute_with_operation_id(input, Uuid::new_v4().to_string())
            .await
    }

    pub(crate) async fn execute_with_operation_id(
        &self,
        input: impl Into<String>,
        operation_id: String,
    ) -> Result<ExecuteControlResponse, LocalControlError> {
        self.post_json(
            "execute",
            &ExecuteControlRequest {
                input: input.into(),
                operation_id,
            },
        )
        .await
    }

    pub(crate) async fn inbox(&self) -> Result<InboxControlResponse, LocalControlError> {
        let response = self
            .authenticated(self.client.get(self.url("inbox")?))?
            .send()
            .await?;
        decode(response).await
    }

    pub(crate) async fn routine_actions(
        &self,
    ) -> Result<RoutineActionsControlResponse, LocalControlError> {
        let response = self
            .authenticated(self.client.get(self.url("routine-actions")?))?
            .send()
            .await?;
        decode(response).await
    }

    pub(crate) async fn routine_dashboard(
        &self,
    ) -> Result<RoutineDashboardControlResponse, LocalControlError> {
        let response = self
            .authenticated(self.client.get(self.url("routine-dashboard")?))?
            .send()
            .await?;
        decode(response).await
    }

    pub(crate) async fn today(&self) -> Result<TodayControlResponse, LocalControlError> {
        let response = self
            .authenticated(self.client.get(self.url("today")?))?
            .send()
            .await?;
        decode(response).await
    }

    pub(crate) async fn save_provider_key(
        &self,
        source: String,
        key: String,
    ) -> Result<(), LocalControlError> {
        self.post_json("provider-key", &ProviderKeyInput { source, key })
            .await
    }

    pub(crate) async fn active_transcript(
        &self,
        cursor: Option<&crate::conversation::TranscriptCursor>,
    ) -> Result<crate::conversation::TranscriptPage, LocalControlError> {
        self.post_json("transcript", &cursor).await
    }

    pub(crate) async fn approval_count(&self) -> Result<usize, LocalControlError> {
        decode(
            self.authenticated(self.client.get(self.url("approval-count")?))?
                .send()
                .await?,
        )
        .await
    }

    pub(crate) async fn status(&self) -> Result<StatusControlResponse, LocalControlError> {
        decode(
            self.authenticated(self.client.get(self.url("status")?))?
                .send()
                .await?,
        )
        .await
    }

    /// Opens the progress stream of the chat turn about to be sent with `operation_id`, and
    /// forwards its events until the turn ends. Returns once the server is listening, so the
    /// message can be sent without missing an event.
    pub(crate) async fn watch_turn(
        &self,
        operation_id: &str,
        sender: tokio::sync::mpsc::UnboundedSender<TurnEvent>,
    ) -> Result<tokio::task::JoinHandle<()>, LocalControlError> {
        let mut url = self.url("turn-events")?;
        url.path_segments_mut()
            .map_err(|_| LocalControlError::InvalidUrl)?
            .push(operation_id);
        let mut response = self
            .authenticated(self.client.get(url))?
            .timeout(TURN_EVENTS_TIMEOUT)
            .send()
            .await?
            .error_for_status()?;
        Ok(tokio::spawn(async move {
            let mut lines = crate::model::stream::EventLines::default();
            while let Ok(Some(chunk)) = response.chunk().await {
                for data in lines.push(&chunk) {
                    if let Ok(event) = serde_json::from_str(&data)
                        && sender.send(event).is_err()
                    {
                        return;
                    }
                }
            }
        }))
    }

    pub(crate) async fn completion_values(
        &self,
        source: crate::command::catalog::CompletionSource,
    ) -> Result<Vec<CompletionValue>, LocalControlError> {
        self.post_json("completion-values", &source).await
    }

    pub(crate) async fn create_game_session(&self) -> Result<GameSessionLaunch, LocalControlError> {
        let response: GameSessionControlResponse = self.post_json("game-session", &()).await?;
        Ok(GameSessionLaunch {
            session_id: response.session_id,
            api_url: response.api_url,
            credential: response.credential,
        })
    }

    pub(crate) async fn refresh_game_session(
        &self,
        session_id: &str,
    ) -> Result<(), LocalControlError> {
        let response = self
            .authenticated(
                self.client
                    .post(self.url(&format!("game-session/{session_id}"))?),
            )?
            .send()
            .await?;
        require_success(response).map(|_| ())
    }

    pub(crate) async fn revoke_game_session(
        &self,
        session_id: &str,
    ) -> Result<(), LocalControlError> {
        let response = self
            .authenticated(
                self.client
                    .delete(self.url(&format!("game-session/{session_id}"))?),
            )?
            .send()
            .await?;
        require_success(response).map(|_| ())
    }

    pub(crate) async fn mark_inbox_read(&self, id: &str) -> Result<(), LocalControlError> {
        let response = self
            .authenticated(self.client.post(self.url(&format!("inbox/{id}/read"))?))?
            .send()
            .await?;
        require_success(response).map(|_| ())
    }

    pub(crate) async fn shutdown(&self) -> Result<(), LocalControlError> {
        let response = self
            .authenticated(self.client.post(self.url("shutdown")?))?
            .send()
            .await?;
        require_success(response).map(|_| ())
    }

    async fn post_json<T: Serialize + ?Sized, R: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: &T,
    ) -> Result<R, LocalControlError> {
        let response = self
            .authenticated(self.client.post(self.url(path)?))?
            .json(body)
            .send()
            .await?;
        decode(response).await
    }

    fn authenticated(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder, LocalControlError> {
        let session = self
            .session
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or(LocalControlError::NotAttached)?;
        Ok(request
            .bearer_auth(self.token.as_ref())
            .header(SESSION_HEADER, session.as_ref()))
    }

    fn url(&self, path: &str) -> Result<Url, LocalControlError> {
        self.base_url
            .join(path)
            .map_err(|_| LocalControlError::InvalidUrl)
    }
}

async fn decode<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, LocalControlError> {
    let response = require_success(response)?;
    Ok(response.json().await?)
}

fn require_success(response: reqwest::Response) -> Result<reqwest::Response, LocalControlError> {
    if response.status().is_success() {
        Ok(response)
    } else if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        Err(LocalControlError::Unauthorized)
    } else {
        Err(LocalControlError::Http(response.status()))
    }
}

#[derive(Deserialize, Serialize)]
struct SessionControlResponse {
    session_id: String,
}

#[derive(Deserialize, Serialize)]
struct GameSessionControlResponse {
    session_id: String,
    api_url: String,
    credential: String,
}

pub(crate) struct GameSessionLaunch {
    pub(crate) session_id: String,
    pub(crate) api_url: String,
    pub(crate) credential: String,
}

impl fmt::Debug for GameSessionLaunch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GameSessionLaunch")
            .field("session_id", &self.session_id)
            .field("api_url", &self.api_url)
            .field("credential", &"[REDACTED]")
            .finish()
    }
}

#[derive(Deserialize, Serialize)]
struct ExecuteControlRequest {
    input: String,
    operation_id: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct ExecuteControlResponse {
    #[serde(default)]
    pub(crate) terminal_view: crate::command::outcome::TerminalView,
    #[serde(default)]
    pub(crate) mutation_performed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) credential_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) model_choices: Vec<(String, String)>,
    pub(crate) ok: bool,
    pub(crate) status: String,
    pub(crate) text: String,
    pub(crate) approvals: Vec<ControlApproval>,
    pub(crate) artifact: Option<ControlArtifact>,
    /// The stored message a chat turn answered, whether or not the turn succeeded, so the
    /// terminal can offer to retry or revert it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) message_id: Option<String>,
}

impl fmt::Debug for ExecuteControlResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExecuteControlResponse")
            .field("ok", &self.ok)
            .field("status", &self.status)
            .field("text", &"[REDACTED]")
            .field("approval_count", &self.approvals.len())
            .field("has_artifact", &self.artifact.is_some())
            .finish()
    }
}

impl ExecuteControlResponse {
    fn error(message: impl Into<String>) -> Self {
        Self {
            terminal_view: Default::default(),
            ok: false,
            mutation_performed: false,
            credential_prompt: None,
            model_choices: Vec::new(),
            status: "error".to_owned(),
            text: message.into(),
            approvals: Vec::new(),
            artifact: None,
            message_id: None,
        }
    }

    fn from_outcome(outcome: CommandOutcome) -> Self {
        let status = outcome.status;
        Self {
            terminal_view: outcome.terminal_view,
            ok: status == CommandStatus::Success,
            mutation_performed: outcome.mutation_performed,
            credential_prompt: outcome.credential_prompt,
            text: outcome
                .menu_text
                .filter(|_| {
                    !outcome.model_choices.is_empty()
                        || outcome.terminal_view != crate::command::outcome::TerminalView::Chat
                })
                .unwrap_or_else(|| outcome.display.render()),
            model_choices: outcome.model_choices,
            status: status.as_str().to_owned(),
            approvals: outcome
                .approvals
                .into_iter()
                .map(|approval| ControlApproval {
                    id: approval.id,
                    text: approval.display.render(),
                })
                .collect(),
            artifact: outcome.artifact.map(|artifact| ControlArtifact {
                file_name: artifact.file_name,
                media_type: artifact.media_type,
                size_bytes: artifact.bytes.len(),
                data_base64: STANDARD.encode(artifact.bytes),
            }),
            message_id: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct ControlApproval {
    pub(crate) id: String,
    pub(crate) text: String,
}

impl fmt::Debug for ControlApproval {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ControlApproval")
            .field("id", &self.id)
            .field("text", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct ControlArtifact {
    pub(crate) file_name: String,
    pub(crate) media_type: String,
    pub(crate) size_bytes: usize,
    pub(crate) data_base64: String,
}

impl fmt::Debug for ControlArtifact {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ControlArtifact")
            .field("file_name", &self.file_name)
            .field("media_type", &self.media_type)
            .field("size_bytes", &self.size_bytes)
            .field("data_base64", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct InboxControlResponse {
    pub(crate) error: Option<String>,
    pub(crate) items: Vec<InboxControlItem>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct InboxControlItem {
    pub(crate) id: String,
    pub(crate) content: String,
    pub(crate) unread: bool,
    pub(crate) created_at: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct RoutineActionsControlResponse {
    pub(crate) error: Option<String>,
    pub(crate) items: Vec<RoutineActionControlItem>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct RoutineActionControlItem {
    pub(crate) id: String,
    pub(crate) tool_name: String,
    pub(crate) risk: String,
    pub(crate) summary: String,
    pub(crate) status: String,
    pub(crate) attempt_count: u32,
    pub(crate) expires_at: String,
    pub(crate) created_at: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct RoutineDashboardControlResponse {
    pub(crate) error: Option<String>,
    pub(crate) routines: Vec<RoutineDashboardControlItem>,
    pub(crate) recent_runs: Vec<RoutineRunControlItem>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct TodayControlResponse {
    pub(crate) error: Option<String>,
    pub(crate) local_date: String,
    pub(crate) timezone: String,
    pub(crate) delivery_status: String,
    pub(crate) delivery_summary: String,
    pub(crate) items: Vec<TodayControlItem>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct TodayControlItem {
    pub(crate) kind: String,
    pub(crate) section: String,
    pub(crate) id: String,
    pub(crate) status: String,
    pub(crate) summary: String,
    pub(crate) when: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct RoutineDashboardControlItem {
    pub(crate) routine_id: String,
    pub(crate) routine_status: String,
    pub(crate) health: String,
    pub(crate) next_run_at: Option<String>,
    pub(crate) latest_run_status: Option<String>,
    pub(crate) recent_run_count: u32,
    pub(crate) recent_delivered_count: u32,
    pub(crate) recent_failed_count: u32,
    pub(crate) pending_action_count: u32,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct RoutineRunControlItem {
    pub(crate) id: String,
    pub(crate) routine_id: String,
    pub(crate) trigger: String,
    pub(crate) status: String,
    pub(crate) scheduled_for: String,
    pub(crate) created_at: String,
    pub(crate) terminal_at: Option<String>,
    pub(crate) attempt_count: u32,
    pub(crate) next_retry_at: Option<String>,
    pub(crate) failure_kind: Option<String>,
    pub(crate) model_request_count: u32,
    pub(crate) tool_call_count: u32,
    pub(crate) proposal_count: u32,
    pub(crate) delivery_status: Option<String>,
}

#[derive(Debug, Error)]
pub(crate) enum LocalControlError {
    #[error("local control listener must use a loopback address")]
    NonLoopbackAddress,
    #[error("local control I/O failed")]
    Io(#[from] std::io::Error),
    #[error("local control URL is invalid")]
    InvalidUrl,
    #[error("local control request failed")]
    Request(#[from] reqwest::Error),
    #[error("local control authentication failed")]
    Unauthorized,
    #[error("another terminal UI is already attached")]
    AlreadyAttached,
    #[error("the terminal UI is not attached")]
    NotAttached,
    #[error("local control returned HTTP {0}")]
    Http(reqwest::StatusCode),
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use axum::http::{HeaderMap, HeaderValue, header};

    use crate::conversation::progress::TurnEvent;
    use chrono::{TimeDelta, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        api_token::ApiTokenStore,
        application::{
            ApplicationMemory, ApplicationProductivity, ApplicationServices,
            ApplicationUserServices,
        },
        assistant::Assistant,
        config::InitialModelSettings,
        conversation::{service::ConversationService, store::ConversationStore},
        delivery::DeliveryOperationLocks,
        identity::{IdentityStore, User},
        memory::store::MemoryStore,
        model::{
            ModelCapabilities, ProviderKind, catalog::ModelCatalogStore, gateway::ModelGateway,
        },
        reminder::{NewReminder, store::ReminderStore},
        storage::connect_with_options,
        todo::{service::TodoService, store::TodoStore},
        tools::ToolRegistry,
        transport::{DeliveryTarget, ExternalId, Principal, Transport},
    };

    use super::{
        AttachmentLease, ControlApproval, ControlArtifact, ExecuteControlResponse,
        LocalControlServer, RoutineActionControlItem, RoutineDashboardControlItem,
        RoutineRunControlItem, TodayControlItem, TodayControlResponse, has_valid_credential,
    };

    #[test]
    fn menu_clients_see_a_heading_instead_of_a_repeated_list() {
        use crate::command::outcome::{CommandOutcome, PlainDisplay};
        let outcome = |choices: Vec<(String, String)>| CommandOutcome {
            display: PlainDisplay::one("Available models:\nfast [text]"),
            menu_text: Some("Available models:".into()),
            model_choices: choices,
            ..CommandOutcome::default()
        };
        let menu = ExecuteControlResponse::from_outcome(outcome(vec![(
            "fast [text]".into(),
            "/model set fast".into(),
        )]));
        assert_eq!(menu.text, "Available models:");
        assert_eq!(menu.model_choices[0].0, "fast [text]");
        let plain = ExecuteControlResponse::from_outcome(outcome(Vec::new()));
        assert_eq!(plain.text, "Available models:\nfast [text]");
    }
    #[test]
    fn attach_lease_allows_one_ui_and_can_be_released() {
        let lease = AttachmentLease::default();
        let now = Instant::now();

        let session = lease.attach(now).unwrap();
        assert!(lease.clone().attach(now + Duration::from_secs(1)).is_none());
        assert!(!lease.detach("another-session"));
        assert!(lease.touch(&session, now + Duration::from_secs(2)));
        assert!(lease.detach(&session));
        assert!(lease.attach(now + Duration::from_secs(3)).is_some());
    }

    #[test]
    fn expired_attach_lease_can_be_reclaimed() {
        let lease = AttachmentLease::default();
        let now = Instant::now();
        let expired = lease.attach(now).unwrap();

        let replacement = lease.attach(now + Duration::from_secs(6)).unwrap();

        assert_ne!(replacement, expired);
        assert!(!lease.touch(&expired, now + Duration::from_secs(6)));
        assert!(lease.touch(&replacement, now + Duration::from_secs(7)));
    }

    #[test]
    fn attach_auth_rejects_missing_malformed_and_wrong_credentials() {
        let mut headers = HeaderMap::new();
        assert!(!has_valid_credential(&headers, "secret"));

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Basic secret"),
        );
        assert!(!has_valid_credential(&headers, "secret"));

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer wrong"),
        );
        assert!(!has_valid_credential(&headers, "secret"));

        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        assert!(has_valid_credential(&headers, "secret"));
    }

    #[test]
    fn routine_action_control_items_exclude_raw_arguments() {
        let item = RoutineActionControlItem {
            id: "action-id".to_owned(),
            tool_name: "update_todo".to_owned(),
            risk: "internal_write".to_owned(),
            summary: "Set priority to high".to_owned(),
            status: "pending_decision".to_owned(),
            attempt_count: 0,
            expires_at: "2026-09-25T12:00:00Z".to_owned(),
            created_at: "2026-09-24T12:00:00Z".to_owned(),
        };

        let value = serde_json::to_value(item).unwrap();

        assert_eq!(value["summary"], "Set priority to high");
        assert!(value.get("arguments").is_none());
        assert!(value.get("arguments_json").is_none());
        assert!(value.get("result").is_none());
    }

    #[test]
    fn routine_run_control_items_are_content_free() {
        let item = RoutineRunControlItem {
            id: "run-id".to_owned(),
            routine_id: "routine-id".to_owned(),
            trigger: "manual".to_owned(),
            status: "queued".to_owned(),
            scheduled_for: "2026-09-25T12:00:00Z".to_owned(),
            created_at: "2026-09-25T12:00:00Z".to_owned(),
            terminal_at: None,
            attempt_count: 1,
            next_retry_at: None,
            failure_kind: None,
            model_request_count: 2,
            tool_call_count: 1,
            proposal_count: 1,
            delivery_status: Some("pending".to_owned()),
        };

        let value = serde_json::to_value(item).unwrap();

        assert!(value.get("goal").is_none());
        assert!(value.get("context").is_none());
        assert!(value.get("response").is_none());
        assert!(value.get("arguments").is_none());
        assert!(value.get("result").is_none());
    }

    #[test]
    fn routine_dashboard_control_items_are_content_free() {
        let item = RoutineDashboardControlItem {
            routine_id: "routine-id".to_owned(),
            routine_status: "active".to_owned(),
            health: "healthy".to_owned(),
            next_run_at: Some("2026-09-26T12:00:00Z".to_owned()),
            latest_run_status: Some("delivered".to_owned()),
            recent_run_count: 3,
            recent_delivered_count: 3,
            recent_failed_count: 0,
            pending_action_count: 0,
        };

        let value = serde_json::to_value(item).unwrap();

        assert!(value.get("goal").is_none());
        assert!(value.get("model_output").is_none());
        assert!(value.get("arguments").is_none());
        assert!(value.get("result").is_none());
    }

    #[test]
    fn today_control_items_expose_only_renderable_item_content() {
        let item = TodayControlItem {
            kind: "todo".to_owned(),
            section: "DUE TODAY".to_owned(),
            id: "todo-id".to_owned(),
            status: "high".to_owned(),
            summary: "Finish report".to_owned(),
            when: Some("2026-09-26T12:00:00Z".to_owned()),
        };

        let value = serde_json::to_value(item).unwrap();

        assert_eq!(value["summary"], "Finish report");
        assert!(value.get("notes").is_none());
        assert!(value.get("arguments").is_none());
        assert!(value.get("result").is_none());
    }

    #[test]
    fn today_control_delivery_health_excludes_destination_and_content() {
        let response = TodayControlResponse {
            error: None,
            local_date: "2026-09-27".to_owned(),
            timezone: "UTC".to_owned(),
            delivery_status: "active".to_owned(),
            delivery_summary: "Scheduled Today delivery: active\nSchedule: daily at 08:00 UTC\nNext delivery: 2026-09-28T08:00:00+00:00".to_owned(),
            items: Vec::new(),
        };

        let value = serde_json::to_value(response).unwrap();

        assert_eq!(value["delivery_status"], "active");
        assert!(
            value["delivery_summary"]
                .as_str()
                .unwrap()
                .contains("daily at 08:00 UTC")
        );
        assert!(value.get("delivery_address").is_none());
        assert!(value.get("delivery_transport").is_none());
        assert!(value.get("text_content").is_none());
    }

    #[test]
    fn execute_response_debug_redacts_rendered_content_and_artifacts() {
        let sentinel = "private-response-content";
        let response = ExecuteControlResponse {
            terminal_view: Default::default(),
            mutation_performed: false,
            credential_prompt: None,
            model_choices: Vec::new(),
            ok: true,
            status: "success".to_owned(),
            text: sentinel.to_owned(),
            approvals: vec![ControlApproval {
                id: "approval-id".to_owned(),
                text: sentinel.to_owned(),
            }],
            artifact: Some(ControlArtifact {
                file_name: "export.json".to_owned(),
                media_type: "application/json".to_owned(),
                size_bytes: sentinel.len(),
                data_base64: sentinel.to_owned(),
            }),
            message_id: None,
        };

        let debug = format!(
            "{response:?} {:?} {:?}",
            response.approvals[0], response.artifact
        );

        assert!(!debug.contains(sentinel));
        assert!(debug.contains("approval-id"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn a_watched_turn_streams_its_events_and_ends_with_the_command() {
        let (_directory, services, user, _reminders) = test_services().await;
        let (shutdown_request_tx, _shutdown_request_rx) = tokio::sync::mpsc::channel(1);
        let (server, client) = LocalControlServer::bind(
            services.clone(),
            user.clone(),
            "127.0.0.1:0".parse().unwrap(),
            "http://127.0.0.1:3000".into(),
            shutdown_request_tx,
        )
        .await
        .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let server_task = tokio::spawn(server.run(async move {
            let _ = stop_rx.await;
        }));
        client.attach().await.unwrap();
        let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();

        let watcher = client.watch_turn("turn-1", sender).await.unwrap();
        assert!(services.turn_events().is_watched(user.id, "turn-1"));
        services
            .turn_events()
            .publish(user.id, "turn-1", TurnEvent::Thinking);
        services
            .turn_events()
            .publish(user.id, "turn-1", TurnEvent::Text { text: "Hi".into() });
        assert_eq!(received.recv().await, Some(TurnEvent::Thinking));
        assert_eq!(
            received.recv().await,
            Some(TurnEvent::Text { text: "Hi".into() })
        );

        // Any command sent with the watched operation id closes the stream when it finishes.
        client
            .execute_with_operation_id("/approval".to_owned(), "turn-1".to_owned())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), watcher)
            .await
            .expect("the stream should end with the command")
            .unwrap();
        assert_eq!(received.recv().await, None);
        assert!(!services.turn_events().is_watched(user.id, "turn-1"));

        let _ = stop_tx.send(());
        server_task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn local_today_endpoint_exposes_health_and_rechecks_reminder_mutations() {
        let (_directory, services, user, reminders) = test_services().await;
        let (shutdown_request_tx, _shutdown_request_rx) = tokio::sync::mpsc::channel(1);
        let (server, client) = LocalControlServer::bind(
            services.clone(),
            user.clone(),
            "127.0.0.1:0".parse().unwrap(),
            "http://127.0.0.1:3000".into(),
            shutdown_request_tx,
        )
        .await
        .unwrap();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let server_task = tokio::spawn(server.run(async move {
            let _ = stop_rx.await;
        }));
        client.attach().await.unwrap();

        let game_session = client.create_game_session().await.unwrap();
        assert_eq!(game_session.api_url, "http://127.0.0.1:3000");
        assert!(game_session.credential.starts_with("amx_game_v1."));
        assert!(!format!("{game_session:?}").contains(&game_session.credential));
        assert!(
            services
                .authenticate_game_session(&game_session.credential, Instant::now())
                .await
                .unwrap()
                .is_some()
        );
        client
            .refresh_game_session(&game_session.session_id)
            .await
            .unwrap();
        client
            .revoke_game_session(&game_session.session_id)
            .await
            .unwrap();
        assert!(
            services
                .authenticate_game_session(&game_session.credential, Instant::now())
                .await
                .unwrap()
                .is_none()
        );

        let initial = client.today().await.unwrap();
        assert_eq!(initial.delivery_status, "off");
        assert_eq!(initial.delivery_summary, "Scheduled Today delivery: off");

        let invalid = client
            .execute_with_operation_id(
                "/reminder snooze not-a-reminder 1h",
                "retryable-operation".to_owned(),
            )
            .await
            .unwrap();
        assert!(!invalid.ok);
        assert_eq!(invalid.status, "validation");

        let configured = client
            .execute_with_operation_id(
                "/today delivery set daily 08:00",
                "retryable-operation".to_owned(),
            )
            .await
            .unwrap();
        assert!(configured.ok);
        assert_eq!(configured.status, "success");
        let scheduled = client.today().await.unwrap();
        assert_eq!(scheduled.delivery_status, "active");
        assert!(scheduled.delivery_summary.contains("daily at 08:00 UTC"));

        let now = Utc::now();
        let reminder = NewReminder::new(
            user.id,
            DeliveryTarget::new(
                user.principal.transport.clone(),
                user.principal.external_id.clone(),
            ),
            "Call the dentist",
            now + TimeDelta::hours(1),
            now,
            "today-control-reminder",
        )
        .unwrap();
        reminders.insert(&reminder).await.unwrap();

        let with_reminder = client.today().await.unwrap();
        assert!(with_reminder.items.iter().any(|item| {
            item.kind == "reminder"
                && item.id == reminder.id.to_string()
                && item.summary == "Call the dentist"
        }));
        let cancelled = client
            .execute_with_operation_id(
                format!("/reminder cancel {} confirm", reminder.id),
                "cancel-today-reminder".to_owned(),
            )
            .await
            .unwrap();
        assert!(cancelled.ok);
        assert!(
            client
                .today()
                .await
                .unwrap()
                .items
                .iter()
                .all(|item| item.id != reminder.id.to_string())
        );

        let snooze_source = NewReminder::new(
            user.id,
            DeliveryTarget::new(
                user.principal.transport.clone(),
                user.principal.external_id.clone(),
            ),
            "Check the oven",
            now + TimeDelta::minutes(10),
            now,
            "today-control-snooze-source",
        )
        .unwrap();
        reminders.insert(&snooze_source).await.unwrap();
        let snoozed = client
            .execute_with_operation_id(
                format!("/reminder snooze {} 2h", snooze_source.id),
                "snooze-today-reminder".to_owned(),
            )
            .await
            .unwrap();
        assert!(snoozed.ok);
        assert!(snoozed.text.starts_with("Reminder snoozed until "));
        let after_snooze = client.today().await.unwrap();
        assert!(
            after_snooze
                .items
                .iter()
                .all(|item| item.id != snooze_source.id.to_string())
        );
        assert!(after_snooze.items.iter().any(|item| {
            item.kind == "reminder"
                && item.summary == "Check the oven"
                && item.id != snooze_source.id.to_string()
        }));

        client.detach().await.unwrap();
        stop_tx.send(()).unwrap();
        server_task.await.unwrap().unwrap();
    }

    async fn test_services() -> (tempfile::TempDir, ApplicationServices, User, ReminderStore) {
        let directory = tempfile::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let principal = Principal::new(
            Transport::terminal(),
            ExternalId::new("terminal-owner").unwrap(),
        );
        let user = identities
            .bootstrap_admin(&principal, chrono_tz::UTC, Utc::now())
            .await
            .unwrap();
        let catalog = ModelCatalogStore::new(pool.clone());
        catalog
            .initialize(
                Some(&InitialModelSettings {
                    provider_kind: ProviderKind::OpenAiCompatible,
                    base_url: reqwest::Url::parse("http://localhost:11434/v1").unwrap(),
                    api_key_env: None,
                    model: "test-model".to_owned(),
                    context_window: 4096,
                    max_output_tokens: 512,
                    capabilities: ModelCapabilities {
                        structured_output: true,
                        ..ModelCapabilities::default()
                    },
                }),
                Utc::now(),
            )
            .await
            .unwrap();
        let reminders = ReminderStore::new(pool.clone());
        let memories = MemoryStore::new(pool.clone());
        let todos = TodoService::new(TodoStore::new(pool.clone()));
        let delivery_operation_locks = DeliveryOperationLocks::default();
        let automations = crate::automation::service::AutomationService::new(
            crate::automation::store::AutomationStore::new(pool.clone()),
            delivery_operation_locks.clone(),
        );
        let behaviors = crate::behavior::BehaviorStore::new(pool.clone());
        let observability = crate::observability::ObservabilityStore::new(pool.clone());
        let conversations = ConversationService::new(
            ConversationStore::new(pool.clone()),
            memories.clone(),
            behaviors.clone(),
            Assistant::new(ModelGateway::new(catalog.clone())),
            ToolRegistry::from_features(&crate::app_context::AppContext::for_tests(&pool)).unwrap(),
            None,
            false,
        );
        let services = ApplicationServices::new(
            ApiTokenStore::new(pool.clone()),
            conversations,
            ApplicationUserServices::new(
                identities,
                behaviors,
                observability,
                crate::user_data::UserDataStore::new(pool.clone()),
            ),
            catalog,
            ApplicationMemory::new(memories, None),
            ApplicationProductivity::new(
                reminders.clone(),
                delivery_operation_locks,
                todos,
                automations,
                crate::proactive::store::ProactiveStore::new(pool.clone()),
                None,
                crate::terminal::TerminalInboxStore::new(pool.clone()),
                crate::project::store::ProjectStore::new(pool.clone()),
                crate::skill::store::SkillStore::new(pool.clone()),
                crate::calendar::CalendarService::from_connection(
                    sea_orm::SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
                ),
            ),
        );
        (directory, services, user, reminders)
    }
}
