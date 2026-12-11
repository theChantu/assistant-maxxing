use chrono::{DateTime, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    FromQueryResult, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, SqliteTransactionMode,
    Statement, TransactionOptions, TransactionTrait, sea_query::Expr,
};
#[cfg(test)]
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{
    entity::{
        approval, conversation as conversation_entity, conversation_summary, memory_extraction_job,
        message as message_entity, message_tool_call, model_invocation, model_invocation_round,
        model_invocation_summary, query::active_user_ids, tool_run, user_setting,
    },
    identity::UserId,
    transport::{DeliveryTarget, ExternalId, SourceEvent, Transport},
};

use super::{
    ApprovalAuditEvent, ApprovalDecision, ApprovalProvenance, ApprovalSummary, ClaimedApproval,
    ContextMessage, ContextSummary, ConversationContext, ConversationError, ConversationExport,
    ConversationRole, ConversationStatus, ConversationSummary, ExportedConversation,
    ExportedConversationSummary, ExportedInvocation, ExportedMessage, InvocationOrigin,
    InvocationPlan, InvocationResume, RoundSuccess, StoredInbound, StoredRound, StoredToolRun,
    ToolRunOutcome,
};

const MAX_EXPORT_CONTENT_BYTES: i64 = 8 * 1024 * 1024;
const MAX_EXPORT_RECORDS: i64 = 10_000;
const APPROVAL_MAX_ATTEMPTS: i64 = 5;
const APPROVAL_AUDIT_RETENTION_DAYS: i64 = 90;
const APPROVAL_AUDIT_LIMIT: i64 = 100;

#[derive(Clone, Debug)]
pub(crate) struct ConversationStore {
    #[cfg(test)]
    pub(super) pool: SqlitePool,
    db: DatabaseConnection,
    meaning: crate::recall::Recall,
}

