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
    "/routine create <daily HH:MM|weekly mon,wed HH:MM> [actions=<policy>] [tools=<scope>] <goal>";

pub(crate) const COMMANDS: &[CommandSpec] = &[
    spec(
        "docs",
        "/docs [command]",
        CommandKind::Docs,
        ArgumentCount::AtMost(MAX_PATH_WORDS),
    ),
    spec(
        "invite",
        "/invite",
        CommandKind::Invite,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "token create",
        "/token create <label>",
        CommandKind::ApiTokenCreate,
        ArgumentCount::Any,
    ),
    spec(
        "token",
        "/token",
        CommandKind::ApiTokens,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "token list",
        "/token list",
        CommandKind::ApiTokens,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "token revoke",
        "/token revoke <id> confirm",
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
        "history list",
        "/history list",
        CommandKind::History,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "history search",
        "/history search [project=<id>] [from=YYYY-MM-DD] [to=YYYY-MM-DD] [phrase]",
        CommandKind::HistorySearch,
        ArgumentCount::Any,
    ),
    spec(
        "history exchange",
        "/history exchange <message-id>",
        CommandKind::HistoryExchange,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "history open",
        "/history open [conversation-id]",
        CommandKind::HistoryOpen,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "history delete",
        "/history delete <conversation-id|current> confirm",
        CommandKind::HistoryDelete,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "history export",
        "/history export [conversation-id|all]",
        CommandKind::HistoryExport,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "provider",
        "/provider",
        CommandKind::Providers,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "provider list",
        "/provider list",
        CommandKind::Providers,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "model",
        "/model",
        CommandKind::Models,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "model list",
        "/model list",
        CommandKind::Models,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "model browse",
        "/model browse [source] [--refresh] [--tools] [page=N] [search phrase]",
        CommandKind::ModelBrowse,
        ArgumentCount::Any,
    ),
    spec(
        "model use",
        "/model use <source> <model-id|choice> [alias] [context=N] [output=N] [caps=text,tools,...]",
        CommandKind::ModelUse,
        ArgumentCount::Any,
    ),
    spec(
        "model set",
        "/model set <alias>",
        CommandKind::Model,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "model reset",
        "/model reset",
        CommandKind::ModelReset,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "model catalog",
        "/model catalog",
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
        "provider add",
        "/provider add <name> <kind> <base-url> [api-key-env|none]",
        CommandKind::ProviderAdd,
        ArgumentCount::AtMost(4),
    ),
    spec(
        "provider disable",
        "/provider disable <name>",
        CommandKind::ProviderDisable,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "model add",
        "/model add <alias> <provider> <model-id> <capabilities> <context> <max-output>",
        CommandKind::ModelAdd,
        ArgumentCount::AtMost(6),
    ),
    spec(
        "model default",
        "/model default <alias>",
        CommandKind::ModelDefault,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "model disable",
        "/model disable <alias>",
        CommandKind::ModelDisable,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "approval",
        "/approval",
        CommandKind::Approvals,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "approval list",
        "/approval list",
        CommandKind::Approvals,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "approval audit",
        "/approval audit [24h|7d|30d]",
        CommandKind::ApprovalAudit,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "approval status",
        "/approval status [24h|7d|30d]",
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
        "reminder",
        "/reminder [active|all]",
        CommandKind::Reminders,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "reminder list",
        "/reminder list [active|all]",
        CommandKind::Reminders,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "reminder cancel",
        "/reminder cancel <reminder-id> confirm",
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
        "memory",
        "/memory [all|explicit|inferred]",
        CommandKind::Memories,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory list",
        "/memory list [all|explicit|inferred]",
        CommandKind::Memories,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory show",
        "/memory show <id>",
        CommandKind::MemoryShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory edit",
        "/memory edit <id> <replacement>",
        CommandKind::MemoryEdit,
        ArgumentCount::Any,
    ),
    spec(
        "memory supersede",
        "/memory supersede <id> <replacement>",
        CommandKind::MemorySupersede,
        ArgumentCount::Any,
    ),
    spec(
        "memory expire",
        "/memory expire <id> <days|never>",
        CommandKind::MemoryExpire,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "memory forget",
        "/memory forget <id> confirm",
        CommandKind::MemoryForget,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "memory undo",
        "/memory undo <id> confirm",
        CommandKind::MemoryUndo,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "followup",
        "/followup",
        CommandKind::FollowUps,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "followup list",
        "/followup list",
        CommandKind::FollowUps,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "followup cancel",
        "/followup cancel <id>",
        CommandKind::FollowUpCancel,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory why",
        "/memory why",
        CommandKind::MemoryWhy,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "memory export",
        "/memory export [id|all]",
        CommandKind::MemoryExport,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "memory inference",
        "/memory inference [on|off]",
        CommandKind::MemoryInference,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "todo create",
        "/todo create <title>",
        CommandKind::TodoCreate,
        ArgumentCount::Any,
    ),
    spec(
        "todo",
        "/todo [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
        CommandKind::Todos,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "todo list",
        "/todo list [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
        CommandKind::Todos,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "todo show",
        "/todo show <todo-id>",
        CommandKind::TodoShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "todo update",
        "/todo update <todo-id> <title|notes|priority|due_at|notification> <value>",
        CommandKind::TodoUpdate,
        ArgumentCount::Any,
    ),
    spec(
        "todo complete",
        "/todo complete <todo-id>",
        CommandKind::TodoComplete,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "todo reopen",
        "/todo reopen <todo-id>",
        CommandKind::TodoReopen,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "todo cancel",
        "/todo cancel <todo-id> confirm",
        CommandKind::TodoCancel,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "project create",
        "/project create <name>",
        CommandKind::ProjectCreate,
        ArgumentCount::Any,
    ),
    spec(
        "project",
        "/project [active|archived|all]",
        CommandKind::Projects,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "project list",
        "/project list [active|archived|all]",
        CommandKind::Projects,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "project show",
        "/project show <project-id>",
        CommandKind::ProjectShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "project resume",
        "/project resume <project-id>",
        CommandKind::ProjectResume,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "project notes",
        "/project notes <project-id>",
        CommandKind::ProjectNotes,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "project catchup",
        "/project catchup <project-id>",
        CommandKind::ProjectCatchUp,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "project rename",
        "/project rename <project-id> <revision> <name>",
        CommandKind::ProjectRename,
        ArgumentCount::Any,
    ),
    spec(
        "project archive",
        "/project archive <project-id> <revision> confirm",
        CommandKind::ProjectArchive,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "project attach",
        "/project attach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        CommandKind::ProjectAttach,
        ArgumentCount::AtMost(4),
    ),
    spec(
        "project detach",
        "/project detach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        CommandKind::ProjectDetach,
        ArgumentCount::AtMost(4),
    ),
    spec(
        "project dashboard",
        "/project dashboard",
        CommandKind::ProjectDashboard,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "project review",
        "/project review",
        CommandKind::ProjectReview,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "skill",
        "/skill",
        CommandKind::Skills,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "skill list",
        "/skill list",
        CommandKind::Skills,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "skill run",
        "/skill run <name> [request]",
        CommandKind::Skill,
        ArgumentCount::Any,
    ),
    spec(
        "skill show",
        "/skill show <name> [revision]",
        CommandKind::SkillShow,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "skill history",
        "/skill history <name>",
        CommandKind::SkillHistory,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "skill rollback",
        "/skill rollback <name> <revision>",
        CommandKind::SkillRollback,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "skill diff",
        "/skill diff <name> <from-revision> [to-revision]",
        CommandKind::SkillDiff,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "skill delete",
        "/skill delete <name> confirm",
        CommandKind::SkillDelete,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "skill export",
        "/skill export <name>",
        CommandKind::SkillExport,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "skill import",
        "/skill import <https-url|absolute-path> [confirm <code>]",
        CommandKind::SkillImport,
        ArgumentCount::Any,
    ),
    spec(
        "calendar add",
        "/calendar add <name> | <absolute-path-or-https-url>",
        CommandKind::CalendarAdd,
        ArgumentCount::Any,
    ),
    spec(
        "calendar",
        "/calendar",
        CommandKind::Calendars,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "calendar list",
        "/calendar list",
        CommandKind::Calendars,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "calendar refresh",
        "/calendar refresh <calendar-id> <revision>",
        CommandKind::CalendarRefresh,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "calendar sync",
        "/calendar sync <calendar-id> <revision> <off|hourly|6h|daily>",
        CommandKind::CalendarSync,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "calendar remove",
        "/calendar remove <calendar-id> <revision> confirm",
        CommandKind::CalendarRemove,
        ArgumentCount::AtMost(3),
    ),
    spec(
        "calendar agenda",
        "/calendar agenda [days]",
        CommandKind::CalendarAgenda,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation create",
        "/automation create <daily HH:MM|weekly mon,wed HH:MM> <text>",
        CommandKind::AutomationCreate,
        ArgumentCount::Any,
    ),
    spec(
        "automation",
        "/automation [active|all]",
        CommandKind::Automations,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation list",
        "/automation list [active|all]",
        CommandKind::Automations,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation show",
        "/automation show <automation-id>",
        CommandKind::AutomationShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation pause",
        "/automation pause <automation-id>",
        CommandKind::AutomationPause,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "automation resume",
        "/automation resume <automation-id> [earlier|later|skip]",
        CommandKind::AutomationResume,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "automation cancel",
        "/automation cancel <automation-id> confirm",
        CommandKind::AutomationCancel,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "routine create",
        ROUTINE_CREATE_USAGE,
        CommandKind::RoutineCreate,
        ArgumentCount::Any,
    ),
    spec(
        "routine",
        "/routine [active|all]",
        CommandKind::Routines,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine list",
        "/routine list [active|all]",
        CommandKind::Routines,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine show",
        "/routine show <routine-id>",
        CommandKind::RoutineShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine run",
        "/routine run <routine-id>",
        CommandKind::RoutineRun,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "routine runs",
        "/routine runs <routine-id>",
        CommandKind::RoutineRuns,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "routine runs show",
        "/routine runs show <run-id>",
        CommandKind::RoutineRunShow,
        ArgumentCount::Exactly(1),
    ),
    spec(
        "routine dashboard",
        "/routine dashboard",
        CommandKind::RoutineDashboard,
        ArgumentCount::Exactly(0),
    ),
    spec(
        "routine policy",
        "/routine policy <routine-id> <read_only|internal_write|external_write|destructive>",
        CommandKind::RoutinePolicy,
        ArgumentCount::Exactly(2),
    ),
    spec(
        "reminder snooze",
        "/reminder snooze <reminder-id> <Nh|Nd>",
        CommandKind::ReminderSnooze,
        ArgumentCount::Exactly(2),
    ),
    spec(
        "routine goal",
        "/routine goal <routine-id> <goal>",
        CommandKind::RoutineGoal,
        ArgumentCount::Any,
    ),
    spec(
        "routine schedule",
        "/routine schedule <routine-id> <daily HH:MM|weekly mon,wed HH:MM>",
        CommandKind::RoutineSchedule,
        ArgumentCount::Any,
    ),
    spec(
        "routine model",
        "/routine model <routine-id> <model-alias>",
        CommandKind::RoutineModel,
        ArgumentCount::Exactly(2),
    ),
    spec(
        "routine skill",
        "/routine skill <routine-id> <skill-name|none>",
        CommandKind::RoutineSkill,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "routine scope",
        "/routine scope <routine-id> <all|todos[,reminders,automations]>",
        CommandKind::RoutineScope,
        ArgumentCount::Exactly(2),
    ),
    spec(
        "routine pause",
        "/routine pause <routine-id>",
        CommandKind::RoutinePause,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine resume",
        "/routine resume <routine-id> [earlier|later|skip]",
        CommandKind::RoutineResume,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "routine cancel",
        "/routine cancel <routine-id> confirm",
        CommandKind::RoutineCancel,
        ArgumentCount::AtMost(2),
    ),
    spec(
        "routine actions",
        "/routine actions [pending|all]",
        CommandKind::RoutineActions,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine action show",
        "/routine action show <action-id>",
        CommandKind::RoutineActionShow,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine action approve",
        "/routine action approve <action-id>",
        CommandKind::RoutineActionApprove,
        ArgumentCount::AtMost(1),
    ),
    spec(
        "routine action reject",
        "/routine action reject <action-id>",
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
        "today delivery",
        "/today delivery [show|set daily <time>|set weekly <days> <time>|pause|resume [earlier|later|skip]|off confirm]",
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

/// Commands are a single word (`/new`) or a group and an action path (`/memory show`,
/// `/routine action approve`). A bare group such as `/memory` lists its items.
pub(crate) const MAX_PATH_WORDS: usize = 3;

pub(crate) fn find(name: &str) -> Option<&'static CommandSpec> {
    COMMANDS.iter().find(|spec| spec.name == name)
}

/// The longest command path at the start of `words`, and how many words it used.
pub(crate) fn resolve(words: &[&str]) -> Option<(&'static CommandSpec, usize)> {
    (1..=MAX_PATH_WORDS.min(words.len()))
        .rev()
        .find_map(|used| find(&words[..used].join(" ")).map(|spec| (spec, used)))
}

impl CommandSpec {
    /// The first word: the group, or the whole name of a single-word command.
    pub(crate) fn group(&self) -> &'static str {
        self.name.split(' ').next().unwrap_or(self.name)
    }
}

