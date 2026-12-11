//! How calendar command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    calendar::{CalendarAgenda, CalendarSource},
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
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

pub(crate) fn calendar_agenda(
    agenda: &CalendarAgenda,
    timezone: Tz,
    days: u32,
    now: DateTime<Utc>,
) -> String {
    let mut output = format!("Calendar agenda — next {days} day(s):");
    if agenda.events.is_empty() {
        output.push_str("\nNo events.");
    } else {
        for event in &agenda.events {
            let line = format!("\n{}", calendar_event_line(event, timezone, now));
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
            next,
        );

        assert!(output.contains("Calendar sync attention: 1"));
        assert!(output.contains("retry_wait | attempt 2"));
        assert!(output.contains("Work"));
    }
}

/// Calendar sources to refresh, sync or remove, from `/calendar list`.
pub(crate) fn calendar_window(
    sources: &[CalendarSource],
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window = Window::new("Calendars", "/calendar list")
        .intro("See what's coming with /calendar agenda.")
        .empty("No calendars. Add one with /calendar add <name> | <path or https URL>.");
    for source in sources {
        let (id, revision) = (&source.id, source.revision);
        let mut item = WindowItem::new(one_line(&source.name)).meta(format!(
            "{} events · sync {}",
            source.event_count,
            source.effective_sync_status(now).as_str()
        ));
        item = item.detail(match source.refreshed_at {
            Some(at) => format!("Refreshed {}", short_time(at, timezone, now)),
            None => "Never refreshed".to_owned(),
        });
        if let Some(error) = &source.last_sync_error {
            item = item.detail(format!("Last sync failed: {}", one_line(error)));
        }
        window = window.item(
            item.detail(format!("Calendar {id} · revision {revision}"))
                .action(WindowAction::new(
                    "Refresh now",
                    format!("/calendar refresh {id} {revision}"),
                    After::Refresh,
                ))
                .action(
                    WindowAction::new(
                        "Set sync",
                        format!("/calendar sync {id} {revision} "),
                        After::Refresh,
                    )
                    .asking(
                        "Sync off, hourly, 6h or daily",
                        source.sync_cadence.map_or("off", |cadence| match cadence {
                            crate::calendar::CalendarSyncCadence::SixHourly => "6h",
                            other => other.as_str(),
                        }),
                    ),
                )
                .action(
                    WindowAction::new(
                        "Remove",
                        format!("/calendar remove {id} {revision} confirm"),
                        After::Refresh,
                    )
                    .confirmed(),
                ),
        );
    }
    window
}

#[cfg(test)]
mod window_tests {
    use super::*;
    use crate::{
        calendar::{CalendarSourceId, CalendarSourceKind, CalendarSyncCadence, CalendarSyncStatus},
        identity::UserId,
    };

    #[test]
    fn calendar_actions_carry_the_revision_and_current_cadence() {
        let now = Utc::now();
        let source = CalendarSource {
            id: CalendarSourceId::new(),
            user_id: UserId::from_i64(1),
            revision: 7,
            name: "Work".into(),
            kind: CalendarSourceKind::Https,
            locator: "https://example.com/work.ics".into(),
            refreshed_at: None,
            event_count: 12,
            sync_cadence: Some(CalendarSyncCadence::SixHourly),
            sync_status: CalendarSyncStatus::Scheduled,
            next_refresh_at: None,
            sync_attempt: 0,
            last_sync_error: None,
        };
        let window = calendar_window(std::slice::from_ref(&source), chrono_tz::UTC, now);
        crate::command::window::assert_commands_parse(&window);
        let item = &window.items[0];
        assert!(item.meta.as_deref().unwrap().starts_with("12 events"));
        assert_eq!(
            item.actions[0].command,
            format!("/calendar refresh {} 7", source.id)
        );
        assert_eq!(item.actions[1].input.as_ref().unwrap().initial, "6h");
        assert!(item.actions[2].confirm && item.actions[2].command.ends_with(" 7 confirm"));
        assert!(
            !item.detail.join(" ").contains("example.com"),
            "the locator stays private"
        );
    }
}
