//! How proactive command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::proactive::ProactiveSettings;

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
