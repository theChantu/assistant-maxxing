pub mod v1;

use std::{future::Future, net::SocketAddr};

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Extension, Request, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, WWW_AUTHENTICATE},
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::Utc;
use serde::Serialize;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    application::ApplicationServices,
    command::{
        CommandClass, CommandContext, CommandOutcome, ParsedInput, catalog::COMMANDS, execute,
        outcome::CommandStatus, parse,
    },
    identity::{ExecutionClaim, User, UserRole},
    transport::{ExternalId, OperationId, SourceEvent, Transport},
};

use self::v1::{
    API_VERSION, Approval, Artifact, Command, CommandsResponse, Error as ErrorBody, ErrorResponse,
    ExecuteRequest, ExecuteResponse, HealthResponse, Identity, MeResponse,
};

const MAX_BODY_BYTES: usize = 64 * 1024;
const DEFAULT_DELIVERY_TRANSPORT: &str = "telegram";

pub struct HttpServer {
    services: ApplicationServices,
    listener: tokio::net::TcpListener,
}

impl HttpServer {
    pub(crate) async fn bind(
        services: ApplicationServices,
        bind_address: SocketAddr,
    ) -> Result<Self, HttpServerError> {
        let listener = tokio::net::TcpListener::bind(bind_address).await?;
        Ok(Self { services, listener })
    }

    pub async fn run<F>(self, shutdown: F) -> Result<(), HttpServerError>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        axum::serve(self.listener, router(self.services))
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(HttpServerError::Serve)
    }
}

