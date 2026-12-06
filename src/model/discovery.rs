use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::{ModelCapabilities, ModelProvider, ProviderKind, catalog::CatalogError};

const MAX_BYTES: usize = 12 * 1024 * 1024;
const MAX_MODELS: usize = 20_000;
pub(super) const FRESH_SECONDS: i64 = 3600;

// A lock per configured source, shared by all transports. Independent sources do not block each other.
#[derive(Default, Debug)]
pub(super) struct Discovery {
    sources: Mutex<HashMap<String, Arc<Mutex<RefreshState>>>>,
}

#[derive(Default, Debug)]
pub(super) struct RefreshState {
    pub(super) failure: Option<(Instant, &'static str)>,
    pub(super) last_success: Option<Instant>,
}

impl Discovery {
    pub(super) async fn source(&self, name: &str) -> Arc<Mutex<RefreshState>> {
        self.sources
            .lock()
            .await
            .entry(name.to_owned())
            .or_default()
            .clone()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Candidate {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) context: Option<u32>,
    pub(crate) output: Option<u32>,
    pub(crate) capabilities: Option<String>,
}

impl Candidate {
    // Includes the source and metadata: a saved choice cannot silently select a changed row.
    pub(crate) fn choice(&self, source: &str) -> String {
        let bytes = serde_json::to_vec(&(source, self)).expect("catalog fields are serializable");
        format!("{:x}", Sha256::digest(bytes))[..12].to_owned()
    }
}

pub(crate) struct BrowseResult {
    pub(crate) fetched_at: i64,
    pub(crate) models: Vec<Candidate>,
    pub(crate) warning: Option<&'static str>,
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<WireModel>,
    total_count: Option<usize>,
    links: Option<PageLinks>,
    has_more: Option<bool>,
    next: Option<serde_json::Value>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct PageLinks {
    next: Option<String>,
}

#[derive(Deserialize)]
struct WireModel {
    id: String,
    name: Option<String>,
    #[serde(flatten)]
    metadata: serde_json::Map<String, serde_json::Value>,
}

#[derive(Deserialize)]
struct RouterMetadata {
    context_length: Option<u32>,
    top_provider: Option<TopProvider>,
    supported_parameters: Option<Vec<String>>,
    architecture: Option<Architecture>,
}

#[derive(Deserialize)]
struct TopProvider {
    context_length: Option<u32>,
    max_completion_tokens: Option<u32>,
}

#[derive(Deserialize)]
struct Architecture {
    input_modalities: Option<Vec<String>>,
}

fn decode(bytes: &[u8], kind: ProviderKind) -> Result<Vec<Candidate>, &'static str> {
    let list: ModelList = serde_json::from_slice(bytes).map_err(|_| "Invalid model list.")?;
    if list.has_more == Some(true)
        || list.next.is_some()
        || list.next_cursor.is_some()
        || list
            .total_count
            .is_some_and(|total| total != list.data.len())
        || list.links.is_some_and(|links| links.next.is_some())
    {
        return Err("Provider returned an incomplete model list.");
    }
    if list.data.len() > MAX_MODELS {
        return Err("Model list exceeds size limit.");
    }
    let mut ids = HashSet::new();
    let mut models = Vec::with_capacity(list.data.len());
    for row in list.data {
        if row.id.trim().is_empty()
            || row.id.len() > 512
            || row.id.contains(char::is_control)
            || !ids.insert(row.id.clone())
        {
            return Err("Invalid or duplicate provider model ID.");
        }
        let mut model = Candidate {
            id: row.id,
            name: row
                .name
                .filter(|s| s.len() <= 256 && !s.contains(char::is_control)),
            context: None,
            output: None,
            capabilities: None,
        };
        if kind == ProviderKind::OpenRouter {
            let metadata: RouterMetadata = serde_json::from_value(row.metadata.into())
                .map_err(|_| "Invalid OpenRouter model metadata.")?;
            let top = metadata.top_provider;
            model.context = [
                metadata.context_length,
                top.as_ref().and_then(|p| p.context_length),
            ]
            .into_iter()
            .flatten()
            .filter(|v| *v > 0)
            .min();
            model.output = top.and_then(|p| p.max_completion_tokens).filter(|v| *v > 0);
            let inputs = metadata.architecture.and_then(|a| a.input_modalities);
            if metadata.supported_parameters.is_some() || inputs.is_some() {
                let parameters = metadata.supported_parameters.unwrap_or_default();
                let has = |s: &str| parameters.iter().any(|p| p == s);
                let tools = has("tools");
                let caps = ModelCapabilities {
                    tools,
                    tool_choice: tools && has("tool_choice"),
                    parallel_tools: tools && has("parallel_tool_calls"),
                    structured_output: has("structured_outputs"),
                    vision: inputs.is_some_and(|inputs| inputs.iter().any(|i| i == "image")),
                    ..Default::default()
                };
                model.capabilities = Some(caps.names().join(","));
            }
        }
        models.push(model);
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

pub(super) async fn fetch(source: &ModelProvider) -> Result<Vec<Candidate>, &'static str> {
    let mut url = source.base_url.clone();
    url.path_segments_mut()
        .map_err(|_| "Invalid provider URL.")?
        .pop_if_empty()
        .push("models");
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "Discovery client unavailable.")?;
    let mut request = client.get(url);
    // OpenRouter's official /models endpoint is public. Chat still uses the source's own key.
    let public_catalog =
        source.base_url.as_str().trim_end_matches('/') == super::OPENROUTER_BASE_URL;
    if !public_catalog && let Some(key) = source.api_key(|name| std::env::var(name).ok()).await? {
        request = request.bearer_auth(key);
    }
    let mut response = request.send().await.map_err(|_| "Cannot reach provider.")?;
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            401 | 403 => {
                "Provider rejected the credentials. Run /setup for this source in the terminal."
            }
            429 => "Provider rate limited the request.",
            404 => "Source does not expose a model list here; manual setup is available.",
            _ => "Provider model-list request failed.",
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Incomplete provider response.")?
    {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return Err("Model list exceeds size limit.");
        }
        bytes.extend_from_slice(&chunk);
    }
    decode(&bytes, source.kind)
}

#[derive(Default)]
pub(crate) struct Overrides {
    pub(crate) context: Option<u32>,
    pub(crate) output: Option<u32>,
    pub(crate) caps: Option<ModelCapabilities>,
}

impl Overrides {
    pub(crate) fn parse<'a>(options: impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut result = Self::default();
        for option in options {
            let (key, value) = option.split_once('=')?;
            match key {
                "context" if result.context.is_none() => result.context = Some(value.parse().ok()?),
                "output" if result.output.is_none() => result.output = Some(value.parse().ok()?),
                "caps" if result.caps.is_none() => {
                    result.caps = Some(ModelCapabilities::parse(value).ok()?)
                }
                _ => return None,
            }
        }
        Some(result)
    }
}

