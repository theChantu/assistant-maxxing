use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "model_profiles")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub alias: String,
    pub provider_id: i64,
    pub model_id: String,
    pub supports_tools: i64,
    pub supports_vision: i64,
    pub supports_structured_output: i64,
    pub supports_streaming: i64,
    pub supports_parallel_tools: i64,
    pub supports_tool_choice: i64,
    pub context_window: i64,
    pub max_output_tokens: i64,
    pub enabled: i64,
    pub created_at_unix: i64,
    pub updated_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::model_provider::Entity",
        from = "Column::ProviderId",
        to = "super::model_provider::Column::Id"
    )]
    Provider,
}

impl Related<super::model_provider::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Provider.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
