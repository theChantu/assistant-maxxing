use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use thiserror::Error;
use uuid::Uuid;

use crate::transport::{DeliveryTarget, ExternalId, Principal, Transport};

const INVITE_LIFETIME: TimeDelta = TimeDelta::hours(24);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct UserId(i64);

impl UserId {
    pub(crate) const fn from_i64(value: i64) -> Self {
        Self(value)
    }

    pub(crate) const fn as_i64(self) -> i64 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct User {
    pub(crate) id: UserId,
    pub(crate) identity_id: String,
    pub(crate) principal: Principal,
    pub(crate) role: UserRole,
    pub(crate) status: UserStatus,
    pub(crate) timezone: Tz,
}

impl User {
    pub(crate) const fn is_active(&self) -> bool {
        matches!(self.status, UserStatus::Active)
    }

    pub(crate) const fn is_admin(&self) -> bool {
        matches!(self.role, UserRole::Admin)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UserRole {
    Admin,
    Member,
}

impl TryFrom<&str> for UserRole {
    type Error = IdentityError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "admin" => Ok(Self::Admin),
            "member" => Ok(Self::Member),
            value => Err(IdentityError::InvalidRole(value.to_owned())),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UserStatus {
    Active,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecutionClaim {
    Claimed,
    Replay,
    Conflict,
}

impl UserStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Disabled => "disabled",
        }
    }
}

impl TryFrom<&str> for UserStatus {
    type Error = IdentityError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "active" => Ok(Self::Active),
            "disabled" => Ok(Self::Disabled),
            value => Err(IdentityError::InvalidStatus(value.to_owned())),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct IdentityStore {
    pool: SqlitePool,
}

impl IdentityStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn bootstrap_admin(
        &self,
        principal: &Principal,
        timezone: Tz,
        now: DateTime<Utc>,
    ) -> Result<User, IdentityError> {
        let transport = principal.transport.as_str();
        let external_id = principal.external_id.as_str();
        let now_unix = now.timestamp();
        let timezone = timezone.name();
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing_user_id = sqlx::query_scalar!(
            r#"
            SELECT user_id AS "user_id!"
            FROM user_identities
            WHERE transport = ? AND external_id = ?
            "#,
            transport,
            external_id,
        )
        .fetch_optional(&mut *transaction)
        .await?;

        let user_id = if let Some(user_id) = existing_user_id {
            sqlx::query!(
                r#"
                UPDATE users
                SET role = 'admin', status = 'active', updated_at_unix = ?
                WHERE id = ?
                "#,
                now_unix,
                user_id,
            )
            .execute(&mut *transaction)
            .await?;

            sqlx::query!(
                r#"
                INSERT INTO user_settings (user_id, timezone, created_at_unix, updated_at_unix)
                VALUES (?, ?, ?, ?)
                ON CONFLICT (user_id) DO NOTHING
                "#,
                user_id,
                timezone,
                now_unix,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;

            user_id
        } else {
            let result = sqlx::query!(
                r#"
                INSERT INTO users (role, status, created_at_unix, updated_at_unix)
                VALUES ('admin', 'active', ?, ?)
                "#,
                now_unix,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;
            let user_id = result.last_insert_rowid();

            sqlx::query!(
                r#"
                INSERT INTO user_identities (id, user_id, transport, external_id, created_at_unix)
                VALUES (?, ?, ?, ?, ?)
                "#,
                Uuid::new_v4().to_string(),
                user_id,
                transport,
                external_id,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query!(
                r#"
                INSERT INTO user_settings (user_id, timezone, created_at_unix, updated_at_unix)
                VALUES (?, ?, ?, ?)
                "#,
                user_id,
                timezone,
                now_unix,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;

            user_id
        };

        transaction.commit().await?;
        self.resolve_principal(principal)
            .await?
            .ok_or(IdentityError::UserMissing(UserId(user_id)))
    }

    pub(crate) async fn resolve_principal(
        &self,
        principal: &Principal,
    ) -> Result<Option<User>, IdentityError> {
        let transport = principal.transport.as_str();
        let external_id = principal.external_id.as_str();
        let row = sqlx::query_as!(
            UserRow,
            r#"
            SELECT
                users.id,
                user_identities.id AS identity_id,
                user_identities.transport,
                user_identities.external_id,
                users.role,
                users.status,
                user_settings.timezone
            FROM users
            JOIN user_identities ON user_identities.user_id = users.id
            JOIN user_settings ON user_settings.user_id = users.id
            WHERE user_identities.transport = ?
                AND user_identities.external_id = ?
            "#,
            transport,
            external_id,
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(User::try_from).transpose()
    }

    pub(crate) async fn owned_delivery_target(
        &self,
        user_id: UserId,
        transport: &Transport,
    ) -> Result<Option<DeliveryTarget>, IdentityError> {
        let user_id = user_id.as_i64();
        let transport_value = transport.as_str();
        let external_id = sqlx::query_scalar!(
            r#"
            SELECT user_identities.external_id
            FROM user_identities
            JOIN users ON users.id = user_identities.user_id
            WHERE user_identities.user_id = ?
                AND user_identities.transport = ?
                AND users.status = 'active'
            "#,
            user_id,
            transport_value,
        )
        .fetch_optional(&self.pool)
        .await?;

        external_id
            .map(ExternalId::new)
            .transpose()
            .map(|address| address.map(|address| DeliveryTarget::new(transport.clone(), address)))
            .map_err(IdentityError::from)
    }

    pub(crate) async fn owns_delivery_target(
        &self,
        user_id: UserId,
        target: &DeliveryTarget,
    ) -> Result<bool, IdentityError> {
        let user_id = user_id.as_i64();
        let transport = target.transport.as_str();
        let external_id = target.address.as_str();
        sqlx::query_scalar!(
            r#"
            SELECT EXISTS(
                SELECT 1
                FROM user_identities
                JOIN users ON users.id = user_identities.user_id
                WHERE user_identities.user_id = ?
                    AND user_identities.transport = ?
                    AND user_identities.external_id = ?
                    AND users.status = 'active'
            ) AS "owned!: bool"
            "#,
            user_id,
            transport,
            external_id,
        )
        .fetch_one(&self.pool)
        .await
        .map_err(IdentityError::from)
    }

    pub(crate) async fn claim_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        payload_sha256: &str,
        command_class: &str,
        now: DateTime<Utc>,
    ) -> Result<ExecutionClaim, IdentityError> {
        let user_id = user.id.as_i64();
        let identity_id = &user.identity_id;
        let idempotency_key_sha256 = hash_idempotency_key(idempotency_key);
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query!(
            r#"
            SELECT payload_sha256, command_class
            FROM execution_receipts
            WHERE identity_id = ? AND idempotency_key_sha256 = ?
            "#,
            identity_id,
            idempotency_key_sha256,
        )
        .fetch_optional(&mut *transaction)
        .await?;

        let claim = if let Some(existing) = existing {
            if existing.payload_sha256 == payload_sha256 && existing.command_class == command_class
            {
                ExecutionClaim::Replay
            } else {
                ExecutionClaim::Conflict
            }
        } else {
            let inserted = sqlx::query!(
                r#"
                INSERT INTO execution_receipts (
                    identity_id, identity_transport, idempotency_key_sha256,
                    payload_sha256, command_class, status, started_at_unix, terminal_at_unix
                )
                SELECT ?, user_identities.transport, ?, ?, ?, 'running', ?, NULL
                FROM user_identities
                JOIN users ON users.id = user_identities.user_id
                WHERE user_identities.id = ?
                    AND user_identities.user_id = ?
                    AND users.status = 'active'
                "#,
                identity_id,
                idempotency_key_sha256,
                payload_sha256,
                command_class,
                now.timestamp(),
                identity_id,
                user_id,
            )
            .execute(&mut *transaction)
            .await?;
            if inserted.rows_affected() != 1 {
                return Err(IdentityError::Forbidden);
            }
            ExecutionClaim::Claimed
        };
        transaction.commit().await?;
        Ok(claim)
    }

    pub(crate) async fn complete_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        self.finish_execution(user, idempotency_key, "completed", now)
            .await
    }

    pub(crate) async fn fail_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        self.finish_execution(user, idempotency_key, "failed", now)
            .await
    }

    async fn finish_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        status: &str,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        match status {
            "completed" | "failed" => {}
            _ => return Err(IdentityError::InvalidReceiptState),
        }
        let idempotency_key_sha256 = hash_idempotency_key(idempotency_key);
        let result = sqlx::query!(
            r#"
            UPDATE execution_receipts
            SET status = ?, terminal_at_unix = MAX(started_at_unix, ?)
            WHERE identity_id = ? AND idempotency_key_sha256 = ?
            "#,
            status,
            now.timestamp(),
            user.identity_id,
            idempotency_key_sha256,
        )
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(IdentityError::InvalidReceiptState)
        }
    }