/// Every command in a group, in catalog order.
pub(crate) fn in_group(group: &str) -> impl Iterator<Item = &'static CommandSpec> + '_ {
    COMMANDS.iter().filter(move |spec| spec.group() == group)
}

/// Usage for `/docs <topic>`: one command's usage, or every usage in a group.
pub(crate) fn usage(topic: &str) -> Option<String> {
    let topic = topic
        .trim_start_matches('/')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let specs = if topic.contains(' ') {
        find(&topic).into_iter().collect::<Vec<_>>()
    } else {
        in_group(&topic).collect()
    };
    match specs.as_slice() {
        [] => None,
        [spec] => Some(format!("Usage: {}", spec.usage)),
        specs => Some(format!(
            "/{topic} commands:\n{}",
            specs
                .iter()
                .map(|spec| spec.usage)
                .collect::<Vec<_>>()
                .join("\n")
        )),
    }
}

/// The `/docs` index: single commands on one line, then each group with its actions.
pub(crate) fn index() -> String {
    let mut single = Vec::new();
    let mut groups = Vec::new();
    for name in top_level() {
        let actions = in_group(name)
            .filter_map(|spec| spec.name.split_once(' ').map(|(_, action)| action))
            .filter(|action| *action != "list")
            .collect::<Vec<_>>();
        if actions.is_empty() {
            single.push(format!("/{name}"));
        } else {
            groups.push(format!("/{name}: {}", actions.join(", ")));
        }
    }
    format!("{}\n\n{}", single.join("  "), groups.join("\n"))
}