impl ConversationStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self {
            db,
            #[cfg(test)]
            pool: SqlitePool::connect_lazy("sqlite::memory:")
                .expect("test placeholder pool URL is valid"),
            meaning: crate::recall::Recall::default(),
        }
    }

    /// Also finds history by meaning once `meaning`'s model has loaded.
    pub(crate) fn with_recall(mut self, meaning: crate::recall::Recall) -> Self {
        self.meaning = meaning;
        self
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
            #[cfg(test)]
            pool,
            meaning: crate::recall::Recall::default(),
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
                model_invocations.id AS existing_invocation_id,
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
                existing_invocation_id: existing.existing_invocation_id,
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
            existing_invocation_id: None,
            existing_attempt_status: None,
        })
    }

    pub(crate) async fn recover_interrupted(
        &self,
        now: DateTime<Utc>,
    ) -> Result<u64, ConversationError> {
        let now_unix = now.timestamp();
        let now_unix_ms = now.timestamp_millis();
        let transaction = self.begin_immediate().await?;
        let interrupted_approvals =
            InterruptedApprovalRow::find_by_statement(Statement::from_string(
                DbBackend::Sqlite,
                r#"
                SELECT executions.approval_id, executions.user_id, executions.tool_run_id,
                    approvals.model_invocation_id, executions.attempt_count
                FROM approval_executions AS executions
                JOIN approvals ON approvals.id = executions.approval_id
                    AND approvals.user_id = executions.user_id
                WHERE executions.status = 'running'
                ORDER BY executions.updated_at_unix, executions.approval_id
                "#
                .to_owned(),
            ))
            .all(&transaction)
            .await?;
        for interrupted in interrupted_approvals {
            transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    r#"
                    UPDATE approval_executions
                    SET status = 'outcome_unknown', claim_token = NULL, claimed_at_unix = NULL,
                        failure_kind = 'interrupted', updated_at_unix = ?, terminal_at_unix = ?
                    WHERE approval_id = ? AND user_id = ? AND status = 'running'
                    "#,
                    [
                        now_unix.into(),
                        now_unix.into(),
                        interrupted.approval_id.clone().into(),
                        interrupted.user_id.into(),
                    ],
                ))
                .await?;
            transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    r#"
                    UPDATE tool_runs
                    SET status = 'outcome_unknown',
                        result_json = '{"error":{"code":"interrupted"}}',
                        failure_kind = 'interrupted', completed_at_unix = ?
                    WHERE id = ? AND user_id = ? AND status = 'running'
                    "#,
                    [
                        now_unix.into(),
                        interrupted.tool_run_id.clone().into(),
                        interrupted.user_id.into(),
                    ],
                ))
                .await?;
            insert_approval_event(
                &transaction,
                ApprovalEventInsert {
                    approval_id: &interrupted.approval_id,
                    user_id: interrupted.user_id,
                    tool_run_id: &interrupted.tool_run_id,
                    invocation_id: &interrupted.model_invocation_id,
                    event_type: "outcome_unknown",
                    actor_identity_id: None,
                    actor_transport: "system",
                    actor_method: "restart_recovery",
                    attempt_number: Some(interrupted.attempt_count),
                    failure_kind: Some("interrupted"),
                    occurred_at_unix: now_unix,
                },
            )
            .await?;
        }
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE tool_runs
            SET status = 'outcome_unknown', result_json = '{"error":{"code":"interrupted"}}',
                failure_kind = 'interrupted', completed_at_unix = ?
            WHERE status = 'running'
                AND NOT EXISTS (
                    SELECT 1 FROM approval_executions
                    WHERE approval_executions.tool_run_id = tool_runs.id
                )
            "#,
                [now_unix.into()],
            ))
            .await?;
        model_invocation_round::Entity::update_many()
            .col_expr(
                model_invocation_round::Column::Status,
                Expr::value("failed"),
            )
            .col_expr(
                model_invocation_round::Column::FailureKind,
                Expr::value("interrupted"),
            )
            .col_expr(
                model_invocation_round::Column::CompletedAtUnix,
                Expr::value(now_unix),
            )
            .col_expr(
                model_invocation_round::Column::CompletedAtUnixMs,
                Expr::value(now_unix_ms),
            )
            .filter(model_invocation_round::Column::Status.eq("running"))
            .exec(&transaction)
            .await?;
        let result = model_invocation::Entity::update_many()
            .col_expr(model_invocation::Column::Status, Expr::value("failed"))
            .col_expr(
                model_invocation::Column::FailureKind,
                Expr::value("interrupted"),
            )
            .col_expr(
                model_invocation::Column::CompletedAtUnix,
                Expr::value(now_unix),
            )
            .filter(model_invocation::Column::Status.eq("running"))
            .exec(&transaction)
            .await?;
        let recovered_results = RecoveredToolResultRow::find_by_statement(Statement::from_string(
            DbBackend::Sqlite, r#"
            SELECT
                tool_runs.user_id,
                tool_runs.model_invocation_id,
                tool_runs.conversation_id,
                tool_runs.result_json,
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
            "#.to_owned(),
        )).all(&transaction).await?;
        for recovered in recovered_results {
            let sequence = next_sequence_orm(&transaction, &recovered.conversation_id).await?;
            message_entity::Entity::insert(message_entity::ActiveModel {
                id: Set(Uuid::new_v4().to_string()),
                user_id: Set(recovered.user_id),
                conversation_id: Set(recovered.conversation_id),
                model_invocation_id: Set(Some(recovered.model_invocation_id)),
                sequence: Set(sequence),
                role: Set("tool".to_owned()),
                content: Set(Some(recovered.result_json)),
                tool_call_id: Set(Some(recovered.provider_tool_call_id)),
                source_transport: Set(None),
                source_scope: Set(None),
                source_operation_id: Set(None),
                source_payload_sha256: Set(None),
                created_at_unix: Set(now_unix),
            })
            .exec_without_returning(&transaction)
            .await?;
        }
        let stranded = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE model_invocations
            SET status = 'failed', failure_kind = 'interrupted', completed_at_unix = ?
            WHERE status = 'awaiting_approval'
                AND NOT EXISTS (
                    SELECT 1 FROM tool_runs
                    WHERE tool_runs.model_invocation_id = model_invocations.id
                        AND tool_runs.user_id = model_invocations.user_id
                        AND tool_runs.status IN ('awaiting_approval', 'running')
                )
            "#,
                [now_unix.into()],
            ))
            .await?;
        prune_approval_events(&transaction, now_unix).await?;
        transaction.commit().await?;
        Ok(result.rows_affected + stranded.rows_affected())
    }

    pub(crate) async fn context_messages(
        &self,
        user_id: UserId,
        conversation_id: &str,
        through_message_id: &str,
    ) -> Result<ConversationContext, ConversationError> {
        let user_id = user_id.as_i64();
        let transaction = self.db.begin().await?;
        let through = message_entity::Entity::find_by_id(through_message_id)
            .filter(message_entity::Column::UserId.eq(user_id))
            .filter(message_entity::Column::ConversationId.eq(conversation_id))
            .one(&transaction)
            .await?
            .ok_or(ConversationError::NotFound)?;
        let summary = conversation_summary::Entity::find_by_id(conversation_id)
            .filter(conversation_summary::Column::UserId.eq(user_id))
            .one(&transaction)
            .await?
            .map(context_summary)
            .transpose()?;
        let mut query = message_entity::Entity::find()
            .filter(message_entity::Column::UserId.eq(user_id))
            .filter(message_entity::Column::ConversationId.eq(conversation_id))
            .filter(message_entity::Column::Sequence.lte(through.sequence))
            .order_by_desc(message_entity::Column::Sequence);
        if let Some(summary) = summary.as_ref() {
            query = query
                .filter(message_entity::Column::Sequence.gt(i64::from(summary.through_sequence)));
        }
        let rows = query
            .limit(super::context::MAX_HISTORY_MESSAGES as u64 + 1)
            .all(&transaction)
            .await?;
        if rows.is_empty() {
            return Err(ConversationError::NotFound);
        }

        let messages = self
            .hydrate_context_messages(&transaction, user_id, rows)
            .await?;
        transaction.commit().await?;
        Ok(ConversationContext { summary, messages })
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

    #[cfg(test)]
    pub(crate) async fn begin_invocation(
        &self,
        user_id: UserId,
        conversation_id: &str,
        input_message_id: &str,
        plan: &InvocationPlan<'_>,
        origin: &InvocationOrigin,
        now: DateTime<Utc>,
    ) -> Result<String, ConversationError> {
        self.begin_attempt(
            user_id,
            conversation_id,
            input_message_id,
            plan,
            origin,
            now,
            Attempt::First,
        )
        .await
    }

    /// Starts answering a user message. Only an owner's retry may follow a failed attempt; a
    /// redelivered message must not be answered twice.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn begin_attempt(
        &self,
        user_id: UserId,
        conversation_id: &str,
        input_message_id: &str,
        plan: &InvocationPlan<'_>,
        origin: &InvocationOrigin,
        now: DateTime<Utc>,
        attempt: Attempt,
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
            Some("failed") if attempt == Attempt::Retry => {}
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
        if let Some(summary) = plan.summary {
            model_invocation_summary::Entity::insert(model_invocation_summary::ActiveModel {
                model_invocation_id: Set(invocation_id.clone()),
                user_id: Set(user_id_value),
                conversation_id: Set(conversation_id.to_owned()),
                through_sequence: Set(i64::from(summary.through_sequence)),
                version: Set(i64::from(summary.version)),
                content_snapshot: Set(summary.content.clone()),
            })
            .exec_without_returning(&transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(invocation_id)
    }

    /// Clears the way to answer a user message again: removes everything after it, and any
    /// attempt still waiting on it, leaving failed attempts as history. Without an id, the
    /// latest user message is used. The message must be in the active conversation.
    pub(crate) async fn rewind_for_retry(
        &self,
        user_id: UserId,
        message_id: Option<&str>,
    ) -> Result<UserMessage, ConversationError> {
        let transaction = self.begin_immediate().await?;
        let message = active_user_message(&transaction, user_id, message_id).await?;
        remove_from(
            &transaction,
            user_id,
            &message.conversation_id,
            message.sequence + 1,
        )
        .await?;
        model_invocation::Entity::delete_many()
            .filter(model_invocation::Column::UserId.eq(user_id.as_i64()))
            .filter(model_invocation::Column::InputMessageId.eq(&message.id))
            .filter(model_invocation::Column::Status.ne("failed"))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(message)
    }

    /// Removes a user message and everything after it from the active conversation.
    pub(crate) async fn revert(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<UserMessage, ConversationError> {
        let transaction = self.begin_immediate().await?;
        let message = active_user_message(&transaction, user_id, Some(message_id)).await?;
        remove_from(
            &transaction,
            user_id,
            &message.conversation_id,
            message.sequence,
        )
        .await?;
        transaction.commit().await?;
        Ok(message)
    }

    /// The stored user message for an inbound event, if it was recorded.
    pub(crate) async fn inbound_message_id(
        &self,
        user_id: UserId,
        source: &SourceEvent,
    ) -> Result<Option<String>, ConversationError> {
        Ok(message_entity::Entity::find()
            .filter(message_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(message_entity::Column::Role.eq("user"))
            .filter(message_entity::Column::SourceTransport.eq(source.transport.as_str()))
            .filter(message_entity::Column::SourceScope.eq(source.scope.as_str()))
            .filter(message_entity::Column::SourceOperationId.eq(source.operation_id.as_str()))
            .filter(message_entity::Column::SourcePayloadSha256.eq(source.payload_sha256()))
            .one(&self.db)
            .await?
            .map(|message| message.id))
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
        if round_number > i64::from(super::MAX_TOOL_ROUNDS) {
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
            cached_prompt_tokens: Set(None),
            failure_kind: Set(None),
            http_status: Set(None),
            started_at_unix: Set(now_unix),
            started_at_unix_ms: Set(now.timestamp_millis()),
            completed_at_unix: Set(None),
            completed_at_unix_ms: Set(None),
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
        let transaction = self.begin_immediate().await?;
        let user_id_value = user_id.as_i64();
        let invocation = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .filter(model_invocation::Column::Status.eq("running"))
            .one(&transaction)
            .await?
            .ok_or(ConversationError::NotFound)?;
        let owns_round = model_invocation_round::Entity::find_by_id(round_id)
            .filter(model_invocation_round::Column::ModelInvocationId.eq(invocation_id))
            .filter(model_invocation_round::Column::UserId.eq(user_id_value))
            .filter(model_invocation_round::Column::Status.eq("running"))
            .one(&transaction)
            .await?
            .is_some();
        if !owns_round {
            return Err(ConversationError::NotFound);
        }
        let call_count = i64::try_from(success.tool_calls.len())
            .map_err(|_| ConversationError::ToolLimitExceeded)?;
        if call_count > 4 || invocation.total_tool_calls + call_count > 8 {
            return Err(ConversationError::ToolLimitExceeded);
        }
        let sequence = next_sequence_orm(&transaction, &invocation.conversation_id).await?;
        let assistant_message_id = Uuid::new_v4().to_string();
        let now_unix = now.timestamp();
        message_entity::Entity::insert(message_entity::ActiveModel {
            id: Set(assistant_message_id.clone()),
            user_id: Set(user_id_value),
            conversation_id: Set(invocation.conversation_id.clone()),
            model_invocation_id: Set(Some(invocation_id.to_owned())),
            sequence: Set(sequence),
            role: Set("assistant".to_owned()),
            content: Set(success.text.map(str::to_owned)),
            tool_call_id: Set(None),
            source_transport: Set(None),
            source_scope: Set(None),
            source_operation_id: Set(None),
            source_payload_sha256: Set(None),
            created_at_unix: Set(now_unix),
        })
        .exec_without_returning(&transaction)
        .await?;
        let mut tool_runs = Vec::with_capacity(success.tool_calls.len());
        let mut requires_approval = false;
        for (ordinal, call) in success.tool_calls.iter().enumerate() {
            let ordinal =
                i64::try_from(ordinal).map_err(|_| ConversationError::ToolLimitExceeded)?;
            let message_tool_call_id = Uuid::new_v4().to_string();
            message_tool_call::Entity::insert(message_tool_call::ActiveModel {
                id: Set(message_tool_call_id.clone()),
                user_id: Set(user_id_value),
                conversation_id: Set(invocation.conversation_id.clone()),
                model_invocation_id: Set(invocation_id.to_owned()),
                assistant_message_id: Set(assistant_message_id.clone()),
                ordinal: Set(ordinal),
                provider_tool_call_id: Set(call.provider_call_id.clone()),
                tool_name: Set(call.name.clone()),
                arguments_json: Set(call.canonical_arguments.clone()),
                created_at_unix: Set(now_unix),
            })
            .exec_without_returning(&transaction)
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
            tool_run::Entity::insert(tool_run::ActiveModel {
                id: Set(tool_run_id.clone()),
                user_id: Set(user_id_value),
                conversation_id: Set(invocation.conversation_id.clone()),
                model_invocation_id: Set(invocation_id.to_owned()),
                model_invocation_round_id: Set(round_id.to_owned()),
                message_tool_call_id: Set(message_tool_call_id),
                ordinal: Set(ordinal),
                tool_name: Set(call.name.clone()),
                tool_version: Set(tool_version),
                risk: Set(risk.to_owned()),
                arguments_sha256: Set(call.arguments_hash.clone()),
                idempotency_key: Set(idempotency_key.clone()),
                status: Set(status.to_owned()),
                result_json: Set(None),
                failure_kind: Set(None),
                created_at_unix: Set(now_unix),
                started_at_unix: Set(started_at_unix),
                completed_at_unix: Set(None),
            })
            .exec_without_returning(&transaction)
            .await?;
            if let Some(summary) = call.approval_summary.as_deref() {
                let approval_id = Uuid::new_v4().to_string();
                let expires_at_unix = now_unix + 30 * 60;
                approval::Entity::insert(approval::ActiveModel {
                    id: Set(approval_id.clone()),
                    user_id: Set(user_id_value),
                    conversation_id: Set(invocation.conversation_id.clone()),
                    model_invocation_id: Set(invocation_id.to_owned()),
                    tool_run_id: Set(tool_run_id.clone()),
                    provider_tool_call_id: Set(call.provider_call_id.clone()),
                    tool_name: Set(call.name.clone()),
                    tool_version: Set(tool_version),
                    risk: Set(risk.to_owned()),
                    arguments_json: Set(call.canonical_arguments.clone()),
                    arguments_sha256: Set(call.arguments_hash.clone()),
                    approval_summary: Set(summary.to_owned()),
                    idempotency_key: Set(idempotency_key.clone()),
                    expires_at_unix: Set(expires_at_unix),
                    created_at_unix: Set(now_unix),
                })
                .exec_without_returning(&transaction)
                .await?;
                insert_approval_event(
                    &transaction,
                    ApprovalEventInsert {
                        approval_id: &approval_id,
                        user_id: user_id_value,
                        tool_run_id: &tool_run_id,
                        invocation_id,
                        event_type: "created",
                        actor_identity_id: None,
                        actor_transport: "system",
                        actor_method: "creation",
                        attempt_number: None,
                        failure_kind: None,
                        occurred_at_unix: now_unix,
                    },
                )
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
        let cached_prompt_tokens =
            optional_i64(success.cached_prompt_tokens, "cached prompt tokens")?;
        model_invocation_round::Entity::update_many()
            .col_expr(
                model_invocation_round::Column::Status,
                Expr::value("succeeded"),
            )
            .col_expr(
                model_invocation_round::Column::AssistantMessageId,
                Expr::value(&assistant_message_id),
            )
            .col_expr(
                model_invocation_round::Column::ActualProviderModelId,
                Expr::value(success.actual_provider_model_id),
            )
            .col_expr(
                model_invocation_round::Column::ProviderRequestId,
                Expr::value(success.provider_request_id),
            )
            .col_expr(
                model_invocation_round::Column::FinishReason,
                Expr::value(success.finish_reason),
            )
            .col_expr(
                model_invocation_round::Column::PromptTokens,
                Expr::value(prompt_tokens),
            )
            .col_expr(
                model_invocation_round::Column::CompletionTokens,
                Expr::value(completion_tokens),
            )
            .col_expr(
                model_invocation_round::Column::TotalTokens,
                Expr::value(total_tokens),
            )
            .col_expr(
                model_invocation_round::Column::ProviderCost,
                Expr::value(success.provider_cost),
            )
            .col_expr(
                model_invocation_round::Column::CachedPromptTokens,
                Expr::value(cached_prompt_tokens),
            )
            .col_expr(
                model_invocation_round::Column::CompletedAtUnix,
                Expr::value(now_unix),
            )
            .col_expr(
                model_invocation_round::Column::CompletedAtUnixMs,
                Expr::value(now.timestamp_millis()),
            )
            .filter(model_invocation_round::Column::Id.eq(round_id))
            .filter(model_invocation_round::Column::ModelInvocationId.eq(invocation_id))
            .filter(model_invocation_round::Column::UserId.eq(user_id_value))
            .filter(model_invocation_round::Column::Status.eq("running"))
            .exec(&transaction)
            .await?;
        let invocation_status = if requires_approval {
            "awaiting_approval"
        } else {
            "running"
        };
        let total_tool_calls = invocation.total_tool_calls + call_count;
        model_invocation::Entity::update_many()
            .col_expr(
                model_invocation::Column::TotalToolCalls,
                Expr::value(total_tool_calls),
            )
            .col_expr(
                model_invocation::Column::Status,
                Expr::value(invocation_status),
            )
            .filter(model_invocation::Column::Id.eq(invocation_id))
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .filter(model_invocation::Column::Status.eq("running"))
            .exec(&transaction)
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
        let transaction = self.begin_immediate().await?;
        let user_id_value = user_id.as_i64();
        let invocation = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .filter(model_invocation::Column::Status.is_in(["running", "awaiting_approval"]))
            .one(&transaction)
            .await?
            .ok_or(ConversationError::NotFound)?;
        let now_unix = now.timestamp();
        for outcome in outcomes {
            let status = if outcome.failure_kind.is_some() {
                "failed"
            } else {
                "succeeded"
            };
            let result = tool_run::Entity::update_many()
                .col_expr(tool_run::Column::Status, Expr::value(status))
                .col_expr(
                    tool_run::Column::ResultJson,
                    Expr::value(&outcome.result_json),
                )
                .col_expr(
                    tool_run::Column::FailureKind,
                    Expr::value(outcome.failure_kind),
                )
                .col_expr(tool_run::Column::CompletedAtUnix, Expr::value(now_unix))
                .filter(tool_run::Column::Id.eq(&outcome.tool_run_id))
                .filter(tool_run::Column::UserId.eq(user_id_value))
                .filter(tool_run::Column::ModelInvocationId.eq(invocation_id))
                .filter(tool_run::Column::Status.eq("running"))
                .exec(&transaction)
                .await?;
            if result.rows_affected != 1 {
                return Err(ConversationError::NotFound);
            }
            if invocation.status == "awaiting_approval" {
                continue;
            }
            let sequence = next_sequence_orm(&transaction, &invocation.conversation_id).await?;
            message_entity::Entity::insert(message_entity::ActiveModel {
                id: Set(Uuid::new_v4().to_string()),
                user_id: Set(user_id_value),
                conversation_id: Set(invocation.conversation_id.clone()),
                model_invocation_id: Set(Some(invocation_id.to_owned())),
                sequence: Set(sequence),
                role: Set("tool".to_owned()),
                content: Set(Some(outcome.result_json.clone())),
                tool_call_id: Set(Some(outcome.provider_tool_call_id.clone())),
                source_transport: Set(None),
                source_scope: Set(None),
                source_operation_id: Set(None),
                source_payload_sha256: Set(None),
                created_at_unix: Set(now_unix),
            })
            .exec_without_returning(&transaction)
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
        summaries_available: bool,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        if extractor_version.is_some_and(|value| value.trim().is_empty() || value.len() > 128) {
            return Err(ConversationError::InvalidStoredValue(
                "memory extractor version",
            ));
        }
        let transaction = self.begin_immediate().await?;
        let user_id_value = user_id.as_i64();
        let invocation = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .filter(model_invocation::Column::Status.eq("running"))
            .one(&transaction)
            .await?
            .ok_or(ConversationError::NotFound)?;
        let now_unix = now.timestamp();
        let result = model_invocation::Entity::update_many()
            .col_expr(
                model_invocation::Column::OutputMessageId,
                Expr::value(output_message_id),
            )
            .col_expr(model_invocation::Column::Status, Expr::value("succeeded"))
            .col_expr(
                model_invocation::Column::CompletedAtUnix,
                Expr::value(now_unix),
            )
            .filter(model_invocation::Column::Id.eq(invocation_id))
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .filter(model_invocation::Column::Status.eq("running"))
            .exec(&transaction)
            .await?;
        if result.rows_affected != 1 {
            return Err(ConversationError::NotFound);
        }
        if let Some(extractor_version) = extractor_version {
            let enabled = user_setting::Entity::find_by_id(user_id_value)
                .one(&transaction)
                .await?
                .is_some_and(|settings| settings.memory_inference_enabled != 0);
            let valid_input = message_entity::Entity::find_by_id(&invocation.input_message_id)
                .filter(message_entity::Column::UserId.eq(user_id_value))
                .filter(message_entity::Column::ConversationId.eq(&invocation.conversation_id))
                .filter(message_entity::Column::Role.eq("user"))
                .one(&transaction)
                .await?
                .is_some();
            let exists = memory_extraction_job::Entity::find()
                .filter(
                    memory_extraction_job::Column::SourceMessageId.eq(&invocation.input_message_id),
                )
                .filter(memory_extraction_job::Column::ExtractorVersion.eq(extractor_version))
                .one(&transaction)
                .await?
                .is_some();
            if enabled && valid_input && !exists {
                memory_extraction_job::Entity::insert(memory_extraction_job::ActiveModel {
                    id: Set(Uuid::new_v4().to_string()),
                    user_id: Set(user_id_value),
                    conversation_id: Set(invocation.conversation_id.clone()),
                    source_message_id: Set(invocation.input_message_id.clone()),
                    extractor_version: Set(extractor_version.to_owned()),
                    status: Set("pending".to_owned()),
                    attempt_count: Set(0),
                    claim_token: Set(None),
                    created_at_unix: Set(now_unix),
                    claimed_at_unix: Set(None),
                    next_retry_at_unix: Set(Some(now_unix)),
                    terminal_at_unix: Set(None),
                    failure_kind: Set(None),
                })
                .exec_without_returning(&transaction)
                .await?;
            }
        }
        if summaries_available {
            enqueue_summary_job_orm(
                &transaction,
                user_id_value,
                &invocation.conversation_id,
                output_message_id,
                now_unix,
            )
            .await?;
        }
        conversation_entity::Entity::update_many()
            .col_expr(
                conversation_entity::Column::UpdatedAtUnix,
                Expr::value(now_unix),
            )
            .filter(conversation_entity::Column::Id.eq(invocation.conversation_id))
            .filter(conversation_entity::Column::UserId.eq(user_id_value))
            .exec(&transaction)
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
            .col_expr(
                model_invocation_round::Column::CompletedAtUnixMs,
                Expr::value(now.timestamp_millis()),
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
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        expire_pending_approvals_orm(&transaction, user_id, now).await?;
        let user_id = user_id.as_i64();
        let rows = ApprovalSummaryRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT approvals.id, approvals.approval_summary, approvals.expires_at_unix,
                CASE WHEN approval_decisions.approval_id IS NULL THEN 'pending_decision'
                    ELSE approval_executions.status END AS status
            FROM approvals
            JOIN users ON users.id = approvals.user_id AND users.status = 'active'
            LEFT JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
            LEFT JOIN approval_executions ON approval_executions.approval_id = approvals.id
            WHERE approvals.user_id = ? AND (
                approval_decisions.approval_id IS NULL
                OR approval_executions.status IN ('pending', 'running', 'retry_wait')
            )
            ORDER BY approvals.created_at_unix, approvals.id
            "#,
            [user_id.into()],
        ))
        .all(&transaction)
        .await?;
        transaction.commit().await?;

        Ok(rows
            .into_iter()
            .map(|row| ApprovalSummary {
                id: row.id,
                summary: row.approval_summary,
                expires_at_unix: row.expires_at_unix,
                status: row.status,
            })
            .collect())
    }

    pub(crate) async fn approval_audit(
        &self,
        requester: UserId,
        all_users: bool,
        days: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<ApprovalAuditEvent>, ConversationError> {
        if !(1..=30).contains(&days) {
            return Err(ConversationError::InvalidAuditWindow);
        }
        let requester_id = requester.as_i64();
        let requester_row = crate::entity::user::Entity::find_by_id(requester_id)
            .filter(crate::entity::user::Column::Status.eq("active"))
            .one(&self.db)
            .await?
            .ok_or(ConversationError::NotFound)?;
        if all_users && requester_row.role != "admin" {
            return Err(crate::identity::IdentityError::Forbidden.into());
        }
        let owner_filter = (!all_users).then_some(requester_id);
        let cutoff = now.timestamp() - i64::from(days) * 86_400;
        let rows = ApprovalAuditRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT events.sequence, events.user_id AS owner_id, events.approval_id,
                events.tool_run_id, events.model_invocation_id, events.event_type,
                events.actor_transport, events.actor_method, events.attempt_number,
                events.failure_kind, events.occurred_at_unix
            FROM approval_events AS events
            WHERE (? IS NULL OR events.user_id = ?) AND events.occurred_at_unix >= ?
            ORDER BY events.occurred_at_unix DESC, events.sequence DESC
            LIMIT ?
            "#,
            [
                owner_filter.into(),
                owner_filter.into(),
                cutoff.into(),
                APPROVAL_AUDIT_LIMIT.into(),
            ],
        ))
        .all(&self.db)
        .await?;
        rows.into_iter().map(ApprovalAuditEvent::try_from).collect()
    }

    pub(crate) async fn claim_approval(
        &self,
        user_id: UserId,
        approval_id: &str,
        decision: ApprovalDecision,
        provenance: &ApprovalProvenance,
        now: DateTime<Utc>,
    ) -> Result<ClaimedApproval, ConversationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        expire_pending_approvals_orm(&transaction, user_id, now).await?;
        let user_id_value = user_id.as_i64();
        let row = ApprovalClaimRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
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
                approval_decisions.decision,
                approval_executions.attempt_count,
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
            LEFT JOIN approval_executions ON approval_executions.approval_id = approvals.id
            WHERE approvals.id = ? AND approvals.user_id = ?
            "#,
            [approval_id.into(), user_id_value.into()],
        ))
        .one(&transaction)
        .await?
        .ok_or(ConversationError::ApprovalUnavailable)?;
        let now_unix = now.timestamp();
        let decision_value = if let Some(existing) = row.decision.as_deref() {
            let matches_request = matches!(
                (existing, decision),
                ("approved", ApprovalDecision::Approve) | ("rejected", ApprovalDecision::Reject)
            );
            if !matches_request {
                return Err(ConversationError::ApprovalUnavailable);
            }
            existing
        } else if now_unix >= row.expires_at_unix {
            "expired"
        } else if decision == ApprovalDecision::Approve {
            "approved"
        } else {
            "rejected"
        };
        let approved = decision_value == "approved";
        if row.decision.is_none() {
            let (identity_id, decision_transport, decision_method) = if decision_value == "expired"
            {
                (None, "system", "expiration")
            } else {
                (
                    Some(provenance.identity_id.as_str()),
                    provenance.transport.as_str(),
                    provenance.method.as_str(),
                )
            };
            let identity_id = identity_id.map(str::to_owned);
            let inserted = transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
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
                    [
                        approval_id.into(),
                        user_id_value.into(),
                        decision_value.into(),
                        identity_id.clone().into(),
                        decision_transport.into(),
                        decision_method.into(),
                        now_unix.into(),
                        identity_id.clone().into(),
                        identity_id.clone().into(),
                        user_id_value.into(),
                        decision_transport.into(),
                    ],
                ))
                .await?;
            if inserted.rows_affected() != 1 {
                return Err(ConversationError::ApprovalUnavailable);
            }
            insert_approval_event(
                &transaction,
                ApprovalEventInsert {
                    approval_id,
                    user_id: user_id_value,
                    tool_run_id: &row.tool_run_id,
                    invocation_id: &row.model_invocation_id,
                    event_type: decision_value,
                    actor_identity_id: identity_id.as_deref(),
                    actor_transport: decision_transport,
                    actor_method: decision_method,
                    attempt_number: None,
                    failure_kind: None,
                    occurred_at_unix: now_unix,
                },
            )
            .await?;
            if approved {
                let execution_insert = transaction
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        r#"
                    INSERT INTO approval_executions (
                        approval_id, user_id, tool_run_id, status, attempt_count,
                        created_at_unix, updated_at_unix
                    ) VALUES (?, ?, ?, 'pending', 0, ?, ?)
                    "#,
                        [
                            approval_id.into(),
                            user_id_value.into(),
                            row.tool_run_id.clone().into(),
                            now_unix.into(),
                            now_unix.into(),
                        ],
                    ))
                    .await?;
                if execution_insert.rows_affected() != 1 {
                    return Err(ConversationError::ApprovalUnavailable);
                }
            } else {
                let (tool_status, result_json) = if decision_value == "expired" {
                    ("expired", "{\"error\":{\"code\":\"approval_expired\"}}")
                } else {
                    ("rejected", "{\"error\":{\"code\":\"approval_rejected\"}}")
                };
                let tool = transaction
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        r#"
                    UPDATE tool_runs
                    SET status = ?, result_json = ?, completed_at_unix = ?
                    WHERE id = ? AND user_id = ? AND status = 'awaiting_approval'
                    "#,
                        [
                            tool_status.into(),
                            result_json.into(),
                            now_unix.into(),
                            row.tool_run_id.clone().into(),
                            user_id_value.into(),
                        ],
                    ))
                    .await?;
                if tool.rows_affected() != 1 {
                    return Err(ConversationError::ApprovalUnavailable);
                }
            }
        }

        let mut execute = false;
        let mut claim_token = None;
        let mut attempt_number = row.attempt_count;
        if approved {
            if row.decision.is_some() && row.attempt_count.is_none() {
                return Err(ConversationError::InvalidStoredValue("approval execution"));
            }
            let token = Uuid::new_v4().to_string();
            let claimed = transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    r#"
                UPDATE approval_executions
                SET status = 'running', attempt_count = attempt_count + 1,
                    claim_token = ?, claimed_at_unix = ?, next_retry_at_unix = NULL,
                    failure_kind = NULL, updated_at_unix = ?
                WHERE approval_id = ? AND user_id = ? AND attempt_count < ?
                    AND (status = 'pending'
                        OR (status = 'retry_wait' AND next_retry_at_unix <= ?))
                "#,
                    [
                        token.clone().into(),
                        now_unix.into(),
                        now_unix.into(),
                        approval_id.into(),
                        user_id_value.into(),
                        APPROVAL_MAX_ATTEMPTS.into(),
                        now_unix.into(),
                    ],
                ))
                .await?;
            if claimed.rows_affected() == 1 {
                let execution = ApprovalExecutionRow::find_by_statement(
                    Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "SELECT attempt_count FROM approval_executions WHERE approval_id = ? AND user_id = ?",
                        [approval_id.into(), user_id_value.into()],
                    ),
                )
                .one(&transaction)
                .await?
                .ok_or(ConversationError::ApprovalUnavailable)?;
                attempt_number = Some(execution.attempt_count);
                let tool = transaction
                    .execute_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        r#"
                    UPDATE tool_runs
                    SET status = 'running', result_json = NULL, failure_kind = NULL,
                        started_at_unix = ?, completed_at_unix = NULL
                    WHERE id = ? AND user_id = ? AND status = 'awaiting_approval'
                    "#,
                        [
                            now_unix.into(),
                            row.tool_run_id.clone().into(),
                            user_id_value.into(),
                        ],
                    ))
                    .await?;
                if tool.rows_affected() != 1 {
                    return Err(ConversationError::ApprovalUnavailable);
                }
                insert_approval_event(
                    &transaction,
                    ApprovalEventInsert {
                        approval_id,
                        user_id: user_id_value,
                        tool_run_id: &row.tool_run_id,
                        invocation_id: &row.model_invocation_id,
                        event_type: "execution_started",
                        actor_identity_id: None,
                        actor_transport: "system",
                        actor_method: "executor",
                        attempt_number,
                        failure_kind: None,
                        occurred_at_unix: now_unix,
                    },
                )
                .await?;
                execute = true;
                claim_token = Some(token);
            }
        }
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
            approval_id: approval_id.to_owned(),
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
            execute,
            claim_token,
            attempt_number: attempt_number
                .map(|value| value.try_into())
                .transpose()
                .map_err(|_| ConversationError::InvalidStoredValue("approval attempt"))?,
        })
    }

    pub(crate) async fn complete_approved_tool(
        &self,
        user_id: UserId,
        claim: &ClaimedApproval,
        outcome: &ToolRunOutcome,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let user_id_value = user_id.as_i64();
        let now_unix = now.timestamp();
        let status = match outcome.failure_kind {
            None => "succeeded",
            Some("timeout") => "outcome_unknown",
            Some(_) => "failed",
        };
        let claim_token = claim
            .claim_token
            .as_deref()
            .ok_or(ConversationError::ApprovalUnavailable)?;
        let transaction = self.begin_immediate().await?;
        let execution = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE approval_executions
            SET status = ?, claim_token = NULL, claimed_at_unix = NULL,
                failure_kind = ?, updated_at_unix = ?, terminal_at_unix = ?
            WHERE approval_id = ? AND user_id = ? AND status = 'running' AND claim_token = ?
            "#,
                [
                    status.into(),
                    outcome.failure_kind.into(),
                    now_unix.into(),
                    now_unix.into(),
                    claim.approval_id.clone().into(),
                    user_id_value.into(),
                    claim_token.into(),
                ],
            ))
            .await?;
        if execution.rows_affected() != 1 {
            return Err(ConversationError::ApprovalUnavailable);
        }
        let tool = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE tool_runs
            SET status = ?, result_json = ?, failure_kind = ?, completed_at_unix = ?
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
                [
                    status.into(),
                    outcome.result_json.clone().into(),
                    outcome.failure_kind.into(),
                    now_unix.into(),
                    outcome.tool_run_id.clone().into(),
                    user_id_value.into(),
                ],
            ))
            .await?;
        if tool.rows_affected() != 1 {
            return Err(ConversationError::ApprovalUnavailable);
        }
        insert_approval_event(
            &transaction,
            ApprovalEventInsert {
                approval_id: &claim.approval_id,
                user_id: user_id_value,
                tool_run_id: &claim.tool_run_id,
                invocation_id: &claim.invocation_id,
                event_type: match status {
                    "succeeded" => "execution_succeeded",
                    "outcome_unknown" => "outcome_unknown",
                    _ => "execution_failed",
                },
                actor_identity_id: None,
                actor_transport: "system",
                actor_method: "executor",
                attempt_number: claim.attempt_number.map(i64::from),
                failure_kind: outcome.failure_kind,
                occurred_at_unix: now_unix,
            },
        )
        .await?;
        prune_approval_events(&transaction, now_unix).await?;
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn retry_approved_tool(
        &self,
        user_id: UserId,
        claim: &ClaimedApproval,
        failure_kind: &'static str,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let user_id_value = user_id.as_i64();
        let now_unix = now.timestamp();
        let attempt = claim
            .attempt_number
            .ok_or(ConversationError::ApprovalUnavailable)?;
        let claim_token = claim
            .claim_token
            .as_deref()
            .ok_or(ConversationError::ApprovalUnavailable)?;
        if i64::from(attempt) >= APPROVAL_MAX_ATTEMPTS {
            return Err(ConversationError::ApprovalUnavailable);
        }
        let next_retry_at = now_unix + approval_retry_delay(i64::from(attempt));
        let transaction = self.begin_immediate().await?;
        let execution = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE approval_executions
            SET status = 'retry_wait', claim_token = NULL, claimed_at_unix = NULL,
                next_retry_at_unix = ?, failure_kind = ?, updated_at_unix = ?
            WHERE approval_id = ? AND user_id = ? AND status = 'running' AND claim_token = ?
            "#,
                [
                    next_retry_at.into(),
                    failure_kind.into(),
                    now_unix.into(),
                    claim.approval_id.clone().into(),
                    user_id_value.into(),
                    claim_token.into(),
                ],
            ))
            .await?;
        if execution.rows_affected() != 1 {
            return Err(ConversationError::ApprovalUnavailable);
        }
        let tool = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE tool_runs
            SET status = 'awaiting_approval', result_json = NULL, failure_kind = NULL,
                started_at_unix = NULL, completed_at_unix = NULL
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
                [claim.tool_run_id.clone().into(), user_id_value.into()],
            ))
            .await?;
        if tool.rows_affected() != 1 {
            return Err(ConversationError::ApprovalUnavailable);
        }
        insert_approval_event(
            &transaction,
            ApprovalEventInsert {
                approval_id: &claim.approval_id,
                user_id: user_id_value,
                tool_run_id: &claim.tool_run_id,
                invocation_id: &claim.invocation_id,
                event_type: "retry_scheduled",
                actor_identity_id: None,
                actor_transport: "system",
                actor_method: "executor",
                attempt_number: Some(i64::from(attempt)),
                failure_kind: Some(failure_kind),
                occurred_at_unix: now_unix,
            },
        )
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn resume_ready_invocation(
        &self,
        user_id: UserId,
        invocation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<InvocationResume>, ConversationError> {
        let transaction = self.begin_immediate().await?;
        let user_id_value = user_id.as_i64();
        let invocation = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .filter(model_invocation::Column::Status.eq("awaiting_approval"))
            .one(&transaction)
            .await?
            .ok_or(ConversationError::ApprovalUnavailable)?;
        let unfinished = ExistsRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT EXISTS(
                SELECT 1 FROM tool_runs
                WHERE model_invocation_id = ? AND user_id = ?
                    AND status IN ('awaiting_approval', 'running')
            ) AS value
            "#,
            [invocation_id.into(), user_id_value.into()],
        ))
        .one(&transaction)
        .await?
        .ok_or(ConversationError::ApprovalUnavailable)?
        .value;
        if unfinished != 0 {
            transaction.commit().await?;
            return Ok(None);
        }
        let rows = CompletedToolMessageRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite, r#"
            SELECT
                tool_runs.result_json,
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
            [invocation_id.into(), user_id_value.into()],
        )).all(&transaction).await?;
        let now_unix = now.timestamp();
        for row in rows {
            let sequence = next_sequence_orm(&transaction, &invocation.conversation_id).await?;
            message_entity::Entity::insert(message_entity::ActiveModel {
                id: Set(Uuid::new_v4().to_string()),
                user_id: Set(user_id_value),
                conversation_id: Set(invocation.conversation_id.clone()),
                model_invocation_id: Set(Some(invocation_id.to_owned())),
                sequence: Set(sequence),
                role: Set("tool".to_owned()),
                content: Set(Some(row.result_json)),
                tool_call_id: Set(Some(row.provider_tool_call_id)),
                source_transport: Set(None),
                source_scope: Set(None),
                source_operation_id: Set(None),
                source_payload_sha256: Set(None),
                created_at_unix: Set(now_unix),
            })
            .exec_without_returning(&transaction)
            .await?;
        }
        model_invocation::Entity::update_many()
            .col_expr(model_invocation::Column::Status, Expr::value("running"))
            .filter(model_invocation::Column::Id.eq(invocation_id))
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .filter(model_invocation::Column::Status.eq("awaiting_approval"))
            .exec(&transaction)
            .await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            INSERT INTO approval_events (
                approval_id, user_id, tool_run_id, model_invocation_id, event_type,
                actor_identity_id, actor_transport, actor_method, attempt_number,
                failure_kind, occurred_at_unix
            )
            SELECT approvals.id, approvals.user_id, approvals.tool_run_id,
                approvals.model_invocation_id, 'invocation_resumed', NULL,
                'system', 'resume', NULL, NULL, ?
            FROM approvals
            JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
            WHERE approvals.model_invocation_id = ? AND approvals.user_id = ?
            "#,
                [now_unix.into(), invocation_id.into(), user_id_value.into()],
            ))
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

    /// Reconstruct selectable replies from the persisted, owner-scoped tool
    /// result, including on transport retries and approval resumption.
    pub(crate) async fn rename_choices(
        &self,
        user_id: UserId,
        invocation_id: &str,
    ) -> Result<Vec<(String, String)>, ConversationError> {
        #[derive(serde::Deserialize)]
        struct Selection {
            choices: Vec<(String, String)>,
        }
        let runs = tool_run::Entity::find()
            .filter(tool_run::Column::UserId.eq(user_id.as_i64()))
            .filter(tool_run::Column::ModelInvocationId.eq(invocation_id))
            .filter(tool_run::Column::ToolName.eq("rename_project"))
            .order_by_asc(tool_run::Column::Ordinal)
            .all(&self.db)
            .await?;
        Ok(runs
            .into_iter()
            .filter_map(|run| serde_json::from_str::<Selection>(&run.result_json?).ok())
            .flat_map(|result| result.choices)
            .collect())
    }

    pub(crate) async fn invocation_context_messages(
        &self,
        user_id: UserId,
        invocation_id: &str,
    ) -> Result<ConversationContext, ConversationError> {
        let user_id = user_id.as_i64();
        let transaction = self.db.begin().await?;
        let invocation = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id))
            .one(&transaction)
            .await?;
        let (summary, rows) = if let Some(invocation) = invocation {
            let summary = model_invocation_summary::Entity::find_by_id(invocation_id)
                .filter(model_invocation_summary::Column::UserId.eq(user_id))
                .filter(
                    model_invocation_summary::Column::ConversationId
                        .eq(&invocation.conversation_id),
                )
                .one(&transaction)
                .await?
                .map(invocation_summary)
                .transpose()?;
            let mut query = message_entity::Entity::find()
                .filter(message_entity::Column::UserId.eq(user_id))
                .filter(message_entity::Column::ConversationId.eq(invocation.conversation_id))
                .order_by_desc(message_entity::Column::Sequence);
            if let Some(summary) = summary.as_ref() {
                query = query.filter(
                    message_entity::Column::Sequence.gt(i64::from(summary.through_sequence)),
                );
            }
            let rows = query
                .limit(super::context::MAX_HISTORY_MESSAGES as u64 + 1)
                .all(&transaction)
                .await?;
            (summary, rows)
        } else {
            (None, Vec::new())
        };
        let messages = self
            .hydrate_context_messages(&transaction, user_id, rows)
            .await?;
        transaction.commit().await?;
        Ok(ConversationContext { summary, messages })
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

    /// Messages containing the search phrase, newest first, then (once the embedding model has
    /// loaded) messages close to it in meaning, marked related, in the slots left. Every match
    /// passes the same project and date filters.
    pub(crate) async fn search_history(
        &self,
        user_id: UserId,
        search: &super::search::HistorySearch,
        exclude_message_id: Option<&str>,
    ) -> Result<Vec<super::search::HistoryMatch>, ConversationError> {
        let mut matches = self
            .phrase_matches(user_id, search, exclude_message_id)
            .await?;
        let room = (super::search::MAX_MATCHES as usize).saturating_sub(matches.len());
        let Some(phrase) = search.phrase.as_deref().filter(|_| room > 0) else {
            return Ok(matches);
        };
        let Some(meaning) = self.meaning.query_vector(phrase).await else {
            return Ok(matches);
        };
        let found: std::collections::HashSet<String> =
            matches.iter().map(|hit| hit.message_id.clone()).collect();
        let mut related: Vec<(super::search::HistoryMatch, f32)> = self
            .similar_messages(user_id, search, exclude_message_id, &meaning)
            .await?
            .into_iter()
            .filter(|(hit, similarity)| {
                *similarity >= meaning.min_similarity && !found.contains(&hit.message_id)
            })
            .collect();
        related.sort_by(|left, right| right.1.total_cmp(&left.1));
        matches.extend(related.into_iter().take(room).map(|(hit, _)| hit));
        Ok(matches)
    }

    /// The owner's messages within the filters that have a current vector from `meaning`'s
    /// model, with their similarity to it: the nearest few found by sqlite-vec, or, within a
    /// project (which a nearest-neighbour query cannot filter by), all of the project's messages.
    pub(crate) async fn similar_messages(
        &self,
        user_id: UserId,
        search: &super::search::HistorySearch,
        exclude_message_id: Option<&str>,
        meaning: &crate::recall::QueryVector,
    ) -> Result<Vec<(super::search::HistoryMatch, f32)>, ConversationError> {
        match search.project {
            None => {
                self.nearest_messages(user_id, search, exclude_message_id, meaning)
                    .await
            }
            Some(project) => {
                self.project_messages_by_meaning(
                    user_id,
                    project,
                    search,
                    exclude_message_id,
                    meaning,
                )
                .await
            }
        }
    }

    /// The owner's messages nearest to `meaning` within the dates, found inside SQLite.
    async fn nearest_messages(
        &self,
        user_id: UserId,
        search: &super::search::HistorySearch,
        exclude_message_id: Option<&str>,
        meaning: &crate::recall::QueryVector,
    ) -> Result<Vec<(super::search::HistoryMatch, f32)>, ConversationError> {
        // A nearest-neighbour query allows only comparisons, so open dates become wide bounds.
        let rows =
            super::search::NearestMessage::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            WITH nearest AS (
                SELECT rowid, distance FROM message_vectors
                WHERE embedding MATCH ?1 AND k = ?5 AND user_id = ?2
                    AND created_at_unix >= ?3 AND created_at_unix < ?4
            )
            SELECT m.id AS message_id, m.conversation_id,
                   datetime(m.created_at_unix, 'unixepoch') AS date_utc, m.role,
                   substr(m.content, 1, 180) AS excerpt, 1 AS related, nearest.distance
            FROM nearest
            JOIN messages m ON m.rowid = nearest.rowid
            JOIN message_embeddings e ON e.message_id = m.id AND e.model = ?6
            WHERE EXISTS (SELECT 1 FROM users WHERE id = ?2 AND status = 'active')
              AND m.role IN ('user', 'assistant') AND m.content IS NOT NULL AND m.id IS NOT ?7
            ORDER BY nearest.distance
            "#,
                [
                    crate::recall::vector::encode(&meaning.vector).into(),
                    user_id.as_i64().into(),
                    search.from.map_or(i64::MIN, |at| at.timestamp()).into(),
                    search.to.map_or(i64::MAX, |at| at.timestamp()).into(),
                    super::search::NEAREST_CANDIDATES.into(),
                    meaning.model.clone().into(),
                    exclude_message_id.into(),
                ],
            ))
            .all(&self.db)
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.hit, 1.0 - row.distance as f32))
            .collect())
    }

    /// A project's messages within the dates, each with its similarity to `meaning`. A project's
    /// exchanges are the messages of its attached conversations and the messages its notes cite.
    async fn project_messages_by_meaning(
        &self,
        user_id: UserId,
        project: crate::project::ProjectId,
        search: &super::search::HistorySearch,
        exclude_message_id: Option<&str>,
        meaning: &crate::recall::QueryVector,
    ) -> Result<Vec<(super::search::HistoryMatch, f32)>, ConversationError> {
        let rows = super::search::SimilarMessage::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT m.id AS message_id, m.conversation_id,
                   datetime(m.created_at_unix, 'unixepoch') AS date_utc, m.role,
                   substr(m.content, 1, 180) AS excerpt, 1 AS related, v.embedding AS vector
            FROM messages m
            JOIN message_embeddings e ON e.message_id = m.id AND e.model = ?1
            JOIN message_vectors v ON v.rowid = m.rowid
            WHERE m.user_id = ?2 AND EXISTS (SELECT 1 FROM users WHERE id = ?2 AND status = 'active')
              AND m.role IN ('user', 'assistant') AND m.content IS NOT NULL AND m.id IS NOT ?3
              AND (m.conversation_id IN (
                      SELECT conversation_id FROM project_conversations
                      WHERE project_id = ?4 AND user_id = ?2)
                  OR m.id IN (
                      SELECT source_message_id FROM project_notes
                      WHERE project_id = ?4 AND user_id = ?2))
              AND (?5 IS NULL OR m.created_at_unix >= ?5)
              AND (?6 IS NULL OR m.created_at_unix < ?6)
            "#,
            [
                meaning.model.clone().into(),
                user_id.as_i64().into(),
                exclude_message_id.into(),
                project.to_string().into(),
                search.from.map(|at| at.timestamp()).into(),
                search.to.map(|at| at.timestamp()).into(),
            ],
        ))
        .all(&self.db)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| Some((row.hit, meaning.similarity(&row.vector)?)))
            .collect())
    }

    /// Messages containing the phrase (or any message, without one), newest first.
    async fn phrase_matches(
        &self,
        user_id: UserId,
        search: &super::search::HistorySearch,
        exclude_message_id: Option<&str>,
    ) -> Result<Vec<super::search::HistoryMatch>, ConversationError> {
        // A project's exchanges are the messages of its attached conversations and the messages
        // its notes cite.
        let rows = super::search::HistoryMatch::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT m.id AS message_id, m.conversation_id,
                   datetime(m.created_at_unix, 'unixepoch') AS date_utc, m.role,
                   CASE WHEN ?1 IS NULL THEN substr(m.content, 1, 180)
                        ELSE substr(m.content, max(1, instr(lower(m.content), lower(?1)) - 40), 180)
                   END AS excerpt, 0 AS related
            FROM messages m
            WHERE m.user_id = ?2 AND EXISTS (SELECT 1 FROM users WHERE id = ?2 AND status = 'active')
              AND m.role IN ('user', 'assistant') AND m.content IS NOT NULL AND m.id IS NOT ?3
              AND (?1 IS NULL OR instr(lower(m.content), lower(?1)) > 0)
              AND (?4 IS NULL OR m.conversation_id IN (
                      SELECT conversation_id FROM project_conversations
                      WHERE project_id = ?4 AND user_id = ?2)
                  OR m.id IN (
                      SELECT source_message_id FROM project_notes
                      WHERE project_id = ?4 AND user_id = ?2))
              AND (?5 IS NULL OR m.created_at_unix >= ?5)
              AND (?6 IS NULL OR m.created_at_unix < ?6)
            ORDER BY m.created_at_unix DESC, m.conversation_id, m.sequence DESC
            LIMIT ?7
            "#,
            [
                search.phrase.clone().into(),
                user_id.as_i64().into(),
                exclude_message_id.into(),
                search.project.map(|id| id.to_string()).into(),
                search.from.map(|at| at.timestamp()).into(),
                search.to.map(|at| at.timestamp()).into(),
                super::search::MAX_MATCHES.into(),
            ],
        ))
        .all(&self.db)
        .await?;
        Ok(rows)
    }

    /// The name of the project the owner's active conversation is attached to, if any.
    pub(crate) async fn active_project_name(
        &self,
        owner: UserId,
    ) -> Result<Option<String>, ConversationError> {
        let active = conversation_entity::Entity::find()
            .filter(conversation_entity::Column::UserId.eq(owner.as_i64()))
            .filter(conversation_entity::Column::Status.eq("active"))
            .one(&self.db)
            .await?;
        let Some(active) = active else {
            return Ok(None);
        };
        Ok(self
            .conversation_project(owner, &active.id)
            .await?
            .map(|(_, name)| name))
    }

    /// The active project a conversation is attached to, with its name.
    pub(crate) async fn conversation_project(
        &self,
        user_id: UserId,
        conversation_id: &str,
    ) -> Result<Option<(crate::project::ProjectId, String)>, ConversationError> {
        let project = crate::project::store::ProjectStore::from_connection(self.db.clone())
            .conversation_project(user_id, conversation_id)
            .await
            .map_err(|error| match error {
                crate::project::ProjectError::Database(error) => ConversationError::Orm(error),
                _ => ConversationError::InvalidStoredValue("conversation project"),
            })?;
        Ok(project.map(|project| (project.id, project.name)))
    }

    /// Opens one of the owner's messages with up to two readable messages on each side of it.
    /// Messages that only carry tool calls are skipped.
    pub(crate) async fn exchange(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<super::search::Exchange, ConversationError> {
        use super::search::{EXCHANGE_CONTEXT, Exchange, ExchangeMessage};

        #[derive(FromQueryResult)]
        struct Target {
            conversation_id: String,
            sequence: i64,
        }
        const READABLE: &str = "m.user_id = ? AND m.conversation_id = ? \
             AND m.role IN ('user', 'assistant') AND m.content IS NOT NULL AND m.content != '' \
             AND NOT EXISTS (SELECT 1 FROM message_tool_calls t WHERE t.assistant_message_id = m.id)";
        const COLUMNS: &str = "SELECT m.id AS message_id, \
             datetime(m.created_at_unix, 'unixepoch') AS date_utc, m.role, \
             substr(m.content, 1, 2000) AS content FROM messages m";

        let transaction = self.db.begin().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let target = Target::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT conversation_id, sequence FROM messages \
             WHERE id = ? AND user_id = ? AND role IN ('user', 'assistant') AND content IS NOT NULL",
            [message_id.into(), user_id.as_i64().into()],
        ))
        .one(&transaction)
        .await?
        .ok_or(ConversationError::NotFound)?;
        let scope = |extra: &str, order: &str| {
            Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!(
                    "{COLUMNS} WHERE {READABLE} AND {extra} ORDER BY m.sequence {order} LIMIT ?"
                ),
                [
                    user_id.as_i64().into(),
                    target.conversation_id.clone().into(),
                    target.sequence.into(),
                    EXCHANGE_CONTEXT.into(),
                ],
            )
        };
        let mut messages = ExchangeMessage::find_by_statement(scope("m.sequence < ?", "DESC"))
            .all(&transaction)
            .await?;
        messages.reverse();
        messages.extend(
            ExchangeMessage::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!("{COLUMNS} WHERE m.id = ? AND m.user_id = ?"),
                [message_id.into(), user_id.as_i64().into()],
            ))
            .all(&transaction)
            .await?,
        );
        messages.extend(
            ExchangeMessage::find_by_statement(scope("m.sequence > ?", "ASC"))
                .all(&transaction)
                .await?,
        );
        transaction.commit().await?;
        Ok(Exchange {
            conversation_id: target.conversation_id,
            message_id: message_id.to_owned(),
            messages,
        })
    }

    pub(crate) async fn active_transcript(
        &self,
        owner: UserId,
        cursor: Option<&super::TranscriptCursor>,
    ) -> Result<super::TranscriptPage, ConversationError> {
        const PAGE_SIZE: usize = 50;
        let tx = self.db.begin().await?;
        require_active_user_orm(&tx, owner).await?;
        let active = conversation_entity::Entity::find()
            .filter(conversation_entity::Column::UserId.eq(owner.as_i64()))
            .filter(conversation_entity::Column::Status.eq("active"))
            .one(&tx)
            .await?;
        let Some(active) = active else {
            return Ok(Default::default());
        };
        // If another transport switched conversations, return the newest page of the current one.
        let before = cursor
            .filter(|c| c.conversation_id == active.id)
            .map(|c| c.before_sequence)
            .unwrap_or(i64::MAX);
        let mut messages =
            super::TranscriptMessage::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT id, sequence, role, content FROM messages m
             WHERE user_id = ? AND conversation_id = ? AND sequence < ?
             AND role IN ('user','assistant') AND content IS NOT NULL AND content != ''
             AND NOT EXISTS (SELECT 1 FROM message_tool_calls t WHERE t.assistant_message_id = m.id)
             ORDER BY sequence DESC LIMIT ?",
                [
                    owner.as_i64().into(),
                    active.id.clone().into(),
                    before.into(),
                    ((PAGE_SIZE + 1) as i64).into(),
                ],
            ))
            .all(&tx)
            .await?;
        tx.commit().await?;
        let has_older = messages.len() > PAGE_SIZE;
        messages.truncate(PAGE_SIZE);
        messages.reverse();
        let older = messages
            .first()
            .filter(|_| has_older)
            .map(|m| super::TranscriptCursor {
                conversation_id: active.id.clone(),
                before_sequence: m.sequence,
            });
        Ok(super::TranscriptPage {
            conversation_id: Some(active.id),
            messages,
            older,
        })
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
        let transaction = self.db.begin().await?;
        let size = ExportSizeRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT
                COALESCE(SUM(length(CAST(messages.content AS BLOB))), 0)
                    AS content_bytes,
                COUNT(messages.id) AS message_count
            FROM conversations
            LEFT JOIN messages ON messages.conversation_id = conversations.id
                AND messages.user_id = conversations.user_id
            WHERE conversations.user_id = ?
                AND (? IS NULL OR conversations.id = ?)
            "#,
            [
                user_id_value.into(),
                conversation_id.map(str::to_owned).into(),
                conversation_id.map(str::to_owned).into(),
            ],
        ))
        .one(&transaction)
        .await?
        .ok_or(ConversationError::NotFound)?;
        let summary_size = ExportSizeRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT
                COALESCE(SUM(length(CAST(content AS BLOB))), 0) AS content_bytes,
                COUNT(conversation_id) AS message_count
            FROM conversation_summaries
            WHERE user_id = ? AND (? IS NULL OR conversation_id = ?)
            "#,
            [
                user_id_value.into(),
                conversation_id.map(str::to_owned).into(),
                conversation_id.map(str::to_owned).into(),
            ],
        ))
        .one(&transaction)
        .await?
        .ok_or(ConversationError::NotFound)?;
        let mut invocation_query = model_invocation::Entity::find()
            .filter(model_invocation::Column::UserId.eq(user_id_value));
        let mut conversation_query = conversation_entity::Entity::find()
            .filter(conversation_entity::Column::UserId.eq(user_id_value));
        if let Some(conversation_id) = conversation_id {
            invocation_query = invocation_query
                .filter(model_invocation::Column::ConversationId.eq(conversation_id));
            conversation_query =
                conversation_query.filter(conversation_entity::Column::Id.eq(conversation_id));
        }
        let invocation_count = invocation_query.count(&transaction).await?;
        let conversation_count = conversation_query.clone().count(&transaction).await?;
        if size
            .content_bytes
            .saturating_add(summary_size.content_bytes)
            > MAX_EXPORT_CONTENT_BYTES
            || u64::try_from(size.message_count)
                .unwrap_or(u64::MAX)
                .saturating_add(u64::try_from(summary_size.message_count).unwrap_or(u64::MAX))
                .saturating_add(invocation_count)
                .saturating_add(conversation_count)
                > u64::try_from(MAX_EXPORT_RECORDS).unwrap_or(u64::MAX)
        {
            return Err(ConversationError::ExportTooLarge);
        }
        let rows = conversation_query
            .filter(conversation_entity::Column::UserId.in_subquery(active_user_ids()))
            .order_by_asc(conversation_entity::Column::CreatedAtUnix)
            .order_by_asc(conversation_entity::Column::Id)
            .all(&transaction)
            .await?;
        if rows.is_empty() {
            return Err(ConversationError::NotFound);
        }

        let mut conversations = Vec::with_capacity(rows.len());
        for row in rows {
            let summary = conversation_summary::Entity::find_by_id(&row.id)
                .filter(conversation_summary::Column::UserId.eq(user_id_value))
                .one(&transaction)
                .await?
                .map(exported_summary)
                .transpose()?;
            let message_rows = message_entity::Entity::find()
                .filter(message_entity::Column::UserId.eq(user_id_value))
                .filter(message_entity::Column::ConversationId.eq(&row.id))
                .order_by_asc(message_entity::Column::Sequence)
                .all(&transaction)
                .await?
                .into_iter()
                .map(|message| ExportMessageRow {
                    id: message.id,
                    sequence: message.sequence,
                    role: message.role,
                    content: message.content,
                    created_at_unix: message.created_at_unix,
                })
                .collect::<Vec<_>>();
            let invocation_rows =
                ExportInvocationRow::find_by_statement(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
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
                    ) AS finish_reason,
                    (
                        SELECT SUM(rounds.prompt_tokens)
                        FROM model_invocation_rounds AS rounds
                        WHERE rounds.model_invocation_id = invocations.id
                    ) AS prompt_tokens,
                    (
                        SELECT SUM(rounds.completion_tokens)
                        FROM model_invocation_rounds AS rounds
                        WHERE rounds.model_invocation_id = invocations.id
                    ) AS completion_tokens,
                    (
                        SELECT SUM(rounds.total_tokens)
                        FROM model_invocation_rounds AS rounds
                        WHERE rounds.model_invocation_id = invocations.id
                    ) AS total_tokens,
                    invocations.started_at_unix,
                    invocations.completed_at_unix
                FROM model_invocations AS invocations
                WHERE invocations.user_id = ? AND invocations.conversation_id = ?
                ORDER BY invocations.started_at_unix, invocations.attempt_number
                "#,
                    [user_id_value.into(), row.id.clone().into()],
                ))
                .all(&transaction)
                .await?;
            conversations.push(ExportedConversation {
                id: row.id,
                status: ConversationStatus::try_from(row.status.as_str())?,
                created_at_unix: row.created_at_unix,
                updated_at_unix: row.updated_at_unix,
                summary,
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
    existing_invocation_id: Option<String>,
    message_id: String,
    conversation_id: String,
    source_payload_sha256: String,
    existing_response: Option<String>,
    existing_attempt_status: Option<String>,
}

#[derive(FromQueryResult)]
struct SummaryTargetRow {
    target_sequence: Option<i64>,
}

#[derive(FromQueryResult)]
struct UnsummarizedRow {
    unsummarized: i64,
}

#[derive(FromQueryResult)]
struct ApprovalSummaryRow {
    id: String,
    approval_summary: String,
    expires_at_unix: i64,
    status: String,
}

#[derive(FromQueryResult)]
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
    decision: Option<String>,
    attempt_count: Option<i64>,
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

#[derive(FromQueryResult)]
struct ApprovalExecutionRow {
    attempt_count: i64,
}

#[derive(FromQueryResult)]
struct ApprovalAuditRow {
    sequence: i64,
    owner_id: i64,
    approval_id: String,
    tool_run_id: String,
    model_invocation_id: String,
    event_type: String,
    actor_transport: String,
    actor_method: String,
    attempt_number: Option<i64>,
    failure_kind: Option<String>,
    occurred_at_unix: i64,
}

impl TryFrom<ApprovalAuditRow> for ApprovalAuditEvent {
    type Error = ConversationError;

    fn try_from(row: ApprovalAuditRow) -> Result<Self, Self::Error> {
        Ok(Self {
            sequence: row.sequence,
            owner_id: row.owner_id,
            approval_id: row.approval_id,
            tool_run_id: row.tool_run_id,
            model_invocation_id: row.model_invocation_id,
            event_type: row.event_type,
            actor_transport: row.actor_transport,
            actor_method: row.actor_method,
            attempt_number: row
                .attempt_number
                .map(u8::try_from)
                .transpose()
                .map_err(|_| ConversationError::InvalidStoredValue("approval attempt"))?,
            failure_kind: row.failure_kind,
            occurred_at_unix: row.occurred_at_unix,
        })
    }
}

#[derive(FromQueryResult)]
struct InterruptedApprovalRow {
    approval_id: String,
    user_id: i64,
    tool_run_id: String,
    model_invocation_id: String,
    attempt_count: i64,
}

#[derive(FromQueryResult)]
struct CompletedToolMessageRow {
    result_json: String,
    provider_tool_call_id: String,
}

#[derive(FromQueryResult)]
struct ExistsRow {
    value: i64,
}

#[derive(FromQueryResult)]
struct ExportSizeRow {
    content_bytes: i64,
    message_count: i64,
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

#[derive(Debug, FromQueryResult)]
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

#[derive(FromQueryResult)]
struct RecoveredToolResultRow {
    user_id: i64,
    model_invocation_id: String,
    conversation_id: String,
    result_json: String,
    provider_tool_call_id: String,
}

struct ApprovalEventInsert<'a> {
    approval_id: &'a str,
    user_id: i64,
    tool_run_id: &'a str,
    invocation_id: &'a str,
    event_type: &'a str,
    actor_identity_id: Option<&'a str>,
    actor_transport: &'a str,
    actor_method: &'a str,
    attempt_number: Option<i64>,
    failure_kind: Option<&'a str>,
    occurred_at_unix: i64,
}

async fn insert_approval_event<C: ConnectionTrait>(
    connection: &C,
    event: ApprovalEventInsert<'_>,
) -> Result<(), ConversationError> {
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
        INSERT INTO approval_events (
            approval_id, user_id, tool_run_id, model_invocation_id, event_type,
            actor_identity_id, actor_transport, actor_method, attempt_number,
            failure_kind, occurred_at_unix
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
            [
                event.approval_id.into(),
                event.user_id.into(),
                event.tool_run_id.into(),
                event.invocation_id.into(),
                event.event_type.into(),
                event.actor_identity_id.map(str::to_owned).into(),
                event.actor_transport.into(),
                event.actor_method.into(),
                event.attempt_number.into(),
                event.failure_kind.map(str::to_owned).into(),
                event.occurred_at_unix.into(),
            ],
        ))
        .await?;
    Ok(())
}

