use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "agent_action_proposals")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub agent_run_id: String,
    pub ordinal: i64,
    pub provider_tool_call_id: String,
    pub tool_name: String,
    pub tool_version: i64,
    pub risk: String,
    pub arguments_json: String,
    pub arguments_sha256: String,
    pub approval_summary: String,
    pub delivery_transport: String,
    pub delivery_address: String,
    pub timezone: String,
    pub idempotency_key: String,
    pub status: String,
    pub attempt_count: i64,
    pub next_attempt_at_unix: Option<i64>,
    pub claim_token: Option<String>,
    pub claimed_at_unix: Option<i64>,
    pub expires_at_unix: i64,
    pub decision: Option<String>,
    pub decided_by_identity_id: Option<String>,
    pub decision_transport: Option<String>,
    pub decision_method: Option<String>,
    pub decided_at_unix: Option<i64>,
    pub failure_kind: Option<String>,
    pub created_at_unix: i64,
    pub state_changed_at_unix: i64,
    pub terminal_at_unix: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
