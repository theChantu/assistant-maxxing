use chrono::{DateTime, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::{identity::UserId, transport::DeliveryTarget};

pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod presentation;
pub(crate) mod store;
pub(crate) mod tools;
pub(crate) mod worker;

pub(crate) const MAX_REMINDER_CONTENT_BYTES: usize = 1500;
pub(crate) const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reminder {
    pub(crate) id: Uuid,
    pub(crate) user_id: UserId,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) content: String,
    pub(crate) creation_idempotency_key: String,
    pub(crate) cancellation_idempotency_key: Option<String>,
    pub(crate) due_at: DateTime<Utc>,
    pub(crate) status: ReminderStatus,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) delivered_at: Option<DateTime<Utc>>,
    pub(crate) failed_at: Option<DateTime<Utc>>,
    pub(crate) cancelled_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewReminder {
    pub(crate) id: Uuid,
    pub(crate) user_id: UserId,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) content: String,
    pub(crate) idempotency_key: String,
    pub(crate) due_at: DateTime<Utc>,
    pub(crate) created_at: DateTime<Utc>,
}

impl NewReminder {
    pub(crate) fn new(
        user_id: UserId,
        delivery_target: DeliveryTarget,
        content: impl Into<String>,
        due_at: DateTime<Utc>,
        created_at: DateTime<Utc>,
        idempotency_key: impl Into<String>,
    ) -> Result<Self, ReminderValidationError> {
        let content = content.into();
        if content.trim().is_empty() {
            return Err(ReminderValidationError::EmptyContent);
        }
        if content.len() > MAX_REMINDER_CONTENT_BYTES {
            return Err(ReminderValidationError::ContentTooLong);
        }
        let idempotency_key = idempotency_key.into();
        validate_idempotency_key(&idempotency_key)?;
        if due_at <= created_at {
            return Err(ReminderValidationError::DueTimeNotFuture);
        }

        Ok(Self {
            id: Uuid::new_v4(),
            user_id,
            delivery_target,
            content,
            idempotency_key,
            due_at,
            created_at,
        })
    }
}

pub(crate) fn validate_idempotency_key(key: &str) -> Result<(), ReminderValidationError> {
    if key.trim().is_empty() {
        return Err(ReminderValidationError::EmptyIdempotencyKey);
    }
    if key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
        return Err(ReminderValidationError::IdempotencyKeyTooLong);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReminderListFilter {
    Active,
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CreateReminderOutcome {
    Created(Reminder),
    Existing(Reminder),
    IdempotencyConflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CancelReminderOutcome {
    Cancelled,
    Processing,
    Delivered,
    Failed,
    NotFound,
    IdempotencyConflict,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SnoozeReminderOutcome {
    Snoozed(Reminder),
    Replayed(Reminder),
    Processing,
    Delivered,
    Failed,
    Cancelled,
    LinkedTodo,
    NotFound,
    IdempotencyConflict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReminderStatus {
    Pending,
    Queued,
    Delivered,
    Failed,
    Cancelled,
}

impl ReminderStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl TryFrom<&str> for ReminderStatus {
    type Error = ReminderStatusError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "pending" => Ok(Self::Pending),
            "queued" => Ok(Self::Queued),
            "delivered" => Ok(Self::Delivered),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            value => Err(ReminderStatusError(value.to_owned())),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum ReminderValidationError {
    #[error("reminder content cannot be blank")]
    EmptyContent,

    #[error("reminder content cannot exceed {MAX_REMINDER_CONTENT_BYTES} bytes")]
    ContentTooLong,

    #[error("reminder due time must be after creation time")]
    DueTimeNotFuture,

    #[error("reminder idempotency key cannot be blank")]
    EmptyIdempotencyKey,

    #[error("reminder idempotency key cannot exceed {MAX_IDEMPOTENCY_KEY_BYTES} bytes")]
    IdempotencyKeyTooLong,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("unknown reminder status {0}")]
pub(crate) struct ReminderStatusError(String);

impl ReminderStatusError {
    pub(super) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use crate::{identity::UserId, transport::test_delivery_target};

    use super::{MAX_REMINDER_CONTENT_BYTES, NewReminder, ReminderStatus, ReminderValidationError};

    #[test]
    fn rejects_blank_content() {
        let now = Utc::now();

        let error = NewReminder::new(
            UserId::from_i64(1),
            test_delivery_target("1"),
            "   ",
            now,
            now,
            "create-1",
        )
        .expect_err("reminder should fail");

        assert_eq!(error, ReminderValidationError::EmptyContent);
    }

    #[test]
    fn enforces_content_byte_limit() {
        let now = Utc::now();
        let valid = "x".repeat(MAX_REMINDER_CONTENT_BYTES);
        assert!(
            NewReminder::new(
                UserId::from_i64(1),
                test_delivery_target("1"),
                valid,
                now + chrono::TimeDelta::seconds(1),
                now,
                "create-1"
            )
            .is_ok()
        );

        let too_long = "é".repeat(MAX_REMINDER_CONTENT_BYTES / 2 + 1);
        let error = NewReminder::new(
            UserId::from_i64(1),
            test_delivery_target("1"),
            too_long,
            now + chrono::TimeDelta::seconds(1),
            now,
            "create-2",
        )
        .expect_err("byte limit should be enforced");

        assert_eq!(error, ReminderValidationError::ContentTooLong);
    }

    #[test]
    fn rejects_blank_idempotency_key() {
        let now = Utc::now();
        let error = NewReminder::new(
            UserId::from_i64(1),
            test_delivery_target("1"),
            "content",
            now,
            now,
            "\n\t",
        )
        .expect_err("blank key should fail");

        assert_eq!(error, ReminderValidationError::EmptyIdempotencyKey);
    }

    #[test]
    fn rejects_due_time_at_or_before_creation() {
        let now = Utc::now();
        let error = NewReminder::new(
            UserId::from_i64(1),
            test_delivery_target("1"),
            "content",
            now,
            now,
            "create-1",
        )
        .expect_err("due time should be in the future");

        assert_eq!(error, ReminderValidationError::DueTimeNotFuture);
    }

    #[test]
    fn converts_known_statuses() {
        assert_eq!(
            ReminderStatus::try_from("queued").expect("status should parse"),
            ReminderStatus::Queued
        );
        assert_eq!(ReminderStatus::Delivered.as_str(), "delivered");
    }

    #[test]
    fn rejects_unknown_status() {
        assert!(ReminderStatus::try_from("unknown").is_err());
    }
}
