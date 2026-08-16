use chrono_tz::Tz;
use teloxide::prelude::{Bot, Message, Requester};
use uuid::Uuid;

use crate::{
    application::ApplicationServices,
    identity::User,
    reminder::{CancelReminderOutcome, Reminder, ReminderListFilter, ReminderStatus},
};

use super::TelegramError;

const LIST_LIMIT: u32 = 20;
const PREVIEW_CHARS: usize = 80;

pub(super) async fn list(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    user: &User,
    filter: Option<&str>,
) -> Result<(), TelegramError> {
    let filter = match filter {
        None | Some("active") => ReminderListFilter::Active,
        Some("all") => ReminderListFilter::All,
        Some(_) => return send_usage(bot, message, "/reminders [active|all]").await,
    };
    let reminders = services.list_reminders(user, filter, LIST_LIMIT).await?;
    bot.send_message(message.chat.id, format_reminders(&reminders, user.timezone))
        .await?;
    Ok(())
}

pub(super) async fn cancel(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    user: &User,
    arguments: &str,
) -> Result<(), TelegramError> {
    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    let [id, "confirm"] = fields.as_slice() else {
        return send_usage(bot, message, "/reminder_cancel <reminder-id> confirm").await;
    };
    let Ok(id) = Uuid::parse_str(id) else {
        return send_usage(bot, message, "/reminder_cancel <reminder-id> confirm").await;
    };
    let idempotency_key = format!(
        "telegram:{}:{}:cancel:{id}",
        message.chat.id.0, message.id.0
    );
    let response = match services
        .cancel_reminder(user, id, &idempotency_key, chrono::Utc::now())
        .await?
    {
        CancelReminderOutcome::Cancelled => "Reminder cancelled.",
        CancelReminderOutcome::Processing => {
            "That reminder is already being delivered and cannot be cancelled."
        }
        CancelReminderOutcome::Delivered => "That reminder was already delivered.",
        CancelReminderOutcome::NotFound => "Reminder not found.",
        CancelReminderOutcome::IdempotencyConflict => {
            "That cancellation conflicts with an earlier action."
        }
    };
    bot.send_message(message.chat.id, response).await?;
    Ok(())
}

pub(super) async fn timezone(
    bot: &Bot,
    message: &Message,
    services: &ApplicationServices,
    user: &User,
    value: Option<&str>,
) -> Result<(), TelegramError> {
    let Some(value) = value else {
        bot.send_message(
            message.chat.id,
            format!("Your timezone is {}.", user.timezone.name()),
        )
        .await?;
        return Ok(());
    };
    let Ok(timezone) = value.parse::<Tz>() else {
        bot.send_message(
            message.chat.id,
            "Invalid IANA timezone. Example: /timezone America/New_York",
        )
        .await?;
        return Ok(());
    };
    services
        .update_timezone(user, timezone, chrono::Utc::now())
        .await?;
    bot.send_message(
        message.chat.id,
        format!("Timezone updated to {}.", timezone.name()),
    )
    .await?;
    Ok(())
}

fn format_reminders(reminders: &[Reminder], timezone: Tz) -> String {
    if reminders.is_empty() {
        return "No matching reminders.".to_owned();
    }
    reminders
        .iter()
        .map(|reminder| {
            let status = match reminder.status {
                ReminderStatus::Pending => "pending",
                ReminderStatus::Processing => "delivery in progress",
                ReminderStatus::Delivered => "delivered",
                ReminderStatus::Cancelled => "cancelled",
            };
            format!(
                "{} | {} | {} | {}",
                reminder.id,
                reminder.due_at.with_timezone(&timezone).to_rfc3339(),
                status,
                truncate_chars(&reminder.content, PREVIEW_CHARS)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let preview = chars.by_ref().take(max_chars).collect::<String>();
    if chars.next().is_some() {
        format!("{preview}...")
    } else {
        preview
    }
}

async fn send_usage(bot: &Bot, message: &Message, usage: &str) -> Result<(), TelegramError> {
    bot.send_message(message.chat.id, format!("Usage: {usage}"))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};

    use super::{format_reminders, truncate_chars};
    use crate::{
        identity::UserId,
        reminder::{Reminder, ReminderStatus},
        transport::test_delivery_target,
    };

    #[test]
    fn formats_bounded_local_reminder_list() {
        let due_at = Utc.with_ymd_and_hms(2026, 8, 5, 16, 0, 0).single().unwrap();
        let reminder = Reminder {
            id: uuid::Uuid::nil(),
            user_id: UserId::from_i64(1),
            delivery_target: test_delivery_target("1"),
            content: "Call Mom".to_owned(),
            creation_idempotency_key: "create".to_owned(),
            cancellation_idempotency_key: None,
            due_at,
            status: ReminderStatus::Pending,
            attempt_count: 0,
            next_attempt_at: due_at,
            claimed_at: None,
            last_error: None,
            created_at: due_at,
            delivered_at: None,
            cancelled_at: None,
        };

        let result = format_reminders(&[reminder], chrono_tz::America::New_York);

        assert!(result.contains("2026-08-05T12:00:00-04:00"));
        assert!(result.contains("Call Mom"));
    }

    #[test]
    fn truncates_unicode_without_splitting_characters() {
        assert_eq!(truncate_chars("🙂🙂🙂", 2), "🙂🙂...");
    }
}