    pub(crate) async fn release_execution(
        &self,
        user: &User,
        idempotency_key: &str,
    ) -> Result<(), IdentityError> {
        let idempotency_key_sha256 = hash_idempotency_key(idempotency_key);
        sqlx::query!(
            r#"
            DELETE FROM execution_receipts
            WHERE identity_id = ? AND idempotency_key_sha256 = ? AND status = 'running'
            "#,
            user.identity_id,
            idempotency_key_sha256,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn is_ready(&self) -> Result<(), IdentityError> {
        sqlx::query_scalar::<_, i64>("SELECT 1")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    pub(crate) async fn create_invite(
        &self,
        creator: UserId,
        now: DateTime<Utc>,
    ) -> Result<InviteCode, IdentityError> {
        let token = Uuid::new_v4().simple().to_string();
        let token_hash = hash_token(&token);
        let id = Uuid::new_v4().to_string();
        let created_at_unix = now.timestamp();
        let expires_at = now + INVITE_LIFETIME;
        let expires_at_unix = expires_at.timestamp();
        let creator_id = creator.as_i64();
        let result = sqlx::query!(
            r#"
            INSERT INTO invite_codes (
                id,
                token_hash,
                created_by_user_id,
                expires_at_unix,
                redeemed_by_user_id,
                redeemed_at_unix,
                created_at_unix
            )
            SELECT ?, ?, ?, ?, NULL, NULL, ?
            FROM users
            WHERE id = ? AND role = 'admin' AND status = 'active'
            "#,
            id,
            token_hash,
            creator_id,
            expires_at_unix,
            created_at_unix,
            creator_id,
        )
        .execute(&self.pool)
        .await?;

        if result.rows_affected() != 1 {
            return Err(IdentityError::Forbidden);
        }

        Ok(InviteCode { token, expires_at })
    }

    pub(crate) async fn link_principal(
        &self,
        user_id: UserId,
        principal: &Principal,
        now: DateTime<Utc>,
    ) -> Result<User, IdentityError> {
        let user_id_value = user_id.as_i64();
        let transport = principal.transport.as_str();
        let external_id = principal.external_id.as_str();
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query!(
            r#"
            SELECT user_id, transport, external_id
            FROM user_identities
            WHERE (transport = ? AND external_id = ?)
                OR (user_id = ? AND transport = ?)
            "#,
            transport,
            external_id,
            user_id_value,
            transport,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(existing) = existing {
            if existing.user_id != user_id_value
                || existing.transport != transport
                || existing.external_id != external_id
            {
                return Err(IdentityError::AlreadyRegistered);
            }
            transaction.commit().await?;
            return self
                .resolve_principal(principal)
                .await?
                .ok_or(IdentityError::UserMissing(user_id));
        }

        let identity_id = Uuid::new_v4().to_string();
        let result = sqlx::query!(
            r#"
            INSERT INTO user_identities (id, user_id, transport, external_id, created_at_unix)
            SELECT ?, id, ?, ?, ?
            FROM users
            WHERE id = ? AND status = 'active'
            "#,
            identity_id,
            transport,
            external_id,
            now.timestamp(),
            user_id_value,
        )
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() != 1 {
            return Err(IdentityError::Forbidden);
        }
        transaction.commit().await?;
        self.resolve_principal(principal)
            .await?
            .ok_or(IdentityError::UserMissing(user_id))
    }

    pub(crate) async fn redeem_invite(
        &self,
        principal: &Principal,
        token: &str,
        timezone: Tz,
        now: DateTime<Utc>,
    ) -> Result<User, IdentityError> {
        let transport = principal.transport.as_str();
        let external_id = principal.external_id.as_str();
        let token_hash = hash_token(token);
        let now_unix = now.timestamp();
        let timezone = timezone.name();
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query_scalar!(
            r#"
            SELECT user_id AS "user_id!"
            FROM user_identities
            WHERE transport = ? AND external_id = ?
            "#,
            transport,
            external_id,
        )
        .fetch_optional(&mut *transaction)
        .await?;

        if existing.is_some() {
            return Err(IdentityError::AlreadyRegistered);
        }

        let claimed = sqlx::query!(
            r#"
            UPDATE invite_codes
            SET redeemed_at_unix = ?
            WHERE token_hash = ?
                AND redeemed_at_unix IS NULL
                AND expires_at_unix > ?
            "#,
            now_unix,
            token_hash,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;

        if claimed.rows_affected() != 1 {
            transaction.rollback().await?;
            return Err(IdentityError::InvalidInvite);
        }

        let result = sqlx::query!(
            r#"
            INSERT INTO users (role, status, created_at_unix, updated_at_unix)
            VALUES ('member', 'active', ?, ?)
            "#,
            now_unix,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        let user_id = result.last_insert_rowid();
        sqlx::query!(
            r#"
            INSERT INTO user_identities (id, user_id, transport, external_id, created_at_unix)
            VALUES (?, ?, ?, ?, ?)
            "#,
            Uuid::new_v4().to_string(),
            user_id,
            transport,
            external_id,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r#"
            INSERT INTO user_settings (user_id, timezone, created_at_unix, updated_at_unix)
            VALUES (?, ?, ?, ?)
            "#,
            user_id,
            timezone,
            now_unix,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r#"
            UPDATE invite_codes
            SET redeemed_by_user_id = ?
            WHERE token_hash = ? AND redeemed_at_unix = ?
            "#,
            user_id,
            token_hash,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;
        self.resolve_principal(principal)
            .await?
            .ok_or(IdentityError::UserMissing(UserId(user_id)))
    }

    pub(crate) async fn disable_user(
        &self,
        actor: UserId,
        target: UserId,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        if actor == target {
            return Err(IdentityError::Forbidden);
        }

        let actor_id = actor.as_i64();
        let target_id = target.as_i64();
        let now_unix = now.timestamp();
        let disabled = UserStatus::Disabled.as_str();
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = sqlx::query!(
            r#"
            UPDATE users
            SET status = ?, updated_at_unix = ?
            WHERE id = ?
                AND EXISTS (
                    SELECT 1
                    FROM users AS actor
                    WHERE actor.id = ?
                        AND actor.role = 'admin'
                        AND actor.status = 'active'
                )
            "#,
            disabled,
            now_unix,
            target_id,
            actor_id,
        )
        .execute(&mut *transaction)
        .await?;

        if result.rows_affected() == 1 {
            sqlx::query!(
                r#"
                UPDATE delivery_outbox
                SET status = 'cancelled', claim_token = NULL, claimed_at_unix = NULL,
                    terminal_at_unix = ?, failure_kind = NULL
                WHERE user_id = ? AND status IN ('pending', 'sending')
                "#,
                now_unix,
                target_id,
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query!(
                r#"
                UPDATE delivery_attempts
                SET status = 'interrupted', finished_at_unix = ?, failure_kind = 'account_disabled'
                WHERE user_id = ? AND status = 'running'
                "#,
                now_unix,
                target_id,
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query!(
                "UPDATE reminders SET status = 'pending' WHERE user_id = ? AND status = 'queued'",
                target_id,
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query!(
                r#"
                UPDATE automation_occurrences
                SET status = 'cancelled', cancelled_at_unix = ?
                WHERE user_id = ? AND status = 'queued'
                "#,
                now_unix,
                target_id,
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query!(
                r#"
                UPDATE memory_extraction_jobs
                SET status = 'cancelled', claim_token = NULL, next_retry_at_unix = NULL,
                    terminal_at_unix = MAX(
                        created_at_unix, COALESCE(claimed_at_unix, created_at_unix), ?
                    ), failure_kind = NULL
                WHERE user_id = ? AND status IN ('pending', 'running')
                "#,
                now_unix,
                target_id,
            )
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                r#"
                UPDATE proactive_runs
                SET status = 'cancelled', next_retry_at_unix = NULL, claim_token = NULL,
                    claimed_at_unix = NULL, terminal_at_unix = ?, failure_kind = NULL
                WHERE user_id = ? AND status IN ('pending', 'running', 'queued')
                "#,
            )
            .bind(now_unix)
            .bind(target_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(())
        } else {
            Err(IdentityError::Forbidden)
        }
    }

    pub(crate) async fn update_timezone(
        &self,
        user_id: UserId,
        timezone: Tz,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        let timezone = timezone.name();
        let result = sqlx::query!(
            r#"
            UPDATE user_settings
            SET timezone = ?, updated_at_unix = ?
            WHERE user_id = ?
                AND EXISTS (
                    SELECT 1 FROM users
                    WHERE users.id = user_settings.user_id AND users.status = 'active'
                )
            "#,
            timezone,
            now_unix,
            user_id,
        )
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(IdentityError::Forbidden)
        }
    }
}

pub(crate) struct InviteCode {
    pub(crate) token: String,
    pub(crate) expires_at: DateTime<Utc>,
}

impl fmt::Debug for InviteCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InviteCode")
            .field("token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Debug)]
struct UserRow {
    id: i64,
    identity_id: String,
    transport: String,
    external_id: String,
    role: String,
    status: String,
    timezone: String,
}

impl TryFrom<UserRow> for User {
    type Error = IdentityError;

    fn try_from(row: UserRow) -> Result<Self, Self::Error> {
        let timezone = row
            .timezone
            .parse()
            .map_err(|_| IdentityError::InvalidTimezone(row.timezone))?;

        Ok(Self {
            id: UserId(row.id),
            identity_id: row.identity_id,
            principal: Principal::new(
                Transport::new(row.transport)?,
                ExternalId::new(row.external_id)?,
            ),
            role: UserRole::try_from(row.role.as_str())?,
            status: UserStatus::try_from(row.status.as_str())?,
            timezone,
        })
    }
}

fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn hash_idempotency_key(key: &str) -> String {
    format!("{:x}", Sha256::digest(key.as_bytes()))
}

#[derive(Debug, Error)]
pub(crate) enum IdentityError {
    #[error("identity database operation failed")]
    Database(#[from] sqlx::Error),

    #[error("stored identity role is invalid")]
    InvalidRole(String),

    #[error("stored identity status is invalid")]
    InvalidStatus(String),

    #[error("stored user timezone is invalid")]
    InvalidTimezone(String),

    #[error(transparent)]
    InvalidPrincipal(#[from] crate::transport::TransportValueError),

    #[error("user {0:?} could not be read back")]
    UserMissing(UserId),

    #[error("operation requires an active administrator")]
    Forbidden,

    #[error("invitation is invalid or expired")]
    InvalidInvite,

    #[error("external identity is already registered")]
    AlreadyRegistered,

    #[error("HTTP execution receipt is invalid")]
    InvalidReceiptState,
}

#[cfg(test)]
mod tests {
    use crate::{
        conversation::store::ConversationStore,
        delivery::store::DeliveryStore,
        memory::{EXTRACTOR_VERSION, MemorySource, store::MemoryStore},
        reminder::{NewReminder, ReminderStatus, store::ReminderStore},
        storage::connect_with_options,
        transport::{DeliveryTarget, ExternalId, OperationId, Principal, SourceEvent, Transport},
    };
    use chrono::{TimeDelta, TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use super::{ExecutionClaim, IdentityError, IdentityStore, UserRole, UserStatus};

    #[tokio::test]
    async fn bootstraps_and_resolves_admin() {
        let store = test_store().await;
        let now = timestamp();
        let owner = principal("123456789");

        let admin = store
            .bootstrap_admin(&owner, chrono_tz::America::New_York, now)
            .await
            .expect("admin should bootstrap");
        let resolved = store
            .resolve_principal(&owner)
            .await
            .expect("identity lookup should succeed")
            .expect("admin should exist");

        assert_eq!(admin, resolved);
        assert_eq!(resolved.role, UserRole::Admin);
        assert_eq!(resolved.status, UserStatus::Active);
        assert_eq!(resolved.timezone, chrono_tz::America::New_York);

        store
            .update_timezone(admin.id, chrono_tz::Europe::London, now)
            .await
            .expect("timezone should update");
        let restarted = store
            .bootstrap_admin(&owner, chrono_tz::UTC, now)
            .await
            .expect("admin should bootstrap again");
        assert_eq!(restarted.timezone, chrono_tz::Europe::London);
    }

    #[tokio::test]
    async fn redeems_single_use_invite() {
        let store = test_store().await;
        let now = timestamp();
        let owner = principal("1");
        let admin = store
            .bootstrap_admin(&owner, chrono_tz::UTC, now)
            .await
            .expect("admin should bootstrap");
        let invite = store
            .create_invite(admin.id, now)
            .await
            .expect("invite should be created");

        let member = store
            .redeem_invite(
                &principal("2"),
                &invite.token,
                chrono_tz::Europe::London,
                now,
            )
            .await
            .expect("invite should redeem");
        let reused = store
            .redeem_invite(&principal("3"), &invite.token, chrono_tz::UTC, now)
            .await
            .expect_err("invite should be single use");

        assert_eq!(member.role, UserRole::Member);
        assert_eq!(member.status, UserStatus::Active);
        assert_eq!(member.timezone, chrono_tz::Europe::London);
        assert!(matches!(reused, IdentityError::InvalidInvite));
    }

    #[tokio::test]
    async fn links_and_resolves_a_second_owned_transport() {
        let store = test_store().await;
        let now = timestamp();
        let admin = store
            .bootstrap_admin(&principal("1"), chrono_tz::UTC, now)
            .await
            .unwrap();
        let http_principal = Principal::new(
            Transport::new("http").unwrap(),
            ExternalId::new("account-token").unwrap(),
        );

        let linked = store
            .link_principal(admin.id, &http_principal, now)
            .await
            .unwrap();
        let resolved = store
            .resolve_principal(&http_principal)
            .await
            .unwrap()
            .unwrap();

        assert_eq!(linked.id, admin.id);
        assert_eq!(resolved.id, admin.id);
        assert_ne!(resolved.identity_id, admin.identity_id);
        let delivery = store
            .owned_delivery_target(resolved.id, &Transport::telegram())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivery.address.as_str(), "1");
        assert!(
            store
                .owns_delivery_target(resolved.id, &delivery)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn execution_receipts_are_atomic_cross_class_and_secret_free() {
        let store = test_store().await;
        let now = timestamp();
        let admin = store
            .bootstrap_admin(&principal("1"), chrono_tz::UTC, now)
            .await
            .unwrap();
        let http_principal = Principal::new(
            Transport::new("http").unwrap(),
            ExternalId::new("http-account").unwrap(),
        );
        let http_user = store
            .link_principal(admin.id, &http_principal, now)
            .await
            .unwrap();
        let hash = "a".repeat(64);

        let (first, second) = tokio::join!(
            store.claim_execution(&http_user, "concurrent-key", &hash, "mutation", now),
            store.claim_execution(&http_user, "concurrent-key", &hash, "mutation", now),
        );
        let concurrent = [first.unwrap(), second.unwrap()];
        assert_eq!(
            concurrent
                .iter()
                .filter(|claim| **claim == ExecutionClaim::Claimed)
                .count(),
            1
        );
        assert_eq!(
            concurrent
                .iter()
                .filter(|claim| **claim == ExecutionClaim::Replay)
                .count(),
            1
        );

        assert_eq!(
            store
                .claim_execution(&http_user, "same-key", &hash, "read", now)
                .await
                .unwrap(),
            ExecutionClaim::Claimed
        );
        store
            .complete_execution(&http_user, "same-key", now)
            .await
            .unwrap();
        assert_eq!(
            store
                .claim_execution(&http_user, "same-key", &hash, "read", now)
                .await
                .unwrap(),
            ExecutionClaim::Replay
        );
        assert_eq!(
            store
                .claim_execution(&http_user, "same-key", &"b".repeat(64), "read", now)
                .await
                .unwrap(),
            ExecutionClaim::Conflict
        );
        assert_eq!(
            store
                .claim_execution(&http_user, "same-key", &hash, "turn", now)
                .await
                .unwrap(),
            ExecutionClaim::Conflict
        );

        assert_eq!(
            store
                .claim_execution(&http_user, "released-key", &hash, "mutation", now)
                .await
                .unwrap(),
            ExecutionClaim::Claimed
        );
        store
            .release_execution(&http_user, "released-key")
            .await
            .unwrap();
        assert_eq!(
            store
                .claim_execution(&http_user, "released-key", &hash, "mutation", now)
                .await
                .unwrap(),
            ExecutionClaim::Claimed
        );
        store
            .fail_execution(&http_user, "released-key", now)
            .await
            .unwrap();

        let terminal_user = store
            .link_principal(
                admin.id,
                &Principal::new(
                    Transport::terminal(),
                    ExternalId::new("local_owner").unwrap(),
                ),
                now,
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .claim_execution(&terminal_user, "terminal-key", &hash, "mutation", now)
                .await
                .unwrap(),
            ExecutionClaim::Claimed
        );
        store
            .complete_execution(&terminal_user, "terminal-key", now)
            .await
            .unwrap();
        assert_eq!(
            store
                .claim_execution(&terminal_user, "terminal-key", &hash, "mutation", now)
                .await
                .unwrap(),
            ExecutionClaim::Replay
        );

        let rows = sqlx::query("PRAGMA table_info(execution_receipts)")
            .fetch_all(&store.pool)
            .await
            .unwrap();
        use sqlx::Row as _;
        let columns = rows
            .iter()
            .map(|row| row.get::<String, _>("name"))
            .collect::<Vec<_>>();
        assert!(!columns.iter().any(|name| {
            name.contains("input")
                || name.contains("output")
                || name.contains("secret")
                || name.contains("result")
        }));
        let persisted = sqlx::query_scalar::<_, String>(
            "SELECT group_concat(identity_id || idempotency_key_sha256 || payload_sha256 || command_class || status) FROM execution_receipts",
        )
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert!(!persisted.contains("same-key"));
        assert!(!persisted.contains("released-key"));
    }

    #[tokio::test]
    async fn execution_receipt_constraints_reject_invalid_hashes_identity_and_state() {
        let store = test_store().await;
        let now = timestamp();
        let telegram_user = store
            .bootstrap_admin(&principal("1"), chrono_tz::UTC, now)
            .await
            .unwrap();
        let http_user = store
            .link_principal(
                telegram_user.id,
                &Principal::new(
                    Transport::new("http").unwrap(),
                    ExternalId::new("http-account").unwrap(),
                ),
                now,
            )
            .await
            .unwrap();
        let valid = "a".repeat(64);

        for (identity_id, key_hash, payload_hash, class, status, terminal) in [
            (
                http_user.identity_id.as_str(),
                "A".repeat(64),
                valid.clone(),
                "read",
                "running",
                None,
            ),
            (
                telegram_user.identity_id.as_str(),
                valid.clone(),
                valid.clone(),
                "read",
                "running",
                None,
            ),
            (
                http_user.identity_id.as_str(),
                "b".repeat(64),
                valid.clone(),
                "invalid",
                "running",
                None,
            ),
            (
                http_user.identity_id.as_str(),
                "c".repeat(64),
                valid.clone(),
                "mutation",
                "completed",
                Some(now.timestamp() - 1),
            ),
        ] {
            let result = sqlx::query(
                "INSERT INTO execution_receipts (identity_id, identity_transport, idempotency_key_sha256, payload_sha256, command_class, status, started_at_unix, terminal_at_unix) VALUES (?, 'http', ?, ?, ?, ?, ?, ?)",
            )
            .bind(identity_id)
            .bind(key_hash)
            .bind(payload_hash)
            .bind(class)
            .bind(status)
            .bind(now.timestamp())
            .bind(terminal)
            .execute(&store.pool)
            .await;
            assert!(result.is_err());
        }
    }

    #[tokio::test]
    async fn allows_only_one_concurrent_invite_redemption() {
        let store = test_store().await;
        let now = timestamp();
        let admin = store
            .bootstrap_admin(&principal("1"), chrono_tz::UTC, now)
            .await
            .expect("admin should bootstrap");
        let invite = store
            .create_invite(admin.id, now)
            .await
            .expect("invite should be created");

        let first_principal = principal("2");
        let second_principal = principal("3");
        let (first, second) = tokio::join!(
            store.redeem_invite(&first_principal, &invite.token, chrono_tz::UTC, now,),
            store.redeem_invite(&second_principal, &invite.token, chrono_tz::UTC, now,),
        );
        let results = [first, second];

        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, Err(IdentityError::InvalidInvite)))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn rejects_expired_invite_and_non_admin_creator() {
        let store = test_store().await;
        let now = timestamp();
        let admin = store
            .bootstrap_admin(&principal("1"), chrono_tz::UTC, now)
            .await
            .expect("admin should bootstrap");
        let invite = store
            .create_invite(admin.id, now)
            .await
            .expect("invite should be created");
        let member = store
            .redeem_invite(&principal("2"), &invite.token, chrono_tz::UTC, now)
            .await
            .expect("invite should redeem");

        let forbidden = store
            .create_invite(member.id, now)
            .await
            .expect_err("member should not create invite");
        let expired_invite = store
            .create_invite(admin.id, now)
            .await
            .expect("invite should be created");
        let expired = store
            .redeem_invite(
                &principal("3"),
                &expired_invite.token,
                chrono_tz::UTC,
                now + TimeDelta::hours(25),
            )
            .await
            .expect_err("expired invite should fail");

        assert!(matches!(forbidden, IdentityError::Forbidden));
        assert!(matches!(expired, IdentityError::InvalidInvite));
    }

    #[tokio::test]
    async fn disables_member_but_not_self() {
        let store = test_store().await;
        let now = timestamp();
        let owner = principal("1");
        let member_principal = principal("2");
        let admin = store
            .bootstrap_admin(&owner, chrono_tz::UTC, now)
            .await
            .expect("admin should bootstrap");
        let invite = store
            .create_invite(admin.id, now)
            .await
            .expect("invite should be created");
        let member = store
            .redeem_invite(&member_principal, &invite.token, chrono_tz::UTC, now)
            .await
            .expect("invite should redeem");
        let reminder_store = ReminderStore::new(store.pool.clone());
        let reminder = NewReminder::new(
            member.id,
            delivery_target("2"),
            "Private reminder",
            now + TimeDelta::hours(1),
            now,
            "disable-test",
        )
        .unwrap();
        reminder_store.insert(&reminder).await.unwrap();
        let delivery_store = DeliveryStore::new(store.pool.clone());
        delivery_store
            .queue_due_reminder(now + TimeDelta::hours(1))
            .await
            .unwrap();
        let claim = delivery_store
            .claim_next(now + TimeDelta::hours(1), now)
            .await
            .unwrap()
            .unwrap();
        let memory_store = MemoryStore::new(store.pool.clone());
        memory_store
            .set_inference_enabled(member.id, true, now)
            .await
            .unwrap();
        for index in 0..2 {
            let content = format!("pending extraction source {index}");
            let event = SourceEvent::new(
                member_principal.transport.clone(),
                member_principal.external_id.clone(),
                OperationId::new(format!("disable-memory-{index}")).unwrap(),
                content.as_bytes(),
            );
            let inbound = ConversationStore::new(store.pool.clone())
                .append_inbound(member.id, &event, &content, now)
                .await
                .unwrap();
            memory_store
                .enqueue_extraction(
                    member.id,
                    &MemorySource::new(inbound.conversation_id, inbound.message_id),
                    EXTRACTOR_VERSION,
                    now,
                )
                .await
                .unwrap();
        }
        memory_store
            .claim_next_extraction_job(now)
            .await
            .unwrap()
            .unwrap();

        let disabled_at = now + TimeDelta::hours(1);
        store
            .disable_user(admin.id, member.id, disabled_at)
            .await
            .expect("admin should disable member");
        let disabled = store
            .resolve_principal(&member_principal)
            .await
            .expect("identity lookup should succeed")
            .expect("member should exist");
        let self_disable = store
            .disable_user(admin.id, admin.id, now)
            .await
            .expect_err("admin should not disable self");

        assert!(!disabled.is_active());
        let paused = reminder_store
            .find(member.id, reminder.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paused.status, ReminderStatus::Pending);
        assert!(!delivery_store.is_deliverable(&claim).await.unwrap());
        let extraction_jobs = sqlx::query_as::<
            _,
            (
                String,
                Option<String>,
                Option<i64>,
                Option<i64>,
                Option<String>,
            ),
        >(
            r#"SELECT status, claim_token, next_retry_at_unix, terminal_at_unix, failure_kind
               FROM memory_extraction_jobs WHERE user_id = ? ORDER BY id"#,
        )
        .bind(member.id.as_i64())
        .fetch_all(&store.pool)
        .await
        .unwrap();
        assert_eq!(extraction_jobs.len(), 2);
        assert!(extraction_jobs.iter().all(|job| {
            job.0 == "cancelled"
                && job.1.is_none()
                && job.2.is_none()
                && job.3.is_some_and(|terminal| terminal >= now.timestamp())
                && job.4.is_none()
        }));
        assert!(matches!(self_disable, IdentityError::Forbidden));
    }

    #[test]
    fn redacts_invite_token_from_debug_output() {
        let invite = super::InviteCode {
            token: "secret-invite-token".to_owned(),
            expires_at: timestamp(),
        };

        let output = format!("{invite:?}");

        assert!(!output.contains("secret-invite-token"));
        assert!(output.contains("[REDACTED]"));
    }

    async fn test_store() -> IdentityStore {
        let directory = tempfile::tempdir().expect("temp directory should be created");
        let path = directory.keep().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options)
            .await
            .expect("database should connect");

        IdentityStore::new(pool)
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0)
            .single()
            .expect("timestamp should be valid")
    }

    fn principal(id: &str) -> Principal {
        Principal::new(Transport::telegram(), ExternalId::new(id).unwrap())
    }

    fn delivery_target(address: &str) -> DeliveryTarget {
        DeliveryTarget::new(Transport::telegram(), ExternalId::new(address).unwrap())
    }
}
