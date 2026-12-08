use std::io::{self, Write};

use chrono::{DateTime, NaiveTime, TimeDelta, Utc};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    api_token::{ApiTokenError, ApiTokenId},
    application::{ApplicationServices, ResumeProjectError},
    automation::{
        AutomationError, AutomationId, AutomationListFilter, AutomationMutationOutcome,
        AutomationStatus, CreateAutomationRequest, RecurrenceRule, ResumeResolution,
        RoutineActionPolicy, RoutineActionScope,
    },
    behavior::{BehaviorError, CompanionProfile},
    calendar::{CalendarError, CalendarSourceId, CalendarSyncCadence, MAX_AGENDA_DAYS},
    conversation::{ApprovalProvenance, ConversationError, InvocationOrigin, TurnOutcome},
    follow_up::{CancelFollowUpOutcome, FollowUpError, FollowUpId},
    identity::{IdentityError, User},
    memory::{
        CreateMemoryOutcome, EditMemoryOutcome, MemoryError, MemoryFilter, MemoryId,
        SupersedeMemoryOutcome,
    },
    model::{
        ModelCapabilities, NewModelProfile, NewProvider, ProviderKind, catalog::CatalogError,
        gateway::ModelFailureKind,
    },
    observability::ObservabilityError,
    proactive::ProactiveError,
    project::{
        ProjectError, ProjectId, ProjectListFilter, ProjectMutationOutcome, ProjectResourceKind,
    },
    reminder::{CancelReminderOutcome, ReminderListFilter, SnoozeReminderOutcome},
    skill::{
        MAX_DESCRIPTION_BYTES, MAX_INSTRUCTIONS_BYTES, Skill, SkillError,
        file::{MAX_SKILL_FILE_BYTES, SkillFileError},
    },
    today::TodayError,
    todo::{
        CreateTodoRequest, NotificationUpdate, TodoDueFilter, TodoError, TodoId, TodoListFilter,
        TodoMutationOutcome, TodoPatch, TodoPriority, TodoStatusFilter,
    },
    transport::{ExternalId, Principal, SourceEvent, Transport},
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
const MEMORY_LIST_LIMIT: u32 = 20;
const MAX_MEMORY_EXPIRATION_DAYS: u32 = 3_650;
const MAX_LOW_ENERGY_HOURS: u32 = 168;
const TODO_LIST_LIMIT: u32 = 20;
const PROJECT_LIST_LIMIT: u32 = 20;
const AUTOMATION_LIST_LIMIT: u32 = 20;
const ROUTINE_RUN_LIST_LIMIT: u32 = 20;
const MAX_EXPORT_BYTES: usize = 10 * 1024 * 1024;
const ASSISTANT_FAILURE_MESSAGE: &str = "I couldn't reach the model just now. Please try again.";

