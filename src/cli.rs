use std::{
    env, fmt,
    io::{self, Write},
    path::{Path, PathBuf},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use clap::{Args, Parser, Subcommand};
use reqwest::{StatusCode, Url, header};
use serde::de::DeserializeOwned;

use crate::http::v1::{
    API_VERSION, CommandsResponse, DeleteAccountRequest, ErrorResponse, ExecuteRequest,
    ExecuteResponse, MeResponse, UserDataRestoreResponse,
};

const DEFAULT_API_URL: &str = "http://127.0.0.1:3000";
const MAX_API_RESPONSE_BYTES: usize = 15 * 1024 * 1024;
const MAX_USER_DATA_BYTES: usize = 10 * 1024 * 1024;

#[derive(Parser)]
#[command(
    name = "assistant-cli",
    version,
    about = "HTTP client for assistant-maxxing",
    after_help = "Configuration:\n  ASSISTANT_API_URL    API base URL (default: http://127.0.0.1:3000)\n  ASSISTANT_API_TOKEN  Bearer token (required)"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: CliCommand,
}

#[derive(Subcommand)]
pub enum CliCommand {
    /// Execute one assistant input.
    Exec(ExecArgs),
    /// Execute each line read from standard input until EOF or /quit.
    Chat(ChatArgs),
    /// List commands supported by the server.
    Commands,
    /// Show the authenticated identity.
    Me,
    /// Export all portable user data to a JSON archive.
    DataExport(DataExportArgs),
    /// Atomically replace portable user data from a JSON archive.
    DataRestore(DataRestoreArgs),
    /// Permanently delete the authenticated account and revoke its credentials.
    AccountDelete(AccountDeleteArgs),
}

#[derive(Args)]
pub struct DataExportArgs {
    /// JSON archive output path.
    pub output: PathBuf,

    /// Allow an existing output file to be overwritten.
    #[arg(long)]
    pub force: bool,
}

#[derive(Args)]
pub struct DataRestoreArgs {
    /// JSON archive input path.
    pub input: PathBuf,

    /// Reuse this key only when deliberately retrying the same archive.
    #[arg(long, value_parser = parse_idempotency_key)]
    pub idempotency_key: Option<String>,
}

#[derive(Args)]
pub struct AccountDeleteArgs {
    /// Confirm permanent account deletion.
    #[arg(long, required = true)]
    pub confirm_delete_my_account: bool,
}

#[derive(Args)]
pub struct ExecArgs {
    /// Reuse a key for a deliberate retry instead of generating a new UUID.
    #[arg(long, value_parser = parse_idempotency_key)]
    pub idempotency_key: Option<String>,

    /// Transport used for asynchronous delivery, or auto to use an owned transport.
    #[arg(long, default_value = "auto")]
    pub delivery_transport: String,

    /// Write a returned artifact to this path instead of its sanitized server filename.
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Allow an existing artifact output file to be overwritten.
    #[arg(long)]
    pub force: bool,

    /// Assistant text or slash command.
    #[arg(required = true, num_args = 1.., trailing_var_arg = true, allow_hyphen_values = true)]
    pub input: Vec<String>,
}

#[derive(Args)]
pub struct ChatArgs {
    /// Transport used for asynchronous delivery, or auto to use an owned transport.
    #[arg(long, default_value = "auto")]
    pub delivery_transport: String,

    /// Write returned artifacts to this path instead of their sanitized server filename.
    #[arg(short, long)]
    pub output: Option<PathBuf>,

    /// Allow an existing artifact output file to be overwritten.
    #[arg(long)]
    pub force: bool,
}

fn parse_idempotency_key(value: &str) -> Result<String, String> {
    if value.is_empty()
        || value.trim().is_empty()
        || value.len() > 128
        || !value.bytes().all(|byte| (0x20..=0x7e).contains(&byte))
    {
        return Err("must be 1-128 printable ASCII characters".to_owned());
    }
    Ok(value.to_owned())
}

pub struct CliConfig {
    base_url: Url,
    token: Secret,
}

