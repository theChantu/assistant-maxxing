use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    identity::{IdentityError, IdentityStore, User, UserId},
    transport::{ExternalId, Principal, Transport},
};

const TOKEN_VERSION: &str = "amx_v1";
const TOKEN_SECRET_BYTES: usize = 32;
const TOKEN_LIFETIME: TimeDelta = TimeDelta::days(90);
const MAX_ACTIVE_TOKENS: i64 = 5;
const MAX_LABEL_BYTES: usize = 100;
const REDACTED: &str = "[REDACTED]";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ApiTokenId(Uuid);

impl fmt::Display for ApiTokenId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl TryFrom<&str> for ApiTokenId {
    type Error = ApiTokenError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Uuid::parse_str(value)
            .map(Self)
            .map_err(|_| ApiTokenError::InvalidTokenId)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApiTokenMetadata {
    pub(crate) id: ApiTokenId,
    pub(crate) label: String,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) revoked_at: Option<DateTime<Utc>>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ApiTokenSecret(String);

impl ApiTokenSecret {
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }

    #[cfg(test)]
    pub(crate) fn from_test_value(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for ApiTokenSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED)
    }
}

pub(crate) struct CreatedApiToken {
    pub(crate) metadata: ApiTokenMetadata,
    pub(crate) token: ApiTokenSecret,
}

impl fmt::Debug for CreatedApiToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CreatedApiToken")
            .field("metadata", &self.metadata)
            .field("token", &self.token)
            .finish()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ApiTokenStore {
    pool: SqlitePool,
}

