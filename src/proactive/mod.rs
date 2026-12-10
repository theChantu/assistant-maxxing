use std::fmt;

use chrono::{DateTime, NaiveTime, TimeDelta, Utc};
use chrono_tz::Tz;
use thiserror::Error;
use uuid::Uuid;

use crate::{follow_up::FollowUpId, identity::UserId, todo::TodoId, transport::DeliveryTarget};

pub(crate) mod commands;
pub(crate) mod presentation;
pub(crate) mod section;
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
    FollowUp,
}

impl ProactiveReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Overdue => "overdue",
            Self::HighDueSoon => "high_due_soon",
            Self::FollowUp => "follow_up",
        }
    }

    pub(crate) const fn detail(self) -> &'static str {
        match self {
            Self::Overdue => "An open medium- or high-priority todo is overdue.",
            Self::HighDueSoon => "An open high-priority todo is due within 24 hours.",
            Self::FollowUp => "The owner asked to be checked in with about this.",
        }
    }
}

/// What a check-in is about.
#[derive(Clone)]
pub(crate) enum ProactiveSubject {
    Todo {
        id: TodoId,
        revision: u64,
        title: String,
        priority: String,
        due_at: DateTime<Utc>,
    },
    FollowUp {
        id: FollowUpId,
        topic: String,
        note: String,
        check_in_at: DateTime<Utc>,
    },
}

impl fmt::Debug for ProactiveSubject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Todo {
                id,
                revision,
                priority,
                due_at,
                ..
            } => formatter
                .debug_struct("Todo")
                .field("id", id)
                .field("revision", revision)
                .field("title", &"[REDACTED]")
                .field("priority", priority)
                .field("due_at", due_at)
                .finish(),
            Self::FollowUp {
                id, check_in_at, ..
            } => formatter
                .debug_struct("FollowUp")
                .field("id", id)
                .field("topic", &"[REDACTED]")
                .field("note", &"[REDACTED]")
                .field("check_in_at", check_in_at)
                .finish(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct ProactiveClaim {
    pub(crate) run_id: Uuid,
    pub(crate) user_id: UserId,
    pub(crate) subject: ProactiveSubject,
    pub(crate) reason: ProactiveReason,
    pub(crate) timezone: Tz,
    pub(crate) model_alias: String,
    pub(crate) claim_token: Uuid,
    pub(crate) attempt: u32,
    /// Whether the owner's week has been hard, so the message should be especially gentle. Never
    /// shown to the owner or logged.
    pub(crate) gentle: bool,
    /// Moments that may relate to a follow-up's topic, which the message may mention.
    pub(crate) related_moments: Vec<crate::moment::Moment>,
}

impl fmt::Debug for ProactiveClaim {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProactiveClaim")
            .field("run_id", &self.run_id)
            .field("user_id", &self.user_id)
            .field("subject", &self.subject)
            .field("reason", &self.reason)
            .field("timezone", &self.timezone)
            .field("model_alias", &"[REDACTED]")
            .field("claim_token", &"[REDACTED]")
            .field("attempt", &self.attempt)
            .finish()
    }
}

/// A check-in recently delivered to the owner, so the assistant understands a reply to it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RecentCheckIn {
    pub(crate) sent_at: DateTime<Utc>,
    /// The follow-up topic or todo title the check-in was about.
    pub(crate) about: String,
    pub(crate) message: String,
}

impl fmt::Debug for RecentCheckIn {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RecentCheckIn")
            .field("sent_at", &self.sent_at)
            .field("about", &"[REDACTED]")
            .field("message", &"[REDACTED]")
            .finish()
    }
}

pub(crate) const RECENT_CHECK_IN_WINDOW: TimeDelta = TimeDelta::hours(24);
pub(crate) const MAX_RECENT_CHECK_INS: u64 = 3;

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
    Orm(#[from] sea_orm::DbErr),
    #[error(transparent)]
    Mood(#[from] crate::mood::MoodError),
    #[error(transparent)]
    Moment(#[from] crate::moment::MomentError),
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
