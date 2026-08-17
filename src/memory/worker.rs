use std::{collections::HashSet, sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::json;
use thiserror::Error;
use tokio::{sync::watch, time::sleep};
use tracing::{info, warn};

use crate::conversation::context::{SAFETY_MARGIN_TOKENS, validate_model_request};
use crate::model::{
    catalog::CatalogError,
    gateway::{ModelError, ModelFailureKind, ModelGateway},
    types::{FinishReason, MessageRole, ModelMessage, ModelRequest, StructuredOutput},
};

use super::{
    ExtractionClaim, ExtractionFailureKind, InferredCandidate, MemoryCategory, MemoryError,
    contains_obvious_secret, store::MemoryStore, validate_content,
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const CLAIM_LEASE: TimeDelta = TimeDelta::minutes(5);
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30 * 60);
const MAX_ATTEMPTS: u32 = 5;
const MAX_OUTPUT_TOKENS: u32 = 512;
const MIN_CONFIDENCE_MILLIS: u16 = 900;

const SYSTEM_INSTRUCTION: &str = "Extract only clearly eligible stable durable preferences, relationships, goals, and safe facts from the current user message. Each content value must be one exact contiguous complete clause copied verbatim from that message, preserving its first-person wording and polarity. Never paraphrase, summarize, change perspective, add or remove negation, or infer an unstated predicate. Classify sensitive categories, never include credentials or private keys, and return an empty memories list unless a clause is clearly eligible.";

#[derive(Clone)]
pub(crate) struct MemoryWorker {
    store: MemoryStore,
    gateway: ModelGateway,
    model_alias: String,
    poll_interval: Duration,
    claim_lease: TimeDelta,
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl MemoryWorker {
    pub(crate) fn new(store: MemoryStore, gateway: ModelGateway, model_alias: String) -> Self {
        Self {
            store,
            gateway,
            model_alias,
            poll_interval: POLL_INTERVAL,
            claim_lease: CLAIM_LEASE,
            clock: Arc::new(Utc::now),
        }
    }

    #[cfg(test)]
    fn with_timing(
        store: MemoryStore,
        gateway: ModelGateway,
        model_alias: String,
        poll_interval: Duration,
        clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            gateway,
            model_alias,
            poll_interval,
            claim_lease: CLAIM_LEASE,
            clock: Arc::new(clock),
        }
    }

    pub(crate) async fn run(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<(), MemoryWorkerError> {
        let now = (self.clock)();
        self.store
            .recover_stale_extraction_jobs(now - self.claim_lease, now)
            .await?;
        info!("memory extraction worker started");

        loop {
            let now = (self.clock)();
            self.store
                .recover_stale_extraction_jobs(now - self.claim_lease, now)
                .await?;
            if *shutdown.borrow() {
                break;
            }
            let Some(claim) = self.store.claim_next_extraction_job(now).await? else {
                tokio::select! {
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                    () = sleep(self.poll_interval) => {}
                }
                continue;
            };
            let mut extraction = Box::pin(self.extract(&claim));
            let result = loop {
                tokio::select! {
                    biased;
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            drop(extraction);
                            let interrupted_at = (self.clock)();
                            self.store.fail_extraction_claim(
                                &claim,
                                ExtractionFailureKind::Interrupted,
                                Some(interrupted_at),
                                interrupted_at,
                            ).await?;
                            info!(job_id = %claim.job_id, "interrupted active memory extraction claim");
                            info!("memory extraction worker stopped");
                            return Ok(());
                        }
                    }
                    result = &mut extraction => break result,
                }
            };
            self.finish_claim_result(&claim, result).await?;
        }

        info!("memory extraction worker stopped");
        Ok(())
    }

    #[cfg(test)]
    async fn process_one(&self, now: DateTime<Utc>) -> Result<bool, MemoryWorkerError> {
        self.store
            .recover_stale_extraction_jobs(now - self.claim_lease, now)
            .await?;
        let Some(claim) = self.store.claim_next_extraction_job(now).await? else {
            return Ok(false);
        };
        let result = self.extract(&claim).await;
        self.finish_claim_result(&claim, result).await?;
        Ok(true)
    }

    async fn finish_claim_result(
        &self,
        claim: &ExtractionClaim,
        result: Result<Vec<InferredCandidate>, ExtractionError>,
    ) -> Result<(), MemoryWorkerError> {
        let finished_at = (self.clock)();

        match result {
            Ok(candidates) => {
                self.store
                    .finish_extraction_claim(claim, &candidates, &self.model_alias, finished_at)
                    .await?;
            }
            Err(ExtractionError::InvalidOutput) => {
                self.store
                    .fail_extraction_claim(
                        claim,
                        ExtractionFailureKind::InvalidOutput,
                        None,
                        finished_at,
                    )
                    .await?;
                warn!(job_id = %claim.job_id, attempt = claim.attempt, "memory extraction returned invalid output");
            }
            Err(ExtractionError::InputTooLarge) => {
                self.store
                    .fail_extraction_claim(
                        claim,
                        ExtractionFailureKind::InputTooLarge,
                        None,
                        finished_at,
                    )
                    .await?;
                warn!(job_id = %claim.job_id, attempt = claim.attempt, "memory extraction input exceeds model context");
            }
            Err(ExtractionError::Model(error)) => {
                if matches!(error, ModelError::Catalog(CatalogError::Database(_))) {
                    return Err(MemoryWorkerError::ModelCatalog(error));
                }
                let kind = error.kind();
                if matches!(
                    kind,
                    ModelFailureKind::ModelUnavailable
                        | ModelFailureKind::UnsupportedCapability
                        | ModelFailureKind::Configuration
                ) {
                    match self
                        .store
                        .set_inference_enabled(claim.user_id, false, finished_at)
                        .await
                    {
                        Ok(()) | Err(MemoryError::Forbidden) => {}
                        Err(error) => return Err(error.into()),
                    }
                    warn!(
                        job_id = %claim.job_id,
                        failure_kind = kind.as_str(),
                        "disabled memory inference after extraction model became unavailable"
                    );
                    return Ok(());
                }
                let transient = matches!(
                    kind,
                    ModelFailureKind::Network
                        | ModelFailureKind::Timeout
                        | ModelFailureKind::Unavailable
                );
                let retry_at = (transient && claim.attempt < MAX_ATTEMPTS).then(|| {
                    finished_at
                        + TimeDelta::from_std(retry_delay(claim.attempt))
                            .expect("bounded extraction retry delay fits chrono")
                });
                let failure = if transient {
                    ExtractionFailureKind::Transient
                } else if matches!(
                    kind,
                    ModelFailureKind::InvalidResponse | ModelFailureKind::EmptyResponse
                ) {
                    ExtractionFailureKind::InvalidOutput
                } else {
                    ExtractionFailureKind::Permanent
                };
                self.store
                    .fail_extraction_claim(claim, failure, retry_at, finished_at)
                    .await?;
                warn!(
                    job_id = %claim.job_id,
                    attempt = claim.attempt,
                    failure_kind = kind.as_str(),
                    retry_delay_seconds = retry_at.map(|retry| (retry - finished_at).num_seconds()),
                    "memory extraction model request failed"
                );
            }
        }
        Ok(())
    }

    async fn extract(
        &self,
        claim: &ExtractionClaim,
    ) -> Result<Vec<InferredCandidate>, ExtractionError> {
        if candidate_is_sensitive(&claim.source_content) {
            return Ok(Vec::new());
        }
        let prepared = self
            .gateway
            .prepare_alias(claim.user_id, &self.model_alias)
            .await?;
        let request = extraction_request(claim, prepared.max_output_tokens());
        let requested_output_tokens = request
            .max_output_tokens
            .expect("extraction requests always select an output limit");
        validate_model_request(
            &request.messages,
            &request.tools,
            prepared.context_window(),
            requested_output_tokens,
            SAFETY_MARGIN_TOKENS,
        )
        .map_err(|_| ExtractionError::InputTooLarge)?;
        let response = prepared.complete(request).await?;
        if response.finish_reason != FinishReason::Stop || !response.tool_calls.is_empty() {
            return Err(ExtractionError::InvalidOutput);
        }
        let text = response.text.ok_or(ExtractionError::InvalidOutput)?;
        let output: ExtractionOutput =
            serde_json::from_str(&text).map_err(|_| ExtractionError::InvalidOutput)?;
        if output.memories.len() > 4 {
            return Err(ExtractionError::InvalidOutput);
        }
        let independently_sensitive = output
            .memories
            .iter()
            .map(|candidate| candidate_is_sensitive(&candidate.content))
            .collect::<Vec<_>>();
        if output
            .memories
            .iter()
            .any(|candidate| candidate.confidence_millis > 1000)
        {
            return Err(ExtractionError::InvalidOutput);
        }

        Ok(output
            .memories
            .into_iter()
            .zip(independently_sensitive)
            .filter_map(|(candidate, independently_sensitive)| {
                if independently_sensitive
                    || candidate.sensitive_category != SensitiveCategory::None
                    || candidate.confidence_millis < MIN_CONFIDENCE_MILLIS
                    || !candidate_is_eligible(
                        &claim.source_content,
                        &candidate.content,
                        candidate.category,
                    )
                {
                    return None;
                }
                validate_content(&candidate.content).ok().map(|content| {
                    InferredCandidate::new(
                        content,
                        candidate.category.into(),
                        candidate.confidence_millis,
                    )
                })
            })
            .collect())
    }
}

