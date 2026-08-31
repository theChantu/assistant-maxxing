use chrono::{DateTime, NaiveDate, NaiveTime, Offset, Utc};
use chrono_tz::Tz;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqliteConnection, SqlitePool};
use uuid::Uuid;

use crate::{
    identity::UserId,
    transport::{DeliveryTarget, ExternalId, Transport},
};

use super::{
    AttentionReason, Automation, AutomationError, AutomationId, AutomationListFilter,
    AutomationMutationOutcome, AutomationStatus, CreateAutomationRequest, MAX_ACTIVE_AUTOMATIONS,
    MAX_LIST_LIMIT, RecurrenceKind, RecurrenceRule, ResumeResolution,
    recurrence::{
        LocalResolution, NextSchedule, ResolvedOccurrence, advance_due, first_after, resolve,
        schedule_after_date,
    },
    validate_content, validate_idempotency_key,
};

const AUTOMATION_SELECT: &str = r#"
    SELECT id, user_id, revision, content, delivery_transport, delivery_address, timezone,
        recurrence_kind, local_time, weekdays_mask, status, next_local_date, next_run_at_unix,
        attention_local_date, attention_reason, created_at_unix, updated_at_unix
    FROM automations
"#;

#[derive(Clone, Debug)]
pub(crate) struct AutomationStore {
    pool: SqlitePool,
}

