#![allow(
    dead_code,
    reason = "context retrieval and inference worker integration are staged separately"
)]

use std::{collections::HashSet, fmt};

use chrono::{DateTime, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    FromQueryResult, IntoActiveModel, QueryFilter, QueryOrder, QuerySelect, QueryTrait,
    SqliteTransactionMode, Statement, TransactionOptions, TransactionTrait, UpdateMany,
    sea_query::{Alias, Expr, Func},
};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{
    entity::{
        memory as memory_entity, memory_creation_receipt, memory_extraction_job, memory_source,
        message, model_invocation, model_invocation_memory, model_invocation_memory_pin,
        query::active_user_ids, user_setting,
    },
    identity::UserId,
    project::ProjectId,
    recall::{Recall, fuse, vector},
};

use super::{
    AnswerMemories, AppliedMemory, ClaimTransitionOutcome, ContextMemory, CreateMemoryOutcome,
    EditMemoryOutcome, ExportedMemory, ExtractionClaim, ExtractionFailureKind,
    ExtractionFinishResult, ExtractionJob, ExtractionJobStatus, FinishExtractionOutcome,
    InferredCandidate, MAX_CONTEXT_MEMORIES, MAX_LIST_LIMIT, MAX_QUERY_BYTES, MemoryCategory,
    MemoryError, MemoryExport, MemoryFilter, MemoryId, MemoryLifecycle, MemoryOrigin,
    MemoryProject, MemoryReason, MemoryRecord, MemoryScope, MemorySource, MemoryState,
    SupersedeMemoryOutcome, UndoneCorrection, validate_content,
};

const MAX_EXPORT_RECORDS: i64 = 10_000;
const MAX_EXPORT_CONTENT_BYTES: i64 = 8 * 1024 * 1024;
const MAX_SEARCH_TERMS: usize = 8;
const MAX_INFERRED_CANDIDATES: usize = 4;

const MEMORY_SELECT: &str = r#"
    SELECT memories.id, memories.current_origin, memories.created_origin, memories.category,
        memories.content, memories.normalized_content_sha256, memories.lifecycle_status,
        memories.confidence_millis,
        memories.extractor_version, memories.extractor_model_alias,
        memories.superseded_by_memory_id, memories.expires_at_unix,
        memories.created_at_unix, memories.updated_at_unix,
        memory_sources.conversation_id AS source_conversation_id,
        memory_sources.message_id AS source_message_id
    FROM memories
    LEFT JOIN memory_sources
        ON memory_sources.memory_id = memories.id AND memory_sources.user_id = memories.user_id
"#;

#[derive(Clone, Debug)]
pub(crate) struct MemoryStore {
    db: DatabaseConnection,
    recall: Recall,
}

