use chrono::{DateTime, NaiveDate, NaiveTime, Offset, Utc};
use chrono_tz::Tz;
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, FromQueryResult,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, SqliteTransactionMode, Statement,
    TransactionOptions, TransactionTrait,
    sea_query::{Expr, ExprTrait, Func, Query, SelectStatement},
};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{
    entity::{
        agent_action_proposal, agent_routine, agent_run, automation as automation_entity,
        automation_mutation_receipt, automation_occurrence, delivery_outbox,
        query::active_user_ids, today_delivery, user, user_identity,
    },
    identity::UserId,
    today::TodayDeliveryOccurrence,
    transport::{DeliveryTarget, ExternalId, Transport},
};

use super::{
    AgentActionClaim, AgentActionCompletion, AgentActionDecisionRequest, AgentActionSummary,
    AgentRoutine, AgentRoutineDashboardItem, AgentRunActionActivity, AgentRunActivity,
    AgentRunActivityDetail, AgentRunClaim, AgentRunResult, AgentRunSummary, AgentRunTrigger,
    AttentionReason, Automation, AutomationError, AutomationId, AutomationListFilter,
    AutomationMutationOutcome, AutomationStatus, CreateAutomationRequest,
    MAX_ACTIVE_AGENT_ROUTINES, MAX_ACTIVE_AUTOMATIONS, MAX_AGENT_ACTION_ATTEMPTS,
    MAX_AGENT_RUN_ATTEMPTS, MAX_AGENT_RUN_LIST_LIMIT, MAX_LIST_LIMIT, MAX_PENDING_AGENT_ACTIONS,
    RecurrenceKind, RecurrenceRule, ResumeResolution, RoutineActionPolicy, RoutineActionScope,
    RunSkill, SkillPin, agent_routine_health,
    recurrence::{
        LocalResolution, NextSchedule, ResolvedOccurrence, advance_due, first_after, resolve,
        schedule_after_date,
    },
    validate_content, validate_idempotency_key,
};

#[derive(Clone, Debug)]
pub(crate) struct AutomationStore {
    db: DatabaseConnection,
}

