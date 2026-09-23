use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "delivery_attempts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub outbox_id: String,
    pub user_id: i64,
    pub attempt_number: i64,
    pub claim_token: String,
    pub status: String,
    pub started_at_unix: i64,
    pub finished_at_unix: Option<i64>,
    pub failure_kind: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