impl ApiTokenStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn create(
        &self,
        user_id: UserId,
        label: &str,
        now: DateTime<Utc>,
    ) -> Result<CreatedApiToken, ApiTokenError> {
        validate_label(label)?;

        let token_id = ApiTokenId(Uuid::new_v4());
        let mut secret = [0_u8; TOKEN_SECRET_BYTES];
        getrandom::fill(&mut secret).map_err(|_| ApiTokenError::Random)?;
        let secret_hash = Sha256::digest(secret).to_vec();
        let token = ApiTokenSecret(format!(
            "{TOKEN_VERSION}.{}.{secret}",
            token_id,
            secret = URL_SAFE_NO_PAD.encode(secret)
        ));
        let identity_id = Uuid::new_v4().to_string();
        let external_id = Uuid::new_v4().to_string();
        let user_id = user_id.as_i64();
        let created_at_unix = now.timestamp();
        let expires_at = now + TOKEN_LIFETIME;
        let expires_at_unix = expires_at.timestamp();
        let token_id_value = token_id.to_string();
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let active_user = sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM users WHERE id = ? AND status = 'active') AS "active!: bool""#,
            user_id,
        )
        .fetch_one(&mut *transaction)
        .await?;
        if !active_user {
            return Err(ApiTokenError::Forbidden);
        }

        let http_identity_id = sqlx::query_scalar!(
            r#"
            SELECT id
            FROM user_identities
            WHERE user_id = ? AND transport = 'http'
            "#,
            user_id,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        let http_identity_id = if let Some(id) = http_identity_id {
            id
        } else {
            sqlx::query!(
                r#"
                INSERT INTO user_identities (id, user_id, transport, external_id, created_at_unix)
                VALUES (?, ?, 'http', ?, ?)
                "#,
                identity_id,
                user_id,
                external_id,
                created_at_unix,
            )
            .execute(&mut *transaction)
            .await?;
            identity_id
        };

        let active_count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(*) AS "count!: i64"
            FROM api_tokens
            WHERE user_id = ? AND revoked_at_unix IS NULL AND expires_at_unix > ?
            "#,
            user_id,
            created_at_unix,
        )
        .fetch_one(&mut *transaction)
        .await?;
        if active_count >= MAX_ACTIVE_TOKENS {
            return Err(ApiTokenError::ActiveTokenLimit);
        }

        sqlx::query!(
            r#"
            INSERT INTO api_tokens (
                id, user_id, user_identity_id, transport, label, secret_hash,
                created_at_unix, expires_at_unix, revoked_at_unix
            )
            VALUES (?, ?, ?, 'http', ?, ?, ?, ?, NULL)
            "#,
            token_id_value,
            user_id,
            http_identity_id,
            label,
            secret_hash,
            created_at_unix,
            expires_at_unix,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(CreatedApiToken {
            metadata: ApiTokenMetadata {
                id: token_id,
                label: label.to_owned(),
                created_at: now,
                expires_at,
                revoked_at: None,
            },
            token,
        })
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
    ) -> Result<Vec<ApiTokenMetadata>, ApiTokenError> {
        let user_id = user_id.as_i64();
        let rows = sqlx::query_as!(
            ApiTokenRow,
            r#"
            SELECT
                api_tokens.id,
                api_tokens.label,
                api_tokens.created_at_unix,
                api_tokens.expires_at_unix,
                api_tokens.revoked_at_unix
            FROM api_tokens
            JOIN users ON users.id = api_tokens.user_id
            WHERE api_tokens.user_id = ? AND users.status = 'active'
            ORDER BY api_tokens.created_at_unix DESC, api_tokens.id
            "#,
            user_id,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(ApiTokenMetadata::try_from).collect()
    }

    pub(crate) async fn revoke(
        &self,
        user_id: UserId,
        token_id: ApiTokenId,
        now: DateTime<Utc>,
    ) -> Result<(), ApiTokenError> {
        let user_id = user_id.as_i64();
        let token_id = token_id.to_string();
        let revoked_at_unix = now.timestamp();
        let result = sqlx::query!(
            r#"
            UPDATE api_tokens
            SET revoked_at_unix = ?
            WHERE id = ? AND user_id = ? AND revoked_at_unix IS NULL
                AND EXISTS (
                    SELECT 1 FROM users
                    WHERE users.id = api_tokens.user_id AND users.status = 'active'
                )
            "#,
            revoked_at_unix,
            token_id,
            user_id,
        )
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(ApiTokenError::NotFound)
        }
    }

    async fn authenticate_principal(
        &self,
        credential: &str,
        now: DateTime<Utc>,
    ) -> Result<Principal, ApiTokenError> {
        let parsed = parse_credential(credential);
        let public_id = parsed.as_ref().map(|(id, _)| id.to_string());
        let row = if let Some(public_id) = public_id {
            sqlx::query!(
                r#"
                SELECT
                    api_tokens.secret_hash,
                    user_identities.external_id
                FROM api_tokens
                JOIN user_identities ON user_identities.id = api_tokens.user_identity_id
                JOIN users ON users.id = api_tokens.user_id
                WHERE api_tokens.id = ?
                    AND api_tokens.revoked_at_unix IS NULL
                    AND api_tokens.expires_at_unix > ?
                    AND users.status = 'active'
                    AND user_identities.transport = 'http'
                "#,
                public_id,
                now.timestamp(),
            )
            .fetch_optional(&self.pool)
            .await?
        } else {
            None
        };

        let candidate_hash = parsed
            .map(|(_, hash)| hash)
            .unwrap_or_else(|| Sha256::digest(credential.as_bytes()).into());
        let stored_hash = row
            .as_ref()
            .and_then(|row| <[u8; 32]>::try_from(row.secret_hash.as_slice()).ok())
            .unwrap_or([0_u8; 32]);
        let verified = bool::from(candidate_hash.ct_eq(&stored_hash));

        match (verified, row) {
            (true, Some(row)) => Ok(Principal::new(
                Transport::new("http").expect("http transport is valid"),
                ExternalId::new(row.external_id).map_err(|_| ApiTokenError::InvalidStoredValue)?,
            )),
            _ => Err(ApiTokenError::AuthenticationFailed),
        }
    }
}

#[derive(Debug)]
struct ApiTokenRow {
    id: String,
    label: String,
    created_at_unix: i64,
    expires_at_unix: i64,
    revoked_at_unix: Option<i64>,
}

impl TryFrom<ApiTokenRow> for ApiTokenMetadata {
    type Error = ApiTokenError;

    fn try_from(row: ApiTokenRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: ApiTokenId::try_from(row.id.as_str())
                .map_err(|_| ApiTokenError::InvalidStoredValue)?,
            label: row.label,
            created_at: timestamp(row.created_at_unix)?,
            expires_at: timestamp(row.expires_at_unix)?,
            revoked_at: row.revoked_at_unix.map(timestamp).transpose()?,
        })
    }
}

