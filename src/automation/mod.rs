use std::{fmt, str::FromStr};

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;
use thiserror::Error;
use uuid::Uuid;

use crate::{identity::UserId, transport::DeliveryTarget};

pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod presentation;
pub(crate) mod recurrence;
pub(crate) mod routine_commands;
pub(crate) mod routine_tools;
pub(crate) mod service;
pub(crate) mod store;
pub(crate) mod tools;
pub(crate) mod worker;

pub(crate) const MAX_AUTOMATION_CONTENT_BYTES: usize = 1_500;
pub(crate) const MAX_ACTIVE_AUTOMATIONS: i64 = 20;
pub(crate) const MAX_ACTIVE_AGENT_ROUTINES: i64 = 5;
pub(crate) const MAX_LIST_LIMIT: u32 = 100;
pub(crate) const MAX_AGENT_RUN_ATTEMPTS: u32 = 5;
pub(crate) const MAX_PENDING_AGENT_ACTIONS: u64 = 10;
pub(crate) const MAX_AGENT_RUN_LIST_LIMIT: u32 = 50;
pub(crate) const MAX_AGENT_ACTION_ATTEMPTS: u32 = 5;
const MAX_IDEMPOTENCY_KEY_BYTES: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct AutomationId(Uuid);

impl AutomationId {
    pub(crate) fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for AutomationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl fmt::Debug for AutomationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for AutomationId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutomationStatus {
    Active,
    Paused,
    NeedsAttention,
    Cancelled,
}

impl AutomationStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::NeedsAttention => "needs_attention",
            Self::Cancelled => "cancelled",
        }
    }
}

impl TryFrom<&str> for AutomationStatus {
    type Error = AutomationError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            "needs_attention" => Ok(Self::NeedsAttention),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(AutomationError::InvalidStoredValue("automation status")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttentionReason {
    Ambiguous,
    Nonexistent,
}

impl AttentionReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Ambiguous => "ambiguous",
            Self::Nonexistent => "nonexistent",
        }
    }
}

impl TryFrom<&str> for AttentionReason {
    type Error = AutomationError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "ambiguous" => Ok(Self::Ambiguous),
            "nonexistent" => Ok(Self::Nonexistent),
            _ => Err(AutomationError::InvalidStoredValue("attention reason")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResumeResolution {
    Earlier,
    Later,
    Skip,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RoutineActionPolicy {
    ReadOnly,
    #[default]
    InternalWrite,
    ExternalWrite,
    Destructive,
}

impl RoutineActionPolicy {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::InternalWrite => "internal_write",
            Self::ExternalWrite => "external_write",
            Self::Destructive => "destructive",
        }
    }
}

impl FromStr for RoutineActionPolicy {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "read_only" => Ok(Self::ReadOnly),
            "internal_write" => Ok(Self::InternalWrite),
            "external_write" => Ok(Self::ExternalWrite),
            "destructive" => Ok(Self::Destructive),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RoutineActionScope(u8);

impl RoutineActionScope {
    const TODOS: u8 = 1;
    const REMINDERS: u8 = 1 << 1;
    const AUTOMATIONS: u8 = 1 << 2;

    pub(crate) const ALL: Self = Self(Self::TODOS | Self::REMINDERS | Self::AUTOMATIONS);

    pub(crate) const fn as_str(self) -> &'static str {
        match self.0 {
            0b001 => "todos",
            0b010 => "reminders",
            0b011 => "todos,reminders",
            0b100 => "automations",
            0b101 => "todos,automations",
            0b110 => "reminders,automations",
            0b111 => "all",
            _ => "invalid",
        }
    }

    pub(crate) const fn allows_todos(self) -> bool {
        self.0 & Self::TODOS != 0
    }

    pub(crate) const fn allows_reminders(self) -> bool {
        self.0 & Self::REMINDERS != 0
    }

