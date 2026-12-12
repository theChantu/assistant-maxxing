use chrono::{DateTime, Utc};
use reqwest::Url;
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, FromQueryResult,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, SqliteTransactionMode,
    Statement, TransactionOptions, TransactionTrait,
    sea_query::{Expr, ExprTrait, Query, SelectStatement},
};
#[cfg(test)]
use sqlx::SqlitePool;
use thiserror::Error;

use crate::{
    config::InitialModelSettings,
    entity::{
        model_catalog_setting, model_profile, model_provider, query::active_user_ids, user,
        user_setting,
    },
    identity::UserId,
};

use super::discovery::{self, BrowseResult, Overrides};
use super::{
    ModelCapabilities, ModelConfigError, ModelProfile, ModelProvider, NewModelProfile, NewProvider,
    ProviderKind,
};

#[derive(FromQueryResult)]
struct CacheRow {
    fetched_at: i64,
    models: String,
}

async fn cached<C: ConnectionTrait>(
    db: &C,
    source: &str,
    actor: UserId,
) -> Result<Option<BrowseResult>, CatalogError> {
    CacheRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT fetched_at, models FROM model_discovery_cache JOIN model_providers ON name = provider_name WHERE provider_name = ?1 AND enabled = 1 AND kind<>'chatgpt'
         UNION ALL SELECT fetched_at,models FROM chatgpt_model_cache JOIN model_providers ON name=?1 AND enabled=1 AND kind='chatgpt' WHERE user_id=?2",
        [source.into(),actor.as_i64().into()],
    ))
    .one(db)
    .await?
    .map(|row| BrowseResult::cached(row.fetched_at, &row.models))
    .transpose()
}

const INITIAL_MODEL_ALIAS: &str = "default";

#[derive(Clone, Debug)]
pub(crate) struct ModelCatalogStore {
    db: DatabaseConnection,
    discovery: std::sync::Arc<super::discovery::Discovery>,
    #[cfg(test)]
    pool: SqlitePool,
}