impl AutomationStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, AutomationError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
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
        if request
            .agent_model_alias
            .as_deref()
            .is_some_and(|alias| alias.trim().is_empty() || alias.len() > 128)
        {
            return Err(AutomationError::InvalidStoredValue("agent model alias"));
        }
        if request.agent_model_alias.is_none()
            && (request.agent_action_policy.is_some() || request.agent_action_scope.is_some())
        {
            return Err(AutomationError::InvalidStoredValue(
                "automation action controls",
            ));
        }
        validate_rule(request.recurrence)?;
        let key_hash = hash(idempotency_key.as_bytes());
        let payload_hash = create_payload_hash(request);
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, &payload_hash, "create").await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        require_owned_target(&transaction, user_id, &request.delivery_target).await?;
        let active = automation_entity::Entity::find()
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Status.ne("cancelled"))
            .count(&transaction)
            .await?;
        if active >= MAX_ACTIVE_AUTOMATIONS as u64 {
            return Err(AutomationError::ActiveLimit);
        }
        if request.agent_model_alias.is_some() {
            let active_routines = automation_entity::Entity::find()
                .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
                .filter(automation_entity::Column::Status.ne("cancelled"))
                .filter(automation_entity::Column::Id.in_subquery(agent_routine_ids()))
                .count(&transaction)
                .await?;
            if active_routines >= MAX_ACTIVE_AGENT_ROUTINES as u64 {
                return Err(AutomationError::AgentRoutineLimit);
            }
        }
        let first = first_after(request.recurrence, request.timezone, now)?;
        let id = AutomationId::new();
        let id_value = id.to_string();
        automation_entity::Entity::insert(automation_entity::ActiveModel {
            id: Set(id_value.clone()),
            user_id: Set(user_id.as_i64()),
            revision: Set(1),
            content: Set(content),
            delivery_transport: Set(request.delivery_target.transport.as_str().to_owned()),
            delivery_address: Set(request.delivery_target.address.as_str().to_owned()),
            timezone: Set(request.timezone.name().to_owned()),
            recurrence_kind: Set(request.recurrence.kind.as_str().to_owned()),
            local_time: Set(request.recurrence.local_time.format("%H:%M:%S").to_string()),
            weekdays_mask: Set(i64::from(request.recurrence.weekdays_mask)),
            status: Set("active".to_owned()),
            next_local_date: Set(Some(format_date(first.local_date))),
            next_run_at_unix: Set(Some(first.instant.timestamp())),
            attention_local_date: Set(None),
            attention_reason: Set(None),
            created_at_unix: Set(now.timestamp()),
            updated_at_unix: Set(now.timestamp()),
            paused_at_unix: Set(None),
            cancelled_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
        .await?;
        if let Some(model_alias) = request.agent_model_alias.as_deref() {
            let action_policy = request.agent_action_policy.unwrap_or_default();
            let action_scope = request.agent_action_scope.unwrap_or_default();
            agent_routine::Entity::insert(agent_routine::ActiveModel {
                automation_id: Set(id_value.clone()),
                user_id: Set(user_id.as_i64()),
                model_alias: Set(model_alias.to_owned()),
                action_policy: Set(action_policy.as_str().to_owned()),
                action_scope: Set(action_scope.as_str().to_owned()),
                created_at_unix: Set(now.timestamp()),
                skill_name: Set(None),
                skill_revision: Set(None),
            })
            .exec_without_returning(&transaction)
            .await?;
        }
        let automation = fetch_automation(&transaction, user_id, &id_value)
            .await?
            .ok_or(AutomationError::InvalidStoredValue("inserted automation"))?;
        insert_receipt(
            &transaction,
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
        require_active_user(&self.db, user_id).await?;
        let mut query = automation_entity::Entity::find()
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Id.not_in_subquery(agent_routine_ids()))
            .filter(automation_entity::Column::Id.not_in_subquery(today_delivery_ids()))
            .order_by_asc(automation_entity::Column::NextRunAtUnix.is_null())
            .order_by_asc(automation_entity::Column::NextRunAtUnix)
            .order_by_desc(automation_entity::Column::UpdatedAtUnix)
            .order_by_asc(automation_entity::Column::Id)
            .limit(u64::from(limit));
        if !matches!(filter, AutomationListFilter::All) {
            query = query.filter(automation_entity::Column::Status.ne("cancelled"));
        }
        let rows = query.all(&self.db).await?;
        rows.into_iter().map(Automation::try_from).collect()
    }

    pub(crate) async fn show(
        &self,
        user_id: UserId,
        id: AutomationId,
    ) -> Result<Automation, AutomationError> {
        require_active_user(&self.db, user_id).await?;
        if agent_routine::Entity::find_by_id(id.to_string())
            .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
            .one(&self.db)
            .await?
            .is_some()
        {
            return Err(AutomationError::NotFound);
        }
        if today_delivery::Entity::find_by_id(user_id.as_i64())
            .filter(today_delivery::Column::AutomationId.eq(id.to_string()))
            .one(&self.db)
            .await?
            .is_some()
        {
            return Err(AutomationError::NotFound);
        }
        fetch_automation(&self.db, user_id, &id.to_string())
            .await?
            .ok_or(AutomationError::NotFound)
    }

    pub(crate) async fn today_delivery(
        &self,
        user_id: UserId,
    ) -> Result<Option<Automation>, AutomationError> {
        require_active_user(&self.db, user_id).await?;
        let Some(setting) = today_delivery::Entity::find_by_id(user_id.as_i64())
            .one(&self.db)
            .await?
        else {
            return Ok(None);
        };
        fetch_automation(&self.db, user_id, &setting.automation_id).await
    }

    pub(crate) async fn set_today_delivery(
        &self,
        user_id: UserId,
        delivery_target: &DeliveryTarget,
        timezone: Tz,
        recurrence: RecurrenceRule,
        now: DateTime<Utc>,
    ) -> Result<Automation, AutomationError> {
        validate_rule(recurrence)?;
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        require_owned_target(&transaction, user_id, delivery_target).await?;
        let first = first_after(recurrence, timezone, now)?;
        let existing_setting = today_delivery::Entity::find_by_id(user_id.as_i64())
            .one(&transaction)
            .await?;
        let id = if let Some(setting) = existing_setting {
            let existing = fetch_automation(&transaction, user_id, &setting.automation_id)
                .await?
                .ok_or(AutomationError::InvalidStoredValue(
                    "today delivery automation",
                ))?;
            if existing.status == AutomationStatus::Cancelled {
                let active = automation_entity::Entity::find()
                    .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
                    .filter(automation_entity::Column::Status.ne("cancelled"))
                    .count(&transaction)
                    .await?;
                if active >= MAX_ACTIVE_AUTOMATIONS as u64 {
                    return Err(AutomationError::ActiveLimit);
                }
            }
            cancel_queued_occurrence(&transaction, user_id, &setting.automation_id, now).await?;
            let updated = automation_entity::Entity::update_many()
                .col_expr(
                    automation_entity::Column::DeliveryTransport,
                    Expr::value(delivery_target.transport.as_str()),
                )
                .col_expr(
                    automation_entity::Column::DeliveryAddress,
                    Expr::value(delivery_target.address.as_str()),
                )
                .col_expr(
                    automation_entity::Column::Timezone,
                    Expr::value(timezone.name()),
                )
                .col_expr(
                    automation_entity::Column::RecurrenceKind,
                    Expr::value(recurrence.kind.as_str()),
                )
                .col_expr(
                    automation_entity::Column::LocalTime,
                    Expr::value(recurrence.local_time.format("%H:%M:%S").to_string()),
                )
                .col_expr(
                    automation_entity::Column::WeekdaysMask,
                    Expr::value(i64::from(recurrence.weekdays_mask)),
                )
                .col_expr(automation_entity::Column::Status, Expr::value("active"))
                .col_expr(
                    automation_entity::Column::NextLocalDate,
                    Expr::value(Some(format_date(first.local_date))),
                )
                .col_expr(
                    automation_entity::Column::NextRunAtUnix,
                    Expr::value(Some(first.instant.timestamp())),
                )
                .col_expr(
                    automation_entity::Column::AttentionLocalDate,
                    Expr::value(None::<String>),
                )
                .col_expr(
                    automation_entity::Column::AttentionReason,
                    Expr::value(None::<String>),
                )
                .col_expr(
                    automation_entity::Column::PausedAtUnix,
                    Expr::value(None::<i64>),
                )
                .col_expr(
                    automation_entity::Column::CancelledAtUnix,
                    Expr::value(None::<i64>),
                )
                .col_expr(
                    automation_entity::Column::Revision,
                    Expr::col(automation_entity::Column::Revision).add(1),
                )
                .col_expr(
                    automation_entity::Column::UpdatedAtUnix,
                    max_updated_at(now.timestamp()),
                )
                .filter(automation_entity::Column::Id.eq(&setting.automation_id))
                .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
                .filter(automation_entity::Column::Revision.eq(revision_i64(existing.revision)?))
                .exec(&transaction)
                .await?;
            if updated.rows_affected != 1 {
                return Err(AutomationError::InvalidTransition);
            }
            setting.automation_id
        } else {
            let active = automation_entity::Entity::find()
                .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
                .filter(automation_entity::Column::Status.ne("cancelled"))
                .count(&transaction)
                .await?;
            if active >= MAX_ACTIVE_AUTOMATIONS as u64 {
                return Err(AutomationError::ActiveLimit);
            }
            let id = AutomationId::new().to_string();
            automation_entity::Entity::insert(automation_entity::ActiveModel {
                id: Set(id.clone()),
                user_id: Set(user_id.as_i64()),
                revision: Set(1),
                content: Set("Deterministic Today briefing".to_owned()),
                delivery_transport: Set(delivery_target.transport.as_str().to_owned()),
                delivery_address: Set(delivery_target.address.as_str().to_owned()),
                timezone: Set(timezone.name().to_owned()),
                recurrence_kind: Set(recurrence.kind.as_str().to_owned()),
                local_time: Set(recurrence.local_time.format("%H:%M:%S").to_string()),
                weekdays_mask: Set(i64::from(recurrence.weekdays_mask)),
                status: Set("active".to_owned()),
                next_local_date: Set(Some(format_date(first.local_date))),
                next_run_at_unix: Set(Some(first.instant.timestamp())),
                attention_local_date: Set(None),
                attention_reason: Set(None),
                created_at_unix: Set(now.timestamp()),
                updated_at_unix: Set(now.timestamp()),
                paused_at_unix: Set(None),
                cancelled_at_unix: Set(None),
            })
            .exec_without_returning(&transaction)
            .await?;
            today_delivery::Entity::insert(today_delivery::ActiveModel {
                user_id: Set(user_id.as_i64()),
                automation_id: Set(id.clone()),
                created_at_unix: Set(now.timestamp()),
            })
            .exec_without_returning(&transaction)
            .await?;
            id
        };
        let automation = fetch_automation(&transaction, user_id, &id).await?.ok_or(
            AutomationError::InvalidStoredValue("today delivery automation"),
        )?;
        transaction.commit().await?;
        Ok(automation)
    }

    pub(crate) async fn list_agent_routines(
        &self,
        user_id: UserId,
        filter: AutomationListFilter,
        limit: u32,
    ) -> Result<Vec<AgentRoutine>, AutomationError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(AutomationError::InvalidListLimit);
        }
        require_active_user(&self.db, user_id).await?;
        let mut query = agent_routine::Entity::find()
            .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
            .order_by_desc(agent_routine::Column::CreatedAtUnix)
            .order_by_asc(agent_routine::Column::AutomationId)
            .limit(u64::from(limit));
        if !matches!(filter, AutomationListFilter::All) {
            query = query.filter(
                agent_routine::Column::AutomationId.in_subquery(
                    Query::select()
                        .column(automation_entity::Column::Id)
                        .from(automation_entity::Entity)
                        .and_where(
                            Expr::col(automation_entity::Column::UserId).eq(user_id.as_i64()),
                        )
                        .and_where(Expr::col(automation_entity::Column::Status).ne("cancelled"))
                        .to_owned(),
                ),
            );
        }
        let rows = query.all(&self.db).await?;
        let mut routines = Vec::with_capacity(rows.len());
        for row in rows {
            let automation = fetch_automation(&self.db, user_id, &row.automation_id)
                .await?
                .ok_or(AutomationError::InvalidStoredValue(
                    "agent routine automation",
                ))?;
            routines.push(AgentRoutine {
                automation,
                model_alias: row.model_alias,
                action_policy: row
                    .action_policy
                    .parse()
                    .map_err(|_| AutomationError::InvalidStoredValue("routine action policy"))?,
                action_scope: row
                    .action_scope
                    .parse()
                    .map_err(|_| AutomationError::InvalidStoredValue("routine action scope"))?,
                skill: skill_pin(row.skill_name, row.skill_revision)?,
                latest_run: fetch_latest_agent_run(&self.db, user_id, &row.automation_id).await?,
            });
        }
        routines.sort_by(|left, right| {
            left.automation
                .next_run_at
                .is_none()
                .cmp(&right.automation.next_run_at.is_none())
                .then_with(|| {
                    left.automation
                        .next_run_at
                        .cmp(&right.automation.next_run_at)
                })
                .then_with(|| right.automation.updated_at.cmp(&left.automation.updated_at))
                .then_with(|| {
                    left.automation
                        .id
                        .to_string()
                        .cmp(&right.automation.id.to_string())
                })
        });
        Ok(routines)
    }

    pub(crate) async fn show_agent_routine(
        &self,
        user_id: UserId,
        id: AutomationId,
    ) -> Result<AgentRoutine, AutomationError> {
        require_active_user(&self.db, user_id).await?;
        let row = agent_routine::Entity::find_by_id(id.to_string())
            .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
            .one(&self.db)
            .await?
            .ok_or(AutomationError::NotFound)?;
        let automation = fetch_automation(&self.db, user_id, &row.automation_id)
            .await?
            .ok_or(AutomationError::InvalidStoredValue(
                "agent routine automation",
            ))?;
        Ok(AgentRoutine {
            automation,
            model_alias: row.model_alias,
            action_policy: row
                .action_policy
                .parse()
                .map_err(|_| AutomationError::InvalidStoredValue("routine action policy"))?,
            action_scope: row
                .action_scope
                .parse()
                .map_err(|_| AutomationError::InvalidStoredValue("routine action scope"))?,
            skill: skill_pin(row.skill_name.clone(), row.skill_revision)?,
            latest_run: fetch_latest_agent_run(&self.db, user_id, &row.automation_id).await?,
        })
    }

    pub(crate) async fn list_agent_runs(
        &self,
        user_id: UserId,
        automation_id: Option<AutomationId>,
        limit: u32,
    ) -> Result<Vec<AgentRunActivity>, AutomationError> {
        if limit == 0 || limit > MAX_AGENT_RUN_LIST_LIMIT {
            return Err(AutomationError::InvalidListLimit);
        }
        require_active_user(&self.db, user_id).await?;
        if let Some(id) = automation_id {
            agent_routine::Entity::find_by_id(id.to_string())
                .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
                .one(&self.db)
                .await?
                .ok_or(AutomationError::NotFound)?;
        }
        let mut query = agent_run::Entity::find()
            .filter(agent_run::Column::UserId.eq(user_id.as_i64()))
            .order_by_desc(agent_run::Column::CreatedAtUnix)
            .order_by_desc(agent_run::Column::Id)
            .limit(u64::from(limit));
        if let Some(id) = automation_id {
            query = query.filter(agent_run::Column::AutomationId.eq(id.to_string()));
        }
        let rows = query.all(&self.db).await?;
        let mut activities = Vec::with_capacity(rows.len());
        for row in rows {
            activities.push(agent_run_activity(&self.db, row).await?);
        }
        Ok(activities)
    }

    pub(crate) async fn show_agent_run(
        &self,
        user_id: UserId,
        id: &str,
    ) -> Result<AgentRunActivityDetail, AutomationError> {
        require_active_user(&self.db, user_id).await?;
        let row = agent_run::Entity::find_by_id(id)
            .filter(agent_run::Column::UserId.eq(user_id.as_i64()))
            .one(&self.db)
            .await?
            .ok_or(AutomationError::NotFound)?;
        let run = agent_run_activity(&self.db, row).await?;
        let actions = AgentRunActionActivityRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
                SELECT id, tool_name, risk, status, attempt_count, failure_kind
                FROM agent_action_proposals
                WHERE user_id = ? AND agent_run_id = ?
                ORDER BY ordinal, id
                "#,
            [user_id.as_i64().into(), id.into()],
        ))
        .all(&self.db)
        .await?
        .into_iter()
        .map(AgentRunActionActivityRow::into_activity)
        .collect::<Result<Vec<_>, _>>()?;
        Ok(AgentRunActivityDetail { run, actions })
    }

    pub(crate) async fn agent_routine_dashboard(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<Vec<AgentRoutineDashboardItem>, AutomationError> {
        let routines = self
            .list_agent_routines(user_id, AutomationListFilter::Active, MAX_LIST_LIMIT)
            .await?;
        let mut dashboard = Vec::with_capacity(routines.len());
        for routine in routines {
            let routine_id = routine.automation.id.to_string();
            let recent_runs = agent_run::Entity::find()
                .filter(agent_run::Column::UserId.eq(user_id.as_i64()))
                .filter(agent_run::Column::AutomationId.eq(&routine_id))
                .order_by_desc(agent_run::Column::CreatedAtUnix)
                .order_by_desc(agent_run::Column::Id)
                .limit(10)
                .all(&self.db)
                .await?;
            let latest = recent_runs.first();
            let latest_run_trigger = latest
                .map(|run| run.trigger_kind.parse())
                .transpose()
                .map_err(|_| AutomationError::InvalidStoredValue("agent run trigger"))?;
            let pending_action_count = agent_action_proposal::Entity::find()
                .filter(agent_action_proposal::Column::UserId.eq(user_id.as_i64()))
                .filter(agent_action_proposal::Column::Status.eq("pending_decision"))
                .filter(agent_action_proposal::Column::ExpiresAtUnix.gt(now.timestamp()))
                .filter(
                    agent_action_proposal::Column::AgentRunId.in_subquery(
                        Query::select()
                            .column(agent_run::Column::Id)
                            .from(agent_run::Entity)
                            .and_where(Expr::col(agent_run::Column::UserId).eq(user_id.as_i64()))
                            .and_where(Expr::col(agent_run::Column::AutomationId).eq(&routine_id))
                            .to_owned(),
                    ),
                )
                .count(&self.db)
                .await?
                .try_into()
                .map_err(|_| AutomationError::InvalidStoredValue("routine pending action count"))?;
            dashboard.push(AgentRoutineDashboardItem {
                routine_id,
                goal: routine.automation.content.clone(),
                routine_status: routine.automation.status,
                health: agent_routine_health(
                    routine.automation.status,
                    latest.map(|run| run.status.as_str()),
                ),
                next_run_at: routine.automation.next_run_at,
                latest_run_id: latest.map(|run| run.id.clone()),
                latest_run_status: latest.map(|run| run.status.clone()),
                latest_run_trigger,
                latest_run_at: latest
                    .map(|run| timestamp(run.created_at_unix))
                    .transpose()?,
                recent_run_count: recent_runs
                    .len()
                    .try_into()
                    .map_err(|_| AutomationError::InvalidStoredValue("routine recent run count"))?,
                recent_delivered_count: recent_runs
                    .iter()
                    .filter(|run| run.status == "delivered")
                    .count()
                    .try_into()
                    .map_err(|_| {
                        AutomationError::InvalidStoredValue("routine delivered run count")
                    })?,
                recent_failed_count: recent_runs
                    .iter()
                    .filter(|run| run.status == "failed")
                    .count()
                    .try_into()
                    .map_err(|_| AutomationError::InvalidStoredValue("routine failed run count"))?,
                pending_action_count,
            });
        }
        Ok(dashboard)
    }

    pub(crate) async fn set_agent_routine_action_policy(
        &self,
        user_id: UserId,
        id: AutomationId,
        policy: RoutineActionPolicy,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let updated = agent_routine::Entity::update_many()
            .col_expr(
                agent_routine::Column::ActionPolicy,
                Expr::value(policy.as_str()),
            )
            .filter(agent_routine::Column::AutomationId.eq(id.to_string()))
            .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
            .filter(
                agent_routine::Column::AutomationId.in_subquery(
                    Query::select()
                        .column(automation_entity::Column::Id)
                        .from(automation_entity::Entity)
                        .and_where(
                            Expr::col(automation_entity::Column::UserId).eq(user_id.as_i64()),
                        )
                        .and_where(Expr::col(automation_entity::Column::Status).ne("cancelled"))
                        .to_owned(),
                ),
            )
            .exec(&transaction)
            .await?;
        if updated.rows_affected != 1 {
            return Err(AutomationError::NotFound);
        }
        let revision = automation_entity::Entity::update_many()
            .col_expr(
                automation_entity::Column::Revision,
                Expr::col(automation_entity::Column::Revision).add(1),
            )
            .col_expr(
                automation_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(automation_entity::Column::Id.eq(id.to_string()))
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Status.ne("cancelled"))
            .exec(&transaction)
            .await?;
        if revision.rows_affected != 1 {
            return Err(AutomationError::InvalidStoredValue(
                "routine policy revision",
            ));
        }
        transaction.commit().await?;
        self.show_agent_routine(user_id, id).await
    }

    pub(crate) async fn set_agent_routine_action_scope(
        &self,
        user_id: UserId,
        id: AutomationId,
        scope: RoutineActionScope,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let updated = agent_routine::Entity::update_many()
            .col_expr(
                agent_routine::Column::ActionScope,
                Expr::value(scope.as_str()),
            )
            .filter(agent_routine::Column::AutomationId.eq(id.to_string()))
            .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
            .filter(
                agent_routine::Column::AutomationId.in_subquery(
                    Query::select()
                        .column(automation_entity::Column::Id)
                        .from(automation_entity::Entity)
                        .and_where(
                            Expr::col(automation_entity::Column::UserId).eq(user_id.as_i64()),
                        )
                        .and_where(Expr::col(automation_entity::Column::Status).ne("cancelled"))
                        .to_owned(),
                ),
            )
            .exec(&transaction)
            .await?;
        if updated.rows_affected != 1 {
            return Err(AutomationError::NotFound);
        }
        let revision = automation_entity::Entity::update_many()
            .col_expr(
                automation_entity::Column::Revision,
                Expr::col(automation_entity::Column::Revision).add(1),
            )
            .col_expr(
                automation_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(automation_entity::Column::Id.eq(id.to_string()))
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Status.ne("cancelled"))
            .exec(&transaction)
            .await?;
        if revision.rows_affected != 1 {
            return Err(AutomationError::InvalidStoredValue(
                "routine scope revision",
            ));
        }
        transaction.commit().await?;
        self.show_agent_routine(user_id, id).await
    }

    pub(crate) async fn set_agent_routine_goal(
        &self,
        user_id: UserId,
        id: AutomationId,
        goal: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let goal = validate_content(goal)?;
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let existing = editable_agent_routine(&transaction, user_id, &id.to_string()).await?;
        let updated = automation_entity::Entity::update_many()
            .col_expr(automation_entity::Column::Content, Expr::value(goal))
            .col_expr(
                automation_entity::Column::Revision,
                Expr::col(automation_entity::Column::Revision).add(1),
            )
            .col_expr(
                automation_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(automation_entity::Column::Id.eq(id.to_string()))
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Revision.eq(revision_i64(existing.revision)?))
            .filter(automation_entity::Column::Status.ne("cancelled"))
            .exec(&transaction)
            .await?;
        if updated.rows_affected != 1 {
            return Err(AutomationError::InvalidTransition);
        }
        transaction.commit().await?;
        self.show_agent_routine(user_id, id).await
    }

    pub(crate) async fn set_agent_routine_schedule(
        &self,
        user_id: UserId,
        id: AutomationId,
        recurrence: RecurrenceRule,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        validate_rule(recurrence)?;
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let existing = editable_agent_routine(&transaction, user_id, &id.to_string()).await?;
        let (status, next_local_date, next_run_at) = if existing.status == AutomationStatus::Paused
        {
            (AutomationStatus::Paused, None, None)
        } else {
            let next = first_after(recurrence, existing.timezone, now)?;
            (
                AutomationStatus::Active,
                Some(next.local_date),
                Some(next.instant),
            )
        };
        let updated = automation_entity::Entity::update_many()
            .col_expr(
                automation_entity::Column::RecurrenceKind,
                Expr::value(recurrence.kind.as_str()),
            )
            .col_expr(
                automation_entity::Column::LocalTime,
                Expr::value(recurrence.local_time.format("%H:%M:%S").to_string()),
            )
            .col_expr(
                automation_entity::Column::WeekdaysMask,
                Expr::value(i64::from(recurrence.weekdays_mask)),
            )
            .col_expr(
                automation_entity::Column::Status,
                Expr::value(status.as_str()),
            )
            .col_expr(
                automation_entity::Column::NextLocalDate,
                Expr::value(next_local_date.map(format_date)),
            )
            .col_expr(
                automation_entity::Column::NextRunAtUnix,
                Expr::value(next_run_at.map(|value| value.timestamp())),
            )
            .col_expr(
                automation_entity::Column::AttentionLocalDate,
                Expr::value(None::<String>),
            )
            .col_expr(
                automation_entity::Column::AttentionReason,
                Expr::value(None::<String>),
            )
            .col_expr(
                automation_entity::Column::Revision,
                Expr::col(automation_entity::Column::Revision).add(1),
            )
            .col_expr(
                automation_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(automation_entity::Column::Id.eq(id.to_string()))
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Revision.eq(revision_i64(existing.revision)?))
            .filter(automation_entity::Column::Status.ne("cancelled"))
            .exec(&transaction)
            .await?;
        if updated.rows_affected != 1 {
            return Err(AutomationError::InvalidTransition);
        }
        transaction.commit().await?;
        self.show_agent_routine(user_id, id).await
    }

    pub(crate) async fn set_agent_routine_model(
        &self,
        user_id: UserId,
        id: AutomationId,
        model_alias: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        if model_alias.trim().is_empty() || model_alias.len() > 128 {
            return Err(AutomationError::InvalidStoredValue("agent model alias"));
        }
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let existing = editable_agent_routine(&transaction, user_id, &id.to_string()).await?;
        let updated = agent_routine::Entity::update_many()
            .col_expr(agent_routine::Column::ModelAlias, Expr::value(model_alias))
            .filter(agent_routine::Column::AutomationId.eq(id.to_string()))
            .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
            .exec(&transaction)
            .await?;
        if updated.rows_affected != 1 {
            return Err(AutomationError::InvalidTransition);
        }
        let revision = automation_entity::Entity::update_many()
            .col_expr(
                automation_entity::Column::Revision,
                Expr::col(automation_entity::Column::Revision).add(1),
            )
            .col_expr(
                automation_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(automation_entity::Column::Id.eq(id.to_string()))
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Revision.eq(revision_i64(existing.revision)?))
            .filter(automation_entity::Column::Status.ne("cancelled"))
            .exec(&transaction)
            .await?;
        if revision.rows_affected != 1 {
            return Err(AutomationError::InvalidTransition);
        }
        transaction.commit().await?;
        self.show_agent_routine(user_id, id).await
    }

    /// Pins a skill revision to a routine, or clears the pin. Runs created afterwards use it;
    /// runs already queued keep the instructions they copied.
    pub(crate) async fn set_agent_routine_skill(
        &self,
        user_id: UserId,
        id: AutomationId,
        pin: Option<&SkillPin>,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let existing = editable_agent_routine(&transaction, user_id, &id.to_string()).await?;
        let revision = match pin {
            Some(pin) => Some(
                i64::try_from(pin.revision)
                    .map_err(|_| AutomationError::InvalidStoredValue("routine skill revision"))?,
            ),
            None => None,
        };
        let updated = agent_routine::Entity::update_many()
            .col_expr(
                agent_routine::Column::SkillName,
                Expr::value(pin.map(|pin| pin.name.clone())),
            )
            .col_expr(agent_routine::Column::SkillRevision, Expr::value(revision))
            .filter(agent_routine::Column::AutomationId.eq(id.to_string()))
            .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
            .exec(&transaction)
            .await?;
        if updated.rows_affected != 1 {
            return Err(AutomationError::InvalidTransition);
        }
        let advanced = automation_entity::Entity::update_many()
            .col_expr(
                automation_entity::Column::Revision,
                Expr::col(automation_entity::Column::Revision).add(1),
            )
            .col_expr(
                automation_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(automation_entity::Column::Id.eq(id.to_string()))
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Revision.eq(revision_i64(existing.revision)?))
            .filter(automation_entity::Column::Status.ne("cancelled"))
            .exec(&transaction)
            .await?;
        if advanced.rows_affected != 1 {
            return Err(AutomationError::InvalidTransition);
        }
        transaction.commit().await?;
        self.show_agent_routine(user_id, id).await
    }

    pub(crate) async fn run_agent_routine_now(
        &self,
        user_id: UserId,
        id: AutomationId,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        let id_value = id.to_string();
        let automation = editable_agent_routine(&transaction, user_id, &id_value).await?;
        let routine = agent_routine::Entity::find_by_id(&id_value)
            .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
            .one(&transaction)
            .await?
            .ok_or(AutomationError::NotFound)?;
        let has_nonterminal_run = agent_run::Entity::find()
            .filter(agent_run::Column::UserId.eq(user_id.as_i64()))
            .filter(agent_run::Column::AutomationId.eq(&id_value))
            .filter(agent_run::Column::Status.is_in(["pending", "running", "queued"]))
            .one(&transaction)
            .await?
            .is_some();
        let occurrence_exists = automation_occurrence::Entity::find()
            .filter(automation_occurrence::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_occurrence::Column::AutomationId.eq(&id_value))
            .filter(automation_occurrence::Column::ScheduledForUnix.eq(now.timestamp()))
            .one(&transaction)
            .await?
            .is_some();
        if has_nonterminal_run || occurrence_exists {
            return Err(AutomationError::AgentRunUnavailable);
        }

        let occurrence_id = Uuid::new_v4().to_string();
        let local_now = now.with_timezone(&automation.timezone);
        automation_occurrence::Entity::insert(automation_occurrence::ActiveModel {
            id: Set(occurrence_id.clone()),
            user_id: Set(user_id.as_i64()),
            automation_id: Set(id_value.clone()),
            scheduled_for_unix: Set(now.timestamp()),
            scheduled_local_date: Set(format_date(local_now.date_naive())),
            utc_offset_seconds: Set(i64::from(local_now.offset().fix().local_minus_utc())),
            coalesced_missed_count: Set(0),
            status: Set("queued".to_owned()),
            created_at_unix: Set(now.timestamp()),
            delivered_at_unix: Set(None),
            failed_at_unix: Set(None),
            cancelled_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
        .await?;
        insert_agent_run(
            &transaction,
            &routine,
            &automation,
            &occurrence_id,
            AgentRunTrigger::Manual,
            now,
            now,
        )
        .await?;
        transaction.commit().await?;
        self.show_agent_routine(user_id, id).await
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
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        if let Some(outcome) =
            replay_receipt(&transaction, user_id, &key_hash, &payload_hash, action).await?
        {
            transaction.commit().await?;
            return Ok(outcome);
        }
        let id_value = id.to_string();
        let existing = fetch_automation(&transaction, user_id, &id_value)
            .await?
            .ok_or(AutomationError::NotFound)?;
        require_revision(&existing, expected_revision)?;
        if matches!(transition, Transition::Pause | Transition::Cancel) {
            cancel_queued_occurrence(&transaction, user_id, &id_value, now).await?;
        }
        let next = transition_state(&existing, transition, now)?;
        let result = automation_entity::Entity::update_many()
            .col_expr(
                automation_entity::Column::Status,
                Expr::value(next.status.as_str()),
            )
            .col_expr(
                automation_entity::Column::NextLocalDate,
                Expr::value(next.next_local_date.map(format_date)),
            )
            .col_expr(
                automation_entity::Column::NextRunAtUnix,
                Expr::value(next.next_run_at.map(|value| value.timestamp())),
            )
            .col_expr(
                automation_entity::Column::AttentionLocalDate,
                Expr::value(next.attention_local_date.map(format_date)),
            )
            .col_expr(
                automation_entity::Column::AttentionReason,
                Expr::value(next.attention_reason.map(AttentionReason::as_str)),
            )
            .col_expr(
                automation_entity::Column::Revision,
                Expr::col(automation_entity::Column::Revision).add(1),
            )
            .col_expr(
                automation_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .col_expr(
                automation_entity::Column::PausedAtUnix,
                Expr::value((next.status == AutomationStatus::Paused).then_some(now.timestamp())),
            )
            .col_expr(
                automation_entity::Column::CancelledAtUnix,
                Expr::value(
                    (next.status == AutomationStatus::Cancelled).then_some(now.timestamp()),
                ),
            )
            .filter(automation_entity::Column::Id.eq(&id_value))
            .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
            .filter(automation_entity::Column::Revision.eq(revision_i64(existing.revision)?))
            .exec(&transaction)
            .await?;
        if result.rows_affected != 1 {
            return Err(AutomationError::InvalidTransition);
        }
        let automation = fetch_automation(&transaction, user_id, &id_value)
            .await?
            .ok_or(AutomationError::InvalidStoredValue(
                "transitioned automation",
            ))?;
        insert_receipt(
            &transaction,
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
        let transaction = self.begin_immediate().await?;
        let row = automation_entity::Entity::find()
            .filter(automation_entity::Column::Status.eq("active"))
            .filter(automation_entity::Column::NextRunAtUnix.lte(now.timestamp()))
            .filter(automation_entity::Column::UserId.in_subquery(active_user_ids()))
            .filter(automation_entity::Column::Id.not_in_subquery(active_agent_run_routine_ids()))
            .order_by_asc(automation_entity::Column::NextRunAtUnix)
            .order_by_asc(automation_entity::Column::CreatedAtUnix)
            .order_by_asc(automation_entity::Column::Id)
            .one(&transaction)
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
        automation_occurrence::Entity::insert(automation_occurrence::ActiveModel {
            id: Set(occurrence_id.clone()),
            user_id: Set(automation.user_id.as_i64()),
            automation_id: Set(automation.id.to_string()),
            scheduled_for_unix: Set(advanced.occurrence.instant.timestamp()),
            scheduled_local_date: Set(format_date(advanced.occurrence.local_date)),
            utc_offset_seconds: Set(i64::from(advanced.occurrence.utc_offset_seconds)),
            coalesced_missed_count: Set(i64::from(advanced.coalesced_missed_count)),
            status: Set("queued".to_owned()),
            created_at_unix: Set(now.timestamp()),
            delivered_at_unix: Set(None),
            failed_at_unix: Set(None),
            cancelled_at_unix: Set(None),
        })
        .exec_without_returning(&transaction)
        .await?;
        let next = TransitionState::from(advanced.next);
        automation_entity::Entity::update_many()
            .col_expr(
                automation_entity::Column::Status,
                Expr::value(next.status.as_str()),
            )
            .col_expr(
                automation_entity::Column::NextLocalDate,
                Expr::value(next.next_local_date.map(format_date)),
            )
            .col_expr(
                automation_entity::Column::NextRunAtUnix,
                Expr::value(next.next_run_at.map(|value| value.timestamp())),
            )
            .col_expr(
                automation_entity::Column::AttentionLocalDate,
                Expr::value(next.attention_local_date.map(format_date)),
            )
            .col_expr(
                automation_entity::Column::AttentionReason,
                Expr::value(next.attention_reason.map(AttentionReason::as_str)),
            )
            .col_expr(
                automation_entity::Column::Revision,
                Expr::col(automation_entity::Column::Revision).add(1),
            )
            .col_expr(
                automation_entity::Column::UpdatedAtUnix,
                max_updated_at(now.timestamp()),
            )
            .filter(automation_entity::Column::Id.eq(automation.id.to_string()))
            .filter(automation_entity::Column::UserId.eq(automation.user_id.as_i64()))
            .filter(automation_entity::Column::Status.eq("active"))
            .filter(automation_entity::Column::NextRunAtUnix.eq(current.instant.timestamp()))
            .exec(&transaction)
            .await?;
        let routine = agent_routine::Entity::find_by_id(automation.id.to_string())
            .filter(agent_routine::Column::UserId.eq(automation.user_id.as_i64()))
            .one(&transaction)
            .await?;
        if let Some(routine) = routine {
            insert_agent_run(
                &transaction,
                &routine,
                &automation,
                &occurrence_id,
                AgentRunTrigger::Scheduled,
                advanced.occurrence.instant,
                now,
            )
            .await?;
        } else if today_delivery::Entity::find_by_id(automation.user_id.as_i64())
            .filter(today_delivery::Column::AutomationId.eq(automation.id.to_string()))
            .one(&transaction)
            .await?
            .is_some()
        {
            // The deterministic briefing is rendered from current owner state after this
            // transaction commits. The queued occurrence is the durable restart boundary.
        } else {
            let text = format!(
                "Recurring notification\nScheduled: {} {} ({})\n\n{}",
                advanced.occurrence.local_date,
                automation.recurrence.local_time.format("%H:%M:%S"),
                automation.timezone.name(),
                automation.content
            );
            delivery_outbox::Entity::insert(delivery_outbox::ActiveModel {
                id: Set(Uuid::new_v4().to_string()),
                user_id: Set(automation.user_id.as_i64()),
                delivery_transport: Set(automation.delivery_target.transport.as_str().to_owned()),
                delivery_address: Set(automation.delivery_target.address.as_str().to_owned()),
                payload_kind: Set("text".to_owned()),
                text_content: Set(text),
                source_kind: Set("automation_occurrence".to_owned()),
                reminder_id: Set(None),
                automation_occurrence_id: Set(Some(occurrence_id)),
                proactive_run_id: Set(None),
                agent_action_proposal_id: Set(None),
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
            .exec_without_returning(&transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(true)
    }

    pub(crate) async fn pending_today_delivery(
        &self,
    ) -> Result<Option<TodayDeliveryOccurrence>, AutomationError> {
        let row = TodayDeliveryOccurrenceRow::find_by_statement(Statement::from_string(
            DbBackend::Sqlite,
            r#"
            SELECT occurrences.id AS occurrence_id, occurrences.user_id,
                automations.delivery_transport, automations.delivery_address
            FROM automation_occurrences AS occurrences
            JOIN today_deliveries
                ON today_deliveries.automation_id = occurrences.automation_id
                AND today_deliveries.user_id = occurrences.user_id
            JOIN automations
                ON automations.id = occurrences.automation_id
                AND automations.user_id = occurrences.user_id
            JOIN users ON users.id = occurrences.user_id AND users.status = 'active'
            WHERE occurrences.status = 'queued'
                AND NOT EXISTS (
                    SELECT 1 FROM delivery_outbox
                    WHERE delivery_outbox.automation_occurrence_id = occurrences.id
                        AND delivery_outbox.user_id = occurrences.user_id
                )
            ORDER BY occurrences.scheduled_for_unix, occurrences.created_at_unix, occurrences.id
            LIMIT 1
            "#,
        ))
        .one(&self.db)
        .await?;
        row.map(TodayDeliveryOccurrence::try_from).transpose()
    }

    pub(crate) async fn queue_today_delivery(
        &self,
        occurrence: &TodayDeliveryOccurrence,
        content: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, AutomationError> {
        if content.trim().is_empty() || content.len() > 4096 {
            return Err(AutomationError::InvalidStoredValue(
                "today delivery content",
            ));
        }
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, occurrence.user_id).await?;
        let row = TodayDeliveryOccurrenceRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT occurrences.id AS occurrence_id, occurrences.user_id,
                automations.delivery_transport, automations.delivery_address
            FROM automation_occurrences AS occurrences
            JOIN today_deliveries
                ON today_deliveries.automation_id = occurrences.automation_id
                AND today_deliveries.user_id = occurrences.user_id
            JOIN automations
                ON automations.id = occurrences.automation_id
                AND automations.user_id = occurrences.user_id
            WHERE occurrences.id = ? AND occurrences.user_id = ?
                AND occurrences.status = 'queued'
            "#,
            [
                occurrence.occurrence_id.clone().into(),
                occurrence.user_id.as_i64().into(),
            ],
        ))
        .one(&transaction)
        .await?;
        let Some(row) = row else {
            transaction.commit().await?;
            return Ok(false);
        };
        let current = TodayDeliveryOccurrence::try_from(row)?;
        if current.delivery_target != occurrence.delivery_target {
            return Err(AutomationError::InvalidTransition);
        }
        let exists = delivery_outbox::Entity::find()
            .filter(delivery_outbox::Column::UserId.eq(occurrence.user_id.as_i64()))
            .filter(delivery_outbox::Column::AutomationOccurrenceId.eq(&occurrence.occurrence_id))
            .one(&transaction)
            .await?
            .is_some();
        if exists {
            transaction.commit().await?;
            return Ok(false);
        }
        delivery_outbox::Entity::insert(delivery_outbox::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(occurrence.user_id.as_i64()),
            delivery_transport: Set(occurrence.delivery_target.transport.as_str().to_owned()),
            delivery_address: Set(occurrence.delivery_target.address.as_str().to_owned()),
            payload_kind: Set("text".to_owned()),
            text_content: Set(content.to_owned()),
            source_kind: Set("automation_occurrence".to_owned()),
            reminder_id: Set(None),
            automation_occurrence_id: Set(Some(occurrence.occurrence_id.clone())),
            proactive_run_id: Set(None),
            agent_action_proposal_id: Set(None),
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
        .exec_without_returning(&transaction)
        .await?;
        transaction.commit().await?;
        Ok(true)
    }

    pub(crate) async fn cancel_today_delivery_occurrence(
        &self,
        occurrence: &TodayDeliveryOccurrence,
        now: DateTime<Utc>,
    ) -> Result<(), AutomationError> {
        automation_occurrence::Entity::update_many()
            .col_expr(
                automation_occurrence::Column::Status,
                Expr::value("cancelled"),
            )
            .col_expr(
                automation_occurrence::Column::CancelledAtUnix,
                Expr::value(now.timestamp()),
            )
            .filter(automation_occurrence::Column::Id.eq(&occurrence.occurrence_id))
            .filter(automation_occurrence::Column::UserId.eq(occurrence.user_id.as_i64()))
            .filter(automation_occurrence::Column::Status.eq("queued"))
            .filter(automation_occurrence::Column::AutomationId.in_subquery(today_delivery_ids()))
            .exec(&self.db)
            .await?;
        Ok(())
    }

    pub(crate) async fn claim_next_agent_run(
        &self,
        now: DateTime<Utc>,
        stale_before: DateTime<Utc>,
    ) -> Result<Option<AgentRunClaim>, AutomationError> {
        let transaction = self.begin_immediate().await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "DELETE FROM agent_run_events WHERE created_at_unix < ?",
                [(now - chrono::TimeDelta::days(90)).timestamp().into()],
            ))
            .await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE agent_runs
            SET status = 'failed', claim_token = NULL, claimed_at_unix = NULL,
                next_retry_at_unix = NULL, failure_kind = 'claim_expired', terminal_at_unix = ?
            WHERE status = 'running' AND claimed_at_unix <= ? AND attempt_count >= ?
            "#,
                [
                    now.timestamp().into(),
                    stale_before.timestamp().into(),
                    i64::from(MAX_AGENT_RUN_ATTEMPTS).into(),
                ],
            ))
            .await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE automation_occurrences
            SET status = 'failed', failed_at_unix = ?
            WHERE status = 'queued' AND EXISTS (
                SELECT 1 FROM agent_runs
                WHERE agent_runs.automation_occurrence_id = automation_occurrences.id
                    AND agent_runs.user_id = automation_occurrences.user_id
                    AND agent_runs.status = 'failed'
                    AND agent_runs.failure_kind = 'claim_expired'
            )
            "#,
                [now.timestamp().into()],
            ))
            .await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE agent_runs
            SET status = 'pending', claim_token = NULL, claimed_at_unix = NULL,
                next_retry_at_unix = ?, failure_kind = 'interrupted'
            WHERE status = 'running' AND claimed_at_unix <= ? AND attempt_count < ?
            "#,
                [
                    now.timestamp().into(),
                    stale_before.timestamp().into(),
                    i64::from(MAX_AGENT_RUN_ATTEMPTS).into(),
                ],
            ))
            .await?;
        let candidate = AgentRunClaimRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT runs.id AS run_id, runs.user_id, runs.automation_id,
                runs.automation_occurrence_id AS occurrence_id, runs.model_alias,
                runs.action_policy, runs.action_scope, runs.goal_snapshot AS goal,
                runs.context_json, runs.scheduled_for_unix,
                runs.timezone, automations.delivery_transport, automations.delivery_address,
                runs.attempt_count, runs.skill_name, runs.skill_revision,
                runs.skill_instructions
            FROM agent_runs AS runs
            JOIN users ON users.id = runs.user_id AND users.status = 'active'
            JOIN automations ON automations.id = runs.automation_id
                AND automations.user_id = runs.user_id
            WHERE runs.status = 'pending' AND runs.next_retry_at_unix <= ?
                AND runs.attempt_count < ?
            ORDER BY runs.next_retry_at_unix, runs.created_at_unix, runs.id
            LIMIT 1
            "#,
            [
                now.timestamp().into(),
                i64::from(MAX_AGENT_RUN_ATTEMPTS).into(),
            ],
        ))
        .one(&transaction)
        .await?;
        let Some(candidate) = candidate else {
            transaction.commit().await?;
            return Ok(None);
        };
        let claim_token = Uuid::new_v4().to_string();
        let claimed = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE agent_runs
            SET status = 'running', attempt_count = attempt_count + 1,
                claim_token = ?, claimed_at_unix = ?, next_retry_at_unix = NULL,
                failure_kind = NULL
            WHERE id = ? AND user_id = ? AND status = 'pending'
                AND next_retry_at_unix <= ? AND attempt_count = ?
            "#,
                [
                    claim_token.clone().into(),
                    now.timestamp().into(),
                    candidate.run_id.clone().into(),
                    candidate.user_id.into(),
                    now.timestamp().into(),
                    candidate.attempt_count.into(),
                ],
            ))
            .await?;
        if claimed.rows_affected() != 1 {
            return Err(AutomationError::InvalidStoredValue("agent run claim"));
        }
        transaction.commit().await?;
        Ok(Some(candidate.into_claim(claim_token)?))
    }

    pub(crate) async fn queue_agent_run_result(
        &self,
        claim: &AgentRunClaim,
        result: AgentRunResult<'_>,
    ) -> Result<(), AutomationError> {
        let AgentRunResult {
            message,
            requested_model_id,
            model_request_count,
            tool_call_count,
            action_proposals,
            now,
        } = result;
        if message.trim().is_empty()
            || message.len() > 3_000
            || requested_model_id.len() > 512
            || !(1..=2).contains(&model_request_count)
            || tool_call_count > 2
            || (tool_call_count > 0 && model_request_count != 2)
            || action_proposals.len() > 2
        {
            return Err(AutomationError::InvalidStoredValue("agent run output"));
        }
        let text = format!(
            "Autonomous routine\nScheduled: {} ({})\n\n{}",
            claim
                .scheduled_for
                .with_timezone(&claim.timezone)
                .to_rfc3339(),
            claim.timezone.name(),
            message.trim()
        );
        let transaction = self.begin_immediate().await?;
        if !action_proposals.is_empty() {
            let pending_actions = agent_action_proposal::Entity::find()
                .filter(agent_action_proposal::Column::UserId.eq(claim.user_id.as_i64()))
                .filter(agent_action_proposal::Column::Status.eq("pending_decision"))
                .count(&transaction)
                .await?;
            if pending_actions + action_proposals.len() as u64 > MAX_PENDING_AGENT_ACTIONS {
                return Err(AutomationError::AgentActionLimit);
            }
        }
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE agent_runs
            SET status = 'queued', claim_token = NULL, claimed_at_unix = NULL,
                requested_model_id = ?, queued_at_unix = ?, model_request_count = ?,
                tool_call_count = ?
            WHERE id = ? AND user_id = ? AND status = 'running' AND claim_token = ?
            "#,
                [
                    requested_model_id.into(),
                    now.timestamp().into(),
                    i64::from(model_request_count).into(),
                    i64::from(tool_call_count).into(),
                    claim.run_id.clone().into(),
                    claim.user_id.as_i64().into(),
                    claim.claim_token.clone().into(),
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            return Err(AutomationError::InvalidStoredValue("agent run completion"));
        }
        for proposal in action_proposals {
            if proposal.ordinal > 1
                || proposal.tool_version == 0
                || !matches!(
                    proposal.risk.as_str(),
                    "internal_write" | "external_write" | "destructive"
                )
            {
                return Err(AutomationError::InvalidStoredValue("agent action proposal"));
            }
            agent_action_proposal::Entity::insert(agent_action_proposal::ActiveModel {
                id: Set(proposal.id.clone()),
                user_id: Set(claim.user_id.as_i64()),
                agent_run_id: Set(claim.run_id.clone()),
                ordinal: Set(i64::from(proposal.ordinal)),
                provider_tool_call_id: Set(proposal.provider_tool_call_id.clone()),
                tool_name: Set(proposal.tool_name.clone()),
                tool_version: Set(i64::from(proposal.tool_version)),
                risk: Set(proposal.risk.clone()),
                arguments_json: Set(proposal.arguments_json.clone()),
                arguments_sha256: Set(proposal.arguments_sha256.clone()),
                approval_summary: Set(proposal.approval_summary.clone()),
                delivery_transport: Set(claim.delivery_target.transport.as_str().to_owned()),
                delivery_address: Set(claim.delivery_target.address.as_str().to_owned()),
                timezone: Set(claim.timezone.name().to_owned()),
                idempotency_key: Set(proposal.idempotency_key.clone()),
                status: Set("pending_decision".to_owned()),
                attempt_count: Set(0),
                next_attempt_at_unix: Set(None),
                claim_token: Set(None),
                claimed_at_unix: Set(None),
                expires_at_unix: Set((now + chrono::TimeDelta::hours(24)).timestamp()),
                decision: Set(None),
                decided_by_identity_id: Set(None),
                decision_transport: Set(None),
                decision_method: Set(None),
                decided_at_unix: Set(None),
                failure_kind: Set(None),
                created_at_unix: Set(now.timestamp()),
                state_changed_at_unix: Set(now.timestamp()),
                terminal_at_unix: Set(None),
            })
            .exec_without_returning(&transaction)
            .await?;
        }
        delivery_outbox::Entity::insert(delivery_outbox::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(claim.user_id.as_i64()),
            delivery_transport: Set(claim.delivery_target.transport.as_str().to_owned()),
            delivery_address: Set(claim.delivery_target.address.as_str().to_owned()),
            payload_kind: Set("text".to_owned()),
            text_content: Set(text),
            source_kind: Set("automation_occurrence".to_owned()),
            reminder_id: Set(None),
            automation_occurrence_id: Set(Some(claim.occurrence_id.clone())),
            proactive_run_id: Set(None),
            agent_action_proposal_id: Set(None),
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
        .exec_without_returning(&transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn fail_agent_run_claim(
        &self,
        claim: &AgentRunClaim,
        failure_kind: &'static str,
        retry_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<(), AutomationError> {
        let transaction = self.begin_immediate().await?;
        let (status, terminal_at) = if retry_at.is_some() {
            ("pending", None)
        } else {
            ("failed", Some(now.timestamp()))
        };
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
            UPDATE agent_runs
            SET status = ?, claim_token = NULL, claimed_at_unix = NULL,
                next_retry_at_unix = ?, failure_kind = ?, terminal_at_unix = ?
            WHERE id = ? AND user_id = ? AND status = 'running' AND claim_token = ?
            "#,
                [
                    status.into(),
                    retry_at.map(|value| value.timestamp()).into(),
                    failure_kind.into(),
                    terminal_at.into(),
                    claim.run_id.clone().into(),
                    claim.user_id.as_i64().into(),
                    claim.claim_token.clone().into(),
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            return Err(AutomationError::InvalidStoredValue("agent run failure"));
        }
        if retry_at.is_none() {
            let occurrence = transaction.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE automation_occurrences SET status = 'failed', failed_at_unix = ? WHERE id = ? AND user_id = ? AND status = 'queued'",
                [now.timestamp().into(), claim.occurrence_id.clone().into(), claim.user_id.as_i64().into()],
            )).await?;
            if occurrence.rows_affected() != 1 {
                return Err(AutomationError::InvalidStoredValue(
                    "agent run occurrence failure",
                ));
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn list_agent_actions(
        &self,
        user_id: UserId,
        active_only: bool,
        limit: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<AgentActionSummary>, AutomationError> {
        if limit == 0 || limit > MAX_LIST_LIMIT {
            return Err(AutomationError::InvalidListLimit);
        }
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        expire_agent_actions(&transaction, Some(user_id), now).await?;
        let mut query = agent_action_proposal::Entity::find()
            .filter(agent_action_proposal::Column::UserId.eq(user_id.as_i64()))
            .order_by_desc(agent_action_proposal::Column::CreatedAtUnix)
            .order_by_asc(agent_action_proposal::Column::Id)
            .limit(u64::from(limit));
        if active_only {
            query = query.filter(agent_action_proposal::Column::Status.is_in([
                "pending_decision",
                "pending_execution",
                "running",
                "retry_wait",
            ]));
        }
        let rows = query.all(&transaction).await?;
        transaction.commit().await?;
        rows.into_iter().map(agent_action_summary).collect()
    }

    pub(crate) async fn show_agent_action(
        &self,
        user_id: UserId,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentActionSummary, AutomationError> {
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        expire_agent_actions(&transaction, Some(user_id), now).await?;
        let row = agent_action_proposal::Entity::find_by_id(id)
            .filter(agent_action_proposal::Column::UserId.eq(user_id.as_i64()))
            .one(&transaction)
            .await?
            .ok_or(AutomationError::NotFound)?;
        transaction.commit().await?;
        agent_action_summary(row)
    }

    pub(crate) async fn decide_agent_action(
        &self,
        request: AgentActionDecisionRequest<'_>,
    ) -> Result<(), AutomationError> {
        let AgentActionDecisionRequest {
            user_id,
            id,
            approve,
            identity_id,
            decision_transport,
            decision_method,
            now,
        } = request;
        let transaction = self.begin_immediate().await?;
        require_active_user(&transaction, user_id).await?;
        expire_agent_actions(&transaction, Some(user_id), now).await?;
        let (status, decision, next_attempt, terminal_at) = if approve {
            ("pending_execution", "approved", Some(now.timestamp()), None)
        } else {
            ("rejected", "rejected", None, Some(now.timestamp()))
        };
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                UPDATE agent_action_proposals
                SET status = ?, decision = ?, decided_by_identity_id = ?,
                    decision_transport = ?, decision_method = ?, decided_at_unix = ?,
                    next_attempt_at_unix = ?, state_changed_at_unix = ?, terminal_at_unix = ?
                WHERE id = ? AND user_id = ? AND status = 'pending_decision'
                    AND expires_at_unix > ?
                    AND EXISTS (
                        SELECT 1 FROM agent_runs
                        JOIN automations ON automations.id = agent_runs.automation_id
                            AND automations.user_id = agent_runs.user_id
                        WHERE agent_runs.id = agent_action_proposals.agent_run_id
                            AND agent_runs.user_id = agent_action_proposals.user_id
                            AND automations.status != 'cancelled'
                    )
                "#,
                [
                    status.into(),
                    decision.into(),
                    identity_id.into(),
                    decision_transport.into(),
                    decision_method.into(),
                    now.timestamp().into(),
                    next_attempt.into(),
                    now.timestamp().into(),
                    terminal_at.into(),
                    id.into(),
                    user_id.as_i64().into(),
                    now.timestamp().into(),
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            return Err(AutomationError::AgentActionUnavailable);
        }
        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn claim_next_agent_action(
        &self,
        now: DateTime<Utc>,
        stale_before: DateTime<Utc>,
    ) -> Result<Option<AgentActionClaim>, AutomationError> {
        let transaction = self.begin_immediate().await?;
        expire_agent_actions(&transaction, None, now).await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                UPDATE agent_action_proposals
                SET status = 'outcome_unknown', claim_token = NULL, claimed_at_unix = NULL,
                    failure_kind = 'interrupted', state_changed_at_unix = ?, terminal_at_unix = ?
                WHERE status = 'running' AND claimed_at_unix <= ?
                "#,
                [
                    now.timestamp().into(),
                    now.timestamp().into(),
                    stale_before.timestamp().into(),
                ],
            ))
            .await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "DELETE FROM agent_action_events WHERE created_at_unix < ?",
                [(now - chrono::TimeDelta::days(90)).timestamp().into()],
            ))
            .await?;
        let candidate = AgentActionClaimRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT proposals.id, proposals.user_id, proposals.tool_name,
                proposals.tool_version, proposals.risk, proposals.arguments_json,
                proposals.arguments_sha256, proposals.idempotency_key,
                proposals.attempt_count, proposals.timezone, runs.action_policy, runs.action_scope,
                proposals.delivery_transport, proposals.delivery_address
            FROM agent_action_proposals AS proposals
            JOIN users ON users.id = proposals.user_id AND users.status = 'active'
            JOIN agent_runs AS runs ON runs.id = proposals.agent_run_id
                AND runs.user_id = proposals.user_id
            JOIN automations ON automations.id = runs.automation_id
                AND automations.user_id = runs.user_id AND automations.status != 'cancelled'
            WHERE proposals.status IN ('pending_execution', 'retry_wait')
                AND proposals.next_attempt_at_unix <= ? AND proposals.attempt_count < ?
            ORDER BY proposals.next_attempt_at_unix, proposals.created_at_unix, proposals.id
            LIMIT 1
            "#,
            [
                now.timestamp().into(),
                i64::from(MAX_AGENT_ACTION_ATTEMPTS).into(),
            ],
        ))
        .one(&transaction)
        .await?;
        let Some(candidate) = candidate else {
            transaction.commit().await?;
            return Ok(None);
        };
        let claim_token = Uuid::new_v4().to_string();
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                UPDATE agent_action_proposals
                SET status = 'running', attempt_count = attempt_count + 1,
                    claim_token = ?, claimed_at_unix = ?, next_attempt_at_unix = NULL,
                    failure_kind = NULL, state_changed_at_unix = ?
                WHERE id = ? AND user_id = ?
                    AND status IN ('pending_execution', 'retry_wait')
                    AND next_attempt_at_unix <= ? AND attempt_count = ?
                "#,
                [
                    claim_token.clone().into(),
                    now.timestamp().into(),
                    now.timestamp().into(),
                    candidate.id.clone().into(),
                    candidate.user_id.into(),
                    now.timestamp().into(),
                    candidate.attempt_count.into(),
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            return Err(AutomationError::InvalidStoredValue("agent action claim"));
        }
        transaction.commit().await?;
        Ok(Some(candidate.into_claim(claim_token)?))
    }

    pub(crate) async fn finish_agent_action(
        &self,
        claim: &AgentActionClaim,
        completion: AgentActionCompletion,
        now: DateTime<Utc>,
    ) -> Result<(), AutomationError> {
        let (status, next_attempt, failure_kind, terminal_at) = match completion {
            AgentActionCompletion::Succeeded => ("succeeded", None, None, Some(now.timestamp())),
            AgentActionCompletion::RetryAt(at, kind) => {
                ("retry_wait", Some(at.timestamp()), Some(kind), None)
            }
            AgentActionCompletion::Failed(kind) => {
                ("failed", None, Some(kind), Some(now.timestamp()))
            }
            AgentActionCompletion::OutcomeUnknown(kind) => {
                ("outcome_unknown", None, Some(kind), Some(now.timestamp()))
            }
        };
        let transaction = self.begin_immediate().await?;
        let updated = transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                r#"
                UPDATE agent_action_proposals
                SET status = ?, next_attempt_at_unix = ?, claim_token = NULL,
                    claimed_at_unix = NULL, failure_kind = ?, state_changed_at_unix = ?,
                    terminal_at_unix = ?
                WHERE id = ? AND user_id = ? AND status = 'running' AND claim_token = ?
                "#,
                [
                    status.into(),
                    next_attempt.into(),
                    failure_kind.into(),
                    now.timestamp().into(),
                    terminal_at.into(),
                    claim.id.clone().into(),
                    claim.user_id.as_i64().into(),
                    claim.claim_token.clone().into(),
                ],
            ))
            .await?;
        if updated.rows_affected() != 1 {
            let status = agent_action_proposal::Entity::find_by_id(&claim.id)
                .select_only()
                .column(agent_action_proposal::Column::Status)
                .into_tuple::<String>()
                .one(&transaction)
                .await?;
            if status.as_deref() == Some("outcome_unknown") {
                transaction.commit().await?;
                return Ok(());
            }
            return Err(AutomationError::InvalidStoredValue(
                "agent action completion",
            ));
        }
        transaction.commit().await?;
        Ok(())
    }
}

