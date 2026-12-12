use std::time::Instant;

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use uuid::Uuid;

use crate::{
    api_token::{ApiTokenError, ApiTokenId, ApiTokenMetadata, CreatedApiToken, authenticate},
    app_context::AppContext,
    automation::{
        AgentActionDecisionRequest, AgentActionSummary, AgentRoutine, AgentRoutineDashboardItem,
        AgentRunActivity, AgentRunActivityDetail, Automation, AutomationError, AutomationId,
        AutomationListFilter, AutomationMutationOutcome, CreateAutomationRequest, RecurrenceRule,
        ResumeResolution, RoutineActionPolicy, RoutineActionScope,
    },
    behavior::{BehaviorError, BehaviorSettings, CompanionProfile},
    calendar::{
        CalendarAgenda, CalendarError, CalendarSource, CalendarSourceId, CalendarSyncCadence,
    },
    companion::{CompanionError, CompanionSelf, SaveOutcome, SelfFields, SelfRevision, Source},
    conversation::{
        ApprovalAuditEvent, ApprovalDecision, ApprovalProvenance, ApprovalResult, ApprovalSummary,
        ConversationError, ConversationExport, ConversationSummary, InvocationOrigin, TurnOutcome,
        service::{ApprovalRequest, ConversationService},
    },
    follow_up::{CancelFollowUpOutcome, FollowUp, FollowUpError, FollowUpId},
    game_advisor::{self, GameAdvisorError, ReflectionAdvice, ReflectionAdviceInput},
    game_session::{GameSessionError, GameSessionId, GameSessionStore, IssuedGameSession},
    identity::{ExecutionClaim, IdentityError, InviteCode, User},
    memory::{
        CreateMemoryOutcome, EditMemoryOutcome, MemoryError, MemoryExport, MemoryFilter, MemoryId,
        MemoryRecord, SupersedeMemoryOutcome,
    },
    model::{
        ModelProfile, ModelProvider, NewModelProfile, NewProvider,
        catalog::{CatalogError, SelectableModels},
    },
    observability::{ObservabilityError, UsageReport, UsageWindow},
    proactive::{ProactiveError, ProactiveSettings},
    project::{
        Project, ProjectDetails, ProjectError, ProjectHealth, ProjectId, ProjectListFilter,
        ProjectMutationOutcome, ProjectResourceKind, ProjectReviewItem,
    },
    reminder::{
        CancelReminderOutcome, Reminder, ReminderListFilter, SnoozeReminderOutcome,
        store::StoreError as ReminderStoreError,
    },
    skill::{
        Skill, SkillError, SkillRevisionInfo, SkillSaveOutcome, SkillSummary,
        file::{SkillFileError, SkillImportPreview},
    },
    terminal::{TerminalInboxError, TerminalInboxItem},
    today::{TodayError, TodayLoader, TodaySnapshot},
    todo::{
        CreateTodoRequest, Todo, TodoDetails, TodoError, TodoId, TodoListFilter,
        TodoMutationOutcome, TodoPatch,
    },
    transport::{DeliveryTarget, Principal, SourceEvent, Transport},
    user_data::{RestoreSummary, UserDataArchive, UserDataError},
};

#[derive(Clone)]
pub(crate) struct ApplicationServices {
    /// Every store, built once; features read what they need from here.
    context: AppContext,
    /// The conversation service, which also holds the assistant and its tools.
    conversations: ConversationService,
    game_sessions: GameSessionStore,
    recall: crate::recall::RecallReporter,
    memory_model_alias: Option<String>,
    proactive_model_alias: Option<String>,
}

impl ApplicationServices {
    pub(crate) fn new(
        context: AppContext,
        conversations: ConversationService,
        memory_model_alias: Option<String>,
        proactive_model_alias: Option<String>,
    ) -> Self {
        Self {
            context,
            conversations,
            game_sessions: GameSessionStore::default(),
            recall: crate::recall::RecallReporter::default(),
            memory_model_alias,
            proactive_model_alias,
        }
    }

    /// Reports how search finds things for `/settings`, and recalls moments by meaning once the
    /// model has loaded.
    pub(crate) fn with_recall(mut self, recall: crate::recall::RecallReporter) -> Self {
        self.recall = recall;
        self
    }

    /// How search finds the owner's memories, moments and messages right now.
    pub(crate) async fn recall_status(
        &self,
        user: &User,
    ) -> Result<crate::recall::RecallStatus, sea_orm::DbErr> {
        self.recall.status(user.id).await
    }

