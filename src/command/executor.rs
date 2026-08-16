use std::io::{self, Write};

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::{
    api_token::{ApiTokenError, ApiTokenId},
    application::ApplicationServices,
    conversation::{ApprovalProvenance, ConversationError, InvocationOrigin, TurnOutcome},
    identity::{IdentityError, User},
    model::{
        ModelCapabilities, NewModelProfile, NewProvider, ProviderKind, catalog::CatalogError,
        gateway::ModelFailureKind,
    },
    reminder::{CancelReminderOutcome, ReminderListFilter},
    transport::{ExternalId, Principal, Transport},
};

use super::{
    outcome::{
        CommandError, CommandOutcome, CommandStatus, NeutralArtifact, OnboardingLink, PlainDisplay,
        PresentedApiToken,
    },
    parser::Command,
    presentation,
};

const HISTORY_LIMIT: u32 = 10;
const REMINDER_LIST_LIMIT: u32 = 20;
const MAX_EXPORT_BYTES: usize = 10 * 1024 * 1024;
const ASSISTANT_FAILURE_MESSAGE: &str = "I couldn't reach the model just now. Please try again.";

pub(crate) struct CommandContext<'a> {
    pub(crate) user: &'a User,
    pub(crate) origin: InvocationOrigin,
    pub(crate) approval_method: ExternalId,
    pub(crate) now: DateTime<Utc>,
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: Command,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        Command::CreateInvite => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can create invitations."));
            }
            let invite = services
                .create_invite(user, context.now)
                .await
                .map_err(identity_error)?;
            Ok(CommandOutcome {
                display: PlainDisplay {
                    messages: vec![format!(
                        "One-time invitation (expires {}):",
                        invite.expires_at.to_rfc3339()
                    )],
                    onboarding_link: Some(OnboardingLink {
                        token: invite.token,
                    }),
                    api_token: None,
                },
                mutation_performed: true,
                ..CommandOutcome::default()
            })
        }
        Command::CreateApiToken { label } => {
            if label.is_empty() {
                return Ok(validation("Usage: /api_token_create <label>"));
            }
            let created = match services.create_api_token(user, &label, context.now).await {
                Ok(created) => created,
                Err(ApiTokenError::InvalidLabel) => {
                    return Ok(validation(
                        "Token labels must be 1-100 characters without control characters.",
                    ));
                }
                Err(ApiTokenError::ActiveTokenLimit) => {
                    return Ok(conflict(
                        "You already have 5 active API tokens. Revoke one before creating another.",
                    ));
                }
                Err(error) => return Err(api_token_error(error)),
            };
            Ok(CommandOutcome {
                display: PlainDisplay {
                    messages: vec![format!(
                        "API token created: {} (expires {}). This secret is shown only once.",
                        created.metadata.id,
                        created.metadata.expires_at.to_rfc3339()
                    )],
                    onboarding_link: None,
                    api_token: Some(PresentedApiToken {
                        token: created.token,
                    }),
                },
                mutation_performed: true,
                ..CommandOutcome::default()
            })
        }
        Command::ListApiTokens => {
            let tokens = services
                .list_api_tokens(user)
                .await
                .map_err(api_token_error)?;
            Ok(display(presentation::api_tokens(&tokens, context.now)))
        }
        Command::RevokeApiToken { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /api_token_revoke <id> confirm"));
            };
            let Ok(id) = ApiTokenId::try_from(*id) else {
                return Ok(validation("Usage: /api_token_revoke <id> confirm"));
            };
            match services.revoke_api_token(user, id, context.now).await {
                Ok(()) => Ok(mutated("API token revoked.")),
                Err(ApiTokenError::NotFound) => Ok(not_found("API token not found.")),
                Err(error) => Err(api_token_error(error)),
            }
        }
        Command::DisableUser { external_id } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can disable users."));
            }
            let Some(external_id) = external_id.and_then(|value| ExternalId::new(value).ok())
            else {
                return Ok(validation("Usage: /disable <telegram-user-id>"));
            };
            let principal = Principal::new(Transport::telegram(), external_id);
            let Some(target) = services
                .resolve_principal(&principal)
                .await
                .map_err(identity_error)?
            else {
                return Ok(not_found("No registered user has that Telegram ID."));
            };
            match services.disable_user(user, &target, context.now).await {
                Ok(()) => Ok(mutated("User disabled.")),
                Err(IdentityError::Forbidden) => Ok(forbidden("That user cannot be disabled.")),
                Err(error) => Err(identity_error(error)),
            }
        }
        Command::NewConversation => {
            let id = services
                .new_conversation(user, context.now)
                .await
                .map_err(conversation_error)?;
            Ok(mutated(format!("Started a new conversation: {id}")))
        }
        Command::ListHistory => {
            let history = services
                .list_conversations(user, HISTORY_LIMIT)
                .await
                .map_err(conversation_error)?;
            Ok(display(presentation::history(&history)))
        }
        Command::OpenHistory { conversation_id } => {
            let Some(id) = conversation_id.filter(|id| valid_uuid(id)) else {
                return Ok(validation("/history_open <conversation-id>"));
            };
            match services.activate_conversation(user, &id, context.now).await {
                Ok(()) => Ok(mutated(format!("Resumed conversation: {id}"))),
                Err(ConversationError::NotFound) => Ok(not_found("Conversation not found.")),
                Err(error) => Err(conversation_error(error)),
            }
        }
        Command::DeleteHistory { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [target, "confirm"] = fields.as_slice() else {
                return Ok(validation(
                    "/history_delete <conversation-id|current> confirm",
                ));
            };
            let target = if *target == "current" {
                None
            } else if valid_uuid(target) {
                Some(*target)
            } else {
                return Ok(validation(
                    "/history_delete <conversation-id|current> confirm",
                ));
            };
            match services.delete_conversation(user, target).await {
                Ok(()) => Ok(mutated("Conversation permanently deleted.")),
                Err(ConversationError::NotFound) => Ok(not_found("Conversation not found.")),
                Err(error) => Err(conversation_error(error)),
            }
        }
        Command::ExportHistory { target } => {
            let target = match target.as_deref() {
                None | Some("all") => None,
                Some(id) if valid_uuid(id) => Some(id),
                Some(_) => return Ok(validation("/history_export [conversation-id|all]")),
            };
            let export = match services.export_conversations(user, target).await {
                Ok(export) => export,
                Err(ConversationError::NotFound) => {
                    return Ok(not_found("Conversation history is empty."));
                }
                Err(ConversationError::ExportTooLarge) => {
                    return Ok(input_too_large(
                        "Conversation export exceeds the export limit.",
                    ));
                }
                Err(error) => return Err(conversation_error(error)),
            };
            let Some(bytes) = serialize_export(&export).map_err(CommandError::internal)? else {
                return Ok(input_too_large(
                    "Conversation export exceeds the 10 MiB export limit.",
                ));
            };
            let file_name = target
                .map(|id| format!("conversation-{id}.json"))
                .unwrap_or_else(|| "conversation-history.json".to_owned());
            Ok(CommandOutcome {
                artifact: Some(NeutralArtifact {
                    file_name,
                    media_type: "application/json".to_owned(),
                    bytes,
                }),
                ..CommandOutcome::default()
            })
        }
        Command::ListProviders => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let providers = services.list_providers(user).await.map_err(catalog_error)?;
            Ok(display(presentation::providers(&providers)))
        }
        Command::ListModels => {
            let models = services
                .selectable_models(user)
                .await
                .map_err(catalog_error)?;
            Ok(display(presentation::selectable_models(&models)))
        }
        Command::SelectModel { alias } => {
            let Some(alias) = alias else {
                return Ok(validation("/model <alias>"));
            };
            match services.select_model(user, &alias, context.now).await {
                Ok(()) => Ok(mutated(format!("Model selected: {alias}"))),
                Err(CatalogError::ModelUnavailable) => Ok(not_found(
                    "That model alias is unavailable. Use /models to see available choices.",
                )),
                Err(error) => Err(catalog_error(error)),
            }
        }
        Command::ResetModelSelection => {
            services
                .reset_model_selection(user, context.now)
                .await
                .map_err(catalog_error)?;
            Ok(mutated(
                "Model selection reset. You now follow the administrator default.",
            ))
        }
        Command::ListModelCatalog => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let (default, models) = services.model_catalog(user).await.map_err(catalog_error)?;
            Ok(display(presentation::model_catalog(&default, &models)))
        }
        Command::AddProvider { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [name, kind, base_url, api_key_env] = fields.as_slice() else {
                return Ok(validation(
                    "/provider_add <name> <openrouter|openai_compatible> <base-url> <api-key-env|none>",
                ));
            };
            if *api_key_env != "none" && std::env::var_os(api_key_env).is_none() {
                return Ok(validation(
                    "The API-key environment variable is not available to this process.",
                ));
            }
            let provider = ProviderKind::try_from(*kind)
                .ok()
                .zip(reqwest::Url::parse(base_url).ok())
                .and_then(|(kind, url)| {
                    NewProvider::new(
                        *name,
                        kind,
                        url,
                        (*api_key_env != "none").then(|| (*api_key_env).to_owned()),
                    )
                    .ok()
                });
            let Some(provider) = provider else {
                return Ok(validation("Provider configuration is invalid."));
            };
            match services.add_provider(user, &provider, context.now).await {
                Ok(()) => Ok(mutated("Provider added.")),
                Err(error) => catalog_failure(error),
            }
        }
        Command::DisableProvider { name } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let Some(name) = name else {
                return Ok(validation("/provider_disable <name>"));
            };
            match services.disable_provider(user, &name, context.now).await {
                Ok(()) => Ok(mutated("Provider disabled.")),
                Err(error) => catalog_failure(error),
            }
        }
        Command::AddModel { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [
                alias,
                provider,
                model_id,
                capabilities,
                context_window,
                max_output_tokens,
            ] = fields.as_slice()
            else {
                return Ok(validation(
                    "/model_add <alias> <provider> <model-id> <capabilities> <context> <max-output>",
                ));
            };
            let model = ModelCapabilities::parse(capabilities)
                .ok()
                .zip(positive_u32(context_window))
                .zip(positive_u32(max_output_tokens))
                .and_then(|((capabilities, context_window), max_output_tokens)| {
                    NewModelProfile::new(
                        *alias,
                        *provider,
                        *model_id,
                        capabilities,
                        context_window,
                        max_output_tokens,
                    )
                    .ok()
                });
            let Some(model) = model else {
                return Ok(validation("Model configuration is invalid."));
            };
            match services.add_model(user, &model, context.now).await {
                Ok(()) => Ok(mutated("Model alias added.")),
                Err(error) => catalog_failure(error),
            }
        }
        Command::SetDefaultModel { alias } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let Some(alias) = alias else {
                return Ok(validation("/model_default <alias>"));
            };
            match services.set_default_model(user, &alias, context.now).await {
                Ok(()) => Ok(mutated("Default model updated.")),
                Err(error) => catalog_failure(error),
            }
        }
        Command::DisableModel { alias } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let Some(alias) = alias else {
                return Ok(validation("/model_disable <alias>"));
            };
            match services.disable_model(user, &alias, context.now).await {
                Ok(()) => Ok(mutated("Model alias disabled.")),
                Err(error) => catalog_failure(error),
            }
        }
        Command::ListApprovals => {
            let approvals = services
                .pending_approvals(user, context.now)
                .await
                .map_err(conversation_error)?;
            if approvals.is_empty() {
                Ok(display("No actions are waiting for approval."))
            } else {
                Ok(CommandOutcome {
                    approvals: presentation::approvals(approvals, user.timezone),
                    ..CommandOutcome::default()
                })
            }
        }
        Command::DecideApproval {
            approval_id,
            decision,
        } => {
            let Some(approval_id) = approval_id.filter(|id| valid_uuid(id)) else {
                return Ok(validation(
                    "Usage: /approve <approval-id> or /reject <approval-id>",
                ));
            };
            let result = match services
                .decide_approval(
                    user,
                    &approval_id,
                    decision,
                    ApprovalProvenance {
                        identity_id: user.identity_id.clone(),
                        transport: user.principal.transport.clone(),
                        method: context.approval_method,
                    },
                    context.now,
                )
                .await
            {
                Ok(result) => result,
                Err(ConversationError::ApprovalUnavailable) => {
                    return Ok(conflict(
                        "That approval is unavailable or was already decided.",
                    ));
                }
                Err(error) => return Err(conversation_error(error)),
            };
            let mut outcome = if result.approved {
                mutated("Action approved.")
            } else {
                mutated("Action rejected or expired.")
            };
            if let Some(turn) = result.outcome {
                append_turn_outcome(&mut outcome, turn, user.timezone);
            }
            Ok(outcome)
        }
        Command::ListReminders { filter } => {
            let filter = match filter.as_deref() {
                None | Some("active") => ReminderListFilter::Active,
                Some("all") => ReminderListFilter::All,
                Some(_) => return Ok(validation("Usage: /reminders [active|all]")),
            };
            let reminders = services
                .list_reminders(user, filter, REMINDER_LIST_LIMIT)
                .await
                .map_err(CommandError::internal)?;
            Ok(display(presentation::reminders(&reminders, user.timezone)))
        }
        Command::CancelReminder { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /reminder_cancel <reminder-id> confirm"));
            };
            let Ok(id) = Uuid::parse_str(id) else {
                return Ok(validation("Usage: /reminder_cancel <reminder-id> confirm"));
            };
            let idempotency_key = format!(
                "{}:{}:{}:cancel:{id}",
                context.origin.source.transport,
                context.origin.source.scope,
                context.origin.source.operation_id.as_str()
            );
            let outcome = match services
                .cancel_reminder(user, id, &idempotency_key, context.now)
                .await
                .map_err(CommandError::internal)?
            {
                CancelReminderOutcome::Cancelled => mutated("Reminder cancelled."),
                CancelReminderOutcome::Processing => {
                    conflict("That reminder is already being delivered and cannot be cancelled.")
                }
                CancelReminderOutcome::Delivered => {
                    conflict("That reminder was already delivered.")
                }
                CancelReminderOutcome::NotFound => not_found("Reminder not found."),
                CancelReminderOutcome::IdempotencyConflict => {
                    conflict("That cancellation conflicts with an earlier action.")
                }
            };
            Ok(outcome)
        }
        Command::Timezone { value } => {
            let Some(value) = value else {
                return Ok(display(format!(
                    "Your timezone is {}.",
                    user.timezone.name()
                )));
            };
            let Ok(timezone) = value.parse::<chrono_tz::Tz>() else {
                return Ok(validation(
                    "Invalid IANA timezone. Example: /timezone America/New_York",
                ));
            };
            services
                .update_timezone(user, timezone, context.now)
                .await
                .map_err(identity_error)?;
            Ok(mutated(format!("Timezone updated to {}.", timezone.name())))
        }
        Command::SubmitText { content } => {
            if content.trim().is_empty() {
                return Ok(validation("Message text cannot be blank."));
            }
            let turn = services
                .submit_turn(user, context.origin, &content, context.now)
                .await
                .map_err(conversation_error)?;
            let mut outcome = CommandOutcome::default();
            append_turn_outcome(&mut outcome, turn, user.timezone);
            Ok(outcome)
        }
    }
}

