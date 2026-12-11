//! How follow up command results are shown to the owner.

use chrono_tz::Tz;

use crate::{
    command::{
        presentation::one_line,
        window::{After, Window, WindowAction, WindowItem},
    },
    follow_up::{FollowUp, FollowUpStatus},
};

pub(crate) fn follow_ups(follow_ups: &[FollowUp], timezone: Tz) -> String {
    if follow_ups.is_empty() {
        return "No follow-ups. Mention something coming up that matters to you and I can offer to check in afterwards.".to_owned();
    }
    let lines = follow_ups
        .iter()
        .map(|follow_up| {
            format!(
                "{} | {} | {}",
                crate::follow_up::tools::local_label(follow_up.check_in_at, timezone),
                one_line(&follow_up.topic),
                follow_up.status.as_str()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{lines}\nTo cancel a scheduled one, ask me, or open /followup in the workspace.")
}

/// Follow-ups to browse, from `/followup`.
pub(crate) fn follow_up_window(follow_ups: &[FollowUp], timezone: Tz) -> Window {
    let mut window = Window::new("Follow-ups", "/followup").empty(
        "No follow-ups. Mention something coming up that matters to you and I can offer to check in afterwards.",
    );
    for follow_up in follow_ups {
        let mut item = WindowItem::new(one_line(&follow_up.topic)).meta(format!(
            "{} · {}",
            crate::follow_up::tools::local_label(follow_up.check_in_at, timezone),
            follow_up.status.as_str()
        ));
        if !follow_up.note.trim().is_empty() {
            item = item.detail(one_line(&follow_up.note));
        }
        if follow_up.status == FollowUpStatus::Scheduled {
            item = item.action(
                WindowAction::new(
                    "Cancel",
                    format!("/followup cancel {}", follow_up.id),
                    After::Refresh,
                )
                .confirmed(),
            );
        }
        window = window.item(item);
    }
    window
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::*;
    use crate::follow_up::FollowUpId;

    #[test]
    fn scheduled_follow_ups_can_be_cancelled_from_their_window() {
        let at = Utc.with_ymd_and_hms(2026, 8, 5, 16, 0, 0).single().unwrap();
        let follow_up = |status| FollowUp {
            id: FollowUpId::new(),
            topic: "The\ninterview".into(),
            note: "Ask how it went".into(),
            check_in_at: at,
            status,
            created_at: at,
            settled_at: None,
        };
        let window = follow_up_window(
            &[
                follow_up(FollowUpStatus::Scheduled),
                follow_up(FollowUpStatus::Asked),
            ],
            chrono_tz::UTC,
        );
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        let text = follow_ups(&[follow_up(FollowUpStatus::Scheduled)], chrono_tz::UTC);
        crate::command::readable::assert_readable(&text);
        assert!(text.starts_with("Wed 5 Aug, 16:00 | The interview | scheduled"));
        assert_eq!(window.items[0].label, "The interview");
        assert_eq!(window.items[0].detail, ["Ask how it went"]);
        assert!(window.items[0].actions[0].confirm);
        assert!(window.items[1].actions.is_empty());
    }
}
