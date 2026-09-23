use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "conversation_summary_jobs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub conversation_id: String,
    pub user_id: i64,
    pub requested_through_sequence: i64,
    pub claimed_through_sequence: Option<i64>,
    pub status: String,
    pub attempt_count: i64,
    pub claim_token: Option<String>,
    pub claimed_at_unix: Option<i64>,
    pub next_retry_at_unix: Option<i64>,
    pub failure_kind: Option<String>,
    pub created_at_unix: i64,
    pub updated_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
