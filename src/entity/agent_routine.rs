use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "agent_routines")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub automation_id: String,
    pub user_id: i64,
    pub model_alias: String,
    pub action_policy: String,
    pub action_scope: String,
    pub created_at_unix: i64,
    pub skill_name: Option<String>,
    pub skill_revision: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
