//! Native Sign in with ChatGPT. Codex's credentials and configuration are never consulted.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
    time::Duration,
};

use super::ModelProvider;
use crate::identity::UserId;
use axum::{Router, extract::Query, routing::get};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::Utc;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, oneshot};

mod responses;
pub(super) use responses::{complete, models};
type Result<T> = std::result::Result<T, &'static str>;
const ISSUER: &str = "https://auth.openai.com";
const RESOURCE: &str = "https://api.openai.com/v1";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const SIGN_IN: &str = "Sign in with /setup chatgpt in the terminal.";
const VAULT: &str = "Cannot read or write ChatGPT credentials in the OS credential store. On Windows, run the assistant from a normal terminal so it can use Credential Manager.";
const VAULT_FULL: &str =
    "The ChatGPT session is too large for the OS credential store. Please report this issue.";
const VAULT_CORRUPT: &str =
    "The saved ChatGPT session is unreadable. Run /setup chatgpt in the terminal to sign in again.";

#[derive(Deserialize, Serialize)]
struct Registration {
    client_id: String,
    subject: String,
    refresh: String,
}
struct Access {
    token: String,
    expires: i64,
}
type Session = Arc<Mutex<Option<Access>>>;
static SESSIONS: LazyLock<Mutex<HashMap<String, Session>>> = LazyLock::new(Default::default);
async fn session(key: &str) -> Session {
    SESSIONS
        .lock()
        .await
        .entry(key.to_owned())
        .or_default()
        .clone()
}

fn http() -> Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "Cannot initialize the ChatGPT client.")
}

fn vault_key(provider: &ModelProvider, user: UserId) -> Result<String> {
    let host = provider
        .credential_id
        .as_deref()
        .ok_or("Missing ChatGPT installation ID.")?;
    Ok(format!("{host}/{}", user.as_i64()))
}

/// Explains a credential-store failure without exposing any stored value.
fn vault_error(error: &keyring::Error) -> &'static str {
    match error {
        keyring::Error::TooLong(..) => VAULT_FULL,
        keyring::Error::BadEncoding(_) => VAULT_CORRUPT,
        _ => VAULT,
    }
}

// The session is stored as UTF-8 bytes: Windows Credential Manager allows 2,560 bytes per
// entry, and storing text would spend two bytes per character as UTF-16.
async fn read_registration(key: String) -> Result<Option<Registration>> {
    tokio::task::spawn_blocking(move || {
        let entry = keyring::Entry::new("assistant-maxxing/chatgpt", &key)
            .map_err(|error| vault_error(&error))?;
        match entry.get_secret() {
            Ok(value) => serde_json::from_slice(&value)
                .map(Some)
                .map_err(|_| VAULT_CORRUPT),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(vault_error(&error)),
        }
    })
    .await
    .map_err(|_| VAULT)?
}
async fn save_registration(key: String, registration: Registration) -> Result<()> {
    let secret = serde_json::to_vec(&registration).map_err(|_| VAULT)?;
    tokio::task::spawn_blocking(move || {
        let entry = keyring::Entry::new("assistant-maxxing/chatgpt", &key)
            .map_err(|error| vault_error(&error))?;
        entry
            .set_secret(&secret)
            .map_err(|error| vault_error(&error))
    })
    .await
    .map_err(|_| VAULT)?
}
#[derive(Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: i64,
    token_type: String,
    scope: Option<String>,
    id_token: Option<String>,
}
async fn exchange(form: &[(&str, &str)]) -> Result<Grant> {
    let response = http()?
        .post(TOKEN)
        .form(form)
        .send()
        .await
        .map_err(|_| "Cannot reach ChatGPT sign-in.")?;
    if !response.status().is_success() {
        return Err("ChatGPT rejected this session. Run /setup chatgpt to sign in again.");
    }
    let grant: Grant = response
        .json()
        .await
        .map_err(|_| "Invalid ChatGPT token response.")?;
    if !grant.token_type.eq_ignore_ascii_case("bearer")
        || grant.access_token.is_empty()
        || grant.expires_in <= 0
    {
        return Err("Invalid ChatGPT grant.");
    }
    if grant.scope.as_deref().is_some_and(|s| !plan_scope(s)) {
        return Err("ChatGPT plan usage was not granted.");
    }
    Ok(grant)
}
fn plan_scope(scope: &str) -> bool {
    ["resource.invoke", "chatgpt.tokens.use.direct"]
        .iter()
        .all(|s| scope.split_ascii_whitespace().any(|v| v == *s))
}
fn access(grant: Grant) -> Access {
    Access {
        token: grant.access_token,
        expires: Utc::now().timestamp().saturating_add(grant.expires_in),
    }
}

