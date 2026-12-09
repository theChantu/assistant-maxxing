use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "model_invocation_rounds")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub conversation_id: String,
    pub model_invocation_id: String,
    pub round_number: i64,
    pub status: String,
    pub assistant_message_id: Option<String>,
    pub actual_provider_model_id: Option<String>,
    pub provider_request_id: Option<String>,
    pub finish_reason: Option<String>,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    pub provider_cost: Option<f64>,
    pub cached_prompt_tokens: Option<i64>,
    pub failure_kind: Option<String>,
    pub http_status: Option<i64>,
    pub started_at_unix: i64,
    pub started_at_unix_ms: i64,
    pub completed_at_unix: Option<i64>,
    pub completed_at_unix_ms: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
