use std::{sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use thiserror::Error;
use tokio::{sync::watch, time::sleep};
use tracing::{info, warn};

use super::{CalendarError, CalendarService, CalendarSyncClaim, MAX_SYNC_ATTEMPTS};

const POLL_INTERVAL: Duration = Duration::from_secs(30);
const CLAIM_LEASE: TimeDelta = TimeDelta::minutes(5);

#[derive(Clone)]
pub(crate) struct CalendarSyncWorker {
    service: CalendarService,
    poll_interval: Duration,
    claim_lease: TimeDelta,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl CalendarSyncWorker {
    pub(crate) fn new(service: CalendarService) -> Self {
        Self {
            service,
            poll_interval: POLL_INTERVAL,
            claim_lease: CLAIM_LEASE,
            clock: Arc::new(Utc::now),
        }
    }

    pub(crate) async fn run(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), CalendarSyncWorkerError> {
        info!("calendar refresh worker started");
        loop {
            if *shutdown.borrow() {
                break;
            }
            let now = (self.clock)();
            let Some(claim) = self
                .service
                .claim_due_sync(now, now - self.claim_lease)
                .await?
            else {
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    () = sleep(self.poll_interval) => {}
                }
                continue;
            };

            let key = format!("calendar-auto:v1:{}", claim.occurrence_id);
            let mut refresh = Box::pin(self.service.refresh(
                claim.user_id,
                claim.source_id,
                claim.expected_revision,
                claim.timezone,
                &key,
                now,
            ));
            let result = loop {
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            drop(refresh);
                            let interrupted_at = (self.clock)();
                            let retry_at = retry_at(&claim, interrupted_at);
                            match self.service.fail_sync_claim(
                                &claim,
                                "interrupted",
                                retry_at,
                                interrupted_at,
                            ).await {
                                Ok(()) | Err(CalendarError::StaleClaim) => {}
                                Err(error) => return Err(error.into()),
                            }
                            info!(source_id = %claim.source_id, "interrupted calendar refresh claim");
                            info!("calendar refresh worker stopped");
                            return Ok(());
                        }
                    }
                    result = &mut refresh => break result,
                }
            };
            self.finish_claim(&claim, result, (self.clock)()).await?;
        }
        info!("calendar refresh worker stopped");
        Ok(())
    }

    async fn finish_claim(
        &self,
        claim: &CalendarSyncClaim,
        result: Result<super::CalendarSource, CalendarError>,
        now: DateTime<Utc>,
    ) -> Result<(), CalendarSyncWorkerError> {
        match result {
            Ok(source) => match self
                .service
                .complete_sync_claim(claim, source.revision, now)
                .await
            {
                Ok(()) | Err(CalendarError::StaleClaim) => Ok(()),
                Err(error) => Err(error.into()),
            },
            Err(CalendarError::RevisionConflict { .. }) => {
                match self.service.supersede_sync_claim(claim, now).await {
                    Ok(()) | Err(CalendarError::StaleClaim) => Ok(()),
                    Err(error) => Err(error.into()),
                }
            }
            Err(error) => {
                let code = sync_error_code(&error);
                let retry_at = retry_at(claim, now);
                warn!(
                    source_id = %claim.source_id,
                    attempt = claim.attempt,
                    error = code,
                    "calendar refresh failed"
                );
                match self
                    .service
                    .fail_sync_claim(claim, code, retry_at, now)
                    .await
                {
                    Ok(()) | Err(CalendarError::StaleClaim) => Ok(()),
                    Err(error) => Err(error.into()),
                }
            }
        }
    }
}

fn retry_at(claim: &CalendarSyncClaim, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    (claim.attempt < MAX_SYNC_ATTEMPTS).then(|| {
        now + match claim.attempt {
            0 | 1 => TimeDelta::minutes(1),
            2 => TimeDelta::minutes(5),
            3 => TimeDelta::minutes(15),
            _ => TimeDelta::hours(1),
        }
    })
}

fn sync_error_code(error: &CalendarError) -> &'static str {
    match error {
        CalendarError::SourceUnavailable => "source_unavailable",
        CalendarError::FeedTooLarge => "feed_too_large",
        CalendarError::InvalidFeed
        | CalendarError::UnsupportedRecurrence
        | CalendarError::InvalidDateTime => "invalid_feed",
        CalendarError::EventLimit => "event_limit",
        CalendarError::RevisionConflict { .. } => "revision_conflict",
        _ => "internal",
    }
}

#[derive(Debug, Error)]
pub(crate) enum CalendarSyncWorkerError {
    #[error(transparent)]
    Calendar(#[from] CalendarError),
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn retry_schedule_is_bounded() {
        let claim = |attempt| CalendarSyncClaim {
            source_id: "00000000-0000-4000-8000-000000000001".parse().unwrap(),
            user_id: crate::identity::UserId::from_i64(1),
            timezone: chrono_tz::UTC,
            expected_revision: 1,
            occurrence_id: "00000000-0000-4000-8000-000000000002".parse().unwrap(),
            claim_token: "claim".to_owned(),
            attempt,
        };
        let now = Utc
            .with_ymd_and_hms(2026, 10, 1, 12, 0, 0)
            .single()
            .unwrap();
        assert_eq!(retry_at(&claim(1), now), Some(now + TimeDelta::minutes(1)));
        assert_eq!(retry_at(&claim(4), now), Some(now + TimeDelta::hours(1)));
        assert_eq!(retry_at(&claim(5), now), None);
    }
}
