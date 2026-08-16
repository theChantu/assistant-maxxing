use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use uuid::Uuid;

use crate::{
    conversation::{
        ApprovalDecision, ApprovalProvenance, ApprovalResult, ApprovalSummary, ConversationError,
        ConversationExport, ConversationSummary, InvocationOrigin, TurnOutcome,
        service::{ApprovalRequest, ConversationService},
    },
    identity::{IdentityError, IdentityStore, InviteCode, User},
    model::{
        ModelProfile, ModelProvider, NewModelProfile, NewProvider,
        catalog::{CatalogError, ModelCatalogStore, SelectableModels},
    },
    reminder::{
        CancelReminderOutcome, Reminder, ReminderListFilter, ReminderOperationLocks,
        store::{ReminderStore, StoreError as ReminderStoreError},
    },
    transport::Principal,
};

#[derive(Clone)]
pub(crate) struct ApplicationServices {
    conversations: ConversationService,
    identities: IdentityStore,
    model_catalog: ModelCatalogStore,
    reminders: ReminderStore,
    reminder_operation_locks: ReminderOperationLocks,
}

impl ApplicationServices {
    pub(crate) fn new(
        conversations: ConversationService,
        identities: IdentityStore,
        model_catalog: ModelCatalogStore,
        reminders: ReminderStore,
        reminder_operation_locks: ReminderOperationLocks,
    ) -> Self {
        Self {
            conversations,
            identities,
            model_catalog,
            reminders,
            reminder_operation_locks,
        }
    }

    pub(crate) async fn resolve_principal(
        &self,
        principal: &Principal,
    ) -> Result<Option<User>, IdentityError> {
        self.identities.resolve_principal(principal).await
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
        if !origin_belongs_to_principal(user, &origin) {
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

fn origin_belongs_to_principal(user: &User, origin: &InvocationOrigin) -> bool {
    origin.source.transport == user.principal.transport
        && origin.delivery_target.transport == user.principal.transport
        && origin.delivery_target.address == user.principal.external_id
}

#[cfg(test)]
mod tests {
    use crate::{
        conversation::InvocationOrigin,
        identity::{User, UserId, UserRole, UserStatus},
        transport::{DeliveryTarget, ExternalId, OperationId, Principal, SourceEvent, Transport},
    };

    use super::origin_belongs_to_principal;

    #[test]
    fn accepts_only_delivery_targets_owned_by_the_authenticated_principal() {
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
            ExternalId::new("session").unwrap(),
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

        assert!(origin_belongs_to_principal(&user, &valid));
        assert!(!origin_belongs_to_principal(&user, &redirected));
    }
}
