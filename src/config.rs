use std::{env, fmt};

use chrono_tz::Tz;
use reqwest::Url;
use teloxide::types::UserId;
use thiserror::Error;

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    pub(crate) telegram: TelegramSettings,
    pub(crate) llm: LlmSettings,
    pub(crate) user_defaults: UserDefaults,
    pub(crate) storage: StorageSettings,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TelegramSettings {
    pub(crate) bot_token: String,
    pub(crate) owner_id: UserId,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LlmSettings {
    pub(crate) base_url: Url,
    pub(crate) api_key: Option<String>,
    pub(crate) model: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UserDefaults {
    pub(crate) timezone: Tz,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StorageSettings {
    pub(crate) database_url: String,
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    pub fn from_lookup(
        mut lookup: impl FnMut(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        Ok(Self {
            telegram: TelegramSettings {
                bot_token: required_value(&mut lookup, ConfigKey::TelegramBotToken)?,
                owner_id: required_user_id(&mut lookup, ConfigKey::TelegramOwnerId)?,
            },
            llm: LlmSettings {
                base_url: required_http_url(&mut lookup, ConfigKey::LlmBaseUrl)?,
                api_key: optional_value(&mut lookup, ConfigKey::LlmApiKey),
                model: required_value(&mut lookup, ConfigKey::LlmModel)?,
            },
            user_defaults: UserDefaults {
                timezone: required_timezone(&mut lookup, ConfigKey::Timezone)?,
            },
            storage: StorageSettings {
                database_url: optional_value(&mut lookup, ConfigKey::DatabaseUrl)
                    .unwrap_or_else(|| "sqlite://assistant.db".to_owned()),
            },
        })
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Config")
            .field("telegram", &self.telegram)
            .field("llm", &self.llm)
            .field("user_defaults", &self.user_defaults)
            .field("storage", &self.storage)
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

impl fmt::Debug for LlmSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LlmSettings")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("model", &self.model)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigKey {
    TelegramBotToken,
    TelegramOwnerId,
    LlmBaseUrl,
    LlmApiKey,
    LlmModel,
    Timezone,
    DatabaseUrl,
}

impl ConfigKey {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TelegramBotToken => "TELEGRAM_BOT_TOKEN",
            Self::TelegramOwnerId => "TELEGRAM_OWNER_ID",
            Self::LlmBaseUrl => "LLM_BASE_URL",
            Self::LlmApiKey => "LLM_API_KEY",
            Self::LlmModel => "LLM_MODEL",
            Self::Timezone => "TIMEZONE",
            Self::DatabaseUrl => "DATABASE_URL",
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

fn required_http_url(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: ConfigKey,
) -> Result<Url, ConfigError> {
    let value = required_value(lookup, key)?;
    let url = Url::parse(&value).map_err(|_| ConfigError::Invalid(key))?;

    if !matches!(url.scheme(), "http" | "https")
        || url.cannot_be_a_base()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ConfigError::Invalid(key));
    }

    Ok(url)
}

fn required_user_id(
    lookup: &mut impl FnMut(&str) -> Option<String>,
    key: ConfigKey,
) -> Result<UserId, ConfigError> {
    let value = required_value(lookup, key)?;
    let user_id = value
        .parse::<u64>()
        .map(UserId)
        .map_err(|_| ConfigError::Invalid(key))?;

    if user_id.0 == 0 || !(UserId::MIN..=UserId::MAX).contains(&user_id) {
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{Config, ConfigError, ConfigKey};

    #[test]
    fn loads_required_values() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_API_KEY", "llm-key"),
            ("LLM_MODEL", "local-model"),
            ("TIMEZONE", "America/New_York"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.telegram.bot_token, "telegram-token");
        assert_eq!(config.telegram.owner_id, teloxide::types::UserId(123456789));
        assert_eq!(config.llm.base_url.as_str(), "http://localhost:8080/v1");
        assert_eq!(config.llm.api_key.as_deref(), Some("llm-key"));
        assert_eq!(config.llm.model, "local-model");
        assert_eq!(config.user_defaults.timezone, chrono_tz::America::New_York);
        assert_eq!(config.storage.database_url, "sqlite://assistant.db");
    }

    #[test]
    fn rejects_missing_values() {
        let error = Config::from_lookup(|_| None).expect_err("config should fail");

        assert_eq!(error, ConfigError::Missing(ConfigKey::TelegramBotToken));
    }

    #[test]
    fn rejects_blank_values() {
        let values = HashMap::from([("TELEGRAM_BOT_TOKEN", "   ")]);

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
    }

    #[test]
    fn allows_missing_api_key() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
            ("TIMEZONE", "UTC"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.llm.api_key, None);
    }

    #[test]
    fn treats_blank_api_key_as_missing() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_API_KEY", "   "),
            ("LLM_MODEL", "local-model"),
            ("TIMEZONE", "UTC"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.llm.api_key, None);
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
            ("TIMEZONE", "UTC"),
        ]);
        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        let debug_output = format!("{config:?}");

        assert!(!debug_output.contains("telegram-secret"));
        assert!(!debug_output.contains("llm-secret"));
        assert!(debug_output.contains("[REDACTED]"));
    }

    #[test]
    fn rejects_missing_timezone() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_MODEL", "local-model"),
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
            ("TIMEZONE", "UTC"),
            ("DATABASE_URL", "sqlite://custom.db"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.storage.database_url, "sqlite://custom.db");
    }
}