impl CliConfig {
    pub fn from_env() -> Result<Self, CliError> {
        let base_url = match env::var("ASSISTANT_API_URL") {
            Ok(value) => value,
            Err(env::VarError::NotPresent) => DEFAULT_API_URL.to_owned(),
            Err(env::VarError::NotUnicode(_)) => {
                return Err(CliError::local(
                    "ASSISTANT_API_URL must contain valid Unicode",
                ));
            }
        };
        let token = match env::var("ASSISTANT_API_TOKEN") {
            Ok(value) => value,
            Err(env::VarError::NotPresent) => {
                return Err(CliError::local("ASSISTANT_API_TOKEN is required"));
            }
            Err(env::VarError::NotUnicode(_)) => {
                return Err(CliError::local(
                    "ASSISTANT_API_TOKEN must contain valid Unicode",
                ));
            }
        };
        Self::new(&base_url, token)
    }

    pub fn new(base_url: &str, token: String) -> Result<Self, CliError> {
        if token.is_empty() || !token.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
            return Err(CliError::local("ASSISTANT_API_TOKEN is invalid"));
        }

        let mut base_url = Url::parse(base_url)
            .map_err(|_| CliError::local("ASSISTANT_API_URL is not a valid URL"))?;
        if !matches!(base_url.scheme(), "http" | "https")
            || base_url.cannot_be_a_base()
            || !base_url.username().is_empty()
            || base_url.password().is_some()
            || base_url.query().is_some()
            || base_url.fragment().is_some()
        {
            return Err(CliError::local(
                "ASSISTANT_API_URL must be an HTTP(S) base URL without credentials, query, or fragment",
            ));
        }
        if !base_url.path().ends_with('/') {
            let path = format!("{}/", base_url.path());
            base_url.set_path(&path);
        }

        Ok(Self {
            base_url,
            token: Secret(token),
        })
    }
}

impl fmt::Debug for CliConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let base_url = self.token.redact(self.base_url.as_str());
        formatter
            .debug_struct("CliConfig")
            .field("base_url", &base_url)
            .field("token", &self.token)
            .finish()
    }
}

struct Secret(String);

impl Secret {
    fn expose(&self) -> &str {
        &self.0
    }

    fn redact(&self, value: &str) -> String {
        value.replace(self.expose(), "[REDACTED]")
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[REDACTED]")
    }
}

pub struct ApiClient {
    client: reqwest::Client,
    base_url: Url,
    authorization: header::HeaderValue,
    token: Secret,
}

impl ApiClient {
    pub fn new(config: CliConfig) -> Result<Self, CliError> {
        let mut authorization =
            header::HeaderValue::from_str(&format!("Bearer {}", config.token.expose()))
                .map_err(|_| CliError::local("ASSISTANT_API_TOKEN is invalid"))?;
        authorization.set_sensitive(true);
        let client = reqwest::Client::builder()
            .https_only(config.base_url.scheme() == "https")
            .build()
            .map_err(|_| CliError::unexpected("failed to initialize the HTTP client"))?;
        Ok(Self {
            client,
            base_url: config.base_url,
            authorization,
            token: config.token,
        })
    }

    pub async fn execute(
        &self,
        input: String,
        delivery_transport: String,
        idempotency_key: &str,
    ) -> Result<ExecuteResponse, CliError> {
        parse_idempotency_key(idempotency_key).map_err(CliError::local)?;
        let request = ExecuteRequest {
            input,
            delivery_transport: (delivery_transport != "auto").then_some(delivery_transport),
        };
        let response = self
            .authorized(self.client.post(self.endpoint("api/v1/execute")?))
            .header("Idempotency-Key", idempotency_key)
            .json(&request)
            .send()
            .await
            .map_err(|_| CliError::unavailable("assistant API is unavailable"))?;
        let mut response: ExecuteResponse = self.decode(response).await?;
        response.request_id = self.token.redact(&response.request_id);
        response.outcome = self.token.redact(&response.outcome);
        for approval in &mut response.approvals {
            approval.id = self.token.redact(&approval.id);
            approval.display = self.token.redact(&approval.display);
        }
        if let Some(artifact) = &mut response.artifact {
            artifact.file_name = self.token.redact(&artifact.file_name);
            artifact.media_type = self.token.redact(&artifact.media_type);
        }
        Ok(response)
    }

