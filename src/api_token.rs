use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, TimeDelta, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter,
    QueryOrder, SqliteTransactionMode, TransactionOptions, TransactionTrait,
};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::SqlitePool;
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    entity::{api_token, query::active_user_ids, user, user_identity},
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
    db: DatabaseConnection,
    #[cfg(test)]
    pool: SqlitePool,
}

impl ApiTokenStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self {
            db,
            #[cfg(test)]
            pool: SqlitePool::connect_lazy("sqlite::memory:")
                .expect("test placeholder pool URL is valid"),
        }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
            #[cfg(test)]
            pool,
        }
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
        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;

        let active_user = user::Entity::find_by_id(user_id)
            .filter(user::Column::Status.eq("active"))
            .one(&transaction)
            .await?;
        if active_user.is_none() {
            return Err(ApiTokenError::Forbidden);
        }

        let http_identity = user_identity::Entity::find()
            .filter(user_identity::Column::UserId.eq(user_id))
            .filter(user_identity::Column::Transport.eq("http"))
            .one(&transaction)
            .await?;
        let http_identity_id = if let Some(identity) = http_identity {
            identity.id
        } else {
            user_identity::Entity::insert(user_identity::ActiveModel {
                id: Set(identity_id.clone()),
                user_id: Set(user_id),
                transport: Set("http".to_owned()),
                external_id: Set(external_id),
                created_at_unix: Set(created_at_unix),
            })
            .exec_without_returning(&transaction)
            .await?;
            identity_id
        };

        let active_count = api_token::Entity::find()
            .filter(api_token::Column::UserId.eq(user_id))
            .filter(api_token::Column::RevokedAtUnix.is_null())
            .filter(api_token::Column::ExpiresAtUnix.gt(created_at_unix))
            .count(&transaction)
            .await?;
        if active_count >= MAX_ACTIVE_TOKENS as u64 {
            return Err(ApiTokenError::ActiveTokenLimit);
        }

        api_token::Entity::insert(api_token::ActiveModel {
            id: Set(token_id_value),
            user_id: Set(user_id),
            user_identity_id: Set(http_identity_id),
            transport: Set("http".to_owned()),
            label: Set(label.to_owned()),
            secret_hash: Set(secret_hash),
            created_at_unix: Set(created_at_unix),
            expires_at_unix: Set(expires_at_unix),
            revoked_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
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
        let rows = api_token::Entity::find()
            .filter(api_token::Column::UserId.eq(user_id))
            .filter(api_token::Column::UserId.in_subquery(active_user_ids()))
            .order_by_desc(api_token::Column::CreatedAtUnix)
            .order_by_asc(api_token::Column::Id)
            .all(&self.db)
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
        let result = api_token::Entity::update_many()
            .col_expr(
                api_token::Column::RevokedAtUnix,
                sea_orm::sea_query::Expr::value(revoked_at_unix),
            )
            .filter(api_token::Column::Id.eq(token_id))
            .filter(api_token::Column::UserId.eq(user_id))
            .filter(api_token::Column::RevokedAtUnix.is_null())
            .filter(api_token::Column::UserId.in_subquery(active_user_ids()))
            .exec(&self.db)
            .await?;
        if result.rows_affected == 1 {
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
            api_token::Entity::find_by_id(public_id)
                .filter(api_token::Column::RevokedAtUnix.is_null())
                .filter(api_token::Column::ExpiresAtUnix.gt(now.timestamp()))
                .filter(api_token::Column::UserId.in_subquery(active_user_ids()))
                .find_also_related(user_identity::Entity)
                .filter(user_identity::Column::Transport.eq("http"))
                .one(&self.db)
                .await?
        } else {
            None
        };

        let candidate_hash = parsed
            .map(|(_, hash)| hash)
            .unwrap_or_else(|| Sha256::digest(credential.as_bytes()).into());
        let stored_hash = row
            .as_ref()
            .and_then(|(token, _)| <[u8; 32]>::try_from(token.secret_hash.as_slice()).ok())
            .unwrap_or([0_u8; 32]);
        let verified = bool::from(candidate_hash.ct_eq(&stored_hash));

        match (verified, row) {
            (true, Some((_, Some(identity)))) => Ok(Principal::new(
                Transport::new("http").expect("http transport is valid"),
                ExternalId::new(identity.external_id)
                    .map_err(|_| ApiTokenError::InvalidStoredValue)?,
            )),
            _ => Err(ApiTokenError::AuthenticationFailed),
        }
    }
}

impl TryFrom<api_token::Model> for ApiTokenMetadata {
    type Error = ApiTokenError;

    fn try_from(row: api_token::Model) -> Result<Self, Self::Error> {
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
    Database(#[from] sea_orm::DbErr),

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
        let directory = crate::test_folders::tempdir().unwrap();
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