/// The distinct first words, in catalog order.
pub(crate) fn top_level() -> Vec<&'static str> {
    let mut names = Vec::new();
    for spec in COMMANDS {
        if !names.contains(&spec.group()) {
            names.push(spec.group());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{
        ArgumentCount, COMMANDS, CommandKind, MAX_PATH_WORDS, find, in_group, index, resolve,
        top_level, usage,
    };

    #[test]
    fn catalog_names_are_unique_and_transport_neutral() {
        let mut names = HashSet::new();

        for command in COMMANDS {
            assert!(names.insert(command.name), "duplicate command name");
            assert!(!command.name.starts_with('/'));
            assert!(!command.name.contains('@'));
            assert!(command.name.split(' ').count() <= MAX_PATH_WORDS);
            assert!(
                command.usage == format!("/{}", command.name)
                    || command.usage.starts_with(&format!("/{} ", command.name)),
                "usage {} should start with /{}",
                command.usage,
                command.name
            );
        }
    }

    #[test]
    fn every_first_word_is_a_valid_telegram_command() {
        for name in top_level() {
            assert!((1..=32).contains(&name.len()), "{name}");
            assert!(
                name.chars()
                    .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit()),
                "{name}"
            );
        }
    }

    #[test]
    fn every_group_lists_its_items_when_used_bare_and_with_list() {
        for name in top_level() {
            if in_group(name).nth(1).is_none() {
                continue;
            }
            let bare = find(name).unwrap_or_else(|| panic!("/{name} should work bare"));
            if let Some(list) = find(&format!("{name} list")) {
                assert_eq!(list.kind, bare.kind, "{name}");
                assert_eq!(list.arguments, bare.arguments, "{name}");
            }
        }
    }

    #[test]
    fn the_longest_path_wins_and_arguments_follow_it() {
        let (spec, used) = resolve(&["routine", "runs", "show", "run-id"]).unwrap();
        assert_eq!((spec.kind, used), (CommandKind::RoutineRunShow, 3));
        let (spec, used) = resolve(&["routine", "runs", "routine-id"]).unwrap();
        assert_eq!((spec.kind, used), (CommandKind::RoutineRuns, 2));
        let (spec, used) = resolve(&["memory", "all"]).unwrap();
        assert_eq!((spec.kind, used), (CommandKind::Memories, 1));
        assert!(resolve(&["memory_show", "id"]).is_none());
    }

    #[test]
    fn docs_list_groups_and_explain_one_command_or_group() {
        let index = index();
        assert!(index.starts_with("/docs  /invite"));
        assert!(index.contains(
            "\n/memory: show, edit, supersede, expire, forget, undo, why, export, inference\n"
        ));
        assert!(!index.contains("memory list"));
        assert_eq!(usage("memory show").unwrap(), "Usage: /memory show <id>");
        assert_eq!(usage("/new").unwrap(), "Usage: /new");
        let followups = usage("followup").unwrap();
        assert_eq!(
            followups,
            "/followup commands:\n/followup\n/followup list\n/followup cancel <id>"
        );
        assert!(usage("memory nonsense").is_none());
    }

    #[test]
    fn routine_create_hint_includes_optional_tool_scope() {
        let command = find("routine create").expect("routine create should be cataloged");
        assert!(command.usage.contains("[tools=<scope>]"));
    }

    #[test]
    fn finds_command_metadata() {
        let command = find("history export").expect("command should be cataloged");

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
        assert_eq!(find("todo create").unwrap().arguments, ArgumentCount::Any);
        assert_eq!(find("todo update").unwrap().arguments, ArgumentCount::Any);
        assert_eq!(find("todo").unwrap().arguments, ArgumentCount::AtMost(3));
        assert_eq!(
            find("todo cancel").unwrap().arguments,
            ArgumentCount::AtMost(2)
        );
        assert_eq!(
            find("proactive").unwrap().arguments,
            ArgumentCount::AtMost(3)
        );
    }
}
