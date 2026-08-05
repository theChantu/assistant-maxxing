use std::{cmp, sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use teloxide::{Bot, RequestError, prelude::Requester, types::ChatId};
use thiserror::Error;
use tokio::{sync::watch, time::sleep};
use tracing::{error, info, warn};

use super::{
    ReminderOperationLocks,
    store::{ReminderStore, StoreError},
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const CLAIM_LEASE: TimeDelta = TimeDelta::minutes(5);
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60 * 60);

#[derive(Clone)]
pub(crate) struct ReminderWorker<S> {
    store: ReminderStore,
    sender: S,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    operation_locks: ReminderOperationLocks,
}

impl<S> ReminderWorker<S>
where
    S: ReminderSender,
{
    pub(crate) fn new(store: ReminderStore, sender: S) -> Self {
        Self {
            store,
            sender,
            clock: Arc::new(Utc::now),
            operation_locks: ReminderOperationLocks::default(),
        }
    }

    pub(crate) fn with_operation_locks(
        store: ReminderStore,
        sender: S,
        operation_locks: ReminderOperationLocks,
    ) -> Self {
        Self {
            store,
            sender,
            clock: Arc::new(Utc::now),
            operation_locks,
        }
    }

    #[cfg(test)]
    fn with_clock(
        store: ReminderStore,
        sender: S,
        clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            sender,
            clock: Arc::new(clock),
            operation_locks: ReminderOperationLocks::default(),
        }
    }

    pub(crate) async fn run(&self, mut shutdown: watch::Receiver<bool>) {
        info!("reminder worker started");

        loop {
            if *shutdown.borrow() {
                break;
            }

            match self.process_one(Utc::now()).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => error!(error = %error, "reminder worker iteration failed"),
            }

            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                () = sleep(POLL_INTERVAL) => {}
            }
        }

        info!("reminder worker stopped");
    }

    async fn process_one(&self, now: DateTime<Utc>) -> Result<bool, WorkerError> {
        let Some(reminder) = self.store.claim_due(now, now - CLAIM_LEASE).await? else {
            return Ok(false);
        };
        let _guard = self.operation_locks.guard(reminder.user_id).await;
        if !self.store.is_deliverable(&reminder).await? {
            return Ok(true);
        }

        info!(
            reminder_id = %reminder.id,
            chat_id = reminder.chat_id,
            attempt = reminder.attempt_count,
            "sending due reminder"
        );

        match self.sender.send(reminder.chat_id, &reminder.content).await {
            Ok(()) => {
                self.store.mark_delivered(&reminder, (self.clock)()).await?;
                info!(
                    reminder_id = %reminder.id,
                    chat_id = reminder.chat_id,
                    attempt = reminder.attempt_count,
                    "reminder delivered"
                );
            }
            Err(failure) => {
                let failed_at = (self.clock)();
                let delay = retry_delay(reminder.attempt_count, failure.retry_after);
                let retry_at = failed_at
                    + TimeDelta::from_std(delay)
                        .expect("bounded reminder retry delay should fit in chrono duration");
                self.store
                    .mark_failed(&reminder, retry_at, failure.kind.as_str())
                    .await?;
                warn!(
                    reminder_id = %reminder.id,
                    chat_id = reminder.chat_id,
                    attempt = reminder.attempt_count,
                    failure_kind = failure.kind.as_str(),
                    retry_delay_seconds = delay.as_secs(),
                    "reminder delivery failed; retry scheduled"
                );
            }
        }

        Ok(true)
    }
}

pub(crate) trait ReminderSender: Clone + Send + Sync + 'static {
    async fn send(&self, chat_id: i64, content: &str) -> Result<(), DeliveryFailure>;
}

impl ReminderSender for Bot {
    async fn send(&self, chat_id: i64, content: &str) -> Result<(), DeliveryFailure> {
        self.send_message(ChatId(chat_id), content)
            .await
            .map(|_| ())
            .map_err(DeliveryFailure::from)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeliveryFailure {
    kind: DeliveryFailureKind,
    retry_after: Option<Duration>,
}

impl From<RequestError> for DeliveryFailure {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::RetryAfter(seconds) => Self {
                kind: DeliveryFailureKind::RateLimited,
                retry_after: Some(seconds.duration()),
            },
            RequestError::Network(error) if error.is_timeout() => {
                Self::new(DeliveryFailureKind::Timeout)
            }
            RequestError::Network(_) => Self::new(DeliveryFailureKind::Network),
            RequestError::Api(_) => Self::new(DeliveryFailureKind::Api),
            RequestError::MigrateToChatId(_) => Self::new(DeliveryFailureKind::ChatMigrated),
            RequestError::InvalidJson { .. } => Self::new(DeliveryFailureKind::InvalidResponse),
            RequestError::Io(_) => Self::new(DeliveryFailureKind::Io),
        }
    }
}

impl DeliveryFailure {
    const fn new(kind: DeliveryFailureKind) -> Self {
        Self {
            kind,
            retry_after: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryFailureKind {
    Network,
    Timeout,
    RateLimited,
    Api,
    ChatMigrated,
    InvalidResponse,
    Io,
}

impl DeliveryFailureKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Timeout => "timeout",
            Self::RateLimited => "rate_limited",
            Self::Api => "telegram_api",
            Self::ChatMigrated => "chat_migrated",
            Self::InvalidResponse => "invalid_response",
            Self::Io => "io",
        }
    }
}