#[derive(Debug, Error)]
pub enum HttpServerError {
    #[error("failed to bind HTTP server")]
    Bind(#[from] std::io::Error),

    #[error("HTTP server failed")]
    Serve(#[source] std::io::Error),
}

pub(crate) fn router(services: ApplicationServices) -> Router {
    let protected = Router::new()
        .route("/api/v1/me", get(me))
        .route("/api/v1/commands", get(commands))
        .route("/api/v1/execute", post(execute_command))
        .route_layer(middleware::from_fn_with_state(
            services.clone(),
            authenticate,
        ))
        .layer(middleware::from_fn(no_store));

    Router::new()
        .route("/health/live", get(live))
        .route("/health/ready", get(ready))
        .merge(protected)
        .fallback(not_found)
        .with_state(services)
}

async fn live() -> impl IntoResponse {
    health(StatusCode::OK, "live")
}

async fn ready(State(services): State<ApplicationServices>) -> Response {
    match services.is_ready().await {
        Ok(()) => health(StatusCode::OK, "ready").into_response(),
        Err(_) => ApiError::unavailable("Service is not ready.").into_response(),
    }
}

fn health(status: StatusCode, state: &str) -> (StatusCode, axum::Json<HealthResponse>) {
    (
        status,
        axum::Json(HealthResponse {
            api_version: API_VERSION.to_owned(),
            request_id: request_id(),
            status: state.to_owned(),
        }),
    )
}

async fn me(Extension(user): Extension<User>) -> axum::Json<MeResponse> {
    let role = match user.role {
        UserRole::Admin => "admin",
        UserRole::Member => "member",
    };
    axum::Json(MeResponse {
        api_version: API_VERSION.to_owned(),
        request_id: request_id(),
        identity: Identity {
            id: user.identity_id,
            role: role.to_owned(),
            timezone: user.timezone.name().to_owned(),
        },
    })
}

async fn commands() -> axum::Json<CommandsResponse> {
    axum::Json(CommandsResponse {
        api_version: API_VERSION.to_owned(),
        request_id: request_id(),
        commands: COMMANDS
            .iter()
            .map(|spec| Command {
                name: spec.name.to_owned(),
                usage: spec.usage.to_owned(),
                argument_policy: spec.arguments.as_str().to_owned(),
            })
            .collect(),
    })
}

async fn execute_command(
    State(services): State<ApplicationServices>,
    Extension(user): Extension<User>,
    headers: HeaderMap,
    request: Request<Body>,
) -> Response {
    let request_id = request_id();
    let idempotency_key = match idempotency_key(&headers) {
        Ok(key) => key,
        Err(error) => return error.with_request_id(request_id).into_response(),
    };
    if !is_json(&headers) {
        return ApiError::unsupported_media_type()
            .with_request_id(request_id)
            .into_response();
    }
    let body = match to_bytes(request.into_body(), MAX_BODY_BYTES).await {
        Ok(body) => body,
        Err(_) => {
            return ApiError::body_too_large()
                .with_request_id(request_id)
                .into_response();
        }
    };
    let request: ExecuteRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => {
            return ApiError::malformed_request()
                .with_request_id(request_id)
                .into_response();
        }
    };

    let delivery_transport = request
        .delivery_transport
        .as_deref()
        .unwrap_or(DEFAULT_DELIVERY_TRANSPORT);
    if delivery_transport != DEFAULT_DELIVERY_TRANSPORT {
        return ApiError::invalid_delivery_target()
            .with_request_id(request_id)
            .into_response();
    }
    let delivery_transport = Transport::telegram();
    let delivery_target = match services
        .resolve_delivery_target(&user, &delivery_transport)
        .await
    {
        Ok(Some(target)) => target,
        Ok(None) => {
            return ApiError::invalid_delivery_target()
                .with_request_id(request_id)
                .into_response();
        }
        Err(_) => {
            return ApiError::internal()
                .with_request_id(request_id)
                .into_response();
        }
    };

    let canonical = CanonicalExecuteRequest {
        input: &request.input,
        delivery_transport: delivery_transport.as_str(),
    };
    let canonical = match serde_json::to_vec(&canonical) {
        Ok(canonical) => canonical,
        Err(_) => {
            return ApiError::internal()
                .with_request_id(request_id)
                .into_response();
        }
    };
    let operation_id = match OperationId::new(idempotency_key.clone()) {
        Ok(operation_id) => operation_id,
        Err(_) => {
            return ApiError::invalid_idempotency_key()
                .with_request_id(request_id)
                .into_response();
        }
    };
    let source = SourceEvent::new(
        Transport::new("http").expect("http transport is valid"),
        user.principal.external_id.clone(),
        operation_id,
        &canonical,
    );
    let payload_sha256 = source.payload_sha256().to_owned();
    let command = match parse(&request.input) {
        ParsedInput::Command(command) | ParsedInput::Text(command) => command,
        ParsedInput::UnknownCommand => {
            return ApiError::unknown_command()
                .with_request_id(request_id)
                .into_response();
        }
    };
    let class = command.class();
    match services
        .claim_http_execution(
            &user,
            &idempotency_key,
            &payload_sha256,
            class.as_str(),
            Utc::now(),
        )
        .await
    {
        Ok(ExecutionClaim::Claimed) => {}
        Ok(ExecutionClaim::Replay) if class == CommandClass::Mutation => {
            return ApiError::mutation_replay()
                .with_request_id(request_id)
                .into_response();
        }
        Ok(ExecutionClaim::Replay) => {}
        Ok(ExecutionClaim::Conflict) => {
            return ApiError::idempotency_conflict()
                .with_request_id(request_id)
                .into_response();
        }
        Err(_) => {
            return ApiError::internal()
                .with_request_id(request_id)
                .into_response();
        }
    }

    let now = Utc::now();
    let result = execute(
        &services,
        command,
        CommandContext {
            user: &user,
            origin: crate::conversation::InvocationOrigin {
                source,
                delivery_target,
                timezone: user.timezone,
            },
            approval_method: ExternalId::new("bearer").expect("bearer method is valid"),
            now,
        },
    )
    .await;

    if matches!(
        &result,
        Ok(outcome)
            if class == CommandClass::Mutation
                && outcome.status == CommandStatus::Success
                && !outcome.mutation_performed
    ) {
        let _ = services
            .fail_http_execution(&user, &idempotency_key, Utc::now())
            .await;
        return ApiError::internal()
            .with_request_id(request_id)
            .into_response();
    }

    let receipt_result = match &result {
        Ok(outcome)
            if class == CommandClass::Mutation
                && !outcome.mutation_performed
                && outcome.status.permits_mutation_retry() =>
        {
            services
                .release_http_execution(&user, &idempotency_key)
                .await
        }
        Ok(_) => {
            services
                .complete_http_execution(&user, &idempotency_key, Utc::now())
                .await
        }
        Err(_) => {
            services
                .fail_http_execution(&user, &idempotency_key, Utc::now())
                .await
        }
    };
    if receipt_result.is_err() {
        return ApiError::internal()
            .with_request_id(request_id)
            .into_response();
    }

    match result {
        Ok(outcome) if outcome.status == CommandStatus::Success => {
            axum::Json(outcome_response(request_id, outcome)).into_response()
        }
        Ok(outcome) => ApiError::from_outcome(outcome)
            .with_request_id(request_id)
            .into_response(),
        Err(error) => ApiError::from_command(error)
            .with_request_id(request_id)
            .into_response(),
    }
}

fn outcome_response(request_id: String, outcome: CommandOutcome) -> ExecuteResponse {
    ExecuteResponse {
        api_version: API_VERSION.to_owned(),
        request_id,
        outcome: outcome.display.render(),
        approvals: outcome
            .approvals
            .into_iter()
            .map(|approval| Approval {
                id: approval.id,
                display: approval.display.render(),
            })
            .collect(),
        artifact: outcome.artifact.map(|artifact| Artifact {
            file_name: artifact.file_name,
            media_type: artifact.media_type,
            size_bytes: artifact.bytes.len(),
            data_base64: STANDARD.encode(artifact.bytes),
        }),
    }
}

async fn authenticate(
    State(services): State<ApplicationServices>,
    mut request: Request,
    next: Next,
) -> Response {
    let credential = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|value| !value.is_empty() && !value.bytes().any(|byte| byte.is_ascii_whitespace()));
    let Some(credential) = credential else {
        return ApiError::unauthorized().into_response();
    };
    match services
        .authenticate_api_token(credential, Utc::now())
        .await
    {
        Ok(user) => {
            request.extensions_mut().insert(user);
            next.run(request).await
        }
        Err(_) => ApiError::unauthorized().into_response(),
    }
}

