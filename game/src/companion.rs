use std::{
    env,
    io::Read,
    sync::{Mutex, mpsc},
    thread,
    time::Duration,
};

use bevy::prelude::Resource;
use reqwest::{StatusCode, Url, blocking::Client};
use serde::{Deserialize, Serialize};

const DEFAULT_API_URL: &str = "http://127.0.0.1:3000";
const MAX_RESPONSE_BYTES: u64 = 16 * 1024;
const MAX_REASON_CHARS: usize = 180;
pub(crate) const MAX_ATTEMPTS_PER_REFLECTION: u8 = 2;

#[derive(Clone)]
struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

#[derive(Clone)]
struct CompanionConfig {
    endpoint: Url,
    token: Secret,
}

impl std::fmt::Debug for CompanionConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompanionConfig")
            .field("endpoint", &self.endpoint)
            .field("token", &self.token)
            .finish()
    }
}

impl CompanionConfig {
    fn from_environment() -> Option<Self> {
        let token = env::var("ASSISTANT_API_TOKEN").ok()?;
        Self::from_values(
            &env::var("ASSISTANT_API_URL").unwrap_or_else(|_| DEFAULT_API_URL.to_owned()),
            token,
        )
    }

    fn from_values(api_url: &str, token: String) -> Option<Self> {
        if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return None;
        }
        let mut base = Url::parse(api_url).ok()?;
        if !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return None;
        }
        let host = base.host_str()?;
        let loopback = host.eq_ignore_ascii_case("localhost")
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        if base.scheme() != "https" && !(base.scheme() == "http" && loopback) {
            return None;
        }
        let endpoint_path = format!(
            "{}/api/v1/game/reflection-advice",
            base.path().trim_end_matches('/')
        );
        base.set_path(&endpoint_path);
        Some(Self {
            endpoint: base,
            token: Secret(token),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompanionIntent {
    Advise,
    Delegate,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompanionChoice {
    HideBehindHobby,
    AdmitNeed,
}

#[derive(Clone, Serialize)]
pub(crate) struct CompanionRequest {
    pub(crate) boss: &'static str,
    pub(crate) floor_number: u32,
    pub(crate) avoidance: u8,
    pub(crate) vulnerability: u8,
    pub(crate) avoidance_label: &'static str,
    pub(crate) vulnerability_label: &'static str,
}

impl std::fmt::Debug for CompanionRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompanionRequest")
            .field("boss", &self.boss)
            .field("floor_number", &self.floor_number)
            .field("avoidance", &self.avoidance)
            .field("vulnerability", &self.vulnerability)
            .field("choice_labels", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CompanionAdvice {
    pub(crate) choice: CompanionChoice,
    pub(crate) reason: String,
}

impl std::fmt::Debug for CompanionAdvice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CompanionAdvice")
            .field("choice", &self.choice)
            .field("reason", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompanionDisplay {
    Idle,
    Waiting(CompanionIntent),
    Advice(CompanionAdvice),
    Applied(CompanionAdvice),
    Failed(&'static str),
}

struct WorkerResult {
    nonce: u64,
    intent: CompanionIntent,
    result: Result<CompanionAdvice, CompanionClientError>,
}

#[derive(Resource)]
pub(crate) struct CompanionRuntime {
    pub(crate) enabled: bool,
    config: Option<CompanionConfig>,
    display: CompanionDisplay,
    receiver: Option<Mutex<mpsc::Receiver<WorkerResult>>>,
    next_nonce: u64,
    active_nonce: Option<u64>,
    reflection_key: Option<(u64, u32)>,
    attempts: u8,
}

impl CompanionRuntime {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            config: CompanionConfig::from_environment(),
            display: CompanionDisplay::Idle,
            receiver: None,
            next_nonce: 1,
            active_nonce: None,
            reflection_key: None,
            attempts: 0,
        }
    }

    pub(crate) const fn configured(&self) -> bool {
        self.config.is_some()
    }

    pub(crate) const fn display(&self) -> &CompanionDisplay {
        &self.display
    }

    pub(crate) fn begin(
        &mut self,
        reflection_key: (u64, u32),
        intent: CompanionIntent,
        request: CompanionRequest,
    ) -> bool {
        if !self.enabled
            || self.receiver.is_some()
            || matches!(self.display, CompanionDisplay::Waiting(_))
        {
            return false;
        }
        if self.reflection_key != Some(reflection_key) {
            self.reflection_key = Some(reflection_key);
            self.attempts = 0;
            self.display = CompanionDisplay::Idle;
        }
        if self.attempts >= MAX_ATTEMPTS_PER_REFLECTION {
            self.display =
                CompanionDisplay::Failed("THE ASSISTANT HAS USED ALL AVAILABLE THOUGHTS.");
            return false;
        }
        let Some(config) = self.config.clone() else {
            self.display = CompanionDisplay::Failed("THE ASSISTANT IS NOT CONFIGURED.");
            return false;
        };
        self.attempts += 1;
        let nonce = self.next_nonce;
        self.next_nonce = self.next_nonce.saturating_add(1);
        let (sender, receiver) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let result = perform_request(&config, &request);
            let _ = sender.send(WorkerResult {
                nonce,
                intent,
                result,
            });
        });
        self.receiver = Some(Mutex::new(receiver));
        self.active_nonce = Some(nonce);
        self.display = CompanionDisplay::Waiting(intent);
        true
    }

    pub(crate) fn poll(&mut self) -> Option<(CompanionIntent, Result<CompanionAdvice, ()>)> {
        let received = {
            let receiver = self.receiver.as_ref()?;
            let receiver = receiver.lock().ok()?;
            receiver.try_recv()
        };
        let received = match received {
            Ok(received) => received,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.receiver = None;
                self.active_nonce = None;
                self.display = CompanionDisplay::Failed("THE ASSISTANT FAILED TO HAVE A THOUGHT.");
                return Some((CompanionIntent::Advise, Err(())));
            }
        };
        self.receiver = None;
        if self.active_nonce.take() != Some(received.nonce) {
            self.display = CompanionDisplay::Idle;
            return None;
        }
        match received.result {
            Ok(advice) => Some((received.intent, Ok(advice))),
            Err(_) => {
                self.display = CompanionDisplay::Failed("THE ASSISTANT FAILED TO HAVE A THOUGHT.");
                Some((received.intent, Err(())))
            }
        }
    }

    pub(crate) fn show_advice(&mut self, advice: CompanionAdvice) {
        self.display = CompanionDisplay::Advice(advice);
    }

    pub(crate) fn show_applied(&mut self, advice: CompanionAdvice) {
        self.display = CompanionDisplay::Applied(advice);
    }

    pub(crate) fn available_advice(&self) -> Option<&CompanionAdvice> {
        match &self.display {
            CompanionDisplay::Advice(advice) => Some(advice),
            _ => None,
        }
    }

    pub(crate) fn cancel_pending(&mut self) {
        self.active_nonce = None;
        if matches!(self.display, CompanionDisplay::Waiting(_)) {
            self.display = CompanionDisplay::Idle;
        }
    }

    pub(crate) fn reset(&mut self) {
        self.cancel_pending();
        self.display = CompanionDisplay::Idle;
        self.reflection_key = None;
        self.attempts = 0;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AdviceResponse {
    api_version: String,
    request_id: String,
    choice: CompanionChoice,
    reason: String,
}

fn perform_request(
    config: &CompanionConfig,
    request: &CompanionRequest,
) -> Result<CompanionAdvice, CompanionClientError> {
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| CompanionClientError::Unavailable)?;
    let response = client
        .post(config.endpoint.clone())
        .bearer_auth(&config.token.0)
        .header("Content-Type", "application/json")
        .json(request)
        .send()
        .map_err(|_| CompanionClientError::Unavailable)?;
    if response.status() != StatusCode::OK {
        return Err(CompanionClientError::Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES)
    {
        return Err(CompanionClientError::InvalidResponse);
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CompanionClientError::Unavailable)?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(CompanionClientError::InvalidResponse);
    }
    parse_response(&bytes)
}

fn parse_response(bytes: &[u8]) -> Result<CompanionAdvice, CompanionClientError> {
    let parsed = serde_json::from_slice::<AdviceResponse>(bytes)
        .map_err(|_| CompanionClientError::InvalidResponse)?;
    let reason = parsed.reason.trim();
    if parsed.api_version != "v1"
        || parsed.request_id.is_empty()
        || reason.is_empty()
        || reason.chars().count() > MAX_REASON_CHARS
        || reason.chars().any(char::is_control)
    {
        return Err(CompanionClientError::InvalidResponse);
    }
    Ok(CompanionAdvice {
        choice: parsed.choice,
        reason: reason.to_owned(),
    })
}

#[derive(Debug)]
enum CompanionClientError {
    Unavailable,
    InvalidResponse,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, net::TcpListener};

    #[test]
    fn request_debug_output_and_config_debug_output_redact_secrets() {
        let request = CompanionRequest {
            boss: "dink_tank",
            floor_number: 1,
            avoidance: 0,
            vulnerability: 0,
            avoidance_label: "secret lie",
            vulnerability_label: "secret admission",
        };
        assert!(!format!("{request:?}").contains("secret lie"));
        let config = CompanionConfig {
            endpoint: Url::parse("https://example.com/api/v1/game/reflection-advice").unwrap(),
            token: Secret("super-secret".to_owned()),
        };
        assert!(!format!("{config:?}").contains("super-secret"));
        let advice = CompanionAdvice {
            choice: CompanionChoice::AdmitNeed,
            reason: "generated secret".to_owned(),
        };
        assert!(!format!("{advice:?}").contains("generated secret"));
    }

    #[test]
    fn endpoint_configuration_preserves_base_paths_and_protects_bearer_tokens() {
        let config =
            CompanionConfig::from_values("https://example.com/assistant", "secret".to_owned())
                .expect("safe HTTPS endpoint");
        assert_eq!(
            config.endpoint.as_str(),
            "https://example.com/assistant/api/v1/game/reflection-advice"
        );
        assert!(CompanionConfig::from_values("http://example.com", "secret".to_owned()).is_none());
        assert!(
            CompanionConfig::from_values("http://127.0.0.1:3000", "has space".to_owned()).is_none()
        );
        assert!(CompanionConfig::from_values("http://[::1]:3000", "secret".to_owned()).is_some());
    }

    #[test]
    fn disabled_runtime_never_starts_a_request() {
        let mut runtime = CompanionRuntime::new(false);
        let request = CompanionRequest {
            boss: "dink_tank",
            floor_number: 1,
            avoidance: 0,
            vulnerability: 0,
            avoidance_label: "lie",
            vulnerability_label: "admission",
        };
        assert!(!runtime.begin((1, 1), CompanionIntent::Advise, request));
        assert_eq!(runtime.display(), &CompanionDisplay::Idle);
    }

    #[test]
    fn response_contract_is_exact_bounded_and_versioned() {
        let valid = br#"{"api_version":"v1","request_id":"request","choice":"admit_need","reason":"Tell the truth."}"#;
        assert_eq!(
            parse_response(valid).unwrap(),
            CompanionAdvice {
                choice: CompanionChoice::AdmitNeed,
                reason: "Tell the truth.".to_owned(),
            }
        );
        assert!(
            parse_response(br#"{"api_version":"v2","request_id":"request","choice":"admit_need","reason":"No."}"#)
                .is_err()
        );
        assert!(
            parse_response(br#"{"api_version":"v1","request_id":"request","choice":"admit_need","reason":"No.","extra":true}"#)
                .is_err()
        );
    }

    #[test]
    fn cancelled_and_stale_worker_results_cannot_be_accepted() {
        let mut runtime = CompanionRuntime::new(false);
        runtime.enabled = true;
        runtime.active_nonce = Some(7);
        runtime.display = CompanionDisplay::Waiting(CompanionIntent::Delegate);
        let (sender, receiver) = mpsc::sync_channel(1);
        runtime.receiver = Some(Mutex::new(receiver));
        sender
            .send(WorkerResult {
                nonce: 6,
                intent: CompanionIntent::Delegate,
                result: Ok(CompanionAdvice {
                    choice: CompanionChoice::AdmitNeed,
                    reason: "Tell the truth.".to_owned(),
                }),
            })
            .unwrap();
        assert!(runtime.poll().is_none());

        runtime.active_nonce = Some(8);
        runtime.display = CompanionDisplay::Waiting(CompanionIntent::Delegate);
        let (_sender, receiver) = mpsc::sync_channel(1);
        runtime.receiver = Some(Mutex::new(receiver));
        runtime.cancel_pending();
        assert!(runtime.receiver.is_some());
        assert!(!runtime.begin(
            (2, 1),
            CompanionIntent::Advise,
            CompanionRequest {
                boss: "dink_tank",
                floor_number: 1,
                avoidance: 0,
                vulnerability: 0,
                avoidance_label: "lie",
                vulnerability_label: "admission",
            }
        ));
        assert!(runtime.poll().is_none());
        assert_eq!(runtime.display(), &CompanionDisplay::Idle);
    }

    #[test]
    fn blocking_client_sends_bearer_auth_and_accepts_exact_advice() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let address = listener.local_addr().expect("server address");
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .expect("read timeout");
            let mut request = vec![0_u8; 8 * 1024];
            let size = stream.read(&mut request).expect("read request");
            let request = String::from_utf8_lossy(&request[..size]);
            assert!(request.starts_with("POST /api/v1/game/reflection-advice HTTP/1.1"));
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("authorization: bearer test-token")
            );
            assert!(request.contains("\"boss\":\"dink_tank\""));

            let body = r#"{"api_version":"v1","request_id":"server-request","choice":"admit_need","reason":"The machine cannot become your doubles partner."}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body,
            )
            .expect("write response");
        });
        let config = CompanionConfig {
            endpoint: Url::parse(&format!("http://{address}/api/v1/game/reflection-advice"))
                .unwrap(),
            token: Secret("test-token".to_owned()),
        };
        let advice = perform_request(
            &config,
            &CompanionRequest {
                boss: "dink_tank",
                floor_number: 1,
                avoidance: 0,
                vulnerability: 0,
                avoidance_label: "lie",
                vulnerability_label: "admission",
            },
        )
        .expect("valid response");
        assert_eq!(advice.choice, CompanionChoice::AdmitNeed);
        server.join().expect("server thread");
    }
}