#[derive(FromQueryResult)]
struct AgentRunClaimRow {
    run_id: String,
    user_id: i64,
    automation_id: String,
    occurrence_id: String,
    model_alias: String,
    action_policy: String,
    action_scope: String,
    goal: String,
    context_json: String,
    scheduled_for_unix: i64,
    timezone: String,
    delivery_transport: String,
    delivery_address: String,
    attempt_count: i64,
    skill_name: Option<String>,
    skill_revision: Option<i64>,
    skill_instructions: Option<String>,
}

#[derive(FromQueryResult)]
struct AgentRunActionActivityRow {
    id: String,
    tool_name: String,
    risk: String,
    status: String,
    attempt_count: i64,
    failure_kind: Option<String>,
}

impl AgentRunActionActivityRow {
    fn into_activity(self) -> Result<AgentRunActionActivity, AutomationError> {
        Ok(AgentRunActionActivity {
            id: self.id,
            tool_name: self.tool_name,
            risk: self.risk,
            status: self.status,
            attempt_count: self
                .attempt_count
                .try_into()
                .map_err(|_| AutomationError::InvalidStoredValue("agent action attempt"))?,
            failure_kind: self.failure_kind,
        })
    }
}

impl AgentRunClaimRow {
    fn into_claim(self, claim_token: String) -> Result<AgentRunClaim, AutomationError> {
        Ok(AgentRunClaim {
            run_id: self.run_id,
            user_id: UserId::from_i64(self.user_id),
            automation_id: self.automation_id,
            occurrence_id: self.occurrence_id,
            model_alias: self.model_alias,
            action_policy: self
                .action_policy
                .parse()
                .map_err(|_| AutomationError::InvalidStoredValue("routine action policy"))?,
            action_scope: self
                .action_scope
                .parse()
                .map_err(|_| AutomationError::InvalidStoredValue("routine action scope"))?,
            goal: self.goal,
            context_json: self.context_json,
            scheduled_for: timestamp(self.scheduled_for_unix)?,
            timezone: self
                .timezone
                .parse()
                .map_err(|_| AutomationError::InvalidStoredValue("agent run timezone"))?,
            delivery_target: DeliveryTarget::new(
                Transport::new(self.delivery_transport)?,
                ExternalId::new(self.delivery_address)?,
            ),
            claim_token,
            attempt: (self.attempt_count + 1)
                .try_into()
                .map_err(|_| AutomationError::InvalidStoredValue("agent run attempt"))?,
            skill: match (self.skill_name, self.skill_revision) {
                (Some(name), Some(revision)) => Some(RunSkill {
                    pin: SkillPin {
                        name,
                        revision: u64::try_from(revision)
                            .map_err(|_| AutomationError::InvalidStoredValue("skill revision"))?,
                    },
                    instructions: self.skill_instructions,
                }),
                _ => None,
            },
        })
    }
}

