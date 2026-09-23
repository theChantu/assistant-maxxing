use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "model_invocations")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub conversation_id: String,
    pub input_message_id: String,
    pub output_message_id: Option<String>,
    pub attempt_number: i64,
    pub status: String,
    pub selected_model_alias: String,
    pub requested_model_id: String,
    pub context_window_tokens: i64,
    pub estimated_input_tokens: i64,
    pub requested_output_tokens: i64,
    pub included_message_count: i64,
    pub origin_transport: String,
    pub origin_scope: String,
    pub origin_operation_id: String,
    pub origin_payload_sha256: String,
    pub delivery_transport: String,
    pub delivery_address: String,
    pub timezone: String,
    pub total_rounds: i64,
    pub total_tool_calls: i64,
    pub failure_kind: Option<String>,
    pub started_at_unix: i64,
    pub completed_at_unix: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
