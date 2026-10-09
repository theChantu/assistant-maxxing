use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::transport::Principal;

const TOKEN_VERSION: &str = "amx_game_v1";
const TOKEN_SECRET_BYTES: usize = 32;
const SESSION_LIFETIME: Duration = Duration::from_secs(5 * 60);
const MAX_SESSIONS: usize = 4;
const REDACTED: &str = "[REDACTED]";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GameSessionId(Uuid);

impl fmt::Display for GameSessionId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl TryFrom<&str> for GameSessionId {
    type Error = GameSessionError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Uuid::parse_str(value)
            .map(Self)
            .map_err(|_| GameSessionError::InvalidSessionId)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct GameSessionSecret(String);

impl GameSessionSecret {
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for GameSessionSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED)
    }
}

pub(crate) struct IssuedGameSession {
    pub(crate) id: GameSessionId,
    pub(crate) credential: GameSessionSecret,
}

impl fmt::Debug for IssuedGameSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IssuedGameSession")
            .field("id", &self.id)
            .field("credential", &self.credential)
            .finish()
    }
}

#[derive(Clone, Default)]
pub(crate) struct GameSessionStore(Arc<Mutex<HashMap<GameSessionId, GameSession>>>);

struct GameSession {
    principal: Principal,
    secret_hash: [u8; 32],
    expires_at: Instant,
}

impl GameSessionStore {
    pub(crate) fn issue(
        &self,
        principal: Principal,
        now: Instant,
    ) -> Result<IssuedGameSession, GameSessionError> {
        let mut sessions = self.0.lock().unwrap_or_else(|error| error.into_inner());
        sessions.retain(|_, session| session.expires_at > now);
        if sessions.len() >= MAX_SESSIONS {
            return Err(GameSessionError::SessionLimit);
        }

        let id = GameSessionId(Uuid::new_v4());
        let mut secret = [0_u8; TOKEN_SECRET_BYTES];
        getrandom::fill(&mut secret).map_err(|_| GameSessionError::Random)?;
        let secret_hash = Sha256::digest(secret).into();
        let credential = GameSessionSecret(format!(
            "{TOKEN_VERSION}.{id}.{secret}",
            secret = URL_SAFE_NO_PAD.encode(secret)
        ));
        sessions.insert(
            id,
            GameSession {
                principal,
                secret_hash,
                expires_at: now + SESSION_LIFETIME,
            },
        );
        Ok(IssuedGameSession { id, credential })
    }

    pub(crate) fn authenticate(&self, credential: &str, now: Instant) -> Option<Principal> {
        let parsed = parse_credential(credential);
        let id = parsed.as_ref().map(|(id, _)| *id);
        let candidate_hash = parsed
            .map(|(_, hash)| hash)
            .unwrap_or_else(|| Sha256::digest(credential.as_bytes()).into());
        let mut sessions = self.0.lock().unwrap_or_else(|error| error.into_inner());
        sessions.retain(|_, session| session.expires_at > now);
        let session = id.and_then(|id| sessions.get(&id));
        let stored_hash = session.map_or([0_u8; 32], |session| session.secret_hash);
        bool::from(candidate_hash.ct_eq(&stored_hash))
            .then(|| session.map(|session| session.principal.clone()))
            .flatten()
    }

    pub(crate) fn refresh(&self, id: GameSessionId, principal: &Principal, now: Instant) -> bool {
        let mut sessions = self.0.lock().unwrap_or_else(|error| error.into_inner());
        sessions.retain(|_, session| session.expires_at > now);
        let Some(session) = sessions.get_mut(&id) else {
            return false;
        };
        if session.principal != *principal {
            return false;
        }
        session.expires_at = now + SESSION_LIFETIME;
        true
    }

    pub(crate) fn revoke(&self, id: GameSessionId, principal: &Principal) -> bool {
        let mut sessions = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if sessions
            .get(&id)
            .is_none_or(|session| session.principal != *principal)
        {
            return false;
        }
        sessions.remove(&id);
        true
    }
}

fn parse_credential(credential: &str) -> Option<(GameSessionId, [u8; 32])> {
    let mut parts = credential.split('.');
    let version = parts.next()?;
    let id = parts.next()?;
    let secret = parts.next()?;
    if version != TOKEN_VERSION || parts.next().is_some() {
        return None;
    }
    let id = GameSessionId::try_from(id).ok()?;
    let secret = URL_SAFE_NO_PAD.decode(secret).ok()?;
    let secret = <[u8; TOKEN_SECRET_BYTES]>::try_from(secret).ok()?;
    Some((id, Sha256::digest(secret).into()))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum GameSessionError {
    #[error("game session ID is invalid")]
    InvalidSessionId,
    #[error("too many game sessions are active")]
    SessionLimit,
    #[error("secure game session generation failed")]
    Random,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{ExternalId, Transport};

    fn principal(value: &str) -> Principal {
        Principal::new(
            Transport::terminal(),
            ExternalId::new(value).expect("test external ID"),
        )
    }

    #[test]
    fn sessions_are_scoped_refreshable_expiring_and_revocable() {
        let store = GameSessionStore::default();
        let now = Instant::now();
        let owner = principal("owner");
        let other = principal("other");
        let issued = store.issue(owner.clone(), now).expect("issue session");
        assert_eq!(
            store.authenticate(issued.credential.expose(), now),
            Some(owner.clone())
        );
        assert!(!store.refresh(issued.id, &other, now));
        assert!(store.refresh(issued.id, &owner, now));
        assert_eq!(
            store.authenticate(issued.credential.expose(), now + SESSION_LIFETIME),
            None
        );

        let issued = store.issue(owner.clone(), now).expect("issue replacement");
        assert!(!store.revoke(issued.id, &other));
        assert!(store.revoke(issued.id, &owner));
        assert_eq!(store.authenticate(issued.credential.expose(), now), None);
    }

    #[test]
    fn credentials_and_debug_output_do_not_expose_secrets() {
        let store = GameSessionStore::default();
        let issued = store
            .issue(principal("owner"), Instant::now())
            .expect("issue session");
        let credential = issued.credential.expose().to_owned();
        assert!(credential.starts_with("amx_game_v1."));
        assert!(!format!("{issued:?}").contains(&credential));
        assert_eq!(store.authenticate("malformed", Instant::now()), None);
    }
}
