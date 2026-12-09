//! Follow-ups: owner-approved check-ins about something that matters to them, such as "how did the
//! interview go?". A follow-up is asked at most once, by a proactive run, within the owner's
//! check-in policy. One that cannot be asked within [`EXPIRY`] of its time expires unsent.

use std::{fmt, str::FromStr};

use chrono::{DateTime, TimeDelta, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::identity::UserId;

pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod presentation;
pub(crate) mod store;
pub(crate) mod tools;

pub(crate) const MAX_TOPIC_BYTES: usize = 120;
pub(crate) const MAX_NOTE_BYTES: usize = 500;
pub(crate) const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;
/// Enforced by the `follow_ups_limit` trigger.
#[cfg(test)]
pub(crate) const MAX_SCHEDULED: usize = 20;
pub(crate) const MAX_SETTLED_LISTED: u64 = 10;
pub(crate) const MIN_LEAD: TimeDelta = TimeDelta::minutes(10);
pub(crate) const MAX_LEAD: TimeDelta = TimeDelta::days(30);
pub(crate) const EXPIRY: TimeDelta = TimeDelta::hours(48);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct FollowUpId(Uuid);

impl FollowUpId {
    pub(crate) fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for FollowUpId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl fmt::Debug for FollowUpId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for FollowUpId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FollowUpStatus {
    Scheduled,
    Asked,
    Cancelled,
    Expired,
}

impl FollowUpStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Asked => "asked",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }
}

impl TryFrom<&str> for FollowUpStatus {
    type Error = FollowUpError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "scheduled" => Ok(Self::Scheduled),
            "asked" => Ok(Self::Asked),
            "cancelled" => Ok(Self::Cancelled),
            "expired" => Ok(Self::Expired),
            _ => Err(FollowUpError::InvalidStoredValue("status")),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct FollowUp {
    pub(crate) id: FollowUpId,
    pub(crate) topic: String,
    pub(crate) note: String,
    pub(crate) check_in_at: DateTime<Utc>,
    pub(crate) status: FollowUpStatus,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) settled_at: Option<DateTime<Utc>>,
}

impl fmt::Debug for FollowUp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FollowUp")
            .field("id", &self.id)
            .field("topic", &"[REDACTED]")
            .field("note", &"[REDACTED]")
            .field("check_in_at", &self.check_in_at)
            .field("status", &self.status)
            .field("created_at", &self.created_at)
            .field("settled_at", &self.settled_at)
            .finish()
    }
}

/// A validated request to schedule a follow-up.
#[derive(Clone)]
pub(crate) struct NewFollowUp {
    pub(crate) user_id: UserId,
    pub(crate) topic: String,
    pub(crate) note: String,
    pub(crate) check_in_at: DateTime<Utc>,
    pub(crate) idempotency_key: String,
    pub(crate) created_at: DateTime<Utc>,
}

impl NewFollowUp {
    pub(crate) fn new(
        user_id: UserId,
        topic: &str,
        note: &str,
        check_in_at: DateTime<Utc>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<Self, FollowUpError> {
        let topic = validate_text(topic, MAX_TOPIC_BYTES)?;
        if topic.contains('\n') {
            return Err(FollowUpError::InvalidInput);
        }
        let note = validate_text(note, MAX_NOTE_BYTES)?;
        validate_check_in_at(check_in_at, now)?;
        if idempotency_key.trim().is_empty() || idempotency_key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
            return Err(FollowUpError::InvalidInput);
        }
        Ok(Self {
            user_id,
            topic,
            note,
            check_in_at,
            idempotency_key: idempotency_key.to_owned(),
            created_at: now,
        })
    }
}

pub(crate) fn validate_text(value: &str, max_bytes: usize) -> Result<String, FollowUpError> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > max_bytes
        || value
            .chars()
            .any(|character| character.is_control() && character != '\n')
    {
        return Err(FollowUpError::InvalidInput);
    }
    Ok(value.to_owned())
}

/// A follow-up must be at least [`MIN_LEAD`] and at most [`MAX_LEAD`] away.
pub(crate) fn validate_check_in_at(
    check_in_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<(), FollowUpError> {
    if check_in_at < now + MIN_LEAD {
        Err(FollowUpError::TooSoon)
    } else if check_in_at > now + MAX_LEAD {
        Err(FollowUpError::TooFar)
    } else {
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) enum CreateFollowUpOutcome {
    Created(FollowUp),
    Existing(FollowUp),
    IdempotencyConflict,
}

#[derive(Debug)]
pub(crate) enum CancelFollowUpOutcome {
    Cancelled(FollowUp),
    AlreadySettled(FollowUp),
}

#[derive(Debug, Error)]
pub(crate) enum FollowUpError {
    #[error("follow-up database operation failed")]
    Database(#[from] sea_orm::DbErr),
    #[error("follow-up input is invalid")]
    InvalidInput,
    #[error("follow-up time is too soon")]
    TooSoon,
    #[error("follow-up time is too far away")]
    TooFar,
    #[error("too many follow-ups are scheduled")]
    Limit,
    #[error("follow-up was not found")]
    NotFound,
    #[error("stored follow-up value is invalid: {0}")]
    InvalidStoredValue(&'static str),
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0)
            .single()
            .unwrap()
    }

    #[test]
    fn a_follow_up_must_be_between_ten_minutes_and_thirty_days_away() {
        let now = now();
        assert!(matches!(
            validate_check_in_at(now + TimeDelta::minutes(9), now),
            Err(FollowUpError::TooSoon)
        ));
        assert!(validate_check_in_at(now + MIN_LEAD, now).is_ok());
        assert!(validate_check_in_at(now + MAX_LEAD, now).is_ok());
        assert!(matches!(
            validate_check_in_at(now + MAX_LEAD + TimeDelta::seconds(1), now),
            Err(FollowUpError::TooFar)
        ));
    }

    #[test]
    fn topics_and_notes_are_trimmed_bounded_and_free_of_control_characters() {
        assert_eq!(
            validate_text("  the interview \n", MAX_TOPIC_BYTES).unwrap(),
            "the interview"
        );
        assert!(validate_text("   ", MAX_TOPIC_BYTES).is_err());
        assert!(validate_text(&"x".repeat(MAX_TOPIC_BYTES + 1), MAX_TOPIC_BYTES).is_err());
        assert!(validate_text("bell\u{7}", MAX_NOTE_BYTES).is_err());
        assert_eq!(
            validate_text("line one\nline two", MAX_NOTE_BYTES).unwrap(),
            "line one\nline two"
        );
    }
}