impl AutomationStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn create(
        &self,
        user_id: UserId,
        request: &CreateAutomationRequest,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        validate_idempotency_key(idempotency_key)?;
        let content = validate_content(&request.content)?;
        validate_rule(request.recurrence)?;
        let key_hash = hash(idempotency_key.as_bytes());
        let payload_hash = create_payload_hash(request);
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        if let Some(outcome) = replay_receipt(
            &mut transaction,
            user_id,
            &key_hash,
            &payload_hash,
            "create",
        )
        .await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        require_owned_target(&mut transaction, user_id, &request.delivery_target).await?;
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM automations WHERE user_id = ? AND status != 'cancelled'",
        )
        .bind(user_id.as_i64())
        .fetch_one(&mut *transaction)
        .await?;
        if active >= MAX_ACTIVE_AUTOMATIONS {
            return Err(AutomationError::ActiveLimit);
        }
        let first = first_after(request.recurrence, request.timezone, now)?;
        let id = AutomationId::new();
        let id_value = id.to_string();
        sqlx::query(
            r#"
            INSERT INTO automations (
                id, user_id, revision, content, delivery_transport, delivery_address, timezone,
                recurrence_kind, local_time, weekdays_mask, status, next_local_date,
                next_run_at_unix, attention_local_date, attention_reason, created_at_unix,
                updated_at_unix, paused_at_unix, cancelled_at_unix
            ) VALUES (?, ?, 1, ?, ?, ?, ?, ?, ?, ?, 'active', ?, ?, NULL, NULL, ?, ?, NULL, NULL)
            "#,
        )
        .bind(&id_value)
        .bind(user_id.as_i64())
        .bind(content)
        .bind(request.delivery_target.transport.as_str())
        .bind(request.delivery_target.address.as_str())
        .bind(request.timezone.name())
        .bind(request.recurrence.kind.as_str())
        .bind(request.recurrence.local_time.format("%H:%M:%S").to_string())
        .bind(i64::from(request.recurrence.weekdays_mask))
        .bind(first.local_date.format("%Y-%m-%d").to_string())
        .bind(first.instant.timestamp())
        .bind(now.timestamp())
        .bind(now.timestamp())
        .execute(&mut *transaction)
        .await?;
        let automation = fetch_automation(&mut transaction, user_id, &id_value)
            .await?
            .ok_or(AutomationError::InvalidStoredValue("inserted automation"))?;
        insert_receipt(
            &mut transaction,
            user_id,
            NewReceipt {
                key_hash: &key_hash,
                payload_hash: &payload_hash,
                action: "create",
                automation_id: &id_value,
                resulting_revision: automation.revision,
                now,
            },
        )
        .await?;
        transaction.commit().await?;
        Ok(AutomationMutationOutcome::Applied(automation))
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        filter: AutomationListFilter,
        limit: u32,
    ) -> Result<Vec<Automation>, AutomationError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(AutomationError::InvalidListLimit);
        }
        require_active_user_pool(&self.pool, user_id).await?;
        let query = format!(
            "{AUTOMATION_SELECT} WHERE user_id = ? AND (? = 1 OR status != 'cancelled') \
             ORDER BY CASE WHEN next_run_at_unix IS NULL THEN 1 ELSE 0 END, next_run_at_unix, \
             updated_at_unix DESC, id LIMIT ?"
        );
        let rows = sqlx::query_as::<_, AutomationRow>(sqlx::AssertSqlSafe(query))
            .bind(user_id.as_i64())
            .bind(i64::from(matches!(filter, AutomationListFilter::All)))
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter().map(Automation::try_from).collect()
    }

    pub(crate) async fn show(
        &self,
        user_id: UserId,
        id: AutomationId,
    ) -> Result<Automation, AutomationError> {
        require_active_user_pool(&self.pool, user_id).await?;
        fetch_automation_pool(&self.pool, user_id, &id.to_string())
            .await?
            .ok_or(AutomationError::NotFound)
    }

    pub(crate) async fn pause(
        &self,
        user_id: UserId,
        id: AutomationId,
        expected_revision: Option<u64>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        self.transition(
            user_id,
            id,
            expected_revision,
            Transition::Pause,
            idempotency_key,
            now,
        )
        .await
    }

    pub(crate) async fn resume(
        &self,
        user_id: UserId,
        id: AutomationId,
        expected_revision: Option<u64>,
        resolution: Option<ResumeResolution>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        self.transition(
            user_id,
            id,
            expected_revision,
            Transition::Resume(resolution),
            idempotency_key,
            now,
        )
        .await
    }

    pub(crate) async fn cancel(
        &self,
        user_id: UserId,
        id: AutomationId,
        expected_revision: Option<u64>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        self.transition(
            user_id,
            id,
            expected_revision,
            Transition::Cancel,
            idempotency_key,
            now,
        )
        .await
    }

    async fn transition(
        &self,
        user_id: UserId,
        id: AutomationId,
        expected_revision: Option<u64>,
        transition: Transition,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        validate_idempotency_key(idempotency_key)?;
        let action = transition.action();
        let key_hash = hash(idempotency_key.as_bytes());
        let payload_hash = transition_payload_hash(id, expected_revision, transition);
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&mut transaction, user_id, &key_hash, &payload_hash, action).await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let id_value = id.to_string();
        let existing = fetch_automation(&mut transaction, user_id, &id_value)
            .await?
            .ok_or(AutomationError::NotFound)?;
        require_revision(&existing, expected_revision)?;
        if matches!(transition, Transition::Pause | Transition::Cancel) {
            cancel_queued_occurrence(&mut transaction, user_id, &id_value, now).await?;
        }
        let next = transition_state(&existing, transition, now)?;
        let result = sqlx::query(
            r#"
            UPDATE automations
            SET status = ?, next_local_date = ?, next_run_at_unix = ?,
                attention_local_date = ?, attention_reason = ?, revision = revision + 1,
                updated_at_unix = MAX(updated_at_unix, ?), paused_at_unix = ?, cancelled_at_unix = ?
            WHERE id = ? AND user_id = ? AND revision = ?
            "#,
        )
        .bind(next.status.as_str())
        .bind(next.next_local_date.map(format_date))
        .bind(next.next_run_at.map(|value| value.timestamp()))
        .bind(next.attention_local_date.map(format_date))
        .bind(next.attention_reason.map(AttentionReason::as_str))
        .bind(now.timestamp())
        .bind((next.status == AutomationStatus::Paused).then_some(now.timestamp()))
        .bind((next.status == AutomationStatus::Cancelled).then_some(now.timestamp()))
        .bind(&id_value)
        .bind(user_id.as_i64())
        .bind(revision_i64(existing.revision)?)
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() != 1 {
            return Err(AutomationError::InvalidTransition);
        }
        let automation = fetch_automation(&mut transaction, user_id, &id_value)
            .await?
            .ok_or(AutomationError::InvalidStoredValue(
                "transitioned automation",
            ))?;
        insert_receipt(
            &mut transaction,
            user_id,
            NewReceipt {
                key_hash: &key_hash,
                payload_hash: &payload_hash,
                action,
                automation_id: &id_value,
                resulting_revision: automation.revision,
                now,
            },
        )
        .await?;
        transaction.commit().await?;
        Ok(AutomationMutationOutcome::Applied(automation))
    }

    pub(crate) async fn queue_due(&self, now: DateTime<Utc>) -> Result<bool, AutomationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query_as::<_, AutomationRow>(
            r#"
            SELECT automations.id, automations.user_id, automations.revision,
                automations.content, automations.delivery_transport,
                automations.delivery_address, automations.timezone,
                automations.recurrence_kind, automations.local_time,
                automations.weekdays_mask, automations.status,
                automations.next_local_date, automations.next_run_at_unix,
                automations.attention_local_date, automations.attention_reason,
                automations.created_at_unix, automations.updated_at_unix
            FROM automations
            JOIN users ON users.id = automations.user_id
            WHERE automations.status = 'active' AND automations.next_run_at_unix <= ?
                AND users.status = 'active'
            ORDER BY automations.next_run_at_unix, automations.created_at_unix, automations.id
            LIMIT 1
            "#,
        )
        .bind(now.timestamp())
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(row) = row else {
            transaction.commit().await?;
            return Ok(false);
        };
        let automation = Automation::try_from(row)?;
        let current = ResolvedOccurrence {
            local_date: automation
                .next_local_date
                .ok_or(AutomationError::InvalidStoredValue("next local date"))?,
            instant: automation
                .next_run_at
                .ok_or(AutomationError::InvalidStoredValue("next run"))?,
            utc_offset_seconds: automation
                .next_run_at
                .expect("validated next run")
                .with_timezone(&automation.timezone)
                .offset()
                .fix()
                .local_minus_utc(),
        };
        let advanced = advance_due(automation.recurrence, automation.timezone, current, now)?;
        let occurrence_id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO automation_occurrences (
                id, user_id, automation_id, scheduled_for_unix, scheduled_local_date,
                utc_offset_seconds, coalesced_missed_count, status, created_at_unix,
                delivered_at_unix, failed_at_unix, cancelled_at_unix
            ) VALUES (?, ?, ?, ?, ?, ?, ?, 'queued', ?, NULL, NULL, NULL)
            "#,
        )
        .bind(&occurrence_id)
        .bind(automation.user_id.as_i64())
        .bind(automation.id.to_string())
        .bind(advanced.occurrence.instant.timestamp())
        .bind(format_date(advanced.occurrence.local_date))
        .bind(advanced.occurrence.utc_offset_seconds)
        .bind(i64::from(advanced.coalesced_missed_count))
        .bind(now.timestamp())
        .execute(&mut *transaction)
        .await?;
        let next = TransitionState::from(advanced.next);
        sqlx::query(
            r#"
            UPDATE automations
            SET status = ?, next_local_date = ?, next_run_at_unix = ?,
                attention_local_date = ?, attention_reason = ?, revision = revision + 1,
                updated_at_unix = MAX(updated_at_unix, ?)
            WHERE id = ? AND user_id = ? AND status = 'active'
                AND next_run_at_unix = ?
            "#,
        )
        .bind(next.status.as_str())
        .bind(next.next_local_date.map(format_date))
        .bind(next.next_run_at.map(|value| value.timestamp()))
        .bind(next.attention_local_date.map(format_date))
        .bind(next.attention_reason.map(AttentionReason::as_str))
        .bind(now.timestamp())
        .bind(automation.id.to_string())
        .bind(automation.user_id.as_i64())
        .bind(current.instant.timestamp())
        .execute(&mut *transaction)
        .await?;
        let text = format!(
            "Recurring notification\nScheduled: {} {} ({})\n\n{}",
            advanced.occurrence.local_date,
            automation.recurrence.local_time.format("%H:%M:%S"),
            automation.timezone.name(),
            automation.content
        );
        sqlx::query(
            r#"
            INSERT INTO delivery_outbox (
                id, user_id, delivery_transport, delivery_address, payload_kind, text_content,
                source_kind, reminder_id, automation_occurrence_id, purpose, status,
                available_at_unix, claim_token, claimed_at_unix, created_at_unix,
                sent_at_unix, terminal_at_unix, failure_kind
            ) VALUES (?, ?, ?, ?, 'text', ?, 'automation_occurrence', NULL, ?,
                'notification', 'pending', ?, NULL, NULL, ?, NULL, NULL, NULL)
            "#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(automation.user_id.as_i64())
        .bind(automation.delivery_target.transport.as_str())
        .bind(automation.delivery_target.address.as_str())
        .bind(text)
        .bind(occurrence_id)
        .bind(now.timestamp())
        .bind(now.timestamp())
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(true)
    }
}