    pub async fn commands(&self) -> Result<CommandsResponse, CliError> {
        let response = self
            .authorized(self.client.get(self.endpoint("api/v1/commands")?))
            .send()
            .await
            .map_err(|_| CliError::unavailable("assistant API is unavailable"))?;
        let mut response: CommandsResponse = self.decode(response).await?;
        response.request_id = self.token.redact(&response.request_id);
        for command in &mut response.commands {
            command.name = self.token.redact(&command.name);
            command.usage = self.token.redact(&command.usage);
            command.argument_policy = self.token.redact(&command.argument_policy);
        }
        Ok(response)
    }

    pub async fn me(&self) -> Result<MeResponse, CliError> {
        let response = self
            .authorized(self.client.get(self.endpoint("api/v1/me")?))
            .send()
            .await
            .map_err(|_| CliError::unavailable("assistant API is unavailable"))?;
        let mut response: MeResponse = self.decode(response).await?;
        response.request_id = self.token.redact(&response.request_id);
        response.identity.id = self.token.redact(&response.identity.id);
        response.identity.role = self.token.redact(&response.identity.role);
        response.identity.timezone = self.token.redact(&response.identity.timezone);
        Ok(response)
    }

    pub async fn export_user_data(&self) -> Result<Vec<u8>, CliError> {
        let response = self
            .authorized(self.client.get(self.endpoint("api/v1/user-data")?))
            .send()
            .await
            .map_err(|_| CliError::unavailable("assistant API is unavailable"))?;
        let (status, body) = read_response_body(response).await?;
        if status.is_success() {
            if body.len() > MAX_USER_DATA_BYTES {
                return Err(CliError::unexpected(
                    "user data archive exceeds the 10 MiB limit",
                ));
            }
            serde_json::from_slice::<serde_json::Value>(&body)
                .map_err(|_| CliError::unexpected("assistant API returned an invalid archive"))?;
            Ok(body)
        } else {
            Err(self.decode_error(status, &body))
        }
    }

    pub async fn restore_user_data(
        &self,
        archive: Vec<u8>,
        idempotency_key: &str,
    ) -> Result<UserDataRestoreResponse, CliError> {
        parse_idempotency_key(idempotency_key).map_err(CliError::local)?;
        if archive.len() > MAX_USER_DATA_BYTES {
            return Err(CliError::local(
                "user data archive exceeds the 10 MiB limit",
            ));
        }
        let response = self
            .authorized(self.client.put(self.endpoint("api/v1/user-data")?))
            .header("Idempotency-Key", idempotency_key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(archive)
            .send()
            .await
            .map_err(|_| CliError::unavailable("assistant API is unavailable"))?;
        self.decode(response).await
    }

    pub async fn delete_account(&self) -> Result<(), CliError> {
        let response = self
            .authorized(self.client.delete(self.endpoint("api/v1/account")?))
            .json(&DeleteAccountRequest {
                confirmation: "DELETE MY ACCOUNT".to_owned(),
            })
            .send()
            .await
            .map_err(|_| CliError::unavailable("assistant API is unavailable"))?;
        let (status, body) = read_response_body(response).await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(self.decode_error(status, &body))
        }
    }

    fn endpoint(&self, path: &str) -> Result<Url, CliError> {
        self.base_url
            .join(path)
            .map_err(|_| CliError::local("ASSISTANT_API_URL cannot be used as a base URL"))
    }

    fn authorized(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request.header(header::AUTHORIZATION, self.authorization.clone())
    }

    async fn decode<T: DeserializeOwned + Versioned>(
        &self,
        response: reqwest::Response,
    ) -> Result<T, CliError> {
        let (status, body) = read_response_body(response).await?;

        if status.is_success() {
            let value: T = serde_json::from_slice(&body)
                .map_err(|_| CliError::unexpected("assistant API returned an invalid response"))?;
            validate_version(value.api_version())?;
            return Ok(value);
        }

        Err(self.decode_error(status, &body))
    }