async fn prune_approval_events<C: ConnectionTrait>(
    connection: &C,
    now_unix: i64,
) -> Result<(), ConversationError> {
    let cutoff = now_unix - APPROVAL_AUDIT_RETENTION_DAYS * 86_400;
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "DELETE FROM approval_events WHERE occurred_at_unix < ?",
            [cutoff.into()],
        ))
        .await?;
    Ok(())
}

fn approval_retry_delay(attempt: i64) -> i64 {
    5_i64.saturating_mul(1_i64 << attempt.saturating_sub(1).min(3))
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
        INSERT INTO approval_events (
            approval_id, user_id, tool_run_id, model_invocation_id, event_type,
            actor_identity_id, actor_transport, actor_method, attempt_number,
            failure_kind, occurred_at_unix
        )
        SELECT approvals.id, approvals.user_id, approvals.tool_run_id,
            approvals.model_invocation_id, 'expired', NULL, 'system', 'expiration',
            NULL, NULL, ?
        FROM approvals
        JOIN approval_decisions ON approval_decisions.approval_id = approvals.id
            AND approval_decisions.user_id = approvals.user_id
        WHERE approvals.user_id = ? AND approval_decisions.decision = 'expired'
            AND approval_decisions.decided_at_unix = ?
            AND NOT EXISTS (
                SELECT 1 FROM approval_events
                WHERE approval_events.approval_id = approvals.id
                    AND approval_events.event_type = 'expired'
            )
        "#,
            [now_unix.into(), user_id.into(), now_unix.into()],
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
    prune_approval_events(connection, now_unix).await?;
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

async fn enqueue_summary_job_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    conversation_id: &str,
    output_message_id: &str,
    now_unix: i64,
) -> Result<(), ConversationError> {
    let unsummarized = UnsummarizedRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"
        SELECT COUNT(*) AS unsummarized FROM messages
        WHERE user_id = ? AND conversation_id = ?
            AND sequence <= (
                SELECT sequence FROM messages
                WHERE id = ? AND user_id = ? AND conversation_id = ?
            )
            AND sequence > MAX(
                COALESCE((
                    SELECT through_sequence FROM conversation_summaries
                    WHERE conversation_id = ? AND user_id = ?
                ), 0),
                COALESCE((
                    SELECT requested_through_sequence FROM conversation_summary_jobs
                    WHERE conversation_id = ? AND user_id = ?
                ), 0)
            )
        "#,
        [
            user_id.into(),
            conversation_id.into(),
            output_message_id.into(),
            user_id.into(),
            conversation_id.into(),
            conversation_id.into(),
            user_id.into(),
            conversation_id.into(),
            user_id.into(),
        ],
    ))
    .one(connection)
    .await?
    .map_or(0, |row| row.unsummarized);
    if unsummarized <= i64::from(super::summary::SUMMARY_HIGH_WATER_MESSAGES) {
        return Ok(());
    }
    let target = SummaryTargetRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"
        SELECT MAX(output.sequence) AS target_sequence
        FROM model_invocations AS invocations
        JOIN messages AS output ON output.id = invocations.output_message_id
            AND output.user_id = invocations.user_id
            AND output.conversation_id = invocations.conversation_id
        WHERE invocations.user_id = ?
            AND invocations.conversation_id = ?
            AND invocations.status = 'succeeded'
            AND output.sequence <= (
                SELECT sequence - ? FROM messages
                WHERE id = ? AND user_id = ? AND conversation_id = ?
            )
        "#,
        [
            user_id.into(),
            conversation_id.into(),
            i64::from(super::summary::KEEP_RECENT_MESSAGES).into(),
            output_message_id.into(),
            user_id.into(),
            conversation_id.into(),
        ],
    ))
    .one(connection)
    .await?
    .and_then(|row| row.target_sequence);
    let Some(target) = target else {
        return Ok(());
    };
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            INSERT INTO conversation_summary_jobs (
                conversation_id, user_id, requested_through_sequence,
                claimed_through_sequence, status, attempt_count, claim_token,
                claimed_at_unix, next_retry_at_unix, failure_kind,
                created_at_unix, updated_at_unix
            ) VALUES (?, ?, ?, NULL, 'pending', 0, NULL, NULL, ?, NULL, ?, ?)
            ON CONFLICT (conversation_id) DO UPDATE SET
                requested_through_sequence = excluded.requested_through_sequence,
                status = CASE
                    WHEN conversation_summary_jobs.status = 'running' THEN 'running'
                    ELSE 'pending'
                END,
                attempt_count = CASE
                    WHEN conversation_summary_jobs.status = 'running'
                        THEN conversation_summary_jobs.attempt_count
                    ELSE 0
                END,
                claimed_through_sequence = CASE
                    WHEN conversation_summary_jobs.status = 'running'
                        THEN conversation_summary_jobs.claimed_through_sequence
                    ELSE NULL
                END,
                claim_token = CASE
                    WHEN conversation_summary_jobs.status = 'running'
                        THEN conversation_summary_jobs.claim_token
                    ELSE NULL
                END,
                claimed_at_unix = CASE
                    WHEN conversation_summary_jobs.status = 'running'
                        THEN conversation_summary_jobs.claimed_at_unix
                    ELSE NULL
                END,
                next_retry_at_unix = CASE
                    WHEN conversation_summary_jobs.status = 'running' THEN NULL
                    ELSE excluded.next_retry_at_unix
                END,
                failure_kind = NULL,
                updated_at_unix = excluded.updated_at_unix
            WHERE excluded.requested_through_sequence
                > conversation_summary_jobs.requested_through_sequence
            "#,
            [
                conversation_id.into(),
                user_id.into(),
                target.into(),
                now_unix.into(),
                now_unix.into(),
                now_unix.into(),
            ],
        ))
        .await?;
    Ok(())
}

