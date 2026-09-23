use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    FromQueryResult, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, SqliteTransactionMode,
    SqlxSqliteConnector, Statement, TransactionOptions, TransactionTrait, sea_query::Expr,
};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

use crate::{
    entity::{
        conversation as conversation_entity, message as message_entity, message_tool_call,
        model_invocation, model_invocation_round, query::active_user_ids,
    },
    identity::UserId,
    transport::{DeliveryTarget, ExternalId, SourceEvent, Transport},
};

use super::{
    ApprovalDecision, ApprovalProvenance, ApprovalSummary, ClaimedApproval, ContextMessage,
    ConversationError, ConversationExport, ConversationRole, ConversationStatus,
    ConversationSummary, ExportedConversation, ExportedInvocation, ExportedMessage,
    InvocationOrigin, InvocationPlan, InvocationResume, RoundSuccess, StoredInbound, StoredRound,
    StoredToolRun, ToolRunOutcome,
};

const MAX_EXPORT_CONTENT_BYTES: i64 = 8 * 1024 * 1024;
const MAX_EXPORT_RECORDS: i64 = 10_000;

#[derive(Clone, Debug)]
pub(crate) struct ConversationStore {
    pub(super) pool: SqlitePool,
    db: DatabaseConnection,
}

impl ConversationStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
            pool,
        }
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, ConversationError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
    }

    pub(crate) async fn append_inbound(
        &self,
        user_id: crate::identity::UserId,
        source: &SourceEvent,
        content: &str,
        now: DateTime<Utc>,
    ) -> Result<StoredInbound, ConversationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        expire_pending_approvals_orm(&transaction, user_id, now).await?;
        let user_id_value = user_id.as_i64();
        let existing = ExistingInboundRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT
                input.id AS message_id,
                input.conversation_id,
                input.source_payload_sha256,
                output.content AS existing_response,
                model_invocations.status AS existing_attempt_status
            FROM messages AS input
            LEFT JOIN model_invocations ON model_invocations.id = (
                SELECT latest.id
                FROM model_invocations AS latest
                WHERE latest.input_message_id = input.id
                ORDER BY latest.attempt_number DESC
                LIMIT 1
            )
            LEFT JOIN messages AS output ON output.id = model_invocations.output_message_id
            WHERE input.user_id = ?
                AND input.role = 'user'
                AND input.source_transport = ?
                AND input.source_scope = ?
                AND input.source_operation_id = ?
            "#,
            [
                user_id_value.into(),
                source.transport.as_str().into(),
                source.scope.as_str().into(),
                source.operation_id.as_str().into(),
            ],
        ))
        .one(&transaction)
        .await?;
        if let Some(existing) = existing {
            if existing.source_payload_sha256 != source.payload_sha256() {
                return Err(ConversationError::IdempotencyConflict);
            }
            transaction.commit().await?;
            return Ok(StoredInbound {
                conversation_id: existing.conversation_id,
                message_id: existing.message_id,
                existing_response: existing.existing_response,
                existing_attempt_status: existing.existing_attempt_status,
            });
        }
        require_no_pending_approval_orm(&transaction, user_id).await?;

        let active = conversation_entity::Entity::find()
            .filter(conversation_entity::Column::UserId.eq(user_id_value))
            .filter(conversation_entity::Column::Status.eq("active"))
            .one(&transaction)
            .await?
            .map(|conversation| conversation.id);
        let is_new_conversation = active.is_none();
        let conversation_id = active.unwrap_or_else(|| Uuid::new_v4().to_string());
        let now_unix = now.timestamp();
        if is_new_conversation {
            conversation_entity::Entity::insert(conversation_entity::ActiveModel {
                id: Set(conversation_id.clone()),
                user_id: Set(user_id_value),
                status: Set("active".to_owned()),
                created_at_unix: Set(now_unix),
                updated_at_unix: Set(now_unix),
            })
            .exec_without_returning(&transaction)
            .await?;
        }

        let sequence = next_sequence_orm(&transaction, &conversation_id).await?;
        let message_id = Uuid::new_v4().to_string();
        message_entity::Entity::insert(message_entity::ActiveModel {
            id: Set(message_id.clone()),
            user_id: Set(user_id_value),
            conversation_id: Set(conversation_id.clone()),
            model_invocation_id: Set(None),
            sequence: Set(sequence),
            role: Set("user".to_owned()),
            content: Set(Some(content.to_owned())),
            tool_call_id: Set(None),
            source_transport: Set(Some(source.transport.as_str().to_owned())),
            source_scope: Set(Some(source.scope.as_str().to_owned())),
            source_operation_id: Set(Some(source.operation_id.as_str().to_owned())),
            source_payload_sha256: Set(Some(source.payload_sha256().to_owned())),
            created_at_unix: Set(now_unix),
        })
        .exec_without_returning(&transaction)
        .await?;
        conversation_entity::Entity::update_many()
            .col_expr(
                conversation_entity::Column::UpdatedAtUnix,
                Expr::value(now_unix),
            )
            .filter(conversation_entity::Column::Id.eq(&conversation_id))
            .filter(conversation_entity::Column::UserId.eq(user_id_value))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;

        Ok(StoredInbound {
            conversation_id,
            message_id,
            existing_response: None,
            existing_attempt_status: None,
        })
    }

    pub(crate) async fn recover_interrupted(
        &self,
        now: DateTime<Utc>,
    ) -> Result<u64, ConversationError> {
        let now_unix = now.timestamp();
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query!(
            r#"
            UPDATE tool_runs
            SET status = 'outcome_unknown', result_json = '{"error":{"code":"interrupted"}}',
                failure_kind = 'interrupted', completed_at_unix = ?
            WHERE status = 'running'
            "#,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r#"
            UPDATE model_invocation_rounds
            SET status = 'failed', failure_kind = 'interrupted', completed_at_unix = ?
            WHERE status = 'running'
            "#,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        let result = sqlx::query!(
            r#"
            UPDATE model_invocations
            SET status = 'failed', failure_kind = 'interrupted', completed_at_unix = ?
            WHERE status = 'running'
            "#,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        let recovered_results = sqlx::query!(
            r#"
            SELECT
                tool_runs.user_id,
                tool_runs.model_invocation_id,
                tool_runs.conversation_id,
                tool_runs.result_json AS "result_json!: String",
                message_tool_calls.provider_tool_call_id
            FROM tool_runs
            JOIN message_tool_calls ON message_tool_calls.id = tool_runs.message_tool_call_id
            JOIN model_invocation_rounds ON model_invocation_rounds.id = tool_runs.model_invocation_round_id
            JOIN model_invocations ON model_invocations.id = tool_runs.model_invocation_id
            WHERE model_invocations.status = 'awaiting_approval'
                AND tool_runs.status IN ('succeeded', 'failed', 'rejected', 'expired', 'outcome_unknown')
                AND NOT EXISTS (
                    SELECT 1 FROM approvals
                    LEFT JOIN approval_decisions
                        ON approval_decisions.approval_id = approvals.id
                    WHERE approvals.model_invocation_id = model_invocations.id
                        AND approval_decisions.approval_id IS NULL
                )
                AND NOT EXISTS (
                    SELECT 1 FROM messages
                    WHERE messages.model_invocation_id = tool_runs.model_invocation_id
                        AND messages.tool_call_id = message_tool_calls.provider_tool_call_id
                )
            ORDER BY model_invocation_rounds.round_number, tool_runs.ordinal
            "#,
        )
        .fetch_all(&mut *transaction)
        .await?;
        for recovered in recovered_results {
            let sequence = next_sequence(&mut transaction, &recovered.conversation_id).await?;
            let message_id = Uuid::new_v4().to_string();
            sqlx::query!(
                r#"
                INSERT INTO messages (
                    id, user_id, conversation_id, model_invocation_id, sequence,
                    role, content, tool_call_id, created_at_unix
                )
                VALUES (?, ?, ?, ?, ?, 'tool', ?, ?, ?)
                "#,
                message_id,
                recovered.user_id,
                recovered.conversation_id,
                recovered.model_invocation_id,
                sequence,
                recovered.result_json,
                recovered.provider_tool_call_id,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;
        }
        let stranded = sqlx::query!(
            r#"
            UPDATE model_invocations
            SET status = 'failed', failure_kind = 'interrupted', completed_at_unix = ?
            WHERE status = 'awaiting_approval'
                AND NOT EXISTS (
                    SELECT 1
                    FROM approvals
                    LEFT JOIN approval_decisions
                        ON approval_decisions.approval_id = approvals.id
                    WHERE approvals.model_invocation_id = model_invocations.id
                        AND approval_decisions.approval_id IS NULL
                )
            "#,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(result.rows_affected() + stranded.rows_affected())
    }

    pub(crate) async fn context_messages(
        &self,
        user_id: UserId,
        conversation_id: &str,
        through_message_id: &str,
    ) -> Result<Vec<ContextMessage>, ConversationError> {
        let user_id = user_id.as_i64();
        let transaction = self.db.begin().await?;
        let through = message_entity::Entity::find_by_id(through_message_id)
            .filter(message_entity::Column::UserId.eq(user_id))
            .filter(message_entity::Column::ConversationId.eq(conversation_id))
            .one(&transaction)
            .await?
            .ok_or(ConversationError::NotFound)?;
        let rows = message_entity::Entity::find()
            .filter(message_entity::Column::UserId.eq(user_id))
            .filter(message_entity::Column::ConversationId.eq(conversation_id))
            .filter(message_entity::Column::Sequence.lte(through.sequence))
            .order_by_desc(message_entity::Column::Sequence)
            .limit(41)
            .all(&transaction)
            .await?;
        if rows.is_empty() {
            return Err(ConversationError::NotFound);
        }

        let messages = self
            .hydrate_context_messages(&transaction, user_id, rows)
            .await?;
        transaction.commit().await?;
        Ok(messages)
    }

    async fn hydrate_context_messages<C: ConnectionTrait>(
        &self,
        connection: &C,
        user_id: i64,
        rows: Vec<message_entity::Model>,
    ) -> Result<Vec<ContextMessage>, ConversationError> {
        let mut messages = Vec::with_capacity(rows.len());
        for row in rows.into_iter().rev() {
            let call_rows = message_tool_call::Entity::find()
                .filter(message_tool_call::Column::AssistantMessageId.eq(&row.id))
                .filter(message_tool_call::Column::UserId.eq(user_id))
                .filter(message_tool_call::Column::ConversationId.eq(&row.conversation_id))
                .order_by_asc(message_tool_call::Column::Ordinal)
                .all(connection)
                .await?;
            let tool_calls = call_rows
                .into_iter()
                .map(|call| {
                    Ok(crate::model::types::ToolCall {
                        id: call.provider_tool_call_id,
                        name: call.tool_name,
                        arguments: serde_json::from_str(&call.arguments_json)
                            .map_err(|_| ConversationError::InvalidStoredValue("tool arguments"))?,
                    })
                })
                .collect::<Result<Vec<_>, ConversationError>>()?;
            messages.push(ContextMessage {
                role: ConversationRole::try_from(row.role.as_str())?,
                content: row.content,
                tool_calls,
                tool_call_id: row.tool_call_id,
            });
        }
        Ok(messages)
    }

    pub(crate) async fn begin_invocation(
        &self,
        user_id: UserId,
        conversation_id: &str,
        input_message_id: &str,
        plan: &InvocationPlan<'_>,
        origin: &InvocationOrigin,
        now: DateTime<Utc>,
    ) -> Result<String, ConversationError> {
        let transaction = self.begin_immediate().await?;
        if crate::entity::user::Entity::find_by_id(user_id.as_i64())
            .filter(crate::entity::user::Column::Status.eq("active"))
            .one(&transaction)
            .await?
            .is_none()
        {
            return Err(ConversationError::NotFound);
        }
        let user_id_value = user_id.as_i64();
        let owns_input = message_entity::Entity::find_by_id(input_message_id)
            .filter(message_entity::Column::UserId.eq(user_id_value))
            .filter(message_entity::Column::ConversationId.eq(conversation_id))
            .filter(message_entity::Column::Role.eq("user"))
            .one(&transaction)
            .await?
            .is_some();
        if !owns_input {
            return Err(ConversationError::NotFound);
        }

        let existing = model_invocation::Entity::find()
            .filter(model_invocation::Column::InputMessageId.eq(input_message_id))
            .order_by_desc(model_invocation::Column::AttemptNumber)
            .one(&transaction)
            .await?;
        match existing.as_ref().map(|row| row.status.as_str()) {
            Some("running" | "awaiting_approval") => {
                return Err(ConversationError::TurnInProgress);
            }
            Some("failed" | "succeeded") => return Err(ConversationError::PreviousTurnFailed),
            Some(_) => return Err(ConversationError::InvalidStoredValue("invocation status")),
            None => {}
        }
        let now_unix = now.timestamp();
        let attempt_number = existing.map_or(1, |row| row.attempt_number + 1);
        let invocation_id = Uuid::new_v4().to_string();
        let context_window_tokens = i64::from(plan.context_window_tokens);
        let estimated_input_tokens = i64::from(plan.estimated_input_tokens);
        let requested_output_tokens = i64::from(plan.requested_output_tokens);
        let included_message_count = i64::try_from(plan.included_message_count)
            .map_err(|_| ConversationError::InvalidStoredValue("included message count"))?;
        model_invocation::Entity::insert(model_invocation::ActiveModel {
            id: Set(invocation_id.clone()),
            user_id: Set(user_id_value),
            conversation_id: Set(conversation_id.to_owned()),
            input_message_id: Set(input_message_id.to_owned()),
            output_message_id: Set(None),
            attempt_number: Set(attempt_number),
            status: Set("running".to_owned()),
            selected_model_alias: Set(plan.selected_model_alias.to_owned()),
            requested_model_id: Set(plan.requested_model_id.to_owned()),
            context_window_tokens: Set(context_window_tokens),
            estimated_input_tokens: Set(estimated_input_tokens),
            requested_output_tokens: Set(requested_output_tokens),
            included_message_count: Set(included_message_count),
            origin_transport: Set(origin.source.transport.as_str().to_owned()),
            origin_scope: Set(origin.source.scope.as_str().to_owned()),
            origin_operation_id: Set(origin.source.operation_id.as_str().to_owned()),
            origin_payload_sha256: Set(origin.source.payload_sha256().to_owned()),
            delivery_transport: Set(origin.delivery_target.transport.as_str().to_owned()),
            delivery_address: Set(origin.delivery_target.address.as_str().to_owned()),
            timezone: Set(origin.timezone.name().to_owned()),
            total_rounds: Set(0),
            total_tool_calls: Set(0),
            failure_kind: Set(None),
            started_at_unix: Set(now_unix),
            completed_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
        .await?;
        transaction.commit().await?;
        Ok(invocation_id)
    }

    pub(crate) async fn begin_round(
        &self,
        user_id: UserId,
        invocation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(String, u32), ConversationError> {
        let transaction = self.begin_immediate().await?;
        let user_id_value = user_id.as_i64();
        let invocation = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .filter(model_invocation::Column::Status.eq("running"))
            .one(&transaction)
            .await?
            .ok_or(ConversationError::NotFound)?;
        let round_number = invocation.total_rounds + 1;
        if round_number > 4 {
            return Err(ConversationError::ToolLimitExceeded);
        }
        let round_id = Uuid::new_v4().to_string();
        let now_unix = now.timestamp();
        model_invocation_round::Entity::insert(model_invocation_round::ActiveModel {
            id: Set(round_id.clone()),
            user_id: Set(user_id_value),
            conversation_id: Set(invocation.conversation_id),
            model_invocation_id: Set(invocation_id.to_owned()),
            round_number: Set(round_number),
            status: Set("running".to_owned()),
            assistant_message_id: Set(None),
            actual_provider_model_id: Set(None),
            provider_request_id: Set(None),
            finish_reason: Set(None),
            prompt_tokens: Set(None),
            completion_tokens: Set(None),
            total_tokens: Set(None),
            provider_cost: Set(None),
            failure_kind: Set(None),
            http_status: Set(None),
            started_at_unix: Set(now_unix),
            completed_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
        .await?;
        model_invocation::Entity::update_many()
            .col_expr(
                model_invocation::Column::TotalRounds,
                Expr::value(round_number),
            )
            .filter(model_invocation::Column::Id.eq(invocation_id))
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok((
            round_id,
            round_number
                .try_into()
                .map_err(|_| ConversationError::InvalidStoredValue("round number"))?,
        ))
    }

    pub(crate) async fn complete_round(
        &self,
        user_id: UserId,
        invocation_id: &str,
        round_id: &str,
        success: &RoundSuccess<'_>,
        now: DateTime<Utc>,
    ) -> Result<StoredRound, ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user_id_value = user_id.as_i64();
        let invocation = sqlx::query!(
            r#"
            SELECT conversation_id, total_tool_calls
            FROM model_invocations
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
            invocation_id,
            user_id_value,
        )
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(ConversationError::NotFound)?;
        let owns_round = sqlx::query_scalar!(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM model_invocation_rounds
                WHERE id = ? AND model_invocation_id = ? AND user_id = ? AND status = 'running'
            ) AS "owns_round!"
            "#,
            round_id,
            invocation_id,
            user_id_value,
        )
        .fetch_one(&mut *transaction)
        .await?;
        if owns_round == 0 {
            return Err(ConversationError::NotFound);
        }
        let call_count = i64::try_from(success.tool_calls.len())
            .map_err(|_| ConversationError::ToolLimitExceeded)?;
        if call_count > 4 || invocation.total_tool_calls + call_count > 8 {
            return Err(ConversationError::ToolLimitExceeded);
        }
        let sequence = next_sequence(&mut transaction, &invocation.conversation_id).await?;
        let assistant_message_id = Uuid::new_v4().to_string();
        let now_unix = now.timestamp();
        sqlx::query!(
            r#"
            INSERT INTO messages (
                id, user_id, conversation_id, model_invocation_id,
                sequence, role, content, created_at_unix
            )
            VALUES (?, ?, ?, ?, ?, 'assistant', ?, ?)
            "#,
            assistant_message_id,
            user_id_value,
            invocation.conversation_id,
            invocation_id,
            sequence,
            success.text,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        let mut tool_runs = Vec::with_capacity(success.tool_calls.len());
        let mut requires_approval = false;
        for (ordinal, call) in success.tool_calls.iter().enumerate() {
            let ordinal =
                i64::try_from(ordinal).map_err(|_| ConversationError::ToolLimitExceeded)?;
            let message_tool_call_id = Uuid::new_v4().to_string();
            sqlx::query!(
                r#"
                INSERT INTO message_tool_calls (
                    id, user_id, conversation_id, model_invocation_id,
                    assistant_message_id, ordinal, provider_tool_call_id,
                    tool_name, arguments_json, created_at_unix
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
                message_tool_call_id,
                user_id_value,
                invocation.conversation_id,
                invocation_id,
                assistant_message_id,
                ordinal,
                call.provider_call_id,
                call.name,
                call.canonical_arguments,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;
            let tool_run_id = Uuid::new_v4().to_string();
            let risk = call.risk.as_str();
            let tool_version = i64::from(call.version);
            let idempotency_key = format!(
                "{invocation_id}:{}:{}",
                call.provider_call_id, call.arguments_hash
            );
            let status = if call.risk.requires_approval() {
                requires_approval = true;
                "awaiting_approval"
            } else {
                "running"
            };
            let started_at_unix = (!call.risk.requires_approval()).then_some(now_unix);
            sqlx::query!(
                r#"
                INSERT INTO tool_runs (
                    id, user_id, conversation_id, model_invocation_id,
                    model_invocation_round_id, message_tool_call_id, ordinal,
                    tool_name, tool_version, risk, arguments_sha256,
                    idempotency_key, status, created_at_unix, started_at_unix
                )
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
                tool_run_id,
                user_id_value,
                invocation.conversation_id,
                invocation_id,
                round_id,
                message_tool_call_id,
                ordinal,
                call.name,
                tool_version,
                risk,
                call.arguments_hash,
                idempotency_key,
                status,
                now_unix,
                started_at_unix,
            )
            .execute(&mut *transaction)
            .await?;
            if let Some(summary) = call.approval_summary.as_deref() {
                let approval_id = Uuid::new_v4().to_string();
                let expires_at_unix = now_unix + 30 * 60;
                sqlx::query!(
                    r#"
                    INSERT INTO approvals (
                        id, user_id, conversation_id, model_invocation_id,
                        tool_run_id, provider_tool_call_id, tool_name, tool_version,
                        risk, arguments_json, arguments_sha256, approval_summary,
                        idempotency_key, expires_at_unix, created_at_unix
                    )
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    "#,
                    approval_id,
                    user_id_value,
                    invocation.conversation_id,
                    invocation_id,
                    tool_run_id,
                    call.provider_call_id,
                    call.name,
                    tool_version,
                    risk,
                    call.canonical_arguments,
                    call.arguments_hash,
                    summary,
                    idempotency_key,
                    expires_at_unix,
                    now_unix,
                )
                .execute(&mut *transaction)
                .await?;
            }
            tool_runs.push(StoredToolRun {
                id: tool_run_id,
                provider_tool_call_id: call.provider_call_id.clone(),
                idempotency_key,
            });
        }
        let prompt_tokens = optional_i64(success.prompt_tokens, "prompt tokens")?;
        let completion_tokens = optional_i64(success.completion_tokens, "completion tokens")?;
        let total_tokens = optional_i64(success.total_tokens, "total tokens")?;
        sqlx::query!(
            r#"
            UPDATE model_invocation_rounds
            SET status = 'succeeded', assistant_message_id = ?,
                actual_provider_model_id = ?, provider_request_id = ?, finish_reason = ?,
                prompt_tokens = ?, completion_tokens = ?, total_tokens = ?, provider_cost = ?,
                completed_at_unix = ?
            WHERE id = ? AND model_invocation_id = ? AND user_id = ? AND status = 'running'
            "#,
            assistant_message_id,
            success.actual_provider_model_id,
            success.provider_request_id,
            success.finish_reason,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            success.provider_cost,
            now_unix,
            round_id,
            invocation_id,
            user_id_value,
        )
        .execute(&mut *transaction)
        .await?;
        let invocation_status = if requires_approval {
            "awaiting_approval"
        } else {
            "running"
        };
        let total_tool_calls = invocation.total_tool_calls + call_count;
        sqlx::query!(
            r#"
            UPDATE model_invocations
            SET total_tool_calls = ?, status = ?
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
            total_tool_calls,
            invocation_status,
            invocation_id,
            user_id_value,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(StoredRound {
            assistant_message_id,
            tool_runs,
        })
    }

    pub(crate) async fn complete_tool_runs(
        &self,
        user_id: UserId,
        invocation_id: &str,
        outcomes: &[ToolRunOutcome],
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user_id_value = user_id.as_i64();
        let invocation = sqlx::query!(
            "SELECT conversation_id, status FROM model_invocations WHERE id = ? AND user_id = ? AND status IN ('running', 'awaiting_approval')",
            invocation_id,
            user_id_value,
        )
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(ConversationError::NotFound)?;
        let now_unix = now.timestamp();
        for outcome in outcomes {
            let status = if outcome.failure_kind.is_some() {
                "failed"
            } else {
                "succeeded"
            };
            let result = sqlx::query!(
                r#"
                UPDATE tool_runs
                SET status = ?, result_json = ?, failure_kind = ?, completed_at_unix = ?
                WHERE id = ? AND user_id = ? AND model_invocation_id = ? AND status = 'running'
                "#,
                status,
                outcome.result_json,
                outcome.failure_kind,
                now_unix,
                outcome.tool_run_id,
                user_id_value,
                invocation_id,
            )
            .execute(&mut *transaction)
            .await?;
            if result.rows_affected() != 1 {
                return Err(ConversationError::NotFound);
            }
            if invocation.status == "awaiting_approval" {
                continue;
            }
            let sequence = next_sequence(&mut transaction, &invocation.conversation_id).await?;
            let message_id = Uuid::new_v4().to_string();
            sqlx::query!(
                r#"
                INSERT INTO messages (
                    id, user_id, conversation_id, model_invocation_id, sequence,
                    role, content, tool_call_id, created_at_unix
                )
                VALUES (?, ?, ?, ?, ?, 'tool', ?, ?, ?)
                "#,
                message_id,
                user_id_value,
                invocation.conversation_id,
                invocation_id,
                sequence,
                outcome.result_json,
                outcome.provider_tool_call_id,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn complete_invocation(
        &self,
        user_id: UserId,
        invocation_id: &str,
        output_message_id: &str,
        extractor_version: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        if extractor_version.is_some_and(|value| value.trim().is_empty() || value.len() > 128) {
            return Err(ConversationError::InvalidStoredValue(
                "memory extractor version",
            ));
        }
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user_id_value = user_id.as_i64();
        let invocation = sqlx::query!(
            "SELECT conversation_id FROM model_invocations WHERE id = ? AND user_id = ? AND status = 'running'",
            invocation_id,
            user_id_value,
        )
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(ConversationError::NotFound)?;
        let now_unix = now.timestamp();
        let result = sqlx::query!(
            r#"
            UPDATE model_invocations
            SET output_message_id = ?, status = 'succeeded', completed_at_unix = ?
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
            output_message_id,
            now_unix,
            invocation_id,
            user_id_value,
        )
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() != 1 {
            return Err(ConversationError::NotFound);
        }
        if let Some(extractor_version) = extractor_version {
            sqlx::query(
                r#"INSERT INTO memory_extraction_jobs (
                       id, user_id, conversation_id, source_message_id, extractor_version,
                       status, attempt_count, created_at_unix, next_retry_at_unix
                   )
                   SELECT ?, invocations.user_id, invocations.conversation_id,
                          invocations.input_message_id, ?, 'pending', 0, ?, ?
                   FROM model_invocations AS invocations
                   JOIN messages ON messages.id = invocations.input_message_id
                       AND messages.user_id = invocations.user_id
                       AND messages.conversation_id = invocations.conversation_id
                       AND messages.role = 'user'
                   JOIN user_settings ON user_settings.user_id = invocations.user_id
                       AND user_settings.memory_inference_enabled = 1
                   WHERE invocations.id = ? AND invocations.user_id = ?
                       AND invocations.status = 'succeeded'
                   ON CONFLICT (source_message_id, extractor_version) DO NOTHING"#,
            )
            .bind(Uuid::new_v4().to_string())
            .bind(extractor_version)
            .bind(now_unix)
            .bind(now_unix)
            .bind(invocation_id)
            .bind(user_id_value)
            .execute(&mut *transaction)
            .await?;
        }
        sqlx::query!(
            "UPDATE conversations SET updated_at_unix = ? WHERE id = ? AND user_id = ?",
            now_unix,
            invocation.conversation_id,
            user_id_value,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn fail_round(
        &self,
        user_id: UserId,
        round_id: &str,
        failure_kind: &str,
        http_status: Option<u16>,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let user_id = user_id.as_i64();
        let http_status = http_status.map(i64::from);
        let now_unix = now.timestamp();
        model_invocation_round::Entity::update_many()
            .col_expr(
                model_invocation_round::Column::Status,
                Expr::value("failed"),
            )
            .col_expr(
                model_invocation_round::Column::FailureKind,
                Expr::value(failure_kind),
            )
            .col_expr(
                model_invocation_round::Column::HttpStatus,
                Expr::value(http_status),
            )
            .col_expr(
                model_invocation_round::Column::CompletedAtUnix,
                Expr::value(now_unix),
            )
            .filter(model_invocation_round::Column::Id.eq(round_id))
            .filter(model_invocation_round::Column::UserId.eq(user_id))
            .filter(model_invocation_round::Column::Status.eq("running"))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    pub(crate) async fn fail_invocation(
        &self,
        user_id: UserId,
        invocation_id: &str,
        failure_kind: &str,
        _http_status: Option<u16>,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        let result = model_invocation::Entity::update_many()
            .col_expr(model_invocation::Column::Status, Expr::value("failed"))
            .col_expr(
                model_invocation::Column::FailureKind,
                Expr::value(failure_kind),
            )
            .col_expr(
                model_invocation::Column::CompletedAtUnix,
                Expr::value(now_unix),
            )
            .filter(model_invocation::Column::Id.eq(invocation_id))
            .filter(model_invocation::Column::UserId.eq(user_id))
            .filter(model_invocation::Column::Status.is_in(["running", "awaiting_approval"]))
            .exec(&self.db)
            .await?;
        if result.rows_affected == 1 {
            Ok(())
        } else {
            Err(ConversationError::NotFound)
        }
    }

    pub(crate) async fn pending_approvals(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<Vec<ApprovalSummary>, ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        expire_pending_approvals(&mut transaction, user_id, now).await?;
        let user_id = user_id.as_i64();
        let rows = sqlx::query_as!(
            ApprovalSummaryRow,
            r#"
            SELECT approvals.id, approvals.approval_summary, approvals.expires_at_unix
            FROM approvals
            JOIN users ON users.id = approvals.user_id AND users.status = 'active'
            LEFT JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
            WHERE approvals.user_id = ? AND approval_decisions.approval_id IS NULL
            ORDER BY approvals.created_at_unix, approvals.id
            "#,
            user_id,
        )
        .fetch_all(&mut *transaction)
        .await?;
        transaction.commit().await?;

        Ok(rows
            .into_iter()
            .map(|row| ApprovalSummary {
                id: row.id,
                summary: row.approval_summary,
                expires_at_unix: row.expires_at_unix,
            })
            .collect())
    }

    pub(crate) async fn claim_approval(
        &self,
        user_id: UserId,
        approval_id: &str,
        decision: ApprovalDecision,
        provenance: &ApprovalProvenance,
        now: DateTime<Utc>,
    ) -> Result<ClaimedApproval, ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        expire_pending_approvals(&mut transaction, user_id, now).await?;
        let user_id_value = user_id.as_i64();
        let row = sqlx::query_as!(
            ApprovalClaimRow,
            r#"
            SELECT
                approvals.model_invocation_id,
                approvals.tool_run_id,
                approvals.provider_tool_call_id,
                approvals.tool_name,
                approvals.tool_version,
                approvals.risk,
                approvals.arguments_json,
                approvals.arguments_sha256,
                approvals.idempotency_key,
                approvals.expires_at_unix,
                model_invocations.conversation_id,
                model_invocations.input_message_id,
                model_invocations.origin_transport,
                model_invocations.origin_scope,
                model_invocations.origin_operation_id,
                model_invocations.origin_payload_sha256,
                model_invocations.delivery_transport,
                model_invocations.delivery_address,
                model_invocations.timezone
            FROM approvals
            JOIN model_invocations ON model_invocations.id = approvals.model_invocation_id
                AND model_invocations.user_id = approvals.user_id
            LEFT JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
            WHERE approvals.id = ? AND approvals.user_id = ?
                AND approval_decisions.approval_id IS NULL
            "#,
            approval_id,
            user_id_value,
        )
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(ConversationError::ApprovalUnavailable)?;
        let now_unix = now.timestamp();
        let (
            decision_value,
            identity_id,
            decision_transport,
            decision_method,
            tool_status,
            result_json,
            approved,
        ) = if now_unix >= row.expires_at_unix {
            (
                "expired",
                None,
                "system",
                "expiration",
                "expired",
                Some("{\"error\":{\"code\":\"approval_expired\"}}"),
                false,
            )
        } else if decision == ApprovalDecision::Approve {
            (
                "approved",
                Some(provenance.identity_id.as_str()),
                provenance.transport.as_str(),
                provenance.method.as_str(),
                "running",
                None,
                true,
            )
        } else {
            (
                "rejected",
                Some(provenance.identity_id.as_str()),
                provenance.transport.as_str(),
                provenance.method.as_str(),
                "rejected",
                Some("{\"error\":{\"code\":\"approval_rejected\"}}"),
                false,
            )
        };
        let inserted = sqlx::query!(
            r#"
            INSERT INTO approval_decisions (
                approval_id, user_id, decision, decided_by_identity_id,
                decision_transport, decision_method, decided_at_unix
            )
            SELECT ?, ?, ?, ?, ?, ?, ?
            WHERE ? IS NULL OR EXISTS (
                SELECT 1 FROM user_identities
                WHERE id = ? AND user_id = ? AND transport = ?
            )
            "#,
            approval_id,
            user_id_value,
            decision_value,
            identity_id,
            decision_transport,
            decision_method,
            now_unix,
            identity_id,
            identity_id,
            user_id_value,
            decision_transport,
        )
        .execute(&mut *transaction)
        .await?;
        if inserted.rows_affected() != 1 {
            return Err(ConversationError::ApprovalUnavailable);
        }
        let started_at_unix = approved.then_some(now_unix);
        let completed_at_unix = (!approved).then_some(now_unix);
        sqlx::query!(
            r#"
            UPDATE tool_runs
            SET status = ?, result_json = ?, started_at_unix = ?, completed_at_unix = ?
            WHERE id = ? AND user_id = ? AND status = 'awaiting_approval'
            "#,
            tool_status,
            result_json,
            started_at_unix,
            completed_at_unix,
            row.tool_run_id,
            user_id_value,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;

        let tool_version = row
            .tool_version
            .try_into()
            .map_err(|_| ConversationError::InvalidStoredValue("tool version"))?;
        let arguments = serde_json::from_str(&row.arguments_json)
            .map_err(|_| ConversationError::InvalidStoredValue("tool arguments"))?;
        let timezone = row
            .timezone
            .parse()
            .map_err(|_| ConversationError::InvalidStoredValue("invocation timezone"))?;
        Ok(ClaimedApproval {
            invocation_id: row.model_invocation_id,
            tool_run_id: row.tool_run_id,
            provider_tool_call_id: row.provider_tool_call_id,
            tool_name: row.tool_name,
            tool_version,
            risk: row.risk,
            arguments,
            arguments_sha256: row.arguments_sha256,
            idempotency_key: row.idempotency_key,
            origin: InvocationOrigin {
                source: SourceEvent::from_stored(
                    Transport::new(row.origin_transport)?,
                    ExternalId::new(row.origin_scope)?,
                    crate::transport::OperationId::new(row.origin_operation_id)?,
                    row.origin_payload_sha256,
                )?,
                delivery_target: DeliveryTarget::new(
                    Transport::new(row.delivery_transport)?,
                    ExternalId::new(row.delivery_address)?,
                ),
                timezone,
            },
            source: crate::memory::MemorySource::new(row.conversation_id, row.input_message_id),
            approved,
        })
    }

    pub(crate) async fn complete_approved_tool(
        &self,
        user_id: UserId,
        outcome: &ToolRunOutcome,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        let status = if outcome.failure_kind.is_some() {
            "failed"
        } else {
            "succeeded"
        };
        let result = sqlx::query!(
            r#"
            UPDATE tool_runs
            SET status = ?, result_json = ?, failure_kind = ?, completed_at_unix = ?
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
            status,
            outcome.result_json,
            outcome.failure_kind,
            now_unix,
            outcome.tool_run_id,
            user_id,
        )
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(ConversationError::ApprovalUnavailable)
        }
    }

    pub(crate) async fn resume_ready_invocation(
        &self,
        user_id: UserId,
        invocation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<InvocationResume>, ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user_id_value = user_id.as_i64();
        let invocation = sqlx::query!(
            r#"
            SELECT conversation_id, selected_model_alias, requested_output_tokens
            FROM model_invocations
            WHERE id = ? AND user_id = ? AND status = 'awaiting_approval'
            "#,
            invocation_id,
            user_id_value,
        )
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(ConversationError::ApprovalUnavailable)?;
        let unfinished = sqlx::query_scalar!(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM tool_runs
                WHERE model_invocation_id = ? AND user_id = ?
                    AND status IN ('awaiting_approval', 'running')
            ) AS "unfinished!"
            "#,
            invocation_id,
            user_id_value,
        )
        .fetch_one(&mut *transaction)
        .await?;
        if unfinished != 0 {
            transaction.commit().await?;
            return Ok(None);
        }
        let rows = sqlx::query_as!(
            CompletedToolMessageRow,
            r#"
            SELECT
                tool_runs.result_json AS "result_json!: String",
                message_tool_calls.provider_tool_call_id
            FROM tool_runs
            JOIN message_tool_calls ON message_tool_calls.id = tool_runs.message_tool_call_id
            JOIN model_invocation_rounds ON model_invocation_rounds.id = tool_runs.model_invocation_round_id
            WHERE tool_runs.model_invocation_id = ? AND tool_runs.user_id = ?
                AND tool_runs.status IN ('succeeded', 'failed', 'rejected', 'expired', 'outcome_unknown')
                AND NOT EXISTS (
                    SELECT 1 FROM messages
                    WHERE messages.model_invocation_id = tool_runs.model_invocation_id
                        AND messages.tool_call_id = message_tool_calls.provider_tool_call_id
                )
            ORDER BY model_invocation_rounds.round_number, tool_runs.ordinal
            "#,
            invocation_id,
            user_id_value,
        )
        .fetch_all(&mut *transaction)
        .await?;
        let now_unix = now.timestamp();
        for row in rows {
            let sequence = next_sequence(&mut transaction, &invocation.conversation_id).await?;
            let message_id = Uuid::new_v4().to_string();
            sqlx::query!(
                r#"
                INSERT INTO messages (
                    id, user_id, conversation_id, model_invocation_id, sequence,
                    role, content, tool_call_id, created_at_unix
                )
                VALUES (?, ?, ?, ?, ?, 'tool', ?, ?, ?)
                "#,
                message_id,
                user_id_value,
                invocation.conversation_id,
                invocation_id,
                sequence,
                row.result_json,
                row.provider_tool_call_id,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;
        }
        sqlx::query!(
            "UPDATE model_invocations SET status = 'running' WHERE id = ? AND user_id = ? AND status = 'awaiting_approval'",
            invocation_id,
            user_id_value,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Some(InvocationResume {
            id: invocation_id.to_owned(),
            selected_model_alias: invocation.selected_model_alias,
            requested_output_tokens: invocation
                .requested_output_tokens
                .try_into()
                .map_err(|_| ConversationError::InvalidStoredValue("output tokens"))?,
            conversation_id: invocation.conversation_id,
        }))
    }

    pub(crate) async fn invocation_context_messages(
        &self,
        user_id: UserId,
        invocation_id: &str,
    ) -> Result<Vec<ContextMessage>, ConversationError> {
        let user_id = user_id.as_i64();
        let transaction = self.db.begin().await?;
        let invocation = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id))
            .one(&transaction)
            .await?;
        let rows = if let Some(invocation) = invocation {
            message_entity::Entity::find()
                .filter(message_entity::Column::UserId.eq(user_id))
                .filter(message_entity::Column::ConversationId.eq(invocation.conversation_id))
                .order_by_desc(message_entity::Column::Sequence)
                .limit(41)
                .all(&transaction)
                .await?
        } else {
            Vec::new()
        };
        let messages = self
            .hydrate_context_messages(&transaction, user_id, rows)
            .await?;
        transaction.commit().await?;
        Ok(messages)
    }

    pub(crate) async fn new_conversation(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<String, ConversationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        expire_pending_approvals_orm(&transaction, user_id, now).await?;
        require_no_pending_approval_orm(&transaction, user_id).await?;
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        conversation_entity::Entity::update_many()
            .col_expr(conversation_entity::Column::Status, Expr::value("archived"))
            .col_expr(
                conversation_entity::Column::UpdatedAtUnix,
                Expr::value(now_unix),
            )
            .filter(conversation_entity::Column::UserId.eq(user_id))
            .filter(conversation_entity::Column::Status.eq("active"))
            .exec(&transaction)
            .await?;
        let conversation_id = Uuid::new_v4().to_string();
        conversation_entity::Entity::insert(conversation_entity::ActiveModel {
            id: Set(conversation_id.clone()),
            user_id: Set(user_id),
            status: Set("active".to_owned()),
            created_at_unix: Set(now_unix),
            updated_at_unix: Set(now_unix),
        })
        .exec_without_returning(&transaction)
        .await?;
        transaction.commit().await?;
        Ok(conversation_id)
    }

    pub(crate) async fn list_conversations(
        &self,
        user_id: UserId,
        limit: u32,
    ) -> Result<Vec<ConversationSummary>, ConversationError> {
        let user_id = user_id.as_i64();
        let transaction = self.db.begin().await?;
        let rows = conversation_entity::Entity::find()
            .filter(conversation_entity::Column::UserId.eq(user_id))
            .filter(conversation_entity::Column::UserId.in_subquery(active_user_ids()))
            .order_by_desc(conversation_entity::Column::UpdatedAtUnix)
            .order_by_asc(conversation_entity::Column::Id)
            .limit(u64::from(limit))
            .all(&transaction)
            .await?;
        let mut summaries = Vec::with_capacity(rows.len());
        for row in rows {
            let messages = message_entity::Entity::find()
                .filter(message_entity::Column::ConversationId.eq(&row.id))
                .filter(message_entity::Column::UserId.eq(user_id));
            let message_count = messages.clone().count(&transaction).await?;
            let preview: Option<String> = messages
                .filter(message_entity::Column::Role.eq("user"))
                .select_only()
                .column(message_entity::Column::Content)
                .order_by_asc(message_entity::Column::Sequence)
                .into_tuple::<Option<String>>()
                .one(&transaction)
                .await?
                .flatten()
                .map(|content| content.chars().take(80).collect());
            summaries.push(ConversationSummary {
                id: row.id,
                status: ConversationStatus::try_from(row.status.as_str())?,
                message_count: message_count
                    .try_into()
                    .map_err(|_| ConversationError::InvalidStoredValue("message count"))?,
                preview,
                created_at_unix: row.created_at_unix,
                updated_at_unix: row.updated_at_unix,
            });
        }
        transaction.commit().await?;
        Ok(summaries)
    }

    pub(crate) async fn activate_conversation(
        &self,
        user_id: UserId,
        conversation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        expire_pending_approvals_orm(&transaction, user_id, now).await?;
        require_no_pending_approval_orm(&transaction, user_id).await?;
        let user_id = user_id.as_i64();
        let owns_target = conversation_entity::Entity::find_by_id(conversation_id)
            .filter(conversation_entity::Column::UserId.eq(user_id))
            .one(&transaction)
            .await?
            .is_some();
        if !owns_target {
            return Err(ConversationError::NotFound);
        }
        let now_unix = now.timestamp();
        conversation_entity::Entity::update_many()
            .col_expr(conversation_entity::Column::Status, Expr::value("archived"))
            .col_expr(
                conversation_entity::Column::UpdatedAtUnix,
                Expr::value(now_unix),
            )
            .filter(conversation_entity::Column::UserId.eq(user_id))
            .filter(conversation_entity::Column::Status.eq("active"))
            .exec(&transaction)
            .await?;
        conversation_entity::Entity::update_many()
            .col_expr(conversation_entity::Column::Status, Expr::value("active"))
            .col_expr(
                conversation_entity::Column::UpdatedAtUnix,
                Expr::value(now_unix),
            )
            .filter(conversation_entity::Column::Id.eq(conversation_id))
            .filter(conversation_entity::Column::UserId.eq(user_id))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn delete_conversation(
        &self,
        user_id: UserId,
        conversation_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        expire_pending_approvals_orm(&transaction, user_id, now).await?;
        require_no_pending_approval_orm(&transaction, user_id).await?;
        let user_id = user_id.as_i64();
        let mut delete = conversation_entity::Entity::delete_many()
            .filter(conversation_entity::Column::UserId.eq(user_id));
        delete = if let Some(conversation_id) = conversation_id {
            delete.filter(conversation_entity::Column::Id.eq(conversation_id))
        } else {
            delete.filter(conversation_entity::Column::Status.eq("active"))
        };
        let result = delete.exec(&transaction).await?;
        if result.rows_affected == 1 {
            transaction.commit().await?;
            Ok(())
        } else {
            Err(ConversationError::NotFound)
        }
    }

    pub(crate) async fn export_conversations(
        &self,
        user_id: UserId,
        conversation_id: Option<&str>,
    ) -> Result<ConversationExport, ConversationError> {
        let user_id_value = user_id.as_i64();
        let mut transaction = self.pool.begin().await?;
        let size = sqlx::query!(
            r#"
            SELECT
                COALESCE(SUM(length(CAST(messages.content AS BLOB))), 0)
                    AS "content_bytes!: i64",
                COUNT(messages.id) AS "message_count!: i64"
            FROM conversations
            LEFT JOIN messages ON messages.conversation_id = conversations.id
                AND messages.user_id = conversations.user_id
            WHERE conversations.user_id = ?
                AND (? IS NULL OR conversations.id = ?)
            "#,
            user_id_value,
            conversation_id,
            conversation_id,
        )
        .fetch_one(&mut *transaction)
        .await?;
        let invocation_count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(model_invocations.id) AS "count!: i64"
            FROM conversations
            LEFT JOIN model_invocations
                ON model_invocations.conversation_id = conversations.id
                AND model_invocations.user_id = conversations.user_id
            WHERE conversations.user_id = ?
                AND (? IS NULL OR conversations.id = ?)
            "#,
            user_id_value,
            conversation_id,
            conversation_id,
        )
        .fetch_one(&mut *transaction)
        .await?;
        let conversation_count = sqlx::query_scalar!(
            r#"
            SELECT COUNT(id) AS "count!: i64"
            FROM conversations
            WHERE user_id = ?
                AND (? IS NULL OR id = ?)
            "#,
            user_id_value,
            conversation_id,
            conversation_id,
        )
        .fetch_one(&mut *transaction)
        .await?;
        if size.content_bytes > MAX_EXPORT_CONTENT_BYTES
            || size
                .message_count
                .saturating_add(invocation_count)
                .saturating_add(conversation_count)
                > MAX_EXPORT_RECORDS
        {
            return Err(ConversationError::ExportTooLarge);
        }
        let rows = sqlx::query_as!(
            ExportConversationRow,
            r#"
            SELECT conversations.id, conversations.status,
                conversations.created_at_unix, conversations.updated_at_unix
            FROM conversations
            JOIN users ON users.id = conversations.user_id AND users.status = 'active'
            WHERE conversations.user_id = ?
                AND (? IS NULL OR conversations.id = ?)
            ORDER BY conversations.created_at_unix, conversations.id
            "#,
            user_id_value,
            conversation_id,
            conversation_id,
        )
        .fetch_all(&mut *transaction)
        .await?;
        if rows.is_empty() {
            return Err(ConversationError::NotFound);
        }

        let mut conversations = Vec::with_capacity(rows.len());
        for row in rows {
            let message_rows = sqlx::query_as!(
                ExportMessageRow,
                r#"
                SELECT id, sequence, role, content, created_at_unix
                FROM messages
                WHERE user_id = ? AND conversation_id = ?
                ORDER BY sequence
                "#,
                user_id_value,
                row.id,
            )
            .fetch_all(&mut *transaction)
            .await?;
            let invocation_rows = sqlx::query_as!(
                ExportInvocationRow,
                r#"
                SELECT
                    invocations.id,
                    invocations.status,
                    invocations.selected_model_alias,
                    (
                        SELECT rounds.finish_reason
                        FROM model_invocation_rounds AS rounds
                        WHERE rounds.model_invocation_id = invocations.id
                        ORDER BY rounds.round_number DESC
                        LIMIT 1
                    ) AS "finish_reason?: String",
                    (
                        SELECT SUM(rounds.prompt_tokens)
                        FROM model_invocation_rounds AS rounds
                        WHERE rounds.model_invocation_id = invocations.id
                    ) AS "prompt_tokens?: i64",
                    (
                        SELECT SUM(rounds.completion_tokens)
                        FROM model_invocation_rounds AS rounds
                        WHERE rounds.model_invocation_id = invocations.id
                    ) AS "completion_tokens?: i64",
                    (
                        SELECT SUM(rounds.total_tokens)
                        FROM model_invocation_rounds AS rounds
                        WHERE rounds.model_invocation_id = invocations.id
                    ) AS "total_tokens?: i64",
                    invocations.started_at_unix,
                    invocations.completed_at_unix
                FROM model_invocations AS invocations
                WHERE invocations.user_id = ? AND invocations.conversation_id = ?
                ORDER BY invocations.started_at_unix, invocations.attempt_number
                "#,
                user_id_value,
                row.id,
            )
            .fetch_all(&mut *transaction)
            .await?;
            conversations.push(ExportedConversation {
                id: row.id,
                status: ConversationStatus::try_from(row.status.as_str())?,
                created_at_unix: row.created_at_unix,
                updated_at_unix: row.updated_at_unix,
                messages: message_rows
                    .into_iter()
                    .map(ExportedMessage::try_from)
                    .collect::<Result<_, _>>()?,
                invocations: invocation_rows
                    .into_iter()
                    .map(ExportedInvocation::try_from)
                    .collect::<Result<_, _>>()?,
            });
        }

        transaction.commit().await?;
        Ok(ConversationExport { conversations })
    }
}

#[derive(FromQueryResult)]
struct ExistingInboundRow {
    message_id: String,
    conversation_id: String,
    source_payload_sha256: String,
    existing_response: Option<String>,
    existing_attempt_status: Option<String>,
}

struct ApprovalSummaryRow {
    id: String,
    approval_summary: String,
    expires_at_unix: i64,
}

struct ApprovalClaimRow {
    model_invocation_id: String,
    tool_run_id: String,
    provider_tool_call_id: String,
    tool_name: String,
    tool_version: i64,
    risk: String,
    arguments_json: String,
    arguments_sha256: String,
    idempotency_key: String,
    expires_at_unix: i64,
    conversation_id: String,
    input_message_id: String,
    origin_transport: String,
    origin_scope: String,
    origin_operation_id: String,
    origin_payload_sha256: String,
    delivery_transport: String,
    delivery_address: String,
    timezone: String,
}

struct CompletedToolMessageRow {
    result_json: String,
    provider_tool_call_id: String,
}

#[derive(Debug)]
struct ExportConversationRow {
    id: String,
    status: String,
    created_at_unix: i64,
    updated_at_unix: i64,
}

struct ExportMessageRow {
    id: String,
    sequence: i64,
    role: String,
    content: Option<String>,
    created_at_unix: i64,
}

impl TryFrom<ExportMessageRow> for ExportedMessage {
    type Error = ConversationError;

    fn try_from(row: ExportMessageRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            sequence: row
                .sequence
                .try_into()
                .map_err(|_| ConversationError::InvalidStoredValue("message sequence"))?,
            role: ConversationRole::try_from(row.role.as_str())?,
            content: row.content,
            created_at_unix: row.created_at_unix,
        })
    }
}

#[derive(Debug)]
struct ExportInvocationRow {
    id: String,
    status: String,
    selected_model_alias: String,
    finish_reason: Option<String>,
    prompt_tokens: Option<i64>,
    completion_tokens: Option<i64>,
    total_tokens: Option<i64>,
    started_at_unix: i64,
    completed_at_unix: Option<i64>,
}

impl TryFrom<ExportInvocationRow> for ExportedInvocation {
    type Error = ConversationError;

    fn try_from(row: ExportInvocationRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            status: row.status,
            selected_model_alias: row.selected_model_alias,
            finish_reason: row.finish_reason,
            prompt_tokens: optional_u64(row.prompt_tokens, "prompt tokens")?,
            completion_tokens: optional_u64(row.completion_tokens, "completion tokens")?,
            total_tokens: optional_u64(row.total_tokens, "total tokens")?,
            started_at_unix: row.started_at_unix,
            completed_at_unix: row.completed_at_unix,
        })
    }
}

async fn require_active_user_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), ConversationError> {
    let active = crate::entity::user::Entity::find_by_id(user_id.as_i64())
        .filter(crate::entity::user::Column::Status.eq("active"))
        .one(connection)
        .await?;
    if active.is_some() {
        Ok(())
    } else {
        Err(ConversationError::NotFound)
    }
}

async fn require_no_pending_approval_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), ConversationError> {
    let pending = model_invocation::Entity::find()
        .filter(model_invocation::Column::UserId.eq(user_id.as_i64()))
        .filter(model_invocation::Column::Status.eq("awaiting_approval"))
        .one(connection)
        .await?;
    if pending.is_none() {
        Ok(())
    } else {
        Err(ConversationError::PendingApproval)
    }
}

#[derive(FromQueryResult)]
struct ExpiredToolResultRow {
    model_invocation_id: String,
    conversation_id: String,
    result_json: String,
    provider_tool_call_id: String,
}

async fn expire_pending_approvals_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    now: DateTime<Utc>,
) -> Result<(), ConversationError> {
    let user_id = user_id.as_i64();
    let now_unix = now.timestamp();
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
        INSERT OR IGNORE INTO approval_decisions (
            approval_id, user_id, decision, decided_by_identity_id,
            decision_transport, decision_method, decided_at_unix
        )
        SELECT approvals.id, approvals.user_id, 'expired', NULL, 'system', 'expiration', ?
        FROM approvals
        WHERE approvals.user_id = ?
            AND approvals.model_invocation_id IN (
                SELECT invocations.id FROM model_invocations AS invocations
                WHERE invocations.user_id = ? AND invocations.status = 'awaiting_approval'
                    AND EXISTS (
                        SELECT 1 FROM approvals AS expired
                        LEFT JOIN approval_decisions AS decisions
                            ON decisions.approval_id = expired.id
                        WHERE expired.model_invocation_id = invocations.id
                            AND expired.expires_at_unix <= ?
                            AND decisions.approval_id IS NULL
                    )
            )
    "#,
            [
                now_unix.into(),
                user_id.into(),
                user_id.into(),
                now_unix.into(),
            ],
        ))
        .await?;
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
        UPDATE tool_runs
        SET status = 'expired', result_json = '{"error":{"code":"approval_expired"}}',
            completed_at_unix = ?
        WHERE user_id = ? AND status = 'awaiting_approval'
            AND EXISTS (
                SELECT 1 FROM approvals
                JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
                WHERE approvals.tool_run_id = tool_runs.id
                    AND approval_decisions.decision = 'expired'
            )
    "#,
            [now_unix.into(), user_id.into()],
        ))
        .await?;
    let expired_results = ExpiredToolResultRow::find_by_statement(
        Statement::from_sql_and_values(DbBackend::Sqlite, r#"
            SELECT tool_runs.model_invocation_id, tool_runs.conversation_id,
                tool_runs.result_json, message_tool_calls.provider_tool_call_id
            FROM tool_runs
            JOIN message_tool_calls ON message_tool_calls.id = tool_runs.message_tool_call_id
            JOIN model_invocation_rounds
                ON model_invocation_rounds.id = tool_runs.model_invocation_round_id
            WHERE tool_runs.user_id = ?
                AND tool_runs.status IN ('succeeded', 'failed', 'rejected', 'expired', 'outcome_unknown')
                AND EXISTS (
                    SELECT 1 FROM approvals
                    JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
                    WHERE approvals.model_invocation_id = tool_runs.model_invocation_id
                        AND approval_decisions.decision = 'expired'
                )
                AND NOT EXISTS (
                    SELECT 1 FROM messages
                    WHERE messages.model_invocation_id = tool_runs.model_invocation_id
                        AND messages.tool_call_id = message_tool_calls.provider_tool_call_id
                )
            ORDER BY model_invocation_rounds.round_number, tool_runs.ordinal
        "#, [user_id.into()]),
    ).all(connection).await?;
    for result in expired_results {
        let sequence = next_sequence_orm(connection, &result.conversation_id).await?;
        message_entity::Entity::insert(message_entity::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(user_id),
            conversation_id: Set(result.conversation_id),
            model_invocation_id: Set(Some(result.model_invocation_id)),
            sequence: Set(sequence),
            role: Set("tool".to_owned()),
            content: Set(Some(result.result_json)),
            tool_call_id: Set(Some(result.provider_tool_call_id)),
            source_transport: Set(None),
            source_scope: Set(None),
            source_operation_id: Set(None),
            source_payload_sha256: Set(None),
            created_at_unix: Set(now_unix),
        })
        .exec_without_returning(connection)
        .await?;
    }
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
        UPDATE model_invocations
        SET status = 'failed', failure_kind = 'approval_expired', completed_at_unix = ?
        WHERE user_id = ? AND status = 'awaiting_approval'
            AND EXISTS (
                SELECT 1 FROM approvals
                JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
                WHERE approvals.model_invocation_id = model_invocations.id
                    AND approval_decisions.decision = 'expired'
            )
    "#,
            [now_unix.into(), user_id.into()],
        ))
        .await?;
    Ok(())
}

