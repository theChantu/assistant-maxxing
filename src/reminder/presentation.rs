//! How reminder command results are shown to the owner.

use chrono_tz::Tz;

use crate::{
    command::presentation::*,
    reminder::{Reminder, ReminderStatus},
};

const REMINDER_PREVIEW_CHARS: usize = 80;

pub(crate) fn reminders(reminders: &[Reminder], timezone: Tz) -> String {
    if reminders.is_empty() {
        return "No matching reminders.".to_owned();
    }
    reminders
        .iter()
        .map(|reminder| {
            let status = match reminder.status {
                ReminderStatus::Pending => "pending",
                ReminderStatus::Queued => "queued for delivery",
                ReminderStatus::Delivered => "delivered",
                ReminderStatus::Failed => "delivery failed",
                ReminderStatus::Cancelled => "cancelled",
            };
            format!(
                "{} | {} | {} | {}",
                reminder.id,
                reminder.due_at.with_timezone(&timezone).to_rfc3339(),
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

        let output = reminders(&[reminder], chrono_tz::America::New_York);
        assert!(output.contains("2026-08-05T12:00:00-04:00"));
        assert!(output.contains("Call Mom"));
        assert_eq!(truncate_chars("🙂🙂🙂", 2), "🙂🙂...");
    }
}
