use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, Utc};
use chrono_tz::Tz;
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    FromQueryResult, QueryFilter, QuerySelect, SqliteTransactionMode, Statement,
    TransactionOptions, TransactionTrait, UpdateMany, Value,
    sea_query::{Expr, Func},
};
#[cfg(test)]
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{
    entity::{delivery_outbox, proactive_run, proactive_setting, query::active_user_ids, todo},
    identity::UserId,
    transport::{DeliveryTarget, ExternalId, Transport},
};

use super::{
    MAX_DAILY_LIMIT, MAX_GENERATION_ATTEMPTS, MIN_DAILY_LIMIT, MIN_INTERVAL_HOURS, ProactiveClaim,
    ProactiveError, ProactiveReason, ProactiveSettings, is_quiet,
};

const MAX_CANDIDATES: i64 = 100;

fn policy_update(
    user_id: UserId,
    occurred_at: DateTime<Utc>,
    sequence: i64,
    now: DateTime<Utc>,
) -> UpdateMany<proactive_setting::Entity> {
    let event_time = occurred_at.timestamp();
    let equal_time = if sequence < 0 {
        Condition::all().add(proactive_setting::Column::LastPolicyEventAtUnix.eq(event_time))
    } else {
        Condition::all()
            .add(proactive_setting::Column::LastPolicyEventAtUnix.eq(event_time))
            .add(proactive_setting::Column::LastPolicyEventSourceRank.eq(0))
            .add(proactive_setting::Column::LastTelegramEventAtUnix.eq(event_time))
            .add(proactive_setting::Column::LastTelegramEventSequence.lt(sequence))
    };
    let mut update = proactive_setting::Entity::update_many()
        .col_expr(
            proactive_setting::Column::LastPolicyEventAtUnix,
            Func::cust(sea_orm::sea_query::Alias::new("MAX"))
                .arg(Expr::col(proactive_setting::Column::LastPolicyEventAtUnix))
                .arg(event_time)
                .into(),
        )
        .col_expr(
            proactive_setting::Column::LastPolicyEventSourceRank,
            Expr::value(i64::from(sequence < 0)),
        )
        .col_expr(
            proactive_setting::Column::ChangedAtUnix,
            Expr::value(now.timestamp()),
        )
        .filter(proactive_setting::Column::UserId.eq(user_id.as_i64()))
        .filter(
            Condition::any()
                .add(proactive_setting::Column::LastPolicyEventAtUnix.lt(event_time))
                .add(equal_time),
        );
    if sequence >= 0 {
        update = update
            .col_expr(
                proactive_setting::Column::LastTelegramEventAtUnix,
                Expr::value(event_time),
            )
            .col_expr(
                proactive_setting::Column::LastTelegramEventSequence,
                Expr::value(sequence),
            );
    }
    update
}

#[derive(Clone, Debug)]
pub(crate) struct ProactiveStore {
    db: DatabaseConnection,
    retry_cursor: Arc<AtomicI64>,
    candidate_cursor: Arc<AtomicI64>,
}

