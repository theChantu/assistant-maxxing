use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use uuid::Uuid;

use crate::{
    api_token::{
        ApiTokenError, ApiTokenId, ApiTokenMetadata, ApiTokenStore, CreatedApiToken, authenticate,
    },
    conversation::{
        ApprovalDecision, ApprovalProvenance, ApprovalResult, ApprovalSummary, ConversationError,
        ConversationExport, ConversationSummary, InvocationOrigin, TurnOutcome,
        service::{ApprovalRequest, ConversationService},
    },
    identity::{ExecutionClaim, IdentityError, IdentityStore, InviteCode, User},
    model::{
        ModelProfile, ModelProvider, NewModelProfile, NewProvider,
        catalog::{CatalogError, ModelCatalogStore, SelectableModels},
    },
    reminder::{
        CancelReminderOutcome, Reminder, ReminderListFilter, ReminderOperationLocks,
        store::{ReminderStore, StoreError as ReminderStoreError},
    },
    transport::{DeliveryTarget, Principal, Transport},
};

#[derive(Clone)]
pub(crate) struct ApplicationServices {
    api_tokens: ApiTokenStore,
    conversations: ConversationService,
    identities: IdentityStore,
    model_catalog: ModelCatalogStore,
    reminders: ReminderStore,
    reminder_operation_locks: ReminderOperationLocks,
}

impl ApplicationServices {
    pub(crate) fn new(
        api_tokens: ApiTokenStore,
        conversations: ConversationService,
        identities: IdentityStore,
        model_catalog: ModelCatalogStore,
        reminders: ReminderStore,
        reminder_operation_locks: ReminderOperationLocks,
    ) -> Self {
        Self {
            api_tokens,
            conversations,
            identities,
            model_catalog,
            reminders,
            reminder_operation_locks,
        }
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
        authenticate(&self.api_tokens, &self.identities, credential, now).await
    }

    pub(crate) async fn create_api_token(
        &self,
        user: &User,
        label: &str,
        now: DateTime<Utc>,
    ) -> Result<CreatedApiToken, ApiTokenError> {
        self.api_tokens.create(user.id, label, now).await
    }

    pub(crate) async fn list_api_tokens(
        &self,
        user: &User,
    ) -> Result<Vec<ApiTokenMetadata>, ApiTokenError> {
        self.api_tokens.list(user.id).await
    }

    pub(crate) async fn revoke_api_token(
        &self,
        user: &User,
        token_id: ApiTokenId,
        now: DateTime<Utc>,
    ) -> Result<(), ApiTokenError> {
        self.api_tokens.revoke(user.id, token_id, now).await
    }

    pub(crate) async fn resolve_principal(
        &self,
        principal: &Principal,
    ) -> Result<Option<User>, IdentityError> {
        self.identities.resolve_principal(principal).await
    }

    pub(crate) async fn resolve_delivery_target(
        &self,
        user: &User,
        transport: &Transport,
    ) -> Result<Option<DeliveryTarget>, IdentityError> {
        self.identities
            .owned_delivery_target(user.id, transport)
            .await
    }

