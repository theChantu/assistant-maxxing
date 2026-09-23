use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "model_invocation_memory_pins")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub model_invocation_id: String,
    pub user_id: i64,
    pub conversation_id: String,
    pub selected_count: i64,
    pub pinned_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
