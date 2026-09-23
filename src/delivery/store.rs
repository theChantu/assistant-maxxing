use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, SqliteTransactionMode, SqlxSqliteConnector, Statement, TransactionOptions,
    TransactionTrait, TryInsertResult,
    sea_query::{Alias, Expr, ExprTrait, OnConflict},
};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    entity::{delivery_outbox, query::active_user_ids, reminder as reminder_entity},
    identity::UserId,
    transport::{DeliveryTarget, ExternalId, Transport},
};

use super::{DeliveryFailureKind, MAX_DELIVERY_ATTEMPTS};

#[derive(Clone, Debug)]
pub(crate) struct DeliveryStore {
    pool: SqlitePool,
    db: DatabaseConnection,
}

impl DeliveryStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
            pool,
        }
    }

    pub(crate) async fn queue_due_reminder(
        &self,
        now: DateTime<Utc>,
    ) -> Result<bool, DeliveryStoreError> {
        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let candidate = reminder_entity::Entity::find()
            .filter(reminder_entity::Column::Status.eq("pending"))
            .filter(reminder_entity::Column::DueAtUnix.lte(now.timestamp()))
            .filter(reminder_entity::Column::UserId.in_subquery(active_user_ids()))
            .order_by_asc(reminder_entity::Column::DueAtUnix)
            .order_by_asc(reminder_entity::Column::CreatedAtUnix)
            .order_by_asc(reminder_entity::Column::Id)
            .one(&transaction)
            .await?;
        let Some(candidate) = candidate else {
            transaction.commit().await?;
            return Ok(false);
        };

        let queued = reminder_entity::Entity::update_many()
            .col_expr(reminder_entity::Column::Status, Expr::value("queued"))
            .filter(reminder_entity::Column::Id.eq(&candidate.id))
            .filter(reminder_entity::Column::UserId.eq(candidate.user_id))
            .filter(reminder_entity::Column::Status.eq("pending"))
            .exec(&transaction)
            .await?;
        ensure_one(queued.rows_affected, "queue reminder")?;

        let excluded = Alias::new("excluded");
        let inserted = delivery_outbox::Entity::insert(delivery_outbox::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(candidate.user_id),
            delivery_transport: Set(candidate.delivery_transport),
            delivery_address: Set(candidate.delivery_address),
            payload_kind: Set("text".to_owned()),
            text_content: Set(candidate.content),
            source_kind: Set("reminder".to_owned()),
            reminder_id: Set(Some(candidate.id)),
            automation_occurrence_id: Set(None),
            proactive_run_id: Set(None),
            purpose: Set("notification".to_owned()),
            status: Set("pending".to_owned()),
            available_at_unix: Set(now.timestamp()),
            claim_token: Set(None),
            claimed_at_unix: Set(None),
            created_at_unix: Set(now.timestamp()),
            sent_at_unix: Set(None),
            terminal_at_unix: Set(None),
            failure_kind: Set(None),
        })
        .on_conflict(
            OnConflict::columns([
                delivery_outbox::Column::UserId,
                delivery_outbox::Column::ReminderId,
                delivery_outbox::Column::Purpose,
            ])
            .target_and_where(Expr::col(delivery_outbox::Column::ReminderId).is_not_null())
            .value(
                delivery_outbox::Column::DeliveryTransport,
                Expr::col((excluded.clone(), delivery_outbox::Column::DeliveryTransport)),
            )
            .value(
                delivery_outbox::Column::DeliveryAddress,
                Expr::col((excluded.clone(), delivery_outbox::Column::DeliveryAddress)),
            )
            .value(
                delivery_outbox::Column::TextContent,
                Expr::col((excluded.clone(), delivery_outbox::Column::TextContent)),
            )
            .value(delivery_outbox::Column::Status, Expr::value("pending"))
            .value(
                delivery_outbox::Column::AvailableAtUnix,
                Expr::col((excluded, delivery_outbox::Column::AvailableAtUnix)),
            )
            .value(
                delivery_outbox::Column::ClaimToken,
                Expr::value(None::<String>),
            )
            .value(
                delivery_outbox::Column::ClaimedAtUnix,
                Expr::value(None::<i64>),
            )
            .value(
                delivery_outbox::Column::SentAtUnix,
                Expr::value(None::<i64>),
            )
            .value(
                delivery_outbox::Column::TerminalAtUnix,
                Expr::value(None::<i64>),
            )
            .value(
                delivery_outbox::Column::FailureKind,
                Expr::value(None::<String>),
            )
            .action_and_where(
                Expr::col((delivery_outbox::Entity, delivery_outbox::Column::Status))
                    .eq("cancelled"),
            )
            .to_owned(),
        )
        .try_insert()
        .exec_without_returning(&transaction)
        .await?;
        match inserted {
            TryInsertResult::Inserted(rows) => ensure_one(rows, "enqueue reminder delivery")?,
            TryInsertResult::Empty | TryInsertResult::Conflicted => {
                return Err(DeliveryStoreError::TransitionConflict(
                    "enqueue reminder delivery",
                ));
            }
        }
        transaction.commit().await?;
        Ok(true)
    }

    pub(crate) async fn claim_next(
        &self,
        now: DateTime<Utc>,
        stale_before: DateTime<Utc>,
    ) -> Result<Option<DeliveryClaim>, DeliveryStoreError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            r#"
            UPDATE delivery_outbox
            SET status = 'dead', claim_token = NULL, claimed_at_unix = NULL,
                terminal_at_unix = ?, failure_kind = 'claim_expired'
            WHERE status = 'sending' AND claimed_at_unix <= ? AND EXISTS (
                SELECT 1 FROM delivery_attempts
                WHERE delivery_attempts.outbox_id = delivery_outbox.id
                    AND delivery_attempts.user_id = delivery_outbox.user_id
                    AND delivery_attempts.claim_token = delivery_outbox.claim_token
                    AND delivery_attempts.status = 'running'
                    AND delivery_attempts.attempt_number >= ?
            )
            "#,
        )
        .bind(now.timestamp())
        .bind(stale_before.timestamp())
        .bind(i64::from(MAX_DELIVERY_ATTEMPTS))
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            r#"
            UPDATE delivery_attempts
            SET status = 'terminal_failed', finished_at_unix = ?, failure_kind = 'claim_expired'
            WHERE status = 'running' AND started_at_unix <= ? AND EXISTS (
                SELECT 1 FROM delivery_outbox
                WHERE delivery_outbox.id = delivery_attempts.outbox_id
                    AND delivery_outbox.user_id = delivery_attempts.user_id
                    AND delivery_outbox.status = 'dead'
                    AND delivery_outbox.failure_kind = 'claim_expired'
            )
            "#,
        )
        .bind(now.timestamp())
        .bind(stale_before.timestamp())
        .execute(&mut *transaction)
        .await?;
        fail_dead_sources(&mut transaction, now, "claim_expired").await?;
        sqlx::query(
            r#"
            UPDATE delivery_outbox
            SET status = 'pending', available_at_unix = MIN(available_at_unix, ?),
                claim_token = NULL, claimed_at_unix = NULL
            WHERE status = 'sending' AND claimed_at_unix <= ?
            "#,
        )
        .bind(now.timestamp())
        .bind(stale_before.timestamp())
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            r#"
            UPDATE delivery_attempts
            SET status = 'interrupted', finished_at_unix = ?, failure_kind = 'claim_expired'
            WHERE status = 'running' AND started_at_unix <= ? AND EXISTS (
                SELECT 1 FROM delivery_outbox
                WHERE delivery_outbox.id = delivery_attempts.outbox_id
                    AND delivery_outbox.user_id = delivery_attempts.user_id
                    AND delivery_outbox.status = 'pending'
            )
            "#,
        )
        .bind(now.timestamp())
        .bind(stale_before.timestamp())
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            r#"
            UPDATE delivery_outbox
            SET status = 'dead', claim_token = NULL, claimed_at_unix = NULL,
                terminal_at_unix = ?, failure_kind = 'attempt_limit'
            WHERE status = 'pending' AND EXISTS (
                SELECT 1 FROM delivery_attempts
                WHERE delivery_attempts.outbox_id = delivery_outbox.id
                    AND delivery_attempts.user_id = delivery_outbox.user_id
                    AND delivery_attempts.attempt_number >= ?
            )
            "#,
        )
        .bind(now.timestamp())
        .bind(i64::from(MAX_DELIVERY_ATTEMPTS))
        .execute(&mut *transaction)
        .await?;
        fail_dead_sources(&mut transaction, now, "attempt_limit").await?;

        let candidate = sqlx::query_as::<_, OutboxRow>(
            r#"
            SELECT delivery_outbox.id, delivery_outbox.user_id,
                delivery_outbox.delivery_transport, delivery_outbox.delivery_address,
                delivery_outbox.text_content, delivery_outbox.source_kind,
                delivery_outbox.reminder_id, delivery_outbox.automation_occurrence_id,
                delivery_outbox.proactive_run_id
            FROM delivery_outbox
            JOIN users ON users.id = delivery_outbox.user_id
            WHERE delivery_outbox.status = 'pending'
                AND delivery_outbox.available_at_unix <= ?
                AND users.status = 'active'
            ORDER BY delivery_outbox.available_at_unix,
                delivery_outbox.created_at_unix, delivery_outbox.id
            LIMIT 1
            "#,
        )
        .bind(now.timestamp())
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(candidate) = candidate else {
            transaction.commit().await?;
            return Ok(None);
        };

        let attempt_number: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(attempt_number), 0) + 1 FROM delivery_attempts WHERE outbox_id = ?",
        )
        .bind(&candidate.id)
        .fetch_one(&mut *transaction)
        .await?;
        let attempt_number = u32::try_from(attempt_number)
            .map_err(|_| DeliveryStoreError::InvalidAttemptNumber(attempt_number))?;
        let claim_token = Uuid::new_v4();
        let claim = DeliveryClaim::from_row(candidate, claim_token, attempt_number)?;
        let claimed = sqlx::query(
            r#"
            UPDATE delivery_outbox
            SET status = 'sending', claim_token = ?, claimed_at_unix = ?
            WHERE id = ? AND user_id = ? AND status = 'pending'
            "#,
        )
        .bind(claim_token.to_string())
        .bind(now.timestamp())
        .bind(claim.outbox_id.to_string())
        .bind(claim.user_id.as_i64())
        .execute(&mut *transaction)
        .await?;
        ensure_one(claimed.rows_affected(), "claim outbox delivery")?;
        sqlx::query(
            r#"
            INSERT INTO delivery_attempts (
                id, outbox_id, user_id, attempt_number, claim_token, status,
                started_at_unix, finished_at_unix, failure_kind
            ) VALUES (?, ?, ?, ?, ?, 'running', ?, NULL, NULL)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(claim.outbox_id.to_string())
        .bind(claim.user_id.as_i64())
        .bind(i64::from(attempt_number))
        .bind(claim_token.to_string())
        .bind(now.timestamp())
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Some(claim))
    }

    pub(crate) async fn is_deliverable(
        &self,
        claim: &DeliveryClaim,
    ) -> Result<bool, DeliveryStoreError> {
        // Keep the source, owner, and claim-token checks in one database snapshot.
        let row = self
            .db
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
            r#"
            SELECT EXISTS(
                SELECT 1
                FROM delivery_outbox
                JOIN users ON users.id = delivery_outbox.user_id
                WHERE delivery_outbox.id = ?
                    AND delivery_outbox.user_id = ?
                    AND delivery_outbox.status = 'sending'
                    AND delivery_outbox.claim_token = ?
                    AND users.status = 'active'
                    AND (
                        (delivery_outbox.source_kind = 'reminder' AND EXISTS (
                            SELECT 1 FROM reminders
                            WHERE reminders.id = delivery_outbox.reminder_id
                                AND reminders.user_id = delivery_outbox.user_id
                                AND reminders.status = 'queued'
                        ))
                        OR (delivery_outbox.source_kind = 'automation_occurrence' AND EXISTS (
                            SELECT 1 FROM automation_occurrences
                            WHERE automation_occurrences.id = delivery_outbox.automation_occurrence_id
                                AND automation_occurrences.user_id = delivery_outbox.user_id
                                AND automation_occurrences.status = 'queued'
                        ))
                        OR (delivery_outbox.source_kind = 'proactive_run' AND EXISTS (
                            SELECT 1 FROM proactive_runs
                            WHERE proactive_runs.id = delivery_outbox.proactive_run_id
                                AND proactive_runs.user_id = delivery_outbox.user_id
                                AND proactive_runs.status = 'queued'
                                AND EXISTS (
                                    SELECT 1 FROM todos
                                    WHERE todos.id = proactive_runs.todo_id
                                        AND todos.user_id = proactive_runs.user_id
                                        AND todos.status = 'open'
                                        AND todos.revision = proactive_runs.todo_revision
                                )
                                AND EXISTS (
                                    SELECT 1 FROM proactive_settings
                                    WHERE proactive_settings.user_id = proactive_runs.user_id
                                        AND proactive_settings.enabled = 1
                                )
                                AND EXISTS (
                                    SELECT 1 FROM user_identities
                                    WHERE user_identities.user_id = proactive_runs.user_id
                                        AND user_identities.transport = delivery_outbox.delivery_transport
                                        AND user_identities.external_id = delivery_outbox.delivery_address
                                )
                        ))
                    )
            )
            "#,
                [
                    claim.outbox_id.to_string().into(),
                    claim.user_id.as_i64().into(),
                    claim.claim_token.to_string().into(),
                ],
            ))
            .await?
            .ok_or(DeliveryStoreError::TransitionConflict(
                "check delivery eligibility",
            ))?;
        let deliverable = row.try_get_by_index::<i64>(0)?;
        Ok(deliverable != 0)
    }

    pub(crate) async fn cancel_undeliverable(
        &self,
        claim: &DeliveryClaim,
        cancelled_at: DateTime<Utc>,
    ) -> Result<(), DeliveryStoreError> {
        let DeliverySource::ProactiveRun(run_id) = claim.source else {
            return Ok(());
        };
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let outbox = sqlx::query(
            r#"
            UPDATE delivery_outbox
            SET status = 'cancelled', claim_token = NULL, claimed_at_unix = NULL,
                terminal_at_unix = ?, failure_kind = NULL
            WHERE id = ? AND user_id = ? AND status = 'sending' AND claim_token = ?
                AND source_kind = 'proactive_run' AND proactive_run_id = ?
                AND NOT (
                    EXISTS (
                        SELECT 1 FROM users
                        WHERE users.id = delivery_outbox.user_id AND users.status = 'active'
                    )
                    AND EXISTS (
                        SELECT 1 FROM proactive_runs
                        JOIN todos ON todos.id = proactive_runs.todo_id
                            AND todos.user_id = proactive_runs.user_id
                        JOIN proactive_settings
                            ON proactive_settings.user_id = proactive_runs.user_id
                        WHERE proactive_runs.id = delivery_outbox.proactive_run_id
                            AND proactive_runs.user_id = delivery_outbox.user_id
                            AND proactive_runs.status = 'queued'
                            AND todos.status = 'open'
                            AND todos.revision = proactive_runs.todo_revision
                            AND proactive_settings.enabled = 1
                    )
                    AND EXISTS (
                        SELECT 1 FROM user_identities
                        WHERE user_identities.user_id = delivery_outbox.user_id
                            AND user_identities.transport = delivery_outbox.delivery_transport
                            AND user_identities.external_id = delivery_outbox.delivery_address
                    )
                )
            "#,
        )
        .bind(cancelled_at.timestamp())
        .bind(claim.outbox_id.to_string())
        .bind(claim.user_id.as_i64())
        .bind(claim.claim_token.to_string())
        .bind(run_id.to_string())
        .execute(&mut *transaction)
        .await?;
        if outbox.rows_affected() == 0 {
            transaction.commit().await?;
            return Ok(());
        }
        let attempt = sqlx::query(
            r#"
            UPDATE delivery_attempts
            SET status = 'interrupted', finished_at_unix = ?, failure_kind = 'source_invalid'
            WHERE outbox_id = ? AND user_id = ? AND attempt_number = ?
                AND claim_token = ? AND status = 'running'
            "#,
        )
        .bind(cancelled_at.timestamp())
        .bind(claim.outbox_id.to_string())
        .bind(claim.user_id.as_i64())
        .bind(i64::from(claim.attempt_number))
        .bind(claim.claim_token.to_string())
        .execute(&mut *transaction)
        .await?;
        ensure_one(attempt.rows_affected(), "cancel undeliverable attempt")?;
        let source = sqlx::query(
            r#"
            UPDATE proactive_runs
            SET status = 'suppressed', terminal_at_unix = ?, failure_kind = 'source_invalid'
            WHERE id = ? AND user_id = ? AND status = 'queued'
            "#,
        )
        .bind(cancelled_at.timestamp())
        .bind(run_id.to_string())
        .bind(claim.user_id.as_i64())
        .execute(&mut *transaction)
        .await?;
        ensure_one(
            source.rows_affected(),
            "suppress undeliverable proactive run",
        )?;
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn mark_sent(
        &self,
        claim: &DeliveryClaim,
        sent_at: DateTime<Utc>,
    ) -> Result<(), DeliveryStoreError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let outbox = sqlx::query(
            r#"
            UPDATE delivery_outbox
            SET status = 'sent', claim_token = NULL, claimed_at_unix = NULL,
                sent_at_unix = ?, terminal_at_unix = ?, failure_kind = NULL
            WHERE id = ? AND user_id = ? AND status = 'sending' AND claim_token = ?
            "#,
        )
        .bind(sent_at.timestamp())
        .bind(sent_at.timestamp())
        .bind(claim.outbox_id.to_string())
        .bind(claim.user_id.as_i64())
        .bind(claim.claim_token.to_string())
        .execute(&mut *transaction)
        .await?;
        ensure_one(outbox.rows_affected(), "complete outbox delivery")?;
        finish_attempt(&mut transaction, claim, "succeeded", sent_at, None).await?;
        complete_source(&mut transaction, claim, sent_at).await?;
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn mark_failed(
        &self,
        claim: &DeliveryClaim,
        failed_at: DateTime<Utc>,
        failure: DeliveryFailureKind,
        retry_at: Option<DateTime<Utc>>,
    ) -> Result<(), DeliveryStoreError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(retry_at) = retry_at {
            let outbox = sqlx::query(
                r#"
                UPDATE delivery_outbox
                SET status = 'pending', available_at_unix = ?, claim_token = NULL,
                    claimed_at_unix = NULL
                WHERE id = ? AND user_id = ? AND status = 'sending' AND claim_token = ?
                "#,
            )
            .bind(retry_at.timestamp())
            .bind(claim.outbox_id.to_string())
            .bind(claim.user_id.as_i64())
            .bind(claim.claim_token.to_string())
            .execute(&mut *transaction)
            .await?;
            ensure_one(outbox.rows_affected(), "retry outbox delivery")?;
            finish_attempt(
                &mut transaction,
                claim,
                "retryable_failed",
                failed_at,
                Some(failure),
            )
            .await?;
        } else {
            let outbox = sqlx::query(
                r#"
                UPDATE delivery_outbox
                SET status = 'dead', claim_token = NULL, claimed_at_unix = NULL,
                    terminal_at_unix = ?, failure_kind = ?
                WHERE id = ? AND user_id = ? AND status = 'sending' AND claim_token = ?
                "#,
            )
            .bind(failed_at.timestamp())
            .bind(failure.as_str())
            .bind(claim.outbox_id.to_string())
            .bind(claim.user_id.as_i64())
            .bind(claim.claim_token.to_string())
            .execute(&mut *transaction)
            .await?;
            ensure_one(outbox.rows_affected(), "fail outbox delivery")?;
            finish_attempt(
                &mut transaction,
                claim,
                "terminal_failed",
                failed_at,
                Some(failure),
            )
            .await?;
            fail_source(&mut transaction, claim, failed_at).await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn interrupt(
        &self,
        claim: &DeliveryClaim,
        interrupted_at: DateTime<Utc>,
    ) -> Result<(), DeliveryStoreError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if claim.attempt_number < MAX_DELIVERY_ATTEMPTS {
            let outbox = sqlx::query(
                r#"
                UPDATE delivery_outbox
                SET status = 'pending', available_at_unix = ?, claim_token = NULL,
                    claimed_at_unix = NULL
                WHERE id = ? AND user_id = ? AND status = 'sending' AND claim_token = ?
                "#,
            )
            .bind(interrupted_at.timestamp())
            .bind(claim.outbox_id.to_string())
            .bind(claim.user_id.as_i64())
            .bind(claim.claim_token.to_string())
            .execute(&mut *transaction)
            .await?;
            ensure_one(outbox.rows_affected(), "interrupt outbox delivery")?;
            finish_attempt(
                &mut transaction,
                claim,
                "interrupted",
                interrupted_at,
                Some(DeliveryFailureKind::Shutdown),
            )
            .await?;
        } else {
            let outbox = sqlx::query(
                r#"
                UPDATE delivery_outbox
                SET status = 'dead', claim_token = NULL, claimed_at_unix = NULL,
                    terminal_at_unix = ?, failure_kind = 'shutdown'
                WHERE id = ? AND user_id = ? AND status = 'sending' AND claim_token = ?
                "#,
            )
            .bind(interrupted_at.timestamp())
            .bind(claim.outbox_id.to_string())
            .bind(claim.user_id.as_i64())
            .bind(claim.claim_token.to_string())
            .execute(&mut *transaction)
            .await?;
            ensure_one(outbox.rows_affected(), "expire interrupted outbox delivery")?;
            finish_attempt(
                &mut transaction,
                claim,
                "terminal_failed",
                interrupted_at,
                Some(DeliveryFailureKind::Shutdown),
            )
            .await?;
            fail_source(&mut transaction, claim, interrupted_at).await?;
        }
        transaction.commit().await?;
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct DeliveryClaim {
    pub(crate) outbox_id: Uuid,
    pub(crate) user_id: UserId,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) content: String,
    pub(crate) source: DeliverySource,
    pub(crate) claim_token: Uuid,
    pub(crate) attempt_number: u32,
}

impl std::fmt::Debug for DeliveryClaim {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeliveryClaim")
            .field("outbox_id", &self.outbox_id)
            .field("user_id", &self.user_id)
            .field("delivery_transport", &self.delivery_target.transport)
            .field("source", &self.source)
            .field("claim_token", &self.claim_token)
            .field("attempt_number", &self.attempt_number)
            .field("content", &"[REDACTED]")
            .finish()
    }
}

