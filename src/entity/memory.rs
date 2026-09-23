use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "memories")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: String,
    pub user_id: i64,
    pub current_origin: String,
    pub created_origin: String,
    pub category: String,
    pub content: String,
    pub normalized_content_sha256: String,
    pub lifecycle_status: String,
    pub confidence_millis: Option<i64>,
    pub extractor_version: Option<String>,
    pub extractor_model_alias: Option<String>,
    pub source_memory_id: Option<String>,
    pub superseded_by_memory_id: Option<String>,
    pub expires_at_unix: Option<i64>,
    pub created_at_unix: i64,
    pub updated_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
