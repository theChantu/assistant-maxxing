use chrono::{DateTime, Utc};
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

use crate::identity::UserId;

use super::{
    ContextMessage, ConversationError, ConversationExport, ConversationRole, ConversationStatus,
    ConversationSummary, ExportedConversation, ExportedInvocation, ExportedMessage, InvocationPlan,
    InvocationSuccess, StoredInbound,
};

const MAX_EXPORT_CONTENT_BYTES: i64 = 8 * 1024 * 1024;
const MAX_EXPORT_RECORDS: i64 = 10_000;

#[derive(Clone, Debug)]
pub(crate) struct ConversationStore {
    pool: SqlitePool,
}

impl ConversationStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn append_inbound(
        &self,
        user_id: UserId,
        thread_id: i64,
        source_message_id: i64,
        content: &str,
        now: DateTime<Utc>,
    ) -> Result<StoredInbound, ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        let user_id_value = user_id.as_i64();
        let existing = sqlx::query_as!(
            ExistingInboundRow,
            r#"
            SELECT
                input.id AS message_id,
                input.conversation_id,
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
                AND input.source = 'telegram'
                AND input.source_chat_id = ?
                AND input.source_message_id = ?
            "#,
            user_id_value,
            thread_id,
            source_message_id,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        if let Some(existing) = existing {
            transaction.commit().await?;
            return Ok(StoredInbound {
                conversation_id: existing.conversation_id,
                message_id: existing.message_id,
                existing_response: existing.existing_response,
                existing_attempt_status: existing.existing_attempt_status,
            });
        }

        let active = sqlx::query_scalar!(
            r#"
            SELECT id
            FROM conversations
            WHERE user_id = ?
                AND channel = 'telegram'
                AND external_thread_id = ?
                AND status = 'active'
            "#,
            user_id_value,
            thread_id,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        let is_new_conversation = active.is_none();
        let conversation_id = active.unwrap_or_else(|| Uuid::new_v4().to_string());
        let now_unix = now.timestamp();
        if is_new_conversation {
            sqlx::query!(
                r#"
                INSERT INTO conversations (
                    id, user_id, channel, external_thread_id, status,
                    created_at_unix, updated_at_unix
                )
                VALUES (?, ?, 'telegram', ?, 'active', ?, ?)
                "#,
                conversation_id,
                user_id_value,
                thread_id,
                now_unix,
                now_unix,
            )
            .execute(&mut *transaction)
            .await?;
        }

        let sequence = next_sequence(&mut transaction, &conversation_id).await?;
        let message_id = Uuid::new_v4().to_string();
        sqlx::query!(
            r#"
            INSERT INTO messages (
                id, user_id, conversation_id, sequence, role, content,
                source, source_chat_id, source_message_id, created_at_unix
            )
            VALUES (?, ?, ?, ?, 'user', ?, 'telegram', ?, ?, ?)
            "#,
            message_id,
            user_id_value,
            conversation_id,
            sequence,
            content,
            thread_id,
            source_message_id,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            "UPDATE conversations SET updated_at_unix = ? WHERE id = ? AND user_id = ?",
            now_unix,
            conversation_id,
            user_id_value,
        )
        .execute(&mut *transaction)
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
        let result = sqlx::query!(
            r#"
            UPDATE model_invocations
            SET status = 'failed', failure_kind = 'interrupted', completed_at_unix = ?
            WHERE status = 'running'
            "#,
            now_unix,
        )
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    pub(crate) async fn context_messages(
        &self,
        user_id: UserId,
        conversation_id: &str,
        through_message_id: &str,
    ) -> Result<Vec<ContextMessage>, ConversationError> {
        let user_id = user_id.as_i64();
        let rows = sqlx::query_as!(
            ContextMessageRow,
            r#"
            SELECT role, content
            FROM messages
            WHERE user_id = ?
                AND conversation_id = ?
                AND sequence <= (
                    SELECT sequence
                    FROM messages
                    WHERE id = ? AND user_id = ? AND conversation_id = ?
                )
            ORDER BY sequence DESC
            LIMIT 41
            "#,
            user_id,
            conversation_id,
            through_message_id,
            user_id,
            conversation_id,
        )
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Err(ConversationError::NotFound);
        }

        rows.into_iter()
            .rev()
            .map(|row| {
                Ok(ContextMessage {
                    role: ConversationRole::try_from(row.role.as_str())?,
                    content: row.content,
                })
            })
            .collect()
    }

    pub(crate) async fn begin_invocation(
        &self,
        user_id: UserId,
        conversation_id: &str,
        input_message_id: &str,
        plan: &InvocationPlan<'_>,
        now: DateTime<Utc>,
    ) -> Result<String, ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        let user_id_value = user_id.as_i64();
        let owns_input = sqlx::query_scalar!(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM messages
                WHERE id = ? AND user_id = ? AND conversation_id = ? AND role = 'user'
            ) AS "owns_input!"
            "#,
            input_message_id,
            user_id_value,
            conversation_id,
        )
        .fetch_one(&mut *transaction)
        .await?;
        if owns_input == 0 {
            return Err(ConversationError::NotFound);
        }

        let existing_status = sqlx::query_scalar!(
            r#"
            SELECT status
            FROM model_invocations
            WHERE input_message_id = ?
            ORDER BY attempt_number DESC
            LIMIT 1
            "#,
            input_message_id,
        )
        .fetch_optional(&mut *transaction)
        .await?;
        match existing_status.as_deref() {
            Some("running") => return Err(ConversationError::TurnInProgress),
            Some("failed" | "succeeded") => return Err(ConversationError::PreviousTurnFailed),
            Some(_) => return Err(ConversationError::InvalidStoredValue("invocation status")),
            None => {}
        }
        let now_unix = now.timestamp();
        let attempt_number = sqlx::query_scalar!(
            r#"
            SELECT COALESCE(MAX(attempt_number), 0) + 1 AS "attempt_number!"
            FROM model_invocations
            WHERE input_message_id = ?
            "#,
            input_message_id,
        )
        .fetch_one(&mut *transaction)
        .await?;
        let invocation_id = Uuid::new_v4().to_string();
        let context_window_tokens = i64::from(plan.context_window_tokens);
        let estimated_input_tokens = i64::from(plan.estimated_input_tokens);
        let requested_output_tokens = i64::from(plan.requested_output_tokens);
        let included_message_count = i64::try_from(plan.included_message_count)
            .map_err(|_| ConversationError::InvalidStoredValue("included message count"))?;
        sqlx::query!(
            r#"
            INSERT INTO model_invocations (
                id, user_id, conversation_id, input_message_id, attempt_number, status,
                selected_model_alias, requested_model_id, context_window_tokens,
                estimated_input_tokens, requested_output_tokens, included_message_count,
                started_at_unix
            )
            VALUES (?, ?, ?, ?, ?, 'running', ?, ?, ?, ?, ?, ?, ?)
            "#,
            invocation_id,
            user_id_value,
            conversation_id,
            input_message_id,
            attempt_number,
            plan.selected_model_alias,
            plan.requested_model_id,
            context_window_tokens,
            estimated_input_tokens,
            requested_output_tokens,
            included_message_count,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(invocation_id)
    }

    pub(crate) async fn complete_invocation(
        &self,
        user_id: UserId,
        invocation_id: &str,
        success: &InvocationSuccess<'_>,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user_id_value = user_id.as_i64();
        let invocation = sqlx::query!(
            r#"
            SELECT conversation_id
            FROM model_invocations
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
            invocation_id,
            user_id_value,
        )
        .fetch_optional(&mut *transaction)
        .await?
        .ok_or(ConversationError::NotFound)?;
        let sequence = next_sequence(&mut transaction, &invocation.conversation_id).await?;
        let output_message_id = Uuid::new_v4().to_string();
        let now_unix = now.timestamp();
        sqlx::query!(
            r#"
            INSERT INTO messages (
                id, user_id, conversation_id, sequence, role, content, created_at_unix
            )
            VALUES (?, ?, ?, ?, 'assistant', ?, ?)
            "#,
            output_message_id,
            user_id_value,
            invocation.conversation_id,
            sequence,
            success.text,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        let prompt_tokens = optional_i64(success.prompt_tokens, "prompt tokens")?;
        let completion_tokens = optional_i64(success.completion_tokens, "completion tokens")?;
        let total_tokens = optional_i64(success.total_tokens, "total tokens")?;
        let result = sqlx::query!(
            r#"
            UPDATE model_invocations
            SET
                output_message_id = ?,
                status = 'succeeded',
                actual_provider_model_id = ?,
                provider_request_id = ?,
                finish_reason = ?,
                prompt_tokens = ?,
                completion_tokens = ?,
                total_tokens = ?,
                provider_cost = ?,
                completed_at_unix = ?
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
            output_message_id,
            success.actual_provider_model_id,
            success.provider_request_id,
            success.finish_reason,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            success.provider_cost,
            now_unix,
            invocation_id,
            user_id_value,
        )
        .execute(&mut *transaction)
        .await?;
        if result.rows_affected() != 1 {
            return Err(ConversationError::NotFound);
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

    pub(crate) async fn fail_invocation(
        &self,
        user_id: UserId,
        invocation_id: &str,
        failure_kind: &str,
        http_status: Option<u16>,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        let http_status = http_status.map(i64::from);
        let result = sqlx::query!(
            r#"
            UPDATE model_invocations
            SET status = 'failed', failure_kind = ?, http_status = ?, completed_at_unix = ?
            WHERE id = ? AND user_id = ? AND status = 'running'
            "#,
            failure_kind,
            http_status,
            now_unix,
            invocation_id,
            user_id,
        )
        .execute(&self.pool)
        .await?;
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(ConversationError::NotFound)
        }
    }

    pub(crate) async fn new_conversation(
        &self,
        user_id: UserId,
        thread_id: i64,
        now: DateTime<Utc>,
    ) -> Result<String, ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        sqlx::query!(
            r#"
            UPDATE conversations
            SET status = 'archived', updated_at_unix = ?
            WHERE user_id = ? AND channel = 'telegram'
                AND external_thread_id = ? AND status = 'active'
            "#,
            now_unix,
            user_id,
            thread_id,
        )
        .execute(&mut *transaction)
        .await?;
        let conversation_id = Uuid::new_v4().to_string();
        sqlx::query!(
            r#"
            INSERT INTO conversations (
                id, user_id, channel, external_thread_id, status,
                created_at_unix, updated_at_unix
            )
            VALUES (?, ?, 'telegram', ?, 'active', ?, ?)
            "#,
            conversation_id,
            user_id,
            thread_id,
            now_unix,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(conversation_id)
    }

    pub(crate) async fn list_conversations(
        &self,
        user_id: UserId,
        thread_id: i64,
        limit: u32,
    ) -> Result<Vec<ConversationSummary>, ConversationError> {
        let user_id = user_id.as_i64();
        let limit = i64::from(limit);
        let rows = sqlx::query_as!(
            ConversationSummaryRow,
            r#"
            SELECT
                conversations.id,
                conversations.status,
                conversations.created_at_unix,
                conversations.updated_at_unix,
                COUNT(messages.id) AS "message_count!: i64",
                (
                    SELECT substr(first_message.content, 1, 80)
                    FROM messages AS first_message
                    WHERE first_message.conversation_id = conversations.id
                        AND first_message.user_id = conversations.user_id
                        AND first_message.role = 'user'
                    ORDER BY first_message.sequence
                    LIMIT 1
                ) AS "preview?: String"
            FROM conversations
            JOIN users ON users.id = conversations.user_id AND users.status = 'active'
            LEFT JOIN messages ON messages.conversation_id = conversations.id
                AND messages.user_id = conversations.user_id
            WHERE conversations.user_id = ?
                AND conversations.channel = 'telegram'
                AND conversations.external_thread_id = ?
            GROUP BY conversations.id
            ORDER BY conversations.updated_at_unix DESC, conversations.id
            LIMIT ?
            "#,
            user_id,
            thread_id,
            limit,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(ConversationSummary::try_from)
            .collect()
    }

    pub(crate) async fn activate_conversation(
        &self,
        user_id: UserId,
        thread_id: i64,
        conversation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        require_active_user(&mut transaction, user_id).await?;
        let user_id = user_id.as_i64();
        let owns_target = sqlx::query_scalar!(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM conversations
                WHERE id = ? AND user_id = ? AND channel = 'telegram'
                    AND external_thread_id = ?
            ) AS "owns_target!"
            "#,
            conversation_id,
            user_id,
            thread_id,
        )
        .fetch_one(&mut *transaction)
        .await?;
        if owns_target == 0 {
            return Err(ConversationError::NotFound);
        }
        let now_unix = now.timestamp();
        sqlx::query!(
            r#"
            UPDATE conversations
            SET status = 'archived', updated_at_unix = ?
            WHERE user_id = ? AND channel = 'telegram'
                AND external_thread_id = ? AND status = 'active'
            "#,
            now_unix,
            user_id,
            thread_id,
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query!(
            r#"
            UPDATE conversations
            SET status = 'active', updated_at_unix = ?
            WHERE id = ? AND user_id = ? AND channel = 'telegram'
                AND external_thread_id = ?
            "#,
            now_unix,
            conversation_id,
            user_id,
            thread_id,
        )
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn delete_conversation(
        &self,
        user_id: UserId,
        thread_id: i64,
        conversation_id: Option<&str>,
    ) -> Result<(), ConversationError> {
        let user_id = user_id.as_i64();
        let result = if let Some(conversation_id) = conversation_id {
            sqlx::query!(
                r#"
                DELETE FROM conversations
                WHERE id = ? AND user_id = ? AND channel = 'telegram'
                    AND external_thread_id = ?
                    AND EXISTS (SELECT 1 FROM users WHERE id = ? AND status = 'active')
                "#,
                conversation_id,
                user_id,
                thread_id,
                user_id,
            )
            .execute(&self.pool)
            .await?
        } else {
            sqlx::query!(
                r#"
                DELETE FROM conversations
                WHERE user_id = ? AND channel = 'telegram'
                    AND external_thread_id = ? AND status = 'active'
                    AND EXISTS (SELECT 1 FROM users WHERE id = ? AND status = 'active')
                "#,
                user_id,
                thread_id,
                user_id,
            )
            .execute(&self.pool)
            .await?
        };
        if result.rows_affected() == 1 {
            Ok(())
        } else {
            Err(ConversationError::NotFound)
        }
    }

    pub(crate) async fn export_conversations(
        &self,
        user_id: UserId,
        thread_id: i64,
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
                AND conversations.channel = 'telegram'
                AND conversations.external_thread_id = ?
                AND (? IS NULL OR conversations.id = ?)
            "#,
            user_id_value,
            thread_id,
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
                AND conversations.channel = 'telegram'
                AND conversations.external_thread_id = ?
                AND (? IS NULL OR conversations.id = ?)
            "#,
            user_id_value,
            thread_id,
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
                AND channel = 'telegram'
                AND external_thread_id = ?
                AND (? IS NULL OR id = ?)
            "#,
            user_id_value,
            thread_id,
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
                AND conversations.channel = 'telegram'
                AND conversations.external_thread_id = ?
                AND (? IS NULL OR conversations.id = ?)
            ORDER BY conversations.created_at_unix, conversations.id
            "#,
            user_id_value,
            thread_id,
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
                SELECT id, status, selected_model_alias, finish_reason,
                    prompt_tokens, completion_tokens, total_tokens,
                    started_at_unix, completed_at_unix
                FROM model_invocations
                WHERE user_id = ? AND conversation_id = ?
                ORDER BY started_at_unix, attempt_number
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

#[derive(Debug)]
struct ExistingInboundRow {
    message_id: String,
    conversation_id: String,
    existing_response: Option<String>,
    existing_attempt_status: Option<String>,
}

#[derive(Debug)]
struct ContextMessageRow {
    role: String,
    content: String,
}

#[derive(Debug)]
struct ConversationSummaryRow {
    id: String,
    status: String,
    created_at_unix: i64,
    updated_at_unix: i64,
    message_count: i64,
    preview: Option<String>,
}

impl TryFrom<ConversationSummaryRow> for ConversationSummary {
    type Error = ConversationError;

    fn try_from(row: ConversationSummaryRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            status: ConversationStatus::try_from(row.status.as_str())?,
            message_count: row
                .message_count
                .try_into()
                .map_err(|_| ConversationError::InvalidStoredValue("message count"))?,
            preview: row.preview,
            created_at_unix: row.created_at_unix,
            updated_at_unix: row.updated_at_unix,
        })
    }
}

#[derive(Debug)]
struct ExportConversationRow {
    id: String,
    status: String,
    created_at_unix: i64,
    updated_at_unix: i64,
}

#[derive(Debug)]
struct ExportMessageRow {
    id: String,
    sequence: i64,
    role: String,
    content: String,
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
    use chrono::{TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;
    use teloxide::types::UserId as TelegramUserId;

    use crate::{identity::IdentityStore, storage::connect_with_options};

    use super::{ConversationStore, InvocationPlan, InvocationSuccess};
    use crate::conversation::{ConversationError, ConversationRole, ConversationStatus};

    #[tokio::test]
    async fn persists_isolated_conversation_lifecycle() {
        let (_directory, store, _identities, admin, member) = test_store().await;
        let first = store
            .append_inbound(admin.id, 1, 10, "First message", timestamp())
            .await
            .unwrap();
        let duplicate = store
            .append_inbound(admin.id, 1, 10, "Changed duplicate", timestamp())
            .await
            .unwrap();

        assert_eq!(duplicate.message_id, first.message_id);
        assert_eq!(duplicate.conversation_id, first.conversation_id);
        assert_eq!(duplicate.existing_response, None);
        assert!(
            store
                .list_conversations(member.id, 2, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store
                .activate_conversation(member.id, 2, &first.conversation_id, timestamp())
                .await,
            Err(ConversationError::NotFound)
        ));
        assert!(matches!(
            store
                .delete_conversation(member.id, 2, Some(&first.conversation_id))
                .await,
            Err(ConversationError::NotFound)
        ));
        assert!(matches!(
            store
                .export_conversations(member.id, 2, Some(&first.conversation_id))
                .await,
            Err(ConversationError::NotFound)
        ));

        let second_id = store
            .new_conversation(admin.id, 1, timestamp())
            .await
            .unwrap();
        let history = store.list_conversations(admin.id, 1, 10).await.unwrap();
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
            .activate_conversation(admin.id, 1, &first.conversation_id, timestamp())
            .await
            .unwrap();
        let history = store.list_conversations(admin.id, 1, 10).await.unwrap();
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
        let inbound = store
            .append_inbound(admin.id, 1, 10, "Hello", timestamp())
            .await
            .unwrap();
        let invocation = store
            .begin_invocation(
                admin.id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
                timestamp(),
            )
            .await
            .unwrap();
        store
            .complete_invocation(
                admin.id,
                &invocation,
                &InvocationSuccess {
                    text: "Hello back",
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
        let duplicate = store
            .append_inbound(admin.id, 1, 10, "Hello", timestamp())
            .await
            .unwrap();
        let next = store
            .append_inbound(admin.id, 1, 11, "Follow up", timestamp())
            .await
            .unwrap();
        let context = store
            .context_messages(admin.id, &next.conversation_id, &next.message_id)
            .await
            .unwrap();
        let export = store
            .export_conversations(admin.id, 1, Some(&inbound.conversation_id))
            .await
            .unwrap();
        let actual_model = sqlx::query_scalar::<_, Option<String>>(
            "SELECT actual_provider_model_id FROM model_invocations WHERE id = ?",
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
        assert_eq!(context[2].content, "Follow up");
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
    async fn prevents_duplicate_attempts_recovers_restart_and_cascades_deletion() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        let inbound = store
            .append_inbound(admin.id, 1, 10, "Hello", timestamp())
            .await
            .unwrap();
        let first_attempt = store
            .begin_invocation(
                admin.id,
                &inbound.conversation_id,
                &inbound.message_id,
                &plan(),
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
            .export_conversations(admin.id, 1, Some(&inbound.conversation_id))
            .await
            .unwrap();

        assert_eq!(failed_status, "failed");
        assert_eq!(export.conversations[0].invocations.len(), 1);
        assert_eq!(export.conversations[0].invocations[0].status, "failed");

        store
            .delete_conversation(admin.id, 1, Some(&inbound.conversation_id))
            .await
            .unwrap();
        assert!(matches!(
            store.export_conversations(admin.id, 1, None).await,
            Err(ConversationError::NotFound)
        ));
    }

    #[tokio::test]
    async fn serializes_concurrent_message_sequences() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        let first = store.append_inbound(admin.id, 1, 10, "First", timestamp());
        let second = store.append_inbound(admin.id, 1, 11, "Second", timestamp());
        let (first, second) = tokio::join!(first, second);
        let first = first.unwrap();
        let second = second.unwrap();
        assert_eq!(first.conversation_id, second.conversation_id);

        let export = store
            .export_conversations(admin.id, 1, Some(&first.conversation_id))
            .await
            .unwrap();
        assert_eq!(export.conversations[0].messages.len(), 2);
        assert_eq!(export.conversations[0].messages[0].sequence, 1);
        assert_eq!(export.conversations[0].messages[1].sequence, 2);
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
            .bootstrap_admin(TelegramUserId(1), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let store = ConversationStore::new(pool.clone());
        let inbound = store
            .append_inbound(admin.id, 1, 10, "Persistent", timestamp())
            .await
            .unwrap();
        pool.close().await;

        let reopened = ConversationStore::new(connect_with_options(options).await.unwrap());
        let export = reopened
            .export_conversations(admin.id, 1, Some(&inbound.conversation_id))
            .await
            .unwrap();

        assert_eq!(export.conversations[0].messages[0].content, "Persistent");
    }

    #[tokio::test]
    async fn rejects_oversized_export_before_materializing_messages() {
        let (_directory, store, _identities, admin, _member) = test_store().await;
        let content = "x".repeat((super::MAX_EXPORT_CONTENT_BYTES + 1) as usize);
        store
            .append_inbound(admin.id, 1, 10, &content, timestamp())
            .await
            .unwrap();

        let error = store
            .export_conversations(admin.id, 1, None)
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
            .bootstrap_admin(TelegramUserId(1), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let invite = identities
            .create_invite(admin.id, timestamp())
            .await
            .unwrap();
        let member = identities
            .redeem_invite(
                TelegramUserId(2),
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
}