    pub(crate) const fn allows_automations(self) -> bool {
        self.0 & Self::AUTOMATIONS != 0
    }
}

impl Default for RoutineActionScope {
    fn default() -> Self {
        Self::ALL
    }
}

impl FromStr for RoutineActionScope {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value == "all" {
            return Ok(Self::ALL);
        }
        let mut bits = 0_u8;
        for part in value.split(',') {
            let bit = match part {
                "todos" => Self::TODOS,
                "reminders" => Self::REMINDERS,
                "automations" => Self::AUTOMATIONS,
                _ => return Err(()),
            };
            if bits & bit != 0 {
                return Err(());
            }
            bits |= bit;
        }
        (bits != 0).then_some(Self(bits)).ok_or(())
    }
}

#[cfg(test)]
mod action_scope_tests {
    use super::RoutineActionScope;

    #[test]
    fn action_scope_parsing_is_canonical_and_rejects_duplicates() {
        assert_eq!(
            "automations,todos"
                .parse::<RoutineActionScope>()
                .unwrap()
                .as_str(),
            "todos,automations"
        );
        assert_eq!(
            "reminders,automations,todos"
                .parse::<RoutineActionScope>()
                .unwrap(),
            RoutineActionScope::ALL
        );
        assert!("".parse::<RoutineActionScope>().is_err());
        assert!("todos,todos".parse::<RoutineActionScope>().is_err());
        assert!("memory".parse::<RoutineActionScope>().is_err());
    }
}

impl ResumeResolution {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Earlier => "earlier",
            Self::Later => "later",
            Self::Skip => "skip",
        }
    }
}

impl FromStr for ResumeResolution {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "earlier" => Ok(Self::Earlier),
            "later" => Ok(Self::Later),
            "skip" => Ok(Self::Skip),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecurrenceKind {
    Daily,
    Weekly,
}

impl RecurrenceKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Weekly => "weekly",
        }
    }
}

