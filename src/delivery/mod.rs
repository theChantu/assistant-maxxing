use std::{collections::HashMap, sync::Arc, time::Duration};

use thiserror::Error;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::identity::UserId;

pub(crate) mod router;
pub(crate) mod store;
pub(crate) mod worker;

pub(crate) const MAX_DELIVERY_ATTEMPTS: u32 = 5;

#[derive(Clone, Debug, Default)]
pub(crate) struct DeliveryOperationLocks {
    locks: Arc<Mutex<HashMap<i64, Arc<Mutex<()>>>>>,
}

impl DeliveryOperationLocks {
    pub(crate) async fn guard(&self, user_id: UserId) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().await;
            Arc::clone(
                locks
                    .entry(user_id.as_i64())
                    .or_insert_with(|| Arc::new(Mutex::new(()))),
            )
        };
        lock.lock_owned().await
    }
}

pub(crate) trait DeliveryAdapter: Clone + Send + Sync + 'static {
    async fn send(&self, delivery: DeliveryEnvelope<'_>) -> Result<(), DeliveryFailure>;
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DeliveryEnvelope<'a> {
    pub(crate) id: uuid::Uuid,
    pub(crate) user_id: UserId,
    pub(crate) target: &'a crate::transport::DeliveryTarget,
    pub(crate) content: &'a str,
    pub(crate) interaction: Option<DeliveryInteraction<'a>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryInteraction<'a> {
    RoutineActionDecision { action_ids: &'a [uuid::Uuid] },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeliveryFailure {
    kind: DeliveryFailureKind,
    retry_after: Option<Duration>,
}

impl DeliveryFailure {
    pub(crate) const fn new(kind: DeliveryFailureKind) -> Self {
        Self {
            kind,
            retry_after: None,
        }
    }

    pub(crate) const fn retry_after(kind: DeliveryFailureKind, retry_after: Duration) -> Self {
        Self {
            kind,
            retry_after: Some(retry_after),
        }
    }

    pub(crate) const fn kind(self) -> DeliveryFailureKind {
        self.kind
    }

    pub(crate) const fn retry_after_duration(self) -> Option<Duration> {
        self.retry_after
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryFailureKind {
    Network,
    Timeout,
    RateLimited,
    Provider,
    AddressChanged,
    Rejected,
    UnsupportedTransport,
    Shutdown,
    InvalidResponse,
    Io,
}

impl DeliveryFailureKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::Timeout => "timeout",
            Self::RateLimited => "rate_limited",
            Self::Provider => "provider",
            Self::AddressChanged => "address_changed",
            Self::Rejected => "rejected",
            Self::UnsupportedTransport => "unsupported_transport",
            Self::Shutdown => "shutdown",
            Self::InvalidResponse => "invalid_response",
            Self::Io => "io",
        }
    }

    pub(crate) const fn is_retryable(self) -> bool {
        !matches!(
            self,
            Self::AddressChanged | Self::Rejected | Self::UnsupportedTransport
        )
    }
}

#[derive(Debug, Error)]
#[error("unknown delivery failure kind {0}")]
pub(crate) struct DeliveryFailureKindError(String);

impl TryFrom<&str> for DeliveryFailureKind {
    type Error = DeliveryFailureKindError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "network" => Ok(Self::Network),
            "timeout" => Ok(Self::Timeout),
            "rate_limited" => Ok(Self::RateLimited),
            "provider" => Ok(Self::Provider),
            "address_changed" => Ok(Self::AddressChanged),
            "rejected" => Ok(Self::Rejected),
            "unsupported_transport" => Ok(Self::UnsupportedTransport),
            "shutdown" => Ok(Self::Shutdown),
            "invalid_response" => Ok(Self::InvalidResponse),
            "io" => Ok(Self::Io),
            value => Err(DeliveryFailureKindError(value.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };

    use crate::identity::UserId;

    use super::{DeliveryFailureKind, DeliveryOperationLocks};

    #[test]
    fn classifies_permanent_delivery_failures_as_terminal() {
        assert!(!DeliveryFailureKind::AddressChanged.is_retryable());
        assert!(!DeliveryFailureKind::Rejected.is_retryable());
        assert!(!DeliveryFailureKind::UnsupportedTransport.is_retryable());
        assert!(DeliveryFailureKind::Network.is_retryable());
        assert!(DeliveryFailureKind::Shutdown.is_retryable());
        assert_eq!(DeliveryFailureKind::RateLimited.as_str(), "rate_limited");
    }

    #[tokio::test]
    async fn serializes_user_delivery_and_disable_operations() {
        let locks = DeliveryOperationLocks::default();
        let user_id = UserId::from_i64(1);
        let first = locks.guard(user_id).await;
        let acquired = Arc::new(AtomicBool::new(false));
        let task_locks = locks.clone();
        let task_acquired = Arc::clone(&acquired);
        let task = tokio::spawn(async move {
            let _guard = task_locks.guard(user_id).await;
            task_acquired.store(true, Ordering::SeqCst);
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!acquired.load(Ordering::SeqCst));

        drop(first);
        task.await.unwrap();
        assert!(acquired.load(Ordering::SeqCst));
    }
}
