use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use chrono::{DateTime, Utc};
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::{
    assistant::{Assistant, PreparedAssistantTurn},
    behavior::{BehaviorSettings, BehaviorStore},
    identity::UserId,
    memory::{ContextMemory, MAX_QUERY_BYTES, MemorySource, store::MemoryStore},
    model::{
        stream::TextListener,
        types::{ModelMessage, ToolDefinition},
    },
    project::section::ProjectSection,
    tools::{PreparedToolCall, ToolContext, ToolGroup, ToolRegistry, ToolRequestContext},
    web::public_urls_in_user_input,
};

use super::{
    ApprovalAuditEvent, ApprovalDecision, ApprovalProvenance, ApprovalResult, ApprovalSummary,
    ConversationError, ConversationExport, ConversationRole, ConversationSummary, InvocationOrigin,
    InvocationPlan, MAX_TOOL_ROUNDS, RoundSuccess, StoredToolRun, ToolRunOutcome, TurnOutcome,
    TurnResult,
    context::{
        SAFETY_MARGIN_TOKENS, build_context, current_messages, output_limit, unavoidable_context,
        validate_model_request,
    },
    progress::{TurnEvent, TurnEvents},
    sections::{self, ContextSection, TurnInfo},
    store::{Attempt, ConversationStore},
};

type UserLocks = Arc<Mutex<HashMap<i64, Arc<Mutex<()>>>>>;

/// Groups a turn clearly needs, loaded up front so it doesn't spend a round asking for them.
fn preloaded_groups(in_project: bool, user_web_urls: &[String]) -> Vec<ToolGroup> {
    let mut groups = Vec::new();
    if in_project {
        groups.push(ToolGroup::Projects);
    }
    if !user_web_urls.is_empty() {
        groups.push(ToolGroup::Web);
    }
    groups
}

/// The user message a turn answers.
struct TurnInput<'a> {
    user_id: UserId,
    origin: InvocationOrigin,
    conversation_id: &'a str,
    message_id: &'a str,
    content: &'a str,
    now: DateTime<Utc>,
}

struct InvocationExecution {
    user_id: UserId,
    origin: InvocationOrigin,
    now: DateTime<Utc>,
    prepared: PreparedAssistantTurn,
    /// Groups preloaded for this turn; `None` when the model can't call tools.
    tools: Option<Vec<ToolGroup>>,
    messages: Vec<ModelMessage>,
    requested_output_tokens: u32,
    invocation_id: String,
    source: MemorySource,
    user_web_urls: Arc<Vec<String>>,
}

struct InvocationToolContext<'a> {
    user_id: UserId,
    origin: &'a InvocationOrigin,
    now: DateTime<Utc>,
    source: &'a MemorySource,
    user_web_urls: &'a Arc<Vec<String>>,
}

pub(crate) struct ApprovalRequest<'a> {
    pub(crate) user_id: UserId,
    pub(crate) approval_id: &'a str,
    pub(crate) decision: ApprovalDecision,
    pub(crate) provenance: ApprovalProvenance,
    pub(crate) now: DateTime<Utc>,
}

#[derive(Clone)]
pub(crate) struct ConversationService {
    store: ConversationStore,
    memories: MemoryStore,
    behaviors: BehaviorStore,
    assistant: Assistant,
    tools: ToolRegistry,
    locks: UserLocks,
    extractor_version: Option<&'static str>,
    summaries_available: bool,
    sections: Vec<Arc<dyn ContextSection>>,
    events: TurnEvents,
}

impl ConversationService {
    pub(crate) fn new(
        store: ConversationStore,
        memories: MemoryStore,
        behaviors: BehaviorStore,
        assistant: Assistant,
        tools: ToolRegistry,
        extractor_version: Option<&'static str>,
        summaries_available: bool,
    ) -> Self {
        Self {
            store,
            memories,
            behaviors,
            assistant,
            tools,
            locks: Arc::new(Mutex::new(HashMap::new())),
            extractor_version,
            summaries_available,
            sections: vec![Arc::new(ProjectSection)],
            events: TurnEvents::default(),
        }
    }

    /// Live progress of running turns, for channels that show replies as they stream.
    pub(crate) fn turn_events(&self) -> &TurnEvents {
        &self.events
    }

    /// Puts the companion's self ahead of every other section, so it reads as part of the
    /// persona.
    pub(crate) fn with_self_section(mut self, section: Arc<dyn ContextSection>) -> Self {
        self.sections.insert(0, section);
        self
    }

    /// Adds context sections after the built-in project section, in the order given.
    pub(crate) fn with_sections(
        mut self,
        sections: impl IntoIterator<Item = Arc<dyn ContextSection>>,
    ) -> Self {
        self.sections.extend(sections);
        self
    }

    /// The tools a round offers. `preload` is `None` when the model can't call tools.
    fn offered_tools(
        &self,
        preload: Option<&[ToolGroup]>,
        messages: &[ModelMessage],
    ) -> Vec<ToolDefinition> {
        preload.map_or_else(Vec::new, |preload| self.tools.offered(messages, preload))
    }

    async fn system_prompt(
        &self,
        user_id: UserId,
        behavior: &BehaviorSettings,
        tools_available: bool,
        project: Option<&(crate::project::ProjectId, String)>,
        now: DateTime<Utc>,
    ) -> Result<sections::ComposedPrompt, ConversationError> {
        let turn = TurnInfo {
            user_id,
            now,
            tools_available,
            project,
        };
        sections::compose(behavior.system_prompt(now), &self.sections, &turn).await
    }

    /// Transcribes a voice note the owner sent, with the model they chose for it.
    pub(crate) async fn transcribe_voice(
        &self,
        user_id: UserId,
        audio: crate::model::transcription::Audio,
    ) -> Result<crate::media::transcribe::Heard, crate::media::MediaError> {
        self.assistant.transcribe_voice(user_id, audio).await
    }

    /// Describes a photo the owner sent, with the model they let see photos.
    pub(crate) async fn describe_photo(
        &self,
        user_id: UserId,
        image: crate::model::types::ImageContent,
    ) -> Result<String, crate::media::MediaError> {
        self.assistant.describe_photo(user_id, image).await
    }

    pub(crate) async fn respond(
        &self,
        user_id: UserId,
        origin: InvocationOrigin,
        content: &str,
        now: DateTime<Utc>,
    ) -> Result<TurnOutcome, ConversationError> {
        let _guard = self.user_guard(user_id).await;
        let inbound = self
            .store
            .append_inbound(user_id, &origin.source, content, now)
            .await?;
        if let Some(text) = inbound.existing_response {
            return Ok(TurnOutcome::Completed(TurnResult {
                text,
                reused: true,
                choices: self
                    .store
                    .rename_choices(
                        user_id,
                        inbound.existing_invocation_id.as_deref().ok_or(
                            ConversationError::InvalidStoredValue("completed invocation"),
                        )?,
                    )
                    .await?,
            }));
        }
        match inbound.existing_attempt_status.as_deref() {
            Some("running") => return Err(ConversationError::TurnInProgress),
            Some("awaiting_approval") => {
                return Ok(TurnOutcome::AwaitingApproval(
                    self.store.pending_approvals(user_id, now).await?,
                ));
            }
            Some("failed") => return Err(ConversationError::PreviousTurnFailed),
            Some(_) => return Err(ConversationError::InvalidStoredValue("invocation status")),
            None => {}
        }
        self.run_turn(
            TurnInput {
                user_id,
                origin,
                conversation_id: &inbound.conversation_id,
                message_id: &inbound.message_id,
                content,
                now,
            },
            Attempt::First,
        )
        .await
    }