#[derive(Clone, Copy)]
enum Transition {
    Pause,
    Resume(Option<ResumeResolution>),
    Cancel,
}

impl Transition {
    const fn action(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume(_) => "resume",
            Self::Cancel => "cancel",
        }
    }
}

struct TransitionState {
    status: AutomationStatus,
    next_local_date: Option<NaiveDate>,
    next_run_at: Option<DateTime<Utc>>,
    attention_local_date: Option<NaiveDate>,
    attention_reason: Option<AttentionReason>,
}

impl From<NextSchedule> for TransitionState {
    fn from(next: NextSchedule) -> Self {
        match next {
            NextSchedule::Active(occurrence) => active_state(occurrence),
            NextSchedule::NeedsAttention { local_date, reason } => Self {
                status: AutomationStatus::NeedsAttention,
                next_local_date: None,
                next_run_at: None,
                attention_local_date: Some(local_date),
                attention_reason: Some(reason),
            },
        }
    }
}

fn transition_state(
    automation: &Automation,
    transition: Transition,
    now: DateTime<Utc>,
) -> Result<TransitionState, AutomationError> {
    match transition {
        Transition::Pause
            if matches!(
                automation.status,
                AutomationStatus::Active | AutomationStatus::NeedsAttention
            ) =>
        {
            Ok(terminal_state(AutomationStatus::Paused))
        }
        Transition::Cancel if automation.status != AutomationStatus::Cancelled => {
            Ok(terminal_state(AutomationStatus::Cancelled))
        }
        Transition::Resume(resolution) if automation.status == AutomationStatus::Paused => {
            if resolution.is_some() {
                return Err(AutomationError::InvalidResolution);
            }
            let next = first_after(automation.recurrence, automation.timezone, now)?;
            Ok(active_state(next))
        }
        Transition::Resume(resolution) if automation.status == AutomationStatus::NeedsAttention => {
            resolve_attention(automation, resolution)
        }
        _ => Err(AutomationError::InvalidTransition),
    }
}

fn resolve_attention(
    automation: &Automation,
    resolution: Option<ResumeResolution>,
) -> Result<TransitionState, AutomationError> {
    let date = automation
        .attention_local_date
        .ok_or(AutomationError::InvalidStoredValue("attention local date"))?;
    let reason = automation
        .attention_reason
        .ok_or(AutomationError::InvalidStoredValue("attention reason"))?;
    let resolution = resolution.ok_or(AutomationError::InvalidResolution)?;
    match (
        reason,
        resolution,
        resolve(automation.recurrence, automation.timezone, date),
    ) {
        (
            AttentionReason::Ambiguous,
            ResumeResolution::Earlier,
            LocalResolution::Ambiguous(first, _),
        ) => Ok(active_state(first)),
        (
            AttentionReason::Ambiguous,
            ResumeResolution::Later,
            LocalResolution::Ambiguous(_, second),
        ) => Ok(active_state(second)),
        (AttentionReason::Ambiguous | AttentionReason::Nonexistent, ResumeResolution::Skip, _) => {
            Ok(schedule_after_date(automation.recurrence, automation.timezone, date)?.into())
        }
        _ => Err(AutomationError::InvalidResolution),
    }
}

