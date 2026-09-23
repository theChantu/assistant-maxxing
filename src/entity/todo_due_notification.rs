use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "todo_due_notifications")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub todo_id: String,
    pub user_id: i64,
    pub reminder_id: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
