use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "model_invocation_memories")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub model_invocation_id: String,
    pub user_id: i64,
    pub conversation_id: String,
    #[sea_orm(primary_key, auto_increment = false)]
    pub ordinal: i64,
    pub memory_id: String,
    pub content_snapshot: String,
    pub origin: String,
    pub category: String,
    pub rank: f64,
    pub scope_project_id: Option<String>,
    pub reason: String,
    pub pinned_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