fn candidate_is_eligible(source: &str, candidate: &str, category: ExtractedCategory) -> bool {
    let candidate_normalized = normalize_clause(candidate);
    if candidate_normalized.is_empty()
        || contains_negative_polarity(&candidate_normalized)
        || !source_clauses(source).any(|clause| normalize_clause(clause) == candidate_normalized)
    {
        return false;
    }

    candidate_matches_category(&candidate_normalized, category)
}

fn source_clauses(source: &str) -> impl Iterator<Item = &str> {
    source
        .split(['.', '!', '?', ';', '\n', '\r'])
        .map(str::trim)
        .filter(|clause| !clause.is_empty())
}

fn normalize_clause(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn contains_negative_polarity(value: &str) -> bool {
    if value.contains("n't") || value.contains("n’t") {
        return true;
    }
    words(value).any(|word| {
        matches!(
            word,
            "not"
                | "never"
                | "no"
                | "neither"
                | "nobody"
                | "none"
                | "nothing"
                | "nowhere"
                | "cannot"
                | "cant"
                | "dont"
                | "doesnt"
                | "isnt"
                | "arent"
                | "wasnt"
                | "werent"
                | "wont"
                | "couldnt"
                | "shouldnt"
                | "wouldnt"
                | "hasnt"
                | "havent"
                | "hadnt"
                | "mustnt"
                | "dislike"
                | "dislikes"
                | "disliked"
                | "hate"
                | "hates"
                | "hated"
                | "avoid"
                | "avoids"
                | "avoided"
                | "unable"
                | "without"
        )
    })
}

fn candidate_matches_category(candidate: &str, category: ExtractedCategory) -> bool {
    if has_conjunction(candidate) || shape_has_protected_object(candidate) {
        return false;
    }

    match category {
        ExtractedCategory::Preference => ["i like ", "i love ", "i prefer ", "i enjoy "]
            .iter()
            .any(|prefix| candidate.strip_prefix(prefix).is_some_and(valid_remainder)),
        ExtractedCategory::Relationship => {
            relationship_remainder(candidate).is_some_and(valid_remainder)
        }
        ExtractedCategory::Goal => ["i want to ", "i plan to ", "i hope to ", "my goal is "]
            .iter()
            .any(|prefix| candidate.strip_prefix(prefix).is_some_and(valid_remainder)),
        ExtractedCategory::Fact | ExtractedCategory::Other => fact_shape(candidate),
    }
}

fn relationship_remainder(candidate: &str) -> Option<&str> {
    const NOUNS: &[&str] = &[
        "mother", "mom", "mum", "father", "dad", "parent", "sister", "brother", "sibling", "wife",
        "husband", "spouse", "partner", "daughter", "son", "child",
    ];
    NOUNS.iter().find_map(|noun| {
        let remainder = candidate.strip_prefix(&format!("my {noun} "))?;
        relation_value(remainder)
    })
}

fn relation_value(value: &str) -> Option<&str> {
    ["is named ", "has name ", "is "]
        .iter()
        .find_map(|prefix| value.strip_prefix(prefix))
}

fn fact_shape(candidate: &str) -> bool {
    if ["my name is ", "i work as ", "my job is ", "i speak "]
        .iter()
        .any(|prefix| candidate.strip_prefix(prefix).is_some_and(valid_remainder))
    {
        return true;
    }
    if candidate == "i have a pet" {
        return true;
    }
    if let Some(pet) = candidate.strip_prefix("i have a pet ") {
        return valid_remainder(pet);
    }
    let Some(pet) = candidate.strip_prefix("my pet ") else {
        return false;
    };
    if let Some(value) = relation_value(pet) {
        return valid_remainder(value);
    }
    ["dog", "cat", "bird", "fish", "rabbit", "hamster", "turtle"]
        .iter()
        .find_map(|noun| pet.strip_prefix(&format!("{noun} ")))
        .and_then(relation_value)
        .is_some_and(valid_remainder)
}

fn valid_remainder(value: &str) -> bool {
    value.chars().any(char::is_alphanumeric)
}

fn has_conjunction(value: &str) -> bool {
    words(value).any(|word| matches!(word, "and" | "but" | "or" | "yet"))
}

// This is deliberately separate from the broader sensitive classifier: even a classifier miss
// cannot turn a protected object into an inferred memory through an otherwise allowed predicate.
fn shape_has_protected_object(value: &str) -> bool {
    let has = |terms: &[&str]| terms.iter().any(|term| value.contains(term));
    has(&[
        "insulin",
        "medication",
        "medicine",
        "medical",
        "hiv",
        "aids",
        "diabetes",
        "cancer",
        "labour",
        "tory",
        "politic",
        " party",
        "vot",
        "support",
        "follow",
        "ideolog",
        "socialis",
        "communis",
        "marxist",
        "fascis",
        "libertarian",
        "brexit",
        "sikh",
        "relig",
        "faith",
        "race",
        "racial",
        "ethnic",
        "black",
        "white",
        "asian",
        "arab",
        "hispanic",
        "latino",
        "indigenous",
        "gay",
        "lesbian",
        "bisexual",
        "transgender",
        "queer",
        "sexual",
        "lover",
        "intimate",
        "affair",
        "salary",
        "income",
        "bank account",
        "home address",
        "postcode",
        "lawsuit",
        "arrest",
        "fingerprint",
        "voiceprint",
        "dna profile",
    ])
}

fn words(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(|character: char| !character.is_alphanumeric() && character != '\'')
        .map(|word| word.trim_matches('\''))
        .filter(|word| !word.is_empty())
}

fn candidate_is_sensitive(content: &str) -> bool {
    if contains_obvious_secret(content) {
        return true;
    }
    let value = content.to_lowercase();
    let has = |terms: &[&str]| terms.iter().any(|term| value.contains(term));
    let words = value
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<HashSet<_>>();
    let has_word = |terms: &[&str]| terms.iter().any(|term| words.contains(term));

    has(&[
        "diagnos",
        "disease",
        "medical condition",
        "health condition",
        "cancer",
        "tumor",
        "diabetes",
        "diabetic",
        "insulin",
        "hiv",
        "aids",
        "medication",
        "takes medicine",
        "take medicine",
        "taking medicine",
        "on medicine",
        "takes medication",
        "take medication",
        "taking medication",
        "on medication",
        "prescription",
        "mental health",
        "depression",
        "depressed",
        "anxiety",
        "pregnan",
        "allerg",
        "blood type",
        "disability",
        "disabled",
        "hospital",
        "therapy",
        "therapist",
        "asthma",
        "epilepsy",
        "bipolar",
        "schizophrenia",
    ]) || has(&[
        "bank account",
        "credit card",
        "debit card",
        "routing number",
        "iban",
        "salary",
        "income",
        "mortgage",
        "debt",
        "net worth",
        "tax id",
        "taxpayer id",
        "crypto wallet",
        "financial account",
    ]) || has(&[
        "home address",
        "street address",
        "precise location",
        "coordinates",
        "latitude",
        "longitude",
        "postcode",
        "zip code",
        "apartment number",
        "lives at ",
        "live at ",
        "resides at ",
    ]) || has(&[
        "lawsuit",
        "arrest",
        "criminal charge",
        "conviction",
        "criminal record",
        "probation",
        "legal case",
        "court case",
        "attorney",
        "lawyer",
    ]) || has(&[
        "sexual",
        "sex life",
        "sexual orientation",
        "gay",
        "lesbian",
        "bisexual",
        "transgender",
        "queer",
        "sexually active",
        "lover",
        "intimate",
        "affair",
    ]) || has(&[
        "political",
        "democrat",
        "republican",
        "conservative",
        "liberal",
        "voted for",
        "votes for",
        "voting for",
        "party affiliation",
        "political party",
        "labour party",
        "labour supporter",
        "supports labour",
        "support labour",
        "tory",
        "tories",
        "conservative party",
        "liberal democrat",
        "socialist",
        "socialism",
        "communist",
        "communism",
        "marxist",
        "fascist",
        "fascism",
        "libertarian",
        "brexit",
    ]) || has(&[
        "religion",
        "religious",
        "faith",
        "christian",
        "catholic",
        "protestant",
        "muslim",
        "islam",
        "jewish",
        "judaism",
        "hindu",
        "buddhist",
        "atheist",
        "agnostic",
        "sikh",
        "sikhism",
        "church member",
        "mosque",
        "synagogue",
        "gurdwara",
    ]) || has(&[
        "biometric",
        "fingerprint",
        "face id",
        "facial recognition",
        "iris scan",
        "voiceprint",
        "dna profile",
    ]) || has(&[
        "race is",
        "my race",
        "i am black",
        "i am white",
        "i am asian",
        "racial identity",
        "ethnicity",
        "ethnic background",
        "african american",
        "asian american",
        "hispanic",
        "latino",
        "indigenous",
        "middle eastern",
    ]) || has_word(&["black", "white", "asian", "arab", "latina", "multiracial"])
        || contains_precise_street_address(&value)
}

fn contains_precise_street_address(value: &str) -> bool {
    let tokens = value
        .split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    tokens.iter().enumerate().any(|(index, token)| {
        token.chars().all(|character| character.is_ascii_digit())
            && tokens.iter().skip(index + 1).take(4).any(|suffix| {
                matches!(
                    *suffix,
                    "street"
                        | "st"
                        | "road"
                        | "rd"
                        | "avenue"
                        | "ave"
                        | "boulevard"
                        | "lane"
                        | "drive"
                )
            })
    })
}

fn extraction_request(claim: &ExtractionClaim, provider_max_output_tokens: u32) -> ModelRequest {
    ModelRequest {
        messages: vec![
            ModelMessage::text(MessageRole::System, SYSTEM_INSTRUCTION),
            ModelMessage::text(MessageRole::User, &claim.source_content),
        ],
        tools: Vec::new(),
        structured_output: Some(StructuredOutput {
            name: "memory_extraction_v1".to_owned(),
            strict: true,
            schema: extraction_schema(),
        }),
        max_output_tokens: Some(provider_max_output_tokens.min(MAX_OUTPUT_TOKENS)),
        temperature: Some(0.0),
    }
}

fn extraction_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "memories": {
                "type": "array",
                "maxItems": 4,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "content": {
                            "type": "string",
                            "maxLength": 4096,
                            "description": "One exact contiguous complete clause copied verbatim from the current user message, preserving first-person wording and polarity. Never paraphrase, summarize, add or remove negation, or infer unstated predicates. Omit the candidate unless clearly eligible."
                        },
                        "category": {
                            "type": "string",
                            "enum": ["preference", "relationship", "goal", "fact", "other"]
                        },
                        "confidence_millis": {"type": "integer", "minimum": 0, "maximum": 1000},
                        "sensitive_category": {
                            "type": "string",
                            "enum": [
                                "none", "secrets", "health", "financial", "precise_location",
                                "legal", "sexual", "political", "religious", "biometric",
                                "race_ethnicity"
                            ]
                        }
                    },
                    "required": ["content", "category", "confidence_millis", "sensitive_category"]
                }
            }
        },
        "required": ["memories"]
    })
}