    fn decode_error(&self, status: StatusCode, body: &[u8]) -> CliError {
        let error: ErrorResponse = match serde_json::from_slice(body) {
            Ok(error) => error,
            Err(_) => {
                return CliError::unexpected(format!(
                    "assistant API returned HTTP {status} with an invalid error response"
                ));
            }
        };
        if let Err(error) = validate_version(&error.api_version) {
            return error;
        }
        let message = self.token.redact(&error.error.message);
        let code = self.token.redact(&error.error.code);
        let request_id = self.token.redact(&error.request_id);
        let message = format!("{message} ({code}; request {request_id})");
        match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => CliError::auth(message),
            StatusCode::CONFLICT => CliError::conflict(message),
            StatusCode::BAD_REQUEST
            | StatusCode::NOT_FOUND
            | StatusCode::PAYLOAD_TOO_LARGE
            | StatusCode::UNSUPPORTED_MEDIA_TYPE
            | StatusCode::UNPROCESSABLE_ENTITY => CliError::local(message),
            StatusCode::REQUEST_TIMEOUT
            | StatusCode::TOO_MANY_REQUESTS
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT => CliError::unavailable(message),
            _ if error.error.class == "dependency" => CliError::unavailable(message),
            _ => CliError::unexpected(message),
        }
    }
}

async fn read_response_body(
    mut response: reqwest::Response,
) -> Result<(StatusCode, Vec<u8>), CliError> {
    let status = response.status();
    if response.content_length().is_some_and(|length| {
        length > u64::try_from(MAX_API_RESPONSE_BYTES).expect("response limit fits u64")
    }) {
        return Err(CliError::unexpected(
            "assistant API response exceeds the 15 MiB limit",
        ));
    }
    let mut body = Vec::with_capacity(
        response
            .content_length()
            .and_then(|length| usize::try_from(length).ok())
            .unwrap_or_default(),
    );
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| CliError::unavailable("assistant API response was interrupted"))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_API_RESPONSE_BYTES {
            return Err(CliError::unexpected(
                "assistant API response exceeds the 15 MiB limit",
            ));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, body))
}

impl fmt::Debug for ApiClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let base_url = self.token.redact(self.base_url.as_str());
        formatter
            .debug_struct("ApiClient")
            .field("base_url", &base_url)
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

trait Versioned {
    fn api_version(&self) -> &str;
}

impl Versioned for ExecuteResponse {
    fn api_version(&self) -> &str {
        &self.api_version
    }
}

impl Versioned for CommandsResponse {
    fn api_version(&self) -> &str {
        &self.api_version
    }
}

impl Versioned for MeResponse {
    fn api_version(&self) -> &str {
        &self.api_version
    }
}

impl Versioned for UserDataRestoreResponse {
    fn api_version(&self) -> &str {
        &self.api_version
    }
}

pub fn read_user_data_archive(path: &Path) -> Result<Vec<u8>, CliError> {
    let metadata = std::fs::metadata(path).map_err(|_| {
        CliError::local(format!(
            "failed to read user data archive {}",
            path.display()
        ))
    })?;
    if metadata.len() > u64::try_from(MAX_USER_DATA_BYTES).expect("archive limit fits u64") {
        return Err(CliError::local(
            "user data archive exceeds the 10 MiB limit",
        ));
    }
    let bytes = std::fs::read(path).map_err(|_| {
        CliError::local(format!(
            "failed to read user data archive {}",
            path.display()
        ))
    })?;
    if bytes.len() > MAX_USER_DATA_BYTES {
        return Err(CliError::local(
            "user data archive exceeds the 10 MiB limit",
        ));
    }
    Ok(bytes)
}

pub fn write_user_data_archive(bytes: &[u8], path: &Path, force: bool) -> Result<(), CliError> {
    if bytes.len() > MAX_USER_DATA_BYTES {
        return Err(CliError::unexpected(
            "user data archive exceeds the 10 MiB limit",
        ));
    }
    serde_json::from_slice::<serde_json::Value>(bytes)
        .map_err(|_| CliError::unexpected("assistant API returned an invalid archive"))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|_| {
        CliError::local(format!(
            "failed to create archive output {}",
            path.display()
        ))
    })?;
    temporary.write_all(bytes).map_err(|_| {
        CliError::local(format!("failed to write archive output {}", path.display()))
    })?;
    temporary.as_file().sync_all().map_err(|_| {
        CliError::local(format!("failed to write archive output {}", path.display()))
    })?;
    let persisted = if force {
        temporary.persist(path)
    } else {
        temporary.persist_noclobber(path)
    };
    persisted.map_err(|error| {
        if error.error.kind() == io::ErrorKind::AlreadyExists {
            CliError::local(format!(
                "refusing to overwrite existing archive {}; use --force",
                path.display()
            ))
        } else {
            CliError::local(format!(
                "failed to create archive output {}",
                path.display()
            ))
        }
    })?;
    Ok(())
}