impl ModelCatalogStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self {
            db,
            discovery: Default::default(),
            #[cfg(test)]
            pool: SqlitePool::connect_lazy("sqlite::memory:")
                .expect("test placeholder pool URL is valid"),
        }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
            discovery: Default::default(),
            #[cfg(test)]
            pool,
        }
    }

    pub(crate) async fn initialize(
        &self,
        settings: Option<&InitialModelSettings>,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        let transaction = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let configured = model_catalog_setting::Entity::find()
            .count(&transaction)
            .await?;

        if configured > 0 {
            transaction.commit().await?;
            return Ok(());
        }

        let Some(settings) = settings else {
            // A new terminal can bootstrap its first model through browser sign-in.
            transaction.commit().await?;
            return Ok(());
        };
        let initial_provider = NewProvider::new(
            if settings.base_url.as_str().trim_end_matches('/') == super::OPENROUTER_BASE_URL {
                "openrouter"
            } else {
                "default"
            },
            settings.provider_kind,
            settings.base_url.clone(),
            settings.api_key_env.clone(),
        )?;
        let capabilities = settings.capabilities;
        let now_unix = now.timestamp();
        let provider_id = insert_provider(&transaction, &initial_provider, now_unix).await?;
        let profile_id = insert_profile(
            &transaction,
            INITIAL_MODEL_ALIAS,
            provider_id,
            &settings.model,
            capabilities,
            i64::from(settings.context_window),
            i64::from(settings.max_output_tokens),
            now_unix,
        )
        .await?;
        model_catalog_setting::Entity::insert(model_catalog_setting::ActiveModel {
            id: Set(1),
            default_model_profile_id: Set(profile_id),
            updated_at_unix: Set(now_unix),
        })
        .exec_without_returning(&transaction)
        .await?;

        transaction.commit().await?;
        Ok(())
    }

    /// Offer the public catalog alongside the initial chat provider, also on existing installations.
    pub(crate) async fn ensure_openrouter_source(
        &self,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.db.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite, "
            INSERT INTO model_providers (name, kind, base_url, api_key_env, enabled, created_at_unix, updated_at_unix)
            SELECT 'openrouter', 'openrouter', ?1, 'OPENROUTER_API_KEY', 1, ?2, ?2
            WHERE NOT EXISTS (
                SELECT 1 FROM model_providers WHERE name = 'openrouter' OR rtrim(base_url, '/') = ?1
            )", [super::OPENROUTER_BASE_URL.into(), now.timestamp().into()])).await?;
        Ok(())
    }

    /// Offers Groq and Gemini as API-key setup targets.
    pub(crate) async fn ensure_api_key_sources(
        &self,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        for (name, base_url, key_env) in [
            ("groq", super::GROQ_BASE_URL, "GROQ_API_KEY"),
            ("gemini", super::GEMINI_BASE_URL, "GEMINI_API_KEY"),
        ] {
            self.ensure_compatible_source(name, base_url, key_env, now)
                .await?;
        }
        Ok(())
    }

    /// Adds an OpenAI-compatible source unless one with that name or endpoint already exists.
    /// Like OpenRouter, a disabled built-in source stays disabled.
    async fn ensure_compatible_source(
        &self,
        name: &str,
        base_url: &str,
        key_env: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.db.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite, "
            INSERT INTO model_providers (name, kind, base_url, api_key_env, enabled, created_at_unix, updated_at_unix)
            SELECT ?1, 'openai_compatible', ?2, ?3, 1, ?4, ?4
            WHERE NOT EXISTS (
                SELECT 1 FROM model_providers WHERE name = ?1 OR rtrim(base_url, '/') = ?2
            )", [name.into(), base_url.into(), key_env.into(), now.timestamp().into()])).await?;
        Ok(())
    }

    pub(crate) async fn default_model(&self) -> Result<ModelProfile, CatalogError> {
        let settings = model_catalog_setting::Entity::find_by_id(1)
            .one(&self.db)
            .await?
            .ok_or(CatalogError::NoDefaultModel)?;
        let profile = self
            .profile_by_id(settings.default_model_profile_id)
            .await?
            .ok_or(CatalogError::NoDefaultModel)?;

        if !profile.enabled || !profile.provider.enabled {
            return Err(CatalogError::NoDefaultModel);
        }

        Ok(profile)
    }

    pub(crate) async fn ensure_chatgpt_source(
        &self,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.db.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,"
            INSERT INTO model_providers(name,kind,base_url,credential_id,created_at_unix,updated_at_unix)
            VALUES ('chatgpt','chatgpt','https://api.openai.com/v1',?,?,?) ON CONFLICT(name) DO NOTHING",
            [uuid::Uuid::new_v4().to_string().into(),now.timestamp().into(),now.timestamp().into()])).await?;
        Ok(())
    }

    pub(crate) async fn model_for_user(
        &self,
        user_id: UserId,
    ) -> Result<ModelProfile, CatalogError> {
        let user_id = user_id.as_i64();
        let settings = user_setting::Entity::find_by_id(user_id)
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .one(&self.db)
            .await?
            .ok_or(CatalogError::ModelUnavailable)?;
        let default = model_catalog_setting::Entity::find_by_id(1)
            .one(&self.db)
            .await?
            .ok_or(CatalogError::ModelUnavailable)?;
        let profile = self
            .profile_by_id(
                settings
                    .selected_model_profile_id
                    .unwrap_or(default.default_model_profile_id),
            )
            .await?
            .ok_or(CatalogError::ModelUnavailable)?;
        if profile.enabled && profile.provider.enabled {
            Ok(profile)
        } else {
            Err(CatalogError::ModelUnavailable)
        }
    }

    pub(crate) async fn model_for_alias(
        &self,
        user_id: UserId,
        alias: &str,
    ) -> Result<ModelProfile, CatalogError> {
        let user_id = user_id.as_i64();
        let active = user::Entity::find_by_id(user_id)
            .filter(user::Column::Status.eq("active"))
            .one(&self.db)
            .await?
            .is_some();
        if !active {
            return Err(CatalogError::ModelUnavailable);
        }
        self.enabled_profile_by_alias(alias)
            .await?
            .ok_or(CatalogError::ModelUnavailable)
    }

    async fn profile_by_id(&self, id: i64) -> Result<Option<ModelProfile>, CatalogError> {
        let row = model_profile::Entity::find_by_id(id)
            .find_also_related(model_provider::Entity)
            .one(&self.db)
            .await?;
        row.map(|(profile, provider)| {
            ModelProfile::try_from((profile, provider.ok_or(CatalogError::ModelUnavailable)?))
        })
        .transpose()
    }

    async fn enabled_profile_by_alias(
        &self,
        alias: &str,
    ) -> Result<Option<ModelProfile>, CatalogError> {
        let row = model_profile::Entity::find()
            .filter(model_profile::Column::Alias.eq(alias))
            .filter(model_profile::Column::Enabled.eq(1))
            .find_also_related(model_provider::Entity)
            .filter(model_provider::Column::Enabled.eq(1))
            .one(&self.db)
            .await?;
        row.map(|(profile, provider)| {
            ModelProfile::try_from((profile, provider.ok_or(CatalogError::ModelUnavailable)?))
        })
        .transpose()
    }

    pub(crate) async fn select_model(
        &self,
        user_id: UserId,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        let eligible = enabled_profile_ids(alias);
        let result = user_setting::Entity::update_many()
            .col_expr(
                user_setting::Column::SelectedModelProfileId,
                Expr::SubQuery(None, Box::new(eligible.clone().into())),
            )
            .col_expr(user_setting::Column::UpdatedAtUnix, Expr::value(now_unix))
            .filter(user_setting::Column::UserId.eq(user_id))
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .filter(Expr::exists(eligible))
            .exec(&self.db)
            .await?;
        if result.rows_affected == 1 {
            Ok(())
        } else {
            Err(CatalogError::ModelUnavailable)
        }
    }

    pub(crate) async fn reset_model_selection(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        let result = user_setting::Entity::update_many()
            .col_expr(
                user_setting::Column::SelectedModelProfileId,
                Expr::value(None::<i64>),
            )
            .col_expr(user_setting::Column::UpdatedAtUnix, Expr::value(now_unix))
            .filter(user_setting::Column::UserId.eq(user_id))
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .exec(&self.db)
            .await?;

        if result.rows_affected == 1 {
            Ok(())
        } else {
            Err(CatalogError::ModelUnavailable)
        }
    }

    /// The models the owner has chosen for photos and voice notes, while they can still be used.
    pub(crate) async fn media_models(&self, user_id: UserId) -> Result<MediaModels, CatalogError> {
        let settings = user_setting::Entity::find_by_id(user_id.as_i64())
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .one(&self.db)
            .await?
            .ok_or(CatalogError::ModelUnavailable)?;
        let vision = match settings.vision_model_profile_id {
            Some(id) => self.profile_by_id(id).await?.filter(|profile| {
                profile.enabled && profile.provider.enabled && profile.capabilities.vision
            }),
            None => None,
        };
        let transcription = match (
            settings.transcription_provider_id,
            settings.transcription_model_id,
        ) {
            (Some(provider_id), Some(model_id)) => model_provider::Entity::find_by_id(provider_id)
                .one(&self.db)
                .await?
                .map(ModelProvider::try_from)
                .transpose()?
                .filter(|provider| {
                    provider.enabled && provider.kind == ProviderKind::OpenAiCompatible
                })
                .map(|provider| Transcriber { provider, model_id }),
            _ => None,
        };
        Ok(MediaModels {
            vision,
            transcription,
        })
    }

    /// Lets the model `alias` see the owner's photos, or nothing with `None`. Only an enabled model
    /// with the vision capability qualifies.
    pub(crate) async fn set_vision_model(
        &self,
        user_id: UserId,
        alias: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        let profile_id = match alias {
            Some(alias) => {
                let (profile, provider) = model_profile::Entity::find()
                    .filter(model_profile::Column::Alias.eq(alias))
                    .filter(model_profile::Column::Enabled.eq(1))
                    .find_also_related(model_provider::Entity)
                    .filter(model_provider::Column::Enabled.eq(1))
                    .one(&self.db)
                    .await?
                    .ok_or(CatalogError::Unsuitable("No enabled model has that alias."))?;
                let id = profile.id;
                let profile = ModelProfile::try_from((
                    profile,
                    provider.ok_or(CatalogError::ModelUnavailable)?,
                ))?;
                if !profile.capabilities.vision {
                    return Err(CatalogError::Unsuitable(
                        "That model can't see images. Choose one with the vision capability.",
                    ));
                }
                Some(id)
            }
            None => None,
        };
        self.update_settings(
            user_id,
            [(
                user_setting::Column::VisionModelProfileId,
                Expr::value(profile_id),
            )],
            now,
        )
        .await
    }

    /// Transcribes the owner's voice notes with `model_id` on the source named `source`, or turns
    /// transcription off with `None`. Only an enabled OpenAI-compatible source qualifies: the others
    /// have no transcription endpoint.
    pub(crate) async fn set_transcription_model(
        &self,
        user_id: UserId,
        choice: Option<(&str, &str)>,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        let (provider_id, model_id) = match choice {
            Some((source, model_id)) => {
                let model_id = model_id.trim();
                if model_id.is_empty()
                    || model_id.len() > MAX_TRANSCRIPTION_MODEL_ID
                    || model_id
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(CatalogError::Unsuitable("That isn't a valid model id."));
                }
                let provider = model_provider::Entity::find()
                    .filter(model_provider::Column::Name.eq(source))
                    .filter(model_provider::Column::Enabled.eq(1))
                    .one(&self.db)
                    .await?
                    .ok_or(CatalogError::Unsuitable(
                        "No enabled model source has that name.",
                    ))?;
                let id = provider.id;
                if ModelProvider::try_from(provider)?.kind != ProviderKind::OpenAiCompatible {
                    return Err(CatalogError::Unsuitable(
                        "Only an OpenAI-compatible source, such as Groq or OpenAI, can transcribe.",
                    ));
                }
                (Some(id), Some(model_id.to_owned()))
            }
            None => (None, None),
        };
        self.update_settings(
            user_id,
            [
                (
                    user_setting::Column::TranscriptionProviderId,
                    Expr::value(provider_id),
                ),
                (
                    user_setting::Column::TranscriptionModelId,
                    Expr::value(model_id),
                ),
            ],
            now,
        )
        .await
    }

    /// Sets columns of an active owner's settings.
    async fn update_settings<const N: usize>(
        &self,
        user_id: UserId,
        values: [(user_setting::Column, Expr); N],
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        let mut update = user_setting::Entity::update_many();
        for (column, value) in values {
            update = update.col_expr(column, value);
        }
        let result = update
            .col_expr(
                user_setting::Column::UpdatedAtUnix,
                Expr::value(now.timestamp()),
            )
            .filter(user_setting::Column::UserId.eq(user_id.as_i64()))
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .exec(&self.db)
            .await?;
        if result.rows_affected == 1 {
            Ok(())
        } else {
            Err(CatalogError::ModelUnavailable)
        }
    }

    pub(crate) async fn selectable_models(
        &self,
        user_id: UserId,
    ) -> Result<SelectableModels, CatalogError> {
        let user_id = user_id.as_i64();
        let settings = user_setting::Entity::find_by_id(user_id)
            .filter(user_setting::Column::UserId.in_subquery(active_user_ids()))
            .one(&self.db)
            .await?
            .ok_or(CatalogError::ModelUnavailable)?;
        let default = model_catalog_setting::Entity::find_by_id(1)
            .one(&self.db)
            .await?
            .map(|row| row.default_model_profile_id);
        let current_id = settings.selected_model_profile_id.or(default);
        let follows_default = settings.selected_model_profile_id.is_none();
        let rows = model_profile::Entity::find()
            .filter(model_profile::Column::Enabled.eq(1))
            .find_also_related(model_provider::Entity)
            .filter(model_provider::Column::Enabled.eq(1))
            .order_by_asc(model_profile::Column::Alias)
            .all(&self.db)
            .await?;
        let missing = self.unlisted_aliases().await?;
        let models = rows
            .into_iter()
            .map(|(profile, provider)| {
                let capabilities = capabilities_for(&profile);
                SelectableModel {
                    source: provider.expect("query filters on enabled provider").name,
                    model_id: profile.model_id,
                    unlisted: missing.contains(&profile.alias),
                    is_default: Some(profile.id) == default,
                    is_current: Some(profile.id) == current_id,
                    alias: profile.alias,
                    capabilities,
                }
            })
            .collect::<Vec<_>>();
        if models.is_empty() && default.is_some() {
            return Err(CatalogError::ModelUnavailable);
        }
        let selection_unavailable =
            !follows_default && !models.iter().any(|model| model.is_current);

        Ok(SelectableModels {
            models,
            follows_default,
            selection_unavailable,
        })
    }

    pub(crate) async fn add_provider(
        &self,
        actor: UserId,
        provider: &NewProvider,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.require_admin(actor).await?;
        insert_provider(&self.db, provider, now.timestamp()).await?;
        Ok(())
    }

    pub(crate) async fn add_model(
        &self,
        actor: UserId,
        model: &NewModelProfile,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.require_admin(actor).await?;
        let tx = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let provider_id = model_provider::Entity::find()
            .filter(model_provider::Column::Name.eq(&model.provider_name))
            .filter(model_provider::Column::Enabled.eq(1))
            .one(&tx)
            .await?
            .ok_or(CatalogError::NotFound)?
            .id;
        let profile_id = insert_profile(
            &tx,
            &model.alias,
            provider_id,
            &model.model_id,
            model.capabilities,
            i64::from(model.context_window),
            i64::from(model.max_output_tokens),
            now.timestamp(),
        )
        .await?;
        set_first_default(&tx, profile_id, now).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(crate) async fn set_default_model(
        &self,
        actor: UserId,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.require_admin(actor).await?;
        let now_unix = now.timestamp();
        let eligible = enabled_profile_ids(alias);
        let result = model_catalog_setting::Entity::update_many()
            .col_expr(
                model_catalog_setting::Column::DefaultModelProfileId,
                Expr::SubQuery(None, Box::new(eligible.clone().into())),
            )
            .col_expr(
                model_catalog_setting::Column::UpdatedAtUnix,
                Expr::value(now_unix),
            )
            .filter(model_catalog_setting::Column::Id.eq(1))
            .filter(Expr::exists(eligible))
            .exec(&self.db)
            .await?;

        if result.rows_affected == 1 {
            Ok(())
        } else {
            Err(CatalogError::NotFound)
        }
    }

    pub(crate) async fn disable_model(
        &self,
        actor: UserId,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.require_admin(actor).await?;
        let now_unix = now.timestamp();
        let default_ids = Query::select()
            .column(model_catalog_setting::Column::DefaultModelProfileId)
            .from(model_catalog_setting::Entity)
            .and_where(Expr::col(model_catalog_setting::Column::Id).eq(1))
            .to_owned();
        let result = model_profile::Entity::update_many()
            .col_expr(model_profile::Column::Enabled, Expr::value(0))
            .col_expr(model_profile::Column::UpdatedAtUnix, Expr::value(now_unix))
            .filter(model_profile::Column::Alias.eq(alias))
            .filter(model_profile::Column::Id.not_in_subquery(default_ids))
            .exec(&self.db)
            .await?;

        if result.rows_affected == 1 {
            Ok(())
        } else {
            Err(CatalogError::CannotDisableDefault)
        }
    }

    pub(crate) async fn disable_provider(
        &self,
        actor: UserId,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.require_admin(actor).await?;
        let now_unix = now.timestamp();
        let default_provider_ids = Query::select()
            .column((model_profile::Entity, model_profile::Column::ProviderId))
            .from(model_profile::Entity)
            .inner_join(
                model_catalog_setting::Entity,
                Expr::col((model_profile::Entity, model_profile::Column::Id)).equals((
                    model_catalog_setting::Entity,
                    model_catalog_setting::Column::DefaultModelProfileId,
                )),
            )
            .and_where(
                Expr::col((
                    model_catalog_setting::Entity,
                    model_catalog_setting::Column::Id,
                ))
                .eq(1),
            )
            .to_owned();
        let result = model_provider::Entity::update_many()
            .col_expr(model_provider::Column::Enabled, Expr::value(0))
            .col_expr(model_provider::Column::UpdatedAtUnix, Expr::value(now_unix))
            .filter(model_provider::Column::Name.eq(name))
            .filter(model_provider::Column::Id.not_in_subquery(default_provider_ids))
            .exec(&self.db)
            .await?;

        if result.rows_affected == 1 {
            Ok(())
        } else {
            Err(CatalogError::CannotDisableDefault)
        }
    }

    pub(crate) async fn list_providers(
        &self,
        actor: UserId,
    ) -> Result<Vec<ModelProvider>, CatalogError> {
        self.require_admin(actor).await?;
        let rows = model_provider::Entity::find()
            .order_by_asc(model_provider::Column::Name)
            .all(&self.db)
            .await?;

        rows.into_iter().map(ModelProvider::try_from).collect()
    }

    async fn unlisted_aliases(&self) -> Result<std::collections::HashSet<String>, CatalogError> {
        let rows = self
            .db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "
            SELECT p.alias FROM model_profiles p JOIN model_providers s ON s.id=p.provider_id
            JOIN model_discovery_cache c ON c.provider_name=s.name
            WHERE p.enabled=1 AND s.enabled=1 AND NOT EXISTS (
                SELECT 1 FROM json_each(c.models) m WHERE json_extract(m.value,'$.id')=p.model_id
            )",
            ))
            .await?;
        rows.iter().map(|r| Ok(r.try_get("", "alias")?)).collect()
    }

    pub(crate) async fn cached_candidates(
        &self,
        actor: UserId,
        source: &str,
    ) -> Result<Vec<discovery::Candidate>, CatalogError> {
        self.require_admin(actor).await?;
        Ok(cached(&self.db, source, actor)
            .await?
            .map(|list| list.models)
            .unwrap_or_default())
    }

    pub(crate) async fn browse(
        &self,
        actor: UserId,
        source: &str,
        force: bool,
        now: DateTime<Utc>,
    ) -> Result<BrowseResult, CatalogError> {
        self.require_admin(actor).await?;
        let provider = model_provider::Entity::find()
            .filter(model_provider::Column::Name.eq(source))
            .filter(model_provider::Column::Enabled.eq(1))
            .one(&self.db)
            .await?
            .ok_or(CatalogError::NotFound)?;
        let provider = ModelProvider::try_from(provider)?;
        let is_chatgpt = provider.kind == ProviderKind::ChatGpt;
        let scope = if is_chatgpt {
            format!("chatgpt/{}", actor.as_i64())
        } else {
            source.to_owned()
        };
        let lock = self.discovery.source(&scope).await;
        let started = std::time::Instant::now();
        let mut state = lock.lock().await;
        let previous = cached(&self.db, source, actor).await?;
        if let Some((when, reason)) = state.failure
            && (when >= started || (!force && when.elapsed().as_secs() < 60))
        {
            return BrowseResult::stale(previous, reason);
        }
        if let Some(list) = previous.as_ref()
            && (state.last_success.is_some_and(|when| when >= started)
                || (!force
                    && now.timestamp().saturating_sub(list.fetched_at) < discovery::FRESH_SECONDS))
        {
            return Ok(previous.expect("cached list checked above"));
        }
        let fetched = if is_chatgpt {
            super::chatgpt::models(&provider, actor).await
        } else {
            discovery::fetch(&provider).await
        };
        let models = match fetched {
            Ok(models) => models,
            Err(reason) => {
                state.failure = Some((std::time::Instant::now(), reason));
                return BrowseResult::stale(previous, reason);
            }
        };
        let encoded = serde_json::to_string(&models).expect("discovery record is serializable");
        let (sql, key) = if is_chatgpt {
            (
                "INSERT INTO chatgpt_model_cache(user_id,fetched_at,models) VALUES(?,?,?) ON CONFLICT(user_id) DO UPDATE SET fetched_at=excluded.fetched_at,models=excluded.models",
                actor.as_i64().into(),
            )
        } else {
            ("INSERT INTO model_discovery_cache(provider_name,fetched_at,models) VALUES(?,?,?)
             ON CONFLICT(provider_name) DO UPDATE SET fetched_at=excluded.fetched_at, models=excluded.models",
             source.into())
        };
        self.db
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                sql,
                [key, now.timestamp().into(), encoded.into()],
            ))
            .await?;
        state.failure = None;
        state.last_success = Some(std::time::Instant::now());
        Ok(BrowseResult {
            fetched_at: now.timestamp(),
            models,
            warning: None,
        })
    }

    pub(crate) async fn enable_choice(
        &self,
        actor: UserId,
        source: &str,
        choice: &str,
        alias: Option<&str>,
        options: Overrides,
        now: DateTime<Utc>,
    ) -> Result<String, CatalogError> {
        self.require_admin(actor).await?;
        let tx = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let provider = model_provider::Entity::find()
            .filter(model_provider::Column::Name.eq(source))
            .filter(model_provider::Column::Enabled.eq(1))
            .one(&tx)
            .await?
            .ok_or(CatalogError::NotFound)?;
        let snapshot = cached(&tx, source, actor)
            .await?
            .ok_or(CatalogError::Discovery("Browse this source first."))?;
        let mut matches = snapshot
            .models
            .iter()
            .filter(|model| model.id == choice || model.choice(source) == choice);
        let model =
            matches
                .next()
                .filter(|_| matches.next().is_none())
                .ok_or(CatalogError::Discovery(
                    "Choice changed or expired. Browse this source again.",
                ))?;
        let existing = model_profile::Entity::find()
            .filter(model_profile::Column::ProviderId.eq(provider.id))
            .filter(model_profile::Column::ModelId.eq(&model.id))
            .one(&tx)
            .await?;
        let alias = alias
            .map(str::to_owned)
            .or_else(|| existing.as_ref().map(|p| p.alias.clone()))
            .unwrap_or_else(|| {
                model.id.replace(
                    |c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.'),
                    "-",
                )
            });
        let context = options
            .context
            .or_else(|| {
                existing
                    .as_ref()
                    .and_then(|p| p.context_window.try_into().ok())
            })
            .or(model.context)
            .ok_or(CatalogError::Discovery(
                "Supply the model's verified context=<tokens>.",
            ))?;
        let output = options
            .output
            .or_else(|| {
                existing
                    .as_ref()
                    .and_then(|p| p.max_output_tokens.try_into().ok())
            })
            .or(model.output)
            .ok_or(CatalogError::Discovery(
                "Supply the model's verified output=<tokens>.",
            ))?;
        let caps = options
            .caps
            .or_else(|| existing.as_ref().map(capabilities_for))
            .unwrap_or(ModelCapabilities::parse(
                model.capabilities.as_deref().unwrap_or("text"),
            )?);
        let profile = NewModelProfile::new(&alias, source, &model.id, caps, context, output)?;
        let id = match existing {
            Some(existing)
                if existing.enabled != 0
                    && existing.alias == alias
                    && capabilities_for(&existing) == caps
                    && existing.context_window == i64::from(context)
                    && existing.max_output_tokens == i64::from(output) =>
            {
                existing.id
            }
            Some(_) => {
                return Err(CatalogError::Discovery(
                    "This source/model already has a profile. See /model catalog and select its enabled alias with /model set <alias>.",
                ));
            }
            None => {
                if model_profile::Entity::find()
                    .filter(model_profile::Column::Alias.eq(&alias))
                    .one(&tx)
                    .await?
                    .is_some()
                {
                    return Err(CatalogError::Discovery(
                        "Alias already exists. Choose a different alias.",
                    ));
                }
                insert_profile(
                    &tx,
                    &profile.alias,
                    provider.id,
                    &profile.model_id,
                    caps,
                    context.into(),
                    output.into(),
                    now.timestamp(),
                )
                .await?
            }
        };
        set_first_default(&tx, id, now).await?;
        let updated = user_setting::Entity::update_many()
            .col_expr(
                user_setting::Column::SelectedModelProfileId,
                Expr::value(id),
            )
            .col_expr(
                user_setting::Column::UpdatedAtUnix,
                Expr::value(now.timestamp()),
            )
            .filter(user_setting::Column::UserId.eq(actor.as_i64()))
            .filter(
                user_setting::Column::UserId.in_subquery(
                    user::Entity::find()
                        .select_only()
                        .column(user::Column::Id)
                        .filter(user::Column::Role.eq("admin"))
                        .filter(user::Column::Status.eq("active"))
                        .into_query(),
                ),
            )
            .exec(&tx)
            .await?;
        if updated.rows_affected != 1 {
            return Err(CatalogError::Forbidden);
        }
        tx.commit().await?;
        Ok(alias)
    }

    pub(crate) async fn list_models(
        &self,
        actor: UserId,
    ) -> Result<Vec<ModelProfile>, CatalogError> {
        self.require_admin(actor).await?;
        let rows = model_profile::Entity::find()
            .find_also_related(model_provider::Entity)
            .order_by_asc(model_profile::Column::Alias)
            .all(&self.db)
            .await?;

        rows.into_iter()
            .map(|(profile, provider)| {
                ModelProfile::try_from((profile, provider.ok_or(CatalogError::ModelUnavailable)?))
            })
            .collect()
    }

    pub(crate) async fn save_provider_key(
        &self,
        actor: UserId,
        name: &str,
        key: String,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.save_provider_key_with(actor, name, key, now, |id, key| {
            keyring::Entry::new(super::PROVIDER_KEY_SERVICE, id)?.set_password(key)
        })
        .await
    }

    async fn save_provider_key_with(
        &self,
        actor: UserId,
        name: &str,
        key: String,
        now: DateTime<Utc>,
        write: impl FnOnce(&str, &str) -> keyring::Result<()> + Send + 'static,
    ) -> Result<(), CatalogError> {
        self.require_admin(actor).await?;
        if key.is_empty() || key.len() > 2048 || !key.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(CatalogError::Discovery(
                "Enter a non-empty API key without whitespace.",
            ));
        }
        let tx = self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?;
        let row = model_provider::Entity::find()
            .filter(model_provider::Column::Name.eq(name))
            .filter(model_provider::Column::Enabled.eq(1))
            .one(&tx)
            .await?
            .ok_or(CatalogError::NotFound)?;
        if row.kind == "chatgpt" {
            return Err(CatalogError::Discovery(
                "Use Continue with ChatGPT instead of an API key.",
            ));
        }
        let id = row
            .credential_id
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        model_provider::Entity::update_many()
            .col_expr(
                model_provider::Column::CredentialId,
                Expr::value(id.clone()),
            )
            .col_expr(
                model_provider::Column::UpdatedAtUnix,
                Expr::value(now.timestamp()),
            )
            .filter(model_provider::Column::Id.eq(row.id))
            .exec(&tx)
            .await?;
        tokio::task::spawn_blocking(move || write(&id, &key))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(CatalogError::Discovery(
                "Unable to save the key. Unlock the OS credential store and retry.",
            ))?;
        tx.commit().await?;
        Ok(())
    }

    async fn require_admin(&self, actor: UserId) -> Result<(), CatalogError> {
        let actor = actor.as_i64();
        let authorized = user::Entity::find_by_id(actor)
            .filter(user::Column::Role.eq("admin"))
            .filter(user::Column::Status.eq("active"))
            .one(&self.db)
            .await?
            .is_some();

        if authorized {
            Ok(())
        } else {
            Err(CatalogError::Forbidden)
        }
    }
}

