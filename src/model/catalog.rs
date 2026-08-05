use chrono::{DateTime, Utc};
use reqwest::Url;
use sqlx::SqlitePool;
use thiserror::Error;

use crate::{config::InitialModelSettings, identity::UserId};

use super::{
    ModelCapabilities, ModelConfigError, ModelProfile, ModelProvider, NewModelProfile, NewProvider,
    ProviderKind,
};

const INITIAL_PROVIDER_NAME: &str = "default";
const INITIAL_MODEL_ALIAS: &str = "default";

#[derive(Clone, Debug)]
pub(crate) struct ModelCatalogStore {
    pool: SqlitePool,
}

impl ModelCatalogStore {
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    pub(crate) async fn initialize(
        &self,
        settings: Option<&InitialModelSettings>,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let configured =
            sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM model_catalog_settings"#)
                .fetch_one(&mut *transaction)
                .await?;

        if configured > 0 {
            transaction.commit().await?;
            return Ok(());
        }

        let settings = settings.ok_or(CatalogError::InitialConfigurationMissing)?;
        let initial_provider = NewProvider::new(
            INITIAL_PROVIDER_NAME,
            settings.provider_kind,
            settings.base_url.clone(),
            settings.api_key_env.clone(),
        )?;
        let kind = initial_provider.kind.as_str();
        let base_url = initial_provider.base_url.as_str();
        let api_key_env = initial_provider.api_key_env;
        let capabilities = settings.capabilities;
        let now_unix = now.timestamp();
        let provider = sqlx::query!(
            r#"
            INSERT INTO model_providers (
                name, kind, base_url, api_key_env, enabled, created_at_unix, updated_at_unix
            )
            VALUES (?, ?, ?, ?, 1, ?, ?)
            "#,
            INITIAL_PROVIDER_NAME,
            kind,
            base_url,
            api_key_env,
            now_unix,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        let provider_id = provider.last_insert_rowid();
        let profile = sqlx::query!(
            r#"
            INSERT INTO model_profiles (
                alias,
                provider_id,
                model_id,
                supports_tools,
                supports_vision,
                supports_structured_output,
                supports_streaming,
                supports_parallel_tools,
                supports_tool_choice,
                context_window,
                max_output_tokens,
                enabled,
                created_at_unix,
                updated_at_unix
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
            "#,
            INITIAL_MODEL_ALIAS,
            provider_id,
            settings.model,
            capabilities.tools,
            capabilities.vision,
            capabilities.structured_output,
            capabilities.streaming,
            capabilities.parallel_tools,
            capabilities.tool_choice,
            settings.context_window,
            settings.max_output_tokens,
            now_unix,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;
        let profile_id = profile.last_insert_rowid();
        sqlx::query!(
            r#"
            INSERT INTO model_catalog_settings (id, default_model_profile_id, updated_at_unix)
            VALUES (1, ?, ?)
            "#,
            profile_id,
            now_unix,
        )
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;
        Ok(())
    }

    pub(crate) async fn default_model(&self) -> Result<ModelProfile, CatalogError> {
        let row = sqlx::query_as!(
            ModelProfileRow,
            r#"
            SELECT
                model_profiles.alias,
                model_profiles.model_id,
                model_profiles.supports_tools,
                model_profiles.supports_vision,
                model_profiles.supports_structured_output,
                model_profiles.supports_streaming,
                model_profiles.supports_parallel_tools,
                model_profiles.supports_tool_choice,
                model_profiles.context_window,
                model_profiles.max_output_tokens,
                model_profiles.enabled AS model_enabled,
                model_providers.name AS provider_name,
                model_providers.kind AS provider_kind,
                model_providers.base_url,
                model_providers.api_key_env,
                model_providers.enabled AS provider_enabled
            FROM model_catalog_settings
            JOIN model_profiles
                ON model_profiles.id = model_catalog_settings.default_model_profile_id
            JOIN model_providers ON model_providers.id = model_profiles.provider_id
            WHERE model_catalog_settings.id = 1
            "#,
        )
        .fetch_optional(&self.pool)
        .await?
        .ok_or(CatalogError::NoDefaultModel)?;
        let profile = ModelProfile::try_from(row)?;

        if !profile.enabled || !profile.provider.enabled {
            return Err(CatalogError::NoDefaultModel);
        }

        Ok(profile)
    }

    pub(crate) async fn model_for_user(
        &self,
        user_id: UserId,
    ) -> Result<ModelProfile, CatalogError> {
        let user_id = user_id.as_i64();
        let row = sqlx::query_as!(
            ModelProfileRow,
            r#"
            SELECT
                model_profiles.alias,
                model_profiles.model_id,
                model_profiles.supports_tools,
                model_profiles.supports_vision,
                model_profiles.supports_structured_output,
                model_profiles.supports_streaming,
                model_profiles.supports_parallel_tools,
                model_profiles.supports_tool_choice,
                model_profiles.context_window,
                model_profiles.max_output_tokens,
                model_profiles.enabled AS model_enabled,
                model_providers.name AS provider_name,
                model_providers.kind AS provider_kind,
                model_providers.base_url,
                model_providers.api_key_env,
                model_providers.enabled AS provider_enabled
            FROM users
            JOIN user_settings ON user_settings.user_id = users.id
            JOIN model_catalog_settings ON model_catalog_settings.id = 1
            JOIN model_profiles ON model_profiles.id = COALESCE(
                user_settings.selected_model_profile_id,
                model_catalog_settings.default_model_profile_id
            )
            JOIN model_providers ON model_providers.id = model_profiles.provider_id
            WHERE users.id = ?
                AND users.status = 'active'
                AND model_profiles.enabled = 1
                AND model_providers.enabled = 1
            "#,
            user_id,
        )
        .fetch_optional(&self.pool)
        .await?
        .ok_or(CatalogError::ModelUnavailable)?;

        ModelProfile::try_from(row)
    }

    pub(crate) async fn model_for_alias(
        &self,
        user_id: UserId,
        alias: &str,
    ) -> Result<ModelProfile, CatalogError> {
        let user_id = user_id.as_i64();
        let row = sqlx::query_as!(
            ModelProfileRow,
            r#"
            SELECT
                model_profiles.alias,
                model_profiles.model_id,
                model_profiles.supports_tools,
                model_profiles.supports_vision,
                model_profiles.supports_structured_output,
                model_profiles.supports_streaming,
                model_profiles.supports_parallel_tools,
                model_profiles.supports_tool_choice,
                model_profiles.context_window,
                model_profiles.max_output_tokens,
                model_profiles.enabled AS model_enabled,
                model_providers.name AS provider_name,
                model_providers.kind AS provider_kind,
                model_providers.base_url,
                model_providers.api_key_env,
                model_providers.enabled AS provider_enabled
            FROM users
            JOIN model_profiles ON model_profiles.alias = ?
            JOIN model_providers ON model_providers.id = model_profiles.provider_id
            WHERE users.id = ?
                AND users.status = 'active'
                AND model_profiles.enabled = 1
                AND model_providers.enabled = 1
            "#,
            alias,
            user_id,
        )
        .fetch_optional(&self.pool)
        .await?
        .ok_or(CatalogError::ModelUnavailable)?;

        ModelProfile::try_from(row)
    }

    pub(crate) async fn select_model(
        &self,
        user_id: UserId,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        let user_id = user_id.as_i64();
        let now_unix = now.timestamp();
        let result = sqlx::query!(
            r#"
            UPDATE user_settings
            SET
                selected_model_profile_id = (
                    SELECT model_profiles.id
                    FROM model_profiles
                    JOIN model_providers ON model_providers.id = model_profiles.provider_id
                    WHERE model_profiles.alias = ?
                        AND model_profiles.enabled = 1
                        AND model_providers.enabled = 1
                ),
                updated_at_unix = ?
            WHERE user_id = ?
                AND EXISTS (
                    SELECT 1
                    FROM users
                    WHERE users.id = user_settings.user_id
                        AND users.status = 'active'
                )
                AND EXISTS (
                    SELECT 1
                    FROM model_profiles
                    JOIN model_providers ON model_providers.id = model_profiles.provider_id
                    WHERE model_profiles.alias = ?
                        AND model_profiles.enabled = 1
                        AND model_providers.enabled = 1
                )
            "#,
            alias,
            now_unix,
            user_id,
            alias,
        )
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 1 {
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
        let result = sqlx::query!(
            r#"
            UPDATE user_settings
            SET selected_model_profile_id = NULL, updated_at_unix = ?
            WHERE user_id = ?
                AND EXISTS (
                    SELECT 1
                    FROM users
                    WHERE users.id = user_settings.user_id
                        AND users.status = 'active'
                )
            "#,
            now_unix,
            user_id,
        )
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 1 {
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
        let rows = sqlx::query_as!(
            SelectableModelRow,
            r#"
            SELECT
                model_profiles.alias,
                model_profiles.supports_tools,
                model_profiles.supports_vision,
                model_profiles.supports_structured_output,
                model_profiles.supports_streaming,
                model_profiles.supports_parallel_tools,
                model_profiles.supports_tool_choice,
                model_profiles.id = model_catalog_settings.default_model_profile_id
                    AS "is_default!",
                model_profiles.id = COALESCE(
                    user_settings.selected_model_profile_id,
                    model_catalog_settings.default_model_profile_id
                ) AS "is_current!",
                user_settings.selected_model_profile_id IS NULL AS "follows_default!"
            FROM users
            JOIN user_settings ON user_settings.user_id = users.id
            JOIN model_catalog_settings ON model_catalog_settings.id = 1
            CROSS JOIN model_profiles
            JOIN model_providers ON model_providers.id = model_profiles.provider_id
            WHERE users.id = ?
                AND users.status = 'active'
                AND model_profiles.enabled = 1
                AND model_providers.enabled = 1
            ORDER BY model_profiles.alias
            "#,
            user_id,
        )
        .fetch_all(&self.pool)
        .await?;
        let follows_default = rows
            .first()
            .ok_or(CatalogError::ModelUnavailable)?
            .follows_default
            != 0;
        let models = rows
            .into_iter()
            .map(SelectableModel::from)
            .collect::<Vec<_>>();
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
        let kind = provider.kind.as_str();
        let base_url = provider.base_url.as_str();
        let now_unix = now.timestamp();
        sqlx::query!(
            r#"
            INSERT INTO model_providers (
                name, kind, base_url, api_key_env, enabled, created_at_unix, updated_at_unix
            )
            VALUES (?, ?, ?, ?, 1, ?, ?)
            "#,
            provider.name,
            kind,
            base_url,
            provider.api_key_env,
            now_unix,
            now_unix,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub(crate) async fn add_model(
        &self,
        actor: UserId,
        model: &NewModelProfile,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.require_admin(actor).await?;
        let provider_id = sqlx::query_scalar!(
            r#"
            SELECT id AS "id!"
            FROM model_providers
            WHERE name = ? AND enabled = 1
            "#,
            model.provider_name,
        )
        .fetch_optional(&self.pool)
        .await?
        .ok_or(CatalogError::NotFound)?;
        let capabilities = model.capabilities;
        let now_unix = now.timestamp();
        let context_window = i64::from(model.context_window);
        let max_output_tokens = i64::from(model.max_output_tokens);
        sqlx::query!(
            r#"
            INSERT INTO model_profiles (
                alias,
                provider_id,
                model_id,
                supports_tools,
                supports_vision,
                supports_structured_output,
                supports_streaming,
                supports_parallel_tools,
                supports_tool_choice,
                context_window,
                max_output_tokens,
                enabled,
                created_at_unix,
                updated_at_unix
            )
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
            "#,
            model.alias,
            provider_id,
            model.model_id,
            capabilities.tools,
            capabilities.vision,
            capabilities.structured_output,
            capabilities.streaming,
            capabilities.parallel_tools,
            capabilities.tool_choice,
            context_window,
            max_output_tokens,
            now_unix,
            now_unix,
        )
        .execute(&self.pool)
        .await?;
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
        let result = sqlx::query!(
            r#"
            UPDATE model_catalog_settings
            SET
                default_model_profile_id = (
                    SELECT model_profiles.id
                    FROM model_profiles
                    JOIN model_providers ON model_providers.id = model_profiles.provider_id
                    WHERE model_profiles.alias = ?
                        AND model_profiles.enabled = 1
                        AND model_providers.enabled = 1
                ),
                updated_at_unix = ?
            WHERE id = 1
                AND EXISTS (
                    SELECT 1
                    FROM model_profiles
                    JOIN model_providers ON model_providers.id = model_profiles.provider_id
                    WHERE model_profiles.alias = ?
                        AND model_profiles.enabled = 1
                        AND model_providers.enabled = 1
                )
            "#,
            alias,
            now_unix,
            alias,
        )
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 1 {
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
        let result = sqlx::query!(
            r#"
            UPDATE model_profiles
            SET enabled = 0, updated_at_unix = ?
            WHERE alias = ?
                AND id != (
                    SELECT default_model_profile_id
                    FROM model_catalog_settings
                    WHERE id = 1
                )
            "#,
            now_unix,
            alias,
        )
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 1 {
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
        let result = sqlx::query!(
            r#"
            UPDATE model_providers
            SET enabled = 0, updated_at_unix = ?
            WHERE name = ?
                AND id != (
                    SELECT model_profiles.provider_id
                    FROM model_catalog_settings
                    JOIN model_profiles
                        ON model_profiles.id = model_catalog_settings.default_model_profile_id
                    WHERE model_catalog_settings.id = 1
                )
            "#,
            now_unix,
            name,
        )
        .execute(&self.pool)
        .await?;

        if result.rows_affected() == 1 {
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
        let rows = sqlx::query_as!(
            ModelProviderRow,
            r#"
            SELECT name, kind, base_url, api_key_env, enabled
            FROM model_providers
            ORDER BY name
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(ModelProvider::try_from).collect()
    }

    pub(crate) async fn list_models(
        &self,
        actor: UserId,
    ) -> Result<Vec<ModelProfile>, CatalogError> {
        self.require_admin(actor).await?;
        let rows = sqlx::query_as!(
            ModelProfileRow,
            r#"
            SELECT
                model_profiles.alias,
                model_profiles.model_id,
                model_profiles.supports_tools,
                model_profiles.supports_vision,
                model_profiles.supports_structured_output,
                model_profiles.supports_streaming,
                model_profiles.supports_parallel_tools,
                model_profiles.supports_tool_choice,
                model_profiles.context_window,
                model_profiles.max_output_tokens,
                model_profiles.enabled AS model_enabled,
                model_providers.name AS provider_name,
                model_providers.kind AS provider_kind,
                model_providers.base_url,
                model_providers.api_key_env,
                model_providers.enabled AS provider_enabled
            FROM model_profiles
            JOIN model_providers ON model_providers.id = model_profiles.provider_id
            ORDER BY model_profiles.alias
            "#,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(ModelProfile::try_from).collect()
    }

    async fn require_admin(&self, actor: UserId) -> Result<(), CatalogError> {
        let actor = actor.as_i64();
        let authorized = sqlx::query_scalar!(
            r#"
            SELECT EXISTS(
                SELECT 1 FROM users
                WHERE id = ? AND role = 'admin' AND status = 'active'
            ) AS "authorized!"
            "#,
            actor,
        )
        .fetch_one(&self.pool)
        .await?;

        if authorized != 0 {
            Ok(())
        } else {
            Err(CatalogError::Forbidden)
        }
    }
}

#[derive(Debug)]
struct ModelProviderRow {
    name: String,
    kind: String,
    base_url: String,
    api_key_env: Option<String>,
    enabled: i64,
}

impl TryFrom<ModelProviderRow> for ModelProvider {
    type Error = CatalogError;

    fn try_from(row: ModelProviderRow) -> Result<Self, Self::Error> {
        Ok(Self {
            name: row.name,
            kind: ProviderKind::try_from(row.kind.as_str())?,
            base_url: Url::parse(&row.base_url).map_err(|_| ModelConfigError::BaseUrl)?,
            api_key_env: row.api_key_env,
            enabled: row.enabled != 0,
        })
    }
}

#[derive(Debug)]
struct ModelProfileRow {
    alias: String,
    model_id: String,
    supports_tools: i64,
    supports_vision: i64,
    supports_structured_output: i64,
    supports_streaming: i64,
    supports_parallel_tools: i64,
    supports_tool_choice: i64,
    context_window: i64,
    max_output_tokens: i64,
    model_enabled: i64,
    provider_name: String,
    provider_kind: String,
    base_url: String,
    api_key_env: Option<String>,
    provider_enabled: i64,
}

#[derive(Debug)]
struct SelectableModelRow {
    alias: String,
    supports_tools: i64,
    supports_vision: i64,
    supports_structured_output: i64,
    supports_streaming: i64,
    supports_parallel_tools: i64,
    supports_tool_choice: i64,
    is_default: i64,
    is_current: i64,
    follows_default: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectableModel {
    pub(crate) alias: String,
    pub(crate) capabilities: ModelCapabilities,
    pub(crate) is_default: bool,
    pub(crate) is_current: bool,
}

impl From<SelectableModelRow> for SelectableModel {
    fn from(row: SelectableModelRow) -> Self {
        Self {
            alias: row.alias,
            capabilities: ModelCapabilities {
                tools: row.supports_tools != 0,
                vision: row.supports_vision != 0,
                structured_output: row.supports_structured_output != 0,
                streaming: row.supports_streaming != 0,
                parallel_tools: row.supports_parallel_tools != 0,
                tool_choice: row.supports_tool_choice != 0,
            },
            is_default: row.is_default != 0,
            is_current: row.is_current != 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SelectableModels {
    pub(crate) models: Vec<SelectableModel>,
    pub(crate) follows_default: bool,
    pub(crate) selection_unavailable: bool,
}

impl TryFrom<ModelProfileRow> for ModelProfile {
    type Error = CatalogError;

    fn try_from(row: ModelProfileRow) -> Result<Self, Self::Error> {
        Ok(Self {
            alias: row.alias,
            provider: ModelProvider {
                name: row.provider_name,
                kind: ProviderKind::try_from(row.provider_kind.as_str())?,
                base_url: Url::parse(&row.base_url).map_err(|_| ModelConfigError::BaseUrl)?,
                api_key_env: row.api_key_env,
                enabled: row.provider_enabled != 0,
            },
            model_id: row.model_id,
            capabilities: ModelCapabilities {
                tools: row.supports_tools != 0,
                vision: row.supports_vision != 0,
                structured_output: row.supports_structured_output != 0,
                streaming: row.supports_streaming != 0,
                parallel_tools: row.supports_parallel_tools != 0,
                tool_choice: row.supports_tool_choice != 0,
            },
            context_window: required_u32("context_window", row.context_window)?,
            max_output_tokens: required_u32("max_output_tokens", row.max_output_tokens)?,
            enabled: row.model_enabled != 0,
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
    #[error("model catalog database operation failed")]
    Database(#[from] sqlx::Error),

    #[error(transparent)]
    InvalidConfiguration(#[from] ModelConfigError),

    #[error("model catalog has no active default model")]
    NoDefaultModel,

    #[error("model catalog is empty and initial model configuration is missing")]
    InitialConfigurationMissing,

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
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use reqwest::Url;
    use sqlx::sqlite::SqliteConnectOptions;
    use teloxide::types::UserId as TelegramUserId;

    use crate::{
        config::InitialModelSettings, identity::IdentityStore, storage::connect_with_options,
    };

    use super::{
        CatalogError, ModelCapabilities, ModelCatalogStore, NewModelProfile, NewProvider,
        ProviderKind,
    };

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

    #[tokio::test]
    async fn requires_initial_configuration_only_for_empty_catalog() {
        let directory = tempfile::tempdir().expect("temp directory should be created");
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options)
            .await
            .expect("database should connect");
        let catalog = ModelCatalogStore::new(pool);

        let error = catalog
            .initialize(None, timestamp())
            .await
            .expect_err("empty catalog should require initial configuration");

        assert!(matches!(error, CatalogError::InitialConfigurationMissing));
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

    async fn test_catalog() -> (
        tempfile::TempDir,
        ModelCatalogStore,
        crate::identity::User,
        crate::identity::User,
    ) {
        let directory = tempfile::tempdir().expect("temp directory should be created");
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options)
            .await
            .expect("database should connect");
        let identities = IdentityStore::new(pool.clone());
        let admin = identities
            .bootstrap_admin(TelegramUserId(1), chrono_tz::UTC, timestamp())
            .await
            .expect("admin should bootstrap");
        let invite = identities
            .create_invite(admin.id, timestamp())
            .await
            .expect("invite should be created");
        let member = identities
            .redeem_invite(
                TelegramUserId(2),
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
