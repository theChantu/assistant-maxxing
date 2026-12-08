#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandKind {
    Docs,
    Invite,
    ApiTokenCreate,
    ApiTokens,
    ApiTokenRevoke,
    DisableUser,
    NewConversation,
    History,
    HistoryOpen,
    HistorySearch,
    HistoryExchange,
    HistoryDelete,
    HistoryExport,
    Providers,
    Models,
    ModelBrowse,
    ModelUse,
    Model,
    ModelReset,
    ModelCatalog,
    ProviderAdd,
    Setup,
    ProviderDisable,
    ModelAdd,
    ModelDefault,
    ModelDisable,
    Approvals,
    ApprovalAudit,
    ApprovalStatus,
    Approve,
    Reject,
    Reminders,
    ReminderCancel,
    ReminderSnooze,
    FollowUps,
    FollowUpCancel,
    Remember,
    Memories,
    MemoryShow,
    MemoryEdit,
    MemorySupersede,
    MemoryExpire,
    MemoryForget,
    MemoryUndo,
    MemoryWhy,
    MemoryExport,
    MemoryInference,
    TodoCreate,
    Todos,
    TodoShow,
    TodoUpdate,
    TodoComplete,
    TodoReopen,
    TodoCancel,
    ProjectCreate,
    Projects,
    ProjectShow,
    ProjectNotes,
    ProjectResume,
    ProjectCatchUp,
    ProjectRename,
    ProjectArchive,
    ProjectAttach,
    ProjectDetach,
    ProjectDashboard,
    ProjectReview,
    Skills,
    Skill,
    SkillShow,
    SkillHistory,
    SkillDiff,
    SkillRollback,
    SkillDelete,
    SkillExport,
    SkillImport,
    CalendarAdd,
    Calendars,
    CalendarRefresh,
    CalendarSync,
    CalendarRemove,
    CalendarAgenda,
    AutomationCreate,
    Automations,
    AutomationShow,
    AutomationPause,
    AutomationResume,
    AutomationCancel,
    RoutineCreate,
    Routines,
    RoutineShow,
    RoutineRun,
    RoutineRuns,
    RoutineRunShow,
    RoutineDashboard,
    RoutineGoal,
    RoutineSchedule,
    RoutineModel,
    RoutineSkill,
    RoutinePolicy,
    RoutineScope,
    RoutinePause,
    RoutineResume,
    RoutineCancel,
    RoutineActions,
    RoutineActionShow,
    RoutineActionApprove,
    RoutineActionReject,
    Timezone,
    Proactive,
    Companion,
    Today,
    TodayDelivery,
    Usage,
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ArgumentCount {
    Exactly(usize),
    AtMost(usize),
    Any,
}

impl ArgumentCount {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Exactly(0) => "exactly_0",
            Self::Exactly(_) => "exactly_n",
            Self::AtMost(1) => "at_most_1",
            Self::AtMost(_) => "at_most_n",
            Self::Any => "any",
        }
    }
}

