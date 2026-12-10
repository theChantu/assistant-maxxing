//! How proactive command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    command::{
        presentation::short_time,
        window::{After, Window, WindowAction, WindowItem},
    },
    proactive::ProactiveSettings,
};

pub(crate) fn proactive(
    settings: &ProactiveSettings,
    scheduled_follow_ups: u64,
    timezone: Tz,
    now: DateTime<Utc>,
) -> String {
    let snooze = settings.snoozed_until.map_or_else(
        || "not snoozed".to_owned(),
        |until| {
            if until <= now {
                "not snoozed".to_owned()
            } else {
                format!(
                    "snoozed until {}",
                    until.with_timezone(&timezone).to_rfc3339()
                )
            }
        },
    );
    format!(
        "Proactive check-ins: {}\nQuiet hours: {}-{} {}\nDaily limit: {}\n{}\nFollow-ups scheduled: {} (see /followup)",
        if settings.enabled { "on" } else { "off" },
        settings.quiet_start.format("%H:%M"),
        settings.quiet_end.format("%H:%M"),
        timezone.name(),
        settings.daily_limit,
        snooze,
        scheduled_follow_ups,
    )
}

/// Check-in settings as rows to change, from `/proactive`.
pub(crate) fn proactive_window(
    settings: &ProactiveSettings,
    scheduled_follow_ups: u64,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let quiet = format!(
        "{} {}",
        settings.quiet_start.format("%H:%M"),
        settings.quiet_end.format("%H:%M")
    );
    let snoozed = settings.snoozed_until.filter(|until| *until > now);
    let mut snooze = WindowItem::new("Snooze")
        .meta(snoozed.map_or_else(
            || "not snoozed".to_owned(),
            |until| format!("until {}", short_time(until, timezone, now)),
        ))
        .action(
            WindowAction::new("Snooze", "/proactive snooze ", After::Refresh)
                .asking("For how long, as 2h or 3d", "1d"),
        );
    if snoozed.is_some() {
        snooze = snooze.action(WindowAction::new(
            "Stop snoozing",
            "/proactive snooze off",
            After::Refresh,
        ));
    }
    let (toggle, toggle_command) = if settings.enabled {
        ("Turn off", "/proactive off")
    } else {
        ("Turn on", "/proactive on")
    };
    Window::new("Check-ins", "/proactive")
        .intro("When your companion may reach out first.")
        .item(
            WindowItem::new("Check-ins")
                .meta(if settings.enabled { "on" } else { "off" })
                .action(WindowAction::new(toggle, toggle_command, After::Refresh)),
        )
        .item(
            WindowItem::new("Quiet hours")
                .meta(format!(
                    "{}–{} {}",
                    settings.quiet_start.format("%H:%M"),
                    settings.quiet_end.format("%H:%M"),
                    timezone.name()
                ))
                .action(
                    WindowAction::new("Change", "/proactive quiet ", After::Refresh)
                        .asking("Start and end, as 22:00 08:00", quiet),
                ),
        )
        .item(
            WindowItem::new("Daily limit")
                .meta(format!("{} a day", settings.daily_limit))
                .action(
                    WindowAction::new("Change", "/proactive limit ", After::Refresh)
                        .asking("Check-ins a day, 1 to 3", settings.daily_limit.to_string()),
                ),
        )
        .item(snooze)
        .item(
            WindowItem::new("Follow-ups")
                .meta(format!("{scheduled_follow_ups} scheduled"))
                .action(WindowAction::new("Open", "/followup", After::Open)),
        )
}

#[cfg(test)]
mod window_tests {
    use chrono::{NaiveTime, TimeZone};

    use super::*;

    #[test]
    fn the_check_in_window_toggles_and_prefills_the_current_values() {
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap();
        let settings = ProactiveSettings {
            enabled: true,
            quiet_start: NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
            quiet_end: NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
            daily_limit: 2,
            snoozed_until: Some(now + chrono::TimeDelta::hours(3)),
            delivery_target: None,
        };
        let window = proactive_window(&settings, 1, chrono_tz::UTC, now);
        crate::command::window::assert_commands_parse(&window);
        assert_eq!(window.items[0].actions[0].command, "/proactive off");
        assert_eq!(
            window.items[1].actions[0].input.as_ref().unwrap().initial,
            "22:00 08:00"
        );
        assert_eq!(window.items[3].meta.as_deref(), Some("until Dec 9 15:00"));
        assert_eq!(window.items[3].actions[1].command, "/proactive snooze off");
    }
}