async fn insert_provider<C: sea_orm::ConnectionTrait>(
    db: &C,
    provider: &NewProvider,
    now_unix: i64,
) -> Result<i64, sea_orm::DbErr> {
    let result = model_provider::Entity::insert(model_provider::ActiveModel {
        name: Set(provider.name.clone()),
        kind: Set(provider.kind.as_str().to_owned()),
        base_url: Set(provider.base_url.as_str().to_owned()),
        api_key_env: Set(provider.api_key_env.clone()),
        enabled: Set(1),
        created_at_unix: Set(now_unix),
        updated_at_unix: Set(now_unix),
        ..Default::default()
    })
    .exec(db)
    .await?;
    Ok(result.last_insert_id)
}

fn enabled_profile_ids(alias: &str) -> SelectStatement {
    Query::select()
        .column((model_profile::Entity, model_profile::Column::Id))
        .from(model_profile::Entity)
        .inner_join(
            model_provider::Entity,
            Expr::col((model_provider::Entity, model_provider::Column::Id))
                .equals((model_profile::Entity, model_profile::Column::ProviderId)),
        )
        .and_where(Expr::col((model_profile::Entity, model_profile::Column::Alias)).eq(alias))
        .and_where(Expr::col((model_profile::Entity, model_profile::Column::Enabled)).eq(1))
        .and_where(Expr::col((model_provider::Entity, model_provider::Column::Enabled)).eq(1))
        .to_owned()
}