fn context_summary(row: conversation_summary::Model) -> Result<ContextSummary, ConversationError> {
    summary_from_parts(row.content, row.through_sequence, row.version)
}

fn summary_from_parts(
    content: String,
    through_sequence: i64,
    version: i64,
) -> Result<ContextSummary, ConversationError> {
    if content.trim().is_empty() || content.len() > 8_192 {
        return Err(ConversationError::InvalidStoredValue(
            "conversation summary",
        ));
    }
    Ok(ContextSummary {
        content,
        through_sequence: through_sequence
            .try_into()
            .map_err(|_| ConversationError::InvalidStoredValue("summary sequence"))?,
        version: version
            .try_into()
            .map_err(|_| ConversationError::InvalidStoredValue("summary version"))?,
    })
}

fn exported_summary(
    row: conversation_summary::Model,
) -> Result<ExportedConversationSummary, ConversationError> {
    let summary = summary_from_parts(row.content, row.through_sequence, row.version)?;
    if row.model_alias.trim().is_empty()
        || row.model_alias.len() > 128
        || row.requested_model_id.trim().is_empty()
        || row.requested_model_id.len() > 512
    {
        return Err(ConversationError::InvalidStoredValue(
            "summary model metadata",
        ));
    }
    Ok(ExportedConversationSummary {
        version: summary.version,
        through_sequence: summary.through_sequence,
        content: summary.content,
        model_alias: row.model_alias,
        requested_model_id: row.requested_model_id,
        created_at_unix: row.created_at_unix,
        updated_at_unix: row.updated_at_unix,
    })
}