#[derive(FromQueryResult)]
struct AgentActionClaimRow {
    id: String,
    user_id: i64,
    tool_name: String,
    tool_version: i64,
    risk: String,
    action_policy: String,
    action_scope: String,
    arguments_json: String,
    arguments_sha256: String,
    idempotency_key: String,
    attempt_count: i64,
    timezone: String,
    delivery_transport: String,
    delivery_address: String,
}

impl AgentActionClaimRow {
    fn into_claim(self, claim_token: String) -> Result<AgentActionClaim, AutomationError> {
        Ok(AgentActionClaim {
            id: self.id,
            user_id: UserId::from_i64(self.user_id),
            tool_name: self.tool_name,
            tool_version: self
                .tool_version
                .try_into()
                .map_err(|_| AutomationError::InvalidStoredValue("agent action tool version"))?,
            risk: self.risk,
            action_policy: self
                .action_policy
                .parse()
                .map_err(|_| AutomationError::InvalidStoredValue("routine action policy"))?,
            action_scope: self
                .action_scope
                .parse()
                .map_err(|_| AutomationError::InvalidStoredValue("routine action scope"))?,
            arguments: serde_json::from_str(&self.arguments_json)
                .map_err(|_| AutomationError::InvalidStoredValue("agent action arguments"))?,
            arguments_sha256: self.arguments_sha256,
            idempotency_key: self.idempotency_key,
            delivery_target: DeliveryTarget::new(
                Transport::new(self.delivery_transport)?,
                ExternalId::new(self.delivery_address)?,
            ),
            timezone: self
                .timezone
                .parse()
                .map_err(|_| AutomationError::InvalidStoredValue("agent action timezone"))?,
            claim_token,
            attempt: (self.attempt_count + 1)
                .try_into()
                .map_err(|_| AutomationError::InvalidStoredValue("agent action attempt"))?,
        })
    }
}

