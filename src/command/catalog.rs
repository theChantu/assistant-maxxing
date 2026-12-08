use super::parser::Command;
use crate::conversation::ApprovalDecision;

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

/// The text after a command's path, as its parse function sees it.
pub(crate) struct Args<'a>(&'a str);

impl<'a> Args<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self(text.trim())
    }

    /// All of the argument text.
    pub(crate) fn text(&self) -> String {
        self.0.to_owned()
    }

    /// All of the argument text, or `None` when there is none.
    pub(crate) fn optional_text(&self) -> Option<String> {
        (!self.0.is_empty()).then(|| self.0.to_owned())
    }

    /// The first whitespace-separated argument.
    pub(crate) fn first(&self) -> Option<String> {
        self.0.split_whitespace().next().map(str::to_owned)
    }
}

/// Builds the command from its arguments. The argument count is checked before it runs.
pub(crate) type Parse = fn(&Args) -> Command;

/// Suggests values for the argument being typed, given the arguments before it.
pub(crate) type Complete = fn(&[&str]) -> Option<CompletionSource>;

#[derive(Clone, Copy)]
pub(crate) struct CommandSpec {
    pub(crate) name: &'static str,
    pub(crate) usage: &'static str,
    pub(crate) arguments: ArgumentCount,
    pub(crate) parse: Parse,
    pub(crate) completion: Option<Complete>,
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
    pub(crate) const fn with_completion(mut self, completion: Complete) -> Self {
        self.completion = Some(completion);
        self
    }

    pub(crate) fn completion_source(&self, preceding: &[&str]) -> Option<CompletionSource> {
        self.completion.and_then(|complete| complete(preceding))
    }
}

/// Suggests `source` for the argument at `index`.
fn nth(preceding: &[&str], index: usize, source: CompletionSource) -> Option<CompletionSource> {
    if preceding.len() == index {
        Some(source)
    } else {
        None
    }
}

fn complete_setup_target(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 0, CompletionSource::SetupTargets)
}

fn complete_provider(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 0, CompletionSource::Providers)
}

fn complete_provider_second(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 1, CompletionSource::Providers)
}

/// `/model use <source> <model>`: the source, then that source's cached models.
fn complete_model_use(preceding: &[&str]) -> Option<CompletionSource> {
    match preceding {
        [] => Some(CompletionSource::Providers),
        [source] => Some(CompletionSource::CachedModels((*source).into())),
        _ => None,
    }
}

fn complete_model_alias(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 0, CompletionSource::ModelAliases)
}

fn complete_model_alias_second(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 1, CompletionSource::ModelAliases)
}

fn complete_skill(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 0, CompletionSource::Skills)
}

fn complete_skill_second(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 1, CompletionSource::Skills)
}

pub(super) const ROUTINE_CREATE_USAGE: &str =
    "/routine create <daily HH:MM|weekly mon,wed HH:MM> [actions=<policy>] [tools=<scope>] <goal>";

