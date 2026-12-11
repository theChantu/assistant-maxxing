pub(crate) mod tools;

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};

use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode, Url};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set,
    ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, TransactionTrait, TryInsertResult,
    sea_query::{Expr, ExprTrait, OnConflict},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::SqlitePool;
use thiserror::Error;

use crate::{
    config::WebSettings,
    entity::{web_daily_usage, web_fetch_authorization},
    identity::UserId,
};

const TAVILY_BASE_URL: &str = "https://api.tavily.com/";
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_PROVIDER_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_QUERY_BYTES: usize = 512;
const MAX_URL_BYTES: usize = 2_048;
const MAX_TITLE_BYTES: usize = 512;
const MAX_SNIPPET_BYTES: usize = 2_000;
const MAX_FETCH_CONTENT_BYTES: usize = 24 * 1024;
const SEARCH_RESULT_LIMIT: u8 = 5;
const FETCH_AUTHORIZATION_SECONDS: i64 = 24 * 60 * 60;

#[derive(Clone)]
pub(crate) struct WebService {
    quota: WebQuotaStore,
    provider: TavilyClient,
    search_daily_limit: u32,
    fetch_daily_limit: u32,
}

impl WebService {
    pub(crate) fn from_connection(db: DatabaseConnection, settings: WebSettings) -> Self {
        Self {
            quota: WebQuotaStore::from_connection(db),
            provider: TavilyClient::new(settings.tavily_api_key),
            search_daily_limit: settings.search_daily_limit,
            fetch_daily_limit: settings.fetch_daily_limit,
        }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool, settings: WebSettings) -> Self {
        Self {
            quota: WebQuotaStore::new(pool),
            provider: TavilyClient::new(settings.tavily_api_key),
            search_daily_limit: settings.search_daily_limit,
            fetch_daily_limit: settings.fetch_daily_limit,
        }
    }

    #[cfg(test)]
    fn with_base_url(pool: SqlitePool, settings: WebSettings, base_url: Url) -> Self {
        Self {
            quota: WebQuotaStore::new(pool),
            provider: TavilyClient::with_base_url(settings.tavily_api_key, base_url),
            search_daily_limit: settings.search_daily_limit,
            fetch_daily_limit: settings.fetch_daily_limit,
        }
    }

    pub(crate) async fn search(
        &self,
        user_id: UserId,
        query: &str,
        now: DateTime<Utc>,
    ) -> Result<WebSearchResponse, WebError> {
        validate_bounded_text(query, MAX_QUERY_BYTES).map_err(|_| WebError::InvalidQuery)?;
        self.quota
            .reserve(user_id, WebOperation::Search, self.search_daily_limit, now)
            .await?;
        let response = self.provider.search(query).await?;
        self.quota
            .authorize_fetch_urls(user_id, &response.results, now)
            .await?;
        Ok(response)
    }

    pub(crate) async fn fetch(
        &self,
        user_id: UserId,
        url: &str,
        focus: &str,
        supplied_by_user: bool,
        now: DateTime<Utc>,
    ) -> Result<WebFetchResponse, WebError> {
        let url = validate_public_url(url)?;
        validate_bounded_text(focus, MAX_QUERY_BYTES).map_err(|_| WebError::InvalidQuery)?;
        if !supplied_by_user && !self.quota.is_fetch_authorized(user_id, &url, now).await? {
            return Err(WebError::UrlNotAuthorized);
        }
        self.quota
            .reserve(user_id, WebOperation::Fetch, self.fetch_daily_limit, now)
            .await?;
        self.provider.fetch(&url, focus).await
    }
}

#[derive(Clone, Debug)]
struct WebQuotaStore {
    db: DatabaseConnection,
}