impl ProactiveStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self {
            db,
            retry_cursor: Arc::new(AtomicI64::new(0)),
            candidate_cursor: Arc::new(AtomicI64::new(0)),
        }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
            retry_cursor: Arc::new(AtomicI64::new(0)),
            candidate_cursor: Arc::new(AtomicI64::new(0)),
        }
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, ProactiveError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
    }

    pub(crate) async fn settings(
        &self,
        user_id: UserId,
    ) -> Result<ProactiveSettings, ProactiveError> {
        let row = proactive_setting::Entity::find_by_id(user_id.as_i64())
            .filter(proactive_setting::Column::UserId.in_subquery(active_user_ids()))
            .one(&self.db)
            .await?
            .ok_or(ProactiveError::Forbidden)?;
        row.try_into()
    }

    #[cfg(test)]
    pub(crate) async fn set_enabled(
        &self,
        user_id: UserId,
        enabled: bool,
        target: Option<&DeliveryTarget>,
        now: DateTime<Utc>,
    ) -> Result<(), ProactiveError> {
        self.set_enabled_for_event(user_id, enabled, target, now, -1, now)
            .await
            .map(|_| ())
    }

    pub(crate) async fn set_enabled_for_event(
        &self,
        user_id: UserId,
        enabled: bool,
        target: Option<&DeliveryTarget>,
        occurred_at: DateTime<Utc>,
        sequence: i64,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        if enabled && target.is_none() {
            return Err(ProactiveError::InvalidSetting);
        }
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let mut update = policy_update(user_id, occurred_at, sequence, now).col_expr(
            proactive_setting::Column::Enabled,
            Expr::value(i64::from(enabled)),
        );
        if let Some(target) = target {
            update = update
                .col_expr(
                    proactive_setting::Column::DeliveryTransport,
                    Expr::value(target.transport.as_str()),
                )
                .col_expr(
                    proactive_setting::Column::DeliveryAddress,
                    Expr::value(target.address.as_str()),
                );
        }
        let updated = update.exec(&transaction).await?.rows_affected;
        if !enabled && updated == 1 {
            cancel_user_work_orm(&transaction, user_id, now).await?;
        }
        transaction.commit().await?;
        Ok(updated == 1)
    }

    #[cfg(test)]
    pub(crate) async fn set_quiet_hours(
        &self,
        user_id: UserId,
        start: NaiveTime,
        end: NaiveTime,
        now: DateTime<Utc>,
    ) -> Result<(), ProactiveError> {
        self.set_quiet_hours_for_event(user_id, start, end, now, -1, now)
            .await
            .map(|_| ())
    }

    pub(crate) async fn set_quiet_hours_for_event(
        &self,
        user_id: UserId,
        start: NaiveTime,
        end: NaiveTime,
        occurred_at: DateTime<Utc>,
        sequence: i64,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        if start == end {
            return Err(ProactiveError::InvalidSetting);
        }
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let result = policy_update(user_id, occurred_at, sequence, now)
            .col_expr(
                proactive_setting::Column::QuietStartLocal,
                Expr::value(start.format("%H:%M:%S").to_string()),
            )
            .col_expr(
                proactive_setting::Column::QuietEndLocal,
                Expr::value(end.format("%H:%M:%S").to_string()),
            )
            .exec(&transaction)
            .await?;
        debug_assert!(result.rows_affected <= 1);
        transaction.commit().await?;
        Ok(result.rows_affected == 1)
    }

    #[cfg(test)]
    pub(crate) async fn set_daily_limit(
        &self,
        user_id: UserId,
        limit: u8,
        now: DateTime<Utc>,
    ) -> Result<(), ProactiveError> {
        self.set_daily_limit_for_event(user_id, limit, now, -1, now)
            .await
            .map(|_| ())
    }

    pub(crate) async fn set_daily_limit_for_event(
        &self,
        user_id: UserId,
        limit: u8,
        occurred_at: DateTime<Utc>,
        sequence: i64,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        if !(MIN_DAILY_LIMIT..=MAX_DAILY_LIMIT).contains(&limit) {
            return Err(ProactiveError::InvalidSetting);
        }
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let result = policy_update(user_id, occurred_at, sequence, now)
            .col_expr(
                proactive_setting::Column::DailyLimit,
                Expr::value(i64::from(limit)),
            )
            .exec(&transaction)
            .await?;
        debug_assert!(result.rows_affected <= 1);
        transaction.commit().await?;
        Ok(result.rows_affected == 1)
    }

    #[cfg(test)]
    pub(crate) async fn set_snoozed_until(
        &self,
        user_id: UserId,
        until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<(), ProactiveError> {
        self.set_snoozed_until_for_event(user_id, until, now, -1, now)
            .await
            .map(|_| ())
    }

    pub(crate) async fn set_snoozed_until_for_event(
        &self,
        user_id: UserId,
        until: Option<DateTime<Utc>>,
        occurred_at: DateTime<Utc>,
        sequence: i64,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        if until.is_some_and(|until| until <= occurred_at) {
            return Err(ProactiveError::InvalidSetting);
        }
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let result = policy_update(user_id, occurred_at, sequence, now)
            .col_expr(
                proactive_setting::Column::SnoozedUntilUnix,
                Expr::value(until.map(|value| value.timestamp())),
            )
            .exec(&transaction)
            .await?;
        debug_assert!(result.rows_affected <= 1);
        transaction.commit().await?;
        Ok(result.rows_affected == 1)
    }

    pub(crate) async fn claim_next(
        &self,
        model_alias: &str,
        now: DateTime<Utc>,
        stale_before: DateTime<Utc>,
    ) -> Result<Option<ProactiveClaim>, ProactiveError> {
        let transaction = self.begin_immediate().await?;
        recover_stale(&transaction, now, stale_before).await?;
        suppress_invalid_pending(&transaction, now).await?;
        suppress_changed_alias_pending(&transaction, model_alias, now).await?;

        let retry_cursor = self.retry_cursor.load(Ordering::Relaxed);
        let mut rows = retry_candidates(&transaction, now, retry_cursor).await?;
        if rows.is_empty() && retry_cursor != 0 {
            self.retry_cursor.store(0, Ordering::Relaxed);
            rows = retry_candidates(&transaction, now, 0).await?;
        }
        let retry_page_full = rows.len() == MAX_CANDIDATES as usize;
        for row in rows {
            self.retry_cursor.store(row.user_id, Ordering::Relaxed);
            if !candidate_policy_allows(&transaction, &row, now).await? {
                continue;
            }
            let claim = claim_pending(&transaction, row, now).await?;
            transaction.commit().await?;
            return Ok(Some(claim));
        }
        if !retry_page_full {
            self.retry_cursor.store(0, Ordering::Relaxed);
        }

        let candidate_cursor = self.candidate_cursor.load(Ordering::Relaxed);
        let mut candidates = fresh_candidates(&transaction, now, candidate_cursor).await?;
        if candidates.is_empty() && candidate_cursor != 0 {
            self.candidate_cursor.store(0, Ordering::Relaxed);
            candidates = fresh_candidates(&transaction, now, 0).await?;
        }
        let candidate_page_full = candidates.len() == MAX_CANDIDATES as usize;
        for candidate in candidates {
            self.candidate_cursor
                .store(candidate.user_id, Ordering::Relaxed);
            let policy = candidate.policy()?;
            if is_quiet(
                now.with_timezone(&policy.timezone).time(),
                policy.quiet_start,
                policy.quiet_end,
            ) {
                continue;
            }
            let local_date = now.with_timezone(&policy.timezone).date_naive();
            let used = local_day_usage(
                &transaction,
                candidate.user_id,
                policy.timezone,
                local_date,
                now,
            )
            .await?;
            if used >= candidate.daily_limit {
                continue;
            }
            let claim = insert_claim(
                &transaction,
                candidate,
                policy.timezone,
                local_date,
                model_alias,
                now,
            )
            .await?;
            transaction.commit().await?;
            return Ok(Some(claim));
        }
        if !candidate_page_full {
            self.candidate_cursor.store(0, Ordering::Relaxed);
        }

        transaction.commit().await?;
        Ok(None)
    }

    pub(crate) async fn queue_generated(
        &self,
        claim: &ProactiveClaim,
        message: &str,
        requested_model_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        let message = message.trim();
        if message.is_empty()
            || message.len() > 4096
            || requested_model_id.trim().is_empty()
            || requested_model_id.len() > 512
        {
            return Err(ProactiveError::InvalidSetting);
        }
        let transaction = self.begin_immediate().await?;
        let policy = current_claim_policy(&transaction, claim, now).await?;
        let Some((transport, address)) = policy else {
            let _ = suppress_claim(&transaction, claim, "policy_changed", now).await?;
            transaction.commit().await?;
            return Ok(false);
        };

        let queued = claimed_run_update(claim)
            .col_expr(proactive_run::Column::Status, Expr::value("queued"))
            .col_expr(
                proactive_run::Column::RequestedModelId,
                Expr::value(requested_model_id),
            )
            .col_expr(
                proactive_run::Column::ClaimToken,
                Expr::value(None::<String>),
            )
            .col_expr(
                proactive_run::Column::ClaimedAtUnix,
                Expr::value(None::<i64>),
            )
            .col_expr(
                proactive_run::Column::QueuedAtUnix,
                Expr::value(now.timestamp()),
            )
            .col_expr(
                proactive_run::Column::FailureKind,
                Expr::value(None::<String>),
            )
            .exec(&transaction)
            .await?;
        ensure_one(queued.rows_affected)?;
        delivery_outbox::Entity::insert(delivery_outbox::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(claim.user_id.as_i64()),
            delivery_transport: Set(transport),
            delivery_address: Set(address),
            payload_kind: Set("text".to_owned()),
            text_content: Set(message.to_owned()),
            source_kind: Set("proactive_run".to_owned()),
            reminder_id: Set(None),
            automation_occurrence_id: Set(None),
            proactive_run_id: Set(Some(claim.run_id.to_string())),
            agent_action_proposal_id: Set(None),
            purpose: Set("notification".to_owned()),
            status: Set("pending".to_owned()),
            available_at_unix: Set(now.timestamp()),
            created_at_unix: Set(now.timestamp()),
            claim_token: Set(None),
            claimed_at_unix: Set(None),
            sent_at_unix: Set(None),
            terminal_at_unix: Set(None),
            failure_kind: Set(None),
        })
        .exec_without_returning(&transaction)
        .await?;
        transaction.commit().await?;
        Ok(true)
    }

    pub(crate) async fn fail_claim(
        &self,
        claim: &ProactiveClaim,
        failure_kind: &str,
        retry_at: Option<DateTime<Utc>>,
        failed_at: DateTime<Utc>,
    ) -> Result<(), ProactiveError> {
        let (status, effective_retry_at, terminal_at) =
            if retry_at.is_some() && claim.attempt < MAX_GENERATION_ATTEMPTS {
                ("pending", retry_at, None)
            } else {
                ("failed", None, Some(failed_at.timestamp()))
            };
        let result = claimed_run_update(claim)
            .col_expr(proactive_run::Column::Status, Expr::value(status))
            .col_expr(
                proactive_run::Column::NextRetryAtUnix,
                Expr::value(effective_retry_at.map(|value| value.timestamp())),
            )
            .col_expr(
                proactive_run::Column::ClaimToken,
                Expr::value(None::<String>),
            )
            .col_expr(
                proactive_run::Column::ClaimedAtUnix,
                Expr::value(None::<i64>),
            )
            .col_expr(
                proactive_run::Column::TerminalAtUnix,
                Expr::value(terminal_at),
            )
            .col_expr(
                proactive_run::Column::FailureKind,
                Expr::value(failure_kind),
            )
            .exec(&self.db)
            .await?;
        if result.rows_affected <= 1 {
            Ok(())
        } else {
            Err(ProactiveError::TransitionConflict)
        }
    }
}

