use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "agent_runs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub automation_id: String,
    pub automation_occurrence_id: String,
    pub model_alias: String,
    pub action_policy: String,
    pub action_scope: String,
    pub trigger_kind: String,
    pub goal_snapshot: String,
    pub context_json: String,
    pub scheduled_for_unix: i64,
    pub timezone: String,
    pub status: String,
    pub attempt_count: i64,
    pub next_retry_at_unix: Option<i64>,
    pub claim_token: Option<String>,
    pub claimed_at_unix: Option<i64>,
    pub requested_model_id: Option<String>,
    pub failure_kind: Option<String>,
    pub created_at_unix: i64,
    pub queued_at_unix: Option<i64>,
    pub terminal_at_unix: Option<i64>,
    pub model_request_count: i64,
    pub tool_call_count: i64,
    pub skill_name: Option<String>,
    pub skill_revision: Option<i64>,
    pub skill_instructions: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