fn agent_action_summary(
    row: agent_action_proposal::Model,
) -> Result<AgentActionSummary, AutomationError> {
    Ok(AgentActionSummary {
        id: row.id,
        tool_name: row.tool_name,
        risk: row.risk,
        summary: row.approval_summary,
        status: row.status,
        attempt_count: row
            .attempt_count
            .try_into()
            .map_err(|_| AutomationError::InvalidStoredValue("agent action attempt"))?,
        failure_kind: row.failure_kind,
        expires_at: timestamp(row.expires_at_unix)?,
        created_at: timestamp(row.created_at_unix)?,
    })
}

async fn expire_agent_actions<C: ConnectionTrait>(
    connection: &C,
    user_id: Option<UserId>,
    now: DateTime<Utc>,
) -> Result<(), AutomationError> {
    let mut query = agent_action_proposal::Entity::update_many()
        .col_expr(
            agent_action_proposal::Column::Status,
            Expr::value("expired"),
        )
        .col_expr(
            agent_action_proposal::Column::TerminalAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(
            agent_action_proposal::Column::StateChangedAtUnix,
            Expr::value(now.timestamp()),
        )
        .filter(agent_action_proposal::Column::Status.eq("pending_decision"))
        .filter(agent_action_proposal::Column::ExpiresAtUnix.lte(now.timestamp()));
    if let Some(user_id) = user_id {
        query = query.filter(agent_action_proposal::Column::UserId.eq(user_id.as_i64()));
    }
    query.exec(connection).await?;
    Ok(())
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

fn occurrence_ids(automation_id: &str, user_id: UserId, queued_only: bool) -> SelectStatement {
    let mut query = Query::select();
    query
        .column(automation_occurrence::Column::Id)
        .from(automation_occurrence::Entity)
        .and_where(Expr::col(automation_occurrence::Column::AutomationId).eq(automation_id))
        .and_where(Expr::col(automation_occurrence::Column::UserId).eq(user_id.as_i64()));
    if queued_only {
        query.and_where(Expr::col(automation_occurrence::Column::Status).eq("queued"));
    }
    query.to_owned()
}

async fn cancel_queued_occurrence<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    automation_id: &str,
    now: DateTime<Utc>,
) -> Result<(), AutomationError> {
    let sending = delivery_outbox::Entity::find()
        .filter(delivery_outbox::Column::UserId.eq(user_id.as_i64()))
        .filter(
            delivery_outbox::Column::AutomationOccurrenceId.in_subquery(occurrence_ids(
                automation_id,
                user_id,
                false,
            )),
        )
        .filter(delivery_outbox::Column::Status.eq("sending"))
        .one(connection)
        .await?
        .is_some();
    if sending {
        return Err(AutomationError::DeliveryBusy);
    }
    delivery_outbox::Entity::update_many()
        .col_expr(delivery_outbox::Column::Status, Expr::value("cancelled"))
        .col_expr(
            delivery_outbox::Column::TerminalAtUnix,
            Expr::value(now.timestamp()),
        )
        .col_expr(
            delivery_outbox::Column::FailureKind,
            Expr::value(None::<String>),
        )
        .filter(delivery_outbox::Column::Status.eq("pending"))
        .filter(delivery_outbox::Column::UserId.eq(user_id.as_i64()))
        .filter(
            delivery_outbox::Column::AutomationOccurrenceId.in_subquery(occurrence_ids(
                automation_id,
                user_id,
                true,
            )),
        )
        .exec(connection)
        .await?;
    automation_occurrence::Entity::update_many()
        .col_expr(
            automation_occurrence::Column::Status,
            Expr::value("cancelled"),
        )
        .col_expr(
            automation_occurrence::Column::CancelledAtUnix,
            Expr::value(now.timestamp()),
        )
        .filter(automation_occurrence::Column::AutomationId.eq(automation_id))
        .filter(automation_occurrence::Column::UserId.eq(user_id.as_i64()))
        .filter(automation_occurrence::Column::Status.eq("queued"))
        .exec(connection)
        .await?;
    Ok(())
}

impl TryFrom<automation_entity::Model> for Automation {
    type Error = AutomationError;

    fn try_from(row: automation_entity::Model) -> Result<Self, Self::Error> {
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

#[derive(FromQueryResult)]
struct TodayDeliveryOccurrenceRow {
    occurrence_id: String,
    user_id: i64,
    delivery_transport: String,
    delivery_address: String,
}

impl TryFrom<TodayDeliveryOccurrenceRow> for TodayDeliveryOccurrence {
    type Error = AutomationError;

    fn try_from(row: TodayDeliveryOccurrenceRow) -> Result<Self, Self::Error> {
        Ok(Self {
            occurrence_id: row.occurrence_id,
            user_id: UserId::from_i64(row.user_id),
            delivery_target: DeliveryTarget::new(
                Transport::new(row.delivery_transport)?,
                ExternalId::new(row.delivery_address)?,
            ),
        })
    }
}

struct NewReceipt<'a> {
    key_hash: &'a str,
    payload_hash: &'a str,
    action: &'a str,
    automation_id: &'a str,
    resulting_revision: u64,
    now: DateTime<Utc>,
}

async fn replay_receipt<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    key_hash: &str,
    payload_hash: &str,
    action: &str,
) -> Result<Option<AutomationMutationOutcome>, AutomationError> {
    let receipt =
        automation_mutation_receipt::Entity::find_by_id((user_id.as_i64(), key_hash.to_owned()))
            .one(connection)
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

async fn insert_receipt<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    receipt: NewReceipt<'_>,
) -> Result<(), AutomationError> {
    automation_mutation_receipt::Entity::insert(automation_mutation_receipt::ActiveModel {
        user_id: Set(user_id.as_i64()),
        idempotency_key_sha256: Set(receipt.key_hash.to_owned()),
        payload_sha256: Set(receipt.payload_hash.to_owned()),
        action: Set(receipt.action.to_owned()),
        automation_id: Set(receipt.automation_id.to_owned()),
        resulting_revision: Set(revision_i64(receipt.resulting_revision)?),
        handled_at_unix: Set(receipt.now.timestamp()),
    })
    .exec_without_returning(connection)
    .await?;
    Ok(())
}

async fn fetch_automation<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    id: &str,
) -> Result<Option<Automation>, AutomationError> {
    automation_entity::Entity::find_by_id(id)
        .filter(automation_entity::Column::UserId.eq(user_id.as_i64()))
        .one(connection)
        .await?
        .map(Automation::try_from)
        .transpose()
}