impl WebQuotaStore {
    fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    async fn reserve(
        &self,
        user_id: UserId,
        operation: WebOperation,
        limit: u32,
        now: DateTime<Utc>,
    ) -> Result<(), WebError> {
        let day_start = now.timestamp().div_euclid(86_400) * 86_400;
        let operation = operation.as_str().to_owned();
        let limit = i64::from(limit);
        let result = web_daily_usage::Entity::insert(web_daily_usage::ActiveModel {
            user_id: Set(user_id.as_i64()),
            utc_day_start_unix: Set(day_start),
            operation: Set(operation),
            request_count: Set(1),
            updated_at_unix: Set(now.timestamp()),
        })
        .on_conflict(
            OnConflict::columns([
                web_daily_usage::Column::UserId,
                web_daily_usage::Column::UtcDayStartUnix,
                web_daily_usage::Column::Operation,
            ])
            .value(
                web_daily_usage::Column::RequestCount,
                Expr::col((
                    web_daily_usage::Entity,
                    web_daily_usage::Column::RequestCount,
                ))
                .add(1),
            )
            .value(
                web_daily_usage::Column::UpdatedAtUnix,
                Expr::value(now.timestamp()),
            )
            .action_and_where(
                Expr::col((
                    web_daily_usage::Entity,
                    web_daily_usage::Column::RequestCount,
                ))
                .lt(limit),
            )
            .to_owned(),
        )
        .try_insert()
        .exec_with_returning(&self.db)
        .await?;

        if matches!(result, TryInsertResult::Inserted(_)) {
            Ok(())
        } else {
            Err(WebError::QuotaExceeded {
                limit: u32::try_from(limit).expect("configured web limit fits u32"),
                reset_at_unix: day_start + 86_400,
            })
        }
    }

    async fn authorize_fetch_urls(
        &self,
        user_id: UserId,
        results: &[WebSearchResult],
        now: DateTime<Utc>,
    ) -> Result<(), WebError> {
        let transaction = self.db.begin().await?;
        web_fetch_authorization::Entity::delete_many()
            .filter(web_fetch_authorization::Column::ExpiresAtUnix.lte(now.timestamp()))
            .exec(&transaction)
            .await?;
        for result in results {
            let url_sha256 = Sha256::digest(result.url.as_bytes()).to_vec();
            web_fetch_authorization::Entity::insert(web_fetch_authorization::ActiveModel {
                user_id: Set(user_id.as_i64()),
                url_sha256: Set(url_sha256),
                authorized_at_unix: Set(now.timestamp()),
                expires_at_unix: Set(now.timestamp() + FETCH_AUTHORIZATION_SECONDS),
            })
            .on_conflict(
                OnConflict::columns([
                    web_fetch_authorization::Column::UserId,
                    web_fetch_authorization::Column::UrlSha256,
                ])
                .update_columns([
                    web_fetch_authorization::Column::AuthorizedAtUnix,
                    web_fetch_authorization::Column::ExpiresAtUnix,
                ])
                .to_owned(),
            )
            .exec_without_returning(&transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    async fn is_fetch_authorized(
        &self,
        user_id: UserId,
        url: &Url,
        now: DateTime<Utc>,
    ) -> Result<bool, WebError> {
        let url_sha256 = Sha256::digest(url.as_str().as_bytes()).to_vec();
        let transaction = self.db.begin().await?;
        web_fetch_authorization::Entity::delete_many()
            .filter(web_fetch_authorization::Column::ExpiresAtUnix.lte(now.timestamp()))
            .exec(&transaction)
            .await?;
        let authorized =
            web_fetch_authorization::Entity::find_by_id((user_id.as_i64(), url_sha256))
                .filter(web_fetch_authorization::Column::ExpiresAtUnix.gt(now.timestamp()))
                .one(&transaction)
                .await?
                .is_some();
        transaction.commit().await?;
        Ok(authorized)
    }
}

#[derive(Clone, Copy)]
enum WebOperation {
    Search,
    Fetch,
}

impl WebOperation {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Fetch => "fetch",
        }
    }
}

#[derive(Clone)]
struct TavilyClient {
    http_client: Client,
    base_url: Url,
    api_key: String,
}

impl TavilyClient {
    fn new(api_key: String) -> Self {
        Self {
            http_client: provider_http_client(),
            base_url: Url::parse(TAVILY_BASE_URL).expect("Tavily base URL is valid"),
            api_key,
        }
    }

    #[cfg(test)]
    fn with_base_url(api_key: String, base_url: Url) -> Self {
        Self {
            http_client: provider_http_client(),
            base_url,
            api_key,
        }
    }