pub(crate) const COMMANDS: &[CommandSpec] = &[
    spec(
        "docs",
        "/docs [command]",
        ArgumentCount::AtMost(MAX_PATH_WORDS),
        |args| Command::Docs { topic: args.optional_text() },
    ),
    spec(
        "invite",
        "/invite",
        ArgumentCount::Exactly(0),
        |_| Command::CreateInvite,
    ),
    spec(
        "token create",
        "/token create <label>",
        ArgumentCount::Any,
        |args| Command::CreateApiToken { label: args.text() },
    ),
    spec(
        "token",
        "/token",
        ArgumentCount::Exactly(0),
        |_| Command::ListApiTokens,
    ),
    spec(
        "token list",
        "/token list",
        ArgumentCount::Exactly(0),
        |_| Command::ListApiTokens,
    ),
    spec(
        "token revoke",
        "/token revoke <id> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::RevokeApiToken { arguments: args.text() },
    ),
    spec(
        "disable",
        "/disable <telegram-user-id>",
        ArgumentCount::AtMost(1),
        |args| Command::DisableUser { external_id: args.first() },
    ),
    spec(
        "new",
        "/new",
        ArgumentCount::Exactly(0),
        |_| Command::NewConversation,
    ),
    spec(
        "history",
        "/history",
        ArgumentCount::Exactly(0),
        |_| Command::ListHistory,
    ),
    spec(
        "history list",
        "/history list",
        ArgumentCount::Exactly(0),
        |_| Command::ListHistory,
    ),
    spec(
        "history search",
        "/history search [project=<id>] [from=YYYY-MM-DD] [to=YYYY-MM-DD] [phrase]",
        ArgumentCount::Any,
        |args| Command::SearchHistory { query: args.text() },
    ),
    spec(
        "history exchange",
        "/history exchange <message-id>",
        ArgumentCount::Exactly(1),
        |args| Command::OpenExchange { message_id: args.first() },
    ),
    spec(
        "history open",
        "/history open [conversation-id]",
        ArgumentCount::AtMost(1),
        |args| Command::OpenHistory { conversation_id: args.first() },
    ),
    spec(
        "history delete",
        "/history delete <conversation-id|current> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::DeleteHistory { arguments: args.text() },
    ),
    spec(
        "history export",
        "/history export [conversation-id|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ExportHistory { target: args.first() },
    ),
    spec(
        "provider",
        "/provider",
        ArgumentCount::Exactly(0),
        |_| Command::ListProviders,
    ),
    spec(
        "provider list",
        "/provider list",
        ArgumentCount::Exactly(0),
        |_| Command::ListProviders,
    ),
    spec(
        "model",
        "/model",
        ArgumentCount::Exactly(0),
        |_| Command::ListModels,
    ),
    spec(
        "model list",
        "/model list",
        ArgumentCount::Exactly(0),
        |_| Command::ListModels,
    ),
    spec(
        "model browse",
        "/model browse [source] [--refresh] [--tools] [page=N] [search phrase]",
        ArgumentCount::Any,
        |args| Command::BrowseModels { arguments: args.text() },
    )
    .with_completion(complete_provider),
    spec(
        "model use",
        "/model use <source> <model-id|choice> [alias] [context=N] [output=N] [caps=text,tools,...]",
        ArgumentCount::Any,
        |args| Command::UseDiscoveredModel { arguments: args.text() },
    )
    .with_completion(complete_model_use),
    spec(
        "model set",
        "/model set <alias>",
        ArgumentCount::AtMost(1),
        |args| Command::SelectModel { alias: args.first() },
    )
    .with_completion(complete_model_alias),
    spec(
        "model reset",
        "/model reset",
        ArgumentCount::Exactly(0),
        |_| Command::ResetModelSelection,
    ),
    spec(
        "model catalog",
        "/model catalog",
        ArgumentCount::Exactly(0),
        |_| Command::ListModelCatalog,
    ),
    spec(
        "setup",
        "/setup [target]",
        ArgumentCount::AtMost(1),
        |args| Command::Setup { target: args.first() },
    )
    .with_completion(complete_setup_target),
    spec(
        "provider add",
        "/provider add <name> <kind> <base-url> [api-key-env|none]",
        ArgumentCount::AtMost(4),
        |args| Command::AddProvider { arguments: args.text() },
    ),
    spec(
        "provider disable",
        "/provider disable <name>",
        ArgumentCount::AtMost(1),
        |args| Command::DisableProvider { name: args.first() },
    )
    .with_completion(complete_provider),
    spec(
        "model add",
        "/model add <alias> <provider> <model-id> <capabilities> <context> <max-output>",
        ArgumentCount::AtMost(6),
        |args| Command::AddModel { arguments: args.text() },
    )
    .with_completion(complete_provider_second),
    spec(
        "model default",
        "/model default <alias>",
        ArgumentCount::AtMost(1),
        |args| Command::SetDefaultModel { alias: args.first() },
    )
    .with_completion(complete_model_alias),
    spec(
        "model disable",
        "/model disable <alias>",
        ArgumentCount::AtMost(1),
        |args| Command::DisableModel { alias: args.first() },
    )
    .with_completion(complete_model_alias),
    spec(
        "approval",
        "/approval",
        ArgumentCount::Exactly(0),
        |_| Command::ListApprovals,
    ),
    spec(
        "approval list",
        "/approval list",
        ArgumentCount::Exactly(0),
        |_| Command::ListApprovals,
    ),
    spec(
        "approval audit",
        "/approval audit [24h|7d|30d]",
        ArgumentCount::AtMost(1),
        |args| Command::ApprovalAudit { window: args.first(), all_users: false },
    ),
    spec(
        "approval status",
        "/approval status [24h|7d|30d]",
        ArgumentCount::AtMost(1),
        |args| Command::ApprovalAudit { window: args.first(), all_users: true },
    ),
    spec(
        "approve",
        "/approve [approval-id]",
        ArgumentCount::AtMost(1),
        |args| Command::DecideApproval { approval_id: args.first(), decision: ApprovalDecision::Approve },
    ),
    spec(
        "reject",
        "/reject [approval-id]",
        ArgumentCount::AtMost(1),
        |args| Command::DecideApproval { approval_id: args.first(), decision: ApprovalDecision::Reject },
    ),
    spec(
        "reminder",
        "/reminder [active|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListReminders { filter: args.first() },
    ),
    spec(
        "reminder list",
        "/reminder list [active|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListReminders { filter: args.first() },
    ),
    spec(
        "reminder cancel",
        "/reminder cancel <reminder-id> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::CancelReminder { arguments: args.text() },
    ),
    spec(
        "remember",
        "/remember [project=<project-id>] <text>",
        ArgumentCount::Any,
        |args| Command::Remember { content: args.text() },
    ),
    spec(
        "memory",
        "/memory [all|explicit|inferred]",
        ArgumentCount::AtMost(1),
        |args| Command::ListMemories { filter: args.first() },
    ),
    spec(
        "memory list",
        "/memory list [all|explicit|inferred]",
        ArgumentCount::AtMost(1),
        |args| Command::ListMemories { filter: args.first() },
    ),
    spec(
        "memory show",
        "/memory show <id>",
        ArgumentCount::AtMost(1),
        |args| Command::ShowMemory { id: args.first() },
    ),
    spec(
        "memory edit",
        "/memory edit <id> <replacement>",
        ArgumentCount::Any,
        |args| Command::EditMemory { arguments: args.text() },
    ),
    spec(
        "memory supersede",
        "/memory supersede <id> <replacement>",
        ArgumentCount::Any,
        |args| Command::SupersedeMemory { arguments: args.text() },
    ),
    spec(
        "memory expire",
        "/memory expire <id> <days|never>",
        ArgumentCount::AtMost(2),
        |args| Command::ExpireMemory { arguments: args.text() },
    ),
    spec(
        "memory forget",
        "/memory forget <id> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::ForgetMemory { arguments: args.text() },
    ),
    spec(
        "memory undo",
        "/memory undo <id> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::UndoCorrection { arguments: args.text() },
    ),
    spec(
        "followup",
        "/followup",
        ArgumentCount::Exactly(0),
        |_| Command::ListFollowUps,
    ),
    spec(
        "followup list",
        "/followup list",
        ArgumentCount::Exactly(0),
        |_| Command::ListFollowUps,
    ),
    spec(
        "followup cancel",
        "/followup cancel <id>",
        ArgumentCount::AtMost(1),
        |args| Command::CancelFollowUp { id: args.first() },
    ),
    spec(
        "memory why",
        "/memory why",
        ArgumentCount::Exactly(0),
        |_| Command::ExplainMemories,
    ),
    spec(
        "memory export",
        "/memory export [id|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ExportMemory { target: args.first() },
    ),
    spec(
        "memory inference",
        "/memory inference [on|off]",
        ArgumentCount::AtMost(1),
        |args| Command::MemoryInference { value: args.first() },
    ),
    spec(
        "todo create",
        "/todo create <title>",
        ArgumentCount::Any,
        |args| Command::CreateTodo { title: args.text() },
    ),
    spec(
        "todo",
        "/todo [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
        ArgumentCount::AtMost(3),
        |args| Command::ListTodos { arguments: args.text() },
    ),
    spec(
        "todo list",
        "/todo list [open|completed|cancelled|all] [any|none|low|medium|high] [any|upcoming|overdue|no_due]",
        ArgumentCount::AtMost(3),
        |args| Command::ListTodos { arguments: args.text() },
    ),
    spec(
        "todo show",
        "/todo show <todo-id>",
        ArgumentCount::AtMost(1),
        |args| Command::ShowTodo { id: args.first() },
    ),
    spec(
        "todo update",
        "/todo update <todo-id> <title|notes|priority|due_at|notification> <value>",
        ArgumentCount::Any,
        |args| Command::UpdateTodo { arguments: args.text() },
    ),
    spec(
        "todo complete",
        "/todo complete <todo-id>",
        ArgumentCount::AtMost(1),
        |args| Command::CompleteTodo { id: args.first() },
    ),
    spec(
        "todo reopen",
        "/todo reopen <todo-id>",
        ArgumentCount::AtMost(1),
        |args| Command::ReopenTodo { id: args.first() },
    ),
    spec(
        "todo cancel",
        "/todo cancel <todo-id> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::CancelTodo { arguments: args.text() },
    ),
    spec(
        "project create",
        "/project create <name>",
        ArgumentCount::Any,
        |args| Command::CreateProject { name: args.text() },
    ),
    spec(
        "project",
        "/project [active|archived|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListProjects { filter: args.first() },
    ),
    spec(
        "project list",
        "/project list [active|archived|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListProjects { filter: args.first() },
    ),
    spec(
        "project show",
        "/project show <project-id>",
        ArgumentCount::AtMost(1),
        |args| Command::ShowProject { id: args.first() },
    ),
    spec(
        "project resume",
        "/project resume <project-id>",
        ArgumentCount::Exactly(1),
        |args| Command::ResumeProject { id: args.first() },
    ),
    spec(
        "project notes",
        "/project notes <project-id>",
        ArgumentCount::Exactly(1),
        |args| Command::ShowProjectNotes { id: args.first() },
    ),
    spec(
        "project catchup",
        "/project catchup <project-id>",
        ArgumentCount::Exactly(1),
        |args| Command::ShowProjectCatchUp { id: args.first() },
    ),
    spec(
        "project rename",
        "/project rename <project-id> <revision> <name>",
        ArgumentCount::Any,
        |args| Command::RenameProject { arguments: args.text() },
    ),
    spec(
        "project archive",
        "/project archive <project-id> <revision> confirm",
        ArgumentCount::AtMost(3),
        |args| Command::ArchiveProject { arguments: args.text() },
    ),
    spec(
        "project attach",
        "/project attach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        ArgumentCount::AtMost(4),
        |args| Command::AttachProjectResource { arguments: args.text() },
    ),
    spec(
        "project detach",
        "/project detach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        ArgumentCount::AtMost(4),
        |args| Command::DetachProjectResource { arguments: args.text() },
    ),
    spec(
        "project dashboard",
        "/project dashboard",
        ArgumentCount::Exactly(0),
        |_| Command::ShowProjectDashboard,
    ),
    spec(
        "project review",
        "/project review",
        ArgumentCount::Exactly(0),
        |_| Command::ShowProjectReview,
    ),
    spec(
        "skill",
        "/skill",
        ArgumentCount::Exactly(0),
        |_| Command::ListSkills,
    ),
    spec(
        "skill list",
        "/skill list",
        ArgumentCount::Exactly(0),
        |_| Command::ListSkills,
    ),
    spec(
        "skill run",
        "/skill run <name> [request]",
        ArgumentCount::Any,
        |args| Command::RunSkill { arguments: args.text() },
    )
    .with_completion(complete_skill),
    spec(
        "skill show",
        "/skill show <name> [revision]",
        ArgumentCount::AtMost(2),
        |args| Command::ShowSkill { arguments: args.text() },
    )
    .with_completion(complete_skill),
    spec(
        "skill history",
        "/skill history <name>",
        ArgumentCount::AtMost(1),
        |args| Command::SkillHistory { name: args.first() },
    )
    .with_completion(complete_skill),
    spec(
        "skill rollback",
        "/skill rollback <name> <revision>",
        ArgumentCount::AtMost(2),
        |args| Command::RollbackSkill { arguments: args.text() },
    )
    .with_completion(complete_skill),
    spec(
        "skill diff",
        "/skill diff <name> <from-revision> [to-revision]",
        ArgumentCount::AtMost(3),
        |args| Command::DiffSkill { arguments: args.text() },
    )
    .with_completion(complete_skill),
    spec(
        "skill delete",
        "/skill delete <name> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::DeleteSkill { arguments: args.text() },
    )
    .with_completion(complete_skill),
    spec(
        "skill export",
        "/skill export <name>",
        ArgumentCount::Exactly(1),
        |args| Command::ExportSkill { name: args.first() },
    )
    .with_completion(complete_skill),
    spec(
        "skill import",
        "/skill import <https-url|absolute-path> [confirm <code>]",
        ArgumentCount::Any,
        |args| Command::ImportSkill { arguments: args.text() },
    ),
    spec(
        "calendar add",
        "/calendar add <name> | <absolute-path-or-https-url>",
        ArgumentCount::Any,
        |args| Command::AddCalendar { arguments: args.text() },
    ),
    spec(
        "calendar",
        "/calendar",
        ArgumentCount::Exactly(0),
        |_| Command::ListCalendars,
    ),
    spec(
        "calendar list",
        "/calendar list",
        ArgumentCount::Exactly(0),
        |_| Command::ListCalendars,
    ),
    spec(
        "calendar refresh",
        "/calendar refresh <calendar-id> <revision>",
        ArgumentCount::AtMost(2),
        |args| Command::RefreshCalendar { arguments: args.text() },
    ),
    spec(
        "calendar sync",
        "/calendar sync <calendar-id> <revision> <off|hourly|6h|daily>",
        ArgumentCount::AtMost(3),
        |args| Command::SetCalendarSync { arguments: args.text() },
    ),
    spec(
        "calendar remove",
        "/calendar remove <calendar-id> <revision> confirm",
        ArgumentCount::AtMost(3),
        |args| Command::RemoveCalendar { arguments: args.text() },
    ),
    spec(
        "calendar agenda",
        "/calendar agenda [days]",
        ArgumentCount::AtMost(1),
        |args| Command::ShowCalendarAgenda { days: args.first() },
    ),
    spec(
        "automation create",
        "/automation create <daily HH:MM|weekly mon,wed HH:MM> <text>",
        ArgumentCount::Any,
        |args| Command::CreateAutomation { arguments: args.text() },
    ),
    spec(
        "automation",
        "/automation [active|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListAutomations { filter: args.first() },
    ),
    spec(
        "automation list",
        "/automation list [active|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListAutomations { filter: args.first() },
    ),
    spec(
        "automation show",
        "/automation show <automation-id>",
        ArgumentCount::AtMost(1),
        |args| Command::ShowAutomation { id: args.first() },
    ),
    spec(
        "automation pause",
        "/automation pause <automation-id>",
        ArgumentCount::AtMost(1),
        |args| Command::PauseAutomation { id: args.first() },
    ),
    spec(
        "automation resume",
        "/automation resume <automation-id> [earlier|later|skip]",
        ArgumentCount::AtMost(2),
        |args| Command::ResumeAutomation { arguments: args.text() },
    ),
    spec(
        "automation cancel",
        "/automation cancel <automation-id> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::CancelAutomation { arguments: args.text() },
    ),
    spec(
        "routine create",
        ROUTINE_CREATE_USAGE,
        ArgumentCount::Any,
        |args| Command::CreateRoutine { arguments: args.text() },
    ),
    spec(
        "routine",
        "/routine [active|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListRoutines { filter: args.first() },
    ),
    spec(
        "routine list",
        "/routine list [active|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListRoutines { filter: args.first() },
    ),
    spec(
        "routine show",
        "/routine show <routine-id>",
        ArgumentCount::AtMost(1),
        |args| Command::ShowRoutine { id: args.first() },
    ),
    spec(
        "routine run",
        "/routine run <routine-id>",
        ArgumentCount::Exactly(1),
        |args| Command::RunRoutine { id: args.first() },
    ),
    spec(
        "routine runs",
        "/routine runs <routine-id>",
        ArgumentCount::Exactly(1),
        |args| Command::ListRoutineRuns { id: args.first() },
    ),
    spec(
        "routine runs show",
        "/routine runs show <run-id>",
        ArgumentCount::Exactly(1),
        |args| Command::ShowRoutineRun { id: args.first() },
    ),
    spec(
        "routine dashboard",
        "/routine dashboard",
        ArgumentCount::Exactly(0),
        |_| Command::ShowRoutineDashboard,
    ),
    spec(
        "routine policy",
        "/routine policy <routine-id> <read_only|internal_write|external_write|destructive>",
        ArgumentCount::Exactly(2),
        |args| Command::SetRoutinePolicy { arguments: args.text() },
    ),
    spec(
        "reminder snooze",
        "/reminder snooze <reminder-id> <Nh|Nd>",
        ArgumentCount::Exactly(2),
        |args| Command::SnoozeReminder { arguments: args.text() },
    ),
    spec(
        "routine goal",
        "/routine goal <routine-id> <goal>",
        ArgumentCount::Any,
        |args| Command::SetRoutineGoal { arguments: args.text() },
    ),
    spec(
        "routine schedule",
        "/routine schedule <routine-id> <daily HH:MM|weekly mon,wed HH:MM>",
        ArgumentCount::Any,
        |args| Command::SetRoutineSchedule { arguments: args.text() },
    ),
    spec(
        "routine model",
        "/routine model <routine-id> <model-alias>",
        ArgumentCount::Exactly(2),
        |args| Command::SetRoutineModel { arguments: args.text() },
    )
    .with_completion(complete_model_alias_second),
    spec(
        "routine skill",
        "/routine skill <routine-id> <skill-name|none>",
        ArgumentCount::AtMost(2),
        |args| Command::SetRoutineSkill { arguments: args.text() },
    )
    .with_completion(complete_skill_second),
    spec(
        "routine scope",
        "/routine scope <routine-id> <all|todos[,reminders,automations]>",
        ArgumentCount::Exactly(2),
        |args| Command::SetRoutineScope { arguments: args.text() },
    ),
    spec(
        "routine pause",
        "/routine pause <routine-id>",
        ArgumentCount::AtMost(1),
        |args| Command::PauseRoutine { id: args.first() },
    ),
    spec(
        "routine resume",
        "/routine resume <routine-id> [earlier|later|skip]",
        ArgumentCount::AtMost(2),
        |args| Command::ResumeRoutine { arguments: args.text() },
    ),
    spec(
        "routine cancel",
        "/routine cancel <routine-id> confirm",
        ArgumentCount::AtMost(2),
        |args| Command::CancelRoutine { arguments: args.text() },
    ),
    spec(
        "routine actions",
        "/routine actions [pending|all]",
        ArgumentCount::AtMost(1),
        |args| Command::ListRoutineActions { filter: args.first() },
    ),
    spec(
        "routine action show",
        "/routine action show <action-id>",
        ArgumentCount::AtMost(1),
        |args| Command::ShowRoutineAction { id: args.first() },
    ),
    spec(
        "routine action approve",
        "/routine action approve <action-id>",
        ArgumentCount::AtMost(1),
        |args| Command::DecideRoutineAction { id: args.first(), approve: true },
    ),
    spec(
        "routine action reject",
        "/routine action reject <action-id>",
        ArgumentCount::AtMost(1),
        |args| Command::DecideRoutineAction { id: args.first(), approve: false },
    ),
    spec(
        "timezone",
        "/timezone [iana-timezone]",
        ArgumentCount::AtMost(1),
        |args| Command::Timezone { value: args.first() },
    ),
    spec(
        "proactive",
        "/proactive [show|on|off|quiet <start> <end>|limit <1-3>|snooze <duration|off>]",
        ArgumentCount::AtMost(3),
        |args| Command::Proactive { arguments: args.text() },
    ),
    spec(
        "companion",
        "/companion [show|profile <balanced|warm|direct>|low_energy <hours|off>|reset]",
        ArgumentCount::AtMost(2),
        |args| Command::Companion { arguments: args.text() },
    ),
    spec(
        "today",
        "/today",
        ArgumentCount::Exactly(0),
        |_| Command::Today,
    ),
    spec(
        "today delivery",
        "/today delivery [show|set daily <time>|set weekly <days> <time>|pause|resume [earlier|later|skip]|off confirm]",
        ArgumentCount::AtMost(4),
        |args| Command::TodayDelivery { arguments: args.text() },
    ),
    spec(
        "usage",
        "/usage [24h|7d|30d]",
        ArgumentCount::AtMost(1),
        |args| Command::Usage { window: args.first(), all_users: false },
    ),
    spec(
        "status",
        "/status [24h|7d|30d]",
        ArgumentCount::AtMost(1),
        |args| Command::Usage { window: args.first(), all_users: true },
    ),
];