pub(crate) struct CommandContext<'a> {
    pub(crate) user: &'a User,
    pub(crate) origin: InvocationOrigin,
    pub(crate) approval_method: ExternalId,
    pub(crate) occurred_at: DateTime<Utc>,
    pub(crate) event_sequence: i64,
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
        Command::SearchHistory { query } => {
            let Some(search) =
                crate::conversation::search::HistorySearch::from_command(&query, user.timezone)
            else {
                return Ok(validation(
                    "Usage: /history_search [project=<id>] [from=YYYY-MM-DD] [to=YYYY-MM-DD] [phrase] \
                     (at least one filter; phrases are 1–100 characters)",
                ));
            };
            let matches = services
                .search_history(user, &search)
                .await
                .map_err(conversation_error)?;
            Ok(display(presentation::history_matches(&matches)))
        }
        Command::OpenExchange { message_id } => {
            let Some(id) = message_id.filter(|id| valid_uuid(id)) else {
                return Ok(validation("Usage: /history_exchange <message-id>"));
            };
            let exchange = services
                .conversation_exchange(user, &id)
                .await
                .map_err(conversation_error)?;
            Ok(display(presentation::exchange(&exchange)))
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
        Command::Docs { topic } => {
            if let Some(topic) = topic {
                return Ok(match super::catalog::find(topic.trim_start_matches('/')) {
                    Some(spec) => display(format!("Usage: {}", spec.usage)),
                    None => not_found("Unknown command. Open /docs for the command index."),
                });
            }
            let commands = super::catalog::COMMANDS
                .iter()
                .map(|spec| format!("/{}", spec.name))
                .collect::<Vec<_>>()
                .join("  ");
            Ok(display(format!(
                "Workspace guide\nClick the workspace name or press F2 to switch. Tab / Shift+Tab cycles workspaces. Click a suggestion or press Tab to fill it; Enter submits. Scroll with the wheel or PgUp/PgDn. F5 refreshes. F9 opens the game. Esc detaches; Ctrl+C shuts down.\n\nToday: select an item for its available actions. Actions: F6 approve, F7 reject. Routines: Enter history, F6 run, F7 pause, F8 resume. Inbox: Ctrl+R marks items read.\n\nCommands\nUse /docs <command> for its arguments. Administrator permissions still apply.\n\n{commands}"
            )))
        }
        Command::ListProviders => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let providers = services.list_providers(user).await.map_err(catalog_error)?;
            Ok(display(format!(
                "{}\nSet up or replace a key in the terminal: /setup <source>",
                presentation::providers(&providers)
            )))
        }
        Command::ListModels => {
            let models = services
                .selectable_models(user)
                .await
                .map_err(catalog_error)?;
            let mut text = presentation::selectable_models(&models);
            if user.is_admin() {
                text.push_str("\nBrowse models by source: /model_browse");
            }
            let mut outcome = display(text);
            outcome.menu_text = Some(presentation::selectable_models_heading(&models).to_owned());
            if user.is_admin() {
                outcome
                    .model_choices
                    .push(("Browse provider catalogs".into(), "/model_browse".into()));
            }
            outcome.model_choices.extend(models.models.iter().map(|m| {
                (
                    presentation::selectable_model(m),
                    format!("/model {}", m.alias),
                )
            }));
            Ok(outcome)
        }
        Command::BrowseModels { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden(
                    "Only administrators can browse provider catalogs.",
                ));
            }
            let mut fields = arguments.split_whitespace();
            let Some(source) = fields.next() else {
                let sources = services.list_providers(user).await.map_err(catalog_error)?;
                let lines = sources
                    .iter()
                    .filter(|p| p.enabled)
                    .map(|p| format!("/model_browse {} ({})", p.name, p.kind.as_str()))
                    .collect::<Vec<_>>();
                let mut outcome =
                    display(format!("Choose a configured source:\n{}", lines.join("\n")));
                outcome.menu_text = Some("Choose a configured source:".into());
                outcome.model_choices = sources
                    .into_iter()
                    .filter(|p| p.enabled)
                    .map(|p| {
                        (
                            format!("{} ({})", p.name, p.kind.as_str()),
                            format!("/model_browse {}", p.name),
                        )
                    })
                    .collect();
                return Ok(outcome);
            };
            let mut refresh = false;
            let mut tools = false;
            let mut page = 1usize;
            let mut terms = Vec::new();
            for field in fields {
                match field {
                    "--refresh" => refresh = true,
                    "--tools" => tools = true,
                    _ if field.starts_with("page=") => {
                        let Some(n) = field[5..].parse::<usize>().ok().filter(|n| *n > 0) else {
                            return Ok(validation("Use page=1 or higher."));
                        };
                        page = n;
                    }
                    _ => terms.push(field),
                }
            }
            match services
                .browse_models(user, source, refresh, context.now)
                .await
            {
                Ok(list) => {
                    let enabled = services
                        .selectable_models(user)
                        .await
                        .map_err(catalog_error)?;
                    Ok(presentation::discovered_models(
                        source,
                        &list,
                        &terms.join(" "),
                        tools,
                        page,
                        &enabled,
                    ))
                }
                Err(error) => catalog_failure(error),
            }
        }
        Command::UseDiscoveredModel { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can enable models."));
            }
            let mut fields = arguments.split_whitespace().peekable();
            let (Some(source), Some(choice)) = (fields.next(), fields.next()) else {
                return Ok(validation(
                    "/model_use <source> <model-id|choice> [alias] [context=N] [output=N] [caps=text,tools,...]",
                ));
            };
            let alias = fields.next_if(|field| !field.contains('='));
            let Some(options) = crate::model::discovery::Overrides::parse(fields) else {
                return Ok(validation(
                    "Invalid options. Use context=N, output=N, or caps=text,tools,...",
                ));
            };
            match services
                .enable_model_choice(user, source, choice, alias, options, context.now)
                .await
            {
                Ok(alias) => Ok(mutated(format!(
                    "Enabled and selected {alias} from {source}. The deployment default is unchanged."
                ))),
                Err(error) => catalog_failure(error),
            }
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
        Command::Setup { target } => {
            let providers = services.list_providers(user).await;
            let providers = match providers {
                Ok(values) => values,
                Err(error) => return catalog_failure(error),
            };
            let mut targets = crate::model::ModelProvider::setup_targets(&providers).into_iter();
            let Some(target) = target else {
                let choices: Vec<_> = targets
                    .map(|(name, provider)| {
                        (
                            if provider.kind == ProviderKind::ChatGpt {
                                "Continue with ChatGPT".into()
                            } else {
                                name.to_owned()
                            },
                            format!("/setup {name}"),
                        )
                    })
                    .collect();
                let mut text = String::from("Choose a setup target:");
                for (_, command) in &choices {
                    text.push('\n');
                    text.push_str(command);
                }
                if choices.is_empty() {
                    text.push_str("\nNo enabled providers. Add one with /provider_add.");
                }
                let mut outcome = display(text);
                outcome.menu_text = Some("Choose a setup target:".into());
                outcome.model_choices = choices;
                return Ok(outcome);
            };
            let Some((_, provider)) = targets.find(|(name, _)| *name == target) else {
                return Ok(not_found(
                    "Unknown setup target. Run /setup to see available choices.",
                ));
            };
            if provider.kind == ProviderKind::ChatGpt {
                if context.origin.source.transport != crate::transport::Transport::terminal() {
                    return Ok(validation(
                        "Open the local terminal and run /setup chatgpt to sign in.",
                    ));
                }
                if let Err(message) = crate::model::chatgpt::login(provider, user.id).await {
                    return Ok(validation(message));
                }
                let list = match services
                    .browse_models(user, &provider.name, true, Utc::now())
                    .await
                {
                    Ok(list) => list,
                    Err(error) => return catalog_failure(error),
                };
                let enabled = services
                    .selectable_models(user)
                    .await
                    .map_err(catalog_error)?;
                let mut outcome =
                    presentation::discovered_models(&provider.name, &list, "", false, 1, &enabled);
                let connected = "Connected to your ChatGPT plan. Choose a model below. Manage usage: https://chatgpt.com/settings/usage";
                outcome.display.messages.insert(0, connected.into());
                if let Some(menu) = &mut outcome.menu_text {
                    *menu = format!("{connected}\n\n{menu}");
                }
                return Ok(outcome);
            }
            let instructions = if provider.credential_id.is_some() {
                "A key is already saved. Enter a new key to replace it, or Esc to keep it."
            } else if provider.kind == ProviderKind::OpenRouter
                || provider.api_key_env.is_some()
                || provider.base_url.host_str() == Some("api.groq.com")
            {
                "Enter the provider's API key for chat."
            } else {
                "If your endpoint requires a bearer API key, enter it. For a keyless endpoint, press Esc; no setup is needed."
            };
            let mut outcome = display(format!(
                "Setup for {} at {}\n{instructions}\nUse the private prompt in the attached terminal. Never send a key as a command or chat message.",
                provider.name, provider.base_url
            ));
            outcome.credential_prompt = Some(provider.name.clone());
            Ok(outcome)
        }
        Command::AddProvider { arguments } => {
            if !user.is_admin() {
                return Ok(forbidden("Only administrators can manage models."));
            }
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [name, kind, base_url, rest @ ..] = fields.as_slice() else {
                return Ok(validation(
                    "/provider_add <name> <openrouter|openai_compatible> <base-url> [api-key-env|none]",
                ));
            };
            let api_key_env = rest.first().copied().unwrap_or("none");
            if api_key_env != "none" && std::env::var_os(api_key_env).is_none() {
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
                        (api_key_env != "none").then(|| api_key_env.to_owned()),
                    )
                    .ok()
                });
            let Some(provider) = provider else {
                return Ok(validation("Provider configuration is invalid."));
            };
            match services.add_provider(user, &provider, context.now).await {
                Ok(()) => Ok(mutated(format!(
                    "Provider added. If it requires an API key, run /setup {name} in the terminal."
                ))),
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
        Command::ApprovalAudit { window, all_users } => {
            if all_users && !user.is_admin() {
                return Ok(forbidden(
                    "Only administrators can view system approval events.",
                ));
            }
            let (days, label) = match window.as_deref().unwrap_or("7d") {
                "24h" => (1, "24h"),
                "7d" => (7, "7d"),
                "30d" => (30, "30d"),
                _ => return Ok(approval_audit_usage(all_users)),
            };
            let events = services
                .approval_audit(user, all_users, days, context.now)
                .await
                .map_err(conversation_error)?;
            Ok(display(presentation::approval_audit(
                &events,
                label,
                all_users,
                user.timezone,
            )))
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
        Command::Today => {
            let snapshot = match services.today(user, context.now).await {
                Ok(snapshot) => snapshot,
                Err(error) => return today_failure(error),
            };
            Ok(display(presentation::today(&snapshot)))
        }
        Command::TodayDelivery { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            match fields.as_slice() {
                [] | ["show"] => {
                    let delivery = match services.today_delivery(user).await {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(display(presentation::today_delivery_settings(
                        delivery.as_ref(),
                    )))
                }
                ["set", "daily", time] => {
                    let Some(recurrence) = parse_recurrence_rule(time, None) else {
                        return Ok(today_delivery_usage());
                    };
                    let delivery = match services
                        .set_today_delivery(
                            user,
                            &context.origin.delivery_target,
                            recurrence,
                            context.now,
                        )
                        .await
                    {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(mutated(format!(
                        "Scheduled Today delivery updated. Next delivery: {}.",
                        delivery
                            .next_run_at
                            .map(|value| value.to_rfc3339())
                            .unwrap_or_else(|| "needs attention".to_owned())
                    )))
                }
                ["set", "weekly", weekdays, time] => {
                    let Some(recurrence) = parse_recurrence_rule(time, Some(weekdays)) else {
                        return Ok(today_delivery_usage());
                    };
                    let delivery = match services
                        .set_today_delivery(
                            user,
                            &context.origin.delivery_target,
                            recurrence,
                            context.now,
                        )
                        .await
                    {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(mutated(format!(
                        "Scheduled Today delivery updated. Next delivery: {}.",
                        delivery
                            .next_run_at
                            .map(|value| value.to_rfc3339())
                            .unwrap_or_else(|| "needs attention".to_owned())
                    )))
                }
                ["pause"] => {
                    let Some(delivery) = (match services.today_delivery(user).await {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    }) else {
                        return Ok(not_found("Scheduled Today delivery is off."));
                    };
                    let key = automation_idempotency_key(&context.origin.source, "today-pause");
                    let outcome = match services
                        .pause_automation(
                            user,
                            delivery.id,
                            Some(delivery.revision),
                            &key,
                            context.now,
                        )
                        .await
                    {
                        Ok(outcome) => outcome,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(automation_mutation_outcome(
                        outcome,
                        "Scheduled Today delivery paused",
                    ))
                }
                ["resume"] | ["resume", "earlier" | "later" | "skip"] => {
                    let resolution = fields.get(1).map(|value| {
                        value
                            .parse::<ResumeResolution>()
                            .expect("matched resolution")
                    });
                    let Some(delivery) = (match services.today_delivery(user).await {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    }) else {
                        return Ok(not_found("Scheduled Today delivery is off."));
                    };
                    let key = automation_idempotency_key(&context.origin.source, "today-resume");
                    let outcome = match services
                        .resume_automation(
                            user,
                            delivery.id,
                            Some(delivery.revision),
                            resolution,
                            &key,
                            context.now,
                        )
                        .await
                    {
                        Ok(outcome) => outcome,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(automation_mutation_outcome(
                        outcome,
                        "Scheduled Today delivery resumed",
                    ))
                }
                ["off", "confirm"] => {
                    let Some(delivery) = (match services.today_delivery(user).await {
                        Ok(delivery) => delivery,
                        Err(error) => return automation_failure(error),
                    }) else {
                        return Ok(mutated("Scheduled Today delivery is already off."));
                    };
                    if delivery.status == AutomationStatus::Cancelled {
                        return Ok(mutated("Scheduled Today delivery is already off."));
                    }
                    let key = automation_idempotency_key(&context.origin.source, "today-off");
                    let outcome = match services
                        .cancel_automation(
                            user,
                            delivery.id,
                            Some(delivery.revision),
                            &key,
                            context.now,
                        )
                        .await
                    {
                        Ok(outcome) => outcome,
                        Err(error) => return automation_failure(error),
                    };
                    Ok(automation_mutation_outcome(
                        outcome,
                        "Scheduled Today delivery turned off",
                    ))
                }
                _ => Ok(today_delivery_usage()),
            }
        }
        Command::CancelReminder { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /reminder_cancel <reminder-id> confirm"));
            };
            let Ok(id) = Uuid::parse_str(id) else {
                return Ok(validation("Usage: /reminder_cancel <reminder-id> confirm"));
            };
            let idempotency_key = productivity_idempotency_key(
                "reminder",
                &context.origin.source,
                &format!("cancel:{id}"),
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
                CancelReminderOutcome::Failed => conflict("That reminder delivery already failed."),
                CancelReminderOutcome::NotFound => not_found("Reminder not found."),
                CancelReminderOutcome::IdempotencyConflict => {
                    conflict("That cancellation conflicts with an earlier action.")
                }
            };
            Ok(outcome)
        }
        Command::SnoozeReminder { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, duration] = fields.as_slice() else {
                return Ok(reminder_snooze_usage());
            };
            let Ok(id) = Uuid::parse_str(id) else {
                return Ok(reminder_snooze_usage());
            };
            let Some(duration) = parse_snooze_duration(duration) else {
                return Ok(reminder_snooze_usage());
            };
            let snoozed_until = context.now + duration;
            let idempotency_key = productivity_idempotency_key(
                "reminder",
                &context.origin.source,
                &format!("snooze:{id}:{}", snoozed_until.timestamp()),
            );
            let outcome = services
                .snooze_reminder(user, id, snoozed_until, &idempotency_key, context.now)
                .await
                .map_err(CommandError::internal)?;
            Ok(match outcome {
                SnoozeReminderOutcome::Snoozed(reminder)
                | SnoozeReminderOutcome::Replayed(reminder) => mutated(format!(
                    "Reminder snoozed until {}. New reminder: {}",
                    reminder.due_at.with_timezone(&user.timezone).to_rfc3339(),
                    reminder.id
                )),
                SnoozeReminderOutcome::Processing => {
                    conflict("That reminder is already being delivered and cannot be snoozed.")
                }
                SnoozeReminderOutcome::Delivered => {
                    conflict("That reminder was already delivered.")
                }
                SnoozeReminderOutcome::Failed => conflict("That reminder delivery already failed."),
                SnoozeReminderOutcome::Cancelled => {
                    conflict("That reminder was already cancelled.")
                }
                SnoozeReminderOutcome::LinkedTodo => validation(
                    "Todo notifications cannot be snoozed independently. Update the todo due time instead.",
                ),
                SnoozeReminderOutcome::NotFound => not_found("Reminder not found."),
                SnoozeReminderOutcome::IdempotencyConflict => {
                    conflict("That reminder snooze conflicts with an earlier request.")
                }
            })
        }
        Command::Remember { content } => {
            let Some((scope, content)) = remember_arguments(&content) else {
                return Ok(validation("Usage: /remember [project=<project-id>] <text>"));
            };
            let outcome = match services
                .remember(user, content, scope, &context.origin.source, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return memory_failure(error),
            };
            Ok(match outcome {
                CreateMemoryOutcome::Created(memory) => {
                    mutated(format!("Memory created: {}", memory.id))
                }
                CreateMemoryOutcome::Promoted(memory) => {
                    mutated(format!("Memory promoted to explicit: {}", memory.id))
                }
                CreateMemoryOutcome::Existing(memory) => {
                    mutated(format!("Memory already exists: {}", memory.id))
                }
                CreateMemoryOutcome::Reactivated(memory) => {
                    mutated(format!("Memory reactivated: {}", memory.id))
                }
                CreateMemoryOutcome::PreviouslyHandled => mutated(
                    "This remember request was previously handled; its memory is no longer present.",
                ),
                CreateMemoryOutcome::IdempotencyConflict => {
                    conflict("This remember request conflicts with an earlier request.")
                }
            })
        }
        Command::ListMemories { filter } => {
            let filter = match filter.as_deref() {
                None | Some("all") => MemoryFilter::All,
                Some("explicit") => MemoryFilter::Explicit,
                Some("inferred") => MemoryFilter::Inferred,
                Some(_) => return Ok(validation("Usage: /memories [all|explicit|inferred]")),
            };
            let memories = match services
                .list_memories(user, filter, MEMORY_LIST_LIMIT)
                .await
            {
                Ok(memories) => memories,
                Err(error) => return memory_failure(error),
            };
            Ok(display(presentation::memories(&memories, context.now)))
        }
        Command::ShowMemory { id } => {
            let Some(id) = id.and_then(|value| value.parse::<MemoryId>().ok()) else {
                return Ok(validation("Usage: /memory_show <id>"));
            };
            let memory = match services.show_memory(user, id).await {
                Ok(memory) => memory,
                Err(error) => return memory_failure(error),
            };
            Ok(display(presentation::memory(&memory, context.now)))
        }
        Command::EditMemory { arguments } => {
            let Some(split_at) = arguments.find(char::is_whitespace) else {
                return Ok(validation("Usage: /memory_edit <id> <replacement>"));
            };
            let id = &arguments[..split_at];
            let replacement = arguments[split_at..].trim();
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory_edit <id> <replacement>"));
            };
            if replacement.is_empty() {
                return Ok(validation("Usage: /memory_edit <id> <replacement>"));
            }
            let outcome = match services
                .edit_memory(user, id, replacement, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return memory_failure(error),
            };
            Ok(match outcome {
                EditMemoryOutcome::Updated(memory) => {
                    mutated(format!("Memory updated: {}", memory.id))
                }
                EditMemoryOutcome::Promoted(memory) => mutated(format!(
                    "Memory updated and promoted to explicit: {}",
                    memory.id
                )),
                EditMemoryOutcome::NotFound => not_found("Memory not found."),
                EditMemoryOutcome::ContentConflict => {
                    conflict("An explicit memory with that content already exists.")
                }
            })
        }
        Command::SupersedeMemory { arguments } => {
            let Some(split_at) = arguments.find(char::is_whitespace) else {
                return Ok(validation("Usage: /memory_supersede <id> <replacement>"));
            };
            let id = &arguments[..split_at];
            let replacement = arguments[split_at..].trim();
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory_supersede <id> <replacement>"));
            };
            if replacement.is_empty() {
                return Ok(validation("Usage: /memory_supersede <id> <replacement>"));
            }
            let outcome = match services
                .supersede_memory(user, id, replacement, &context.origin.source, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return memory_failure(error),
            };
            Ok(match outcome {
                SupersedeMemoryOutcome::Superseded {
                    replaced_id,
                    replacement,
                } => mutated(format!(
                    "Memory {replaced_id} superseded by {}.",
                    replacement.id
                )),
                SupersedeMemoryOutcome::AlreadySuperseded(replacement) => conflict(format!(
                    "That memory is already superseded by {replacement}."
                )),
                SupersedeMemoryOutcome::NotFound => not_found("Memory not found."),
                SupersedeMemoryOutcome::ContentConflict => {
                    conflict("The replacement must differ from the superseded memory.")
                }
                SupersedeMemoryOutcome::PreviouslyHandled => mutated(
                    "This supersession was previously handled; its replacement is no longer present.",
                ),
                SupersedeMemoryOutcome::IdempotencyConflict => {
                    conflict("This supersession conflicts with an earlier request.")
                }
            })
        }
        Command::ExpireMemory { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, expiration] = fields.as_slice() else {
                return Ok(validation("Usage: /memory_expire <id> <days|never>"));
            };
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory_expire <id> <days|never>"));
            };
            let expires_at = if *expiration == "never" {
                None
            } else {
                let Ok(days) = expiration.parse::<u32>() else {
                    return Ok(validation("Usage: /memory_expire <id> <days|never>"));
                };
                if days == 0 || days > MAX_MEMORY_EXPIRATION_DAYS {
                    return Ok(validation(format!(
                        "Memory expiration must be between 1 and {MAX_MEMORY_EXPIRATION_DAYS} days, or never."
                    )));
                }
                Some(context.occurred_at + TimeDelta::days(i64::from(days)))
            };
            match services
                .set_memory_expiration(user, id, expires_at, context.now)
                .await
            {
                Ok(true) => Ok(mutated(expires_at.map_or_else(
                    || "Memory expiration cleared.".to_owned(),
                    |expires_at| format!("Memory will expire at {}.", expires_at.to_rfc3339()),
                ))),
                Ok(false) => Ok(not_found("Memory not found.")),
                Err(error) => memory_failure(error),
            }
        }
        Command::ExplainMemories => match services.answer_memories(user, context.now).await {
            Ok(answer) => Ok(display(presentation::answer_memories(
                answer.as_ref(),
                user.timezone,
            ))),
            Err(error) => memory_failure(error),
        },
        Command::ListFollowUps => match services.follow_ups(user, context.now).await {
            Ok(follow_ups) => Ok(display(presentation::follow_ups(
                &follow_ups,
                user.timezone,
            ))),
            Err(error) => Err(CommandError::internal(error)),
        },
        Command::CancelFollowUp { id } => {
            let Some(Ok(id)) = id.as_deref().map(str::parse::<FollowUpId>) else {
                return Ok(validation("Usage: /follow_up_cancel <id>"));
            };
            match services.cancel_follow_up(user, id, context.now).await {
                Ok(CancelFollowUpOutcome::Cancelled(follow_up)) => Ok(mutated(format!(
                    "I won't check in about \"{}\".",
                    follow_up.topic
                ))),
                Ok(CancelFollowUpOutcome::AlreadySettled(follow_up)) => Ok(validation(format!(
                    "That follow-up is already {}.",
                    follow_up.status.as_str()
                ))),
                Err(FollowUpError::NotFound) => Ok(not_found("Follow-up not found.")),
                Err(error) => Err(CommandError::internal(error)),
            }
        }
        Command::UndoCorrection { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /memory_undo <id> confirm"));
            };
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory_undo <id> confirm"));
            };
            match services.undo_correction(user, id, context.now).await {
                Ok(undone) => Ok(mutated(presentation::undone_correction(id, &undone))),
                Err(error) => memory_failure(error),
            }
        }
        Command::ForgetMemory { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /memory_forget <id> confirm"));
            };
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory_forget <id> confirm"));
            };
            match services.forget_memory(user, id).await {
                Ok(true) => Ok(mutated("Memory permanently forgotten.")),
                Ok(false) => Ok(not_found("Memory not found.")),
                Err(error) => memory_failure(error),
            }
        }
        Command::ExportMemory { target } => {
            let target = match target.as_deref() {
                None | Some("all") => None,
                Some(id) => match id.parse::<MemoryId>() {
                    Ok(id) => Some(id),
                    Err(_) => return Ok(validation("Usage: /memory_export [id|all]")),
                },
            };
            let export = match services.export_memories(user, target).await {
                Ok(export) => export,
                Err(error) => return memory_failure(error),
            };
            let Some(bytes) = serialize_export(&export).map_err(CommandError::internal)? else {
                return Ok(input_too_large(
                    "Memory export exceeds the 10 MiB export limit.",
                ));
            };
            let file_name = target
                .map(|id| format!("memory-{id}.json"))
                .unwrap_or_else(|| "memories.json".to_owned());
            Ok(CommandOutcome {
                artifact: Some(NeutralArtifact {
                    file_name,
                    media_type: "application/json".to_owned(),
                    bytes,
                }),
                ..CommandOutcome::default()
            })
        }
        Command::MemoryInference { value } => {
            let Some(value) = value else {
                let enabled = match services.memory_inference_enabled(user).await {
                    Ok(enabled) => enabled,
                    Err(error) => return memory_failure(error),
                };
                return Ok(display(inference_status(enabled)));
            };
            let enabled = match value.as_str() {
                "on" => true,
                "off" => false,
                _ => return Ok(validation("Usage: /memory_inference [on|off]")),
            };
            if let Err(error) = services
                .set_memory_inference_enabled(user, enabled, context.now)
                .await
            {
                return memory_failure(error);
            }
            Ok(mutated(inference_status(enabled)))
        }
        Command::CreateTodo { title } => {
            if title.is_empty() {
                return Ok(validation("Usage: /todo_create <title>"));
            }
            let request = CreateTodoRequest::new(title);
            let key = todo_idempotency_key(&context.origin.source, "create");
            let outcome = match services
                .create_todo(user, &request, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo created"))
        }
        Command::ListTodos { arguments } => {
            let Some(filter) = parse_todo_filter(&arguments) else {
                return Ok(validation(
                    "Usage: /todos [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
                ));
            };
            let todos = match services
                .list_todos(user, filter, TODO_LIST_LIMIT, context.now)
                .await
            {
                Ok(todos) => todos,
                Err(error) => return todo_failure(error),
            };
            Ok(display(presentation::todos(
                &todos,
                user.timezone,
                context.now,
            )))
        }
        Command::ShowTodo { id } => {
            let Some(id) = id.and_then(|value| value.parse::<TodoId>().ok()) else {
                return Ok(validation("Usage: /todo_show <todo-id>"));
            };
            let details = match services.show_todo(user, id).await {
                Ok(details) => details,
                Err(error) => return todo_failure(error),
            };
            Ok(display(presentation::todo(
                &details,
                user.timezone,
                context.now,
            )))
        }
        Command::UpdateTodo { arguments } => {
            let Some((id, remainder)) = split_argument(&arguments) else {
                return Ok(todo_update_usage());
            };
            let Some((field, value)) = split_argument(remainder) else {
                return Ok(todo_update_usage());
            };
            let Ok(id) = id.parse::<TodoId>() else {
                return Ok(todo_update_usage());
            };
            let existing = match services.show_todo(user, id).await {
                Ok(details) => details.todo,
                Err(error) => return todo_failure(error),
            };
            let target = context.origin.delivery_target.clone();
            let mut patch = TodoPatch::default();
            match field {
                "title" => {
                    patch.title = Some(value.to_owned());
                    if existing.notification.is_some() {
                        patch.notification = NotificationUpdate::Replace(target);
                    }
                }
                "notes" => {
                    patch.notes = Some(if value == "clear" {
                        None
                    } else {
                        Some(value.to_owned())
                    });
                }
                "priority" => {
                    patch.priority = match value {
                        "none" => Some(TodoPriority::None),
                        "low" => Some(TodoPriority::Low),
                        "medium" => Some(TodoPriority::Medium),
                        "high" => Some(TodoPriority::High),
                        _ => return Ok(todo_update_usage()),
                    };
                }
                "due_at" => {
                    let due_at = if value == "clear" {
                        None
                    } else {
                        let Ok(value) = DateTime::parse_from_rfc3339(value) else {
                            return Ok(validation("due_at must be an RFC3339 timestamp or clear."));
                        };
                        Some(value.with_timezone(&Utc))
                    };
                    if due_at.is_none() {
                        patch.notification = NotificationUpdate::Disable;
                    } else if existing.notification.is_some() {
                        patch.notification = NotificationUpdate::Replace(target);
                    }
                    patch.due_at = Some(due_at);
                }
                "notification" => {
                    patch.notification = match value {
                        "on" => NotificationUpdate::Replace(target),
                        "off" => NotificationUpdate::Disable,
                        _ => return Ok(todo_update_usage()),
                    };
                }
                _ => return Ok(todo_update_usage()),
            }
            let key = todo_idempotency_key(&context.origin.source, "update");
            let outcome = match services
                .update_todo(user, id, &patch, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo updated"))
        }
        Command::CompleteTodo { id } => {
            let Some(id) = id.and_then(|value| value.parse::<TodoId>().ok()) else {
                return Ok(validation("Usage: /todo_complete <todo-id>"));
            };
            let key = todo_idempotency_key(&context.origin.source, "complete");
            let outcome = match services.complete_todo(user, id, &key, context.now).await {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo completed"))
        }
        Command::ReopenTodo { id } => {
            let Some(id) = id.and_then(|value| value.parse::<TodoId>().ok()) else {
                return Ok(validation("Usage: /todo_reopen <todo-id>"));
            };
            let key = todo_idempotency_key(&context.origin.source, "reopen");
            let outcome = match services.reopen_todo(user, id, &key, context.now).await {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo reopened"))
        }
        Command::CancelTodo { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /todo_cancel <todo-id> confirm"));
            };
            let Ok(id) = id.parse::<TodoId>() else {
                return Ok(validation("Usage: /todo_cancel <todo-id> confirm"));
            };
            let key = todo_idempotency_key(&context.origin.source, "cancel");
            let outcome = match services.cancel_todo(user, id, &key, context.now).await {
                Ok(outcome) => outcome,
                Err(error) => return todo_failure(error),
            };
            Ok(todo_mutation_outcome(outcome, "Todo cancelled"))
        }
        Command::CreateProject { name } => {
            if name.is_empty() {
                return Ok(validation("Usage: /project_create <name>"));
            }
            let key = project_idempotency_key(&context.origin.source, "create");
            let outcome = match services
                .create_project(user, &name, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return project_failure(error),
            };
            Ok(project_mutation_outcome(outcome, "Project created"))
        }
        Command::ListProjects { filter } => {
            let filter = match filter.as_deref().unwrap_or("active") {
                "active" => ProjectListFilter::Active,
                "archived" => ProjectListFilter::Archived,
                "all" => ProjectListFilter::All,
                _ => return Ok(validation("Usage: /projects [active|archived|all]")),
            };
            let projects = match services
                .list_projects(user, filter, PROJECT_LIST_LIMIT)
                .await
            {
                Ok(projects) => projects,
                Err(error) => return project_failure(error),
            };
            Ok(display(presentation::projects(&projects)))
        }
        Command::ShowProject { id } => {
            let Some(id) = id.and_then(|value| value.parse::<ProjectId>().ok()) else {
                return Ok(validation("Usage: /project_show <project-id>"));
            };
            let details = match services.show_project(user, id).await {
                Ok(details) => details,
                Err(error) => return project_failure(error),
            };
            Ok(display(presentation::project(&details)))
        }
        Command::ResumeProject { id } => {
            let Some(id) = id.and_then(|value| value.parse::<ProjectId>().ok()) else {
                return Ok(validation("Usage: /project_resume <project-id>"));
            };
            let key = project_idempotency_key(&context.origin.source, "resume");
            match services.resume_project(user, id, &key, context.now).await {
                Ok(resumed) => Ok(mutated(presentation::project_resumed(
                    &resumed,
                    user.timezone,
                ))),
                Err(ResumeProjectError::Project(error)) => project_failure(error),
                Err(ResumeProjectError::Conversation(ConversationError::NotFound)) => {
                    Ok(not_found("Conversation not found."))
                }
                Err(ResumeProjectError::Conversation(error)) => Err(conversation_error(error)),
                Err(ResumeProjectError::Conflict) => Ok(conflict(
                    "The project changed while it was being resumed. Try again.",
                )),
            }
        }
        Command::ShowProjectNotes { id } => {
            let Some(id) = id.and_then(|value| value.parse::<ProjectId>().ok()) else {
                return Ok(validation("Usage: /project_notes <project-id>"));
            };
            match services.project_notes(user, id).await {
                Ok(notes) => Ok(display(presentation::project_notes(&notes))),
                Err(error) => project_failure(error),
            }
        }
        Command::ShowProjectCatchUp { id } => {
            let Some(id) = id.and_then(|value| value.parse::<ProjectId>().ok()) else {
                return Ok(validation("Usage: /project_catch_up <project-id>"));
            };
            match services.project_catch_up(user, id, context.now).await {
                Ok(catch_up) => Ok(display(presentation::project_catch_up(&catch_up))),
                Err(error) => project_failure(error),
            }
        }
        Command::RenameProject { arguments } => {
            let Some((id, remainder)) = split_argument(&arguments) else {
                return Ok(project_rename_usage());
            };
            let Some((revision, name)) = split_argument(remainder) else {
                return Ok(project_rename_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<ProjectId>(), revision.parse::<u64>()) else {
                return Ok(project_rename_usage());
            };
            let key = project_idempotency_key(&context.origin.source, "rename");
            let outcome = match services
                .rename_project(user, id, revision, name, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return project_failure(error),
            };
            Ok(project_mutation_outcome(outcome, "Project renamed"))
        }
        Command::ArchiveProject { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, revision, "confirm"] = fields.as_slice() else {
                return Ok(project_archive_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<ProjectId>(), revision.parse::<u64>()) else {
                return Ok(project_archive_usage());
            };
            let key = project_idempotency_key(&context.origin.source, "archive");
            let outcome = match services
                .archive_project(user, id, revision, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return project_failure(error),
            };
            Ok(project_mutation_outcome(outcome, "Project archived"))
        }
        Command::AttachProjectResource { arguments } => {
            project_resource_mutation(services, user, &context, &arguments, true).await
        }
        Command::DetachProjectResource { arguments } => {
            project_resource_mutation(services, user, &context, &arguments, false).await
        }
        Command::ShowProjectDashboard => {
            let dashboard = match services.project_dashboard(user, context.now).await {
                Ok(dashboard) => dashboard,
                Err(error) => return project_failure(error),
            };
            Ok(display(presentation::project_dashboard(&dashboard)))
        }
        Command::ShowProjectReview => {
            let review = match services.project_review(user, context.now).await {
                Ok(review) => review,
                Err(error) => return project_failure(error),
            };
            Ok(display(presentation::project_review(
                &review,
                user.timezone,
            )))
        }
        Command::ListSkills => match services.list_skills(user).await {
            Ok(skills) => Ok(display(presentation::skills(&skills))),
            Err(error) => skill_failure(error),
        },
        Command::RunSkill { arguments } => {
            let Some((name, request)) = split_argument(&arguments)
                .or_else(|| (!arguments.trim().is_empty()).then_some((arguments.trim(), "")))
            else {
                return Ok(validation("Usage: /skill <name> [request]"));
            };
            let skill = match services.show_skill(user, name, None).await {
                Ok(skill) => skill,
                Err(error) => return skill_failure(error),
            };
            let turn = services
                .submit_turn(
                    user,
                    context.origin,
                    &skill_request(&skill, request),
                    context.now,
                )
                .await
                .map_err(conversation_error)?;
            let mut outcome = CommandOutcome::default();
            append_turn_outcome(&mut outcome, turn, user.timezone);
            Ok(outcome)
        }
        Command::ShowSkill { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let (name, revision) = match fields.as_slice() {
                [name] => (*name, None),
                [name, revision] => match revision.parse::<u64>() {
                    Ok(revision) if revision > 0 => (*name, Some(revision)),
                    _ => return Ok(validation("Usage: /skill_show <name> [revision]")),
                },
                _ => return Ok(validation("Usage: /skill_show <name> [revision]")),
            };
            match services.show_skill(user, name, revision).await {
                Ok(skill) => Ok(display(presentation::skill(&skill, user.timezone))),
                Err(error) => skill_failure(error),
            }
        }
        Command::SkillHistory { name } => {
            let Some(name) = name else {
                return Ok(validation("Usage: /skill_history <name>"));
            };
            match services.skill_history(user, &name).await {
                Ok(revisions) => Ok(display(presentation::skill_history(
                    &name.to_ascii_lowercase(),
                    &revisions,
                    user.timezone,
                ))),
                Err(error) => skill_failure(error),
            }
        }
        Command::RollbackSkill { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [name, revision] = fields.as_slice() else {
                return Ok(validation("Usage: /skill_rollback <name> <revision>"));
            };
            let Ok(revision) = revision.parse::<u64>() else {
                return Ok(validation("Usage: /skill_rollback <name> <revision>"));
            };
            match services
                .rollback_skill(user, name, revision, context.now)
                .await
            {
                Ok(skill) => Ok(mutated(format!(
                    "Skill {} restored from revision {revision} as revision {}.",
                    skill.name, skill.revision
                ))),
                Err(error) => skill_failure(error),
            }
        }
        Command::DeleteSkill { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [name, "confirm"] = fields.as_slice() else {
                return Ok(validation(
                    "Usage: /skill_delete <name> confirm. This deletes every revision.",
                ));
            };
            match services.delete_skill(user, name).await {
                Ok(()) => Ok(mutated(format!(
                    "Skill {} and its history were deleted.",
                    name.to_ascii_lowercase()
                ))),
                Err(error) => skill_failure(error),
            }
        }
        Command::DiffSkill { arguments } => {
            let usage = || validation("Usage: /skill_diff <name> <from-revision> [to-revision]");
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let (name, from, to) = match fields.as_slice() {
                [name, from] => (*name, from.parse::<u64>(), Ok(None)),
                [name, from, to] => (*name, from.parse::<u64>(), to.parse::<u64>().map(Some)),
                _ => return Ok(usage()),
            };
            let (Ok(from), Ok(to)) = (from, to) else {
                return Ok(usage());
            };
            let (old, new) = match (
                services.show_skill(user, name, Some(from)).await,
                services.show_skill(user, name, to).await,
            ) {
                (Ok(old), Ok(new)) => (old, new),
                (Err(error), _) | (_, Err(error)) => return skill_failure(error),
            };
            Ok(display(presentation::skill_diff(&old, &new)))
        }
        Command::ExportSkill { name } => {
            let Some(name) = name else {
                return Ok(validation("Usage: /skill_export <name>"));
            };
            match services.export_skill(user, &name).await {
                Ok(text) => Ok(CommandOutcome {
                    artifact: Some(NeutralArtifact {
                        file_name: "SKILL.md".to_owned(),
                        media_type: "text/markdown".to_owned(),
                        bytes: text.into_bytes(),
                    }),
                    ..CommandOutcome::default()
                }),
                Err(error) => skill_failure(error),
            }
        }
        Command::ImportSkill { arguments } => {
            let (source, code) = split_import_confirmation(&arguments);
            if source.is_empty() {
                return Ok(validation(
                    "Usage: /skill_import <https-url|absolute-path> [confirm <code>]",
                ));
            }
            let Some(code) = code else {
                let preview = match services.preview_skill_import(user, source).await {
                    Ok(preview) => preview,
                    Err(error) => return skill_file_failure(error),
                };
                return Ok(display(format!(
                    "{}\n\nTo save it, run /skill_import {source} confirm {}",
                    preview.draft.review_text(),
                    preview.code
                )));
            };
            match services.import_skill(user, source, code, context.now).await {
                Ok(skill) => Ok(mutated(format!(
                    "Imported skill {} as revision {}.",
                    skill.name, skill.revision
                ))),
                Err(error) => skill_file_failure(error),
            }
        }
        Command::AddCalendar { arguments } => {
            let Some((name, locator)) = arguments.split_once('|') else {
                return Ok(calendar_add_usage());
            };
            let key = calendar_idempotency_key(&context.origin.source, "add");
            let source = match services
                .add_calendar_source(user, name, locator, &key, context.now)
                .await
            {
                Ok(source) => source,
                Err(error) => return calendar_failure(error),
            };
            Ok(mutated(presentation::calendar_source_added(&source)))
        }
        Command::ListCalendars => {
            let sources = match services.calendar_sources(user).await {
                Ok(sources) => sources,
                Err(error) => return calendar_failure(error),
            };
            Ok(display(presentation::calendar_sources(
                &sources,
                context.now,
            )))
        }
        Command::RefreshCalendar { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, revision] = fields.as_slice() else {
                return Ok(calendar_refresh_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<CalendarSourceId>(), revision.parse::<u64>())
            else {
                return Ok(calendar_refresh_usage());
            };
            let key = calendar_idempotency_key(&context.origin.source, "refresh");
            let source = match services
                .refresh_calendar_source(user, id, revision, &key, context.now)
                .await
            {
                Ok(source) => source,
                Err(error) => return calendar_failure(error),
            };
            Ok(mutated(presentation::calendar_source_refreshed(&source)))
        }
        Command::SetCalendarSync { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, revision, cadence] = fields.as_slice() else {
                return Ok(calendar_sync_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<CalendarSourceId>(), revision.parse::<u64>())
            else {
                return Ok(calendar_sync_usage());
            };
            let cadence = if *cadence == "off" {
                None
            } else {
                let Ok(cadence) = cadence.parse::<CalendarSyncCadence>() else {
                    return Ok(calendar_sync_usage());
                };
                Some(cadence)
            };
            let key = calendar_idempotency_key(&context.origin.source, "sync");
            let source = match services
                .set_calendar_sync(user, id, revision, cadence, &key, context.now)
                .await
            {
                Ok(source) => source,
                Err(error) => return calendar_failure(error),
            };
            Ok(mutated(presentation::calendar_sync_updated(&source)))
        }
        Command::RemoveCalendar { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, revision, "confirm"] = fields.as_slice() else {
                return Ok(calendar_remove_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<CalendarSourceId>(), revision.parse::<u64>())
            else {
                return Ok(calendar_remove_usage());
            };
            let key = calendar_idempotency_key(&context.origin.source, "remove");
            let source = match services
                .remove_calendar_source(user, id, revision, &key, context.now)
                .await
            {
                Ok(source) => source,
                Err(error) => return calendar_failure(error),
            };
            Ok(mutated(format!("Calendar removed: {}", source.id)))
        }
        Command::ShowCalendarAgenda { days } => {
            let days = match days.as_deref().unwrap_or("7").parse::<u32>() {
                Ok(days) if (1..=MAX_AGENDA_DAYS).contains(&days) => days,
                _ => return Ok(calendar_agenda_usage()),
            };
            let agenda = match services.calendar_agenda(user, days, context.now).await {
                Ok(agenda) => agenda,
                Err(error) => return calendar_failure(error),
            };
            Ok(display(presentation::calendar_agenda(
                &agenda,
                user.timezone,
                days,
            )))
        }
        Command::CreateAutomation { arguments } => {
            let Some(recurrence_and_content) = parse_automation_create(&arguments) else {
                return Ok(automation_create_usage());
            };
            let request = CreateAutomationRequest {
                content: recurrence_and_content.1,
                delivery_target: context.origin.delivery_target.clone(),
                timezone: user.timezone,
                recurrence: recurrence_and_content.0,
                agent_model_alias: None,
                agent_action_policy: None,
                agent_action_scope: None,
            };
            let key = automation_idempotency_key(&context.origin.source, "create");
            let outcome = match services
                .create_automation(user, &request, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return automation_failure(error),
            };
            Ok(automation_mutation_outcome(outcome, "Automation created"))
        }
        Command::ListAutomations { filter } => {
            let filter = match filter.as_deref().unwrap_or("active") {
                "active" => AutomationListFilter::Active,
                "all" => AutomationListFilter::All,
                _ => return Ok(validation("Usage: /automations [active|all]")),
            };
            let automations = match services
                .list_automations(user, filter, AUTOMATION_LIST_LIMIT)
                .await
            {
                Ok(automations) => automations,
                Err(error) => return automation_failure(error),
            };
            Ok(display(presentation::automations(&automations)))
        }
        Command::ShowAutomation { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /automation_show <automation-id>"));
            };
            let automation = match services.show_automation(user, id).await {
                Ok(automation) => automation,
                Err(error) => return automation_failure(error),
            };
            Ok(display(presentation::automation(&automation)))
        }
        Command::PauseAutomation { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /automation_pause <automation-id>"));
            };
            let key = automation_idempotency_key(&context.origin.source, "pause");
            let outcome = match services
                .pause_automation(user, id, None, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return automation_failure(error),
            };
            Ok(automation_mutation_outcome(outcome, "Automation paused"))
        }
        Command::ResumeAutomation { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let (id, resolution) = match fields.as_slice() {
                [id] => (*id, None),
                [id, resolution] => {
                    let Ok(resolution) = resolution.parse::<ResumeResolution>() else {
                        return Ok(automation_resume_usage());
                    };
                    (*id, Some(resolution))
                }
                _ => return Ok(automation_resume_usage()),
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(automation_resume_usage());
            };
            let key = automation_idempotency_key(&context.origin.source, "resume");
            let outcome = match services
                .resume_automation(user, id, None, resolution, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return automation_failure(error),
            };
            Ok(automation_mutation_outcome(outcome, "Automation resumed"))
        }
        Command::CancelAutomation { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation(
                    "Usage: /automation_cancel <automation-id> confirm",
                ));
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(validation(
                    "Usage: /automation_cancel <automation-id> confirm",
                ));
            };
            let key = automation_idempotency_key(&context.origin.source, "cancel");
            let outcome = match services
                .cancel_automation(user, id, None, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return automation_failure(error),
            };
            Ok(automation_mutation_outcome(outcome, "Automation cancelled"))
        }
        Command::CreateRoutine { arguments } => {
            let Some((recurrence, action_policy, action_scope, goal)) =
                parse_routine_create(&arguments)
            else {
                return Ok(routine_create_usage());
            };
            let model_alias = match services.selected_model_alias(user).await {
                Ok(alias) => alias,
                Err(error) => return catalog_failure(error),
            };
            let request = CreateAutomationRequest {
                content: goal,
                delivery_target: context.origin.delivery_target.clone(),
                timezone: user.timezone,
                recurrence,
                agent_model_alias: Some(model_alias),
                agent_action_policy: Some(action_policy),
                agent_action_scope: Some(action_scope),
            };
            let key = automation_idempotency_key(&context.origin.source, "routine_create");
            let outcome = match services
                .create_agent_routine(user, &request, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return automation_failure(error),
            };
            Ok(automation_mutation_outcome(
                outcome,
                &format!(
                    "Routine created (actions {}, tools {})",
                    action_policy.as_str(),
                    action_scope.as_str()
                ),
            ))
        }
        Command::ListRoutines { filter } => {
            let filter = match filter.as_deref().unwrap_or("active") {
                "active" => AutomationListFilter::Active,
                "all" => AutomationListFilter::All,
                _ => return Ok(validation("Usage: /routines [active|all]")),
            };
            let routines = match services
                .list_agent_routines(user, filter, AUTOMATION_LIST_LIMIT)
                .await
            {
                Ok(routines) => routines,
                Err(error) => return automation_failure(error),
            };
            Ok(display(presentation::agent_routines(&routines)))
        }
        Command::ShowRoutine { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /routine_show <routine-id>"));
            };
            let routine = match services.show_agent_routine(user, id).await {
                Ok(routine) => routine,
                Err(error) => return automation_failure(error),
            };
            Ok(display(presentation::agent_routine(&routine)))
        }
        Command::RunRoutine { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /routine_run <routine-id>"));
            };
            match services.run_agent_routine_now(user, id, context.now).await {
                Ok(_) => Ok(mutated("Routine run queued.")),
                Err(error) => automation_failure(error),
            }
        }
        Command::ListRoutineRuns { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /routine_runs <routine-id>"));
            };
            let runs = match services
                .list_agent_runs(user, Some(id), ROUTINE_RUN_LIST_LIMIT)
                .await
            {
                Ok(runs) => runs,
                Err(error) => return automation_failure(error),
            };
            Ok(display(presentation::agent_runs(&runs)))
        }
        Command::ShowRoutineRun { id } => {
            let Some(id) = id.filter(|value| Uuid::parse_str(value).is_ok()) else {
                return Ok(validation("Usage: /routine_run_show <run-id>"));
            };
            let run = match services.show_agent_run(user, &id).await {
                Ok(run) => run,
                Err(error) => return automation_failure(error),
            };
            Ok(display(presentation::agent_run(&run)))
        }
        Command::ShowRoutineDashboard => {
            let dashboard = match services.agent_routine_dashboard(user, context.now).await {
                Ok(dashboard) => dashboard,
                Err(error) => return automation_failure(error),
            };
            Ok(display(presentation::agent_routine_dashboard(&dashboard)))
        }
        Command::SetRoutineGoal { arguments } => {
            let Some((id, goal)) = split_argument(&arguments) else {
                return Ok(routine_goal_usage());
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(routine_goal_usage());
            };
            let routine = match services
                .set_agent_routine_goal(user, id, goal, context.now)
                .await
            {
                Ok(routine) => routine,
                Err(error) => return automation_failure(error),
            };
            Ok(mutated(format!(
                "Routine goal updated (revision {}).",
                routine.automation.revision
            )))
        }
        Command::SetRoutineSchedule { arguments } => {
            let Some((id, recurrence)) = parse_routine_schedule(&arguments) else {
                return Ok(routine_schedule_usage());
            };
            let routine = match services
                .set_agent_routine_schedule(user, id, recurrence, context.now)
                .await
            {
                Ok(routine) => routine,
                Err(error) => return automation_failure(error),
            };
            Ok(mutated(format!(
                "Routine schedule updated (revision {}).",
                routine.automation.revision
            )))
        }
        Command::SetRoutineModel { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, alias] = fields.as_slice() else {
                return Ok(routine_model_usage());
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(routine_model_usage());
            };
            match services.validate_model_alias(user, alias).await {
                Ok(()) => {}
                Err(CatalogError::ModelUnavailable) => {
                    return Ok(not_found("Model alias is unavailable."));
                }
                Err(error) => return catalog_failure(error),
            }
            let routine = match services
                .set_agent_routine_model(user, id, alias, context.now)
                .await
            {
                Ok(routine) => routine,
                Err(error) => return automation_failure(error),
            };
            Ok(mutated(format!(
                "Routine model set to {} (revision {}).",
                routine.model_alias, routine.automation.revision
            )))
        }
        Command::SetRoutineSkill { arguments } => {
            let usage = || validation("Usage: /routine_skill <routine-id> <skill-name|none>");
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, name] = fields.as_slice() else {
                return Ok(usage());
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(usage());
            };
            // Pin the skill's current revision; later edits don't change the routine.
            let pin = if name.eq_ignore_ascii_case("none") {
                None
            } else {
                match services.show_skill(user, name, None).await {
                    Ok(skill) => Some(crate::automation::SkillPin {
                        name: skill.name,
                        revision: skill.revision,
                    }),
                    Err(error) => return skill_failure(error),
                }
            };
            let routine = match services
                .set_agent_routine_skill(user, id, pin.as_ref(), context.now)
                .await
            {
                Ok(routine) => routine,
                Err(error) => return automation_failure(error),
            };
            Ok(mutated(match routine.skill {
                Some(pin) => format!(
                    "Routine now follows skill {} at revision {} (routine revision {}). Later edits to the skill don't apply until you run this again.",
                    pin.name, pin.revision, routine.automation.revision
                ),
                None => format!(
                    "Routine no longer uses a skill (revision {}).",
                    routine.automation.revision
                ),
            }))
        }
        Command::SetRoutinePolicy { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, policy] = fields.as_slice() else {
                return Ok(validation(
                    "Usage: /routine_policy <routine-id> <read_only|internal_write|external_write|destructive>",
                ));
            };
            let (Ok(id), Ok(policy)) = (
                id.parse::<AutomationId>(),
                policy.parse::<RoutineActionPolicy>(),
            ) else {
                return Ok(validation(
                    "Usage: /routine_policy <routine-id> <read_only|internal_write|external_write|destructive>",
                ));
            };
            let routine = match services
                .set_agent_routine_action_policy(user, id, policy, context.now)
                .await
            {
                Ok(routine) => routine,
                Err(error) => return automation_failure(error),
            };
            Ok(mutated(format!(
                "Routine action policy set to {} (revision {}).",
                routine.action_policy.as_str(),
                routine.automation.revision
            )))
        }
        Command::SetRoutineScope { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, scope] = fields.as_slice() else {
                return Ok(routine_scope_usage());
            };
            let (Ok(id), Ok(scope)) = (
                id.parse::<AutomationId>(),
                scope.parse::<RoutineActionScope>(),
            ) else {
                return Ok(routine_scope_usage());
            };
            let routine = match services
                .set_agent_routine_action_scope(user, id, scope, context.now)
                .await
            {
                Ok(routine) => routine,
                Err(error) => return automation_failure(error),
            };
            Ok(mutated(format!(
                "Routine action tools set to {} (revision {}).",
                routine.action_scope.as_str(),
                routine.automation.revision
            )))
        }
        Command::PauseRoutine { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /routine_pause <routine-id>"));
            };
            if let Err(error) = services.show_agent_routine(user, id).await {
                return automation_failure(error);
            }
            let key = automation_idempotency_key(&context.origin.source, "routine_pause");
            let outcome = match services
                .pause_automation(user, id, None, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return automation_failure(error),
            };
            Ok(automation_mutation_outcome(outcome, "Routine paused"))
        }
        Command::ResumeRoutine { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let (id, resolution) = match fields.as_slice() {
                [id] => (*id, None),
                [id, resolution] => {
                    let Ok(resolution) = resolution.parse::<ResumeResolution>() else {
                        return Ok(validation(
                            "Usage: /routine_resume <routine-id> [earlier|later|skip]",
                        ));
                    };
                    (*id, Some(resolution))
                }
                _ => {
                    return Ok(validation(
                        "Usage: /routine_resume <routine-id> [earlier|later|skip]",
                    ));
                }
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(validation(
                    "Usage: /routine_resume <routine-id> [earlier|later|skip]",
                ));
            };
            if let Err(error) = services.show_agent_routine(user, id).await {
                return automation_failure(error);
            }
            let key = automation_idempotency_key(&context.origin.source, "routine_resume");
            let outcome = match services
                .resume_automation(user, id, None, resolution, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return automation_failure(error),
            };
            Ok(automation_mutation_outcome(outcome, "Routine resumed"))
        }
        Command::CancelRoutine { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /routine_cancel <routine-id> confirm"));
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(validation("Usage: /routine_cancel <routine-id> confirm"));
            };
            if let Err(error) = services.show_agent_routine(user, id).await {
                return automation_failure(error);
            }
            let key = automation_idempotency_key(&context.origin.source, "routine_cancel");
            let outcome = match services
                .cancel_automation(user, id, None, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return automation_failure(error),
            };
            Ok(automation_mutation_outcome(outcome, "Routine cancelled"))
        }
        Command::ListRoutineActions { filter } => {
            let active_only = match filter.as_deref().unwrap_or("pending") {
                "pending" => true,
                "all" => false,
                _ => return Ok(validation("Usage: /routine_actions [pending|all]")),
            };
            let actions = match services
                .list_agent_actions(user, active_only, AUTOMATION_LIST_LIMIT, context.now)
                .await
            {
                Ok(actions) => actions,
                Err(error) => return agent_action_failure(error),
            };
            Ok(display(presentation::agent_actions(
                &actions,
                user.timezone,
            )))
        }
        Command::ShowRoutineAction { id } => {
            let Some(id) = id.filter(|id| valid_uuid(id)) else {
                return Ok(validation("Usage: /routine_action_show <action-id>"));
            };
            let action = match services.show_agent_action(user, &id, context.now).await {
                Ok(action) => action,
                Err(error) => return agent_action_failure(error),
            };
            Ok(display(presentation::agent_action(&action, user.timezone)))
        }
        Command::DecideRoutineAction { id, approve } => {
            let usage = if approve {
                "Usage: /routine_action_approve <action-id>"
            } else {
                "Usage: /routine_action_reject <action-id>"
            };
            let Some(id) = id.filter(|id| valid_uuid(id)) else {
                return Ok(validation(usage));
            };
            match services
                .decide_agent_action(
                    user,
                    &id,
                    approve,
                    context.approval_method.as_str(),
                    context.now,
                )
                .await
            {
                Ok(()) if approve => Ok(mutated("Routine action approved for execution.")),
                Ok(()) => Ok(mutated("Routine action rejected.")),
                Err(error) => agent_action_failure(error),
            }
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
        Command::Proactive { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            match fields.as_slice() {
                [] | ["show"] => {
                    let settings = match services.proactive_settings(user).await {
                        Ok(settings) => settings,
                        Err(error) => return proactive_failure(error),
                    };
                    let follow_ups = services
                        .scheduled_follow_ups(user)
                        .await
                        .map_err(CommandError::internal)?;
                    Ok(display(presentation::proactive(
                        &settings,
                        follow_ups,
                        user.timezone,
                        context.now,
                    )))
                }
                ["on"] => {
                    let applied = match services
                        .set_proactive_enabled(
                            user,
                            true,
                            &context.origin.delivery_target,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        "Proactive check-ins enabled.",
                    ))
                }
                ["off"] => {
                    let applied = match services
                        .set_proactive_enabled(
                            user,
                            false,
                            &context.origin.delivery_target,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        "Proactive check-ins disabled.",
                    ))
                }
                ["quiet", start, end] => {
                    let Some((start, end)) = parse_quiet_hours(start, end) else {
                        return Ok(proactive_usage());
                    };
                    let applied = match services
                        .set_proactive_quiet_hours(
                            user,
                            start,
                            end,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        format!(
                            "Proactive quiet hours updated to {}-{} {}.",
                            start.format("%H:%M"),
                            end.format("%H:%M"),
                            user.timezone.name()
                        ),
                    ))
                }
                ["limit", limit] => {
                    let Some(limit) = limit
                        .parse::<u8>()
                        .ok()
                        .filter(|value| (1..=3).contains(value))
                    else {
                        return Ok(proactive_usage());
                    };
                    let applied = match services
                        .set_proactive_daily_limit(
                            user,
                            limit,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        format!("Proactive daily limit updated to {limit}."),
                    ))
                }
                ["snooze", "off"] => {
                    let applied = match services
                        .set_proactive_snoozed_until(
                            user,
                            None,
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        "Proactive snooze cleared.",
                    ))
                }
                ["snooze", duration] => {
                    let Some(duration) = parse_snooze_duration(duration) else {
                        return Ok(proactive_usage());
                    };
                    let until = context.occurred_at + duration;
                    let applied = match services
                        .set_proactive_snoozed_until(
                            user,
                            Some(until),
                            context.occurred_at,
                            context.event_sequence,
                            context.now,
                        )
                        .await
                    {
                        Ok(applied) => applied,
                        Err(error) => return proactive_failure(error),
                    };
                    Ok(proactive_mutation_outcome(
                        applied,
                        format!(
                            "Proactive check-ins snoozed until {}.",
                            until.with_timezone(&user.timezone).to_rfc3339()
                        ),
                    ))
                }
                _ => Ok(proactive_usage()),
            }
        }
        Command::Companion { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            match fields.as_slice() {
                [] | ["show"] => {
                    let settings = match services.behavior_settings(user).await {
                        Ok(settings) => settings,
                        Err(error) => return behavior_failure(error),
                    };
                    Ok(display(presentation::companion(&settings, context.now)))
                }
                ["profile", profile] => {
                    let Ok(profile) = CompanionProfile::try_from(*profile) else {
                        return Ok(companion_usage());
                    };
                    match services
                        .set_companion_profile(user, profile, context.now)
                        .await
                    {
                        Ok(()) => Ok(mutated(format!(
                            "Companion profile set to {}.",
                            profile.as_str()
                        ))),
                        Err(error) => behavior_failure(error),
                    }
                }
                ["low_energy", "off"] => {
                    match services.set_low_energy_until(user, None, context.now).await {
                        Ok(()) => Ok(mutated("Low-energy mode turned off.")),
                        Err(error) => behavior_failure(error),
                    }
                }
                ["low_energy", hours] => {
                    let Some(hours) = hours
                        .parse::<u32>()
                        .ok()
                        .filter(|hours| (1..=MAX_LOW_ENERGY_HOURS).contains(hours))
                    else {
                        return Ok(companion_usage());
                    };
                    let until = context.occurred_at + TimeDelta::hours(i64::from(hours));
                    match services
                        .set_low_energy_until(user, Some(until), context.now)
                        .await
                    {
                        Ok(()) => Ok(mutated(format!(
                            "Low-energy mode enabled until {}.",
                            until.with_timezone(&user.timezone).to_rfc3339()
                        ))),
                        Err(error) => behavior_failure(error),
                    }
                }
                ["reset"] => match services.reset_companion_behavior(user, context.now).await {
                    Ok(()) => Ok(mutated("Companion behavior reset to balanced.")),
                    Err(error) => behavior_failure(error),
                },
                _ => Ok(companion_usage()),
            }
        }
        Command::Usage { window, all_users } => {
            if all_users && !user.is_admin() {
                return Ok(forbidden(
                    "Only administrators can view system reliability.",
                ));
            }
            let window = match window.as_deref().unwrap_or("7d").try_into() {
                Ok(window) => window,
                Err(ObservabilityError::InvalidWindow) => {
                    return Ok(observability_usage(all_users));
                }
                Err(error) => return Err(observability_error(error)),
            };
            let report = match services
                .usage_report(user, window, all_users, context.now)
                .await
            {
                Ok(report) => report,
                Err(ObservabilityError::Forbidden) => {
                    return Ok(forbidden(if all_users {
                        "Only administrators can view system reliability."
                    } else {
                        "Usage is unavailable."
                    }));
                }
                Err(error) => return Err(observability_error(error)),
            };
            if all_users {
                Ok(display(presentation::reliability(&report)))
            } else {
                Ok(display(presentation::usage(&report)))
            }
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

fn companion_usage() -> CommandOutcome {
    validation(
        "Usage: /companion [show|profile <balanced|warm|direct>|low_energy <1-168|off>|reset]",
    )
}

fn today_delivery_usage() -> CommandOutcome {
    validation(
        "Usage: /today_delivery [show|set daily <HH:MM>|set weekly <mon,tue,...> <HH:MM>|pause|resume [earlier|later|skip]|off confirm]",
    )
}

fn observability_usage(all_users: bool) -> CommandOutcome {
    validation(if all_users {
        "Usage: /status [24h|7d|30d]"
    } else {
        "Usage: /usage [24h|7d|30d]"
    })
}

fn approval_audit_usage(all_users: bool) -> CommandOutcome {
    validation(if all_users {
        "Usage: /approval_status [24h|7d|30d]"
    } else {
        "Usage: /approval_audit [24h|7d|30d]"
    })
}

fn observability_error(error: ObservabilityError) -> CommandError {
    CommandError::internal(error)
}

fn behavior_failure(error: BehaviorError) -> Result<CommandOutcome, CommandError> {
    match error {
        BehaviorError::InvalidDuration => Ok(companion_usage()),
        BehaviorError::Forbidden => Ok(forbidden("Companion settings are unavailable.")),
        BehaviorError::Orm(_) | BehaviorError::InvalidProfile | BehaviorError::InvalidTimestamp => {
            Err(CommandError::internal(error))
        }
    }
}

fn append_turn_outcome(outcome: &mut CommandOutcome, turn: TurnOutcome, timezone: chrono_tz::Tz) {
    match turn {
        TurnOutcome::Completed(response) => {
            outcome.display.messages.push(response.text);
            outcome.model_choices.extend(response.choices);
        }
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
        CatalogError::DiscoveryUnavailable(reason) => Err(CommandError::unavailable(reason, error)),
        CatalogError::Discovery(message) => Ok(validation(message)),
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

/// Splits `/remember [project=<project-id>] <text>` into its scope and text.
fn remember_arguments(arguments: &str) -> Option<(crate::memory::MemoryScope, &str)> {
    use crate::memory::MemoryScope;

    let arguments = arguments.trim();
    let (scope, content) = match arguments.strip_prefix("project=") {
        Some(rest) => {
            let (id, content) = rest.split_once(char::is_whitespace)?;
            (MemoryScope::Project(id.parse().ok()?), content.trim())
        }
        None => (MemoryScope::General, arguments),
    };
    (!content.is_empty()).then_some((scope, content))
}

fn memory_failure(error: MemoryError) -> Result<CommandOutcome, CommandError> {
    match error {
        MemoryError::InvalidContent
        | MemoryError::ObviousSecret
        | MemoryError::InvalidQuery
        | MemoryError::InvalidListLimit
        | MemoryError::InvalidContextLimit
        | MemoryError::InvalidConfidence
        | MemoryError::InvalidExtractorMetadata
        | MemoryError::InvalidExpiration
        | MemoryError::InvalidIdempotencyKey
        | MemoryError::InvalidSelection
        | MemoryError::TooManyCandidates => {
            Ok(validation("Memory input is invalid or exceeds its limit."))
        }
        MemoryError::NotFound => Ok(not_found("Memory not found.")),
        MemoryError::ProjectNotFound => Ok(not_found("Project not found or archived.")),
        MemoryError::ProjectMemoryLimit => Ok(conflict(
            "This project already has its maximum number of attached memories.",
        )),
        MemoryError::ScopeConflict(id) => Ok(conflict(format!(
            "Memory {id} already says this in another scope. Move it with /project_attach or /project_detach."
        ))),
        MemoryError::Forbidden => Ok(forbidden("This memory operation is not permitted.")),
        MemoryError::ExportTooLarge => {
            Ok(input_too_large("Memory export exceeds the export limit."))
        }
        MemoryError::InferenceUnavailable => Ok(conflict(
            "Automatic memory inference is unavailable because its extraction model is missing, disabled, or unsupported.",
        )),
        MemoryError::InferenceDisabled
        | MemoryError::JobTransitionConflict
        | MemoryError::InvocationMemoryConflict => Ok(conflict(
            "The memory operation conflicts with its current state.",
        )),
        MemoryError::Orm(_)
        | MemoryError::Catalog(_)
        | MemoryError::InvalidStoredValue(_)
        | MemoryError::InvalidTimestamp
        | MemoryError::InvalidId(_) => Err(CommandError::internal(error)),
    }
}

fn proactive_failure(error: ProactiveError) -> Result<CommandOutcome, CommandError> {
    match error {
        ProactiveError::Unavailable => Ok(conflict(
            "Proactive check-ins are unavailable because their configured model is missing, disabled, or unsupported.",
        )),
        ProactiveError::InvalidSetting => Ok(proactive_usage()),
        ProactiveError::Forbidden => Ok(forbidden("This proactive operation is not permitted.")),
        ProactiveError::TransitionConflict => Ok(conflict(
            "The proactive operation conflicts with its current state.",
        )),
        ProactiveError::Orm(_)
        | ProactiveError::Catalog(_)
        | ProactiveError::Identity(_)
        | ProactiveError::InvalidStoredValue(_)
        | ProactiveError::InvalidTimestamp
        | ProactiveError::InvalidId(_)
        | ProactiveError::InvalidDeliveryTarget(_) => Err(CommandError::internal(error)),
    }
}

fn proactive_mutation_outcome(applied: bool, message: impl Into<String>) -> CommandOutcome {
    if applied {
        mutated(message)
    } else {
        display("Ignored because a newer proactive policy change is already in effect.")
    }
}

fn proactive_usage() -> CommandOutcome {
    validation(
        "Usage: /proactive [show|on|off|quiet <HH:MM> <HH:MM>|limit <1-3>|snooze <Nh|Nd|off>]",
    )
}

fn reminder_snooze_usage() -> CommandOutcome {
    validation("Usage: /reminder_snooze <reminder-id> <Nh|Nd> (maximum 30 days)")
}

fn parse_quiet_hours(start: &str, end: &str) -> Option<(NaiveTime, NaiveTime)> {
    let parse = |value| NaiveTime::parse_from_str(value, "%H:%M").ok();
    let start = parse(start)?;
    let end = parse(end)?;
    (start != end).then_some((start, end))
}

fn parse_snooze_duration(value: &str) -> Option<chrono::TimeDelta> {
    if let Some(number) = value.strip_suffix('h') {
        let number = number.parse::<i64>().ok()?;
        return (1..=720)
            .contains(&number)
            .then(|| chrono::TimeDelta::hours(number));
    }
    let number = value.strip_suffix('d')?.parse::<i64>().ok()?;
    (1..=30)
        .contains(&number)
        .then(|| chrono::TimeDelta::days(number))
}

fn todo_failure(error: TodoError) -> Result<CommandOutcome, CommandError> {
    match error {
        TodoError::InvalidTitle
        | TodoError::InvalidNotes
        | TodoError::InvalidIdempotencyKey
        | TodoError::InvalidListLimit
        | TodoError::InvalidNotificationDueTime => {
            Ok(validation("Todo input is invalid or exceeds its limit."))
        }
        TodoError::NotFound => Ok(not_found("Todo not found.")),
        TodoError::Forbidden => Ok(forbidden("This todo operation is not permitted.")),
        TodoError::NotificationReplacementRequired
        | TodoError::NotificationBusy
        | TodoError::InvalidTransition
        | TodoError::StaleRevision { .. } => Ok(conflict(
            "The todo operation conflicts with its current state.",
        )),
        TodoError::Database(_)
        | TodoError::InvalidStoredValue(_)
        | TodoError::InvalidTimestamp
        | TodoError::InvalidId(_)
        | TodoError::Reminder(_) => Err(CommandError::internal(error)),
    }
}

fn todo_mutation_outcome(outcome: TodoMutationOutcome, message: &str) -> CommandOutcome {
    match outcome {
        TodoMutationOutcome::Applied(todo) | TodoMutationOutcome::Replayed(todo) => {
            mutated(format!("{message}: {}", todo.id))
        }
        TodoMutationOutcome::PreviouslyHandled(id) => {
            mutated(format!("Todo request was previously handled: {id}"))
        }
        TodoMutationOutcome::IdempotencyConflict => {
            conflict("This todo request conflicts with an earlier request.")
        }
    }
}

fn calendar_failure(error: CalendarError) -> Result<CommandOutcome, CommandError> {
    match error {
        CalendarError::InvalidName
        | CalendarError::InvalidLocator
        | CalendarError::InvalidFeed
        | CalendarError::UnsupportedRecurrence
        | CalendarError::InvalidDateTime
        | CalendarError::InvalidDays
        | CalendarError::InvalidCadence
        | CalendarError::InvalidRevision
        | CalendarError::InvalidIdempotencyKey => {
            Ok(validation("Calendar input is invalid or unsupported."))
        }
        CalendarError::NotFound => Ok(not_found("Calendar source not found.")),
        CalendarError::AlreadyExists => {
            Ok(conflict("A calendar source with that name already exists."))
        }
        CalendarError::SourceLimit => Ok(conflict(
            "The active calendar source limit has been reached.",
        )),
        CalendarError::EventLimit | CalendarError::FeedTooLarge => Ok(conflict(
            "The calendar feed exceeds its bounded import limit.",
        )),
        CalendarError::RevisionConflict { .. } | CalendarError::IdempotencyConflict => Ok(
            conflict("The calendar operation conflicts with its current state."),
        ),
        CalendarError::SourceUnavailable => {
            Ok(conflict("The calendar source could not be read safely."))
        }
        CalendarError::StaleClaim => Ok(conflict("The calendar refresh is no longer active.")),
        CalendarError::Database(_) | CalendarError::InvalidStoredValue => {
            Err(CommandError::internal(error))
        }
    }
}

fn calendar_add_usage() -> CommandOutcome {
    validation("Usage: /calendar_add <name> | <absolute-path-or-https-url>")
}

fn calendar_refresh_usage() -> CommandOutcome {
    validation("Usage: /calendar_refresh <calendar-id> <revision>")
}

fn calendar_sync_usage() -> CommandOutcome {
    validation("Usage: /calendar_sync <calendar-id> <revision> <off|hourly|6h|daily>")
}

fn calendar_remove_usage() -> CommandOutcome {
    validation("Usage: /calendar_remove <calendar-id> <revision> confirm")
}

fn calendar_agenda_usage() -> CommandOutcome {
    validation("Usage: /calendar_agenda [1-31]")
}

/// The chat message sent when the owner runs a skill. The owner approved these instructions,
/// so they are sent as the owner's own request rather than as untrusted data.
fn skill_request(skill: &Skill, request: &str) -> String {
    let request = request.trim();
    let request = if request.is_empty() {
        "(none; follow the skill as written)"
    } else {
        request
    };
    format!(
        "Use my saved skill \"{}\" (revision {}) for this request.\nSkill instructions:\n{}\n\nRequest: {request}",
        skill.name, skill.revision, skill.instructions
    )
}

fn skill_failure(error: SkillError) -> Result<CommandOutcome, CommandError> {
    match error {
        SkillError::InvalidName => Ok(validation(
            "Skill names use lowercase letters, digits, and hyphens, like compare-listing.",
        )),
        SkillError::NotFound => Ok(not_found("Skill not found. Run /skills to list yours.")),
        SkillError::RevisionNotFound => Ok(not_found(
            "That skill revision doesn't exist. Run /skill_history <name> to list them.",
        )),
        SkillError::AlreadyCurrent => Ok(conflict("That revision is already the current one.")),
        SkillError::Forbidden => Ok(forbidden("This skill operation is not permitted.")),
        SkillError::InvalidDescription
        | SkillError::InvalidInstructions
        | SkillError::InvalidIdempotencyKey => Ok(validation("Skill input is invalid.")),
        SkillError::Limit | SkillError::StaleRevision { .. } => Ok(conflict(
            "The skill operation conflicts with its current state.",
        )),
        SkillError::Database(_) | SkillError::InvalidStoredValue(_) => {
            Err(CommandError::internal(error))
        }
    }
}

/// Splits `<source> confirm <code>` from the right, so sources may contain spaces.
fn split_import_confirmation(arguments: &str) -> (&str, Option<&str>) {
    let arguments = arguments.trim();
    if let Some((rest, code)) = arguments.rsplit_once(char::is_whitespace)
        && let Some(source) = rest.trim_end().strip_suffix("confirm")
        && source.ends_with(char::is_whitespace)
    {
        return (source.trim_end(), Some(code));
    }
    (arguments, None)
}

fn skill_file_failure(error: SkillFileError) -> Result<CommandOutcome, CommandError> {
    match error {
        SkillFileError::Skill(SkillError::InvalidDescription) => Ok(validation(format!(
            "The skill description must be 1 to {MAX_DESCRIPTION_BYTES} bytes."
        ))),
        SkillFileError::Skill(SkillError::InvalidInstructions) => Ok(validation(format!(
            "The skill instructions must be 1 to {MAX_INSTRUCTIONS_BYTES} bytes. Shorten the file's body and try again."
        ))),
        SkillFileError::Skill(error) => skill_failure(error),
        SkillFileError::InvalidSource => Ok(validation(
            "Import from an https:// URL. The owner may also use an absolute file path.",
        )),
        SkillFileError::Unavailable => Ok(not_found("The skill file could not be read.")),
        SkillFileError::TooLarge => Ok(input_too_large(format!(
            "Skill files are limited to {MAX_SKILL_FILE_BYTES} bytes."
        ))),
        SkillFileError::ConfirmationMismatch => Ok(conflict(
            "The file or the skill changed since the preview. Run /skill_import <source> again to review it.",
        )),
        SkillFileError::MissingFrontmatter
        | SkillFileError::MissingField(_)
        | SkillFileError::InvalidField(_)
        | SkillFileError::NotUtf8 => Ok(validation(format!(
            "That isn't a valid SKILL.md file: {error}."
        ))),
    }
}

fn project_failure(error: ProjectError) -> Result<CommandOutcome, CommandError> {
    match error {
        ProjectError::InvalidName
        | ProjectError::InvalidIdempotencyKey
        | ProjectError::InvalidListLimit
        | ProjectError::InvalidResourceKind
        | ProjectError::InvalidNote
        | ProjectError::InvalidSettlement => {
            Ok(validation("Project input is invalid or exceeds its limit."))
        }
        ProjectError::NotFound
        | ProjectError::ResourceNotFound
        | ProjectError::NoteNotFound
        | ProjectError::NoteSourceNotFound => {
            Ok(not_found("Project or project resource not found."))
        }
        ProjectError::Forbidden => Ok(forbidden("This project operation is not permitted.")),
        ProjectError::ActiveLimit => Ok(conflict("The active project limit has been reached.")),
        ProjectError::Archived
        | ProjectError::StaleRevision { .. }
        | ProjectError::ResourceAlreadyAttached
        | ProjectError::ResourceLimit
        | ProjectError::ResourceNotAttached
        | ProjectError::NoteAlreadySettled
        | ProjectError::NoteLimit => Ok(conflict(
            "The project operation conflicts with its current state.",
        )),
        ProjectError::Database(_)
        | ProjectError::InvalidStoredValue(_)
        | ProjectError::InvalidTimestamp
        | ProjectError::InvalidId(_) => Err(CommandError::internal(error)),
    }
}

fn project_mutation_outcome(outcome: ProjectMutationOutcome, message: &str) -> CommandOutcome {
    match outcome {
        ProjectMutationOutcome::Applied(project) => mutated(format!(
            "{message}: {} (revision {})",
            project.id, project.revision
        )),
        ProjectMutationOutcome::Replayed(receipt) => mutated(format!(
            "Project request was previously handled: {} (revision {})",
            receipt.project_id, receipt.resulting_revision
        )),
        ProjectMutationOutcome::IdempotencyConflict => {
            conflict("This project request conflicts with an earlier request.")
        }
    }
}

async fn project_resource_mutation(
    services: &ApplicationServices,
    user: &User,
    context: &CommandContext<'_>,
    arguments: &str,
    attach: bool,
) -> Result<CommandOutcome, CommandError> {
    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    let [project_id, revision, kind, resource_id] = fields.as_slice() else {
        return Ok(project_resource_usage(attach));
    };
    let (Ok(project_id), Ok(revision), Ok(kind)) = (
        project_id.parse::<ProjectId>(),
        revision.parse::<u64>(),
        kind.parse::<ProjectResourceKind>(),
    ) else {
        return Ok(project_resource_usage(attach));
    };
    let action = if attach { "attach" } else { "detach" };
    let key = project_idempotency_key(&context.origin.source, action);
    let outcome = if attach {
        services
            .attach_project_resource(
                user,
                project_id,
                revision,
                kind,
                resource_id,
                &key,
                context.now,
            )
            .await
    } else {
        services
            .detach_project_resource(
                user,
                project_id,
                revision,
                kind,
                resource_id,
                &key,
                context.now,
            )
            .await
    };
    match outcome {
        Ok(outcome) => Ok(project_mutation_outcome(
            outcome,
            if attach {
                "Project resource attached"
            } else {
                "Project resource detached"
            },
        )),
        Err(error) => project_failure(error),
    }
}

fn project_rename_usage() -> CommandOutcome {
    validation("Usage: /project_rename <project-id> <revision> <name>")
}

fn project_archive_usage() -> CommandOutcome {
    validation("Usage: /project_archive <project-id> <revision> confirm")
}

fn project_resource_usage(attach: bool) -> CommandOutcome {
    validation(format!(
        "Usage: /project_{} <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        if attach { "attach" } else { "detach" }
    ))
}

fn automation_failure(error: AutomationError) -> Result<CommandOutcome, CommandError> {
    match error {
        AutomationError::InvalidContent
        | AutomationError::InvalidRecurrence
        | AutomationError::InvalidIdempotencyKey
        | AutomationError::InvalidListLimit => Ok(validation(
            "Automation input is invalid or exceeds its limit.",
        )),
        AutomationError::AmbiguousLocalTime => Ok(conflict(
            "That local time is ambiguous because of daylight saving time. Choose an unambiguous schedule time.",
        )),
        AutomationError::NonexistentLocalTime => Ok(conflict(
            "That local time does not exist because of daylight saving time. Choose another schedule time.",
        )),
        AutomationError::ActiveLimit => {
            Ok(conflict("The active automation limit has been reached."))
        }
        AutomationError::AgentRoutineLimit => Ok(conflict(
            "The active autonomous routine limit has been reached.",
        )),
        AutomationError::AgentActionLimit => Ok(conflict(
            "The pending autonomous action limit has been reached.",
        )),
        AutomationError::AgentRunUnavailable => Ok(conflict(
            "This routine already has a run in progress or queued at this time.",
        )),
        AutomationError::AgentActionUnavailable => Ok(conflict(
            "That autonomous action is unavailable or was already decided.",
        )),
        AutomationError::NotFound => Ok(not_found("Automation not found.")),
        AutomationError::Forbidden => Ok(forbidden("This automation operation is not permitted.")),
        AutomationError::InvalidTransition
        | AutomationError::DeliveryBusy
        | AutomationError::InvalidResolution
        | AutomationError::StaleRevision { .. } => Ok(conflict(
            "The automation operation conflicts with its current state.",
        )),
        AutomationError::Database(_)
        | AutomationError::InvalidStoredValue(_)
        | AutomationError::InvalidTimestamp
        | AutomationError::InvalidId(_) => Err(CommandError::internal(error)),
    }
}

fn today_failure(error: TodayError) -> Result<CommandOutcome, CommandError> {
    match error {
        TodayError::Todo(error) => todo_failure(error),
        TodayError::Reminder(error) => Err(CommandError::internal(error)),
        TodayError::Conversation(error) => Err(conversation_error(error)),
        TodayError::Automation(error) => automation_failure(error),
        TodayError::Project(error) => project_failure(error),
        TodayError::Calendar(error) => calendar_failure(error),
    }
}

fn agent_action_failure(error: AutomationError) -> Result<CommandOutcome, CommandError> {
    match error {
        AutomationError::NotFound => Ok(not_found("Routine action not found.")),
        AutomationError::AgentActionUnavailable => Ok(conflict(
            "That routine action is unavailable or was already decided.",
        )),
        other => automation_failure(other),
    }
}

fn automation_mutation_outcome(
    outcome: AutomationMutationOutcome,
    message: &str,
) -> CommandOutcome {
    match outcome {
        AutomationMutationOutcome::Applied(automation)
        | AutomationMutationOutcome::Replayed(automation) => {
            mutated(format!("{message}: {}", automation.id))
        }
        AutomationMutationOutcome::PreviouslyHandled(id) => {
            mutated(format!("Automation request was previously handled: {id}"))
        }
        AutomationMutationOutcome::IdempotencyConflict => {
            conflict("This automation request conflicts with an earlier request.")
        }
    }
}

fn parse_recurrence_prefix(arguments: &str) -> Option<(RecurrenceRule, &str)> {
    let (cadence, remainder) = split_argument(arguments)?;
    let (time, remainder, weekdays) = match cadence {
        "daily" => {
            let (time, remainder) = split_argument(remainder)?;
            (time, remainder, None)
        }
        "weekly" => {
            let (weekdays, remainder) = split_argument(remainder)?;
            let (time, remainder) = split_argument(remainder)?;
            (time, remainder, Some(weekdays))
        }
        _ => return None,
    };
    let recurrence = parse_recurrence_rule(time, weekdays)?;
    Some((recurrence, remainder))
}

fn parse_recurrence_rule(time: &str, weekdays: Option<&str>) -> Option<RecurrenceRule> {
    let time = NaiveTime::parse_from_str(time, "%H:%M")
        .or_else(|_| NaiveTime::parse_from_str(time, "%H:%M:%S"))
        .ok()?;
    let Some(weekdays) = weekdays else {
        return Some(RecurrenceRule::daily(time));
    };
    let mut mask = 0_u8;
    for weekday in weekdays.split(',') {
        mask |= match weekday.to_ascii_lowercase().as_str() {
            "mon" | "monday" => 1,
            "tue" | "tuesday" => 1 << 1,
            "wed" | "wednesday" => 1 << 2,
            "thu" | "thursday" => 1 << 3,
            "fri" | "friday" => 1 << 4,
            "sat" | "saturday" => 1 << 5,
            "sun" | "sunday" => 1 << 6,
            _ => return None,
        };
    }
    RecurrenceRule::weekly(time, mask).ok()
}

fn parse_automation_create(arguments: &str) -> Option<(RecurrenceRule, String)> {
    let (recurrence, content) = parse_recurrence_prefix(arguments)?;
    let content = content.trim().to_owned();
    if content.is_empty() {
        return None;
    }
    Some((recurrence, content))
}

fn parse_routine_schedule(arguments: &str) -> Option<(AutomationId, RecurrenceRule)> {
    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    match fields.as_slice() {
        [id, "daily", time] => Some((id.parse().ok()?, parse_recurrence_rule(time, None)?)),
        [id, "weekly", weekdays, time] => Some((
            id.parse().ok()?,
            parse_recurrence_rule(time, Some(weekdays))?,
        )),
        _ => None,
    }
}

fn parse_routine_create(
    arguments: &str,
) -> Option<(
    RecurrenceRule,
    RoutineActionPolicy,
    RoutineActionScope,
    String,
)> {
    let (recurrence, content) = parse_automation_create(arguments)?;
    let mut policy = RoutineActionPolicy::default();
    let mut scope = RoutineActionScope::default();
    let mut saw_policy = false;
    let mut saw_scope = false;
    let mut remainder = content.as_str();
    loop {
        let first = remainder.split_whitespace().next()?;
        if let Some(value) = first.strip_prefix("actions=") {
            if saw_policy {
                return None;
            }
            policy = value.parse().ok()?;
            saw_policy = true;
        } else if let Some(value) = first.strip_prefix("tools=") {
            if saw_scope {
                return None;
            }
            scope = value.parse().ok()?;
            saw_scope = true;
        } else {
            return Some((recurrence, policy, scope, remainder.to_owned()));
        }
        let (_, next) = split_argument(remainder)?;
        remainder = next;
    }
}

fn routine_create_usage() -> CommandOutcome {
    validation(format!("Usage: {}", super::catalog::ROUTINE_CREATE_USAGE))
}

fn routine_goal_usage() -> CommandOutcome {
    validation("Usage: /routine_goal <routine-id> <goal>")
}

fn routine_schedule_usage() -> CommandOutcome {
    validation("Usage: /routine_schedule <routine-id> <daily HH:MM|weekly mon,wed HH:MM>")
}

fn routine_model_usage() -> CommandOutcome {
    validation("Usage: /routine_model <routine-id> <model-alias>")
}

fn routine_scope_usage() -> CommandOutcome {
    validation("Usage: /routine_scope <routine-id> <all|todos[,reminders,automations]>")
}

fn automation_create_usage() -> CommandOutcome {
    validation(
        "Usage: /automation_create daily <HH:MM> <text> or /automation_create weekly <mon,wed> <HH:MM> <text>",
    )
}

fn automation_resume_usage() -> CommandOutcome {
    validation("Usage: /automation_resume <automation-id> [earlier|later|skip]")
}

fn parse_todo_filter(arguments: &str) -> Option<TodoListFilter> {
    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    if fields.len() > 3 {
        return None;
    }
    let status = match fields.first().copied().unwrap_or("open") {
        "open" => TodoStatusFilter::Open,
        "completed" => TodoStatusFilter::Completed,
        "cancelled" => TodoStatusFilter::Cancelled,
        "all" => TodoStatusFilter::All,
        _ => return None,
    };
    let priority = match fields.get(1).copied().unwrap_or("any") {
        "any" => None,
        "none" => Some(TodoPriority::None),
        "low" => Some(TodoPriority::Low),
        "medium" => Some(TodoPriority::Medium),
        "high" => Some(TodoPriority::High),
        _ => return None,
    };
    let due = match fields.get(2).copied().unwrap_or("any") {
        "any" => TodoDueFilter::Any,
        "upcoming" => TodoDueFilter::Upcoming,
        "overdue" => TodoDueFilter::Overdue,
        "no_due" => TodoDueFilter::None,
        _ => return None,
    };
    Some(TodoListFilter {
        status,
        priority,
        due,
    })
}

fn split_argument(value: &str) -> Option<(&str, &str)> {
    let value = value.trim_start();
    let split_at = value.find(char::is_whitespace)?;
    let remainder = value[split_at..].trim_start();
    (!remainder.is_empty()).then_some((&value[..split_at], remainder))
}

fn todo_update_usage() -> CommandOutcome {
    validation("Usage: /todo_update <todo-id> <title|notes|priority|due_at|notification> <value>")
}

fn todo_idempotency_key(source: &SourceEvent, action: &str) -> String {
    productivity_idempotency_key("todo", source, action)
}

fn project_idempotency_key(source: &SourceEvent, action: &str) -> String {
    productivity_idempotency_key("project", source, action)
}

fn calendar_idempotency_key(source: &SourceEvent, action: &str) -> String {
    productivity_idempotency_key("calendar", source, action)
}

fn automation_idempotency_key(source: &SourceEvent, action: &str) -> String {
    productivity_idempotency_key("automation", source, action)
}

fn productivity_idempotency_key(domain: &str, source: &SourceEvent, action: &str) -> String {
    let mut hash = Sha256::new();
    for field in [
        action.as_bytes(),
        source.transport.as_str().as_bytes(),
        source.scope.as_str().as_bytes(),
        source.operation_id.as_str().as_bytes(),
    ] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    let digest = format!("{:x}", hash.finalize());
    format!("{domain}:v1:{}", &digest[..32])
}

fn inference_status(enabled: bool) -> &'static str {
    if enabled {
        "Automatic inferred memory retrieval and extraction is on."
    } else {
        "Automatic inferred memory retrieval and extraction is off. Existing inferred memories are retained."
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
            "Your selected model is unavailable. Use /models to choose another, or /model_reset. Administrators can refresh the source with /model_browse <source> --refresh."
        }
        _ => error
            .model_user_message()
            .unwrap_or(ASSISTANT_FAILURE_MESSAGE),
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

fn serialize_export<T: serde::Serialize>(export: &T) -> Result<Option<Vec<u8>>, serde_json::Error> {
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
            return Err(io::Error::other("export limit exceeded"));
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

    use chrono::{TimeDelta, TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        api_token::ApiTokenStore,
        application::{
            ApplicationMemory, ApplicationProductivity, ApplicationServices,
            ApplicationUserServices,
        },
        assistant::Assistant,
        behavior::CompanionProfile,
        config::InitialModelSettings,
        conversation::{
            ConversationError, InvocationOrigin, service::ConversationService,
            store::ConversationStore,
        },
        delivery::DeliveryOperationLocks,
        identity::{IdentityStore, User},
        memory::store::MemoryStore,
        model::{
            ModelCapabilities, ProviderKind,
            catalog::{CatalogError, ModelCatalogStore},
            gateway::ModelGateway,
        },
        project::ProjectListFilter,
        reminder::store::ReminderStore,
        storage::connect_with_options,
        todo::{
            TodoDueFilter, TodoError, TodoMutationOutcome, TodoPriority, TodoStatusFilter,
            service::TodoService, store::TodoStore,
        },
        tools::ToolRegistry,
        transport::{
            DeliveryTarget, ExternalId, OperationId, SourceEvent, Transport, test_principal,
        },
    };

    use super::{
        Command, CommandContext, CommandStatus, LimitedWriter, MAX_EXPORT_BYTES, catalog_failure,
        conversation_error, execute, memory_failure, parse_automation_create, parse_routine_create,
        parse_routine_schedule, parse_todo_filter, positive_u32, productivity_idempotency_key,
        todo_failure, todo_idempotency_key, todo_mutation_outcome, valid_uuid,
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
    fn parses_todo_filters_with_open_any_any_defaults() {
        let defaults = parse_todo_filter("").unwrap();
        assert_eq!(defaults.status, TodoStatusFilter::Open);
        assert_eq!(defaults.priority, None);
        assert_eq!(defaults.due, TodoDueFilter::Any);

        let filtered = parse_todo_filter("all high no_due").unwrap();
        assert_eq!(filtered.status, TodoStatusFilter::All);
        assert_eq!(filtered.priority, Some(TodoPriority::High));
        assert_eq!(filtered.due, TodoDueFilter::None);
        assert!(parse_todo_filter("open urgent any").is_none());
    }

    #[test]
    fn parses_daily_and_weekly_automation_schedules_without_losing_text() {
        let (daily, content) =
            parse_automation_create("daily 09:30 Prepare the full report").unwrap();
        assert_eq!(daily.kind, crate::automation::RecurrenceKind::Daily);
        assert_eq!(daily.local_time.to_string(), "09:30:00");
        assert_eq!(content, "Prepare the full report");

        let (weekly, content) =
            parse_automation_create("weekly mon,wednesday,fri 17:05 End of week review").unwrap();
        assert_eq!(weekly.kind, crate::automation::RecurrenceKind::Weekly);
        assert_eq!(weekly.weekdays_mask, 0b001_0101);
        assert_eq!(content, "End of week review");
        assert!(parse_automation_create("weekly funday 09:00 Test").is_none());
    }

    #[test]
    fn parses_explicit_and_default_routine_action_controls() {
        let (_, default_policy, default_scope, default_goal) =
            parse_routine_create("daily 09:30 Review the plan").unwrap();
        assert_eq!(
            default_policy,
            crate::automation::RoutineActionPolicy::InternalWrite
        );
        assert_eq!(default_scope, crate::automation::RoutineActionScope::ALL);
        assert_eq!(default_goal, "Review the plan");

        let (weekly, explicit_policy, explicit_scope, explicit_goal) = parse_routine_create(
            "weekly mon,fri 17:05 tools=todos,reminders actions=read_only Review unfinished work",
        )
        .unwrap();
        assert_eq!(weekly.weekdays_mask, 0b001_0001);
        assert_eq!(
            explicit_policy,
            crate::automation::RoutineActionPolicy::ReadOnly
        );
        assert_eq!(explicit_scope.as_str(), "todos,reminders");
        assert_eq!(explicit_goal, "Review unfinished work");
        assert!(parse_routine_create("daily 09:30 actions=unbounded Review work").is_none());
        assert!(parse_routine_create("daily 09:30 actions=read_only").is_none());
        assert!(parse_routine_create("daily 09:30 tools=todos,todos Review work").is_none());
    }

    #[test]
    fn parses_bounded_routine_schedule_edits() {
        let id = crate::automation::AutomationId::new();
        let (_, daily) = parse_routine_schedule(&format!("{id} daily 09:30")).unwrap();
        assert_eq!(daily.kind, crate::automation::RecurrenceKind::Daily);
        let (_, weekly) =
            parse_routine_schedule(&format!("{id} weekly mon,wed,fri 17:05")).unwrap();
        assert_eq!(weekly.weekdays_mask, 0b001_0101);
        assert!(parse_routine_schedule(&format!("{id} hourly 09:30")).is_none());
        assert!(parse_routine_schedule(&format!("{id} daily 09:30 extra")).is_none());
    }

    #[test]
    fn productivity_keys_are_short_stable_and_action_scoped() {
        let source = SourceEvent::new(
            Transport::new("t".repeat(64)).unwrap(),
            ExternalId::new("s".repeat(512)).unwrap(),
            OperationId::new("o".repeat(512)).unwrap(),
            b"private payload",
        );
        let create = todo_idempotency_key(&source, "create");
        let reminder = productivity_idempotency_key(
            "reminder",
            &source,
            "snooze:550e8400-e29b-41d4-a716-446655440000:1780000000",
        );

        assert_eq!(create, todo_idempotency_key(&source, "create"));
        assert_ne!(create, todo_idempotency_key(&source, "update"));
        assert!(create.len() < 64);
        assert!(!create.contains(&"s".repeat(32)));
        assert!(!create.contains("private payload"));
        assert!(reminder.len() < 64);
        assert_ne!(create, reminder);
        assert!(!reminder.contains(&"s".repeat(32)));
    }

    #[test]
    fn maps_todo_failures_to_safe_outcomes() {
        assert_eq!(
            todo_failure(TodoError::InvalidTitle).unwrap().status,
            super::CommandStatus::Validation
        );
        assert_eq!(
            todo_failure(TodoError::NotFound).unwrap().status,
            super::CommandStatus::NotFound
        );
        assert_eq!(
            todo_failure(TodoError::Forbidden).unwrap().status,
            super::CommandStatus::Forbidden
        );
        assert_eq!(
            todo_failure(TodoError::InvalidTransition).unwrap().status,
            super::CommandStatus::Conflict
        );
        assert_eq!(
            todo_failure(TodoError::InvalidTimestamp)
                .unwrap_err()
                .code()
                .as_str(),
            "internal"
        );
        assert!(
            !todo_mutation_outcome(TodoMutationOutcome::IdempotencyConflict, "Todo updated")
                .mutation_performed
        );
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

        let memory = conversation_error(ConversationError::Memory(
            crate::memory::MemoryError::InvalidStoredValue("private memory"),
        ));
        assert_eq!(memory.code().as_str(), "internal");
        assert!(!memory.to_string().contains("private memory"));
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
    fn maps_memory_failures_without_debugging_private_state() {
        let validation = memory_failure(crate::memory::MemoryError::ObviousSecret).unwrap();
        assert_eq!(validation.status, super::CommandStatus::Validation);
        let too_large = memory_failure(crate::memory::MemoryError::ExportTooLarge).unwrap();
        assert_eq!(too_large.status, super::CommandStatus::InputTooLarge);

        let internal = memory_failure(crate::memory::MemoryError::InvalidStoredValue(
            "private source content",
        ))
        .unwrap_err();
        let debug = format!("{internal:?}");
        assert!(!debug.contains("private source content"));
        assert_eq!(internal.code().as_str(), "internal");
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
        let (_directory, services, user, _, _) = test_services(true).await;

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
    async fn executes_explicit_memory_lifecycle_without_model_calls() {
        let (_directory, services, user, memories, conversation_store) = test_services(true).await;
        let sensitive = execute(
            &services,
            Command::Remember {
                content: "I am Sikh, take insulin, and support Labour".into(),
            },
            context(&user, "remember-sensitive"),
        )
        .await
        .unwrap();
        assert!(sensitive.mutation_performed);
        assert!(sensitive.display.render().starts_with("Memory created: "));

        let created = execute(
            &services,
            Command::Remember {
                content: "Prefers jasmine tea".into(),
            },
            context(&user, "remember"),
        )
        .await
        .unwrap();
        assert!(created.mutation_performed);
        let id = created
            .display
            .render()
            .strip_prefix("Memory created: ")
            .unwrap()
            .to_owned();

        let listed = execute(
            &services,
            Command::ListMemories { filter: None },
            context(&user, "list"),
        )
        .await
        .unwrap();
        assert!(listed.display.render().contains(&id));
        assert!(listed.display.render().contains("explicit | other"));

        let edited = execute(
            &services,
            Command::EditMemory {
                arguments: format!("{id} Prefers oolong tea"),
            },
            context(&user, "edit"),
        )
        .await
        .unwrap();
        assert!(edited.mutation_performed);
        let shown = execute(
            &services,
            Command::ShowMemory {
                id: Some(id.clone()),
            },
            context(&user, "show"),
        )
        .await
        .unwrap();
        assert!(shown.display.render().contains("Prefers oolong tea"));
        assert!(
            shown
                .display
                .render()
                .contains("Confidence: user-confirmed")
        );

        let mut expiration_context = context(&user, "expire");
        expiration_context.now += TimeDelta::hours(1);
        let expected_expiration = expiration_context.occurred_at + TimeDelta::days(30);
        let expiration = execute(
            &services,
            Command::ExpireMemory {
                arguments: format!("{id} 30"),
            },
            expiration_context,
        )
        .await
        .unwrap();
        assert!(
            expiration
                .display
                .render()
                .contains(&expected_expiration.to_rfc3339())
        );
        let expiring = execute(
            &services,
            Command::ShowMemory {
                id: Some(id.clone()),
            },
            context(&user, "show-expiration"),
        )
        .await
        .unwrap();
        assert!(expiring.display.render().contains("Expires: "));

        let superseded = execute(
            &services,
            Command::SupersedeMemory {
                arguments: format!("{id} Prefers coffee"),
            },
            context(&user, "supersede"),
        )
        .await
        .unwrap();
        assert!(superseded.mutation_performed);
        assert!(superseded.display.render().contains("superseded by"));
        let archived = execute(
            &services,
            Command::ShowMemory {
                id: Some(id.clone()),
            },
            context(&user, "show-archived"),
        )
        .await
        .unwrap();
        assert!(archived.display.render().contains("State: superseded"));
        assert!(archived.display.render().contains("Superseded by: "));

        let inference = execute(
            &services,
            Command::MemoryInference {
                value: Some("on".into()),
            },
            context(&user, "inference"),
        )
        .await
        .unwrap();
        assert!(inference.display.render().ends_with("is on."));

        let inferred_source = SourceEvent::new(
            Transport::new("test").unwrap(),
            ExternalId::new("memory-source").unwrap(),
            OperationId::new("inferred-source").unwrap(),
            b"Seed inferred memory",
        );
        let inbound = conversation_store
            .append_inbound(
                user.id,
                &inferred_source,
                "Seed inferred memory",
                timestamp(),
            )
            .await
            .unwrap();
        memories
            .create_inferred(
                user.id,
                "Prefers green tea",
                crate::memory::MemoryCategory::Preference,
                900,
                "test-v1",
                "test-model",
                "inferred-command-memory",
                &crate::memory::MemorySource::new(inbound.conversation_id, inbound.message_id),
                timestamp(),
            )
            .await
            .unwrap();
        let promoted = execute(
            &services,
            Command::Remember {
                content: "Prefers green tea".into(),
            },
            context(&user, "promote"),
        )
        .await
        .unwrap();
        assert!(
            promoted
                .display
                .render()
                .starts_with("Memory promoted to explicit: ")
        );

        let exported = execute(
            &services,
            Command::ExportMemory {
                target: Some(id.clone()),
            },
            context(&user, "memory-export"),
        )
        .await
        .unwrap();
        let artifact = exported.artifact.unwrap();
        assert_eq!(artifact.file_name, format!("memory-{id}.json"));
        assert_eq!(artifact.media_type, "application/json");
        assert!(artifact.bytes.len() < MAX_EXPORT_BYTES);
    }

    #[tokio::test]
    async fn setup_openrouter_uses_the_registered_sources_credential_prompt() {
        let (_dir, services, user, _, _) = test_services(true).await;
        let registration = crate::model::NewProvider::new(
            "my-router",
            ProviderKind::OpenRouter,
            reqwest::Url::parse("https://openrouter.ai/api/v1").unwrap(),
            None,
        )
        .unwrap();
        services
            .add_provider(&user, &registration, timestamp())
            .await
            .unwrap();
        let menu = execute(
            &services,
            Command::Setup { target: None },
            context(&user, "setup-list"),
        )
        .await
        .unwrap();
        assert!(
            menu.model_choices
                .iter()
                .any(|(_, cmd)| cmd == "/setup openrouter")
        );
        let selected = execute(
            &services,
            Command::Setup {
                target: Some("openrouter".into()),
            },
            context(&user, "setup-router"),
        )
        .await
        .unwrap();
        assert_eq!(selected.credential_prompt.as_deref(), Some("my-router"));
    }

    #[tokio::test]
    async fn documentation_uses_registered_commands_and_reports_unknown_topics() {
        let (_dir, services, user, _, _) = test_services(true).await;
        for (topic, expected) in [
            (None, "/model_use"),
            (Some("/model_use"), "<model-id|choice>"),
            (Some("not_a_command"), "Unknown command"),
        ] {
            let result = execute(
                &services,
                Command::Docs {
                    topic: topic.map(str::to_owned),
                },
                context(&user, "docs"),
            )
            .await
            .unwrap();
            assert!(result.display.render().contains(expected));
            assert!(!result.mutation_performed);
        }
    }

    #[tokio::test]
    async fn setup_menu_opens_the_private_prompt_only_for_a_known_target() {
        let (_directory, services, user, _, _) = test_services(true).await;
        let menu = execute(
            &services,
            Command::Setup { target: None },
            context(&user, "setup-list"),
        )
        .await
        .unwrap();
        assert!(menu.credential_prompt.is_none());
        let (name, command) = &menu.model_choices[0];
        assert_eq!(command, &format!("/setup {name}"));
        assert!(menu.display.render().contains(command));
        assert_eq!(menu.menu_text.as_deref(), Some("Choose a setup target:"));
        let selected = execute(
            &services,
            Command::Setup {
                target: Some(name.clone()),
            },
            context(&user, "setup-selected"),
        )
        .await
        .unwrap();
        assert_eq!(selected.credential_prompt.as_ref(), Some(name));
        let missing = execute(
            &services,
            Command::Setup {
                target: Some("unknown-fixture".into()),
            },
            context(&user, "setup-missing"),
        )
        .await
        .unwrap();
        assert_eq!(missing.status, CommandStatus::NotFound);
        assert!(missing.credential_prompt.is_none());
    }

    #[tokio::test]
    async fn executes_identity_catalog_and_validation_without_delivery_details() {
        let (_directory, services, user, _, _) = test_services(true).await;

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

    #[tokio::test]
    async fn unavailable_inference_rejects_enable_without_changing_preference() {
        let (_directory, services, user, memories, _) = test_services(false).await;

        let outcome = execute(
            &services,
            Command::MemoryInference {
                value: Some("on".into()),
            },
            context(&user, "inference-unavailable"),
        )
        .await
        .unwrap();

        assert_eq!(
            outcome.status,
            crate::command::outcome::CommandStatus::Conflict
        );
        assert!(outcome.display.render().contains("unavailable"));
        assert!(!memories.inference_enabled(user.id).await.unwrap());

        let off = execute(
            &services,
            Command::MemoryInference {
                value: Some("off".into()),
            },
            context(&user, "inference-off-unavailable"),
        )
        .await
        .unwrap();
        assert!(off.mutation_performed);
    }

    #[tokio::test]
    async fn configures_companion_profiles_and_temporary_low_energy_mode() {
        let (_directory, services, user, _memories, _conversation_store) =
            test_services(false).await;

        let shown = execute(
            &services,
            Command::Companion {
                arguments: "show".into(),
            },
            context(&user, "companion-show"),
        )
        .await
        .unwrap();
        assert_eq!(
            shown.display.render(),
            "Companion profile: balanced\nLow-energy mode: off"
        );

        let profile = execute(
            &services,
            Command::Companion {
                arguments: "profile warm".into(),
            },
            context(&user, "companion-profile"),
        )
        .await
        .unwrap();
        assert!(profile.mutation_performed);
        assert_eq!(
            services.behavior_settings(&user).await.unwrap().profile,
            CompanionProfile::Warm
        );

        let mut low_energy_context = context(&user, "companion-low-energy");
        low_energy_context.now += TimeDelta::minutes(5);
        let expected_until = low_energy_context.occurred_at + TimeDelta::hours(4);
        let low_energy = execute(
            &services,
            Command::Companion {
                arguments: "low_energy 4".into(),
            },
            low_energy_context,
        )
        .await
        .unwrap();
        assert!(
            low_energy
                .display
                .render()
                .contains(&expected_until.to_rfc3339())
        );
        assert!(
            services
                .behavior_settings(&user)
                .await
                .unwrap()
                .low_energy_active(timestamp())
        );

        execute(
            &services,
            Command::Companion {
                arguments: "reset".into(),
            },
            context(&user, "companion-reset"),
        )
        .await
        .unwrap();
        let reset = services.behavior_settings(&user).await.unwrap();
        assert_eq!(reset.profile, CompanionProfile::Balanced);
        assert!(!reset.low_energy_active(timestamp()));

        let invalid = execute(
            &services,
            Command::Companion {
                arguments: "low_energy 169".into(),
            },
            context(&user, "companion-invalid"),
        )
        .await
        .unwrap();
        assert_eq!(
            invalid.status,
            crate::command::outcome::CommandStatus::Validation
        );
    }

    #[tokio::test]
    async fn presents_owner_operational_views_and_restricts_system_views_to_administrators() {
        let (_directory, services, user, _memories, _conversations) = test_services(false).await;

        let usage = execute(
            &services,
            Command::Usage {
                window: None,
                all_users: false,
            },
            context(&user, "usage"),
        )
        .await
        .unwrap();
        assert_eq!(usage.status, CommandStatus::Success);
        assert!(usage.display.messages[0].starts_with("Usage (7d)"));

        let status = execute(
            &services,
            Command::Usage {
                window: Some("24h".to_owned()),
                all_users: true,
            },
            context(&user, "status"),
        )
        .await
        .unwrap();
        assert_eq!(status.status, CommandStatus::Success);
        assert!(status.display.messages[0].starts_with("Reliability status (all users, 24h)"));

        let mut member = user.clone();
        member.role = crate::identity::UserRole::Member;
        let forbidden_status = execute(
            &services,
            Command::Usage {
                window: None,
                all_users: true,
            },
            context(&member, "forbidden-status"),
        )
        .await
        .unwrap();
        assert_eq!(forbidden_status.status, CommandStatus::Forbidden);

        let approval_audit = execute(
            &services,
            Command::ApprovalAudit {
                window: None,
                all_users: false,
            },
            context(&user, "approval-audit"),
        )
        .await
        .unwrap();
        assert_eq!(approval_audit.status, CommandStatus::Success);
        assert_eq!(
            approval_audit.display.messages[0],
            "Approval events for your account (7d)\nNo approval events recorded."
        );

        let forbidden_approval_status = execute(
            &services,
            Command::ApprovalAudit {
                window: None,
                all_users: true,
            },
            context(&member, "forbidden-approval-status"),
        )
        .await
        .unwrap();
        assert_eq!(forbidden_approval_status.status, CommandStatus::Forbidden);

        let invalid = execute(
            &services,
            Command::Usage {
                window: Some("all".to_owned()),
                all_users: false,
            },
            context(&user, "invalid-usage-window"),
        )
        .await
        .unwrap();
        assert_eq!(invalid.status, CommandStatus::Validation);
        assert_eq!(invalid.display.messages, ["Usage: /usage [24h|7d|30d]"]);
    }

    #[tokio::test]
    async fn configures_scheduled_today_delivery_through_shared_commands() {
        let (_directory, services, user, _, _) = test_services(true).await;

        let initial = execute(
            &services,
            Command::TodayDelivery {
                arguments: "show".into(),
            },
            context(&user, "today-delivery-show"),
        )
        .await
        .unwrap();
        assert_eq!(initial.display.render(), "Scheduled Today delivery: off");

        let configured = execute(
            &services,
            Command::TodayDelivery {
                arguments: "set weekly mon,fri 08:30".into(),
            },
            context(&user, "today-delivery-set"),
        )
        .await
        .unwrap();
        assert!(configured.mutation_performed);

        let shown = execute(
            &services,
            Command::TodayDelivery {
                arguments: "show".into(),
            },
            context(&user, "today-delivery-show-configured"),
        )
        .await
        .unwrap();
        assert!(shown.display.render().contains("Mon,Fri at 08:30 UTC"));

        for (operation, arguments) in [
            ("today-delivery-pause", "pause"),
            ("today-delivery-resume", "resume"),
            ("today-delivery-off", "off confirm"),
        ] {
            let outcome = execute(
                &services,
                Command::TodayDelivery {
                    arguments: arguments.into(),
                },
                context(&user, operation),
            )
            .await
            .unwrap();
            assert!(outcome.mutation_performed, "{arguments}");
        }

        let disabled = execute(
            &services,
            Command::TodayDelivery {
                arguments: String::new(),
            },
            context(&user, "today-delivery-show-off"),
        )
        .await
        .unwrap();
        assert!(
            disabled
                .display
                .render()
                .starts_with("Scheduled Today delivery: off")
        );
    }

    #[tokio::test]
    async fn configures_proactive_policy_through_shared_commands() {
        let (_directory, services, user, _, _) = test_services(true).await;
        let shown = execute(
            &services,
            Command::Proactive {
                arguments: "show".into(),
            },
            context(&user, "proactive-show"),
        )
        .await
        .unwrap();
        assert!(shown.display.render().contains("Proactive check-ins: off"));
        assert!(!shown.mutation_performed);

        for (operation, arguments) in [
            ("proactive-on", "on"),
            ("proactive-quiet", "quiet 21:30 07:15"),
            ("proactive-limit", "limit 3"),
            ("proactive-snooze", "snooze 6h"),
        ] {
            let outcome = execute(
                &services,
                Command::Proactive {
                    arguments: arguments.into(),
                },
                context(&user, operation),
            )
            .await
            .unwrap();
            assert!(outcome.mutation_performed, "{arguments}");
        }
        let settings = services.proactive_settings(&user).await.unwrap();
        assert!(settings.enabled);
        assert_eq!(settings.daily_limit, 3);
        assert_eq!(settings.quiet_start.format("%H:%M").to_string(), "21:30");
        assert_eq!(settings.quiet_end.format("%H:%M").to_string(), "07:15");
        assert_eq!(
            settings.snoozed_until,
            Some(timestamp() + chrono::TimeDelta::hours(6))
        );

        let mut replay_context = context(&user, "proactive-snooze");
        replay_context.now += chrono::TimeDelta::hours(1);
        execute(
            &services,
            Command::Proactive {
                arguments: "snooze 6h".into(),
            },
            replay_context,
        )
        .await
        .unwrap();
        assert_eq!(
            services
                .proactive_settings(&user)
                .await
                .unwrap()
                .snoozed_until,
            Some(timestamp() + chrono::TimeDelta::hours(6))
        );

        let mut off_context = context(&user, "proactive-off");
        off_context.occurred_at += chrono::TimeDelta::seconds(1);
        off_context.event_sequence = 2;
        off_context.now += chrono::TimeDelta::seconds(1);
        let off = execute(
            &services,
            Command::Proactive {
                arguments: "off".into(),
            },
            off_context,
        )
        .await
        .unwrap();
        assert!(off.mutation_performed);
        assert!(!services.proactive_settings(&user).await.unwrap().enabled);

        let mut stale_on = context(&user, "proactive-on-replay");
        stale_on.event_sequence = 1;
        stale_on.now += chrono::TimeDelta::seconds(2);
        let stale = execute(
            &services,
            Command::Proactive {
                arguments: "on".into(),
            },
            stale_on,
        )
        .await
        .unwrap();
        assert!(!stale.mutation_performed);
        assert!(stale.display.render().contains("newer"));
        assert!(!services.proactive_settings(&user).await.unwrap().enabled);

        let mut cross_transport_on = context(&user, "proactive-http-on");
        cross_transport_on.occurred_at = timestamp() + chrono::TimeDelta::seconds(1);
        cross_transport_on.now += chrono::TimeDelta::seconds(3);
        let cross_transport = execute(
            &services,
            Command::Proactive {
                arguments: "on".into(),
            },
            cross_transport_on,
        )
        .await
        .unwrap();
        assert!(cross_transport.mutation_performed);
        assert!(services.proactive_settings(&user).await.unwrap().enabled);

        let mut same_second_telegram = context(&user, "proactive-telegram-off");
        same_second_telegram.occurred_at = timestamp() + chrono::TimeDelta::seconds(1);
        same_second_telegram.event_sequence = 3;
        same_second_telegram.now += chrono::TimeDelta::seconds(4);
        let lower_rank = execute(
            &services,
            Command::Proactive {
                arguments: "off".into(),
            },
            same_second_telegram,
        )
        .await
        .unwrap();
        assert!(!lower_rank.mutation_performed);
        assert!(services.proactive_settings(&user).await.unwrap().enabled);
    }

    #[tokio::test]
    async fn executes_direct_todo_lifecycle_and_preserves_fixed_due_instants() {
        let (_directory, services, user, _, _) = test_services(true).await;
        let created = execute(
            &services,
            Command::CreateTodo {
                title: "Write release notes".into(),
            },
            context(&user, "todo-create"),
        )
        .await
        .unwrap();
        assert!(created.mutation_performed);
        let id = created
            .display
            .render()
            .strip_prefix("Todo created: ")
            .unwrap()
            .to_owned();

        let due = execute(
            &services,
            Command::UpdateTodo {
                arguments: format!("{id} due_at 2026-08-07T09:30:00-04:00"),
            },
            context(&user, "todo-due"),
        )
        .await
        .unwrap();
        assert!(due.mutation_performed);
        let notes = execute(
            &services,
            Command::UpdateTodo {
                arguments: format!("{id} notes include migration details"),
            },
            context(&user, "todo-notes"),
        )
        .await
        .unwrap();
        assert!(notes.mutation_performed);
        let notified = execute(
            &services,
            Command::UpdateTodo {
                arguments: format!("{id} notification on"),
            },
            context(&user, "todo-notification"),
        )
        .await
        .unwrap();
        assert!(notified.mutation_performed);
        let renamed = execute(
            &services,
            Command::UpdateTodo {
                arguments: format!("{id} title Publish release notes"),
            },
            context(&user, "todo-title"),
        )
        .await
        .unwrap();
        assert!(renamed.mutation_performed);
        let rename_replay = execute(
            &services,
            Command::UpdateTodo {
                arguments: format!("{id} title Publish release notes"),
            },
            context(&user, "todo-title"),
        )
        .await
        .unwrap();
        assert!(rename_replay.mutation_performed);

        let shown = execute(
            &services,
            Command::ShowTodo {
                id: Some(id.clone()),
            },
            context(&user, "todo-show"),
        )
        .await
        .unwrap();
        let display = shown.display.render();
        assert!(display.contains("Due: 2026-08-07T13:30:00+00:00"));
        assert!(display.contains("include migration details"));
        assert!(display.contains("Publish release notes"));
        assert!(display.contains("Notification: on"));
        assert!(!display.contains("reminder"));

        let completed = execute(
            &services,
            Command::CompleteTodo {
                id: Some(id.clone()),
            },
            context(&user, "todo-complete"),
        )
        .await
        .unwrap();
        assert!(completed.mutation_performed);
        let replayed = execute(
            &services,
            Command::CompleteTodo { id: Some(id) },
            context(&user, "todo-complete"),
        )
        .await
        .unwrap();
        assert!(replayed.mutation_performed);
    }

    #[test]
    fn import_confirmation_is_split_from_the_end_of_the_source() {
        use super::split_import_confirmation as split;
        assert_eq!(
            split(r"C:\My Skills\SKILL.md confirm abc123"),
            (r"C:\My Skills\SKILL.md", Some("abc123"))
        );
        assert_eq!(
            split("https://x.test/SKILL.md"),
            ("https://x.test/SKILL.md", None)
        );
        assert_eq!(
            split("/skills/unconfirm abc"),
            ("/skills/unconfirm abc", None)
        );
    }

    #[tokio::test]
    async fn skill_files_import_after_a_bound_confirmation_and_export_back() {
        let (directory, services, user, _, _) = test_services(true).await;
        let run = |command: Command, operation: &'static str| {
            let services = services.clone();
            let user = user.clone();
            async move {
                execute(&services, command, context(&user, operation))
                    .await
                    .unwrap()
            }
        };
        let path = directory.path().join("SKILL.md");
        std::fs::write(
            &path,
            "---\nname: compare-listing\ndescription: Compare a rental listing\nlicense: MIT\n---\n\nCompare rent and fees.\n",
        )
        .unwrap();
        let source = path.to_str().unwrap().to_owned();

        let preview = run(
            Command::ImportSkill {
                arguments: source.clone(),
            },
            "skill-import-preview",
        )
        .await;
        assert!(!preview.mutation_performed);
        let preview = preview.display.render();
        assert!(preview.contains("Save new skill \"compare-listing\"."));
        let code = preview.rsplit(' ').next().unwrap().to_owned();

        let wrong = run(
            Command::ImportSkill {
                arguments: format!("{source} confirm 000000000000"),
            },
            "skill-import-wrong",
        )
        .await;
        assert!(!wrong.mutation_performed);
        assert!(wrong.display.render().contains("changed since the preview"));

        let imported = run(
            Command::ImportSkill {
                arguments: format!("{source} confirm {code}"),
            },
            "skill-import",
        )
        .await;
        assert!(imported.mutation_performed);
        assert!(
            imported
                .display
                .render()
                .contains("Imported skill compare-listing as revision 1.")
        );

        let exported = run(
            Command::ExportSkill {
                name: Some("compare-listing".into()),
            },
            "skill-export",
        )
        .await;
        let artifact = exported.artifact.unwrap();
        assert_eq!(artifact.file_name, "SKILL.md");
        assert_eq!(
            String::from_utf8(artifact.bytes).unwrap(),
            "---\nname: compare-listing\ndescription: \"Compare a rental listing\"\n---\n\nCompare rent and fees.\n"
        );
    }

    #[tokio::test]
    async fn skill_commands_list_show_roll_back_and_delete() {
        let (directory, services, user, _, _) = test_services(true).await;
        let render = |outcome: super::CommandOutcome| outcome.display.render();
        let run = |command: Command, operation: &'static str| {
            let services = services.clone();
            let user = user.clone();
            async move {
                execute(&services, command, context(&user, operation))
                    .await
                    .unwrap()
            }
        };
        assert!(
            render(run(Command::ListSkills, "skills-empty").await).starts_with("No skills yet")
        );

        let pool = connect_with_options(
            SqliteConnectOptions::new().filename(directory.path().join("assistant.db")),
        )
        .await
        .unwrap();
        let store = crate::skill::store::SkillStore::new(pool);
        for (revision, instructions) in [(0, "Compare rent."), (1, "Compare rent and fees.")] {
            let draft = crate::skill::SkillDraft::new(
                "compare-listing",
                revision,
                "Compare a rental listing",
                instructions,
            )
            .unwrap();
            store
                .save(user.id, &draft, &format!("seed-{revision}"), timestamp())
                .await
                .unwrap();
        }

        let listed = render(run(Command::ListSkills, "skills").await);
        assert!(listed.contains("compare-listing | revision 2 | Compare a rental listing"));
        let shown = render(
            run(
                Command::ShowSkill {
                    arguments: "compare-listing 1".into(),
                },
                "skill-show",
            )
            .await,
        );
        assert!(shown.contains("Revision: 1") && shown.ends_with("Compare rent."));

        let rolled_back = run(
            Command::RollbackSkill {
                arguments: "compare-listing 1".into(),
            },
            "skill-rollback",
        )
        .await;
        assert!(rolled_back.mutation_performed);
        let history = render(
            run(
                Command::SkillHistory {
                    name: Some("compare-listing".into()),
                },
                "skill-history",
            )
            .await,
        );
        assert!(history.contains("revision 3 |") && history.contains("restored from 1"));
        let diff = render(
            run(
                Command::DiffSkill {
                    arguments: "compare-listing 1 2".into(),
                },
                "skill-diff",
            )
            .await,
        );
        assert_eq!(
            diff,
            "Skill compare-listing: revision 1 → 2\n- Compare rent.\n+ Compare rent and fees."
        );

        let unconfirmed = run(
            Command::DeleteSkill {
                arguments: "compare-listing".into(),
            },
            "skill-delete-unconfirmed",
        )
        .await;
        assert!(!unconfirmed.mutation_performed);
        let deleted = run(
            Command::DeleteSkill {
                arguments: "compare-listing confirm".into(),
            },
            "skill-delete",
        )
        .await;
        assert!(deleted.mutation_performed);
        let missing = render(
            run(
                Command::RunSkill {
                    arguments: "compare-listing 12 Oak St".into(),
                },
                "skill-run-missing",
            )
            .await,
        );
        assert!(missing.starts_with("Skill not found"));
    }

    #[test]
    fn running_a_skill_sends_its_instructions_with_the_request() {
        let skill = crate::skill::Skill {
            name: "compare-listing".into(),
            revision: 2,
            description: "Compare a rental listing".into(),
            instructions: "List rent and fees. Mark missing fees as unknown.".into(),
            updated_at: timestamp(),
        };
        assert_eq!(
            super::skill_request(&skill, " 12 Oak St "),
            "Use my saved skill \"compare-listing\" (revision 2) for this request.\nSkill instructions:\nList rent and fees. Mark missing fees as unknown.\n\nRequest: 12 Oak St"
        );
        assert!(
            super::skill_request(&skill, "")
                .ends_with("Request: (none; follow the skill as written)")
        );
    }

    #[test]
    fn remember_takes_an_optional_project_scope() {
        use crate::memory::MemoryScope;

        let id: crate::project::ProjectId = "550e8400-e29b-41d4-a716-446655440000".parse().unwrap();
        assert_eq!(
            super::remember_arguments("  Prefers tea "),
            Some((MemoryScope::General, "Prefers tea"))
        );
        assert_eq!(
            super::remember_arguments(&format!("project={id} Parking matters")),
            Some((MemoryScope::Project(id), "Parking matters"))
        );
        for invalid in ["", "project=not-an-id text", &format!("project={id}"), "  "] {
            assert_eq!(super::remember_arguments(invalid), None, "{invalid:?}");
        }
    }

    #[tokio::test]
    async fn follow_ups_are_listed_and_can_be_cancelled_once() {
        let (directory, services, user, _, _) = test_services(true).await;
        let empty = execute(
            &services,
            Command::ListFollowUps,
            context(&user, "follow-ups-empty"),
        )
        .await
        .unwrap();
        assert!(empty.display.render().starts_with("No follow-ups."));

        let pool = connect_with_options(
            SqliteConnectOptions::new().filename(directory.path().join("assistant.db")),
        )
        .await
        .unwrap();
        let now = context(&user, "now").now;
        let request = crate::follow_up::NewFollowUp::new(
            user.id,
            "the job interview",
            "Big interview Thursday at 2.",
            now + TimeDelta::days(2),
            "follow-up",
            now,
        )
        .unwrap();
        let crate::follow_up::CreateFollowUpOutcome::Created(follow_up) =
            crate::follow_up::store::FollowUpStore::new(pool)
                .create_idempotent(&request)
                .await
                .unwrap()
        else {
            panic!("expected a new follow-up");
        };

        let listed = execute(
            &services,
            Command::ListFollowUps,
            context(&user, "follow-ups"),
        )
        .await
        .unwrap()
        .display
        .render();
        assert!(listed.contains(&format!("{} | ", follow_up.id)));
        assert!(listed.contains(" | the job interview | scheduled"));
        let shown = execute(
            &services,
            Command::Proactive {
                arguments: "show".into(),
            },
            context(&user, "proactive-show"),
        )
        .await
        .unwrap();
        assert!(
            shown
                .display
                .render()
                .ends_with("Follow-ups scheduled: 1 (see /follow_ups)")
        );

        let cancel = async |operation: &str| {
            execute(
                &services,
                Command::CancelFollowUp {
                    id: Some(follow_up.id.to_string()),
                },
                context(&user, operation),
            )
            .await
            .unwrap()
        };
        let cancelled = cancel("cancel-1").await;
        assert!(cancelled.mutation_performed);
        assert_eq!(
            cancelled.display.render(),
            "I won't check in about \"the job interview\"."
        );
        let again = cancel("cancel-2").await;
        assert!(!again.mutation_performed);
        assert_eq!(
            again.display.render(),
            "That follow-up is already cancelled."
        );
        let invalid = execute(
            &services,
            Command::CancelFollowUp { id: None },
            context(&user, "cancel-invalid"),
        )
        .await
        .unwrap();
        assert_eq!(invalid.display.render(), "Usage: /follow_up_cancel <id>");
    }

    #[tokio::test]
    async fn resuming_a_project_reopens_its_latest_conversation_or_starts_one() {
        let (_directory, services, user, _, _) = test_services(true).await;
        execute(
            &services,
            Command::CreateProject {
                name: "Apartment search".into(),
            },
            context(&user, "project-create"),
        )
        .await
        .unwrap();
        let project = services
            .list_projects(&user, ProjectListFilter::Active, 10)
            .await
            .unwrap()
            .pop()
            .unwrap();
        let resume = async |operation: &str| {
            execute(
                &services,
                Command::ResumeProject {
                    id: Some(project.id.to_string()),
                },
                context(&user, operation),
            )
            .await
            .unwrap()
        };

        // With no attached conversation, resuming starts one and attaches it.
        let started = resume("resume-1").await;
        assert!(started.mutation_performed);
        let text = started.display.render();
        assert!(text.starts_with("Started a conversation for \"Apartment search\""));
        assert!(text.ends_with(&format!("/project_catch_up {}", project.id)));
        let attached = services
            .show_project(&user, project.id)
            .await
            .unwrap()
            .resources
            .conversation_ids;
        assert_eq!(attached.len(), 1);

        // After moving to another conversation, resuming returns to the attached one.
        let elsewhere = services.new_conversation(&user, Utc::now()).await.unwrap();
        assert_ne!(elsewhere, attached[0]);
        let resumed = resume("resume-2").await.display.render();
        assert!(
            resumed.starts_with("Resumed \"Apartment search\" in its conversation last active")
        );
        assert!(resumed.contains(&attached[0]));
        assert_eq!(
            services
                .show_project(&user, project.id)
                .await
                .unwrap()
                .resources
                .conversation_ids,
            attached
        );

        let invalid = execute(
            &services,
            Command::ResumeProject { id: None },
            context(&user, "resume-invalid"),
        )
        .await
        .unwrap();
        assert!(!invalid.mutation_performed);
    }

    #[tokio::test]
    async fn executes_revisioned_project_lifecycle_and_dashboard() {
        let (_directory, services, user, _, _) = test_services(true).await;
        let created = execute(
            &services,
            Command::CreateProject {
                name: "Release launch".into(),
            },
            context(&user, "project-create"),
        )
        .await
        .unwrap();
        assert!(created.mutation_performed);
        let project = services
            .list_projects(&user, ProjectListFilter::Active, 10)
            .await
            .unwrap()
            .pop()
            .unwrap();

        let todo = execute(
            &services,
            Command::CreateTodo {
                title: "Ship release".into(),
            },
            context(&user, "project-todo"),
        )
        .await
        .unwrap();
        let todo_id = todo
            .display
            .render()
            .strip_prefix("Todo created: ")
            .unwrap()
            .to_owned();
        let attached = execute(
            &services,
            Command::AttachProjectResource {
                arguments: format!("{} 1 todo {todo_id}", project.id),
            },
            context(&user, "project-attach"),
        )
        .await
        .unwrap();
        assert!(attached.mutation_performed);

        let shown = execute(
            &services,
            Command::ShowProject {
                id: Some(project.id.to_string()),
            },
            context(&user, "project-show"),
        )
        .await
        .unwrap()
        .display
        .render();
        assert!(shown.contains("Revision: 2"));
        assert!(shown.contains(&todo_id));

        let dashboard = execute(
            &services,
            Command::ShowProjectDashboard,
            context(&user, "project-dashboard"),
        )
        .await
        .unwrap()
        .display
        .render();
        assert!(dashboard.contains("open 1"));
        assert!(dashboard.contains("Release launch"));

        let today = execute(&services, Command::Today, context(&user, "project-today"))
            .await
            .unwrap()
            .display
            .render();
        assert!(today.contains("PROJECT REVIEW"));
        assert!(today.contains("Release launch"));

        let review = execute(
            &services,
            Command::ShowProjectReview,
            context(&user, "project-review"),
        )
        .await
        .unwrap()
        .display
        .render();
        assert!(review.contains("Project review:"));
        assert!(review.contains("on_track"));
        assert!(review.contains("Next action:"));
        assert!(review.contains("Ship release"));

        let archived = execute(
            &services,
            Command::ArchiveProject {
                arguments: format!("{} 2 confirm", project.id),
            },
            context(&user, "project-archive"),
        )
        .await
        .unwrap();
        assert!(archived.mutation_performed);
        assert!(
            services
                .project_dashboard(&user, timestamp())
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn executes_explicit_calendar_source_refresh_and_agenda() {
        let (directory, services, user, _, _) = test_services(true).await;
        let calendar_path = directory.path().join("work.ics");
        let starts_at = timestamp() + TimeDelta::hours(1);
        let ends_at = starts_at + TimeDelta::hours(1);
        std::fs::write(
            &calendar_path,
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:planning\r\nSUMMARY:Planning session\r\nDTSTART:{}\r\nDTEND:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
                starts_at.format("%Y%m%dT%H%M%SZ"),
                ends_at.format("%Y%m%dT%H%M%SZ"),
            ),
        )
        .unwrap();
        let added = execute(
            &services,
            Command::AddCalendar {
                arguments: format!("Work | {}", calendar_path.display()),
            },
            context(&user, "calendar-add"),
        )
        .await
        .unwrap();
        assert!(added.mutation_performed);
        let source = services.calendar_sources(&user).await.unwrap().remove(0);

        let refreshed = execute(
            &services,
            Command::RefreshCalendar {
                arguments: format!("{} {}", source.id, source.revision),
            },
            context(&user, "calendar-refresh"),
        )
        .await
        .unwrap();
        assert!(refreshed.mutation_performed);
        assert!(refreshed.display.render().contains("1 events"));
        let source = services.calendar_sources(&user).await.unwrap().remove(0);
        let scheduled = execute(
            &services,
            Command::SetCalendarSync {
                arguments: format!("{} {} hourly", source.id, source.revision),
            },
            context(&user, "calendar-sync"),
        )
        .await
        .unwrap();
        assert!(scheduled.mutation_performed);
        assert!(scheduled.display.render().contains("hourly"));
        let agenda = execute(
            &services,
            Command::ShowCalendarAgenda {
                days: Some("1".to_owned()),
            },
            context(&user, "calendar-agenda"),
        )
        .await
        .unwrap();
        assert!(agenda.display.render().contains("Planning session"));
        let today = execute(&services, Command::Today, context(&user, "calendar-today"))
            .await
            .unwrap();
        assert!(today.display.render().contains("Planning session"));
    }

    async fn test_services(
        inference_available: bool,
    ) -> (
        tempfile::TempDir,
        ApplicationServices,
        User,
        MemoryStore,
        ConversationStore,
    ) {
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
                    capabilities: ModelCapabilities {
                        structured_output: true,
                        ..ModelCapabilities::default()
                    },
                }),
                timestamp(),
            )
            .await
            .unwrap();
        let reminders = ReminderStore::new(pool.clone());
        let memories = MemoryStore::new(pool.clone());
        let todos = TodoService::new(TodoStore::new(pool.clone()));
        let delivery_operation_locks = DeliveryOperationLocks::default();
        let automations = crate::automation::service::AutomationService::new(
            crate::automation::store::AutomationStore::new(pool.clone()),
            delivery_operation_locks.clone(),
        );
        let conversation_store = ConversationStore::new(pool.clone());
        let behaviors = crate::behavior::BehaviorStore::new(pool.clone());
        let observability = crate::observability::ObservabilityStore::new(pool.clone());
        let conversations = ConversationService::new(
            conversation_store.clone(),
            memories.clone(),
            behaviors.clone(),
            Assistant::new(ModelGateway::new(catalog.clone())),
            ToolRegistry::with_application_tools(
                reminders.clone(),
                memories.clone(),
                todos.clone(),
                automations.clone(),
                crate::project::store::ProjectStore::new(pool.clone()),
                crate::calendar::CalendarService::from_connection(
                    sea_orm::SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
                ),
            )
            .unwrap(),
            None,
            false,
        );
        let services = ApplicationServices::new(
            api_tokens,
            conversations,
            ApplicationUserServices::new(
                identities,
                behaviors,
                observability,
                crate::user_data::UserDataStore::new(pool.clone()),
            ),
            catalog,
            ApplicationMemory::new(
                memories.clone(),
                inference_available.then(|| "default".to_owned()),
            ),
            ApplicationProductivity::new(
                reminders,
                delivery_operation_locks,
                todos,
                automations,
                crate::proactive::store::ProactiveStore::new(pool.clone()),
                Some("default".to_owned()),
                crate::terminal::TerminalInboxStore::new(pool.clone()),
                crate::project::store::ProjectStore::new(pool.clone()),
                crate::skill::store::SkillStore::new(pool.clone()),
                crate::calendar::CalendarService::from_connection(
                    sea_orm::SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()),
                ),
            ),
        );
        (directory, services, user, memories, conversation_store)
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
            occurred_at: timestamp(),
            event_sequence: -1,
            now: timestamp(),
        }
    }

    fn timestamp() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 8, 6, 12, 0, 0).single().unwrap()
    }
}