fn append_turn_outcome(outcome: &mut CommandOutcome, turn: TurnOutcome, timezone: chrono_tz::Tz) {
    match turn {
        TurnOutcome::Completed(response) => outcome.display.messages.push(response.text),
        TurnOutcome::AwaitingApproval(approvals) => {
            outcome
                .approvals
                .extend(presentation::approvals(approvals, timezone));
        }
    }
}

fn display(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::display(message)
}

fn validation(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::Validation)
}

fn forbidden(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::Forbidden)
}

fn not_found(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::NotFound)
}

fn conflict(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::Conflict)
}

fn input_too_large(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::with_status(message, CommandStatus::InputTooLarge)
}

fn mutated(message: impl Into<String>) -> CommandOutcome {
    CommandOutcome::mutation(message)
}

fn catalog_failure(error: CatalogError) -> Result<CommandOutcome, CommandError> {
    match error {
        CatalogError::NotFound => Ok(not_found("Catalog entry was not found.")),
        CatalogError::CannotDisableDefault => Ok(conflict(
            "The active default model or its provider cannot be disabled.",
        )),
        CatalogError::Forbidden => Ok(forbidden("Only administrators can manage models.")),
        CatalogError::InvalidConfiguration(_) => {
            Ok(validation("Catalog configuration is invalid."))
        }
        error => Err(catalog_error(error)),
    }
}

