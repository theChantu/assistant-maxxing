//! How `/companion` shows the settings, the self, and its history.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use super::{CompanionSelf, SelfFields, SelfRevision};
use crate::behavior::BehaviorSettings;

/// The tone settings followed by the self.
pub(crate) fn overview(
    settings: &BehaviorSettings,
    current: &CompanionSelf,
    now: DateTime<Utc>,
) -> String {
    let low_energy = match settings.low_energy_until {
        Some(until) if settings.low_energy_active(now) => {
            format!("on until {}", until.to_rfc3339())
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

pub(crate) fn revision(saved: &SelfRevision, timezone: Tz) -> String {
    format!("{}\n{}", heading(saved, timezone), fields(&saved.fields))
}

/// Newest first: who changed what, and when.
pub(crate) fn history(revisions: &[SelfRevision], timezone: Tz) -> String {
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
            format!("{} · {changed}", heading(saved, timezone))
        })
        .collect::<Vec<_>>();
    format!(
        "{}\n\n/companion show <revision> shows one; /companion undo reverts the latest change.",
        lines.join("\n")
    )
}

fn heading(saved: &SelfRevision, timezone: Tz) -> String {
    let source = match saved.restored_from {
        Some(0) => "owner restored the empty self".to_owned(),
        Some(from) => format!("owner restored revision {from}"),
        None => format!("by {}", saved.source.as_str()),
    };
    format!(
        "Revision {} · {} · {source}",
        saved.revision,
        saved
            .created_at
            .with_timezone(&timezone)
            .format("%Y-%m-%d %H:%M")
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
        let text = history(
            &[
                saved(3, "Juno", Source::Owner, Some(1)),
                saved(2, "Vega", Source::Companion, None),
                saved(1, "Juno", Source::Owner, None),
            ],
            chrono_tz::UTC,
        );
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(
            lines[..3],
            [
                "Revision 3 · 2026-12-09 12:30 · owner restored revision 1 · changed name",
                "Revision 2 · 2026-12-09 12:30 · by companion · changed name, about you",
                "Revision 1 · 2026-12-09 12:30 · by owner · changed name",
            ]
        );
        assert!(history(&[], chrono_tz::UTC).starts_with("No changes yet"));
    }
}
