//! How `/companion` shows the settings, the self, and its history.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::{CompanionSelf, SelfFields, SelfRevision};
use crate::{
    behavior::BehaviorSettings,
    command::{
        presentation::{one_line, short_time},
        window::{After, Window, WindowAction, WindowItem},
    },
};

/// The companion's settings as rows to edit, from `/companion`.
pub(crate) fn companion_window(
    settings: &BehaviorSettings,
    current: &CompanionSelf,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let fields = &current.fields;
    let list = |values: &[String]| (!values.is_empty()).then(|| values.join(", "));
    let text_fields = [
        ("Name", "name", fields.name.clone()),
        ("Traits", "traits", list(&fields.traits)),
        ("Interests", "interests", list(&fields.interests)),
        ("About me", "about me", fields.about_me.clone()),
        ("About you", "about you", fields.about_you.clone()),
    ];
    let mut window = Window::new("Companion", "/companion").intro(format!(
        "Who your companion is and how it talks. Revision {}.",
        current.revision
    ));
    for (label, command, value) in text_fields {
        let mut item = WindowItem::new(label).meta(
            value
                .as_deref()
                .map_or_else(|| "not set".to_owned(), |value| truncate(value, 40)),
        );
        if let Some(value) = &value {
            item = item.detail(one_line(value));
        }
        item = item.action(
            WindowAction::new("Edit", format!("/companion {command} "), After::Refresh)
                .asking(label, value.as_deref().map(one_line).unwrap_or_default()),
        );
        if value.is_some() {
            item = item.action(WindowAction::new(
                "Clear",
                format!("/companion {command} off"),
                After::Refresh,
            ));
        }
        window = window.item(item);
    }
    let profile = settings.profile.as_str();
    window = window.item(
        WindowItem::new("Tone")
            .meta(profile)
            .detail("Balanced, warm or direct.")
            .action(
                WindowAction::new("Change", "/companion profile ", After::Refresh)
                    .asking("Tone: balanced, warm or direct", profile),
            ),
    );
    let low_energy = match settings.low_energy_until {
        Some(until) if settings.low_energy_active(now) => {
            format!("on until {}", short_time(until, timezone, now))
        }
        _ => "off".to_owned(),
    };
    let mut quiet = WindowItem::new("Low-energy mode")
        .meta(low_energy)
        .detail("Shorter, gentler replies and no check-ins for a while.")
        .action(
            WindowAction::new("Turn on", "/companion low_energy ", After::Refresh)
                .asking("For how many hours, 1 to 168", "8"),
        );
    if settings.low_energy_active(now) {
        quiet = quiet.action(WindowAction::new(
            "Turn off",
            "/companion low_energy off",
            After::Refresh,
        ));
    }
    window
        .item(quiet)
        .item(
            WindowItem::new("History")
                .detail("Every change, and who made it.")
                .action(WindowAction::new("Open", "/companion history", After::Open)),
        )
        .item(
            WindowItem::new("Undo the last change").action(WindowAction::new(
                "Undo",
                "/companion undo",
                After::Refresh,
            )),
        )
}

/// Saved revisions of the self, from `/companion history`, each one to restore.
pub(crate) fn history_window(history: &[SelfRevision], timezone: Tz, now: DateTime<Utc>) -> Window {
    let mut window =
        Window::new("Companion history", "/companion history").empty("Nothing has been saved yet.");
    for (index, saved) in history.iter().enumerate() {
        let mut item = WindowItem::new(format!("Revision {}", saved.revision)).meta(short_time(
            saved.created_at,
            timezone,
            now,
        ));
        for line in self::fields(&saved.fields).lines() {
            item = item.detail(one_line(line));
        }
        // The newest is the current one.
        if index > 0 {
            item = item.action(WindowAction::new(
                "Restore",
                format!("/companion rollback {}", saved.revision),
                After::Refresh,
            ));
        }
        window = window.item(item);
    }
    window
}

fn truncate(value: &str, length: usize) -> String {
    crate::command::presentation::truncate_chars(&one_line(value), length)
}

/// The tone settings followed by the self.
pub(crate) fn overview(
    settings: &BehaviorSettings,
    current: &CompanionSelf,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let low_energy = match settings.low_energy_until {
        Some(until) if settings.low_energy_active(now) => {
            format!("on until {}", short_time(until, timezone, now))
        }
        _ => "off".to_owned(),
    };
    let tone = format!(
        "Companion profile: {}\nLow-energy mode: {low_energy}",
        settings.profile.as_str()
    );
    if current.fields.is_empty() {
        return format!("{tone}\n\nNo name or self yet. Try /companion name <name>.");
    }
    format!(
        "{tone}\n\n{}\nRevision {} · /companion history shows every change.",
        fields(&current.fields),
        current.revision
    )
}

/// One line per set field.
pub(crate) fn fields(fields: &SelfFields) -> String {
    let mut lines = Vec::new();
    if let Some(name) = &fields.name {
        lines.push(format!("Name: {name}"));
    }
    if !fields.traits.is_empty() {
        lines.push(format!("Traits: {}", fields.traits.join(", ")));
    }
    if !fields.interests.is_empty() {
        lines.push(format!("Interests: {}", fields.interests.join(", ")));
    }
    if let Some(text) = &fields.about_me {
        lines.push(format!("About me: {text}"));
    }
    if let Some(text) = &fields.about_you {
        lines.push(format!("About you: {text}"));
    }
    if lines.is_empty() {
        "(empty)".to_owned()
    } else {
        lines.join("\n")
    }
}

