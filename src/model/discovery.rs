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

/// Limit fields some OpenAI-compatible providers (such as Groq) add to model list entries.
#[derive(Deserialize)]
struct CompatibleMetadata {
    context_window: Option<u32>,
    max_completion_tokens: Option<u32>,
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
        if kind == ProviderKind::OpenAiCompatible
            && let Ok(limits) =
                serde_json::from_value::<CompatibleMetadata>(row.metadata.clone().into())
        {
            model.context = limits.context_window.filter(|v| *v > 0);
            model.output = limits.max_completion_tokens.filter(|v| *v > 0);
        }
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
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "Discovery client unavailable.")?;
    let base = source.base_url.as_str().trim_end_matches('/');
    if base == super::GEMINI_BASE_URL {
        return fetch_gemini(source, &client).await;
    }
    let mut url = source.base_url.clone();
    url.path_segments_mut()
        .map_err(|_| "Invalid provider URL.")?
        .pop_if_empty()
        .push("models");
    let mut request = client.get(url);
    // OpenRouter's official /models endpoint is public. Chat still uses the source's own key.
    let public_catalog = base == super::OPENROUTER_BASE_URL;
    if !public_catalog && let Some(key) = source.api_key(|name| std::env::var(name).ok()).await? {
        request = request.bearer_auth(key);
    }
    decode(&read_bounded(request).await?, source.kind)
}

/// Sends a model-list request and reads at most `MAX_BYTES` of a successful response.
async fn read_bounded(request: reqwest::RequestBuilder) -> Result<Vec<u8>, &'static str> {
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
    Ok(bytes)
}

/// Gemini's OpenAI-compatible `/models` list omits token limits, so read Google's native list,
/// which reports them. Chat still uses the OpenAI-compatible endpoint with the same model IDs.
async fn fetch_gemini(
    source: &ModelProvider,
    client: &Client,
) -> Result<Vec<Candidate>, &'static str> {
    let key = source
        .api_key(|name| std::env::var(name).ok())
        .await?
        .ok_or("Gemini needs an API key. Run /setup gemini in the terminal.")?;
    let mut models = Vec::new();
    let mut page_token: Option<String> = None;
    loop {
        let mut url = reqwest::Url::parse(GEMINI_NATIVE_MODELS_URL).expect("valid constant URL");
        url.query_pairs_mut().append_pair("pageSize", "1000");
        if let Some(token) = &page_token {
            url.query_pairs_mut().append_pair("pageToken", token);
        }
        let request = client.get(url).header("x-goog-api-key", &key);
        let page = decode_gemini(&read_bounded(request).await?)?;
        models.extend(page.models);
        if models.len() > MAX_MODELS {
            return Err("Model list exceeds size limit.");
        }
        match page.next_page_token {
            Some(token) if Some(&token) != page_token.as_ref() => page_token = Some(token),
            Some(_) => return Err("Provider returned an incomplete model list."),
            None => break,
        }
    }
    let mut ids = HashSet::new();
    models.retain(|model| ids.insert(model.id.clone()));
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

const GEMINI_NATIVE_MODELS_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";

struct GeminiPage {
    models: Vec<Candidate>,
    next_page_token: Option<String>,
}

/// Keeps chat-capable models from one page of Google's native model list. IDs drop the
/// `models/` prefix, matching what the OpenAI-compatible chat endpoint expects.
fn decode_gemini(bytes: &[u8]) -> Result<GeminiPage, &'static str> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct List {
        #[serde(default)]
        models: Vec<Model>,
        next_page_token: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Model {
        name: String,
        display_name: Option<String>,
        input_token_limit: Option<u32>,
        output_token_limit: Option<u32>,
        #[serde(default, alias = "supportedActions")]
        supported_generation_methods: Vec<String>,
    }
    let list: List = serde_json::from_slice(bytes).map_err(|_| "Invalid model list.")?;
    let mut models = Vec::new();
    for model in list.models {
        if !model
            .supported_generation_methods
            .iter()
            .any(|method| method == "generateContent")
        {
            continue;
        }
        let id = model.name.strip_prefix("models/").unwrap_or(&model.name);
        if id.trim().is_empty() || id.len() > 512 || id.contains(char::is_control) {
            return Err("Invalid or duplicate provider model ID.");
        }
        models.push(Candidate {
            id: id.to_owned(),
            name: model
                .display_name
                .filter(|s| s.len() <= 256 && !s.contains(char::is_control)),
            context: model.input_token_limit.filter(|v| *v > 0),
            output: model.output_token_limit.filter(|v| *v > 0),
            // Google's list doesn't report tool or image support; administrators add them.
            capabilities: None,
        });
    }
    Ok(GeminiPage {
        models,
        next_page_token: list.next_page_token.filter(|token| !token.is_empty()),
    })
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
    fn reads_gemini_chat_models_and_limits_from_the_native_list() {
        let page = decode_gemini(
            br#"{"models":[
                {"name":"models/gemini-3.8-flash","displayName":"Gemini 3.8 Flash",
                 "inputTokenLimit":1048576,"outputTokenLimit":65536,
                 "supportedGenerationMethods":["generateContent","countTokens"]},
                {"name":"models/gemini-embedding-001","inputTokenLimit":2048,
                 "supportedGenerationMethods":["embedContent"]},
                {"name":"models/gemini-3.5-flash-lite","supportedActions":["generateContent"]}
            ],"nextPageToken":"next"}"#,
        )
        .unwrap();
        assert_eq!(page.next_page_token.as_deref(), Some("next"));
        let ids: Vec<_> = page.models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gemini-3.8-flash", "gemini-3.5-flash-lite"]);
        let flash = &page.models[0];
        assert_eq!(flash.name.as_deref(), Some("Gemini 3.8 Flash"));
        assert_eq!(
            (flash.context, flash.output),
            (Some(1_048_576), Some(65_536))
        );
        assert!(flash.capabilities.is_none());

        let last = decode_gemini(br#"{"models":[],"nextPageToken":""}"#).unwrap();
        assert!(last.next_page_token.is_none());
        assert!(decode_gemini(b"not json").is_err());
    }

    #[test]
    fn reads_limits_reported_by_compatible_sources_like_groq() {
        let list = br#"{"object":"list","data":[{"id":"openai/gpt-oss-120b","object":"model",
            "owned_by":"OpenAI","active":true,"context_window":131072,"max_completion_tokens":65536},
            {"id":"odd","context_window":"large"}]}"#;
        let models = decode(list, ProviderKind::OpenAiCompatible).unwrap();
        let groq = models
            .iter()
            .find(|m| m.id == "openai/gpt-oss-120b")
            .unwrap();
        assert_eq!((groq.context, groq.output), (Some(131072), Some(65536)));
        assert!(groq.capabilities.is_none());
        let odd = models.iter().find(|m| m.id == "odd").unwrap();
        assert_eq!((odd.context, odd.output), (None, None));
    }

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