impl MemoryStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self {
            db,
            recall: Recall::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self::from_connection(SqlxSqliteConnector::from_sqlx_sqlite_pool(pool))
    }

    /// Recalls memories by meaning as well as words once `recall`'s model has loaded.
    pub(crate) fn with_recall(mut self, recall: Recall) -> Self {
        self.recall = recall;
        self
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, MemoryError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
    }

    /// Saves an explicit memory in `scope`. A project-scoped memory is attached to its project in
    /// the same transaction; duplicates are only found within the same scope.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_explicit(
        &self,
        user_id: UserId,
        content: &str,
        category: MemoryCategory,
        scope: MemoryScope,
        idempotency_key: &str,
        source: Option<&MemorySource>,
        now: DateTime<Utc>,
    ) -> Result<CreateMemoryOutcome, MemoryError> {
        let request =
            CreateRequest::explicit(content, category, scope, idempotency_key, source, now)?;
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let outcome = create_in_transaction_orm(&transaction, user_id, &request).await?;
        transaction.commit().await?;
        Ok(outcome)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_inferred(
        &self,
        user_id: UserId,
        content: &str,
        category: MemoryCategory,
        confidence_millis: u16,
        extractor_version: &str,
        extractor_model_alias: &str,
        idempotency_key: &str,
        source: &MemorySource,
        now: DateTime<Utc>,
    ) -> Result<CreateMemoryOutcome, MemoryError> {
        let request = CreateRequest::inferred(
            content,
            category,
            confidence_millis,
            extractor_version,
            extractor_model_alias,
            idempotency_key,
            source,
            now,
        )?;
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let inference_enabled = user_setting::Entity::find_by_id(user_id.as_i64())
            .one(&transaction)
            .await?
            .is_some_and(|settings| settings.memory_inference_enabled != 0);
        if !inference_enabled {
            return Err(MemoryError::InferenceDisabled);
        }
        let outcome = create_in_transaction_orm(&transaction, user_id, &request).await?;
        transaction.commit().await?;
        Ok(outcome)
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        filter: MemoryFilter,
        limit: u32,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(MemoryError::InvalidListLimit);
        }
        let transaction = self.db.begin().await?;
        let mut query = memory_entity::Entity::find()
            .filter(memory_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(memory_entity::Column::UserId.in_subquery(active_user_ids()))
            .order_by_desc(memory_entity::Column::UpdatedAtUnix)
            .order_by_desc(memory_entity::Column::CreatedAtUnix)
            .order_by_asc(memory_entity::Column::Id)
            .limit(u64::from(limit));
        if let Some(origin) = filter.as_origin() {
            query = query.filter(memory_entity::Column::CurrentOrigin.eq(origin));
        }
        let rows = query.all(&transaction).await?;
        if rows.is_empty() {
            require_active_user_orm(&transaction, user_id).await?;
        }
        let mut memories = Vec::with_capacity(rows.len());
        for row in rows {
            memories.push(memory_record(&transaction, row).await?);
        }
        transaction.commit().await?;
        Ok(memories)
    }

    pub(crate) async fn find(
        &self,
        user_id: UserId,
        id: MemoryId,
    ) -> Result<Option<MemoryRecord>, MemoryError> {
        let transaction = self.db.begin().await?;
        let row = memory_entity::Entity::find_by_id(id.to_string())
            .filter(memory_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(memory_entity::Column::UserId.in_subquery(active_user_ids()))
            .one(&transaction)
            .await?;
        if row.is_none() {
            require_active_user_orm(&transaction, user_id).await?;
        }
        let record = match row {
            Some(row) => Some(memory_record(&transaction, row).await?),
            None => None,
        };
        transaction.commit().await?;
        Ok(record)
    }

    pub(crate) async fn show(
        &self,
        user_id: UserId,
        id: MemoryId,
    ) -> Result<MemoryRecord, MemoryError> {
        self.find(user_id, id).await?.ok_or(MemoryError::NotFound)
    }

    pub(crate) async fn edit(
        &self,
        user_id: UserId,
        id: MemoryId,
        content: &str,
        now: DateTime<Utc>,
    ) -> Result<EditMemoryOutcome, MemoryError> {
        let content = validate_content(content)?;
        let content_hash = normalized_content_hash(&content);
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let user_id_value = user_id.as_i64();
        let id_value = id.to_string();
        let existing = memory_entity::Entity::find_by_id(&id_value)
            .filter(memory_entity::Column::UserId.eq(user_id_value))
            .one(&transaction)
            .await?;
        let Some(existing) = existing else {
            transaction.commit().await?;
            return Ok(EditMemoryOutcome::NotFound);
        };
        if existing.lifecycle_status != MemoryLifecycle::Active.as_str() {
            transaction.commit().await?;
            return Ok(EditMemoryOutcome::NotFound);
        }
        let conflict = memory_entity::Entity::find()
            .filter(memory_entity::Column::UserId.eq(user_id_value))
            .filter(memory_entity::Column::NormalizedContentSha256.eq(&content_hash))
            .filter(memory_entity::Column::CurrentOrigin.eq("explicit"))
            .filter(memory_entity::Column::LifecycleStatus.eq(MemoryLifecycle::Active.as_str()))
            .filter(memory_entity::Column::Id.ne(&id_value))
            .one(&transaction)
            .await?
            .is_some();
        if conflict {
            transaction.commit().await?;
            return Ok(EditMemoryOutcome::ContentConflict);
        }
        memory_entity::Entity::update_many()
            .col_expr(
                memory_entity::Column::CurrentOrigin,
                Expr::value("explicit"),
            )
            .col_expr(memory_entity::Column::Content, Expr::value(content))
            .col_expr(
                memory_entity::Column::NormalizedContentSha256,
                Expr::value(&content_hash),
            )
            .col_expr(
                memory_entity::Column::ExpiresAtUnix,
                Expr::value(None::<i64>),
            )
            .col_expr(
                memory_entity::Column::UpdatedAtUnix,
                Func::cust(Alias::new("MAX"))
                    .arg(Expr::col(memory_entity::Column::CreatedAtUnix))
                    .arg(now.timestamp())
                    .into(),
            )
            .filter(memory_entity::Column::Id.eq(&id_value))
            .filter(memory_entity::Column::UserId.eq(user_id_value))
            .filter(memory_entity::Column::LifecycleStatus.eq(MemoryLifecycle::Active.as_str()))
            .exec(&transaction)
            .await?;
        delete_other_inferred_duplicates_orm(&transaction, user_id_value, &content_hash, &id_value)
            .await?;
        let record = fetch_record_orm(&transaction, user_id_value, &id_value)
            .await?
            .ok_or(MemoryError::InvalidStoredValue("edited memory"))?;
        transaction.commit().await?;
        if existing.current_origin == "inferred" {
            Ok(EditMemoryOutcome::Promoted(record))
        } else {
            Ok(EditMemoryOutcome::Updated(record))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn supersede(
        &self,
        user_id: UserId,
        id: MemoryId,
        replacement_content: &str,
        scope: Option<MemoryScope>,
        idempotency_key: &str,
        source: Option<&MemorySource>,
        now: DateTime<Utc>,
    ) -> Result<SupersedeMemoryOutcome, MemoryError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let user_id_value = user_id.as_i64();
        let id_value = id.to_string();
        let existing = memory_entity::Entity::find_by_id(&id_value)
            .filter(memory_entity::Column::UserId.eq(user_id_value))
            .one(&transaction)
            .await?;
        let Some(existing) = existing else {
            transaction.commit().await?;
            return Ok(SupersedeMemoryOutcome::NotFound);
        };
        if existing.lifecycle_status == MemoryLifecycle::Superseded.as_str() {
            let replacement = existing
                .superseded_by_memory_id
                .ok_or(MemoryError::InvalidStoredValue("memory supersession"))?
                .parse()?;
            transaction.commit().await?;
            return Ok(SupersedeMemoryOutcome::AlreadySuperseded(replacement));
        }
        let category = MemoryCategory::try_from(existing.category.as_str())?;
        // Without an explicit scope, the replacement keeps the scope of the memory it replaces.
        let scope = match scope {
            Some(scope) => scope,
            None => memory_project(&transaction, user_id_value, &id_value)
                .await?
                .map_or(MemoryScope::General, |project| {
                    MemoryScope::Project(project.id)
                }),
        };
        let request = CreateRequest::explicit(
            replacement_content,
            category,
            scope,
            idempotency_key,
            source,
            now,
        )?;
        let replacement = match create_in_transaction_orm(&transaction, user_id, &request).await? {
            CreateMemoryOutcome::Created(memory)
            | CreateMemoryOutcome::Existing(memory)
            | CreateMemoryOutcome::Reactivated(memory)
            | CreateMemoryOutcome::Promoted(memory) => memory,
            CreateMemoryOutcome::PreviouslyHandled => {
                transaction.commit().await?;
                return Ok(SupersedeMemoryOutcome::PreviouslyHandled);
            }
            CreateMemoryOutcome::IdempotencyConflict => {
                transaction.commit().await?;
                return Ok(SupersedeMemoryOutcome::IdempotencyConflict);
            }
        };
        if replacement.id == id {
            transaction.commit().await?;
            return Ok(SupersedeMemoryOutcome::ContentConflict);
        }
        memory_entity::Entity::update_many()
            .col_expr(
                memory_entity::Column::LifecycleStatus,
                Expr::value(MemoryLifecycle::Superseded.as_str()),
            )
            .col_expr(
                memory_entity::Column::SupersededByMemoryId,
                Expr::value(replacement.id.to_string()),
            )
            .col_expr(
                memory_entity::Column::UpdatedAtUnix,
                Func::cust(Alias::new("MAX"))
                    .arg(Expr::col(memory_entity::Column::CreatedAtUnix))
                    .arg(now.timestamp())
                    .into(),
            )
            .filter(memory_entity::Column::Id.eq(&id_value))
            .filter(memory_entity::Column::UserId.eq(user_id_value))
            .filter(memory_entity::Column::LifecycleStatus.eq(MemoryLifecycle::Active.as_str()))
            .exec(&transaction)
            .await?;
        model_invocation_memory::Entity::delete_many()
            .filter(model_invocation_memory::Column::UserId.eq(user_id_value))
            .filter(model_invocation_memory::Column::MemoryId.eq(&id_value))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(SupersedeMemoryOutcome::Superseded {
            replaced_id: id,
            replacement: Box::new(replacement),
        })
    }

    pub(crate) async fn set_expiration(
        &self,
        user_id: UserId,
        id: MemoryId,
        expires_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<bool, MemoryError> {
        if expires_at.is_some_and(|expires_at| expires_at <= now) {
            return Err(MemoryError::InvalidExpiration);
        }
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let result = memory_entity::Entity::update_many()
            .col_expr(
                memory_entity::Column::ExpiresAtUnix,
                Expr::value(expires_at.map(|value| value.timestamp())),
            )
            .col_expr(
                memory_entity::Column::UpdatedAtUnix,
                Func::cust(Alias::new("MAX"))
                    .arg(Expr::col(memory_entity::Column::CreatedAtUnix))
                    .arg(now.timestamp())
                    .into(),
            )
            .filter(memory_entity::Column::Id.eq(id.to_string()))
            .filter(memory_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(memory_entity::Column::LifecycleStatus.eq(MemoryLifecycle::Active.as_str()))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(result.rows_affected == 1)
    }

    /// The memories pinned to the latest completed answer in a conversation (the owner's active
    /// conversation when `conversation_id` is `None`). `None` when nothing has been answered yet.
    /// Memories deleted since then are left out.
    pub(crate) async fn answer_memories(
        &self,
        user_id: UserId,
        conversation_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Option<AnswerMemories>, MemoryError> {
        #[derive(FromQueryResult)]
        struct Answer {
            id: String,
            completed_at_unix: i64,
        }
        #[derive(FromQueryResult)]
        struct Applied {
            memory_id: String,
            content_snapshot: String,
            reason: String,
            scope_project_id: Option<String>,
            project_name: Option<String>,
            project_status: Option<String>,
            lifecycle_status: String,
            expires_at_unix: Option<i64>,
            created_at_unix: i64,
        }
        let transaction = self.db.begin().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let answer = Answer::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT mi.id, mi.completed_at_unix FROM model_invocations mi \
             JOIN conversations c ON c.id = mi.conversation_id AND c.user_id = mi.user_id \
             WHERE mi.user_id = ? AND mi.status = 'succeeded' \
                 AND mi.completed_at_unix IS NOT NULL \
                 AND (c.id = ? OR (? IS NULL AND c.status = 'active')) \
             ORDER BY mi.completed_at_unix DESC, mi.started_at_unix DESC, mi.id DESC LIMIT 1",
            [
                user_id.as_i64().into(),
                conversation_id.into(),
                conversation_id.into(),
            ],
        ))
        .one(&transaction)
        .await?;
        let Some(answer) = answer else {
            transaction.commit().await?;
            return Ok(None);
        };
        let rows = Applied::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT pm.memory_id, pm.content_snapshot, pm.reason, pm.scope_project_id, \
                 p.name AS project_name, p.status AS project_status, \
                 m.lifecycle_status, m.expires_at_unix, m.created_at_unix \
             FROM model_invocation_memories pm \
             JOIN memories m ON m.id = pm.memory_id AND m.user_id = pm.user_id \
             LEFT JOIN projects p ON p.id = pm.scope_project_id AND p.user_id = pm.user_id \
             WHERE pm.model_invocation_id = ? AND pm.user_id = ? ORDER BY pm.ordinal",
            [answer.id.into(), user_id.as_i64().into()],
        ))
        .all(&transaction)
        .await?;
        transaction.commit().await?;
        let memories = rows
            .into_iter()
            .map(|row| {
                let lifecycle = MemoryLifecycle::try_from(row.lifecycle_status.as_str())?;
                let state = if lifecycle == MemoryLifecycle::Superseded {
                    MemoryState::Superseded
                } else if row.expires_at_unix.is_some_and(|at| at <= now.timestamp()) {
                    MemoryState::Expired
                } else {
                    MemoryState::Active
                };
                let project = match (row.scope_project_id, row.project_name) {
                    (Some(id), Some(name)) => Some(MemoryProject {
                        id: id
                            .parse()
                            .map_err(|_| MemoryError::InvalidStoredValue("memory project"))?,
                        name,
                        active: row.project_status.as_deref() == Some("active"),
                    }),
                    _ => None,
                };
                Ok(AppliedMemory {
                    id: row.memory_id.parse()?,
                    content: row.content_snapshot,
                    reason: MemoryReason::try_from(row.reason.as_str())?,
                    project,
                    state,
                    created_at: timestamp(row.created_at_unix)?,
                })
            })
            .collect::<Result<Vec<_>, MemoryError>>()?;
        Ok(Some(AnswerMemories {
            answered_at: timestamp(answer.completed_at_unix)?,
            memories,
        }))
    }

    /// Undoes a mistaken correction: the memories it superseded become active again, then the
    /// correction is deleted. Without a superseded memory this is the same as forgetting it.
    /// If a superseded memory's words are meanwhile active as another explicit memory, it stays
    /// superseded, now by that memory.
    pub(crate) async fn undo_correction(
        &self,
        user_id: UserId,
        id: MemoryId,
        now: DateTime<Utc>,
    ) -> Result<UndoneCorrection, MemoryError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let user_id_value = user_id.as_i64();
        let id_value = id.to_string();
        memory_entity::Entity::find_by_id(&id_value)
            .filter(memory_entity::Column::UserId.eq(user_id_value))
            .one(&transaction)
            .await?
            .ok_or(MemoryError::NotFound)?;
        let replaced = memory_entity::Entity::find()
            .filter(memory_entity::Column::UserId.eq(user_id_value))
            .filter(memory_entity::Column::SupersededByMemoryId.eq(&id_value))
            .order_by_asc(memory_entity::Column::CreatedAtUnix)
            .order_by_asc(memory_entity::Column::Id)
            .all(&transaction)
            .await?;
        let mut restored = Vec::new();
        for memory in replaced {
            // Unlink first: deleting the correction would otherwise cascade to this memory.
            let duplicate = if memory.current_origin == MemoryOrigin::Explicit.as_str() {
                find_memory_id(
                    &transaction,
                    user_id_value,
                    &memory.normalized_content_sha256,
                    "explicit",
                    None,
                    None,
                )
                .await?
                .filter(|duplicate| *duplicate != id_value)
            } else {
                None
            };
            let update = memory_entity::Entity::update_many()
                .col_expr(
                    memory_entity::Column::UpdatedAtUnix,
                    Func::cust(Alias::new("MAX"))
                        .arg(Expr::col(memory_entity::Column::UpdatedAtUnix))
                        .arg(now.timestamp())
                        .into(),
                )
                .filter(memory_entity::Column::Id.eq(&memory.id))
                .filter(memory_entity::Column::UserId.eq(user_id_value));
            match duplicate {
                Some(duplicate) => {
                    update
                        .col_expr(
                            memory_entity::Column::SupersededByMemoryId,
                            Expr::value(duplicate),
                        )
                        .exec(&transaction)
                        .await?;
                }
                None => {
                    update
                        .col_expr(
                            memory_entity::Column::LifecycleStatus,
                            Expr::value(MemoryLifecycle::Active.as_str()),
                        )
                        .col_expr(
                            memory_entity::Column::SupersededByMemoryId,
                            Expr::value(None::<String>),
                        )
                        .exec(&transaction)
                        .await?;
                    restored.push(memory.id.parse()?);
                }
            }
        }
        memory_entity::Entity::delete_many()
            .filter(memory_entity::Column::Id.eq(&id_value))
            .filter(memory_entity::Column::UserId.eq(user_id_value))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(UndoneCorrection { restored })
    }

    pub(crate) async fn forget(&self, user_id: UserId, id: MemoryId) -> Result<bool, MemoryError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let result = memory_entity::Entity::delete_many()
            .filter(memory_entity::Column::Id.eq(id.to_string()))
            .filter(memory_entity::Column::UserId.eq(user_id.as_i64()))
            .exec(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(result.rows_affected == 1)
    }

    pub(crate) async fn export(
        &self,
        user_id: UserId,
        id: Option<MemoryId>,
    ) -> Result<MemoryExport, MemoryError> {
        let transaction = self.db.begin().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let user_id_value = user_id.as_i64();
        let id_value = id.map(|value| value.to_string());
        let inference_enabled = user_setting::Entity::find_by_id(user_id_value)
            .one(&transaction)
            .await?
            .is_some_and(|settings| settings.memory_inference_enabled != 0);
        let bounds = ExportBounds::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"SELECT COUNT(*) AS record_count,
                       COALESCE(SUM(length(CAST(content AS BLOB))), 0) AS content_bytes
               FROM memories WHERE user_id = ? AND (? IS NULL OR id = ?)"#,
            [
                user_id_value.into(),
                id_value.clone().into(),
                id_value.clone().into(),
            ],
        ))
        .one(&transaction)
        .await?
        .ok_or(MemoryError::InvalidStoredValue("export bounds"))?;
        if id.is_some() && bounds.record_count == 0 {
            return Err(MemoryError::NotFound);
        }
        if bounds.record_count > MAX_EXPORT_RECORDS
            || bounds.content_bytes > MAX_EXPORT_CONTENT_BYTES
        {
            return Err(MemoryError::ExportTooLarge);
        }
        let query = format!(
            "{MEMORY_SELECT} WHERE memories.user_id = ? AND (? IS NULL OR memories.id = ?) \
             ORDER BY memories.created_at_unix, memories.id"
        );
        let rows = MemoryRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            query,
            [
                user_id_value.into(),
                id_value.clone().into(),
                id_value.into(),
            ],
        ))
        .all(&transaction)
        .await?;
        let records = rows
            .into_iter()
            .map(MemoryRecord::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit().await?;
        Ok(MemoryExport {
            inference_enabled,
            memories: records.into_iter().map(ExportedMemory::from).collect(),
        })
    }

    pub(crate) async fn inference_enabled(&self, user_id: UserId) -> Result<bool, MemoryError> {
        user_setting::Entity::find_by_id(user_id.as_i64())
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .one(&self.db)
            .await?
            .map(|settings| settings.memory_inference_enabled != 0)
            .ok_or(MemoryError::Forbidden)
    }

    pub(crate) async fn set_inference_enabled(
        &self,
        user_id: UserId,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<(), MemoryError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let now_unix = now.timestamp();
        user_setting::Entity::update_many()
            .col_expr(
                user_setting::Column::MemoryInferenceEnabled,
                Expr::value(i64::from(enabled)),
            )
            .col_expr(
                user_setting::Column::MemoryInferenceChangedAtUnix,
                Expr::value(now_unix),
            )
            .col_expr(
                user_setting::Column::UpdatedAtUnix,
                Func::cust(Alias::new("MAX"))
                    .arg(Expr::col(user_setting::Column::UpdatedAtUnix))
                    .arg(now_unix)
                    .into(),
            )
            .filter(user_setting::Column::UserId.eq(user_id.as_i64()))
            .exec(&transaction)
            .await?;
        if !enabled {
            transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    r#"UPDATE memory_extraction_jobs
                   SET status = 'cancelled', claim_token = NULL, next_retry_at_unix = NULL,
                        terminal_at_unix = MAX(
                            created_at_unix, COALESCE(claimed_at_unix, created_at_unix), ?
                        ), failure_kind = NULL
                   WHERE user_id = ? AND status IN ('pending', 'running')"#,
                    [now_unix.into(), user_id.as_i64().into()],
                ))
                .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Memories for one turn. General memories and memories of `project` (when it is active) are
    /// eligible; memories of other projects never are. Memories whose words match `query` come
    /// first; remaining slots go to the project's other memories, most recently updated first, so
    /// a project's standing preferences apply even when the message shares no words with them.
    ///
    /// Once the embedding model has loaded, memories close to `query` in meaning are fused with
    /// the word matches, so a paraphrase finds a memory that shares no words with it.
    pub(crate) async fn search_context(
        &self,
        user_id: UserId,
        query: &str,
        project: Option<ProjectId>,
        limit: usize,
        now: DateTime<Utc>,
    ) -> Result<Vec<ContextMemory>, MemoryError> {
        if query.trim().is_empty() || query.len() > MAX_QUERY_BYTES {
            return Err(MemoryError::InvalidQuery);
        }
        if limit == 0 || limit > MAX_CONTEXT_MEMORIES {
            return Err(MemoryError::InvalidContextLimit);
        }
        let fts_query = safe_fts_query(query);
        let semantic = match self.recall.embedder() {
            Some(embedder) => self
                .recall
                .embed_query(query)
                .await
                .map(|vector| (embedder, vector)),
            None => None,
        };
        if fts_query.is_empty() && project.is_none() && semantic.is_none() {
            require_active_user_orm(&self.db, user_id).await?;
            return Ok(Vec::new());
        }
        // With meaning to fuse in, take every keyword candidate so fusion can reorder them.
        let keyword_limit = if semantic.is_some() {
            MAX_CONTEXT_MEMORIES
        } else {
            limit
        };
        let keyword = self
            .keyword_context(user_id, &fts_query, project, keyword_limit, now)
            .await?;
        let rows = match semantic {
            None => keyword.into_iter().map(|row| row.context).collect(),
            Some((embedder, vector)) => {
                let similar = self
                    .similar_context(user_id, project, embedder.model_id(), &vector, now)
                    .await?;
                fuse_context(keyword, similar, limit)
            }
        };
        if rows.is_empty() {
            require_active_user_orm(&self.db, user_id).await?;
        }
        rows.into_iter().map(ContextMemory::try_from).collect()
    }

    /// Word matches (best bm25 first), then the project's standing memories.
    async fn keyword_context(
        &self,
        user_id: UserId,
        fts_query: &str,
        project: Option<ProjectId>,
        limit: usize,
        now: DateTime<Utc>,
    ) -> Result<Vec<CandidateRow>, MemoryError> {
        // Without searchable words, only the project's standing memories can apply.
        let match_filter = if fts_query.is_empty() {
            "0"
        } else {
            "memories_fts MATCH ?3"
        };
        Ok(
            CandidateRow::find_by_statement(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                format!(
                    r#"WITH {ELIGIBLE_CONTEXT_MEMORIES}, matched AS (
                   SELECT eligible.*, bm25(memories_fts) AS search_rank, 'matched' AS reason
                   FROM memories_fts
                   JOIN eligible ON eligible.memory_rowid = memories_fts.rowid
                   WHERE {match_filter}
               ), standing AS (
                   SELECT eligible.*, 0.0 AS search_rank, 'project' AS reason
                   FROM eligible
                   WHERE eligible.scope_project_id IS NOT NULL
                       AND eligible.id NOT IN (SELECT id FROM matched)
               ), candidates AS (
                   SELECT * FROM matched UNION ALL SELECT * FROM standing
               ), preferred AS (
                   SELECT *, ROW_NUMBER() OVER (
                       PARTITION BY normalized_content_sha256
                       ORDER BY CASE reason WHEN 'matched' THEN 0 ELSE 1 END,
                                CASE origin WHEN 'explicit' THEN 0 ELSE 1 END,
                                confidence_millis DESC, updated_at_unix DESC, id
                   ) AS content_choice
                   FROM candidates
               )
               SELECT id, content, origin, category, scope_project_id, reason,
                      normalized_content_sha256
               FROM preferred WHERE content_choice = 1
               ORDER BY CASE reason WHEN 'matched' THEN 0 ELSE 1 END, search_rank,
                        CASE origin WHEN 'explicit' THEN 0 ELSE 1 END,
                        confidence_millis DESC, updated_at_unix DESC, id
               LIMIT ?5"#
                ),
                [
                    user_id.as_i64().into(),
                    now.timestamp().into(),
                    fts_query.into(),
                    project.map(|id| id.to_string()).into(),
                    i64::try_from(limit)
                        .map_err(|_| MemoryError::InvalidContextLimit)?
                        .into(),
                ],
            ))
            .all(&self.db)
            .await?,
        )
    }

    /// Every eligible memory with a current vector from `model`, with its similarity to
    /// `query`.
    async fn similar_context(
        &self,
        user_id: UserId,
        project: Option<ProjectId>,
        model: &str,
        query: &[f32],
        now: DateTime<Utc>,
    ) -> Result<Vec<(CandidateRow, f32)>, MemoryError> {
        let rows = SimilarRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!(
                r#"WITH {ELIGIBLE_CONTEXT_MEMORIES}
               SELECT eligible.id, eligible.content, eligible.origin, eligible.category,
                      eligible.scope_project_id, 'matched' AS reason,
                      eligible.normalized_content_sha256, e.vector
               FROM eligible
               JOIN memory_embeddings e ON e.memory_id = eligible.id
               WHERE e.model = ?3 AND e.source_updated_at_unix = eligible.updated_at_unix"#
            ),
            [
                user_id.as_i64().into(),
                now.timestamp().into(),
                model.into(),
                project.map(|id| id.to_string()).into(),
            ],
        ))
        .all(&self.db)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let similarity = vector::similarity(query, &vector::decode(&row.vector)?)?;
                Some((row.candidate, similarity))
            })
            .collect())
    }

    pub(crate) async fn pin_invocation_memories(
        &self,
        user_id: UserId,
        invocation_id: &str,
        selected: &[ContextMemory],
        now: DateTime<Utc>,
    ) -> Result<(), MemoryError> {
        validate_selection(selected)?;
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let user_id_value = user_id.as_i64();
        let conversation_id = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id_value))
            .one(&transaction)
            .await?
            .ok_or(MemoryError::NotFound)?
            .conversation_id;
        let existing = model_invocation_memory_pin::Entity::find_by_id(invocation_id)
            .filter(model_invocation_memory_pin::Column::UserId.eq(user_id_value))
            .one(&transaction)
            .await?;
        if let Some(existing) = existing {
            let identical = existing.selected_count
                == i64::try_from(selected.len()).unwrap_or(i64::MAX)
                && invocation_selection_matches(
                    &transaction,
                    user_id_value,
                    invocation_id,
                    selected,
                )
                .await?;
            transaction.commit().await?;
            return if identical {
                Ok(())
            } else {
                Err(MemoryError::InvocationMemoryConflict)
            };
        }
        model_invocation_memory_pin::Entity::insert(
            model_invocation_memory_pin::Model {
                model_invocation_id: invocation_id.to_owned(),
                user_id: user_id_value,
                conversation_id: conversation_id.clone(),
                selected_count: i64::try_from(selected.len())
                    .map_err(|_| MemoryError::InvalidSelection)?,
                pinned_at_unix: now.timestamp(),
            }
            .into_active_model(),
        )
        .exec_without_returning(&transaction)
        .await?;
        for (ordinal, memory) in selected.iter().enumerate() {
            let owns_memory = memory_entity::Entity::find_by_id(memory.id.to_string())
                .filter(memory_entity::Column::UserId.eq(user_id_value))
                .filter(memory_entity::Column::LifecycleStatus.eq(MemoryLifecycle::Active.as_str()))
                .filter(
                    Condition::any()
                        .add(memory_entity::Column::ExpiresAtUnix.is_null())
                        .add(memory_entity::Column::ExpiresAtUnix.gt(now.timestamp())),
                )
                .one(&transaction)
                .await?
                .is_some();
            if !owns_memory {
                return Err(MemoryError::NotFound);
            }
            model_invocation_memory::Entity::insert(
                model_invocation_memory::Model {
                    model_invocation_id: invocation_id.to_owned(),
                    user_id: user_id_value,
                    conversation_id: conversation_id.clone(),
                    ordinal: i64::try_from(ordinal).map_err(|_| MemoryError::InvalidSelection)?,
                    memory_id: memory.id.to_string(),
                    content_snapshot: memory.content.clone(),
                    origin: memory.origin.as_str().to_owned(),
                    category: memory.category.as_str().to_owned(),
                    rank: ordinal as f64,
                    scope_project_id: memory.scope.project().map(|id| id.to_string()),
                    reason: memory.reason.as_str().to_owned(),
                    pinned_at_unix: now.timestamp(),
                }
                .into_active_model(),
            )
            .exec_without_returning(&transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn load_invocation_memories(
        &self,
        user_id: UserId,
        invocation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<ContextMemory>, MemoryError> {
        let transaction = self.db.begin().await?;
        let owns_invocation = model_invocation::Entity::find_by_id(invocation_id)
            .filter(model_invocation::Column::UserId.eq(user_id.as_i64()))
            .filter(model_invocation::Column::UserId.in_subquery(active_user_ids()))
            .one(&transaction)
            .await?
            .is_some();
        if !owns_invocation {
            require_active_user_orm(&transaction, user_id).await?;
            return Err(MemoryError::NotFound);
        }
        let eligible_memories = memory_entity::Entity::find()
            .select_only()
            .column(memory_entity::Column::Id)
            .filter(memory_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(memory_entity::Column::LifecycleStatus.eq(MemoryLifecycle::Active.as_str()))
            .filter(
                Condition::any()
                    .add(memory_entity::Column::ExpiresAtUnix.is_null())
                    .add(memory_entity::Column::ExpiresAtUnix.gt(now.timestamp())),
            )
            .into_query();
        let rows = model_invocation_memory::Entity::find()
            .filter(model_invocation_memory::Column::ModelInvocationId.eq(invocation_id))
            .filter(model_invocation_memory::Column::UserId.eq(user_id.as_i64()))
            .filter(model_invocation_memory::Column::MemoryId.in_subquery(eligible_memories))
            .order_by_asc(model_invocation_memory::Column::Ordinal)
            .all(&transaction)
            .await?;
        let result = rows
            .into_iter()
            .map(|row| {
                ContextMemory::try_from(ContextRow {
                    id: row.memory_id,
                    content: row.content_snapshot,
                    origin: row.origin,
                    category: row.category,
                    scope_project_id: row.scope_project_id,
                    reason: row.reason,
                })
            })
            .collect();
        transaction.commit().await?;
        result
    }

    pub(crate) async fn enqueue_extraction(
        &self,
        user_id: UserId,
        source: &MemorySource,
        extractor_version: &str,
        now: DateTime<Utc>,
    ) -> Result<ExtractionJob, MemoryError> {
        validate_extractor_value(extractor_version)?;
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let settings = user_setting::Entity::find_by_id(user_id.as_i64())
            .one(&transaction)
            .await?;
        if settings.is_none_or(|settings| settings.memory_inference_enabled == 0) {
            return Err(MemoryError::InferenceDisabled);
        }
        if message::Entity::find_by_id(&source.message_id)
            .filter(message::Column::UserId.eq(user_id.as_i64()))
            .filter(message::Column::ConversationId.eq(&source.conversation_id))
            .filter(message::Column::Role.eq("user"))
            .one(&transaction)
            .await?
            .is_none()
        {
            return Err(MemoryError::NotFound);
        }
        let user_id_value = user_id.as_i64();
        let existing = memory_extraction_job::Entity::find()
            .filter(memory_extraction_job::Column::SourceMessageId.eq(&source.message_id))
            .filter(memory_extraction_job::Column::ExtractorVersion.eq(extractor_version))
            .one(&transaction)
            .await?;
        if let Some(existing) = existing {
            let job = ExtractionJob::try_from(existing)?;
            transaction.commit().await?;
            return Ok(job);
        }
        let id = Uuid::new_v4().to_string();
        let now_unix = now.timestamp();
        let job = memory_extraction_job::Model {
            id,
            user_id: user_id_value,
            conversation_id: source.conversation_id.clone(),
            source_message_id: source.message_id.clone(),
            extractor_version: extractor_version.to_owned(),
            status: "pending".to_owned(),
            attempt_count: 0,
            claim_token: None,
            created_at_unix: now_unix,
            claimed_at_unix: None,
            next_retry_at_unix: Some(now_unix),
            terminal_at_unix: None,
            failure_kind: None,
        };
        let result = ExtractionJob::try_from(job.clone())?;
        memory_extraction_job::Entity::insert(job.into_active_model())
            .exec_without_returning(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(result)
    }

    pub(crate) async fn claim_next_extraction_job(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<ExtractionClaim>, MemoryError> {
        let transaction = self.begin_immediate().await?;
        let claim_token = Uuid::new_v4().to_string();
        let row = ClaimRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"WITH candidate AS (
                   SELECT jobs.id
                   FROM memory_extraction_jobs AS jobs
                   JOIN users ON users.id = jobs.user_id AND users.status = 'active'
                   JOIN user_settings ON user_settings.user_id = jobs.user_id
                       AND user_settings.memory_inference_enabled = 1
                   JOIN messages ON messages.id = jobs.source_message_id
                       AND messages.user_id = jobs.user_id
                       AND messages.conversation_id = jobs.conversation_id
                       AND messages.role = 'user'
                   WHERE jobs.status = 'pending' AND jobs.next_retry_at_unix <= ?
                   ORDER BY jobs.next_retry_at_unix, jobs.created_at_unix, jobs.id
                   LIMIT 1
               )
               UPDATE memory_extraction_jobs
               SET status = 'running', attempt_count = attempt_count + 1,
                   claim_token = ?, claimed_at_unix = ?, next_retry_at_unix = NULL,
                   failure_kind = NULL
               WHERE id = (SELECT id FROM candidate) AND status = 'pending'
               RETURNING id, user_id, conversation_id, source_message_id,
                          extractor_version, attempt_count, claim_token"#,
            [
                now.timestamp().into(),
                claim_token.clone().into(),
                now.timestamp().into(),
            ],
        ))
        .one(&transaction)
        .await?;
        let Some(row) = row else {
            transaction.commit().await?;
            return Ok(None);
        };
        let source_content = message::Entity::find_by_id(&row.source_message_id)
            .filter(message::Column::UserId.eq(row.user_id))
            .filter(message::Column::ConversationId.eq(&row.conversation_id))
            .filter(message::Column::Role.eq("user"))
            .one(&transaction)
            .await?
            .and_then(|message| message.content)
            .ok_or(MemoryError::JobTransitionConflict)?;
        let claim = ExtractionClaim {
            user_id: UserId::from_i64(row.user_id),
            job_id: row.id,
            source: MemorySource::new(row.conversation_id, row.source_message_id),
            source_content,
            extractor_version: row.extractor_version,
            attempt: row
                .attempt_count
                .try_into()
                .map_err(|_| MemoryError::InvalidStoredValue("job attempt count"))?,
            claim_token: row.claim_token,
        };
        transaction.commit().await?;
        Ok(Some(claim))
    }

    pub(crate) async fn finish_extraction_claim(
        &self,
        claim: &ExtractionClaim,
        candidates: &[InferredCandidate],
        extractor_model_alias: &str,
        now: DateTime<Utc>,
    ) -> Result<FinishExtractionOutcome, MemoryError> {
        let transaction = self.begin_immediate().await?;
        let user_active = crate::entity::user::Entity::find_by_id(claim.user_id.as_i64())
            .filter(crate::entity::user::Column::Status.eq("active"))
            .one(&transaction)
            .await?
            .is_some();
        if !user_active {
            if claim_is_active_orm(&transaction, claim).await? {
                cancel_claim_orm(&transaction, claim, now).await?;
            }
            transaction.commit().await?;
            return Ok(FinishExtractionOutcome::Discarded);
        }
        let inference_enabled = user_setting::Entity::find_by_id(claim.user_id.as_i64())
            .one(&transaction)
            .await?
            .is_some_and(|settings| settings.memory_inference_enabled != 0);
        if !inference_enabled {
            if claim_is_active_orm(&transaction, claim).await? {
                cancel_claim_orm(&transaction, claim, now).await?;
                transaction.commit().await?;
                return Ok(FinishExtractionOutcome::Cancelled);
            }
            transaction.commit().await?;
            return Ok(FinishExtractionOutcome::Discarded);
        }
        if !claim_is_active_orm(&transaction, claim).await? {
            transaction.commit().await?;
            return Ok(FinishExtractionOutcome::Discarded);
        }
        if candidates.len() > MAX_INFERRED_CANDIDATES {
            return Err(MemoryError::TooManyCandidates);
        }
        validate_extractor_value(extractor_model_alias)?;
        let validated = candidates
            .iter()
            .map(|candidate| {
                if candidate.confidence_millis > 1000 {
                    return Err(MemoryError::InvalidConfidence);
                }
                Ok((validate_content(&candidate.content)?, candidate))
            })
            .collect::<Result<Vec<_>, _>>()?;
        require_owned_source_orm(&transaction, claim.user_id, &claim.source, true).await?;
        let mut result = ExtractionFinishResult {
            memories: Vec::with_capacity(validated.len()),
            created_count: 0,
            existing_count: 0,
            previously_handled_count: 0,
        };
        for (ordinal, (content, candidate)) in validated.into_iter().enumerate() {
            let key = format!(
                "memory-extraction:{}:{}:{ordinal}",
                claim.source.message_id, claim.extractor_version
            );
            let request = CreateRequest::inferred(
                &content,
                candidate.category,
                candidate.confidence_millis,
                &claim.extractor_version,
                extractor_model_alias,
                &key,
                &claim.source,
                now,
            )?;
            match create_in_transaction_orm(&transaction, claim.user_id, &request).await? {
                CreateMemoryOutcome::Created(memory) => {
                    result.created_count += 1;
                    result.memories.push(memory);
                }
                CreateMemoryOutcome::Existing(memory) => {
                    result.existing_count += 1;
                    result.memories.push(memory);
                }
                CreateMemoryOutcome::Reactivated(_) => {
                    return Err(MemoryError::JobTransitionConflict);
                }
                CreateMemoryOutcome::Promoted(_) => {
                    return Err(MemoryError::JobTransitionConflict);
                }
                CreateMemoryOutcome::PreviouslyHandled => {
                    result.previously_handled_count += 1;
                }
                CreateMemoryOutcome::IdempotencyConflict => {
                    return Err(MemoryError::JobTransitionConflict);
                }
            }
        }
        let completed = claimed_extraction_job(claim)
            .col_expr(
                memory_extraction_job::Column::Status,
                Expr::value("completed"),
            )
            .col_expr(
                memory_extraction_job::Column::ClaimToken,
                Expr::value(None::<String>),
            )
            .col_expr(
                memory_extraction_job::Column::TerminalAtUnix,
                Expr::value(now.timestamp()),
            )
            .col_expr(
                memory_extraction_job::Column::FailureKind,
                Expr::value(None::<String>),
            )
            .exec(&transaction)
            .await?;
        if completed.rows_affected != 1 {
            return Err(MemoryError::JobTransitionConflict);
        }
        transaction.commit().await?;
        Ok(FinishExtractionOutcome::Completed(result))
    }

    pub(crate) async fn fail_extraction_claim(
        &self,
        claim: &ExtractionClaim,
        failure: ExtractionFailureKind,
        retry_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<ClaimTransitionOutcome, MemoryError> {
        let transaction = self.begin_immediate().await?;
        let (status, terminal_at) = if retry_at.is_some() {
            ("pending", None)
        } else {
            ("failed", Some(now.timestamp()))
        };
        let mut update = claimed_extraction_job(claim)
            .col_expr(memory_extraction_job::Column::Status, Expr::value(status))
            .col_expr(
                memory_extraction_job::Column::ClaimToken,
                Expr::value(None::<String>),
            )
            .col_expr(
                memory_extraction_job::Column::NextRetryAtUnix,
                Expr::value(retry_at.map(|value| value.timestamp())),
            )
            .col_expr(
                memory_extraction_job::Column::TerminalAtUnix,
                Expr::value(terminal_at),
            )
            .col_expr(
                memory_extraction_job::Column::FailureKind,
                Expr::value(failure.as_str()),
            );
        if retry_at.is_some() {
            update = update.col_expr(
                memory_extraction_job::Column::ClaimedAtUnix,
                Expr::value(None::<i64>),
            );
        }
        let result = update.exec(&transaction).await?;
        if result.rows_affected != 1 {
            transaction.commit().await?;
            return Ok(ClaimTransitionOutcome::Discarded);
        }
        transaction.commit().await?;
        Ok(ClaimTransitionOutcome::Applied)
    }

    pub(crate) async fn cancel_extraction_job(
        &self,
        user_id: UserId,
        job_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, MemoryError> {
        let transaction = self.begin_immediate().await?;
        require_active_user_orm(&transaction, user_id).await?;
        let result = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"UPDATE memory_extraction_jobs
               SET status = 'cancelled', claim_token = NULL, next_retry_at_unix = NULL,
                   terminal_at_unix = MAX(
                       created_at_unix, COALESCE(claimed_at_unix, created_at_unix), ?
                   ), failure_kind = NULL
               WHERE id = ? AND user_id = ? AND status IN ('pending', 'running')"#,
                [
                    now.timestamp().into(),
                    job_id.into(),
                    user_id.as_i64().into(),
                ],
            ))
            .await?;
        transaction.commit().await?;
        Ok(result.rows_affected() == 1)
    }

    pub(crate) async fn recover_stale_extraction_jobs(
        &self,
        stale_before: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<u64, MemoryError> {
        let result = memory_extraction_job::Entity::update_many()
            .col_expr(
                memory_extraction_job::Column::Status,
                Expr::value("pending"),
            )
            .col_expr(
                memory_extraction_job::Column::ClaimToken,
                Expr::value(None::<String>),
            )
            .col_expr(
                memory_extraction_job::Column::ClaimedAtUnix,
                Expr::value(None::<i64>),
            )
            .col_expr(
                memory_extraction_job::Column::NextRetryAtUnix,
                Expr::value(now.timestamp()),
            )
            .col_expr(
                memory_extraction_job::Column::TerminalAtUnix,
                Expr::value(None::<i64>),
            )
            .col_expr(
                memory_extraction_job::Column::FailureKind,
                Expr::value("interrupted"),
            )
            .filter(memory_extraction_job::Column::Status.eq("running"))
            .filter(memory_extraction_job::Column::ClaimedAtUnix.lte(stale_before.timestamp()))
            .exec(&self.db)
            .await?;
        Ok(result.rows_affected)
    }
}

fn claimed_extraction_job(claim: &ExtractionClaim) -> UpdateMany<memory_extraction_job::Entity> {
    memory_extraction_job::Entity::update_many()
        .filter(memory_extraction_job::Column::Id.eq(&claim.job_id))
        .filter(memory_extraction_job::Column::UserId.eq(claim.user_id.as_i64()))
        .filter(memory_extraction_job::Column::Status.eq("running"))
        .filter(memory_extraction_job::Column::ClaimToken.eq(&claim.claim_token))
        .filter(memory_extraction_job::Column::AttemptCount.eq(i64::from(claim.attempt)))
}

async fn claim_is_active_orm<C: ConnectionTrait>(
    connection: &C,
    claim: &ExtractionClaim,
) -> Result<bool, MemoryError> {
    Ok(memory_extraction_job::Entity::find_by_id(&claim.job_id)
        .filter(memory_extraction_job::Column::UserId.eq(claim.user_id.as_i64()))
        .filter(memory_extraction_job::Column::Status.eq("running"))
        .filter(memory_extraction_job::Column::ConversationId.eq(&claim.source.conversation_id))
        .filter(memory_extraction_job::Column::SourceMessageId.eq(&claim.source.message_id))
        .filter(memory_extraction_job::Column::ExtractorVersion.eq(&claim.extractor_version))
        .filter(memory_extraction_job::Column::ClaimToken.eq(&claim.claim_token))
        .filter(memory_extraction_job::Column::AttemptCount.eq(i64::from(claim.attempt)))
        .one(connection)
        .await?
        .is_some())
}

async fn cancel_claim_orm<C: ConnectionTrait>(
    connection: &C,
    claim: &ExtractionClaim,
    now: DateTime<Utc>,
) -> Result<(), MemoryError> {
    let result = connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"UPDATE memory_extraction_jobs
               SET status = 'cancelled', claim_token = NULL, next_retry_at_unix = NULL,
                   terminal_at_unix = MAX(
                       created_at_unix, COALESCE(claimed_at_unix, created_at_unix), ?
                   ), failure_kind = NULL
               WHERE id = ? AND user_id = ? AND status = 'running'
                   AND claim_token = ? AND attempt_count = ?"#,
            [
                now.timestamp().into(),
                claim.job_id.clone().into(),
                claim.user_id.as_i64().into(),
                claim.claim_token.clone().into(),
                i64::from(claim.attempt).into(),
            ],
        ))
        .await?;
    if result.rows_affected() == 1 {
        Ok(())
    } else {
        Err(MemoryError::JobTransitionConflict)
    }
}

struct CreateRequest<'a> {
    content: String,
    category: MemoryCategory,
    scope: MemoryScope,
    idempotency_key: &'a str,
    source: Option<&'a MemorySource>,
    confidence_millis: Option<u16>,
    extractor_version: Option<&'a str>,
    extractor_model_alias: Option<&'a str>,
    now: DateTime<Utc>,
}