fn validate_label(label: &str) -> Result<(), ApiTokenError> {
    if label.trim().is_empty()
        || label.len() > MAX_LABEL_BYTES
        || label.chars().any(char::is_control)
    {
        Err(ApiTokenError::InvalidLabel)
    } else {
        Ok(())
    }
}

fn parse_credential(value: &str) -> Option<(ApiTokenId, [u8; 32])> {
    let mut fields = value.split('.');
    let (Some(version), Some(id), Some(secret), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return None;
    };
    if version != TOKEN_VERSION {
        return None;
    }
    let id = ApiTokenId::try_from(id).ok()?;
    let secret = URL_SAFE_NO_PAD.decode(secret).ok()?;
    let secret: [u8; TOKEN_SECRET_BYTES] = secret.try_into().ok()?;
    Some((id, Sha256::digest(secret).into()))
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, ApiTokenError> {
    DateTime::from_timestamp(value, 0).ok_or(ApiTokenError::InvalidStoredValue)
}

#[derive(Debug, Error)]
pub(crate) enum ApiTokenError {
    #[error("API token database operation failed")]
    Database(#[from] sqlx::Error),

    #[error("secure API token generation failed")]
    Random,

    #[error("API token label is invalid")]
    InvalidLabel,

    #[error("API token identifier is invalid")]
    InvalidTokenId,

    #[error("API token limit reached")]
    ActiveTokenLimit,

    #[error("API token was not found")]
    NotFound,

    #[error("API token operation requires an active user")]
    Forbidden,

    #[error("API authentication failed")]
    AuthenticationFailed,

    #[error("stored API token value is invalid")]
    InvalidStoredValue,

    #[error("API token identity operation failed")]
    Identity(#[source] IdentityError),
}

pub(crate) async fn authenticate(
    tokens: &ApiTokenStore,
    identities: &IdentityStore,
    credential: &str,
    now: DateTime<Utc>,
) -> Result<User, ApiTokenError> {
    let principal = tokens.authenticate_principal(credential, now).await?;
    let user = identities
        .resolve_principal(&principal)
        .await
        .map_err(ApiTokenError::Identity)?
        .filter(User::is_active)
        .ok_or(ApiTokenError::AuthenticationFailed)?;
    Ok(user)
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        identity::IdentityStore, storage::connect_with_options, transport::test_principal,
    };

    use super::{ApiTokenError, ApiTokenStore, MAX_ACTIVE_TOKENS, TOKEN_LIFETIME, authenticate};

    #[tokio::test]
    async fn creates_persistent_versioned_tokens_and_reuses_http_identity() {
        let (_directory, identities, tokens, user) = test_stores().await;
        let now = timestamp();
        let first = tokens.create(user.id, "laptop", now).await.unwrap();
        let second = tokens.create(user.id, "automation", now).await.unwrap();

        assert!(first.token.expose().starts_with("amx_v1."));
        assert_eq!(first.metadata.expires_at, now + TOKEN_LIFETIME);
        assert_eq!(
            authenticate(&tokens, &identities, first.token.expose(), now)
                .await
                .unwrap()
                .id,
            user.id
        );
        assert_eq!(
            authenticate(&tokens, &identities, second.token.expose(), now)
                .await
                .unwrap()
                .id,
            user.id
        );

        let identity_count = sqlx::query_scalar!(
            r#"SELECT COUNT(*) AS "count!: i64" FROM user_identities WHERE user_id = ? AND transport = 'http'"#,
            user.id.as_i64(),
        )
        .fetch_one(&tokens.pool)
        .await
        .unwrap();
        assert_eq!(identity_count, 1);
    }

    #[tokio::test]
    async fn active_invited_members_can_create_and_authenticate_tokens() {
        let (_directory, identities, tokens, admin) = test_stores().await;
        let now = timestamp();
        let invite = identities.create_invite(admin.id, now).await.unwrap();
        let member = identities
            .redeem_invite(
                &test_principal("member"),
                &invite.token,
                chrono_tz::UTC,
                now,
            )
            .await
            .unwrap();

        let created = tokens.create(member.id, "member token", now).await.unwrap();

        assert_eq!(
            authenticate(&tokens, &identities, created.token.expose(), now)
                .await
                .unwrap()
                .id,
            member.id
        );
    }

    #[tokio::test]
    async fn stores_only_the_secret_hash_and_redacts_returned_credentials() {
        let (_directory, _identities, tokens, user) = test_stores().await;
        let created = tokens.create(user.id, "laptop", timestamp()).await.unwrap();
        let stored = sqlx::query!(
            "SELECT secret_hash FROM api_tokens WHERE id = ?",
            created.metadata.id.0.to_string()
        )
        .fetch_one(&tokens.pool)
        .await
        .unwrap();

        assert_eq!(stored.secret_hash.len(), 32);
        assert!(!String::from_utf8_lossy(&stored.secret_hash).contains(created.token.expose()));
        let debug = format!("{created:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains(created.token.expose()));
        assert!(!format!("{:?}", created.token).contains(created.token.expose()));
    }

    #[tokio::test]
    async fn rejects_bad_expired_revoked_and_disabled_credentials_generically() {
        let (_directory, identities, tokens, user) = test_stores().await;
        let now = timestamp();
        let created = tokens.create(user.id, "laptop", now).await.unwrap();
        let mut wrong = created.token.expose().to_owned();
        let last = wrong.pop().unwrap();
        wrong.push(if last == 'A' { 'B' } else { 'A' });

        assert_authentication_failed(authenticate(&tokens, &identities, "not-a-token", now).await);
        assert_authentication_failed(authenticate(&tokens, &identities, &wrong, now).await);
        assert_authentication_failed(
            authenticate(
                &tokens,
                &identities,
                created.token.expose(),
                now + TOKEN_LIFETIME,
            )
            .await,
        );

        tokens
            .revoke(user.id, created.metadata.id, now)
            .await
            .unwrap();
        assert_authentication_failed(
            authenticate(&tokens, &identities, created.token.expose(), now).await,
        );

        let active = tokens.create(user.id, "replacement", now).await.unwrap();
        sqlx::query!(
            "UPDATE users SET status = 'disabled' WHERE id = ?",
            user.id.as_i64()
        )
        .execute(&tokens.pool)
        .await
        .unwrap();
        assert_authentication_failed(
            authenticate(&tokens, &identities, active.token.expose(), now).await,
        );
    }

    #[tokio::test]
    async fn limits_active_tokens_lists_metadata_and_revokes_only_owned_tokens() {
        let (_directory, identities, tokens, user) = test_stores().await;
        let now = timestamp();
        let mut created = Vec::new();
        for index in 0..MAX_ACTIVE_TOKENS {
            created.push(
                tokens
                    .create(user.id, &format!("token-{index}"), now)
                    .await
                    .unwrap(),
            );
        }
        assert!(matches!(
            tokens.create(user.id, "extra", now).await,
            Err(ApiTokenError::ActiveTokenLimit)
        ));
        assert_eq!(
            tokens.list(user.id).await.unwrap().len(),
            MAX_ACTIVE_TOKENS as usize
        );

        let other = identities
            .bootstrap_admin(&test_principal("other"), chrono_tz::UTC, now)
            .await
            .unwrap();
        assert!(matches!(
            tokens.revoke(other.id, created[0].metadata.id, now).await,
            Err(ApiTokenError::NotFound)
        ));
        tokens
            .revoke(user.id, created[0].metadata.id, now)
            .await
            .unwrap();
        assert!(
            tokens
                .list(user.id)
                .await
                .unwrap()
                .iter()
                .find(|token| token.id == created[0].metadata.id)
                .unwrap()
                .revoked_at
                .is_some()
        );
        tokens.create(user.id, "replacement", now).await.unwrap();
    }

    fn assert_authentication_failed(result: Result<crate::identity::User, ApiTokenError>) {
        assert!(matches!(result, Err(ApiTokenError::AuthenticationFailed)));
    }

    async fn test_stores() -> (
        tempfile::TempDir,
        IdentityStore,
        ApiTokenStore,
        crate::identity::User,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let identities = IdentityStore::new(pool.clone());
        let user = identities
            .bootstrap_admin(&test_principal("user"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let tokens = ApiTokenStore::new(pool);
        (directory, identities, tokens, user)
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 6, 12, 0, 0).single().unwrap()
    }
}