fn active_state(occurrence: ResolvedOccurrence) -> TransitionState {
    TransitionState {
        status: AutomationStatus::Active,
        next_local_date: Some(occurrence.local_date),
        next_run_at: Some(occurrence.instant),
        attention_local_date: None,
        attention_reason: None,
    }
}

fn terminal_state(status: AutomationStatus) -> TransitionState {
    TransitionState {
        status,
        next_local_date: None,
        next_run_at: None,
        attention_local_date: None,
        attention_reason: None,
    }
}

async fn cancel_queued_occurrence(
    connection: &mut SqliteConnection,
    user_id: UserId,
    automation_id: &str,
    now: DateTime<Utc>,
) -> Result<(), AutomationError> {
    let sending: i64 = sqlx::query_scalar(
        r#"
        SELECT EXISTS(
            SELECT 1 FROM delivery_outbox
            JOIN automation_occurrences
                ON automation_occurrences.id = delivery_outbox.automation_occurrence_id
                AND automation_occurrences.user_id = delivery_outbox.user_id
            WHERE automation_occurrences.automation_id = ?
                AND automation_occurrences.user_id = ? AND delivery_outbox.status = 'sending'
        )
        "#,
    )
    .bind(automation_id)
    .bind(user_id.as_i64())
    .fetch_one(&mut *connection)
    .await?;
    if sending != 0 {
        return Err(AutomationError::DeliveryBusy);
    }
    sqlx::query(
        r#"
        UPDATE delivery_outbox
        SET status = 'cancelled', terminal_at_unix = ?, failure_kind = NULL
        WHERE status = 'pending' AND user_id = ? AND automation_occurrence_id IN (
            SELECT id FROM automation_occurrences WHERE automation_id = ? AND user_id = ?
                AND status = 'queued'
        )
        "#,
    )
    .bind(now.timestamp())
    .bind(user_id.as_i64())
    .bind(automation_id)
    .bind(user_id.as_i64())
    .execute(&mut *connection)
    .await?;
    sqlx::query(
        r#"
        UPDATE automation_occurrences
        SET status = 'cancelled', cancelled_at_unix = ?
        WHERE automation_id = ? AND user_id = ? AND status = 'queued'
        "#,
    )
    .bind(now.timestamp())
    .bind(automation_id)
    .bind(user_id.as_i64())
    .execute(connection)
    .await?;
    Ok(())
}

#[derive(FromRow)]
struct AutomationRow {
    id: String,
    user_id: i64,
    revision: i64,
    content: String,
    delivery_transport: String,
    delivery_address: String,
    timezone: String,
    recurrence_kind: String,
    local_time: String,
    weekdays_mask: i64,
    status: String,
    next_local_date: Option<String>,
    next_run_at_unix: Option<i64>,
    attention_local_date: Option<String>,
    attention_reason: Option<String>,
    created_at_unix: i64,
    updated_at_unix: i64,
}

impl TryFrom<AutomationRow> for Automation {
    type Error = AutomationError;

    fn try_from(row: AutomationRow) -> Result<Self, Self::Error> {
        let kind = RecurrenceKind::try_from(row.recurrence_kind.as_str())?;
        let weekdays_mask = u8::try_from(row.weekdays_mask)
            .map_err(|_| AutomationError::InvalidStoredValue("weekdays mask"))?;
        let local_time = NaiveTime::parse_from_str(&row.local_time, "%H:%M:%S")
            .map_err(|_| AutomationError::InvalidStoredValue("local time"))?;
        let recurrence = match kind {
            RecurrenceKind::Daily if weekdays_mask == 0b111_1111 => {
                RecurrenceRule::daily(local_time)
            }
            RecurrenceKind::Weekly => RecurrenceRule::weekly(local_time, weekdays_mask)?,
            RecurrenceKind::Daily => {
                return Err(AutomationError::InvalidStoredValue("daily weekdays mask"));
            }
        };
        Ok(Self {
            id: row.id.parse()?,
            user_id: UserId::from_i64(row.user_id),
            revision: row
                .revision
                .try_into()
                .map_err(|_| AutomationError::InvalidStoredValue("revision"))?,
            content: row.content,
            delivery_target: DeliveryTarget::new(
                Transport::new(row.delivery_transport)?,
                ExternalId::new(row.delivery_address)?,
            ),
            timezone: row
                .timezone
                .parse::<Tz>()
                .map_err(|_| AutomationError::InvalidStoredValue("timezone"))?,
            recurrence,
            status: AutomationStatus::try_from(row.status.as_str())?,
            next_local_date: row.next_local_date.map(parse_date).transpose()?,
            next_run_at: row.next_run_at_unix.map(timestamp).transpose()?,
            attention_local_date: row.attention_local_date.map(parse_date).transpose()?,
            attention_reason: row
                .attention_reason
                .as_deref()
                .map(AttentionReason::try_from)
                .transpose()?,
            created_at: timestamp(row.created_at_unix)?,
            updated_at: timestamp(row.updated_at_unix)?,
        })
    }
}