impl<'a> CreateRequest<'a> {
    fn explicit(
        content: &str,
        category: MemoryCategory,
        scope: MemoryScope,
        idempotency_key: &'a str,
        source: Option<&'a MemorySource>,
        now: DateTime<Utc>,
    ) -> Result<Self, MemoryError> {
        validate_idempotency_key(idempotency_key)?;
        Ok(Self {
            content: validate_content(content)?,
            category,
            scope,
            idempotency_key,
            source,
            confidence_millis: None,
            extractor_version: None,
            extractor_model_alias: None,
            now,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn inferred(
        content: &str,
        category: MemoryCategory,
        confidence_millis: u16,
        extractor_version: &'a str,
        extractor_model_alias: &'a str,
        idempotency_key: &'a str,
        source: &'a MemorySource,
        now: DateTime<Utc>,
    ) -> Result<Self, MemoryError> {
        if confidence_millis > 1000 {
            return Err(MemoryError::InvalidConfidence);
        }
        validate_extractor_metadata(extractor_version, extractor_model_alias)?;
        validate_idempotency_key(idempotency_key)?;
        Ok(Self {
            content: validate_content(content)?,
            category,
            scope: MemoryScope::General,
            idempotency_key,
            source: Some(source),
            confidence_millis: Some(confidence_millis),
            extractor_version: Some(extractor_version),
            extractor_model_alias: Some(extractor_model_alias),
            now,
        })
    }

    fn origin(&self) -> MemoryOrigin {
        if self.confidence_millis.is_some() {
            MemoryOrigin::Inferred
        } else {
            MemoryOrigin::Explicit
        }
    }
}

async fn create_in_transaction_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    request: &CreateRequest<'_>,
) -> Result<CreateMemoryOutcome, MemoryError> {
    let user_id_value = user_id.as_i64();
    let origin = request.origin();
    let key_hash = hash_hex(request.idempotency_key.as_bytes());
    let payload_hash = creation_payload_hash(request);
    let receipt = memory_creation_receipt::Entity::find_by_id((user_id_value, key_hash.clone()))
        .one(connection)
        .await?;
    if let Some(receipt) = receipt {
        if receipt.payload_sha256 != payload_hash {
            return Ok(CreateMemoryOutcome::IdempotencyConflict);
        }
        let Some(memory_id) = receipt.memory_id else {
            return Ok(CreateMemoryOutcome::PreviouslyHandled);
        };
        return fetch_record_orm(connection, user_id_value, &memory_id)
            .await?
            .map(CreateMemoryOutcome::Existing)
            .ok_or(MemoryError::InvalidStoredValue("receipt memory"));
    }
    if let Some(source) = request.source {
        require_owned_source_orm(
            connection,
            user_id,
            source,
            origin == MemoryOrigin::Inferred,
        )
        .await?;
    }
    if let MemoryScope::Project(project) = request.scope {
        require_active_project(connection, user_id_value, project).await?;
    }
    let content_hash = normalized_content_hash(&request.content);
    let existing_id = if origin == MemoryOrigin::Explicit {
        find_memory_id(
            connection,
            user_id_value,
            &content_hash,
            "explicit",
            None,
            None,
        )
        .await?
    } else {
        find_memory_id(
            connection,
            user_id_value,
            &content_hash,
            "explicit",
            None,
            Some(request.now.timestamp()),
        )
        .await?
        .or(find_memory_id(
            connection,
            user_id_value,
            &content_hash,
            "inferred",
            request.source,
            Some(request.now.timestamp()),
        )
        .await?)
    };
    let (outcome, memory_id) = if let Some(existing_id) = existing_id {
        let mut record = fetch_record_orm(connection, user_id_value, &existing_id)
            .await?
            .ok_or(MemoryError::InvalidStoredValue("deduplicated memory"))?;
        let expired = record
            .expires_at
            .is_some_and(|expires_at| expires_at <= request.now);
        if origin == MemoryOrigin::Explicit && expired {
            memory_entity::Entity::update_many()
                .col_expr(
                    memory_entity::Column::ExpiresAtUnix,
                    Expr::value(None::<i64>),
                )
                .col_expr(
                    memory_entity::Column::UpdatedAtUnix,
                    Func::cust(Alias::new("MAX"))
                        .arg(Expr::col(memory_entity::Column::CreatedAtUnix))
                        .arg(request.now.timestamp())
                        .into(),
                )
                .filter(memory_entity::Column::Id.eq(&existing_id))
                .filter(memory_entity::Column::UserId.eq(user_id_value))
                .exec(connection)
                .await?;
            record = fetch_record_orm(connection, user_id_value, &existing_id)
                .await?
                .ok_or(MemoryError::InvalidStoredValue("reactivated memory"))?;
            (CreateMemoryOutcome::Reactivated(record), existing_id)
        } else {
            (CreateMemoryOutcome::Existing(record), existing_id)
        }
    } else if origin == MemoryOrigin::Explicit {
        if let Some(inferred_id) =
            preferred_inferred_id(connection, user_id_value, &content_hash).await?
        {
            memory_entity::Entity::update_many()
                .col_expr(
                    memory_entity::Column::CurrentOrigin,
                    Expr::value("explicit"),
                )
                .col_expr(
                    memory_entity::Column::Category,
                    Expr::value(request.category.as_str()),
                )
                .col_expr(
                    memory_entity::Column::Content,
                    Expr::value(&request.content),
                )
                .col_expr(
                    memory_entity::Column::NormalizedContentSha256,
                    Expr::value(&content_hash),
                )
                .col_expr(
                    memory_entity::Column::ExpiresAtUnix,
                    Expr::value(None::<i64>),
                )
                .col_expr(
                    memory_entity::Column::UpdatedAtUnix,
                    Func::cust(Alias::new("MAX"))
                        .arg(Expr::col(memory_entity::Column::CreatedAtUnix))
                        .arg(request.now.timestamp())
                        .into(),
                )
                .filter(memory_entity::Column::Id.eq(&inferred_id))
                .filter(memory_entity::Column::UserId.eq(user_id_value))
                .filter(memory_entity::Column::CurrentOrigin.eq("inferred"))
                .exec(connection)
                .await?;
            let record = fetch_record_orm(connection, user_id_value, &inferred_id)
                .await?
                .ok_or(MemoryError::InvalidStoredValue("promoted memory"))?;
            delete_other_inferred_duplicates_orm(
                connection,
                user_id_value,
                &content_hash,
                &inferred_id,
            )
            .await?;
            (CreateMemoryOutcome::Promoted(record), inferred_id)
        } else {
            insert_memory_orm(connection, user_id, request, &content_hash).await?
        }
    } else {
        insert_memory_orm(connection, user_id, request, &content_hash).await?
    };
    let outcome = match outcome {
        CreateMemoryOutcome::Created(mut record) => {
            if let MemoryScope::Project(project) = request.scope {
                attach_to_project(connection, user_id_value, project, &memory_id, request.now)
                    .await?;
                record.project = memory_project(connection, user_id_value, &memory_id).await?;
            }
            CreateMemoryOutcome::Created(record)
        }
        CreateMemoryOutcome::Existing(record)
        | CreateMemoryOutcome::Reactivated(record)
        | CreateMemoryOutcome::Promoted(record)
            if origin == MemoryOrigin::Explicit
                && record.project.as_ref().map(|project| project.id) != request.scope.project() =>
        {
            // The same words already form a memory in another scope (one active explicit memory
            // per wording). Refusing rolls back any reactivation or promotion above.
            return Err(MemoryError::ScopeConflict(record.id));
        }
        outcome => outcome,
    };
    memory_creation_receipt::Entity::insert(
        memory_creation_receipt::Model {
            user_id: user_id_value,
            idempotency_key_sha256: key_hash,
            payload_sha256: payload_hash,
            memory_id: Some(memory_id),
            handled_at_unix: request.now.timestamp(),
        }
        .into_active_model(),
    )
    .exec_without_returning(connection)
    .await?;
    Ok(outcome)
}

async fn require_owned_source_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    source: &MemorySource,
    require_user_role: bool,
) -> Result<(), MemoryError> {
    let mut query = message::Entity::find_by_id(&source.message_id)
        .filter(message::Column::UserId.eq(user_id.as_i64()))
        .filter(message::Column::ConversationId.eq(&source.conversation_id));
    if require_user_role {
        query = query.filter(message::Column::Role.eq("user"));
    }
    if query.one(connection).await?.is_some() {
        Ok(())
    } else {
        Err(MemoryError::NotFound)
    }
}

async fn find_memory_id<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    content_hash: &str,
    origin: &str,
    source: Option<&MemorySource>,
    eligible_after: Option<i64>,
) -> Result<Option<String>, MemoryError> {
    let mut query = memory_entity::Entity::find()
        .filter(memory_entity::Column::UserId.eq(user_id))
        .filter(memory_entity::Column::NormalizedContentSha256.eq(content_hash))
        .filter(memory_entity::Column::CurrentOrigin.eq(origin))
        .filter(memory_entity::Column::LifecycleStatus.eq("active"));
    if let Some(eligible_after) = eligible_after {
        query = query.filter(
            Condition::any()
                .add(memory_entity::Column::ExpiresAtUnix.is_null())
                .add(memory_entity::Column::ExpiresAtUnix.gt(eligible_after)),
        );
    }
    if let Some(source) = source {
        let source_ids = memory_source::Entity::find()
            .filter(memory_source::Column::UserId.eq(user_id))
            .filter(memory_source::Column::ConversationId.eq(&source.conversation_id))
            .filter(memory_source::Column::MessageId.eq(&source.message_id))
            .all(connection)
            .await?
            .into_iter()
            .map(|source| source.memory_id)
            .collect::<Vec<_>>();
        if source_ids.is_empty() {
            return Ok(None);
        }
        query = query.filter(memory_entity::Column::Id.is_in(source_ids));
    }
    Ok(query
        .order_by_desc(memory_entity::Column::ConfidenceMillis)
        .order_by_desc(memory_entity::Column::UpdatedAtUnix)
        .order_by_asc(memory_entity::Column::Id)
        .one(connection)
        .await?
        .map(|memory| memory.id))
}

