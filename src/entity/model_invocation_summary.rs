use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "model_invocation_summaries")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub model_invocation_id: String,
    pub user_id: i64,
    pub conversation_id: String,
    pub through_sequence: i64,
    pub version: i64,
    pub content_snapshot: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
