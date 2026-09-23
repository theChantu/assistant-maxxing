use std::fmt;

use chrono::{DateTime, NaiveTime, Utc};
use chrono_tz::Tz;
use thiserror::Error;
use uuid::Uuid;

use crate::{identity::UserId, todo::TodoId, transport::DeliveryTarget};

pub(crate) mod store;
pub(crate) mod worker;

pub(crate) const MIN_DAILY_LIMIT: u8 = 1;
pub(crate) const MAX_DAILY_LIMIT: u8 = 3;
pub(crate) const MIN_INTERVAL_HOURS: i64 = 6;
pub(crate) const MAX_GENERATION_ATTEMPTS: u32 = 5;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProactiveSettings {
    pub(crate) enabled: bool,
    pub(crate) quiet_start: NaiveTime,
    pub(crate) quiet_end: NaiveTime,
    pub(crate) daily_limit: u8,
    pub(crate) snoozed_until: Option<DateTime<Utc>>,
    pub(crate) delivery_target: Option<DeliveryTarget>,
}

impl fmt::Debug for ProactiveSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProactiveSettings")
            .field("enabled", &self.enabled)
            .field("quiet_start", &self.quiet_start)
            .field("quiet_end", &self.quiet_end)
            .field("daily_limit", &self.daily_limit)
            .field("snoozed_until", &self.snoozed_until)
            .field(
                "delivery_target",
                &self.delivery_target.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProactiveReason {
    Overdue,
    HighDueSoon,
}

impl ProactiveReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Overdue => "overdue",
            Self::HighDueSoon => "high_due_soon",
        }
    }

    pub(crate) const fn detail(self) -> &'static str {
        match self {
            Self::Overdue => "An open medium- or high-priority todo is overdue.",
            Self::HighDueSoon => "An open high-priority todo is due within 24 hours.",
        }
    }
}

#[derive(Clone)]
pub(crate) struct ProactiveClaim {
    pub(crate) run_id: Uuid,
    pub(crate) user_id: UserId,
    pub(crate) todo_id: TodoId,
    pub(crate) todo_revision: u64,
    pub(crate) todo_title: String,
    pub(crate) priority: String,
    pub(crate) due_at: DateTime<Utc>,
    pub(crate) reason: ProactiveReason,
    pub(crate) timezone: Tz,
    pub(crate) model_alias: String,
    pub(crate) claim_token: Uuid,
    pub(crate) attempt: u32,
}

impl fmt::Debug for ProactiveClaim {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProactiveClaim")
            .field("run_id", &self.run_id)
            .field("user_id", &self.user_id)
            .field("todo_id", &self.todo_id)
            .field("todo_revision", &self.todo_revision)
            .field("todo_title", &"[REDACTED]")
            .field("priority", &self.priority)
            .field("due_at", &self.due_at)
            .field("reason", &self.reason)
            .field("timezone", &self.timezone)
            .field("model_alias", &"[REDACTED]")
            .field("claim_token", &"[REDACTED]")
            .field("attempt", &self.attempt)
            .finish()
    }
}

pub(crate) fn is_quiet(time: NaiveTime, start: NaiveTime, end: NaiveTime) -> bool {
    if start < end {
        time >= start && time < end
    } else {
        time >= start || time < end
    }
}

#[derive(Debug, Error)]
pub(crate) enum ProactiveError {
    #[error("proactive database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("proactive database operation failed")]
    Orm(#[from] sea_orm::DbErr),
    #[error("proactive check-ins are unavailable")]
    Unavailable,
    #[error("proactive setting is invalid")]
    InvalidSetting,
    #[error("proactive operation is forbidden")]
    Forbidden,
    #[error("stored proactive value is invalid: {0}")]
    InvalidStoredValue(&'static str),
    #[error("stored proactive timestamp is invalid")]
    InvalidTimestamp,
    #[error("stored proactive ID is invalid")]
    InvalidId(#[from] uuid::Error),
    #[error("stored proactive delivery target is invalid")]
    InvalidDeliveryTarget(#[from] crate::transport::TransportValueError),
    #[error("proactive run transition conflict")]
    TransitionConflict,
    #[error("proactive model catalog operation failed")]
    Catalog(#[from] crate::model::catalog::CatalogError),
    #[error("proactive identity lookup failed")]
    Identity(#[source] crate::identity::IdentityError),
}