async fn editable_agent_routine<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    id: &str,
) -> Result<Automation, AutomationError> {
    let routine_exists = agent_routine::Entity::find_by_id(id)
        .filter(agent_routine::Column::UserId.eq(user_id.as_i64()))
        .one(connection)
        .await?
        .is_some();
    if !routine_exists {
        return Err(AutomationError::NotFound);
    }
    let automation = fetch_automation(connection, user_id, id)
        .await?
        .ok_or(AutomationError::NotFound)?;
    if automation.status == AutomationStatus::Cancelled {
        return Err(AutomationError::NotFound);
    }
    Ok(automation)
}

async fn fetch_latest_agent_run<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    automation_id: &str,
) -> Result<Option<AgentRunSummary>, AutomationError> {
    agent_run::Entity::find()
        .filter(agent_run::Column::UserId.eq(user_id.as_i64()))
        .filter(agent_run::Column::AutomationId.eq(automation_id))
        .order_by_desc(agent_run::Column::ScheduledForUnix)
        .order_by_desc(agent_run::Column::CreatedAtUnix)
        .one(connection)
        .await?
        .map(|run| {
            Ok(AgentRunSummary {
                status: run.status,
                scheduled_for: timestamp(run.scheduled_for_unix)?,
                attempt_count: run
                    .attempt_count
                    .try_into()
                    .map_err(|_| AutomationError::InvalidStoredValue("agent run attempt"))?,
                failure_kind: run.failure_kind,
                model_request_count: run.model_request_count.try_into().map_err(|_| {
                    AutomationError::InvalidStoredValue("agent run model request count")
                })?,
                tool_call_count: run.tool_call_count.try_into().map_err(|_| {
                    AutomationError::InvalidStoredValue("agent run tool call count")
                })?,
            })
        })
        .transpose()
}

async fn agent_run_activity<C: ConnectionTrait>(
    connection: &C,
    run: agent_run::Model,
) -> Result<AgentRunActivity, AutomationError> {
    let proposal_count = agent_action_proposal::Entity::find()
        .filter(agent_action_proposal::Column::UserId.eq(run.user_id))
        .filter(agent_action_proposal::Column::AgentRunId.eq(&run.id))
        .count(connection)
        .await?
        .try_into()
        .map_err(|_| AutomationError::InvalidStoredValue("agent run proposal count"))?;
    let delivery_status = delivery_outbox::Entity::find()
        .select_only()
        .column(delivery_outbox::Column::Status)
        .filter(delivery_outbox::Column::UserId.eq(run.user_id))
        .filter(delivery_outbox::Column::AutomationOccurrenceId.eq(&run.automation_occurrence_id))
        .order_by_desc(delivery_outbox::Column::CreatedAtUnix)
        .into_tuple::<String>()
        .one(connection)
        .await?;
    Ok(AgentRunActivity {
        id: run.id,
        automation_id: run.automation_id,
        trigger: run
            .trigger_kind
            .parse()
            .map_err(|_| AutomationError::InvalidStoredValue("agent run trigger"))?,
        status: run.status,
        scheduled_for: timestamp(run.scheduled_for_unix)?,
        created_at: timestamp(run.created_at_unix)?,
        terminal_at: run.terminal_at_unix.map(timestamp).transpose()?,
        attempt_count: run
            .attempt_count
            .try_into()
            .map_err(|_| AutomationError::InvalidStoredValue("agent run attempt"))?,
        next_retry_at: run.next_retry_at_unix.map(timestamp).transpose()?,
        failure_kind: run.failure_kind,
        model_request_count: run
            .model_request_count
            .try_into()
            .map_err(|_| AutomationError::InvalidStoredValue("agent run model request count"))?,
        tool_call_count: run
            .tool_call_count
            .try_into()
            .map_err(|_| AutomationError::InvalidStoredValue("agent run tool call count"))?,
        proposal_count,
        delivery_status,
    })
}

async fn require_active_user<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<(), AutomationError> {
    let active = user::Entity::find_by_id(user_id.as_i64())
        .filter(user::Column::Status.eq("active"))
        .one(connection)
        .await?;
    if active.is_none() {
        Err(AutomationError::Forbidden)
    } else {
        Ok(())
    }
}

async fn require_owned_target<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    target: &DeliveryTarget,
) -> Result<(), AutomationError> {
    let owned = user_identity::Entity::find()
        .filter(user_identity::Column::UserId.eq(user_id.as_i64()))
        .filter(user_identity::Column::Transport.eq(target.transport.as_str()))
        .filter(user_identity::Column::ExternalId.eq(target.address.as_str()))
        .one(connection)
        .await?;
    if owned.is_none() {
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

fn max_updated_at(now_unix: i64) -> Expr {
    Func::cust(sea_orm::sea_query::Alias::new("MAX"))
        .arg(Expr::col(automation_entity::Column::UpdatedAtUnix))
        .arg(now_unix)
        .into()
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
    hasher.field(
        request
            .agent_model_alias
            .as_ref()
            .map(|_| request.agent_action_scope.unwrap_or_default().as_str())
            .unwrap_or("none")
            .as_bytes(),
    );
    hasher.field(
        request
            .agent_model_alias
            .as_ref()
            .map(|_| request.agent_action_policy.unwrap_or_default().as_str())
            .unwrap_or("none")
            .as_bytes(),
    );
    hasher.field(&[request.recurrence.weekdays_mask]);
    hasher.field(
        request
            .agent_model_alias
            .as_deref()
            .unwrap_or("fixed")
            .as_bytes(),
    );
    hasher.finish()
}

fn agent_routine_ids() -> SelectStatement {
    Query::select()
        .column(agent_routine::Column::AutomationId)
        .from(agent_routine::Entity)
        .to_owned()
}

fn today_delivery_ids() -> SelectStatement {
    Query::select()
        .column(today_delivery::Column::AutomationId)
        .from(today_delivery::Entity)
        .to_owned()
}

fn active_agent_run_routine_ids() -> SelectStatement {
    Query::select()
        .column(agent_run::Column::AutomationId)
        .from(agent_run::Entity)
        .and_where(Expr::col(agent_run::Column::Status).is_in(["pending", "running", "queued"]))
        .to_owned()
}

#[derive(FromQueryResult, serde::Serialize)]
struct RoutineTodoSnapshot {
    id: String,
    revision: i64,
    title: String,
    priority: String,
    due_at_unix: Option<i64>,
}

async fn insert_agent_run<C: ConnectionTrait>(
    connection: &C,
    routine: &agent_routine::Model,
    automation: &Automation,
    occurrence_id: &str,
    trigger: AgentRunTrigger,
    scheduled_for: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<(), AutomationError> {
    let context_json = routine_context_json(connection, automation.user_id).await?;
    let skill_instructions = match (&routine.skill_name, routine.skill_revision) {
        (Some(name), Some(revision)) => {
            pinned_skill_instructions(connection, automation.user_id, name, revision).await?
        }
        _ => None,
    };
    agent_run::Entity::insert(agent_run::ActiveModel {
        id: Set(Uuid::new_v4().to_string()),
        user_id: Set(automation.user_id.as_i64()),
        automation_id: Set(automation.id.to_string()),
        automation_occurrence_id: Set(occurrence_id.to_owned()),
        model_alias: Set(routine.model_alias.clone()),
        action_policy: Set(routine.action_policy.clone()),
        action_scope: Set(routine.action_scope.clone()),
        trigger_kind: Set(trigger.as_str().to_owned()),
        goal_snapshot: Set(automation.content.clone()),
        context_json: Set(context_json),
        scheduled_for_unix: Set(scheduled_for.timestamp()),
        timezone: Set(automation.timezone.name().to_owned()),
        status: Set("pending".to_owned()),
        attempt_count: Set(0),
        next_retry_at_unix: Set(Some(now.timestamp())),
        claim_token: Set(None),
        claimed_at_unix: Set(None),
        requested_model_id: Set(None),
        failure_kind: Set(None),
        created_at_unix: Set(now.timestamp()),
        queued_at_unix: Set(None),
        terminal_at_unix: Set(None),
        model_request_count: Set(0),
        tool_call_count: Set(0),
        skill_name: Set(routine.skill_name.clone()),
        skill_revision: Set(routine.skill_revision),
        skill_instructions: Set(skill_instructions),
    })
    .exec_without_returning(connection)
    .await?;
    Ok(())
}

fn skill_pin(
    name: Option<String>,
    revision: Option<i64>,
) -> Result<Option<SkillPin>, AutomationError> {
    match (name, revision) {
        (Some(name), Some(revision)) => Ok(Some(SkillPin {
            name,
            revision: u64::try_from(revision)
                .map_err(|_| AutomationError::InvalidStoredValue("routine skill revision"))?,
        })),
        (None, None) => Ok(None),
        _ => Err(AutomationError::InvalidStoredValue("routine skill pin")),
    }
}

/// The pinned revision's instructions, or `None` if that revision no longer exists.
async fn pinned_skill_instructions<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    name: &str,
    revision: i64,
) -> Result<Option<String>, AutomationError> {
    #[derive(FromQueryResult)]
    struct Instructions {
        instructions: String,
    }
    Ok(
        Instructions::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
        SELECT r.instructions FROM skills s
        JOIN skill_revisions r ON r.skill_id = s.id AND r.user_id = s.user_id
        WHERE s.user_id = ? AND s.name = ? AND r.revision = ?
        "#,
            [user_id.as_i64().into(), name.into(), revision.into()],
        ))
        .one(connection)
        .await?
        .map(|row| row.instructions),
    )
}

