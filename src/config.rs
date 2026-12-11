use std::{env, fmt, net::SocketAddr};

use chrono_tz::Tz;
use reqwest::Url;
use thiserror::Error;

use crate::{
    model::{ModelCapabilities, ProviderKind},
    recall::{RecallMode, RecallSettings},
};

const TELEGRAM_USER_ID_MAX: u64 = (1_u64 << 40) - 1;

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub(crate) telegram: Option<TelegramSettings>,
    pub(crate) initial_model: Option<InitialModelSettings>,
    pub(crate) memory: MemorySettings,
    pub(crate) summary: SummarySettings,
    pub(crate) proactive: ProactiveModelSettings,
    pub(crate) user_defaults: UserDefaults,
    pub(crate) storage: StorageSettings,
    pub(crate) http: HttpSettings,
    pub(crate) local_ui: LocalUiSettings,
    pub(crate) web: Option<WebSettings>,
    pub(crate) recall: RecallSettings,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MemorySettings {
    pub(crate) model_alias: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProactiveModelSettings {
    pub(crate) model_alias: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SummarySettings {
    pub(crate) model_alias: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TelegramSettings {
    pub(crate) bot_token: String,
    pub(crate) owner_id: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct InitialModelSettings {
    pub(crate) provider_kind: ProviderKind,
    pub(crate) base_url: Url,
    pub(crate) api_key_env: Option<String>,
    pub(crate) model: String,
    pub(crate) context_window: u32,
    pub(crate) max_output_tokens: u32,
    pub(crate) capabilities: ModelCapabilities,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserDefaults {
    pub(crate) timezone: Tz,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageSettings {
    pub(crate) database_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpSettings {
    pub(crate) bind_address: SocketAddr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalUiSettings {
    pub(crate) bind_address: SocketAddr,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct WebSettings {
    pub(crate) tavily_api_key: String,
    pub(crate) search_daily_limit: u32,
    pub(crate) fetch_daily_limit: u32,
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    pub fn from_lookup(
        mut lookup: impl FnMut(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        Ok(Self {
            telegram: optional_telegram_settings(&mut lookup)?,
            initial_model: optional_initial_model_settings(&mut lookup)?,
            memory: MemorySettings {
                model_alias: optional_bounded_value(&mut lookup, ConfigKey::MemoryModelAlias, 128)?,
            },
            summary: SummarySettings {
                model_alias: optional_model_alias(&mut lookup, ConfigKey::SummaryModelAlias)?,
            },
            proactive: ProactiveModelSettings {
                model_alias: optional_model_alias(&mut lookup, ConfigKey::ProactiveModelAlias)?,
            },
            user_defaults: UserDefaults {
                timezone: required_timezone(&mut lookup, ConfigKey::Timezone)?,
            },
            storage: StorageSettings {
                database_url: optional_value(&mut lookup, ConfigKey::DatabaseUrl)
                    .unwrap_or_else(|| "sqlite://assistant.db".to_owned()),
            },
            http: HttpSettings {
                bind_address: optional_bind_address(&mut lookup)?,
            },
            local_ui: LocalUiSettings {
                bind_address: optional_local_ui_bind_address(&mut lookup)?,
            },
            web: optional_web_settings(&mut lookup)?,
            recall: recall_settings(&mut lookup)?,
        })
    }

    pub fn local_ui_bind_address(&self) -> SocketAddr {
        self.local_ui.bind_address
    }

    pub fn local_ui_bind_address_from_env() -> Result<SocketAddr, ConfigError> {
        optional_local_ui_bind_address(&mut |key| env::var(key).ok())
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Config")
            .field("telegram", &self.telegram)
            .field("initial_model", &self.initial_model)
            .field("memory", &self.memory)
            .field("summary", &self.summary)
            .field("proactive", &self.proactive)
            .field("user_defaults", &self.user_defaults)
            .field("storage", &self.storage)
            .field("http", &self.http)
            .field("local_ui", &self.local_ui)
            .field("web", &self.web)
            .field("recall", &self.recall)
            .finish()
    }
}

impl fmt::Debug for MemorySettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemorySettings")
            .field(
                "model_alias",
                &self.model_alias.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl fmt::Debug for ProactiveModelSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProactiveModelSettings")
            .field(
                "model_alias",
                &self.model_alias.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl fmt::Debug for SummarySettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SummarySettings")
            .field(
                "model_alias",
                &self.model_alias.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl fmt::Debug for TelegramSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TelegramSettings")
            .field("bot_token", &"[REDACTED]")
            .field("owner_id", &self.owner_id)
            .finish()
    }
}

impl fmt::Debug for InitialModelSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InitialModelSettings")
            .field("provider_kind", &self.provider_kind)
            .field("base_url", &self.base_url)
            .field("api_key_env", &self.api_key_env)
            .field("model", &self.model)
            .field("context_window", &self.context_window)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("capabilities", &self.capabilities)
            .finish()
    }
}

impl fmt::Debug for WebSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebSettings")
            .field("tavily_api_key", &"[REDACTED]")
            .field("search_daily_limit", &self.search_daily_limit)
            .field("fetch_daily_limit", &self.fetch_daily_limit)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigKey {
    TelegramBotToken,
    TelegramOwnerId,
    LlmBaseUrl,
    LlmProvider,
    LlmApiKey,
    LlmModel,
    LlmContextWindow,
    LlmMaxOutputTokens,
    LlmCapabilities,
    MemoryModelAlias,
    SummaryModelAlias,
    ProactiveModelAlias,
    Timezone,
    DatabaseUrl,
    HttpBindAddress,
    LocalUiBindAddress,
    TavilyApiKey,
    WebSearchDailyLimit,
    WebFetchDailyLimit,
    Recall,
    EmbeddingCacheDir,
}

impl ConfigKey {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TelegramBotToken => "TELEGRAM_BOT_TOKEN",
            Self::TelegramOwnerId => "TELEGRAM_OWNER_ID",
            Self::LlmBaseUrl => "LLM_BASE_URL",
            Self::LlmProvider => "LLM_PROVIDER",
            Self::LlmApiKey => "LLM_API_KEY",
            Self::LlmModel => "LLM_MODEL",
            Self::LlmContextWindow => "LLM_CONTEXT_WINDOW",
            Self::LlmMaxOutputTokens => "LLM_MAX_OUTPUT_TOKENS",
            Self::LlmCapabilities => "LLM_CAPABILITIES",
            Self::MemoryModelAlias => "MEMORY_MODEL_ALIAS",
            Self::SummaryModelAlias => "SUMMARY_MODEL_ALIAS",
            Self::ProactiveModelAlias => "PROACTIVE_MODEL_ALIAS",
            Self::Timezone => "TIMEZONE",
            Self::DatabaseUrl => "DATABASE_URL",
            Self::HttpBindAddress => "HTTP_BIND_ADDRESS",
            Self::LocalUiBindAddress => "LOCAL_UI_BIND_ADDRESS",
            Self::TavilyApiKey => "TAVILY_API_KEY",
            Self::WebSearchDailyLimit => "WEB_SEARCH_DAILY_LIMIT",
            Self::WebFetchDailyLimit => "WEB_FETCH_DAILY_LIMIT",
            Self::Recall => "RECALL",
            Self::EmbeddingCacheDir => "EMBEDDING_CACHE_DIR",
        }
    }
}

impl fmt::Display for ConfigKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("missing required environment variable {0}")]
    Missing(ConfigKey),

    #[error("invalid value for environment variable {0}")]
    Invalid(ConfigKey),
}

fn required_value(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: ConfigKey,
) -> Result<String, ConfigError> {
    lookup(key.as_str())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or(ConfigError::Missing(key))
}

fn optional_value(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: ConfigKey,
) -> Option<String> {
    lookup(key.as_str())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn optional_bounded_value(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: ConfigKey,
    max_bytes: usize,
) -> Result<Option<String>, ConfigError> {
    let value = optional_value(lookup, key);
    if value.as_ref().is_some_and(|value| value.len() > max_bytes) {
        Err(ConfigError::Invalid(key))
    } else {
        Ok(value)
    }
}

fn optional_model_alias(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: ConfigKey,
) -> Result<Option<String>, ConfigError> {
    let value = optional_bounded_value(lookup, key, 128)?;
    if value.as_ref().is_some_and(|value| {
        !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    }) {
        Err(ConfigError::Invalid(key))
    } else {
        Ok(value)
    }
}

fn optional_telegram_settings(
    lookup: &mut impl FnMut(&str) -> Option<String>,
) -> Result<Option<TelegramSettings>, ConfigError> {
    let bot_token = optional_value(lookup, ConfigKey::TelegramBotToken);
    let owner_id = optional_value(lookup, ConfigKey::TelegramOwnerId);
    match (bot_token, owner_id) {
        (None, None) => Ok(None),
        (Some(_), None) => Err(ConfigError::Missing(ConfigKey::TelegramOwnerId)),
        (None, Some(_)) => Err(ConfigError::Missing(ConfigKey::TelegramBotToken)),
        (Some(bot_token), Some(owner_id)) => Ok(Some(TelegramSettings {
            bot_token,
            owner_id: parse_user_id(&owner_id, ConfigKey::TelegramOwnerId)?,
        })),
    }
}

fn optional_initial_model_settings(
    lookup: &mut impl FnMut(&str) -> Option<String>,
) -> Result<Option<InitialModelSettings>, ConfigError> {
    let provider = optional_value(lookup, ConfigKey::LlmProvider);
    let base_url = optional_value(lookup, ConfigKey::LlmBaseUrl);
    let api_key = optional_value(lookup, ConfigKey::LlmApiKey);
    let model = optional_bounded_value(lookup, ConfigKey::LlmModel, 512)?;
    let context_window = optional_value(lookup, ConfigKey::LlmContextWindow);
    let max_output_tokens = optional_value(lookup, ConfigKey::LlmMaxOutputTokens);
    let capabilities = optional_value(lookup, ConfigKey::LlmCapabilities);

    if provider.is_none()
        && base_url.is_none()
        && api_key.is_none()
        && model.is_none()
        && context_window.is_none()
        && max_output_tokens.is_none()
        && capabilities.is_none()
    {
        return Ok(None);
    }

    let provider_kind = provider
        .map(|value| {
            ProviderKind::try_from(value.as_str())
                .map_err(|_| ConfigError::Invalid(ConfigKey::LlmProvider))
        })
        .transpose()?
        .unwrap_or(ProviderKind::OpenAiCompatible);
    let base_url = base_url
        .ok_or(ConfigError::Missing(ConfigKey::LlmBaseUrl))?
        .parse::<Url>()
        .map_err(|_| ConfigError::Invalid(ConfigKey::LlmBaseUrl))?;
    if !matches!(base_url.scheme(), "http" | "https")
        || base_url.cannot_be_a_base()
        || base_url.query().is_some()
        || base_url.fragment().is_some()
    {
        return Err(ConfigError::Invalid(ConfigKey::LlmBaseUrl));
    }

    let context_window = required_u32(context_window, ConfigKey::LlmContextWindow)?;
    let max_output_tokens = required_u32(max_output_tokens, ConfigKey::LlmMaxOutputTokens)?;
    if max_output_tokens >= context_window {
        return Err(ConfigError::Invalid(ConfigKey::LlmMaxOutputTokens));
    }
    let capabilities = capabilities
        .map(|value| {
            ModelCapabilities::parse(&value)
                .map_err(|_| ConfigError::Invalid(ConfigKey::LlmCapabilities))
        })
        .transpose()?
        .unwrap_or_default();

    Ok(Some(InitialModelSettings {
        provider_kind,
        base_url,
        api_key_env: api_key.map(|_| ConfigKey::LlmApiKey.as_str().to_owned()),
        model: model.ok_or(ConfigError::Missing(ConfigKey::LlmModel))?,
        context_window,
        max_output_tokens,
        capabilities,
    }))
}

fn required_u32(value: Option<String>, key: ConfigKey) -> Result<u32, ConfigError> {
    value
        .ok_or(ConfigError::Missing(key))?
        .parse()
        .ok()
        .filter(|value| *value > 0)
        .ok_or(ConfigError::Invalid(key))
}

fn parse_user_id(value: &str, key: ConfigKey) -> Result<u64, ConfigError> {
    let user_id = value
        .parse::<u64>()
        .map_err(|_| ConfigError::Invalid(key))?;

    if user_id == 0 || user_id > TELEGRAM_USER_ID_MAX {
        return Err(ConfigError::Invalid(key));
    }

    Ok(user_id)
}

fn required_timezone(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: ConfigKey,
) -> Result<Tz, ConfigError> {
    required_value(lookup, key)?
        .parse()
        .map_err(|_| ConfigError::Invalid(key))
}

fn optional_bind_address(
    lookup: &mut impl FnMut(&str) -> Option<String>,
) -> Result<SocketAddr, ConfigError> {
    optional_value(lookup, ConfigKey::HttpBindAddress)
        .unwrap_or_else(|| "127.0.0.1:3000".to_owned())
        .parse()
        .map_err(|_| ConfigError::Invalid(ConfigKey::HttpBindAddress))
}

fn optional_local_ui_bind_address(
    lookup: &mut impl FnMut(&str) -> Option<String>,
) -> Result<SocketAddr, ConfigError> {
    let address = optional_value(lookup, ConfigKey::LocalUiBindAddress)
        .unwrap_or_else(|| "127.0.0.1:3939".to_owned())
        .parse::<SocketAddr>()
        .map_err(|_| ConfigError::Invalid(ConfigKey::LocalUiBindAddress))?;
    if !address.ip().is_loopback() {
        return Err(ConfigError::Invalid(ConfigKey::LocalUiBindAddress));
    }
    Ok(address)
}

/// `RECALL` is `keyword` (the default) or `hybrid`; `EMBEDDING_CACHE_DIR` holds the model.
fn recall_settings(
    lookup: &mut impl FnMut(&str) -> Option<String>,
) -> Result<RecallSettings, ConfigError> {
    let mode = match optional_value(lookup, ConfigKey::Recall) {
        None => RecallMode::Keyword,
        Some(value) => RecallMode::parse(&value).ok_or(ConfigError::Invalid(ConfigKey::Recall))?,
    };
    let cache_dir = optional_value(lookup, ConfigKey::EmbeddingCacheDir)
        .unwrap_or_else(|| ".fastembed_cache".to_owned())
        .into();
    Ok(RecallSettings { mode, cache_dir })
}

fn optional_web_settings(
    lookup: &mut impl FnMut(&str) -> Option<String>,
) -> Result<Option<WebSettings>, ConfigError> {
    const DEFAULT_SEARCH_LIMIT: u32 = 50;
    const DEFAULT_FETCH_LIMIT: u32 = 100;
    const MAX_DAILY_LIMIT: u32 = 10_000;

    let api_key = optional_bounded_value(lookup, ConfigKey::TavilyApiKey, 512)?;
    let search_limit = optional_value(lookup, ConfigKey::WebSearchDailyLimit);
    let fetch_limit = optional_value(lookup, ConfigKey::WebFetchDailyLimit);
    if api_key.is_none() && search_limit.is_none() && fetch_limit.is_none() {
        return Ok(None);
    }

    let parse_limit = |value: Option<String>, key, default| {
        value
            .map(|value| {
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|value| (1..=MAX_DAILY_LIMIT).contains(value))
                    .ok_or(ConfigError::Invalid(key))
            })
            .transpose()
            .map(|value| value.unwrap_or(default))
    };

    Ok(Some(WebSettings {
        tavily_api_key: api_key.ok_or(ConfigError::Missing(ConfigKey::TavilyApiKey))?,
        search_daily_limit: parse_limit(
            search_limit,
            ConfigKey::WebSearchDailyLimit,
            DEFAULT_SEARCH_LIMIT,
        )?,
        fetch_daily_limit: parse_limit(
            fetch_limit,
            ConfigKey::WebFetchDailyLimit,
            DEFAULT_FETCH_LIMIT,
        )?,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::model::ProviderKind;
    use crate::recall::RecallMode;

    use super::{Config, ConfigError, ConfigKey};

    #[test]
    fn loads_required_values() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_API_KEY", "llm-key"),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "8192"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
            ("TIMEZONE", "America/New_York"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        let telegram = config.telegram.expect("Telegram settings should load");
        assert_eq!(telegram.bot_token, "telegram-token");
        assert_eq!(telegram.owner_id, 123456789);
        let llm = config
            .initial_model
            .expect("initial model settings should load");
        assert_eq!(llm.base_url.as_str(), "http://localhost:8080/v1");
        assert_eq!(llm.api_key_env.as_deref(), Some("LLM_API_KEY"));
        assert_eq!(llm.model, "local-model");
        assert_eq!(llm.context_window, 8_192);
        assert_eq!(llm.max_output_tokens, 2_048);
        assert_eq!(llm.provider_kind, ProviderKind::OpenAiCompatible);
        assert_eq!(config.user_defaults.timezone, chrono_tz::America::New_York);
        assert_eq!(config.storage.database_url, "sqlite://assistant.db");
        assert_eq!(config.http.bind_address, "127.0.0.1:3000".parse().unwrap());
    }

    #[test]
    fn rejects_missing_values() {
        let error = Config::from_lookup(|_| None).expect_err("config should fail");

        assert_eq!(error, ConfigError::Missing(ConfigKey::Timezone));
    }

    #[test]
    fn loads_terminal_only_settings_and_requires_loopback_local_ui() {
        let values = HashMap::from([("TIMEZONE", "UTC")]);
        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("terminal-only configuration should load");

        assert!(config.telegram.is_none());
        assert_eq!(
            config.local_ui.bind_address,
            "127.0.0.1:3939".parse().unwrap()
        );

        let values = HashMap::from([
            ("TIMEZONE", "UTC"),
            ("LOCAL_UI_BIND_ADDRESS", "0.0.0.0:3939"),
        ]);
        assert_eq!(
            Config::from_lookup(|key| values.get(key).map(|value| value.to_string())).unwrap_err(),
            ConfigError::Invalid(ConfigKey::LocalUiBindAddress)
        );
    }

    #[test]
    fn rejects_blank_values() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "   "),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("TIMEZONE", "UTC"),
        ]);

        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("config should fail");

        assert_eq!(error, ConfigError::Missing(ConfigKey::TelegramBotToken));
    }

    #[test]
    fn rejects_missing_owner_id() {
        let values = HashMap::from([("TELEGRAM_BOT_TOKEN", "telegram-token")]);

        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("config should fail");

        assert_eq!(error, ConfigError::Missing(ConfigKey::TelegramOwnerId));
    }

    #[test]
    fn rejects_invalid_owner_id() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "not-a-user-id"),
        ]);

        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("config should fail");

        assert_eq!(error, ConfigError::Invalid(ConfigKey::TelegramOwnerId));
    }

    #[test]
    fn rejects_out_of_range_owner_id() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "0"),
        ]);

        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("config should fail");

        assert_eq!(error, ConfigError::Invalid(ConfigKey::TelegramOwnerId));

        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "1099511627776"),
        ]);
        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("out-of-range owner should fail");
        assert_eq!(error, ConfigError::Invalid(ConfigKey::TelegramOwnerId));
    }

    #[test]
    fn allows_missing_api_key() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "8192"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
            ("TIMEZONE", "UTC"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.initial_model.unwrap().api_key_env, None);
    }

    #[test]
    fn allows_missing_initial_model_settings() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("TIMEZONE", "UTC"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.initial_model, None);
        assert_eq!(config.memory.model_alias, None);
        assert_eq!(config.proactive.model_alias, None);
        assert_eq!(config.web, None);
    }

    #[test]
    fn loads_web_settings_with_defaults_and_custom_limits() {
        let defaults = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("TIMEZONE", "UTC"),
            ("TAVILY_API_KEY", "tavily-secret"),
        ]);
        let config = Config::from_lookup(|key| defaults.get(key).map(|value| value.to_string()))
            .expect("web settings should load");
        let web = config.web.expect("web settings should be enabled");
        assert_eq!(web.tavily_api_key, "tavily-secret");
        assert_eq!(web.search_daily_limit, 50);
        assert_eq!(web.fetch_daily_limit, 100);

        let custom = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("TIMEZONE", "UTC"),
            ("TAVILY_API_KEY", "tavily-secret"),
            ("WEB_SEARCH_DAILY_LIMIT", "7"),
            ("WEB_FETCH_DAILY_LIMIT", "11"),
        ]);
        let web = Config::from_lookup(|key| custom.get(key).map(|value| value.to_string()))
            .unwrap()
            .web
            .unwrap();
        assert_eq!(web.search_daily_limit, 7);
        assert_eq!(web.fetch_daily_limit, 11);
    }

    #[test]
    fn recall_is_keyword_only_unless_hybrid_is_chosen() {
        let load = |extra: &[(&'static str, &'static str)]| {
            let mut values = HashMap::from([("TIMEZONE", "UTC")]);
            values.extend(extra.iter().copied());
            Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
        };
        let defaults = load(&[]).unwrap().recall;
        assert_eq!(defaults.mode, RecallMode::Keyword);
        assert_eq!(
            defaults.cache_dir,
            std::path::PathBuf::from(".fastembed_cache")
        );

        let hybrid = load(&[("RECALL", "hybrid"), ("EMBEDDING_CACHE_DIR", "models")])
            .unwrap()
            .recall;
        assert_eq!(hybrid.mode, RecallMode::Hybrid);
        assert_eq!(hybrid.cache_dir, std::path::PathBuf::from("models"));

        assert_eq!(
            load(&[("RECALL", "semantic")]).unwrap_err(),
            ConfigError::Invalid(ConfigKey::Recall)
        );
    }

    #[test]
    fn rejects_partial_or_invalid_web_settings() {
        let missing_key = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("TIMEZONE", "UTC"),
            ("WEB_SEARCH_DAILY_LIMIT", "7"),
        ]);
        assert_eq!(
            Config::from_lookup(|key| missing_key.get(key).map(|value| value.to_string()))
                .unwrap_err(),
            ConfigError::Missing(ConfigKey::TavilyApiKey)
        );

        for invalid in ["0", "10001", "nope"] {
            let values = HashMap::from([
                ("TELEGRAM_BOT_TOKEN", "telegram-token"),
                ("TELEGRAM_OWNER_ID", "123456789"),
                ("TIMEZONE", "UTC"),
                ("TAVILY_API_KEY", "tavily-secret"),
                ("WEB_FETCH_DAILY_LIMIT", invalid),
            ]);
            assert_eq!(
                Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
                    .unwrap_err(),
                ConfigError::Invalid(ConfigKey::WebFetchDailyLimit)
            );
        }
    }

    #[test]
    fn loads_trims_and_bounds_optional_memory_model_alias() {
        let base = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("MEMORY_MODEL_ALIAS", "  extraction-model  ".to_owned()),
        ]);
        let config = Config::from_lookup(|key| base.get(key).cloned()).unwrap();
        assert_eq!(
            config.memory.model_alias.as_deref(),
            Some("extraction-model")
        );

        let blank = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("MEMORY_MODEL_ALIAS", "   ".to_owned()),
        ]);
        assert_eq!(
            Config::from_lookup(|key| blank.get(key).cloned())
                .unwrap()
                .memory
                .model_alias,
            None
        );

        let too_long = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("MEMORY_MODEL_ALIAS", "x".repeat(129)),
        ]);
        assert_eq!(
            Config::from_lookup(|key| too_long.get(key).cloned()).unwrap_err(),
            ConfigError::Invalid(ConfigKey::MemoryModelAlias)
        );
    }

    #[test]
    fn loads_trims_and_bounds_optional_proactive_model_alias() {
        let base = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("PROACTIVE_MODEL_ALIAS", "  check-in-model  ".to_owned()),
        ]);
        let config = Config::from_lookup(|key| base.get(key).cloned()).unwrap();
        assert_eq!(
            config.proactive.model_alias.as_deref(),
            Some("check-in-model")
        );

        let too_long = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("PROACTIVE_MODEL_ALIAS", "x".repeat(129)),
        ]);
        assert_eq!(
            Config::from_lookup(|key| too_long.get(key).cloned()).unwrap_err(),
            ConfigError::Invalid(ConfigKey::ProactiveModelAlias)
        );

        let unsafe_alias = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("PROACTIVE_MODEL_ALIAS", "check-in\nmodel".to_owned()),
        ]);
        assert_eq!(
            Config::from_lookup(|key| unsafe_alias.get(key).cloned()).unwrap_err(),
            ConfigError::Invalid(ConfigKey::ProactiveModelAlias)
        );
    }

    #[test]
    fn loads_trims_and_bounds_optional_summary_model_alias() {
        let base = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("SUMMARY_MODEL_ALIAS", "  summary-model  ".to_owned()),
        ]);
        let config = Config::from_lookup(|key| base.get(key).cloned()).unwrap();
        assert_eq!(config.summary.model_alias.as_deref(), Some("summary-model"));

        let invalid = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("SUMMARY_MODEL_ALIAS", "x".repeat(129)),
        ]);
        assert_eq!(
            Config::from_lookup(|key| invalid.get(key).cloned()).unwrap_err(),
            ConfigError::Invalid(ConfigKey::SummaryModelAlias)
        );

        let unsafe_alias = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
            ("SUMMARY_MODEL_ALIAS", "summary\nmodel".to_owned()),
        ]);
        assert_eq!(
            Config::from_lookup(|key| unsafe_alias.get(key).cloned()).unwrap_err(),
            ConfigError::Invalid(ConfigKey::SummaryModelAlias)
        );
    }

    #[test]
    fn treats_blank_api_key_as_missing() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_API_KEY", "   "),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "8192"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
            ("TIMEZONE", "UTC"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.initial_model.unwrap().api_key_env, None);
    }

    #[test]
    fn rejects_invalid_llm_base_url() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "not-a-url"),
        ]);

        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("config should fail");

        assert_eq!(error, ConfigError::Invalid(ConfigKey::LlmBaseUrl));
    }

    #[test]
    fn redacts_secrets_from_debug_output() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-secret"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_API_KEY", "llm-secret"),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "8192"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
            ("TIMEZONE", "UTC"),
            ("MEMORY_MODEL_ALIAS", "private-memory-alias"),
            ("SUMMARY_MODEL_ALIAS", "private-summary-alias"),
            ("PROACTIVE_MODEL_ALIAS", "private-proactive-alias"),
            ("TAVILY_API_KEY", "tavily-secret"),
        ]);
        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        let debug_output = format!("{config:?}");

        assert!(!debug_output.contains("telegram-secret"));
        assert!(!debug_output.contains("llm-secret"));
        assert!(!debug_output.contains("private-memory-alias"));
        assert!(!debug_output.contains("private-summary-alias"));
        assert!(!debug_output.contains("private-proactive-alias"));
        assert!(!debug_output.contains("tavily-secret"));
        assert!(debug_output.contains("[REDACTED]"));
    }

    #[test]
    fn rejects_missing_timezone() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "8192"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
        ]);

        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("config should fail");

        assert_eq!(error, ConfigError::Missing(ConfigKey::Timezone));
    }

    #[test]
    fn rejects_invalid_timezone() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "8192"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
            ("TIMEZONE", "Somewhere/Imaginary"),
        ]);

        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("config should fail");

        assert_eq!(error, ConfigError::Invalid(ConfigKey::Timezone));
    }

    #[test]
    fn loads_custom_database_url() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "8192"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
            ("TIMEZONE", "UTC"),
            ("DATABASE_URL", "sqlite://custom.db"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.storage.database_url, "sqlite://custom.db");
    }

    #[test]
    fn loads_and_validates_http_bind_address() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("TIMEZONE", "UTC"),
            ("HTTP_BIND_ADDRESS", "0.0.0.0:8080"),
        ]);
        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");
        assert_eq!(config.http.bind_address, "0.0.0.0:8080".parse().unwrap());

        let invalid = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("TIMEZONE", "UTC"),
            ("HTTP_BIND_ADDRESS", "localhost:8080"),
        ]);
        let error = Config::from_lookup(|key| invalid.get(key).map(|value| value.to_string()))
            .expect_err("hostnames are not bind socket addresses");
        assert_eq!(error, ConfigError::Invalid(ConfigKey::HttpBindAddress));
    }

    #[test]
    fn loads_openrouter_provider_kind() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_PROVIDER", "openrouter"),
            ("LLM_BASE_URL", "https://openrouter.ai/api/v1"),
            ("LLM_MODEL", "anthropic/claude-sonnet"),
            ("LLM_CONTEXT_WINDOW", "32768"),
            ("LLM_MAX_OUTPUT_TOKENS", "4096"),
            ("TIMEZONE", "UTC"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(
            config.initial_model.unwrap().provider_kind,
            ProviderKind::OpenRouter
        );
    }

    #[test]
    fn rejects_invalid_provider_kind() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_PROVIDER", "unknown"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "8192"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
            ("TIMEZONE", "UTC"),
        ]);

        let error = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect_err("config should fail");

        assert_eq!(error, ConfigError::Invalid(ConfigKey::LlmProvider));
    }

    #[test]
    fn requires_valid_model_limits() {
        let missing = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
            ("TIMEZONE", "UTC"),
        ]);
        let invalid = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
            ("LLM_CONTEXT_WINDOW", "2048"),
            ("LLM_MAX_OUTPUT_TOKENS", "2048"),
            ("TIMEZONE", "UTC"),
        ]);

        let missing_error =
            Config::from_lookup(|key| missing.get(key).map(|value| value.to_string())).unwrap_err();
        let invalid_error =
            Config::from_lookup(|key| invalid.get(key).map(|value| value.to_string())).unwrap_err();

        assert_eq!(
            missing_error,
            ConfigError::Missing(ConfigKey::LlmContextWindow)
        );
        assert_eq!(
            invalid_error,
            ConfigError::Invalid(ConfigKey::LlmMaxOutputTokens)
        );
    }

    #[test]
    fn bounds_the_initial_model_id() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token".to_owned()),
            ("TELEGRAM_OWNER_ID", "123456789".to_owned()),
            ("LLM_BASE_URL", "http://localhost:8080/v1".to_owned()),
            ("LLM_MODEL", "x".repeat(513)),
            ("LLM_CONTEXT_WINDOW", "8192".to_owned()),
            ("LLM_MAX_OUTPUT_TOKENS", "2048".to_owned()),
            ("TIMEZONE", "UTC".to_owned()),
        ]);

        assert_eq!(
            Config::from_lookup(|key| values.get(key).cloned()).unwrap_err(),
            ConfigError::Invalid(ConfigKey::LlmModel)
        );
    }
}