fn capabilities_for(profile: &model_profile::Model) -> ModelCapabilities {
    ModelCapabilities {
        tools: profile.supports_tools != 0,
        vision: profile.supports_vision != 0,
        structured_output: profile.supports_structured_output != 0,
        streaming: profile.supports_streaming != 0,
        parallel_tools: profile.supports_parallel_tools != 0,
        tool_choice: profile.supports_tool_choice != 0,
    }
}

async fn set_first_default(
    tx: &sea_orm::DatabaseTransaction,
    profile_id: i64,
    now: DateTime<Utc>,
) -> Result<(), sea_orm::DbErr> {
    tx.execute_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "INSERT INTO model_catalog_settings(id,default_model_profile_id,updated_at_unix)
         VALUES(1,?,?) ON CONFLICT(id) DO NOTHING",
        [profile_id.into(), now.timestamp().into()],
    ))
    .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn insert_profile<C: sea_orm::ConnectionTrait>(
    db: &C,
    alias: &str,
    provider_id: i64,
    model_id: &str,
    capabilities: ModelCapabilities,
    context_window: i64,
    max_output_tokens: i64,
    now_unix: i64,
) -> Result<i64, sea_orm::DbErr> {
    let result = model_profile::Entity::insert(model_profile::ActiveModel {
        alias: Set(alias.to_owned()),
        provider_id: Set(provider_id),
        model_id: Set(model_id.to_owned()),
        supports_tools: Set(i64::from(capabilities.tools)),
        supports_vision: Set(i64::from(capabilities.vision)),
        supports_structured_output: Set(i64::from(capabilities.structured_output)),
        supports_streaming: Set(i64::from(capabilities.streaming)),
        supports_parallel_tools: Set(i64::from(capabilities.parallel_tools)),
        supports_tool_choice: Set(i64::from(capabilities.tool_choice)),
        context_window: Set(context_window),
        max_output_tokens: Set(max_output_tokens),
        enabled: Set(1),
        created_at_unix: Set(now_unix),
        updated_at_unix: Set(now_unix),
        ..Default::default()
    })
    .exec(db)
    .await?;
    Ok(result.last_insert_id)
}

