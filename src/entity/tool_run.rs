use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "tool_runs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub conversation_id: String,
    pub model_invocation_id: String,
    pub model_invocation_round_id: String,
    pub message_tool_call_id: String,
    pub ordinal: i64,
    pub tool_name: String,
    pub tool_version: i64,
    pub risk: String,
    pub arguments_sha256: String,
    pub idempotency_key: String,
    pub status: String,
    pub result_json: Option<String>,
    pub failure_kind: Option<String>,
    pub created_at_unix: i64,
    pub started_at_unix: Option<i64>,
    pub completed_at_unix: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
