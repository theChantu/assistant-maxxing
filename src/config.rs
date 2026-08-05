use std::{env, fmt};

use reqwest::Url;
use teloxide::types::UserId;
use thiserror::Error;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub telegram_bot_token: String,
    pub telegram_owner_id: UserId,
    pub llm_base_url: Url,
    pub llm_api_key: Option<String>,
    pub llm_model: String,
}

impl Config {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(|key| env::var(key).ok())
    }

    pub fn from_lookup(
        mut lookup: impl FnMut(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        Ok(Self {
            telegram_bot_token: required_value(&mut lookup, ConfigKey::TelegramBotToken)?,
            telegram_owner_id: required_user_id(&mut lookup, ConfigKey::TelegramOwnerId)?,
            llm_base_url: required_http_url(&mut lookup, ConfigKey::LlmBaseUrl)?,
            llm_api_key: optional_value(&mut lookup, ConfigKey::LlmApiKey),
            llm_model: required_value(&mut lookup, ConfigKey::LlmModel)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigKey {
    TelegramBotToken,
    TelegramOwnerId,
    LlmBaseUrl,
    LlmApiKey,
    LlmModel,
}

impl ConfigKey {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TelegramBotToken => "TELEGRAM_BOT_TOKEN",
            Self::TelegramOwnerId => "TELEGRAM_OWNER_ID",
            Self::LlmBaseUrl => "LLM_BASE_URL",
            Self::LlmApiKey => "LLM_API_KEY",
            Self::LlmModel => "LLM_MODEL",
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
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.telegram_bot_token, "telegram-token");
        assert_eq!(config.telegram_owner_id, teloxide::types::UserId(123456789));
        assert_eq!(config.llm_base_url.as_str(), "http://localhost:8080/v1");
        assert_eq!(config.llm_api_key.as_deref(), Some("llm-key"));
        assert_eq!(config.llm_model, "local-model");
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
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.llm_api_key, None);
    }

    #[test]
    fn treats_blank_api_key_as_missing() {
        let values = HashMap::from([
            ("TELEGRAM_BOT_TOKEN", "telegram-token"),
            ("TELEGRAM_OWNER_ID", "123456789"),
            ("LLM_BASE_URL", "http://localhost:8080/v1"),
            ("LLM_API_KEY", "   "),
            ("LLM_MODEL", "local-model"),
        ]);

        let config = Config::from_lookup(|key| values.get(key).map(|value| value.to_string()))
            .expect("config should load");

        assert_eq!(config.llm_api_key, None);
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
}