fn invocation_summary(
    snapshot: model_invocation_summary::Model,
) -> Result<ContextSummary, ConversationError> {
    summary_from_parts(
        snapshot.content_snapshot,
        snapshot.through_sequence,
        snapshot.version,
    )
}

/// Whether an attempt to answer a user message is its first or an owner's retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attempt {
    First,
    Retry,
}

/// A user message the owner asked to retry or revert.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserMessage {
    pub(crate) id: String,
    pub(crate) conversation_id: String,
    pub(crate) sequence: i64,
    pub(crate) content: String,
}

/// A user message in the owner's active conversation, or its latest one.
async fn active_user_message<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    message_id: Option<&str>,
) -> Result<UserMessage, ConversationError> {
    require_active_user_orm(connection, user_id).await?;
    let active = conversation_entity::Entity::find()
        .filter(conversation_entity::Column::UserId.eq(user_id.as_i64()))
        .filter(conversation_entity::Column::Status.eq("active"))
        .one(connection)
        .await?
        .ok_or(ConversationError::NotFound)?;
    let mut query = message_entity::Entity::find()
        .filter(message_entity::Column::UserId.eq(user_id.as_i64()))
        .filter(message_entity::Column::ConversationId.eq(&active.id))
        .filter(message_entity::Column::Role.eq("user"));
    query = match message_id {
        Some(id) => query.filter(message_entity::Column::Id.eq(id)),
        None => query.order_by_desc(message_entity::Column::Sequence),
    };
    let message = query
        .one(connection)
        .await?
        .ok_or(ConversationError::NotFound)?;
    Ok(UserMessage {
        id: message.id,
        conversation_id: message.conversation_id,
        sequence: message.sequence,
        content: message.content.unwrap_or_default(),
    })
}

