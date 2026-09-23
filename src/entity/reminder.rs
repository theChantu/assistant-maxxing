use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "reminders")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub delivery_transport: String,
    pub delivery_address: String,
    pub content: String,
    pub creation_idempotency_key: String,
    pub cancellation_idempotency_key: Option<String>,
    pub due_at_unix: i64,
    pub status: String,
    pub created_at_unix: i64,
    pub delivered_at_unix: Option<i64>,
    pub failed_at_unix: Option<i64>,
    pub cancelled_at_unix: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