fn catalog_error(error: CatalogError) -> CommandError {
    match error {
        CatalogError::NotFound | CatalogError::ModelUnavailable => {
            CommandError::not_found("Catalog entry was not found.", error)
        }
        CatalogError::Forbidden => {
            CommandError::forbidden("Only administrators can manage models.", error)
        }
        _ => CommandError::internal(error),
    }
}

fn identity_error(error: IdentityError) -> CommandError {
    match error {
        IdentityError::Forbidden => {
            CommandError::forbidden("This operation is not permitted.", error)
        }
        _ => CommandError::internal(error),
    }
}

fn api_token_error(error: ApiTokenError) -> CommandError {
    match error {
        ApiTokenError::NotFound => CommandError::not_found("API token not found.", error),
        ApiTokenError::Forbidden => {
            CommandError::forbidden("This operation is not permitted.", error)
        }
        _ => CommandError::internal(error),
    }
}

fn conversation_error(error: ConversationError) -> CommandError {
    if matches!(error, ConversationError::InputTooLarge) {
        return CommandError::input_too_large(
            "That message is too large for the selected model's context window.",
            error,
        );
    }
    if matches!(error, ConversationError::NotFound) {
        return CommandError::not_found("Conversation not found.", error);
    }
    if matches!(error, ConversationError::InvalidOrigin) {
        return CommandError::forbidden("This operation is not permitted.", error);
    }
    let message = match &error {
        ConversationError::TurnInProgress => "That message is already being processed.",
        ConversationError::PreviousTurnFailed => {
            "That message already failed. Send it again as a new message to retry."
        }
        ConversationError::ToolLimitExceeded => {
            "The model requested too many tool calls. Please try again."
        }
        ConversationError::IdempotencyConflict => {
            "That message identifier conflicts with an earlier request."
        }
        _ if error.model_failure_kind() == Some(ModelFailureKind::ModelUnavailable) => {
            "Your selected model is unavailable. Use /models to choose another, or /model_reset."
        }
        _ => ASSISTANT_FAILURE_MESSAGE,
    };
    if matches!(
        error,
        ConversationError::TurnInProgress
            | ConversationError::PreviousTurnFailed
            | ConversationError::IdempotencyConflict
            | ConversationError::PendingApproval
            | ConversationError::ApprovalUnavailable
    ) {
        CommandError::conflict(message, error)
    } else if error.model_failure_kind().is_some()
        || matches!(
            error,
            ConversationError::ToolLimitExceeded | ConversationError::InvalidToolCall
        )
    {
        CommandError::unavailable(message, error)
    } else {
        CommandError::internal(error)
    }
}

