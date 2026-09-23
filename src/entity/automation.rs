use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "automations")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub revision: i64,
    pub content: String,
    pub delivery_transport: String,
    pub delivery_address: String,
    pub timezone: String,
    pub recurrence_kind: String,
    pub local_time: String,
    pub weekdays_mask: i64,
    pub status: String,
    pub next_local_date: Option<String>,
    pub next_run_at_unix: Option<i64>,
    pub attention_local_date: Option<String>,
    pub attention_reason: Option<String>,
    pub created_at_unix: i64,
    pub updated_at_unix: i64,
    pub paused_at_unix: Option<i64>,
    pub cancelled_at_unix: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
