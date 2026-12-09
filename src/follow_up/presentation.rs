//! How follow up command results are shown to the owner.

use chrono_tz::Tz;

use crate::follow_up::FollowUp;

pub(crate) fn follow_ups(follow_ups: &[FollowUp], timezone: Tz) -> String {
    if follow_ups.is_empty() {
        return "No follow-ups. Mention something coming up that matters to you and I can offer to check in afterwards.".to_owned();
    }
    let lines = follow_ups
        .iter()
        .map(|follow_up| {
            format!(
                "{} | {} | {} | {}",
                follow_up.id,
                crate::follow_up::tools::local_label(follow_up.check_in_at, timezone),
                follow_up.topic,
                follow_up.status.as_str()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{lines}\nCancel a scheduled one with /followup cancel <id>.")
}