async fn preferred_inferred_id<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    content_hash: &str,
) -> Result<Option<String>, MemoryError> {
    find_memory_id(connection, user_id, content_hash, "inferred", None, None).await
}

/// Checks that a project exists, belongs to the owner, and is active.
async fn require_active_project<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    project: ProjectId,
) -> Result<(), MemoryError> {
    let found = connection
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT 1 FROM projects WHERE id = ? AND user_id = ? AND status = 'active'",
            [project.to_string().into(), user_id.into()],
        ))
        .await?;
    found.map(|_| ()).ok_or(MemoryError::ProjectNotFound)
}

/// Attaches a new memory to its project and bumps the project's revision.
async fn attach_to_project<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    project: ProjectId,
    memory_id: &str,
    now: DateTime<Utc>,
) -> Result<(), MemoryError> {
    let project_id = project.to_string();
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO project_memories (project_id, user_id, memory_id, attached_at_unix) \
             VALUES (?, ?, ?, ?)",
            [
                project_id.clone().into(),
                user_id.into(),
                memory_id.into(),
                now.timestamp().into(),
            ],
        ))
        .await
        .map_err(|error| {
            if error.to_string().contains("project resource limit") {
                MemoryError::ProjectMemoryLimit
            } else {
                MemoryError::Orm(error)
            }
        })?;
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE projects SET revision = revision + 1, \
             updated_at_unix = MAX(updated_at_unix, ?) WHERE id = ? AND user_id = ?",
            [now.timestamp().into(), project_id.into(), user_id.into()],
        ))
        .await?;
    Ok(())
}

async fn insert_memory_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    request: &CreateRequest<'_>,
    content_hash: &str,
) -> Result<(CreateMemoryOutcome, String), MemoryError> {
    let id = MemoryId::new();
    let id_value = id.to_string();
    let user_id_value = user_id.as_i64();
    if let Some(source) = request.source {
        memory_source::Entity::insert(
            memory_source::Model {
                memory_id: id_value.clone(),
                user_id: user_id_value,
                conversation_id: source.conversation_id.clone(),
                message_id: source.message_id.clone(),
                created_at_unix: request.now.timestamp(),
            }
            .into_active_model(),
        )
        .exec_without_returning(connection)
        .await?;
    }
    let origin = request.origin();
    let model = memory_entity::Model {
        id: id_value.clone(),
        user_id: user_id_value,
        current_origin: origin.as_str().to_owned(),
        created_origin: origin.as_str().to_owned(),
        category: request.category.as_str().to_owned(),
        content: request.content.clone(),
        normalized_content_sha256: content_hash.to_owned(),
        lifecycle_status: MemoryLifecycle::Active.as_str().to_owned(),
        confidence_millis: request.confidence_millis.map(i64::from),
        extractor_version: request.extractor_version.map(str::to_owned),
        extractor_model_alias: request.extractor_model_alias.map(str::to_owned),
        source_memory_id: request.source.map(|_| id_value.clone()),
        superseded_by_memory_id: None,
        expires_at_unix: None,
        created_at_unix: request.now.timestamp(),
        updated_at_unix: request.now.timestamp(),
    };
    memory_entity::Entity::insert(model.clone().into_active_model())
        .exec_without_returning(connection)
        .await?;
    let record = memory_record(connection, model).await?;
    Ok((CreateMemoryOutcome::Created(record), id_value))
}

