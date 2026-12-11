use std::{cmp, sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use tokio::{sync::watch, time::sleep};
use tracing::{info, warn};

use super::{
    DeliveryAdapter, DeliveryEnvelope, DeliveryInteraction, DeliveryOperationLocks,
    MAX_DELIVERY_ATTEMPTS,
    store::{DeliveryStore, DeliveryStoreError},
};
use crate::{companion::store::CompanionStore, identity::UserId};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const CLAIM_LEASE: TimeDelta = TimeDelta::minutes(5);
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60 * 60);

#[derive(Clone)]
pub(crate) struct DeliveryWorker<S> {
    store: DeliveryStore,
    adapter: S,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    operation_locks: DeliveryOperationLocks,
    /// When set, deliveries start with the companion's name, read at send time so a rename
    /// also applies to queued messages.
    companions: Option<CompanionStore>,
}

impl<S> DeliveryWorker<S>
where
    S: DeliveryAdapter,
{
    pub(crate) fn with_operation_locks(
        store: DeliveryStore,
        adapter: S,
        operation_locks: DeliveryOperationLocks,
    ) -> Self {
        Self {
            store,
            adapter,
            clock: Arc::new(Utc::now),
            operation_locks,
            companions: None,
        }
    }

    /// Signs each delivery with the owner's companion name, when it has one.
    pub(crate) fn with_companion_names(mut self, companions: CompanionStore) -> Self {
        self.companions = Some(companions);
        self
    }

    #[cfg(test)]
    fn with_clock(
        store: DeliveryStore,
        adapter: S,
        clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            adapter,
            clock: Arc::new(clock),
            operation_locks: DeliveryOperationLocks::default(),
            companions: None,
        }
    }

    pub(crate) async fn run(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), DeliveryStoreError> {
        info!("delivery outbox worker started");
        loop {
            if *shutdown.borrow() {
                break;
            }
            if self
                .process_one((self.clock)(), Some(&mut shutdown))
                .await?
            {
                continue;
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
        info!("delivery outbox worker stopped");
        Ok(())
    }

    async fn process_one(
        &self,
        now: DateTime<Utc>,
        shutdown: Option<&mut watch::Receiver<bool>>,
    ) -> Result<bool, DeliveryStoreError> {
        let Some(claim) = self.store.claim_next(now, now - CLAIM_LEASE).await? else {
            return Ok(false);
        };
        let _guard = self.operation_locks.guard(claim.user_id).await;
        if !self.store.is_deliverable(&claim).await? {
            self.store
                .cancel_undeliverable(&claim, (self.clock)())
                .await?;
            return Ok(true);
        }
        info!(
            outbox_id = %claim.outbox_id,
            delivery_transport = %claim.delivery_target.transport,
            attempt = claim.attempt_number,
            "sending outbox delivery"
        );
        let content = self.signed(claim.user_id, &claim.content).await;
        let delivery = DeliveryEnvelope {
            id: claim.outbox_id,
            user_id: claim.user_id,
            target: &claim.delivery_target,
            content: &content,
            interaction: (!claim.pending_action_ids.is_empty()).then_some(
                DeliveryInteraction::RoutineActionDecision {
                    action_ids: &claim.pending_action_ids,
                },
            ),
        };
        let send_result = if let Some(shutdown) = shutdown {
            tokio::select! {
                biased;
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        self.store.interrupt(&claim, (self.clock)()).await?;
                        return Ok(true);
                    }
                    self.adapter.send(delivery).await
                }
                result = self.adapter.send(delivery) => result,
            }
        } else {
            self.adapter.send(delivery).await
        };
        match send_result {
            Ok(()) => {
                self.store.mark_sent(&claim, (self.clock)()).await?;
                info!(
                    outbox_id = %claim.outbox_id,
                    delivery_transport = %claim.delivery_target.transport,
                    attempt = claim.attempt_number,
                    "outbox delivery sent"
                );
            }
            Err(failure) => {
                let failed_at = (self.clock)();
                let retry_at = (failure.kind().is_retryable()
                    && claim.attempt_number < MAX_DELIVERY_ATTEMPTS)
                    .then(|| {
                        failed_at
                            + TimeDelta::from_std(retry_delay(
                                claim.attempt_number,
                                failure.retry_after_duration(),
                            ))
                            .expect("bounded delivery retry delay fits chrono")
                    });
                self.store
                    .mark_failed(&claim, failed_at, failure.kind(), retry_at)
                    .await?;
                warn!(
                    outbox_id = %claim.outbox_id,
                    delivery_transport = %claim.delivery_target.transport,
                    attempt = claim.attempt_number,
                    failure_kind = failure.kind().as_str(),
                    will_retry = retry_at.is_some(),
                    "outbox delivery failed"
                );
            }
        }
        Ok(true)
    }
}