pub(super) async fn token(provider: &ModelProvider, user: UserId) -> Result<String> {
    let key = vault_key(provider, user)?;
    let session = session(&key).await;
    let mut cached = session.lock().await;
    if let Some(value) = cached
        .as_ref()
        .filter(|v| v.expires > Utc::now().timestamp() + 60)
    {
        return Ok(value.token.clone());
    }
    let mut registration = read_registration(key.clone()).await?.ok_or(SIGN_IN)?;
    let mut grant = exchange(&[
        ("grant_type", "refresh_token"),
        ("client_id", &registration.client_id),
        ("refresh_token", &registration.refresh),
        ("resource", RESOURCE),
    ])
    .await?;
    if let Some(refresh) = grant.refresh_token.take() {
        registration.refresh = refresh;
        save_registration(key, registration).await?;
    }
    let value = access(grant);
    let token = value.token.clone();
    *cached = Some(value);
    Ok(token)
}

/// Drops a cached access token the API rejected, so the next request refreshes it.
pub(super) async fn forget_access(provider: &ModelProvider, user: UserId) {
    if let Ok(key) = vault_key(provider, user) {
        *session(&key).await.lock().await = None;
    }
}

#[derive(Clone, Deserialize)]
struct Identity {
    sub: String,
    nonce: String,
}
async fn identity(jwt: &str, client: &str, nonce: &str) -> Result<String> {
    const INVALID: &str = "ChatGPT identity verification failed.";
    let header = decode_header(jwt).map_err(|_| INVALID)?;
    if header.alg != Algorithm::RS256 {
        return Err(INVALID);
    }
    let keys: JwkSet = http()?
        .get("https://auth.openai.com/.well-known/jwks.json")
        .send()
        .await
        .map_err(|_| INVALID)?
        .error_for_status()
        .map_err(|_| INVALID)?
        .json()
        .await
        .map_err(|_| INVALID)?;
    let key = DecodingKey::from_jwk(
        keys.find(header.kid.as_deref().ok_or(INVALID)?)
            .ok_or(INVALID)?,
    )
    .map_err(|_| INVALID)?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.set_issuer(&[ISSUER]);
    validation.set_audience(&[client]);
    let claims = decode::<Identity>(jwt, &key, &validation)
        .map_err(|_| INVALID)?
        .claims;
    if claims.sub.is_empty() || claims.nonce != nonce {
        return Err(INVALID);
    }
    Ok(claims.sub)
}

