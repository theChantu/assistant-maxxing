use chrono::{DateTime, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    sea_query::{Alias, Expr, Func},
};
#[cfg(test)]
use sqlx::SqlitePool;
use thiserror::Error;

use crate::{
    entity::{query::active_user_ids, user_setting},
    identity::UserId,
};

const BASE_PROMPT: &str = "You are a helpful personal assistant. Respond clearly and concisely.";
const BALANCED_INSTRUCTION: &str = "";
const WARM_INSTRUCTION: &str = "Use a warm and reassuring tone. Acknowledge feelings briefly when relevant, without becoming effusive, verbose, or using canned enthusiasm.";
const DIRECT_INSTRUCTION: &str = "Be direct and compact. Lead with the answer or next action, minimize social padding, and remain respectful rather than cold. Do not use canned enthusiasm.";
const LOW_ENERGY_INSTRUCTION: &str = "The user explicitly enabled temporary low-energy mode. Keep responses short and gentle. Offer at most one manageable next step unless the user asks for more. Do not create urgency, guilt, pressure, unsolicited task lists, or motivational coaching. Treat this only as a temporary interaction preference, never as a fact to remember.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompanionProfile {
    Balanced,
    Warm,
    Direct,
}

impl CompanionProfile {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Warm => "warm",
            Self::Direct => "direct",
        }
    }

    const fn instruction(self) -> &'static str {
        match self {
            Self::Balanced => BALANCED_INSTRUCTION,
            Self::Warm => WARM_INSTRUCTION,
            Self::Direct => DIRECT_INSTRUCTION,
        }
    }
}

impl TryFrom<&str> for CompanionProfile {
    type Error = BehaviorError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "balanced" => Ok(Self::Balanced),
            "warm" => Ok(Self::Warm),
            "direct" => Ok(Self::Direct),
            _ => Err(BehaviorError::InvalidProfile),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BehaviorSettings {
    pub(crate) profile: CompanionProfile,
    pub(crate) low_energy_until: Option<DateTime<Utc>>,
}

impl BehaviorSettings {
    pub(crate) fn low_energy_active(&self, now: DateTime<Utc>) -> bool {
        self.low_energy_until.is_some_and(|until| until > now)
    }