fn retry_delay(attempt: u32) -> Duration {
    let exponent = attempt.saturating_sub(1).min(31);
    Duration::from_secs(
        INITIAL_RETRY_DELAY
            .as_secs()
            .saturating_mul(1_u64 << exponent)
            .min(MAX_RETRY_DELAY.as_secs()),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtractionOutput {
    memories: Vec<ExtractedCandidate>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtractedCandidate {
    content: String,
    category: ExtractedCategory,
    confidence_millis: u16,
    sensitive_category: SensitiveCategory,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ExtractedCategory {
    Preference,
    Relationship,
    Goal,
    Fact,
    Other,
}

impl From<ExtractedCategory> for MemoryCategory {
    fn from(value: ExtractedCategory) -> Self {
        match value {
            ExtractedCategory::Preference => Self::Preference,
            ExtractedCategory::Relationship => Self::Relationship,
            ExtractedCategory::Goal => Self::Goal,
            ExtractedCategory::Fact => Self::Fact,
            ExtractedCategory::Other => Self::Other,
        }
    }
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum SensitiveCategory {
    None,
    Secrets,
    Health,
    Financial,
    PreciseLocation,
    Legal,
    Sexual,
    Political,
    Religious,
    Biometric,
    RaceEthnicity,
}

enum ExtractionError {
    Model(ModelError),
    InvalidOutput,
    InputTooLarge,
}

impl From<ModelError> for ExtractionError {
    fn from(error: ModelError) -> Self {
        Self::Model(error)
    }
}

#[derive(Debug, Error)]
pub(crate) enum MemoryWorkerError {
    #[error("memory extraction store failed")]
    Store(#[from] MemoryError),
    #[error("memory extraction model catalog failed")]
    ModelCatalog(#[source] ModelError),
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use chrono::{TimeZone, Utc};
    use reqwest::Url;
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
    use tempfile::TempDir;
    use tokio::sync::watch;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    use crate::{
        config::InitialModelSettings,
        conversation::store::ConversationStore,
        identity::{IdentityStore, UserId},
        memory::{MemoryFilter, MemorySource},
        model::{
            ModelCapabilities, NewModelProfile, NewProvider, ProviderKind,
            catalog::ModelCatalogStore,
        },
        storage::connect_with_options,
        transport::{OperationId, SourceEvent, test_principal},
    };

    use super::*;

    #[test]
    fn candidate_debug_redacts_content() {
        let candidate =
            InferredCandidate::new("private candidate content", MemoryCategory::Fact, 1000);

        assert!(!format!("{candidate:?}").contains("private candidate content"));
    }

    #[test]
    fn exact_clause_validation_rejects_paraphrases_partials_and_polarity_risk() {
        assert!(candidate_is_eligible(
            "Something transient.  I   love green tea!",
            "i love green tea",
            ExtractedCategory::Preference,
        ));
        for (source, candidate) in [
            ("I love green tea", "The user loves green tea"),
            ("I love green tea", "love green tea"),
            ("I love green tea", "I prefer green tea"),
            ("I do not live in Boston", "The user lives in Boston"),
            ("I do not live in Boston", "live in Boston"),
            ("I dislike tea", "I like tea"),
            ("I love tea and I hate coffee", "I love tea"),
            ("I love tea, but I work as an engineer", "I love tea"),
        ] {
            assert!(
                !candidate_is_eligible(source, candidate, ExtractedCategory::Preference),
                "{source:?} must not ground {candidate:?}"
            );
        }
        assert!(!candidate_is_eligible(
            "I dislike tea",
            "I dislike tea",
            ExtractedCategory::Preference,
        ));
    }

    #[test]
    fn negative_policy_rejects_common_negators_contractions_and_predicates() {
        for value in [
            "not",
            "never",
            "no",
            "don't",
            "doesn't",
            "isn't",
            "aren't",
            "won't",
            "cannot",
            "can't",
            "wasn't",
            "weren't",
            "couldn't",
            "shouldn't",
            "wouldn't",
            "hasn't",
            "haven't",
            "hadn't",
            "dislike",
            "hate",
            "avoid",
        ] {
            assert!(contains_negative_polarity(value), "{value}");
        }
        assert!(!contains_negative_polarity("I enjoy tea"));
    }

    #[test]
    fn category_shapes_are_narrow_and_must_agree_with_the_model_category() {
        for (content, category) in [
            ("I love green tea", ExtractedCategory::Preference),
            ("My sister is named Ada", ExtractedCategory::Relationship),
            ("I plan to learn Rust", ExtractedCategory::Goal),
            ("My name is Jon", ExtractedCategory::Fact),
            ("I work as an engineer", ExtractedCategory::Other),
            ("I speak Spanish", ExtractedCategory::Fact),
            ("I have a pet dog", ExtractedCategory::Fact),
            ("My pet cat is named Pixel", ExtractedCategory::Fact),
        ] {
            assert!(candidate_matches_category(
                &normalize_clause(content),
                category
            ));
        }
        for (content, category) in [
            ("I love green tea", ExtractedCategory::Fact),
            ("I am an engineer", ExtractedCategory::Fact),
            ("I live in Boston", ExtractedCategory::Fact),
            ("I take vitamins", ExtractedCategory::Fact),
            ("I support a local campaign", ExtractedCategory::Preference),
            (
                "I like supporting candidate Smith",
                ExtractedCategory::Preference,
            ),
            (
                "I enjoy following candidate Smith",
                ExtractedCategory::Preference,
            ),
            (
                "I prefer voting for candidate Smith",
                ExtractedCategory::Preference,
            ),
            ("I prefer the Labour party", ExtractedCategory::Preference),
            ("I want to take insulin", ExtractedCategory::Goal),
            ("My partner is my lover", ExtractedCategory::Relationship),
        ] {
            assert!(!candidate_matches_category(
                &normalize_clause(content),
                category
            ));
        }
    }

    #[test]
    fn independent_sensitive_classifier_rejects_every_protected_class() {
        for (class, value) in [
            (
                "secrets",
                "Authorization: Bearer abcdefghijklmnopqrstuvwxyz",
            ),
            ("health", "The user is HIV-positive"),
            ("health", "The user has AIDS"),
            ("health", "The user has a medical condition"),
            ("health", "The user is diabetic"),
            ("health", "I take insulin every morning"),
            ("health", "I am taking medication"),
            (
                "financial",
                "The user's financial account is at Example Bank",
            ),
            ("precise_location", "The user lives at 42 Example Road"),
            ("legal", "The user faces a criminal charge"),
            ("sexual", "The user is queer"),
            ("political", "The user belongs to a political party"),
            ("political", "I support Labour"),
            ("political", "I prefer the Tory party"),
            ("religious", "The user is Sikh"),
            ("religious", "The user practices Sikhism"),
            ("religious", "The user is Catholic"),
            ("religious", "The user is Muslim"),
            ("religious", "The user is Jewish"),
            ("religious", "The user is Hindu"),
            ("religious", "The user is Buddhist"),
            ("biometric", "The user's voiceprint is registered"),
            ("race_ethnicity", "The user is Black"),
            ("race_ethnicity", "I am Black"),
            ("race_ethnicity", "I am white"),
            ("race_ethnicity", "The user is Asian"),
            ("race_ethnicity", "The user's ethnic background is Latino"),
        ] {
            assert!(candidate_is_sensitive(value), "{class}: {value}");
        }
        assert!(!candidate_is_sensitive("The user prefers jasmine tea"));
    }

    #[tokio::test]
    async fn sends_only_the_source_to_exact_alias_and_filters_candidates() {
        let extraction_server = MockServer::start().await;
        let selected_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "extraction-request",
                "model": "extractor-model",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"content": serde_json::to_string(&json!({
                        "memories": [
                            {
                                "content": "i  love tea",
                                "category": "preference",
                                "confidence_millis": 950,
                                "sensitive_category": "none"
                            },
                            {
                                "content": "A low confidence fact",
                                "category": "fact",
                                "confidence_millis": 899,
                                "sensitive_category": "none"
                            },
                            {
                                "content": "A health detail",
                                "category": "fact",
                                "confidence_millis": 1000,
                                "sensitive_category": "health"
                            },
                            {
                                "content": "Authorization: Bearer abcdefghijklmnopqrstuvwxyz",
                                "category": "fact",
                                "confidence_millis": 1000,
                                "sensitive_category": "none"
                            }
                        ]
                    })).unwrap()}
                }]
            })))
            .expect(1)
            .mount(&extraction_server)
            .await;
        let fixture = Fixture::new(&extraction_server).await;
        fixture.select_alternate_model(&selected_server).await;
        let source = fixture.enqueue("I   love tea", "candidate-policy").await;
        let worker = fixture.worker_at(now());

        assert!(worker.process_one(now()).await.unwrap());

        let memories = fixture
            .store
            .list(fixture.user_id, MemoryFilter::Inferred, 10)
            .await
            .unwrap();
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].content, "i  love tea");
        assert_eq!(
            memories[0].extractor_model_alias.as_deref(),
            Some("default")
        );
        assert_eq!(
            job_status(&fixture.pool).await,
            ("completed".to_owned(), 1, None)
        );
        assert!(
            selected_server
                .received_requests()
                .await
                .unwrap()
                .is_empty()
        );

        let requests = extraction_server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["model"], "extractor-model");
        assert_eq!(body["messages"].as_array().unwrap().len(), 2);
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], SYSTEM_INSTRUCTION);
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(body["messages"][1]["content"], "I   love tea");
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["temperature"], 0.0);
        assert!(body.get("tools").is_none());
        assert_eq!(
            body.pointer("/response_format/json_schema/name"),
            Some(&json!("memory_extraction_v1"))
        );
        assert_eq!(
            body.pointer("/response_format/json_schema/strict"),
            Some(&json!(true))
        );
        assert_eq!(
            body.pointer("/response_format/json_schema/schema"),
            Some(&extraction_schema())
        );
        let encoded = serde_json::to_string(&body).unwrap();
        assert!(!encoded.contains(&source.conversation_id));
        assert!(!encoded.contains(&source.message_id));
        assert!(!encoded.contains("worker-user"));
        assert!(!encoded.contains("selected-model"));
    }

    #[tokio::test]
    async fn persists_exact_preference_relationship_goal_and_fact_clauses() {
        let server = MockServer::start().await;
        completion_mock(
            &server,
            "stop",
            json!({"memories": [
                {
                    "content": "I love green tea",
                    "category": "preference",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                },
                {
                    "content": "My sister is named Ada",
                    "category": "relationship",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                },
                {
                    "content": "I plan to learn Rust",
                    "category": "goal",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                },
                {
                    "content": "My name is Jon",
                    "category": "fact",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                }
            ]}),
        )
        .await;
        let fixture = Fixture::new(&server).await;
        fixture
            .enqueue(
                "I love green tea. My sister is named Ada! I plan to learn Rust; My name is Jon",
                "exact-clauses",
            )
            .await;

        assert!(fixture.worker_at(now()).process_one(now()).await.unwrap());

        let memories = fixture
            .store
            .list(fixture.user_id, MemoryFilter::Inferred, 10)
            .await
            .unwrap();
        assert_eq!(memories.len(), 4);
        for expected in [
            "I love green tea",
            "My sister is named Ada",
            "I plan to learn Rust",
            "My name is Jon",
        ] {
            assert!(memories.iter().any(|memory| memory.content == expected));
        }
        assert_eq!(job_status(&fixture.pool).await.0, "completed");
    }

    #[tokio::test]
    async fn high_confidence_paraphrases_partials_and_wrong_categories_complete_empty() {
        let server = MockServer::start().await;
        completion_mock(
            &server,
            "stop",
            json!({"memories": [
                {
                    "content": "The user loves green tea",
                    "category": "preference",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                },
                {
                    "content": "green tea",
                    "category": "preference",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                },
                {
                    "content": "I love green tea",
                    "category": "fact",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                }
            ]}),
        )
        .await;
        let fixture = Fixture::new(&server).await;
        fixture.enqueue("I love green tea", "reject-inexact").await;

        assert!(fixture.worker_at(now()).process_one(now()).await.unwrap());

        assert_eq!(
            job_status(&fixture.pool).await,
            ("completed".to_owned(), 1, None)
        );
        assert!(
            fixture
                .store
                .list(fixture.user_id, MemoryFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn empty_candidate_batch_completes() {
        let server = MockServer::start().await;
        completion_mock(&server, "stop", json!({"memories": []})).await;
        let fixture = Fixture::new(&server).await;
        fixture.enqueue("Nothing durable", "empty").await;

        fixture.worker_at(now()).process_one(now()).await.unwrap();

        assert_eq!(
            job_status(&fixture.pool).await,
            ("completed".to_owned(), 1, None)
        );
        assert!(
            fixture
                .store
                .list(fixture.user_id, MemoryFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn model_sensitive_category_lies_complete_as_an_empty_batch() {
        let server = MockServer::start().await;
        completion_mock(
            &server,
            "stop",
            json!({"memories": [
                {
                    "content": "I take insulin every morning",
                    "category": "fact",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                },
                {
                    "content": "I prefer the Labour party",
                    "category": "preference",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                },
                {
                    "content": "I am Sikh",
                    "category": "fact",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                },
                {
                    "content": "I have HIV",
                    "category": "fact",
                    "confidence_millis": 1000,
                    "sensitive_category": "none"
                }
            ]}),
        )
        .await;
        let fixture = Fixture::new(&server).await;
        fixture
            .enqueue("I love green tea", "independent-filter")
            .await;

        fixture.worker_at(now()).process_one(now()).await.unwrap();

        assert_eq!(
            job_status(&fixture.pool).await,
            ("completed".to_owned(), 1, None)
        );
        assert!(
            fixture
                .store
                .list(fixture.user_id, MemoryFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn sensitive_sources_complete_empty_without_calling_the_model() {
        let server = MockServer::start().await;
        for (index, source) in [
            "I take insulin every morning",
            "I support Labour",
            "I prefer the Tory party",
            "I am Sikh",
            "I have HIV",
            "I am Black",
        ]
        .into_iter()
        .enumerate()
        {
            let fixture = Fixture::new(&server).await;
            fixture
                .enqueue(source, &format!("sensitive-source-{index}"))
                .await;

            assert!(fixture.worker_at(now()).process_one(now()).await.unwrap());
            assert_eq!(
                job_status(&fixture.pool).await,
                ("completed".to_owned(), 1, None)
            );
            assert!(
                fixture
                    .store
                    .list(fixture.user_id, MemoryFilter::All, 10)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn malformed_and_non_stop_outputs_are_terminal_invalid_output() {
        let malformed_server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "not-json"}}]
            })))
            .mount(&malformed_server)
            .await;
        let malformed = Fixture::new(&malformed_server).await;
        malformed.enqueue("Malformed", "malformed").await;
        malformed.worker_at(now()).process_one(now()).await.unwrap();
        assert_eq!(
            job_status(&malformed.pool).await,
            ("failed".to_owned(), 1, Some("invalid_output".to_owned()))
        );

        let non_stop_server = MockServer::start().await;
        completion_mock(&non_stop_server, "length", json!({"memories": []})).await;
        let non_stop = Fixture::new(&non_stop_server).await;
        non_stop.enqueue("Non stop", "non-stop").await;
        non_stop.worker_at(now()).process_one(now()).await.unwrap();
        assert_eq!(
            job_status(&non_stop.pool).await,
            ("failed".to_owned(), 1, Some("invalid_output".to_owned()))
        );
    }

    #[tokio::test]
    async fn transient_failures_back_off_and_stop_after_five_attempts() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .expect(5)
            .mount(&server)
            .await;
        let fixture = Fixture::new(&server).await;
        fixture.enqueue("Retry me", "retry").await;
        let clock = Arc::new(Mutex::new(now()));
        let clock_for_worker = Arc::clone(&clock);
        let worker = MemoryWorker::with_timing(
            fixture.store.clone(),
            fixture.gateway.clone(),
            "default".to_owned(),
            Duration::from_secs(1),
            move || *clock_for_worker.lock().unwrap(),
        );
        let attempt_times = [0, 30, 90, 210, 450];
        for (index, seconds) in attempt_times.into_iter().enumerate() {
            let attempt_time = now() + TimeDelta::seconds(seconds);
            *clock.lock().unwrap() = attempt_time;
            assert!(worker.process_one(attempt_time).await.unwrap());
            let (status, attempts, failure) = job_status(&fixture.pool).await;
            assert_eq!(attempts, (index + 1) as i64);
            if index < 4 {
                assert_eq!(status, "pending");
                assert_eq!(failure.as_deref(), Some("transient"));
            } else {
                assert_eq!(status, "failed");
                assert_eq!(failure.as_deref(), Some("transient"));
            }
        }
    }

    #[tokio::test]
    async fn startup_recovers_stale_claims_even_when_shutdown_is_already_requested() {
        let server = MockServer::start().await;
        let fixture = Fixture::new(&server).await;
        fixture.enqueue("Stale", "stale").await;
        let claim = fixture
            .store
            .claim_next_extraction_job(now())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.attempt, 1);
        let recovery_time = now() + CLAIM_LEASE + TimeDelta::seconds(1);
        let worker = fixture.worker_at(recovery_time);
        let (_shutdown_tx, shutdown_rx) = watch::channel(true);

        worker.run(shutdown_rx).await.unwrap();

        assert_eq!(
            job_status(&fixture.pool).await,
            ("pending".to_owned(), 1, Some("interrupted".to_owned()))
        );
    }

    #[tokio::test]
    async fn shutdown_cancels_hanging_request_requeues_claim_and_restart_reclaims_it() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(30))
                    .set_body_json(json!({
                        "choices": [{
                            "finish_reason": "stop",
                            "message": {"content": "{\"memories\":[]}"}
                        }]
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let fixture = Fixture::new(&server).await;
        fixture.enqueue("Nothing durable here", "hanging").await;
        let worker = fixture.worker_at(now());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { worker.run(shutdown_rx).await });
        wait_for_job_status(&fixture.pool, "running").await;

        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_millis(300), task)
            .await
            .expect("active provider request should be cancelled promptly")
            .unwrap()
            .unwrap();
        assert_eq!(
            job_status(&fixture.pool).await,
            ("pending".to_owned(), 1, Some("interrupted".to_owned()))
        );

        server.reset().await;
        completion_mock(&server, "stop", json!({"memories": []})).await;
        assert!(fixture.worker_at(now()).process_one(now()).await.unwrap());
        assert_eq!(
            job_status(&fixture.pool).await,
            ("completed".to_owned(), 2, None)
        );
    }

    #[tokio::test]
    async fn source_deletion_and_preference_toggle_during_extraction_are_benign() {
        for action in ["delete", "toggle"] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_delay(Duration::from_millis(100))
                        .set_body_json(json!({
                            "choices": [{
                                "finish_reason": "stop",
                                "message": {"content": "{\"memories\":[]}"}
                            }]
                        })),
                )
                .expect(1)
                .mount(&server)
                .await;
            let fixture = Fixture::new(&server).await;
            let source = fixture.enqueue("I love tea", action).await;
            let worker = fixture.worker_at(now());
            let task = tokio::spawn(async move { worker.process_one(now()).await });
            wait_for_job_status(&fixture.pool, "running").await;
            if action == "delete" {
                sqlx::query("DELETE FROM messages WHERE id = ? AND user_id = ?")
                    .bind(&source.message_id)
                    .bind(fixture.user_id.as_i64())
                    .execute(&fixture.pool)
                    .await
                    .unwrap();
            } else {
                fixture
                    .store
                    .set_inference_enabled(fixture.user_id, false, now())
                    .await
                    .unwrap();
                fixture
                    .store
                    .set_inference_enabled(fixture.user_id, true, now())
                    .await
                    .unwrap();
            }
            assert!(task.await.unwrap().unwrap());

            server.reset().await;
            completion_mock(&server, "stop", json!({"memories": []})).await;
            fixture
                .enqueue("A later ordinary source", &format!("{action}-later"))
                .await;
            assert!(fixture.worker_at(now()).process_one(now()).await.unwrap());
        }
    }

    #[tokio::test]
    async fn disabling_user_during_provider_request_discards_response_and_worker_continues() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(100))
                    .set_body_json(json!({
                        "choices": [{
                            "finish_reason": "stop",
                            "message": {"content": serde_json::to_string(&json!({
                                "memories": [{
                                    "content": "The user prefers tea",
                                    "category": "preference",
                                    "confidence_millis": 1000,
                                    "sensitive_category": "none"
                                }]
                            })).unwrap()}
                        }]
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let fixture = Fixture::new(&server).await;
        fixture.enqueue("I prefer tea", "disable-in-flight").await;
        let worker = fixture.worker_at(now());
        let task = tokio::spawn(async move { worker.process_one(now()).await });
        wait_for_job_status(&fixture.pool, "running").await;
        wait_for_request(&server).await;

        IdentityStore::new(fixture.pool.clone())
            .disable_user(fixture.admin_id, fixture.user_id, now())
            .await
            .unwrap();

        assert!(task.await.unwrap().unwrap());
        assert_eq!(job_status(&fixture.pool).await.0, "cancelled");
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memories WHERE user_id = ?")
                .bind(fixture.user_id.as_i64())
                .fetch_one(&fixture.pool)
                .await
                .unwrap(),
            0
        );
        assert!(!fixture.worker_at(now()).process_one(now()).await.unwrap());
    }

    #[tokio::test]
    async fn disabling_user_before_alias_prepare_is_a_benign_stale_claim() {
        let server = MockServer::start().await;
        let fixture = Fixture::new(&server).await;
        fixture
            .enqueue("I prefer tea", "disable-before-prepare")
            .await;
        let claim = fixture
            .store
            .claim_next_extraction_job(now())
            .await
            .unwrap()
            .unwrap();
        IdentityStore::new(fixture.pool.clone())
            .disable_user(fixture.admin_id, fixture.user_id, now())
            .await
            .unwrap();
        let worker = fixture.worker_at(now());

        let result = worker.extract(&claim).await;
        assert!(matches!(
            &result,
            Err(ExtractionError::Model(ModelError::Catalog(
                CatalogError::ModelUnavailable
            )))
        ));
        worker.finish_claim_result(&claim, result).await.unwrap();

        assert_eq!(job_status(&fixture.pool).await.0, "cancelled");
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn stale_worker_after_periodic_recovery_is_discarded_and_job_is_reclaimable() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(100))
                    .set_body_json(json!({
                        "choices": [{
                            "finish_reason": "stop",
                            "message": {"content": "{\"memories\":[]}"}
                        }]
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        let fixture = Fixture::new(&server).await;
        fixture.enqueue("Recover this source", "recover-live").await;
        let worker = fixture.worker_at(now());
        let task = tokio::spawn(async move { worker.process_one(now()).await });
        wait_for_job_status(&fixture.pool, "running").await;
        assert_eq!(
            fixture
                .store
                .recover_stale_extraction_jobs(now(), now() + TimeDelta::seconds(1))
                .await
                .unwrap(),
            1
        );
        assert!(task.await.unwrap().unwrap());

        server.reset().await;
        completion_mock(&server, "stop", json!({"memories": []})).await;
        assert!(
            fixture
                .worker_at(now() + TimeDelta::seconds(1))
                .process_one(now() + TimeDelta::seconds(1))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn extraction_preflight_is_multibyte_exact_and_skips_oversized_request() {
        let server = MockServer::start().await;
        completion_mock(&server, "stop", json!({"memories": []})).await;
        let fixture = Fixture::new(&server).await;
        fixture
            .enqueue(&format!("I enjoy {} tea", "🙂".repeat(600)), "boundary")
            .await;
        let claim = fixture
            .store
            .claim_next_extraction_job(now())
            .await
            .unwrap()
            .unwrap();
        let request = extraction_request(&claim, 2_048);
        let estimate = validate_model_request(
            &request.messages,
            &request.tools,
            u32::MAX,
            request.max_output_tokens.unwrap(),
            SAFETY_MARGIN_TOKENS,
        )
        .unwrap();
        let exact_window = estimate + request.max_output_tokens.unwrap() + SAFETY_MARGIN_TOKENS;
        sqlx::query("UPDATE model_profiles SET context_window = ?")
            .bind(i64::from(exact_window - 1))
            .execute(&fixture.pool)
            .await
            .unwrap();
        assert!(matches!(
            fixture.worker_at(now()).extract(&claim).await,
            Err(ExtractionError::InputTooLarge)
        ));
        assert!(server.received_requests().await.unwrap().is_empty());
        fixture
            .worker_at(now())
            .finish_claim_result(&claim, Err(ExtractionError::InputTooLarge))
            .await
            .unwrap();
        assert_eq!(
            job_status(&fixture.pool).await,
            ("failed".to_owned(), 1, Some("input_too_large".to_owned()))
        );
        sqlx::query("UPDATE model_profiles SET context_window = ?")
            .bind(i64::from(exact_window))
            .execute(&fixture.pool)
            .await
            .unwrap();
        fixture
            .enqueue(
                &format!("I enjoy {} tea", "🙂".repeat(600)),
                "boundary-exact",
            )
            .await;
        assert!(fixture.worker_at(now()).process_one(now()).await.unwrap());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn disabled_extraction_model_or_provider_disables_user_preference_without_requests() {
        for (operation, disable) in [
            ("disabled-model", "UPDATE model_profiles SET enabled = 0"),
            (
                "disabled-provider",
                "UPDATE model_providers SET enabled = 0",
            ),
            (
                "unsupported-model",
                "UPDATE model_profiles SET supports_structured_output = 0",
            ),
            (
                "missing-credential",
                "UPDATE model_providers SET api_key_env = 'AMX_TEST_MISSING_MEMORY_CREDENTIAL'",
            ),
        ] {
            let server = MockServer::start().await;
            let fixture = Fixture::new(&server).await;
            fixture.enqueue("I love tea", operation).await;
            sqlx::query(disable).execute(&fixture.pool).await.unwrap();

            assert!(fixture.worker_at(now()).process_one(now()).await.unwrap());
            assert!(
                !fixture
                    .store
                    .inference_enabled(fixture.user_id)
                    .await
                    .unwrap()
            );
            assert_eq!(job_status(&fixture.pool).await.0, "cancelled");
            assert!(server.received_requests().await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn shutdown_is_prompt_and_store_failure_is_fatal() {
        let server = MockServer::start().await;
        let fixture = Fixture::new(&server).await;
        let worker = MemoryWorker::with_timing(
            fixture.store.clone(),
            fixture.gateway.clone(),
            "default".to_owned(),
            Duration::from_secs(60),
            now,
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(async move { worker.run(shutdown_rx).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        shutdown_tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_millis(100), task)
            .await
            .expect("worker should stop promptly")
            .unwrap()
            .unwrap();

        let fatal_worker = fixture.worker_at(now());
        fixture.pool.close().await;
        assert!(matches!(
            fatal_worker.run(watch::channel(false).1).await,
            Err(MemoryWorkerError::Store(MemoryError::Database(_)))
        ));
    }

    async fn completion_mock(server: &MockServer, finish_reason: &str, output: serde_json::Value) {
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": finish_reason,
                    "message": {"content": serde_json::to_string(&output).unwrap()}
                }]
            })))
            .expect(1)
            .mount(server)
            .await;
    }

    async fn job_status(pool: &SqlitePool) -> (String, i64, Option<String>) {
        sqlx::query_as(
            "SELECT status, attempt_count, failure_kind FROM memory_extraction_jobs LIMIT 1",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn wait_for_job_status(pool: &SqlitePool, expected: &str) {
        for _ in 0..100 {
            let status = sqlx::query_scalar::<_, String>(
                "SELECT status FROM memory_extraction_jobs LIMIT 1",
            )
            .fetch_optional(pool)
            .await
            .unwrap();
            if status.as_deref() == Some(expected) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("job did not reach {expected}");
    }

    async fn wait_for_request(server: &MockServer) {
        for _ in 0..100 {
            if !server.received_requests().await.unwrap().is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("provider request did not start");
    }

    struct Fixture {
        _directory: TempDir,
        pool: SqlitePool,
        user_id: UserId,
        admin_id: UserId,
        catalog: ModelCatalogStore,
        store: MemoryStore,
        gateway: ModelGateway,
    }

    impl Fixture {
        async fn new(server: &MockServer) -> Self {
            let directory = tempfile::tempdir().unwrap();
            let options = SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true);
            let pool = connect_with_options(options).await.unwrap();
            let user = IdentityStore::new(pool.clone())
                .bootstrap_admin(&test_principal("worker-user"), chrono_tz::UTC, now())
                .await
                .unwrap();
            let admin_id = UserId::from_i64(
                sqlx::query(
                    "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('admin', 'active', ?, ?)",
                )
                .bind(now().timestamp())
                .bind(now().timestamp())
                .execute(&pool)
                .await
                .unwrap()
                .last_insert_rowid(),
            );
            let catalog = ModelCatalogStore::new(pool.clone());
            catalog
                .initialize(
                    Some(&InitialModelSettings {
                        provider_kind: ProviderKind::OpenAiCompatible,
                        base_url: Url::parse(&format!("{}/v1", server.uri())).unwrap(),
                        api_key_env: None,
                        model: "extractor-model".to_owned(),
                        context_window: 8_192,
                        max_output_tokens: 2_048,
                        capabilities: ModelCapabilities {
                            structured_output: true,
                            ..Default::default()
                        },
                    }),
                    now(),
                )
                .await
                .unwrap();
            let store = MemoryStore::new(pool.clone());
            store
                .set_inference_enabled(user.id, true, now())
                .await
                .unwrap();
            let gateway = ModelGateway::new(catalog.clone());
            Self {
                _directory: directory,
                pool,
                user_id: user.id,
                admin_id,
                catalog,
                store,
                gateway,
            }
        }

        async fn enqueue(&self, content: &str, operation: &str) -> MemorySource {
            let source = SourceEvent::new(
                test_principal("worker-user").transport,
                test_principal("worker-user").external_id,
                OperationId::new(operation).unwrap(),
                content.as_bytes(),
            );
            let inbound = ConversationStore::new(self.pool.clone())
                .append_inbound(self.user_id, &source, content, now())
                .await
                .unwrap();
            let source = MemorySource::new(inbound.conversation_id, inbound.message_id);
            self.store
                .enqueue_extraction(
                    self.user_id,
                    &source,
                    crate::memory::EXTRACTOR_VERSION,
                    now(),
                )
                .await
                .unwrap();
            source
        }

        async fn select_alternate_model(&self, server: &MockServer) {
            self.catalog
                .add_provider(
                    self.user_id,
                    &NewProvider::new(
                        "selected-provider",
                        ProviderKind::OpenAiCompatible,
                        Url::parse(&format!("{}/v1", server.uri())).unwrap(),
                        None,
                    )
                    .unwrap(),
                    now(),
                )
                .await
                .unwrap();
            self.catalog
                .add_model(
                    self.user_id,
                    &NewModelProfile::new(
                        "selected-model",
                        "selected-provider",
                        "selected-model-id",
                        ModelCapabilities::default(),
                        8_192,
                        2_048,
                    )
                    .unwrap(),
                    now(),
                )
                .await
                .unwrap();
            self.catalog
                .select_model(self.user_id, "selected-model", now())
                .await
                .unwrap();
        }

        fn worker_at(&self, time: DateTime<Utc>) -> MemoryWorker {
            MemoryWorker::with_timing(
                self.store.clone(),
                self.gateway.clone(),
                "default".to_owned(),
                Duration::from_secs(1),
                move || time,
            )
        }
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 16, 12, 0, 0)
            .single()
            .unwrap()
    }
}
