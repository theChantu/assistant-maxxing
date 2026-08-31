use std::time::Duration;

use chrono::Utc;
use tokio::{sync::watch, time::sleep};
use tracing::info;

use crate::delivery::store::{DeliveryStore, DeliveryStoreError};

const POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct ReminderWorker {
    delivery_store: DeliveryStore,
}

impl ReminderWorker {
    pub(crate) const fn new(delivery_store: DeliveryStore) -> Self {
        Self { delivery_store }
    }

    pub(crate) async fn run(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), DeliveryStoreError> {
        info!("reminder queue worker started");
        loop {
            if *shutdown.borrow() {
                break;
            }
            if self.delivery_store.queue_due_reminder(Utc::now()).await? {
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
        info!("reminder queue worker stopped");
        Ok(())
    }
}