impl DeliveryClaim {
    fn from_row(
        row: OutboxRow,
        claim_token: Uuid,
        attempt_number: u32,
    ) -> Result<Self, DeliveryStoreError> {
        let source =
            match row.source_kind.as_str() {
                "reminder" => {
                    DeliverySource::Reminder(Uuid::parse_str(row.reminder_id.as_deref().ok_or(
                        DeliveryStoreError::InvalidSourceKind(row.source_kind.clone()),
                    )?)?)
                }
                "automation_occurrence" => DeliverySource::AutomationOccurrence(Uuid::parse_str(
                    row.automation_occurrence_id.as_deref().ok_or(
                        DeliveryStoreError::InvalidSourceKind(row.source_kind.clone()),
                    )?,
                )?),
                "proactive_run" => DeliverySource::ProactiveRun(Uuid::parse_str(
                    row.proactive_run_id.as_deref().ok_or(
                        DeliveryStoreError::InvalidSourceKind(row.source_kind.clone()),
                    )?,
                )?),
                _ => return Err(DeliveryStoreError::InvalidSourceKind(row.source_kind)),
            };
        Ok(Self {
            outbox_id: Uuid::parse_str(&row.id)?,
            user_id: UserId::from_i64(row.user_id),
            delivery_target: DeliveryTarget::new(
                Transport::new(row.delivery_transport)?,
                ExternalId::new(row.delivery_address)?,
            ),
            content: row.text_content,
            source,
            claim_token,
            attempt_number,
        })
    }
}