fn validate_version(version: &str) -> Result<(), CliError> {
    if version == API_VERSION {
        Ok(())
    } else {
        Err(CliError::unexpected(format!(
            "assistant API version mismatch: expected {API_VERSION}"
        )))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitClass {
    Success = 0,
    Unexpected = 1,
    Local = 2,
    Auth = 3,
    Conflict = 4,
    Unavailable = 5,
}

impl ExitClass {
    pub const fn code(self) -> u8 {
        self as u8
    }
}

pub struct CliError {
    class: ExitClass,
    message: String,
}

impl CliError {
    pub fn unexpected(message: impl Into<String>) -> Self {
        Self::new(ExitClass::Unexpected, message)
    }

    fn local(message: impl Into<String>) -> Self {
        Self::new(ExitClass::Local, message)
    }

    fn auth(message: impl Into<String>) -> Self {
        Self::new(ExitClass::Auth, message)
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self::new(ExitClass::Conflict, message)
    }

    fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ExitClass::Unavailable, message)
    }

    fn new(class: ExitClass, message: impl Into<String>) -> Self {
        Self {
            class,
            message: message.into(),
        }
    }

    pub const fn class(&self) -> ExitClass {
        self.class
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl fmt::Debug for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CliError")
            .field("class", &self.class)
            .field("message", &self.message)
            .finish()
    }
}

impl std::error::Error for CliError {}

pub fn write_execute_response(
    response: &ExecuteResponse,
    output: Option<&Path>,
    force: bool,
    writer: &mut dyn Write,
) -> Result<(), CliError> {
    writeln!(writer, "{}", response.outcome)
        .map_err(|_| CliError::unexpected("failed to write command output"))?;
    for approval in &response.approvals {
        writeln!(writer, "Approval required: {}", approval.display)
            .and_then(|()| {
                writeln!(
                    writer,
                    "Approve: assistant-cli exec /approve {}",
                    approval.id
                )
            })
            .and_then(|()| {
                writeln!(
                    writer,
                    "Reject:  assistant-cli exec /reject {}",
                    approval.id
                )
            })
            .map_err(|_| CliError::unexpected("failed to write command output"))?;
    }
    if let Some(artifact) = &response.artifact {
        let path = write_artifact(artifact, output, force)?;
        writeln!(writer, "Artifact: {}", path.display())
            .map_err(|_| CliError::unexpected("failed to write command output"))?;
    }
    Ok(())
}

pub fn write_artifact(
    artifact: &crate::http::v1::Artifact,
    output: Option<&Path>,
    force: bool,
) -> Result<PathBuf, CliError> {
    let expected_encoded_len = artifact
        .size_bytes
        .checked_add(2)
        .map(|size| size / 3)
        .and_then(|groups| groups.checked_mul(4))
        .ok_or_else(|| CliError::unexpected("artifact size is invalid"))?;
    if artifact.data_base64.len() != expected_encoded_len {
        return Err(CliError::unexpected(
            "artifact data does not match its declared size",
        ));
    }
    let bytes = STANDARD
        .decode(&artifact.data_base64)
        .map_err(|_| CliError::unexpected("artifact data is not valid base64"))?;
    if bytes.len() != artifact.size_bytes {
        return Err(CliError::unexpected(
            "artifact data does not match its declared size",
        ));
    }

    let path = output.map_or_else(
        || PathBuf::from(sanitize_file_name(&artifact.file_name)),
        Path::to_path_buf,
    );
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|_| {
        CliError::local(format!(
            "failed to create artifact output {}",
            path.display()
        ))
    })?;
    temporary.write_all(&bytes).map_err(|_| {
        CliError::local(format!(
            "failed to write artifact output {}",
            path.display()
        ))
    })?;
    temporary.as_file().sync_all().map_err(|_| {
        CliError::local(format!(
            "failed to write artifact output {}",
            path.display()
        ))
    })?;
    let persisted = if force {
        temporary.persist(&path)
    } else {
        temporary.persist_noclobber(&path)
    };
    persisted.map_err(|error| {
        if error.error.kind() == io::ErrorKind::AlreadyExists {
            CliError::local(format!(
                "refusing to overwrite existing artifact {}; use --force",
                path.display()
            ))
        } else {
            CliError::local(format!(
                "failed to create artifact output {}",
                path.display()
            ))
        }
    })?;
    Ok(path)
}