impl TryFrom<&str> for RecurrenceKind {
    type Error = AutomationError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "daily" => Ok(Self::Daily),
            "weekly" => Ok(Self::Weekly),
            _ => Err(AutomationError::InvalidStoredValue("recurrence kind")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RecurrenceRule {
    pub(crate) kind: RecurrenceKind,
    pub(crate) local_time: NaiveTime,
    pub(crate) weekdays_mask: u8,
}

impl RecurrenceRule {
    pub(crate) const fn daily(local_time: NaiveTime) -> Self {
        Self {
            kind: RecurrenceKind::Daily,
            local_time,
            weekdays_mask: 0b111_1111,
        }
    }

    pub(crate) fn weekly(
        local_time: NaiveTime,
        weekdays_mask: u8,
    ) -> Result<Self, AutomationError> {
        if weekdays_mask == 0 || weekdays_mask > 0b111_1111 {
            return Err(AutomationError::InvalidRecurrence);
        }
        Ok(Self {
            kind: RecurrenceKind::Weekly,
            local_time,
            weekdays_mask,
        })
    }

    pub(crate) const fn includes_weekday(self, monday_index: u8) -> bool {
        self.weekdays_mask & (1 << monday_index) != 0
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Automation {
    pub(crate) id: AutomationId,
    pub(crate) user_id: UserId,
    pub(crate) revision: u64,
    pub(crate) content: String,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) timezone: Tz,
    pub(crate) recurrence: RecurrenceRule,
    pub(crate) status: AutomationStatus,
    pub(crate) next_local_date: Option<NaiveDate>,
    pub(crate) next_run_at: Option<DateTime<Utc>>,
    pub(crate) attention_local_date: Option<NaiveDate>,
    pub(crate) attention_reason: Option<AttentionReason>,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) updated_at: DateTime<Utc>,
}

impl fmt::Debug for Automation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Automation")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("revision", &self.revision)
            .field("content", &"[REDACTED]")
            .field("delivery_target", &"[REDACTED]")
            .field("timezone", &self.timezone)
            .field("recurrence", &self.recurrence)
            .field("status", &self.status)
            .field("next_local_date", &self.next_local_date)
            .field("next_run_at", &self.next_run_at)
            .field("attention_local_date", &self.attention_local_date)
            .field("attention_reason", &self.attention_reason)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CreateAutomationRequest {
    pub(crate) content: String,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) timezone: Tz,
    pub(crate) recurrence: RecurrenceRule,
    pub(crate) agent_model_alias: Option<String>,
    pub(crate) agent_action_policy: Option<RoutineActionPolicy>,
    pub(crate) agent_action_scope: Option<RoutineActionScope>,
}

impl fmt::Debug for CreateAutomationRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CreateAutomationRequest")
            .field("content", &"[REDACTED]")
            .field("delivery_target", &"[REDACTED]")
            .field("timezone", &self.timezone)
            .field("recurrence", &self.recurrence)
            .field("agent_model_alias", &self.agent_model_alias)
            .field("agent_action_policy", &self.agent_action_policy)
            .field("agent_action_scope", &self.agent_action_scope)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AgentRoutine {
    pub(crate) automation: Automation,
    pub(crate) model_alias: String,
    pub(crate) action_policy: RoutineActionPolicy,
    pub(crate) action_scope: RoutineActionScope,
    pub(crate) skill: Option<SkillPin>,
    pub(crate) latest_run: Option<AgentRunSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentRunSummary {
    pub(crate) status: String,
    pub(crate) scheduled_for: DateTime<Utc>,
    pub(crate) attempt_count: u32,
    pub(crate) failure_kind: Option<String>,
    pub(crate) model_request_count: u32,
    pub(crate) tool_call_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentRunTrigger {
    Scheduled,
    Manual,
}

impl AgentRunTrigger {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
        }
    }
}

impl FromStr for AgentRunTrigger {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "scheduled" => Ok(Self::Scheduled),
            "manual" => Ok(Self::Manual),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentRunActivity {
    pub(crate) id: String,
    pub(crate) automation_id: String,
    pub(crate) trigger: AgentRunTrigger,
    pub(crate) status: String,
    pub(crate) scheduled_for: DateTime<Utc>,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) terminal_at: Option<DateTime<Utc>>,
    pub(crate) attempt_count: u32,
    pub(crate) next_retry_at: Option<DateTime<Utc>>,
    pub(crate) failure_kind: Option<String>,
    pub(crate) model_request_count: u32,
    pub(crate) tool_call_count: u32,
    pub(crate) proposal_count: u32,
    pub(crate) delivery_status: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentRunActionActivity {
    pub(crate) id: String,
    pub(crate) tool_name: String,
    pub(crate) risk: String,
    pub(crate) status: String,
    pub(crate) attempt_count: u32,
    pub(crate) failure_kind: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentRunActivityDetail {
    pub(crate) run: AgentRunActivity,
    pub(crate) actions: Vec<AgentRunActionActivity>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentRoutineHealth {
    Ready,
    Healthy,
    ActiveRun,
    Degraded,
    Paused,
    NeedsAttention,
}

impl AgentRoutineHealth {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Healthy => "healthy",
            Self::ActiveRun => "active_run",
            Self::Degraded => "degraded",
            Self::Paused => "paused",
            Self::NeedsAttention => "needs_attention",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentRoutineDashboardItem {
    pub(crate) routine_id: String,
    /// What the routine is for, as the owner wrote it.
    pub(crate) goal: String,
    pub(crate) routine_status: AutomationStatus,
    pub(crate) health: AgentRoutineHealth,
    pub(crate) next_run_at: Option<DateTime<Utc>>,
    pub(crate) latest_run_id: Option<String>,
    pub(crate) latest_run_status: Option<String>,
    pub(crate) latest_run_trigger: Option<AgentRunTrigger>,
    pub(crate) latest_run_at: Option<DateTime<Utc>>,
    pub(crate) recent_run_count: u32,
    pub(crate) recent_delivered_count: u32,
    pub(crate) recent_failed_count: u32,
    pub(crate) pending_action_count: u32,
}

pub(crate) fn agent_routine_health(
    routine_status: AutomationStatus,
    latest_run_status: Option<&str>,
) -> AgentRoutineHealth {
    match routine_status {
        AutomationStatus::NeedsAttention => AgentRoutineHealth::NeedsAttention,
        AutomationStatus::Paused | AutomationStatus::Cancelled => AgentRoutineHealth::Paused,
        AutomationStatus::Active => match latest_run_status {
            None | Some("cancelled") => AgentRoutineHealth::Ready,
            Some("pending" | "running" | "queued") => AgentRoutineHealth::ActiveRun,
            Some("delivered") => AgentRoutineHealth::Healthy,
            Some(_) => AgentRoutineHealth::Degraded,
        },
    }
}

#[cfg(test)]
mod routine_health_tests {
    use super::{AgentRoutineHealth, AutomationStatus, agent_routine_health};

    #[test]
    fn health_prioritizes_routine_state_then_latest_run() {
        assert_eq!(
            agent_routine_health(AutomationStatus::NeedsAttention, Some("delivered")),
            AgentRoutineHealth::NeedsAttention
        );
        assert_eq!(
            agent_routine_health(AutomationStatus::Paused, Some("failed")),
            AgentRoutineHealth::Paused
        );
        assert_eq!(
            agent_routine_health(AutomationStatus::Active, None),
            AgentRoutineHealth::Ready
        );
        assert_eq!(
            agent_routine_health(AutomationStatus::Active, Some("running")),
            AgentRoutineHealth::ActiveRun
        );
        assert_eq!(
            agent_routine_health(AutomationStatus::Active, Some("delivered")),
            AgentRoutineHealth::Healthy
        );
        assert_eq!(
            agent_routine_health(AutomationStatus::Active, Some("failed")),
            AgentRoutineHealth::Degraded
        );
    }
}

#[derive(Clone)]
pub(crate) struct AgentRunClaim {
    pub(crate) run_id: String,
    pub(crate) user_id: UserId,
    pub(crate) automation_id: String,
    pub(crate) occurrence_id: String,
    pub(crate) model_alias: String,
    pub(crate) action_policy: RoutineActionPolicy,
    pub(crate) action_scope: RoutineActionScope,
    pub(crate) goal: String,
    pub(crate) context_json: String,
    pub(crate) scheduled_for: DateTime<Utc>,
    pub(crate) timezone: Tz,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) claim_token: String,
    pub(crate) attempt: u32,
    pub(crate) skill: Option<RunSkill>,
}

/// A skill revision pinned to a routine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SkillPin {
    pub(crate) name: String,
    pub(crate) revision: u64,
}

/// The pinned skill copied into a run. `instructions` is `None` when the revision was
/// deleted before the run was created.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RunSkill {
    pub(crate) pin: SkillPin,
    pub(crate) instructions: Option<String>,
}

impl fmt::Debug for RunSkill {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RunSkill")
            .field("pin", &self.pin)
            .field("available", &self.instructions.is_some())
            .finish()
    }
}

#[derive(Clone)]
pub(crate) struct AgentActionDraft {
    pub(crate) id: String,
    pub(crate) ordinal: u32,
    pub(crate) provider_tool_call_id: String,
    pub(crate) tool_name: String,
    pub(crate) tool_version: u32,
    pub(crate) risk: String,
    pub(crate) arguments_json: String,
    pub(crate) arguments_sha256: String,
    pub(crate) approval_summary: String,
    pub(crate) idempotency_key: String,
}

pub(crate) struct AgentRunResult<'a> {
    pub(crate) message: &'a str,
    pub(crate) requested_model_id: &'a str,
    pub(crate) model_request_count: u32,
    pub(crate) tool_call_count: u32,
    pub(crate) action_proposals: &'a [AgentActionDraft],
    pub(crate) now: DateTime<Utc>,
}