#[derive(FromRow)]
struct OutboxRow {
    id: String,
    user_id: i64,
    delivery_transport: String,
    delivery_address: String,
    text_content: String,
    source_kind: String,
    reminder_id: Option<String>,
    automation_occurrence_id: Option<String>,
    proactive_run_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliverySource {
    Reminder(Uuid),
    AutomationOccurrence(Uuid),
    ProactiveRun(Uuid),
}

async fn complete_source(
    connection: &mut SqliteConnection,
    claim: &DeliveryClaim,
    completed_at: DateTime<Utc>,
) -> Result<(), DeliveryStoreError> {
    let (result, operation) = match claim.source {
        DeliverySource::Reminder(id) => (
            sqlx::query(
                r#"
                UPDATE reminders
                SET status = 'delivered', delivered_at_unix = ?
                WHERE id = ? AND user_id = ? AND status = 'queued'
                "#,
            )
            .bind(completed_at.timestamp())
            .bind(id.to_string())
            .bind(claim.user_id.as_i64())
            .execute(&mut *connection)
            .await?,
            "complete reminder delivery",
        ),
        DeliverySource::AutomationOccurrence(id) => (
            sqlx::query(
                r#"
                UPDATE automation_occurrences
                SET status = 'delivered', delivered_at_unix = ?
                WHERE id = ? AND user_id = ? AND status = 'queued'
                "#,
            )
            .bind(completed_at.timestamp())
            .bind(id.to_string())
            .bind(claim.user_id.as_i64())
            .execute(&mut *connection)
            .await?,
            "complete automation delivery",
        ),
        DeliverySource::ProactiveRun(id) => (
            sqlx::query(
                r#"
                UPDATE proactive_runs
                SET status = 'delivered', terminal_at_unix = ?
                WHERE id = ? AND user_id = ? AND status = 'queued'
                "#,
            )
            .bind(completed_at.timestamp())
            .bind(id.to_string())
            .bind(claim.user_id.as_i64())
            .execute(&mut *connection)
            .await?,
            "complete proactive delivery",
        ),
    };
    ensure_one(result.rows_affected(), operation)
}

async fn fail_source(
    connection: &mut SqliteConnection,
    claim: &DeliveryClaim,
    failed_at: DateTime<Utc>,
) -> Result<(), DeliveryStoreError> {
    match claim.source {
        DeliverySource::Reminder(id) => {
            let result = sqlx::query(
                r#"
                UPDATE reminders
                SET status = 'failed', failed_at_unix = ?
                WHERE id = ? AND user_id = ? AND status = 'queued'
                "#,
            )
            .bind(failed_at.timestamp())
            .bind(id.to_string())
            .bind(claim.user_id.as_i64())
            .execute(&mut *connection)
            .await?;
            ensure_one(result.rows_affected(), "fail reminder delivery")
        }
        DeliverySource::AutomationOccurrence(id) => {
            let result = sqlx::query(
                r#"
                UPDATE automation_occurrences
                SET status = 'failed', failed_at_unix = ?
                WHERE id = ? AND user_id = ? AND status = 'queued'
                "#,
            )
            .bind(failed_at.timestamp())
            .bind(id.to_string())
            .bind(claim.user_id.as_i64())
            .execute(&mut *connection)
            .await?;
            ensure_one(result.rows_affected(), "fail automation delivery")?;
            reconcile_failed_automations(connection, failed_at).await?;
            let paused: i64 = sqlx::query_scalar(
                r#"
                SELECT EXISTS(
                    SELECT 1 FROM automation_occurrences
                    JOIN automations
                        ON automations.id = automation_occurrences.automation_id
                        AND automations.user_id = automation_occurrences.user_id
                    WHERE automation_occurrences.id = ?
                        AND automation_occurrences.user_id = ?
                        AND automation_occurrences.status = 'failed'
                        AND automations.status = 'paused'
                )
                "#,
            )
            .bind(id.to_string())
            .bind(claim.user_id.as_i64())
            .fetch_one(connection)
            .await?;
            ensure_one(paused as u64, "pause failed automation")
        }
        DeliverySource::ProactiveRun(id) => {
            let result = sqlx::query(
                r#"
                UPDATE proactive_runs
                SET status = 'failed', terminal_at_unix = ?, failure_kind = 'delivery_failed'
                WHERE id = ? AND user_id = ? AND status = 'queued'
                "#,
            )
            .bind(failed_at.timestamp())
            .bind(id.to_string())
            .bind(claim.user_id.as_i64())
            .execute(&mut *connection)
            .await?;
            ensure_one(result.rows_affected(), "fail proactive delivery")
        }
    }
}

async fn fail_dead_sources(
    connection: &mut SqliteConnection,
    failed_at: DateTime<Utc>,
    failure_kind: &str,
) -> Result<(), DeliveryStoreError> {
    sqlx::query(
        r#"
        UPDATE reminders
        SET status = 'failed', failed_at_unix = ?
        WHERE status = 'queued' AND EXISTS (
            SELECT 1 FROM delivery_outbox
            WHERE delivery_outbox.reminder_id = reminders.id
                AND delivery_outbox.user_id = reminders.user_id
                AND delivery_outbox.status = 'dead'
                AND delivery_outbox.failure_kind = ?
                AND delivery_outbox.terminal_at_unix = ?
        )
        "#,
    )
    .bind(failed_at.timestamp())
    .bind(failure_kind)
    .bind(failed_at.timestamp())
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        r#"
        UPDATE automation_occurrences
        SET status = 'failed', failed_at_unix = ?
        WHERE status = 'queued' AND EXISTS (
            SELECT 1 FROM delivery_outbox
            WHERE delivery_outbox.automation_occurrence_id = automation_occurrences.id
                AND delivery_outbox.user_id = automation_occurrences.user_id
                AND delivery_outbox.status = 'dead'
                AND delivery_outbox.failure_kind = ?
                AND delivery_outbox.terminal_at_unix = ?
        )
        "#,
    )
    .bind(failed_at.timestamp())
    .bind(failure_kind)
    .bind(failed_at.timestamp())
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        r#"
        UPDATE proactive_runs
        SET status = 'failed', terminal_at_unix = ?, failure_kind = 'delivery_failed'
        WHERE status = 'queued' AND EXISTS (
            SELECT 1 FROM delivery_outbox
            WHERE delivery_outbox.proactive_run_id = proactive_runs.id
                AND delivery_outbox.user_id = proactive_runs.user_id
                AND delivery_outbox.status = 'dead'
                AND delivery_outbox.failure_kind = ?
                AND delivery_outbox.terminal_at_unix = ?
        )
        "#,
    )
    .bind(failed_at.timestamp())
    .bind(failure_kind)
    .bind(failed_at.timestamp())
    .execute(&mut *connection)
    .await?;
    reconcile_failed_automations(connection, failed_at).await
}

