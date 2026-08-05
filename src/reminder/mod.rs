use chrono::{DateTime, Utc};
use thiserror::Error;
use uuid::Uuid;

use crate::identity::UserId;

pub(crate) mod store;
pub(crate) mod worker;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reminder {
    pub(crate) id: Uuid,
    pub(crate) user_id: UserId,
    pub(crate) chat_id: i64,
    pub(crate) content: String,
    pub(crate) due_at: DateTime<Utc>,
    pub(crate) status: ReminderStatus,
    pub(crate) attempt_count: u32,
    pub(crate) next_attempt_at: DateTime<Utc>,
    pub(crate) claimed_at: Option<DateTime<Utc>>,
    pub(crate) last_error: Option<String>,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) delivered_at: Option<DateTime<Utc>>,
    pub(crate) cancelled_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewReminder {
    pub(crate) id: Uuid,
    pub(crate) user_id: UserId,
    pub(crate) chat_id: i64,
    pub(crate) content: String,
    pub(crate) due_at: DateTime<Utc>,
    pub(crate) created_at: DateTime<Utc>,
}

impl NewReminder {
    pub(crate) fn new(
        user_id: UserId,
        chat_id: i64,
        content: impl Into<String>,
        due_at: DateTime<Utc>,
        created_at: DateTime<Utc>,
    ) -> Result<Self, ReminderValidationError> {
        let content = content.into();
        if content.trim().is_empty() {
            return Err(ReminderValidationError::EmptyContent);
        }

        Ok(Self {
            id: Uuid::new_v4(),
            user_id,
            chat_id,
            content,
            due_at,
            created_at,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReminderStatus {
    Pending,
    Processing,
    Delivered,
    Cancelled,
}

impl ReminderStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Processing => "processing",
            Self::Delivered => "delivered",
            Self::Cancelled => "cancelled",
        }
    }
}

impl TryFrom<&str> for ReminderStatus {
    type Error = ReminderStatusError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "pending" => Ok(Self::Pending),
            "processing" => Ok(Self::Processing),
            "delivered" => Ok(Self::Delivered),
            "cancelled" => Ok(Self::Cancelled),
            value => Err(ReminderStatusError(value.to_owned())),
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub(crate) enum ReminderValidationError {
    #[error("reminder content cannot be blank")]
    EmptyContent,
}

#[derive(Debug, Error, PartialEq, Eq)]
#[error("unknown reminder status {0}")]
pub(crate) struct ReminderStatusError(String);

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use crate::identity::UserId;

    use super::{NewReminder, ReminderStatus, ReminderValidationError};

    #[test]
    fn rejects_blank_content() {
        let now = Utc::now();

        let error = NewReminder::new(UserId::from_i64(1), 1, "   ", now, now)
            .expect_err("reminder should fail");

        assert_eq!(error, ReminderValidationError::EmptyContent);
    }

    #[test]
    fn converts_known_statuses() {
        assert_eq!(
            ReminderStatus::try_from("processing").expect("status should parse"),
            ReminderStatus::Processing
        );
        assert_eq!(ReminderStatus::Delivered.as_str(), "delivered");
    }

    #[test]
    fn rejects_unknown_status() {
        assert!(ReminderStatus::try_from("unknown").is_err());
    }
}