#[derive(FromRow)]
struct ReceiptRow {
    payload_sha256: String,
    action: String,
    automation_id: String,
    resulting_revision: i64,
}

struct NewReceipt<'a> {
    key_hash: &'a str,
    payload_hash: &'a str,
    action: &'a str,
    automation_id: &'a str,
    resulting_revision: u64,
    now: DateTime<Utc>,
}

async fn replay_receipt(
    connection: &mut SqliteConnection,
    user_id: UserId,
    key_hash: &str,
    payload_hash: &str,
    action: &str,
) -> Result<Option<AutomationMutationOutcome>, AutomationError> {
    let receipt = sqlx::query_as::<_, ReceiptRow>(
        r#"
        SELECT payload_sha256, action, automation_id, resulting_revision
        FROM automation_mutation_receipts
        WHERE user_id = ? AND idempotency_key_sha256 = ?
        "#,
    )
    .bind(user_id.as_i64())
    .bind(key_hash)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(receipt) = receipt else {
        return Ok(None);
    };
    if receipt.payload_sha256 != payload_hash || receipt.action != action {
        return Ok(Some(AutomationMutationOutcome::IdempotencyConflict));
    }
    let resulting_revision = u64::try_from(receipt.resulting_revision)
        .map_err(|_| AutomationError::InvalidStoredValue("receipt revision"))?;
    let automation = fetch_automation(connection, user_id, &receipt.automation_id)
        .await?
        .ok_or(AutomationError::InvalidStoredValue("automation receipt"))?;
    match automation.revision.cmp(&resulting_revision) {
        std::cmp::Ordering::Equal => Ok(Some(AutomationMutationOutcome::Replayed(automation))),
        std::cmp::Ordering::Greater => Ok(Some(AutomationMutationOutcome::PreviouslyHandled(
            receipt.automation_id.parse()?,
        ))),
        std::cmp::Ordering::Less => Err(AutomationError::InvalidStoredValue("receipt revision")),
    }
}

async fn insert_receipt(
    connection: &mut SqliteConnection,
    user_id: UserId,
    receipt: NewReceipt<'_>,
) -> Result<(), AutomationError> {
    sqlx::query(
        r#"
        INSERT INTO automation_mutation_receipts (
            user_id, idempotency_key_sha256, payload_sha256, action, automation_id,
            resulting_revision, handled_at_unix
        ) VALUES (?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(user_id.as_i64())
    .bind(receipt.key_hash)
    .bind(receipt.payload_hash)
    .bind(receipt.action)
    .bind(receipt.automation_id)
    .bind(revision_i64(receipt.resulting_revision)?)
    .bind(receipt.now.timestamp())
    .execute(connection)
    .await?;
    Ok(())
}

async fn fetch_automation(
    connection: &mut SqliteConnection,
    user_id: UserId,
    id: &str,
) -> Result<Option<Automation>, AutomationError> {
    let query = format!("{AUTOMATION_SELECT} WHERE id = ? AND user_id = ?");
    sqlx::query_as::<_, AutomationRow>(sqlx::AssertSqlSafe(query))
        .bind(id)
        .bind(user_id.as_i64())
        .fetch_optional(connection)
        .await?
        .map(Automation::try_from)
        .transpose()
}

async fn fetch_automation_pool(
    pool: &SqlitePool,
    user_id: UserId,
    id: &str,
) -> Result<Option<Automation>, AutomationError> {
    let query = format!("{AUTOMATION_SELECT} WHERE id = ? AND user_id = ?");
    sqlx::query_as::<_, AutomationRow>(sqlx::AssertSqlSafe(query))
        .bind(id)
        .bind(user_id.as_i64())
        .fetch_optional(pool)
        .await?
        .map(Automation::try_from)
        .transpose()
}

async fn require_active_user(
    connection: &mut SqliteConnection,
    user_id: UserId,
) -> Result<(), AutomationError> {
    let active: i64 =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id = ? AND status = 'active')")
            .bind(user_id.as_i64())
            .fetch_one(connection)
            .await?;
    if active == 0 {
        Err(AutomationError::Forbidden)
    } else {
        Ok(())
    }
}

async fn require_active_user_pool(
    pool: &SqlitePool,
    user_id: UserId,
) -> Result<(), AutomationError> {
    let active: i64 =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id = ? AND status = 'active')")
            .bind(user_id.as_i64())
            .fetch_one(pool)
            .await?;
    if active == 0 {
        Err(AutomationError::Forbidden)
    } else {
        Ok(())
    }
}

async fn require_owned_target(
    connection: &mut SqliteConnection,
    user_id: UserId,
    target: &DeliveryTarget,
) -> Result<(), AutomationError> {
    let owned: i64 = sqlx::query_scalar(
        r#"
        SELECT EXISTS(
            SELECT 1 FROM user_identities
            WHERE user_id = ? AND transport = ? AND external_id = ?
        )
        "#,
    )
    .bind(user_id.as_i64())
    .bind(target.transport.as_str())
    .bind(target.address.as_str())
    .fetch_one(connection)
    .await?;
    if owned == 0 {
        Err(AutomationError::Forbidden)
    } else {
        Ok(())
    }
}

