use chrono::{DateTime, Utc};

use super::{
    outcome::{CommandError, CommandOutcome},
    parser::Command,
};
use crate::{
    application::ApplicationServices,
    command::outcome::{display, not_found, validation},
    conversation::{
        InvocationOrigin,
        commands::{append_turn_outcome, conversation_error},
    },
    identity::User,
    transport::ExternalId,
};

pub(crate) struct CommandContext<'a> {
    pub(crate) user: &'a User,
    pub(crate) origin: InvocationOrigin,
    pub(crate) approval_method: ExternalId,
    pub(crate) occurred_at: DateTime<Utc>,
    pub(crate) event_sequence: i64,
    pub(crate) now: DateTime<Utc>,
}

/// How the terminal works, above the command index in `/docs`.
const DOCS_GUIDE: &str = "Workspace guide\nScroll the chat with the mouse wheel or PgUp/PgDn; click Jump to bottom or press Ctrl+End to follow new replies. Hold Shift to select text to copy. Ctrl+K opens the command palette. Lists and settings open in a window over the chat: type to filter, Enter to act on a row, Tab for its actions, ←/→ to switch views, Esc to step back. F2 opens the workspace (Today, Todos, Routines…); Esc returns to the chat. Tab / Shift+Tab cycles workspaces. Press Tab to fill a suggestion; Enter submits, Shift+Enter or Ctrl+J starts a new line, Ctrl+W and Ctrl+U delete a word or line, and Up/Down recall earlier messages. Esc Esc clears your draft, or opens the rewind picker to retry or revert a message. F5 refreshes. F9 opens the game. Ctrl+D detaches; Ctrl+C shuts down.\n\nToday: select an item for its available actions. Actions: F6 approve, F7 reject. Routines: Enter history, F6 run, F7 pause, F8 resume. Inbox: Ctrl+R marks items read.";

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: Command,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        Command::Settings(command) => {
            crate::command::settings::execute(services, command, context).await
        }
        Command::Today(command) => crate::command::today::execute(services, command, context).await,
        Command::Approval(command) => {
            crate::command::approval::execute(services, command, context).await
        }
        Command::Account(command) => {
            crate::command::account::execute(services, command, context).await
        }
        Command::Proactive(command) => {
            crate::proactive::commands::execute(services, command, context).await
        }
        Command::Model(command) => {
            crate::model::commands::execute(services, command, context).await
        }
        Command::Conversation(command) => {
            crate::conversation::commands::execute(services, command, context).await
        }
        Command::Routine(command) => {
            crate::automation::routine_commands::execute(services, command, context).await
        }
        Command::Automation(command) => {
            crate::automation::commands::execute(services, command, context).await
        }
        Command::Calendar(command) => {
            crate::calendar::commands::execute(services, command, context).await
        }
        Command::Skill(command) => {
            crate::skill::commands::execute(services, command, context).await
        }
        Command::Companion(command) => {
            crate::companion::commands::execute(services, command, context).await
        }
        Command::Project(command) => {
            crate::project::commands::execute(services, command, context).await
        }
        Command::Todo(command) => crate::todo::commands::execute(services, command, context).await,
        Command::Reminder(command) => {
            crate::reminder::commands::execute(services, command, context).await
        }
        Command::FollowUp(command) => {
            crate::follow_up::commands::execute(services, command, context).await
        }
        Command::Moment(command) => {
            crate::moment::commands::execute(services, command, context).await
        }
        Command::Mood(command) => crate::mood::commands::execute(services, command, context).await,
        Command::Memory(command) => {
            crate::memory::commands::execute(services, command, context).await
        }
        Command::Docs { topic } => {
            if let Some(topic) = topic {
                return Ok(match super::catalog::usage(&topic) {
                    Some(usage) => CommandOutcome {
                        window: super::catalog::topic_window(&topic),
                        ..display(usage)
                    },
                    None => not_found("Unknown command. Open /docs for the command index."),
                });
            }
            let mut outcome = display(format!(
                "{DOCS_GUIDE}\n\nCommands\nUse /docs <command> for its arguments. Administrator permissions still apply.\n\n{}",
                super::catalog::index()
            ));
            outcome.window = Some(super::catalog::docs_window(DOCS_GUIDE));
            Ok(outcome)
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
            append_turn_outcome(&mut outcome, turn, user.timezone, context.now);
            Ok(outcome)
        }
    }
}

