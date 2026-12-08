use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "proactive_runs")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub subject_kind: String,
    pub follow_up_id: Option<String>,
    pub todo_id: Option<String>,
    pub todo_revision: Option<i64>,
    pub todo_title_snapshot: Option<String>,
    pub todo_priority_snapshot: Option<String>,
    pub todo_due_at_unix_snapshot: Option<i64>,
    pub reason_kind: String,
    pub reason_detail: String,
    pub local_date: String,
    pub timezone: String,
    pub model_alias: String,
    pub requested_model_id: Option<String>,
    pub status: String,
    pub attempt_count: i64,
    pub next_retry_at_unix: Option<i64>,
    pub claim_token: Option<String>,
    pub claimed_at_unix: Option<i64>,
    pub created_at_unix: i64,
    pub queued_at_unix: Option<i64>,
    pub terminal_at_unix: Option<i64>,
    pub failure_kind: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
