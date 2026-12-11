//! Searching the owner's conversation history by phrase, project, and local date, and opening
//! the exchange around a result. Retrieved messages are quoted evidence, never instructions.

use chrono::{DateTime, Days, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use sea_orm::FromQueryResult;
use serde::Serialize;

use crate::project::ProjectId;

pub(crate) const MAX_QUERY_CHARS: usize = 100;
/// Matches returned by one search.
pub(crate) const MAX_MATCHES: u64 = 8;
/// Messages shown on each side of an opened exchange.
pub(crate) const EXCHANGE_CONTEXT: u64 = 2;

/// What to search for. At least one filter is set; all set filters must match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HistorySearch {
    pub(crate) phrase: Option<String>,
    pub(crate) project: Option<ProjectId>,
    /// Inclusive start of the range.
    pub(crate) from: Option<DateTime<Utc>>,
    /// Exclusive end of the range.
    pub(crate) to: Option<DateTime<Utc>>,
}

impl HistorySearch {
    /// Builds a search from optional filters. Dates are calendar days in the owner's timezone;
    /// `to` includes the whole day. Returns `None` when no filter is set, the phrase is blank or
    /// too long, or the dates are reversed.
    pub(crate) fn new(
        phrase: Option<&str>,
        project: Option<ProjectId>,
        from: Option<NaiveDate>,
        to: Option<NaiveDate>,
        timezone: Tz,
    ) -> Option<Self> {
        let phrase = match phrase {
            None => None,
            Some(text) => Some(parse_phrase(text)?.to_owned()),
        };
        if from.zip(to).is_some_and(|(from, to)| from > to) {
            return None;
        }
        let search = Self {
            phrase,
            project,
            from: from.map(|day| start_of_day(day, timezone)),
            to: match to {
                None => None,
                Some(day) => Some(start_of_day(day.checked_add_days(Days::new(1))?, timezone)),
            },
        };
        (search != Self::default()).then_some(search)
    }

    /// Parses `/history search [project=<id>] [from=YYYY-MM-DD] [to=YYYY-MM-DD] [phrase]`.
    pub(crate) fn from_command(text: &str, timezone: Tz) -> Option<Self> {
        let mut project = None;
        let mut from = None;
        let mut to = None;
        let mut rest = text.trim();
        while let Some((token, remainder)) = split_token(rest) {
            let Some((key, value)) = token.split_once('=') else {
                break;
            };
            match key {
                "project" if project.is_none() => project = Some(value.parse().ok()?),
                "from" if from.is_none() => from = Some(parse_date(value)?),
                "to" if to.is_none() => to = Some(parse_date(value)?),
                _ => break,
            }
            rest = remainder;
        }
        let phrase = (!rest.is_empty()).then_some(rest);
        Self::new(phrase, project, from, to, timezone)
    }
}

/// A trimmed search phrase of 1 to 100 characters.
pub(crate) fn parse_phrase(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty() && text.chars().count() <= MAX_QUERY_CHARS && !text.contains('\0'))
        .then_some(text)
}

/// A `YYYY-MM-DD` calendar date.
pub(crate) fn parse_date(value: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()
}

fn split_token(text: &str) -> Option<(&str, &str)> {
    if text.is_empty() {
        return None;
    }
    Some(match text.split_once(char::is_whitespace) {
        Some((token, rest)) => (token, rest.trim_start()),
        None => (text, ""),
    })
}

/// The first instant of a local day. Where midnight is skipped by a DST change, the day starts
/// at the first valid local time after it.
fn start_of_day(day: NaiveDate, timezone: Tz) -> DateTime<Utc> {
    let midnight = day.and_time(NaiveTime::MIN);
    (0..=3)
        .find_map(|hours| {
            timezone
                .from_local_datetime(&(midnight + chrono::TimeDelta::hours(hours)))
                .earliest()
        })
        .map_or_else(|| midnight.and_utc(), |start| start.with_timezone(&Utc))
}

#[derive(Debug, FromQueryResult, Serialize)]
pub(crate) struct HistoryMatch {
    pub(crate) message_id: String,
    pub(crate) conversation_id: String,
    pub(crate) date_utc: String,
    pub(crate) role: String,
    pub(crate) excerpt: String,
    /// Found by meaning rather than by the phrase.
    pub(crate) related: bool,
}

