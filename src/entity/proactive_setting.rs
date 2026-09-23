use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "proactive_settings")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: i64,
    pub enabled: i64,
    pub quiet_start_local: String,
    pub quiet_end_local: String,
    pub daily_limit: i64,
    pub snoozed_until_unix: Option<i64>,
    pub delivery_transport: Option<String>,
    pub delivery_address: Option<String>,
    pub last_policy_event_at_unix: i64,
    pub last_policy_event_source_rank: i64,
    pub last_telegram_event_at_unix: i64,
    pub last_telegram_event_sequence: i64,
    pub changed_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
