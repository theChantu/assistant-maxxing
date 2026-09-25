use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "delivery_outbox")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub delivery_transport: String,
    pub delivery_address: String,
    pub payload_kind: String,
    pub text_content: String,
    pub source_kind: String,
    pub reminder_id: Option<String>,
    pub automation_occurrence_id: Option<String>,
    pub proactive_run_id: Option<String>,
    pub agent_action_proposal_id: Option<String>,
    pub purpose: String,
    pub status: String,
    pub available_at_unix: i64,
    pub claim_token: Option<String>,
    pub claimed_at_unix: Option<i64>,
    pub created_at_unix: i64,
    pub sent_at_unix: Option<i64>,
    pub terminal_at_unix: Option<i64>,
    pub failure_kind: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
