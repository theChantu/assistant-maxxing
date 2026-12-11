pub(crate) mod archive;
pub(crate) mod commands;
pub(crate) mod presentation;
pub(crate) mod store;
pub(crate) mod tools;
pub(crate) mod worker;

use std::{fmt, str::FromStr};

use chrono::{DateTime, Utc};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use crate::project::ProjectId;

pub(crate) const MAX_CONTENT_BYTES: usize = 4096;
pub(crate) const MAX_QUERY_BYTES: usize = 512;
pub(crate) const MAX_LIST_LIMIT: u32 = 100;
pub(crate) const MAX_CONTEXT_MEMORIES: usize = 10;
pub(crate) const EXTRACTOR_VERSION: &str = "v1";

pub(crate) fn validate_content(content: &str) -> Result<String, MemoryError> {
    let content = content.trim();
    if content.is_empty() || content.len() > MAX_CONTENT_BYTES {
        return Err(MemoryError::InvalidContent);
    }
    if contains_obvious_secret(content) {
        return Err(MemoryError::ObviousSecret);
    }
    Ok(content.to_owned())
}

// Defense in depth only: deterministic signatures cannot classify every secret safely.
pub(super) fn contains_obvious_secret(content: &str) -> bool {
    let lowercase = content.to_ascii_lowercase();
    if [
        "-----begin private key-----",
        "-----begin encrypted private key-----",
        "-----begin rsa private key-----",
        "-----begin ec private key-----",
        "-----begin openssh private key-----",
        "-----begin pgp private key block-----",
    ]
    .iter()
    .any(|header| lowercase.contains(header))
    {
        return true;
    }
    if credential_assignment(&lowercase) || authorization_bearer(&lowercase) {
        return true;
    }
    content
        .split(|character: char| character.is_whitespace() || "'\"()[]{}<>,;".contains(character))
        .any(obvious_token)
}

fn credential_assignment(lowercase: &str) -> bool {
    [
        "password",
        "passwd",
        "api key",
        "api_key",
        "api-key",
        "apikey",
        "secret key",
        "secret_key",
        "access token",
        "access_token",
        "client secret",
        "client_secret",
    ]
    .iter()
    .any(|label| {
        lowercase.match_indices(label).any(|(index, _)| {
            let remainder = lowercase[index + label.len()..].trim_start();
            remainder
                .strip_prefix([':', '='])
                .map(str::trim_start)
                .and_then(|value| value.split_whitespace().next())
                .is_some_and(|value| value.trim_matches(['\'', '"']).len() >= 8)
        })
    })
}

fn authorization_bearer(lowercase: &str) -> bool {
    lowercase.match_indices("authorization").any(|(index, _)| {
        let remainder = lowercase[index + "authorization".len()..].trim_start();
        remainder
            .strip_prefix([':', '='])
            .map(str::trim_start)
            .and_then(|value| value.strip_prefix("bearer"))
            .map(str::trim_start)
            .and_then(|value| value.split_whitespace().next())
            .is_some_and(|value| value.len() >= 12)
    })
}

fn obvious_token(value: &str) -> bool {
    let value = value.trim_matches([':', '=']);
    (value.starts_with("sk-") && value.len() >= 20)
        || (value.starts_with("ghp_") && value.len() >= 20)
        || (value.starts_with("github_pat_") && value.len() >= 30)
        || (value.starts_with("xoxb-") && value.len() >= 20)
        || (value.starts_with("AKIA")
            && value.len() == 20
            && value
                .chars()
                .all(|character| character.is_ascii_alphanumeric()))
        || (value.starts_with("AIza") && value.len() >= 30)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct MemoryId(Uuid);

impl MemoryId {
    pub(crate) fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for MemoryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl fmt::Debug for MemoryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl Serialize for MemoryId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl FromStr for MemoryId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MemoryOrigin {
    Explicit,
    Inferred,
}

impl MemoryOrigin {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Explicit => "explicit",
            Self::Inferred => "inferred",
        }
    }
}