async fn next_sequence_orm<C: ConnectionTrait>(
    connection: &C,
    conversation_id: &str,
) -> Result<i64, ConversationError> {
    Ok(message_entity::Entity::find()
        .filter(message_entity::Column::ConversationId.eq(conversation_id))
        .order_by_desc(message_entity::Column::Sequence)
        .one(connection)
        .await?
        .map_or(1, |message| message.sequence + 1))
}

async fn require_active_user(
    connection: &mut SqliteConnection,
    user_id: UserId,
) -> Result<(), ConversationError> {
    let user_id = user_id.as_i64();
    let active = sqlx::query_scalar!(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id = ? AND status = 'active') AS \"active!\"",
        user_id,
    )
    .fetch_one(connection)
    .await?;
    if active != 0 {
        Ok(())
    } else {
        Err(ConversationError::NotFound)
    }
}

async fn expire_pending_approvals(
    connection: &mut SqliteConnection,
    user_id: UserId,
    now: DateTime<Utc>,
) -> Result<(), ConversationError> {
    let user_id = user_id.as_i64();
    let now_unix = now.timestamp();
    sqlx::query!(
        r#"
        INSERT OR IGNORE INTO approval_decisions (
            approval_id, user_id, decision, decided_by_identity_id,
            decision_transport, decision_method, decided_at_unix
        )
        SELECT approvals.id, approvals.user_id, 'expired', NULL, 'system', 'expiration', ?
        FROM approvals
        WHERE approvals.user_id = ?
            AND approvals.model_invocation_id IN (
                SELECT invocations.id
                FROM model_invocations AS invocations
                WHERE invocations.user_id = ? AND invocations.status = 'awaiting_approval'
                    AND EXISTS (
                        SELECT 1
                        FROM approvals AS expired
                        LEFT JOIN approval_decisions AS decisions
                            ON decisions.approval_id = expired.id
                        WHERE expired.model_invocation_id = invocations.id
                            AND expired.expires_at_unix <= ?
                            AND decisions.approval_id IS NULL
                    )
            )
        "#,
        now_unix,
        user_id,
        user_id,
        now_unix,
    )
    .execute(&mut *connection)
    .await?;
    sqlx::query!(
        r#"
        UPDATE tool_runs
        SET status = 'expired', result_json = '{"error":{"code":"approval_expired"}}',
            completed_at_unix = ?
        WHERE user_id = ? AND status = 'awaiting_approval'
            AND EXISTS (
                SELECT 1 FROM approvals
                JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
                WHERE approvals.tool_run_id = tool_runs.id
                    AND approval_decisions.decision = 'expired'
            )
        "#,
        now_unix,
        user_id,
    )
    .execute(&mut *connection)
    .await?;
    let expired_results = sqlx::query!(
        r#"
        SELECT
            tool_runs.model_invocation_id,
            tool_runs.conversation_id,
            tool_runs.result_json AS "result_json!: String",
            message_tool_calls.provider_tool_call_id
        FROM tool_runs
        JOIN message_tool_calls ON message_tool_calls.id = tool_runs.message_tool_call_id
        JOIN model_invocation_rounds ON model_invocation_rounds.id = tool_runs.model_invocation_round_id
        WHERE tool_runs.user_id = ?
            AND tool_runs.status IN ('succeeded', 'failed', 'rejected', 'expired', 'outcome_unknown')
            AND EXISTS (
                SELECT 1 FROM approvals
                JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
                WHERE approvals.model_invocation_id = tool_runs.model_invocation_id
                    AND approval_decisions.decision = 'expired'
            )
            AND NOT EXISTS (
                SELECT 1 FROM messages
                WHERE messages.model_invocation_id = tool_runs.model_invocation_id
                    AND messages.tool_call_id = message_tool_calls.provider_tool_call_id
            )
        ORDER BY model_invocation_rounds.round_number, tool_runs.ordinal
        "#,
        user_id,
    )
    .fetch_all(&mut *connection)
    .await?;
    for result in expired_results {
        let sequence = next_sequence(connection, &result.conversation_id).await?;
        let message_id = Uuid::new_v4().to_string();
        sqlx::query!(
            r#"
            INSERT INTO messages (
                id, user_id, conversation_id, model_invocation_id, sequence,
                role, content, tool_call_id, created_at_unix
            )
            VALUES (?, ?, ?, ?, ?, 'tool', ?, ?, ?)
            "#,
            message_id,
            user_id,
            result.conversation_id,
            result.model_invocation_id,
            sequence,
            result.result_json,
            result.provider_tool_call_id,
            now_unix,
        )
        .execute(&mut *connection)
        .await?;
    }
    sqlx::query!(
        r#"
        UPDATE model_invocations
        SET status = 'failed', failure_kind = 'approval_expired', completed_at_unix = ?
        WHERE user_id = ? AND status = 'awaiting_approval'
            AND EXISTS (
                SELECT 1 FROM approvals
                JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
                WHERE approvals.model_invocation_id = model_invocations.id
                    AND approval_decisions.decision = 'expired'
            )
        "#,
        now_unix,
        user_id,
    )
    .execute(&mut *connection)
    .await?;
    Ok(())
}

