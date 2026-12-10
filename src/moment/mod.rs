//! Moments: things worth remembering together, such as "hiked Mount Tam with Sam", each on the
//! local date it happened. The owner saves them, or the companion proposes one for approval. The
//! companion can find them again weeks later and mention recent ones when they matter.

use std::{fmt, str::FromStr};

use chrono::{DateTime, NaiveDate, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::identity::UserId;

pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod presentation;
pub(crate) mod section;
pub(crate) mod store;
pub(crate) mod tools;

pub(crate) const MAX_TEXT_BYTES: usize = 300;
pub(crate) const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;
/// Enforced by the `moments_limit` trigger.
pub(crate) const MAX_MOMENTS: usize = 500;
pub(crate) const MAX_LISTED: u64 = 50;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MomentId(Uuid);

impl MomentId {
    pub(crate) fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for MomentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl fmt::Debug for MomentId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for MomentId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

/// Who saved a moment: the owner, or the companion through an approved proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Owner,
    Companion,
}

impl Source {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Companion => "companion",
        }
    }
}

impl TryFrom<&str> for Source {
    type Error = MomentError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "owner" => Ok(Self::Owner),
            "companion" => Ok(Self::Companion),
            _ => Err(MomentError::InvalidStoredValue("source")),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Moment {
    pub(crate) id: MomentId,
    pub(crate) happened_on: NaiveDate,
    pub(crate) text: String,
    pub(crate) source: Source,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) updated_at: DateTime<Utc>,
}

impl fmt::Debug for Moment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Moment")
            .field("id", &self.id)
            .field("happened_on", &self.happened_on)
            .field("text", &"[REDACTED]")
            .field("source", &self.source)
            .finish()
    }
}

/// A validated request to save a moment.
#[derive(Clone)]
pub(crate) struct NewMoment {
    pub(crate) user_id: UserId,
    pub(crate) happened_on: NaiveDate,
    pub(crate) text: String,
    pub(crate) source: Source,
    pub(crate) idempotency_key: String,
    pub(crate) created_at: DateTime<Utc>,
}

impl NewMoment {
    pub(crate) fn new(
        user_id: UserId,
        happened_on: NaiveDate,
        text: &str,
        source: Source,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<Self, MomentError> {
        let text = validate_text(text)?;
        if idempotency_key.trim().is_empty() || idempotency_key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
            return Err(MomentError::InvalidInput);
        }
        Ok(Self {
            user_id,
            happened_on,
            text,
            source,
            idempotency_key: idempotency_key.to_owned(),
            created_at: now,
        })
    }
}

/// A moment's text: trimmed, one line, at most [`MAX_TEXT_BYTES`], without control characters.
pub(crate) fn validate_text(value: &str) -> Result<String, MomentError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_TEXT_BYTES || value.chars().any(char::is_control) {
        return Err(MomentError::InvalidInput);
    }
    Ok(value.to_owned())
}

/// A date the owner typed, as `YYYY-MM-DD`.
pub(crate) fn parse_date(value: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
}

#[derive(Debug)]
pub(crate) enum AddMomentOutcome {
    Created(Moment),
    Existing(Moment),
    IdempotencyConflict,
}

/// What a search for moments looks for: words, a date range, or both.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Recall {
    pub(crate) query: Option<String>,
    pub(crate) from: Option<NaiveDate>,
    pub(crate) to: Option<NaiveDate>,
}

#[derive(Debug, Error)]
pub(crate) enum MomentError {
    #[error("moment database operation failed")]
    Database(#[from] sea_orm::DbErr),
    #[error("moment input is invalid")]
    InvalidInput,
    #[error("too many moments are saved")]
    Limit,
    #[error("moment was not found")]
    NotFound,
    #[error("stored moment value is invalid: {0}")]
    InvalidStoredValue(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moment_text_is_one_trimmed_bounded_line() {
        assert_eq!(
            validate_text("  hiked with Sam ").unwrap(),
            "hiked with Sam"
        );
        assert!(validate_text("   ").is_err());
        assert!(validate_text("two\nlines").is_err());
        assert!(validate_text(&"x".repeat(MAX_TEXT_BYTES + 1)).is_err());
        assert!(validate_text(&"x".repeat(MAX_TEXT_BYTES)).is_ok());
    }

    #[test]
    fn dates_are_typed_as_year_month_day() {
        assert_eq!(
            parse_date("2026-11-15"),
            NaiveDate::from_ymd_opt(2026, 11, 15)
        );
        assert_eq!(parse_date("15/11/2026"), None);
        assert_eq!(parse_date("2026-02-30"), None);
    }
}
