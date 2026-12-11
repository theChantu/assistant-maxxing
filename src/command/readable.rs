//! Times and dates as the owner reads them. Text for people shows "Dec 11 15:36" in the owner's
//! timezone, never an RFC 3339 timestamp, and never an id: ids travel beside the text, in buttons,
//! window rows and tool results, wherever something acts on them.

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use chrono_tz::Tz;

/// A time at a glance: "Aug 20 07:00", with the year when it isn't this year.
pub(crate) fn short_time(at: DateTime<Utc>, timezone: Tz, now: DateTime<Utc>) -> String {
    let local = at.with_timezone(&timezone);
    if local.year() == now.with_timezone(&timezone).year() {
        local.format("%b %-d %H:%M").to_string()
    } else {
        local.format("%b %-d %Y %H:%M").to_string()
    }
}

/// [`short_time`] for a Unix timestamp; "unknown" if it is out of range.
pub(crate) fn short_unix_time(at_unix: i64, timezone: Tz, now: DateTime<Utc>) -> String {
    DateTime::from_timestamp(at_unix, 0)
        .map_or_else(|| "unknown".to_owned(), |at| short_time(at, timezone, now))
}

/// A date at a glance: "Nov 15", with the year when it isn't this year.
pub(crate) fn short_date(date: NaiveDate, today: NaiveDate) -> String {
    if date.year() == today.year() {
        date.format("%b %-d").to_string()
    } else {
        date.format("%b %-d %Y").to_string()
    }
}

/// How a time to type is written: "2026-08-20 09:00", in the owner's timezone.
pub(crate) const TYPED_TIME: &str = "%Y-%m-%d %H:%M";

/// `at` as the owner would type it back: see [`TYPED_TIME`].
pub(crate) fn typed_time(at: DateTime<Utc>, timezone: Tz) -> String {
    at.with_timezone(&timezone).format(TYPED_TIME).to_string()
}

/// A typed time: "2026-08-20 09:00" in the owner's timezone, or an RFC 3339 timestamp. A local
/// time skipped by a clock change is rejected; one that happens twice means the first.
pub(crate) fn parse_typed_time(value: &str, timezone: Tz) -> Option<DateTime<Utc>> {
    use chrono::TimeZone;
    if let Ok(at) = DateTime::parse_from_rfc3339(value) {
        return Some(at.with_timezone(&Utc));
    }
    let local = chrono::NaiveDateTime::parse_from_str(value, TYPED_TIME).ok()?;
    timezone
        .from_local_datetime(&local)
        .earliest()
        .map(|at| at.with_timezone(&Utc))
}

/// Fails when `text` shows an id or a machine-format date, which people shouldn't have to read.
#[cfg(test)]
#[track_caller]
pub(crate) fn assert_readable(text: &str) {
    if let Some(found) = unreadable(text) {
        panic!("{found:?} is not for people to read, in:\n{text}");
    }
}

/// [`assert_readable`] for everything a window shows; its commands may carry ids.
#[cfg(test)]
#[track_caller]
pub(crate) fn assert_window_readable(window: &super::window::Window) {
    let mut shown = vec![window.title.as_str(), window.empty.as_str()];
    shown.extend(window.intro.as_deref());
    for item in &window.items {
        shown.push(&item.label);
        shown.extend(item.meta.as_deref());
        shown.extend(item.detail.iter().map(String::as_str));
        shown.extend(item.actions.iter().map(|action| action.label.as_str()));
    }
    assert_readable(&shown.join("\n"));
}

/// The first UUID or ISO 8601 date in `text`.
#[cfg(test)]
fn unreadable(text: &str) -> Option<&str> {
    // Shapes by character class: h is a hex digit, d a decimal digit, anything else literal.
    const UUID: &str = "hhhhhhhh-hhhh-hhhh-hhhh-hhhhhhhhhhhh";
    const DATE: &str = "dddd-dd-dd";
    let matches = |candidate: &str, shape: &str| {
        candidate.len() == shape.len()
            && candidate
                .bytes()
                .zip(shape.bytes())
                .all(|(byte, class)| match class {
                    b'h' => byte.is_ascii_hexdigit(),
                    b'd' => byte.is_ascii_digit(),
                    literal => byte == literal,
                })
    };
    (0..text.len())
        .filter(|start| text.is_char_boundary(*start))
        .find_map(|start| {
            [UUID, DATE].into_iter().find_map(|shape| {
                let candidate = text.get(start..start + shape.len())?;
                matches(candidate, shape).then_some(candidate)
            })
        })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn times_are_short_and_in_the_owners_timezone() {
        let now = Utc.with_ymd_and_hms(2026, 12, 11, 20, 0, 0).unwrap();
        let at = Utc.with_ymd_and_hms(2026, 12, 11, 20, 36, 0).unwrap();
        assert_eq!(
            short_time(at, chrono_tz::America::New_York, now),
            "Dec 11 15:36"
        );
        let last_year = Utc.with_ymd_and_hms(2025, 3, 2, 9, 5, 0).unwrap();
        assert_eq!(
            short_time(last_year, chrono_tz::UTC, now),
            "Mar 2 2025 09:05"
        );
        let today = now.date_naive();
        assert_eq!(short_date(today, today), "Dec 11");
    }

    #[test]
    fn typed_times_read_back_in_the_owners_timezone() {
        let new_york = chrono_tz::America::New_York;
        let at = Utc.with_ymd_and_hms(2026, 8, 20, 13, 0, 0).unwrap();
        assert_eq!(typed_time(at, new_york), "2026-08-20 09:00");
        assert_eq!(parse_typed_time("2026-08-20 09:00", new_york), Some(at));
        assert_eq!(parse_typed_time("2026-08-20T13:00:00Z", new_york), Some(at));
        // 02:30 doesn't happen on the morning clocks spring forward.
        assert_eq!(parse_typed_time("2026-03-08 02:30", new_york), None);
        assert_eq!(parse_typed_time("tomorrow", new_york), None);
    }

    #[test]
    fn ids_and_machine_dates_are_caught() {
        assert_eq!(
            unreadable("Approval a2915a85-2bb1-41bd-a705-10fdfc85b7d6 waits"),
            Some("a2915a85-2bb1-41bd-a705-10fdfc85b7d6")
        );
        assert_eq!(
            unreadable("Expires: 2026-12-11T15:36:28-05:00"),
            Some("2026-12-11")
        );
        assert_eq!(unreadable("Expires Dec 11 15:36 · café"), None);
    }
}
