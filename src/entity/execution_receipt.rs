use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "execution_receipts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub identity_id: String,
    pub identity_transport: String,
    #[sea_orm(primary_key, auto_increment = false)]
    pub idempotency_key_sha256: String,
    pub payload_sha256: String,
    pub command_class: String,
    pub status: String,
    pub started_at_unix: i64,
    pub terminal_at_unix: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