    pub(crate) async fn claim_http_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        payload_sha256: &str,
        command_class: &str,
        now: DateTime<Utc>,
    ) -> Result<ExecutionClaim, IdentityError> {
        self.identities
            .claim_http_execution(user, idempotency_key, payload_sha256, command_class, now)
            .await
    }

    pub(crate) async fn complete_http_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        self.identities
            .complete_http_execution(user, idempotency_key, now)
            .await
    }

    pub(crate) async fn fail_http_execution(
        &self,
        user: &User,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        self.identities
            .fail_http_execution(user, idempotency_key, now)
            .await
    }

    pub(crate) async fn release_http_execution(
        &self,
        user: &User,
        idempotency_key: &str,
    ) -> Result<(), IdentityError> {
        self.identities
            .release_http_execution(user, idempotency_key)
            .await
    }

    pub(crate) async fn is_ready(&self) -> Result<(), IdentityError> {
        self.identities.is_ready().await
    }

    pub(crate) async fn redeem_invite(
        &self,
        principal: &Principal,
        token: &str,
        timezone: Tz,
        now: DateTime<Utc>,
    ) -> Result<User, IdentityError> {
        self.identities
            .redeem_invite(principal, token, timezone, now)
            .await
    }

    pub(crate) async fn create_invite(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<InviteCode, IdentityError> {
        self.identities.create_invite(user.id, now).await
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
        self.identities
            .link_principal(user.id, principal, now)
            .await
    }

    pub(crate) async fn disable_user(
        &self,
        actor: &User,
        target: &User,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        let _guard = self.reminder_operation_locks.guard(target.id).await;
        self.identities.disable_user(actor.id, target.id, now).await
    }

    pub(crate) async fn update_timezone(
        &self,
        user: &User,
        timezone: Tz,
        now: DateTime<Utc>,
    ) -> Result<(), IdentityError> {
        self.identities
            .update_timezone(user.id, timezone, now)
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

    pub(crate) async fn pending_approvals(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<Vec<ApprovalSummary>, ConversationError> {
        self.conversations.pending_approvals(user.id, now).await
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
        self.reminders.list(user.id, filter, limit).await
    }

    pub(crate) async fn cancel_reminder(
        &self,
        user: &User,
        id: Uuid,
        idempotency_key: &str,
        now: DateTime<Utc>,
    ) -> Result<CancelReminderOutcome, ReminderStoreError> {
        self.reminders
            .cancel(user.id, id, idempotency_key, now)
            .await
    }

    pub(crate) async fn selectable_models(
        &self,
        user: &User,
    ) -> Result<SelectableModels, CatalogError> {
        self.model_catalog.selectable_models(user.id).await
    }

    pub(crate) async fn select_model(
        &self,
        user: &User,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.model_catalog.select_model(user.id, alias, now).await
    }

    pub(crate) async fn reset_model_selection(
        &self,
        user: &User,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.model_catalog.reset_model_selection(user.id, now).await
    }

    pub(crate) async fn list_providers(
        &self,
        user: &User,
    ) -> Result<Vec<ModelProvider>, CatalogError> {
        self.model_catalog.list_providers(user.id).await
    }

    pub(crate) async fn model_catalog(
        &self,
        user: &User,
    ) -> Result<(ModelProfile, Vec<ModelProfile>), CatalogError> {
        let models = self.model_catalog.list_models(user.id).await?;
        let default = self.model_catalog.default_model().await?;
        Ok((default, models))
    }

    pub(crate) async fn add_provider(
        &self,
        user: &User,
        provider: &NewProvider,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.model_catalog
            .add_provider(user.id, provider, now)
            .await
    }

    pub(crate) async fn disable_provider(
        &self,
        user: &User,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.model_catalog
            .disable_provider(user.id, name, now)
            .await
    }

    pub(crate) async fn add_model(
        &self,
        user: &User,
        model: &NewModelProfile,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.model_catalog.add_model(user.id, model, now).await
    }

    pub(crate) async fn set_default_model(
        &self,
        user: &User,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.model_catalog
            .set_default_model(user.id, alias, now)
            .await
    }

    pub(crate) async fn disable_model(
        &self,
        user: &User,
        alias: &str,
        now: DateTime<Utc>,
    ) -> Result<(), CatalogError> {
        self.model_catalog.disable_model(user.id, alias, now).await
    }
}

fn source_belongs_to_principal(user: &User, origin: &InvocationOrigin) -> bool {
    origin.source.transport == user.principal.transport
        && origin.source.scope == user.principal.external_id
}

#[cfg(test)]
mod tests {
    use crate::{
        conversation::InvocationOrigin,
        identity::{User, UserId, UserRole, UserStatus},
        transport::{DeliveryTarget, ExternalId, OperationId, Principal, SourceEvent, Transport},
    };

    use super::source_belongs_to_principal;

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
}