async fn reconcile_failed_automations(
    connection: &mut SqliteConnection,
    failed_at: DateTime<Utc>,
) -> Result<(), DeliveryStoreError> {
    sqlx::query(
        r#"
        UPDATE automations
        SET status = 'paused', next_local_date = NULL, next_run_at_unix = NULL,
            attention_local_date = NULL, attention_reason = NULL,
            revision = revision + 1, updated_at_unix = MAX(updated_at_unix, ?),
            paused_at_unix = ?, cancelled_at_unix = NULL
        WHERE status IN ('active', 'needs_attention') AND EXISTS (
            SELECT 1 FROM automation_occurrences
            JOIN delivery_outbox
                ON delivery_outbox.automation_occurrence_id = automation_occurrences.id
                AND delivery_outbox.user_id = automation_occurrences.user_id
            WHERE automation_occurrences.automation_id = automations.id
                AND automation_occurrences.user_id = automations.user_id
                AND automation_occurrences.status = 'failed'
                AND automation_occurrences.failed_at_unix = ?
                AND delivery_outbox.status = 'dead'
                AND delivery_outbox.terminal_at_unix = ?
        )
        "#,
    )
    .bind(failed_at.timestamp())
    .bind(failed_at.timestamp())
    .bind(failed_at.timestamp())
    .bind(failed_at.timestamp())
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        r#"
        UPDATE delivery_outbox
        SET status = 'cancelled', terminal_at_unix = ?, failure_kind = NULL
        WHERE status = 'pending' AND automation_occurrence_id IN (
            SELECT queued.id
            FROM automation_occurrences AS queued
            JOIN automations
                ON automations.id = queued.automation_id
                AND automations.user_id = queued.user_id
            WHERE queued.status = 'queued' AND automations.status = 'paused'
                AND EXISTS (
                    SELECT 1 FROM automation_occurrences AS failed
                    JOIN delivery_outbox AS failed_outbox
                        ON failed_outbox.automation_occurrence_id = failed.id
                        AND failed_outbox.user_id = failed.user_id
                    WHERE failed.automation_id = queued.automation_id
                        AND failed.user_id = queued.user_id AND failed.status = 'failed'
                        AND failed.failed_at_unix = ? AND failed_outbox.status = 'dead'
                        AND failed_outbox.terminal_at_unix = ?
                )
        )
        "#,
    )
    .bind(failed_at.timestamp())
    .bind(failed_at.timestamp())
    .bind(failed_at.timestamp())
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        r#"
        UPDATE automation_occurrences
        SET status = 'cancelled', cancelled_at_unix = ?
        WHERE status = 'queued' AND EXISTS (
            SELECT 1 FROM automations
            WHERE automations.id = automation_occurrences.automation_id
                AND automations.user_id = automation_occurrences.user_id
                AND automations.status = 'paused'
                AND EXISTS (
                    SELECT 1 FROM automation_occurrences AS failed
                    JOIN delivery_outbox AS failed_outbox
                        ON failed_outbox.automation_occurrence_id = failed.id
                        AND failed_outbox.user_id = failed.user_id
                    WHERE failed.automation_id = automations.id
                        AND failed.user_id = automations.user_id AND failed.status = 'failed'
                        AND failed.failed_at_unix = ? AND failed_outbox.status = 'dead'
                        AND failed_outbox.terminal_at_unix = ?
                )
        )
        "#,
    )
    .bind(failed_at.timestamp())
    .bind(failed_at.timestamp())
    .bind(failed_at.timestamp())
    .execute(connection)
    .await?;
    Ok(())
}