    pub(crate) fn system_prompt(&self, now: DateTime<Utc>) -> String {
        let mut prompt = BASE_PROMPT.to_owned();
        let profile_instruction = self.profile.instruction();
        if !profile_instruction.is_empty() {
            prompt.push(' ');
            prompt.push_str(profile_instruction);
        }
        if self.low_energy_active(now) {
            prompt.push(' ');
            prompt.push_str(LOW_ENERGY_INSTRUCTION);
        }
        prompt
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BehaviorStore {
    db: DatabaseConnection,
}

impl BehaviorStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    pub(crate) async fn settings(
        &self,
        user_id: UserId,
    ) -> Result<BehaviorSettings, BehaviorError> {
        let row = user_setting::Entity::find_by_id(user_id.as_i64())
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .one(&self.db)
            .await?
            .ok_or(BehaviorError::Forbidden)?;
        settings_from_row(&row)
    }

    pub(crate) async fn set_profile(
        &self,
        user_id: UserId,
        profile: CompanionProfile,
        now: DateTime<Utc>,
    ) -> Result<(), BehaviorError> {
        let result = user_setting::Entity::update_many()
            .col_expr(
                user_setting::Column::CompanionProfile,
                Expr::value(profile.as_str()),
            )
            .col_expr(
                user_setting::Column::UpdatedAtUnix,
                Func::cust(Alias::new("MAX"))
                    .arg(Expr::col(user_setting::Column::UpdatedAtUnix))
                    .arg(now.timestamp())
                    .into(),
            )
            .filter(user_setting::Column::UserId.eq(user_id.as_i64()))
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .exec(&self.db)
            .await?;
        require_updated(result.rows_affected)
    }

    pub(crate) async fn set_low_energy_until(
        &self,
        user_id: UserId,
        until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<(), BehaviorError> {
        if until.is_some_and(|until| until <= now) {
            return Err(BehaviorError::InvalidDuration);
        }
        let result = user_setting::Entity::update_many()
            .col_expr(
                user_setting::Column::LowEnergyUntilUnix,
                Expr::value(until.map(|value| value.timestamp())),
            )
            .col_expr(
                user_setting::Column::UpdatedAtUnix,
                Func::cust(Alias::new("MAX"))
                    .arg(Expr::col(user_setting::Column::UpdatedAtUnix))
                    .arg(now.timestamp())
                    .into(),
            )
            .filter(user_setting::Column::UserId.eq(user_id.as_i64()))
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .exec(&self.db)
            .await?;
        require_updated(result.rows_affected)
    }

    pub(crate) async fn reset(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<(), BehaviorError> {
        let result = user_setting::Entity::update_many()
            .col_expr(
                user_setting::Column::CompanionProfile,
                Expr::value(CompanionProfile::Balanced.as_str()),
            )
            .col_expr(
                user_setting::Column::LowEnergyUntilUnix,
                Expr::value(None::<i64>),
            )
            .col_expr(
                user_setting::Column::UpdatedAtUnix,
                Func::cust(Alias::new("MAX"))
                    .arg(Expr::col(user_setting::Column::UpdatedAtUnix))
                    .arg(now.timestamp())
                    .into(),
            )
            .filter(user_setting::Column::UserId.eq(user_id.as_i64()))
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .exec(&self.db)
            .await?;
        require_updated(result.rows_affected)
    }
}

fn settings_from_row(row: &user_setting::Model) -> Result<BehaviorSettings, BehaviorError> {
    Ok(BehaviorSettings {
        profile: CompanionProfile::try_from(row.companion_profile.as_str())?,
        low_energy_until: row
            .low_energy_until_unix
            .map(|value| DateTime::from_timestamp(value, 0).ok_or(BehaviorError::InvalidTimestamp))
            .transpose()?,
    })
}

fn require_updated(rows_affected: u64) -> Result<(), BehaviorError> {
    match rows_affected {
        1 => Ok(()),
        _ => Err(BehaviorError::Forbidden),
    }
}

#[derive(Debug, Error)]
pub(crate) enum BehaviorError {
    #[error("behavior database operation failed")]
    Orm(#[from] sea_orm::DbErr),
    #[error("companion profile is invalid")]
    InvalidProfile,
    #[error("low-energy duration is invalid")]
    InvalidDuration,
    #[error("stored behavior timestamp is invalid")]
    InvalidTimestamp,
    #[error("behavior settings are unavailable")]
    Forbidden,
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        identity::IdentityStore, storage::connect_with_options, transport::test_principal,
    };

    use super::*;

    #[tokio::test]
    async fn profiles_and_temporary_low_energy_mode_are_owner_scoped() {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let now = Utc.with_ymd_and_hms(2026, 9, 23, 12, 0, 0).unwrap();
        let user = identities
            .bootstrap_admin(&test_principal("behavior-owner"), chrono_tz::UTC, now)
            .await
            .unwrap();
        let store = BehaviorStore::new(pool.clone());

        let defaults = store.settings(user.id).await.unwrap();
        assert_eq!(defaults.profile, CompanionProfile::Balanced);
        assert!(!defaults.low_energy_active(now));
        assert_eq!(defaults.system_prompt(now), BASE_PROMPT);

        store
            .set_profile(user.id, CompanionProfile::Direct, now)
            .await
            .unwrap();
        let until = now + TimeDelta::hours(4);
        store
            .set_low_energy_until(user.id, Some(until), now)
            .await
            .unwrap();
        let changed = store.settings(user.id).await.unwrap();
        assert_eq!(changed.profile, CompanionProfile::Direct);
        assert!(changed.low_energy_active(now));
        assert!(
            changed
                .system_prompt(now)
                .contains("at most one manageable next step")
        );
        assert!(!changed.low_energy_active(until));

        store.reset(user.id, until).await.unwrap();
        assert_eq!(store.settings(user.id).await.unwrap(), defaults);
        assert!(matches!(
            store.set_low_energy_until(user.id, Some(now), now).await,
            Err(BehaviorError::InvalidDuration)
        ));
        let other_id = UserId::from_i64(user.id.as_i64() + 1);
        assert!(matches!(
            store.settings(other_id).await,
            Err(BehaviorError::Forbidden)
        ));
        assert!(matches!(
            store
                .set_profile(other_id, CompanionProfile::Warm, now)
                .await,
            Err(BehaviorError::Forbidden)
        ));
    }
}