async fn routine_context_json<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
) -> Result<String, AutomationError> {
    let rows = RoutineTodoSnapshot::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"
        SELECT id, revision, title, priority, due_at_unix
        FROM todos
        WHERE user_id = ? AND status = 'open'
        ORDER BY due_at_unix IS NULL, due_at_unix, created_at_unix, id
        LIMIT 20
        "#,
        [user_id.as_i64().into()],
    ))
    .all(connection)
    .await?;
    serde_json::to_string(&rows)
        .map_err(|_| AutomationError::InvalidStoredValue("agent routine context"))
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
    use chrono::{NaiveTime, TimeDelta, TimeZone, Timelike, Utc};
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

    use crate::{
        automation::AgentActionDraft,
        delivery::{DeliveryFailureKind, store::DeliveryStore},
        identity::{IdentityStore, UserId},
        storage::connect_with_options,
        todo::{CreateTodoRequest, store::TodoStore},
        transport::{test_delivery_target, test_principal},
    };

    use super::{
        AgentActionCompletion, AgentActionDecisionRequest, AgentRunResult, AgentRunTrigger,
        AutomationError, AutomationListFilter, AutomationMutationOutcome, AutomationStatus,
        AutomationStore, CreateAutomationRequest, MAX_AGENT_RUN_LIST_LIMIT, RecurrenceKind,
        RecurrenceRule, ResumeResolution, RoutineActionPolicy,
    };

    #[tokio::test]
    async fn today_delivery_is_singleton_hidden_and_materialized_once() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let other = add_user(&pool, "other", now()).await;
        let store = AutomationStore::new(pool.clone());
        let recurrence = RecurrenceRule::daily(NaiveTime::from_hms_opt(13, 0, 0).unwrap());

        let created = store
            .set_today_delivery(
                owner,
                &test_delivery_target("owner"),
                chrono_tz::UTC,
                recurrence,
                now(),
            )
            .await
            .unwrap();
        assert_eq!(created.status, AutomationStatus::Active);
        assert_eq!(
            store.today_delivery(owner).await.unwrap(),
            Some(created.clone())
        );
        assert!(store.today_delivery(other).await.unwrap().is_none());
        assert!(
            store
                .list(owner, AutomationListFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store.show(owner, created.id).await,
            Err(AutomationError::NotFound)
        ));

        let due = now() + TimeDelta::hours(1);
        assert!(store.queue_due(due).await.unwrap());
        let occurrence = store
            .pending_today_delivery()
            .await
            .unwrap()
            .expect("today occurrence should await materialization");
        assert_eq!(occurrence.user_id, owner);
        assert!(
            store
                .queue_today_delivery(&occurrence, "Today — bounded briefing", due)
                .await
                .unwrap()
        );
        assert!(store.pending_today_delivery().await.unwrap().is_none());
        assert!(
            !store
                .queue_today_delivery(&occurrence, "duplicate", due)
                .await
                .unwrap()
        );

        let outbox: (String, String) = sqlx::query_as(
            "SELECT source_kind, text_content FROM delivery_outbox WHERE user_id = ?",
        )
        .bind(owner.as_i64())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            outbox,
            (
                "automation_occurrence".to_owned(),
                "Today — bounded briefing".to_owned()
            )
        );
    }

    #[tokio::test]
    async fn list_orders_next_runs_before_paused_and_filters_cancelled() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool);
        let late = applied(
            store
                .create(owner, &daily_request("owner", 18, 0), "late", now())
                .await
                .unwrap(),
        );
        let early = applied(
            store
                .create(owner, &daily_request("owner", 13, 0), "early", now())
                .await
                .unwrap(),
        );
        let paused = applied(
            store
                .create(owner, &daily_request("owner", 16, 0), "paused", now())
                .await
                .unwrap(),
        );
        let cancelled = applied(
            store
                .create(owner, &daily_request("owner", 15, 0), "cancelled", now())
                .await
                .unwrap(),
        );
        store
            .pause(owner, paused.id, None, "pause", now())
            .await
            .unwrap();
        store
            .cancel(owner, cancelled.id, None, "cancel", now())
            .await
            .unwrap();

        let listed = store
            .list(owner, AutomationListFilter::Active, 10)
            .await
            .unwrap();
        assert_eq!(
            listed.iter().map(|item| item.id).collect::<Vec<_>>(),
            [early.id, late.id, paused.id]
        );
        assert_eq!(
            store
                .list(owner, AutomationListFilter::All, 2)
                .await
                .unwrap()
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            [early.id, late.id]
        );
        assert_eq!(
            store
                .list(owner, AutomationListFilter::All, 10)
                .await
                .unwrap()
                .len(),
            4
        );
    }

    #[tokio::test]
    async fn create_is_idempotent_owner_scoped_and_revision_aware() {
        let (_directory, pool, owner) = test_database_at(now()).await;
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
    async fn routine_creation_persists_and_hashes_explicit_action_controls() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool);
        let mut request = daily_request("owner", 13, 0);
        request.agent_model_alias = Some("companion".to_owned());
        request.agent_action_policy = Some(RoutineActionPolicy::ReadOnly);
        request.agent_action_scope = Some("todos".parse().unwrap());

        let created = applied(
            store
                .create(owner, &request, "routine-with-policy", now())
                .await
                .unwrap(),
        );
        let shown = store.show_agent_routine(owner, created.id).await.unwrap();
        assert_eq!(shown.action_policy, RoutineActionPolicy::ReadOnly);
        assert_eq!(shown.action_scope.as_str(), "todos");
        assert!(matches!(
            store
                .create(owner, &request, "routine-with-policy", now())
                .await
                .unwrap(),
            AutomationMutationOutcome::Replayed(_)
        ));

        let mut changed = request.clone();
        changed.agent_action_policy = Some(RoutineActionPolicy::Destructive);
        assert_eq!(
            store
                .create(owner, &changed, "routine-with-policy", now())
                .await
                .unwrap(),
            AutomationMutationOutcome::IdempotencyConflict
        );

        let mut changed_scope = request.clone();
        changed_scope.agent_action_scope = Some("reminders".parse().unwrap());
        assert_eq!(
            store
                .create(owner, &changed_scope, "routine-with-policy", now())
                .await
                .unwrap(),
            AutomationMutationOutcome::IdempotencyConflict
        );

        let mut invalid = daily_request("owner", 14, 0);
        invalid.agent_action_policy = Some(RoutineActionPolicy::ReadOnly);
        invalid.agent_action_scope = Some("todos".parse().unwrap());
        assert!(matches!(
            store.create(owner, &invalid, "invalid-policy", now()).await,
            Err(AutomationError::InvalidStoredValue(
                "automation action controls"
            ))
        ));
    }

    #[tokio::test]
    async fn coalesces_downtime_into_one_deliverable_occurrence() {
        let (_directory, pool, owner) = test_database_at(now()).await;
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
        let (_directory, pool, owner) = test_database_at(start).await;
        let store = AutomationStore::new(pool);
        let request = CreateAutomationRequest {
            content: "DST notification".to_owned(),
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::America::New_York,
            recurrence: RecurrenceRule::daily(NaiveTime::from_hms_opt(1, 30, 0).unwrap()),
            agent_model_alias: None,
            agent_action_policy: None,
            agent_action_scope: None,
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
        let (_directory, pool, owner) = test_database_at(now()).await;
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
        let (_directory, pool, owner) = test_database_at(now()).await;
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
        let (_directory, pool, owner) = test_database_at(now()).await;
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
        let (_directory, pool, admin) = test_database_at(now()).await;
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
        let (_directory, pool, owner) = test_database_at(now()).await;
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

    #[tokio::test]
    async fn agent_routines_are_owner_scoped_claim_once_and_reconcile_delivery() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let other = add_user(&pool, "other-routine", now()).await;
        let store = AutomationStore::new(pool.clone());
        let mut request = daily_request("owner", 13, 0);
        request.content = "Review my open work and suggest priorities".to_owned();
        request.agent_model_alias = Some("companion".to_owned());
        let routine = applied(
            store
                .create(owner, &request, "routine-create", now())
                .await
                .unwrap(),
        );

        assert!(
            store
                .list(owner, AutomationListFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .list_agent_routines(owner, AutomationListFilter::All, 10)
                .await
                .unwrap()[0]
                .automation
                .id,
            routine.id
        );
        assert!(matches!(
            store.show_agent_routine(other, routine.id).await,
            Err(AutomationError::NotFound)
        ));

        let due = now() + TimeDelta::hours(1);
        assert!(store.queue_due(due).await.unwrap());
        assert!(!store.queue_due(due).await.unwrap());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agent_runs")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM delivery_outbox")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );

        let claim = store
            .claim_next_agent_run(due, due - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.user_id, owner);
        assert_eq!(claim.attempt, 1);
        assert_eq!(claim.action_policy, RoutineActionPolicy::InternalWrite);
        assert!(
            store
                .claim_next_agent_run(due, due - TimeDelta::minutes(10))
                .await
                .unwrap()
                .is_none()
        );
        store
            .queue_agent_run_result(
                &claim,
                AgentRunResult {
                    message: "Start with the urgent report.",
                    requested_model_id: "model-id",
                    model_request_count: 1,
                    tool_call_count: 0,
                    action_proposals: &[],
                    now: due,
                },
            )
            .await
            .unwrap();

        let delivery = DeliveryStore::new(pool.clone());
        let delivery_claim = delivery
            .claim_next(due, due - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        delivery
            .mark_sent(&delivery_claim, due + TimeDelta::seconds(1))
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM agent_runs")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "delivered"
        );
        let shown = store.show_agent_routine(owner, routine.id).await.unwrap();
        let latest_run = shown.latest_run.unwrap();
        assert_eq!(latest_run.status, "delivered");
        assert_eq!(latest_run.model_request_count, 1);
        assert_eq!(latest_run.tool_call_count, 0);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM agent_run_events")
                .fetch_one(&pool)
                .await
                .unwrap(),
            4
        );
    }

    #[tokio::test]
    async fn agent_routine_edits_are_owner_scoped_and_snapshotted_per_run() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let other = add_user(&pool, "other-policy", now()).await;
        let store = AutomationStore::new(pool.clone());
        let mut request = daily_request("owner", 13, 0);
        request.agent_model_alias = Some("companion".to_owned());
        let routine = applied(
            store
                .create(owner, &request, "routine-policy-create", now())
                .await
                .unwrap(),
        );

        let updated = store
            .set_agent_routine_action_policy(
                owner,
                routine.id,
                RoutineActionPolicy::ExternalWrite,
                now(),
            )
            .await
            .unwrap();
        assert_eq!(updated.action_policy, RoutineActionPolicy::ExternalWrite);
        assert_eq!(updated.automation.revision, 2);
        assert!(matches!(
            store
                .set_agent_routine_action_policy(
                    other,
                    routine.id,
                    RoutineActionPolicy::Destructive,
                    now(),
                )
                .await,
            Err(AutomationError::NotFound)
        ));
        assert!(matches!(
            store
                .set_agent_routine_action_scope(other, routine.id, "todos".parse().unwrap(), now(),)
                .await,
            Err(AutomationError::NotFound)
        ));
        assert!(matches!(
            store
                .set_agent_routine_goal(other, routine.id, "Unowned edit", now())
                .await,
            Err(AutomationError::NotFound)
        ));

        TodoStore::new(pool)
            .create(
                owner,
                &CreateTodoRequest::new("Finish quarterly report"),
                "routine-policy-todo",
                now(),
            )
            .await
            .unwrap();
        store
            .set_agent_routine_action_scope(owner, routine.id, "todos".parse().unwrap(), now())
            .await
            .unwrap();
        store
            .set_agent_routine_goal(owner, routine.id, "Queued goal", now())
            .await
            .unwrap();
        store
            .set_agent_routine_model(owner, routine.id, "queued-model", now())
            .await
            .unwrap();
        store
            .set_agent_routine_schedule(
                owner,
                routine.id,
                RecurrenceRule::weekly(NaiveTime::from_hms_opt(13, 0, 0).unwrap(), 1 << 3).unwrap(),
                now(),
            )
            .await
            .unwrap();

        let due = now() + TimeDelta::hours(1);
        assert!(store.queue_due(due).await.unwrap());
        let current = store
            .set_agent_routine_action_policy(
                owner,
                routine.id,
                RoutineActionPolicy::Destructive,
                due,
            )
            .await
            .unwrap();
        assert_eq!(current.action_policy, RoutineActionPolicy::Destructive);
        let current = store
            .set_agent_routine_action_scope(owner, routine.id, "reminders".parse().unwrap(), due)
            .await
            .unwrap();
        assert_eq!(current.action_scope.as_str(), "reminders");
        store
            .set_agent_routine_goal(owner, routine.id, "Future goal", due)
            .await
            .unwrap();
        store
            .set_agent_routine_model(owner, routine.id, "future-model", due)
            .await
            .unwrap();
        let current = store
            .set_agent_routine_schedule(
                owner,
                routine.id,
                RecurrenceRule::daily(NaiveTime::from_hms_opt(15, 0, 0).unwrap()),
                due,
            )
            .await
            .unwrap();
        assert_eq!(current.automation.content, "Future goal");
        assert_eq!(current.model_alias, "future-model");
        assert_eq!(current.automation.recurrence.kind, RecurrenceKind::Daily);
        let claim = store
            .claim_next_agent_run(due, due - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.action_policy, RoutineActionPolicy::ExternalWrite);
        assert_eq!(claim.action_scope.as_str(), "todos");
        assert_eq!(claim.goal, "Queued goal");
        assert_eq!(claim.model_alias, "queued-model");
        assert_eq!(claim.scheduled_for, due);
        let context: serde_json::Value = serde_json::from_str(&claim.context_json).unwrap();
        assert_eq!(context[0]["revision"], 1);
    }

    #[tokio::test]
    async fn schedule_edits_preserve_paused_state_and_cancelled_routines_are_immutable() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool);
        let mut request = daily_request("owner", 13, 0);
        request.agent_model_alias = Some("companion".to_owned());
        let routine = applied(
            store
                .create(owner, &request, "editable-routine", now())
                .await
                .unwrap(),
        );
        applied(
            store
                .pause(owner, routine.id, None, "pause-editable", now())
                .await
                .unwrap(),
        );

        let edited = store
            .set_agent_routine_schedule(
                owner,
                routine.id,
                RecurrenceRule::daily(NaiveTime::from_hms_opt(16, 0, 0).unwrap()),
                now(),
            )
            .await
            .unwrap();
        assert_eq!(edited.automation.status, AutomationStatus::Paused);
        assert!(edited.automation.next_run_at.is_none());

        let resumed = applied(
            store
                .resume(owner, routine.id, None, None, "resume-edited", now())
                .await
                .unwrap(),
        );
        assert_eq!(resumed.recurrence.local_time.hour(), 16);
        assert_eq!(resumed.next_run_at, Some(now() + TimeDelta::hours(4)));
        applied(
            store
                .cancel(owner, routine.id, None, "cancel-edited", now())
                .await
                .unwrap(),
        );

        assert!(matches!(
            store
                .set_agent_routine_goal(owner, routine.id, "Too late", now())
                .await,
            Err(AutomationError::NotFound)
        ));
        assert!(matches!(
            store
                .set_agent_routine_model(owner, routine.id, "other", now())
                .await,
            Err(AutomationError::NotFound)
        ));
        assert!(matches!(
            store
                .set_agent_routine_schedule(
                    owner,
                    routine.id,
                    RecurrenceRule::daily(NaiveTime::from_hms_opt(17, 0, 0).unwrap()),
                    now(),
                )
                .await,
            Err(AutomationError::NotFound)
        ));
    }

    #[tokio::test]
    async fn runs_copy_the_pinned_skill_revision_not_the_current_one() {
        use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
        let (_directory, pool, owner) = test_database_at(now()).await;
        let skills = crate::skill::store::SkillStore::new(pool.clone());
        for (expected, instructions) in [(0, "Compare rent."), (1, "Compare rent and fees.")] {
            let draft = crate::skill::SkillDraft::new(
                "compare-listing",
                expected,
                "Compare a rental listing",
                instructions,
            )
            .unwrap();
            skills
                .save(owner, &draft, &format!("skill-{expected}"), now())
                .await
                .unwrap();
        }
        let store = AutomationStore::new(pool.clone());
        let mut request = daily_request("owner", 13, 0);
        request.agent_model_alias = Some("companion".to_owned());
        request.agent_action_policy = Some(RoutineActionPolicy::ReadOnly);
        request.agent_action_scope = Some("todos".parse().unwrap());
        let routine = applied(
            store
                .create(owner, &request, "skill-routine", now())
                .await
                .unwrap(),
        );
        let pin = crate::automation::SkillPin {
            name: "compare-listing".to_owned(),
            revision: 1,
        };
        let pinned = store
            .set_agent_routine_skill(owner, routine.id, Some(&pin), now())
            .await
            .unwrap();
        assert_eq!(pinned.skill, Some(pin));
        assert_eq!(pinned.automation.revision, routine.revision + 1);

        store
            .run_agent_routine_now(owner, routine.id, now() + TimeDelta::minutes(5))
            .await
            .unwrap();
        let run = crate::entity::agent_run::Entity::find()
            .filter(crate::entity::agent_run::Column::AutomationId.eq(routine.id.to_string()))
            .one(&store.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (run.skill_name.as_deref(), run.skill_revision),
            (Some("compare-listing"), Some(1))
        );
        assert_eq!(run.skill_instructions.as_deref(), Some("Compare rent."));

        skills.delete(owner, "compare-listing").await.unwrap();
        assert_eq!(
            super::pinned_skill_instructions(&store.db, owner, "compare-listing", 1)
                .await
                .unwrap(),
            None
        );
        let cleared = store
            .set_agent_routine_skill(owner, routine.id, None, now())
            .await
            .unwrap();
        assert_eq!(cleared.skill, None);
    }

    #[tokio::test]
    async fn manual_routine_runs_are_bounded_owner_scoped_and_schedule_neutral() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let other = add_user(&pool, "other-manual-run", now()).await;
        let store = AutomationStore::new(pool);
        let mut request = daily_request("owner", 13, 0);
        request.content = "Review the current plan".to_owned();
        request.agent_model_alias = Some("companion".to_owned());
        request.agent_action_policy = Some(RoutineActionPolicy::ReadOnly);
        request.agent_action_scope = Some("todos".parse().unwrap());
        let routine = applied(
            store
                .create(owner, &request, "manual-run-routine", now())
                .await
                .unwrap(),
        );
        let paused = applied(
            store
                .pause(owner, routine.id, None, "pause-manual-run", now())
                .await
                .unwrap(),
        );
        let run_at = now() + TimeDelta::minutes(5);

        assert!(matches!(
            store.run_agent_routine_now(other, routine.id, run_at).await,
            Err(AutomationError::NotFound)
        ));
        let queued = store
            .run_agent_routine_now(owner, routine.id, run_at)
            .await
            .unwrap();
        assert_eq!(queued.automation.status, AutomationStatus::Paused);
        assert_eq!(queued.automation.revision, paused.revision);
        assert!(queued.automation.next_run_at.is_none());
        assert_eq!(queued.latest_run.as_ref().unwrap().status, "pending");
        let activities = store
            .list_agent_runs(owner, Some(routine.id), 10)
            .await
            .unwrap();
        assert_eq!(activities.len(), 1);
        assert_eq!(activities[0].trigger, AgentRunTrigger::Manual);
        assert_eq!(activities[0].status, "pending");
        assert_eq!(activities[0].proposal_count, 0);
        assert!(activities[0].delivery_status.is_none());
        assert!(
            store
                .list_agent_runs(other, None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store.show_agent_run(other, &activities[0].id).await,
            Err(AutomationError::NotFound)
        ));
        assert!(matches!(
            store.list_agent_runs(owner, None, 0).await,
            Err(AutomationError::InvalidListLimit)
        ));
        assert!(matches!(
            store
                .list_agent_runs(owner, None, MAX_AGENT_RUN_LIST_LIMIT + 1)
                .await,
            Err(AutomationError::InvalidListLimit)
        ));
        assert!(matches!(
            store
                .run_agent_routine_now(owner, routine.id, run_at + TimeDelta::seconds(1))
                .await,
            Err(AutomationError::AgentRunUnavailable)
        ));

        let claim = store
            .claim_next_agent_run(run_at, run_at - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.user_id, owner);
        assert_eq!(claim.automation_id, routine.id.to_string());
        assert_eq!(claim.model_alias, "companion");
        assert_eq!(claim.action_policy, RoutineActionPolicy::ReadOnly);
        assert_eq!(claim.action_scope.as_str(), "todos");
        assert_eq!(claim.goal, "Review the current plan");
        assert_eq!(claim.scheduled_for, run_at);
        let detail = store.show_agent_run(owner, &claim.run_id).await.unwrap();
        assert_eq!(detail.run.trigger, AgentRunTrigger::Manual);
        assert_eq!(detail.run.status, "running");
        assert!(detail.actions.is_empty());
    }

    #[tokio::test]
    async fn agent_run_restart_recovery_is_bounded_and_rejects_stale_claims() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool.clone());
        let mut request = daily_request("owner", 13, 0);
        request.agent_model_alias = Some("companion".to_owned());
        store
            .create(owner, &request, "routine-create", now())
            .await
            .unwrap();
        let due = now() + TimeDelta::hours(1);
        store.queue_due(due).await.unwrap();
        let first = store
            .claim_next_agent_run(due, due - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        let recovered_at = due + TimeDelta::minutes(11);
        let second = store
            .claim_next_agent_run(recovered_at, due + TimeDelta::minutes(1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.attempt, 2);
        assert!(
            store
                .queue_agent_run_result(
                    &first,
                    AgentRunResult {
                        message: "stale",
                        requested_model_id: "model-id",
                        model_request_count: 1,
                        tool_call_count: 0,
                        action_proposals: &[],
                        now: recovered_at,
                    },
                )
                .await
                .is_err()
        );
        store
            .fail_agent_run_claim(&second, "invalid_output", None, recovered_at)
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT status FROM agent_runs")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "failed"
        );
    }

    #[tokio::test]
    async fn agent_routine_limit_is_owner_scoped() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let store = AutomationStore::new(pool);
        for index in 0..super::MAX_ACTIVE_AGENT_ROUTINES {
            let mut request = daily_request("owner", 13, u32::try_from(index).unwrap());
            request.agent_model_alias = Some("companion".to_owned());
            store
                .create(owner, &request, &format!("routine-{index}"), now())
                .await
                .unwrap();
        }
        let mut request = daily_request("owner", 14, 0);
        request.agent_model_alias = Some("companion".to_owned());
        assert!(matches!(
            store.create(owner, &request, "one-too-many", now()).await,
            Err(AutomationError::AgentRoutineLimit)
        ));
    }

    #[tokio::test]
    async fn agent_actions_require_owned_decisions_and_recover_unknown_outcomes() {
        let (_directory, pool, owner) = test_database_at(now()).await;
        let other = add_user(&pool, "other-actions", now()).await;
        let store = AutomationStore::new(pool.clone());
        let mut request = daily_request("owner", 13, 0);
        request.agent_model_alias = Some("companion".to_owned());
        let routine = applied(
            store
                .create(owner, &request, "routine-create", now())
                .await
                .unwrap(),
        );
        let due = now() + TimeDelta::hours(1);
        store.queue_due(due).await.unwrap();
        let run = store
            .claim_next_agent_run(due, due - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        let proposals = [0, 1].map(|ordinal| AgentActionDraft {
            id: uuid::Uuid::new_v4().to_string(),
            ordinal,
            provider_tool_call_id: format!("call-{ordinal}"),
            tool_name: "create_todo".to_owned(),
            tool_version: 1,
            risk: "internal_write".to_owned(),
            arguments_json: "{}".to_owned(),
            arguments_sha256: "a".repeat(64),
            approval_summary: format!("Create todo {ordinal}"),
            idempotency_key: format!("run:{}:action:{ordinal}", run.run_id),
        });
        store
            .queue_agent_run_result(
                &run,
                AgentRunResult {
                    message: "Two actions proposed.",
                    requested_model_id: "model-id",
                    model_request_count: 2,
                    tool_call_count: 2,
                    action_proposals: &proposals,
                    now: due,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            store
                .list_agent_actions(owner, true, 10, due)
                .await
                .unwrap()
                .len(),
            2
        );
        assert!(
            store
                .list_agent_actions(other, true, 10, due)
                .await
                .unwrap()
                .is_empty()
        );
        let detail = store.show_agent_run(owner, &run.run_id).await.unwrap();
        assert_eq!(detail.run.trigger, AgentRunTrigger::Scheduled);
        assert_eq!(detail.run.status, "queued");
        assert_eq!(detail.run.model_request_count, 2);
        assert_eq!(detail.run.tool_call_count, 2);
        assert_eq!(detail.run.proposal_count, 2);
        assert_eq!(detail.run.delivery_status.as_deref(), Some("pending"));
        assert_eq!(detail.actions.len(), 2);
        assert_eq!(detail.actions[0].id, proposals[0].id);
        assert_eq!(detail.actions[0].tool_name, "create_todo");
        assert_eq!(detail.actions[0].status, "pending_decision");
        let dashboard = store.agent_routine_dashboard(owner, due).await.unwrap();
        assert_eq!(dashboard.len(), 1);
        assert_eq!(dashboard[0].routine_id, routine.id.to_string());
        assert_eq!(dashboard[0].health.as_str(), "active_run");
        assert_eq!(
            dashboard[0].latest_run_id.as_deref(),
            Some(run.run_id.as_str())
        );
        assert_eq!(dashboard[0].recent_run_count, 1);
        assert_eq!(dashboard[0].recent_delivered_count, 0);
        assert_eq!(dashboard[0].recent_failed_count, 0);
        assert_eq!(dashboard[0].pending_action_count, 2);
        assert_eq!(
            store
                .agent_routine_dashboard(owner, due + TimeDelta::hours(25))
                .await
                .unwrap()[0]
                .pending_action_count,
            0
        );
        assert!(
            store
                .agent_routine_dashboard(other, due)
                .await
                .unwrap()
                .is_empty()
        );
        let delivery_preview = DeliveryStore::new(pool.clone());
        let preview_claim = delivery_preview
            .claim_next(due, due - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        let mut pending_action_ids = preview_claim
            .pending_action_ids
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        pending_action_ids.sort();
        let mut proposal_ids = proposals
            .iter()
            .map(|proposal| proposal.id.clone())
            .collect::<Vec<_>>();
        proposal_ids.sort();
        assert_eq!(pending_action_ids, proposal_ids);
        delivery_preview
            .interrupt(&preview_claim, due)
            .await
            .unwrap();
        let identity_id: String = sqlx::query_scalar(
            "SELECT id FROM user_identities WHERE user_id = ? AND transport = 'test' LIMIT 1",
        )
        .bind(owner.as_i64())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(matches!(
            store
                .decide_agent_action(AgentActionDecisionRequest {
                    user_id: other,
                    id: &proposals[0].id,
                    approve: true,
                    identity_id: &identity_id,
                    decision_transport: "test",
                    decision_method: "command",
                    now: due,
                },)
                .await,
            Err(AutomationError::AgentActionUnavailable)
        ));
        let first_decision = store.decide_agent_action(AgentActionDecisionRequest {
            user_id: owner,
            id: &proposals[0].id,
            approve: true,
            identity_id: &identity_id,
            decision_transport: "test",
            decision_method: "command",
            now: due,
        });
        let competing_store = store.clone();
        let competing_decision = competing_store.decide_agent_action(AgentActionDecisionRequest {
            user_id: owner,
            id: &proposals[0].id,
            approve: true,
            identity_id: &identity_id,
            decision_transport: "test",
            decision_method: "command",
            now: due,
        });
        let (first_result, competing_result) = tokio::join!(first_decision, competing_decision);
        assert!(matches!(
            (first_result, competing_result),
            (Ok(()), Err(AutomationError::AgentActionUnavailable))
                | (Err(AutomationError::AgentActionUnavailable), Ok(()))
        ));
        store
            .decide_agent_action(AgentActionDecisionRequest {
                user_id: owner,
                id: &proposals[1].id,
                approve: true,
                identity_id: &identity_id,
                decision_transport: "test",
                decision_method: "command",
                now: due,
            })
            .await
            .unwrap();
        let first = store
            .claim_next_agent_action(due, due - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        store
            .finish_agent_action(&first, AgentActionCompletion::Succeeded, due)
            .await
            .unwrap();
        let second = store
            .claim_next_agent_action(due, due - TimeDelta::minutes(10))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(first.id, second.id);
        let recovered_at = due + TimeDelta::minutes(11);
        assert!(
            store
                .claim_next_agent_action(recovered_at, due + TimeDelta::minutes(1))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            store
                .show_agent_action(owner, &second.id, recovered_at)
                .await
                .unwrap()
                .status,
            "outcome_unknown"
        );
        store
            .finish_agent_action(&second, AgentActionCompletion::Succeeded, recovered_at)
            .await
            .unwrap();
        let notifications = sqlx::query_as::<_, (String, String)>(
            r#"
            SELECT agent_action_proposal_id, text_content
            FROM delivery_outbox
            WHERE source_kind = 'agent_action' AND user_id = ?
            ORDER BY agent_action_proposal_id
            "#,
        )
        .bind(owner.as_i64())
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(notifications.len(), 2);
        assert!(notifications.iter().any(|(id, text)| {
            id == &first.id
                && text.contains("Routine action succeeded.")
                && text.contains(&format!("/routine action show {}", first.id))
        }));
        assert!(notifications.iter().any(|(id, text)| {
            id == &second.id
                && text.contains("outcome is unknown")
                && text.contains(&format!("/routine action show {}", second.id))
        }));
        assert!(
            notifications
                .iter()
                .all(|(_, text)| !text.contains("Create todo"))
        );

        let delivery = DeliveryStore::new(pool.clone());
        let mut delivered_actions = Vec::new();
        while let Some(delivery_claim) = delivery
            .claim_next(recovered_at, recovered_at - TimeDelta::minutes(10))
            .await
            .unwrap()
        {
            assert!(delivery_claim.pending_action_ids.is_empty());
            if let crate::delivery::store::DeliverySource::AgentAction(id) = delivery_claim.source {
                delivered_actions.push(id.to_string());
            }
            delivery
                .mark_sent(&delivery_claim, recovered_at)
                .await
                .unwrap();
        }
        delivered_actions.sort();
        let mut expected_actions = vec![first.id, second.id];
        expected_actions.sort();
        assert_eq!(delivered_actions, expected_actions);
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
            agent_model_alias: None,
            agent_action_policy: None,
            agent_action_scope: None,
        }
    }

    async fn test_database_at(
        now: chrono::DateTime<Utc>,
    ) -> (tempfile::TempDir, SqlitePool, UserId) {
        let directory = crate::test_folders::tempdir().unwrap();
        let path = directory.path().join("assistant.db");
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let user_id = add_user(&pool, "owner", now).await;
        (directory, pool, user_id)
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