fn sanitize_file_name(value: &str) -> String {
    let base_name = value
        .split(['/', '\\'])
        .rfind(|part| !part.is_empty())
        .unwrap_or("artifact.bin");
    let mut sanitized: String = base_name
        .chars()
        .map(|character| {
            if character.is_control() || r#"<>:"/\|?*"#.contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    sanitized = sanitized.trim_matches([' ', '.']).to_owned();
    if sanitized.is_empty() {
        return "artifact.bin".to_owned();
    }

    let stem = sanitized.split('.').next().unwrap_or_default();
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || upper
            .strip_prefix("COM")
            .or_else(|| upper.strip_prefix("LPT"))
            .is_some_and(|number| {
                matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
            });
    if reserved {
        sanitized.insert(0, '_');
    }
    sanitized
}

pub fn write_commands(response: &CommandsResponse, writer: &mut dyn Write) -> Result<(), CliError> {
    for command in &response.commands {
        writeln!(
            writer,
            "{}\t{}\t{}",
            command.usage, command.name, command.argument_policy
        )
        .map_err(|_| CliError::unexpected("failed to write command output"))?;
    }
    Ok(())
}

pub fn write_me(response: &MeResponse, writer: &mut dyn Write) -> Result<(), CliError> {
    writeln!(writer, "id: {}", response.identity.id)
        .and_then(|()| writeln!(writer, "role: {}", response.identity.role))
        .and_then(|()| writeln!(writer, "timezone: {}", response.identity.timezone))
        .map_err(|_| CliError::unexpected("failed to write command output"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::test_folders::tempdir;
    use clap::Parser;
    use serde_json::json;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, header, method, path},
    };

    use super::*;
    use crate::http::v1::Artifact;

    fn client(server: &MockServer, token: &str) -> ApiClient {
        ApiClient::new(CliConfig::new(&server.uri(), token.to_owned()).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn constructs_execute_url_and_sends_auth_and_idempotency_headers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/execute"))
            .and(header("authorization", "Bearer test-token"))
            .and(header("idempotency-key", "retry-key"))
            .and(body_json(json!({
                "input": "/model",
                "delivery_transport": "telegram"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "api_version": "v1",
                "request_id": "request-1",
                "outcome": "models",
                "approvals": []
            })))
            .mount(&server)
            .await;

        let response = client(&server, "test-token")
            .execute("/model".to_owned(), "telegram".to_owned(), "retry-key")
            .await
            .unwrap();
        assert_eq!(response.outcome, "models");
    }

    #[tokio::test]
    async fn calls_user_data_and_account_lifecycle_endpoints() {
        let server = MockServer::start().await;
        let archive = json!({"schema": "assistant-maxxing.user-data.v8"});
        Mock::given(method("GET"))
            .and(path("/api/v1/user-data"))
            .and(header("authorization", "Bearer test-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(&archive))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/api/v1/user-data"))
            .and(header("idempotency-key", "restore-1"))
            .and(body_json(&archive))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "api_version": "v1",
                "request_id": "request-1",
                "counts": [
                    {"section": "conversations", "count": 1},
                    {"section": "memories", "count": 0},
                    {"section": "todos", "count": 4},
                    {"section": "calendar_sources", "count": 2}
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/api/v1/account"))
            .and(body_json(json!({"confirmation": "DELETE MY ACCOUNT"})))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        let client = client(&server, "test-token");

        let exported = client.export_user_data().await.unwrap();
        let restored = client
            .restore_user_data(exported, "restore-1")
            .await
            .unwrap();
        assert_eq!(
            restored.describe(),
            "Restored 1 conversation, 4 todos and 2 calendar sources."
        );
        client.delete_account().await.unwrap();
    }

    #[tokio::test]
    async fn preserves_a_configured_base_path() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/assistant/api/v1/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "api_version": "v1",
                "request_id": "request-1",
                "identity": {"id": "user-1", "role": "member", "timezone": "UTC"}
            })))
            .mount(&server)
            .await;
        let config = CliConfig::new(
            &format!("{}/assistant", server.uri()),
            "test-token".to_owned(),
        )
        .unwrap();

        let response = ApiClient::new(config).unwrap().me().await.unwrap();
        assert_eq!(response.identity.id, "user-1");
    }

    #[tokio::test]
    async fn maps_documented_http_error_classes() {
        for (status, expected) in [
            (401, ExitClass::Auth),
            (403, ExitClass::Auth),
            (404, ExitClass::Local),
            (409, ExitClass::Conflict),
            (503, ExitClass::Unavailable),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/me"))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                    "api_version": "v1",
                    "request_id": "request-1",
                    "error": {"code": "failure", "class": "test", "message": "failed"}
                })))
                .mount(&server)
                .await;

            let error = client(&server, "test-token").me().await.unwrap_err();
            assert_eq!(error.class(), expected);
        }
    }

    #[tokio::test]
    async fn rejects_unknown_versions_and_malformed_successes() {
        for body in [
            json!({
                "api_version": "v2",
                "request_id": "request-1",
                "identity": {"id": "user-1", "role": "member", "timezone": "UTC"}
            }),
            json!({"api_version": "v1"}),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
            let error = client(&server, "test-token").me().await.unwrap_err();
            assert_eq!(error.class(), ExitClass::Unexpected);
        }
    }

    #[tokio::test]
    async fn rejects_oversized_success_and_error_responses() {
        for status in [200, 500] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/me"))
                .respond_with(ResponseTemplate::new(status).set_body_bytes(vec![
                    b'x';
                    MAX_API_RESPONSE_BYTES
                        + 1
                ]))
                .mount(&server)
                .await;

            let error = client(&server, "test-token").me().await.unwrap_err();
            assert_eq!(error.class(), ExitClass::Unexpected);
            assert!(error.to_string().contains("15 MiB"));
        }
    }

    #[tokio::test]
    async fn redacts_token_from_debug_and_server_errors() {
        let server = MockServer::start().await;
        let token = "super-secret-token";
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401).set_body_json(json!({
                "api_version": "v1",
                "request_id": token,
                "error": {"code": token, "class": "authentication", "message": token}
            })))
            .mount(&server)
            .await;
        let client = client(&server, token);
        assert!(!format!("{client:?}").contains(token));

        let error = client.me().await.unwrap_err();
        assert!(!error.to_string().contains(token));
        assert!(!format!("{error:?}").contains(token));
    }

    #[tokio::test]
    async fn redacts_token_echoes_from_successful_response_fields() {
        let server = MockServer::start().await;
        let token = "super-secret-token";
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "api_version": "v1",
                "request_id": token,
                "identity": {"id": token, "role": "member", "timezone": "UTC"}
            })))
            .mount(&server)
            .await;

        let response = client(&server, token).me().await.unwrap();
        assert!(!format!("{response:?}").contains(token));
        let mut output = Vec::new();
        write_me(&response, &mut output).unwrap();
        assert!(!String::from_utf8(output).unwrap().contains(token));
    }

    #[test]
    fn sanitizes_artifact_paths_and_refuses_overwrites() {
        let directory = tempdir().unwrap();
        let output = directory.path().join("safe.txt");
        let artifact = Artifact {
            file_name: "../../unsafe.txt".to_owned(),
            media_type: "text/plain".to_owned(),
            size_bytes: 4,
            data_base64: "c2FmZQ==".to_owned(),
        };

        let path = write_artifact(&artifact, Some(&output), false).unwrap();
        assert_eq!(path, output);
        assert_eq!(fs::read(&path).unwrap(), b"safe");
        let error = write_artifact(&artifact, Some(&path), false).unwrap_err();
        assert_eq!(error.class(), ExitClass::Local);

        let replacement = Artifact {
            data_base64: "bmV3IQ==".to_owned(),
            ..artifact
        };
        write_artifact(&replacement, Some(&path), true).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"new!");
        assert_eq!(sanitize_file_name("..\\..\\unsafe.txt"), "unsafe.txt");
        assert_eq!(sanitize_file_name("../.."), "artifact.bin");
    }

    #[cfg(unix)]
    #[test]
    fn forced_artifact_write_replaces_a_symlink_without_following_it() {
        use std::os::unix::fs::symlink;

        let directory = tempdir().unwrap();
        let target = directory.path().join("target.txt");
        let output = directory.path().join("artifact.txt");
        fs::write(&target, b"original").unwrap();
        symlink(&target, &output).unwrap();
        let artifact = Artifact {
            file_name: "artifact.txt".to_owned(),
            media_type: "text/plain".to_owned(),
            size_bytes: 4,
            data_base64: "bmV3IQ==".to_owned(),
        };

        write_artifact(&artifact, Some(&output), true).unwrap();

        assert_eq!(fs::read(&output).unwrap(), b"new!");
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(
            !fs::symlink_metadata(&output)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn rejects_artifact_size_and_base64_mismatches() {
        let directory = tempdir().unwrap();
        let output = directory.path().join("artifact.bin");
        for artifact in [
            Artifact {
                file_name: "artifact.bin".to_owned(),
                media_type: "application/octet-stream".to_owned(),
                size_bytes: 3,
                data_base64: "!!!!".to_owned(),
            },
            Artifact {
                file_name: "artifact.bin".to_owned(),
                media_type: "application/octet-stream".to_owned(),
                size_bytes: 2,
                data_base64: "YWJj".to_owned(),
            },
        ] {
            let error = write_artifact(&artifact, Some(&output), false).unwrap_err();
            assert_eq!(error.class(), ExitClass::Unexpected);
            assert!(!output.exists());
        }
    }

    #[test]
    fn prints_outcome_approvals_and_follow_up_examples() {
        let response = ExecuteResponse {
            api_version: "v1".to_owned(),
            request_id: "request-1".to_owned(),
            outcome: "Waiting for approval.".to_owned(),
            approvals: vec![crate::http::v1::Approval {
                id: "approval-1".to_owned(),
                display: "change a setting".to_owned(),
            }],
            artifact: None,
        };
        let mut output = Vec::new();

        write_execute_response(&response, None, false, &mut output).unwrap();

        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("Waiting for approval."));
        assert!(output.contains("Approval required: change a setting"));
        assert!(output.contains("assistant-cli exec /approve approval-1"));
        assert!(output.contains("assistant-cli exec /reject approval-1"));
    }

    #[test]
    fn parser_accepts_exec_and_chat_commands_without_a_token_argument() {
        let cli = Cli::try_parse_from([
            "assistant-cli",
            "exec",
            "--idempotency-key",
            "retry-1",
            "/approve",
            "approval-1",
        ])
        .unwrap();
        let CliCommand::Exec(args) = cli.command else {
            panic!("expected exec command");
        };
        assert_eq!(args.input, ["/approve", "approval-1"]);

        assert!(Cli::try_parse_from(["assistant-cli", "chat"]).is_ok());
        assert!(Cli::try_parse_from(["assistant-cli", "data-export", "archive.json"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "assistant-cli",
                "data-restore",
                "archive.json",
                "--idempotency-key",
                "restore-1"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "assistant-cli",
                "account-delete",
                "--confirm-delete-my-account"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["assistant-cli", "account-delete"]).is_err());
        assert!(Cli::try_parse_from(["assistant-cli", "--token", "secret", "me"]).is_err());
    }

    #[test]
    fn user_data_archive_writes_atomically_and_refuses_overwrite() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("archive.json");
        let archive = br#"{"schema":"assistant-maxxing.user-data.v8"}"#;

        write_user_data_archive(archive, &path, false).unwrap();
        assert_eq!(read_user_data_archive(&path).unwrap(), archive);
        assert!(write_user_data_archive(archive, &path, false).is_err());
        write_user_data_archive(br#"{"schema":"replacement"}"#, &path, true).unwrap();
        assert_eq!(
            read_user_data_archive(&path).unwrap(),
            br#"{"schema":"replacement"}"#
        );
    }
}