fn require_revision(automation: &Automation, expected: Option<u64>) -> Result<(), AutomationError> {
    if let Some(expected) = expected
        && automation.revision != expected
    {
        return Err(AutomationError::StaleRevision {
            expected,
            actual: automation.revision,
        });
    }
    Ok(())
}

fn validate_rule(rule: RecurrenceRule) -> Result<(), AutomationError> {
    match rule.kind {
        RecurrenceKind::Daily if rule.weekdays_mask == 0b111_1111 => Ok(()),
        RecurrenceKind::Weekly if rule.weekdays_mask > 0 && rule.weekdays_mask <= 0b111_1111 => {
            Ok(())
        }
        _ => Err(AutomationError::InvalidRecurrence),
    }
}

fn create_payload_hash(request: &CreateAutomationRequest) -> String {
    let mut hasher = PayloadHasher::new("create");
    hasher.field(request.content.as_bytes());
    hasher.field(request.delivery_target.transport.as_str().as_bytes());
    hasher.field(request.delivery_target.address.as_str().as_bytes());
    hasher.field(request.timezone.name().as_bytes());
    hasher.field(request.recurrence.kind.as_str().as_bytes());
    hasher.field(
        request
            .recurrence
            .local_time
            .format("%H:%M:%S")
            .to_string()
            .as_bytes(),
    );
    hasher.field(&[request.recurrence.weekdays_mask]);
    hasher.finish()
}

fn transition_payload_hash(
    id: AutomationId,
    expected_revision: Option<u64>,
    transition: Transition,
) -> String {
    let mut hasher = PayloadHasher::new(transition.action());
    hasher.field(id.to_string().as_bytes());
    hasher.field(&expected_revision.unwrap_or_default().to_be_bytes());
    if let Transition::Resume(resolution) = transition {
        hasher.field(
            resolution
                .map(ResumeResolution::as_str)
                .unwrap_or("none")
                .as_bytes(),
        );
    }
    hasher.finish()
}

struct PayloadHasher(Sha256);

impl PayloadHasher {
    fn new(action: &str) -> Self {
        let mut value = Self(Sha256::new());
        value.field(action.as_bytes());
        value
    }

    fn field(&mut self, value: &[u8]) {
        self.0.update((value.len() as u64).to_be_bytes());
        self.0.update(value);
    }

    fn finish(self) -> String {
        format!("{:x}", self.0.finalize())
    }
}