fn claimed_run_update(claim: &ProactiveClaim) -> UpdateMany<proactive_run::Entity> {
    proactive_run::Entity::update_many()
        .filter(proactive_run::Column::Id.eq(claim.run_id.to_string()))
        .filter(proactive_run::Column::UserId.eq(claim.user_id.as_i64()))
        .filter(proactive_run::Column::Status.eq("running"))
        .filter(proactive_run::Column::ClaimToken.eq(claim.claim_token.to_string()))
        .filter(proactive_run::Column::AttemptCount.eq(i64::from(claim.attempt)))
}

async fn insert_claim<C: ConnectionTrait>(
    connection: &C,
    candidate: CandidateRow,
    timezone: Tz,
    local_date: NaiveDate,
    model_alias: &str,
    now: DateTime<Utc>,
) -> Result<ProactiveClaim, ProactiveError> {
    let run_id = Uuid::new_v4();
    let claim_token = Uuid::new_v4();
    let reason = parse_reason(&candidate.reason_kind)?;
    proactive_run::Entity::insert(proactive_run::ActiveModel {
        id: Set(run_id.to_string()),
        user_id: Set(candidate.user_id),
        todo_id: Set(candidate.todo_id.clone()),
        todo_revision: Set(candidate.todo_revision),
        todo_title_snapshot: Set(candidate.todo_title.clone()),
        todo_priority_snapshot: Set(candidate.priority.clone()),
        todo_due_at_unix_snapshot: Set(candidate.due_at_unix),
        reason_kind: Set(reason.as_str().to_owned()),
        reason_detail: Set(reason.detail().to_owned()),
        local_date: Set(local_date.to_string()),
        timezone: Set(timezone.name().to_owned()),
        model_alias: Set(model_alias.to_owned()),
        requested_model_id: Set(None),
        status: Set("running".to_owned()),
        attempt_count: Set(1),
        next_retry_at_unix: Set(None),
        claim_token: Set(Some(claim_token.to_string())),
        claimed_at_unix: Set(Some(now.timestamp())),
        created_at_unix: Set(now.timestamp()),
        queued_at_unix: Set(None),
        terminal_at_unix: Set(None),
        failure_kind: Set(None),
    })
    .exec_without_returning(connection)
    .await?;
    candidate.into_claim(
        run_id,
        claim_token,
        1,
        timezone,
        reason,
        model_alias.to_owned(),
    )
}

async fn fresh_candidates<C: ConnectionTrait>(
    connection: &C,
    now: DateTime<Utc>,
    after_user_id: i64,
) -> Result<Vec<CandidateRow>, ProactiveError> {
    Ok(
        CandidateRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
        WITH ranked AS (
            SELECT todos.id AS todo_id, todos.user_id,
                todos.revision AS todo_revision, todos.title AS todo_title,
                todos.priority, todos.due_at_unix, user_settings.timezone,
                proactive_settings.quiet_start_local, proactive_settings.quiet_end_local,
                proactive_settings.daily_limit, proactive_settings.snoozed_until_unix,
                proactive_settings.delivery_transport, proactive_settings.delivery_address,
                CASE WHEN todos.due_at_unix < ? THEN 'overdue' ELSE 'high_due_soon' END
                    AS reason_kind,
                ROW_NUMBER() OVER (
                    PARTITION BY todos.user_id
                    ORDER BY CASE todos.priority WHEN 'high' THEN 0 ELSE 1 END,
                        todos.due_at_unix, todos.updated_at_unix, todos.id
                ) AS candidate_rank
            FROM todos
            JOIN users ON users.id = todos.user_id
            JOIN user_settings ON user_settings.user_id = todos.user_id
            JOIN proactive_settings ON proactive_settings.user_id = todos.user_id
            WHERE todos.user_id > ?
                AND users.status = 'active' AND proactive_settings.enabled = 1
                AND (user_settings.low_energy_until_unix IS NULL
                    OR user_settings.low_energy_until_unix <= ?)
                AND proactive_settings.delivery_transport IS NOT NULL
                AND (proactive_settings.snoozed_until_unix IS NULL
                    OR proactive_settings.snoozed_until_unix <= ?)
                AND todos.status = 'open' AND todos.due_at_unix IS NOT NULL
                AND (
                    (todos.due_at_unix < ? AND todos.priority IN ('medium', 'high'))
                    OR (todos.due_at_unix >= ? AND todos.due_at_unix <= ?
                        AND todos.priority = 'high')
                )
                AND NOT EXISTS (
                    SELECT 1 FROM proactive_runs
                    WHERE proactive_runs.user_id = todos.user_id
                        AND proactive_runs.todo_id = todos.id
                        AND proactive_runs.todo_revision = todos.revision
                )
                AND NOT EXISTS (
                    SELECT 1 FROM proactive_runs
                    WHERE proactive_runs.user_id = todos.user_id
                        AND proactive_runs.status IN ('pending', 'running', 'queued')
                )
                AND NOT EXISTS (
                    SELECT 1 FROM proactive_runs
                    WHERE proactive_runs.user_id = todos.user_id
                        AND proactive_runs.created_at_unix > ?
                )
        )
        SELECT todo_id, user_id, todo_revision, todo_title, priority, due_at_unix,
            timezone, quiet_start_local, quiet_end_local, daily_limit,
            snoozed_until_unix, delivery_transport, delivery_address, reason_kind
        FROM ranked
        WHERE candidate_rank = 1
        ORDER BY user_id
        LIMIT ?
        "#,
            [
                now.timestamp().into(),
                after_user_id.into(),
                now.timestamp().into(),
                now.timestamp().into(),
                now.timestamp().into(),
                now.timestamp().into(),
                (now + TimeDelta::hours(24)).timestamp().into(),
                (now - TimeDelta::hours(MIN_INTERVAL_HOURS))
                    .timestamp()
                    .into(),
                MAX_CANDIDATES.into(),
            ],
        ))
        .all(connection)
        .await?,
    )
}

async fn retry_candidates<C: ConnectionTrait>(
    connection: &C,
    now: DateTime<Utc>,
    after_user_id: i64,
) -> Result<Vec<RetryRow>, ProactiveError> {
    Ok(RetryRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"
        SELECT proactive_runs.id AS run_id, proactive_runs.user_id,
            proactive_runs.todo_id, proactive_runs.todo_revision,
            proactive_runs.todo_title_snapshot AS todo_title,
            proactive_runs.todo_priority_snapshot AS priority,
            proactive_runs.todo_due_at_unix_snapshot AS due_at_unix,
            proactive_runs.reason_kind, proactive_runs.timezone, proactive_runs.model_alias,
            proactive_runs.attempt_count, user_settings.timezone AS current_timezone,
            proactive_settings.quiet_start_local, proactive_settings.quiet_end_local,
            proactive_settings.daily_limit, proactive_settings.snoozed_until_unix,
            proactive_settings.delivery_transport, proactive_settings.delivery_address
        FROM proactive_runs
        JOIN users ON users.id = proactive_runs.user_id
        JOIN user_settings ON user_settings.user_id = proactive_runs.user_id
        JOIN proactive_settings ON proactive_settings.user_id = proactive_runs.user_id
        WHERE proactive_runs.status = 'pending' AND proactive_runs.next_retry_at_unix <= ?
            AND proactive_runs.user_id > ?
            AND users.status = 'active' AND proactive_settings.enabled = 1
            AND (user_settings.low_energy_until_unix IS NULL
                OR user_settings.low_energy_until_unix <= ?)
        ORDER BY proactive_runs.user_id
        LIMIT ?
        "#,
        [
            now.timestamp().into(),
            after_user_id.into(),
            now.timestamp().into(),
            MAX_CANDIDATES.into(),
        ],
    ))
    .all(connection)
    .await?)
}