    async fn search(&self, query: &str) -> Result<WebSearchResponse, WebError> {
        let payload = TavilySearchRequest {
            query,
            search_depth: "basic",
            chunks_per_source: 2,
            max_results: SEARCH_RESULT_LIMIT,
            include_answer: false,
            include_raw_content: false,
            include_images: false,
        };
        let response: TavilySearchResponse = self.post("search", &payload).await?;
        let results = response
            .results
            .into_iter()
            .take(usize::from(SEARCH_RESULT_LIMIT))
            .filter_map(|result| {
                let url = validate_public_url(&result.url).ok()?;
                Some(WebSearchResult {
                    source_id: String::new(),
                    title: truncate_utf8(result.title.trim(), MAX_TITLE_BYTES),
                    url: url.to_string(),
                    snippet: truncate_utf8(result.content.trim(), MAX_SNIPPET_BYTES),
                })
            })
            .enumerate()
            .map(|(index, mut result)| {
                result.source_id = format!("source_{}", index + 1);
                result
            })
            .collect();
        Ok(WebSearchResponse {
            query: query.to_owned(),
            content_is_untrusted: true,
            results,
        })
    }

    async fn fetch(&self, url: &Url, focus: &str) -> Result<WebFetchResponse, WebError> {
        let payload = TavilyExtractRequest {
            urls: url.as_str(),
            query: focus,
            chunks_per_source: 5,
            extract_depth: "basic",
            include_images: false,
            format: "text",
            timeout: 6,
        };
        let response: TavilyExtractResponse = self.post("extract", &payload).await?;
        let result = response
            .results
            .into_iter()
            .next()
            .ok_or(WebError::Provider)?;
        let source_url = validate_public_url(&result.url)?;
        Ok(WebFetchResponse {
            source: WebCitation {
                url: source_url.to_string(),
                title: None,
            },
            focus: focus.to_owned(),
            content: truncate_utf8(result.raw_content.trim(), MAX_FETCH_CONTENT_BYTES),
            content_is_untrusted: true,
        })
    }

    async fn post<T: Serialize + ?Sized, R: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        payload: &T,
    ) -> Result<R, WebError> {
        let endpoint = self.base_url.join(path).map_err(|_| WebError::Provider)?;
        let response = self
            .http_client
            .post(endpoint)
            .bearer_auth(&self.api_key)
            .timeout(PROVIDER_TIMEOUT)
            .json(payload)
            .send()
            .await
            .map_err(|_| WebError::Provider)?;
        if response.status() != StatusCode::OK {
            return Err(WebError::Provider);
        }
        let body = bounded_response_body(response).await?;
        serde_json::from_slice(&body).map_err(|_| WebError::Provider)
    }
}

fn provider_http_client() -> Client {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("fixed web provider client configuration is valid")
}

async fn bounded_response_body(mut response: reqwest::Response) -> Result<Vec<u8>, WebError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_PROVIDER_RESPONSE_BYTES as u64)
    {
        return Err(WebError::Provider);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| WebError::Provider)? {
        if body.len().saturating_add(chunk.len()) > MAX_PROVIDER_RESPONSE_BYTES {
            return Err(WebError::Provider);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(crate) fn validate_public_url(value: &str) -> Result<Url, WebError> {
    if value.len() > MAX_URL_BYTES {
        return Err(WebError::InvalidUrl);
    }
    let mut url = Url::parse(value).map_err(|_| WebError::InvalidUrl)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(WebError::InvalidUrl);
    }
    if url.port().is_some_and(|port| {
        (url.scheme() == "http" && port != 80) || (url.scheme() == "https" && port != 443)
    }) {
        return Err(WebError::InvalidUrl);
    }
    let host = url
        .host_str()
        .ok_or(WebError::InvalidUrl)?
        .to_ascii_lowercase();
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(&host);
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !is_public_ip(ip) {
            return Err(WebError::InvalidUrl);
        }
    } else if host.ends_with('.') || is_private_hostname(host) {
        return Err(WebError::InvalidUrl);
    }
    url.set_fragment(None);
    Ok(url)
}

