use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "memory_extraction_jobs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub conversation_id: String,
    pub source_message_id: String,
    pub extractor_version: String,
    pub status: String,
    pub attempt_count: i64,
    pub claim_token: Option<String>,
    pub created_at_unix: i64,
    pub claimed_at_unix: Option<i64>,
    pub next_retry_at_unix: Option<i64>,
    pub terminal_at_unix: Option<i64>,
    pub failure_kind: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
