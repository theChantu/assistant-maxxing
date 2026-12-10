//! Mood: a light, private record of how the owner has been feeling. The owner logs it, or the
//! companion proposes an entry after the owner says how they feel and the owner approves it.
//!
//! Mood is only ever used to be gentler. A fixed rule, [`hard_week`], decides whether the last
//! week has been hard; the chat model then gets one line asking it to be gentle, and proactive
//! check-ins soften. Entries and notes never leave the machine.

use std::{fmt, str::FromStr};

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::identity::UserId;

pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod presentation;
pub(crate) mod section;
pub(crate) mod store;
pub(crate) mod tools;

pub(crate) const MAX_NOTE_BYTES: usize = 200;
pub(crate) const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;
/// Enforced by the `mood_entries_daily_limit` trigger.
pub(crate) const MAX_PER_DAY: usize = 3;
/// How far back [`hard_week`] looks.
pub(crate) const WEEK: TimeDelta = TimeDelta::days(7);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MoodEntryId(Uuid);

impl MoodEntryId {
    pub(crate) fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for MoodEntryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl fmt::Debug for MoodEntryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for MoodEntryId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MoodLevel {
    Great,
    Good,
    Okay,
    Low,
    Rough,
}

impl MoodLevel {
    pub(crate) const ALL: [Self; 5] = [Self::Great, Self::Good, Self::Okay, Self::Low, Self::Rough];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Great => "great",
            Self::Good => "good",
            Self::Okay => "okay",
            Self::Low => "low",
            Self::Rough => "rough",
        }
    }

    /// 5 for great down to 1 for rough.
    pub(crate) const fn weight(self) -> u8 {
        match self {
            Self::Great => 5,
            Self::Good => 4,
            Self::Okay => 3,
            Self::Low => 2,
            Self::Rough => 1,
        }
    }

    /// The level nearest an average weight.
    pub(crate) fn nearest(weight: f32) -> Self {
        Self::ALL
            .into_iter()
            .min_by(|a, b| {
                let distance = |level: &Self| (f32::from(level.weight()) - weight).abs();
                distance(a).total_cmp(&distance(b))
            })
            .unwrap_or(Self::Okay)
    }
}

impl FromStr for MoodLevel {
    type Err = MoodError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|level| level.as_str() == value)
            .ok_or(MoodError::InvalidInput)
    }
}

/// Who logged an entry: the owner, or the companion through an approved proposal.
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
    type Error = MoodError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "owner" => Ok(Self::Owner),
            "companion" => Ok(Self::Companion),
            _ => Err(MoodError::InvalidStoredValue("source")),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MoodEntry {
    pub(crate) id: MoodEntryId,
    pub(crate) level: MoodLevel,
    pub(crate) note: Option<String>,
    pub(crate) local_date: NaiveDate,
    pub(crate) source: Source,
    pub(crate) logged_at: DateTime<Utc>,
}

impl fmt::Debug for MoodEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MoodEntry")
            .field("id", &self.id)
            .field("level", &"[REDACTED]")
            .field("note", &"[REDACTED]")
            .field("logged_at", &self.logged_at)
            .finish()
    }
}

/// A validated request to log a mood.
#[derive(Clone)]
pub(crate) struct NewMoodEntry {
    pub(crate) user_id: UserId,
    pub(crate) level: MoodLevel,
    pub(crate) note: Option<String>,
    pub(crate) local_date: NaiveDate,
    pub(crate) source: Source,
    pub(crate) idempotency_key: String,
    pub(crate) logged_at: DateTime<Utc>,
}

impl NewMoodEntry {
    pub(crate) fn new(
        user_id: UserId,
        level: MoodLevel,
        note: Option<&str>,
        timezone: chrono_tz::Tz,
        source: Source,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<Self, MoodError> {
        let note = note
            .map(str::trim)
            .filter(|note| !note.is_empty())
            .map(validate_note)
            .transpose()?;
        if idempotency_key.trim().is_empty() || idempotency_key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
            return Err(MoodError::InvalidInput);
        }
        Ok(Self {
            user_id,
            level,
            note,
            local_date: now.with_timezone(&timezone).date_naive(),
            source,
            idempotency_key: idempotency_key.to_owned(),
            logged_at: now,
        })
    }
}