fn retry_delay(attempt_count: u32, retry_after: Option<Duration>) -> Duration {
    let exponent = attempt_count.saturating_sub(1).min(31);
    let exponential_seconds = INITIAL_RETRY_DELAY
        .as_secs()
        .saturating_mul(1_u64 << exponent)
        .min(MAX_RETRY_DELAY.as_secs());
    let exponential = Duration::from_secs(exponential_seconds);

    cmp::max(exponential, retry_after.unwrap_or_default())
}

#[derive(Debug, Error)]
#[error(transparent)]
struct WorkerError(#[from] StoreError);

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use chrono::{TimeDelta, TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;
    use teloxide::types::UserId as TelegramUserId;
    use tempfile::TempDir;
    use tokio::sync::watch;

    use crate::{
        identity::{IdentityStore, UserId},
        reminder::{NewReminder, ReminderStatus, store::ReminderStore},
        storage::connect_with_options,
    };

    use super::{
        DeliveryFailure, DeliveryFailureKind, MAX_RETRY_DELAY, ReminderSender, ReminderWorker,
        retry_delay,
    };

    #[tokio::test]
    async fn delivers_due_reminder() {
        let (_directory, store, user_id) = test_store().await;
        let now = timestamp();
        let reminder = NewReminder::new(
            user_id,
            123456789,
            "Call Mom",
            now - TimeDelta::minutes(1),
            now - TimeDelta::hours(1),
            "create-delivery-test",
        )
        .expect("reminder should be valid");
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        let sender = FakeSender::default();
        let worker = ReminderWorker::with_clock(store.clone(), sender.clone(), move || now);

        assert!(
            worker
                .process_one(now)
                .await
                .expect("worker iteration should succeed")
        );

        let stored = store
            .find(user_id, reminder.id)
            .await
            .expect("lookup should succeed")
            .expect("reminder should exist");
        assert_eq!(stored.status, ReminderStatus::Delivered);
        assert_eq!(stored.delivered_at, Some(now));
        assert_eq!(sender.sent(), vec![(123456789, "Call Mom".to_owned())]);
    }

    #[tokio::test]
    async fn keeps_failed_reminder_pending_for_retry() {
        let (_directory, store, user_id) = test_store().await;
        let now = timestamp();
        let reminder = NewReminder::new(
            user_id,
            123456789,
            "Call Mom",
            now - TimeDelta::minutes(1),
            now - TimeDelta::hours(1),
            "create-retry-test",
        )
        .expect("reminder should be valid");
        store
            .insert(&reminder)
            .await
            .expect("reminder should insert");
        let sender =
            FakeSender::with_outcome(Err(DeliveryFailure::new(DeliveryFailureKind::Network)));
        let worker = ReminderWorker::with_clock(store.clone(), sender, move || now);

        assert!(
            worker
                .process_one(now)
                .await
                .expect("worker iteration should succeed")
        );

        let stored = store
            .find(user_id, reminder.id)
            .await
            .expect("lookup should succeed")
            .expect("reminder should exist");
        assert_eq!(stored.status, ReminderStatus::Pending);
        assert_eq!(stored.attempt_count, 1);
        assert_eq!(stored.next_attempt_at, now + TimeDelta::seconds(30));
        assert_eq!(stored.last_error.as_deref(), Some("network"));
    }

    #[test]
    fn retry_delay_grows_caps_and_honors_retry_after() {
        assert_eq!(retry_delay(1, None), Duration::from_secs(30));
        assert_eq!(retry_delay(2, None), Duration::from_secs(60));
        assert_eq!(retry_delay(20, None), MAX_RETRY_DELAY);
        assert_eq!(
            retry_delay(1, Some(Duration::from_secs(120))),
            Duration::from_secs(120)
        );
    }

    #[tokio::test]
    async fn shuts_down_without_waiting_for_poll_interval() {
        let (_directory, store, _user_id) = test_store().await;
        let worker = ReminderWorker::new(store, FakeSender::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { worker.run(shutdown_rx).await });
        tokio::time::sleep(Duration::from_millis(10)).await;

        shutdown_tx
            .send(true)
            .expect("worker should still be listening");

        tokio::time::timeout(Duration::from_millis(100), task)
            .await
            .expect("worker should stop promptly")
            .expect("worker task should not panic");
    }

    #[derive(Clone, Default)]
    struct FakeSender {
        outcomes: Arc<Mutex<VecDeque<Result<(), DeliveryFailure>>>>,
        sent: Arc<Mutex<Vec<(i64, String)>>>,
    }

    impl FakeSender {
        fn with_outcome(outcome: Result<(), DeliveryFailure>) -> Self {
            Self {
                outcomes: Arc::new(Mutex::new(VecDeque::from([outcome]))),
                sent: Arc::default(),
            }
        }

        fn sent(&self) -> Vec<(i64, String)> {
            self.sent.lock().expect("sent lock should not fail").clone()
        }
    }

    impl ReminderSender for FakeSender {
        async fn send(&self, chat_id: i64, content: &str) -> Result<(), DeliveryFailure> {
            self.sent
                .lock()
                .expect("sent lock should not fail")
                .push((chat_id, content.to_owned()));
            self.outcomes
                .lock()
                .expect("outcomes lock should not fail")
                .pop_front()
                .unwrap_or(Ok(()))
        }
    }

    async fn test_store() -> (TempDir, ReminderStore, UserId) {
        let directory = tempfile::tempdir().expect("temp directory should be created");
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options)
            .await
            .expect("database should connect");
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(TelegramUserId(123456789), chrono_tz::UTC, timestamp())
            .await
            .expect("admin should bootstrap");

        (directory, ReminderStore::new(pool), user.id)
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0)
            .single()
            .expect("timestamp should be valid")
    }
}