async fn fetch_record_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    id: &str,
) -> Result<Option<MemoryRecord>, MemoryError> {
    let row = memory_entity::Entity::find_by_id(id)
        .filter(memory_entity::Column::UserId.eq(user_id))
        .one(connection)
        .await?;
    match row {
        Some(row) => Ok(Some(memory_record(connection, row).await?)),
        None => Ok(None),
    }
}

async fn delete_other_inferred_duplicates_orm<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    content_hash: &str,
    preserved_id: &str,
) -> Result<(), MemoryError> {
    memory_entity::Entity::delete_many()
        .filter(memory_entity::Column::UserId.eq(user_id))
        .filter(memory_entity::Column::NormalizedContentSha256.eq(content_hash))
        .filter(memory_entity::Column::CurrentOrigin.eq("inferred"))
        .filter(memory_entity::Column::LifecycleStatus.eq("active"))
        .filter(memory_entity::Column::Id.ne(preserved_id))
        .exec(connection)
        .await?;
    Ok(())
}

async fn require_active_user_orm<C: sea_orm::ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), MemoryError> {
    let active = crate::entity::user::Entity::find_by_id(user_id.as_i64())
        .filter(crate::entity::user::Column::Status.eq("active"))
        .one(connection)
        .await?;
    if active.is_some() {
        Ok(())
    } else {
        Err(MemoryError::Forbidden)
    }
}

async fn memory_record<C: sea_orm::ConnectionTrait>(
    connection: &C,
    row: memory_entity::Model,
) -> Result<MemoryRecord, MemoryError> {
    let source = memory_source::Entity::find_by_id(&row.id)
        .filter(memory_source::Column::UserId.eq(row.user_id))
        .one(connection)
        .await?;
    let user_id = row.user_id;
    let mut record = MemoryRecord::try_from(MemoryRow {
        id: row.id,
        current_origin: row.current_origin,
        created_origin: row.created_origin,
        category: row.category,
        content: row.content,
        normalized_content_sha256: row.normalized_content_sha256,
        lifecycle_status: row.lifecycle_status,
        confidence_millis: row.confidence_millis,
        extractor_version: row.extractor_version,
        extractor_model_alias: row.extractor_model_alias,
        superseded_by_memory_id: row.superseded_by_memory_id,
        expires_at_unix: row.expires_at_unix,
        created_at_unix: row.created_at_unix,
        updated_at_unix: row.updated_at_unix,
        source_conversation_id: source.as_ref().map(|source| source.conversation_id.clone()),
        source_message_id: source.map(|source| source.message_id),
    })?;
    record.project = memory_project(connection, user_id, &record.id.to_string()).await?;
    Ok(record)
}

async fn memory_project<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    memory_id: &str,
) -> Result<Option<MemoryProject>, MemoryError> {
    #[derive(FromQueryResult)]
    struct Row {
        id: String,
        name: String,
        status: String,
    }
    let row = Row::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT p.id, p.name, p.status FROM project_memories pm \
         JOIN projects p ON p.id = pm.project_id AND p.user_id = pm.user_id \
         WHERE pm.user_id = ? AND pm.memory_id = ?",
        [user_id.into(), memory_id.into()],
    ))
    .one(connection)
    .await?;
    row.map(|row| {
        Ok(MemoryProject {
            id: row
                .id
                .parse()
                .map_err(|_| MemoryError::InvalidStoredValue("memory project"))?,
            name: row.name,
            active: row.status == "active",
        })
    })
    .transpose()
}

#[derive(FromQueryResult)]
struct MemoryRow {
    id: String,
    current_origin: String,
    created_origin: String,
    category: String,
    content: String,
    normalized_content_sha256: String,
    lifecycle_status: String,
    confidence_millis: Option<i64>,
    extractor_version: Option<String>,
    extractor_model_alias: Option<String>,
    superseded_by_memory_id: Option<String>,
    expires_at_unix: Option<i64>,
    created_at_unix: i64,
    updated_at_unix: i64,
    source_conversation_id: Option<String>,
    source_message_id: Option<String>,
}

impl TryFrom<MemoryRow> for MemoryRecord {
    type Error = MemoryError;

    fn try_from(row: MemoryRow) -> Result<Self, Self::Error> {
        if row.normalized_content_sha256 != normalized_content_hash(&row.content) {
            return Err(MemoryError::InvalidStoredValue("normalized content hash"));
        }
        let source = match (row.source_conversation_id, row.source_message_id) {
            (Some(conversation_id), Some(message_id)) => {
                Some(MemorySource::new(conversation_id, message_id))
            }
            (None, None) => None,
            _ => return Err(MemoryError::InvalidStoredValue("memory source")),
        };
        Ok(Self {
            id: row.id.parse()?,
            current_origin: MemoryOrigin::try_from(row.current_origin.as_str())?,
            created_origin: MemoryOrigin::try_from(row.created_origin.as_str())?,
            category: MemoryCategory::try_from(row.category.as_str())?,
            content: row.content,
            lifecycle: MemoryLifecycle::try_from(row.lifecycle_status.as_str())?,
            confidence_millis: row
                .confidence_millis
                .map(|value| value.try_into().map_err(|_| MemoryError::InvalidConfidence))
                .transpose()?,
            extractor_version: row.extractor_version,
            extractor_model_alias: row.extractor_model_alias,
            source,
            superseded_by: row
                .superseded_by_memory_id
                .map(|id| id.parse())
                .transpose()?,
            expires_at: row.expires_at_unix.map(timestamp).transpose()?,
            created_at: timestamp(row.created_at_unix)?,
            updated_at: timestamp(row.updated_at_unix)?,
            project: None,
        })
    }
}

impl From<MemoryRecord> for ExportedMemory {
    fn from(record: MemoryRecord) -> Self {
        Self {
            id: record.id,
            current_origin: record.current_origin,
            created_origin: record.created_origin,
            category: record.category,
            content: record.content,
            lifecycle: record.lifecycle,
            confidence_millis: record.confidence_millis,
            extractor_version: record.extractor_version,
            extractor_model_alias: record.extractor_model_alias,
            source: record.source,
            superseded_by: record.superseded_by,
            expires_at_unix: record.expires_at.map(|value| value.timestamp()),
            created_at_unix: record.created_at.timestamp(),
            updated_at_unix: record.updated_at.timestamp(),
        }
    }
}

/// Eligible memories for one turn, as `WITH eligible AS (...)`: the owner's (`?1`) active,
/// unexpired (`?2`) memories, inferred ones only while inference is on, and project memories
/// only of the active project (`?4`).
const ELIGIBLE_CONTEXT_MEMORIES: &str = r#"eligible AS (
    SELECT memories.rowid AS memory_rowid, memories.id, memories.content,
           memories.normalized_content_sha256,
           memories.current_origin AS origin, memories.category,
           memories.confidence_millis, memories.updated_at_unix,
           pm.project_id AS scope_project_id
    FROM memories
    JOIN users ON users.id = memories.user_id AND users.status = 'active'
    JOIN user_settings ON user_settings.user_id = memories.user_id
    LEFT JOIN project_memories pm
        ON pm.memory_id = memories.id AND pm.user_id = memories.user_id
    LEFT JOIN projects p ON p.id = pm.project_id AND p.user_id = pm.user_id
    WHERE memories.user_id = ?1
        AND memories.lifecycle_status = 'active'
        AND (memories.expires_at_unix IS NULL OR memories.expires_at_unix > ?2)
        AND (memories.current_origin = 'explicit'
            OR user_settings.memory_inference_enabled = 1)
        AND (pm.project_id IS NULL
            OR (pm.project_id = ?4 AND p.status = 'active'))
)"#;

#[derive(Clone, FromQueryResult)]
struct ContextRow {
    id: String,
    content: String,
    origin: String,
    category: String,
    scope_project_id: Option<String>,
    reason: String,
}

/// A context memory with what tells duplicates apart.
#[derive(Clone, FromQueryResult)]
struct CandidateRow {
    #[sea_orm(nested)]
    context: ContextRow,
    normalized_content_sha256: String,
}

#[derive(FromQueryResult)]
struct SimilarRow {
    #[sea_orm(nested)]
    candidate: CandidateRow,
    vector: Vec<u8>,
}

/// Word matches fused with meaning matches, one memory per distinct content, then the
/// project's standing memories in the slots left, at most `limit` in all.
fn fuse_context(
    keyword: Vec<CandidateRow>,
    similar: Vec<(CandidateRow, f32)>,
    limit: usize,
) -> Vec<ContextRow> {
    let (matched, standing): (Vec<CandidateRow>, Vec<CandidateRow>) = keyword
        .into_iter()
        .partition(|row| row.context.reason == "matched");
    let keyword_ids: Vec<String> = matched.iter().map(|row| row.context.id.clone()).collect();
    let similar_ids: Vec<(String, f32)> = similar
        .iter()
        .map(|(row, similarity)| (row.context.id.clone(), *similarity))
        .collect();
    let mut rows: std::collections::HashMap<String, CandidateRow> = similar
        .into_iter()
        .map(|(row, _)| (row.context.id.clone(), row))
        .collect();
    // A word match keeps the row its query chose.
    rows.extend(matched.into_iter().map(|row| (row.context.id.clone(), row)));

    let mut seen_contents = HashSet::new();
    let mut fused: Vec<CandidateRow> = fuse::fuse(&keyword_ids, &similar_ids, fuse::MIN_SIMILARITY)
        .into_iter()
        .filter_map(|id| rows.remove(&id))
        .filter(|row| seen_contents.insert(row.normalized_content_sha256.clone()))
        .collect();
    let fused_ids: HashSet<String> = fused.iter().map(|row| row.context.id.clone()).collect();
    fused.extend(standing.into_iter().filter(|row| {
        !fused_ids.contains(&row.context.id)
            && seen_contents.insert(row.normalized_content_sha256.clone())
    }));
    fused
        .into_iter()
        .take(limit)
        .map(|row| row.context)
        .collect()
}

impl TryFrom<ContextRow> for ContextMemory {
    type Error = MemoryError;

    fn try_from(row: ContextRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id.parse()?,
            content: row.content,
            origin: MemoryOrigin::try_from(row.origin.as_str())?,
            category: MemoryCategory::try_from(row.category.as_str())?,
            scope: match row.scope_project_id {
                None => MemoryScope::General,
                Some(id) => MemoryScope::Project(
                    id.parse()
                        .map_err(|_| MemoryError::InvalidStoredValue("memory scope"))?,
                ),
            },
            reason: MemoryReason::try_from(row.reason.as_str())?,
        })
    }
}

#[derive(FromQueryResult)]
struct ExportBounds {
    record_count: i64,
    content_bytes: i64,
}

struct JobRow {
    id: String,
    conversation_id: String,
    source_message_id: String,
    extractor_version: String,
    status: String,
    attempt_count: i64,
    created_at_unix: i64,
    claimed_at_unix: Option<i64>,
    next_retry_at_unix: Option<i64>,
    terminal_at_unix: Option<i64>,
    failure_kind: Option<String>,
}

impl TryFrom<memory_extraction_job::Model> for ExtractionJob {
    type Error = MemoryError;

    fn try_from(row: memory_extraction_job::Model) -> Result<Self, Self::Error> {
        JobRow {
            id: row.id,
            conversation_id: row.conversation_id,
            source_message_id: row.source_message_id,
            extractor_version: row.extractor_version,
            status: row.status,
            attempt_count: row.attempt_count,
            created_at_unix: row.created_at_unix,
            claimed_at_unix: row.claimed_at_unix,
            next_retry_at_unix: row.next_retry_at_unix,
            terminal_at_unix: row.terminal_at_unix,
            failure_kind: row.failure_kind,
        }
        .try_into()
    }
}

impl TryFrom<JobRow> for ExtractionJob {
    type Error = MemoryError;

    fn try_from(row: JobRow) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row.id,
            source: MemorySource::new(row.conversation_id, row.source_message_id),
            extractor_version: row.extractor_version,
            status: ExtractionJobStatus::try_from(row.status.as_str())?,
            attempt_count: row
                .attempt_count
                .try_into()
                .map_err(|_| MemoryError::InvalidStoredValue("job attempt count"))?,
            created_at: timestamp(row.created_at_unix)?,
            claimed_at: optional_timestamp(row.claimed_at_unix)?,
            next_retry_at: optional_timestamp(row.next_retry_at_unix)?,
            terminal_at: optional_timestamp(row.terminal_at_unix)?,
            failure_kind: row
                .failure_kind
                .as_deref()
                .map(ExtractionFailureKind::try_from)
                .transpose()?,
        })
    }
}

#[derive(FromQueryResult)]
struct ClaimRow {
    id: String,
    user_id: i64,
    conversation_id: String,
    source_message_id: String,
    extractor_version: String,
    attempt_count: i64,
    claim_token: String,
}

fn validate_selection(selected: &[ContextMemory]) -> Result<(), MemoryError> {
    if selected.len() > MAX_CONTEXT_MEMORIES
        || selected
            .iter()
            .map(|memory| memory.id)
            .collect::<HashSet<_>>()
            .len()
            != selected.len()
        || selected
            .iter()
            .any(|memory| validate_content(&memory.content).is_err())
    {
        Err(MemoryError::InvalidSelection)
    } else {
        Ok(())
    }
}

