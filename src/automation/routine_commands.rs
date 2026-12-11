//! Routine commands: create, run, inspect, configure, and review agent routines and their actions.

use uuid::Uuid;

use crate::{
    automation::{
        AutomationError, AutomationId, AutomationListFilter, CreateAutomationRequest,
        RecurrenceRule, ResumeResolution, RoutineActionPolicy, RoutineActionScope,
        commands::{
            AUTOMATION_LIST_LIMIT, automation_failure, automation_idempotency_key,
            automation_mutation_outcome, parse_automation_create, parse_recurrence_rule,
        },
    },
    command::{
        catalog::{ROUTINE_CREATE_USAGE, complete_model_alias_second, complete_skill_second},
        prelude::*,
    },
    model::{catalog::CatalogError, commands::catalog_failure},
    skill::commands::skill_failure,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "routine create",
        ROUTINE_CREATE_USAGE,
        ArgumentCount::Any,
        |args| {
            Command::Routine(RoutineCommand::Create {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "routine",
        "/routine [active|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Routine(RoutineCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "routine list",
        "/routine list [active|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Routine(RoutineCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "routine show",
        "/routine show <routine-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Routine(RoutineCommand::Show { id: args.first() }),
    ),
    spec(
        "routine run",
        "/routine run <routine-id>",
        ArgumentCount::Exactly(1),
        |args| Command::Routine(RoutineCommand::Run { id: args.first() }),
    ),
    spec(
        "routine runs",
        "/routine runs <routine-id>",
        ArgumentCount::Exactly(1),
        |args| Command::Routine(RoutineCommand::Runs { id: args.first() }),
    ),
    spec(
        "routine runs show",
        "/routine runs show <run-id>",
        ArgumentCount::Exactly(1),
        |args| Command::Routine(RoutineCommand::ShowRun { id: args.first() }),
    ),
    spec(
        "routine dashboard",
        "/routine dashboard",
        ArgumentCount::Exactly(0),
        |_| Command::Routine(RoutineCommand::Dashboard),
    ),
    spec(
        "routine policy",
        "/routine policy <routine-id> <read_only|internal_write|external_write|destructive>",
        ArgumentCount::Exactly(2),
        |args| {
            Command::Routine(RoutineCommand::SetPolicy {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "routine goal",
        "/routine goal <routine-id> <goal>",
        ArgumentCount::Any,
        |args| {
            Command::Routine(RoutineCommand::SetGoal {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "routine schedule",
        "/routine schedule <routine-id> <daily HH:MM|weekly mon,wed HH:MM>",
        ArgumentCount::Any,
        |args| {
            Command::Routine(RoutineCommand::SetSchedule {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "routine model",
        "/routine model <routine-id> <model-alias>",
        ArgumentCount::Exactly(2),
        |args| {
            Command::Routine(RoutineCommand::SetModel {
                arguments: args.text(),
            })
        },
    )
    .with_completion(complete_model_alias_second),
    spec(
        "routine skill",
        "/routine skill <routine-id> <skill-name|none>",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Routine(RoutineCommand::SetSkill {
                arguments: args.text(),
            })
        },
    )
    .with_completion(complete_skill_second),
    spec(
        "routine scope",
        "/routine scope <routine-id> <all|todos[,reminders,automations]>",
        ArgumentCount::Exactly(2),
        |args| {
            Command::Routine(RoutineCommand::SetScope {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "routine pause",
        "/routine pause <routine-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Routine(RoutineCommand::Pause { id: args.first() }),
    ),
    spec(
        "routine resume",
        "/routine resume <routine-id> [earlier|later|skip]",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Routine(RoutineCommand::Resume {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "routine cancel",
        "/routine cancel <routine-id> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Routine(RoutineCommand::Cancel {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "routine actions",
        "/routine actions [pending|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Routine(RoutineCommand::Actions {
                filter: args.first(),
            })
        },
    ),
    spec(
        "routine action show",
        "/routine action show <action-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Routine(RoutineCommand::ShowAction { id: args.first() }),
    ),
    spec(
        "routine action approve",
        "/routine action approve <action-id>",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Routine(RoutineCommand::DecideAction {
                id: args.first(),
                approve: true,
            })
        },
    ),
    spec(
        "routine action reject",
        "/routine action reject <action-id>",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Routine(RoutineCommand::DecideAction {
                id: args.first(),
                approve: false,
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum RoutineCommand {
    Create { arguments: String },
    List { filter: Option<String> },
    Show { id: Option<String> },
    Run { id: Option<String> },
    Runs { id: Option<String> },
    ShowRun { id: Option<String> },
    Dashboard,
    SetGoal { arguments: String },
    SetSchedule { arguments: String },
    SetModel { arguments: String },
    SetSkill { arguments: String },
    SetPolicy { arguments: String },
    SetScope { arguments: String },
    Pause { id: Option<String> },
    Resume { arguments: String },
    Cancel { arguments: String },
    Actions { filter: Option<String> },
    ShowAction { id: Option<String> },
    DecideAction { id: Option<String>, approve: bool },
}

impl RoutineCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Create { .. } => "CreateRoutine",
            Self::List { .. } => "ListRoutines",
            Self::Show { .. } => "ShowRoutine",
            Self::Run { .. } => "RunRoutine",
            Self::Runs { .. } => "ListRoutineRuns",
            Self::ShowRun { .. } => "ShowRoutineRun",
            Self::Dashboard => "ShowRoutineDashboard",
            Self::SetGoal { .. } => "SetRoutineGoal",
            Self::SetSchedule { .. } => "SetRoutineSchedule",
            Self::SetModel { .. } => "SetRoutineModel",
            Self::SetSkill { .. } => "SetRoutineSkill",
            Self::SetPolicy { .. } => "SetRoutinePolicy",
            Self::SetScope { .. } => "SetRoutineScope",
            Self::Pause { .. } => "PauseRoutine",
            Self::Resume { .. } => "ResumeRoutine",
            Self::Cancel { .. } => "CancelRoutine",
            Self::Actions { .. } => "ListRoutineActions",
            Self::ShowAction { .. } => "ShowRoutineAction",
            Self::DecideAction { .. } => "DecideRoutineAction",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List { .. }
            | Self::Show { .. }
            | Self::Runs { .. }
            | Self::ShowRun { .. }
            | Self::Dashboard
            | Self::Actions { .. }
            | Self::ShowAction { .. } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: RoutineCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        RoutineCommand::Create { arguments } => {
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
        RoutineCommand::List { filter } => {
            let filter_name = filter.as_deref().unwrap_or("active");
            let filter = match filter_name {
                "active" => AutomationListFilter::Active,
                "all" => AutomationListFilter::All,
                _ => return Ok(validation("Usage: /routine [active|all]")),
            };
            let routines = match services
                .list_agent_routines(user, filter, AUTOMATION_LIST_LIMIT)
                .await
            {
                Ok(routines) => routines,
                Err(error) => return automation_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::automation::presentation::routine_window(
                    &routines,
                    filter_name,
                )),
                ..display(crate::automation::presentation::agent_routines(&routines))
            })
        }
        RoutineCommand::Show { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /routine show <routine-id>"));
            };
            let routine = match services.show_agent_routine(user, id).await {
                Ok(routine) => routine,
                Err(error) => return automation_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::automation::presentation::routine_detail_window(
                    &routine,
                    context.now,
                )),
                ..display(crate::automation::presentation::agent_routine(
                    &routine,
                    context.now,
                ))
            })
        }
        RoutineCommand::Run { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /routine run <routine-id>"));
            };
            match services.run_agent_routine_now(user, id, context.now).await {
                Ok(_) => Ok(mutated("Routine run queued.")),
                Err(error) => automation_failure(error),
            }
        }
        RoutineCommand::Runs { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /routine runs <routine-id>"));
            };
            let runs = match services
                .list_agent_runs(user, Some(id), ROUTINE_RUN_LIST_LIMIT)
                .await
            {
                Ok(runs) => runs,
                Err(error) => return automation_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::automation::presentation::agent_runs_window(
                    &id.to_string(),
                    &runs,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::automation::presentation::agent_runs(
                    &runs,
                    user.timezone,
                    context.now,
                ))
            })
        }
        RoutineCommand::ShowRun { id } => {
            let Some(id) = id.filter(|value| Uuid::parse_str(value).is_ok()) else {
                return Ok(validation("Usage: /routine runs show <run-id>"));
            };
            let run = match services.show_agent_run(user, &id).await {
                Ok(run) => run,
                Err(error) => return automation_failure(error),
            };
            Ok(display(crate::automation::presentation::agent_run(
                &run,
                user.timezone,
                context.now,
            )))
        }
        RoutineCommand::Dashboard => {
            let dashboard = match services.agent_routine_dashboard(user, context.now).await {
                Ok(dashboard) => dashboard,
                Err(error) => return automation_failure(error),
            };
            Ok(display(
                crate::automation::presentation::agent_routine_dashboard(
                    &dashboard,
                    user.timezone,
                    context.now,
                ),
            ))
        }
        RoutineCommand::SetGoal { arguments } => {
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
        RoutineCommand::SetSchedule { arguments } => {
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
        RoutineCommand::SetModel { arguments } => {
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
        RoutineCommand::SetSkill { arguments } => {
            let usage = || validation("Usage: /routine skill <routine-id> <skill-name|none>");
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
        RoutineCommand::SetPolicy { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, policy] = fields.as_slice() else {
                return Ok(validation(
                    "Usage: /routine policy <routine-id> <read_only|internal_write|external_write|destructive>",
                ));
            };
            let (Ok(id), Ok(policy)) = (
                id.parse::<AutomationId>(),
                policy.parse::<RoutineActionPolicy>(),
            ) else {
                return Ok(validation(
                    "Usage: /routine policy <routine-id> <read_only|internal_write|external_write|destructive>",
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
        RoutineCommand::SetScope { arguments } => {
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
        RoutineCommand::Pause { id } => {
            let Some(id) = id.and_then(|value| value.parse::<AutomationId>().ok()) else {
                return Ok(validation("Usage: /routine pause <routine-id>"));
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
        RoutineCommand::Resume { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let (id, resolution) = match fields.as_slice() {
                [id] => (*id, None),
                [id, resolution] => {
                    let Ok(resolution) = resolution.parse::<ResumeResolution>() else {
                        return Ok(validation(
                            "Usage: /routine resume <routine-id> [earlier|later|skip]",
                        ));
                    };
                    (*id, Some(resolution))
                }
                _ => {
                    return Ok(validation(
                        "Usage: /routine resume <routine-id> [earlier|later|skip]",
                    ));
                }
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(validation(
                    "Usage: /routine resume <routine-id> [earlier|later|skip]",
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
        RoutineCommand::Cancel { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /routine cancel <routine-id> confirm"));
            };
            let Ok(id) = id.parse::<AutomationId>() else {
                return Ok(validation("Usage: /routine cancel <routine-id> confirm"));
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
        RoutineCommand::Actions { filter } => {
            let filter_name = filter.as_deref().unwrap_or("pending");
            let active_only = match filter_name {
                "pending" => true,
                "all" => false,
                _ => return Ok(validation("Usage: /routine actions [pending|all]")),
            };
            let actions = match services
                .list_agent_actions(user, active_only, AUTOMATION_LIST_LIMIT, context.now)
                .await
            {
                Ok(actions) => actions,
                Err(error) => return agent_action_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::automation::presentation::routine_action_window(
                    &actions,
                    filter_name,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::automation::presentation::agent_actions(
                    &actions,
                    user.timezone,
                    context.now,
                ))
            })
        }
        RoutineCommand::ShowAction { id } => {
            let Some(id) = id.filter(|id| valid_uuid(id)) else {
                return Ok(validation("Usage: /routine action show <action-id>"));
            };
            let action = match services.show_agent_action(user, &id, context.now).await {
                Ok(action) => action,
                Err(error) => return agent_action_failure(error),
            };
            Ok(display(crate::automation::presentation::agent_action(
                &action,
                user.timezone,
                context.now,
            )))
        }
        RoutineCommand::DecideAction { id, approve } => {
            let usage = if approve {
                "Usage: /routine action approve <action-id>"
            } else {
                "Usage: /routine action reject <action-id>"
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
    }
}

pub(crate) const ROUTINE_RUN_LIST_LIMIT: u32 = 20;

pub(crate) fn parse_routine_schedule(arguments: &str) -> Option<(AutomationId, RecurrenceRule)> {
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

pub(crate) fn parse_routine_create(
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

pub(crate) fn routine_create_usage() -> CommandOutcome {
    validation(format!(
        "Usage: {}",
        crate::command::catalog::ROUTINE_CREATE_USAGE
    ))
}

pub(crate) fn routine_goal_usage() -> CommandOutcome {
    validation("Usage: /routine goal <routine-id> <goal>")
}

pub(crate) fn routine_schedule_usage() -> CommandOutcome {
    validation("Usage: /routine schedule <routine-id> <daily HH:MM|weekly mon,wed HH:MM>")
}

pub(crate) fn routine_model_usage() -> CommandOutcome {
    validation("Usage: /routine model <routine-id> <model-alias>")
}

pub(crate) fn routine_scope_usage() -> CommandOutcome {
    validation("Usage: /routine scope <routine-id> <all|todos[,reminders,automations]>")
}

pub(crate) fn agent_action_failure(error: AutomationError) -> Result<CommandOutcome, CommandError> {
    match error {
        AutomationError::NotFound => Ok(not_found("Routine action not found.")),
        AutomationError::AgentActionUnavailable => Ok(conflict(
            "That routine action is unavailable or was already decided.",
        )),
        other => automation_failure(other),
    }
}