async fn finish_attempt(
    connection: &mut sqlx::SqliteConnection,
    claim: &DeliveryClaim,
    status: &str,
    finished_at: DateTime<Utc>,
    failure: Option<DeliveryFailureKind>,
) -> Result<(), DeliveryStoreError> {
    let attempt = sqlx::query(
        r#"
        UPDATE delivery_attempts
        SET status = ?, finished_at_unix = ?, failure_kind = ?
        WHERE outbox_id = ? AND user_id = ? AND attempt_number = ?
            AND claim_token = ? AND status = 'running'
        "#,
    )
    .bind(status)
    .bind(finished_at.timestamp())
    .bind(failure.map(DeliveryFailureKind::as_str))
    .bind(claim.outbox_id.to_string())
    .bind(claim.user_id.as_i64())
    .bind(i64::from(claim.attempt_number))
    .bind(claim.claim_token.to_string())
    .execute(connection)
    .await?;
    ensure_one(attempt.rows_affected(), "finish delivery attempt")
}

fn ensure_one(rows: u64, operation: &'static str) -> Result<(), DeliveryStoreError> {
    if rows == 1 {
        Ok(())
    } else {
        Err(DeliveryStoreError::TransitionConflict(operation))
    }
}

#[derive(Debug, Error)]
pub(crate) enum DeliveryStoreError {
    #[error("delivery database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("delivery database operation failed")]
    Orm(#[from] sea_orm::DbErr),
    #[error("stored delivery ID is invalid")]
    InvalidId(#[from] uuid::Error),
    #[error("stored delivery target is invalid")]
    InvalidDeliveryTarget(#[from] crate::transport::TransportValueError),
    #[error("stored delivery source kind {0} is invalid")]
    InvalidSourceKind(String),
    #[error("stored delivery attempt number {0} is invalid")]
    InvalidAttemptNumber(i64),
    #[error("delivery state conflict while attempting to {0}")]
    TransitionConflict(&'static str),
}

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use chrono::{TimeDelta, TimeZone, Utc};
    use sqlx::{
        SqlitePool,
        sqlite::{SqliteConnectOptions, SqliteJournalMode},
    };
    use tempfile::TempDir;

    use crate::{
        identity::{IdentityStore, UserId},
        reminder::{NewReminder, ReminderStatus, store::ReminderStore},
        storage::connect_with_options,
        transport::{test_delivery_target, test_principal},
    };

    use super::{DeliverySource, DeliveryStore};
    use crate::delivery::DeliveryFailureKind;

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 1, 12, 0, 0).single().unwrap()
    }

    #[tokio::test]
    async fn queues_due_reminder_once_and_claims_it_once() {
        let (_directory, pool, user_id) = test_database().await;
        let reminder_store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool.clone());
        let reminder = reminder(user_id, "queue-once");
        reminder_store.insert(&reminder).await.unwrap();

        let (left, right) = tokio::join!(
            delivery_store.queue_due_reminder(reminder.due_at),
            delivery_store.queue_due_reminder(reminder.due_at),
        );
        assert_eq!(usize::from(left.unwrap()) + usize::from(right.unwrap()), 1);
        assert_eq!(
            reminder_store
                .find(user_id, reminder.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Queued
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM delivery_outbox")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );

        let claim = delivery_store
            .claim_next(reminder.due_at, reminder.created_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.source, DeliverySource::Reminder(reminder.id));
        assert_eq!(claim.attempt_number, 1);
        assert!(
            delivery_store
                .claim_next(reminder.due_at, reminder.created_at)
                .await
                .unwrap()
                .is_none()
        );
        let debug = format!("{claim:?}");
        assert!(!debug.contains("Call Mom"));
        assert!(!debug.contains("owner-address"));
    }

    #[tokio::test]
    async fn sent_delivery_atomically_completes_attempt_and_reminder() {
        let (_directory, pool, user_id) = test_database().await;
        let reminder_store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool.clone());
        let reminder = reminder(user_id, "send-once");
        reminder_store.insert(&reminder).await.unwrap();
        delivery_store
            .queue_due_reminder(reminder.due_at)
            .await
            .unwrap();
        let claim = delivery_store
            .claim_next(reminder.due_at, reminder.created_at)
            .await
            .unwrap()
            .unwrap();
        let sent_at = reminder.due_at + TimeDelta::seconds(1);

        delivery_store.mark_sent(&claim, sent_at).await.unwrap();

        let reminder = reminder_store
            .find(user_id, reminder.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reminder.status, ReminderStatus::Delivered);
        assert_eq!(reminder.delivered_at, Some(sent_at));
        let state: (String, String) = sqlx::query_as(
            r#"
            SELECT delivery_outbox.status, delivery_attempts.status
            FROM delivery_outbox
            JOIN delivery_attempts ON delivery_attempts.outbox_id = delivery_outbox.id
            "#,
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, ("sent".to_owned(), "succeeded".to_owned()));
    }

    #[tokio::test]
    async fn preserves_retry_history_recovers_stale_claims_and_fails_terminally() {
        let (_directory, pool, user_id) = test_database().await;
        let reminder_store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool.clone());
        let reminder = reminder(user_id, "retry-history");
        reminder_store.insert(&reminder).await.unwrap();
        delivery_store
            .queue_due_reminder(reminder.due_at)
            .await
            .unwrap();
        let first = delivery_store
            .claim_next(reminder.due_at, reminder.created_at)
            .await
            .unwrap()
            .unwrap();
        let retry_at = reminder.due_at + TimeDelta::seconds(30);
        delivery_store
            .mark_failed(
                &first,
                reminder.due_at,
                DeliveryFailureKind::Network,
                Some(retry_at),
            )
            .await
            .unwrap();
        assert!(
            delivery_store
                .claim_next(retry_at - TimeDelta::seconds(1), reminder.created_at)
                .await
                .unwrap()
                .is_none()
        );
        let second = delivery_store
            .claim_next(retry_at, reminder.created_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.attempt_number, 2);

        let recovered_at = retry_at + TimeDelta::minutes(6);
        let third = delivery_store
            .claim_next(recovered_at, retry_at + TimeDelta::minutes(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(third.attempt_number, 3);
        delivery_store
            .mark_failed(
                &third,
                recovered_at,
                DeliveryFailureKind::AddressChanged,
                None,
            )
            .await
            .unwrap();

        let attempts = sqlx::query_as::<_, (i64, String, Option<String>)>(
            "SELECT attempt_number, status, failure_kind FROM delivery_attempts ORDER BY attempt_number",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(attempts.len(), 3);
        assert_eq!(attempts[0].1, "retryable_failed");
        assert_eq!(attempts[1].1, "interrupted");
        assert_eq!(attempts[2].1, "terminal_failed");
        assert_eq!(attempts[2].2.as_deref(), Some("address_changed"));
        let reminder = reminder_store
            .find(user_id, reminder.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reminder.status, ReminderStatus::Failed);
        assert_eq!(reminder.failed_at, Some(recovered_at));
    }

    #[tokio::test]
    async fn expires_the_final_stale_claim_without_exceeding_the_attempt_limit() {
        let (_directory, pool, user_id) = test_database().await;
        let reminder_store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool.clone());
        let reminder = reminder(user_id, "stale-attempt-limit");
        reminder_store.insert(&reminder).await.unwrap();
        delivery_store
            .queue_due_reminder(reminder.due_at)
            .await
            .unwrap();
        let mut claimed_at = reminder.due_at;
        let first_claim = delivery_store
            .claim_next(claimed_at, reminder.created_at)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first_claim.attempt_number, 1);

        for expected_attempt in 2..=crate::delivery::MAX_DELIVERY_ATTEMPTS {
            claimed_at += TimeDelta::minutes(6);
            let claim = delivery_store
                .claim_next(claimed_at, claimed_at - TimeDelta::minutes(5))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(claim.attempt_number, expected_attempt);
        }
        let exhausted_at = claimed_at + TimeDelta::minutes(6);
        assert!(
            delivery_store
                .claim_next(exhausted_at, exhausted_at - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );

        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM delivery_attempts")
                .fetch_one(&pool)
                .await
                .unwrap(),
            i64::from(crate::delivery::MAX_DELIVERY_ATTEMPTS)
        );
        let outbox: (String, Option<String>) =
            sqlx::query_as("SELECT status, failure_kind FROM delivery_outbox")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            outbox,
            ("dead".to_owned(), Some("claim_expired".to_owned()))
        );
        let stored = reminder_store
            .find(user_id, reminder.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.status, ReminderStatus::Failed);
        assert_eq!(stored.failed_at, Some(exhausted_at));
    }

