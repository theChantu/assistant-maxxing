use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use thiserror::Error;
use uuid::Uuid;

use crate::transport::{ExternalId, Principal, Transport};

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
                UPDATE reminders
                SET status = 'pending', attempt_count = attempt_count - 1,
                    claimed_at_unix = NULL, last_error = NULL
                WHERE user_id = ? AND status = 'processing' AND attempt_count > 0
                "#,
                target_id,
            )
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
}

#[cfg(test)]
mod tests {
    use crate::{
        reminder::{NewReminder, ReminderStatus, store::ReminderStore},
        storage::connect_with_options,
        transport::{DeliveryTarget, ExternalId, Principal, Transport},
    };
    use chrono::{TimeDelta, TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use super::{IdentityError, IdentityStore, UserRole, UserStatus};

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
        let claim = reminder_store
            .claim_due(now + TimeDelta::hours(1), now)
            .await
            .unwrap()
            .unwrap();

        store
            .disable_user(admin.id, member.id, now)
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
        assert_eq!(paused.attempt_count, 0);
        assert!(!reminder_store.is_deliverable(&claim).await.unwrap());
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