impl BrowseResult {
    pub(super) fn stale(
        previous: Option<Self>,
        reason: &'static str,
    ) -> Result<Self, CatalogError> {
        let mut list = previous.ok_or(CatalogError::DiscoveryUnavailable(reason))?;
        list.warning = Some(reason);
        Ok(list)
    }
    pub(super) fn cached(fetched_at: i64, json: &str) -> Result<Self, CatalogError> {
        Ok(Self {
            fetched_at,
            models: serde_json::from_str(json)
                .map_err(|_| CatalogError::InvalidStoredValue("discovery cache"))?,
            warning: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_rich_and_sparse_sources_without_guessing_limits() {
        let list = br#"{"total_count":1,"links":{"next":null},"data":[{"id":"org/chat","context_length":64000,
            "top_provider":{"context_length":32000,"max_completion_tokens":8000},
            "architecture":{"input_modalities":["text","image"]},"supported_parameters":["tools","tool_choice"]}]}"#;
        let rich = decode(list, ProviderKind::OpenRouter).unwrap().remove(0);
        assert_eq!(rich.context, Some(32000));
        assert_eq!(rich.output, Some(8000));
        assert_eq!(
            rich.capabilities.as_deref(),
            Some("text,tools,vision,tool_choice")
        );
        let sparse = decode(
            br#"{"data":[{"id":"org/chat"}]}"#,
            ProviderKind::OpenAiCompatible,
        )
        .unwrap()
        .remove(0);
        assert!(
            sparse.capabilities.is_none() && sparse.context.is_none() && sparse.output.is_none()
        );
        assert_ne!(sparse.choice("first"), sparse.choice("second"));
        assert_ne!(rich.choice("first"), sparse.choice("first"));
    }

    #[test]
    fn rejects_duplicate_malformed_and_partial_catalogs() {
        for bad in [
            r#"{"data":[{"id":"x"},{"id":"x"}]}"#,
            r#"{"data":[{"id":""}]}"#,
            r#"{"data":[],"links":{"next":"/models?offset=100"}}"#,
            r#"{"data":[],"total_count":1}"#,
            r#"{"data":[],"has_more":true}"#,
            "{}",
        ] {
            assert!(decode(bad.as_bytes(), ProviderKind::OpenRouter).is_err());
        }
    }
}
