use chrono::{DateTime, Utc};

use crate::{delivery::DeliveryOperationLocks, identity::UserId, transport::DeliveryTarget};

use super::{
    AgentActionDecisionRequest, AgentActionSummary, AgentRoutine, AgentRoutineDashboardItem,
    AgentRunActivity, AgentRunActivityDetail, Automation, AutomationError, AutomationId,
    AutomationListFilter, AutomationMutationOutcome, CreateAutomationRequest, ResumeResolution,
    RoutineActionPolicy, RoutineActionScope, store::AutomationStore,
};

#[derive(Clone)]
pub(crate) struct AutomationService {
    store: AutomationStore,
    delivery_operation_locks: DeliveryOperationLocks,
}

impl AutomationService {
    pub(crate) fn new(
        store: AutomationStore,
        delivery_operation_locks: DeliveryOperationLocks,
    ) -> Self {
        Self {
            store,
            delivery_operation_locks,
        }
    }

    pub(crate) async fn create(
        &self,
        user_id: UserId,
        request: &CreateAutomationRequest,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .create(user_id, request, idempotency_key, now)
            .await
    }

    pub(crate) async fn list(
        &self,
        user_id: UserId,
        filter: AutomationListFilter,
        limit: u32,
    ) -> Result<Vec<Automation>, AutomationError> {
        self.store.list(user_id, filter, limit).await
    }

    pub(crate) async fn show(
        &self,
        user_id: UserId,
        id: AutomationId,
    ) -> Result<Automation, AutomationError> {
        self.store.show(user_id, id).await
    }

    pub(crate) async fn today_delivery(
        &self,
        user_id: UserId,
    ) -> Result<Option<Automation>, AutomationError> {
        self.store.today_delivery(user_id).await
    }

    pub(crate) async fn set_today_delivery(
        &self,
        user_id: UserId,
        delivery_target: &DeliveryTarget,
        timezone: chrono_tz::Tz,
        recurrence: super::RecurrenceRule,
        now: DateTime<Utc>,
    ) -> Result<Automation, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .set_today_delivery(user_id, delivery_target, timezone, recurrence, now)
            .await
    }

    pub(crate) async fn list_agent_routines(
        &self,
        user_id: UserId,
        filter: AutomationListFilter,
        limit: u32,
    ) -> Result<Vec<AgentRoutine>, AutomationError> {
        self.store.list_agent_routines(user_id, filter, limit).await
    }

    pub(crate) async fn show_agent_routine(
        &self,
        user_id: UserId,
        id: AutomationId,
    ) -> Result<AgentRoutine, AutomationError> {
        self.store.show_agent_routine(user_id, id).await
    }

    pub(crate) async fn list_agent_runs(
        &self,
        user_id: UserId,
        automation_id: Option<AutomationId>,
        limit: u32,
    ) -> Result<Vec<AgentRunActivity>, AutomationError> {
        self.store
            .list_agent_runs(user_id, automation_id, limit)
            .await
    }

    pub(crate) async fn show_agent_run(
        &self,
        user_id: UserId,
        id: &str,
    ) -> Result<AgentRunActivityDetail, AutomationError> {
        self.store.show_agent_run(user_id, id).await
    }

    pub(crate) async fn agent_routine_dashboard(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<Vec<AgentRoutineDashboardItem>, AutomationError> {
        self.store.agent_routine_dashboard(user_id, now).await
    }

    pub(crate) async fn set_agent_routine_action_policy(
        &self,
        user_id: UserId,
        id: AutomationId,
        policy: RoutineActionPolicy,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .set_agent_routine_action_policy(user_id, id, policy, now)
            .await
    }

    pub(crate) async fn set_agent_routine_action_scope(
        &self,
        user_id: UserId,
        id: AutomationId,
        scope: RoutineActionScope,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .set_agent_routine_action_scope(user_id, id, scope, now)
            .await
    }

    pub(crate) async fn set_agent_routine_goal(
        &self,
        user_id: UserId,
        id: AutomationId,
        goal: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .set_agent_routine_goal(user_id, id, goal, now)
            .await
    }

    pub(crate) async fn set_agent_routine_schedule(
        &self,
        user_id: UserId,
        id: AutomationId,
        recurrence: super::RecurrenceRule,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .set_agent_routine_schedule(user_id, id, recurrence, now)
            .await
    }

    pub(crate) async fn set_agent_routine_model(
        &self,
        user_id: UserId,
        id: AutomationId,
        model_alias: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .set_agent_routine_model(user_id, id, model_alias, now)
            .await
    }

    pub(crate) async fn set_agent_routine_skill(
        &self,
        user_id: UserId,
        id: AutomationId,
        pin: Option<&super::SkillPin>,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .set_agent_routine_skill(user_id, id, pin, now)
            .await
    }

    pub(crate) async fn run_agent_routine_now(
        &self,
        user_id: UserId,
        id: AutomationId,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store.run_agent_routine_now(user_id, id, now).await
    }

    pub(crate) async fn list_agent_actions(
        &self,
        user_id: UserId,
        active_only: bool,
        limit: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<AgentActionSummary>, AutomationError> {
        self.store
            .list_agent_actions(user_id, active_only, limit, now)
            .await
    }

    pub(crate) async fn show_agent_action(
        &self,
        user_id: UserId,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentActionSummary, AutomationError> {
        self.store.show_agent_action(user_id, id, now).await
    }

    pub(crate) async fn decide_agent_action(
        &self,
        request: AgentActionDecisionRequest<'_>,
    ) -> Result<(), AutomationError> {
        self.store.decide_agent_action(request).await
    }

    pub(crate) async fn pause(
        &self,
        user_id: UserId,
        id: AutomationId,
        expected_revision: Option<u64>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .pause(user_id, id, expected_revision, idempotency_key, now)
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
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .resume(
                user_id,
                id,
                expected_revision,
                resolution,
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
        let _guard = self.delivery_operation_locks.guard(user_id).await;
        self.store
            .cancel(user_id, id, expected_revision, idempotency_key, now)
            .await
    }
}