impl TryFrom<&str> for MemoryOrigin {
    type Error = MemoryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "explicit" => Ok(Self::Explicit),
            "inferred" => Ok(Self::Inferred),
            _ => Err(MemoryError::InvalidStoredValue("memory origin")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemoryCategory {
    Preference,
    Relationship,
    Goal,
    Fact,
    Other,
}

impl MemoryCategory {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Preference => "preference",
            Self::Relationship => "relationship",
            Self::Goal => "goal",
            Self::Fact => "fact",
            Self::Other => "other",
        }
    }
}

impl TryFrom<&str> for MemoryCategory {
    type Error = MemoryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "preference" => Ok(Self::Preference),
            "relationship" => Ok(Self::Relationship),
            "goal" => Ok(Self::Goal),
            "fact" => Ok(Self::Fact),
            "other" => Ok(Self::Other),
            _ => Err(MemoryError::InvalidStoredValue("memory category")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryFilter {
    All,
    Explicit,
    Inferred,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemoryLifecycle {
    Active,
    Superseded,
}

impl MemoryLifecycle {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
        }
    }
}

impl TryFrom<&str> for MemoryLifecycle {
    type Error = MemoryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "active" => Ok(Self::Active),
            "superseded" => Ok(Self::Superseded),
            _ => Err(MemoryError::InvalidStoredValue("memory lifecycle")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryState {
    Active,
    Superseded,
    Expired,
}

impl MemoryState {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Superseded => "superseded",
            Self::Expired => "expired",
        }
    }
}

impl MemoryFilter {
    pub(super) const fn as_origin(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Explicit => Some("explicit"),
            Self::Inferred => Some("inferred"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct MemorySource {
    pub(crate) conversation_id: String,
    pub(crate) message_id: String,
}

impl MemorySource {
    pub(crate) fn new(conversation_id: impl Into<String>, message_id: impl Into<String>) -> Self {
        Self {
            conversation_id: conversation_id.into(),
            message_id: message_id.into(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MemoryRecord {
    pub(crate) id: MemoryId,
    pub(crate) current_origin: MemoryOrigin,
    pub(crate) created_origin: MemoryOrigin,
    pub(crate) category: MemoryCategory,
    pub(crate) content: String,
    pub(crate) lifecycle: MemoryLifecycle,
    pub(crate) confidence_millis: Option<u16>,
    pub(crate) extractor_version: Option<String>,
    pub(crate) extractor_model_alias: Option<String>,
    pub(crate) source: Option<MemorySource>,
    pub(crate) superseded_by: Option<MemoryId>,
    pub(crate) expires_at: Option<DateTime<Utc>>,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) updated_at: DateTime<Utc>,
    /// The project this memory is limited to; `None` for a general memory.
    pub(crate) project: Option<MemoryProject>,
}

/// The project a memory is attached to and therefore limited to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemoryProject {
    pub(crate) id: ProjectId,
    pub(crate) name: String,
    /// Archived projects keep their memories, but those memories don't apply anywhere.
    pub(crate) active: bool,
}

impl MemoryRecord {
    pub(crate) fn state_at(&self, now: DateTime<Utc>) -> MemoryState {
        if self.lifecycle == MemoryLifecycle::Superseded {
            MemoryState::Superseded
        } else if self.expires_at.is_some_and(|expires_at| expires_at <= now) {
            MemoryState::Expired
        } else {
            MemoryState::Active
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ExportedMemory {
    pub(crate) id: MemoryId,
    pub(crate) current_origin: MemoryOrigin,
    pub(crate) created_origin: MemoryOrigin,
    pub(crate) category: MemoryCategory,
    pub(crate) content: String,
    pub(crate) lifecycle: MemoryLifecycle,
    pub(crate) confidence_millis: Option<u16>,
    pub(crate) extractor_version: Option<String>,
    pub(crate) extractor_model_alias: Option<String>,
    pub(crate) source: Option<MemorySource>,
    pub(crate) superseded_by: Option<MemoryId>,
    pub(crate) expires_at_unix: Option<i64>,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct MemoryExport {
    pub(crate) inference_enabled: bool,
    pub(crate) memories: Vec<ExportedMemory>,
}

/// Where a memory applies: in every conversation, or only in conversations attached to one
/// project. A memory is project-scoped exactly when it is attached to that project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MemoryScope {
    General,
    Project(ProjectId),
}

impl MemoryScope {
    pub(crate) const fn project(self) -> Option<ProjectId> {
        match self {
            Self::General => None,
            Self::Project(id) => Some(id),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Project(_) => "project",
        }
    }
}

/// Why a memory was given to the model for a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MemoryReason {
    /// Its words matched the owner's message, or (once the embedding model has loaded) its
    /// meaning did.
    Matched,
    /// It is a standing preference of the conversation's project.
    Project,
}

impl MemoryReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Project => "project",
        }
    }
}

impl TryFrom<&str> for MemoryReason {
    type Error = MemoryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "matched" => Ok(Self::Matched),
            "project" => Ok(Self::Project),
            _ => Err(MemoryError::InvalidStoredValue("memory reason")),
        }
    }
}

#[derive(Clone, PartialEq)]
pub(crate) struct ContextMemory {
    pub(crate) id: MemoryId,
    pub(crate) content: String,
    pub(crate) origin: MemoryOrigin,
    pub(crate) category: MemoryCategory,
    pub(crate) scope: MemoryScope,
    pub(crate) reason: MemoryReason,
}

impl fmt::Debug for ContextMemory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContextMemory")
            .field("id", &self.id)
            .field("content", &"[REDACTED]")
            .field("origin", &self.origin)
            .field("category", &self.category)
            .field("scope", &self.scope)
            .field("reason", &self.reason)
            .finish()
    }
}

/// The memories given to the model for one answer, and why each applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AnswerMemories {
    pub(crate) answered_at: DateTime<Utc>,
    pub(crate) memories: Vec<AppliedMemory>,
}

