use std::time::Duration;

use chrono::Utc;
use tokio::{sync::watch, time::sleep};
use tracing::info;

use super::{AutomationError, store::AutomationStore};

const POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub(crate) struct AutomationWorker {
    store: AutomationStore,
}

impl AutomationWorker {
    pub(crate) const fn new(store: AutomationStore) -> Self {
        Self { store }
    }

    pub(crate) async fn run(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), AutomationError> {
        info!("automation worker started");
        loop {
            if *shutdown.borrow() {
                break;
            }
            if self.store.queue_due(Utc::now()).await? {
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
        info!("automation worker stopped");
        Ok(())
    }
}
