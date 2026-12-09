//! Automation commands: create, list, inspect, pause, resume, and cancel automations.

use crate::{
    application::ApplicationServices,
    automation::{
        AutomationId, AutomationListFilter, CreateAutomationRequest, RecurrenceRule,
        ResumeResolution,
    },
    transport::SourceEvent,
};

use crate::command::{
    CommandContext,
    catalog::{ArgumentCount, CommandSpec, spec},
    executor::*,
    outcome::*,
    parser::{Command, CommandClass},
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "automation create",
        "/automation create <daily HH:MM|weekly mon,wed HH:MM> <text>",
        ArgumentCount::Any,
        |args| {
            Command::Automation(AutomationCommand::Create {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "automation",
        "/automation [active|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Automation(AutomationCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "automation list",
        "/automation list [active|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Automation(AutomationCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "automation show",
        "/automation show <automation-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Automation(AutomationCommand::Show { id: args.first() }),
    ),
    spec(
        "automation pause",
        "/automation pause <automation-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Automation(AutomationCommand::Pause { id: args.first() }),
    ),
    spec(
        "automation resume",
        "/automation resume <automation-id> [earlier|later|skip]",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Automation(AutomationCommand::Resume {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "automation cancel",
        "/automation cancel <automation-id> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Automation(AutomationCommand::Cancel {
                arguments: args.text(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum AutomationCommand {
    Create { arguments: String },
    List { filter: Option<String> },
    Show { id: Option<String> },
    Pause { id: Option<String> },
    Resume { arguments: String },
    Cancel { arguments: String },
}

impl AutomationCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Create { .. } => "CreateAutomation",
            Self::List { .. } => "ListAutomations",
            Self::Show { .. } => "ShowAutomation",
            Self::Pause { .. } => "PauseAutomation",
            Self::Resume { .. } => "ResumeAutomation",
            Self::Cancel { .. } => "CancelAutomation",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List { .. } | Self::Show { .. } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: AutomationCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        AutomationCommand::Create { arguments } => {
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
        AutomationCommand::List { filter } => {
            let filter = match filter.as_deref().unwrap_or("active") {
                "active" => AutomationListFilter::Active,
                "all" => AutomationListFilter::All,
                _ => return Ok(validation("Usage: /automation [active|all]")),
            };
            let automations = match services
                .list_automations(user, filter, AUTOMATION_LIST_LIMIT)
                .await
            {
                Ok(automations) => automations,
                Err(error) => return automation_failure(error),
            };
            Ok(display(crate::command::presentation::automations(
                &automations,
            )))
        }
        AutomationCommand::Show { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /automation show <automation-id>"));
            };
            let automation = match services.show_automation(user, id).await {
                Ok(automation) => automation,
                Err(error) => return automation_failure(error),
            };
            Ok(display(crate::command::presentation::automation(
                &automation,
            )))
        }
        AutomationCommand::Pause { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /automation pause <automation-id>"));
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
        AutomationCommand::Resume { arguments } => {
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
        AutomationCommand::Cancel { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation(
                    "Usage: /automation cancel <automation-id> confirm",
                ));
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(validation(
                    "Usage: /automation cancel <automation-id> confirm",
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
    }
}

pub(crate) const AUTOMATION_LIST_LIMIT: u32 = 20;

pub(crate) fn automation_create_usage() -> CommandOutcome {
    validation(
        "Usage: /automation create daily <HH:MM> <text> or /automation create weekly <mon,wed> <HH:MM> <text>",
    )
}

pub(crate) fn automation_resume_usage() -> CommandOutcome {
    validation("Usage: /automation resume <automation-id> [earlier|later|skip]")
}

pub(crate) fn parse_automation_create(arguments: &str) -> Option<(RecurrenceRule, String)> {
    let (recurrence, content) = parse_recurrence_prefix(arguments)?;
    let content = content.trim().to_owned();
    if content.is_empty() {
        return None;
    }
    Some((recurrence, content))
}

pub(crate) fn automation_idempotency_key(source: &SourceEvent, action: &str) -> String {
    productivity_idempotency_key("automation", source, action)
}