/// One memory as it was given to the model. Content is the snapshot the model saw.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AppliedMemory {
    pub(crate) id: MemoryId,
    pub(crate) content: String,
    pub(crate) reason: MemoryReason,
    /// The project the memory was limited to at the time, if it still exists.
    pub(crate) project: Option<MemoryProject>,
    /// Its state now: a later correction may have superseded it.
    pub(crate) state: MemoryState,
    pub(crate) created_at: DateTime<Utc>,
}

impl fmt::Debug for AppliedMemory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AppliedMemory")
            .field("id", &self.id)
            .field("content", &"[REDACTED]")
            .field("reason", &self.reason)
            .field("project", &self.project.as_ref().map(|project| project.id))
            .field("state", &self.state)
            .finish()
    }
}

/// Undoing a correction: the correction is deleted and the memories it replaced apply again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UndoneCorrection {
    pub(crate) restored: Vec<MemoryId>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CreateMemoryOutcome {
    Created(MemoryRecord),
    Existing(MemoryRecord),
    Reactivated(MemoryRecord),
    Promoted(MemoryRecord),
    PreviouslyHandled,
    IdempotencyConflict,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum EditMemoryOutcome {
    Updated(MemoryRecord),
    Promoted(MemoryRecord),
    NotFound,
    ContentConflict,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum SupersedeMemoryOutcome {
    Superseded {
        replaced_id: MemoryId,
        replacement: Box<MemoryRecord>,
    },
    AlreadySuperseded(MemoryId),
    NotFound,
    ContentConflict,
    PreviouslyHandled,
    IdempotencyConflict,
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtractionJobStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
impl ExtractionJobStatus {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl TryFrom<&str> for ExtractionJobStatus {
    type Error = MemoryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(MemoryError::InvalidStoredValue("extraction job status")),
        }
    }
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtractionFailureKind {
    Transient,
    Permanent,
    InvalidOutput,
    SecretDetected,
    Interrupted,
    InputTooLarge,
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
impl ExtractionFailureKind {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::Permanent => "permanent",
            Self::InvalidOutput => "invalid_output",
            Self::SecretDetected => "secret_detected",
            Self::Interrupted => "interrupted",
            Self::InputTooLarge => "input_too_large",
        }
    }
}

impl TryFrom<&str> for ExtractionFailureKind {
    type Error = MemoryError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "transient" => Ok(Self::Transient),
            "permanent" => Ok(Self::Permanent),
            "invalid_output" => Ok(Self::InvalidOutput),
            "secret_detected" => Ok(Self::SecretDetected),
            "interrupted" => Ok(Self::Interrupted),
            "input_too_large" => Ok(Self::InputTooLarge),
            _ => Err(MemoryError::InvalidStoredValue("extraction failure kind")),
        }
    }
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExtractionJob {
    pub(crate) id: String,
    pub(crate) source: MemorySource,
    pub(crate) extractor_version: String,
    pub(crate) status: ExtractionJobStatus,
    pub(crate) attempt_count: u32,
    pub(crate) created_at: DateTime<Utc>,
    pub(crate) claimed_at: Option<DateTime<Utc>>,
    pub(crate) next_retry_at: Option<DateTime<Utc>>,
    pub(crate) terminal_at: Option<DateTime<Utc>>,
    pub(crate) failure_kind: Option<ExtractionFailureKind>,
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ExtractionClaim {
    pub(crate) user_id: crate::identity::UserId,
    pub(crate) job_id: String,
    pub(crate) source: MemorySource,
    pub(crate) source_content: String,
    pub(crate) extractor_version: String,
    pub(crate) attempt: u32,
    pub(crate) claim_token: String,
}

impl fmt::Debug for ExtractionClaim {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExtractionClaim")
            .field("user_id", &self.user_id)
            .field("job_id", &self.job_id)
            .field("source", &self.source)
            .field("source_content", &"[REDACTED]")
            .field("extractor_version", &self.extractor_version)
            .field("attempt", &self.attempt)
            .field("claim_token", &"[REDACTED]")
            .finish()
    }
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct InferredCandidate {
    pub(crate) content: String,
    pub(crate) category: MemoryCategory,
    pub(crate) confidence_millis: u16,
}

impl fmt::Debug for InferredCandidate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InferredCandidate")
            .field("content", &"[REDACTED]")
            .field("category", &self.category)
            .field("confidence_millis", &self.confidence_millis)
            .finish()
    }
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
impl InferredCandidate {
    pub(crate) fn new(
        content: impl Into<String>,
        category: MemoryCategory,
        confidence_millis: u16,
    ) -> Self {
        Self {
            content: content.into(),
            category,
            confidence_millis,
        }
    }
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ExtractionFinishResult {
    pub(crate) memories: Vec<MemoryRecord>,
    pub(crate) created_count: usize,
    pub(crate) existing_count: usize,
    pub(crate) previously_handled_count: usize,
}

#[allow(
    dead_code,
    reason = "memory inference worker integration is staged separately"
)]
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum FinishExtractionOutcome {
    Completed(ExtractionFinishResult),
    Cancelled,
    Discarded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaimTransitionOutcome {
    Applied,
    Discarded,
}

#[allow(
    dead_code,
    reason = "some errors belong to separately staged memory integrations"
)]
#[derive(thiserror::Error)]
pub(crate) enum MemoryError {
    #[error("memory database operation failed")]
    Orm(#[from] sea_orm::DbErr),
    #[error("memory operation requires an active user")]
    Forbidden,
    #[error("memory was not found")]
    NotFound,
    #[error("memory content must contain between 1 and {MAX_CONTENT_BYTES} UTF-8 bytes")]
    InvalidContent,
    #[error("memory content appears to contain credential or private-key material")]
    ObviousSecret,
    #[error("memory query must contain between 1 and {MAX_QUERY_BYTES} UTF-8 bytes")]
    InvalidQuery,
    #[error("memory list limit must be between 1 and {MAX_LIST_LIMIT}")]
    InvalidListLimit,
    #[error("memory context limit must be between 1 and {MAX_CONTEXT_MEMORIES}")]
    InvalidContextLimit,
    #[error("memory confidence must be between 0 and 1000")]
    InvalidConfidence,
    #[error("memory extractor metadata is invalid")]
    InvalidExtractorMetadata,
    #[error("memory idempotency key is invalid")]
    InvalidIdempotencyKey,
    #[error("stored memory field is invalid: {0}")]
    InvalidStoredValue(&'static str),
    #[error("stored memory timestamp is invalid")]
    InvalidTimestamp,
    #[error("stored memory ID is invalid")]
    InvalidId(#[from] uuid::Error),
    #[error("memory export exceeds its bounded record or content limit")]
    ExportTooLarge,
    #[error("memory inference is disabled")]
    InferenceDisabled,
    #[error(
        "memory inference is unavailable because the extraction model is missing, disabled, or unsupported"
    )]
    InferenceUnavailable,
    #[error("memory inference model catalog operation failed")]
    Catalog(#[source] crate::model::catalog::CatalogError),
    #[error("memory extraction job could not transition from its current state")]
    JobTransitionConflict,
    #[error("invocation memory selection is invalid")]
    InvalidSelection,
    #[error("invocation memories were already pinned with a different selection")]
    InvocationMemoryConflict,
    #[error("memory extraction produced too many candidates")]
    TooManyCandidates,
    #[error("memory expiration must be in the future")]
    InvalidExpiration,
    #[error("memory project was not found or is archived")]
    ProjectNotFound,
    #[error("memory project already has its maximum number of memories")]
    ProjectMemoryLimit,
    #[error("the same memory already exists in another scope")]
    ScopeConflict(MemoryId),
}

impl fmt::Debug for MemoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Orm(_) => "Orm",
            Self::Forbidden => "Forbidden",
            Self::ProjectNotFound => "ProjectNotFound",
            Self::ProjectMemoryLimit => "ProjectMemoryLimit",
            Self::ScopeConflict(_) => "ScopeConflict",
            Self::NotFound => "NotFound",
            Self::InvalidContent => "InvalidContent",
            Self::ObviousSecret => "ObviousSecret",
            Self::InvalidQuery => "InvalidQuery",
            Self::InvalidListLimit => "InvalidListLimit",
            Self::InvalidContextLimit => "InvalidContextLimit",
            Self::InvalidConfidence => "InvalidConfidence",
            Self::InvalidExtractorMetadata => "InvalidExtractorMetadata",
            Self::InvalidIdempotencyKey => "InvalidIdempotencyKey",
            Self::InvalidStoredValue(_) => "InvalidStoredValue",
            Self::InvalidTimestamp => "InvalidTimestamp",
            Self::InvalidId(_) => "InvalidId",
            Self::ExportTooLarge => "ExportTooLarge",
            Self::InferenceDisabled => "InferenceDisabled",
            Self::InferenceUnavailable => "InferenceUnavailable",
            Self::Catalog(_) => "Catalog",
            Self::JobTransitionConflict => "JobTransitionConflict",
            Self::InvalidSelection => "InvalidSelection",
            Self::InvocationMemoryConflict => "InvocationMemoryConflict",
            Self::TooManyCandidates => "TooManyCandidates",
            Self::InvalidExpiration => "InvalidExpiration",
        };
        formatter.debug_tuple("MemoryError").field(&kind).finish()
    }
}