async fn local_day_usage<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    timezone: Tz,
    local_date: NaiveDate,
    now: DateTime<Utc>,
) -> Result<i64, ProactiveError> {
    let timestamps = proactive_run::Entity::find()
        .select_only()
        .column(proactive_run::Column::CreatedAtUnix)
        .filter(proactive_run::Column::UserId.eq(user_id))
        .filter(proactive_run::Column::CreatedAtUnix.gte((now - TimeDelta::hours(48)).timestamp()))
        .filter(proactive_run::Column::CreatedAtUnix.lte(now.timestamp()))
        .into_tuple::<i64>()
        .all(connection)
        .await?;
    timestamps.into_iter().try_fold(0_i64, |count, timestamp| {
        let created_at =
            DateTime::from_timestamp(timestamp, 0).ok_or(ProactiveError::InvalidTimestamp)?;
        Ok(count + i64::from(created_at.with_timezone(&timezone).date_naive() == local_date))
    })
}

async fn candidate_policy_allows<C: ConnectionTrait>(
    connection: &C,
    candidate: &RetryRow,
    now: DateTime<Utc>,
) -> Result<bool, ProactiveError> {
    if candidate
        .snoozed_until_unix
        .is_some_and(|until| until > now.timestamp())
    {
        return Ok(false);
    }
    let timezone = candidate
        .current_timezone
        .parse::<Tz>()
        .map_err(|_| ProactiveError::InvalidStoredValue("timezone"))?;
    let start = parse_time(&candidate.quiet_start_local)?;
    let end = parse_time(&candidate.quiet_end_local)?;
    if is_quiet(now.with_timezone(&timezone).time(), start, end) {
        return Ok(false);
    }
    Ok(todo::Entity::find_by_id(&candidate.todo_id)
        .filter(todo::Column::UserId.eq(candidate.user_id))
        .filter(todo::Column::Revision.eq(candidate.todo_revision))
        .filter(todo::Column::Status.eq("open"))
        .one(connection)
        .await?
        .is_some())
}

async fn claim_pending<C: ConnectionTrait>(
    connection: &C,
    row: RetryRow,
    now: DateTime<Utc>,
) -> Result<ProactiveClaim, ProactiveError> {
    let claim_token = Uuid::new_v4();
    let attempt = row.attempt_count + 1;
    let result = proactive_run::Entity::update_many()
        .col_expr(proactive_run::Column::Status, Expr::value("running"))
        .col_expr(proactive_run::Column::AttemptCount, Expr::value(attempt))
        .col_expr(
            proactive_run::Column::NextRetryAtUnix,
            Expr::value(None::<i64>),
        )
        .col_expr(
            proactive_run::Column::ClaimToken,
            Expr::value(claim_token.to_string()),
        )
        .col_expr(
            proactive_run::Column::ClaimedAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(
            proactive_run::Column::FailureKind,
            Expr::value(None::<String>),
        )
        .filter(proactive_run::Column::Id.eq(&row.run_id))
        .filter(proactive_run::Column::UserId.eq(row.user_id))
        .filter(proactive_run::Column::Status.eq("pending"))
        .filter(proactive_run::Column::AttemptCount.lt(i64::from(MAX_GENERATION_ATTEMPTS)))
        .exec(connection)
        .await?;
    ensure_one(result.rows_affected)?;
    row.into_claim(
        claim_token,
        u32::try_from(attempt).map_err(|_| ProactiveError::InvalidStoredValue("attempt count"))?,
    )
}

async fn current_claim_policy<C: ConnectionTrait>(
    connection: &C,
    claim: &ProactiveClaim,
    now: DateTime<Utc>,
) -> Result<Option<(String, String)>, ProactiveError> {
    let row = CurrentPolicyRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"
        SELECT user_settings.timezone, proactive_settings.quiet_start_local,
            proactive_settings.quiet_end_local, proactive_settings.snoozed_until_unix,
            proactive_settings.delivery_transport, proactive_settings.delivery_address
        FROM proactive_runs
        JOIN users ON users.id = proactive_runs.user_id
        JOIN user_settings ON user_settings.user_id = proactive_runs.user_id
        JOIN proactive_settings ON proactive_settings.user_id = proactive_runs.user_id
        JOIN todos ON todos.id = proactive_runs.todo_id AND todos.user_id = proactive_runs.user_id
        WHERE proactive_runs.id = ? AND proactive_runs.user_id = ?
            AND proactive_runs.status = 'running' AND proactive_runs.claim_token = ?
            AND proactive_runs.attempt_count = ? AND users.status = 'active'
            AND proactive_settings.enabled = 1
            AND (user_settings.low_energy_until_unix IS NULL
                OR user_settings.low_energy_until_unix <= ?)
            AND (proactive_settings.snoozed_until_unix IS NULL
                OR proactive_settings.snoozed_until_unix <= ?)
            AND todos.status = 'open' AND todos.revision = proactive_runs.todo_revision
            AND EXISTS (
                SELECT 1 FROM user_identities
                WHERE user_identities.user_id = proactive_runs.user_id
                    AND user_identities.transport = proactive_settings.delivery_transport
                    AND user_identities.external_id = proactive_settings.delivery_address
            )
        "#,
        [
            claim.run_id.to_string().into(),
            claim.user_id.as_i64().into(),
            claim.claim_token.to_string().into(),
            i64::from(claim.attempt).into(),
            now.timestamp().into(),
            now.timestamp().into(),
        ],
    ))
    .one(connection)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let timezone = row
        .timezone
        .parse::<Tz>()
        .map_err(|_| ProactiveError::InvalidStoredValue("timezone"))?;
    if is_quiet(
        now.with_timezone(&timezone).time(),
        parse_time(&row.quiet_start_local)?,
        parse_time(&row.quiet_end_local)?,
    ) {
        return Ok(None);
    }
    Ok(row.delivery_transport.zip(row.delivery_address))
}