fn valid_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok()
}

fn positive_u32(value: &str) -> Option<u32> {
    value.parse().ok().filter(|value| *value > 0)
}

fn serialize_export(
    export: &crate::conversation::ConversationExport,
) -> Result<Option<Vec<u8>>, serde_json::Error> {
    let mut writer = LimitedWriter::new(MAX_EXPORT_BYTES);
    match serde_json::to_writer_pretty(&mut writer, export) {
        Ok(()) => Ok(Some(writer.bytes)),
        Err(_) if writer.exceeded => Ok(None),
        Err(error) => Err(error),
    }
}

struct LimitedWriter {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl LimitedWriter {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(buffer.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("conversation export limit exceeded"));
        }
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use chrono::{TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        api_token::ApiTokenStore,
        application::ApplicationServices,
        assistant::Assistant,
        config::InitialModelSettings,
        conversation::{
            ConversationError, InvocationOrigin, service::ConversationService,
            store::ConversationStore,
        },
        identity::{IdentityStore, User},
        model::{
            ModelCapabilities, ProviderKind,
            catalog::{CatalogError, ModelCatalogStore},
            gateway::ModelGateway,
        },
        reminder::{ReminderOperationLocks, store::ReminderStore},
        storage::connect_with_options,
        tools::ToolRegistry,
        transport::{DeliveryTarget, ExternalId, OperationId, SourceEvent, test_principal},
    };