pub(crate) fn edited(label: &str, saved: &CompanionSelf) -> String {
    format!("{label} saved as revision {}.", saved.revision)
}

pub(crate) fn restored(restored: &CompanionSelf) -> String {
    format!(
        "Restored as revision {}:\n{}",
        restored.revision,
        fields(&restored.fields)
    )
}

pub(crate) fn revision(saved: &SelfRevision, timezone: Tz, now: DateTime<Utc>) -> String {
    format!(
        "{}\n{}",
        heading(saved, timezone, now),
        fields(&saved.fields)
    )
}

/// Newest first: who changed what, and when.
pub(crate) fn history(revisions: &[SelfRevision], timezone: Tz, now: DateTime<Utc>) -> String {
    if revisions.is_empty() {
        return "No changes yet. Try /companion name <name>.".to_owned();
    }
    let lines = revisions
        .iter()
        .enumerate()
        .map(|(index, saved)| {
            let previous = revisions
                .get(index + 1)
                .map(|older| older.fields.clone())
                .unwrap_or_default();
            let changed = changed_fields(&previous, &saved.fields);
            let changed = if changed.is_empty() {
                "no change".to_owned()
            } else {
                format!("changed {}", changed.join(", "))
            };
            format!("{} · {changed}", heading(saved, timezone, now))
        })
        .collect::<Vec<_>>();
    format!(
        "{}\n\n/companion show <revision> shows one; /companion undo reverts the latest change.",
        lines.join("\n")
    )
}

fn heading(saved: &SelfRevision, timezone: Tz, now: DateTime<Utc>) -> String {
    let source = match saved.restored_from {
        Some(0) => "owner restored the empty self".to_owned(),
        Some(from) => format!("owner restored revision {from}"),
        None => format!("by {}", saved.source.as_str()),
    };
    format!(
        "Revision {} · {} · {source}",
        saved.revision,
        short_time(saved.created_at, timezone, now)
    )
}

fn changed_fields(before: &SelfFields, after: &SelfFields) -> Vec<&'static str> {
    [
        ("name", before.name != after.name),
        ("traits", before.traits != after.traits),
        ("interests", before.interests != after.interests),
        ("about me", before.about_me != after.about_me),
        ("about you", before.about_you != after.about_you),
    ]
    .into_iter()
    .filter_map(|(label, changed)| changed.then_some(label))
    .collect()
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;
    use crate::companion::Source;

    fn saved(
        revision: u64,
        name: &str,
        source: Source,
        restored_from: Option<u64>,
    ) -> SelfRevision {
        SelfRevision {
            revision,
            fields: SelfFields {
                name: Some(name.into()),
                about_you: (revision > 1).then(|| "Runs marathons.".to_owned()),
                ..SelfFields::default()
            },
            source,
            restored_from,
            created_at: Utc.with_ymd_and_hms(2026, 12, 9, 12, 30, 0).unwrap(),
        }
    }

    #[test]
    fn history_names_who_changed_which_fields() {
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 12, 30, 0).unwrap();
        let text = history(
            &[
                saved(3, "Juno", Source::Owner, Some(1)),
                saved(2, "Vega", Source::Companion, None),
                saved(1, "Juno", Source::Owner, None),
            ],
            chrono_tz::UTC,
            now,
        );
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(
            lines[..3],
            [
                "Revision 3 · Dec 9 12:30 · owner restored revision 1 · changed name",
                "Revision 2 · Dec 9 12:30 · by companion · changed name, about you",
                "Revision 1 · Dec 9 12:30 · by owner · changed name",
            ]
        );
        assert!(history(&[], chrono_tz::UTC, now).starts_with("No changes yet"));
    }

    #[test]
    fn the_companion_window_edits_each_field_prefilled() {
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 12, 30, 0).unwrap();
        let current = CompanionSelf {
            revision: 2,
            fields: saved(2, "Juno", Source::Owner, None).fields,
        };
        let settings = BehaviorSettings {
            profile: crate::behavior::CompanionProfile::Warm,
            low_energy_until: None,
        };
        let window = companion_window(&settings, &current, chrono_tz::UTC, now);
        crate::command::window::assert_commands_parse(&window);
        let name = &window.items[0];
        assert_eq!(name.meta.as_deref(), Some("Juno"));
        assert_eq!(name.actions[0].input.as_ref().unwrap().initial, "Juno");
        assert_eq!(name.actions[1].command, "/companion name off");
        let traits = &window.items[1];
        assert_eq!(traits.meta.as_deref(), Some("not set"));
        assert_eq!(traits.actions.len(), 1, "nothing to clear");
        let about_me = &window.items[3];
        assert_eq!(about_me.actions[0].command, "/companion about me ");
        let tone = window
            .items
            .iter()
            .find(|item| item.label == "Tone")
            .unwrap();
        assert_eq!(tone.meta.as_deref(), Some("warm"));

        let history = history_window(
            &[
                saved(2, "Juno", Source::Owner, None),
                saved(1, "Vega", Source::Owner, None),
            ],
            chrono_tz::UTC,
            now,
        );
        crate::command::window::assert_commands_parse(&history);
        assert!(history.items[0].actions.is_empty());
        assert_eq!(history.items[1].actions[0].command, "/companion rollback 1");
    }
}