pub(crate) fn public_urls_in_user_input(user_input: &str) -> Vec<String> {
    const MAX_USER_URLS: usize = 16;
    let mut urls = Vec::new();
    let mut cursor = 0;
    while cursor < user_input.len() {
        let remaining = &user_input[cursor..];
        let relative_start = match (remaining.find("https://"), remaining.find("http://")) {
            (Some(https), Some(http)) => https.min(http),
            (Some(start), None) | (None, Some(start)) => start,
            (None, None) => break,
        };
        let start = cursor + relative_start;
        let candidate = &user_input[start..];
        let end = candidate
            .char_indices()
            .take_while(|(index, _)| *index <= MAX_URL_BYTES)
            .find_map(|(index, character)| {
                (character.is_whitespace() || matches!(character, '"' | '\'' | '<' | '>'))
                    .then_some(index)
            });
        let Some(end) =
            end.or_else(|| (candidate.len() <= MAX_URL_BYTES).then_some(candidate.len()))
        else {
            let mut advance = candidate.len().min(MAX_URL_BYTES);
            while !candidate.is_char_boundary(advance) {
                advance -= 1;
            }
            cursor = start + advance.max("https://".len());
            continue;
        };
        let candidate = candidate[..end].trim_end_matches(|character: char| {
            matches!(
                character,
                '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}'
            )
        });
        if let Ok(url) = validate_public_url(candidate) {
            let url = url.to_string();
            if !urls.contains(&url) {
                urls.push(url);
                if urls.len() == MAX_USER_URLS {
                    break;
                }
            }
        }
        cursor = start + end.max("https://".len());
    }
    urls
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PublicFetchError {
    InvalidUrl,
    Unavailable,
    TooLarge,
}

/// Downloads a public `https://` resource for user-supplied URLs. Every resolved address must
/// be public, redirects are refused, and the body is capped at `max_bytes`.
pub(crate) async fn fetch_public_https(
    value: &str,
    max_bytes: usize,
    timeout: std::time::Duration,
) -> Result<Vec<u8>, PublicFetchError> {
    let url = validate_public_url(value).map_err(|_| PublicFetchError::InvalidUrl)?;
    if url.scheme() != "https" {
        return Err(PublicFetchError::InvalidUrl);
    }
    let host = url.host_str().ok_or(PublicFetchError::InvalidUrl)?;
    let port = url
        .port_or_known_default()
        .ok_or(PublicFetchError::InvalidUrl)?;
    let addresses = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| PublicFetchError::Unavailable)?
        .collect::<Vec<std::net::SocketAddr>>();
    if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
        return Err(PublicFetchError::InvalidUrl);
    }
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|_| PublicFetchError::Unavailable)?;
    let mut response = client
        .get(url)
        .timeout(timeout)
        .send()
        .await
        .map_err(|_| PublicFetchError::Unavailable)?;
    if response.status() != StatusCode::OK {
        return Err(PublicFetchError::Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(PublicFetchError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| PublicFetchError::Unavailable)?
    {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(PublicFetchError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_ipv4(ip),
        IpAddr::V6(ip) => is_public_ipv6(ip),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let value = u32::from(ip);
    !matches!(
        value,
        0x0000_0000..=0x00ff_ffff
            | 0x0a00_0000..=0x0aff_ffff
            | 0x6440_0000..=0x647f_ffff
            | 0x7f00_0000..=0x7fff_ffff
            | 0xa9fe_0000..=0xa9fe_ffff
            | 0xac10_0000..=0xac1f_ffff
            | 0xc000_0000..=0xc000_00ff
            | 0xc000_0200..=0xc000_02ff
            | 0xc058_6300..=0xc058_63ff
            | 0xc0a8_0000..=0xc0a8_ffff
            | 0xc612_0000..=0xc613_ffff
            | 0xc633_6400..=0xc633_64ff
            | 0xcb00_7100..=0xcb00_71ff
            | 0xe000_0000..=0xffff_ffff
    )
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(ipv4) = ip.to_ipv4_mapped() {
        return is_public_ipv4(ipv4);
    }
    let value = u128::from(ip);
    let is_global_unicast = value & (0xe000_u128 << 112) == (0x2000_u128 << 112);
    let is_protocol_assignment = value & (u128::MAX << 105) == (0x2001_0000_u128 << 96);
    let is_documentation = value & (u128::MAX << 96) == (0x2001_0db8_u128 << 96);
    let is_additional_documentation = value & (u128::MAX << 108) == (0x3fff_0000_u128 << 96);
    is_global_unicast
        && !is_protocol_assignment
        && !is_documentation
        && !is_additional_documentation
}

fn is_private_hostname(host: &str) -> bool {
    const PRIVATE_SUFFIXES: [&str; 7] = [
        "localhost",
        "local",
        "internal",
        "home",
        "lan",
        "localdomain",
        "invalid",
    ];
    !host.contains('.')
        || PRIVATE_SUFFIXES
            .iter()
            .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

fn validate_bounded_text(value: &str, max_bytes: usize) -> Result<(), ()> {
    if value.trim().is_empty() || value.len() > max_bytes {
        Err(())
    } else {
        Ok(())
    }
}

fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_owned()
}

#[derive(Debug, Serialize)]
struct TavilySearchRequest<'a> {
    query: &'a str,
    search_depth: &'static str,
    chunks_per_source: u8,
    max_results: u8,
    include_answer: bool,
    include_raw_content: bool,
    include_images: bool,
}

#[derive(Debug, Deserialize)]
struct TavilySearchResponse {
    results: Vec<TavilySearchResult>,
}

#[derive(Debug, Deserialize)]
struct TavilySearchResult {
    title: String,
    url: String,
    content: String,
}

#[derive(Debug, Serialize)]
struct TavilyExtractRequest<'a> {
    urls: &'a str,
    query: &'a str,
    chunks_per_source: u8,
    extract_depth: &'static str,
    include_images: bool,
    format: &'static str,
    timeout: u8,
}

#[derive(Debug, Deserialize)]
struct TavilyExtractResponse {
    results: Vec<TavilyExtractResult>,
}

#[derive(Debug, Deserialize)]
struct TavilyExtractResult {
    url: String,
    raw_content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct WebSearchResponse {
    pub(crate) query: String,
    pub(crate) content_is_untrusted: bool,
    pub(crate) results: Vec<WebSearchResult>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct WebSearchResult {
    pub(crate) source_id: String,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) snippet: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct WebFetchResponse {
    pub(crate) source: WebCitation,
    pub(crate) focus: String,
    pub(crate) content: String,
    pub(crate) content_is_untrusted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct WebCitation {
    pub(crate) url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
}

#[derive(Debug, Error)]
pub(crate) enum WebError {
    #[error("web query is invalid")]
    InvalidQuery,
    #[error("web URL is invalid or explicitly local")]
    InvalidUrl,
    #[error("web URL was not supplied by the user or returned by search")]
    UrlNotAuthorized,
    #[error("daily web limit of {limit} reached until {reset_at_unix}")]
    QuotaExceeded { limit: u32, reset_at_unix: i64 },
    #[error("web provider request failed")]
    Provider,
    #[error("web usage persistence failed")]
    Database(#[from] sea_orm::DbErr),
}

#[cfg(test)]
mod tests {
    use std::time::Duration as StdDuration;

    use chrono::{TimeZone, Utc};
    use reqwest::Url;
    use sqlx::{
        SqlitePool,
        sqlite::{SqliteConnectOptions, SqliteJournalMode},
    };
    use tempfile::TempDir;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path},
    };

    use crate::{
        config::WebSettings,
        identity::{IdentityStore, UserId},
        storage::connect_with_options,
        transport::test_principal,
    };

    use super::{
        WebError, WebOperation, WebQuotaStore, WebService, public_urls_in_user_input,
        truncate_utf8, validate_public_url,
    };

    fn timestamp(day: u32) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, day, 12, 0, 0)
            .single()
            .unwrap()
    }

    #[test]
    fn accepts_public_urls_and_strips_fragments() {
        let url = validate_public_url("https://www.rust-lang.org/learn#start").unwrap();
        assert_eq!(url.as_str(), "https://www.rust-lang.org/learn");
        assert!(validate_public_url("http://8.8.8.8/").is_ok());
        assert!(validate_public_url("https://[2606:4700:4700::1111]/").is_ok());
    }

    #[test]
    fn rejects_non_public_or_unsafe_urls() {
        for value in [
            "file:///etc/passwd",
            "https://user:password@example.com/",
            "https://example.com:8443/",
            "http://localhost/",
            "http://service.internal/",
            "http://service.internal./",
            "http://localhost./",
            "http://printer/",
            "http://127.0.0.1/",
            "http://10.0.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://192.168.1.1/",
            "http://[::1]/",
            "http://[fc00::1]/",
            "http://[2001:db8::1]/",
        ] {
            assert!(
                matches!(validate_public_url(value), Err(WebError::InvalidUrl)),
                "URL should be rejected: {value}"
            );
        }
    }

    #[test]
    fn extracts_bounded_exact_public_urls_from_common_user_input() {
        let input = concat!(
            "Read [the guide](https://www.rust-lang.org/learn).\u{2003}",
            "Then see https://blog.rust-lang.org/2026/08/20/release!, ",
            "but ignore http://127.0.0.1/."
        );
        assert_eq!(
            public_urls_in_user_input(input),
            vec![
                "https://www.rust-lang.org/learn".to_owned(),
                "https://blog.rust-lang.org/2026/08/20/release".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn reserves_quotas_atomically_by_owner_operation_and_utc_day() {
        let (_directory, pool, owner) = test_database().await;
        let other = insert_user(&pool).await;
        let quota = WebQuotaStore::new(pool);

        quota
            .reserve(owner, WebOperation::Search, 1, timestamp(5))
            .await
            .unwrap();
        assert!(matches!(
            quota
                .reserve(owner, WebOperation::Search, 1, timestamp(5))
                .await,
            Err(WebError::QuotaExceeded { limit: 1, .. })
        ));
        quota
            .reserve(owner, WebOperation::Fetch, 1, timestamp(5))
            .await
            .unwrap();
        quota
            .reserve(other, WebOperation::Search, 1, timestamp(5))
            .await
            .unwrap();
        quota
            .reserve(owner, WebOperation::Search, 1, timestamp(6))
            .await
            .unwrap();

        let (left, right) = tokio::join!(
            quota.reserve(other, WebOperation::Fetch, 1, timestamp(6)),
            quota.reserve(other, WebOperation::Fetch, 1, timestamp(6)),
        );
        assert_eq!(usize::from(left.is_ok()) + usize::from(right.is_ok()), 1);
        assert_eq!(
            usize::from(matches!(left, Err(WebError::QuotaExceeded { .. })))
                + usize::from(matches!(right, Err(WebError::QuotaExceeded { .. }))),
            1
        );
    }

    #[tokio::test]
    async fn searches_with_bounded_untrusted_citation_results() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .and(header("authorization", "Bearer tavily-secret"))
            .and(body_json(serde_json::json!({
                "query": "current Rust release",
                "search_depth": "basic",
                "chunks_per_source": 2,
                "max_results": 5,
                "include_answer": false,
                "include_raw_content": false,
                "include_images": false
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [
                    {"title": "Rust", "url": "https://www.rust-lang.org/", "content": "Official release information"},
                    {"title": "Private", "url": "http://127.0.0.1/", "content": "discard me"}
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/extract"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "url": "https://www.rust-lang.org/",
                    "raw_content": "Authorized exact search result"
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, pool, owner) = test_database().await;
        let other = insert_user(&pool).await;
        let service = test_service(pool, &server, 2, 2);

        let result = service
            .search(owner, "current Rust release", timestamp(5))
            .await
            .unwrap();

        assert!(result.content_is_untrusted);
        assert_eq!(result.results.len(), 1);
        assert_eq!(result.results[0].source_id, "source_1");
        assert_eq!(result.results[0].url, "https://www.rust-lang.org/");

        let fetched = service
            .fetch(
                owner,
                "https://www.rust-lang.org/",
                "release details",
                false,
                timestamp(5),
            )
            .await
            .unwrap();
        assert_eq!(fetched.content, "Authorized exact search result");
        assert!(matches!(
            service
                .fetch(
                    owner,
                    "https://www.rust-lang.org/?private=value",
                    "release details",
                    false,
                    timestamp(5),
                )
                .await,
            Err(WebError::UrlNotAuthorized)
        ));
        assert!(matches!(
            service
                .fetch(
                    owner,
                    "https://www.rust-lang.org/",
                    "release details",
                    false,
                    timestamp(6),
                )
                .await,
            Err(WebError::UrlNotAuthorized)
        ));
        assert!(matches!(
            service
                .fetch(
                    other,
                    "https://www.rust-lang.org/",
                    "release details",
                    false,
                    timestamp(5),
                )
                .await,
            Err(WebError::UrlNotAuthorized)
        ));
    }

    #[tokio::test]
    async fn fetches_focused_content_with_a_source_citation() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/extract"))
            .and(header("authorization", "Bearer tavily-secret"))
            .and(body_json(serde_json::json!({
                "urls": "https://www.rust-lang.org/learn",
                "query": "ownership overview",
                "chunks_per_source": 5,
                "extract_depth": "basic",
                "include_images": false,
                "format": "text",
                "timeout": 6
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "results": [{
                    "url": "https://www.rust-lang.org/learn",
                    "raw_content": "Ownership controls how Rust manages memory."
                }],
                "failed_results": []
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, pool, owner) = test_database().await;
        let service = test_service(pool, &server, 2, 2);

        let result = service
            .fetch(
                owner,
                "https://www.rust-lang.org/learn",
                "ownership overview",
                true,
                timestamp(5),
            )
            .await
            .unwrap();

        assert!(result.content_is_untrusted);
        assert_eq!(result.source.url, "https://www.rust-lang.org/learn");
        assert!(result.content.contains("Rust manages memory"));
    }

    #[tokio::test]
    async fn provider_failures_consume_quota_without_exposing_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(500).set_body_string("provider secret detail"))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, pool, owner) = test_database().await;
        let service = test_service(pool, &server, 1, 1);

        assert!(matches!(
            service.search(owner, "first attempt", timestamp(5)).await,
            Err(WebError::Provider)
        ));
        assert!(matches!(
            service.search(owner, "second attempt", timestamp(5)).await,
            Err(WebError::QuotaExceeded { limit: 1, .. })
        ));
    }

    #[tokio::test]
    async fn rejects_oversized_provider_responses_before_parsing() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search"))
            .respond_with(ResponseTemplate::new(200).set_body_string("x".repeat(65 * 1024)))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, pool, owner) = test_database().await;
        let service = test_service(pool, &server, 1, 1);

        assert!(matches!(
            service.search(owner, "bounded request", timestamp(5)).await,
            Err(WebError::Provider)
        ));
    }

    #[test]
    fn truncates_utf8_without_splitting_characters() {
        assert_eq!(truncate_utf8("abéz", 3), "ab");
        assert_eq!(truncate_utf8("abéz", 4), "abé");
    }

    fn test_service(pool: SqlitePool, server: &MockServer, search: u32, fetch: u32) -> WebService {
        WebService::with_base_url(
            pool,
            WebSettings {
                tavily_api_key: "tavily-secret".to_owned(),
                search_daily_limit: search,
                fetch_daily_limit: fetch,
            },
            Url::parse(&format!("{}/", server.uri())).unwrap(),
        )
    }

    async fn test_database() -> (TempDir, SqlitePool, UserId) {
        let directory = crate::test_folders::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(StdDuration::from_secs(5));
        let pool = connect_with_options(options).await.unwrap();
        let owner = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("123456789"), chrono_tz::UTC, timestamp(5))
            .await
            .unwrap();
        (directory, pool, owner.id)
    }

    async fn insert_user(pool: &SqlitePool) -> UserId {
        let result = sqlx::query(
            "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('member', 'active', 1, 1)",
        )
        .execute(pool)
        .await
        .unwrap();
        UserId::from_i64(result.last_insert_rowid())
    }
}
