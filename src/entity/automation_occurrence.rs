use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "automation_occurrences")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub automation_id: String,
    pub scheduled_for_unix: i64,
    pub scheduled_local_date: String,
    pub utc_offset_seconds: i64,
    pub coalesced_missed_count: i64,
    pub status: String,
    pub created_at_unix: i64,
    pub delivered_at_unix: Option<i64>,
    pub failed_at_unix: Option<i64>,
    pub cancelled_at_unix: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