const fn spec(
    name: &'static str,
    usage: &'static str,
    arguments: ArgumentCount,
    parse: Parse,
) -> CommandSpec {
    CommandSpec {
        name,
        usage,
        arguments,
        parse,
        completion: None,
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
        Args, ArgumentCount, COMMANDS, MAX_PATH_WORDS, find, in_group, index, resolve, top_level,
        usage,
    };
    use crate::command::Command;

    fn parsed(spec: &super::CommandSpec, arguments: &str) -> Command {
        (spec.parse)(&Args::new(arguments))
    }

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
                assert_eq!(parsed(list, ""), parsed(bare, ""), "{name}");
                assert_eq!(list.arguments, bare.arguments, "{name}");
            }
        }
    }

    #[test]
    fn the_longest_path_wins_and_arguments_follow_it() {
        let (spec, used) = resolve(&["routine", "runs", "show", "run-id"]).unwrap();
        assert_eq!((spec.name, used), ("routine runs show", 3));
        let (spec, used) = resolve(&["routine", "runs", "routine-id"]).unwrap();
        assert_eq!((spec.name, used), ("routine runs", 2));
        let (spec, used) = resolve(&["memory", "all"]).unwrap();
        assert_eq!((spec.name, used), ("memory", 1));
        assert_eq!(
            parsed(spec, "all"),
            Command::ListMemories {
                filter: Some("all".into())
            }
        );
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

        assert_eq!(
            parsed(command, "all"),
            Command::ExportHistory {
                target: Some("all".into())
            }
        );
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
