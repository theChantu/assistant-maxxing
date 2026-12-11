//! How reminder command results are shown to the owner.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;

use crate::{
    command::{
        presentation::*,
        window::{After, Window, WindowAction, WindowItem},
    },
    reminder::{Reminder, ReminderStatus},
};

const REMINDER_PREVIEW_CHARS: usize = 80;

fn status(reminder: &Reminder) -> &'static str {
    match reminder.status {
        ReminderStatus::Pending => "pending",
        ReminderStatus::Queued => "queued for delivery",
        ReminderStatus::Delivered => "delivered",
        ReminderStatus::Failed => "delivery failed",
        ReminderStatus::Cancelled => "cancelled",
    }
}

/// Reminders to browse, from `/reminder [active|all]`.
pub(crate) fn reminder_window(
    reminders: &[Reminder],
    filter: Option<&str>,
    timezone: Tz,
    now: DateTime<Utc>,
) -> Window {
    let filter = filter.unwrap_or("active");
    let mut window = Window::new("Reminders", format!("/reminder {filter}"))
        .empty("No reminders here. Ask in the chat to be reminded of something.")
        .view("Active", "/reminder active")
        .view("All", "/reminder all");
    for reminder in reminders {
        let mut item = WindowItem::new(one_line(&reminder.content))
            .meta(short_time(reminder.due_at, timezone, now))
            .detail(status(reminder));
        if reminder.status == ReminderStatus::Pending {
            let id = reminder.id;
            item = item
                .action(
                    WindowAction::new("Snooze", format!("/reminder snooze {id} "), After::Refresh)
                        .asking("Snooze for, as 2h or 1d", "1h"),
                )
                .action(
                    WindowAction::new(
                        "Cancel",
                        format!("/reminder cancel {id} confirm"),
                        After::Refresh,
                    )
                    .confirmed(),
                );
        }
        window = window.item(item);
    }
    window
}

pub(crate) fn reminders(reminders: &[Reminder], timezone: Tz, now: DateTime<Utc>) -> String {
    if reminders.is_empty() {
        return "No matching reminders.".to_owned();
    }
    reminders
        .iter()
        .map(|reminder| {
            let status = status(reminder);
            format!(
                "{} | {} | {}",
                short_time(reminder.due_at, timezone, now),
                status,
                truncate_chars(&reminder.content, REMINDER_PREVIEW_CHARS)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use crate::{
        identity::UserId,
        reminder::{Reminder, ReminderStatus},
        transport::test_delivery_target,
    };

    use super::*;

    #[test]
    fn formats_reminders_in_the_users_timezone_and_bounds_unicode() {
        let due_at = Utc.with_ymd_and_hms(2026, 8, 5, 16, 0, 0).single().unwrap();
        let reminder = Reminder {
            id: uuid::Uuid::nil(),
            user_id: UserId::from_i64(1),
            delivery_target: test_delivery_target("1"),
            content: "Call Mom".into(),
            creation_idempotency_key: "create".into(),
            cancellation_idempotency_key: None,
            due_at,
            status: ReminderStatus::Pending,
            created_at: due_at,
            delivered_at: None,
            failed_at: None,
            cancelled_at: None,
        };

        let output = reminders(
            std::slice::from_ref(&reminder),
            chrono_tz::America::New_York,
            due_at,
        );
        crate::command::readable::assert_readable(&output);
        assert!(output.starts_with("Aug 5 12:00 | "));
        assert!(output.contains("Call Mom"));
        assert_eq!(truncate_chars("🙂🙂🙂", 2), "🙂🙂...");

        let window = reminder_window(&[reminder], None, chrono_tz::America::New_York, due_at);
        crate::command::window::assert_commands_parse(&window);
        crate::command::readable::assert_window_readable(&window);
        assert_eq!(window.source, "/reminder active");
        let item = &window.items[0];
        assert_eq!(item.meta.as_deref(), Some("Aug 5 12:00"));
        assert_eq!(item.actions[0].label, "Snooze");
        assert!(item.actions[1].confirm);
    }
}
