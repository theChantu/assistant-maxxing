use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "approvals")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub conversation_id: String,
    pub model_invocation_id: String,
    pub tool_run_id: String,
    pub provider_tool_call_id: String,
    pub tool_name: String,
    pub tool_version: i64,
    pub risk: String,
    pub arguments_json: String,
    pub arguments_sha256: String,
    pub approval_summary: String,
    pub idempotency_key: String,
    pub expires_at_unix: i64,
    pub created_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