async fn invocation_selection_matches<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    invocation_id: &str,
    selected: &[ContextMemory],
) -> Result<bool, MemoryError> {
    let rows = model_invocation_memory::Entity::find()
        .filter(model_invocation_memory::Column::ModelInvocationId.eq(invocation_id))
        .filter(model_invocation_memory::Column::UserId.eq(user_id))
        .order_by_asc(model_invocation_memory::Column::Ordinal)
        .all(connection)
        .await?;
    let stored = rows
        .into_iter()
        .map(|row| {
            ContextMemory::try_from(ContextRow {
                id: row.memory_id,
                content: row.content_snapshot,
                origin: row.origin,
                category: row.category,
                scope_project_id: row.scope_project_id,
                reason: row.reason,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(stored == selected)
}

fn validate_idempotency_key(key: &str) -> Result<(), MemoryError> {
    // A direct command key can contain two independently bounded external IDs.
    if key.trim().is_empty() || key.len() > 1_152 {
        Err(MemoryError::InvalidIdempotencyKey)
    } else {
        Ok(())
    }
}

fn validate_extractor_metadata(version: &str, alias: &str) -> Result<(), MemoryError> {
    validate_extractor_value(version)?;
    validate_extractor_value(alias)
}

fn validate_extractor_value(value: &str) -> Result<(), MemoryError> {
    if value.trim().is_empty() || value.len() > 128 {
        Err(MemoryError::InvalidExtractorMetadata)
    } else {
        Ok(())
    }
}

fn normalized_content(content: &str) -> String {
    content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn normalized_content_hash(content: &str) -> String {
    hash_hex(normalized_content(content).as_bytes())
}

fn hash_hex(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

fn creation_payload_hash(request: &CreateRequest<'_>) -> String {
    let mut digest = Sha256::new();
    for value in [
        request.origin().as_str().to_owned(),
        request.category.as_str().to_owned(),
        request.content.clone(),
        request
            .source
            .map_or_else(String::new, |source| source.conversation_id.clone()),
        request
            .source
            .map_or_else(String::new, |source| source.message_id.clone()),
        request
            .confidence_millis
            .map_or_else(String::new, |confidence| confidence.to_string()),
        request.extractor_version.unwrap_or_default().to_owned(),
        request.extractor_model_alias.unwrap_or_default().to_owned(),
        request
            .scope
            .project()
            .map_or_else(String::new, |project| project.to_string()),
    ] {
        digest.update(value.len().to_be_bytes());
        digest.update(value.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

/// Words from `query` as a safe FTS5 OR-query of prefixes, without stop words.
pub(crate) fn safe_fts_query(query: &str) -> String {
    query
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .map(str::to_lowercase)
        .filter(|term| !term.is_empty() && !is_stop_word(term))
        .take(MAX_SEARCH_TERMS)
        .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn is_stop_word(term: &str) -> bool {
    matches!(
        term,
        "a" | "an"
            | "and"
            | "are"
            | "as"
            | "at"
            | "be"
            | "but"
            | "by"
            | "do"
            | "does"
            | "for"
            | "from"
            | "how"
            | "i"
            | "in"
            | "is"
            | "it"
            | "of"
            | "on"
            | "or"
            | "that"
            | "the"
            | "this"
            | "to"
            | "was"
            | "what"
            | "when"
            | "where"
            | "which"
            | "who"
            | "with"
    )
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, MemoryError> {
    DateTime::from_timestamp(value, 0).ok_or(MemoryError::InvalidTimestamp)
}

fn optional_timestamp(value: Option<i64>) -> Result<Option<DateTime<Utc>>, MemoryError> {
    value.map(timestamp).transpose()
}

impl fmt::Debug for ExtractionFinishResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExtractionFinishResult")
            .field("memory_count", &self.memories.len())
            .field("created_count", &self.created_count)
            .field("existing_count", &self.existing_count)
            .field("previously_handled_count", &self.previously_handled_count)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use chrono::{Duration, TimeZone};
    use sqlx::{
        Row, SqlitePool,
        sqlite::{SqliteConnectOptions, SqliteJournalMode},
    };
    use tempfile::TempDir;

    use crate::{
        identity::{IdentityStore, UserId},
        memory::MemoryState,
        storage::connect_with_options,
        transport::test_principal,
    };

    use super::*;

    /// Memories saved, indexed with the fake embedder, and searchable by meaning.
    async fn semantic_store(pool: &SqlitePool, user_id: UserId, contents: &[&str]) -> MemoryStore {
        use crate::recall::{embedder::FakeEmbedder, store::EmbeddingStore, worker::IndexWorker};
        let recall = Recall::with_embedder(FakeEmbedder::new());
        let store = MemoryStore::new(pool.clone()).with_recall(recall.clone());
        for content in contents {
            created(
                store
                    .create_explicit(
                        user_id,
                        content,
                        MemoryCategory::Fact,
                        crate::memory::MemoryScope::General,
                        content,
                        None,
                        now(),
                    )
                    .await
                    .unwrap(),
            );
        }
        let worker = IndexWorker::new(EmbeddingStore::new(pool.clone()), recall.clone());
        while worker.index_once(recall.embedder().unwrap()).await.unwrap() > 0 {}
        store
    }

    #[tokio::test]
    async fn context_finds_a_paraphrase_that_shares_no_words() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let keyword_only = MemoryStore::new(pool.clone());
        let store = semantic_store(
            &pool,
            user_id,
            &["Has flight anxiety", "Likes jazz records"],
        )
        .await;
        let query = "nervous about flying";
        assert!(
            keyword_only
                .search_context(user_id, query, None, 5, now())
                .await
                .unwrap()
                .is_empty()
        );
        let found = store
            .search_context(user_id, query, None, 5, now())
            .await
            .unwrap();
        let contents: Vec<&str> = found.iter().map(|memory| memory.content.as_str()).collect();
        assert_eq!(contents, vec!["Has flight anxiety"]);
        assert_eq!(found[0].reason, MemoryReason::Matched);

        // Word matches still come back, and unrelated memories stay out.
        let jazz = store
            .search_context(user_id, "any jazz tonight?", None, 5, now())
            .await
            .unwrap();
        let contents: Vec<&str> = jazz.iter().map(|memory| memory.content.as_str()).collect();
        assert_eq!(contents, vec!["Likes jazz records"]);
    }

    #[tokio::test]
    async fn receipts_reserve_dedupe_keys_and_remember_forgotten_requests() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool.clone());
        let first = created(
            store
                .create_explicit(
                    user_id,
                    "Likes   green tea",
                    MemoryCategory::Preference,
                    crate::memory::MemoryScope::General,
                    "first-key",
                    None,
                    now(),
                )
                .await
                .unwrap(),
        );
        let dedupe = store
            .create_explicit(
                user_id,
                "likes green tea",
                MemoryCategory::Preference,
                crate::memory::MemoryScope::General,
                "dedupe-key",
                None,
                now(),
            )
            .await
            .unwrap();
        assert!(matches!(dedupe, CreateMemoryOutcome::Existing(record) if record.id == first.id));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_creation_receipts")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
        assert!(store.forget(user_id, first.id).await.unwrap());
        assert!(matches!(
            store
                .create_explicit(
                    user_id,
                    "Likes   green tea",
                    MemoryCategory::Preference,
                    crate::memory::MemoryScope::General,
                    "first-key",
                    None,
                    now()
                )
                .await
                .unwrap(),
            CreateMemoryOutcome::PreviouslyHandled
        ));
        assert!(matches!(
            store
                .create_explicit(
                    user_id,
                    "likes green tea",
                    MemoryCategory::Preference,
                    crate::memory::MemoryScope::General,
                    "dedupe-key",
                    None,
                    now()
                )
                .await
                .unwrap(),
            CreateMemoryOutcome::PreviouslyHandled
        ));
        assert!(matches!(
            store
                .create_explicit(
                    user_id,
                    "changed payload",
                    MemoryCategory::Preference,
                    crate::memory::MemoryScope::General,
                    "dedupe-key",
                    None,
                    now()
                )
                .await
                .unwrap(),
            CreateMemoryOutcome::IdempotencyConflict
        ));
    }

    #[tokio::test]
    async fn supersession_and_expiration_preserve_history_but_exclude_stale_context() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let other_id = add_user(&pool).await;
        let store = MemoryStore::new(pool);
        let old = created(
            store
                .create_explicit(
                    user_id,
                    "I prefer jasmine tea",
                    MemoryCategory::Preference,
                    crate::memory::MemoryScope::General,
                    "old-preference",
                    None,
                    now(),
                )
                .await
                .unwrap(),
        );

        assert!(matches!(
            store
                .supersede(
                    other_id,
                    old.id,
                    "Other user's correction",
                    None,
                    "cross-owner-replacement",
                    None,
                    now()
                )
                .await
                .unwrap(),
            SupersedeMemoryOutcome::NotFound
        ));
        assert!(
            !store
                .set_expiration(other_id, old.id, Some(now() + Duration::days(1)), now())
                .await
                .unwrap()
        );

        let outcome = store
            .supersede(
                user_id,
                old.id,
                "I prefer coffee",
                None,
                "replace-preference",
                None,
                now() + Duration::seconds(1),
            )
            .await
            .unwrap();
        let SupersedeMemoryOutcome::Superseded { replacement, .. } = outcome else {
            panic!("active memory should be superseded");
        };
        let archived = store.show(user_id, old.id).await.unwrap();
        assert_eq!(archived.lifecycle, MemoryLifecycle::Superseded);
        assert_eq!(archived.superseded_by, Some(replacement.id));
        assert_eq!(
            archived.state_at(now() + Duration::seconds(2)),
            MemoryState::Superseded
        );
        assert!(
            store
                .search_context(
                    user_id,
                    "jasmine tea",
                    None,
                    10,
                    now() + Duration::seconds(2)
                )
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .search_context(user_id, "coffee", None, 10, now() + Duration::seconds(2))
                .await
                .unwrap()[0]
                .id,
            replacement.id
        );
        assert!(matches!(
            store
                .supersede(
                    user_id,
                    old.id,
                    "ignored",
                    None,
                    "another-key",
                    None,
                    now() + Duration::seconds(2)
                )
                .await
                .unwrap(),
            SupersedeMemoryOutcome::AlreadySuperseded(id) if id == replacement.id
        ));
        assert!(matches!(
            store
                .edit(
                    user_id,
                    old.id,
                    "Archived memories are immutable",
                    now() + Duration::seconds(2)
                )
                .await
                .unwrap(),
            EditMemoryOutcome::NotFound
        ));

        let expires_at = now() + Duration::days(1);
        assert!(
            store
                .set_expiration(user_id, replacement.id, Some(expires_at), now())
                .await
                .unwrap()
        );
        assert!(
            store
                .search_context(user_id, "coffee", None, 10, expires_at)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .show(user_id, replacement.id)
                .await
                .unwrap()
                .state_at(expires_at),
            MemoryState::Expired
        );
        assert!(matches!(
            store
                .set_expiration(user_id, replacement.id, Some(now()), now())
                .await,
            Err(MemoryError::InvalidExpiration)
        ));
        let reactivated = store
            .create_explicit(
                user_id,
                "I prefer coffee",
                MemoryCategory::Preference,
                crate::memory::MemoryScope::General,
                "reactivate-preference",
                None,
                expires_at,
            )
            .await
            .unwrap();
        assert!(matches!(
            reactivated,
            CreateMemoryOutcome::Reactivated(ref memory)
                if memory.id == replacement.id && memory.expires_at.is_none()
        ));
        assert_eq!(
            store
                .search_context(user_id, "coffee", None, 10, expires_at)
                .await
                .unwrap()[0]
                .id,
            replacement.id
        );
        assert!(store.forget(user_id, replacement.id).await.unwrap());
        assert!(store.find(user_id, replacement.id).await.unwrap().is_none());
        assert!(store.find(user_id, old.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn source_aware_dedupe_promotes_explicit_and_preserves_independent_inferences() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let source_one = add_user_source(&pool, user_id, "Alice likes tea").await;
        let source_two = add_user_source(&pool, user_id, "Alice likes tea too").await;
        let source_three = add_user_source(&pool, user_id, "Another mention").await;
        let store = MemoryStore::new(pool.clone());
        store
            .set_inference_enabled(user_id, true, now())
            .await
            .unwrap();
        let first = created(
            store
                .create_inferred(
                    user_id,
                    "Alice likes green tea",
                    MemoryCategory::Preference,
                    900,
                    "v1",
                    "model",
                    "inferred-one",
                    &source_one,
                    now(),
                )
                .await
                .unwrap(),
        );
        let same_source = store
            .create_inferred(
                user_id,
                " alice  likes green tea ",
                MemoryCategory::Fact,
                500,
                "v1",
                "model",
                "same-source-key",
                &source_one,
                now(),
            )
            .await
            .unwrap();
        assert!(
            matches!(same_source, CreateMemoryOutcome::Existing(record) if record.id == first.id)
        );
        let second = created(
            store
                .create_inferred(
                    user_id,
                    "Alice likes green tea",
                    MemoryCategory::Preference,
                    600,
                    "v1",
                    "model",
                    "inferred-two",
                    &source_two,
                    now(),
                )
                .await
                .unwrap(),
        );
        assert_ne!(first.id, second.id);
        let promoted = store
            .create_explicit(
                user_id,
                "ALICE likes green tea",
                MemoryCategory::Relationship,
                crate::memory::MemoryScope::General,
                "explicit-key",
                None,
                now() + Duration::seconds(1),
            )
            .await
            .unwrap();
        let CreateMemoryOutcome::Promoted(promoted) = promoted else {
            panic!("explicit duplicate should promote");
        };
        assert_eq!(promoted.id, first.id);
        assert_eq!(promoted.current_origin, MemoryOrigin::Explicit);
        assert_eq!(promoted.created_origin, MemoryOrigin::Inferred);
        assert_eq!(promoted.category, MemoryCategory::Relationship);
        assert_eq!(promoted.content, "ALICE likes green tea");

        let inferred_again = store
            .create_inferred(
                user_id,
                "alice likes green tea",
                MemoryCategory::Fact,
                1000,
                "v2",
                "model",
                "inferred-after-explicit",
                &source_three,
                now(),
            )
            .await
            .unwrap();
        assert!(
            matches!(inferred_again, CreateMemoryOutcome::Existing(record) if record.id == promoted.id)
        );
        assert_eq!(
            store
                .list(user_id, MemoryFilter::All, 10)
                .await
                .unwrap()
                .len(),
            1
        );
        let search = store
            .search_context(user_id, "What does Alice like?", None, 10, now())
            .await
            .unwrap();
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].id, promoted.id);

        delete_message(&pool, user_id, &source_one).await;
        assert!(store.find(user_id, promoted.id).await.unwrap().is_some());
        assert!(store.find(user_id, second.id).await.unwrap().is_none());
        delete_message(&pool, user_id, &source_two).await;
        assert!(store.find(user_id, promoted.id).await.unwrap().is_some());
        assert!(store.find(user_id, second.id).await.unwrap().is_none());

        assert!(store.forget(user_id, promoted.id).await.unwrap());
        let later_source = add_user_source(&pool, user_id, "Alice likes green tea again").await;
        let later = store
            .create_inferred(
                user_id,
                "Alice likes green tea",
                MemoryCategory::Preference,
                950,
                "v3",
                "model",
                "genuinely-later-source",
                &later_source,
                now() + Duration::seconds(2),
            )
            .await
            .unwrap();
        assert!(matches!(later, CreateMemoryOutcome::Created(_)));
    }

    #[tokio::test]
    async fn edit_to_explicit_deletes_all_destination_inferences_and_cascades_then_allows_later_reinference()
     {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool.clone());
        store
            .set_inference_enabled(user_id, true, now())
            .await
            .unwrap();
        let source_one = add_user_source(&pool, user_id, "I love jasmine tea").await;
        let source_two = add_user_source(&pool, user_id, "Jasmine tea is my favorite").await;
        let first = created(
            store
                .create_inferred(
                    user_id,
                    "The user prefers jasmine tea",
                    MemoryCategory::Preference,
                    950,
                    "v1",
                    "model",
                    "edit-inferred-one",
                    &source_one,
                    now(),
                )
                .await
                .unwrap(),
        );
        let second = created(
            store
                .create_inferred(
                    user_id,
                    "The user prefers jasmine tea",
                    MemoryCategory::Preference,
                    940,
                    "v1",
                    "model",
                    "edit-inferred-two",
                    &source_two,
                    now(),
                )
                .await
                .unwrap(),
        );
        let invocation_id = add_invocation(&pool, user_id, &source_one).await;
        store
            .pin_invocation_memories(
                user_id,
                &invocation_id,
                &[ContextMemory {
                    id: second.id,
                    content: second.content.clone(),
                    origin: second.current_origin,
                    category: second.category,
                    scope: crate::memory::MemoryScope::General,
                    reason: crate::memory::MemoryReason::Matched,
                }],
                now(),
            )
            .await
            .unwrap();
        let explicit = created(
            store
                .create_explicit(
                    user_id,
                    "Temporary explicit value",
                    MemoryCategory::Other,
                    crate::memory::MemoryScope::General,
                    "edit-explicit",
                    None,
                    now(),
                )
                .await
                .unwrap(),
        );

        let edited = store
            .edit(
                user_id,
                explicit.id,
                "the user prefers jasmine tea",
                now() + Duration::seconds(1),
            )
            .await
            .unwrap();

        assert!(
            matches!(edited, EditMemoryOutcome::Updated(ref record) if record.id == explicit.id)
        );
        assert!(store.find(user_id, first.id).await.unwrap().is_none());
        assert!(store.find(user_id, second.id).await.unwrap().is_none());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_sources")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM memory_creation_receipts WHERE memory_id IS NULL"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM model_invocation_memories")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memories_fts")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );

        assert!(store.forget(user_id, explicit.id).await.unwrap());
        let later_source = add_user_source(&pool, user_id, "I still love jasmine tea").await;
        let later = store
            .create_inferred(
                user_id,
                "The user prefers jasmine tea",
                MemoryCategory::Preference,
                960,
                "v2",
                "model",
                "edit-later-source",
                &later_source,
                now() + Duration::seconds(2),
            )
            .await
            .unwrap();
        assert!(matches!(later, CreateMemoryOutcome::Created(_)));
    }

    #[tokio::test]
    async fn inferred_sources_must_be_owned_user_messages_in_store_and_schema() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let user_source = add_user_source(&pool, user_id, "input").await;
        let invocation_id = add_invocation(&pool, user_id, &user_source).await;
        let assistant_source =
            add_assistant_message(&pool, user_id, &user_source, &invocation_id).await;
        let store = MemoryStore::new(pool.clone());
        store
            .set_inference_enabled(user_id, true, now())
            .await
            .unwrap();
        assert!(matches!(
            store
                .create_inferred(
                    user_id,
                    "invalid source",
                    MemoryCategory::Fact,
                    500,
                    "v1",
                    "model",
                    "assistant-source",
                    &assistant_source,
                    now()
                )
                .await,
            Err(MemoryError::NotFound)
        ));

        let id = Uuid::new_v4().to_string();
        let mut transaction = pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO memory_sources (memory_id, user_id, conversation_id, message_id, created_at_unix) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(user_id.as_i64())
        .bind(&assistant_source.conversation_id)
        .bind(&assistant_source.message_id)
        .bind(now().timestamp())
        .execute(&mut *transaction)
        .await
        .unwrap();
        let rejected = sqlx::query(
            r#"INSERT INTO memories (
                id, user_id, current_origin, created_origin, category, content,
                normalized_content_sha256, confidence_millis, extractor_version,
                extractor_model_alias, source_memory_id, created_at_unix, updated_at_unix
            ) VALUES (?, ?, 'inferred', 'inferred', 'fact', 'invalid source', ?,
                500, 'v1', 'model', ?, ?, ?)"#,
        )
        .bind(&id)
        .bind(user_id.as_i64())
        .bind(normalized_content_hash("invalid source"))
        .bind(&id)
        .bind(now().timestamp())
        .bind(now().timestamp())
        .execute(&mut *transaction)
        .await;
        assert!(rejected.is_err());
    }

    #[tokio::test]
    async fn useful_search_is_safe_tenant_scoped_prefix_matched_and_deduplicated() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let other_id = add_user(&pool).await;
        let store = MemoryStore::new(pool.clone());
        for index in 0..12 {
            store
                .create_explicit(
                    other_id,
                    &format!("Alice likes other tea {index}"),
                    MemoryCategory::Fact,
                    crate::memory::MemoryScope::General,
                    &format!("other-{index}"),
                    None,
                    now(),
                )
                .await
                .unwrap();
        }
        let owner = created(
            store
                .create_explicit(
                    user_id,
                    "Alice likes green tea",
                    MemoryCategory::Preference,
                    crate::memory::MemoryScope::General,
                    "owner-search",
                    None,
                    now(),
                )
                .await
                .unwrap(),
        );
        let results = store
            .search_context(user_id, "What does Alice like?", None, 1, now())
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, owner.id);
        assert!(
            store
                .search_context(user_id, "\" OR * ( Alice", None, 10, now())
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn invocation_pins_exact_snapshots_once_and_distinguishes_missing_invocations() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let source = add_user_source(&pool, user_id, "input").await;
        let invocation_id = add_invocation(&pool, user_id, &source).await;
        let empty_source = add_user_source(&pool, user_id, "empty input").await;
        let empty_invocation = add_invocation(&pool, user_id, &empty_source).await;
        let other_id = add_user(&pool).await;
        let store = MemoryStore::new(pool.clone());
        assert!(
            store
                .load_invocation_memories(user_id, &invocation_id, now())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store
                .load_invocation_memories(other_id, &invocation_id, now())
                .await,
            Err(MemoryError::NotFound)
        ));
        assert!(matches!(
            store
                .load_invocation_memories(user_id, &Uuid::new_v4().to_string(), now())
                .await,
            Err(MemoryError::NotFound)
        ));
        let memory = created(
            store
                .create_explicit(
                    user_id,
                    "snapshot before edit",
                    MemoryCategory::Fact,
                    crate::memory::MemoryScope::General,
                    "pin-memory",
                    None,
                    now(),
                )
                .await
                .unwrap(),
        );
        let selected = ContextMemory {
            id: memory.id,
            content: memory.content.clone(),
            origin: memory.current_origin,
            category: memory.category,
            scope: crate::memory::MemoryScope::General,
            reason: crate::memory::MemoryReason::Matched,
        };
        let edited = store
            .edit(user_id, memory.id, "authoritative value changed", now())
            .await
            .unwrap();
        assert!(
            matches!(edited, EditMemoryOutcome::Updated(ref record) if record.category == MemoryCategory::Fact)
        );
        store
            .pin_invocation_memories(
                user_id,
                &invocation_id,
                std::slice::from_ref(&selected),
                now(),
            )
            .await
            .unwrap();
        store
            .pin_invocation_memories(
                user_id,
                &invocation_id,
                std::slice::from_ref(&selected),
                now(),
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .load_invocation_memories(user_id, &invocation_id, now())
                .await
                .unwrap()[0]
                .content,
            "snapshot before edit"
        );
        let changed = ContextMemory {
            content: "different snapshot".to_owned(),
            ..selected.clone()
        };
        assert!(matches!(
            store
                .pin_invocation_memories(user_id, &invocation_id, &[changed], now())
                .await,
            Err(MemoryError::InvocationMemoryConflict)
        ));
        let expires_at = now() + Duration::days(1);
        store
            .set_expiration(user_id, memory.id, Some(expires_at), now())
            .await
            .unwrap();
        assert!(
            store
                .load_invocation_memories(user_id, &invocation_id, expires_at)
                .await
                .unwrap()
                .is_empty()
        );
        store
            .set_expiration(user_id, memory.id, None, expires_at)
            .await
            .unwrap();
        assert_eq!(
            store
                .load_invocation_memories(user_id, &invocation_id, expires_at)
                .await
                .unwrap()
                .len(),
            1
        );
        store
            .pin_invocation_memories(user_id, &empty_invocation, &[], now())
            .await
            .unwrap();
        store
            .pin_invocation_memories(user_id, &empty_invocation, &[], now())
            .await
            .unwrap();
        assert!(store.forget(user_id, memory.id).await.unwrap());
        assert!(
            store
                .load_invocation_memories(user_id, &invocation_id, now())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn global_claims_retry_recover_and_reject_stale_workers() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool.clone());
        store
            .set_inference_enabled(user_id, true, now())
            .await
            .unwrap();
        let source = add_user_source(&pool, user_id, "private source content").await;
        let job = store
            .enqueue_extraction(user_id, &source, "v1", now())
            .await
            .unwrap();
        let (first, second) = tokio::join!(
            store.claim_next_extraction_job(now()),
            store.claim_next_extraction_job(now())
        );
        let claims = [first.unwrap(), second.unwrap()];
        assert_eq!(claims.iter().filter(|claim| claim.is_some()).count(), 1);
        let first_claim = claims.into_iter().flatten().next().unwrap();
        assert_eq!(first_claim.job_id, job.id);
        assert_eq!(first_claim.source_content, "private source content");
        let debug = format!("{first_claim:?}");
        assert!(!debug.contains("private source content"));
        assert!(!debug.contains(&first_claim.claim_token));
        let retry_at = now() + Duration::minutes(5);
        store
            .fail_extraction_claim(
                &first_claim,
                ExtractionFailureKind::Transient,
                Some(retry_at),
                now(),
            )
            .await
            .unwrap();
        assert!(matches!(
            store
                .fail_extraction_claim(&first_claim, ExtractionFailureKind::Permanent, None, now())
                .await,
            Ok(ClaimTransitionOutcome::Discarded)
        ));
        assert!(
            store
                .claim_next_extraction_job(retry_at - Duration::seconds(1))
                .await
                .unwrap()
                .is_none()
        );
        let second_claim = store
            .claim_next_extraction_job(retry_at)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(first_claim.claim_token, second_claim.claim_token);
        assert_eq!(second_claim.attempt, 2);
        assert_eq!(
            store
                .recover_stale_extraction_jobs(retry_at, retry_at + Duration::seconds(1))
                .await
                .unwrap(),
            1
        );
        assert!(matches!(
            store
                .fail_extraction_claim(
                    &second_claim,
                    ExtractionFailureKind::Permanent,
                    None,
                    retry_at
                )
                .await,
            Ok(ClaimTransitionOutcome::Discarded)
        ));
        let third_claim = store
            .claim_next_extraction_job(retry_at + Duration::seconds(1))
            .await
            .unwrap()
            .unwrap();
        store
            .set_inference_enabled(user_id, false, retry_at + Duration::seconds(2))
            .await
            .unwrap();
        assert!(matches!(
            store
                .finish_extraction_claim(
                    &third_claim,
                    &[InferredCandidate::new(
                        "candidate",
                        MemoryCategory::Fact,
                        500
                    )],
                    "model",
                    retry_at + Duration::seconds(2)
                )
                .await
                .unwrap(),
            FinishExtractionOutcome::Discarded
        ));
        store
            .set_inference_enabled(user_id, true, retry_at + Duration::seconds(3))
            .await
            .unwrap();
        assert!(
            store
                .claim_next_extraction_job(retry_at + Duration::seconds(3))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn finish_claim_validates_and_stores_candidates_atomically() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool.clone());
        store
            .set_inference_enabled(user_id, true, now())
            .await
            .unwrap();
        let source = add_user_source(&pool, user_id, "Alice likes tea").await;
        store
            .enqueue_extraction(user_id, &source, "extractor-v1", now())
            .await
            .unwrap();
        let claim = store
            .claim_next_extraction_job(now())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            store
                .finish_extraction_claim(
                    &claim,
                    &[
                        InferredCandidate::new(
                            "Alice likes green tea",
                            MemoryCategory::Preference,
                            900
                        ),
                        InferredCandidate::new(
                            "Alice knows Bob",
                            MemoryCategory::Relationship,
                            700
                        )
                    ],
                    "model-safe",
                    now()
                )
                .await
                .unwrap(),
            FinishExtractionOutcome::Completed(ExtractionFinishResult {
                created_count: 2,
                existing_count: 0,
                ..
            })
        ));
        assert_eq!(
            store
                .list(user_id, MemoryFilter::Inferred, 10)
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM memory_creation_receipts WHERE user_id = ?"
            )
            .bind(user_id.as_i64())
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert!(matches!(
            store
                .finish_extraction_claim(
                    &claim,
                    &[InferredCandidate::new(
                        "late write",
                        MemoryCategory::Fact,
                        500
                    )],
                    "model-safe",
                    now()
                )
                .await,
            Ok(FinishExtractionOutcome::Discarded)
        ));

        let source = add_user_source(&pool, user_id, "secret candidate").await;
        store
            .enqueue_extraction(user_id, &source, "extractor-v1", now())
            .await
            .unwrap();
        let claim = store
            .claim_next_extraction_job(now())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            store
                .finish_extraction_claim(
                    &claim,
                    &[InferredCandidate::new(
                        "Authorization: Bearer abcdefghijklmnopqrstuvwxyz",
                        MemoryCategory::Fact,
                        500
                    )],
                    "model-safe",
                    now()
                )
                .await,
            Err(MemoryError::ObviousSecret)
        ));
        let status = sqlx::query_scalar::<_, String>(
            "SELECT status FROM memory_extraction_jobs WHERE id = ?",
        )
        .bind(&claim.job_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "running");
    }

    #[tokio::test]
    async fn finish_claim_discards_disabled_and_missing_users_before_inserts() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool.clone());
        store
            .set_inference_enabled(user_id, true, now())
            .await
            .unwrap();
        let source = add_user_source(&pool, user_id, "I prefer tea").await;
        store
            .enqueue_extraction(user_id, &source, "disabled-user", now())
            .await
            .unwrap();
        let disabled_claim = store
            .claim_next_extraction_job(now())
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE users SET status = 'disabled' WHERE id = ?")
            .bind(user_id.as_i64())
            .execute(&pool)
            .await
            .unwrap();

        assert!(matches!(
            store
                .finish_extraction_claim(
                    &disabled_claim,
                    &[InferredCandidate::new(
                        "The user prefers tea",
                        MemoryCategory::Preference,
                        1000
                    )],
                    "model-safe",
                    now()
                )
                .await,
            Ok(FinishExtractionOutcome::Discarded)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT status FROM memory_extraction_jobs WHERE id = ?"
            )
            .bind(&disabled_claim.job_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
            "cancelled"
        );

        let missing_user = add_user(&pool).await;
        store
            .set_inference_enabled(missing_user, true, now())
            .await
            .unwrap();
        let source = add_user_source(&pool, missing_user, "I prefer coffee").await;
        store
            .enqueue_extraction(missing_user, &source, "missing-user", now())
            .await
            .unwrap();
        let missing_claim = store
            .claim_next_extraction_job(now())
            .await
            .unwrap()
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(missing_user.as_i64())
            .execute(&pool)
            .await
            .unwrap();

        assert!(matches!(
            store
                .finish_extraction_claim(
                    &missing_claim,
                    &[InferredCandidate::new(
                        "The user prefers coffee",
                        MemoryCategory::Preference,
                        1000
                    )],
                    "model-safe",
                    now()
                )
                .await,
            Ok(FinishExtractionOutcome::Discarded)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memories")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn export_includes_safe_source_and_setting_without_source_content() {
        let (_directory, options, pool, user_id) = test_database().await;
        let source = add_user_source(&pool, user_id, "provider-private-source-content").await;
        let store = MemoryStore::new(pool.clone());
        let memory = created(
            store
                .create_explicit(
                    user_id,
                    "safe exported memory",
                    MemoryCategory::Other,
                    crate::memory::MemoryScope::General,
                    "export-key",
                    Some(&source),
                    now(),
                )
                .await
                .unwrap(),
        );
        let json = serde_json::to_string(&store.export(user_id, None).await.unwrap()).unwrap();
        assert!(json.contains("\"inference_enabled\":false"));
        assert!(json.contains("\"lifecycle\":\"active\""));
        assert!(json.contains("\"superseded_by\":null"));
        assert!(json.contains("\"expires_at_unix\":null"));
        assert!(json.contains(&source.conversation_id));
        assert!(json.contains(&source.message_id));
        assert!(!json.contains("provider-private-source-content"));
        assert!(!json.contains("idempotency"));
        let single =
            serde_json::to_string(&store.export(user_id, Some(memory.id)).await.unwrap()).unwrap();
        assert!(single.contains("safe exported memory"));

        let other_id = add_user(&pool).await;
        let other = created(
            store
                .create_explicit(
                    other_id,
                    "another user's memory",
                    MemoryCategory::Other,
                    crate::memory::MemoryScope::General,
                    "other-export-key",
                    None,
                    now(),
                )
                .await
                .unwrap(),
        );
        assert!(matches!(
            store.export(user_id, Some(other.id)).await,
            Err(MemoryError::NotFound)
        ));
        pool.close().await;
        let pool = connect_with_options(options).await.unwrap();
        assert_eq!(
            MemoryStore::new(pool)
                .list(user_id, MemoryFilter::All, 10)
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn secret_guard_covers_common_deterministic_signatures_on_create_and_edit() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool);
        assert!(matches!(
            store
                .create_explicit(
                    user_id,
                    "I am Sikh and have diabetes",
                    MemoryCategory::Fact,
                    crate::memory::MemoryScope::General,
                    "explicit-sensitive-fact",
                    None,
                    now()
                )
                .await
                .unwrap(),
            CreateMemoryOutcome::Created(_)
        ));
        let memory = created(
            store
                .create_explicit(
                    user_id,
                    "safe value",
                    MemoryCategory::Other,
                    crate::memory::MemoryScope::General,
                    "safe",
                    None,
                    now(),
                )
                .await
                .unwrap(),
        );
        for (index, secret) in [
            "-----BEGIN ENCRYPTED PRIVATE KEY-----",
            "password = verysecretvalue",
            "api key: abcdefghijklmnop",
            "Authorization = Bearer abcdefghijklmnopqrstuvwxyz",
            "github_pat_abcdefghijklmnopqrstuvwxyz123456",
            "AKIAIOSFODNN7EXAMPLE",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(matches!(
                store
                    .create_explicit(
                        user_id,
                        secret,
                        MemoryCategory::Other,
                        crate::memory::MemoryScope::General,
                        &format!("secret-{index}"),
                        None,
                        now()
                    )
                    .await,
                Err(MemoryError::ObviousSecret)
            ));
        }
        assert!(matches!(
            store
                .edit(user_id, memory.id, "client_secret : verysecretvalue", now())
                .await,
            Err(MemoryError::ObviousSecret)
        ));
    }

    #[tokio::test]
    async fn schema_is_strict_and_job_state_constraints_require_claim_tokens() {
        let (_directory, _options, pool, user_id) = test_database().await;
        let table = sqlx::query("PRAGMA table_list('memory_creation_receipts')")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(table.get::<i64, _>("strict"), 1);
        let source = add_user_source(&pool, user_id, "source").await;
        let invalid = sqlx::query(
            r#"INSERT INTO memory_extraction_jobs (
                id, user_id, conversation_id, source_message_id, extractor_version,
                status, attempt_count, created_at_unix, claimed_at_unix
            ) VALUES (?, ?, ?, ?, 'v1', 'running', 1, ?, ?)"#,
        )
        .bind(Uuid::new_v4().to_string())
        .bind(user_id.as_i64())
        .bind(source.conversation_id)
        .bind(source.message_id)
        .bind(now().timestamp())
        .bind(now().timestamp())
        .execute(&pool)
        .await;
        assert!(invalid.is_err());
    }

    fn created(outcome: CreateMemoryOutcome) -> MemoryRecord {
        match outcome {
            CreateMemoryOutcome::Created(record) => record,
            _ => panic!("memory should be created"),
        }
    }

    #[tokio::test]
    async fn project_memories_apply_only_in_their_active_project() {
        use crate::project::{ProjectMutationOutcome, store::ProjectStore};

        let (_directory, _, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool.clone());
        let projects = ProjectStore::new(pool.clone());
        let project = |outcome| match outcome {
            ProjectMutationOutcome::Applied(project) => project,
            _ => panic!("project creation should apply"),
        };
        let apartment = project(
            projects
                .create(user_id, "Apartment", "p1", now())
                .await
                .unwrap(),
        );
        let moving = project(
            projects
                .create(user_id, "Moving", "p2", now())
                .await
                .unwrap(),
        );
        let remember = async |content: &str, scope: MemoryScope, key: &str| match store
            .create_explicit(
                user_id,
                content,
                MemoryCategory::Preference,
                scope,
                key,
                None,
                now(),
            )
            .await
            .unwrap()
        {
            CreateMemoryOutcome::Created(memory) => memory,
            _ => panic!("memory should be created"),
        };
        let parking = remember(
            "Parking matters for this move",
            MemoryScope::Project(apartment.id),
            "parking",
        )
        .await;
        remember("Prefers quiet streets", MemoryScope::General, "quiet").await;
        // Saving into a project attaches the memory there and bumps the project revision.
        let shown = projects.show(user_id, apartment.id).await.unwrap();
        assert_eq!(shown.resources.memory_ids, [parking.id.to_string()]);
        assert_eq!(shown.project.revision, 2);
        assert_eq!(
            store.show(user_id, parking.id).await.unwrap().project,
            Some(MemoryProject {
                id: apartment.id,
                name: "Apartment".to_owned(),
                active: true,
            })
        );
        // The same words can't also be a general memory: moving scope is an attach or detach.
        assert!(matches!(
            store
                .create_explicit(
                    user_id,
                    "parking matters for this move",
                    MemoryCategory::Preference,
                    MemoryScope::General,
                    "general-parking",
                    None,
                    now(),
                )
                .await,
            Err(MemoryError::ScopeConflict(id)) if id == parking.id
        ));

        let contents = async |query: &str, project: Option<ProjectId>| {
            store
                .search_context(user_id, query, project, 5, now())
                .await
                .unwrap()
                .into_iter()
                .map(|memory| (memory.content, memory.scope, memory.reason))
                .collect::<Vec<_>>()
        };
        // In the project, the preference applies even without a shared word, after matches.
        assert_eq!(
            contents("compare quiet listings", Some(apartment.id)).await,
            [
                (
                    "Prefers quiet streets".to_owned(),
                    MemoryScope::General,
                    MemoryReason::Matched
                ),
                (
                    "Parking matters for this move".to_owned(),
                    MemoryScope::Project(apartment.id),
                    MemoryReason::Project
                ),
            ]
        );
        assert_eq!(
            contents("parking", Some(apartment.id)).await[0].2,
            MemoryReason::Matched
        );
        // Elsewhere it never applies, even when its words match.
        for project in [None, Some(moving.id)] {
            assert_eq!(
                contents("parking quiet", project).await,
                [(
                    "Prefers quiet streets".to_owned(),
                    MemoryScope::General,
                    MemoryReason::Matched
                )]
            );
        }
        // An archived project's memories apply nowhere.
        project(
            projects
                .archive(user_id, apartment.id, 2, "archive", now())
                .await
                .unwrap(),
        );
        assert!(
            contents("parking", Some(apartment.id))
                .await
                .iter()
                .all(|(content, ..)| content != "Parking matters for this move")
        );
        // Another owner's project is refused.
        let other = add_user(&pool).await;
        assert!(matches!(
            store
                .create_explicit(
                    other,
                    "Not mine",
                    MemoryCategory::Preference,
                    MemoryScope::Project(moving.id),
                    "other",
                    None,
                    now(),
                )
                .await,
            Err(MemoryError::ProjectNotFound)
        ));
    }

    #[tokio::test]
    async fn undoing_a_correction_restores_what_it_replaced() {
        let (_directory, _, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool.clone());
        let created = async |content: &str, key: &str| match store
            .create_explicit(
                user_id,
                content,
                MemoryCategory::Preference,
                MemoryScope::General,
                key,
                None,
                now(),
            )
            .await
            .unwrap()
        {
            CreateMemoryOutcome::Created(memory) => memory,
            _ => panic!("memory should be created"),
        };
        let replaced = async |id, content: &str, key: &str| match store
            .supersede(user_id, id, content, None, key, None, now())
            .await
            .unwrap()
        {
            SupersedeMemoryOutcome::Superseded { replacement, .. } => replacement,
            _ => panic!("memory should be superseded"),
        };
        let state = async |id| store.show(user_id, id).await.unwrap().state_at(now());

        // A mistaken correction is deleted and the original applies again.
        let tea = created("Prefers jasmine tea", "tea").await;
        let coffee = replaced(tea.id, "Prefers coffee", "coffee").await;
        assert_eq!(state(tea.id).await, MemoryState::Superseded);
        let undone = store
            .undo_correction(user_id, coffee.id, now())
            .await
            .unwrap();
        assert_eq!(undone.restored, [tea.id]);
        assert_eq!(state(tea.id).await, MemoryState::Active);
        assert_eq!(
            store.show(user_id, tea.id).await.unwrap().superseded_by,
            None
        );
        assert!(matches!(
            store.show(user_id, coffee.id).await,
            Err(MemoryError::NotFound)
        ));

        // If the original's words are active again as another memory, it stays replaced by that
        // memory rather than duplicating it.
        let water = replaced(tea.id, "Prefers water", "water").await;
        let again = created("Prefers jasmine tea", "tea-again").await;
        let undone = store
            .undo_correction(user_id, water.id, now())
            .await
            .unwrap();
        assert!(undone.restored.is_empty());
        assert_eq!(
            store.show(user_id, tea.id).await.unwrap().superseded_by,
            Some(again.id)
        );

        // Without a replaced memory, undo is forgetting; unknown or foreign IDs are not found.
        let plain = created("Prefers mornings", "plain").await;
        assert!(
            store
                .undo_correction(user_id, plain.id, now())
                .await
                .unwrap()
                .restored
                .is_empty()
        );
        let other = add_user(&pool).await;
        assert!(matches!(
            store.undo_correction(other, again.id, now()).await,
            Err(MemoryError::NotFound)
        ));
        assert_eq!(
            store.answer_memories(user_id, None, now()).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn superseding_keeps_the_scope_unless_a_new_one_is_given() {
        use crate::project::{ProjectMutationOutcome, store::ProjectStore};

        let (_directory, _, pool, user_id) = test_database().await;
        let store = MemoryStore::new(pool.clone());
        let ProjectMutationOutcome::Applied(apartment) = ProjectStore::new(pool.clone())
            .create(user_id, "Apartment", "p1", now())
            .await
            .unwrap()
        else {
            panic!("project creation should apply");
        };
        let CreateMemoryOutcome::Created(parking) = store
            .create_explicit(
                user_id,
                "Parking matters",
                MemoryCategory::Preference,
                MemoryScope::Project(apartment.id),
                "parking",
                None,
                now(),
            )
            .await
            .unwrap()
        else {
            panic!("memory should be created");
        };
        let replace = async |id, content: &str, scope, key: &str| match store
            .supersede(user_id, id, content, scope, key, None, now())
            .await
            .unwrap()
        {
            SupersedeMemoryOutcome::Superseded { replacement, .. } => replacement,
            _ => panic!("memory should be superseded"),
        };
        let kept = replace(parking.id, "Parking matters a lot", None, "kept").await;
        assert_eq!(kept.project.map(|project| project.id), Some(apartment.id));
        let widened = replace(
            kept.id,
            "Parking always matters",
            Some(MemoryScope::General),
            "widened",
        )
        .await;
        assert_eq!(widened.project, None);
    }

    async fn test_database() -> (TempDir, SqliteConnectOptions, SqlitePool, UserId) {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(StdDuration::from_secs(5));
        let pool = connect_with_options(options.clone()).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("memory-owner"), chrono_tz::UTC, now())
            .await
            .unwrap();
        (directory, options, pool, user.id)
    }

    async fn add_user(pool: &SqlitePool) -> UserId {
        let timestamp = now().timestamp();
        let result = sqlx::query(
            "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('member', 'active', ?, ?)",
        )
        .bind(timestamp)
        .bind(timestamp)
        .execute(pool)
        .await
        .unwrap();
        let user_id = UserId::from_i64(result.last_insert_rowid());
        sqlx::query(
            "INSERT INTO user_settings (user_id, timezone, created_at_unix, updated_at_unix) VALUES (?, 'UTC', ?, ?)",
        )
        .bind(user_id.as_i64())
        .bind(timestamp)
        .bind(timestamp)
        .execute(pool)
        .await
        .unwrap();
        user_id
    }

    async fn add_user_source(pool: &SqlitePool, user_id: UserId, content: &str) -> MemorySource {
        let conversation_id = active_conversation(pool, user_id).await;
        let sequence = next_sequence(pool, &conversation_id).await;
        let message_id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO messages (
                id, user_id, conversation_id, sequence, role, content, source_transport,
                source_scope, source_operation_id, source_payload_sha256, created_at_unix
            ) VALUES (?, ?, ?, ?, 'user', ?, 'test', 'scope', ?, ?, ?)"#,
        )
        .bind(&message_id)
        .bind(user_id.as_i64())
        .bind(&conversation_id)
        .bind(sequence)
        .bind(content)
        .bind(Uuid::new_v4().to_string())
        .bind("a".repeat(64))
        .bind(now().timestamp())
        .execute(pool)
        .await
        .unwrap();
        MemorySource::new(conversation_id, message_id)
    }

    async fn active_conversation(pool: &SqlitePool, user_id: UserId) -> String {
        if let Some(id) = sqlx::query_scalar::<_, String>(
            "SELECT id FROM conversations WHERE user_id = ? AND status = 'active'",
        )
        .bind(user_id.as_i64())
        .fetch_optional(pool)
        .await
        .unwrap()
        {
            return id;
        }
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO conversations (id, user_id, status, created_at_unix, updated_at_unix) VALUES (?, ?, 'active', ?, ?)",
        )
        .bind(&id)
        .bind(user_id.as_i64())
        .bind(now().timestamp())
        .bind(now().timestamp())
        .execute(pool)
        .await
        .unwrap();
        id
    }

    async fn next_sequence(pool: &SqlitePool, conversation_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COALESCE(MAX(sequence), 0) + 1 FROM messages WHERE conversation_id = ?",
        )
        .bind(conversation_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn add_invocation(pool: &SqlitePool, user_id: UserId, source: &MemorySource) -> String {
        add_invocation_attempt(pool, user_id, source, 1).await
    }

    async fn add_invocation_attempt(
        pool: &SqlitePool,
        user_id: UserId,
        source: &MemorySource,
        attempt: i64,
    ) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO model_invocations (
                id, user_id, conversation_id, input_message_id, attempt_number, status,
                selected_model_alias, requested_model_id, context_window_tokens,
                estimated_input_tokens, requested_output_tokens, included_message_count,
                origin_transport, origin_scope, origin_operation_id, origin_payload_sha256,
                delivery_transport, delivery_address, timezone, started_at_unix
            ) VALUES (?, ?, ?, ?, ?, 'running', 'default', 'model', 1000, 10, 10, 1,
                'test', 'scope', ?, ?, 'test', 'address', 'UTC', ?)"#,
        )
        .bind(&id)
        .bind(user_id.as_i64())
        .bind(&source.conversation_id)
        .bind(&source.message_id)
        .bind(attempt)
        .bind(Uuid::new_v4().to_string())
        .bind("b".repeat(64))
        .bind(now().timestamp())
        .execute(pool)
        .await
        .unwrap();
        id
    }

    async fn add_assistant_message(
        pool: &SqlitePool,
        user_id: UserId,
        source: &MemorySource,
        invocation_id: &str,
    ) -> MemorySource {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"INSERT INTO messages (
                id, user_id, conversation_id, model_invocation_id, sequence,
                role, content, created_at_unix
            ) VALUES (?, ?, ?, ?, ?, 'assistant', 'assistant output', ?)"#,
        )
        .bind(&id)
        .bind(user_id.as_i64())
        .bind(&source.conversation_id)
        .bind(invocation_id)
        .bind(next_sequence(pool, &source.conversation_id).await)
        .bind(now().timestamp())
        .execute(pool)
        .await
        .unwrap();
        MemorySource::new(source.conversation_id.clone(), id)
    }

    async fn delete_message(pool: &SqlitePool, user_id: UserId, source: &MemorySource) {
        sqlx::query("DELETE FROM messages WHERE id = ? AND user_id = ?")
            .bind(&source.message_id)
            .bind(user_id.as_i64())
            .execute(pool)
            .await
            .unwrap();
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 16, 12, 0, 0)
            .single()
            .unwrap()
    }
}
