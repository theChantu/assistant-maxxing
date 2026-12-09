//! How calendar command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    calendar::{CalendarAgenda, CalendarSource},
    command::presentation::*,
    project::presentation::MAX_PROJECT_OUTPUT_BYTES,
};

pub(crate) fn calendar_source_added(source: &CalendarSource) -> String {
    format!(
        "Calendar source added: {} | revision {} | {} | {}\nRefresh with /calendar refresh {} {}",
        source.id,
        source.revision,
        source.kind.as_str(),
        today_preview(&source.name),
        source.id,
        source.revision,
    )
}

pub(crate) fn calendar_source_refreshed(source: &CalendarSource) -> String {
    format!(
        "Calendar refreshed: {} | revision {} | {} events | {}",
        source.id,
        source.revision,
        source.event_count,
        today_preview(&source.name),
    )
}

pub(crate) fn calendar_sync_updated(source: &CalendarSource) -> String {
    format!(
        "Calendar refresh schedule updated: {} | revision {} | {} | next {}",
        source.id,
        source.revision,
        source
            .sync_cadence
            .map(|cadence| cadence.as_str())
            .unwrap_or("off"),
        source
            .next_refresh_at
            .map(|value| value.to_rfc3339())
            .unwrap_or_else(|| "none".to_owned()),
    )
}

pub(crate) fn calendar_sources(sources: &[CalendarSource], now: DateTime<Utc>) -> String {
    if sources.is_empty() {
        return "No active calendar sources.".to_owned();
    }
    let mut output = String::from("Calendar sources:");
    for source in sources {
        let line = format!(
            "\n{} | rev {} | {} | events {} | refreshed {} | sync {} | next {} | {}",
            source.id,
            source.revision,
            source.kind.as_str(),
            source.event_count,
            source
                .refreshed_at
                .map(|value| value.to_rfc3339())
                .unwrap_or_else(|| "never".to_owned()),
            source.effective_sync_status(now).as_str(),
            source
                .next_refresh_at
                .map(|value| value.to_rfc3339())
                .unwrap_or_else(|| "none".to_owned()),
            today_preview(&source.name),
        );
        if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
            return append_bounded_suffix(
                output,
                MAX_PROJECT_OUTPUT_BYTES,
                "\nAdditional calendar sources omitted.",
            );
        }
        output.push_str(&line);
    }
    output
}

pub(crate) fn calendar_agenda(agenda: &CalendarAgenda, timezone: Tz, days: u32) -> String {
    let mut output = format!("Calendar agenda — next {days} day(s):");
    if agenda.events.is_empty() {
        output.push_str("\nNo events.");
    } else {
        for event in &agenda.events {
            let line = format!("\n{}", calendar_event_line(event, timezone));
            if output.len().saturating_add(line.len()) > MAX_PROJECT_OUTPUT_BYTES {
                return append_bounded_suffix(
                    output,
                    MAX_PROJECT_OUTPUT_BYTES,
                    "\nAdditional calendar details omitted.",
                );
            }
            output.push_str(&line);
        }
    }
    output.push_str(&format!("\n\nConflicts: {}", agenda.conflicts.len()));
    for conflict in &agenda.conflicts {
        output.push_str(&format!(
            "\n{} overlaps {} | {} to {}",
            conflict.first_event_id,
            conflict.second_event_id,
            conflict.starts_at.with_timezone(&timezone).to_rfc3339(),
            conflict.ends_at.with_timezone(&timezone).to_rfc3339(),
        ));
    }
    output.push_str(&format!(
        "\n\nCalendar sync attention: {}",
        agenda.sync_attention.len()
    ));
    for attention in &agenda.sync_attention {
        let next = attention
            .next_refresh_at
            .map(|value| value.with_timezone(&timezone).to_rfc3339())
            .unwrap_or_else(|| "none".to_owned());
        output.push_str(&format!(
            "\n{} | {} | attempt {} | next {} | {}",
            attention.source_id,
            attention.status.as_str(),
            attention.attempt,
            next,
            today_preview(&attention.source_name),
        ));
    }
    output.push_str("\n\nFree windows (08:00–18:00, minimum 30 minutes):");
    if agenda.free_windows.is_empty() {
        output.push_str("\nNone.");
    } else {
        for window in &agenda.free_windows {
            output.push_str(&format!(
                "\n{} to {}",
                window.starts_at.with_timezone(&timezone).to_rfc3339(),
                window.ends_at.with_timezone(&timezone).to_rfc3339(),
            ));
        }
    }
    truncate_utf8_bytes(output, MAX_PROJECT_OUTPUT_BYTES)
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use crate::calendar::{CalendarAgenda, CalendarSyncAttention, CalendarSyncStatus};

    use super::*;

    #[test]
    fn calendar_agenda_surfaces_degraded_sync_health() {
        let next = Utc
            .with_ymd_and_hms(2026, 10, 1, 13, 0, 0)
            .single()
            .unwrap();
        let output = calendar_agenda(
            &CalendarAgenda {
                events: Vec::new(),
                conflicts: Vec::new(),
                free_windows: Vec::new(),
                sync_attention: vec![CalendarSyncAttention {
                    source_id: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
                    source_name: "Work".to_owned(),
                    status: CalendarSyncStatus::RetryWait,
                    attempt: 2,
                    next_refresh_at: Some(next),
                    error_code: Some("source_unavailable".to_owned()),
                }],
            },
            chrono_tz::UTC,
            7,
        );

        assert!(output.contains("Calendar sync attention: 1"));
        assert!(output.contains("retry_wait | attempt 2"));
        assert!(output.contains("Work"));
    }
}