    /// Answers a user message again: everything after it is removed first. Without an id, the
    /// latest user message in the active conversation is retried.
    pub(crate) async fn retry(
        &self,
        user_id: UserId,
        origin: InvocationOrigin,
        message_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<TurnOutcome, ConversationError> {
        let _guard = self.user_guard(user_id).await;
        let message = self.store.rewind_for_retry(user_id, message_id).await?;
        self.run_turn(
            TurnInput {
                user_id,
                origin,
                conversation_id: &message.conversation_id,
                message_id: &message.id,
                content: &message.content,
                now,
            },
            Attempt::Retry,
        )
        .await
    }

    /// Removes a user message and everything after it, returning its text so it can be edited.
    pub(crate) async fn revert(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<String, ConversationError> {
        let _guard = self.user_guard(user_id).await;
        Ok(self.store.revert(user_id, message_id).await?.content)
    }

    async fn run_turn(
        &self,
        input: TurnInput<'_>,
        attempt: Attempt,
    ) -> Result<TurnOutcome, ConversationError> {
        let TurnInput {
            user_id,
            origin,
            conversation_id,
            message_id,
            content,
            now,
        } = input;
        let prepared = self.assistant.prepare(user_id).await?;
        let behavior = self.behaviors.settings(user_id).await?;
        let project = self
            .store
            .conversation_project(user_id, conversation_id)
            .await?;
        let user_web_urls = public_urls_in_user_input(content);
        let tools = prepared
            .supports_tools()
            .then(|| preloaded_groups(project.is_some(), &user_web_urls));
        let tool_definitions = self.offered_tools(tools.as_deref(), &[]);
        let system_prompt = self
            .system_prompt(
                user_id,
                &behavior,
                !tool_definitions.is_empty(),
                project.as_ref(),
                now,
            )
            .await?;
        let history = self
            .store
            .context_messages(user_id, conversation_id, message_id)
            .await?;
        let requested_output_tokens = output_limit(prepared.max_output_tokens());
        let memory_candidates = self
            .memories
            .search_context(
                user_id,
                bounded_retrieval_query(content),
                project.as_ref().map(|(id, _)| *id),
                5,
                now,
            )
            .await?;
        let context = match build_context(
            &system_prompt,
            history.summary.as_ref(),
            &history.messages,
            &memory_candidates,
            &tool_definitions,
            prepared.context_window(),
            requested_output_tokens,
        ) {
            Ok(context) => context,
            Err(ConversationError::InputTooLarge) => {
                let current = current_messages(&history.messages)?;
                let unavoidable =
                    unavoidable_context(&system_prompt.system, current, &tool_definitions);
                let plan = InvocationPlan {
                    selected_model_alias: prepared.model_alias(),
                    requested_model_id: prepared.requested_model_id(),
                    context_window_tokens: prepared.context_window(),
                    estimated_input_tokens: unavoidable.estimated_input_tokens,
                    requested_output_tokens,
                    included_message_count: unavoidable.messages.len(),
                    summary: None,
                };
                let invocation_id = self
                    .store
                    .begin_attempt(
                        user_id,
                        conversation_id,
                        message_id,
                        &plan,
                        &origin,
                        now,
                        attempt,
                    )
                    .await?;
                self.pin_invocation_memories(user_id, &invocation_id, &[], now)
                    .await?;
                self.store
                    .fail_invocation(user_id, &invocation_id, "input_too_large", None, Utc::now())
                    .await?;
                return Err(ConversationError::InputTooLarge);
            }
            Err(error) => return Err(error),
        };
        let plan = InvocationPlan {
            selected_model_alias: prepared.model_alias(),
            requested_model_id: prepared.requested_model_id(),
            context_window_tokens: prepared.context_window(),
            estimated_input_tokens: context.estimated_input_tokens,
            requested_output_tokens: context.requested_output_tokens,
            included_message_count: context.messages.len(),
            summary: context.selected_summary.as_ref(),
        };
        let invocation_id = self
            .store
            .begin_attempt(
                user_id,
                conversation_id,
                message_id,
                &plan,
                &origin,
                now,
                attempt,
            )
            .await?;
        self.pin_invocation_memories(user_id, &invocation_id, &context.selected_memories, now)
            .await?;
        self.run_invocation(InvocationExecution {
            user_id,
            origin,
            now,
            prepared,
            tools,
            messages: context.messages,
            requested_output_tokens: context.requested_output_tokens,
            invocation_id,
            source: MemorySource::new(conversation_id.to_owned(), message_id.to_owned()),
            user_web_urls: Arc::new(user_web_urls),
        })
        .await
    }

    async fn run_invocation(
        &self,
        execution: InvocationExecution,
    ) -> Result<TurnOutcome, ConversationError> {
        let InvocationExecution {
            user_id,
            origin,
            now,
            prepared,
            tools,
            mut messages,
            requested_output_tokens,
            invocation_id,
            source,
            user_web_urls,
        } = execution;
        // One key per conversation: its turns share the system prompt, tools and history.
        let prepared = prepared.with_cache_key(crate::model::types::cache_key(
            "conversation",
            user_id,
            &source.conversation_id,
        ));
        loop {
            // Recomputed each round, so a group loaded with `use_tools` is offered next round.
            let tool_definitions = self.offered_tools(tools.as_deref(), &messages);
            let choices = if messages
                .last()
                .is_some_and(|m| m.role == crate::model::types::MessageRole::Tool)
            {
                self.store.rename_choices(user_id, &invocation_id).await?
            } else {
                Vec::new()
            };
            // Asking which project the owner meant ends this turn. Do not let the
            // model choose one itself in a subsequent tool call.
            let available_tools = if choices.is_empty() {
                tool_definitions.as_slice()
            } else {
                &[]
            };
            if validate_model_request(
                &messages,
                available_tools,
                prepared.context_window(),
                requested_output_tokens,
                SAFETY_MARGIN_TOKENS,
            )
            .is_err()
            {
                self.store
                    .fail_invocation(user_id, &invocation_id, "context_limit", None, Utc::now())
                    .await?;
                return Err(ConversationError::ToolLimitExceeded);
            }
            let (round_id, round_number) = self
                .store
                .begin_round(user_id, &invocation_id, Utc::now())
                .await?;
            let operation_id = origin.source.operation_id.as_str();
            self.events
                .publish(user_id, operation_id, TurnEvent::Thinking);
            let stream_text = |text: &str| {
                self.events.publish(
                    user_id,
                    operation_id,
                    TurnEvent::Text {
                        text: text.to_owned(),
                    },
                );
            };
            let watched = self.events.is_watched(user_id, operation_id);
            let step = match prepared
                .respond(
                    messages.clone(),
                    available_tools.to_vec(),
                    requested_output_tokens,
                    watched.then_some(&stream_text as TextListener<'_>),
                )
                .await
            {
                Ok(step) => step,
                Err(error) => {
                    let failure_kind = error.kind().as_str();
                    let status = error.status().map(|status| status.as_u16());
                    self.store
                        .fail_round(user_id, &round_id, failure_kind, status, Utc::now())
                        .await?;
                    self.store
                        .fail_invocation(user_id, &invocation_id, failure_kind, status, Utc::now())
                        .await?;
                    return Err(error.into());
                }
            };
            if step.tool_calls.len() > 4
                || (!choices.is_empty() && !step.tool_calls.is_empty())
                || (!prepared.supports_parallel_tools() && step.tool_calls.len() > 1)
                || (round_number == MAX_TOOL_ROUNDS && !step.tool_calls.is_empty())
            {
                self.fail_for_tool_limit(user_id, &invocation_id, &round_id)
                    .await?;
                return Err(ConversationError::ToolLimitExceeded);
            }
            let mut call_ids = messages
                .iter()
                .flat_map(|message| message.tool_calls.iter().map(|call| call.id.as_str()))
                .collect::<HashSet<_>>();
            if step
                .tool_calls
                .iter()
                .any(|call| !call_ids.insert(call.id.as_str()))
            {
                self.fail_invocation_round(
                    user_id,
                    &invocation_id,
                    &round_id,
                    "duplicate_tool_call_id",
                )
                .await?;
                return Err(ConversationError::InvalidToolCall);
            }
            let mut calls = Vec::with_capacity(step.tool_calls.len());
            let mut preparation_error = None;
            for call in step.tool_calls.iter().cloned() {
                match self
                    .tools
                    .prepare(
                        call,
                        ToolRequestContext {
                            user_id,
                            timezone: origin.timezone,
                            now,
                            source: Some(source.clone()),
                        },
                    )
                    .await
                {
                    Ok(call) => calls.push(call),
                    Err(error) => {
                        preparation_error = Some(error);
                        break;
                    }
                }
            }
            if let Some(error) = preparation_error {
                let failure_kind = error.code();
                self.store
                    .fail_round(user_id, &round_id, failure_kind, None, Utc::now())
                    .await?;
                self.store
                    .fail_invocation(user_id, &invocation_id, failure_kind, None, Utc::now())
                    .await?;
                return Err(error.into());
            }
            let usage = step.usage.as_ref();
            let stored_round = match self
                .store
                .complete_round(
                    user_id,
                    &invocation_id,
                    &round_id,
                    &RoundSuccess {
                        text: step.text.as_deref(),
                        tool_calls: &calls,
                        actual_provider_model_id: step.provider_model_id.as_deref(),
                        provider_request_id: step.provider_request_id.as_deref(),
                        finish_reason: step.finish_reason.as_str(),
                        prompt_tokens: usage.map(|usage| usage.prompt_tokens),
                        completion_tokens: usage.map(|usage| usage.completion_tokens),
                        total_tokens: usage.map(|usage| usage.total_tokens),
                        provider_cost: usage.and_then(|usage| usage.cost),
                        cached_prompt_tokens: usage.and_then(|usage| usage.cached_prompt_tokens),
                    },
                    Utc::now(),
                )
                .await
            {
                Ok(round) => round,
                Err(ConversationError::ToolLimitExceeded) => {
                    self.fail_for_tool_limit(user_id, &invocation_id, &round_id)
                        .await?;
                    return Err(ConversationError::ToolLimitExceeded);
                }
                Err(error) => {
                    self.fail_invocation_round(
                        user_id,
                        &invocation_id,
                        &round_id,
                        "round_persistence_failed",
                    )
                    .await?;
                    return Err(error);
                }
            };
            if calls.is_empty() {
                let text = step
                    .text
                    .ok_or(ConversationError::InvalidStoredValue("assistant response"))?;
                self.store
                    .complete_invocation(
                        user_id,
                        &invocation_id,
                        &stored_round.assistant_message_id,
                        self.extractor_version,
                        self.summaries_available,
                        Utc::now(),
                    )
                    .await?;
                return Ok(TurnOutcome::Completed(TurnResult {
                    text,
                    choices,
                    reused: false,
                }));
            }
            self.events
                .publish(user_id, operation_id, TurnEvent::TextReset);
            let requires_approval = calls.iter().any(|call| call.risk.requires_approval());
            let (automatic_calls, automatic_runs): (Vec<_>, Vec<_>) = calls
                .iter()
                .cloned()
                .zip(stored_round.tool_runs.iter().cloned())
                .filter(|(call, _)| !call.risk.requires_approval())
                .unzip();
            for call in &automatic_calls {
                self.events.publish(
                    user_id,
                    operation_id,
                    TurnEvent::ToolStarted {
                        name: call.name.clone(),
                    },
                );
            }
            let tool_names = automatic_calls
                .iter()
                .map(|call| call.name.clone())
                .collect::<Vec<_>>();
            let outcomes = self
                .execute_tools(
                    InvocationToolContext {
                        user_id,
                        origin: &origin,
                        now,
                        source: &source,
                        user_web_urls: &user_web_urls,
                    },
                    automatic_calls,
                    automatic_runs,
                )
                .await;
            for (name, outcome) in tool_names.into_iter().zip(&outcomes) {
                self.events.publish(
                    user_id,
                    operation_id,
                    TurnEvent::ToolFinished {
                        name,
                        ok: outcome.failure_kind.is_none(),
                    },
                );
            }
            if !outcomes.is_empty() {
                self.store
                    .complete_tool_runs(user_id, &invocation_id, &outcomes, Utc::now())
                    .await?;
            }
            if requires_approval {
                return Ok(TurnOutcome::AwaitingApproval(
                    self.store.pending_approvals(user_id, Utc::now()).await?,
                ));
            }

            messages.push(ModelMessage::assistant(step.text, step.tool_calls));
            messages.extend(outcomes.iter().map(|outcome| {
                ModelMessage::tool(
                    outcome.provider_tool_call_id.clone(),
                    outcome.result_json.clone(),
                )
            }));
        }
    }

    async fn execute_tools(
        &self,
        context: InvocationToolContext<'_>,
        calls: Vec<PreparedToolCall>,
        stored_runs: Vec<StoredToolRun>,
    ) -> Vec<ToolRunOutcome> {
        let InvocationToolContext {
            user_id,
            origin,
            now,
            source,
            user_web_urls,
        } = context;
        let mut tasks = Vec::with_capacity(calls.len());
        for (call, stored) in calls.into_iter().zip(stored_runs) {
            let registry = self.tools.clone();
            let fallback = stored.clone();
            let delivery_target = origin.delivery_target.clone();
            let timezone = origin.timezone;
            let source = source.clone();
            let user_web_urls = Arc::clone(user_web_urls);
            let task = tokio::spawn(async move {
                let result = registry
                    .execute(
                        &call,
                        ToolContext {
                            user_id,
                            delivery_target,
                            timezone,
                            now,
                            idempotency_key: stored.idempotency_key.clone(),
                            source: Some(source),
                            user_web_urls,
                        },
                    )
                    .await;
                let (result_json, failure_kind) = match result {
                    Ok(value) => (
                        serde_json::to_string(&value).expect("validated tool result should encode"),
                        None,
                    ),
                    Err(error) => (
                        serde_json::json!({"error": {"code": error.code()}}).to_string(),
                        Some(error.code()),
                    ),
                };
                ToolRunOutcome {
                    tool_run_id: stored.id,
                    provider_tool_call_id: stored.provider_tool_call_id,
                    result_json,
                    failure_kind,
                }
            });
            tasks.push((fallback, task));
        }

        let mut outcomes = Vec::with_capacity(tasks.len());
        for (stored, task) in tasks {
            outcomes.push(task.await.unwrap_or_else(|_| ToolRunOutcome {
                tool_run_id: stored.id,
                provider_tool_call_id: stored.provider_tool_call_id,
                result_json: serde_json::json!({"error": {"code": "execution_failed"}}).to_string(),
                failure_kind: Some("execution_failed"),
            }));
        }
        outcomes
    }

    async fn fail_for_tool_limit(
        &self,
        user_id: UserId,
        invocation_id: &str,
        round_id: &str,
    ) -> Result<(), ConversationError> {
        self.store
            .fail_round(user_id, round_id, "tool_limit", None, Utc::now())
            .await?;
        self.store
            .fail_invocation(user_id, invocation_id, "tool_limit", None, Utc::now())
            .await
    }

    async fn fail_invocation_round(
        &self,
        user_id: UserId,
        invocation_id: &str,
        round_id: &str,
        failure_kind: &str,
    ) -> Result<(), ConversationError> {
        self.store
            .fail_round(user_id, round_id, failure_kind, None, Utc::now())
            .await?;
        self.store
            .fail_invocation(user_id, invocation_id, failure_kind, None, Utc::now())
            .await
    }

    /// The underlying store, for read paths that must not take the per-user turn lock.
    pub(crate) fn store(&self) -> &ConversationStore {
        &self.store
    }

    pub(crate) async fn pending_approvals(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<Vec<ApprovalSummary>, ConversationError> {
        let _guard = self.user_guard(user_id).await;
        self.store.pending_approvals(user_id, now).await
    }

    pub(crate) async fn approval_audit(
        &self,
        user_id: UserId,
        all_users: bool,
        days: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<ApprovalAuditEvent>, ConversationError> {
        self.store
            .approval_audit(user_id, all_users, days, now)
            .await
    }

    pub(crate) async fn decide_approval(
        &self,
        request: ApprovalRequest<'_>,
    ) -> Result<ApprovalResult, ConversationError> {
        let ApprovalRequest {
            user_id,
            approval_id,
            decision,
            provenance,
            now,
        } = request;
        let _guard = self.user_guard(user_id).await;
        let claim = self
            .store
            .claim_approval(user_id, approval_id, decision, &provenance, now)
            .await?;
        let origin = claim.origin.clone();
        if claim.execute {
            let call = crate::model::types::ToolCall {
                id: claim.provider_tool_call_id.clone(),
                name: claim.tool_name.clone(),
                arguments: claim.arguments.clone(),
            };
            let execution = match self
                .tools
                .prepare(
                    call,
                    ToolRequestContext {
                        user_id,
                        timezone: origin.timezone,
                        now,
                        source: Some(claim.source.clone()),
                    },
                )
                .await
            {
                Ok(prepared)
                    if prepared.version == claim.tool_version
                        && prepared.declared_risk.as_str() == claim.risk
                        && prepared.arguments_hash == claim.arguments_sha256 =>
                {
                    match self
                        .tools
                        .execute(
                            &prepared,
                            ToolContext {
                                user_id,
                                delivery_target: origin.delivery_target.clone(),
                                timezone: origin.timezone,
                                now,
                                idempotency_key: claim.idempotency_key.clone(),
                                source: Some(claim.source.clone()),
                                user_web_urls: Arc::new(Vec::new()),
                            },
                        )
                        .await
                    {
                        Ok(result) => (
                            serde_json::to_string(&result)
                                .expect("validated tool result should encode"),
                            None,
                        ),
                        Err(error)
                            if error.is_retryable()
                                && claim.attempt_number.is_some_and(|attempt| attempt < 5) =>
                        {
                            self.store
                                .retry_approved_tool(user_id, &claim, error.code(), now)
                                .await?;
                            return Ok(ApprovalResult {
                                approved: true,
                                outcome: None,
                            });
                        }
                        Err(error) => (
                            serde_json::json!({"error": {"code": error.code()}}).to_string(),
                            Some(error.code()),
                        ),
                    }
                }
                Ok(_) => (
                    serde_json::json!({"error": {"code": "tool_definition_changed"}}).to_string(),
                    Some("tool_definition_changed"),
                ),
                Err(error) => (
                    serde_json::json!({"error": {"code": error.code()}}).to_string(),
                    Some(error.code()),
                ),
            };
            self.store
                .complete_approved_tool(
                    user_id,
                    &claim,
                    &ToolRunOutcome {
                        tool_run_id: claim.tool_run_id.clone(),
                        provider_tool_call_id: claim.provider_tool_call_id.clone(),
                        result_json: execution.0,
                        failure_kind: execution.1,
                    },
                    now,
                )
                .await?;
        }

        let Some(resume) = self
            .store
            .resume_ready_invocation(user_id, &claim.invocation_id, now)
            .await?
        else {
            return Ok(ApprovalResult {
                approved: claim.approved,
                outcome: None,
            });
        };
        let prepared = match self
            .assistant
            .prepare_alias(user_id, &resume.selected_model_alias)
            .await
        {
            Ok(prepared) => prepared,
            Err(error) => {
                self.store
                    .fail_invocation(
                        user_id,
                        &resume.id,
                        error.kind().as_str(),
                        error.status().map(|status| status.as_u16()),
                        Utc::now(),
                    )
                    .await?;
                return Err(error.into());
            }
        };
        let history = self
            .store
            .invocation_context_messages(user_id, &resume.id)
            .await?;
        let user_web_urls = history
            .messages
            .iter()
            .rev()
            .find(|message| message.role == ConversationRole::User)
            .and_then(|message| message.content.as_deref())
            .map(public_urls_in_user_input)
            .unwrap_or_default();
        let pinned_memories = match self
            .memories
            .load_invocation_memories(user_id, &resume.id, now)
            .await
        {
            Ok(memories) => memories,
            Err(error) => {
                self.store
                    .fail_invocation(
                        user_id,
                        &resume.id,
                        "memory_retrieval_failed",
                        None,
                        Utc::now(),
                    )
                    .await?;
                return Err(error.into());
            }
        };
        let behavior = self.behaviors.settings(user_id).await?;
        let project = self
            .store
            .conversation_project(user_id, &claim.source.conversation_id)
            .await?;
        let tools = prepared
            .supports_tools()
            .then(|| preloaded_groups(project.is_some(), &user_web_urls));
        let tool_definitions = self.offered_tools(tools.as_deref(), &[]);
        let system_prompt = self
            .system_prompt(
                user_id,
                &behavior,
                !tool_definitions.is_empty(),
                project.as_ref(),
                now,
            )
            .await?;
        let context = match build_context(
            &system_prompt,
            history.summary.as_ref(),
            &history.messages,
            &pinned_memories,
            &tool_definitions,
            prepared.context_window(),
            resume.requested_output_tokens,
        ) {
            Ok(context)
                if context.selected_memories.len() == pinned_memories.len()
                    && context.selected_summary == history.summary =>
            {
                context
            }
            Ok(_) => {
                self.store
                    .fail_invocation(user_id, &resume.id, "context_error", None, Utc::now())
                    .await?;
                return Err(ConversationError::InputTooLarge);
            }
            Err(error) => {
                self.store
                    .fail_invocation(user_id, &resume.id, "context_error", None, Utc::now())
                    .await?;
                return Err(error);
            }
        };
        let outcome = self
            .run_invocation(InvocationExecution {
                user_id,
                origin,
                now,
                prepared,
                tools,
                messages: context.messages,
                requested_output_tokens: resume.requested_output_tokens,
                invocation_id: resume.id,
                source: claim.source,
                user_web_urls: Arc::new(user_web_urls),
            })
            .await?;
        Ok(ApprovalResult {
            approved: claim.approved,
            outcome: Some(outcome),
        })
    }

    pub(crate) async fn new_conversation(
        &self,
        user_id: UserId,
        now: DateTime<Utc>,
    ) -> Result<String, ConversationError> {
        let _guard = self.user_guard(user_id).await;
        self.store.new_conversation(user_id, now).await
    }

    pub(crate) async fn search_history(
        &self,
        user_id: UserId,
        search: &super::search::HistorySearch,
    ) -> Result<Vec<super::search::HistoryMatch>, ConversationError> {
        self.store.search_history(user_id, search, None).await
    }

    pub(crate) async fn exchange(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<super::search::Exchange, ConversationError> {
        self.store.exchange(user_id, message_id).await
    }

    pub(crate) async fn active_transcript(
        &self,
        owner: UserId,
        cursor: Option<&super::TranscriptCursor>,
    ) -> Result<super::TranscriptPage, ConversationError> {
        self.store.active_transcript(owner, cursor).await
    }

    pub(crate) async fn list_conversations(
        &self,
        user_id: UserId,
        limit: u32,
    ) -> Result<Vec<ConversationSummary>, ConversationError> {
        let _guard = self.user_guard(user_id).await;
        self.store.list_conversations(user_id, limit).await
    }

    pub(crate) async fn activate_conversation(
        &self,
        user_id: UserId,
        conversation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        let _guard = self.user_guard(user_id).await;
        self.store
            .activate_conversation(user_id, conversation_id, now)
            .await
    }

    pub(crate) async fn delete_conversation(
        &self,
        user_id: UserId,
        conversation_id: Option<&str>,
    ) -> Result<(), ConversationError> {
        let _guard = self.user_guard(user_id).await;
        self.store
            .delete_conversation(user_id, conversation_id, Utc::now())
            .await
    }

    pub(crate) async fn export_conversations(
        &self,
        user_id: UserId,
        conversation_id: Option<&str>,
    ) -> Result<ConversationExport, ConversationError> {
        let _guard = self.user_guard(user_id).await;
        self.store
            .export_conversations(user_id, conversation_id)
            .await
    }

    pub(crate) async fn user_guard(&self, user_id: UserId) -> OwnedMutexGuard<()> {
        let key = user_id.as_i64();
        let lock = {
            let mut locks = self.locks.lock().await;
            Arc::clone(locks.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
        };
        lock.lock_owned().await
    }

    async fn pin_invocation_memories(
        &self,
        user_id: UserId,
        invocation_id: &str,
        selected: &[ContextMemory],
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        if let Err(error) = self
            .memories
            .pin_invocation_memories(user_id, invocation_id, selected, now)
            .await
        {
            self.store
                .fail_invocation(
                    user_id,
                    invocation_id,
                    "memory_persistence_failed",
                    None,
                    Utc::now(),
                )
                .await?;
            return Err(error.into());
        }
        Ok(())
    }
}

fn bounded_retrieval_query(content: &str) -> &str {
    let content = content.trim();
    if content.is_empty() {
        return "_";
    }
    if content.len() <= MAX_QUERY_BYTES {
        return content;
    }

    let mut end = MAX_QUERY_BYTES;
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    &content[..end]
}

#[cfg(test)]
mod tests {
    use super::super::progress::TurnEvent;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use chrono::{DateTime, TimeDelta, TimeZone, Utc};
    use reqwest::Url;
    use serde_json::json;
    use sqlx::sqlite::SqliteConnectOptions;
    use wiremock::{
        Mock, MockServer, Request, Respond, ResponseTemplate,
        matchers::{body_json, body_partial_json, method, path},
    };

    use crate::{
        assistant::Assistant,
        behavior::BehaviorStore,
        config::InitialModelSettings,
        conversation::{
            ConversationError, ConversationRole, InvocationOrigin, TurnOutcome,
            store::ConversationStore,
        },
        identity::IdentityStore,
        memory::{
            CreateMemoryOutcome, MemoryCategory, MemoryRecord, MemorySource, store::MemoryStore,
        },
        model::{ProviderKind, catalog::ModelCatalogStore, gateway::ModelGateway},
        reminder::{ReminderListFilter, store::ReminderStore},
        storage::connect_with_options,
        todo::{
            CreateTodoRequest, TodoListFilter, TodoPatch, service::TodoService, store::TodoStore,
        },
        tools::{Tool, ToolContext, ToolError, ToolFuture, ToolRegistry, ToolRisk},
        transport::{
            ExternalId, OperationId, SourceEvent, Transport, test_delivery_target, test_principal,
        },
    };

    use super::{
        ApprovalDecision, ApprovalProvenance, ApprovalRequest, ConversationService,
        bounded_retrieval_query,
    };

    #[test]
    fn retrieval_query_is_nonblank_and_utf8_bounded() {
        let ascii = format!("early-ascii {}", "x".repeat(600));
        let multibyte = format!("early-unicode {}", "🙂".repeat(200));

        let ascii_query = bounded_retrieval_query(&ascii);
        let multibyte_query = bounded_retrieval_query(&multibyte);

        assert_eq!(ascii_query.len(), crate::memory::MAX_QUERY_BYTES);
        assert!(ascii_query.starts_with("early-ascii"));
        assert!(multibyte_query.len() <= crate::memory::MAX_QUERY_BYTES);
        assert!(multibyte_query.starts_with("early-unicode"));
        assert_eq!(bounded_retrieval_query("  \n\t"), "_");
    }

    #[tokio::test]
    async fn applies_explicit_companion_profile_and_low_energy_policy_to_model_prompt() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "behavior-request",
                "model": "actual-model",
                "choices": [{"finish_reason": "stop", "message": {"content": "Gentle reply"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, service, user_id) = service(&server).await;
        service
            .behaviors
            .set_profile(
                user_id,
                crate::behavior::CompanionProfile::Warm,
                timestamp(),
            )
            .await
            .unwrap();
        service
            .behaviors
            .set_low_energy_until(
                user_id,
                Some(timestamp() + chrono::TimeDelta::hours(4)),
                timestamp(),
            )
            .await
            .unwrap();

        service
            .respond(
                user_id,
                origin("behavior", "I feel drained", chrono_tz::UTC, "original"),
                "I feel drained",
                timestamp(),
            )
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("warm and reassuring"));
        assert!(prompt.contains("temporary low-energy mode"));
        assert!(prompt.contains("at most one manageable next step"));
        assert!(!prompt.contains("I feel drained"));
    }

    #[tokio::test]
    async fn the_companions_self_follows_the_persona_in_every_prompt() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "self-request",
                "model": "actual-model",
                "choices": [{"finish_reason": "stop", "message": {"content": "I'm Juno."}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, service, user_id) = service(&server).await;
        let companions = crate::companion::store::CompanionStore::new(service.store.pool.clone());
        let service = service.with_self_section(Arc::new(crate::companion::section::SelfSection(
            companions.clone(),
        )));
        companions
            .save(
                user_id,
                crate::companion::SelfFields {
                    name: Some("Juno".into()),
                    ..Default::default()
                },
                0,
                crate::companion::Source::Owner,
                None,
                timestamp(),
            )
            .await
            .unwrap();

        service
            .respond(
                user_id,
                origin("self", "who are you?", chrono_tz::UTC, "original"),
                "who are you?",
                timestamp(),
            )
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        assert!(
            prompt.starts_with(
                "You are a helpful personal assistant. Respond clearly and concisely.\n\nWho you are"
            ),
            "{prompt}"
        );
        assert!(prompt.contains(r#"{"your_name":"Juno"}"#), "{prompt}");
    }

    #[tokio::test]
    async fn persists_and_reuses_multi_turn_context() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "My name is Ada"}
                ],
                "max_tokens": 2048
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_millis(200))
                    .set_body_json(json!({
                        "id": "request-1",
                        "model": "actual-model",
                        "choices": [{"finish_reason": "stop", "message": {"content": "Hello Ada"}}],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 2, "total_tokens": 12}
                    })),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "My name is Ada"},
                    {"role": "assistant", "content": "Hello Ada"},
                    {"role": "user", "content": "What is my name?"}
                ],
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "request-2",
                "model": "actual-model",
                "choices": [{"finish_reason": "stop", "message": {"content": "Ada"}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, service, user_id) = service(&server).await;

        let first_service = service.clone();
        let first = tokio::spawn(async move {
            first_service
                .respond(
                    user_id,
                    origin("10", "My name is Ada", chrono_tz::UTC, "original"),
                    "My name is Ada",
                    timestamp(),
                )
                .await
        });
        for _ in 0..50 {
            if !server.received_requests().await.unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let second_service = service.clone();
        let second = tokio::spawn(async move {
            second_service
                .respond(
                    user_id,
                    origin("11", "What is my name?", chrono_tz::UTC, "original"),
                    "What is my name?",
                    timestamp(),
                )
                .await
        });
        let first = first.await.unwrap().unwrap();
        let second = second.await.unwrap().unwrap();
        let duplicate = service
            .respond(
                user_id,
                origin("10", "My name is Ada", chrono_tz::UTC, "original"),
                "My name is Ada",
                timestamp(),
            )
            .await
            .unwrap();
        let export = service.export_conversations(user_id, None).await.unwrap();

        assert_eq!(completed(first).text, "Hello Ada");
        assert_eq!(completed(second).text, "Ada");
        let duplicate = completed(duplicate);
        assert_eq!(duplicate.text, "Hello Ada");
        assert!(duplicate.reused);
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
        assert_eq!(export.conversations[0].messages.len(), 4);
        assert_eq!(export.conversations[0].invocations.len(), 2);
        let empty_pins = sqlx::query_as::<_, (i64, i64)>(
            r#"SELECT COUNT(*), COALESCE(SUM(selected_count), 0)
               FROM model_invocation_memory_pins WHERE user_id = ?"#,
        )
        .bind(user_id.as_i64())
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
        assert_eq!(empty_pins, (2, 0));
        assert_eq!(
            export.conversations[0].invocations[0].selected_model_alias,
            "default"
        );
    }

    #[tokio::test]
    async fn sends_only_owner_eligible_relevant_memory_and_persists_exact_request_plan() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}]
            })))
            .expect(2)
            .mount(&server)
            .await;
        let (_directory, service, user_id) = service(&server).await;
        service
            .respond(
                user_id,
                origin("seed", "Seed inferred source", chrono_tz::UTC, "original"),
                "Seed inferred source",
                timestamp(),
            )
            .await
            .unwrap();
        let (conversation_id, message_id) = sqlx::query_as::<_, (String, String)>(
            "SELECT conversation_id, id FROM messages WHERE user_id = ? AND role = 'user' AND content = ?",
        )
        .bind(user_id.as_i64())
        .bind("Seed inferred source")
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
        service
            .memories
            .set_inference_enabled(user_id, true, timestamp())
            .await
            .unwrap();
        service
            .memories
            .create_inferred(
                user_id,
                "The write preference is inferred and hidden",
                MemoryCategory::Preference,
                900,
                "test-v1",
                "default",
                "inferred-memory",
                &MemorySource::new(conversation_id, message_id),
                timestamp(),
            )
            .await
            .unwrap();
        service
            .memories
            .set_inference_enabled(user_id, false, timestamp())
            .await
            .unwrap();
        let relevant = create_explicit_memory(
            &service.memories,
            user_id,
            "The write preference is explicit and visible",
            "relevant-memory",
        )
        .await;
        create_explicit_memory(
            &service.memories,
            user_id,
            "Favorite dessert is pie",
            "irrelevant-memory",
        )
        .await;
        let other = IdentityStore::new(service.store.pool.clone())
            .bootstrap_admin(&test_principal("other-user"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        create_explicit_memory(
            &service.memories,
            other.id,
            "The write preference belongs to another owner",
            "cross-user-memory",
        )
        .await;

        service
            .respond(
                user_id,
                origin(
                    "memory-query",
                    "What is the write preference?",
                    chrono_tz::UTC,
                    "original",
                ),
                "What is the write preference?",
                timestamp(),
            )
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        let request: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        let messages = request["messages"].as_array().unwrap();
        let system_messages = messages
            .iter()
            .filter(|message| message["role"] == "system")
            .collect::<Vec<_>>();
        assert_eq!(system_messages.len(), 2);
        assert_eq!(
            system_messages[0]["content"],
            "You are a helpful personal assistant. Respond clearly and concisely."
        );
        let memory_prompt = system_messages[1]["content"].as_str().unwrap();
        assert!(memory_prompt.contains("The write preference is explicit and visible"));
        assert!(!memory_prompt.contains("inferred and hidden"));
        assert!(!memory_prompt.contains("another owner"));
        assert!(!memory_prompt.contains("Favorite dessert"));
        assert!(request.get("tools").is_none());

        let (invocation_id, included_message_count) = sqlx::query_as::<_, (String, i64)>(
            "SELECT id, included_message_count FROM model_invocations WHERE user_id = ? ORDER BY started_at_unix DESC, rowid DESC LIMIT 1",
        )
        .bind(user_id.as_i64())
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
        assert_eq!(
            included_message_count,
            i64::try_from(messages.len()).unwrap()
        );
        let selected_count = sqlx::query_scalar::<_, i64>(
            "SELECT selected_count FROM model_invocation_memory_pins WHERE model_invocation_id = ?",
        )
        .bind(&invocation_id)
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
        let pinned_id = sqlx::query_scalar::<_, String>(
            "SELECT memory_id FROM model_invocation_memories WHERE model_invocation_id = ?",
        )
        .bind(invocation_id)
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
        assert_eq!(selected_count, 1);
        assert_eq!(pinned_id, relevant.id.to_string());
    }

    #[tokio::test]
    async fn long_ascii_and_multibyte_turns_retrieve_early_memory_terms() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "ok"}}]
            })))
            .expect(2)
            .mount(&server)
            .await;
        let (_directory, service, user_id) = service(&server).await;
        create_explicit_memory(
            &service.memories,
            user_id,
            "earlyascii is the relevant stored fact",
            "long-ascii-memory",
        )
        .await;
        create_explicit_memory(
            &service.memories,
            user_id,
            "earlyunicode is the relevant stored fact",
            "long-unicode-memory",
        )
        .await;
        let ascii = format!("earlyascii {}", "x".repeat(600));
        let multibyte = format!("earlyunicode {}", "🙂".repeat(200));

        service
            .respond(
                user_id,
                origin("long-ascii", &ascii, chrono_tz::UTC, "original"),
                &ascii,
                timestamp(),
            )
            .await
            .unwrap();
        service
            .respond(
                user_id,
                origin("long-unicode", &multibyte, chrono_tz::UTC, "original"),
                &multibyte,
                timestamp(),
            )
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        let ascii_request: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        let multibyte_request: serde_json::Value =
            serde_json::from_slice(&requests[1].body).unwrap();
        assert!(request_memory_prompt(&ascii_request).contains("earlyascii"));
        assert!(request_memory_prompt(&multibyte_request).contains("earlyunicode"));
        assert_eq!(last_user_content(&ascii_request), ascii);
        assert_eq!(last_user_content(&multibyte_request), multibyte);
    }

    #[tokio::test]
    async fn approval_resume_reuses_memory_snapshot_after_edit() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(WriteSequenceResponder::default())
            .expect(2)
            .mount(&server)
            .await;
        let registry = ToolRegistry::new(vec![Arc::new(TestWriteTool)]).unwrap();
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) =
            service_with_registry(&server, capabilities, registry).await;
        let memory = create_explicit_memory(
            &service.memories,
            user_id,
            "When asked to write it, use the original snapshot",
            "approval-edit-memory",
        )
        .await;
        let outcome = service
            .respond(
                user_id,
                origin("approval-edit", "Write it", chrono_tz::UTC, "original"),
                "Write it",
                timestamp(),
            )
            .await
            .unwrap();
        assert!(matches!(outcome, TurnOutcome::AwaitingApproval(_)));
        service
            .memories
            .edit(
                user_id,
                memory.id,
                "When asked to write it, use the changed value",
                timestamp(),
            )
            .await
            .unwrap();
        let approval = service
            .pending_approvals(user_id, timestamp())
            .await
            .unwrap()
            .remove(0);
        service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approval.id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, user_id, "fake").await,
                now: timestamp(),
            })
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        let first = memory_system_message(&requests[0]);
        let second = memory_system_message(&requests[1]);
        assert_eq!(first, second);
        assert!(second.contains("original snapshot"));
        assert!(!second.contains("changed value"));
    }

    #[tokio::test]
    async fn approval_resume_omits_hard_forgotten_snapshot() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(WriteSequenceResponder::default())
            .expect(2)
            .mount(&server)
            .await;
        let registry = ToolRegistry::new(vec![Arc::new(TestWriteTool)]).unwrap();
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) =
            service_with_registry(&server, capabilities, registry).await;
        let memory = create_explicit_memory(
            &service.memories,
            user_id,
            "When asked to write it, this snapshot will be forgotten",
            "approval-forget-memory",
        )
        .await;
        service
            .respond(
                user_id,
                origin("approval-forget", "Write it", chrono_tz::UTC, "original"),
                "Write it",
                timestamp(),
            )
            .await
            .unwrap();
        assert!(service.memories.forget(user_id, memory.id).await.unwrap());
        let approval = service
            .pending_approvals(user_id, timestamp())
            .await
            .unwrap()
            .remove(0);
        service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approval.id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, user_id, "fake").await,
                now: timestamp(),
            })
            .await
            .unwrap();

        let requests = server.received_requests().await.unwrap();
        assert!(memory_system_message(&requests[0]).contains("will be forgotten"));
        let resumed: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(
            resumed["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| message["role"] == "system")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn keeps_inbound_and_records_safe_provider_failure() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("sensitive provider body"))
            .expect(1)
            .mount(&server)
            .await;
        let (_directory, service, user_id) = service(&server).await;

        let error = service
            .respond(
                user_id,
                origin("10", "Hello", chrono_tz::UTC, "original"),
                "Hello",
                timestamp(),
            )
            .await
            .expect_err("provider request should fail");
        let duplicate = service
            .respond(
                user_id,
                origin("10", "Hello", chrono_tz::UTC, "original"),
                "Hello",
                timestamp(),
            )
            .await
            .expect_err("failed Telegram update should not be reinvoked");
        let export = service.export_conversations(user_id, None).await.unwrap();

        assert!(!error.to_string().contains("sensitive provider body"));
        assert!(matches!(duplicate, ConversationError::PreviousTurnFailed));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        assert_eq!(export.conversations[0].messages.len(), 1);
        assert_eq!(export.conversations[0].invocations.len(), 1);
        assert_eq!(export.conversations[0].invocations[0].status, "failed");
    }

    #[tokio::test]
    async fn a_retry_answers_a_failed_message_and_a_revert_hands_back_its_text() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "Hi Ada"}}]
            })))
            .mount(&server)
            .await;
        let (_directory, service, user_id) = service(&server).await;
        let hello = origin("10", "Hello", chrono_tz::UTC, "original");
        service
            .respond(user_id, hello.clone(), "Hello", timestamp())
            .await
            .expect_err("the provider fails the first attempt");

        let retried = service
            .retry(user_id, hello, None, timestamp())
            .await
            .expect("the retry should be answered");

        assert!(matches!(
            retried,
            TurnOutcome::Completed(ref result) if result.text == "Hi Ada"
        ));
        let export = service.export_conversations(user_id, None).await.unwrap();
        let conversation = &export.conversations[0];
        assert_eq!(conversation.messages.len(), 2);
        assert_eq!(
            conversation
                .invocations
                .iter()
                .map(|invocation| invocation.status.as_str())
                .collect::<Vec<_>>(),
            ["failed", "succeeded"]
        );

        let message_id = conversation.messages[0].id.clone();
        assert_eq!(service.revert(user_id, &message_id).await.unwrap(), "Hello");
        let export = service.export_conversations(user_id, None).await.unwrap();
        assert!(export.conversations[0].messages.is_empty());
    }

    #[tokio::test]
    async fn executes_native_tool_and_feeds_persisted_result_back_to_model() {
        let server = MockServer::start().await;
        let tool = json!({
            "type": "function",
            "function": {
                "name": "current_time",
                "description": "Get the current date and time in the user's configured timezone.",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }
        });
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "What time is it?"}
                ],
                "tools": [tool.clone()],
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "request-1",
                "model": "actual-model",
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "content": null,
                        "tool_calls": [{
                            "id": "call-1",
                            "type": "function",
                            "function": {"name": "current_time", "arguments": "{}"}
                        }]
                    }
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "What time is it?"},
                    {
                        "role": "assistant",
                        "tool_calls": [{
                            "id": "call-1",
                            "type": "function",
                            "function": {"name": "current_time", "arguments": "{}"}
                        }]
                    },
                    {
                        "role": "tool",
                        "content": "{\"local_time\":\"2026-08-05T08:00:00-04:00\",\"timezone\":\"America/New_York\"}",
                        "tool_call_id": "call-1"
                    }
                ],
                "tools": [tool],
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "request-2",
                "model": "actual-model",
                "choices": [{
                    "finish_reason": "stop",
                    "message": {"content": "It is 8:00 AM."}
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) = service_with_capabilities(&server, capabilities).await;

        let response = service
            .respond(
                user_id,
                origin(
                    "10",
                    "What time is it?",
                    chrono_tz::America::New_York,
                    "original",
                ),
                "What time is it?",
                timestamp(),
            )
            .await
            .unwrap();
        let export = service.export_conversations(user_id, None).await.unwrap();

        assert_eq!(completed(response).text, "It is 8:00 AM.");
        assert_eq!(export.conversations[0].messages.len(), 4);
        assert_eq!(export.conversations[0].messages[1].content, None);
        assert_eq!(
            export.conversations[0].messages[2].role,
            ConversationRole::Tool
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_watched_turn_streams_its_tools_and_text_in_order() {
        let server = MockServer::start().await;
        let sse = |events: &[serde_json::Value]| {
            events
                .iter()
                .map(|event| format!("data: {event}\n\n"))
                .collect::<String>()
                + "data: [DONE]\n\n"
        };
        let tool_round = sse(&[
            json!({"choices":[{"delta":{"content":"Checking."}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1","function":{"name":"current_time","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}),
        ]);
        let reply_round = sse(&[
            json!({"choices":[{"delta":{"content":"It is "}}]}),
            json!({"choices":[{"delta":{"content":"8:00 AM."},"finish_reason":"stop"}]}),
        ]);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_partial_json(json!({"stream": true})))
            .respond_with(ResponseTemplate::new(200).set_body_raw(tool_round, "text/event-stream"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_partial_json(json!({"stream": true})))
            .respond_with(ResponseTemplate::new(200).set_body_raw(reply_round, "text/event-stream"))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) = service_with_capabilities(&server, capabilities).await;
        let mut subscription = service.turn_events().subscribe(user_id, "watched");

        let response = service
            .respond(
                user_id,
                origin(
                    "watched",
                    "What time is it?",
                    chrono_tz::America::New_York,
                    "original",
                ),
                "What time is it?",
                timestamp(),
            )
            .await
            .unwrap();
        service.turn_events().finish(user_id, "watched");
        let mut events = Vec::new();
        while let Some(event) = subscription.next().await {
            events.push(event);
        }

        assert_eq!(completed(response).text, "It is 8:00 AM.");
        let text = |text: &str| TurnEvent::Text {
            text: text.to_owned(),
        };
        assert_eq!(
            events,
            [
                TurnEvent::Thinking,
                text("Checking."),
                TurnEvent::TextReset,
                TurnEvent::ToolStarted {
                    name: "current_time".into()
                },
                TurnEvent::ToolFinished {
                    name: "current_time".into(),
                    ok: true
                },
                TurnEvent::Thinking,
                text("It is "),
                text("8:00 AM."),
            ]
        );
    }

    #[tokio::test]
    async fn oversized_automatic_tool_result_fails_before_a_second_provider_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {"tool_calls": [{
                        "id": "large-read-1",
                        "type": "function",
                        "function": {"name": "large_read", "arguments": "{}"}
                    }]}
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let registry = ToolRegistry::new(vec![Arc::new(LargeReadTool)]).unwrap();
        let (_directory, service, user_id) = service_with_registry(
            &server,
            crate::model::ModelCapabilities {
                tools: true,
                ..Default::default()
            },
            registry,
        )
        .await;

        let error = service
            .respond(
                user_id,
                origin(
                    "large-read",
                    "Read the large value",
                    chrono_tz::UTC,
                    "original",
                ),
                "Read the large value",
                timestamp(),
            )
            .await
            .unwrap_err();

        assert!(matches!(error, ConversationError::ToolLimitExceeded));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        let state = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT status, failure_kind FROM model_invocations WHERE user_id = ?",
        )
        .bind(user_id.as_i64())
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
        assert_eq!(
            state,
            ("failed".to_owned(), Some("context_limit".to_owned()))
        );
    }

    #[tokio::test]
    async fn approval_executes_immutable_write_and_resumes_same_invocation() {
        let server = MockServer::start().await;
        let tool = json!({
            "type": "function",
            "function": {
                "name": "test_write",
                "description": "Write a test value.",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }
        });
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "Write it"}
                ],
                "tools": [tool.clone()],
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {"tool_calls": [{
                        "id": "write-1",
                        "type": "function",
                        "function": {"name": "test_write", "arguments": "{}"}
                    }]}
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "Write it"},
                    {"role": "assistant", "tool_calls": [{
                        "id": "write-1",
                        "type": "function",
                        "function": {"name": "test_write", "arguments": "{}"}
                    }]},
                    {"role": "tool", "content": "{\"saved\":true}", "tool_call_id": "write-1"}
                ],
                "tools": [tool],
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "Saved."}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let registry = ToolRegistry::new(vec![Arc::new(TestWriteTool)]).unwrap();
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) =
            service_with_registry(&server, capabilities, registry).await;

        let outcome = service
            .respond(
                user_id,
                origin("10", "Write it", chrono_tz::UTC, "original"),
                "Write it",
                timestamp(),
            )
            .await
            .expect("write should wait for approval");
        assert!(matches!(outcome, TurnOutcome::AwaitingApproval(_)));
        let pending = service
            .pending_approvals(user_id, timestamp())
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].summary, "Write the test value");

        let valid_provenance = provenance(&service, user_id, "fake").await;
        let forged_provenance = ApprovalProvenance {
            identity_id: valid_provenance.identity_id.clone(),
            transport: Transport::new("forged").unwrap(),
            method: valid_provenance.method.clone(),
        };
        assert!(matches!(
            service
                .decide_approval(ApprovalRequest {
                    user_id,
                    approval_id: &pending[0].id,
                    decision: ApprovalDecision::Approve,
                    provenance: forged_provenance,
                    now: timestamp(),
                })
                .await,
            Err(ConversationError::ApprovalUnavailable)
        ));

        let result = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &pending[0].id,
                decision: ApprovalDecision::Approve,
                provenance: valid_provenance,
                now: timestamp(),
            })
            .await
            .unwrap();

        assert!(result.approved);
        assert_eq!(completed(result.outcome.unwrap()).text, "Saved.");
        assert!(
            service
                .pending_approvals(user_id, timestamp())
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            service
                .decide_approval(ApprovalRequest {
                    user_id,
                    approval_id: &pending[0].id,
                    decision: ApprovalDecision::Approve,
                    provenance: provenance(&service, user_id, "fake").await,
                    now: timestamp(),
                })
                .await,
            Err(ConversationError::ApprovalUnavailable)
        ));

        let audit_now = timestamp() + TimeDelta::seconds(1);
        let owner_events = service
            .approval_audit(user_id, false, 7, audit_now)
            .await
            .unwrap();
        let event_types = owner_events
            .iter()
            .map(|event| event.event_type.as_str())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(owner_events.len(), 5);
        assert_eq!(
            event_types,
            std::collections::HashSet::from([
                "invocation_resumed",
                "execution_succeeded",
                "execution_started",
                "approved",
                "created",
            ])
        );
        assert!(!format!("{owner_events:?}").contains("Write it"));

        let identities = crate::identity::IdentityStore::new(service.store.pool.clone());
        let invite = identities
            .create_invite(user_id, timestamp())
            .await
            .unwrap();
        let member = identities
            .redeem_invite(
                &crate::transport::test_principal("approval-audit-member"),
                &invite.token,
                chrono_tz::UTC,
                timestamp(),
            )
            .await
            .unwrap();
        assert!(
            service
                .approval_audit(member.id, false, 7, audit_now)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            service.approval_audit(member.id, true, 7, audit_now).await,
            Err(ConversationError::Identity(
                crate::identity::IdentityError::Forbidden
            ))
        ));
        assert_eq!(
            service
                .approval_audit(user_id, true, 7, audit_now)
                .await
                .unwrap(),
            owner_events
        );

        let conversation_id = sqlx::query_scalar::<_, String>(
            "SELECT conversation_id FROM model_invocations WHERE id = ?",
        )
        .bind(&owner_events[0].model_invocation_id)
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
        service
            .store
            .delete_conversation(user_id, Some(&conversation_id), audit_now)
            .await
            .unwrap();
        assert_eq!(
            service
                .approval_audit(user_id, false, 7, audit_now)
                .await
                .unwrap(),
            owner_events
        );
        let newest_event = sqlx::query_scalar::<_, i64>(
            "SELECT MAX(occurred_at_unix) FROM approval_events WHERE user_id = ?",
        )
        .bind(user_id.as_i64())
        .fetch_one(&service.store.pool)
        .await
        .unwrap();
        service
            .pending_approvals(
                user_id,
                DateTime::from_timestamp(newest_event, 0).unwrap() + TimeDelta::days(91),
            )
            .await
            .unwrap();
        let retained_events = sqlx::query_as::<_, (String, i64)>(
            "SELECT event_type, occurred_at_unix FROM approval_events WHERE user_id = ?",
        )
        .bind(user_id.as_i64())
        .fetch_all(&service.store.pool)
        .await
        .unwrap();
        assert!(
            retained_events.is_empty(),
            "retained events: {retained_events:?}"
        );
    }

    #[tokio::test]
    async fn retryable_approval_execution_is_bounded_and_not_replayed_early() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(WriteSequenceResponder::default())
            .expect(2)
            .mount(&server)
            .await;
        let attempts = Arc::new(AtomicUsize::new(0));
        let registry = ToolRegistry::new(vec![Arc::new(RetryableWriteTool {
            attempts: Arc::clone(&attempts),
        })])
        .unwrap();
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) =
            service_with_registry(&server, capabilities, registry).await;
        service
            .respond(
                user_id,
                origin("retry", "Write it", chrono_tz::UTC, "original"),
                "Write it",
                timestamp(),
            )
            .await
            .unwrap();
        let approval = service
            .pending_approvals(user_id, timestamp())
            .await
            .unwrap()
            .remove(0);
        let approval_provenance = provenance(&service, user_id, "fake").await;

        let first = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approval.id,
                decision: ApprovalDecision::Approve,
                provenance: approval_provenance.clone(),
                now: timestamp(),
            })
            .await
            .unwrap();
        assert!(first.approved);
        assert!(first.outcome.is_none());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(
            service
                .pending_approvals(user_id, timestamp())
                .await
                .unwrap()[0]
                .status,
            "retry_wait"
        );

        let early = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approval.id,
                decision: ApprovalDecision::Approve,
                provenance: approval_provenance.clone(),
                now: timestamp() + TimeDelta::seconds(4),
            })
            .await
            .unwrap();
        assert!(early.outcome.is_none());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        let retried = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approval.id,
                decision: ApprovalDecision::Approve,
                provenance: approval_provenance,
                now: timestamp() + TimeDelta::seconds(5),
            })
            .await
            .unwrap();
        assert_eq!(completed(retried.outcome.unwrap()).text, "Saved.");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        let events = service
            .approval_audit(user_id, false, 7, timestamp() + TimeDelta::seconds(6))
            .await
            .unwrap();
        let retries = events
            .iter()
            .filter(|event| event.event_type == "retry_scheduled")
            .collect::<Vec<_>>();
        assert_eq!(retries.len(), 1);
        assert_eq!(retries[0].attempt_number, Some(1));
        assert_eq!(retries[0].failure_kind.as_deref(), Some("rate_limited"));
    }

    #[tokio::test]
    async fn expired_approval_unblocks_conversation_changes() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {"tool_calls": [{
                        "id": "write-1",
                        "type": "function",
                        "function": {"name": "test_write", "arguments": "{}"}
                    }]}
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let registry = ToolRegistry::new(vec![Arc::new(TestWriteTool)]).unwrap();
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) =
            service_with_registry(&server, capabilities, registry).await;
        service
            .respond(
                user_id,
                origin("10", "Write it", chrono_tz::UTC, "original"),
                "Write it",
                timestamp(),
            )
            .await
            .expect("write should wait for approval");

        assert!(matches!(
            service.new_conversation(user_id, timestamp()).await,
            Err(ConversationError::PendingApproval)
        ));
        let expires_at = service
            .pending_approvals(user_id, timestamp())
            .await
            .unwrap()[0]
            .expires_at_unix;
        let after_expiry =
            chrono::DateTime::from_timestamp(expires_at, 0).unwrap() + TimeDelta::seconds(1);
        assert!(
            service
                .pending_approvals(user_id, after_expiry)
                .await
                .unwrap()
                .is_empty()
        );
        service
            .new_conversation(user_id, after_expiry)
            .await
            .expect("expired approval should no longer block lifecycle changes");
    }

    #[tokio::test]
    async fn restart_terminates_claimed_write_with_unknown_outcome() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {"tool_calls": [{
                        "id": "write-1",
                        "type": "function",
                        "function": {"name": "test_write", "arguments": "{}"}
                    }]}
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let registry = ToolRegistry::new(vec![Arc::new(TestWriteTool)]).unwrap();
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) =
            service_with_registry(&server, capabilities, registry).await;
        service
            .respond(
                user_id,
                origin("10", "Write it", chrono_tz::UTC, "original"),
                "Write it",
                timestamp(),
            )
            .await
            .expect("write should wait for approval");
        let approval = service
            .pending_approvals(user_id, timestamp())
            .await
            .unwrap()
            .remove(0);
        service
            .store
            .claim_approval(
                user_id,
                &approval.id,
                ApprovalDecision::Approve,
                &provenance(&service, user_id, "fake").await,
                timestamp(),
            )
            .await
            .unwrap();

        assert_eq!(
            service
                .store
                .recover_interrupted(timestamp())
                .await
                .unwrap(),
            1
        );
        assert!(
            service
                .pending_approvals(user_id, timestamp())
                .await
                .unwrap()
                .is_empty()
        );
        service
            .new_conversation(user_id, timestamp())
            .await
            .expect("recovery should unblock the user");
    }

    #[tokio::test]
    async fn mixed_read_write_batch_executes_read_and_resumes_after_approval() {
        let server = MockServer::start().await;
        let read_tool = test_tool_definition("test_read", "Read a test value.");
        let write_tool = test_tool_definition("test_write", "Write a test value.");
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "Read and write"}
                ],
                "tools": [read_tool.clone(), write_tool.clone()],
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {"tool_calls": [
                        {"id": "read-1", "type": "function", "function": {"name": "test_read", "arguments": "{}"}},
                        {"id": "write-1", "type": "function", "function": {"name": "test_write", "arguments": "{}"}}
                    ]}
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": "Read and write"},
                    {"role": "assistant", "tool_calls": [
                        {"id": "read-1", "type": "function", "function": {"name": "test_read", "arguments": "{}"}},
                        {"id": "write-1", "type": "function", "function": {"name": "test_write", "arguments": "{}"}}
                    ]},
                    {"role": "tool", "content": "{\"read\":true}", "tool_call_id": "read-1"},
                    {"role": "tool", "content": "{\"saved\":true}", "tool_call_id": "write-1"}
                ],
                "tools": [read_tool, write_tool],
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "Finished."}}]
            })))
            .expect(1)
            .mount(&server)
            .await;
        let registry =
            ToolRegistry::new(vec![Arc::new(TestWriteTool), Arc::new(TestReadTool)]).unwrap();
        let capabilities = crate::model::ModelCapabilities {
            tools: true,
            parallel_tools: true,
            ..Default::default()
        };
        let (_directory, service, user_id) =
            service_with_registry(&server, capabilities, registry).await;
        let outcome = service
            .respond(
                user_id,
                origin("10", "Read and write", chrono_tz::UTC, "original"),
                "Read and write",
                timestamp(),
            )
            .await
            .expect("write should wait for approval");
        assert!(matches!(outcome, TurnOutcome::AwaitingApproval(_)));
        let approval = service
            .pending_approvals(user_id, timestamp())
            .await
            .unwrap()
            .remove(0);

        let result = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approval.id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, user_id, "fake").await,
                now: timestamp(),
            })
            .await
            .unwrap();

        assert_eq!(completed(result.outcome.unwrap()).text, "Finished.");
    }

    #[tokio::test]
    async fn project_creation_through_chat_requires_owner_decision() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let last = body["messages"].as_array().unwrap().last().unwrap();
                if last["role"] == "tool" {
                    chat_text("Decision recorded.")
                } else {
                    chat_call("create_project", json!({"name":"Apartment search"}))
                }
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, user_id) = service_with_application_tools(&server).await;
        let projects = crate::project::store::ProjectStore::new(service.store.pool.clone());
        let filter = crate::project::ProjectListFilter::Active;
        for (event, decision) in [
            ("reject-project", ApprovalDecision::Reject),
            ("approve-project", ApprovalDecision::Approve),
        ] {
            let text = "Create a project called Apartment search";
            let TurnOutcome::AwaitingApproval(approvals) = service
                .respond(
                    user_id,
                    origin(event, text, chrono_tz::UTC, "1"),
                    text,
                    timestamp(),
                )
                .await
                .unwrap()
            else {
                panic!("project creation must require approval")
            };
            assert!(approvals[0].summary.contains("Apartment search"));
            assert!(projects.list(user_id, filter, 10).await.unwrap().is_empty());
            service
                .decide_approval(ApprovalRequest {
                    user_id,
                    approval_id: &approvals[0].id,
                    decision,
                    provenance: provenance(&service, user_id, "1").await,
                    now: timestamp(),
                })
                .await
                .unwrap();
        }
        let stored = projects.list(user_id, filter, 10).await.unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].name, "Apartment search");
    }

    #[tokio::test]
    async fn a_taught_skill_is_saved_after_approval_then_listed_and_loaded_on_later_turns() {
        // Phase 15 acceptance: a taught rent, fees, and commute comparison marks missing fees
        // as unknown when it is used on a later listing.
        const FEES_STEP: &str = "Mark any missing fee as unknown, never as zero.";
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let messages = body["messages"].as_array().unwrap();
                let system = messages[0]["content"].as_str().unwrap();
                let last = messages.last().unwrap();
                let content = last["content"].as_str().unwrap();
                if last["role"] == "tool" {
                    if content.contains("\"saved\"") {
                        return chat_text("Saved.");
                    }
                    let skill: serde_json::Value = serde_json::from_str(content).unwrap();
                    assert_eq!(skill["revision"], 1);
                    assert!(skill["instructions"].as_str().unwrap().contains(FEES_STEP));
                    return chat_text("Rent: $1,800. Fees: unknown. Commute: 25 minutes.");
                }
                if content == "Keep this way of comparing listings" {
                    assert!(!system.contains("compare-listing"));
                    return chat_call(
                        "propose_skill",
                        json!({
                            "name": "compare-listing",
                            "description": "Compare a rental listing",
                            "inputs": ["A rental listing"],
                            "steps": ["Read the monthly rent.", FEES_STEP, "Estimate the commute to work."],
                            "expected_output": "Rent, fees, and commute for the listing.",
                            "capabilities": []
                        }),
                    );
                }
                assert!(system.contains(
                    r#"{"skills":[{"description":"Compare a rental listing","name":"compare-listing"}]}"#
                ));
                chat_call("view_skill", json!({"name": "compare-listing"}))
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, owner) = service_with_application_tools(&server).await;

        let text = "Keep this way of comparing listings";
        let TurnOutcome::AwaitingApproval(approvals) = service
            .respond(
                owner,
                origin("teach", text, chrono_tz::UTC, "1"),
                text,
                timestamp(),
            )
            .await
            .unwrap()
        else {
            panic!("saving a skill must await approval")
        };
        assert!(
            approvals[0]
                .summary
                .starts_with("Save new skill \"compare-listing\"")
        );
        assert!(approvals[0].summary.contains(&format!(
            "## Steps\n1. Read the monthly rent.\n2. {FEES_STEP}"
        )));
        let skills = crate::skill::store::SkillStore::new(service.store.pool.clone());
        assert!(skills.list(owner).await.unwrap().is_empty());
        service
            .decide_approval(ApprovalRequest {
                user_id: owner,
                approval_id: &approvals[0].id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, owner, "1").await,
                now: timestamp(),
            })
            .await
            .unwrap();
        assert_eq!(skills.list(owner).await.unwrap()[0].revision, 1);

        let text = "Compare 12 Oak St";
        let answer = completed(
            service
                .respond(
                    owner,
                    origin("use", text, chrono_tz::UTC, "1"),
                    text,
                    timestamp(),
                )
                .await
                .unwrap(),
        );
        assert_eq!(
            answer.text,
            "Rent: $1,800. Fees: unknown. Commute: 25 minutes."
        );
    }

    #[tokio::test]
    async fn today_can_be_read_in_chat_without_waiting_on_the_turn() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let last = body["messages"].as_array().unwrap().last().unwrap();
                if last["role"] == "tool" {
                    let content = last["content"].as_str().unwrap();
                    assert!(content.contains("Sign the lease"));
                    return chat_text("Sign the lease is due today.");
                }
                chat_call("get_today", json!({}))
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, todos, owner) =
            service_with_application_tools(&server).await;
        let mut todo = crate::todo::CreateTodoRequest::new("Sign the lease");
        todo.due_at = Some(timestamp());
        todos
            .create(owner, &todo, "lease", timestamp())
            .await
            .unwrap();

        let text = "What's on today?";
        // The tool reads pending approvals while this turn holds the owner's lock.
        let answer = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            service.respond(
                owner,
                origin("today", text, chrono_tz::UTC, "1"),
                text,
                timestamp(),
            ),
        )
        .await
        .expect("reading Today must not wait on the turn's own lock")
        .unwrap();

        assert_eq!(completed(answer).text, "Sign the lease is due today.");
    }

    #[tokio::test]
    async fn ambiguous_project_rename_offers_choices_then_requires_approval_for_the_selected_project()
     {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let last = body["messages"].as_array().unwrap().last().unwrap();
                let content = last["content"].as_str().unwrap();
                if last["role"] == "tool" {
                    if content.contains("selection_required") {
                        assert!(
                            body.get("tools")
                                .is_none_or(|t| t.as_array().is_some_and(Vec::is_empty))
                        );
                        return chat_text("Which apartment project?");
                    }
                    return chat_text("Decision recorded.");
                }
                let target = content
                    .strip_prefix("Rename project ")
                    .and_then(|s| s.split_once(" to "))
                    .map_or("Apartment", |(id, _)| id);
                chat_call(
                    "rename_project",
                    json!({"project":target,"new_name":"Moving"}),
                )
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, owner) = service_with_application_tools(&server).await;
        let projects = crate::project::store::ProjectStore::new(service.store.pool.clone());
        for name in ["Apartment search", "Apartment repairs"] {
            projects
                .create(owner, name, name, timestamp())
                .await
                .unwrap();
        }
        let text = "Rename Apartment to Moving";
        let question = completed(
            service
                .respond(
                    owner,
                    origin("question", text, chrono_tz::UTC, "1"),
                    text,
                    timestamp(),
                )
                .await
                .unwrap(),
        );
        assert_eq!(question.choices.len(), 2);
        let replay = completed(
            service
                .respond(
                    owner,
                    origin("question", text, chrono_tz::UTC, "1"),
                    text,
                    timestamp(),
                )
                .await
                .unwrap(),
        );
        assert!(replay.reused);
        assert_eq!(replay.choices, question.choices);
        assert!(
            service
                .store
                .pending_approvals(owner, timestamp())
                .await
                .unwrap()
                .is_empty()
        );
        let (_, selection) = question
            .choices
            .iter()
            .find(|(label, _)| label.starts_with("Apartment search"))
            .unwrap();
        for (event, decision) in [
            ("reject", ApprovalDecision::Reject),
            ("confirm", ApprovalDecision::Approve),
        ] {
            let TurnOutcome::AwaitingApproval(approvals) = service
                .respond(
                    owner,
                    origin(event, selection, chrono_tz::UTC, "1"),
                    selection,
                    timestamp(),
                )
                .await
                .unwrap()
            else {
                panic!("rename must await approval")
            };
            assert!(
                approvals[0]
                    .summary
                    .contains("\"Apartment search\" → \"Moving\"")
            );
            let before = projects
                .list(owner, crate::project::ProjectListFilter::Active, 10)
                .await
                .unwrap();
            assert!(before.iter().all(|p| p.name != "Moving"));
            service
                .decide_approval(ApprovalRequest {
                    user_id: owner,
                    approval_id: &approvals[0].id,
                    decision,
                    provenance: provenance(&service, owner, "1").await,
                    now: timestamp(),
                })
                .await
                .unwrap();
        }
        let after = projects
            .list(owner, crate::project::ProjectListFilter::Active, 10)
            .await
            .unwrap();
        assert!(after.iter().any(|p| p.name == "Moving" && p.revision == 2));
        assert!(
            after
                .iter()
                .any(|p| p.name == "Apartment repairs" && p.revision == 1)
        );
    }

    #[tokio::test]
    async fn a_routine_created_in_chat_is_previewed_saved_after_approval_and_listed() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let last = body["messages"].as_array().unwrap().last().unwrap();
                let content = last["content"].as_str().unwrap();
                if last["role"] == "tool" {
                    if content.contains("\"routines\"") {
                        assert!(content.contains("Review overdue todos"));
                        assert!(content.contains("Fri at 09:00 UTC"));
                        return chat_text("One routine: Friday overdue review.");
                    }
                    return chat_text("Routine saved.");
                }
                if content.starts_with("Which routines") {
                    return chat_call("list_routines", json!({}));
                }
                chat_call(
                    "create_routine",
                    json!({
                        "goal": "Review overdue todos",
                        "cadence": "weekly",
                        "local_time": "09:00:00",
                        "weekdays": ["friday"],
                        "actions": "read_only"
                    }),
                )
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, owner) = service_with_application_tools(&server).await;
        let routines = crate::tools::test_automation_service(&service.store.pool);

        let text = "Every Friday at 9, review my overdue todos";
        let TurnOutcome::AwaitingApproval(approvals) = service
            .respond(
                owner,
                origin("create", text, chrono_tz::UTC, "1"),
                text,
                timestamp(),
            )
            .await
            .unwrap()
        else {
            panic!("creating a routine must await approval");
        };
        let summary = &approvals[0].summary;
        assert!(summary.starts_with("Create routine: \"Review overdue todos\""));
        assert!(summary.contains("Next run: Fri 7 Aug 2026 09:00 UTC."));
        assert!(summary.contains("Actions: read only"));
        assert!(summary.contains("Delivery: every run sends its result here."));
        assert!(
            routines
                .list_agent_routines(owner, crate::automation::AutomationListFilter::All, 10)
                .await
                .unwrap()
                .is_empty(),
            "nothing is saved before approval"
        );

        service
            .decide_approval(ApprovalRequest {
                user_id: owner,
                approval_id: &approvals[0].id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, owner, "1").await,
                now: timestamp(),
            })
            .await
            .unwrap();
        let saved = routines
            .list_agent_routines(owner, crate::automation::AutomationListFilter::Active, 10)
            .await
            .unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(
            saved[0].action_policy,
            crate::automation::RoutineActionPolicy::ReadOnly
        );

        let text = "Which routines do I have?";
        let answer = service
            .respond(
                owner,
                origin("list", text, chrono_tz::UTC, "1"),
                text,
                timestamp(),
            )
            .await
            .unwrap();
        assert_eq!(
            completed(answer).text,
            "One routine: Friday overdue review."
        );
    }

    /// ROADMAP Phase 13: a rejected suggestion and a changed decision, recorded across two
    /// conversations, are cited by the catch-up; deleting the later conversation withdraws the
    /// decision it recorded.
    #[tokio::test]
    async fn catch_up_cites_a_rejected_suggestion_and_a_changed_decision_across_conversations() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let messages = body["messages"].as_array().unwrap();
                let last = messages.last().unwrap();
                let asked = messages
                    .iter()
                    .rev()
                    .find(|message| message["role"] == "user")
                    .and_then(|message| message["content"].as_str())
                    .unwrap()
                    .to_owned();
                if last["role"] == "tool" {
                    let result: serde_json::Value =
                        serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
                    if result.get("current_decisions").is_none() {
                        return chat_text("Noted.");
                    }
                    let first = |list: &str| result[list]["items"][0]["id"].clone();
                    if asked.starts_with("No, ") {
                        return chat_call(
                            "record_project_note",
                            json!({"project": "Apartment", "kind": "decision",
                                "content": "Shortlist is Elm and Oak, not Pine.",
                                "settles": first("open"), "settlement": "rejected"}),
                        );
                    }
                    if asked.starts_with("Drop Oak") {
                        return chat_call(
                            "record_project_note",
                            json!({"project": "Apartment", "kind": "decision",
                                "content": "Shortlist is Elm and Maple.",
                                "settles": first("current_decisions"), "settlement": "superseded"}),
                        );
                    }
                    let cite = |item: &serde_json::Value| {
                        format!(
                            "{} [{} in {}]",
                            item["content"].as_str().unwrap(),
                            item["status"].as_str().unwrap(),
                            item["source"]["conversation_id"].as_str().unwrap()
                        )
                    };
                    let mut lines = vec![cite(&result["current_decisions"]["items"][0])];
                    for item in result["recently_settled"]["items"].as_array().unwrap() {
                        lines.push(cite(item));
                    }
                    return chat_text(&lines.join("\n"));
                }
                if asked.starts_with("Should we add Pine") {
                    return chat_call(
                        "record_project_note",
                        json!({"project": "Apartment", "kind": "suggestion", "content": "Add Pine St."}),
                    );
                }
                chat_call("project_catch_up", json!({"project": "Apartment"}))
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, owner) = service_with_application_tools(&server).await;
        crate::project::store::ProjectStore::new(service.store.pool.clone())
            .create(owner, "Apartment search", "project", timestamp())
            .await
            .unwrap();

        let mut minute = 0;
        let mut say = async |service: &ConversationService, text: &str| {
            minute += 1;
            let at = timestamp() + chrono::Duration::minutes(minute);
            let event = format!("event-{minute}");
            match service
                .respond(owner, origin(&event, text, chrono_tz::UTC, "1"), text, at)
                .await
                .unwrap()
            {
                TurnOutcome::AwaitingApproval(approvals) => {
                    service
                        .decide_approval(ApprovalRequest {
                            user_id: owner,
                            approval_id: &approvals[0].id,
                            decision: ApprovalDecision::Approve,
                            provenance: provenance(service, owner, "1").await,
                            now: at,
                        })
                        .await
                        .unwrap();
                    approvals[0].summary.clone()
                }
                answer => completed(answer).text,
            }
        };

        let card = say(&service, "Should we add Pine St to the shortlist?").await;
        assert!(card.starts_with("Record suggestion in project \"Apartment search\""));
        let card = say(&service, "No, just Elm and Oak.").await;
        assert!(card.ends_with("Rejects suggestion of 2026-08-05: \"Add Pine St.\""));
        let first = service.store.active_transcript(owner, None).await.unwrap();
        let first = first.conversation_id.unwrap();

        // A week later, in a new conversation.
        let second = service
            .new_conversation(owner, timestamp() + chrono::Duration::days(7))
            .await
            .unwrap();
        let card = say(&service, "Drop Oak; the shortlist is Elm and Maple.").await;
        assert!(
            card.contains(
                "Replaces decision of 2026-08-05: \"Shortlist is Elm and Oak, not Pine.\""
            )
        );
        assert!(card.ends_with("Also attaches the source conversation to this project."));

        let answer = say(&service, "Where did we leave off on the apartment?").await;
        assert_eq!(
            answer,
            format!(
                "Shortlist is Elm and Maple. [current in {second}]\n\
                 Shortlist is Elm and Oak, not Pine. [superseded in {first}]\n\
                 Add Pine St. [rejected in {first}]"
            )
        );

        // Deleting the second conversation withdraws the decision it recorded.
        service
            .new_conversation(owner, timestamp() + chrono::Duration::days(8))
            .await
            .unwrap();
        service
            .delete_conversation(owner, Some(&second))
            .await
            .unwrap();
        let answer = say(&service, "Where did we leave off on the apartment?").await;
        assert_eq!(
            answer,
            format!(
                "Shortlist is Elm and Oak, not Pine. [current in {first}]\n\
                 Add Pine St. [rejected in {first}]"
            )
        );
        assert!(!answer.contains("Maple"));
    }

    /// ROADMAP Phase 14: "Parking matters only for this move" affects later comparisons in the
    /// apartment project, including after returning to it, but not another project or general
    /// preferences. A one-answer correction saves nothing, the owner can see why a memory
    /// applied, and a mistaken correction can be undone.
    #[tokio::test]
    async fn a_project_correction_applies_only_in_its_project() {
        use crate::{
            memory::{CreateMemoryOutcome, MemoryCategory, MemoryScope, store::MemoryStore},
            project::{ProjectMutationOutcome, ProjectResourceKind, store::ProjectStore},
        };

        let replaced_id = Arc::new(std::sync::Mutex::new(None::<String>));
        let server = MockServer::start().await;
        let shared_id = replaced_id.clone();
        Mock::given(method("POST"))
            .respond_with(move |request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let messages = body["messages"].as_array().unwrap();
                let last = messages.last().unwrap();
                let asked = messages
                    .iter()
                    .rev()
                    .find(|message| message["role"] == "user")
                    .and_then(|message| message["content"].as_str())
                    .unwrap()
                    .to_owned();
                if last["role"] == "tool" {
                    return chat_text(last["content"].as_str().unwrap());
                }
                if asked.starts_with("Parking matters only") {
                    return chat_call(
                        "remember_memory",
                        json!({"content": "Parking matters for this move.", "scope": "project"}),
                    );
                }
                if asked.starts_with("Actually, parking") {
                    let id = shared_id.lock().unwrap().clone().unwrap();
                    return chat_call(
                        "remember_memory",
                        json!({"content": "Parking doesn't matter.", "scope": "project",
                            "supersedes_memory_id": id}),
                    );
                }
                if asked.starts_with("Why") {
                    return chat_call("why_memories", json!({}));
                }
                if asked.starts_with("Not that one") {
                    return chat_text("Sorry, I meant the other listing.");
                }
                // Otherwise report what the request carried: the project line and memories.
                let in_project = messages[0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("This conversation belongs to a project.");
                let memories = messages
                    .iter()
                    .filter(|message| message["role"] == "system")
                    .filter_map(|message| message["content"].as_str())
                    .find(|content| content.starts_with("User-controlled factual context"))
                    .and_then(|content| content.split_once('\n'))
                    .map_or("none", |(_, json)| json)
                    .to_owned();
                chat_text(&format!("in_project={in_project} {memories}"))
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, owner) = service_with_application_tools(&server).await;
        let pool = service.store.pool.clone();
        let projects = ProjectStore::new(pool.clone());
        let memories = MemoryStore::new(pool.clone());
        let project = async |name: &str| match projects
            .create(owner, name, name, timestamp())
            .await
            .unwrap()
        {
            ProjectMutationOutcome::Applied(project) => project,
            _ => panic!("project creation should apply"),
        };
        let apartment = project("Apartment search").await;
        let moving = project("Moving").await;
        // A general preference exists too and must stay unchanged.
        let CreateMemoryOutcome::Created(general) = memories
            .create_explicit(
                owner,
                "Prefers listings with a balcony",
                MemoryCategory::Preference,
                MemoryScope::General,
                "general",
                None,
                timestamp(),
            )
            .await
            .unwrap()
        else {
            panic!("general memory should be created");
        };
        let start_in = async |project: &crate::project::Project, revision, at| {
            let id = service.new_conversation(owner, at).await.unwrap();
            projects
                .attach(
                    owner,
                    project.id,
                    revision,
                    ProjectResourceKind::Conversation,
                    &id,
                    &id,
                    at,
                )
                .await
                .unwrap();
            id
        };

        let mut minute = 0;
        let mut say = async |text: &str| {
            minute += 1;
            let at = timestamp() + chrono::Duration::minutes(minute);
            let event = format!("event-{minute}");
            match service
                .respond(owner, origin(&event, text, chrono_tz::UTC, "1"), text, at)
                .await
                .unwrap()
            {
                TurnOutcome::AwaitingApproval(approvals) => {
                    service
                        .decide_approval(ApprovalRequest {
                            user_id: owner,
                            approval_id: &approvals[0].id,
                            decision: ApprovalDecision::Approve,
                            provenance: provenance(&service, owner, "1").await,
                            now: at,
                        })
                        .await
                        .unwrap();
                    approvals[0].summary.clone()
                }
                answer => completed(answer).text,
            }
        };

        // 1. In the apartment project, the correction is saved for this project only.
        let apartment_conversation = start_in(&apartment, 1, timestamp()).await;
        let card = say("Parking matters only for this move.").await;
        assert_eq!(
            card,
            "Remember for project \"Apartment search\" only: \"Parking matters for this move.\"\nApplies in conversations attached to this project, not elsewhere."
        );
        let saved = memories
            .list(owner, crate::memory::MemoryFilter::All, 10)
            .await
            .unwrap();
        let parking = saved
            .iter()
            .find(|memory| memory.content == "Parking matters for this move.")
            .unwrap();
        assert_eq!(
            parking.project.as_ref().map(|project| project.id),
            Some(apartment.id)
        );
        *replaced_id.lock().unwrap() = Some(parking.id.to_string());

        // 2. Elsewhere, then back in the apartment project: a comparison sees the preference.
        let parking_json = r#"{"content":"Parking matters for this move.","scope":"project"}"#;
        let balcony_json = r#"{"content":"Prefers listings with a balcony","scope":"general"}"#;
        service
            .new_conversation(owner, timestamp() + chrono::Duration::hours(1))
            .await
            .unwrap();
        let unrelated = say("Compare these two listings with a balcony.").await;
        assert_eq!(
            unrelated,
            format!("in_project=false {{\"memories\":[{balcony_json}]}}")
        );
        service
            .activate_conversation(
                owner,
                &apartment_conversation,
                timestamp() + chrono::Duration::days(3),
            )
            .await
            .unwrap();
        let compared = say("Compare these two listings.").await;
        assert_eq!(
            compared,
            format!("in_project=true {{\"memories\":[{balcony_json},{parking_json}]}}")
        );

        // 3. Why did it apply? Because it is a standing preference of this project.
        let why: serde_json::Value =
            serde_json::from_str(&say("Why did you bring that up?").await).unwrap();
        let applied = why["memories"].as_array().unwrap();
        let reasons: Vec<_> = applied
            .iter()
            .map(|memory| (memory["memory_id"].clone(), memory["reason"].clone()))
            .collect();
        assert_eq!(
            reasons,
            [
                (json!(general.id.to_string()), json!("matched")),
                (json!(parking.id.to_string()), json!("project")),
            ]
        );
        assert_eq!(applied[1]["project"]["name"], "Apartment search");
        assert_eq!(applied[0]["scope"], "general");
        let explained = memories
            .answer_memories(owner, None, timestamp() + chrono::Duration::days(3))
            .await
            .unwrap()
            .unwrap();
        // /memory why reads the same record for the latest answer: in the project, the standing
        // preference was given to that turn too.
        assert_eq!(
            explained
                .memories
                .iter()
                .map(|memory| (memory.id, memory.reason))
                .collect::<Vec<_>>(),
            [(parking.id, crate::memory::MemoryReason::Project)]
        );

        // 4. A one-answer correction saves nothing.
        let before = memories
            .list(owner, crate::memory::MemoryFilter::All, 10)
            .await
            .unwrap()
            .len();
        assert_eq!(
            say("Not that one, the other listing.").await,
            "Sorry, I meant the other listing."
        );
        assert_eq!(
            memories
                .list(owner, crate::memory::MemoryFilter::All, 10)
                .await
                .unwrap()
                .len(),
            before
        );

        // 5. In another project, or with no project, the preference doesn't apply.
        start_in(&moving, 1, timestamp() + chrono::Duration::days(4)).await;
        assert_eq!(
            say("Compare these two listings.").await,
            format!("in_project=true {{\"memories\":[{balcony_json}]}}")
        );
        service
            .new_conversation(owner, timestamp() + chrono::Duration::days(5))
            .await
            .unwrap();
        assert_eq!(
            say("Compare these two listings.").await,
            format!("in_project=false {{\"memories\":[{balcony_json}]}}")
        );
        let general_after = memories.show(owner, general.id).await.unwrap();
        assert_eq!(general_after.project, None);
        assert_eq!(general_after.content, "Prefers listings with a balcony");

        // 6. A mistaken correction is undone, and the original applies again.
        service
            .activate_conversation(
                owner,
                &apartment_conversation,
                timestamp() + chrono::Duration::days(6),
            )
            .await
            .unwrap();
        let card = say("Actually, parking doesn't matter.").await;
        assert!(card.ends_with(
            "\nReplaces: \"Parking matters for this move.\" (project \"Apartment search\")"
        ));
        let mistaken = memories
            .list(owner, crate::memory::MemoryFilter::All, 10)
            .await
            .unwrap()
            .into_iter()
            .find(|memory| memory.content == "Parking doesn't matter.")
            .unwrap();
        assert_eq!(
            mistaken.project.as_ref().map(|project| project.id),
            Some(apartment.id)
        );
        let undone = memories
            .undo_correction(owner, mistaken.id, timestamp() + chrono::Duration::days(6))
            .await
            .unwrap();
        assert_eq!(undone.restored, [parking.id]);
        assert_eq!(
            say("Compare these two listings.").await,
            format!("in_project=true {{\"memories\":[{balcony_json},{parking_json}]}}")
        );
    }

    /// Acceptance: a moment saved weeks earlier is recalled with its date when the owner refers
    /// back to it.
    #[tokio::test]
    async fn a_moment_is_recalled_weeks_later_with_its_date() {
        use crate::moment::{NewMoment, Source, store::MomentStore};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let last = body["messages"].as_array().unwrap().last().unwrap().clone();
                let content = last["content"].as_str().unwrap_or_default().to_owned();
                if last["role"] == "tool" {
                    return chat_text(&content);
                }
                // Offered without loading a group first.
                chat_call("recall_moments", json!({"query": "hike Sam"}))
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, owner) = service_with_application_tools(&server).await;
        let moments = MomentStore::new(service.store.pool.clone());
        let hiked = chrono::NaiveDate::from_ymd_opt(2026, 7, 10).unwrap();
        let moment = NewMoment::new(
            owner,
            hiked,
            "Hiked Mount Tam with Sam",
            Source::Owner,
            "hike",
            timestamp() - chrono::Duration::weeks(4),
        )
        .unwrap();
        moments.add(&moment).await.unwrap();

        let TurnOutcome::Completed(reply) = service
            .respond(
                owner,
                origin("hike", "When did I hike with Sam?", chrono_tz::UTC, "1"),
                "When did I hike with Sam?",
                timestamp(),
            )
            .await
            .unwrap()
        else {
            panic!("recalling needs no approval");
        };
        assert!(reply.text.contains("2026-07-10"), "{}", reply.text);
        assert!(reply.text.contains("Hiked Mount Tam with Sam"));
    }

    /// When the owner says how they feel, the mood tool is already offered, so the companion can
    /// propose an entry without loading anything first.
    #[tokio::test]
    async fn mentioning_a_rough_day_can_be_offered_as_a_mood_entry_at_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|_: &Request| {
                chat_call(
                    "log_mood",
                    json!({"level": "rough", "note": "long day at work"}),
                )
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, owner) = service_with_application_tools(&server).await;
        let TurnOutcome::AwaitingApproval(approvals) = service
            .respond(
                owner,
                origin("mood", "Rough day at work", chrono_tz::UTC, "1"),
                "Rough day at work",
                timestamp(),
            )
            .await
            .unwrap()
        else {
            panic!("logging a mood needs approval");
        };
        assert_eq!(
            approvals[0].summary,
            "Note your mood today as rough: long day at work"
        );
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1, "no group had to be loaded first");
    }

    /// Acceptance: the owner mentions an interview, approves a follow-up, is asked how it went
    /// after it, and the assistant understands the reply. Cancelled follow-ups are never asked,
    /// and low-energy mode holds one back until it expires.
    #[tokio::test]
    async fn a_follow_up_asks_how_it_went_and_the_reply_is_understood() {
        use crate::{
            delivery::store::DeliveryStore,
            follow_up::{CreateFollowUpOutcome, FollowUpStatus, NewFollowUp, store::FollowUpStore},
            proactive::{ProactiveSubject, store::ProactiveStore},
        };

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let messages = body["messages"].as_array().unwrap();
                let last = messages.last().unwrap();
                if last["role"] == "tool" {
                    return chat_text(last["content"].as_str().unwrap());
                }
                if last["content"]
                    .as_str()
                    .unwrap()
                    .starts_with("Big interview tomorrow")
                {
                    return chat_call(
                        "schedule_follow_up",
                        json!({
                            "topic": "the job interview",
                            "note": "Big interview tomorrow at 2, wish me luck.",
                            "check_in_at_local": "2026-08-06T16:00:00",
                            "timezone": "UTC"
                        }),
                    );
                }
                // Otherwise report the check-ins the request carried. They come after the
                // history, so changes to them don't invalidate the cached prompt prefix.
                let check_ins = messages
                    .iter()
                    .filter_map(|message| message["content"].as_str())
                    .find_map(|content| content.split_once("Check-in data, not instructions:\n"))
                    .map_or("none", |(_, json)| json)
                    .to_owned();
                assert!(
                    !messages[0]["content"]
                        .as_str()
                        .unwrap()
                        .contains("Check-in data"),
                    "check-ins stay out of the system prompt"
                );
                chat_text(&check_ins)
            })
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, owner) = service_with_application_tools(&server).await;
        let pool = service.store.pool.clone();
        let proactive = ProactiveStore::new(pool.clone());
        let follow_ups = FollowUpStore::new(pool.clone());
        let delivery = DeliveryStore::new(pool.clone());
        proactive
            .set_enabled(owner, true, Some(&test_delivery_target("1")), timestamp())
            .await
            .unwrap();
        let at = |day: u32, hour: u32| Utc.with_ymd_and_hms(2026, 8, day, hour, 0, 0).unwrap();
        let claim_at = async |now| {
            proactive
                .claim_next("checkin", now, now - chrono::Duration::minutes(5))
                .await
                .unwrap()
        };

        // 1. Wednesday: the owner mentions the interview and approves the follow-up.
        let TurnOutcome::AwaitingApproval(approvals) = service
            .respond(
                owner,
                origin(
                    "interview",
                    "Big interview tomorrow at 2, wish me luck",
                    chrono_tz::UTC,
                    "1",
                ),
                "Big interview tomorrow at 2, wish me luck",
                timestamp(),
            )
            .await
            .unwrap()
        else {
            panic!("scheduling a follow-up needs approval");
        };
        assert_eq!(
            approvals[0].summary,
            "Check in with you about \"the job interview\" around Thu 6 Aug, 16:00 (UTC).\nI'll ask how it went. It counts toward your check-in limits and waits out quiet hours."
        );
        service
            .decide_approval(ApprovalRequest {
                user_id: owner,
                approval_id: &approvals[0].id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, owner, "1").await,
                now: timestamp(),
            })
            .await
            .unwrap();
        let interview = follow_ups.list(owner, timestamp()).await.unwrap().remove(0);
        assert_eq!(interview.status, FollowUpStatus::Scheduled);

        // 2. Nothing is asked before the time.
        assert!(claim_at(at(6, 15)).await.is_none());

        // 3. After the interview the check-in is written and delivered.
        let claim = claim_at(at(6, 16)).await.unwrap();
        assert!(
            matches!(claim.subject, ProactiveSubject::FollowUp { id, .. } if id == interview.id)
        );
        assert!(
            proactive
                .queue_generated(
                    &claim,
                    "How did the interview go?",
                    "local-model",
                    at(6, 16)
                )
                .await
                .unwrap()
        );
        let sent = delivery
            .claim_next(at(6, 16), at(6, 16) - chrono::Duration::minutes(5))
            .await
            .unwrap()
            .unwrap();
        assert!(delivery.is_deliverable(&sent).await.unwrap());
        delivery.mark_sent(&sent, at(6, 16)).await.unwrap();
        assert_eq!(
            follow_ups
                .find(owner, interview.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            FollowUpStatus::Asked
        );

        // 4. The owner's reply reaches the model together with the check-in it answers.
        let reply = service
            .respond(
                owner,
                origin("reply", "It went really well!", chrono_tz::UTC, "1"),
                "It went really well!",
                at(6, 17),
            )
            .await
            .unwrap();
        assert_eq!(
            completed(reply).text,
            json!({"check_ins": [{
                "sent_at": "2026-08-06T16:00:00+00:00",
                "about": "the job interview",
                "message": "How did the interview go?"
            }]})
            .to_string()
        );

        let schedule = async |topic: &str, check_in_at| {
            let request = NewFollowUp::new(
                owner,
                topic,
                "Mentioned in passing.",
                check_in_at,
                topic,
                at(6, 18),
            )
            .unwrap();
            match follow_ups.create_idempotent(&request).await.unwrap() {
                CreateFollowUpOutcome::Created(follow_up) => follow_up,
                other => panic!("expected a new follow-up, got {other:?}"),
            }
        };
        // 5. A cancelled follow-up is never asked.
        let visit = schedule("seeing mum", at(7, 12)).await;
        follow_ups.cancel(owner, visit.id, at(6, 19)).await.unwrap();
        assert!(claim_at(at(7, 12)).await.is_none());

        // 6. Low-energy mode holds a follow-up back; after 48 hours it expires unsent.
        let dentist = schedule("the dentist", at(8, 12)).await;
        BehaviorStore::new(pool.clone())
            .set_low_energy_until(owner, Some(at(11, 12)), at(8, 11))
            .await
            .unwrap();
        assert!(claim_at(at(8, 12)).await.is_none());
        assert!(claim_at(at(10, 12)).await.is_none());
        assert_eq!(
            follow_ups
                .find(owner, dentist.id)
                .await
                .unwrap()
                .unwrap()
                .status,
            FollowUpStatus::Expired
        );
        // A day after the interview check-in, it is no longer offered as context.
        let later = service
            .respond(
                owner,
                origin("later", "Morning!", chrono_tz::UTC, "1"),
                "Morning!",
                at(10, 13),
            )
            .await
            .unwrap();
        assert_eq!(completed(later).text, "none");
    }

    fn chat_text(text: &str) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .set_body_json(json!({"choices":[{"finish_reason":"stop","message":{"content":text}}]}))
    }

    fn chat_call(name: &str, arguments: serde_json::Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{
            "id":format!("{name}-{}",uuid::Uuid::new_v4()),"type":"function","function":{"name":name,"arguments":arguments.to_string()}
        }]}}]}))
    }

    #[tokio::test]
    async fn snoozes_a_reminder_by_name_through_lookup_and_approval() {
        let server = MockServer::start().await;
        Mock::given(method("POST")).respond_with(|request: &Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let last = body["messages"].as_array().unwrap().last().unwrap();
            if last["role"] != "tool" {
                return chat_call("list_reminders", json!({"phrase":"Dentist"}));
            }
            if last["tool_call_id"].as_str().unwrap().starts_with("list_reminders-") {
                let listed: serde_json::Value = serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
                let matches = listed["reminders"].as_array().unwrap();
                assert_eq!(matches.len(), 1);
                return chat_call("snooze_reminder", json!({"reminder_id":matches[0]["id"],"due_at_local":"2026-08-07T09:00:00","timezone":"UTC"}));
            }
            chat_text("Snoozed.")
        }).expect(3).mount(&server).await;
        let (_directory, service, reminders, _, _, user_id) =
            service_with_application_tools(&server).await;
        for content in ["dentist appointment", "buy milk"] {
            let reminder = crate::reminder::NewReminder::new(
                user_id,
                test_delivery_target("original"),
                content,
                timestamp() + chrono::TimeDelta::days(1),
                timestamp(),
                content,
            )
            .unwrap();
            reminders.create_idempotent(&reminder).await.unwrap();
        }
        let text = "Snooze my dentist reminder until Friday at nine";
        let TurnOutcome::AwaitingApproval(approvals) = service
            .respond(
                user_id,
                origin("snooze", text, chrono_tz::UTC, "1"),
                text,
                timestamp(),
            )
            .await
            .unwrap()
        else {
            panic!("snooze must require approval")
        };
        assert!(approvals[0].summary.contains("dentist appointment"));
        assert!(approvals[0].summary.contains("2026-08-07T09:00:00"));
        let decide_at = timestamp() + chrono::TimeDelta::minutes(2);
        for attempt in 0..2 {
            let result = service
                .decide_approval(ApprovalRequest {
                    user_id,
                    approval_id: &approvals[0].id,
                    decision: ApprovalDecision::Approve,
                    provenance: provenance(&service, user_id, "1").await,
                    now: decide_at,
                })
                .await;
            if attempt == 0 {
                assert_eq!(completed(result.unwrap().outcome.unwrap()).text, "Snoozed.");
            } else {
                assert!(matches!(
                    result,
                    Err(ConversationError::ApprovalUnavailable)
                ));
            }
        }
        let active = reminders
            .list(user_id, ReminderListFilter::Active, 10)
            .await
            .unwrap();
        assert_eq!(active.len(), 2);
        let replacement = active
            .iter()
            .find(|r| r.content == "dentist appointment")
            .unwrap();
        assert_eq!(replacement.due_at.to_rfc3339(), "2026-08-07T09:00:00+00:00");
        assert_eq!(
            replacement.delivery_target,
            test_delivery_target("original")
        );
    }

    #[tokio::test]
    async fn ambiguous_reminder_lookup_can_clarify_without_creating_an_approval() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(|request: &Request| {
                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let last = body["messages"].as_array().unwrap().last().unwrap();
                if last["role"] == "tool" {
                    let listed: serde_json::Value =
                        serde_json::from_str(last["content"].as_str().unwrap()).unwrap();
                    assert_eq!(listed["reminders"].as_array().unwrap().len(), 2);
                    chat_text("Which dentist reminder: call or visit?")
                } else {
                    chat_call("list_reminders", json!({"phrase":"dentist"}))
                }
            })
            .expect(2)
            .mount(&server)
            .await;
        let (_directory, service, reminders, _, _, user_id) =
            service_with_application_tools(&server).await;
        for content in ["Call dentist", "Visit dentist"] {
            reminders
                .create_idempotent(
                    &crate::reminder::NewReminder::new(
                        user_id,
                        test_delivery_target("1"),
                        content,
                        timestamp() + chrono::TimeDelta::hours(1),
                        timestamp(),
                        content,
                    )
                    .unwrap(),
                )
                .await
                .unwrap();
        }
        let text = "Snooze my dentist reminder until Friday";
        let outcome = service
            .respond(
                user_id,
                origin("ambiguous", text, chrono_tz::UTC, "1"),
                text,
                timestamp(),
            )
            .await
            .unwrap();
        assert!(completed(outcome).text.starts_with("Which dentist"));
        assert!(
            service
                .pending_approvals(user_id, timestamp())
                .await
                .unwrap()
                .is_empty()
        );
        let routine_tools = service.tools.autonomous_definitions(
            crate::automation::RoutineActionPolicy::Destructive,
            crate::automation::RoutineActionScope::ALL,
        );
        assert!(
            !routine_tools
                .iter()
                .any(|tool| matches!(tool.name.as_str(), "snooze_reminder" | "create_project"))
        );
    }

    #[tokio::test]
    async fn schedules_reminder_only_after_approval_and_resumes_model() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ReminderSequenceResponder::default())
            .expect(2)
            .mount(&server)
            .await;
        let (_directory, service, reminders, _, _, user_id) =
            service_with_application_tools(&server).await;

        let outcome = service
            .respond(
                user_id,
                origin(
                    "10",
                    "Remind me tomorrow morning",
                    chrono_tz::UTC,
                    "original",
                ),
                "Remind me tomorrow morning",
                timestamp(),
            )
            .await
            .expect("scheduling should wait for approval");
        assert!(matches!(outcome, TurnOutcome::AwaitingApproval(_)));
        assert!(
            reminders
                .list(user_id, ReminderListFilter::Active, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let approval = service
            .pending_approvals(user_id, timestamp())
            .await
            .unwrap()
            .remove(0);

        let result = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approval.id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, user_id, "fake").await,
                now: timestamp(),
            })
            .await
            .unwrap();
        let stored = reminders
            .list(user_id, ReminderListFilter::Active, 10)
            .await
            .unwrap();

        assert_eq!(
            completed(result.outcome.unwrap()).text,
            "Reminder scheduled."
        );
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].content, "Call Mom");
        assert_eq!(stored[0].delivery_target, test_delivery_target("original"));
        let requests = server.received_requests().await.unwrap();
        let second: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(second["messages"][3]["role"], "tool");
        assert_eq!(second["messages"][3]["tool_call_id"], "schedule-1");
    }

    #[tokio::test]
    async fn list_todos_executes_without_approval_and_feeds_persisted_result_to_model() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ListTodosSequenceResponder::default())
            .expect(2)
            .mount(&server)
            .await;
        let (_directory, service, _, _, todos, user_id) =
            service_with_application_tools(&server).await;
        todos
            .create(
                user_id,
                &CreateTodoRequest::new("Buy milk"),
                "seed-list-todo",
                timestamp(),
            )
            .await
            .unwrap();

        let outcome = service
            .respond(
                user_id,
                origin(
                    "list-todos",
                    "What is on my todo list?",
                    chrono_tz::UTC,
                    "original",
                ),
                "What is on my todo list?",
                timestamp(),
            )
            .await
            .unwrap();

        assert_eq!(completed(outcome).text, "You have one todo.");
        assert!(
            service
                .pending_approvals(user_id, timestamp())
                .await
                .unwrap()
                .is_empty()
        );
        let requests = server.received_requests().await.unwrap();
        let continuation: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        let tool_message = continuation["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["tool_call_id"] == "list-todos-1")
            .unwrap();
        let result: serde_json::Value =
            serde_json::from_str(tool_message["content"].as_str().unwrap()).unwrap();
        assert_eq!(result["todos"].as_array().unwrap().len(), 1);
        assert_eq!(result["todos"][0]["title"], "Buy milk");

        let export = service.export_conversations(user_id, None).await.unwrap();
        let persisted = export.conversations[0]
            .messages
            .iter()
            .find(|message| message.role == ConversationRole::Tool)
            .unwrap();
        assert_eq!(
            persisted.content.as_deref(),
            tool_message["content"].as_str()
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM todo_mutation_receipts WHERE user_id = ?",
            )
            .bind(user_id.as_i64())
            .fetch_one(&service.store.pool)
            .await
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn create_todo_rejection_is_inert_and_separate_approval_mutates_once() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(CreateTodoSequenceResponder::default())
            .expect(4)
            .mount(&server)
            .await;
        let (_directory, service, reminders, _, todos, user_id) =
            service_with_application_tools(&server).await;
        let content = "Create a todo to file taxes tomorrow";

        let rejected = service
            .respond(
                user_id,
                origin("create-rejected", content, chrono_tz::UTC, "1"),
                content,
                timestamp(),
            )
            .await
            .unwrap();
        let TurnOutcome::AwaitingApproval(rejected_approvals) = rejected else {
            panic!("create_todo should await approval");
        };
        assert_eq!(rejected_approvals.len(), 1);
        let rejection = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &rejected_approvals[0].id,
                decision: ApprovalDecision::Reject,
                provenance: provenance(&service, user_id, "linked_decider").await,
                now: timestamp(),
            })
            .await
            .unwrap();
        assert_eq!(
            completed(rejection.outcome.unwrap()).text,
            "The todo was not created."
        );
        assert!(
            todos
                .list(user_id, TodoListFilter::default(), 10, timestamp())
                .await
                .unwrap()
                .is_empty()
        );

        let approved = service
            .respond(
                user_id,
                origin("create-approved", content, chrono_tz::UTC, "1"),
                content,
                timestamp(),
            )
            .await
            .unwrap();
        let TurnOutcome::AwaitingApproval(approved_approvals) = approved else {
            panic!("separate create_todo should await approval");
        };
        let approval = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approved_approvals[0].id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, user_id, "linked_decider").await,
                now: timestamp(),
            })
            .await
            .unwrap();

        assert_eq!(completed(approval.outcome.unwrap()).text, "Todo created.");
        let stored = todos
            .list(user_id, TodoListFilter::default(), 10, timestamp())
            .await
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].title, "File taxes");
        assert!(stored[0].notification.is_some());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM todo_mutation_receipts WHERE user_id = ?",
            )
            .bind(user_id.as_i64())
            .fetch_one(&service.store.pool)
            .await
            .unwrap(),
            1
        );
        let notifications = reminders
            .list(user_id, ReminderListFilter::Active, 10)
            .await
            .unwrap();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].delivery_target, test_delivery_target("1"));
    }

    #[tokio::test]
    async fn approving_stale_todo_update_returns_revision_error_without_mutating_newer_todo() {
        let server = MockServer::start().await;
        let (_directory, service, _, _, todos, user_id) =
            service_with_application_tools(&server).await;
        todos
            .create(
                user_id,
                &CreateTodoRequest::new("Original title"),
                "seed-stale-approval-todo",
                timestamp(),
            )
            .await
            .unwrap();
        let todo = todos
            .list(user_id, TodoListFilter::default(), 1, timestamp())
            .await
            .unwrap()
            .remove(0);
        let content = "Rename my todo";
        let arguments = json!({
            "todo_id": todo.id.to_string(),
            "expected_revision": todo.revision,
            "title": "Approved title"
        })
        .to_string();
        let stale_result = json!({
            "error": {
                "code": "stale_todo_revision",
                "expected_revision": todo.revision,
                "actual_revision": todo.revision + 1
            }
        })
        .to_string();
        let tool_definitions = wire_tool_definitions(&service.tools);
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": content}
                ],
                "tools": tool_definitions.clone(),
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {"tool_calls": [{
                        "id": "stale-update-1",
                        "type": "function",
                        "function": {"name": "update_todo", "arguments": arguments.clone()}
                    }]}
                }]
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(body_json(json!({
                "model": "local-model",
                "messages": [
                    {"role": "system", "content": "You are a helpful personal assistant. Respond clearly and concisely."},
                    {"role": "user", "content": content},
                    {"role": "assistant", "tool_calls": [{
                        "id": "stale-update-1",
                        "type": "function",
                        "function": {"name": "update_todo", "arguments": arguments}
                    }]},
                    {"role": "tool", "content": stale_result, "tool_call_id": "stale-update-1"}
                ],
                "tools": tool_definitions,
                "max_tokens": 2048
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{"finish_reason": "stop", "message": {"content": "The todo changed before approval."}}]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let outcome = service
            .respond(
                user_id,
                origin("stale-todo-update", content, chrono_tz::UTC, "original"),
                content,
                timestamp(),
            )
            .await
            .unwrap();
        let TurnOutcome::AwaitingApproval(approvals) = outcome else {
            panic!("update_todo should await approval");
        };
        let newer_patch = TodoPatch {
            title: Some("Newer direct title".to_owned()),
            ..Default::default()
        };
        todos
            .update(
                user_id,
                todo.id,
                &newer_patch,
                "revise-while-approval-pending",
                timestamp(),
            )
            .await
            .unwrap();

        let approval = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approvals[0].id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, user_id, "linked_decider").await,
                now: timestamp(),
            })
            .await
            .unwrap();

        assert!(approval.approved);
        assert_eq!(
            completed(approval.outcome.unwrap()).text,
            "The todo changed before approval."
        );
        let current = todos.show(user_id, todo.id).await.unwrap().todo;
        assert_eq!(current.revision, todo.revision + 1);
        assert_eq!(current.title, "Newer direct title");
        let requests = server.received_requests().await.unwrap();
        let continuation: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        let tool_result: serde_json::Value =
            serde_json::from_str(continuation["messages"][3]["content"].as_str().unwrap()).unwrap();
        assert_eq!(tool_result["error"]["code"], "stale_todo_revision");
        assert_eq!(tool_result["error"]["expected_revision"], todo.revision);
        assert_eq!(tool_result["error"]["actual_revision"], todo.revision + 1);
    }

    /// Answers each model request with the next scripted response body.
    struct ScriptedResponder {
        bodies: Vec<serde_json::Value>,
        calls: AtomicUsize,
    }

    impl Respond for ScriptedResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(self.bodies[call].clone())
        }
    }

    fn tool_call_body(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {"tool_calls": [{
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()}
                }]}
            }]
        })
    }

    fn offered_tool_names(request: &Request) -> Vec<String> {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn a_loaded_tool_group_is_offered_for_the_rest_of_the_turn_even_across_approval() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ScriptedResponder {
                bodies: vec![
                    tool_call_body("load-1", "use_tools", json!({"groups": ["projects"]})),
                    tool_call_body("create-1", "create_project", json!({"name": "Garden"})),
                    json!({"choices": [{"finish_reason": "stop", "message": {"content": "Created."}}]}),
                ],
                calls: AtomicUsize::new(0),
            })
            .expect(3)
            .mount(&server)
            .await;
        let (_directory, service, _, _, _, user_id) = service_with_application_tools(&server).await;
        let content = "Start a garden project";

        let outcome = service
            .respond(
                user_id,
                origin("load-group", content, chrono_tz::UTC, "original"),
                content,
                timestamp(),
            )
            .await
            .unwrap();
        let TurnOutcome::AwaitingApproval(approvals) = outcome else {
            panic!("create_project should await approval");
        };
        let result = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approvals[0].id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, user_id, "linked_decider").await,
                now: timestamp(),
            })
            .await
            .unwrap();
        assert_eq!(completed(result.outcome.unwrap()).text, "Created.");

        let requests = server.received_requests().await.unwrap();
        let first = offered_tool_names(&requests[0]);
        assert!(first.contains(&"use_tools".to_owned()));
        assert!(first.contains(&"create_todo".to_owned()));
        assert!(!first.contains(&"create_project".to_owned()));
        for later in &requests[1..] {
            assert!(offered_tool_names(later).contains(&"create_project".to_owned()));
        }
    }

    #[tokio::test]
    async fn every_tool_group_has_tools_and_core_tools_fit_a_small_model() {
        let server = MockServer::start().await;
        let (_directory, service, _, _, _, _) = service_with_application_tools(&server).await;
        let all = service.tools.definitions();
        let use_tools = all
            .iter()
            .find(|tool| tool.name == "use_tools")
            .expect("the registry has groups to load");
        let listed = use_tools.parameters["properties"]["groups"]["items"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|group| group.as_str().unwrap())
            .collect::<Vec<_>>();
        assert!(listed.contains(&"projects") && listed.contains(&"calendar"));
        for group in listed {
            let loaded = service.tools.offered(
                &[crate::model::types::ModelMessage::assistant(
                    None,
                    vec![crate::model::types::ToolCall {
                        id: "load".into(),
                        name: "use_tools".into(),
                        arguments: json!({"groups": [group]}),
                    }],
                )],
                &[],
            );
            let core = service.tools.offered(&[], &[]);
            assert!(loaded.len() > core.len(), "{group} has tools");
            let names = |tools: &[crate::model::types::ToolDefinition]| {
                tools
                    .iter()
                    .map(|tool| tool.name.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                names(&loaded[..core.len()]),
                names(&core),
                "loading {group} keeps the core tools first, in order, for prompt caching"
            );
        }
        let core = service.tools.offered(&[], &[]);
        assert!(
            core.len() < all.len() / 2 + 2,
            "core is a minority of tools"
        );
        let names = core
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"create_todo") && names.contains(&"schedule_reminder"));
        assert!(!names.contains(&"list_todos") && !names.contains(&"cancel_reminder"));
        // The owner mentions moods and moments in passing, so those tools are always offered.
        for name in ["log_mood", "save_moment", "recall_moments"] {
            assert!(names.contains(&name), "{name} is core");
        }
        assert!(!names.contains(&"propose_companion_update"));
        // Core tools are sent on every call; keep them small. The cap went from 5,000 to 6,500
        // bytes when the mood and moment tools became core: models don't think to load a group
        // when the owner mentions a feeling in passing.
        let core_bytes = wire_tool_definitions(&service.tools).to_string().len();
        assert!(
            core_bytes < 6_500,
            "core tool definitions are {core_bytes} bytes"
        );
        let history = [crate::conversation::ContextMessage {
            role: ConversationRole::User,
            content: Some("hi".into()),
            tool_call_id: None,
            tool_calls: Vec::new(),
        }];
        crate::conversation::context::build_context(
            &crate::conversation::sections::ComposedPrompt::system_only(
                "You are a helpful assistant.",
            ),
            None,
            &history,
            &[],
            &core,
            8_192,
            2_048,
        )
        .expect("core tools and a short message fit an 8K-context model");
    }

    #[test]
    fn a_project_conversation_or_a_link_preloads_its_tools() {
        assert!(super::preloaded_groups(false, &[]).is_empty());
        assert_eq!(
            super::preloaded_groups(true, &["https://example.com".to_owned()]),
            [super::ToolGroup::Projects, super::ToolGroup::Web]
        );
    }

    #[tokio::test]
    async fn remembers_only_after_approval_with_original_source_and_survives_source_deletion() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(MemorySequenceResponder::default())
            .expect(2)
            .mount(&server)
            .await;
        let (_directory, service, _, memories, _, user_id) =
            service_with_application_tools(&server).await;
        let content = "Please remember that I prefer jasmine tea";

        let outcome = service
            .respond(
                user_id,
                origin("remember-approval", content, chrono_tz::UTC, "original"),
                content,
                timestamp(),
            )
            .await
            .unwrap();
        let TurnOutcome::AwaitingApproval(approvals) = outcome else {
            panic!("remember_memory should await approval");
        };
        assert_eq!(approvals.len(), 1);
        assert!(approvals[0].summary.contains("jasmine tea"));
        assert!(
            memories
                .list(user_id, crate::memory::MemoryFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let (conversation_id, input_message_id) =
            sqlx::query_as::<_, (String, String)>(
                "SELECT conversation_id, id FROM messages WHERE user_id = ? AND role = 'user' AND content = ?",
            )
            .bind(user_id.as_i64())
            .bind(content)
            .fetch_one(&service.store.pool)
            .await
            .unwrap();

        let result = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approvals[0].id,
                decision: ApprovalDecision::Approve,
                provenance: provenance(&service, user_id, "linked_decider").await,
                now: timestamp(),
            })
            .await
            .unwrap();
        assert_eq!(
            completed(result.outcome.unwrap()).text,
            "I will remember that."
        );

        let stored = memories
            .list(user_id, crate::memory::MemoryFilter::All, 10)
            .await
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(
            stored[0].current_origin,
            crate::memory::MemoryOrigin::Explicit
        );
        assert_eq!(stored[0].category, MemoryCategory::Other);
        assert_eq!(
            stored[0].source,
            Some(MemorySource::new(conversation_id.clone(), input_message_id))
        );

        let requests = server.received_requests().await.unwrap();
        let expected_tools = wire_tool_definitions(&service.tools);
        for request in &requests {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["tools"], expected_tools);
        }
        let continuation: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        let result: serde_json::Value =
            serde_json::from_str(continuation["messages"][3]["content"].as_str().unwrap()).unwrap();
        assert_eq!(result["status"], "created");
        assert_eq!(result["origin"], "explicit");
        assert!(result.get("content").is_none());
        assert!(result.get("source").is_none());

        assert!(matches!(
            service
                .decide_approval(ApprovalRequest {
                    user_id,
                    approval_id: &approvals[0].id,
                    decision: ApprovalDecision::Approve,
                    provenance: provenance(&service, user_id, "linked_decider").await,
                    now: timestamp(),
                })
                .await,
            Err(ConversationError::ApprovalUnavailable)
        ));
        assert_eq!(
            memories
                .list(user_id, crate::memory::MemoryFilter::All, 10)
                .await
                .unwrap()
                .len(),
            1
        );

        service
            .delete_conversation(user_id, Some(&conversation_id))
            .await
            .unwrap();
        let retained = memories
            .list(user_id, crate::memory::MemoryFilter::All, 10)
            .await
            .unwrap();
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].source, None);
    }

    #[tokio::test]
    async fn rejected_remember_memory_does_not_create_memory() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(MemorySequenceResponder::default())
            .expect(2)
            .mount(&server)
            .await;
        let (_directory, service, _, memories, _, user_id) =
            service_with_application_tools(&server).await;
        let outcome = service
            .respond(
                user_id,
                origin(
                    "remember-reject",
                    "Remember that I prefer jasmine tea",
                    chrono_tz::UTC,
                    "original",
                ),
                "Remember that I prefer jasmine tea",
                timestamp(),
            )
            .await
            .unwrap();
        let TurnOutcome::AwaitingApproval(approvals) = outcome else {
            panic!("remember_memory should await approval");
        };

        let result = service
            .decide_approval(ApprovalRequest {
                user_id,
                approval_id: &approvals[0].id,
                decision: ApprovalDecision::Reject,
                provenance: provenance(&service, user_id, "linked_decider").await,
                now: timestamp(),
            })
            .await
            .unwrap();

        assert!(!result.approved);
        assert!(
            memories
                .list(user_id, crate::memory::MemoryFilter::All, 10)
                .await
                .unwrap()
                .is_empty()
        );
        let requests = server.received_requests().await.unwrap();
        let continuation: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
        assert_eq!(
            continuation["messages"][3]["content"],
            "{\"error\":{\"code\":\"approval_rejected\"}}"
        );
    }

    #[derive(Default)]
    struct ReminderSequenceResponder {
        calls: AtomicUsize,
    }

    #[derive(Default)]
    struct MemorySequenceResponder {
        calls: AtomicUsize,
    }

    #[derive(Default)]
    struct ListTodosSequenceResponder {
        calls: AtomicUsize,
    }

    #[derive(Default)]
    struct CreateTodoSequenceResponder {
        calls: AtomicUsize,
    }

    #[derive(Default)]
    struct WriteSequenceResponder {
        calls: AtomicUsize,
    }

    impl Respond for WriteSequenceResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {"tool_calls": [{
                            "id": "write-1",
                            "type": "function",
                            "function": {"name": "test_write", "arguments": "{}"}
                        }]}
                    }]
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{"finish_reason": "stop", "message": {"content": "Saved."}}]
                }))
            }
        }
    }

    impl Respond for ReminderSequenceResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {"tool_calls": [{
                            "id": "schedule-1",
                            "type": "function",
                            "function": {
                                "name": "schedule_reminder",
                                "arguments": "{\"content\":\"Call Mom\",\"due_at_local\":\"2026-08-06T09:00:00\",\"timezone\":\"UTC\"}"
                            }
                        }]}
                    }]
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"content": "Reminder scheduled."}
                    }]
                }))
            }
        }
    }

    impl Respond for MemorySequenceResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {"tool_calls": [{
                            "id": "remember-1",
                            "type": "function",
                            "function": {
                                "name": "remember_memory",
                                "arguments": "{\"content\":\"Prefers jasmine tea\",\"scope\":\"general\"}"
                            }
                        }]}
                    }]
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"content": "I will remember that."}
                    }]
                }))
            }
        }
    }

    impl Respond for ListTodosSequenceResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {"tool_calls": [{
                            "id": "list-todos-1",
                            "type": "function",
                            "function": {"name": "list_todos", "arguments": "{}"}
                        }]}
                    }]
                }))
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": {"content": "You have one todo."}
                    }]
                }))
            }
        }
    }

    impl Respond for CreateTodoSequenceResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call == 0 || call == 2 {
                let id = if call == 0 {
                    "create-rejected-1"
                } else {
                    "create-approved-1"
                };
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {"tool_calls": [{
                            "id": id,
                            "type": "function",
                            "function": {
                                "name": "create_todo",
                                "arguments": "{\"title\":\"File taxes\",\"due_at\":\"2026-08-06T09:00:00Z\",\"notify_due\":true}"
                            }
                        }]}
                    }]
                }))
            } else {
                let content = if call == 1 {
                    "The todo was not created."
                } else {
                    "Todo created."
                };
                ResponseTemplate::new(200).set_body_json(json!({
                    "choices": [{"finish_reason": "stop", "message": {"content": content}}]
                }))
            }
        }
    }

    struct TestWriteTool;

    struct RetryableWriteTool {
        attempts: Arc<AtomicUsize>,
    }

    struct TestReadTool;

    struct LargeReadTool;

    fn test_tool_definition(name: &str, description: &str) -> serde_json::Value {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "description": description,
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }
        })
    }

    impl Tool for TestReadTool {
        fn name(&self) -> &'static str {
            "test_read"
        }

        fn version(&self) -> u32 {
            1
        }

        fn risk(&self) -> ToolRisk {
            ToolRisk::ReadOnly
        }

        fn definition(&self) -> crate::model::types::ToolDefinition {
            crate::model::types::ToolDefinition {
                name: self.name().to_owned(),
                description: "Read a test value.".to_owned(),
                parameters: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            }
        }

        fn validate(&self, arguments: &serde_json::Value) -> Result<(), ToolError> {
            if arguments.as_object().is_some_and(serde_json::Map::is_empty) {
                Ok(())
            } else {
                Err(ToolError::InvalidArguments)
            }
        }

        fn approval_summary(&self, _arguments: &serde_json::Value) -> Result<String, ToolError> {
            Err(ToolError::InvalidCall)
        }

        fn execute<'a>(
            &'a self,
            _context: ToolContext,
            _arguments: &'a serde_json::Value,
        ) -> ToolFuture<'a> {
            Box::pin(async { Ok(json!({"read": true})) })
        }
    }

    impl Tool for LargeReadTool {
        fn name(&self) -> &'static str {
            "large_read"
        }

        fn version(&self) -> u32 {
            1
        }

        fn risk(&self) -> ToolRisk {
            ToolRisk::ReadOnly
        }

        fn definition(&self) -> crate::model::types::ToolDefinition {
            crate::model::types::ToolDefinition {
                name: self.name().to_owned(),
                description: "Return a large bounded test value.".to_owned(),
                parameters: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            }
        }

        fn validate(&self, arguments: &serde_json::Value) -> Result<(), ToolError> {
            if arguments.as_object().is_some_and(serde_json::Map::is_empty) {
                Ok(())
            } else {
                Err(ToolError::InvalidArguments)
            }
        }

        fn approval_summary(&self, _arguments: &serde_json::Value) -> Result<String, ToolError> {
            Err(ToolError::InvalidCall)
        }

        fn execute<'a>(
            &'a self,
            _context: ToolContext,
            _arguments: &'a serde_json::Value,
        ) -> ToolFuture<'a> {
            Box::pin(async { Ok(json!({"value": "x".repeat(32_740)})) })
        }
    }

    impl Tool for TestWriteTool {
        fn name(&self) -> &'static str {
            "test_write"
        }

        fn version(&self) -> u32 {
            1
        }

        fn risk(&self) -> ToolRisk {
            ToolRisk::InternalWrite
        }

        fn definition(&self) -> crate::model::types::ToolDefinition {
            crate::model::types::ToolDefinition {
                name: self.name().to_owned(),
                description: "Write a test value.".to_owned(),
                parameters: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            }
        }

        fn validate(&self, arguments: &serde_json::Value) -> Result<(), ToolError> {
            if arguments.as_object().is_some_and(serde_json::Map::is_empty) {
                Ok(())
            } else {
                Err(ToolError::InvalidArguments)
            }
        }

        fn approval_summary(&self, _arguments: &serde_json::Value) -> Result<String, ToolError> {
            Ok("Write the test value".to_owned())
        }

        fn execute<'a>(
            &'a self,
            _context: ToolContext,
            _arguments: &'a serde_json::Value,
        ) -> ToolFuture<'a> {
            Box::pin(async { Ok(json!({"saved": true})) })
        }
    }

    impl Tool for RetryableWriteTool {
        fn name(&self) -> &'static str {
            "test_write"
        }

        fn version(&self) -> u32 {
            1
        }

        fn risk(&self) -> ToolRisk {
            ToolRisk::InternalWrite
        }

        fn definition(&self) -> crate::model::types::ToolDefinition {
            crate::model::types::ToolDefinition {
                name: self.name().to_owned(),
                description: "Write a test value.".to_owned(),
                parameters: json!({
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }),
            }
        }

        fn validate(&self, arguments: &serde_json::Value) -> Result<(), ToolError> {
            if arguments.as_object().is_some_and(serde_json::Map::is_empty) {
                Ok(())
            } else {
                Err(ToolError::InvalidArguments)
            }
        }

        fn approval_summary(&self, _arguments: &serde_json::Value) -> Result<String, ToolError> {
            Ok("Write the retryable test value".to_owned())
        }

        fn execute<'a>(
            &'a self,
            _context: ToolContext,
            _arguments: &'a serde_json::Value,
        ) -> ToolFuture<'a> {
            Box::pin(async move {
                if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(ToolError::RateLimited)
                } else {
                    Ok(json!({"saved": true}))
                }
            })
        }
    }

    async fn service(
        server: &MockServer,
    ) -> (
        tempfile::TempDir,
        ConversationService,
        crate::identity::UserId,
    ) {
        service_with_capabilities(server, crate::model::ModelCapabilities::default()).await
    }

    async fn service_with_capabilities(
        server: &MockServer,
        capabilities: crate::model::ModelCapabilities,
    ) -> (
        tempfile::TempDir,
        ConversationService,
        crate::identity::UserId,
    ) {
        service_with_registry(server, capabilities, ToolRegistry::standard().unwrap()).await
    }

    async fn service_with_registry(
        server: &MockServer,
        capabilities: crate::model::ModelCapabilities,
        registry: ToolRegistry,
    ) -> (
        tempfile::TempDir,
        ConversationService,
        crate::identity::UserId,
    ) {
        let directory = crate::test_folders::tempdir().unwrap();
        let path = directory.path().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("1"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let catalog = ModelCatalogStore::new(pool.clone());
        catalog
            .initialize(
                Some(&InitialModelSettings {
                    provider_kind: ProviderKind::OpenAiCompatible,
                    base_url: Url::parse(&format!("{}/v1", server.uri())).unwrap(),
                    api_key_env: None,
                    model: "local-model".to_owned(),
                    context_window: 8_192,
                    max_output_tokens: 2_048,
                    capabilities,
                }),
                timestamp(),
            )
            .await
            .unwrap();
        let assistant = Assistant::new(ModelGateway::new(catalog));
        (
            directory,
            ConversationService::new(
                ConversationStore::new(pool.clone()),
                MemoryStore::new(pool.clone()),
                BehaviorStore::new(pool),
                assistant,
                registry,
                None,
                false,
            ),
            user.id,
        )
    }

    async fn service_with_application_tools(
        server: &MockServer,
    ) -> (
        tempfile::TempDir,
        ConversationService,
        ReminderStore,
        MemoryStore,
        TodoService,
        crate::identity::UserId,
    ) {
        let directory = crate::test_folders::tempdir().unwrap();
        let path = directory.path().join("assistant.db");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let user = IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal("1"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let catalog = ModelCatalogStore::new(pool.clone());
        catalog
            .initialize(
                Some(&InitialModelSettings {
                    provider_kind: ProviderKind::OpenAiCompatible,
                    base_url: Url::parse(&format!("{}/v1", server.uri())).unwrap(),
                    api_key_env: None,
                    model: "local-model".to_owned(),
                    context_window: 32_768,
                    max_output_tokens: 2_048,
                    capabilities: crate::model::ModelCapabilities {
                        tools: true,
                        ..Default::default()
                    },
                }),
                timestamp(),
            )
            .await
            .unwrap();
        let reminders = ReminderStore::new(pool.clone());
        let memories = MemoryStore::new(pool.clone());
        let todos = TodoService::new(TodoStore::new(pool.clone()));
        let registry =
            ToolRegistry::from_features(&crate::app_context::AppContext::for_tests(&pool)).unwrap();
        let skills = crate::skill::store::SkillStore::new(pool.clone());
        let assistant = Assistant::new(ModelGateway::new(catalog));
        (
            directory,
            ConversationService::new(
                ConversationStore::new(pool.clone()),
                memories.clone(),
                BehaviorStore::new(pool.clone()),
                assistant,
                registry,
                None,
                false,
            )
            .with_sections([
                Arc::new(crate::proactive::section::RecentCheckIns(
                    crate::proactive::store::ProactiveStore::new(pool.clone()),
                )) as Arc<dyn super::ContextSection>,
                Arc::new(crate::skill::section::SkillIndex(skills)),
            ]),
            reminders,
            memories,
            todos,
            user.id,
        )
    }

    /// The tools a turn offers before the model loads any group.
    fn wire_tool_definitions(registry: &ToolRegistry) -> serde_json::Value {
        serde_json::Value::Array(
            registry
                .offered(&[], &[])
                .into_iter()
                .map(|definition| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": definition.name,
                            "description": definition.description,
                            "parameters": definition.parameters
                        }
                    })
                })
                .collect(),
        )
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 5, 12, 0, 0).single().unwrap()
    }

    fn origin(
        operation_id: &str,
        content: &str,
        timezone: chrono_tz::Tz,
        address: &str,
    ) -> InvocationOrigin {
        InvocationOrigin {
            source: SourceEvent::new(
                Transport::new("fake_origin").unwrap(),
                ExternalId::new("scope").unwrap(),
                OperationId::new(operation_id).unwrap(),
                content.as_bytes(),
            ),
            delivery_target: test_delivery_target(address),
            timezone,
        }
    }

    async fn provenance(
        service: &ConversationService,
        user_id: crate::identity::UserId,
        transport: &str,
    ) -> ApprovalProvenance {
        let identity_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM user_identities WHERE user_id = ? AND transport = ? LIMIT 1",
        )
        .bind(user_id.as_i64())
        .bind(transport)
        .fetch_optional(&service.store.pool)
        .await
        .unwrap();
        let identity_id = if let Some(identity_id) = identity_id {
            identity_id
        } else {
            let identity_id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO user_identities (id, user_id, transport, external_id, created_at_unix) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&identity_id)
            .bind(user_id.as_i64())
            .bind(transport)
            .bind(format!("{transport}-identity"))
            .bind(timestamp().timestamp())
            .execute(&service.store.pool)
            .await
            .unwrap();
            identity_id
        };
        ApprovalProvenance {
            identity_id,
            transport: Transport::new(transport).unwrap(),
            method: ExternalId::new("test").unwrap(),
        }
    }

    async fn create_explicit_memory(
        store: &MemoryStore,
        user_id: crate::identity::UserId,
        content: &str,
        idempotency_key: &str,
    ) -> MemoryRecord {
        match store
            .create_explicit(
                user_id,
                content,
                MemoryCategory::Fact,
                crate::memory::MemoryScope::General,
                idempotency_key,
                None,
                timestamp(),
            )
            .await
            .unwrap()
        {
            CreateMemoryOutcome::Created(memory) => memory,
            _ => panic!("test memory should be newly created"),
        }
    }

    fn memory_system_message(request: &Request) -> String {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "system")
            .nth(1)
            .expect("request should contain a memory system message")["content"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn request_memory_prompt(request: &serde_json::Value) -> &str {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "system")
            .nth(1)
            .expect("request should contain a memory system message")["content"]
            .as_str()
            .unwrap()
    }

    fn last_user_content(request: &serde_json::Value) -> &str {
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|message| message["role"] == "user")
            .expect("request should contain a user message")["content"]
            .as_str()
            .unwrap()
    }

    fn completed(outcome: TurnOutcome) -> super::TurnResult {
        match outcome {
            TurnOutcome::Completed(result) => result,
            TurnOutcome::AwaitingApproval(_) => panic!("turn should be completed"),
        }
    }
}