#[cfg(test)]
mod tests {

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

    use super::{Command, CommandContext, conversation_error, execute};
    use crate::automation::commands::parse_automation_create;
    use crate::automation::routine_commands::parse_routine_create;
    use crate::automation::routine_commands::parse_routine_schedule;
    use crate::command::outcome::CommandStatus;
    use crate::command::{args::productivity_idempotency_key, export::MAX_EXPORT_BYTES};
    use crate::memory::commands::memory_failure;
    use crate::model::commands::catalog_failure;
    use crate::todo::commands::parse_todo_filter;
    use crate::todo::commands::todo_failure;
    use crate::todo::commands::todo_idempotency_key;
    use crate::todo::commands::todo_mutation_outcome;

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
            CommandStatus::Validation
        );
        assert_eq!(
            todo_failure(TodoError::NotFound).unwrap().status,
            CommandStatus::NotFound
        );
        assert_eq!(
            todo_failure(TodoError::Forbidden).unwrap().status,
            CommandStatus::Forbidden
        );
        assert_eq!(
            todo_failure(TodoError::InvalidTransition).unwrap().status,
            CommandStatus::Conflict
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
        assert_eq!(outcome.status, CommandStatus::Conflict);
    }

    #[test]
    fn maps_memory_failures_without_debugging_private_state() {
        let validation = memory_failure(crate::memory::MemoryError::ObviousSecret).unwrap();
        assert_eq!(validation.status, CommandStatus::Validation);
        let too_large = memory_failure(crate::memory::MemoryError::ExportTooLarge).unwrap();
        assert_eq!(too_large.status, CommandStatus::InputTooLarge);

        let internal = memory_failure(crate::memory::MemoryError::InvalidStoredValue(
            "private source content",
        ))
        .unwrap_err();
        let debug = format!("{internal:?}");
        assert!(!debug.contains("private source content"));
        assert_eq!(internal.code().as_str(), "internal");
    }

    #[tokio::test]
    async fn executes_conversation_and_export_commands_into_typed_outcomes() {
        let (_directory, services, user, _, _) = test_services(true).await;

        let created = execute(
            &services,
            Command::Conversation(crate::conversation::commands::ConversationCommand::New),
            context(&user, "new"),
        )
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
            Command::Conversation(crate::conversation::commands::ConversationCommand::Export {
                target: Some("all".into()),
            }),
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
            Command::Memory(crate::memory::commands::MemoryCommand::Remember {
                content: "I am Sikh, take insulin, and support Labour".into(),
            }),
            context(&user, "remember-sensitive"),
        )
        .await
        .unwrap();
        assert!(sensitive.mutation_performed);
        assert!(sensitive.display.render().starts_with("Memory created: "));

        let created = execute(
            &services,
            Command::Memory(crate::memory::commands::MemoryCommand::Remember {
                content: "Prefers jasmine tea".into(),
            }),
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
            Command::Memory(crate::memory::commands::MemoryCommand::List { filter: None }),
            context(&user, "list"),
        )
        .await
        .unwrap();
        assert!(listed.display.render().contains(&id));
        assert!(listed.display.render().contains("explicit | other"));

        let edited = execute(
            &services,
            Command::Memory(crate::memory::commands::MemoryCommand::Edit {
                arguments: format!("{id} Prefers oolong tea"),
            }),
            context(&user, "edit"),
        )
        .await
        .unwrap();
        assert!(edited.mutation_performed);
        let shown = execute(
            &services,
            Command::Memory(crate::memory::commands::MemoryCommand::Show {
                id: Some(id.clone()),
            }),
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
            Command::Memory(crate::memory::commands::MemoryCommand::Expire {
                arguments: format!("{id} 30"),
            }),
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
            Command::Memory(crate::memory::commands::MemoryCommand::Show {
                id: Some(id.clone()),
            }),
            context(&user, "show-expiration"),
        )
        .await
        .unwrap();
        assert!(expiring.display.render().contains("Expires: "));

        let superseded = execute(
            &services,
            Command::Memory(crate::memory::commands::MemoryCommand::Supersede {
                arguments: format!("{id} Prefers coffee"),
            }),
            context(&user, "supersede"),
        )
        .await
        .unwrap();
        assert!(superseded.mutation_performed);
        assert!(superseded.display.render().contains("superseded by"));
        let archived = execute(
            &services,
            Command::Memory(crate::memory::commands::MemoryCommand::Show {
                id: Some(id.clone()),
            }),
            context(&user, "show-archived"),
        )
        .await
        .unwrap();
        assert!(archived.display.render().contains("State: superseded"));
        assert!(archived.display.render().contains("Superseded by: "));

        let inference = execute(
            &services,
            Command::Memory(crate::memory::commands::MemoryCommand::Inference {
                value: Some("on".into()),
            }),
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
            Command::Memory(crate::memory::commands::MemoryCommand::Remember {
                content: "Prefers green tea".into(),
            }),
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
            Command::Memory(crate::memory::commands::MemoryCommand::Export {
                target: Some(id.clone()),
            }),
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
            Command::Model(crate::model::commands::ModelCommand::Setup { target: None }),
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
            Command::Model(crate::model::commands::ModelCommand::Setup {
                target: Some("openrouter".into()),
            }),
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
            (None, "/model: browse, use, set"),
            (Some("/model use"), "<model-id|choice>"),
            (Some("memory"), "/memory forget <id> confirm"),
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
            Command::Model(crate::model::commands::ModelCommand::Setup { target: None }),
            context(&user, "setup-list"),
        )
        .await
        .unwrap();
        assert!(menu.credential_prompt.is_none());
        let (label, command) = &menu.model_choices[0];
        let name = &command.strip_prefix("/setup ").unwrap().to_owned();
        assert!(
            menu.display
                .render()
                .contains(&format!("{label}: {command}"))
        );
        assert_eq!(menu.menu_text.as_deref(), Some("Choose a setup target:"));
        let selected = execute(
            &services,
            Command::Model(crate::model::commands::ModelCommand::Setup {
                target: Some(name.clone()),
            }),
            context(&user, "setup-selected"),
        )
        .await
        .unwrap();
        assert_eq!(selected.credential_prompt.as_ref(), Some(name));
        let missing = execute(
            &services,
            Command::Model(crate::model::commands::ModelCommand::Setup {
                target: Some("unknown-fixture".into()),
            }),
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

        let invite = execute(
            &services,
            Command::Account(crate::command::account::AccountCommand::Invite),
            context(&user, "invite"),
        )
        .await
        .unwrap();
        assert!(invite.display.render().contains("Invitation token:"));
        assert!(invite.display.onboarding_link.is_some());

        let created_token = execute(
            &services,
            Command::Account(crate::command::account::AccountCommand::CreateToken {
                label: "work laptop".into(),
            }),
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
            Command::Account(crate::command::account::AccountCommand::ListTokens),
            context(&user, "api-tokens"),
        )
        .await
        .unwrap();
        assert!(listed.display.render().contains("work laptop | active"));
        assert!(!listed.display.render().contains(&credential));

        let token_id = credential.split('.').nth(1).unwrap();
        let revoked = execute(
            &services,
            Command::Account(crate::command::account::AccountCommand::RevokeToken {
                arguments: format!("{token_id} confirm"),
            }),
            context(&user, "api-token-revoke"),
        )
        .await
        .unwrap();
        assert_eq!(revoked.display.render(), "API token revoked.");

        let providers = execute(
            &services,
            Command::Model(crate::model::commands::ModelCommand::ListProviders),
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
            Command::Settings(crate::command::settings::SettingsCommand::Timezone {
                value: Some("Not/A_Timezone".into()),
            }),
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
            Command::Memory(crate::memory::commands::MemoryCommand::Inference {
                value: Some("on".into()),
            }),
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
            Command::Memory(crate::memory::commands::MemoryCommand::Inference {
                value: Some("off".into()),
            }),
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
            Command::Companion(crate::companion::commands::CompanionCommand::Show {
                revision: None,
            }),
            context(&user, "companion-show"),
        )
        .await
        .unwrap();
        assert_eq!(
            shown.display.render(),
            "Companion profile: balanced\nLow-energy mode: off\n\n\
             No name or self yet. Try /companion name <name>."
        );

        let profile = execute(
            &services,
            Command::Companion(crate::companion::commands::CompanionCommand::Profile {
                value: Some("warm".into()),
            }),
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
            Command::Companion(crate::companion::commands::CompanionCommand::LowEnergy {
                value: Some("4".into()),
            }),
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
            Command::Companion(crate::companion::commands::CompanionCommand::Reset),
            context(&user, "companion-reset"),
        )
        .await
        .unwrap();
        let reset = services.behavior_settings(&user).await.unwrap();
        assert_eq!(reset.profile, CompanionProfile::Balanced);
        assert!(!reset.low_energy_active(timestamp()));

        let invalid = execute(
            &services,
            Command::Companion(crate::companion::commands::CompanionCommand::LowEnergy {
                value: Some("169".into()),
            }),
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
    async fn the_owner_edits_the_companions_self_and_can_review_and_undo_changes() {
        use crate::companion::commands::{CompanionCommand, SelfField};
        let (_directory, services, user, _memories, _conversations) = test_services(false).await;
        let run = |command: CompanionCommand, operation: &'static str| {
            let services = services.clone();
            let user = user.clone();
            async move {
                execute(
                    &services,
                    Command::Companion(command),
                    context(&user, operation),
                )
                .await
                .unwrap()
            }
        };
        let edit = |field: SelfField, value: &str| CompanionCommand::Edit {
            field,
            value: value.into(),
        };

        let named = run(edit(SelfField::Name, " Juno "), "name").await;
        assert!(named.mutation_performed);
        assert_eq!(named.display.render(), "Name saved as revision 1.");
        run(edit(SelfField::Traits, "curious, dry humour"), "traits").await;
        let unchanged = run(edit(SelfField::Name, "Juno"), "same-name").await;
        assert!(!unchanged.mutation_performed);
        let invalid = run(edit(SelfField::Name, &"x".repeat(40)), "long-name").await;
        assert_eq!(
            invalid.status,
            crate::command::outcome::CommandStatus::Validation
        );
        assert_eq!(
            invalid.display.render(),
            "A name is one line of at most 32 characters."
        );

        let shown = run(CompanionCommand::Show { revision: None }, "show").await;
        let shown = shown.display.render();
        assert!(
            shown.contains("Name: Juno\nTraits: curious, dry humour"),
            "{shown}"
        );
        assert!(shown.contains("Revision 2"), "{shown}");

        let undone = run(CompanionCommand::Undo, "undo").await;
        assert!(undone.mutation_performed);
        let current = services.companion_self(&user).await.unwrap();
        assert_eq!(current.revision, 3);
        assert!(current.fields.traits.is_empty());
        assert_eq!(current.fields.name.as_deref(), Some("Juno"));

        let history = run(CompanionCommand::History, "history").await;
        assert!(
            history
                .display
                .render()
                .starts_with("Revision 3 · 2026-08-06 12:00 · owner restored revision 1"),
            "{}",
            history.display.render()
        );
        let missing = run(
            CompanionCommand::Rollback {
                revision: Some("9".into()),
            },
            "rollback",
        )
        .await;
        assert_eq!(
            missing.status,
            crate::command::outcome::CommandStatus::NotFound
        );
    }

    #[tokio::test]
    async fn presents_owner_operational_views_and_restricts_system_views_to_administrators() {
        let (_directory, services, user, _memories, _conversations) = test_services(false).await;

        let usage = execute(
            &services,
            Command::Settings(crate::command::settings::SettingsCommand::Usage {
                window: None,
                all_users: false,
            }),
            context(&user, "usage"),
        )
        .await
        .unwrap();
        assert_eq!(usage.status, CommandStatus::Success);
        assert!(usage.display.messages[0].starts_with("Usage (7d)"));

        let status = execute(
            &services,
            Command::Settings(crate::command::settings::SettingsCommand::Usage {
                window: Some("24h".to_owned()),
                all_users: true,
            }),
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
            Command::Settings(crate::command::settings::SettingsCommand::Usage {
                window: None,
                all_users: true,
            }),
            context(&member, "forbidden-status"),
        )
        .await
        .unwrap();
        assert_eq!(forbidden_status.status, CommandStatus::Forbidden);

        let approval_audit = execute(
            &services,
            Command::Approval(crate::command::approval::ApprovalCommand::Audit {
                window: None,
                all_users: false,
            }),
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
            Command::Approval(crate::command::approval::ApprovalCommand::Audit {
                window: None,
                all_users: true,
            }),
            context(&member, "forbidden-approval-status"),
        )
        .await
        .unwrap();
        assert_eq!(forbidden_approval_status.status, CommandStatus::Forbidden);

        let invalid = execute(
            &services,
            Command::Settings(crate::command::settings::SettingsCommand::Usage {
                window: Some("all".to_owned()),
                all_users: false,
            }),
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
            Command::Today(crate::command::today::TodayCommand::Delivery {
                arguments: "show".into(),
            }),
            context(&user, "today-delivery-show"),
        )
        .await
        .unwrap();
        assert_eq!(initial.display.render(), "Scheduled Today delivery: off");

        let configured = execute(
            &services,
            Command::Today(crate::command::today::TodayCommand::Delivery {
                arguments: "set weekly mon,fri 08:30".into(),
            }),
            context(&user, "today-delivery-set"),
        )
        .await
        .unwrap();
        assert!(configured.mutation_performed);

        let shown = execute(
            &services,
            Command::Today(crate::command::today::TodayCommand::Delivery {
                arguments: "show".into(),
            }),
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
                Command::Today(crate::command::today::TodayCommand::Delivery {
                    arguments: arguments.into(),
                }),
                context(&user, operation),
            )
            .await
            .unwrap();
            assert!(outcome.mutation_performed, "{arguments}");
        }

        let disabled = execute(
            &services,
            Command::Today(crate::command::today::TodayCommand::Delivery {
                arguments: String::new(),
            }),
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
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "show".into(),
            }),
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
                Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                    arguments: arguments.into(),
                }),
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
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "snooze 6h".into(),
            }),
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
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "off".into(),
            }),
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
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "on".into(),
            }),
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
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "on".into(),
            }),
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
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "off".into(),
            }),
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
            Command::Todo(crate::todo::commands::TodoCommand::Create {
                title: "Write release notes".into(),
            }),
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
            Command::Todo(crate::todo::commands::TodoCommand::Update {
                arguments: format!("{id} due_at 2026-08-07T09:30:00-04:00"),
            }),
            context(&user, "todo-due"),
        )
        .await
        .unwrap();
        assert!(due.mutation_performed);
        let notes = execute(
            &services,
            Command::Todo(crate::todo::commands::TodoCommand::Update {
                arguments: format!("{id} notes include migration details"),
            }),
            context(&user, "todo-notes"),
        )
        .await
        .unwrap();
        assert!(notes.mutation_performed);
        let notified = execute(
            &services,
            Command::Todo(crate::todo::commands::TodoCommand::Update {
                arguments: format!("{id} notification on"),
            }),
            context(&user, "todo-notification"),
        )
        .await
        .unwrap();
        assert!(notified.mutation_performed);
        let renamed = execute(
            &services,
            Command::Todo(crate::todo::commands::TodoCommand::Update {
                arguments: format!("{id} title Publish release notes"),
            }),
            context(&user, "todo-title"),
        )
        .await
        .unwrap();
        assert!(renamed.mutation_performed);
        let rename_replay = execute(
            &services,
            Command::Todo(crate::todo::commands::TodoCommand::Update {
                arguments: format!("{id} title Publish release notes"),
            }),
            context(&user, "todo-title"),
        )
        .await
        .unwrap();
        assert!(rename_replay.mutation_performed);

        let shown = execute(
            &services,
            Command::Todo(crate::todo::commands::TodoCommand::Show {
                id: Some(id.clone()),
            }),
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
            Command::Todo(crate::todo::commands::TodoCommand::Complete {
                id: Some(id.clone()),
            }),
            context(&user, "todo-complete"),
        )
        .await
        .unwrap();
        assert!(completed.mutation_performed);
        let replayed = execute(
            &services,
            Command::Todo(crate::todo::commands::TodoCommand::Complete { id: Some(id) }),
            context(&user, "todo-complete"),
        )
        .await
        .unwrap();
        assert!(replayed.mutation_performed);
    }

    #[test]
    fn import_confirmation_is_split_from_the_end_of_the_source() {
        use crate::skill::commands::split_import_confirmation as split;
        assert_eq!(
            split(r"C:\My Skills\SKILL.md confirm abc123"),
            (r"C:\My Skills\SKILL.md", Some("abc123"))
        );
        assert_eq!(
            split("https://x.test/SKILL.md"),
            ("https://x.test/SKILL.md", None)
        );
        assert_eq!(
            split("/skill/unconfirm abc"),
            ("/skill/unconfirm abc", None)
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
            Command::Skill(crate::skill::commands::SkillCommand::Import {
                arguments: source.clone(),
            }),
            "skill-import-preview",
        )
        .await;
        assert!(!preview.mutation_performed);
        let preview = preview.display.render();
        assert!(preview.contains("Save new skill \"compare-listing\"."));
        let code = preview.rsplit(' ').next().unwrap().to_owned();

        let wrong = run(
            Command::Skill(crate::skill::commands::SkillCommand::Import {
                arguments: format!("{source} confirm 000000000000"),
            }),
            "skill-import-wrong",
        )
        .await;
        assert!(!wrong.mutation_performed);
        assert!(wrong.display.render().contains("changed since the preview"));

        let imported = run(
            Command::Skill(crate::skill::commands::SkillCommand::Import {
                arguments: format!("{source} confirm {code}"),
            }),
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
            Command::Skill(crate::skill::commands::SkillCommand::Export {
                name: Some("compare-listing".into()),
            }),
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
            render(
                run(
                    Command::Skill(crate::skill::commands::SkillCommand::List),
                    "skills-empty"
                )
                .await
            )
            .starts_with("No skills yet")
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

        let listed = render(
            run(
                Command::Skill(crate::skill::commands::SkillCommand::List),
                "skills",
            )
            .await,
        );
        assert!(listed.contains("compare-listing | revision 2 | Compare a rental listing"));
        let shown = render(
            run(
                Command::Skill(crate::skill::commands::SkillCommand::Show {
                    arguments: "compare-listing 1".into(),
                }),
                "skill-show",
            )
            .await,
        );
        assert!(shown.contains("Revision: 1") && shown.ends_with("Compare rent."));

        let rolled_back = run(
            Command::Skill(crate::skill::commands::SkillCommand::Rollback {
                arguments: "compare-listing 1".into(),
            }),
            "skill-rollback",
        )
        .await;
        assert!(rolled_back.mutation_performed);
        let history = render(
            run(
                Command::Skill(crate::skill::commands::SkillCommand::History {
                    name: Some("compare-listing".into()),
                }),
                "skill-history",
            )
            .await,
        );
        assert!(history.contains("revision 3 |") && history.contains("restored from 1"));
        let diff = render(
            run(
                Command::Skill(crate::skill::commands::SkillCommand::Diff {
                    arguments: "compare-listing 1 2".into(),
                }),
                "skill-diff",
            )
            .await,
        );
        assert_eq!(
            diff,
            "Skill compare-listing: revision 1 → 2\n- Compare rent.\n+ Compare rent and fees."
        );

        let unconfirmed = run(
            Command::Skill(crate::skill::commands::SkillCommand::Delete {
                arguments: "compare-listing".into(),
            }),
            "skill-delete-unconfirmed",
        )
        .await;
        assert!(!unconfirmed.mutation_performed);
        let deleted = run(
            Command::Skill(crate::skill::commands::SkillCommand::Delete {
                arguments: "compare-listing confirm".into(),
            }),
            "skill-delete",
        )
        .await;
        assert!(deleted.mutation_performed);
        let missing = render(
            run(
                Command::Skill(crate::skill::commands::SkillCommand::Run {
                    arguments: "compare-listing 12 Oak St".into(),
                }),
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
            crate::skill::commands::skill_request(&skill, " 12 Oak St "),
            "Use my saved skill \"compare-listing\" (revision 2) for this request.\nSkill instructions:\nList rent and fees. Mark missing fees as unknown.\n\nRequest: 12 Oak St"
        );
        assert!(
            crate::skill::commands::skill_request(&skill, "")
                .ends_with("Request: (none; follow the skill as written)")
        );
    }

    #[test]
    fn remember_takes_an_optional_project_scope() {
        use crate::memory::MemoryScope;

        let id: crate::project::ProjectId = "550e8400-e29b-41d4-a716-446655440000".parse().unwrap();
        assert_eq!(
            crate::memory::commands::remember_arguments("  Prefers tea "),
            Some((MemoryScope::General, "Prefers tea"))
        );
        assert_eq!(
            crate::memory::commands::remember_arguments(&format!("project={id} Parking matters")),
            Some((MemoryScope::Project(id), "Parking matters"))
        );
        for invalid in ["", "project=not-an-id text", &format!("project={id}"), "  "] {
            assert_eq!(
                crate::memory::commands::remember_arguments(invalid),
                None,
                "{invalid:?}"
            );
        }
    }

    #[tokio::test]
    async fn follow_ups_are_listed_and_can_be_cancelled_once() {
        let (directory, services, user, _, _) = test_services(true).await;
        let empty = execute(
            &services,
            Command::FollowUp(crate::follow_up::commands::FollowUpCommand::List),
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
            Command::FollowUp(crate::follow_up::commands::FollowUpCommand::List),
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
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "show".into(),
            }),
            context(&user, "proactive-show"),
        )
        .await
        .unwrap();
        assert!(
            shown
                .display
                .render()
                .ends_with("Follow-ups scheduled: 1 (see /followup)")
        );

        let cancel = async |operation: &str| {
            execute(
                &services,
                Command::FollowUp(crate::follow_up::commands::FollowUpCommand::Cancel {
                    id: Some(follow_up.id.to_string()),
                }),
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
            Command::FollowUp(crate::follow_up::commands::FollowUpCommand::Cancel { id: None }),
            context(&user, "cancel-invalid"),
        )
        .await
        .unwrap();
        assert_eq!(invalid.display.render(), "Usage: /followup cancel <id>");
    }

    #[tokio::test]
    async fn resuming_a_project_reopens_its_latest_conversation_or_starts_one() {
        let (_directory, services, user, _, _) = test_services(true).await;
        execute(
            &services,
            Command::Project(crate::project::commands::ProjectCommand::Create {
                name: "Apartment search".into(),
            }),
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
                Command::Project(crate::project::commands::ProjectCommand::Resume {
                    id: Some(project.id.to_string()),
                }),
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
        assert!(text.ends_with(&format!("/project catchup {}", project.id)));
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
            Command::Project(crate::project::commands::ProjectCommand::Resume { id: None }),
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
            Command::Project(crate::project::commands::ProjectCommand::Create {
                name: "Release launch".into(),
            }),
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
            Command::Todo(crate::todo::commands::TodoCommand::Create {
                title: "Ship release".into(),
            }),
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
            Command::Project(crate::project::commands::ProjectCommand::Attach {
                arguments: format!("{} 1 todo {todo_id}", project.id),
            }),
            context(&user, "project-attach"),
        )
        .await
        .unwrap();
        assert!(attached.mutation_performed);

        let shown = execute(
            &services,
            Command::Project(crate::project::commands::ProjectCommand::Show {
                id: Some(project.id.to_string()),
            }),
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
            Command::Project(crate::project::commands::ProjectCommand::Dashboard),
            context(&user, "project-dashboard"),
        )
        .await
        .unwrap()
        .display
        .render();
        assert!(dashboard.contains("open 1"));
        assert!(dashboard.contains("Release launch"));

        let today = execute(
            &services,
            Command::Today(crate::command::today::TodayCommand::Show),
            context(&user, "project-today"),
        )
        .await
        .unwrap()
        .display
        .render();
        assert!(today.contains("PROJECT REVIEW"));
        assert!(today.contains("Release launch"));

        let review = execute(
            &services,
            Command::Project(crate::project::commands::ProjectCommand::Review),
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
            Command::Project(crate::project::commands::ProjectCommand::Archive {
                arguments: format!("{} 2 confirm", project.id),
            }),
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
            Command::Calendar(crate::calendar::commands::CalendarCommand::Add {
                arguments: format!("Work | {}", calendar_path.display()),
            }),
            context(&user, "calendar-add"),
        )
        .await
        .unwrap();
        assert!(added.mutation_performed);
        let source = services.calendar_sources(&user).await.unwrap().remove(0);

        let refreshed = execute(
            &services,
            Command::Calendar(crate::calendar::commands::CalendarCommand::Refresh {
                arguments: format!("{} {}", source.id, source.revision),
            }),
            context(&user, "calendar-refresh"),
        )
        .await
        .unwrap();
        assert!(refreshed.mutation_performed);
        assert!(refreshed.display.render().contains("1 events"));
        let source = services.calendar_sources(&user).await.unwrap().remove(0);
        let scheduled = execute(
            &services,
            Command::Calendar(crate::calendar::commands::CalendarCommand::Sync {
                arguments: format!("{} {} hourly", source.id, source.revision),
            }),
            context(&user, "calendar-sync"),
        )
        .await
        .unwrap();
        assert!(scheduled.mutation_performed);
        assert!(scheduled.display.render().contains("hourly"));
        let agenda = execute(
            &services,
            Command::Calendar(crate::calendar::commands::CalendarCommand::Agenda {
                days: Some("1".to_owned()),
            }),
            context(&user, "calendar-agenda"),
        )
        .await
        .unwrap();
        assert!(agenda.display.render().contains("Planning session"));
        let today = execute(
            &services,
            Command::Today(crate::command::today::TodayCommand::Show),
            context(&user, "calendar-today"),
        )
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
        let directory = crate::test_folders::tempdir().unwrap();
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
            ToolRegistry::from_features(&crate::app_context::AppContext::for_tests(&pool)).unwrap(),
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
