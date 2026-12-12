pub(crate) mod catalog;
pub(crate) mod chatgpt;
pub(crate) mod commands;
pub(crate) mod discovery;
pub(crate) mod gateway;
pub(crate) mod presentation;
pub(crate) mod stream;
pub(crate) mod transcription;
pub(crate) mod types;

use reqwest::Url;
use thiserror::Error;

pub(super) const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub(super) const GROQ_BASE_URL: &str = "https://api.groq.com/openai/v1";
pub(super) const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
const PROVIDER_KEY_SERVICE: &str = "assistant-maxxing/provider";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProviderKind {
    OpenRouter,
    OpenAiCompatible,
    ChatGpt,
}

impl ProviderKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::OpenRouter => "openrouter",
            Self::OpenAiCompatible => "openai_compatible",
            Self::ChatGpt => "chatgpt",
        }
    }
}

impl TryFrom<&str> for ProviderKind {
    type Error = ModelConfigError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "openrouter" => Ok(Self::OpenRouter),
            "openai_compatible" => Ok(Self::OpenAiCompatible),
            "chatgpt" => Ok(Self::ChatGpt),
            _ => Err(ModelConfigError::ProviderKind),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModelCapabilities {
    pub(crate) tools: bool,
    pub(crate) vision: bool,
    pub(crate) structured_output: bool,
    pub(crate) streaming: bool,
    pub(crate) parallel_tools: bool,
    pub(crate) tool_choice: bool,
}

impl ModelCapabilities {
    pub(crate) fn parse(value: &str) -> Result<Self, ModelConfigError> {
        let mut capabilities = Self::default();

        for capability in value
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            match capability {
                "text" => {}
                "tools" => capabilities.tools = true,
                "vision" => capabilities.vision = true,
                "structured_output" => capabilities.structured_output = true,
                "streaming" => capabilities.streaming = true,
                "parallel_tools" => capabilities.parallel_tools = true,
                "tool_choice" => capabilities.tool_choice = true,
                _ => return Err(ModelConfigError::Capability),
            }
        }

        if (capabilities.parallel_tools || capabilities.tool_choice) && !capabilities.tools {
            return Err(ModelConfigError::CapabilityCombination);
        }

        Ok(capabilities)
    }

    pub(crate) fn names(self) -> Vec<&'static str> {
        let mut names = vec!["text"];
        if self.tools {
            names.push("tools");
        }
        if self.vision {
            names.push("vision");
        }
        if self.structured_output {
            names.push("structured_output");
        }
        if self.streaming {
            names.push("streaming");
        }
        if self.parallel_tools {
            names.push("parallel_tools");
        }
        if self.tool_choice {
            names.push("tool_choice");
        }
        names
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelProvider {
    pub(crate) credential_id: Option<String>,
    pub(crate) name: String,
    pub(crate) kind: ProviderKind,
    pub(crate) base_url: Url,
    pub(crate) api_key_env: Option<String>,
    pub(crate) enabled: bool,
}

impl ModelProvider {
    /// How the source is shown to people: the provider it reaches, plus its own name when that
    /// name doesn't already say it, so a source called `default` reads "Groq (default)".
    pub(crate) fn label(&self) -> String {
        self.label_as(&self.name)
    }

    /// How `/setup` offers the source: ChatGPT is a sign-in rather than a key.
    pub(crate) fn setup_label(&self, name: &str) -> String {
        if self.kind == ProviderKind::ChatGpt {
            "Continue with ChatGPT".to_owned()
        } else {
            self.label_as(name)
        }
    }

    /// Like [`Self::label`], for a source reached under another name (setup's `openrouter`).
    pub(crate) fn label_as(&self, name: &str) -> String {
        let provider = match self.base_url.host_str() {
            _ if self.kind == ProviderKind::ChatGpt => "ChatGPT".to_owned(),
            Some("api.groq.com") => "Groq".to_owned(),
            Some("generativelanguage.googleapis.com") => "Gemini".to_owned(),
            Some("openrouter.ai") => "OpenRouter".to_owned(),
            Some(host) => host.to_owned(),
            None => return name.to_owned(),
        };
        if provider.eq_ignore_ascii_case(name) {
            provider
        } else {
            format!("{provider} ({name})")
        }
    }