async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn not_found() -> Response {
    ApiError::not_found().into_response()
}

fn idempotency_key(headers: &HeaderMap) -> Result<String, ApiError> {
    let mut values = headers.get_all("idempotency-key").iter();
    let value = values
        .next()
        .filter(|_| values.next().is_none())
        .and_then(|value| value.to_str().ok())
        .filter(|value| {
            !value.is_empty()
                && !value.trim().is_empty()
                && value.len() <= 128
                && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
        })
        .ok_or_else(ApiError::invalid_idempotency_key)?;
    Ok(value.to_owned())
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
}

fn request_id() -> String {
    Uuid::new_v4().to_string()
}

#[derive(Serialize)]
struct CanonicalExecuteRequest<'a> {
    input: &'a str,
    delivery_transport: &'a str,
}

struct ApiError {
    status: StatusCode,
    code: &'static str,
    class: &'static str,
    message: String,
    request_id: String,
    authenticate: bool,
}

impl ApiError {
    fn new(
        status: StatusCode,
        code: &'static str,
        class: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code,
            class,
            message: message.into(),
            request_id: request_id(),
            authenticate: false,
        }
    }

    fn with_request_id(mut self, request_id: String) -> Self {
        self.request_id = request_id;
        self
    }

    fn malformed_request() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "malformed_request",
            "request",
            "The request body is invalid.",
        )
    }

    fn unsupported_media_type() -> Self {
        Self::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            "request",
            "Content-Type must be application/json.",
        )
    }

    fn body_too_large() -> Self {
        Self::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body_too_large",
            "request",
            "The request body exceeds 65536 bytes.",
        )
    }

    fn invalid_idempotency_key() -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "invalid_idempotency_key",
            "request",
            "Idempotency-Key must be 1-128 printable ASCII characters.",
        )
    }

    fn unknown_command() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unknown_command",
            "request",
            "The command is unknown or has invalid arguments.",
        )
    }

    fn invalid_delivery_target() -> Self {
        Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_delivery_target",
            "request",
            "The delivery transport is unsupported or is not linked to this identity.",
        )
    }

    fn unauthorized() -> Self {
        let mut error = Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "authentication",
            "Authentication failed.",
        );
        error.authenticate = true;
        error
    }

    fn mutation_replay() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "mutation_replay",
            "conflict",
            "This mutation key was already consumed and cannot be retried.",
        )
    }

    fn idempotency_conflict() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "idempotency_conflict",
            "conflict",
            "Idempotency-Key was already used for a different request.",
        )
    }

    fn unavailable(message: &'static str) -> Self {
        Self::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "dependency",
            message,
        )
    }

    fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "internal",
            "Something went wrong. Please try again.",
        )
    }

    fn not_found() -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "request",
            "The requested endpoint was not found.",
        )
    }

    fn from_command(error: crate::command::outcome::CommandError) -> Self {
        use crate::command::outcome::CommandErrorCode;

        match error.code() {
            CommandErrorCode::InputTooLarge => Self::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "input_too_large",
                "validation",
                error.safe_message(),
            ),
            CommandErrorCode::Forbidden => Self::new(
                StatusCode::FORBIDDEN,
                "forbidden",
                "authorization",
                error.safe_message(),
            ),
            CommandErrorCode::NotFound => Self::new(
                StatusCode::NOT_FOUND,
                "not_found",
                "request",
                error.safe_message(),
            ),
            CommandErrorCode::Conflict => Self::new(
                StatusCode::CONFLICT,
                "conflict",
                "conflict",
                error.safe_message(),
            ),
            CommandErrorCode::Unavailable => Self::unavailable(error.safe_message()),
            CommandErrorCode::Internal => Self::internal(),
        }
    }

    fn from_outcome(outcome: CommandOutcome) -> Self {
        let message = outcome.display.render();
        match outcome.status {
            CommandStatus::Validation => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
                "validation",
                message,
            ),
            CommandStatus::Forbidden => {
                Self::new(StatusCode::FORBIDDEN, "forbidden", "authorization", message)
            }
            CommandStatus::NotFound => {
                Self::new(StatusCode::NOT_FOUND, "not_found", "request", message)
            }
            CommandStatus::Conflict => {
                Self::new(StatusCode::CONFLICT, "conflict", "conflict", message)
            }
            CommandStatus::InputTooLarge => Self::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "input_too_large",
                "validation",
                message,
            ),
            CommandStatus::Success => Self::internal(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = (
            self.status,
            axum::Json(ErrorResponse {
                api_version: API_VERSION.to_owned(),
                request_id: self.request_id,
                error: ErrorBody {
                    code: self.code.to_owned(),
                    class: self.class.to_owned(),
                    message: self.message,
                },
            }),
        )
            .into_response();
        if self.authenticate {
            response
                .headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode, header},
        response::IntoResponse,
    };
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use chrono::Utc;
    use serde_json::{Value, json};
    use sqlx::sqlite::SqliteConnectOptions;
    use tower::ServiceExt;
    use wiremock::{
        Mock, MockServer, Request as MockRequest, Respond, ResponseTemplate,
        matchers::{method, path},
    };

    use crate::{
        api_token::ApiTokenStore,
        application::ApplicationServices,
        assistant::Assistant,
        command::{
            CommandContext, ParsedInput, execute,
            outcome::{CommandOutcome, NeutralArtifact, PlainDisplay, PresentedApproval},
            parse,
        },
        config::InitialModelSettings,
        conversation::{InvocationOrigin, service::ConversationService, store::ConversationStore},
        identity::{IdentityStore, User},
        model::{
            ModelCapabilities, ProviderKind, catalog::ModelCatalogStore, gateway::ModelGateway,
        },
        reminder::{ReminderOperationLocks, store::ReminderStore},
        storage::connect_with_options,
        tools::ToolRegistry,
        transport::{DeliveryTarget, ExternalId, OperationId, Principal, SourceEvent, Transport},
    };

    use super::{ApiError, outcome_response, router};
    use crate::http::v1::{Artifact, ErrorResponse, ExecuteResponse};

    #[tokio::test]
    async fn health_endpoints_are_public_and_cors_free() {
        let fixture = fixture(true).await;

        for path in ["/health/live", "/health/ready"] {
            let response = fixture
                .router()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(
                response
                    .headers()
                    .get("access-control-allow-origin")
                    .is_none()
            );
            let body = json_body(response).await;
            assert_eq!(body["api_version"], "v1");
            assert!(body["request_id"].as_str().is_some());
        }
    }

    #[tokio::test]
    async fn bearer_failures_are_generic_and_challenged() {
        let fixture = fixture(true).await;
        let headers = [None, Some("Basic abc"), Some("Bearer malformed")];
        let mut messages = Vec::new();

        for authorization in headers {
            let mut builder = Request::get("/api/v1/me");
            if let Some(value) = authorization {
                builder = builder.header(header::AUTHORIZATION, value);
            }
            let response = fixture
                .router()
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
            assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
            let error: ErrorResponse = json_from_response(response).await;
            assert_eq!(error.error.code, "unauthorized");
            messages.push(error.error.message);
        }
        assert!(messages.windows(2).all(|pair| pair[0] == pair[1]));
    }

    #[tokio::test]
    async fn revoked_expired_disabled_and_malformed_tokens_are_indistinguishable() {
        let mut responses = Vec::new();

        let revoked = fixture(true).await;
        sqlx::query("UPDATE api_tokens SET revoked_at_unix = created_at_unix")
            .execute(&revoked.pool)
            .await
            .unwrap();
        responses.push(auth_failure(&revoked).await);

        let expired = fixture(true).await;
        sqlx::query("UPDATE api_tokens SET created_at_unix = 1, expires_at_unix = 2 WHERE id = ?")
            .bind(&expired.token_id)
            .execute(&expired.pool)
            .await
            .unwrap();
        responses.push(auth_failure(&expired).await);

        let disabled = fixture(true).await;
        sqlx::query("UPDATE users SET status = 'disabled' WHERE id = ?")
            .bind(disabled.user_id)
            .execute(&disabled.pool)
            .await
            .unwrap();
        responses.push(auth_failure(&disabled).await);

        let malformed = fixture(true).await;
        let response = malformed
            .router()
            .oneshot(
                Request::get("/api/v1/me")
                    .header(header::AUTHORIZATION, "Bearer malformed")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let challenge = response.headers()[header::WWW_AUTHENTICATE].clone();
        let error: ErrorResponse = json_from_response(response).await;
        responses.push((status, challenge, error.error));

        assert!(responses.iter().all(|response| response == &responses[0]));
    }

    #[tokio::test]
    async fn me_and_catalog_are_safe_and_not_cacheable() {
        let fixture = fixture(true).await;
        let response = fixture
            .router()
            .oneshot(fixture.get("/api/v1/me"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = json_body(response).await;
        assert_eq!(body["identity"]["role"], "admin");
        assert_eq!(body["identity"]["timezone"], "UTC");
        let serialized = body.to_string();
        assert!(!serialized.contains("telegram-secret-address"));
        assert!(!serialized.contains(&fixture.token));

        let response = fixture
            .router()
            .oneshot(fixture.get("/api/v1/commands"))
            .await
            .unwrap();
        let body = json_body(response).await;
        let commands = body["commands"].as_array().unwrap();
        assert!(commands.iter().any(|command| {
            command["name"] == "history_export"
                && command["usage"] == "/history_export [conversation-id|all]"
                && command["argument_policy"] == "at_most_1"
        }));
    }

    #[tokio::test]
    async fn text_turns_replay_and_reject_changed_payloads() {
        let fixture = fixture(true).await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "model-request",
                "model": "test-model",
                "choices": [{"finish_reason": "stop", "message": {"content": "Hello back"}}]
            })))
            .expect(1)
            .mount(&fixture.model_server)
            .await;

        let first = fixture.execute("turn-key", json!({"input": "hello"})).await;
        assert_eq!(first.status(), StatusCode::OK);
        let first: ExecuteResponse = json_from_response(first).await;
        assert_eq!(first.outcome, "Hello back");

        let replay = fixture.execute("turn-key", json!({"input": "hello"})).await;
        assert_eq!(replay.status(), StatusCode::OK);
        let replay: ExecuteResponse = json_from_response(replay).await;
        assert_eq!(replay.outcome, "Hello back");

        let conflict = fixture
            .execute("turn-key", json!({"input": "different"}))
            .await;
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        let conflict: ErrorResponse = json_from_response(conflict).await;
        assert_eq!(conflict.error.code, "idempotency_conflict");
    }

    #[tokio::test]
    async fn reads_rerun_but_mutations_are_consumed_at_most_once() {
        let fixture = fixture(true).await;

        for _ in 0..2 {
            let read = fixture
                .execute("read-key", json!({"input": "/timezone"}))
                .await;
            assert_eq!(read.status(), StatusCode::OK);
        }

        let first = fixture
            .execute("mutation-key", json!({"input": "/timezone Europe/London"}))
            .await;
        assert_eq!(first.status(), StatusCode::OK);

        let replay = fixture
            .execute("mutation-key", json!({"input": "/timezone Europe/London"}))
            .await;
        assert_eq!(replay.status(), StatusCode::CONFLICT);
        let replay: ErrorResponse = json_from_response(replay).await;
        assert_eq!(replay.error.code, "mutation_replay");

        let conflict = fixture
            .execute(
                "mutation-key",
                json!({"input": "/timezone America/New_York"}),
            )
            .await;
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        let conflict: ErrorResponse = json_from_response(conflict).await;
        assert_eq!(conflict.error.code, "idempotency_conflict");
    }

    #[tokio::test]
    async fn rejects_unowned_and_unsupported_delivery_transports() {
        let unlinked = fixture(false).await;
        let response = unlinked
            .execute("delivery", json!({"input": "/timezone"}))
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let error: ErrorResponse = json_from_response(response).await;
        assert_eq!(error.error.code, "invalid_delivery_target");

        let linked = fixture(true).await;
        let response = linked
            .execute(
                "delivery",
                json!({"input": "/timezone", "delivery_transport": "email"}),
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let error: ErrorResponse = json_from_response(response).await;
        assert_eq!(error.error.code, "invalid_delivery_target");
    }

    #[tokio::test]
    async fn maps_body_content_type_idempotency_and_command_errors() {
        let fixture = fixture(true).await;
        let cases = [
            (
                fixture.raw_execute(None, Some("key"), br#"{"input":"x"}"#.to_vec()),
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type",
            ),
            (
                fixture.raw_execute(Some("application/json"), Some("key"), b"{".to_vec()),
                StatusCode::BAD_REQUEST,
                "malformed_request",
            ),
            (
                fixture.raw_execute(
                    Some("application/json"),
                    Some("key"),
                    br#"{"input":"x","user":"other"}"#.to_vec(),
                ),
                StatusCode::BAD_REQUEST,
                "malformed_request",
            ),
            (
                fixture.raw_execute(Some("application/json"), None, br#"{"input":"x"}"#.to_vec()),
                StatusCode::BAD_REQUEST,
                "invalid_idempotency_key",
            ),
            (
                fixture.raw_execute(
                    Some("application/json"),
                    Some("key"),
                    br#"{"input":"/not_a_command"}"#.to_vec(),
                ),
                StatusCode::UNPROCESSABLE_ENTITY,
                "unknown_command",
            ),
            (
                fixture.raw_execute(Some("application/json"), Some("key"), vec![b' '; 65_537]),
                StatusCode::PAYLOAD_TOO_LARGE,
                "body_too_large",
            ),
        ];

        for (request, status, code) in cases {
            let response = fixture.router().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status);
            let error: ErrorResponse = json_from_response(response).await;
            assert_eq!(error.error.code, code);
            assert!(!error.error.message.contains("telegram-secret-address"));
            assert!(!error.error.message.contains(&fixture.token));
        }
    }

    #[tokio::test]
    async fn serializes_artifacts_as_metadata_and_base64() {
        let fixture = fixture(true).await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "stored"}}]
            })))
            .expect(1)
            .mount(&fixture.model_server)
            .await;
        assert_eq!(
            fixture
                .execute("artifact-turn", json!({"input": "remember this"}))
                .await
                .status(),
            StatusCode::OK
        );

        let response = fixture
            .execute("artifact-read", json!({"input": "/history_export"}))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let response: ExecuteResponse = json_from_response(response).await;
        let artifact = response.artifact.unwrap();
        assert_eq!(artifact.file_name, "conversation-history.json");
        assert_eq!(artifact.media_type, "application/json");
        let decoded = STANDARD.decode(&artifact.data_base64).unwrap();
        assert_eq!(decoded.len(), artifact.size_bytes);
        assert!(serde_json::from_slice::<Value>(&decoded).is_ok());
    }

    #[tokio::test]
    async fn dependency_errors_are_stable_and_do_not_expose_provider_bodies() {
        let fixture = fixture(true).await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(500).set_body_string("provider-secret-body"))
            .expect(1)
            .mount(&fixture.model_server)
            .await;

        let response = fixture
            .execute("failed-turn", json!({"input": "hello"}))
            .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let serialized =
            serde_json::to_string(&json_from_response::<ErrorResponse>(response).await).unwrap();
        assert!(serialized.contains("\"code\":\"unavailable\""));
        assert!(!serialized.contains("provider-secret-body"));
        assert!(!serialized.contains(&fixture.token));
    }

    #[tokio::test]
    async fn maps_semantic_command_outcomes_to_http_statuses_and_releases_safe_mutations() {
        let fixture = fixture(true).await;
        let cases = [
            (
                "validation-key",
                "/timezone invalid-zone",
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation",
            ),
            (
                "not-found-key",
                "/api_token_revoke 550e8400-e29b-41d4-a716-446655440000 confirm",
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                "conflict-key",
                "/model_disable default",
                StatusCode::CONFLICT,
                "conflict",
            ),
        ];
        for (key, input, status, code) in cases {
            let response = fixture.execute(key, json!({"input": input})).await;
            assert_eq!(response.status(), status, "{input}");
            let error: ErrorResponse = json_from_response(response).await;
            assert_eq!(error.error.code, code);

            let changed = fixture
                .execute(key, json!({"input": "/timezone Europe/London"}))
                .await;
            assert_eq!(changed.status(), StatusCode::OK, "safe receipt for {input}");
        }

        sqlx::query("UPDATE users SET role = 'member' WHERE id = ?")
            .bind(fixture.user_id)
            .execute(&fixture.pool)
            .await
            .unwrap();
        let forbidden = fixture
            .execute("forbidden-key", json!({"input": "/invite"}))
            .await;
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        let error: ErrorResponse = json_from_response(forbidden).await;
        assert_eq!(error.error.code, "forbidden");
    }

    #[tokio::test]
    async fn maps_oversized_turn_input_to_payload_too_large() {
        let fixture = fixture(true).await;
        let blank = fixture
            .execute("blank-turn", json!({"input": "  \n"}))
            .await;
        assert_eq!(blank.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let error: ErrorResponse = json_from_response(blank).await;
        assert_eq!(error.error.code, "validation");

        let response = fixture
            .execute("large-turn", json!({"input": "x".repeat(20_000)}))
            .await;
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let error: ErrorResponse = json_from_response(response).await;
        assert_eq!(error.error.code, "input_too_large");
    }

    #[tokio::test]
    async fn reserves_keys_across_classes_and_serializes_concurrent_mutations() {
        let fixture = fixture(true).await;
        assert_eq!(
            fixture
                .execute("cross-class", json!({"input": "/timezone"}))
                .await
                .status(),
            StatusCode::OK
        );
        let cross_class = fixture
            .execute("cross-class", json!({"input": "/timezone Europe/London"}))
            .await;
        assert_eq!(cross_class.status(), StatusCode::CONFLICT);
        let error: ErrorResponse = json_from_response(cross_class).await;
        assert_eq!(error.error.code, "idempotency_conflict");

        let first = fixture.router().oneshot(fixture.raw_execute(
            Some("application/json"),
            Some("concurrent-mutation"),
            serde_json::to_vec(&json!({"input": "/timezone America/New_York"})).unwrap(),
        ));
        let second = fixture.router().oneshot(fixture.raw_execute(
            Some("application/json"),
            Some("concurrent-mutation"),
            serde_json::to_vec(&json!({"input": "/timezone America/New_York"})).unwrap(),
        ));
        let (first, second) = tokio::join!(first, second);
        let statuses = [first.unwrap().status(), second.unwrap().status()];
        assert_eq!(
            statuses
                .iter()
                .filter(|status| **status == StatusCode::OK)
                .count(),
            1
        );
        assert_eq!(
            statuses
                .iter()
                .filter(|status| **status == StatusCode::CONFLICT)
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn approvals_cross_transports_without_redirecting_reminders() {
        let fixture = fixture(true).await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(CrossTransportReminderResponder::default())
            .expect(4)
            .mount(&fixture.model_server)
            .await;

        let created_by_http = fixture
            .execute(
                "http-reminder",
                json!({"input": "Remind me about the HTTP request"}),
            )
            .await;
        assert_eq!(created_by_http.status(), StatusCode::OK);
        let created_by_http: ExecuteResponse = json_from_response(created_by_http).await;
        let http_approval_id = &created_by_http.approvals[0].id;

        let telegram_decision = fixture
            .telegram_execute(&format!("/approve {http_approval_id}"), "telegram-decision")
            .await;
        assert_eq!(
            telegram_decision.display.render(),
            "Action approved.\n\nReminder scheduled."
        );

        let created_by_telegram = fixture
            .telegram_execute("Remind me about the Telegram request", "telegram-reminder")
            .await;
        let telegram_approval_id = &created_by_telegram.approvals[0].id;

        let http_decision = fixture
            .execute(
                "http-decision",
                json!({"input": format!("/approve {telegram_approval_id}")}),
            )
            .await;
        assert_eq!(http_decision.status(), StatusCode::OK);

        let reminders = sqlx::query!(
            r#"
            SELECT delivery_transport, delivery_address
            FROM reminders
            WHERE user_id = ?
            ORDER BY created_at_unix, id
            "#,
            fixture.user_id,
        )
        .fetch_all(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(reminders.len(), 2);
        assert!(reminders.iter().all(|reminder| {
            reminder.delivery_transport == "telegram"
                && reminder.delivery_address == "telegram-secret-address"
        }));

        let decisions = sqlx::query_scalar!(
            r#"
            SELECT decision_transport
            FROM approval_decisions
            WHERE user_id = ?
            ORDER BY decided_at_unix, approval_id
            "#,
            fixture.user_id,
        )
        .fetch_all(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(decisions.len(), 2);
        assert!(decisions.iter().any(|transport| transport == "telegram"));
        assert!(decisions.iter().any(|transport| transport == "http"));
    }

    #[tokio::test]
    async fn rejects_duplicate_idempotency_headers_and_wrong_execute_methods() {
        let fixture = fixture(true).await;
        let mut duplicate = fixture.raw_execute(
            Some("application/json"),
            Some("first"),
            br#"{"input":"/timezone"}"#.to_vec(),
        );
        duplicate
            .headers_mut()
            .append("idempotency-key", "second".parse().unwrap());
        let response = fixture.router().oneshot(duplicate).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error: ErrorResponse = json_from_response(response).await;
        assert_eq!(error.error.code, "invalid_idempotency_key");

        let whitespace = fixture.raw_execute(
            Some("application/json"),
            Some(" "),
            br#"{"input":"/timezone"}"#.to_vec(),
        );
        let response = fixture.router().oneshot(whitespace).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error: ErrorResponse = json_from_response(response).await;
        assert_eq!(error.error.code, "invalid_idempotency_key");

        let response = fixture
            .router()
            .oneshot(
                Request::put("/api/v1/execute")
                    .header(header::AUTHORIZATION, format!("Bearer {}", fixture.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[test]
    fn converts_approvals_and_redacts_http_debug_output() {
        let response = outcome_response(
            "request-1".into(),
            CommandOutcome {
                display: PlainDisplay::one("secret outcome"),
                approvals: vec![PresentedApproval {
                    id: "approval-1".into(),
                    display: PlainDisplay::one("approve private action"),
                }],
                artifact: Some(NeutralArtifact {
                    file_name: "private.bin".into(),
                    media_type: "application/octet-stream".into(),
                    bytes: b"secret artifact bytes".to_vec(),
                }),
                ..CommandOutcome::default()
            },
        );
        assert_eq!(response.approvals[0].id, "approval-1");
        assert_eq!(response.approvals[0].display, "approve private action");
        let debug = format!("{response:?}");
        assert!(!debug.contains("secret outcome"));
        assert!(!debug.contains("approve private action"));
        assert!(!debug.contains("secret artifact bytes"));
        assert!(!debug.contains(&response.artifact.unwrap().data_base64));

        let artifact = Artifact {
            file_name: "x".into(),
            media_type: "application/octet-stream".into(),
            size_bytes: 6,
            data_base64: "c2VjcmV0".into(),
        };
        assert!(!format!("{artifact:?}").contains("c2VjcmV0"));
    }

    #[test]
    fn internal_errors_have_stable_safe_contracts() {
        let response = ApiError::internal().into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    struct Fixture {
        _directory: tempfile::TempDir,
        services: ApplicationServices,
        token: String,
        token_id: String,
        user_id: i64,
        telegram_user: User,
        pool: sqlx::SqlitePool,
        model_server: MockServer,
    }

    impl Fixture {
        fn router(&self) -> axum::Router {
            router(self.services.clone())
        }

        fn get(&self, path: &str) -> Request<Body> {
            Request::get(path)
                .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
                .body(Body::empty())
                .unwrap()
        }

        async fn execute(&self, key: &str, body: Value) -> axum::response::Response {
            self.router()
                .oneshot(self.raw_execute(
                    Some("application/json"),
                    Some(key),
                    serde_json::to_vec(&body).unwrap(),
                ))
                .await
                .unwrap()
        }

        async fn telegram_execute(&self, input: &str, operation_id: &str) -> CommandOutcome {
            let command = match parse(input) {
                ParsedInput::Command(command) | ParsedInput::Text(command) => command,
                ParsedInput::UnknownCommand => panic!("test input must be a known command"),
            };
            let transport = Transport::telegram();
            let address = self.telegram_user.principal.external_id.clone();
            execute(
                &self.services,
                command,
                CommandContext {
                    user: &self.telegram_user,
                    origin: InvocationOrigin {
                        source: SourceEvent::new(
                            transport.clone(),
                            address.clone(),
                            OperationId::new(operation_id).unwrap(),
                            input.as_bytes(),
                        ),
                        delivery_target: DeliveryTarget::new(transport, address),
                        timezone: self.telegram_user.timezone,
                    },
                    approval_method: ExternalId::new("command").unwrap(),
                    now: Utc::now(),
                },
            )
            .await
            .unwrap()
        }

        fn raw_execute(
            &self,
            content_type: Option<&str>,
            idempotency_key: Option<&str>,
            body: Vec<u8>,
        ) -> Request<Body> {
            let mut builder = Request::post("/api/v1/execute")
                .header(header::AUTHORIZATION, format!("Bearer {}", self.token));
            if let Some(content_type) = content_type {
                builder = builder.header(header::CONTENT_TYPE, content_type);
            }
            if let Some(idempotency_key) = idempotency_key {
                builder = builder.header("idempotency-key", idempotency_key);
            }
            builder.body(Body::from(body)).unwrap()
        }
    }

    async fn fixture(linked_telegram: bool) -> Fixture {
        let model_server = MockServer::start().await;
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let identities = IdentityStore::new(pool.clone());
        let principal = if linked_telegram {
            Principal::new(
                Transport::telegram(),
                ExternalId::new("telegram-secret-address").unwrap(),
            )
        } else {
            Principal::new(
                Transport::new("test").unwrap(),
                ExternalId::new("unlinked-user").unwrap(),
            )
        };
        let user = identities
            .bootstrap_admin(&principal, chrono_tz::UTC, Utc::now())
            .await
            .unwrap();
        let api_tokens = ApiTokenStore::new(pool.clone());
        let created = api_tokens
            .create(user.id, "HTTP test", Utc::now())
            .await
            .unwrap();
        let token = created.token.expose().to_owned();
        let token_id = created.metadata.id.to_string();
        let catalog = ModelCatalogStore::new(pool.clone());
        catalog
            .initialize(
                Some(&InitialModelSettings {
                    provider_kind: ProviderKind::OpenAiCompatible,
                    base_url: format!("{}/v1", model_server.uri()).parse().unwrap(),
                    api_key_env: None,
                    model: "test-model".into(),
                    context_window: 4_096,
                    max_output_tokens: 512,
                    capabilities: ModelCapabilities {
                        tools: true,
                        ..ModelCapabilities::default()
                    },
                }),
                Utc::now(),
            )
            .await
            .unwrap();
        let reminders = ReminderStore::new(pool.clone());
        let fixture_pool = pool.clone();
        let conversations = ConversationService::new(
            ConversationStore::new(pool),
            Assistant::new(ModelGateway::new(catalog.clone())),
            ToolRegistry::with_reminders(reminders.clone()).unwrap(),
        );
        let services = ApplicationServices::new(
            api_tokens,
            conversations,
            identities,
            catalog,
            reminders,
            ReminderOperationLocks::default(),
        );

        Fixture {
            _directory: directory,
            services,
            token,
            token_id,
            user_id: user.id.as_i64(),
            telegram_user: user,
            pool: fixture_pool,
            model_server,
        }
    }

    #[derive(Default)]
    struct CrossTransportReminderResponder {
        calls: AtomicUsize,
    }

    impl Respond for CrossTransportReminderResponder {
        fn respond(&self, _request: &MockRequest) -> ResponseTemplate {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call.is_multiple_of(2) {
                let sequence = call / 2 + 1;
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {"tool_calls": [{
                            "id": format!("schedule-{sequence}"),
                            "type": "function",
                            "function": {
                                "name": "schedule_reminder",
                                "arguments": format!(
                                    "{{\"content\":\"Cross transport {sequence}\",\"due_at_local\":\"2099-08-17T09:00:00\",\"timezone\":\"UTC\"}}"
                                )
                            }
                        }]}
                    }]
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"content": "Reminder scheduled."}
                    }]
                }))
            }
        }
    }

    async fn auth_failure(
        fixture: &Fixture,
    ) -> (StatusCode, axum::http::HeaderValue, crate::http::v1::Error) {
        let response = fixture
            .router()
            .oneshot(fixture.get("/api/v1/me"))
            .await
            .unwrap();
        let status = response.status();
        let challenge = response.headers()[header::WWW_AUTHENTICATE].clone();
        let error: ErrorResponse = json_from_response(response).await;
        (status, challenge, error.error)
    }

    async fn json_body(response: axum::response::Response) -> Value {
        json_from_response(response).await
    }

    async fn json_from_response<T: serde::de::DeserializeOwned>(
        response: axum::response::Response,
    ) -> T {
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}