    #[tokio::test]
    async fn dead_letters_an_exhausted_outbox_reactivated_after_interruption() {
        let (_directory, pool, user_id) = test_database().await;
        let reminder_store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool.clone());
        let reminder = reminder(user_id, "reactivated-attempt-limit");
        reminder_store.insert(&reminder).await.unwrap();
        delivery_store
            .queue_due_reminder(reminder.due_at)
            .await
            .unwrap();
        let mut claimed_at = reminder.due_at;
        delivery_store
            .claim_next(claimed_at, reminder.created_at)
            .await
            .unwrap()
            .unwrap();
        for _ in 2..=crate::delivery::MAX_DELIVERY_ATTEMPTS {
            claimed_at += TimeDelta::minutes(6);
            delivery_store
                .claim_next(claimed_at, claimed_at - TimeDelta::minutes(5))
                .await
                .unwrap()
                .unwrap();
        }

        let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query(
            r#"
            UPDATE delivery_outbox
            SET status = 'cancelled', claim_token = NULL, claimed_at_unix = NULL,
                terminal_at_unix = ?, failure_kind = NULL
            WHERE user_id = ? AND status = 'sending'
            "#,
        )
        .bind(claimed_at.timestamp())
        .bind(user_id.as_i64())
        .execute(&mut *transaction)
        .await
        .unwrap();
        sqlx::query(
            r#"
            UPDATE delivery_attempts
            SET status = 'interrupted', finished_at_unix = ?, failure_kind = 'account_disabled'
            WHERE user_id = ? AND status = 'running'
            "#,
        )
        .bind(claimed_at.timestamp())
        .bind(user_id.as_i64())
        .execute(&mut *transaction)
        .await
        .unwrap();
        sqlx::query("UPDATE reminders SET status = 'pending' WHERE id = ? AND user_id = ?")
            .bind(reminder.id.to_string())
            .bind(user_id.as_i64())
            .execute(&mut *transaction)
            .await
            .unwrap();
        transaction.commit().await.unwrap();