/// How many nearest messages one search by meaning considers before the similarity floor and
/// the remaining filters; far more than the matches shown.
pub(crate) const NEAREST_CANDIDATES: i64 = 50;

/// A history match found by sqlite-vec, with its cosine distance from the query.
#[derive(FromQueryResult)]
pub(crate) struct NearestMessage {
    #[sea_orm(nested)]
    pub(crate) hit: HistoryMatch,
    pub(crate) distance: f64,
}

/// A history match with its stored vector, before scoring.
#[derive(FromQueryResult)]
pub(crate) struct SimilarMessage {
    #[sea_orm(nested)]
    pub(crate) hit: HistoryMatch,
    pub(crate) vector: Vec<u8>,
}

/// One message of an opened exchange.
#[derive(Debug, FromQueryResult, Serialize)]
pub(crate) struct ExchangeMessage {
    pub(crate) message_id: String,
    pub(crate) date_utc: String,
    pub(crate) role: String,
    pub(crate) content: String,
}

/// A message with the messages just before and after it in the same conversation.
#[derive(Debug, Serialize)]
pub(crate) struct Exchange {
    pub(crate) conversation_id: String,
    pub(crate) message_id: String,
    pub(crate) messages: Vec<ExchangeMessage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEW_YORK: Tz = chrono_tz::America::New_York;

    fn day(value: &str) -> NaiveDate {
        parse_date(value).unwrap()
    }

    #[test]
    fn a_search_needs_one_valid_filter_and_uses_local_days() {
        assert_eq!(HistorySearch::new(None, None, None, None, NEW_YORK), None);
        assert_eq!(
            HistorySearch::new(Some("  "), None, None, None, NEW_YORK),
            None
        );
        assert_eq!(
            HistorySearch::new(Some(&"x".repeat(101)), None, None, None, NEW_YORK),
            None
        );
        assert_eq!(
            HistorySearch::new(
                None,
                None,
                Some(day("2026-08-06")),
                Some(day("2026-08-05")),
                NEW_YORK
            ),
            None
        );

        let search = HistorySearch::new(
            Some(" parking "),
            None,
            Some(day("2026-08-05")),
            Some(day("2026-08-05")),
            NEW_YORK,
        )
        .unwrap();
        assert_eq!(search.phrase.as_deref(), Some("parking"));
        // New York is UTC-4 in August; the whole local day is covered.
        assert_eq!(
            search.from.unwrap().to_rfc3339(),
            "2026-08-05T04:00:00+00:00"
        );
        assert_eq!(search.to.unwrap().to_rfc3339(), "2026-08-06T04:00:00+00:00");
    }

    #[test]
    fn a_skipped_midnight_starts_the_day_at_the_first_valid_time() {
        // Santiago skips from 00:00 to 01:00 on 6 September 2026.
        let start = start_of_day(day("2026-09-06"), chrono_tz::America::Santiago);
        assert_eq!(start.to_rfc3339(), "2026-09-06T04:00:00+00:00");
    }

    #[test]
    fn command_filters_come_first_and_the_rest_is_the_phrase() {
        let project: ProjectId = "8f9f4c39-0b51-4c43-9a3c-1f1d2b7b4a10".parse().unwrap();
        let search = HistorySearch::from_command(
            &format!("project={project} from=2026-08-01 parking near the station"),
            NEW_YORK,
        )
        .unwrap();
        assert_eq!(search.project, Some(project));
        assert!(search.from.is_some() && search.to.is_none());
        assert_eq!(search.phrase.as_deref(), Some("parking near the station"));

        let only_project =
            HistorySearch::from_command(&format!("project={project}"), NEW_YORK).unwrap();
        assert_eq!(only_project.phrase, None);

        // A phrase may contain "=" after the filters.
        let phrase = HistorySearch::from_command("rent=2000 monthly", NEW_YORK).unwrap();
        assert_eq!(phrase.phrase.as_deref(), Some("rent=2000 monthly"));

        for invalid in [
            "",
            "project=nope",
            "from=2026-13-01",
            "from=2026-08-02 to=2026-08-01",
        ] {
            assert_eq!(
                HistorySearch::from_command(invalid, NEW_YORK),
                None,
                "{invalid}"
            );
        }
    }
}
