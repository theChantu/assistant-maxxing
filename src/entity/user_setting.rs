use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "user_settings")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub user_id: i64,
    pub timezone: String,
    pub selected_model_profile_id: Option<i64>,
    pub memory_inference_enabled: i64,
    pub memory_inference_changed_at_unix: i64,
    pub companion_profile: String,
    pub low_energy_until_unix: Option<i64>,
    pub vision_model_profile_id: Option<i64>,
    pub transcription_provider_id: Option<i64>,
    pub transcription_model_id: Option<String>,
    pub created_at_unix: i64,
    pub updated_at_unix: i64,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