/// Deletes a conversation's messages from `sequence` on. Their attempts, tool runs, approvals,
/// and inferred memories go with them; a summary that covered any of them is dropped so the
/// summary job rebuilds it.
async fn remove_from<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    conversation_id: &str,
    sequence: i64,
) -> Result<(), ConversationError> {
    conversation_summary::Entity::delete_many()
        .filter(conversation_summary::Column::UserId.eq(user_id.as_i64()))
        .filter(conversation_summary::Column::ConversationId.eq(conversation_id))
        .filter(conversation_summary::Column::ThroughSequence.gte(sequence))
        .exec(connection)
        .await?;
    message_entity::Entity::delete_many()
        .filter(message_entity::Column::UserId.eq(user_id.as_i64()))
        .filter(message_entity::Column::ConversationId.eq(conversation_id))
        .filter(message_entity::Column::Sequence.gte(sequence))
        .exec(connection)
        .await?;
    Ok(())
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
    async fn history_search_follows_owner_history_across_archive_and_deletion() {
        use crate::conversation::search::HistorySearch;
        let (_directory, store, _, admin, member) = test_store().await;
        let first_text = format!("{} Parking is required.", "前".repeat(240));
        let first = store
            .append_inbound(
                admin.id,
                &source("1", &first_text),
                &first_text,
                timestamp(),
            )
            .await
            .unwrap();
        let second_id = store.new_conversation(admin.id, timestamp()).await.unwrap();
        let later = timestamp() + chrono::Duration::seconds(1);
        let second_text = "Parking is optional.";
        let second = store
            .append_inbound(admin.id, &source("2", second_text), second_text, later)
            .await
            .unwrap();
        let search =
            HistorySearch::new(Some(" parking IS "), None, None, None, chrono_tz::UTC).unwrap();
        let phrase = || &search;
        let hits = store
            .search_history(admin.id, phrase(), None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].conversation_id, second_id);
        assert_eq!(hits[0].excerpt, second_text);
        assert_eq!(hits[1].role, "user");
        assert!(hits[1].excerpt.ends_with("Parking is required."));
        assert!(hits[1].excerpt.chars().count() <= 180);
        assert!(
            store
                .search_history(member.id, phrase(), None)
                .await
                .unwrap()
                .is_empty()
        );
        let prior = store
            .search_history(admin.id, phrase(), Some(&second.message_id))
            .await
            .unwrap();
        assert_eq!(prior.len(), 1);
        assert_eq!(prior[0].conversation_id, first.conversation_id);
        store
            .delete_conversation(admin.id, Some(&first.conversation_id), later)
            .await
            .unwrap();
        let remaining = store
            .search_history(admin.id, phrase(), None)
            .await
            .unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].conversation_id, second_id);
    }

    #[tokio::test]
    async fn history_search_adds_messages_related_in_meaning_after_phrase_matches() {
        use crate::conversation::search::HistorySearch;
        use crate::recall::{
            Recall, embedder::FakeEmbedder, store::EmbeddingStore, worker::IndexWorker,
        };

        let (_directory, store, _, admin, _) = test_store().await;
        let meaning = Recall::with_embedder(FakeEmbedder::new());
        let store = store.with_recall(meaning.clone());
        let day_one = timestamp();
        let day_two = timestamp() + chrono::Duration::days(1);
        let texts = [
            ("a", "We were walking the dog today", day_one),
            (
                "b",
                "Walked the puppy",
                day_one + chrono::Duration::seconds(1),
            ),
            (
                "c",
                "Parking is required",
                day_one + chrono::Duration::seconds(2),
            ),
        ];
        for (operation, text, at) in texts {
            store
                .append_inbound(admin.id, &source(operation, text), text, at)
                .await
                .unwrap();
        }
        let worker = IndexWorker::new(EmbeddingStore::new(store.pool.clone()), meaning.clone());
        while worker
            .index_once(meaning.embedder().unwrap())
            .await
            .unwrap()
            > 0
        {}

        let search =
            HistorySearch::new(Some("walking the dog"), None, None, None, chrono_tz::UTC).unwrap();
        let hits = store.search_history(admin.id, &search, None).await.unwrap();
        let found: Vec<(&str, bool)> = hits
            .iter()
            .map(|hit| (hit.excerpt.as_str(), hit.related))
            .collect();
        assert_eq!(
            found,
            vec![
                ("We were walking the dog today", false),
                ("Walked the puppy", true)
            ]
        );
        assert!(
            crate::conversation::presentation::history_matches(&hits, chrono_tz::UTC, Utc::now())
                .contains("| user (related)")
        );

        // Related messages pass the same date filters.
        let later = HistorySearch::new(
            Some("walking the dog"),
            None,
            Some(day_two.date_naive()),
            None,
            chrono_tz::UTC,
        )
        .unwrap();
        assert!(
            store
                .search_history(admin.id, &later, None)
                .await
                .unwrap()
                .is_empty()
        );

        // Within a project, only its conversations are searched by meaning.
        use crate::project::{ProjectMutationOutcome, ProjectResourceKind, store::ProjectStore};
        let attached = hits[0].conversation_id.clone();
        store.new_conversation(admin.id, day_two).await.unwrap();
        let elsewhere = "Walked the pup again";
        store
            .append_inbound(admin.id, &source("d", elsewhere), elsewhere, day_two)
            .await
            .unwrap();
        while worker
            .index_once(meaning.embedder().unwrap())
            .await
            .unwrap()
            > 0
        {}
        let projects = ProjectStore::new(store.pool.clone());
        let ProjectMutationOutcome::Applied(project) = projects
            .create(admin.id, "Dog", "project", day_one)
            .await
            .unwrap()
        else {
            panic!("project creation should apply");
        };
        projects
            .attach(
                admin.id,
                project.id,
                1,
                ProjectResourceKind::Conversation,
                &attached,
                "attach",
                day_one,
            )
            .await
            .unwrap();
        let everywhere = store.search_history(admin.id, &search, None).await.unwrap();
        assert!(everywhere.iter().any(|hit| hit.excerpt == elsewhere));
        let in_project = HistorySearch::new(
            Some("walking the dog"),
            Some(project.id),
            None,
            None,
            chrono_tz::UTC,
        )
        .unwrap();
        let found: Vec<String> = store
            .search_history(admin.id, &in_project, None)
            .await
            .unwrap()
            .into_iter()
            .map(|hit| hit.excerpt)
            .collect();
        assert_eq!(
            found,
            vec!["We were walking the dog today", "Walked the puppy"]
        );

        // Without the model, only the phrase matches.
        let keyword_only = ConversationStore::new(store.pool.clone());
        assert_eq!(
            keyword_only
                .search_history(admin.id, &search, None)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn history_search_filters_by_project_and_local_day_and_opens_owned_exchanges() {
        use crate::conversation::search::{HistorySearch, parse_date};
        use crate::project::{ProjectMutationOutcome, ProjectResourceKind, store::ProjectStore};

        let (_directory, store, _, admin, member) = test_store().await;
        let day_one = timestamp();
        let day_two = timestamp() + chrono::Duration::days(1);
        let mut apartment = Vec::new();
        for (index, text) in [
            "Elm St has parking.",
            "Oak Ave is cheaper.",
            "Pine St is far.",
        ]
        .into_iter()
        .enumerate()
        {
            let at = day_one + chrono::Duration::seconds(index as i64);
            apartment.push(
                store
                    .append_inbound(admin.id, &source(&format!("a{index}"), text), text, at)
                    .await
                    .unwrap(),
            );
        }
        store.new_conversation(admin.id, day_two).await.unwrap();
        let other_text = "Garden parking permit renewal.";
        let other = store
            .append_inbound(admin.id, &source("b", other_text), other_text, day_two)
            .await
            .unwrap();

        let projects = ProjectStore::new(store.pool.clone());
        let ProjectMutationOutcome::Applied(project) = projects
            .create(admin.id, "Apartment search", "project", day_one)
            .await
            .unwrap()
        else {
            panic!("project creation should apply");
        };
        projects
            .attach(
                admin.id,
                project.id,
                1,
                ProjectResourceKind::Conversation,
                &apartment[0].conversation_id,
                "attach",
                day_one,
            )
            .await
            .unwrap();

        let search = |phrase: Option<&str>, project, from: Option<&str>, to: Option<&str>| {
            HistorySearch::new(
                phrase,
                project,
                from.and_then(parse_date),
                to.and_then(parse_date),
                chrono_tz::UTC,
            )
            .unwrap()
        };
        let texts = |hits: Vec<crate::conversation::search::HistoryMatch>| {
            hits.into_iter().map(|hit| hit.excerpt).collect::<Vec<_>>()
        };

        // The project narrows a phrase to its attached conversation.
        let parking = store
            .search_history(admin.id, &search(Some("parking"), None, None, None), None)
            .await
            .unwrap();
        assert_eq!(parking.len(), 2);
        let in_project = store
            .search_history(
                admin.id,
                &search(Some("parking"), Some(project.id), None, None),
                None,
            )
            .await
            .unwrap();
        assert_eq!(texts(in_project), ["Elm St has parking."]);
        // Without a phrase, a project lists its newest exchanges.
        let project_only = store
            .search_history(admin.id, &search(None, Some(project.id), None, None), None)
            .await
            .unwrap();
        assert_eq!(
            texts(project_only),
            [
                "Pine St is far.",
                "Oak Ave is cheaper.",
                "Elm St has parking."
            ]
        );
        // A day range covers whole local days.
        let second_day = store
            .search_history(
                admin.id,
                &search(None, None, Some("2026-08-06"), Some("2026-08-06")),
                None,
            )
            .await
            .unwrap();
        assert_eq!(second_day.len(), 1);
        assert_eq!(second_day[0].message_id, other.message_id);
        // Another owner finds nothing, even when naming the owner's project.
        assert!(
            store
                .search_history(
                    member.id,
                    &search(Some("parking"), Some(project.id), None, None),
                    None,
                )
                .await
                .unwrap()
                .is_empty()
        );

        // Opening a result shows its neighbours in the same conversation, oldest first.
        let exchange = store
            .exchange(admin.id, &apartment[1].message_id)
            .await
            .unwrap();
        assert_eq!(exchange.conversation_id, apartment[0].conversation_id);
        assert_eq!(
            exchange
                .messages
                .iter()
                .map(|message| message.content.as_str())
                .collect::<Vec<_>>(),
            [
                "Elm St has parking.",
                "Oak Ave is cheaper.",
                "Pine St is far."
            ]
        );
        assert!(matches!(
            store.exchange(member.id, &apartment[1].message_id).await,
            Err(ConversationError::NotFound)
        ));

        // Deleting the conversation removes its exchanges and its project link.
        store
            .delete_conversation(admin.id, Some(&apartment[0].conversation_id), day_two)
            .await
            .unwrap();
        assert!(
            store
                .search_history(admin.id, &search(None, Some(project.id), None, None), None)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store.exchange(admin.id, &apartment[1].message_id).await,
            Err(ConversationError::NotFound)
        ));
        let details = projects.show(admin.id, project.id).await.unwrap();
        assert!(details.resources.conversation_ids.is_empty());
    }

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
                    cached_prompt_tokens: None,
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
                false,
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
                    false,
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
        assert_eq!(context.messages.len(), 3);
        assert_eq!(context.messages[0].role, ConversationRole::User);
        assert_eq!(context.messages[1].role, ConversationRole::Assistant);
        assert_eq!(context.messages[2].content.as_deref(), Some("Follow up"));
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
                false,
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
                false,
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
    async fn active_transcript_pages_visible_messages_without_crossing_users_or_conversations() {
        let (_dir, store, _, admin, member) = test_store().await;
        assert!(
            store
                .active_transcript(admin.id, None)
                .await
                .unwrap()
                .conversation_id
                .is_none()
        );
        for n in 1..=53 {
            let text = format!("Message {n}");
            store
                .append_inbound(admin.id, &source(&n.to_string(), &text), &text, timestamp())
                .await
                .unwrap();
        }
        let newest = store.active_transcript(admin.id, None).await.unwrap();
        assert_eq!(newest.messages.len(), 50);
        assert_eq!(newest.messages[0].content, "Message 4");
        assert_eq!(newest.messages[49].content, "Message 53");
        let cursor = newest.older.as_ref();
        let older = store.active_transcript(admin.id, cursor).await.unwrap();
        assert_eq!(
            older
                .messages
                .iter()
                .map(|m| m.sequence)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert!(older.older.is_none());
        assert!(
            store
                .active_transcript(member.id, cursor)
                .await
                .unwrap()
                .messages
                .is_empty()
        );
        let new_id = store.new_conversation(admin.id, timestamp()).await.unwrap();
        let switched = store.active_transcript(admin.id, cursor).await.unwrap();
        assert_eq!(switched.conversation_id, Some(new_id));
        assert!(switched.messages.is_empty());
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
        let directory = crate::test_folders::tempdir().unwrap();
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

    #[tokio::test]
    async fn revert_removes_the_message_what_followed_and_a_summary_covering_them() {
        let (_directory, store, _, admin, member) = test_store().await;
        completed_round(&store, admin.id, "1", "first").await;
        completed_round(&store, admin.id, "2", "second").await;
        let second = store
            .inbound_message_id(admin.id, &source("2", "second"))
            .await
            .unwrap()
            .expect("the second message is stored");
        let conversation_id: String =
            sqlx::query_scalar("SELECT conversation_id FROM messages WHERE id = ?")
                .bind(&second)
                .fetch_one(&store.pool)
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO conversation_summaries (conversation_id, user_id, version, \
             through_sequence, content, model_alias, requested_model_id, created_at_unix, \
             updated_at_unix) VALUES (?, ?, 1, 3, 'covers the second message', 'default', \
             'model', 0, 0)",
        )
        .bind(&conversation_id)
        .bind(admin.id.as_i64())
        .execute(&store.pool)
        .await
        .unwrap();

        assert!(matches!(
            store.revert(member.id, &second).await,
            Err(ConversationError::NotFound)
        ));
        let reverted = store.revert(admin.id, &second).await.unwrap();

        assert_eq!(reverted.content, "second");
        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT content FROM messages ORDER BY sequence")
                .fetch_all(&store.pool)
                .await
                .unwrap();
        assert_eq!(remaining, ["first", "output"]);
        let summaries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversation_summaries")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(summaries, 0);
        assert!(matches!(
            store.revert(admin.id, &second).await,
            Err(ConversationError::NotFound)
        ));
    }

    #[tokio::test]
    async fn only_a_retry_may_follow_a_failed_attempt_and_it_drops_later_exchanges() {
        let (_directory, store, _, admin, _) = test_store().await;
        completed_round(&store, admin.id, "1", "first").await;
        let inbound = store
            .append_inbound(admin.id, &source("2", "second"), "second", timestamp())
            .await
            .unwrap();
        let failed = store
            .begin_invocation(
                admin.id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
                &origin("2", "second"),
                timestamp(),
            )
            .await
            .unwrap();
        store
            .fail_invocation(admin.id, &failed, "rate_limited", Some(429), timestamp())
            .await
            .unwrap();

        let latest = store.rewind_for_retry(admin.id, None).await.unwrap();
        assert_eq!(latest.id, inbound.message_id);
        assert!(matches!(
            store
                .begin_invocation(
                    admin.id,
                    &inbound.conversation_id,
                    &inbound.message_id,
                    &plan(),
                    &origin("2", "second"),
                    timestamp(),
                )
                .await,
            Err(ConversationError::PreviousTurnFailed)
        ));
        store
            .begin_attempt(
                admin.id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
                &origin("2", "second"),
                timestamp(),
                super::Attempt::Retry,
            )
            .await
            .expect("a retry may follow the failed attempt");
        let attempts: Vec<(i64, String)> = sqlx::query_as(
            "SELECT attempt_number, status FROM model_invocations WHERE input_message_id = ? \
             ORDER BY attempt_number",
        )
        .bind(&inbound.message_id)
        .fetch_all(&store.pool)
        .await
        .unwrap();
        assert_eq!(
            attempts,
            [(1, "failed".to_owned()), (2, "running".to_owned())]
        );

        // Retrying the first message removes the second exchange, including its attempts.
        let first = store
            .inbound_message_id(admin.id, &source("1", "first"))
            .await
            .unwrap()
            .unwrap();
        store
            .rewind_for_retry(admin.id, Some(&first))
            .await
            .unwrap();
        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT content FROM messages ORDER BY sequence")
                .fetch_all(&store.pool)
                .await
                .unwrap();
        assert_eq!(remaining, ["first"]);
        let invocations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_invocations")
            .fetch_one(&store.pool)
            .await
            .unwrap();
        assert_eq!(invocations, 0);
    }

    async fn test_store() -> (
        tempfile::TempDir,
        ConversationStore,
        IdentityStore,
        crate::identity::User,
        crate::identity::User,
    ) {
        let directory = crate::test_folders::tempdir().unwrap();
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
                    cached_prompt_tokens: None,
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
            summary: None,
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