pub(crate) struct AgentActionDecisionRequest<'a> {
    pub(crate) user_id: UserId,
    pub(crate) id: &'a str,
    pub(crate) approve: bool,
    pub(crate) identity_id: &'a str,
    pub(crate) decision_transport: &'a str,
    pub(crate) decision_method: &'a str,
    pub(crate) now: DateTime<Utc>,
}

impl fmt::Debug for AgentActionDraft {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentActionDraft")
            .field("id", &self.id)
            .field("ordinal", &self.ordinal)
            .field("tool_name", &self.tool_name)
            .field("tool_version", &self.tool_version)
            .field("risk", &self.risk)
            .field("arguments", &"[REDACTED]")
            .field("approval_summary", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentActionSummary {
    pub(crate) id: String,
    pub(crate) tool_name: String,
    pub(crate) risk: String,
    pub(crate) summary: String,
    pub(crate) status: String,
    pub(crate) attempt_count: u32,
    pub(crate) failure_kind: Option<String>,
    pub(crate) expires_at: DateTime<Utc>,
    pub(crate) created_at: DateTime<Utc>,
}

#[derive(Clone)]
pub(crate) struct AgentActionClaim {
    pub(crate) id: String,
    pub(crate) user_id: UserId,
    pub(crate) tool_name: String,
    pub(crate) tool_version: u32,
    pub(crate) risk: String,
    pub(crate) action_policy: RoutineActionPolicy,
    pub(crate) action_scope: RoutineActionScope,
    pub(crate) arguments: serde_json::Value,
    pub(crate) arguments_sha256: String,
    pub(crate) idempotency_key: String,
    pub(crate) delivery_target: DeliveryTarget,
    pub(crate) timezone: Tz,
    pub(crate) claim_token: String,
    pub(crate) attempt: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentActionCompletion {
    Succeeded,
    RetryAt(DateTime<Utc>, &'static str),
    Failed(&'static str),
    OutcomeUnknown(&'static str),
}

impl fmt::Debug for AgentActionClaim {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentActionClaim")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("tool_name", &self.tool_name)
            .field("tool_version", &self.tool_version)
            .field("risk", &self.risk)
            .field("action_policy", &self.action_policy)
            .field("action_scope", &self.action_scope)
            .field("arguments", &"[REDACTED]")
            .field("delivery_target", &"[REDACTED]")
            .field("attempt", &self.attempt)
            .finish()
    }
}

impl fmt::Debug for AgentRunClaim {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentRunClaim")
            .field("run_id", &self.run_id)
            .field("user_id", &self.user_id)
            .field("automation_id", &self.automation_id)
            .field("occurrence_id", &self.occurrence_id)
            .field("model_alias", &self.model_alias)
            .field("action_policy", &self.action_policy)
            .field("action_scope", &self.action_scope)
            .field("goal", &"[REDACTED]")
            .field("context_json", &"[REDACTED]")
            .field("scheduled_for", &self.scheduled_for)
            .field("timezone", &self.timezone)
            .field("delivery_target", &"[REDACTED]")
            .field("attempt", &self.attempt)
            .finish()
    }
}

impl fmt::Debug for AgentRoutine {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentRoutine")
            .field("automation", &self.automation)
            .field("model_alias", &self.model_alias)
            .field("action_policy", &self.action_policy)
            .field("action_scope", &self.action_scope)
            .field("latest_run", &self.latest_run)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AutomationListFilter {
    #[default]
    Active,
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AutomationMutationOutcome {
    Applied(Automation),
    Replayed(Automation),
    PreviouslyHandled(AutomationId),
    IdempotencyConflict,
}

pub(super) fn validate_content(value: &str) -> Result<String, AutomationError> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_AUTOMATION_CONTENT_BYTES {
        Err(AutomationError::InvalidContent)
    } else {
        Ok(value.to_owned())
    }
}

pub(super) fn validate_idempotency_key(value: &str) -> Result<(), AutomationError> {
    if value.trim().is_empty() || value.len() > MAX_IDEMPOTENCY_KEY_BYTES {
        Err(AutomationError::InvalidIdempotencyKey)
    } else {
        Ok(())
    }
}

#[derive(Error)]
pub(crate) enum AutomationError {
    #[error("automation database operation failed")]
    Database(#[from] sea_orm::DbErr),
    #[error("automation operation requires an active user")]
    Forbidden,
    #[error("automation was not found")]
    NotFound,
    #[error("automation content is invalid")]
    InvalidContent,
    #[error("automation recurrence is invalid")]
    InvalidRecurrence,
    #[error("automation idempotency key is invalid")]
    InvalidIdempotencyKey,
    #[error("automation list limit must be between 1 and {MAX_LIST_LIMIT}")]
    InvalidListLimit,
    #[error("the active automation limit is {MAX_ACTIVE_AUTOMATIONS}")]
    ActiveLimit,
    #[error("the active autonomous routine limit is {MAX_ACTIVE_AGENT_ROUTINES}")]
    AgentRoutineLimit,
    #[error("the pending autonomous action limit is {MAX_PENDING_AGENT_ACTIONS}")]
    AgentActionLimit,
    #[error("the autonomous routine cannot accept another immediate run")]
    AgentRunUnavailable,
    #[error("the autonomous action is unavailable or already decided")]
    AgentActionUnavailable,
    #[error("the automation cannot transition from its current state")]
    InvalidTransition,
    #[error("the automation has an in-flight delivery")]
    DeliveryBusy,
    #[error("the requested DST resolution is invalid")]
    InvalidResolution,
    #[error("the next local occurrence is ambiguous")]
    AmbiguousLocalTime,
    #[error("the next local occurrence does not exist")]
    NonexistentLocalTime,
    #[error("automation revision changed (expected {expected}, found {actual})")]
    StaleRevision { expected: u64, actual: u64 },
    #[error("stored automation value is invalid: {0}")]
    InvalidStoredValue(&'static str),
    #[error("stored automation timestamp is invalid")]
    InvalidTimestamp,
    #[error("stored automation ID is invalid")]
    InvalidId(#[from] uuid::Error),
}

impl fmt::Debug for AutomationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Database(_) => "Database",
            Self::Forbidden => "Forbidden",
            Self::NotFound => "NotFound",
            Self::InvalidContent => "InvalidContent",
            Self::InvalidRecurrence => "InvalidRecurrence",
            Self::InvalidIdempotencyKey => "InvalidIdempotencyKey",
            Self::InvalidListLimit => "InvalidListLimit",
            Self::ActiveLimit => "ActiveLimit",
            Self::AgentRoutineLimit => "AgentRoutineLimit",
            Self::AgentActionLimit => "AgentActionLimit",
            Self::AgentRunUnavailable => "AgentRunUnavailable",
            Self::AgentActionUnavailable => "AgentActionUnavailable",
            Self::InvalidTransition => "InvalidTransition",
            Self::DeliveryBusy => "DeliveryBusy",
            Self::InvalidResolution => "InvalidResolution",
            Self::AmbiguousLocalTime => "AmbiguousLocalTime",
            Self::NonexistentLocalTime => "NonexistentLocalTime",
            Self::StaleRevision { .. } => "StaleRevision",
            Self::InvalidStoredValue(_) => "InvalidStoredValue",
            Self::InvalidTimestamp => "InvalidTimestamp",
            Self::InvalidId(_) => "InvalidId",
        };
        formatter
            .debug_tuple("AutomationError")
            .field(&kind)
            .finish()
    }
}