impl ArgumentCount {
    pub(crate) const fn accepts(self, count: usize) -> bool {
        match self {
            Self::Exactly(expected) => count == expected,
            Self::AtMost(maximum) => count <= maximum,
            Self::Any => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CommandSpec {
    pub(crate) name: &'static str,
    pub(crate) usage: &'static str,
    pub(crate) kind: CommandKind,
    pub(crate) arguments: ArgumentCount,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum CompletionSource {
    CachedModels(String),
    SetupTargets,
    Providers,
    ModelAliases,
    Skills,
}

impl CommandSpec {
    pub(crate) fn completion_source(&self, preceding: &[&str]) -> Option<CompletionSource> {
        use CommandKind::*;
        if let (ModelUse, [source]) = (self.kind, preceding) {
            return Some(CompletionSource::CachedModels((*source).into()));
        }
        match (self.kind, preceding.len()) {
            (Setup, 0) => Some(CompletionSource::SetupTargets),
            (ModelBrowse | ModelUse | ProviderDisable, 0) | (ModelAdd, 1) => {
                Some(CompletionSource::Providers)
            }
            (Model | ModelDefault | ModelDisable, 0) | (RoutineModel, 1) => {
                Some(CompletionSource::ModelAliases)
            }
            (
                Skill | SkillShow | SkillHistory | SkillDiff | SkillRollback | SkillDelete
                | SkillExport,
                0,
            )
            | (RoutineSkill, 1) => Some(CompletionSource::Skills),
            _ => None,
        }
    }
}

pub(super) const ROUTINE_CREATE_USAGE: &str =
    "/routine_create <daily HH:MM|weekly mon,wed HH:MM> [actions=<policy>] [tools=<scope>] <goal>";

pub(crate) const COMMANDS: &[CommandSpec] = &[
    spec(
        "docs",
        "/docs [command]",
        CommandKind::Docs,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "invite",
        "/invite",
        CommandKind::Invite,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "api_token_create",
        "/api_token_create <label>",
        CommandKind::ApiTokenCreate,
        ArgumentCount::Any,
    ),
    spec(
        "api_tokens",
        "/api_tokens",
        CommandKind::ApiTokens,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "api_token_revoke",
        "/api_token_revoke <id> confirm",
        CommandKind::ApiTokenRevoke,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "disable",
        "/disable <telegram-user-id>",
        CommandKind::DisableUser,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "new",
        "/new",
        CommandKind::NewConversation,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "history",
        "/history",
        CommandKind::History,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "history_search",
        "/history_search [project=<id>] [from=YYYY-MM-DD] [to=YYYY-MM-DD] [phrase]",
        CommandKind::HistorySearch,
        ArgumentCount::Any,
    ),
    spec(
        "history_exchange",
        "/history_exchange <message-id>",
        CommandKind::HistoryExchange,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "history_open",
        "/history_open [conversation-id]",
        CommandKind::HistoryOpen,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "history_delete",
        "/history_delete <conversation-id|current> confirm",
        CommandKind::HistoryDelete,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "history_export",
        "/history_export [conversation-id|all]",
        CommandKind::HistoryExport,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "providers",
        "/providers",
        CommandKind::Providers,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "models",
        "/models",
        CommandKind::Models,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "model_browse",
        "/model_browse [source] [--refresh] [--tools] [page=N] [search phrase]",
        CommandKind::ModelBrowse,
        ArgumentCount::Any,
    ),
    spec(
        "model_use",
        "/model_use <source> <model-id|choice> [alias] [context=N] [output=N] [caps=text,tools,...]",
        CommandKind::ModelUse,
        ArgumentCount::Any,
    ),
    spec(
        "model",
        "/model <alias>",
        CommandKind::Model,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "model_reset",
        "/model_reset",
        CommandKind::ModelReset,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "model_catalog",
        "/model_catalog",
        CommandKind::ModelCatalog,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "setup",
        "/setup [target]",
        CommandKind::Setup,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "provider_add",
        "/provider_add <name> <kind> <base-url> [api-key-env|none]",
        CommandKind::ProviderAdd,
        ArgumentCount::AtMost(4),
    ),
    spec(
        "provider_disable",
        "/provider_disable <name>",
        CommandKind::ProviderDisable,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "model_add",
        "/model_add <alias> <provider> <model-id> <capabilities> <context> <max-output>",
        CommandKind::ModelAdd,
        ArgumentCount::AtMost(6),
    ),
    spec(
        "model_default",
        "/model_default <alias>",
        CommandKind::ModelDefault,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "model_disable",
        "/model_disable <alias>",
        CommandKind::ModelDisable,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "approvals",
        "/approvals",
        CommandKind::Approvals,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "approval_audit",
        "/approval_audit [24h|7d|30d]",
        CommandKind::ApprovalAudit,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "approval_status",
        "/approval_status [24h|7d|30d]",
        CommandKind::ApprovalStatus,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "approve",
        "/approve [approval-id]",
        CommandKind::Approve,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "reject",
        "/reject [approval-id]",
        CommandKind::Reject,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "reminders",
        "/reminders [active|all]",
        CommandKind::Reminders,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "reminder_cancel",
        "/reminder_cancel <reminder-id> confirm",
        CommandKind::ReminderCancel,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "remember",
        "/remember [project=<project-id>] <text>",
        CommandKind::Remember,
        ArgumentCount::Any,
    ),
    spec(
        "memories",
        "/memories [all|explicit|inferred]",
        CommandKind::Memories,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory_show",
        "/memory_show <id>",
        CommandKind::MemoryShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory_edit",
        "/memory_edit <id> <replacement>",
        CommandKind::MemoryEdit,
        ArgumentCount::Any,
    ),
    spec(
        "memory_supersede",
        "/memory_supersede <id> <replacement>",
        CommandKind::MemorySupersede,
        ArgumentCount::Any,
    ),
    spec(
        "memory_expire",
        "/memory_expire <id> <days|never>",
        CommandKind::MemoryExpire,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "memory_forget",
        "/memory_forget <id> confirm",
        CommandKind::MemoryForget,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "memory_undo",
        "/memory_undo <id> confirm",
        CommandKind::MemoryUndo,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "follow_ups",
        "/follow_ups",
        CommandKind::FollowUps,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "follow_up_cancel",
        "/follow_up_cancel <id>",
        CommandKind::FollowUpCancel,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory_why",
        "/memory_why",
        CommandKind::MemoryWhy,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "memory_export",
        "/memory_export [id|all]",
        CommandKind::MemoryExport,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory_inference",
        "/memory_inference [on|off]",
        CommandKind::MemoryInference,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "todo_create",
        "/todo_create <title>",
        CommandKind::TodoCreate,
        ArgumentCount::Any,
    ),
    spec(
        "todos",
        "/todos [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
        CommandKind::Todos,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "todo_show",
        "/todo_show <todo-id>",
        CommandKind::TodoShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "todo_update",
        "/todo_update <todo-id> <title|notes|priority|due_at|notification> <value>",
        CommandKind::TodoUpdate,
        ArgumentCount::Any,
    ),
    spec(
        "todo_complete",
        "/todo_complete <todo-id>",
        CommandKind::TodoComplete,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "todo_reopen",
        "/todo_reopen <todo-id>",
        CommandKind::TodoReopen,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "todo_cancel",
        "/todo_cancel <todo-id> confirm",
        CommandKind::TodoCancel,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "project_create",
        "/project_create <name>",
        CommandKind::ProjectCreate,
        ArgumentCount::Any,
    ),
    spec(
        "projects",
        "/projects [active|archived|all]",
        CommandKind::Projects,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "project_show",
        "/project_show <project-id>",
        CommandKind::ProjectShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "project_resume",
        "/project_resume <project-id>",
        CommandKind::ProjectResume,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "project_notes",
        "/project_notes <project-id>",
        CommandKind::ProjectNotes,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "project_catch_up",
        "/project_catch_up <project-id>",
        CommandKind::ProjectCatchUp,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "project_rename",
        "/project_rename <project-id> <revision> <name>",
        CommandKind::ProjectRename,
        ArgumentCount::Any,
    ),
    spec(
        "project_archive",
        "/project_archive <project-id> <revision> confirm",
        CommandKind::ProjectArchive,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "project_attach",
        "/project_attach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        CommandKind::ProjectAttach,
        ArgumentCount::AtMost(4),
    ),
    spec(
        "project_detach",
        "/project_detach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        CommandKind::ProjectDetach,
        ArgumentCount::AtMost(4),
    ),
    spec(
        "project_dashboard",
        "/project_dashboard",
        CommandKind::ProjectDashboard,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "project_review",
        "/project_review",
        CommandKind::ProjectReview,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "skills",
        "/skills",
        CommandKind::Skills,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "skill",
        "/skill <name> [request]",
        CommandKind::Skill,
        ArgumentCount::Any,
    ),
    spec(
        "skill_show",
        "/skill_show <name> [revision]",
        CommandKind::SkillShow,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "skill_history",
        "/skill_history <name>",
        CommandKind::SkillHistory,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "skill_rollback",
        "/skill_rollback <name> <revision>",
        CommandKind::SkillRollback,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "skill_diff",
        "/skill_diff <name> <from-revision> [to-revision]",
        CommandKind::SkillDiff,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "skill_delete",
        "/skill_delete <name> confirm",
        CommandKind::SkillDelete,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "skill_export",
        "/skill_export <name>",
        CommandKind::SkillExport,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "skill_import",
        "/skill_import <https-url|absolute-path> [confirm <code>]",
        CommandKind::SkillImport,
        ArgumentCount::Any,
    ),
    spec(
        "calendar_add",
        "/calendar_add <name> | <absolute-path-or-https-url>",
        CommandKind::CalendarAdd,
        ArgumentCount::Any,
    ),
    spec(
        "calendars",
        "/calendars",
        CommandKind::Calendars,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "calendar_refresh",
        "/calendar_refresh <calendar-id> <revision>",
        CommandKind::CalendarRefresh,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "calendar_sync",
        "/calendar_sync <calendar-id> <revision> <off|hourly|6h|daily>",
        CommandKind::CalendarSync,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "calendar_remove",
        "/calendar_remove <calendar-id> <revision> confirm",
        CommandKind::CalendarRemove,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "calendar_agenda",
        "/calendar_agenda [days]",
        CommandKind::CalendarAgenda,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation_create",
        "/automation_create <daily HH:MM|weekly mon,wed HH:MM> <text>",
        CommandKind::AutomationCreate,
        ArgumentCount::Any,
    ),
    spec(
        "automations",
        "/automations [active|all]",
        CommandKind::Automations,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation_show",
        "/automation_show <automation-id>",
        CommandKind::AutomationShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation_pause",
        "/automation_pause <automation-id>",
        CommandKind::AutomationPause,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation_resume",
        "/automation_resume <automation-id> [earlier|later|skip]",
        CommandKind::AutomationResume,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "automation_cancel",
        "/automation_cancel <automation-id> confirm",
        CommandKind::AutomationCancel,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "routine_create",
        ROUTINE_CREATE_USAGE,
        CommandKind::RoutineCreate,
        ArgumentCount::Any,
    ),
    spec(
        "routines",
        "/routines [active|all]",
        CommandKind::Routines,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine_show",
        "/routine_show <routine-id>",
        CommandKind::RoutineShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine_run",
        "/routine_run <routine-id>",
        CommandKind::RoutineRun,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "routine_runs",
        "/routine_runs <routine-id>",
        CommandKind::RoutineRuns,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "routine_run_show",
        "/routine_run_show <run-id>",
        CommandKind::RoutineRunShow,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "routine_dashboard",
        "/routine_dashboard",
        CommandKind::RoutineDashboard,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "routine_policy",
        "/routine_policy <routine-id> <read_only|internal_write|external_write|destructive>",
        CommandKind::RoutinePolicy,
        ArgumentCount::Exactly(2),
    ),
    spec(
        "reminder_snooze",
        "/reminder_snooze <reminder-id> <Nh|Nd>",
        CommandKind::ReminderSnooze,
        ArgumentCount::Exactly(2),
    ),
    spec(
        "routine_goal",
        "/routine_goal <routine-id> <goal>",
        CommandKind::RoutineGoal,
        ArgumentCount::Any,
    ),
    spec(
        "routine_schedule",
        "/routine_schedule <routine-id> <daily HH:MM|weekly mon,wed HH:MM>",
        CommandKind::RoutineSchedule,
        ArgumentCount::Any,
    ),
    spec(
        "routine_model",
        "/routine_model <routine-id> <model-alias>",
        CommandKind::RoutineModel,
        ArgumentCount::Exactly(2),
    ),
    spec(
        "routine_skill",
        "/routine_skill <routine-id> <skill-name|none>",
        CommandKind::RoutineSkill,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "routine_scope",
        "/routine_scope <routine-id> <all|todos[,reminders,automations]>",
        CommandKind::RoutineScope,
        ArgumentCount::Exactly(2),
    ),
    spec(
        "routine_pause",
        "/routine_pause <routine-id>",
        CommandKind::RoutinePause,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine_resume",
        "/routine_resume <routine-id> [earlier|later|skip]",
        CommandKind::RoutineResume,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "routine_cancel",
        "/routine_cancel <routine-id> confirm",
        CommandKind::RoutineCancel,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "routine_actions",
        "/routine_actions [pending|all]",
        CommandKind::RoutineActions,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine_action_show",
        "/routine_action_show <action-id>",
        CommandKind::RoutineActionShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine_action_approve",
        "/routine_action_approve <action-id>",
        CommandKind::RoutineActionApprove,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine_action_reject",
        "/routine_action_reject <action-id>",
        CommandKind::RoutineActionReject,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "timezone",
        "/timezone [iana-timezone]",
        CommandKind::Timezone,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "proactive",
        "/proactive [show|on|off|quiet <start> <end>|limit <1-3>|snooze <duration|off>]",
        CommandKind::Proactive,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "companion",
        "/companion [show|profile <balanced|warm|direct>|low_energy <hours|off>|reset]",
        CommandKind::Companion,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "today",
        "/today",
        CommandKind::Today,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "today_delivery",
        "/today_delivery [show|set daily <time>|set weekly <days> <time>|pause|resume [earlier|later|skip]|off confirm]",
        CommandKind::TodayDelivery,
        ArgumentCount::AtMost(4),
    ),
    spec(
        "usage",
        "/usage [24h|7d|30d]",
        CommandKind::Usage,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "status",
        "/status [24h|7d|30d]",
        CommandKind::Status,
        ArgumentCount::AtMost(1),
    ),
];

const fn spec(
    name: &'static str,
    usage: &'static str,
    kind: CommandKind,
    arguments: ArgumentCount,
) -> CommandSpec {
    CommandSpec {
        name,
        usage,
        kind,
        arguments,
    }
}

pub(crate) fn find(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.name == name)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{ArgumentCount, COMMANDS, CommandKind, find};

    #[test]
    fn catalog_names_are_unique_and_transport_neutral() {
        let mut names = HashSet::new();

        for command in COMMANDS {
            assert!(names.insert(command.name), "duplicate command name");
            assert!(!command.name.starts_with('/'));
            assert!(!command.name.contains('@'));
        }
    }

    #[test]
    fn routine_create_hint_includes_optional_tool_scope() {
        let command = find("routine_create").expect("routine_create should be cataloged");
        assert!(command.usage.contains("[tools=<scope>]"));
    }

    #[test]
    fn finds_command_metadata() {
        let command = find("history_export").expect("command should be cataloged");

        assert_eq!(command.kind, CommandKind::HistoryExport);
        assert_eq!(command.arguments, ArgumentCount::AtMost(1));
        assert!(command.arguments.accepts(0));
        assert!(command.arguments.accepts(1));
        assert!(!command.arguments.accepts(2));
        assert!(find("start").is_none());
    }

    #[test]
    fn argument_policies_cover_exact_and_unbounded_commands() {
        assert!(ArgumentCount::Exactly(0).accepts(0));
        assert!(!ArgumentCount::Exactly(0).accepts(1));
        assert!(ArgumentCount::Any.accepts(usize::MAX));
    }

    #[test]
    fn todo_commands_allow_free_text_without_weakening_fixed_arity_commands() {
        assert_eq!(find("todo_create").unwrap().arguments, ArgumentCount::Any);
        assert_eq!(find("todo_update").unwrap().arguments, ArgumentCount::Any);
        assert_eq!(find("todos").unwrap().arguments, ArgumentCount::AtMost(3));
        assert_eq!(
            find("todo_cancel").unwrap().arguments,
            ArgumentCount::AtMost(2)
        );
        assert_eq!(
            find("proactive").unwrap().arguments,
            ArgumentCount::AtMost(3)
        );
    }
}
