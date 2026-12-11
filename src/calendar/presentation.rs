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
        "Calendar added: {} ({}). Open /calendar to refresh it or set how often it syncs.",
        today_preview(&source.name),
        source.kind.as_str(),
    )
}

pub(crate) fn calendar_source_refreshed(source: &CalendarSource) -> String {
    format!(
        "Calendar refreshed: {} | {} events",
        today_preview(&source.name),
        source.event_count,
    )
}

pub(crate) fn calendar_sync_updated(
    source: &CalendarSource,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    format!(
        "Calendar sync updated: {} | {} | next {}",
        today_preview(&source.name),
        source
            .sync_cadence
            .map(|cadence| cadence.as_str())
            .unwrap_or("off"),
        source
            .next_refresh_at
            .map_or_else(|| "none".to_owned(), |at| short_time(at, timezone, now)),
    )
}

pub(crate) fn calendar_sources(
    sources: &[CalendarSource],
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    if sources.is_empty() {
        return "No active calendar sources.".to_owned();
    }
    let time = |at: Option<DateTime<Utc>>, none: &str| {
        at.map_or_else(|| none.to_owned(), |at| short_time(at, timezone, now))
    };
    let mut output = String::from("Calendar sources:");
    for source in sources {
        let line = format!(
            "\n{} | {} | events {} | refreshed {} | sync {} | next {}",
            today_preview(&source.name),
            source.kind.as_str(),
            source.event_count,
            time(source.refreshed_at, "never"),
            source.effective_sync_status(now).as_str(),
            time(source.next_refresh_at, "none"),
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
    let time = |at: DateTime<Utc>| short_time(at, timezone, now);
    let clock = |at: DateTime<Utc>| at.with_timezone(&timezone).format("%H:%M").to_string();
    let title = |id: uuid::Uuid| {
        agenda
            .events
            .iter()
            .find(|event| event.id == id)
            .map_or_else(
                || "an event".to_owned(),
                |event| today_preview(&event.title),
            )
    };
    output.push_str(&format!("\n\nConflicts: {}", agenda.conflicts.len()));
    for conflict in &agenda.conflicts {
        output.push_str(&format!(
            "\n{} overlaps {} | {} to {}",
            title(conflict.first_event_id),
            title(conflict.second_event_id),
            time(conflict.starts_at),
            clock(conflict.ends_at),
        ));
    }
    output.push_str(&format!(
        "\n\nCalendar sync attention: {}",
        agenda.sync_attention.len()
    ));
    for attention in &agenda.sync_attention {
        let next = attention
            .next_refresh_at
            .map_or_else(|| "none".to_owned(), time);
        output.push_str(&format!(
            "\n{} | {} | attempt {} | next {}",
            today_preview(&attention.source_name),
            attention.status.as_str(),
            attention.attempt,
            next,
        ));
    }
    output.push_str("\n\nFree windows (08:00–18:00, minimum 30 minutes):");
    if agenda.free_windows.is_empty() {
        output.push_str("\nNone.");
    } else {
        for window in &agenda.free_windows {
            output.push_str(&format!(
                "\n{} to {}",
                time(window.starts_at),
                clock(window.ends_at),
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

        crate::command::readable::assert_readable(&output);
        assert!(output.contains("Calendar sync attention: 1"));
        assert!(output.contains("\nWork | retry_wait | attempt 2 | next Oct 1 13:00"));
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
            item.action(WindowAction::new(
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
        crate::command::readable::assert_window_readable(&window);
        let text = calendar_sources(std::slice::from_ref(&source), chrono_tz::UTC, now);
        crate::command::readable::assert_readable(&text);
        assert!(text.contains("\nWork | https | events 12 | refreshed never"));
        crate::command::readable::assert_readable(&calendar_source_added(&source));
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