        let reactivated_at = claimed_at + TimeDelta::minutes(1);
        assert!(
            delivery_store
                .queue_due_reminder(reactivated_at)
                .await
                .unwrap()
        );
        assert!(
            delivery_store
                .claim_next(reactivated_at, claimed_at)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM delivery_attempts")
                .fetch_one(&pool)
                .await
                .unwrap(),
            i64::from(crate::delivery::MAX_DELIVERY_ATTEMPTS)
        );
        let outbox: (String, Option<String>) =
            sqlx::query_as("SELECT status, failure_kind FROM delivery_outbox")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            outbox,
            ("dead".to_owned(), Some("attempt_limit".to_owned()))
        );
        assert_eq!(
            reminder_store
                .find(user_id, reminder.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            ReminderStatus::Failed
        );
    }

    #[tokio::test]
    async fn excludes_disabled_users_and_rejects_cross_owner_sources() {
        let (_directory, pool, user_id) = test_database().await;
        let other = insert_user(&pool, "disabled").await;
        let reminder_store = ReminderStore::new(pool.clone());
        let delivery_store = DeliveryStore::new(pool.clone());
        let owner_reminder = reminder(user_id, "owner");
        let disabled_reminder = reminder(other, "disabled");
        reminder_store.insert(&owner_reminder).await.unwrap();
        reminder_store.insert(&disabled_reminder).await.unwrap();

        assert!(
            delivery_store
                .queue_due_reminder(owner_reminder.due_at)
                .await
                .unwrap()
        );
        assert!(
            !delivery_store
                .queue_due_reminder(disabled_reminder.due_at)
                .await
                .unwrap()
        );
        let result = sqlx::query(
            r#"
            INSERT INTO delivery_outbox (
                id, user_id, delivery_transport, delivery_address, payload_kind, text_content,
                source_kind, reminder_id, automation_occurrence_id, purpose, status,
                available_at_unix, created_at_unix
            ) VALUES (?, ?, 'test', 'other', 'text', 'forged', 'reminder', ?, NULL,
                'notification', 'pending', ?, ?)
            "#,
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(other.as_i64())
        .bind(owner_reminder.id.to_string())
        .bind(owner_reminder.due_at.timestamp())
        .bind(owner_reminder.due_at.timestamp())
        .execute(&pool)
        .await;
        assert!(result.is_err());
    }

    fn reminder(user_id: UserId, key: &str) -> NewReminder {
        let now = timestamp();
        NewReminder::new(
            user_id,
            test_delivery_target("owner-address"),
            "Call Mom",
            now + TimeDelta::hours(1),
            now,
            key,
        )
        .unwrap()
    }

    async fn test_database() -> (TempDir, SqlitePool, UserId) {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(StdDuration::from_secs(5));
        let pool = connect_with_options(options).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("owner"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        (directory, pool, user.id)
    }

    async fn insert_user(pool: &SqlitePool, status: &str) -> UserId {
        let result = sqlx::query(
            "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('member', ?, 1, 1)",
        )
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
        UserId::from_i64(result.last_insert_rowid())
    }
}