    use super::{
        Command, CommandContext, LimitedWriter, catalog_failure, conversation_error, execute,
        positive_u32, valid_uuid,
    };

    #[test]
    fn validates_executor_arguments() {
        assert!(valid_uuid("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!valid_uuid("550e8400"));
        assert_eq!(positive_u32("42"), Some(42));
        assert_eq!(positive_u32("0"), None);
        assert_eq!(positive_u32("no"), None);
    }

    #[test]
    fn maps_safe_conversation_failures_without_exposing_sources() {
        let error = conversation_error(ConversationError::InputTooLarge);
        assert_eq!(
            error.safe_message(),
            "That message is too large for the selected model's context window."
        );
        assert_eq!(error.code().as_str(), "input_too_large");

        let internal = conversation_error(ConversationError::InvalidStoredValue("secret field"));
        assert_eq!(
            internal.safe_message(),
            "Something went wrong. Please try again."
        );
        assert_eq!(internal.code().as_str(), "internal");
        assert!(!internal.to_string().contains("secret"));
    }

    #[test]
    fn maps_expected_catalog_failures_to_plain_outcomes() {
        let outcome = catalog_failure(CatalogError::CannotDisableDefault).unwrap();
        assert_eq!(
            outcome.display.render(),
            "The active default model or its provider cannot be disabled."
        );
        assert_eq!(outcome.status, super::CommandStatus::Conflict);
    }

    #[test]
    fn bounds_artifact_serialization_writes() {
        let mut writer = LimitedWriter::new(3);
        let error = writer.write_all(b"1234").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert!(writer.exceeded);
        assert!(writer.bytes.is_empty());
    }

    #[tokio::test]
    async fn executes_conversation_and_export_commands_into_typed_outcomes() {
        let (_directory, services, user) = test_services().await;

        let created = execute(&services, Command::NewConversation, context(&user, "new"))
            .await
            .unwrap();
        assert!(
            created
                .display
                .render()
                .starts_with("Started a new conversation: ")
        );
        assert!(created.approvals.is_empty());
        assert!(created.artifact.is_none());

        let exported = execute(
            &services,
            Command::ExportHistory {
                target: Some("all".into()),
            },
            context(&user, "export"),
        )
        .await
        .unwrap();
        let artifact = exported.artifact.expect("export should be an artifact");
        assert_eq!(artifact.file_name, "conversation-history.json");
        assert_eq!(artifact.media_type, "application/json");
        assert!(artifact.bytes.starts_with(b"{"));
        assert!(exported.display.messages.is_empty());
    }

    #[tokio::test]
    async fn executes_identity_catalog_and_validation_without_delivery_details() {
        let (_directory, services, user) = test_services().await;

        let invite = execute(&services, Command::CreateInvite, context(&user, "invite"))
            .await
            .unwrap();
        assert!(invite.display.render().contains("Invitation token:"));
        assert!(invite.display.onboarding_link.is_some());

        let created_token = execute(
            &services,
            Command::CreateApiToken {
                label: "work laptop".into(),
            },
            context(&user, "api-token-create"),
        )
        .await
        .unwrap();
        let credential = created_token
            .display
            .api_token
            .as_ref()
            .unwrap()
            .token
            .expose()
            .to_owned();
        assert!(
            created_token
                .display
                .render()
                .contains("API token: amx_v1.")
        );
        assert!(!format!("{created_token:?}").contains(&credential));

        let listed = execute(
            &services,
            Command::ListApiTokens,
            context(&user, "api-tokens"),
        )
        .await
        .unwrap();
        assert!(listed.display.render().contains("work laptop | active"));
        assert!(!listed.display.render().contains(&credential));

        let token_id = credential.split('.').nth(1).unwrap();
        let revoked = execute(
            &services,
            Command::RevokeApiToken {
                arguments: format!("{token_id} confirm"),
            },
            context(&user, "api-token-revoke"),
        )
        .await
        .unwrap();
        assert_eq!(revoked.display.render(), "API token revoked.");

        let providers = execute(
            &services,
            Command::ListProviders,
            context(&user, "providers"),
        )
        .await
        .unwrap();
        assert!(
            providers
                .display
                .render()
                .contains("default: openai_compatible")
        );

        let invalid = execute(
            &services,
            Command::Timezone {
                value: Some("Not/A_Timezone".into()),
            },
            context(&user, "timezone"),
        )
        .await
        .unwrap();
        assert_eq!(
            invalid.display.render(),
            "Invalid IANA timezone. Example: /timezone America/New_York"
        );
    }

    async fn test_services() -> (tempfile::TempDir, ApplicationServices, User) {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);
        let pool = connect_with_options(options).await.unwrap();
        let api_tokens = ApiTokenStore::new(pool.clone());
        let identities = IdentityStore::new(pool.clone());
        let user = identities
            .bootstrap_admin(&test_principal("user-1"), chrono_tz::UTC, timestamp())
            .await
            .unwrap();
        let catalog = ModelCatalogStore::new(pool.clone());
        catalog
            .initialize(
                Some(&InitialModelSettings {
                    provider_kind: ProviderKind::OpenAiCompatible,
                    base_url: reqwest::Url::parse("http://localhost:11434/v1").unwrap(),
                    api_key_env: None,
                    model: "test-model".into(),
                    context_window: 4096,
                    max_output_tokens: 512,
                    capabilities: ModelCapabilities::default(),
                }),
                timestamp(),
            )
            .await
            .unwrap();
        let reminders = ReminderStore::new(pool.clone());
        let conversations = ConversationService::new(
            ConversationStore::new(pool),
            Assistant::new(ModelGateway::new(catalog.clone())),
            ToolRegistry::with_reminders(reminders.clone()).unwrap(),
        );
        let services = ApplicationServices::new(
            api_tokens,
            conversations,
            identities,
            catalog,
            reminders,
            ReminderOperationLocks::default(),
        );
        (directory, services, user)
    }

    fn context<'a>(user: &'a User, operation: &str) -> CommandContext<'a> {
        let source = SourceEvent::new(
            user.principal.transport.clone(),
            user.principal.external_id.clone(),
            OperationId::new(operation).unwrap(),
            operation.as_bytes(),
        );
        CommandContext {
            user,
            origin: InvocationOrigin {
                source,
                delivery_target: DeliveryTarget::new(
                    user.principal.transport.clone(),
                    user.principal.external_id.clone(),
                ),
                timezone: user.timezone,
            },
            approval_method: ExternalId::new("test").unwrap(),
            now: timestamp(),
        }
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 6, 12, 0, 0).single().unwrap()
    }
}