impl TryFrom<model_provider::Model> for ModelProvider {
    type Error = CatalogError;

    fn try_from(row: model_provider::Model) -> Result<Self, Self::Error> {
        Ok(Self {
            name: row.name,
            kind: ProviderKind::try_from(row.kind.as_str())?,
            base_url: Url::parse(&row.base_url).map_err(|_| ModelConfigError::BaseUrl)?,
            api_key_env: row.api_key_env,
            credential_id: row.credential_id,
            enabled: row.enabled != 0,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectableModel {
    pub(crate) source: String,
    pub(crate) model_id: String,
    pub(crate) unlisted: bool,
    pub(crate) alias: String,
    pub(crate) capabilities: ModelCapabilities,
    pub(crate) is_default: bool,
    pub(crate) is_current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectableModels {
    pub(crate) models: Vec<SelectableModel>,
    pub(crate) follows_default: bool,
    pub(crate) selection_unavailable: bool,
}

impl TryFrom<(model_profile::Model, model_provider::Model)> for ModelProfile {
    type Error = CatalogError;

    fn try_from(
        (profile, provider): (model_profile::Model, model_provider::Model),
    ) -> Result<Self, Self::Error> {
        let capabilities = capabilities_for(&profile);
        Ok(Self {
            alias: profile.alias,
            provider: provider.try_into()?,
            model_id: profile.model_id,
            capabilities,
            context_window: required_u32("context_window", profile.context_window)?,
            max_output_tokens: required_u32("max_output_tokens", profile.max_output_tokens)?,
            enabled: profile.enabled != 0,
        })
    }
}

fn required_u32(field: &'static str, value: i64) -> Result<u32, CatalogError> {
    value
        .try_into()
        .map_err(|_| CatalogError::InvalidStoredValue(field))
}

#[derive(Debug, Error)]
pub(crate) enum CatalogError {
    #[error("{0}")]
    DiscoveryUnavailable(&'static str),
    #[error("{0}")]
    Discovery(&'static str),
    #[error("model catalog database operation failed")]
    Database(#[from] sea_orm::DbErr),

    #[error(transparent)]
    InvalidConfiguration(#[from] ModelConfigError),

    #[error("model catalog has no active default model")]
    NoDefaultModel,

    #[error("model catalog entry was not found")]
    NotFound,

    #[error("selected model is unavailable")]
    ModelUnavailable,

    #[error("model catalog operation requires an active administrator")]
    Forbidden,

    #[error("the default model cannot be disabled")]
    CannotDisableDefault,

    #[error("stored model catalog field {0} is invalid")]
    InvalidStoredValue(&'static str),

    /// A model or source that can't do what it was chosen for; the text says why, for the owner.
    #[error("{0}")]
    Unsuitable(&'static str),
}

/// The models an owner lets see their photos and hear their voice notes. Each is `None` while
/// unchosen, and also once it has been disabled or can no longer do the job.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MediaModels {
    pub(crate) vision: Option<ModelProfile>,
    pub(crate) transcription: Option<Transcriber>,
}

/// A speech-to-text model: an OpenAI-compatible source and the model id it knows it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Transcriber {
    pub(crate) provider: ModelProvider,
    pub(crate) model_id: String,
}

/// The longest model id a transcriber may be given.
const MAX_TRANSCRIPTION_MODEL_ID: usize = 128;

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use reqwest::Url;
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        config::InitialModelSettings, identity::IdentityStore, storage::connect_with_options,
        transport::test_principal,
    };

    use super::{
        CatalogError, MediaModels, ModelCapabilities, ModelCatalogStore, NewModelProfile,
        NewProvider, ProviderKind,
    };

    #[tokio::test]
    async fn discovery_shares_refresh_and_keeps_approved_models_after_outage_or_removal() {
        use super::Overrides;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::{
            Mock, MockServer, Request, ResponseTemplate,
            matchers::{method, path},
        };
        let (_dir, catalog, admin, member) = test_catalog().await;
        let server = MockServer::start().await;
        let calls = AtomicUsize::new(0);
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                move |_: &Request| match calls.fetch_add(1, Ordering::SeqCst) {
                    0 => ResponseTemplate::new(200)
                        .set_delay(std::time::Duration::from_millis(70))
                        .set_body_json(serde_json::json!({"data":[{"id":"org/example"}]})),
                    1 => ResponseTemplate::new(429),
                    _ => ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[]})),
                },
            )
            .expect(3)
            .mount(&server)
            .await;
        let provider = NewProvider::new(
            "fixture",
            ProviderKind::OpenAiCompatible,
            Url::parse(&format!("{}/v1", server.uri())).unwrap(),
            None,
        )
        .unwrap();
        let now = timestamp();
        catalog
            .add_provider(admin.id, &provider, now)
            .await
            .unwrap();
        assert!(matches!(
            catalog.browse(member.id, "fixture", true, now).await,
            Err(CatalogError::Forbidden)
        ));
        let (a, b) = tokio::join!(
            catalog.browse(admin.id, "fixture", true, now),
            catalog.browse(admin.id, "fixture", true, now)
        );
        let a = a.unwrap();
        assert_eq!(a.models[0].id, b.unwrap().models[0].id);
        let choice = a.models[0].choice("fixture");
        let restarted = ModelCatalogStore::new(catalog.pool.clone());
        let suggestions = restarted
            .cached_candidates(admin.id, "fixture")
            .await
            .unwrap();
        assert_eq!(suggestions[0].choice("fixture"), choice);
        assert!(
            restarted
                .cached_candidates(admin.id, "default")
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            restarted.cached_candidates(member.id, "fixture").await,
            Err(CatalogError::Forbidden)
        ));
        assert_eq!(
            restarted
                .browse(admin.id, "fixture", false, now)
                .await
                .unwrap()
                .fetched_at,
            now.timestamp()
        );
        let enable = |actor, limits| {
            catalog.enable_choice(actor, "fixture", &choice, Some("fixture-chat"), limits, now)
        };
        let limits = || Overrides {
            context: Some(32768),
            output: Some(4096),
            caps: None,
        };
        assert!(matches!(
            enable(member.id, limits()).await,
            Err(CatalogError::Forbidden)
        ));
        assert!(enable(admin.id, Overrides::default()).await.is_err());
        assert_eq!(
            catalog.model_for_user(admin.id).await.unwrap().alias,
            "default"
        );
        enable(admin.id, limits()).await.unwrap();
        enable(admin.id, limits()).await.unwrap();
        assert_eq!(
            catalog.model_for_user(member.id).await.unwrap().alias,
            "default"
        );
        assert_eq!(catalog.default_model().await.unwrap().alias, "default");
        let later = now + chrono::TimeDelta::hours(1);
        let stale = catalog
            .browse(admin.id, "fixture", false, later)
            .await
            .unwrap();
        assert!(stale.warning.is_some());
        assert_eq!(stale.fetched_at, now.timestamp());
        assert_eq!(stale.models.len(), 1);
        let refreshed = catalog
            .browse(admin.id, "fixture", true, later)
            .await
            .unwrap();
        assert!(refreshed.models.is_empty() && refreshed.warning.is_none());
        assert!(enable(admin.id, limits()).await.is_err());
        let active = catalog.model_for_user(admin.id).await.unwrap();
        assert_eq!(active.provider.name, "fixture");
        assert_eq!(active.model_id, "org/example");
        assert!(
            catalog
                .selectable_models(admin.id)
                .await
                .unwrap()
                .models
                .iter()
                .any(|m| m.alias == "fixture-chat" && m.unlisted && m.is_current)
        );
    }

    #[tokio::test]
    async fn openrouter_is_discoverable_without_replacing_the_initial_provider_or_reenabling_itself()
     {
        let (_dir, catalog, admin, _) = test_catalog().await;
        let initial = catalog.default_model().await.unwrap();
        catalog.ensure_openrouter_source(timestamp()).await.unwrap();
        catalog.ensure_openrouter_source(timestamp()).await.unwrap();
        let providers = catalog.list_providers(admin.id).await.unwrap();
        assert_eq!(providers.len(), 2);
        let router = providers.iter().find(|p| p.name == "openrouter").unwrap();
        assert!(router.enabled);
        assert_eq!(router.kind, ProviderKind::OpenRouter);
        assert_eq!(router.api_key_env.as_deref(), Some("OPENROUTER_API_KEY"));
        assert_eq!(catalog.model_for_user(admin.id).await.unwrap(), initial);
        catalog
            .disable_provider(admin.id, "openrouter", timestamp())
            .await
            .unwrap();
        catalog.ensure_openrouter_source(timestamp()).await.unwrap();
        assert!(
            !catalog
                .list_providers(admin.id)
                .await
                .unwrap()
                .iter()
                .find(|p| p.name == "openrouter")
                .unwrap()
                .enabled
        );
    }

    #[tokio::test]
    async fn api_key_sources_are_offered_once_without_duplicating_a_custom_source() {
        let (_dir, catalog, admin, _) = test_catalog().await;
        let custom = NewProvider::new(
            "fast",
            ProviderKind::OpenAiCompatible,
            Url::parse("https://api.groq.com/openai/v1/").unwrap(),
            None,
        )
        .unwrap();
        catalog
            .add_provider(admin.id, &custom, timestamp())
            .await
            .unwrap();
        catalog.ensure_api_key_sources(timestamp()).await.unwrap();
        let providers = catalog.list_providers(admin.id).await.unwrap();
        assert!(providers.iter().all(|p| p.name != "groq"));
        assert!(providers.iter().any(|p| p.name == "gemini"));

        let (_dir, catalog, admin, _) = test_catalog().await;
        catalog.ensure_api_key_sources(timestamp()).await.unwrap();
        catalog.ensure_api_key_sources(timestamp()).await.unwrap();
        let providers = catalog.list_providers(admin.id).await.unwrap();
        for (name, key_env) in [("groq", "GROQ_API_KEY"), ("gemini", "GEMINI_API_KEY")] {
            let found: Vec<_> = providers.iter().filter(|p| p.name == name).collect();
            assert_eq!(found.len(), 1, "{name} is added once");
            assert_eq!(found[0].kind, ProviderKind::OpenAiCompatible);
            assert_eq!(found[0].api_key_env.as_deref(), Some(key_env));
            assert!(found[0].enabled);
        }
    }

    #[tokio::test]
    async fn openrouter_setup_respects_a_custom_name_and_key() {
        let (_dir, catalog, admin, _) = test_catalog().await;
        let existing = NewProvider::new(
            "router",
            ProviderKind::OpenRouter,
            Url::parse("https://openrouter.ai/api/v1/").unwrap(),
            Some("CUSTOM_KEY".into()),
        )
        .unwrap();
        catalog
            .add_provider(admin.id, &existing, timestamp())
            .await
            .unwrap();
        catalog.ensure_openrouter_source(timestamp()).await.unwrap();
        let providers = catalog.list_providers(admin.id).await.unwrap();
        assert_eq!(providers.len(), 2);
        assert!(
            providers
                .iter()
                .any(|p| p.name == "router" && p.api_key_env == existing.api_key_env)
        );
    }

    #[tokio::test]
    async fn private_setup_authorizes_validates_and_publishes_only_a_vault_reference() {
        let (_dir, catalog, admin, member) = test_catalog().await;
        let now = timestamp();
        let name = "default";
        let rejected = |_: &str, _: &str| panic!("vault should not be called");
        assert!(matches!(
            catalog
                .save_provider_key_with(member.id, name, "foo".into(), now, rejected)
                .await,
            Err(CatalogError::Forbidden)
        ));
        assert!(
            catalog
                .save_provider_key_with(admin.id, name, "bad key".into(), now, rejected)
                .await
                .is_err()
        );
        assert!(
            catalog
                .save_provider_key_with(admin.id, name, "valid".into(), now, |_, _| Err(
                    keyring::Error::NoEntry
                ))
                .await
                .is_err()
        );
        let provider = catalog.default_model().await.unwrap().provider;
        assert!(provider.credential_id.is_none());
        assert_eq!(
            provider
                .api_key(|_| Some("existing".into()))
                .await
                .unwrap()
                .as_deref(),
            Some("existing")
        );
        catalog
            .save_provider_key_with(admin.id, name, "example".into(), now, |id, key| {
                assert!(uuid::Uuid::parse_str(id).is_ok());
                assert_eq!(key, "example");
                Ok(())
            })
            .await
            .unwrap();
        let slot = catalog
            .default_model()
            .await
            .unwrap()
            .provider
            .credential_id
            .unwrap();
        catalog
            .save_provider_key_with(admin.id, name, "replacement".into(), now, move |id, key| {
                assert_eq!(id, slot);
                assert_eq!(key, "replacement");
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn migrated_openrouter_name_resolves_in_browse_and_keeps_the_selected_model() {
        use sea_orm::{ConnectionTrait, TransactionTrait};
        let (_dir, catalog, admin, _) = test_catalog().await;
        catalog.db.execute_unprepared("
            UPDATE model_providers SET kind='openrouter',base_url='https://openrouter.ai/api/v1/',credential_id='saved-slot' WHERE name='default';
            INSERT INTO model_discovery_cache VALUES ('default', 1, '[]');
        ").await.unwrap();
        let tx = catalog.db.begin().await.unwrap();
        tx.execute_unprepared(include_str!(
            "../../migrations/0029_name_initial_openrouter_source.sql"
        ))
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let model = catalog.model_for_user(admin.id).await.unwrap();
        assert_eq!(model.alias, "default");
        assert_eq!(model.provider.name, "openrouter");
        assert_eq!(model.provider.credential_id.as_deref(), Some("saved-slot"));
        let now = chrono::DateTime::from_timestamp(2, 0).unwrap();
        let catalog_page = catalog
            .browse(admin.id, "openrouter", false, now)
            .await
            .unwrap();
        assert_eq!(catalog_page.fetched_at, 1);
        assert_eq!(
            catalog.list_providers(admin.id).await.unwrap(),
            vec![model.provider]
        );
    }

    #[tokio::test]
    async fn exact_cached_model_id_needs_no_alias_and_can_be_selected_again() {
        use sea_orm::ConnectionTrait;
        let (_dir, catalog, admin, _) = test_catalog().await;
        catalog.ensure_openrouter_source(timestamp()).await.unwrap();
        catalog.db.execute_unprepared(r#"INSERT INTO model_discovery_cache VALUES ('openrouter',1,
            '[{"id":"google/gemma-4-31b-it:free","context":262144,"output":32768,"capabilities":"text"}]')"#).await.unwrap();
        for _ in 0..2 {
            let alias = catalog
                .enable_choice(
                    admin.id,
                    "openrouter",
                    "google/gemma-4-31b-it:free",
                    None,
                    Default::default(),
                    timestamp(),
                )
                .await
                .unwrap();
            assert_eq!(alias, "google-gemma-4-31b-it-free");
            let selected = catalog.model_for_user(admin.id).await.unwrap();
            assert_eq!(selected.alias, alias);
            assert_eq!(selected.model_id, "google/gemma-4-31b-it:free");
        }
    }

    #[tokio::test]
    async fn initializes_empty_catalog_once() {
        let (_directory, catalog, _admin, _member) = test_catalog().await;
        let first = catalog
            .default_model()
            .await
            .expect("default model should load");
        catalog
            .initialize(
                Some(&settings("different-model", ProviderKind::OpenRouter)),
                timestamp(),
            )
            .await
            .expect("second initialization should be ignored");
        let second = catalog
            .default_model()
            .await
            .expect("default model should load");

        assert_eq!(first.alias, "default");
        assert_eq!(first.model_id, "local-model");
        assert_eq!(first.provider.kind, ProviderKind::OpenAiCompatible);
        assert_eq!(first.provider.api_key_env.as_deref(), Some("LLM_API_KEY"));
        assert!(!format!("{first:?}").contains("secret"));
        assert_eq!(first, second);
    }

    async fn empty_catalog() -> (tempfile::TempDir, ModelCatalogStore, crate::identity::User) {
        let directory = crate::test_folders::tempdir().expect("temp directory should be created");
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options)
            .await
            .expect("database should connect");
        let owner = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("owner"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let catalog = ModelCatalogStore::new(pool);

        catalog.initialize(None, timestamp()).await.unwrap();
        (directory, catalog, owner)
    }

    #[tokio::test]
    async fn manual_model_add_sets_only_the_first_default() {
        let (_dir, catalog, owner) = empty_catalog().await;
        catalog.ensure_chatgpt_source(timestamp()).await.unwrap();
        for alias in ["first", "second"] {
            let model = NewModelProfile::new(
                alias,
                "chatgpt",
                alias,
                ModelCapabilities::default(),
                8192,
                2048,
            )
            .unwrap();
            catalog
                .add_model(owner.id, &model, timestamp())
                .await
                .unwrap();
            assert_eq!(catalog.default_model().await.unwrap().alias, "first");
            assert_eq!(
                catalog.model_for_user(owner.id).await.unwrap().alias,
                "first"
            );
        }
        catalog
            .set_default_model(owner.id, "second", timestamp())
            .await
            .unwrap();
        assert_eq!(
            catalog.model_for_user(owner.id).await.unwrap().alias,
            "second"
        );
    }

    #[tokio::test]
    async fn new_installation_can_offer_chatgpt_before_a_default_model_is_chosen() {
        use sea_orm::EntityTrait;
        let (_dir, catalog, owner) = empty_catalog().await;
        catalog.ensure_chatgpt_source(timestamp()).await.unwrap();
        catalog.ensure_chatgpt_source(timestamp()).await.unwrap();
        let row = super::model_provider::Entity::find()
            .one(&catalog.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.kind, "chatgpt");
        assert!(uuid::Uuid::parse_str(&row.credential_id.unwrap()).is_ok());
        assert!(
            catalog
                .selectable_models(owner.id)
                .await
                .unwrap()
                .models
                .is_empty()
        );
        sqlx::query("INSERT INTO chatgpt_model_cache VALUES (?,0,?)")
            .bind(owner.id.as_i64())
            .bind(r#"[{"id":"test","context":16000,"output":2000,"capabilities":"text,tools"}]"#)
            .execute(&catalog.pool)
            .await
            .unwrap();
        catalog
            .enable_choice(
                owner.id,
                "chatgpt",
                "test",
                None,
                super::Overrides::default(),
                timestamp(),
            )
            .await
            .unwrap();
        let selected = catalog.model_for_user(owner.id).await.unwrap();
        assert_eq!(selected.provider.kind, ProviderKind::ChatGpt);
        assert_eq!(selected.model_id, "test");
    }

    #[tokio::test]
    async fn administrator_manages_provider_and_default_model() {
        let (_directory, catalog, admin, _member) = test_catalog().await;
        let provider = NewProvider::new(
            "openrouter",
            ProviderKind::OpenRouter,
            Url::parse("https://openrouter.ai/api/v1").expect("URL should parse"),
            Some("OPENROUTER_API_KEY".to_owned()),
        )
        .expect("provider should be valid");
        catalog
            .add_provider(admin.id, &provider, timestamp())
            .await
            .expect("provider should be added");
        let model = NewModelProfile::new(
            "companion",
            "openrouter",
            "anthropic/claude-sonnet",
            ModelCapabilities::parse("text,tools,vision").expect("capabilities should parse"),
            200_000,
            8_192,
        )
        .expect("model should be valid");
        catalog
            .add_model(admin.id, &model, timestamp())
            .await
            .expect("model should be added");
        catalog
            .set_default_model(admin.id, "companion", timestamp())
            .await
            .expect("default should change");
        catalog
            .disable_model(admin.id, "default", timestamp())
            .await
            .expect("old default should disable");
        catalog
            .disable_provider(admin.id, "default", timestamp())
            .await
            .expect("unused provider should disable");

        let selected = catalog
            .default_model()
            .await
            .expect("default model should load");
        assert_eq!(selected.alias, "companion");
        assert!(selected.capabilities.tools);
        assert!(selected.capabilities.vision);
        assert_eq!(catalog.list_providers(admin.id).await.unwrap().len(), 2);
        assert_eq!(catalog.list_models(admin.id).await.unwrap().len(), 2);
        assert!(
            !catalog
                .list_providers(admin.id)
                .await
                .unwrap()
                .into_iter()
                .find(|provider| provider.name == "default")
                .unwrap()
                .enabled
        );
    }

    #[tokio::test]
    async fn member_cannot_manage_catalog_or_disable_default() {
        let (_directory, catalog, admin, member) = test_catalog().await;
        let provider = NewProvider::new(
            "other",
            ProviderKind::OpenAiCompatible,
            Url::parse("http://localhost:1234/v1").expect("URL should parse"),
            None,
        )
        .expect("provider should be valid");

        let forbidden = catalog
            .add_provider(member.id, &provider, timestamp())
            .await
            .expect_err("member should not manage catalog");
        let default_disable = catalog
            .disable_model(admin.id, "default", timestamp())
            .await
            .expect_err("default should not disable");

        assert!(matches!(forbidden, CatalogError::Forbidden));
        assert!(matches!(
            default_disable,
            CatalogError::CannotDisableDefault
        ));
    }

    #[tokio::test]
    async fn user_follows_default_until_selection_is_pinned_or_reset() {
        let (_directory, catalog, admin, member) = test_catalog().await;
        add_model(&catalog, admin.id, "alternate", "alternate-model").await;

        assert_eq!(
            catalog.model_for_user(member.id).await.unwrap().alias,
            "default"
        );
        catalog
            .select_model(member.id, "default", timestamp())
            .await
            .expect("member should pin current default");
        catalog
            .set_default_model(admin.id, "alternate", timestamp())
            .await
            .expect("administrator should change default");

        assert_eq!(
            catalog.model_for_user(admin.id).await.unwrap().alias,
            "alternate"
        );
        assert_eq!(
            catalog.model_for_user(member.id).await.unwrap().alias,
            "default"
        );
        let pinned = catalog.selectable_models(member.id).await.unwrap();
        assert!(!pinned.follows_default);
        assert!(!pinned.selection_unavailable);
        assert!(
            pinned
                .models
                .iter()
                .any(|model| model.alias == "default" && model.is_current && !model.is_default)
        );

        catalog
            .reset_model_selection(member.id, timestamp())
            .await
            .expect("member should reset selection");
        let reset = catalog.selectable_models(member.id).await.unwrap();

        assert_eq!(
            catalog.model_for_user(member.id).await.unwrap().alias,
            "alternate"
        );
        assert!(reset.follows_default);
        assert!(
            reset
                .models
                .iter()
                .any(|model| model.alias == "alternate" && model.is_current && model.is_default)
        );
    }

    #[tokio::test]
    async fn unavailable_explicit_selection_never_falls_back() {
        let (_directory, catalog, admin, member) = test_catalog().await;
        add_model(&catalog, admin.id, "alternate", "alternate-model").await;
        catalog
            .select_model(member.id, "alternate", timestamp())
            .await
            .expect("member should select model");
        catalog
            .disable_model(admin.id, "alternate", timestamp())
            .await
            .expect("administrator should disable non-default model");

        let error = catalog
            .model_for_user(member.id)
            .await
            .expect_err("disabled selection should not fall back");
        let available = catalog.selectable_models(member.id).await.unwrap();
        let unknown = catalog
            .select_model(member.id, "missing", timestamp())
            .await
            .expect_err("unknown alias should not be selected");

        assert!(matches!(error, CatalogError::ModelUnavailable));
        assert!(matches!(unknown, CatalogError::ModelUnavailable));
        assert!(available.selection_unavailable);
        assert!(!available.follows_default);
        assert_eq!(available.models.len(), 1);
        assert_eq!(available.models[0].alias, "default");
        assert!(!available.models[0].is_current);
    }

    #[tokio::test]
    async fn disabled_provider_and_user_cannot_be_selected_or_resolved() {
        let (_directory, catalog, admin, member) = test_catalog().await;
        let provider = NewProvider::new(
            "other",
            ProviderKind::OpenAiCompatible,
            Url::parse("http://localhost:1234/v1").expect("URL should parse"),
            None,
        )
        .expect("provider should be valid");
        catalog
            .add_provider(admin.id, &provider, timestamp())
            .await
            .expect("provider should be added");
        let model = NewModelProfile::new(
            "other",
            "other",
            "other-model",
            ModelCapabilities::default(),
            8_192,
            2_048,
        )
        .expect("model should be valid");
        catalog
            .add_model(admin.id, &model, timestamp())
            .await
            .expect("model should be added");
        catalog
            .disable_provider(admin.id, "other", timestamp())
            .await
            .expect("unused provider should disable");

        let unavailable = catalog
            .select_model(member.id, "other", timestamp())
            .await
            .expect_err("disabled provider model should not be selected");
        let available = catalog.selectable_models(member.id).await.unwrap();
        IdentityStore::new(catalog.pool.clone())
            .disable_user(admin.id, member.id, timestamp())
            .await
            .expect("member should disable");
        let disabled_selection = catalog
            .select_model(member.id, "default", timestamp())
            .await
            .expect_err("disabled user should not select a model");
        let disabled_resolution = catalog
            .model_for_user(member.id)
            .await
            .expect_err("disabled user should not resolve a model");

        assert!(matches!(unavailable, CatalogError::ModelUnavailable));
        assert!(available.models.iter().all(|model| model.alias != "other"));
        assert!(matches!(disabled_selection, CatalogError::ModelUnavailable));
        assert!(matches!(
            disabled_resolution,
            CatalogError::ModelUnavailable
        ));
    }

    #[tokio::test]
    async fn only_a_model_that_can_see_images_is_allowed_photos() {
        let (_directory, catalog, admin, member) = test_catalog().await;
        let seeing = ModelCapabilities {
            vision: true,
            ..ModelCapabilities::default()
        };
        let model = NewModelProfile::new("eyes", "default", "eyes-model", seeing, 8_192, 2_048)
            .expect("model should be valid");
        catalog
            .add_model(admin.id, &model, timestamp())
            .await
            .expect("model should be added");

        let blind = catalog
            .set_vision_model(member.id, Some("default"), timestamp())
            .await
            .expect_err("a model without vision should be refused");
        let unknown = catalog
            .set_vision_model(member.id, Some("missing"), timestamp())
            .await
            .expect_err("an unknown alias should be refused");
        catalog
            .set_vision_model(member.id, Some("eyes"), timestamp())
            .await
            .expect("a vision model should be allowed");
        let chosen = catalog.media_models(member.id).await.unwrap();

        assert!(matches!(blind, CatalogError::Unsuitable(_)));
        assert!(matches!(unknown, CatalogError::Unsuitable(_)));
        assert_eq!(
            chosen.vision.map(|profile| profile.alias),
            Some("eyes".to_owned())
        );
        assert_eq!(
            catalog.media_models(admin.id).await.unwrap(),
            MediaModels::default(),
            "one owner's choice is not another's"
        );

        catalog
            .disable_model(admin.id, "eyes", timestamp())
            .await
            .expect("model should disable");
        assert_eq!(
            catalog.media_models(member.id).await.unwrap().vision,
            None,
            "a disabled model no longer sees photos"
        );
        catalog
            .set_vision_model(member.id, None, timestamp())
            .await
            .expect("photos should turn off");
        assert_eq!(
            catalog.media_models(member.id).await.unwrap(),
            MediaModels::default()
        );
    }

    #[tokio::test]
    async fn only_an_openai_compatible_source_transcribes_voice_notes() {
        let (_directory, catalog, admin, member) = test_catalog().await;
        let router = NewProvider::new(
            "router",
            ProviderKind::OpenRouter,
            Url::parse("https://openrouter.ai/api/v1").expect("URL should parse"),
            None,
        )
        .expect("provider should be valid");
        catalog
            .add_provider(admin.id, &router, timestamp())
            .await
            .expect("provider should be added");

        let wrong_kind = catalog
            .set_transcription_model(member.id, Some(("router", "whisper-1")), timestamp())
            .await
            .expect_err("OpenRouter has no transcription endpoint");
        let bad_id = catalog
            .set_transcription_model(member.id, Some(("default", "two words")), timestamp())
            .await
            .expect_err("a model id has no spaces");
        let unknown = catalog
            .set_transcription_model(member.id, Some(("missing", "whisper-1")), timestamp())
            .await
            .expect_err("an unknown source should be refused");
        catalog
            .set_transcription_model(member.id, Some(("default", "whisper-1")), timestamp())
            .await
            .expect("an OpenAI-compatible source should transcribe");
        let chosen = catalog
            .media_models(member.id)
            .await
            .unwrap()
            .transcription
            .expect("transcription should be on");

        assert!(matches!(wrong_kind, CatalogError::Unsuitable(_)));
        assert!(matches!(bad_id, CatalogError::Unsuitable(_)));
        assert!(matches!(unknown, CatalogError::Unsuitable(_)));
        assert_eq!(chosen.provider.name, "default");
        assert_eq!(chosen.model_id, "whisper-1");

        catalog
            .set_transcription_model(member.id, None, timestamp())
            .await
            .expect("voice notes should turn off");
        assert_eq!(
            catalog.media_models(member.id).await.unwrap().transcription,
            None
        );
    }

    async fn test_catalog() -> (
        tempfile::TempDir,
        ModelCatalogStore,
        crate::identity::User,
        crate::identity::User,
    ) {
        let directory = crate::test_folders::tempdir().expect("temp directory should be created");
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options)
            .await
            .expect("database should connect");
        let identities = IdentityStore::new(pool.clone());
        let admin = identities
            .bootstrap_admin(&test_principal("1"), chrono_tz::UTC, timestamp())
            .await
            .expect("admin should bootstrap");
        let invite = identities
            .create_invite(admin.id, timestamp())
            .await
            .expect("invite should be created");
        let member = identities
            .redeem_invite(
                &test_principal("2"),
                &invite.token,
                chrono_tz::UTC,
                timestamp(),
            )
            .await
            .expect("member should register");
        let catalog = ModelCatalogStore::new(pool);
        catalog
            .initialize(
                Some(&settings("local-model", ProviderKind::OpenAiCompatible)),
                timestamp(),
            )
            .await
            .expect("catalog should initialize");

        (directory, catalog, admin, member)
    }

    async fn add_model(
        catalog: &ModelCatalogStore,
        actor: crate::identity::UserId,
        alias: &str,
        model_id: &str,
    ) {
        let model = NewModelProfile::new(
            alias,
            "default",
            model_id,
            ModelCapabilities::default(),
            8_192,
            2_048,
        )
        .expect("model should be valid");
        catalog
            .add_model(actor, &model, timestamp())
            .await
            .expect("model should be added");
    }

    fn settings(model: &str, provider_kind: ProviderKind) -> InitialModelSettings {
        InitialModelSettings {
            provider_kind,
            base_url: Url::parse("http://localhost:8080/v1").expect("URL should parse"),
            api_key_env: Some("LLM_API_KEY".to_owned()),
            model: model.to_owned(),
            context_window: 8_192,
            max_output_tokens: 2_048,
            capabilities: ModelCapabilities::default(),
        }
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0)
            .single()
            .expect("timestamp should be valid")
    }
}