async fn suppress_claim<C: ConnectionTrait>(
    connection: &C,
    claim: &ProactiveClaim,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<bool, ProactiveError> {
    let result = claimed_run_update(claim)
        .col_expr(proactive_run::Column::Status, Expr::value("suppressed"))
        .col_expr(
            proactive_run::Column::ClaimToken,
            Expr::value(None::<String>),
        )
        .col_expr(
            proactive_run::Column::ClaimedAtUnix,
            Expr::value(None::<i64>),
        )
        .col_expr(
            proactive_run::Column::TerminalAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(proactive_run::Column::FailureKind, Expr::value(reason))
        .exec(connection)
        .await?;
    match result.rows_affected {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(ProactiveError::TransitionConflict),
    }
}

async fn recover_stale<C: ConnectionTrait>(
    connection: &C,
    now: DateTime<Utc>,
    stale_before: DateTime<Utc>,
) -> Result<(), ProactiveError> {
    proactive_run::Entity::update_many()
        .col_expr(proactive_run::Column::Status, Expr::value("failed"))
        .col_expr(
            proactive_run::Column::ClaimToken,
            Expr::value(None::<String>),
        )
        .col_expr(
            proactive_run::Column::ClaimedAtUnix,
            Expr::value(None::<i64>),
        )
        .col_expr(
            proactive_run::Column::TerminalAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(
            proactive_run::Column::FailureKind,
            Expr::value("claim_expired"),
        )
        .filter(proactive_run::Column::Status.eq("running"))
        .filter(proactive_run::Column::ClaimedAtUnix.lte(stale_before.timestamp()))
        .filter(proactive_run::Column::AttemptCount.gte(i64::from(MAX_GENERATION_ATTEMPTS)))
        .exec(connection)
        .await?;
    proactive_run::Entity::update_many()
        .col_expr(proactive_run::Column::Status, Expr::value("pending"))
        .col_expr(
            proactive_run::Column::NextRetryAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(
            proactive_run::Column::ClaimToken,
            Expr::value(None::<String>),
        )
        .col_expr(
            proactive_run::Column::ClaimedAtUnix,
            Expr::value(None::<i64>),
        )
        .col_expr(
            proactive_run::Column::FailureKind,
            Expr::value("claim_expired"),
        )
        .filter(proactive_run::Column::Status.eq("running"))
        .filter(proactive_run::Column::ClaimedAtUnix.lte(stale_before.timestamp()))
        .filter(proactive_run::Column::AttemptCount.lt(i64::from(MAX_GENERATION_ATTEMPTS)))
        .exec(connection)
        .await?;
    Ok(())
}

async fn suppress_invalid_pending<C: ConnectionTrait>(
    connection: &C,
    now: DateTime<Utc>,
) -> Result<(), ProactiveError> {
    execute_orm_sql(
        connection,
        r#"
        UPDATE proactive_runs
        SET status = 'suppressed', next_retry_at_unix = NULL,
            terminal_at_unix = ?, failure_kind = 'todo_changed'
        WHERE status = 'pending' AND NOT EXISTS (
            SELECT 1 FROM todos
            WHERE todos.id = proactive_runs.todo_id
                AND todos.user_id = proactive_runs.user_id
                AND todos.revision = proactive_runs.todo_revision
                AND todos.status = 'open'
        )
        "#,
        [now.timestamp().into()],
    )
    .await?;
    Ok(())
}

async fn suppress_changed_alias_pending<C: ConnectionTrait>(
    connection: &C,
    model_alias: &str,
    now: DateTime<Utc>,
) -> Result<(), ProactiveError> {
    proactive_run::Entity::update_many()
        .col_expr(proactive_run::Column::Status, Expr::value("suppressed"))
        .col_expr(
            proactive_run::Column::NextRetryAtUnix,
            Expr::value(None::<i64>),
        )
        .col_expr(
            proactive_run::Column::TerminalAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(
            proactive_run::Column::FailureKind,
            Expr::value("model_alias_changed"),
        )
        .filter(proactive_run::Column::Status.eq("pending"))
        .filter(proactive_run::Column::ModelAlias.ne(model_alias))
        .exec(connection)
        .await?;
    Ok(())
}

async fn execute_orm_sql<C: ConnectionTrait, I: IntoIterator<Item = Value>>(
    connection: &C,
    sql: &str,
    values: I,
) -> Result<(), sea_orm::DbErr> {
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            sql,
            values,
        ))
        .await?;
    Ok(())
}

async fn cancel_user_work_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    now: DateTime<Utc>,
) -> Result<(), ProactiveError> {
    delivery_outbox::Entity::update_many()
        .col_expr(delivery_outbox::Column::Status, Expr::value("cancelled"))
        .col_expr(
            delivery_outbox::Column::ClaimToken,
            Expr::value(None::<String>),
        )
        .col_expr(
            delivery_outbox::Column::ClaimedAtUnix,
            Expr::value(None::<i64>),
        )
        .col_expr(
            delivery_outbox::Column::TerminalAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(
            delivery_outbox::Column::FailureKind,
            Expr::value(None::<String>),
        )
        .filter(delivery_outbox::Column::UserId.eq(user_id.as_i64()))
        .filter(delivery_outbox::Column::ProactiveRunId.is_not_null())
        .filter(delivery_outbox::Column::Status.is_in(["pending", "sending"]))
        .exec(connection)
        .await?;
    execute_orm_sql(
        connection,
        r#"
        UPDATE delivery_attempts
        SET status = 'interrupted', finished_at_unix = ?, failure_kind = 'proactive_disabled'
        WHERE user_id = ? AND status = 'running' AND EXISTS (
            SELECT 1 FROM delivery_outbox
            WHERE delivery_outbox.id = delivery_attempts.outbox_id
                AND delivery_outbox.proactive_run_id IS NOT NULL
                AND delivery_outbox.status = 'cancelled'
        )
    "#,
        [now.timestamp().into(), user_id.as_i64().into()],
    )
    .await?;
    proactive_run::Entity::update_many()
        .col_expr(proactive_run::Column::Status, Expr::value("cancelled"))
        .col_expr(
            proactive_run::Column::NextRetryAtUnix,
            Expr::value(None::<i64>),
        )
        .col_expr(
            proactive_run::Column::ClaimToken,
            Expr::value(None::<String>),
        )
        .col_expr(
            proactive_run::Column::ClaimedAtUnix,
            Expr::value(None::<i64>),
        )
        .col_expr(
            proactive_run::Column::TerminalAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(
            proactive_run::Column::FailureKind,
            Expr::value(None::<String>),
        )
        .filter(proactive_run::Column::UserId.eq(user_id.as_i64()))
        .filter(proactive_run::Column::Status.is_in(["pending", "running", "queued"]))
        .exec(connection)
        .await?;
    Ok(())
}

async fn require_active_user_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), ProactiveError> {
    let active = proactive_setting::Entity::find_by_id(user_id.as_i64())
        .filter(proactive_setting::Column::UserId.in_subquery(active_user_ids()))
        .one(connection)
        .await?;
    if active.is_some() {
        Ok(())
    } else {
        Err(ProactiveError::Forbidden)
    }
}

fn ensure_one(rows: u64) -> Result<(), ProactiveError> {
    if rows == 1 {
        Ok(())
    } else {
        Err(ProactiveError::TransitionConflict)
    }
}

fn parse_time(value: &str) -> Result<NaiveTime, ProactiveError> {
    NaiveTime::parse_from_str(value, "%H:%M:%S")
        .map_err(|_| ProactiveError::InvalidStoredValue("quiet hours"))
}

fn parse_timestamp(value: Option<i64>) -> Result<Option<DateTime<Utc>>, ProactiveError> {
    value
        .map(|value| DateTime::from_timestamp(value, 0).ok_or(ProactiveError::InvalidTimestamp))
        .transpose()
}

fn parse_reason(value: &str) -> Result<ProactiveReason, ProactiveError> {
    match value {
        "overdue" => Ok(ProactiveReason::Overdue),
        "high_due_soon" => Ok(ProactiveReason::HighDueSoon),
        _ => Err(ProactiveError::InvalidStoredValue("reason kind")),
    }
}

impl TryFrom<proactive_setting::Model> for ProactiveSettings {
    type Error = ProactiveError;

    fn try_from(row: proactive_setting::Model) -> Result<Self, Self::Error> {
        let daily_limit = u8::try_from(row.daily_limit)
            .ok()
            .filter(|limit| (MIN_DAILY_LIMIT..=MAX_DAILY_LIMIT).contains(limit))
            .ok_or(ProactiveError::InvalidStoredValue("daily limit"))?;
        let delivery_target = match (row.delivery_transport, row.delivery_address) {
            (Some(transport), Some(address)) => Some(DeliveryTarget::new(
                Transport::new(transport)?,
                ExternalId::new(address)?,
            )),
            (None, None) => None,
            _ => return Err(ProactiveError::InvalidStoredValue("delivery target")),
        };
        Ok(Self {
            enabled: row.enabled != 0,
            quiet_start: parse_time(&row.quiet_start_local)?,
            quiet_end: parse_time(&row.quiet_end_local)?,
            daily_limit,
            snoozed_until: parse_timestamp(row.snoozed_until_unix)?,
            delivery_target,
        })
    }
}

struct CandidatePolicy {
    timezone: Tz,
    quiet_start: NaiveTime,
    quiet_end: NaiveTime,
}

#[derive(FromQueryResult)]
struct CandidateRow {
    todo_id: String,
    user_id: i64,
    todo_revision: i64,
    todo_title: String,
    priority: String,
    due_at_unix: i64,
    timezone: String,
    quiet_start_local: String,
    quiet_end_local: String,
    daily_limit: i64,
    #[allow(dead_code)]
    snoozed_until_unix: Option<i64>,
    #[allow(dead_code)]
    delivery_transport: Option<String>,
    #[allow(dead_code)]
    delivery_address: Option<String>,
    reason_kind: String,
}

impl CandidateRow {
    fn policy(&self) -> Result<CandidatePolicy, ProactiveError> {
        Ok(CandidatePolicy {
            timezone: self
                .timezone
                .parse()
                .map_err(|_| ProactiveError::InvalidStoredValue("timezone"))?,
            quiet_start: parse_time(&self.quiet_start_local)?,
            quiet_end: parse_time(&self.quiet_end_local)?,
        })
    }

    fn into_claim(
        self,
        run_id: Uuid,
        claim_token: Uuid,
        attempt: u32,
        timezone: Tz,
        reason: ProactiveReason,
        model_alias: String,
    ) -> Result<ProactiveClaim, ProactiveError> {
        Ok(ProactiveClaim {
            run_id,
            user_id: UserId::from_i64(self.user_id),
            todo_id: self.todo_id.parse()?,
            todo_revision: u64::try_from(self.todo_revision)
                .map_err(|_| ProactiveError::InvalidStoredValue("todo revision"))?,
            todo_title: self.todo_title,
            priority: self.priority,
            due_at: DateTime::from_timestamp(self.due_at_unix, 0)
                .ok_or(ProactiveError::InvalidTimestamp)?,
            reason,
            timezone,
            model_alias,
            claim_token,
            attempt,
        })
    }
}

#[derive(FromQueryResult)]
struct RetryRow {
    run_id: String,
    user_id: i64,
    todo_id: String,
    todo_revision: i64,
    todo_title: String,
    priority: String,
    due_at_unix: i64,
    reason_kind: String,
    timezone: String,
    model_alias: String,
    attempt_count: i64,
    current_timezone: String,
    quiet_start_local: String,
    quiet_end_local: String,
    #[allow(dead_code)]
    daily_limit: i64,
    snoozed_until_unix: Option<i64>,
    #[allow(dead_code)]
    delivery_transport: Option<String>,
    #[allow(dead_code)]
    delivery_address: Option<String>,
}

impl RetryRow {
    fn into_claim(self, claim_token: Uuid, attempt: u32) -> Result<ProactiveClaim, ProactiveError> {
        Ok(ProactiveClaim {
            run_id: Uuid::parse_str(&self.run_id)?,
            user_id: UserId::from_i64(self.user_id),
            todo_id: self.todo_id.parse()?,
            todo_revision: u64::try_from(self.todo_revision)
                .map_err(|_| ProactiveError::InvalidStoredValue("todo revision"))?,
            todo_title: self.todo_title,
            priority: self.priority,
            due_at: DateTime::from_timestamp(self.due_at_unix, 0)
                .ok_or(ProactiveError::InvalidTimestamp)?,
            reason: parse_reason(&self.reason_kind)?,
            timezone: self
                .timezone
                .parse()
                .map_err(|_| ProactiveError::InvalidStoredValue("timezone"))?,
            model_alias: self.model_alias,
            claim_token,
            attempt,
        })
    }
}

#[derive(FromQueryResult)]
struct CurrentPolicyRow {
    timezone: String,
    quiet_start_local: String,
    quiet_end_local: String,
    #[allow(dead_code)]
    snoozed_until_unix: Option<i64>,
    delivery_transport: Option<String>,
    delivery_address: Option<String>,
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone, Timelike, Utc};
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
    use tempfile::TempDir;

    use super::*;
    use crate::{
        behavior::BehaviorStore,
        delivery::{DeliveryFailureKind, store::DeliveryStore},
        identity::IdentityStore,
        storage::connect_with_options,
        transport::{test_delivery_target, test_principal},
    };

    #[test]
    fn quiet_hours_support_same_day_and_overnight_windows() {
        let at = |hour| NaiveTime::from_hms_opt(hour, 0, 0).unwrap();
        assert!(is_quiet(at(12), at(9), at(17)));
        assert!(!is_quiet(at(18), at(9), at(17)));
        assert!(is_quiet(at(23), at(22), at(8)));
        assert!(is_quiet(at(7), at(22), at(8)));
        assert!(!is_quiet(at(12), at(22), at(8)));
    }

    #[test]
    fn local_dates_follow_the_configured_timezone() {
        let now = Utc.with_ymd_and_hms(2026, 9, 1, 2, 0, 0).single().unwrap();
        assert_eq!(
            now.with_timezone(&chrono_tz::America::Los_Angeles)
                .date_naive(),
            NaiveDate::from_ymd_opt(2026, 8, 31).unwrap()
        );
    }

    #[test]
    fn settings_debug_redacts_the_delivery_target() {
        let settings = ProactiveSettings {
            enabled: true,
            quiet_start: NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
            quiet_end: NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
            daily_limit: 1,
            snoozed_until: None,
            delivery_target: Some(crate::transport::test_delivery_target("private-address")),
        };
        let debug = format!("{settings:?}");
        assert!(!debug.contains("private-address"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[tokio::test]
    async fn policy_events_keep_telegram_sequence_and_local_precedence() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool);

        assert!(
            store
                .set_daily_limit_for_event(user_id, 2, now, 10, now)
                .await
                .unwrap()
        );
        assert!(
            !store
                .set_daily_limit_for_event(user_id, 3, now, 9, now)
                .await
                .unwrap()
        );
        assert!(
            store
                .set_daily_limit_for_event(user_id, 3, now, 11, now)
                .await
                .unwrap()
        );
        assert_eq!(store.settings(user_id).await.unwrap().daily_limit, 3);

        assert!(
            store
                .set_daily_limit_for_event(user_id, 1, now, -1, now)
                .await
                .unwrap()
        );
        assert!(
            !store
                .set_daily_limit_for_event(user_id, 2, now, 12, now)
                .await
                .unwrap()
        );
        assert_eq!(store.settings(user_id).await.unwrap().daily_limit, 1);
        assert!(
            store
                .set_daily_limit_for_event(user_id, 2, now + TimeDelta::seconds(1), 1, now)
                .await
                .unwrap()
        );
        assert_eq!(store.settings(user_id).await.unwrap().daily_limit, 2);
    }

    #[tokio::test]
    async fn defaults_off_and_materializes_only_deterministically_relevant_todos() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        let settings = store.settings(user_id).await.unwrap();
        assert!(!settings.enabled);
        assert_eq!(settings.daily_limit, 1);
        assert_eq!(
            settings.quiet_start,
            NaiveTime::from_hms_opt(22, 0, 0).unwrap()
        );
        assert_eq!(
            settings.quiet_end,
            NaiveTime::from_hms_opt(8, 0, 0).unwrap()
        );

        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        insert_todo(
            &pool,
            user_id,
            "medium-future",
            "medium",
            now + TimeDelta::hours(1),
            now,
        )
        .await;
        insert_todo(
            &pool,
            user_id,
            "high-late",
            "high",
            now + TimeDelta::hours(25),
            now,
        )
        .await;
        let overdue = insert_todo(
            &pool,
            user_id,
            "medium-overdue",
            "medium",
            now - TimeDelta::hours(1),
            now,
        )
        .await;

        let claim = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.todo_id.to_string(), overdue);
        assert_eq!(claim.reason, ProactiveReason::Overdue);
        assert!(
            store
                .claim_next("checkin", now, now - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn temporary_low_energy_mode_suppresses_fresh_proactive_claims() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        insert_todo(
            &pool,
            user_id,
            "gentle pause",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;
        let until = now + TimeDelta::hours(4);
        BehaviorStore::new(pool)
            .set_low_energy_until(user_id, Some(until), now)
            .await
            .unwrap();

        assert!(
            store
                .claim_next("checkin", now, now - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .claim_next("checkin", until, until - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn enforces_quiet_hours_spacing_and_local_day_limits() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        insert_todo(
            &pool,
            user_id,
            "first",
            "high",
            now - TimeDelta::hours(2),
            now,
        )
        .await;
        insert_todo(
            &pool,
            user_id,
            "second",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;

        let quiet_now = now.with_hour(23).unwrap();
        assert!(
            store
                .claim_next("checkin", quiet_now, quiet_now - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
        let first = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        store
            .fail_claim(&first, "permanent", None, now)
            .await
            .unwrap();
        let six_hours = now + TimeDelta::hours(6);
        assert!(
            store
                .claim_next("checkin", six_hours, six_hours - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
        store.set_daily_limit(user_id, 2, six_hours).await.unwrap();
        assert!(
            store
                .claim_next("checkin", six_hours, six_hours - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn rechecks_revision_then_delivers_through_the_typed_outbox() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        let todo_id = insert_todo(
            &pool,
            user_id,
            "revision-check",
            "high",
            now + TimeDelta::hours(1),
            now,
        )
        .await;
        let stale = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        sqlx::query(
            "UPDATE todos SET revision = revision + 1, updated_at_unix = ? WHERE id = ? AND user_id = ?",
        )
        .bind((now + TimeDelta::seconds(1)).timestamp())
        .bind(&todo_id)
        .bind(user_id.as_i64())
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            !store
                .queue_generated(&stale, "A safe check-in", "provider-model", now)
                .await
                .unwrap()
        );
        assert_eq!(run_status(&pool, stale.run_id).await, "suppressed");

        store.set_daily_limit(user_id, 2, now).await.unwrap();
        let later = now + TimeDelta::hours(6);
        let fresh = store
            .claim_next("checkin", later, later - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert!(
            store
                .queue_generated(&fresh, "Here is one next step.", "provider-model", later)
                .await
                .unwrap()
        );
        let delivery = DeliveryStore::new(pool.clone());
        let delivery_claim = delivery
            .claim_next(later, later - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            delivery_claim.source,
            crate::delivery::store::DeliverySource::ProactiveRun(fresh.run_id)
        );
        delivery
            .mark_sent(&delivery_claim, later + TimeDelta::seconds(1))
            .await
            .unwrap();
        assert_eq!(run_status(&pool, fresh.run_id).await, "delivered");
    }

    #[tokio::test]
    async fn delivery_suppresses_a_queued_run_when_the_todo_revision_changes() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        let todo_id = insert_todo(
            &pool,
            user_id,
            "delivery-recheck",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;
        let claim = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert!(
            store
                .queue_generated(&claim, "Check in", "provider-model", now)
                .await
                .unwrap()
        );
        let delivery = DeliveryStore::new(pool.clone());
        let delivery_claim = delivery
            .claim_next(now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        sqlx::query(
            "UPDATE todos SET revision = revision + 1, updated_at_unix = ? WHERE id = ? AND user_id = ?",
        )
        .bind((now + TimeDelta::seconds(1)).timestamp())
        .bind(todo_id)
        .bind(user_id.as_i64())
        .execute(&pool)
        .await
        .unwrap();

        assert!(!delivery.is_deliverable(&delivery_claim).await.unwrap());
        delivery
            .cancel_undeliverable(&delivery_claim, now + TimeDelta::seconds(1))
            .await
            .unwrap();

        assert_eq!(run_status(&pool, claim.run_id).await, "suppressed");
        let outbox_status: String =
            sqlx::query_scalar("SELECT status FROM delivery_outbox WHERE proactive_run_id = ?")
                .bind(claim.run_id.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(outbox_status, "cancelled");
    }

    #[tokio::test]
    async fn generation_claim_recovery_never_exceeds_five_attempts() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        insert_todo(
            &pool,
            user_id,
            "retry",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;
        let mut claimed_at = now;
        let mut claim = store
            .claim_next("checkin", claimed_at, claimed_at - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        for expected in 2..=MAX_GENERATION_ATTEMPTS {
            claimed_at += TimeDelta::minutes(6);
            claim = store
                .claim_next("checkin", claimed_at, claimed_at - TimeDelta::minutes(5))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(claim.attempt, expected);
        }
        claimed_at += TimeDelta::minutes(6);
        assert!(
            store
                .claim_next("checkin", claimed_at, claimed_at - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(run_status(&pool, claim.run_id).await, "failed");
        let attempts: i64 = sqlx::query_scalar("SELECT attempt_count FROM proactive_runs")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(attempts, i64::from(MAX_GENERATION_ATTEMPTS));
    }

    #[tokio::test]
    async fn terminal_delivery_failure_reconciles_the_proactive_source() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        insert_todo(
            &pool,
            user_id,
            "delivery-failure",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;
        let claim = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        store
            .queue_generated(&claim, "Check in", "provider-model", now)
            .await
            .unwrap();
        let delivery = DeliveryStore::new(pool.clone());
        let delivery_claim = delivery
            .claim_next(now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        delivery
            .mark_failed(
                &delivery_claim,
                now + TimeDelta::seconds(1),
                DeliveryFailureKind::Rejected,
                None,
            )
            .await
            .unwrap();
        assert_eq!(run_status(&pool, claim.run_id).await, "failed");
    }

    #[tokio::test]
    async fn disabling_during_generation_rejects_the_stale_worker_benignly() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        insert_todo(
            &pool,
            user_id,
            "disable-race",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;
        let claim = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();

        store
            .set_enabled(user_id, false, None, now + TimeDelta::seconds(1))
            .await
            .unwrap();

        assert!(
            !store
                .queue_generated(
                    &claim,
                    "This stale result must not be sent.",
                    "provider-model",
                    now + TimeDelta::seconds(2),
                )
                .await
                .unwrap()
        );
        store
            .fail_claim(
                &claim,
                "interrupted",
                Some(now + TimeDelta::seconds(3)),
                now + TimeDelta::seconds(3),
            )
            .await
            .unwrap();
        assert_eq!(run_status(&pool, claim.run_id).await, "cancelled");
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM delivery_outbox")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn blocked_retries_and_many_todos_do_not_starve_other_users() {
        let now = timestamp();
        let (_directory, pool, first_user) = test_database(now).await;
        let second_user = insert_user(&pool, "second", chrono_tz::UTC, now).await;
        let store = ProactiveStore::new(pool.clone());
        for (user_id, address) in [(first_user, "owner"), (second_user, "second")] {
            store
                .set_enabled(user_id, true, Some(&test_delivery_target(address)), now)
                .await
                .unwrap();
        }
        insert_todo(
            &pool,
            first_user,
            "retry",
            "high",
            now - TimeDelta::hours(2),
            now,
        )
        .await;
        let retry = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        store
            .fail_claim(&retry, "transient", Some(now + TimeDelta::seconds(30)), now)
            .await
            .unwrap();
        store
            .set_snoozed_until(first_user, Some(now + TimeDelta::days(1)), now)
            .await
            .unwrap();
        insert_todo(
            &pool,
            second_user,
            "eligible",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;
        let second = store
            .claim_next(
                "checkin",
                now + TimeDelta::seconds(30),
                now - TimeDelta::minutes(5),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.user_id, second_user);

        store
            .fail_claim(&second, "permanent", None, now + TimeDelta::seconds(30))
            .await
            .unwrap();
        let next_day = now + TimeDelta::days(1) + TimeDelta::hours(11);
        store
            .set_snoozed_until(first_user, None, next_day)
            .await
            .unwrap();
        store
            .set_quiet_hours(
                second_user,
                NaiveTime::from_hms_opt(0, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(1, 0, 0).unwrap(),
                next_day,
            )
            .await
            .unwrap();
        let page_user = insert_user(&pool, "page-user", chrono_tz::UTC, next_day).await;
        store
            .set_enabled(
                page_user,
                true,
                Some(&test_delivery_target("page-user")),
                next_day,
            )
            .await
            .unwrap();
        store
            .set_quiet_hours(
                page_user,
                NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
                next_day,
            )
            .await
            .unwrap();
        for index in 0..101 {
            insert_todo(
                &pool,
                page_user,
                &format!("blocked-{index}"),
                "high",
                next_day - TimeDelta::hours(3),
                next_day,
            )
            .await;
        }
        insert_todo(
            &pool,
            second_user,
            "after-page",
            "high",
            next_day - TimeDelta::hours(1),
            next_day,
        )
        .await;
        store
            .set_quiet_hours(
                first_user,
                NaiveTime::from_hms_opt(22, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
                next_day,
            )
            .await
            .unwrap();
        assert!(
            store
                .claim_next("checkin", next_day, next_day - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
        let after_page = store
            .claim_next("checkin", next_day, next_day - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_page.user_id, second_user);
    }

    #[tokio::test]
    async fn bounded_candidate_pages_advance_across_users() {
        let now = timestamp();
        let (_directory, pool, _admin) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        for index in 0..MAX_CANDIDATES {
            let address = format!("quiet-{index}");
            let user_id = insert_user(&pool, &address, chrono_tz::UTC, now).await;
            store
                .set_enabled(user_id, true, Some(&test_delivery_target(&address)), now)
                .await
                .unwrap();
            store
                .set_quiet_hours(
                    user_id,
                    NaiveTime::from_hms_opt(11, 0, 0).unwrap(),
                    NaiveTime::from_hms_opt(13, 0, 0).unwrap(),
                    now,
                )
                .await
                .unwrap();
            insert_todo(
                &pool,
                user_id,
                &format!("quiet-{index}"),
                "high",
                now - TimeDelta::hours(1),
                now,
            )
            .await;
        }
        let eligible = insert_user(&pool, "eligible-page", chrono_tz::UTC, now).await;
        store
            .set_enabled(
                eligible,
                true,
                Some(&test_delivery_target("eligible-page")),
                now,
            )
            .await
            .unwrap();
        insert_todo(
            &pool,
            eligible,
            "eligible-page",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;

        assert!(
            store
                .claim_next("checkin", now, now - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
        let claim = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.user_id, eligible);
    }

    #[tokio::test]
    async fn timezone_changes_do_not_reset_the_current_local_day_limit() {
        let now = Utc.with_ymd_and_hms(2026, 9, 1, 0, 30, 0).single().unwrap();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        store
            .set_quiet_hours(
                user_id,
                NaiveTime::from_hms_opt(2, 0, 0).unwrap(),
                NaiveTime::from_hms_opt(3, 0, 0).unwrap(),
                now,
            )
            .await
            .unwrap();
        insert_todo(
            &pool,
            user_id,
            "first-day",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;
        insert_todo(
            &pool,
            user_id,
            "same-day",
            "high",
            now - TimeDelta::minutes(30),
            now,
        )
        .await;
        let first = store
            .claim_next("checkin", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        store
            .fail_claim(&first, "permanent", None, now)
            .await
            .unwrap();
        sqlx::query("UPDATE user_settings SET timezone = ? WHERE user_id = ?")
            .bind(chrono_tz::America::Los_Angeles.name())
            .bind(user_id.as_i64())
            .execute(&pool)
            .await
            .unwrap();
        let later = now + TimeDelta::hours(6);
        assert!(
            store
                .claim_next("checkin", later, later - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn pending_runs_are_suppressed_instead_of_switching_model_aliases() {
        let now = timestamp();
        let (_directory, pool, user_id) = test_database(now).await;
        let store = ProactiveStore::new(pool.clone());
        store
            .set_enabled(user_id, true, Some(&test_delivery_target("owner")), now)
            .await
            .unwrap();
        insert_todo(
            &pool,
            user_id,
            "alias",
            "high",
            now - TimeDelta::hours(1),
            now,
        )
        .await;
        let claim = store
            .claim_next("alias-a", now, now - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        store
            .fail_claim(&claim, "transient", Some(now + TimeDelta::seconds(30)), now)
            .await
            .unwrap();

        assert!(
            store
                .claim_next(
                    "alias-b",
                    now + TimeDelta::seconds(30),
                    now - TimeDelta::minutes(5),
                )
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(run_status(&pool, claim.run_id).await, "suppressed");
    }

    fn timestamp() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 1, 12, 0, 0).single().unwrap()
    }

    async fn test_database(now: DateTime<Utc>) -> (TempDir, SqlitePool, UserId) {
        let directory = tempfile::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("owner"), chrono_tz::UTC, now)
            .await
            .unwrap();
        (directory, pool, user.id)
    }

    async fn insert_todo(
        pool: &SqlitePool,
        user_id: UserId,
        title: &str,
        priority: &str,
        due_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO todos (
                id, user_id, title, notes, status, revision, priority,
                due_at_unix, created_at_unix, updated_at_unix
            ) VALUES (?, ?, ?, NULL, 'open', 1, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(user_id.as_i64())
        .bind(title)
        .bind(priority)
        .bind(due_at.timestamp())
        .bind(now.timestamp())
        .bind(now.timestamp())
        .execute(pool)
        .await
        .unwrap();
        id
    }

    async fn insert_user(
        pool: &SqlitePool,
        address: &str,
        timezone: Tz,
        now: DateTime<Utc>,
    ) -> UserId {
        let result = sqlx::query(
            "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('member', 'active', ?, ?)",
        )
        .bind(now.timestamp())
        .bind(now.timestamp())
        .execute(pool)
        .await
        .unwrap();
        let user_id = UserId::from_i64(result.last_insert_rowid());
        sqlx::query(
            r#"
            INSERT INTO user_identities (id, user_id, transport, external_id, created_at_unix)
            VALUES (?, ?, 'test', ?, ?)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(user_id.as_i64())
        .bind(address)
        .bind(now.timestamp())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO user_settings (user_id, timezone, created_at_unix, updated_at_unix) VALUES (?, ?, ?, ?)",
        )
        .bind(user_id.as_i64())
        .bind(timezone.name())
        .bind(now.timestamp())
        .bind(now.timestamp())
        .execute(pool)
        .await
        .unwrap();
        user_id
    }

    async fn run_status(pool: &SqlitePool, run_id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM proactive_runs WHERE id = ?")
            .bind(run_id.to_string())
            .fetch_one(pool)
            .await
            .unwrap()
    }
}