fn hash(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

fn format_date(value: NaiveDate) -> String {
    value.format("%Y-%m-%d").to_string()
}

fn parse_date(value: String) -> Result<NaiveDate, AutomationError> {
    NaiveDate::parse_from_str(&value, "%Y-%m-%d")
        .map_err(|_| AutomationError::InvalidStoredValue("local date"))
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, AutomationError> {
    DateTime::from_timestamp(value, 0).ok_or(AutomationError::InvalidTimestamp)
}

fn revision_i64(value: u64) -> Result<i64, AutomationError> {
    value
        .try_into()
        .map_err(|_| AutomationError::InvalidStoredValue("revision"))
}

impl From<crate::transport::TransportValueError> for AutomationError {
    fn from(_: crate::transport::TransportValueError) -> Self {
        Self::InvalidStoredValue("delivery target")
    }
}

#[cfg(test)]
mod tests {
    use chrono::{NaiveTime, TimeDelta, TimeZone, Utc};
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

    use crate::{
        delivery::{DeliveryFailureKind, store::DeliveryStore},
        identity::{IdentityStore, UserId},
        storage::connect_with_options,
        transport::{test_delivery_target, test_principal},
    };

    use super::{
        AutomationError, AutomationListFilter, AutomationMutationOutcome, AutomationStatus,
        AutomationStore, CreateAutomationRequest, RecurrenceRule, ResumeResolution,
    };

    #[tokio::test]
    async fn create_is_idempotent_owner_scoped_and_revision_aware() {
        let (pool, owner) = test_database_at(now()).await;
        let other = add_user(&pool, "other", now()).await;
        let store = AutomationStore::new(pool.clone());
        let request = daily_request("owner", 13, 0);

        let created = applied(
            store
                .create(owner, &request, "create", now())
                .await
                .unwrap(),
        );
        let replay = store
            .create(owner, &request, "create", now() + TimeDelta::days(1))
            .await
            .unwrap();
        let mut different = request.clone();
        different.content = "Different".to_owned();
        let conflict = store
            .create(owner, &different, "create", now())
            .await
            .unwrap();

        assert_eq!(created.revision, 1);
        assert!(matches!(
            replay,
            AutomationMutationOutcome::Replayed(ref value) if value.id == created.id
        ));
        assert_eq!(conflict, AutomationMutationOutcome::IdempotencyConflict);
        assert!(matches!(
            store.show(other, created.id).await,
            Err(AutomationError::NotFound)
        ));
        assert!(
            store
                .list(other, AutomationListFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );

        let paused = applied(
            store
                .pause(owner, created.id, Some(1), "pause", now())
                .await
                .unwrap(),
        );
        assert_eq!(paused.status, AutomationStatus::Paused);
        assert_eq!(paused.revision, 2);
        assert!(matches!(
            store
                .cancel(owner, created.id, Some(1), "stale", now())
                .await,
            Err(AutomationError::StaleRevision {
                expected: 1,
                actual: 2
            })
        ));
        let resumed = applied(
            store
                .resume(owner, created.id, Some(2), None, "resume", now())
                .await
                .unwrap(),
        );
        assert_eq!(resumed.status, AutomationStatus::Active);
        assert_eq!(resumed.revision, 3);
    }

    #[tokio::test]
    async fn coalesces_downtime_into_one_deliverable_occurrence() {
        let (pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool.clone());
        let automation = applied(
            store
                .create(owner, &daily_request("owner", 13, 0), "create", now())
                .await
                .unwrap(),
        );
        let catch_up = now() + TimeDelta::days(3) + TimeDelta::hours(2);

        assert!(store.queue_due(catch_up).await.unwrap());
        assert!(!store.queue_due(catch_up).await.unwrap());
        let occurrence = sqlx::query_as::<_, (String, i64, i64)>(
            "SELECT status, scheduled_for_unix, coalesced_missed_count FROM automation_occurrences WHERE automation_id = ?",
        )
        .bind(automation.id.to_string())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(occurrence.0, "queued");
        assert_eq!(
            occurrence.1,
            now().timestamp() + TimeDelta::days(3).num_seconds() + 3600
        );
        assert_eq!(occurrence.2, 3);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM delivery_outbox")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );

        let delivery = DeliveryStore::new(pool.clone());
        let claim = delivery
            .claim_next(catch_up, catch_up - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        delivery.mark_sent(&claim, catch_up).await.unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM automation_occurrences WHERE automation_id = ?")
                .bind(automation.id.to_string())
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "delivered");
    }

    #[tokio::test]
    async fn pauses_for_dst_attention_and_requires_an_explicit_resolution() {
        let start = Utc.with_ymd_and_hms(2026, 10, 30, 12, 0, 0).unwrap();
        let (pool, owner) = test_database_at(start).await;
        let store = AutomationStore::new(pool);
        let request = CreateAutomationRequest {
            content: "DST notification".to_owned(),
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::America::New_York,
            recurrence: RecurrenceRule::daily(NaiveTime::from_hms_opt(1, 30, 0).unwrap()),
        };
        let automation = applied(
            store
                .create(owner, &request, "create", start)
                .await
                .unwrap(),
        );

        let after_transition = Utc.with_ymd_and_hms(2026, 11, 1, 12, 0, 0).unwrap();
        assert!(store.queue_due(after_transition).await.unwrap());
        let attention = store.show(owner, automation.id).await.unwrap();
        assert_eq!(attention.status, AutomationStatus::NeedsAttention);
        assert_eq!(attention.revision, 2);
        assert!(matches!(
            store
                .cancel(owner, automation.id, Some(1), "stale", after_transition)
                .await,
            Err(AutomationError::StaleRevision {
                expected: 1,
                actual: 2
            })
        ));
        assert!(matches!(
            store
                .resume(
                    owner,
                    automation.id,
                    None,
                    None,
                    "missing",
                    after_transition
                )
                .await,
            Err(AutomationError::InvalidResolution)
        ));

        let resumed = applied(
            store
                .resume(
                    owner,
                    automation.id,
                    None,
                    Some(ResumeResolution::Later),
                    "later",
                    after_transition,
                )
                .await
                .unwrap(),
        );
        assert_eq!(resumed.status, AutomationStatus::Active);
        assert_eq!(
            resumed.next_run_at.unwrap().to_rfc3339(),
            "2026-11-01T06:30:00+00:00"
        );
    }

    #[tokio::test]
    async fn pausing_cancels_a_queued_occurrence_and_its_delivery() {
        let (pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool.clone());
        let automation = applied(
            store
                .create(owner, &daily_request("owner", 13, 0), "create", now())
                .await
                .unwrap(),
        );
        let due = now() + TimeDelta::hours(2);
        assert!(store.queue_due(due).await.unwrap());

        let paused = applied(
            store
                .pause(owner, automation.id, None, "pause", due)
                .await
                .unwrap(),
        );
        assert_eq!(paused.status, AutomationStatus::Paused);
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM automation_occurrences")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "cancelled"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM delivery_outbox")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "cancelled"
        );
    }

    #[tokio::test]
    async fn terminal_delivery_failure_pauses_the_automation() {
        let (pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool.clone());
        let automation = applied(
            store
                .create(owner, &daily_request("owner", 13, 0), "create", now())
                .await
                .unwrap(),
        );
        let first_due = now() + TimeDelta::hours(2);
        let failed_at = first_due + TimeDelta::days(1);
        assert!(store.queue_due(first_due).await.unwrap());
        assert!(store.queue_due(failed_at).await.unwrap());
        let delivery = DeliveryStore::new(pool.clone());
        let claim = delivery
            .claim_next(failed_at, failed_at - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();

        delivery
            .mark_failed(&claim, failed_at, DeliveryFailureKind::Rejected, None)
            .await
            .unwrap();

        let updated = store.show(owner, automation.id).await.unwrap();
        assert_eq!(updated.status, AutomationStatus::Paused);
        assert_eq!(updated.revision, 4);
        let occurrence_statuses = sqlx::query_scalar::<_, String>(
            "SELECT status FROM automation_occurrences ORDER BY scheduled_for_unix",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(occurrence_statuses, ["failed", "cancelled"]);
        let outbox_statuses = sqlx::query_scalar::<_, String>(
            "SELECT status FROM delivery_outbox ORDER BY available_at_unix",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(outbox_statuses, ["dead", "cancelled"]);
        assert!(
            delivery
                .claim_next(failed_at, failed_at - TimeDelta::minutes(5))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn exhausted_stale_claim_pauses_and_cancels_sibling_occurrences() {
        let (pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool.clone());
        let automation = applied(
            store
                .create(owner, &daily_request("owner", 13, 0), "create", now())
                .await
                .unwrap(),
        );
        let first_due = now() + TimeDelta::hours(2);
        assert!(store.queue_due(first_due).await.unwrap());
        let delivery = DeliveryStore::new(pool.clone());
        for _ in 0..4 {
            let claim = delivery
                .claim_next(first_due, first_due - TimeDelta::minutes(5))
                .await
                .unwrap()
                .unwrap();
            delivery.interrupt(&claim, first_due).await.unwrap();
        }
        let final_claim = delivery
            .claim_next(first_due, first_due - TimeDelta::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(final_claim.attempt_number, 5);

        let second_due = first_due + TimeDelta::days(1);
        assert!(store.queue_due(second_due).await.unwrap());
        let recovered_at = second_due + TimeDelta::minutes(6);
        assert!(
            delivery
                .claim_next(recovered_at, second_due + TimeDelta::minutes(1))
                .await
                .unwrap()
                .is_none()
        );

        let updated = store.show(owner, automation.id).await.unwrap();
        assert_eq!(updated.status, AutomationStatus::Paused);
        assert_eq!(updated.revision, 4);
        let occurrence_statuses = sqlx::query_scalar::<_, String>(
            "SELECT status FROM automation_occurrences ORDER BY scheduled_for_unix",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(occurrence_statuses, ["failed", "cancelled"]);
        let outbox_statuses = sqlx::query_scalar::<_, String>(
            "SELECT status FROM delivery_outbox ORDER BY available_at_unix",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(outbox_statuses, ["dead", "cancelled"]);
    }

    #[tokio::test]
    async fn disabling_an_account_cancels_queued_automation_delivery() {
        let (pool, admin) = test_database_at(now()).await;
        let member = add_user(&pool, "member", now()).await;
        let store = AutomationStore::new(pool.clone());
        applied(
            store
                .create(member, &daily_request("member", 13, 0), "create", now())
                .await
                .unwrap(),
        );
        let due = now() + TimeDelta::hours(2);
        assert!(store.queue_due(due).await.unwrap());

        IdentityStore::new(pool.clone())
            .disable_user(admin, member, due)
            .await
            .unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM automation_occurrences")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "cancelled"
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM delivery_outbox")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "cancelled"
        );
    }

    #[tokio::test]
    async fn schema_rejects_invalid_local_times_and_calendar_dates() {
        let (pool, owner) = test_database_at(now()).await;
        for (local_time, local_date) in [("25:00:00", "2026-08-21"), ("09:00:00", "2026-02-31")] {
            let result = sqlx::query(
                r#"
                INSERT INTO automations (
                    id, user_id, revision, content, delivery_transport, delivery_address,
                    timezone, recurrence_kind, local_time, weekdays_mask, status,
                    next_local_date, next_run_at_unix, attention_local_date, attention_reason,
                    created_at_unix, updated_at_unix, paused_at_unix, cancelled_at_unix
                ) VALUES (?, ?, 1, 'Invalid', 'test', 'owner', 'UTC', 'daily', ?, 127,
                    'active', ?, ?, NULL, NULL, ?, ?, NULL, NULL)
                "#,
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(owner.as_i64())
            .bind(local_time)
            .bind(local_date)
            .bind(now().timestamp() + 3600)
            .bind(now().timestamp())
            .bind(now().timestamp())
            .execute(&pool)
            .await;
            assert!(result.is_err());
        }
    }

    fn applied(outcome: AutomationMutationOutcome) -> super::Automation {
        match outcome {
            AutomationMutationOutcome::Applied(automation) => automation,
            _ => panic!("mutation should apply"),
        }
    }

    fn daily_request(address: &str, hour: u32, minute: u32) -> CreateAutomationRequest {
        CreateAutomationRequest {
            content: "Daily notification".to_owned(),
            delivery_target: test_delivery_target(address),
            timezone: chrono_tz::UTC,
            recurrence: RecurrenceRule::daily(NaiveTime::from_hms_opt(hour, minute, 0).unwrap()),
        }
    }

    async fn test_database_at(now: chrono::DateTime<Utc>) -> (SqlitePool, UserId) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.keep().join("assistant.db");
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let user_id = add_user(&pool, "owner", now).await;
        (pool, user_id)
    }

    async fn add_user(pool: &SqlitePool, external_id: &str, now: chrono::DateTime<Utc>) -> UserId {
        IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal(external_id), chrono_tz::UTC, now)
            .await
            .unwrap()
            .id
    }

    fn now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 20, 12, 0, 0).unwrap()
    }
}