#[derive(Deserialize)]
struct Callback {
    state: String,
    code: Option<String>,
    client_id: Option<String>,
    error: Option<String>,
}
fn issued_id(saved: Option<&str>, returned: Option<&str>) -> Result<String> {
    match (saved, returned) {
        (Some(id), None) => Ok(id.to_owned()),
        (Some(id), Some(other)) if id == other => Ok(id.to_owned()),
        (None, Some(id)) if !id.is_empty() && id != "dynamic_agent_client" => Ok(id.to_owned()),
        _ => Err("The sign-in callback did not identify the expected registration."),
    }
}
fn random() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| "Randomness unavailable.")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(crate) async fn login(provider: &ModelProvider, user: UserId) -> Result<()> {
    let key = vault_key(provider, user)?;
    let session = session(&key).await;
    let mut cached = session
        .try_lock()
        .map_err(|_| "A ChatGPT connection is already in progress.")?;
    let saved = read_registration(key.clone()).await?;
    let state = random()?;
    let nonce = random()?;
    let verifier = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|_| "Cannot start the local sign-in callback.")?;
    let redirect = format!(
        "http://{}/auth/callback",
        listener
            .local_addr()
            .map_err(|_| "Cannot get the callback address.")?
    );
    let mut url = Url::parse("https://auth.openai.com/api/accounts/authorize").expect("fixed URL");
    let client = saved.as_ref().map(|r| r.client_id.as_str());
    url.query_pairs_mut().extend_pairs([
        ("client_id", client.unwrap_or("dynamic_agent_client")),
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        ("resource", RESOURCE),
        ("scope", SCOPE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge", &challenge),
        ("code_challenge_method", "S256"),
        (
            "ext_agent_host_id",
            &format!(
                "urn:uuid:{}",
                provider.credential_id.as_deref().expect("validated host")
            ),
        ),
    ]);
    if client.is_none() {
        url.query_pairs_mut()
            .append_pair("agent_name_hint", "Assistant Maxxing");
    }
    let (tx, rx) = oneshot::channel();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let router = Router::new().route(
        "/auth/callback",
        get(move |Query(reply): Query<Callback>| {
            let tx = tx.clone();
            let state = state.clone();
            async move {
                if reply.state != state {
                    return "Unrecognized sign-in attempt.";
                }
                if let Some(tx) = tx.lock().await.take() {
                    let _ = tx.send(reply);
                }
                "Return to Assistant Maxxing to see the sign-in result."
            }
        }),
    );
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
    });
    tokio::task::spawn_blocking(move || webbrowser::open(url.as_str()))
        .await
        .ok()
        .and_then(std::result::Result::ok)
        .ok_or("Cannot open the system browser.")?;
    let reply = tokio::time::timeout(Duration::from_secs(90), rx)
        .await
        .map_err(|_| "ChatGPT sign-in timed out. Run /setup chatgpt to retry.")?
        .map_err(|_| "Callback closed.")?;
    drop(stop);
    let _ = server.await;
    if reply.error.is_some() {
        return Err("ChatGPT sign-in was declined.");
    }
    let client = issued_id(client, reply.client_id.as_deref())?;
    let mut grant = exchange(&[
        ("grant_type", "authorization_code"),
        ("client_id", &client),
        (
            "code",
            reply.code.as_deref().ok_or("Missing authorization code.")?,
        ),
        ("code_verifier", &verifier),
        ("redirect_uri", &redirect),
        ("resource", RESOURCE),
    ])
    .await?;
    if !grant.scope.as_deref().is_some_and(plan_scope) {
        return Err("ChatGPT plan usage was not granted.");
    }
    let subject = identity(
        grant
            .id_token
            .as_deref()
            .ok_or("Missing ChatGPT identity.")?,
        &client,
        &nonce,
    )
    .await?;
    if saved.is_some_and(|old| old.subject != subject) {
        return Err("ChatGPT returned a different account.");
    }
    save_registration(
        key,
        Registration {
            client_id: client,
            subject,
            refresh: grant
                .refresh_token
                .take()
                .ok_or("Missing renewable session.")?,
        },
    )
    .await?;
    *cached = Some(access(grant));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_cannot_replace_a_registration() {
        assert!(issued_id(Some("registered"), Some("other")).is_err());
        assert!(issued_id(None, Some("dynamic_agent_client")).is_err());
        assert_eq!(issued_id(Some("registered"), None).unwrap(), "registered");
    }
    #[test]
    fn credential_store_failures_explain_the_cause() {
        assert_eq!(
            vault_error(&keyring::Error::TooLong("secret".into(), 2560)),
            VAULT_FULL
        );
        assert_eq!(
            vault_error(&keyring::Error::BadEncoding(vec![0xff])),
            VAULT_CORRUPT
        );
        assert_eq!(
            vault_error(&keyring::Error::NoStorageAccess(
                std::io::Error::other("locked").into()
            )),
            VAULT
        );
    }

    #[test]
    fn identity_scopes_alone_do_not_grant_inference() {
        assert!(!plan_scope("openid email resource.invoke"));
        assert!(plan_scope(SCOPE));
    }
}
