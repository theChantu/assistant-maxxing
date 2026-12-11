//! How mood entries are shown to the owner: a plain summary, never a score or a judgement.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::{MoodEntry, MoodLevel};
use crate::command::{
    presentation::{one_line, short_time},
    window::{After, Window, WindowAction, WindowItem},
};

/// The periods `/mood` can show, as the argument that selects each.
pub(crate) const PERIODS: [(&str, i64); 2] = [("7d", 7), ("30d", 30)];

/// One line about the period, such as "Mostly okay over the last 7 days (4 entries)."
pub(crate) fn summary(entries: &[MoodEntry], days: i64) -> String {
    if entries.is_empty() {
        return format!(
            "Nothing logged in the last {days} days. Log how you feel with /mood <great|good|okay|low|rough> [note]."
        );
    }
    let total = entries
        .iter()
        .map(|entry| f32::from(entry.level.weight()))
        .sum::<f32>();
    let average = MoodLevel::nearest(total / entries.len() as f32);
    let count = match entries.len() {
        1 => "1 entry".to_owned(),
        count => format!("{count} entries"),
    };
    format!(
        "Mostly {} over the last {days} days ({count}).",
        average.as_str()
    )
}

fn label(entry: &MoodEntry) -> String {
    let mut level = entry.level.as_str().to_owned();
    level[..1].make_ascii_uppercase();
    match &entry.note {
        Some(note) => format!("{level} · {}", one_line(note)),
        None => level,
    }
}

pub(crate) fn entries(
    entries: &[MoodEntry],
    days: i64,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let mut output = summary(entries, days);
    for entry in entries {
        output.push_str(&format!(
            "\n{} | {}",
            short_time(entry.logged_at, timezone, now),
            label(entry),
        ));
    }
    output
}

/// Entries to look back over or forget, from `/mood [7d|30d]`.
pub(crate) fn mood_window(
    entries: &[MoodEntry],
    period: &str,
    days: i64,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let mut window = Window::new("Mood", format!("/mood {period}"))
        .intro(format!(
            "{}\nOnly you see these. They make your companion gentler, never pushier.",
            summary(entries, days)
        ))
        .empty("Nothing logged in this period.");
    for (label, _) in PERIODS {
        window = window.view(label, format!("/mood {label}"));
    }
    for entry in entries {
        window = window.item(
            WindowItem::new(self::label(entry))
                .meta(short_time(entry.logged_at, timezone, now))
                .detail(format!("Logged by the {}", entry.source.as_str()))
                .action(
                    WindowAction::new(
                        "Forget",
                        format!("/mood forget {} confirm", entry.id),
                        After::Refresh,
                    )
                    .confirmed(),
                ),
        );
    }
    if !entries.is_empty() {
        window = window.item(
            WindowItem::new("Forget everything")
                .detail("Deletes every mood entry, not just these.")
                .action(
                    WindowAction::new("Forget all", "/mood forget all confirm", After::Refresh)
                        .confirmed(),
                ),
        );
    }
    window
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mood::{MoodEntryId, Source, store::tests::now};

    fn entry(level: MoodLevel, note: Option<&str>) -> MoodEntry {
        MoodEntry {
            id: MoodEntryId::new(),
            level,
            note: note.map(str::to_owned),
            local_date: now().date_naive(),
            source: Source::Owner,
            logged_at: now(),
        }
    }

    fn entries_text(logged: &[MoodEntry]) -> String {
        super::entries(logged, 7, chrono_tz::UTC, now())
    }

    #[test]
    fn the_window_summarises_plainly_and_forgets_with_confirmation() {
        let entries = [
            entry(MoodLevel::Low, Some("rough day")),
            entry(MoodLevel::Good, None),
        ];
        let window = mood_window(&entries, "7d", 7, chrono_tz::UTC, now());
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        let text = entries_text(&entries);
        crate::command::readable::assert_readable(&text);
        assert!(text.ends_with("| Good"));
        assert!(
            window
                .intro
                .as_deref()
                .unwrap()
                .starts_with("Mostly okay over the last 7 days (2 entries).")
        );
        assert_eq!(window.items[0].label, "Low · rough day");
        assert_eq!(window.items[1].label, "Good");
        assert!(window.items.iter().all(|item| item.actions[0].confirm));
        assert_eq!(
            window.items[2].actions[0].command,
            "/mood forget all confirm"
        );
        assert_eq!(window.source, "/mood 7d");

        let empty = mood_window(&[], "30d", 30, chrono_tz::UTC, now());
        assert!(empty.items.is_empty(), "nothing to forget");
    }
}