    /// Setup accepts configured names and, when unambiguous, the public catalog's name.
    pub(crate) fn setup_targets(providers: &[Self]) -> Vec<(&str, &Self)> {
        let mut targets: Vec<_> = providers
            .iter()
            .filter(|p| p.enabled)
            .map(|p| (p.name.as_str(), p))
            .collect();
        if !providers.iter().any(|p| p.name == "openrouter") {
            let mut routers = providers.iter().filter(|p| {
                p.enabled && p.base_url.as_str().trim_end_matches('/') == OPENROUTER_BASE_URL
            });
            if let Some(provider) = routers.next()
                && routers.next().is_none()
            {
                targets.push(("openrouter", provider));
            }
        }
        targets
    }

    pub(crate) async fn api_key(
        &self,
        lookup: impl FnOnce(&str) -> Option<String>,
    ) -> Result<Option<String>, &'static str> {
        if let Some(id) = self.credential_id.clone() {
            return tokio::task::spawn_blocking(move || {
                keyring::Entry::new(PROVIDER_KEY_SERVICE, &id)?.get_password()
            })
            .await
            .ok()
            .and_then(Result::ok)
            .map(Some)
            .ok_or(
                "Cannot read the saved provider key. Unlock the OS credential store or run /setup.",
            );
        }
        self.api_key_env
            .as_deref()
            .map(|name| {
                lookup(name)
                    .filter(|s| !s.is_empty())
                    .ok_or("Provider key missing. Run /setup in the terminal.")
            })
            .transpose()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModelProfile {
    pub(crate) alias: String,
    pub(crate) provider: ModelProvider,
    pub(crate) model_id: String,
    pub(crate) capabilities: ModelCapabilities,
    pub(crate) context_window: u32,
    pub(crate) max_output_tokens: u32,
    pub(crate) enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewProvider {
    pub(crate) name: String,
    pub(crate) kind: ProviderKind,
    pub(crate) base_url: Url,
    pub(crate) api_key_env: Option<String>,
}

impl NewProvider {
    pub(crate) fn new(
        name: impl Into<String>,
        kind: ProviderKind,
        base_url: Url,
        api_key_env: Option<String>,
    ) -> Result<Self, ModelConfigError> {
        let name = name.into();
        if kind == ProviderKind::ChatGpt {
            return Err(ModelConfigError::ProviderKind);
        }
        validate_name(&name)?;
        validate_base_url(kind, &base_url)?;
        if let Some(api_key_env) = &api_key_env {
            validate_environment_key(api_key_env)?;
        }

        Ok(Self {
            name,
            kind,
            base_url,
            api_key_env,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewModelProfile {
    pub(crate) alias: String,
    pub(crate) provider_name: String,
    pub(crate) model_id: String,
    pub(crate) capabilities: ModelCapabilities,
    pub(crate) context_window: u32,
    pub(crate) max_output_tokens: u32,
}

impl NewModelProfile {
    pub(crate) fn new(
        alias: impl Into<String>,
        provider_name: impl Into<String>,
        model_id: impl Into<String>,
        capabilities: ModelCapabilities,
        context_window: u32,
        max_output_tokens: u32,
    ) -> Result<Self, ModelConfigError> {
        let alias = alias.into();
        let provider_name = provider_name.into();
        let model_id = model_id.into();
        validate_name(&alias)?;
        validate_name(&provider_name)?;
        if model_id.trim().is_empty()
            || model_id.len() > 512
            || context_window == 0
            || max_output_tokens == 0
            || max_output_tokens >= context_window
        {
            return Err(ModelConfigError::Model);
        }

        Ok(Self {
            alias,
            provider_name,
            model_id,
            capabilities,
            context_window,
            max_output_tokens,
        })
    }
}

fn validate_name(value: &str) -> Result<(), ModelConfigError> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(ModelConfigError::Name);
    }
    Ok(())
}

fn validate_environment_key(value: &str) -> Result<(), ModelConfigError> {
    let mut bytes = value.bytes();
    if !bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(ModelConfigError::EnvironmentKey);
    }
    Ok(())
}

fn validate_base_url(kind: ProviderKind, url: &Url) -> Result<(), ModelConfigError> {
    if !matches!(url.scheme(), "http" | "https")
        || url.cannot_be_a_base()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || kind == ProviderKind::OpenRouter && url.scheme() != "https"
    {
        return Err(ModelConfigError::BaseUrl);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub(crate) enum ModelConfigError {
    #[error("model provider kind is invalid")]
    ProviderKind,

    #[error("model catalog name is invalid")]
    Name,

    #[error("model provider URL is invalid")]
    BaseUrl,

    #[error("model provider API-key environment variable is invalid")]
    EnvironmentKey,

    #[error("model profile is invalid")]
    Model,

    #[error("model capability is invalid")]
    Capability,

    #[error("model capability combination is invalid")]
    CapabilityCombination,
}

#[cfg(test)]
mod tests {
    use reqwest::Url;

    use super::{
        GEMINI_BASE_URL, GROQ_BASE_URL, ModelCapabilities, ModelConfigError, ModelProvider,
        NewModelProfile, NewProvider, OPENROUTER_BASE_URL, ProviderKind,
    };

    #[test]
    fn labels_name_the_provider_and_keep_the_source_name() {
        let provider = |kind, url: &str| ModelProvider {
            credential_id: None,
            name: "unused".to_owned(),
            kind,
            base_url: Url::parse(url).unwrap(),
            api_key_env: None,
            enabled: true,
        };
        let groq = provider(ProviderKind::OpenAiCompatible, GROQ_BASE_URL);
        assert_eq!(groq.label_as("groq"), "Groq");
        assert_eq!(groq.label_as("default"), "Groq (default)");
        assert_eq!(
            ModelProvider {
                name: "default".to_owned(),
                ..groq.clone()
            }
            .label(),
            "Groq (default)"
        );
        assert_eq!(
            provider(ProviderKind::OpenAiCompatible, GEMINI_BASE_URL).label_as("gemini"),
            "Gemini"
        );
        assert_eq!(
            provider(ProviderKind::OpenRouter, OPENROUTER_BASE_URL).label_as("openrouter"),
            "OpenRouter"
        );
        assert_eq!(
            provider(ProviderKind::OpenAiCompatible, "http://localhost:11434/v1").label_as("local"),
            "localhost (local)"
        );
        assert_eq!(
            provider(
                ProviderKind::ChatGpt,
                "https://chatgpt.com/backend-api/codex"
            )
            .label_as("chatgpt"),
            "ChatGPT"
        );
        assert_eq!(
            provider(
                ProviderKind::ChatGpt,
                "https://chatgpt.com/backend-api/codex"
            )
            .setup_label("chatgpt"),
            "Continue with ChatGPT"
        );
        assert_eq!(groq.setup_label("default"), "Groq (default)");
    }

    #[test]
    fn parses_and_validates_capabilities() {
        let capabilities = ModelCapabilities::parse("text,tools,vision,tool_choice")
            .expect("capabilities should parse");

        assert!(capabilities.tools);
        assert!(capabilities.vision);
        assert!(capabilities.tool_choice);
        assert!(matches!(
            ModelCapabilities::parse("parallel_tools"),
            Err(ModelConfigError::CapabilityCombination)
        ));
        assert!(ModelCapabilities::parse("magic").is_err());
    }

    #[test]
    fn validates_provider_configuration() {
        let openrouter = NewProvider::new(
            "openrouter",
            ProviderKind::OpenRouter,
            Url::parse("https://openrouter.ai/api/v1").expect("URL should parse"),
            Some("OPENROUTER_API_KEY".to_owned()),
        );
        let insecure = NewProvider::new(
            "openrouter",
            ProviderKind::OpenRouter,
            Url::parse("http://openrouter.ai/api/v1").expect("URL should parse"),
            None,
        );

        assert!(openrouter.is_ok());
        assert!(matches!(insecure, Err(ModelConfigError::BaseUrl)));
    }

    #[test]
    fn requires_consistent_model_limits() {
        let invalid = NewModelProfile::new(
            "model",
            "provider",
            "model-id",
            ModelCapabilities::default(),
            2_048,
            2_048,
        );

        assert!(matches!(invalid, Err(ModelConfigError::Model)));
    }
}
