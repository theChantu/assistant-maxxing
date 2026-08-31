use chrono::{DateTime, Datelike, LocalResult, NaiveDate, NaiveDateTime, Offset, TimeZone, Utc};
use chrono_tz::Tz;

use super::{AttentionReason, AutomationError, RecurrenceRule};

const MAX_SCAN_DAYS: i64 = 8;
const MAX_CATCH_UP_STEPS: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedOccurrence {
    pub(crate) local_date: NaiveDate,
    pub(crate) instant: DateTime<Utc>,
    pub(crate) utc_offset_seconds: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocalResolution {
    Single(ResolvedOccurrence),
    Ambiguous(ResolvedOccurrence, ResolvedOccurrence),
    Nonexistent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NextSchedule {
    Active(ResolvedOccurrence),
    NeedsAttention {
        local_date: NaiveDate,
        reason: AttentionReason,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DueAdvance {
    pub(crate) occurrence: ResolvedOccurrence,
    pub(crate) coalesced_missed_count: u32,
    pub(crate) next: NextSchedule,
}

pub(crate) fn first_after(
    rule: RecurrenceRule,
    timezone: Tz,
    after: DateTime<Utc>,
) -> Result<ResolvedOccurrence, AutomationError> {
    let local_now = after.with_timezone(&timezone);
    for offset in 0..=MAX_SCAN_DAYS {
        let date = local_now
            .date_naive()
            .checked_add_days(chrono::Days::new(offset as u64))
            .ok_or(AutomationError::InvalidRecurrence)?;
        if !includes_date(rule, date) {
            continue;
        }
        match resolve(rule, timezone, date) {
            LocalResolution::Single(occurrence) if occurrence.instant > after => {
                return Ok(occurrence);
            }
            LocalResolution::Single(_) => {}
            LocalResolution::Ambiguous(first, second) => {
                if first.instant > after || second.instant > after {
                    return Err(AutomationError::AmbiguousLocalTime);
                }
            }
            LocalResolution::Nonexistent => {
                let intended = NaiveDateTime::new(date, rule.local_time);
                if intended > local_now.naive_local() {
                    return Err(AutomationError::NonexistentLocalTime);
                }
            }
        }
    }
    Err(AutomationError::InvalidRecurrence)
}

pub(crate) fn resolve(rule: RecurrenceRule, timezone: Tz, date: NaiveDate) -> LocalResolution {
    let local = NaiveDateTime::new(date, rule.local_time);
    match timezone.from_local_datetime(&local) {
        LocalResult::Single(value) => LocalResolution::Single(resolved(date, value)),
        LocalResult::Ambiguous(first, second) => {
            let mut values = [resolved(date, first), resolved(date, second)];
            values.sort_by_key(|value| value.instant);
            LocalResolution::Ambiguous(values[0], values[1])
        }
        LocalResult::None => LocalResolution::Nonexistent,
    }
}

pub(crate) fn next_date(
    rule: RecurrenceRule,
    after: NaiveDate,
) -> Result<NaiveDate, AutomationError> {
    for offset in 1..=MAX_SCAN_DAYS {
        let date = after
            .checked_add_days(chrono::Days::new(offset as u64))
            .ok_or(AutomationError::InvalidRecurrence)?;
        if includes_date(rule, date) {
            return Ok(date);
        }
    }
    Err(AutomationError::InvalidRecurrence)
}

pub(crate) fn schedule_after_date(
    rule: RecurrenceRule,
    timezone: Tz,
    after: NaiveDate,
) -> Result<NextSchedule, AutomationError> {
    let date = next_date(rule, after)?;
    Ok(match resolve(rule, timezone, date) {
        LocalResolution::Single(occurrence) => NextSchedule::Active(occurrence),
        LocalResolution::Ambiguous(_, _) => NextSchedule::NeedsAttention {
            local_date: date,
            reason: AttentionReason::Ambiguous,
        },
        LocalResolution::Nonexistent => NextSchedule::NeedsAttention {
            local_date: date,
            reason: AttentionReason::Nonexistent,
        },
    })
}

pub(crate) fn advance_due(
    rule: RecurrenceRule,
    timezone: Tz,
    current: ResolvedOccurrence,
    now: DateTime<Utc>,
) -> Result<DueAdvance, AutomationError> {
    if current.instant > now {
        return Err(AutomationError::InvalidStoredValue("future due occurrence"));
    }
    let mut latest = current;
    let mut missed = 0_u32;
    for _ in 0..MAX_CATCH_UP_STEPS {
        match schedule_after_date(rule, timezone, latest.local_date)? {
            NextSchedule::Active(next) if next.instant <= now => {
                latest = next;
                missed = missed.saturating_add(1);
            }
            next => {
                return Ok(DueAdvance {
                    occurrence: latest,
                    coalesced_missed_count: missed,
                    next,
                });
            }
        }
    }
    Err(AutomationError::InvalidStoredValue(
        "automation catch-up range",
    ))
}

fn includes_date(rule: RecurrenceRule, date: NaiveDate) -> bool {
    rule.includes_weekday(date.weekday().num_days_from_monday() as u8)
}

fn resolved(date: NaiveDate, value: DateTime<Tz>) -> ResolvedOccurrence {
    ResolvedOccurrence {
        local_date: date,
        instant: value.with_timezone(&Utc),
        utc_offset_seconds: value.offset().fix().local_minus_utc(),
    }
}

#[cfg(test)]
mod tests {
    use chrono::{NaiveTime, TimeZone, Utc};

    use super::{LocalResolution, NextSchedule, advance_due, first_after, resolve};
    use crate::automation::{AttentionReason, RecurrenceRule};

    #[test]
    fn computes_daily_and_weekly_occurrences_without_drift() {
        let now = Utc.with_ymd_and_hms(2026, 8, 31, 14, 0, 0).unwrap();
        let daily = RecurrenceRule::daily(NaiveTime::from_hms_opt(9, 0, 0).unwrap());
        let first = first_after(daily, chrono_tz::America::New_York, now).unwrap();
        assert_eq!(first.local_date.to_string(), "2026-09-01");
        assert_eq!(first.instant.to_rfc3339(), "2026-09-01T13:00:00+00:00");

        let monday = RecurrenceRule::weekly(NaiveTime::from_hms_opt(9, 0, 0).unwrap(), 1).unwrap();
        let weekly = first_after(monday, chrono_tz::UTC, now).unwrap();
        assert_eq!(weekly.local_date.to_string(), "2026-09-07");
    }

    #[test]
    fn exposes_ambiguous_and_nonexistent_dst_times() {
        let timezone = chrono_tz::America::New_York;
        let rule = RecurrenceRule::daily(NaiveTime::from_hms_opt(1, 30, 0).unwrap());
        let date = chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap();
        assert!(matches!(
            resolve(rule, timezone, date),
            LocalResolution::Ambiguous(..)
        ));

        let rule = RecurrenceRule::daily(NaiveTime::from_hms_opt(2, 30, 0).unwrap());
        let date = chrono::NaiveDate::from_ymd_opt(2026, 3, 8).unwrap();
        assert_eq!(resolve(rule, timezone, date), LocalResolution::Nonexistent);
    }

    #[test]
    fn coalesces_missed_runs_and_stops_for_dst_attention() {
        let timezone = chrono_tz::America::New_York;
        let rule = RecurrenceRule::daily(NaiveTime::from_hms_opt(1, 30, 0).unwrap());
        let current = match resolve(
            rule,
            timezone,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 30).unwrap(),
        ) {
            LocalResolution::Single(value) => value,
            _ => panic!("date should resolve"),
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();
        let advanced = advance_due(rule, timezone, current, now).unwrap();
        assert_eq!(advanced.occurrence.local_date.to_string(), "2026-10-31");
        assert_eq!(advanced.coalesced_missed_count, 1);
        assert_eq!(
            advanced.next,
            NextSchedule::NeedsAttention {
                local_date: chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(),
                reason: AttentionReason::Ambiguous,
            }
        );
    }
}