fn retry_delay(attempt_count: u32, retry_after: Option<Duration>) -> Duration {
    let exponent = attempt_count.saturating_sub(1).min(31);
    let exponential_seconds = INITIAL_RETRY_DELAY
        .as_secs()
        .saturating_mul(1_u64 << exponent)
        .min(MAX_RETRY_DELAY.as_secs());
    cmp::max(
        Duration::from_secs(exponential_seconds),
        retry_after.unwrap_or_default(),
    )
}

impl<S> DeliveryWorker<S> {
    async fn signed(&self, user_id: UserId, content: &str) -> String {
        let Some(companions) = &self.companions else {
            return content.to_owned();
        };
        match companions.current(user_id).await {
            Ok(current) => signed_content(current.fields.name.as_deref(), content),
            Err(error) => {
                warn!(error = %error, "could not read the companion's name for a delivery");
                content.to_owned()
            }
        }
    }
}

/// `"Juno: content"`, or the content alone for an unnamed companion.
fn signed_content(name: Option<&str>, content: &str) -> String {
    match name {
        Some(name) => format!("{name}: {content}"),
        None => content.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn deliveries_are_signed_with_the_companions_name_when_it_has_one() {
        assert_eq!(
            super::signed_content(Some("Juno"), "Time to stretch."),
            "Juno: Time to stretch."
        );
        assert_eq!(
            super::signed_content(None, "Time to stretch."),
            "Time to stretch."
        );
    }

    use std::{
        collections::VecDeque,
        future::pending,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use chrono::{TimeDelta, TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;
    use tempfile::TempDir;
    use tokio::sync::{Notify, watch};

    use crate::{
        delivery::{
            DeliveryAdapter, DeliveryEnvelope, DeliveryFailure, DeliveryFailureKind,
            store::DeliveryStore,
        },
        identity::{IdentityStore, UserId},
        reminder::{NewReminder, ReminderStatus, store::ReminderStore},
        storage::connect_with_options,
        transport::{DeliveryTarget, test_delivery_target, test_principal},
    };

    use super::{DeliveryWorker, MAX_DELIVERY_ATTEMPTS, MAX_RETRY_DELAY, retry_delay};

    #[tokio::test]
    async fn sends_claimed_outbox_message_and_completes_reminder() {
        let (_directory, delivery_store, reminder_store, user_id) = test_stores().await;
        let reminder = reminder(user_id, "worker-success");
        reminder_store.insert(&reminder).await.unwrap();
        delivery_store
            .queue_due_reminder(reminder.due_at)
            .await
            .unwrap();
        let adapter = FakeAdapter::default();
        let sent_at = reminder.due_at + TimeDelta::seconds(1);
        let worker = DeliveryWorker::with_clock(delivery_store, adapter.clone(), move || sent_at);

        assert!(worker.process_one(reminder.due_at, None).await.unwrap());

        assert_eq!(
            adapter.sent(),
            vec![(test_delivery_target("owner"), "Call Mom".to_owned())]
        );
        let stored = reminder_store
            .find(user_id, reminder.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, ReminderStatus::Delivered);
        assert_eq!(stored.delivered_at, Some(sent_at));
    }

    #[tokio::test]
    async fn bounds_retry_attempts_and_marks_source_failed() {
        let (_directory, delivery_store, reminder_store, user_id) = test_stores().await;
        let reminder = reminder(user_id, "worker-retries");
        reminder_store.insert(&reminder).await.unwrap();
        delivery_store
            .queue_due_reminder(reminder.due_at)
            .await
            .unwrap();
        let adapter = FakeAdapter::with_outcomes(
            (0..MAX_DELIVERY_ATTEMPTS)
                .map(|_| Err(DeliveryFailure::new(DeliveryFailureKind::Network)))
                .collect(),
        );
        let clock = Arc::new(Mutex::new(reminder.due_at));
        let worker_clock = Arc::clone(&clock);
        let worker = DeliveryWorker::with_clock(delivery_store, adapter, move || {
            *worker_clock.lock().unwrap()
        });
        let mut attempt_at = reminder.due_at;
        for attempt in 1..=MAX_DELIVERY_ATTEMPTS {
            *clock.lock().unwrap() = attempt_at;
            assert!(worker.process_one(attempt_at, None).await.unwrap());
            if attempt < MAX_DELIVERY_ATTEMPTS {
                attempt_at += TimeDelta::from_std(retry_delay(attempt, None)).unwrap();
            }
        }

        let stored = reminder_store
            .find(user_id, reminder.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, ReminderStatus::Failed);
        assert_eq!(stored.failed_at, Some(attempt_at));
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
        let (_directory, delivery_store, _, _) = test_stores().await;
        let worker = DeliveryWorker::with_clock(delivery_store, FakeAdapter::default(), Utc::now);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { worker.run(shutdown_rx).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        shutdown_tx.send(true).unwrap();
        // Well inside one poll interval, with room for a claim in flight on a busy test machine.
        tokio::time::timeout(super::POLL_INTERVAL / 2, task)
            .await
            .expect("worker should stop promptly")
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn interrupts_an_in_flight_claim_during_shutdown() {
        let (_directory, delivery_store, reminder_store, user_id) = test_stores().await;
        let reminder = reminder(user_id, "worker-in-flight-shutdown");
        reminder_store.insert(&reminder).await.unwrap();
        delivery_store
            .queue_due_reminder(reminder.due_at)
            .await
            .unwrap();
        let adapter = BlockingAdapter::default();
        let started = Arc::clone(&adapter.started);
        let worker =
            DeliveryWorker::with_clock(delivery_store.clone(), adapter, move || reminder.due_at);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { worker.run(shutdown_rx).await });
        started.notified().await;

        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_millis(100), task)
            .await
            .expect("worker should interrupt an in-flight send")
            .unwrap()
            .unwrap();

        let claim = delivery_store
            .claim_next(reminder.due_at, reminder.created_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.attempt_number, 2);
    }

    #[derive(Clone, Default)]
    struct FakeAdapter {
        outcomes: Arc<Mutex<VecDeque<Result<(), DeliveryFailure>>>>,
        sent: Arc<Mutex<Vec<(DeliveryTarget, String)>>>,
    }

    impl FakeAdapter {
        fn with_outcomes(outcomes: VecDeque<Result<(), DeliveryFailure>>) -> Self {
            Self {
                outcomes: Arc::new(Mutex::new(outcomes)),
                sent: Arc::default(),
            }
        }

        fn sent(&self) -> Vec<(DeliveryTarget, String)> {
            self.sent.lock().unwrap().clone()
        }
    }

    impl DeliveryAdapter for FakeAdapter {
        async fn send(&self, delivery: DeliveryEnvelope<'_>) -> Result<(), DeliveryFailure> {
            self.sent
                .lock()
                .unwrap()
                .push((delivery.target.clone(), delivery.content.to_owned()));
            self.outcomes.lock().unwrap().pop_front().unwrap_or(Ok(()))
        }
    }

    #[derive(Clone, Default)]
    struct BlockingAdapter {
        started: Arc<Notify>,
    }

    impl DeliveryAdapter for BlockingAdapter {
        async fn send(&self, _delivery: DeliveryEnvelope<'_>) -> Result<(), DeliveryFailure> {
            self.started.notify_one();
            pending().await
        }
    }

    fn reminder(user_id: UserId, key: &str) -> NewReminder {
        let now = timestamp();
        NewReminder::new(
            user_id,
            test_delivery_target("owner"),
            "Call Mom",
            now + TimeDelta::hours(1),
            now,
            key,
        )
        .unwrap()
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 1, 12, 0, 0).single().unwrap()
    }

    async fn test_stores() -> (TempDir, DeliveryStore, ReminderStore, UserId) {
        let directory = crate::test_folders::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("owner"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        (
            directory,
            DeliveryStore::new(pool.clone()),
            ReminderStore::new(pool),
            user.id,
        )
    }
}
