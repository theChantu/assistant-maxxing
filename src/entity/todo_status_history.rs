use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "todo_status_history")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub sequence: i64,
    pub todo_id: String,
    pub user_id: i64,
    pub from_status: Option<String>,
    pub to_status: String,
    pub changed_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