async fn next_sequence(
    connection: &mut SqliteConnection,
    conversation_id: &str,
) -> Result<i64, ConversationError> {
    Ok(sqlx::query_scalar!(
        r#"
        SELECT COALESCE(MAX(sequence), 0) + 1 AS "sequence!"
        FROM messages
        WHERE conversation_id = ?
        "#,
        conversation_id,
    )
    .fetch_one(connection)
    .await?)
}

fn optional_i64(value: Option<u64>, field: &'static str) -> Result<Option<i64>, ConversationError> {
    value
        .map(|value| {
            value
                .try_into()
                .map_err(|_| ConversationError::InvalidStoredValue(field))
        })
        .transpose()
}

fn optional_u64(value: Option<i64>, field: &'static str) -> Result<Option<u64>, ConversationError> {
    value
        .map(|value| {
            value
                .try_into()
                .map_err(|_| ConversationError::InvalidStoredValue(field))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use crate::{
        conversation::InvocationOrigin,
        identity::IdentityStore,
        storage::connect_with_options,
        transport::{
            ExternalId, OperationId, SourceEvent, Transport, test_delivery_target, test_principal,
        },
    };
    use chrono::{TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use super::{ConversationStore, InvocationPlan, RoundSuccess};
    use crate::conversation::{ConversationError, ConversationRole, ConversationStatus};

    #[tokio::test]
    async fn persists_isolated_conversation_lifecycle() {
        let (_directory, store, _identities, admin, member) = test_store().await;
        let first = store
            .append_inbound(
                admin.id,
                &source("10", "First message"),
                "First message",
                timestamp(),
            )
            .await
            .unwrap();
        let conflict = store
            .append_inbound(
                admin.id,
                &source("10", "Changed duplicate"),
                "Changed duplicate",
                timestamp(),
            )
            .await
            .expect_err("changed duplicate should conflict");

        assert!(matches!(conflict, ConversationError::IdempotencyConflict));
        assert!(
            store
                .list_conversations(member.id, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store
                .activate_conversation(member.id, &first.conversation_id, timestamp())
                .await,
            Err(ConversationError::NotFound)
        ));
        assert!(matches!(
            store
                .delete_conversation(member.id, Some(&first.conversation_id), timestamp())
                .await,
            Err(ConversationError::NotFound)
        ));
        assert!(matches!(
            store
                .export_conversations(member.id, Some(&first.conversation_id))
                .await,
            Err(ConversationError::NotFound)
        ));

        let second_id = store.new_conversation(admin.id, timestamp()).await.unwrap();
        let history = store.list_conversations(admin.id, 10).await.unwrap();
        assert_eq!(history.len(), 2);
        let active = history.iter().find(|item| item.id == second_id).unwrap();
        let archived = history
            .iter()
            .find(|item| item.id == first.conversation_id)
            .unwrap();
        assert_eq!(active.status, ConversationStatus::Active);
        assert_eq!(archived.status, ConversationStatus::Archived);
        assert_eq!(archived.message_count, 1);
        assert_eq!(archived.preview.as_deref(), Some("First message"));

        store
            .activate_conversation(admin.id, &first.conversation_id, timestamp())
            .await
            .unwrap();
        let history = store.list_conversations(admin.id, 10).await.unwrap();
        assert_eq!(
            history
                .iter()
                .find(|item| item.id == first.conversation_id)
                .unwrap()
                .status,
            ConversationStatus::Active
        );
    }

    #[tokio::test]
    async fn records_success_and_reuses_completed_duplicate_without_reinvoking() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        sqlx::query("UPDATE user_settings SET memory_inference_enabled = 1 WHERE user_id = ?")
            .bind(admin.id.as_i64())
            .execute(&store.pool)
            .await
            .unwrap();
        let inbound = store
            .append_inbound(admin.id, &source("10", "Hello"), "Hello", timestamp())
            .await
            .unwrap();
        let invocation = store
            .begin_invocation(
                admin.id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
                &origin("10", "Hello"),
                timestamp(),
            )
            .await
            .unwrap();
        let (round_id, _) = store
            .begin_round(admin.id, &invocation, timestamp())
            .await
            .unwrap();
        let round = store
            .complete_round(
                admin.id,
                &invocation,
                &round_id,
                &RoundSuccess {
                    text: Some("Hello back"),
                    tool_calls: &[],
                    actual_provider_model_id: Some("actual-model"),
                    provider_request_id: Some("request-1"),
                    finish_reason: "stop",
                    prompt_tokens: Some(10),
                    completion_tokens: Some(2),
                    total_tokens: Some(12),
                    provider_cost: Some(0.01),
                },
                timestamp(),
            )
            .await
            .unwrap();
        store
            .complete_invocation(
                admin.id,
                &invocation,
                &round.assistant_message_id,
                Some(crate::memory::EXTRACTOR_VERSION),
                timestamp(),
            )
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM memory_extraction_jobs WHERE source_message_id = ? AND extractor_version = ?"
            )
            .bind(&inbound.message_id)
            .bind(crate::memory::EXTRACTOR_VERSION)
            .fetch_one(&store.pool)
            .await
            .unwrap(),
            1
        );
        assert!(
            store
                .complete_invocation(
                    admin.id,
                    &invocation,
                    &round.assistant_message_id,
                    Some(crate::memory::EXTRACTOR_VERSION),
                    timestamp(),
                )
                .await
                .is_err()
        );
        let duplicate = store
            .append_inbound(admin.id, &source("10", "Hello"), "Hello", timestamp())
            .await
            .unwrap();
        let next = store
            .append_inbound(
                admin.id,
                &source("11", "Follow up"),
                "Follow up",
                timestamp(),
            )
            .await
            .unwrap();
        let context = store
            .context_messages(admin.id, &next.conversation_id, &next.message_id)
            .await
            .unwrap();
        let export = store
            .export_conversations(admin.id, Some(&inbound.conversation_id))
            .await
            .unwrap();
        let actual_model = sqlx::query_scalar::<_, Option<String>>(
            "SELECT actual_provider_model_id FROM model_invocation_rounds WHERE model_invocation_id = ?",
        )
        .bind(invocation)
        .fetch_one(&store.pool)
        .await
        .unwrap();
        let user_export = serde_json::to_string(&export).unwrap();

        assert_eq!(duplicate.existing_response.as_deref(), Some("Hello back"));
        assert_eq!(context.len(), 3);
        assert_eq!(context[0].role, ConversationRole::User);
        assert_eq!(context[1].role, ConversationRole::Assistant);
        assert_eq!(context[2].content.as_deref(), Some("Follow up"));
        assert_eq!(export.conversations[0].messages.len(), 3);
        assert_eq!(export.conversations[0].invocations.len(), 1);
        assert_eq!(actual_model.as_deref(), Some("actual-model"));
        assert!(!user_export.contains("actual-model"));
        assert!(!user_export.contains("request-1"));
        assert_eq!(
            export.conversations[0].invocations[0].total_tokens,
            Some(12)
        );
    }

    #[tokio::test]
    async fn completion_does_not_enqueue_when_disabled_or_unconfigured_and_never_backfills() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        let (disabled_invocation, disabled_output) =
            completed_round(&store, admin.id, "disabled", "disabled input").await;
        store
            .complete_invocation(
                admin.id,
                &disabled_invocation,
                &disabled_output,
                Some(crate::memory::EXTRACTOR_VERSION),
                timestamp(),
            )
            .await
            .unwrap();
        assert_eq!(extraction_job_count(&store).await, 0);

        sqlx::query("UPDATE user_settings SET memory_inference_enabled = 1 WHERE user_id = ?")
            .bind(admin.id.as_i64())
            .execute(&store.pool)
            .await
            .unwrap();
        assert_eq!(extraction_job_count(&store).await, 0);

        let (unconfigured_invocation, unconfigured_output) =
            completed_round(&store, admin.id, "unconfigured", "unconfigured input").await;
        store
            .complete_invocation(
                admin.id,
                &unconfigured_invocation,
                &unconfigured_output,
                None,
                timestamp(),
            )
            .await
            .unwrap();
        assert_eq!(extraction_job_count(&store).await, 0);

        let failed = store
            .append_inbound(
                admin.id,
                &source("failed", "failed input"),
                "failed input",
                timestamp(),
            )
            .await
            .unwrap();
        let failed_invocation = store
            .begin_invocation(
                admin.id,
                &failed.conversation_id,
                &failed.message_id,
                &plan(),
                &origin("failed", "failed input"),
                timestamp(),
            )
            .await
            .unwrap();
        store
            .fail_invocation(admin.id, &failed_invocation, "test", None, timestamp())
            .await
            .unwrap();
        assert_eq!(extraction_job_count(&store).await, 0);
    }

    #[tokio::test]
    async fn prevents_duplicate_attempts_recovers_restart_and_cascades_deletion() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        let inbound = store
            .append_inbound(admin.id, &source("10", "Hello"), "Hello", timestamp())
            .await
            .unwrap();
        let first_attempt = store
            .begin_invocation(
                admin.id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
                &origin("10", "Hello"),
                timestamp(),
            )
            .await
            .unwrap();
        let concurrent = store
            .begin_invocation(
                admin.id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
                &origin("10", "Hello"),
                timestamp(),
            )
            .await
            .expect_err("running attempt should not be superseded");
        assert!(matches!(concurrent, ConversationError::TurnInProgress));
        assert_eq!(store.recover_interrupted(timestamp()).await.unwrap(), 1);
        let retry = store
            .begin_invocation(
                admin.id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
                &origin("10", "Hello"),
                timestamp(),
            )
            .await
            .expect_err("same Telegram message should require an explicit retry");
        assert!(matches!(retry, ConversationError::PreviousTurnFailed));
        let failed_status =
            sqlx::query_scalar::<_, String>("SELECT status FROM model_invocations WHERE id = ?")
                .bind(first_attempt)
                .fetch_one(&store.pool)
                .await
                .unwrap();
        let export = store
            .export_conversations(admin.id, Some(&inbound.conversation_id))
            .await
            .unwrap();

        assert_eq!(failed_status, "failed");
        assert_eq!(export.conversations[0].invocations.len(), 1);
        assert_eq!(export.conversations[0].invocations[0].status, "failed");

        store
            .delete_conversation(admin.id, Some(&inbound.conversation_id), timestamp())
            .await
            .unwrap();
        assert!(matches!(
            store.export_conversations(admin.id, None).await,
            Err(ConversationError::NotFound)
        ));
    }

    #[tokio::test]
    async fn serializes_concurrent_message_sequences() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        let first_source = source("10", "First");
        let second_source = source("11", "Second");
        let first = store.append_inbound(admin.id, &first_source, "First", timestamp());
        let second = store.append_inbound(admin.id, &second_source, "Second", timestamp());
        let (first, second) = tokio::join!(first, second);
        let first = first.unwrap();
        let second = second.unwrap();
        assert_eq!(first.conversation_id, second.conversation_id);

        let export = store
            .export_conversations(admin.id, Some(&first.conversation_id))
            .await
            .unwrap();
        assert_eq!(export.conversations[0].messages.len(), 2);
        assert_eq!(export.conversations[0].messages[0].sequence, 1);
        assert_eq!(export.conversations[0].messages[1].sequence, 2);
    }

    #[tokio::test]
    async fn shares_one_active_conversation_across_fake_transports() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        let http = FakeAdapter::new("http", "request-session");
        let cli = FakeAdapter::new("cli", "terminal-session");
        let first_event = http.event("550e8400-e29b-41d4-a716-446655440000", "First");
        let second_event = cli.event("6ba7b810-9dad-41d1-80b4-00c04fd430c8", "Second");

        let first = store
            .append_inbound(admin.id, &first_event, "First", timestamp())
            .await
            .unwrap();
        let second = store
            .append_inbound(admin.id, &second_event, "Second", timestamp())
            .await
            .unwrap();

        assert_eq!(first.conversation_id, second.conversation_id);
        let history = store.list_conversations(admin.id, 10).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].message_count, 2);
    }

    #[tokio::test]
    async fn persists_conversations_across_reconnect() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options.clone()).await.unwrap();
        let admin = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("1"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let store = ConversationStore::new(pool.clone());
        let inbound = store
            .append_inbound(
                admin.id,
                &source("10", "Persistent"),
                "Persistent",
                timestamp(),
            )
            .await
            .unwrap();
        pool.close().await;

        let reopened = ConversationStore::new(connect_with_options(options).await.unwrap());
        let export = reopened
            .export_conversations(admin.id, Some(&inbound.conversation_id))
            .await
            .unwrap();

        assert_eq!(
            export.conversations[0].messages[0].content.as_deref(),
            Some("Persistent")
        );
    }

    #[tokio::test]
    async fn rejects_oversized_export_before_materializing_messages() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        let content = "x".repeat((super::MAX_EXPORT_CONTENT_BYTES + 1) as usize);
        store
            .append_inbound(admin.id, &source("10", &content), &content, timestamp())
            .await
            .unwrap();

        let error = store
            .export_conversations(admin.id, None)
            .await
            .expect_err("oversized export should fail during preflight");

        assert!(matches!(error, ConversationError::ExportTooLarge));
    }

    async fn test_store() -> (
        tempfile::TempDir,
        ConversationStore,
        IdentityStore,
        crate::identity::User,
        crate::identity::User,
    ) {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let identities = IdentityStore::new(pool.clone());
        let admin = identities
            .bootstrap_admin(&test_principal("1"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let invite = identities
            .create_invite(admin.id, timestamp())
            .await
            .unwrap();
        let member = identities
            .redeem_invite(
                &test_principal("2"),
                &invite.token,
                chrono_tz::UTC,
                timestamp(),
            )
            .await
            .unwrap();
        (
            directory,
            ConversationStore::new(pool),
            identities,
            admin,
            member,
        )
    }

    async fn completed_round(
        store: &ConversationStore,
        user_id: crate::identity::UserId,
        operation: &str,
        content: &str,
    ) -> (String, String) {
        let inbound = store
            .append_inbound(user_id, &source(operation, content), content, timestamp())
            .await
            .unwrap();
        let invocation = store
            .begin_invocation(
                user_id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
                &origin(operation, content),
                timestamp(),
            )
            .await
            .unwrap();
        let (round_id, _) = store
            .begin_round(user_id, &invocation, timestamp())
            .await
            .unwrap();
        let round = store
            .complete_round(
                user_id,
                &invocation,
                &round_id,
                &RoundSuccess {
                    text: Some("output"),
                    tool_calls: &[],
                    actual_provider_model_id: None,
                    provider_request_id: None,
                    finish_reason: "stop",
                    prompt_tokens: None,
                    completion_tokens: None,
                    total_tokens: None,
                    provider_cost: None,
                },
                timestamp(),
            )
            .await
            .unwrap();
        (invocation, round.assistant_message_id)
    }

    async fn extraction_job_count(store: &ConversationStore) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_extraction_jobs")
            .fetch_one(&store.pool)
            .await
            .unwrap()
    }

    fn plan() -> InvocationPlan<'static> {
        InvocationPlan {
            selected_model_alias: "default",
            requested_model_id: "model",
            context_window_tokens: 8_192,
            estimated_input_tokens: 100,
            requested_output_tokens: 2_048,
            included_message_count: 2,
        }
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).single().unwrap()
    }

    fn source(operation_id: &str, content: &str) -> SourceEvent {
        SourceEvent::new(
            Transport::new("test").unwrap(),
            ExternalId::new("scope").unwrap(),
            OperationId::new(operation_id).unwrap(),
            content.as_bytes(),
        )
    }

    struct FakeAdapter {
        transport: Transport,
        scope: ExternalId,
    }

    impl FakeAdapter {
        fn new(transport: &str, scope: &str) -> Self {
            Self {
                transport: Transport::new(transport).unwrap(),
                scope: ExternalId::new(scope).unwrap(),
            }
        }

        fn event(&self, operation_id: &str, content: &str) -> SourceEvent {
            SourceEvent::new(
                self.transport.clone(),
                self.scope.clone(),
                OperationId::new(operation_id).unwrap(),
                content.as_bytes(),
            )
        }
    }

    fn origin(operation_id: &str, content: &str) -> InvocationOrigin {
        InvocationOrigin {
            source: source(operation_id, content),
            delivery_target: test_delivery_target("original"),
            timezone: chrono_tz::UTC,
        }
    }
}