    #[allow(
        dead_code,
        reason = "the HTTP adapter will authenticate bearer credentials through this boundary"
    )]
    pub(crate) async fn authenticate_api_token(
        &self,
        credential: &str,
        now: DateTime<Utc>,
    ) -> Result<User, ApiTokenError> {
        authenticate(
            &self.context.api_tokens,
            &self.context.identities,
            credential,
            now,
        )
        .await
    }

    pub(crate) async fn create_api_token(
        &self,
        user: &User,
        label: &str,
        now: DateTime<Utc>,
    ) -> Result<CreatedApiToken, ApiTokenError> {
        self.context.api_tokens.create(user.id, label, now).await
    }

    pub(crate) async fn list_api_tokens(
        &self,
        user: &User,
    ) -> Result<Vec<ApiTokenMetadata>, ApiTokenError> {
        self.context.api_tokens.list(user.id).await
    }

    pub(crate) async fn revoke_api_token(
        &self,
        user: &User,
        token_id: ApiTokenId,
        now: DateTime<Utc>,
    ) -> Result<(), ApiTokenError> {
        self.context.api_tokens.revoke(user.id, token_id, now).await
    }

    pub(crate) async fn resolve_principal(
        &self,
        principal: &Principal,
    ) -> Result<Option<User>, IdentityError> {
        self.context.identities.resolve_principal(principal).await
    }

    pub(crate) fn issue_game_session(
        &self,
        user: &User,
        now: Instant,
    ) -> Result<IssuedGameSession, GameSessionError> {
        self.game_sessions.issue(user.principal.clone(), now)
    }

    pub(crate) async fn authenticate_game_session(
        &self,
        credential: &str,
        now: Instant,
    ) -> Result<Option<User>, IdentityError> {
        let Some(principal) = self.game_sessions.authenticate(credential, now) else {
            return Ok(None);
        };
        self.context.identities.resolve_principal(&principal).await
    }

    pub(crate) fn refresh_game_session(
        &self,
        user: &User,
        id: GameSessionId,
        now: Instant,
    ) -> bool {
        self.game_sessions.refresh(id, &user.principal, now)
    }

    pub(crate) fn revoke_game_session(&self, user: &User, id: GameSessionId) -> bool {
        self.game_sessions.revoke(id, &user.principal)
    }

    pub(crate) async fn resolve_delivery_target(
        &self,
        user: &User,
        transport: &Transport,
    ) -> Result<Option<DeliveryTarget>, IdentityError> {
        self.context
            .identities
            .owned_delivery_target(user.id, transport)
            .await
    }

    pub(crate) async fn behavior_settings(
        &self,
        user: &User,
    ) -> Result<BehaviorSettings, BehaviorError> {
        self.context.behaviors.settings(user.id).await
    }

    pub(crate) async fn export_user_data(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<UserDataArchive, UserDataError> {
        let _conversation_guard = self.conversations.user_guard(user.id).await;
        let _delivery_guard = self.context.delivery_locks.guard(user.id).await;
        self.context.user_data.export(user.id, now).await
    }

    pub(crate) async fn restore_user_data(
        &self,
        user: &User,
        archive: &UserDataArchive,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<RestoreSummary, UserDataError> {
        let _conversation_guard = self.conversations.user_guard(user.id).await;
        let _delivery_guard = self.context.delivery_locks.guard(user.id).await;
        self.context
            .user_data
            .restore(user.id, archive, idempotency_key, now)
            .await
    }

    pub(crate) async fn delete_account(&self, user: &User) -> Result<(), IdentityError> {
        let _conversation_guard = self.conversations.user_guard(user.id).await;
        let _delivery_guard = self.context.delivery_locks.guard(user.id).await;
        self.context.identities.delete_account(user.id).await
    }

    pub(crate) async fn set_companion_profile(
        &self,
        user: &User,
        profile: CompanionProfile,
        now: DateTime<Utc>,
    ) -> Result<(), BehaviorError> {
        self.context
            .behaviors
            .set_profile(user.id, profile, now)
            .await
    }

    pub(crate) async fn set_low_energy_until(
        &self,
        user: &User,
        until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<(), BehaviorError> {
        self.context
            .behaviors
            .set_low_energy_until(user.id, until, now)
            .await
    }

    pub(crate) async fn reset_companion_behavior(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<(), BehaviorError> {
        self.context.behaviors.reset(user.id, now).await
    }

    /// Live progress of running chat turns.
    pub(crate) fn turn_events(&self) -> &crate::conversation::progress::TurnEvents {
        self.conversations.turn_events()
    }

    /// Moments are owner data with no rules across features, so their commands use the store
    /// directly.
    pub(crate) fn moments(&self) -> &crate::moment::store::MomentStore {
        &self.context.moments
    }

    pub(crate) fn moods(&self) -> &crate::mood::store::MoodStore {
        &self.context.moods
    }

    pub(crate) async fn companion_self(
        &self,
        user: &User,
    ) -> Result<CompanionSelf, CompanionError> {
        self.context.companions.current(user.id).await
    }

    pub(crate) async fn companion_revision(
        &self,
        user: &User,
        revision: u64,
    ) -> Result<SelfRevision, CompanionError> {
        self.context.companions.revision(user.id, revision).await
    }

    pub(crate) async fn companion_history(
        &self,
        user: &User,
    ) -> Result<Vec<SelfRevision>, CompanionError> {
        self.context.companions.history(user.id).await
    }

    /// Saves an owner edit made against `expected_revision`.
    pub(crate) async fn save_companion_self(
        &self,
        user: &User,
        fields: SelfFields,
        expected_revision: u64,
        now: DateTime<Utc>,
    ) -> Result<CompanionSelf, CompanionError> {
        match self
            .context
            .companions
            .save(user.id, fields, expected_revision, Source::Owner, None, now)
            .await?
        {
            SaveOutcome::Applied(saved) | SaveOutcome::Replayed(saved) => Ok(saved),
            SaveOutcome::IdempotencyConflict => Err(CompanionError::InvalidIdempotencyKey),
        }
    }

    pub(crate) async fn undo_companion_self(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<CompanionSelf, CompanionError> {
        self.context.companions.undo(user.id, now).await
    }

    pub(crate) async fn rollback_companion_self(
        &self,
        user: &User,
        to_revision: u64,
        now: DateTime<Utc>,
    ) -> Result<CompanionSelf, CompanionError> {
        self.context
            .companions
            .rollback(user.id, to_revision, now)
            .await
    }

    pub(crate) async fn usage_report(
        &self,
        user: &User,
        window: UsageWindow,
        all_users: bool,
        now: DateTime<Utc>,
    ) -> Result<UsageReport, ObservabilityError> {
        if all_users && !user.is_admin() {
            return Err(ObservabilityError::Forbidden);
        }
        self.context
            .observability
            .report(user.id, all_users, window, now)
            .await
    }

    pub(crate) async fn game_reflection_advice(
        &self,
        user: &User,
        input: &ReflectionAdviceInput,
        now: DateTime<Utc>,
    ) -> Result<ReflectionAdvice, GameAdvisorError> {
        game_advisor::advise(
            &self.context.model_catalog,
            &self.context.behaviors,
            &self.context.observability,
            user.id,
            input,
            now,
        )
        .await
    }

    pub(crate) async fn claim_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        payload_sha256: &str,
        command_class: &str,
        now: DateTime<Utc>,
    ) -> Result<ExecutionClaim, IdentityError> {
        self.context
            .identities
            .claim_execution(user, idempotency_key, payload_sha256, command_class, now)
            .await
    }

    pub(crate) async fn complete_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        self.context
            .identities
            .complete_execution(user, idempotency_key, now)
            .await
    }

    pub(crate) async fn fail_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        self.context
            .identities
            .fail_execution(user, idempotency_key, now)
            .await
    }

    pub(crate) async fn release_execution(
        &self,
        user: &User,
        idempotency_key: &str,
    ) -> Result<(), IdentityError> {
        self.context
            .identities
            .release_execution(user, idempotency_key)
            .await
    }

    pub(crate) async fn is_ready(&self) -> Result<(), IdentityError> {
        self.context.identities.is_ready().await
    }

    pub(crate) async fn redeem_invite(
        &self,
        principal: &Principal,
        token: &str,
        timezone: Tz,
        now: DateTime<Utc>,
    ) -> Result<User, IdentityError> {
        self.context
            .identities
            .redeem_invite(principal, token, timezone, now)
            .await
    }

    pub(crate) async fn create_invite(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<InviteCode, IdentityError> {
        self.context.identities.create_invite(user.id, now).await
    }

    #[allow(
        dead_code,
        reason = "future authenticated adapters link additional owned principals"
    )]
    pub(crate) async fn link_principal(
        &self,
        user: &User,
        principal: &Principal,
        now: DateTime<Utc>,
    ) -> Result<User, IdentityError> {
        self.context
            .identities
            .link_principal(user.id, principal, now)
            .await
    }

    pub(crate) async fn disable_user(
        &self,
        actor: &User,
        target: &User,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        let _guard = self.context.delivery_locks.guard(target.id).await;
        self.context
            .identities
            .disable_user(actor.id, target.id, now)
            .await
    }

    pub(crate) async fn update_timezone(
        &self,
        user: &User,
        timezone: Tz,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        self.context
            .identities
            .update_timezone(user.id, timezone, now)
            .await
    }

    pub(crate) async fn proactive_settings(
        &self,
        user: &User,
    ) -> Result<ProactiveSettings, ProactiveError> {
        self.context.proactive.settings(user.id).await
    }

    pub(crate) async fn terminal_inbox(
        &self,
        user: &User,
        limit: u32,
    ) -> Result<Vec<TerminalInboxItem>, TerminalInboxError> {
        self.context.terminal_inbox.list(user.id, limit).await
    }

    pub(crate) async fn mark_terminal_inbox_read(
        &self,
        user: &User,
        id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<bool, TerminalInboxError> {
        self.context
            .terminal_inbox
            .mark_read(user.id, id, now)
            .await
    }

    pub(crate) async fn set_proactive_enabled(
        &self,
        user: &User,
        enabled: bool,
        target: &DeliveryTarget,
        occurred_at: DateTime<Utc>,
        event_sequence: i64,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        if enabled {
            let alias = self
                .proactive_model_alias
                .as_deref()
                .ok_or(ProactiveError::Unavailable)?;
            let profile = match self
                .context
                .model_catalog
                .model_for_alias(user.id, alias)
                .await
            {
                Ok(profile) => profile,
                Err(CatalogError::ModelUnavailable) => return Err(ProactiveError::Unavailable),
                Err(error) => return Err(ProactiveError::Catalog(error)),
            };
            if !profile.capabilities.structured_output
                || !self
                    .context
                    .identities
                    .owns_delivery_target(user.id, target)
                    .await
                    .map_err(|error| match error {
                        IdentityError::Database(_) => ProactiveError::Identity(error),
                        _ => ProactiveError::Forbidden,
                    })?
            {
                return Err(ProactiveError::Unavailable);
            }
        }
        let _guard = self.context.delivery_locks.guard(user.id).await;
        self.context
            .proactive
            .set_enabled_for_event(
                user.id,
                enabled,
                enabled.then_some(target),
                occurred_at,
                event_sequence,
                now,
            )
            .await
    }

    pub(crate) async fn set_proactive_quiet_hours(
        &self,
        user: &User,
        start: chrono::NaiveTime,
        end: chrono::NaiveTime,
        occurred_at: DateTime<Utc>,
        event_sequence: i64,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        let _guard = self.context.delivery_locks.guard(user.id).await;
        self.context
            .proactive
            .set_quiet_hours_for_event(user.id, start, end, occurred_at, event_sequence, now)
            .await
    }

    pub(crate) async fn set_proactive_daily_limit(
        &self,
        user: &User,
        limit: u8,
        occurred_at: DateTime<Utc>,
        event_sequence: i64,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        let _guard = self.context.delivery_locks.guard(user.id).await;
        self.context
            .proactive
            .set_daily_limit_for_event(user.id, limit, occurred_at, event_sequence, now)
            .await
    }

    pub(crate) async fn set_proactive_snoozed_until(
        &self,
        user: &User,
        until: Option<DateTime<Utc>>,
        occurred_at: DateTime<Utc>,
        event_sequence: i64,
        now: DateTime<Utc>,
    ) -> Result<bool, ProactiveError> {
        let _guard = self.context.delivery_locks.guard(user.id).await;
        self.context
            .proactive
            .set_snoozed_until_for_event(user.id, until, occurred_at, event_sequence, now)
            .await
    }

    pub(crate) async fn submit_turn(
        &self,
        user: &User,
        origin: InvocationOrigin,
        content: &str,
        now: DateTime<Utc>,
    ) -> Result<TurnOutcome, ConversationError> {
        if !source_belongs_to_principal(user, &origin)
            || !self
                .context
                .identities
                .owns_delivery_target(user.id, &origin.delivery_target)
                .await?
        {
            return Err(ConversationError::InvalidOrigin);
        }
        self.conversations
            .respond(user.id, origin, content, now)
            .await
    }

    /// Transcribes a voice note the owner sent, with the model they chose for it and no other.
    pub(crate) async fn transcribe_voice(
        &self,
        user: &User,
        audio: crate::model::transcription::Audio,
    ) -> Result<crate::media::transcribe::Heard, crate::media::MediaError> {
        self.conversations.transcribe_voice(user.id, audio).await
    }

    /// Describes a photo the owner sent, with the model they let see photos and no other.
    pub(crate) async fn describe_photo(
        &self,
        user: &User,
        image: crate::model::types::ImageContent,
    ) -> Result<String, crate::media::MediaError> {
        self.conversations.describe_photo(user.id, image).await
    }

    /// Answers one of the owner's messages again, after removing everything that followed it.
    pub(crate) async fn retry_turn(
        &self,
        user: &User,
        origin: InvocationOrigin,
        message_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<TurnOutcome, ConversationError> {
        if !source_belongs_to_principal(user, &origin)
            || !self
                .context
                .identities
                .owns_delivery_target(user.id, &origin.delivery_target)
                .await?
        {
            return Err(ConversationError::InvalidOrigin);
        }
        self.conversations
            .retry(user.id, origin, message_id, now)
            .await
    }

    /// Removes one of the owner's messages and everything after it, returning its text.
    pub(crate) async fn revert_turn(
        &self,
        user: &User,
        message_id: &str,
    ) -> Result<String, ConversationError> {
        self.conversations.revert(user.id, message_id).await
    }

    /// The stored message for an inbound event, so clients can offer actions on it.
    pub(crate) async fn inbound_message_id(
        &self,
        user: &User,
        source: &crate::transport::SourceEvent,
    ) -> Result<Option<String>, ConversationError> {
        self.conversations
            .store()
            .inbound_message_id(user.id, source)
            .await
    }

    pub(crate) async fn pending_approvals(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<Vec<ApprovalSummary>, ConversationError> {
        self.conversations.pending_approvals(user.id, now).await
    }

    pub(crate) async fn approval_audit(
        &self,
        user: &User,
        all_users: bool,
        days: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<ApprovalAuditEvent>, ConversationError> {
        self.conversations
            .approval_audit(user.id, all_users, days, now)
            .await
    }

    pub(crate) async fn decide_approval(
        &self,
        user: &User,
        approval_id: &str,
        decision: ApprovalDecision,
        provenance: ApprovalProvenance,
        now: DateTime<Utc>,
    ) -> Result<ApprovalResult, ConversationError> {
        self.conversations
            .decide_approval(ApprovalRequest {
                user_id: user.id,
                approval_id,
                decision,
                provenance,
                now,
            })
            .await
    }

    pub(crate) async fn new_conversation(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<String, ConversationError> {
        self.conversations.new_conversation(user.id, now).await
    }

    pub(crate) async fn search_history(
        &self,
        user: &User,
        search: &crate::conversation::search::HistorySearch,
    ) -> Result<Vec<crate::conversation::search::HistoryMatch>, ConversationError> {
        self.conversations.search_history(user.id, search).await
    }

    pub(crate) async fn conversation_exchange(
        &self,
        user: &User,
        message_id: &str,
    ) -> Result<crate::conversation::search::Exchange, ConversationError> {
        self.conversations.exchange(user.id, message_id).await
    }

    pub(crate) async fn active_transcript(
        &self,
        user: &User,
        cursor: Option<&crate::conversation::TranscriptCursor>,
    ) -> Result<crate::conversation::TranscriptPage, ConversationError> {
        self.conversations.active_transcript(user.id, cursor).await
    }

    pub(crate) async fn list_conversations(
        &self,
        user: &User,
        limit: u32,
    ) -> Result<Vec<ConversationSummary>, ConversationError> {
        self.conversations.list_conversations(user.id, limit).await
    }

    pub(crate) async fn activate_conversation(
        &self,
        user: &User,
        conversation_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), ConversationError> {
        self.conversations
            .activate_conversation(user.id, conversation_id, now)
            .await
    }

    pub(crate) async fn delete_conversation(
        &self,
        user: &User,
        conversation_id: Option<&str>,
    ) -> Result<(), ConversationError> {
        self.conversations
            .delete_conversation(user.id, conversation_id)
            .await
    }

    pub(crate) async fn export_conversations(
        &self,
        user: &User,
        conversation_id: Option<&str>,
    ) -> Result<ConversationExport, ConversationError> {
        self.conversations
            .export_conversations(user.id, conversation_id)
            .await
    }

    pub(crate) async fn list_reminders(
        &self,
        user: &User,
        filter: ReminderListFilter,
        limit: u32,
    ) -> Result<Vec<Reminder>, ReminderStoreError> {
        self.context.reminders.list(user.id, filter, limit).await
    }

    pub(crate) async fn remember(
        &self,
        user: &User,
        content: &str,
        scope: crate::memory::MemoryScope,
        source: &SourceEvent,
        now: DateTime<Utc>,
    ) -> Result<CreateMemoryOutcome, MemoryError> {
        let idempotency_key = direct_memory_idempotency_key(source);
        self.context
            .memories
            .create_explicit(
                user.id,
                content,
                crate::memory::MemoryCategory::Other,
                scope,
                &idempotency_key,
                None,
                now,
            )
            .await
    }

    pub(crate) async fn list_memories(
        &self,
        user: &User,
        filter: MemoryFilter,
        limit: u32,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        self.context.memories.list(user.id, filter, limit).await
    }

    pub(crate) async fn show_memory(
        &self,
        user: &User,
        id: MemoryId,
    ) -> Result<MemoryRecord, MemoryError> {
        self.context.memories.show(user.id, id).await
    }

    pub(crate) async fn edit_memory(
        &self,
        user: &User,
        id: MemoryId,
        content: &str,
        now: DateTime<Utc>,
    ) -> Result<EditMemoryOutcome, MemoryError> {
        self.context.memories.edit(user.id, id, content, now).await
    }

    pub(crate) async fn supersede_memory(
        &self,
        user: &User,
        id: MemoryId,
        content: &str,
        source: &SourceEvent,
        now: DateTime<Utc>,
    ) -> Result<SupersedeMemoryOutcome, MemoryError> {
        self.context
            .memories
            .supersede(
                user.id,
                id,
                content,
                None,
                &memory_supersede_idempotency_key(source, id),
                None,
                now,
            )
            .await
    }

    pub(crate) async fn set_memory_expiration(
        &self,
        user: &User,
        id: MemoryId,
        expires_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<bool, MemoryError> {
        self.context
            .memories
            .set_expiration(user.id, id, expires_at, now)
            .await
    }

    /// The memories used for the latest answer in the active conversation, and why.
    pub(crate) async fn answer_memories(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<Option<crate::memory::AnswerMemories>, MemoryError> {
        self.context
            .memories
            .answer_memories(user.id, None, now)
            .await
    }

    pub(crate) async fn follow_ups(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<Vec<FollowUp>, FollowUpError> {
        self.context.follow_ups.list(user.id, now).await
    }

    pub(crate) async fn scheduled_follow_ups(&self, user: &User) -> Result<u64, FollowUpError> {
        self.context.follow_ups.scheduled_count(user.id).await
    }

    pub(crate) async fn cancel_follow_up(
        &self,
        user: &User,
        id: FollowUpId,
        now: DateTime<Utc>,
    ) -> Result<CancelFollowUpOutcome, FollowUpError> {
        self.context.follow_ups.cancel(user.id, id, now).await
    }

    pub(crate) async fn undo_correction(
        &self,
        user: &User,
        id: MemoryId,
        now: DateTime<Utc>,
    ) -> Result<crate::memory::UndoneCorrection, MemoryError> {
        self.context
            .memories
            .undo_correction(user.id, id, now)
            .await
    }

    pub(crate) async fn forget_memory(
        &self,
        user: &User,
        id: MemoryId,
    ) -> Result<bool, MemoryError> {
        self.context.memories.forget(user.id, id).await
    }

    pub(crate) async fn export_memories(
        &self,
        user: &User,
        id: Option<MemoryId>,
    ) -> Result<MemoryExport, MemoryError> {
        self.context.memories.export(user.id, id).await
    }

    pub(crate) async fn memory_inference_enabled(&self, user: &User) -> Result<bool, MemoryError> {
        self.context.memories.inference_enabled(user.id).await
    }

    pub(crate) async fn set_memory_inference_enabled(
        &self,
        user: &User,
        enabled: bool,
        now: DateTime<Utc>,
    ) -> Result<(), MemoryError> {
        if enabled {
            let alias = self
                .memory_model_alias
                .as_deref()
                .ok_or(MemoryError::InferenceUnavailable)?;
            let profile = match self
                .context
                .model_catalog
                .model_for_alias(user.id, alias)
                .await
            {
                Ok(profile) => profile,
                Err(CatalogError::ModelUnavailable) => {
                    return Err(MemoryError::InferenceUnavailable);
                }
                Err(error) => return Err(MemoryError::Catalog(error)),
            };
            if !profile.capabilities.structured_output {
                return Err(MemoryError::InferenceUnavailable);
            }
        }
        self.context
            .memories
            .set_inference_enabled(user.id, enabled, now)
            .await
    }

    pub(crate) async fn cancel_reminder(
        &self,
        user: &User,
        id: Uuid,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CancelReminderOutcome, ReminderStoreError> {
        let _guard = self.context.delivery_locks.guard(user.id).await;
        self.context
            .reminders
            .cancel(user.id, id, idempotency_key, now)
            .await
    }

    pub(crate) async fn snooze_reminder(
        &self,
        user: &User,
        id: Uuid,
        snoozed_until: DateTime<Utc>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<SnoozeReminderOutcome, ReminderStoreError> {
        let _guard = self.context.delivery_locks.guard(user.id).await;
        self.context
            .reminders
            .snooze(user.id, id, snoozed_until, idempotency_key, now)
            .await
    }

    pub(crate) async fn create_automation(
        &self,
        user: &User,
        request: &CreateAutomationRequest,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        self.context
            .automations
            .create(user.id, request, idempotency_key, now)
            .await
    }

    pub(crate) async fn create_agent_routine(
        &self,
        user: &User,
        request: &CreateAutomationRequest,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        self.context
            .automations
            .create(user.id, request, idempotency_key, now)
            .await
    }

    /// The project the owner's active conversation is attached to, for the terminal's status
    /// line.
    pub(crate) async fn active_project_name(
        &self,
        user: &User,
    ) -> Result<Option<String>, ConversationError> {
        self.conversations
            .store()
            .active_project_name(user.id)
            .await
    }

    pub(crate) async fn selected_model_alias(&self, user: &User) -> Result<String, CatalogError> {
        Ok(self
            .context
            .model_catalog
            .model_for_user(user.id)
            .await?
            .alias)
    }

    pub(crate) async fn list_agent_routines(
        &self,
        user: &User,
        filter: AutomationListFilter,
        limit: u32,
    ) -> Result<Vec<AgentRoutine>, AutomationError> {
        self.context
            .automations
            .list_agent_routines(user.id, filter, limit)
            .await
    }

    pub(crate) async fn show_agent_routine(
        &self,
        user: &User,
        id: AutomationId,
    ) -> Result<AgentRoutine, AutomationError> {
        self.context
            .automations
            .show_agent_routine(user.id, id)
            .await
    }

    pub(crate) async fn list_agent_runs(
        &self,
        user: &User,
        automation_id: Option<AutomationId>,
        limit: u32,
    ) -> Result<Vec<AgentRunActivity>, AutomationError> {
        self.context
            .automations
            .list_agent_runs(user.id, automation_id, limit)
            .await
    }

    pub(crate) async fn show_agent_run(
        &self,
        user: &User,
        id: &str,
    ) -> Result<AgentRunActivityDetail, AutomationError> {
        self.context.automations.show_agent_run(user.id, id).await
    }

    pub(crate) async fn agent_routine_dashboard(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<Vec<AgentRoutineDashboardItem>, AutomationError> {
        self.context
            .automations
            .agent_routine_dashboard(user.id, now)
            .await
    }

    pub(crate) async fn set_agent_routine_action_policy(
        &self,
        user: &User,
        id: AutomationId,
        policy: RoutineActionPolicy,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        self.context
            .automations
            .set_agent_routine_action_policy(user.id, id, policy, now)
            .await
    }

    pub(crate) async fn set_agent_routine_action_scope(
        &self,
        user: &User,
        id: AutomationId,
        scope: RoutineActionScope,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        self.context
            .automations
            .set_agent_routine_action_scope(user.id, id, scope, now)
            .await
    }

    pub(crate) async fn set_agent_routine_goal(
        &self,
        user: &User,
        id: AutomationId,
        goal: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        self.context
            .automations
            .set_agent_routine_goal(user.id, id, goal, now)
            .await
    }

    pub(crate) async fn set_agent_routine_schedule(
        &self,
        user: &User,
        id: AutomationId,
        recurrence: RecurrenceRule,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        self.context
            .automations
            .set_agent_routine_schedule(user.id, id, recurrence, now)
            .await
    }

    pub(crate) async fn validate_model_alias(
        &self,
        user: &User,
        alias: &str,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .model_for_alias(user.id, alias)
            .await?;
        Ok(())
    }

    pub(crate) async fn set_agent_routine_model(
        &self,
        user: &User,
        id: AutomationId,
        model_alias: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        self.context
            .automations
            .set_agent_routine_model(user.id, id, model_alias, now)
            .await
    }

    pub(crate) async fn set_agent_routine_skill(
        &self,
        user: &User,
        id: AutomationId,
        pin: Option<&crate::automation::SkillPin>,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        self.context
            .automations
            .set_agent_routine_skill(user.id, id, pin, now)
            .await
    }

    pub(crate) async fn run_agent_routine_now(
        &self,
        user: &User,
        id: AutomationId,
        now: DateTime<Utc>,
    ) -> Result<AgentRoutine, AutomationError> {
        self.context
            .automations
            .run_agent_routine_now(user.id, id, now)
            .await
    }

    pub(crate) async fn list_agent_actions(
        &self,
        user: &User,
        active_only: bool,
        limit: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<AgentActionSummary>, AutomationError> {
        self.context
            .automations
            .list_agent_actions(user.id, active_only, limit, now)
            .await
    }

    pub(crate) async fn show_agent_action(
        &self,
        user: &User,
        id: &str,
        now: DateTime<Utc>,
    ) -> Result<AgentActionSummary, AutomationError> {
        self.context
            .automations
            .show_agent_action(user.id, id, now)
            .await
    }

    pub(crate) async fn decide_agent_action(
        &self,
        user: &User,
        id: &str,
        approve: bool,
        method: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AutomationError> {
        self.context
            .automations
            .decide_agent_action(AgentActionDecisionRequest {
                user_id: user.id,
                id,
                approve,
                identity_id: &user.identity_id,
                decision_transport: user.principal.transport.as_str(),
                decision_method: method,
                now,
            })
            .await
    }

    pub(crate) async fn list_automations(
        &self,
        user: &User,
        filter: AutomationListFilter,
        limit: u32,
    ) -> Result<Vec<Automation>, AutomationError> {
        self.context.automations.list(user.id, filter, limit).await
    }

    pub(crate) async fn show_automation(
        &self,
        user: &User,
        id: AutomationId,
    ) -> Result<Automation, AutomationError> {
        self.context.automations.show(user.id, id).await
    }

    pub(crate) async fn today_delivery(
        &self,
        user: &User,
    ) -> Result<Option<Automation>, AutomationError> {
        self.context.automations.today_delivery(user.id).await
    }

    pub(crate) async fn set_today_delivery(
        &self,
        user: &User,
        delivery_target: &DeliveryTarget,
        recurrence: RecurrenceRule,
        now: DateTime<Utc>,
    ) -> Result<Automation, AutomationError> {
        self.context
            .automations
            .set_today_delivery(user.id, delivery_target, user.timezone, recurrence, now)
            .await
    }

    pub(crate) async fn pause_automation(
        &self,
        user: &User,
        id: AutomationId,
        expected_revision: Option<u64>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        self.context
            .automations
            .pause(user.id, id, expected_revision, idempotency_key, now)
            .await
    }

    pub(crate) async fn resume_automation(
        &self,
        user: &User,
        id: AutomationId,
        expected_revision: Option<u64>,
        resolution: Option<ResumeResolution>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        self.context
            .automations
            .resume(
                user.id,
                id,
                expected_revision,
                resolution,
                idempotency_key,
                now,
            )
            .await
    }

    pub(crate) async fn cancel_automation(
        &self,
        user: &User,
        id: AutomationId,
        expected_revision: Option<u64>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<AutomationMutationOutcome, AutomationError> {
        self.context
            .automations
            .cancel(user.id, id, expected_revision, idempotency_key, now)
            .await
    }

    pub(crate) async fn create_todo(
        &self,
        user: &User,
        request: &CreateTodoRequest,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.context
            .todos
            .create(user.id, request, idempotency_key, now)
            .await
    }

    pub(crate) async fn list_todos(
        &self,
        user: &User,
        filter: TodoListFilter,
        limit: u32,
        now: DateTime<Utc>,
    ) -> Result<Vec<Todo>, TodoError> {
        self.context.todos.list(user.id, filter, limit, now).await
    }

    pub(crate) async fn show_todo(
        &self,
        user: &User,
        id: TodoId,
    ) -> Result<TodoDetails, TodoError> {
        self.context.todos.show(user.id, id).await
    }

    pub(crate) async fn create_project(
        &self,
        user: &User,
        name: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        self.context
            .projects
            .create(user.id, name, idempotency_key, now)
            .await
    }

    pub(crate) async fn list_projects(
        &self,
        user: &User,
        filter: ProjectListFilter,
        limit: u32,
    ) -> Result<Vec<Project>, ProjectError> {
        self.context.projects.list(user.id, filter, limit).await
    }

    pub(crate) async fn list_skills(&self, user: &User) -> Result<Vec<SkillSummary>, SkillError> {
        self.context.skills.list(user.id).await
    }

    pub(crate) async fn show_skill(
        &self,
        user: &User,
        name: &str,
        revision: Option<u64>,
    ) -> Result<Skill, SkillError> {
        self.context.skills.get(user.id, name, revision).await
    }

    pub(crate) async fn skill_history(
        &self,
        user: &User,
        name: &str,
    ) -> Result<Vec<SkillRevisionInfo>, SkillError> {
        self.context.skills.history(user.id, name).await
    }

    pub(crate) async fn rollback_skill(
        &self,
        user: &User,
        name: &str,
        to_revision: u64,
        now: DateTime<Utc>,
    ) -> Result<Skill, SkillError> {
        self.context
            .skills
            .rollback(user.id, name, to_revision, now)
            .await
    }

    pub(crate) async fn export_skill(&self, user: &User, name: &str) -> Result<String, SkillError> {
        Ok(crate::skill::file::render(
            &self.context.skills.get(user.id, name, None).await?,
        ))
    }

    /// Reads and validates a `SKILL.md` file without saving it. Local paths are only
    /// readable by the owner, since they expose the host's files.
    pub(crate) async fn preview_skill_import(
        &self,
        user: &User,
        source: &str,
    ) -> Result<SkillImportPreview, SkillFileError> {
        let bytes = crate::skill::file::read_source(source, user.is_admin()).await?;
        let file = crate::skill::file::parse(&bytes)?;
        let current = match self.context.skills.get(user.id, &file.name, None).await {
            Ok(skill) => skill.revision,
            Err(SkillError::NotFound) => 0,
            Err(error) => return Err(error.into()),
        };
        Ok(SkillImportPreview {
            draft: file.draft(current)?,
            code: crate::skill::file::confirmation_code(&bytes, current),
        })
    }

    /// Saves a previewed import if the file and the skill are unchanged since `code` was shown.
    pub(crate) async fn import_skill(
        &self,
        user: &User,
        source: &str,
        code: &str,
        now: DateTime<Utc>,
    ) -> Result<Skill, SkillFileError> {
        let preview = self.preview_skill_import(user, source).await?;
        if preview.code != code.to_ascii_lowercase() {
            return Err(SkillFileError::ConfirmationMismatch);
        }
        let key = format!("skill-import:{}", preview.code);
        match self
            .context
            .skills
            .save(user.id, &preview.draft, &key, now)
            .await?
        {
            SkillSaveOutcome::Applied(skill) | SkillSaveOutcome::Replayed(skill) => Ok(skill),
            SkillSaveOutcome::IdempotencyConflict => Err(SkillFileError::ConfirmationMismatch),
        }
    }

    pub(crate) async fn delete_skill(&self, user: &User, name: &str) -> Result<(), SkillError> {
        self.context.skills.delete(user.id, name).await
    }

    pub(crate) async fn show_project(
        &self,
        user: &User,
        id: ProjectId,
    ) -> Result<ProjectDetails, ProjectError> {
        self.context.projects.show(user.id, id).await
    }

    /// Returns to a project: reopens its most recently active conversation, or starts a new
    /// conversation attached to it when it has none.
    pub(crate) async fn resume_project(
        &self,
        user: &User,
        id: ProjectId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ResumedProject, ResumeProjectError> {
        let project = self.context.projects.show(user.id, id).await?.project;
        if project.status != crate::project::ProjectStatus::Active {
            return Err(ResumeProjectError::Project(ProjectError::Archived));
        }
        if let Some((conversation_id, active_at)) = self
            .context
            .projects
            .latest_conversation(user.id, id)
            .await?
        {
            self.conversations
                .activate_conversation(user.id, &conversation_id, now)
                .await?;
            return Ok(ResumedProject {
                project,
                last_active_at: Some(active_at),
            });
        }
        let conversation_id = self.conversations.new_conversation(user.id, now).await?;
        let outcome = self
            .context
            .projects
            .attach(
                user.id,
                id,
                project.revision,
                ProjectResourceKind::Conversation,
                &conversation_id,
                idempotency_key,
                now,
            )
            .await?;
        let ProjectMutationOutcome::Applied(project) = outcome else {
            return Err(ResumeProjectError::Conflict);
        };
        Ok(ResumedProject {
            project,
            last_active_at: None,
        })
    }

    pub(crate) async fn project_notes(
        &self,
        user: &User,
        id: ProjectId,
    ) -> Result<Vec<crate::project::notes::ProjectNote>, ProjectError> {
        self.context.projects.notes(user.id, id).await
    }

    pub(crate) async fn project_catch_up(
        &self,
        user: &User,
        id: ProjectId,
        now: DateTime<Utc>,
    ) -> Result<crate::project::notes::ProjectCatchUp, ProjectError> {
        self.context.projects.catch_up(user.id, id, now).await
    }

    pub(crate) async fn rename_project(
        &self,
        user: &User,
        id: ProjectId,
        expected_revision: u64,
        name: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        self.context
            .projects
            .rename(user.id, id, expected_revision, name, idempotency_key, now)
            .await
    }

    pub(crate) async fn archive_project(
        &self,
        user: &User,
        id: ProjectId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        self.context
            .projects
            .archive(user.id, id, expected_revision, idempotency_key, now)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn attach_project_resource(
        &self,
        user: &User,
        id: ProjectId,
        expected_revision: u64,
        kind: ProjectResourceKind,
        resource_id: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        self.context
            .projects
            .attach(
                user.id,
                id,
                expected_revision,
                kind,
                resource_id,
                idempotency_key,
                now,
            )
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn detach_project_resource(
        &self,
        user: &User,
        id: ProjectId,
        expected_revision: u64,
        kind: ProjectResourceKind,
        resource_id: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<ProjectMutationOutcome, ProjectError> {
        self.context
            .projects
            .detach(
                user.id,
                id,
                expected_revision,
                kind,
                resource_id,
                idempotency_key,
                now,
            )
            .await
    }

    pub(crate) async fn project_dashboard(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<Vec<ProjectHealth>, ProjectError> {
        self.context.projects.dashboard(user.id, now).await
    }

    pub(crate) async fn project_review(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<Vec<ProjectReviewItem>, ProjectError> {
        self.context.projects.review(user.id, now).await
    }

    pub(crate) async fn add_calendar_source(
        &self,
        user: &User,
        name: &str,
        locator: &str,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CalendarSource, CalendarError> {
        self.context
            .calendars
            .add_source(user.id, name, locator, idempotency_key, now)
            .await
    }

    pub(crate) async fn calendar_sources(
        &self,
        user: &User,
    ) -> Result<Vec<CalendarSource>, CalendarError> {
        self.context.calendars.list_sources(user.id).await
    }

    pub(crate) async fn refresh_calendar_source(
        &self,
        user: &User,
        source_id: CalendarSourceId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CalendarSource, CalendarError> {
        self.context
            .calendars
            .refresh(
                user.id,
                source_id,
                expected_revision,
                user.timezone,
                idempotency_key,
                now,
            )
            .await
    }

    pub(crate) async fn set_calendar_sync(
        &self,
        user: &User,
        source_id: CalendarSourceId,
        expected_revision: u64,
        cadence: Option<CalendarSyncCadence>,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CalendarSource, CalendarError> {
        self.context
            .calendars
            .set_sync_cadence(
                user.id,
                source_id,
                expected_revision,
                cadence,
                idempotency_key,
                now,
            )
            .await
    }

    pub(crate) async fn remove_calendar_source(
        &self,
        user: &User,
        source_id: CalendarSourceId,
        expected_revision: u64,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CalendarSource, CalendarError> {
        self.context
            .calendars
            .remove_source(user.id, source_id, expected_revision, idempotency_key, now)
            .await
    }

    pub(crate) async fn calendar_agenda(
        &self,
        user: &User,
        days: u32,
        now: DateTime<Utc>,
    ) -> Result<CalendarAgenda, CalendarError> {
        self.context
            .calendars
            .agenda(user.id, user.timezone, now, days)
            .await
    }

    pub(crate) async fn today(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<TodaySnapshot, TodayError> {
        self.today_loader().load(user.id, user.timezone, now).await
    }

    pub(crate) fn today_loader(&self) -> TodayLoader {
        TodayLoader {
            todos: self.context.todos.clone(),
            reminders: self.context.reminders.clone(),
            conversations: self.conversations.store().clone(),
            automations: self.context.automations.clone(),
            projects: self.context.projects.clone(),
            calendars: self.context.calendars.clone(),
        }
    }

    pub(crate) async fn update_todo(
        &self,
        user: &User,
        id: TodoId,
        patch: &TodoPatch,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.context
            .todos
            .update(user.id, id, patch, idempotency_key, now)
            .await
    }

    pub(crate) async fn complete_todo(
        &self,
        user: &User,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.context
            .todos
            .complete(user.id, id, idempotency_key, now)
            .await
    }

    pub(crate) async fn reopen_todo(
        &self,
        user: &User,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.context
            .todos
            .reopen(user.id, id, idempotency_key, now)
            .await
    }

    pub(crate) async fn cancel_todo(
        &self,
        user: &User,
        id: TodoId,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<TodoMutationOutcome, TodoError> {
        self.context
            .todos
            .cancel(user.id, id, idempotency_key, now)
            .await
    }

    pub(crate) async fn selectable_models(
        &self,
        user: &User,
    ) -> Result<SelectableModels, CatalogError> {
        self.context.model_catalog.selectable_models(user.id).await
    }

    /// The models the owner lets see their photos and hear their voice notes.
    pub(crate) async fn media_models(
        &self,
        user: &User,
    ) -> Result<crate::model::catalog::MediaModels, CatalogError> {
        self.context.model_catalog.media_models(user.id).await
    }

    pub(crate) async fn set_vision_model(
        &self,
        user: &User,
        alias: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .set_vision_model(user.id, alias, now)
            .await
    }

    /// `choice` is a model source's name and the speech model's id there.
    pub(crate) async fn set_transcription_model(
        &self,
        user: &User,
        choice: Option<(&str, &str)>,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .set_transcription_model(user.id, choice, now)
            .await
    }

    pub(crate) async fn select_model(
        &self,
        user: &User,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .select_model(user.id, alias, now)
            .await
    }

    pub(crate) async fn cached_candidates(
        &self,
        user: &User,
        source: &str,
    ) -> Result<Vec<crate::model::discovery::Candidate>, CatalogError> {
        self.context
            .model_catalog
            .cached_candidates(user.id, source)
            .await
    }

    pub(crate) async fn browse_models(
        &self,
        user: &User,
        source: &str,
        refresh: bool,
        now: DateTime<Utc>,
    ) -> Result<crate::model::discovery::BrowseResult, CatalogError> {
        self.context
            .model_catalog
            .browse(user.id, source, refresh, now)
            .await
    }

    pub(crate) async fn enable_model_choice(
        &self,
        user: &User,
        source: &str,
        choice: &str,
        alias: Option<&str>,
        options: crate::model::discovery::Overrides,
        now: DateTime<Utc>,
    ) -> Result<String, CatalogError> {
        self.context
            .model_catalog
            .enable_choice(user.id, source, choice, alias, options, now)
            .await
    }

    pub(crate) async fn reset_model_selection(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .reset_model_selection(user.id, now)
            .await
    }

    pub(crate) async fn save_provider_key(
        &self,
        user: &User,
        name: &str,
        key: String,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .save_provider_key(user.id, name, key, Utc::now())
            .await
    }

    pub(crate) async fn list_providers(
        &self,
        user: &User,
    ) -> Result<Vec<ModelProvider>, CatalogError> {
        self.context.model_catalog.list_providers(user.id).await
    }

    pub(crate) async fn model_catalog(
        &self,
        user: &User,
    ) -> Result<(ModelProfile, Vec<ModelProfile>), CatalogError> {
        let models = self.context.model_catalog.list_models(user.id).await?;
        let default = self.context.model_catalog.default_model().await?;
        Ok((default, models))
    }

    pub(crate) async fn add_provider(
        &self,
        user: &User,
        provider: &NewProvider,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .add_provider(user.id, provider, now)
            .await
    }

    pub(crate) async fn disable_provider(
        &self,
        user: &User,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .disable_provider(user.id, name, now)
            .await
    }

    pub(crate) async fn add_model(
        &self,
        user: &User,
        model: &NewModelProfile,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .add_model(user.id, model, now)
            .await
    }

    pub(crate) async fn set_default_model(
        &self,
        user: &User,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .set_default_model(user.id, alias, now)
            .await
    }

    pub(crate) async fn disable_model(
        &self,
        user: &User,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.context
            .model_catalog
            .disable_model(user.id, alias, now)
            .await
    }
}

fn source_belongs_to_principal(user: &User, origin: &InvocationOrigin) -> bool {
    origin.source.transport == user.principal.transport
        && origin.source.scope == user.principal.external_id
}

fn direct_memory_idempotency_key(source: &SourceEvent) -> String {
    format!(
        "remember:v1:{}:{}:{}",
        source.transport,
        source.scope,
        source.operation_id.as_str()
    )
}

fn memory_supersede_idempotency_key(source: &SourceEvent, id: MemoryId) -> String {
    format!(
        "memory-supersede:v1:{}:{}:{}:{id}",
        source.transport,
        source.scope,
        source.operation_id.as_str()
    )
}

/// A project the owner returned to. Its conversation is now their active one.
pub(crate) struct ResumedProject {
    pub(crate) project: crate::project::Project,
    /// When the reopened conversation was last active; `None` for a new conversation.
    pub(crate) last_active_at: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub(crate) enum ResumeProjectError {
    Project(ProjectError),
    Conversation(ConversationError),
    /// The new conversation could not be attached because the request was already handled
    /// differently.
    Conflict,
}

impl From<ProjectError> for ResumeProjectError {
    fn from(error: ProjectError) -> Self {
        Self::Project(error)
    }
}

impl From<ConversationError> for ResumeProjectError {
    fn from(error: ConversationError) -> Self {
        Self::Conversation(error)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        conversation::InvocationOrigin,
        identity::{User, UserId, UserRole, UserStatus},
        memory::MemoryId,
        transport::{DeliveryTarget, ExternalId, OperationId, Principal, SourceEvent, Transport},
    };

    use super::{
        direct_memory_idempotency_key, memory_supersede_idempotency_key,
        source_belongs_to_principal,
    };

    #[test]
    fn validates_source_scope_independently_from_delivery_target() {
        let transport = Transport::new("http").unwrap();
        let address = ExternalId::new("user-1").unwrap();
        let user = User {
            id: UserId::from_i64(1),
            identity_id: "identity-1".to_owned(),
            principal: Principal::new(transport.clone(), address.clone()),
            role: UserRole::Member,
            status: UserStatus::Active,
            timezone: chrono_tz::UTC,
        };
        let source = SourceEvent::new(
            transport.clone(),
            ExternalId::new("user-1").unwrap(),
            OperationId::new("event").unwrap(),
            b"payload",
        );
        let valid = InvocationOrigin {
            source: source.clone(),
            delivery_target: DeliveryTarget::new(transport.clone(), address),
            timezone: chrono_tz::UTC,
        };
        let redirected = InvocationOrigin {
            source,
            delivery_target: DeliveryTarget::new(transport, ExternalId::new("user-2").unwrap()),
            timezone: chrono_tz::UTC,
        };

        assert!(source_belongs_to_principal(&user, &valid));
        assert!(source_belongs_to_principal(&user, &redirected));
    }

    #[test]
    fn direct_memory_keys_are_stable_bounded_source_tuples() {
        let source = SourceEvent::new(
            Transport::new("t".repeat(64)).unwrap(),
            ExternalId::new("s".repeat(512)).unwrap(),
            OperationId::new("o".repeat(512)).unwrap(),
            b"content is deliberately excluded",
        );

        let key = direct_memory_idempotency_key(&source);
        assert_eq!(key, direct_memory_idempotency_key(&source));
        assert!(key.len() <= 1_152);
        assert!(key.contains(&"s".repeat(512)));
        assert!(key.contains(&"o".repeat(512)));
        assert!(!key.contains("content is deliberately excluded"));

        let memory_id = MemoryId::new();
        let supersede_key = memory_supersede_idempotency_key(&source, memory_id);
        assert_eq!(
            supersede_key,
            memory_supersede_idempotency_key(&source, memory_id)
        );
        assert!(supersede_key.ends_with(&memory_id.to_string()));
        assert!(!supersede_key.contains("content is deliberately excluded"));
    }
}