/// A note: one trimmed line of at most [`MAX_NOTE_BYTES`], without control characters.
pub(crate) fn validate_note(value: &str) -> Result<String, MoodError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_NOTE_BYTES || value.chars().any(char::is_control) {
        return Err(MoodError::InvalidInput);
    }
    Ok(value.to_owned())
}

/// Whether the owner's last week has been hard: at least two entries, and either they average
/// low or worse, or two or more are low or rough with no great day among them. A single bad day
/// is not a hard week.
pub(crate) fn hard_week(entries: &[MoodEntry], now: DateTime<Utc>) -> bool {
    let week = entries
        .iter()
        .filter(|entry| entry.logged_at > now - WEEK && entry.logged_at <= now)
        .map(|entry| entry.level)
        .collect::<Vec<_>>();
    if week.len() < 2 {
        return false;
    }
    let total = week
        .iter()
        .map(|level| u32::from(level.weight()))
        .sum::<u32>();
    let low_average = total <= u32::from(MoodLevel::Low.weight()) * week.len() as u32;
    let low_days = week
        .iter()
        .filter(|level| matches!(level, MoodLevel::Low | MoodLevel::Rough))
        .count();
    low_average || (low_days >= 2 && !week.contains(&MoodLevel::Great))
}

#[derive(Debug)]
pub(crate) enum LogMoodOutcome {
    Created(MoodEntry),
    Existing(MoodEntry),
    IdempotencyConflict,
}

#[derive(Debug, Error)]
pub(crate) enum MoodError {
    #[error("mood database operation failed")]
    Database(#[from] sea_orm::DbErr),
    #[error("mood input is invalid")]
    InvalidInput,
    #[error("three moods are already logged today")]
    DailyLimit,
    #[error("stored mood value is invalid: {0}")]
    InvalidStoredValue(&'static str),
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
            .single()
            .unwrap()
    }

    fn entry(level: MoodLevel, days_ago: i64) -> MoodEntry {
        let logged_at = now() - TimeDelta::days(days_ago);
        MoodEntry {
            id: MoodEntryId::new(),
            level,
            note: None,
            local_date: logged_at.date_naive(),
            source: Source::Owner,
            logged_at,
        }
    }

    #[test]
    fn a_hard_week_needs_more_than_one_bad_day() {
        use MoodLevel::*;
        assert!(!hard_week(&[], now()));
        assert!(!hard_week(&[entry(Rough, 1)], now()), "one bad day");
        assert!(hard_week(&[entry(Rough, 1), entry(Rough, 3)], now()));
        assert!(hard_week(
            &[entry(Low, 1), entry(Okay, 2), entry(Low, 4)],
            now()
        ));
        assert!(
            !hard_week(&[entry(Rough, 1), entry(Rough, 2), entry(Great, 3)], now()),
            "a great day lifts the week"
        );
        assert!(!hard_week(&[entry(Good, 1), entry(Okay, 2)], now()));
        assert!(
            !hard_week(&[entry(Rough, 1), entry(Rough, 8)], now()),
            "only the last seven days count"
        );
    }

    #[test]
    fn levels_parse_weigh_and_round() {
        assert_eq!("low".parse::<MoodLevel>().unwrap(), MoodLevel::Low);
        assert!("meh".parse::<MoodLevel>().is_err());
        assert_eq!(MoodLevel::nearest(2.6), MoodLevel::Okay);
        assert_eq!(MoodLevel::nearest(1.2), MoodLevel::Rough);
    }

    #[test]
    fn notes_are_optional_short_single_lines_and_the_date_is_local() {
        let new = |note| {
            NewMoodEntry::new(
                UserId::from_i64(1),
                MoodLevel::Low,
                note,
                chrono_tz::Pacific::Auckland,
                Source::Owner,
                "key",
                now(),
            )
        };
        let entry = new(Some("  rough day  ")).unwrap();
        assert_eq!(entry.note.as_deref(), Some("rough day"));
        assert_eq!(
            entry.local_date.to_string(),
            "2026-12-11",
            "already tomorrow in Auckland"
        );
        assert!(new(Some("   ")).unwrap().note.is_none());
        assert!(new(Some("two\nlines")).is_err());
        assert!(new(Some(&"x".repeat(MAX_NOTE_BYTES + 1))).is_err());
    }
}
