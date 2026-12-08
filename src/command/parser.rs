use std::fmt;

use crate::conversation::ApprovalDecision;

use super::catalog::{CommandKind, resolve};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParsedInput {
    Command(Command),
    Text(Command),
    UnknownCommand,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Command {
    Docs {
        topic: Option<String>,
    },
    CreateInvite,
    CreateApiToken {
        label: String,
    },
    ListApiTokens,
    RevokeApiToken {
        arguments: String,
    },
    DisableUser {
        external_id: Option<String>,
    },
    NewConversation,
    ListHistory,
    OpenHistory {
        conversation_id: Option<String>,
    },
    SearchHistory {
        query: String,
    },
    OpenExchange {
        message_id: Option<String>,
    },
    DeleteHistory {
        arguments: String,
    },
    ExportHistory {
        target: Option<String>,
    },
    ListProviders,
    ListModels,
    BrowseModels {
        arguments: String,
    },
    UseDiscoveredModel {
        arguments: String,
    },
    SelectModel {
        alias: Option<String>,
    },
    ResetModelSelection,
    ListModelCatalog,
    AddProvider {
        arguments: String,
    },
    DisableProvider {
        name: Option<String>,
    },
    Setup {
        target: Option<String>,
    },
    AddModel {
        arguments: String,
    },
    SetDefaultModel {
        alias: Option<String>,
    },
    DisableModel {
        alias: Option<String>,
    },
    ListApprovals,
    ApprovalAudit {
        window: Option<String>,
        all_users: bool,
    },
    DecideApproval {
        approval_id: Option<String>,
        decision: ApprovalDecision,
    },
    ListReminders {
        filter: Option<String>,
    },
    CancelReminder {
        arguments: String,
    },
    SnoozeReminder {
        arguments: String,
    },
    Remember {
        content: String,
    },
    ListMemories {
        filter: Option<String>,
    },
    ShowMemory {
        id: Option<String>,
    },
    EditMemory {
        arguments: String,
    },
    SupersedeMemory {
        arguments: String,
    },
    ExpireMemory {
        arguments: String,
    },
    UndoCorrection {
        arguments: String,
    },
    ExplainMemories,
    ListFollowUps,
    CancelFollowUp {
        id: Option<String>,
    },
    ForgetMemory {
        arguments: String,
    },
    ExportMemory {
        target: Option<String>,
    },
    MemoryInference {
        value: Option<String>,
    },
    CreateTodo {
        title: String,
    },
    ListTodos {
        arguments: String,
    },
    ShowTodo {
        id: Option<String>,
    },
    UpdateTodo {
        arguments: String,
    },
    CompleteTodo {
        id: Option<String>,
    },
    ReopenTodo {
        id: Option<String>,
    },
    CancelTodo {
        arguments: String,
    },
    CreateProject {
        name: String,
    },
    ListProjects {
        filter: Option<String>,
    },
    ShowProjectNotes {
        id: Option<String>,
    },
    ResumeProject {
        id: Option<String>,
    },
    ShowProjectCatchUp {
        id: Option<String>,
    },
    ShowProject {
        id: Option<String>,
    },
    RenameProject {
        arguments: String,
    },
    ArchiveProject {
        arguments: String,
    },
    AttachProjectResource {
        arguments: String,
    },
    DetachProjectResource {
        arguments: String,
    },
    ShowProjectDashboard,
    ShowProjectReview,
    ListSkills,
    RunSkill {
        arguments: String,
    },
    ShowSkill {
        arguments: String,
    },
    SkillHistory {
        name: Option<String>,
    },
    DiffSkill {
        arguments: String,
    },
    RollbackSkill {
        arguments: String,
    },
    DeleteSkill {
        arguments: String,
    },
    ExportSkill {
        name: Option<String>,
    },
    ImportSkill {
        arguments: String,
    },
    AddCalendar {
        arguments: String,
    },
    ListCalendars,
    RefreshCalendar {
        arguments: String,
    },
    SetCalendarSync {
        arguments: String,
    },
    RemoveCalendar {
        arguments: String,
    },
    ShowCalendarAgenda {
        days: Option<String>,
    },
    CreateAutomation {
        arguments: String,
    },
    ListAutomations {
        filter: Option<String>,
    },
    ShowAutomation {
        id: Option<String>,
    },
    PauseAutomation {
        id: Option<String>,
    },
    ResumeAutomation {
        arguments: String,
    },
    CancelAutomation {
        arguments: String,
    },
    CreateRoutine {
        arguments: String,
    },
    ListRoutines {
        filter: Option<String>,
    },
    ShowRoutine {
        id: Option<String>,
    },
    RunRoutine {
        id: Option<String>,
    },
    ListRoutineRuns {
        id: Option<String>,
    },
    ShowRoutineRun {
        id: Option<String>,
    },
    ShowRoutineDashboard,
    SetRoutineGoal {
        arguments: String,
    },
    SetRoutineSchedule {
        arguments: String,
    },
    SetRoutineModel {
        arguments: String,
    },
    SetRoutineSkill {
        arguments: String,
    },
    SetRoutinePolicy {
        arguments: String,
    },
    SetRoutineScope {
        arguments: String,
    },
    PauseRoutine {
        id: Option<String>,
    },
    ResumeRoutine {
        arguments: String,
    },
    CancelRoutine {
        arguments: String,
    },
    ListRoutineActions {
        filter: Option<String>,
    },
    ShowRoutineAction {
        id: Option<String>,
    },
    DecideRoutineAction {
        id: Option<String>,
        approve: bool,
    },
    Timezone {
        value: Option<String>,
    },
    Proactive {
        arguments: String,
    },
    Companion {
        arguments: String,
    },
    Today,
    TodayDelivery {
        arguments: String,
    },
    Usage {
        window: Option<String>,
        all_users: bool,
    },
    SubmitText {
        content: String,
    },
}

impl fmt::Debug for Command {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::CreateInvite => "CreateInvite",
            Self::CreateApiToken { .. } => "CreateApiToken",
            Self::ListApiTokens => "ListApiTokens",
            Self::RevokeApiToken { .. } => "RevokeApiToken",
            Self::DisableUser { .. } => "DisableUser",
            Self::NewConversation => "NewConversation",
            Self::ListHistory => "ListHistory",
            Self::OpenHistory { .. } => "OpenHistory",
            Self::SearchHistory { .. } => "SearchHistory",
            Self::OpenExchange { .. } => "OpenExchange",
            Self::DeleteHistory { .. } => "DeleteHistory",
            Self::ExportHistory { .. } => "ExportHistory",
            Self::ListProviders => "ListProviders",
            Self::Docs { .. } => "Docs",
            Self::ListModels => "ListModels",
            Self::BrowseModels { .. } => "BrowseModels",
            Self::UseDiscoveredModel { .. } => "UseDiscoveredModel",
            Self::SelectModel { .. } => "SelectModel",
            Self::ResetModelSelection => "ResetModelSelection",
            Self::ListModelCatalog => "ListModelCatalog",
            Self::AddProvider { .. } => "AddProvider",
            Self::DisableProvider { .. } => "DisableProvider",
            Self::Setup { .. } => "Setup",
            Self::AddModel { .. } => "AddModel",
            Self::SetDefaultModel { .. } => "SetDefaultModel",
            Self::DisableModel { .. } => "DisableModel",
            Self::ListApprovals => "ListApprovals",
            Self::ApprovalAudit { .. } => "ApprovalAudit",
            Self::DecideApproval { .. } => "DecideApproval",
            Self::ListReminders { .. } => "ListReminders",
            Self::CancelReminder { .. } => "CancelReminder",
            Self::SnoozeReminder { .. } => "SnoozeReminder",
            Self::Remember { .. } => "Remember",
            Self::ListMemories { .. } => "ListMemories",
            Self::ShowMemory { .. } => "ShowMemory",
            Self::EditMemory { .. } => "EditMemory",
            Self::SupersedeMemory { .. } => "SupersedeMemory",
            Self::ExpireMemory { .. } => "ExpireMemory",
            Self::ForgetMemory { .. } => "ForgetMemory",
            Self::UndoCorrection { .. } => "UndoCorrection",
            Self::ExplainMemories => "ExplainMemories",
            Self::ListFollowUps => "ListFollowUps",
            Self::CancelFollowUp { .. } => "CancelFollowUp",
            Self::ExportMemory { .. } => "ExportMemory",
            Self::MemoryInference { .. } => "MemoryInference",
            Self::CreateTodo { .. } => "CreateTodo",
            Self::ListTodos { .. } => "ListTodos",
            Self::ShowTodo { .. } => "ShowTodo",
            Self::UpdateTodo { .. } => "UpdateTodo",
            Self::CompleteTodo { .. } => "CompleteTodo",
            Self::ReopenTodo { .. } => "ReopenTodo",
            Self::CancelTodo { .. } => "CancelTodo",
            Self::CreateProject { .. } => "CreateProject",
            Self::ListProjects { .. } => "ListProjects",
            Self::ShowProject { .. } => "ShowProject",
            Self::ShowProjectNotes { .. } => "ShowProjectNotes",
            Self::ResumeProject { .. } => "ResumeProject",
            Self::ShowProjectCatchUp { .. } => "ShowProjectCatchUp",
            Self::RenameProject { .. } => "RenameProject",
            Self::ArchiveProject { .. } => "ArchiveProject",
            Self::AttachProjectResource { .. } => "AttachProjectResource",
            Self::DetachProjectResource { .. } => "DetachProjectResource",
            Self::ShowProjectDashboard => "ShowProjectDashboard",
            Self::ShowProjectReview => "ShowProjectReview",
            Self::ListSkills => "ListSkills",
            Self::RunSkill { .. } => "RunSkill",
            Self::ShowSkill { .. } => "ShowSkill",
            Self::SkillHistory { .. } => "SkillHistory",
            Self::RollbackSkill { .. } => "RollbackSkill",
            Self::DeleteSkill { .. } => "DeleteSkill",
            Self::DiffSkill { .. } => "DiffSkill",
            Self::ExportSkill { .. } => "ExportSkill",
            Self::ImportSkill { .. } => "ImportSkill",
            Self::AddCalendar { .. } => "AddCalendar",
            Self::ListCalendars => "ListCalendars",
            Self::RefreshCalendar { .. } => "RefreshCalendar",
            Self::SetCalendarSync { .. } => "SetCalendarSync",
            Self::RemoveCalendar { .. } => "RemoveCalendar",
            Self::ShowCalendarAgenda { .. } => "ShowCalendarAgenda",
            Self::CreateAutomation { .. } => "CreateAutomation",
            Self::ListAutomations { .. } => "ListAutomations",
            Self::ShowAutomation { .. } => "ShowAutomation",
            Self::PauseAutomation { .. } => "PauseAutomation",
            Self::ResumeAutomation { .. } => "ResumeAutomation",
            Self::CancelAutomation { .. } => "CancelAutomation",
            Self::CreateRoutine { .. } => "CreateRoutine",
            Self::ListRoutines { .. } => "ListRoutines",
            Self::ShowRoutine { .. } => "ShowRoutine",
            Self::RunRoutine { .. } => "RunRoutine",
            Self::ListRoutineRuns { .. } => "ListRoutineRuns",
            Self::ShowRoutineRun { .. } => "ShowRoutineRun",
            Self::ShowRoutineDashboard => "ShowRoutineDashboard",
            Self::SetRoutineGoal { .. } => "SetRoutineGoal",
            Self::SetRoutineSchedule { .. } => "SetRoutineSchedule",
            Self::SetRoutineModel { .. } => "SetRoutineModel",
            Self::SetRoutineSkill { .. } => "SetRoutineSkill",
            Self::SetRoutinePolicy { .. } => "SetRoutinePolicy",
            Self::SetRoutineScope { .. } => "SetRoutineScope",
            Self::PauseRoutine { .. } => "PauseRoutine",
            Self::ResumeRoutine { .. } => "ResumeRoutine",
            Self::CancelRoutine { .. } => "CancelRoutine",
            Self::ListRoutineActions { .. } => "ListRoutineActions",
            Self::ShowRoutineAction { .. } => "ShowRoutineAction",
            Self::DecideRoutineAction { .. } => "DecideRoutineAction",
            Self::Timezone { .. } => "Timezone",
            Self::Proactive { .. } => "Proactive",
            Self::Companion { .. } => "Companion",
            Self::Today => "Today",
            Self::TodayDelivery { .. } => "TodayDelivery",
            Self::Usage { .. } => "Usage",
            Self::SubmitText { .. } => "SubmitText",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommandClass {
    Read,
    Turn,
    Mutation,
}

impl CommandClass {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Turn => "turn",
            Self::Mutation => "mutation",
        }
    }
}

impl Command {
    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::SubmitText { .. } | Self::RunSkill { .. } => CommandClass::Turn,
            Self::ListApiTokens
            | Self::ListHistory
            | Self::ExportHistory { .. }
            | Self::ListProviders
            | Self::Docs { .. }
            | Self::Setup { .. }
            | Self::BrowseModels { .. }
            | Self::ListModels
            | Self::ListModelCatalog
            | Self::ListApprovals
            | Self::ApprovalAudit { .. }
            | Self::ListReminders { .. }
            | Self::ListMemories { .. }
            | Self::ShowMemory { .. }
            | Self::ExplainMemories
            | Self::ListFollowUps
            | Self::ExportMemory { .. }
            | Self::MemoryInference { value: None }
            | Self::ListTodos { .. }
            | Self::ShowTodo { .. }
            | Self::ListProjects { .. }
            | Self::ShowProject { .. }
            | Self::ShowProjectNotes { .. }
            | Self::ShowProjectCatchUp { .. }
            | Self::OpenExchange { .. }
            | Self::ShowProjectDashboard
            | Self::ShowProjectReview
            | Self::ListSkills
            | Self::ShowSkill { .. }
            | Self::SkillHistory { .. }
            | Self::ExportSkill { .. }
            | Self::DiffSkill { .. }
            | Self::ListCalendars
            | Self::ShowCalendarAgenda { .. }
            | Self::ListAutomations { .. }
            | Self::ShowAutomation { .. }
            | Self::ListRoutines { .. }
            | Self::ShowRoutine { .. }
            | Self::ListRoutineRuns { .. }
            | Self::ShowRoutineRun { .. }
            | Self::ShowRoutineDashboard
            | Self::ListRoutineActions { .. }
            | Self::ShowRoutineAction { .. }
            | Self::Timezone { value: None } => CommandClass::Read,
            Self::Today | Self::Usage { .. } => CommandClass::Read,
            Self::TodayDelivery { arguments }
                if arguments.is_empty() || arguments.as_str() == "show" =>
            {
                CommandClass::Read
            }
            Self::Proactive { arguments }
                if arguments.is_empty() || arguments.as_str() == "show" =>
            {
                CommandClass::Read
            }
            Self::Companion { arguments }
                if arguments.is_empty() || arguments.as_str() == "show" =>
            {
                CommandClass::Read
            }
            _ => CommandClass::Mutation,
        }
    }
}

/// The text after the first `count` whitespace-separated words, with its spacing kept.
fn after_words(text: &str, count: usize) -> &str {
    let mut rest = text;
    for _ in 0..count {
        rest = rest.trim_start();
        rest = &rest[rest.find(char::is_whitespace).unwrap_or(rest.len())..];
    }
    rest.trim()
}

pub(crate) fn parse(input: &str) -> ParsedInput {
    let trimmed = input.trim();
    if !trimmed.starts_with('/') {
        return ParsedInput::Text(Command::SubmitText {
            content: input.to_owned(),
        });
    }

    let words = trimmed[1..].split_whitespace().collect::<Vec<_>>();
    if words.first().is_none_or(|word| word.contains('@')) {
        return ParsedInput::UnknownCommand;
    }
    let Some((spec, used)) = resolve(&words) else {
        return ParsedInput::UnknownCommand;
    };
    let arguments = after_words(&trimmed[1..], used);
    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    if !spec.arguments.accepts(fields.len()) {
        // A known command or group with arguments it doesn't take: show how to use it.
        return ParsedInput::Command(Command::Docs {
            topic: Some(spec.name.to_owned()),
        });
    }
    let first = fields.first().map(|value| (*value).to_owned());

    let command = match spec.kind {
        CommandKind::Invite => Command::CreateInvite,
        CommandKind::ApiTokenCreate => Command::CreateApiToken {
            label: arguments.to_owned(),
        },
        CommandKind::ApiTokens => Command::ListApiTokens,
        CommandKind::ApiTokenRevoke => Command::RevokeApiToken {
            arguments: arguments.to_owned(),
        },
        CommandKind::DisableUser => Command::DisableUser { external_id: first },
        CommandKind::NewConversation => Command::NewConversation,
        CommandKind::History => Command::ListHistory,
        CommandKind::HistorySearch => Command::SearchHistory {
            query: arguments.to_owned(),
        },
        CommandKind::HistoryExchange => Command::OpenExchange { message_id: first },
        CommandKind::HistoryOpen => Command::OpenHistory {
            conversation_id: first,
        },
        CommandKind::HistoryDelete => Command::DeleteHistory {
            arguments: arguments.to_owned(),
        },
        CommandKind::HistoryExport => Command::ExportHistory { target: first },
        CommandKind::Providers => Command::ListProviders,
        CommandKind::Models => Command::ListModels,
        CommandKind::ModelBrowse => Command::BrowseModels {
            arguments: arguments.to_owned(),
        },
        CommandKind::ModelUse => Command::UseDiscoveredModel {
            arguments: arguments.to_owned(),
        },
        CommandKind::Model => Command::SelectModel { alias: first },
        CommandKind::ModelReset => Command::ResetModelSelection,
        CommandKind::ModelCatalog => Command::ListModelCatalog,
        CommandKind::ProviderAdd => Command::AddProvider {
            arguments: arguments.to_owned(),
        },
        CommandKind::ProviderDisable => Command::DisableProvider { name: first },
        CommandKind::Docs => Command::Docs {
            topic: (!arguments.is_empty()).then(|| arguments.to_owned()),
        },
        CommandKind::Setup => Command::Setup { target: first },
        CommandKind::ModelAdd => Command::AddModel {
            arguments: arguments.to_owned(),
        },
        CommandKind::ModelDefault => Command::SetDefaultModel { alias: first },
        CommandKind::ModelDisable => Command::DisableModel { alias: first },
        CommandKind::Approvals => Command::ListApprovals,
        CommandKind::ApprovalAudit => Command::ApprovalAudit {
            window: first,
            all_users: false,
        },
        CommandKind::ApprovalStatus => Command::ApprovalAudit {
            window: first,
            all_users: true,
        },
        CommandKind::Approve => Command::DecideApproval {
            approval_id: first,
            decision: ApprovalDecision::Approve,
        },
        CommandKind::Reject => Command::DecideApproval {
            approval_id: first,
            decision: ApprovalDecision::Reject,
        },
        CommandKind::Reminders => Command::ListReminders { filter: first },
        CommandKind::ReminderCancel => Command::CancelReminder {
            arguments: arguments.to_owned(),
        },
        CommandKind::ReminderSnooze => Command::SnoozeReminder {
            arguments: arguments.to_owned(),
        },
        CommandKind::Remember => Command::Remember {
            content: arguments.to_owned(),
        },
        CommandKind::Memories => Command::ListMemories { filter: first },
        CommandKind::MemoryShow => Command::ShowMemory { id: first },
        CommandKind::MemoryEdit => Command::EditMemory {
            arguments: arguments.to_owned(),
        },
        CommandKind::MemorySupersede => Command::SupersedeMemory {
            arguments: arguments.to_owned(),
        },
        CommandKind::MemoryExpire => Command::ExpireMemory {
            arguments: arguments.to_owned(),
        },
        CommandKind::MemoryForget => Command::ForgetMemory {
            arguments: arguments.to_owned(),
        },
        CommandKind::MemoryUndo => Command::UndoCorrection {
            arguments: arguments.to_owned(),
        },
        CommandKind::MemoryWhy => Command::ExplainMemories,
        CommandKind::FollowUps => Command::ListFollowUps,
        CommandKind::FollowUpCancel => Command::CancelFollowUp { id: first },
        CommandKind::MemoryExport => Command::ExportMemory { target: first },
        CommandKind::MemoryInference => Command::MemoryInference { value: first },
        CommandKind::TodoCreate => Command::CreateTodo {
            title: arguments.to_owned(),
        },
        CommandKind::Todos => Command::ListTodos {
            arguments: arguments.to_owned(),
        },
        CommandKind::TodoShow => Command::ShowTodo { id: first },
        CommandKind::TodoUpdate => Command::UpdateTodo {
            arguments: arguments.to_owned(),
        },
        CommandKind::TodoComplete => Command::CompleteTodo { id: first },
        CommandKind::TodoReopen => Command::ReopenTodo { id: first },
        CommandKind::TodoCancel => Command::CancelTodo {
            arguments: arguments.to_owned(),
        },
        CommandKind::ProjectCreate => Command::CreateProject {
            name: arguments.to_owned(),
        },
        CommandKind::Projects => Command::ListProjects { filter: first },
        CommandKind::ProjectShow => Command::ShowProject { id: first },
        CommandKind::ProjectNotes => Command::ShowProjectNotes { id: first },
        CommandKind::ProjectResume => Command::ResumeProject { id: first },
        CommandKind::ProjectCatchUp => Command::ShowProjectCatchUp { id: first },
        CommandKind::ProjectRename => Command::RenameProject {
            arguments: arguments.to_owned(),
        },
        CommandKind::ProjectArchive => Command::ArchiveProject {
            arguments: arguments.to_owned(),
        },
        CommandKind::ProjectAttach => Command::AttachProjectResource {
            arguments: arguments.to_owned(),
        },
        CommandKind::ProjectDetach => Command::DetachProjectResource {
            arguments: arguments.to_owned(),
        },
        CommandKind::ProjectDashboard => Command::ShowProjectDashboard,
        CommandKind::ProjectReview => Command::ShowProjectReview,
        CommandKind::Skills => Command::ListSkills,
        CommandKind::Skill => Command::RunSkill {
            arguments: arguments.to_owned(),
        },
        CommandKind::SkillShow => Command::ShowSkill {
            arguments: arguments.to_owned(),
        },
        CommandKind::SkillHistory => Command::SkillHistory { name: first },
        CommandKind::SkillDiff => Command::DiffSkill {
            arguments: arguments.to_owned(),
        },
        CommandKind::SkillRollback => Command::RollbackSkill {
            arguments: arguments.to_owned(),
        },
        CommandKind::SkillDelete => Command::DeleteSkill {
            arguments: arguments.to_owned(),
        },
        CommandKind::SkillExport => Command::ExportSkill { name: first },
        CommandKind::SkillImport => Command::ImportSkill {
            arguments: arguments.to_owned(),
        },
        CommandKind::CalendarAdd => Command::AddCalendar {
            arguments: arguments.to_owned(),
        },
        CommandKind::Calendars => Command::ListCalendars,
        CommandKind::CalendarRefresh => Command::RefreshCalendar {
            arguments: arguments.to_owned(),
        },
        CommandKind::CalendarSync => Command::SetCalendarSync {
            arguments: arguments.to_owned(),
        },
        CommandKind::CalendarRemove => Command::RemoveCalendar {
            arguments: arguments.to_owned(),
        },
        CommandKind::CalendarAgenda => Command::ShowCalendarAgenda { days: first },
        CommandKind::AutomationCreate => Command::CreateAutomation {
            arguments: arguments.to_owned(),
        },
        CommandKind::Automations => Command::ListAutomations { filter: first },
        CommandKind::AutomationShow => Command::ShowAutomation { id: first },
        CommandKind::AutomationPause => Command::PauseAutomation { id: first },
        CommandKind::AutomationResume => Command::ResumeAutomation {
            arguments: arguments.to_owned(),
        },
        CommandKind::AutomationCancel => Command::CancelAutomation {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutineCreate => Command::CreateRoutine {
            arguments: arguments.to_owned(),
        },
        CommandKind::Routines => Command::ListRoutines { filter: first },
        CommandKind::RoutineShow => Command::ShowRoutine { id: first },
        CommandKind::RoutineRun => Command::RunRoutine { id: first },
        CommandKind::RoutineRuns => Command::ListRoutineRuns { id: first },
        CommandKind::RoutineRunShow => Command::ShowRoutineRun { id: first },
        CommandKind::RoutineDashboard => Command::ShowRoutineDashboard,
        CommandKind::RoutineGoal => Command::SetRoutineGoal {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutineSchedule => Command::SetRoutineSchedule {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutineModel => Command::SetRoutineModel {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutineSkill => Command::SetRoutineSkill {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutinePolicy => Command::SetRoutinePolicy {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutineScope => Command::SetRoutineScope {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutinePause => Command::PauseRoutine { id: first },
        CommandKind::RoutineResume => Command::ResumeRoutine {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutineCancel => Command::CancelRoutine {
            arguments: arguments.to_owned(),
        },
        CommandKind::RoutineActions => Command::ListRoutineActions { filter: first },
        CommandKind::RoutineActionShow => Command::ShowRoutineAction { id: first },
        CommandKind::RoutineActionApprove => Command::DecideRoutineAction {
            id: first,
            approve: true,
        },
        CommandKind::RoutineActionReject => Command::DecideRoutineAction {
            id: first,
            approve: false,
        },
        CommandKind::Timezone => Command::Timezone { value: first },
        CommandKind::Proactive => Command::Proactive {
            arguments: arguments.to_owned(),
        },
        CommandKind::Companion => Command::Companion {
            arguments: arguments.to_owned(),
        },
        CommandKind::Today => Command::Today,
        CommandKind::TodayDelivery => Command::TodayDelivery {
            arguments: arguments.to_owned(),
        },
        CommandKind::Usage => Command::Usage {
            window: first,
            all_users: false,
        },
        CommandKind::Status => Command::Usage {
            window: first,
            all_users: true,
        },
    };
    ParsedInput::Command(command)
}

#[cfg(test)]
mod tests {
    use crate::conversation::ApprovalDecision;

    use super::{Command, CommandClass, ParsedInput, parse};

    #[test]
    fn classifies_turns_reads_and_mutations() {
        assert_eq!(
            Command::SubmitText {
                content: "hello".into()
            }
            .class(),
            CommandClass::Turn
        );
        assert_eq!(Command::ListHistory.class(), CommandClass::Read);
        assert_eq!(
            Command::ListTodos {
                arguments: String::new()
            }
            .class(),
            CommandClass::Read
        );
        assert_eq!(Command::ShowTodo { id: None }.class(), CommandClass::Read);
        assert_eq!(
            Command::MemoryInference { value: None }.class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Timezone { value: None }.class(),
            CommandClass::Read
        );
        assert_eq!(Command::NewConversation.class(), CommandClass::Mutation);
        assert_eq!(
            Command::MemoryInference {
                value: Some("on".into())
            }
            .class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::Timezone {
                value: Some("UTC".into())
            }
            .class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::Proactive {
                arguments: "show".into()
            }
            .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Proactive {
                arguments: "on".into()
            }
            .class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::Companion {
                arguments: "show".into()
            }
            .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Companion {
                arguments: "profile warm".into()
            }
            .class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::TodayDelivery {
                arguments: "show".into()
            }
            .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::TodayDelivery {
                arguments: "set daily 08:00".into()
            }
            .class(),
            CommandClass::Mutation
        );
    }

    #[test]
    fn parses_every_owned_command_family() {
        let cases = [
            ("/invite", Command::CreateInvite),
            (
                "/token create work laptop",
                Command::CreateApiToken {
                    label: "work laptop".into(),
                },
            ),
            ("/token", Command::ListApiTokens),
            (
                "/token revoke 550e8400-e29b-41d4-a716-446655440000 confirm",
                Command::RevokeApiToken {
                    arguments: "550e8400-e29b-41d4-a716-446655440000 confirm".into(),
                },
            ),
            (
                "/disable 123",
                Command::DisableUser {
                    external_id: Some("123".into()),
                },
            ),
            ("/new", Command::NewConversation),
            ("/history", Command::ListHistory),
            (
                "/history search parking is",
                Command::SearchHistory {
                    query: "parking is".into(),
                },
            ),
            (
                "/history open id",
                Command::OpenHistory {
                    conversation_id: Some("id".into()),
                },
            ),
            (
                "/history delete current confirm",
                Command::DeleteHistory {
                    arguments: "current confirm".into(),
                },
            ),
            (
                "/history export all",
                Command::ExportHistory {
                    target: Some("all".into()),
                },
            ),
            ("/provider", Command::ListProviders),
            ("/model", Command::ListModels),
            (
                "/model set companion",
                Command::SelectModel {
                    alias: Some("companion".into()),
                },
            ),
            ("/model reset", Command::ResetModelSelection),
            ("/model catalog", Command::ListModelCatalog),
            (
                "/provider add args",
                Command::AddProvider {
                    arguments: "args".into(),
                },
            ),
            (
                "/provider disable local",
                Command::DisableProvider {
                    name: Some("local".into()),
                },
            ),
            (
                "/model add args",
                Command::AddModel {
                    arguments: "args".into(),
                },
            ),
            (
                "/model default fast",
                Command::SetDefaultModel {
                    alias: Some("fast".into()),
                },
            ),
            (
                "/model disable old",
                Command::DisableModel {
                    alias: Some("old".into()),
                },
            ),
            ("/approval", Command::ListApprovals),
            (
                "/approval audit 24h",
                Command::ApprovalAudit {
                    window: Some("24h".into()),
                    all_users: false,
                },
            ),
            (
                "/approval status 30d",
                Command::ApprovalAudit {
                    window: Some("30d".into()),
                    all_users: true,
                },
            ),
            (
                "/reminder all",
                Command::ListReminders {
                    filter: Some("all".into()),
                },
            ),
            (
                "/reminder cancel id confirm",
                Command::CancelReminder {
                    arguments: "id confirm".into(),
                },
            ),
            (
                "/reminder snooze id 1h",
                Command::SnoozeReminder {
                    arguments: "id 1h".into(),
                },
            ),
            (
                "/remember prefers green tea",
                Command::Remember {
                    content: "prefers green tea".into(),
                },
            ),
            (
                "/memory inferred",
                Command::ListMemories {
                    filter: Some("inferred".into()),
                },
            ),
            (
                "/memory show id",
                Command::ShowMemory {
                    id: Some("id".into()),
                },
            ),
            (
                "/memory edit id replacement with spaces",
                Command::EditMemory {
                    arguments: "id replacement with spaces".into(),
                },
            ),
            (
                "/memory supersede id replacement with spaces",
                Command::SupersedeMemory {
                    arguments: "id replacement with spaces".into(),
                },
            ),
            (
                "/memory expire id 30",
                Command::ExpireMemory {
                    arguments: "id 30".into(),
                },
            ),
            (
                "/memory forget id confirm",
                Command::ForgetMemory {
                    arguments: "id confirm".into(),
                },
            ),
            (
                "/memory export all",
                Command::ExportMemory {
                    target: Some("all".into()),
                },
            ),
            (
                "/memory inference on",
                Command::MemoryInference {
                    value: Some("on".into()),
                },
            ),
            (
                "/todo create Write a release summary",
                Command::CreateTodo {
                    title: "Write a release summary".into(),
                },
            ),
            (
                "/todo completed high overdue",
                Command::ListTodos {
                    arguments: "completed high overdue".into(),
                },
            ),
            (
                "/todo show id",
                Command::ShowTodo {
                    id: Some("id".into()),
                },
            ),
            (
                "/todo update id notes replacement with spaces",
                Command::UpdateTodo {
                    arguments: "id notes replacement with spaces".into(),
                },
            ),
            (
                "/todo complete id",
                Command::CompleteTodo {
                    id: Some("id".into()),
                },
            ),
            (
                "/todo reopen id",
                Command::ReopenTodo {
                    id: Some("id".into()),
                },
            ),
            (
                "/todo cancel id confirm",
                Command::CancelTodo {
                    arguments: "id confirm".into(),
                },
            ),
            (
                "/project create Release launch",
                Command::CreateProject {
                    name: "Release launch".into(),
                },
            ),
            (
                "/project archived",
                Command::ListProjects {
                    filter: Some("archived".into()),
                },
            ),
            (
                "/project show id",
                Command::ShowProject {
                    id: Some("id".into()),
                },
            ),
            (
                "/project rename id 2 New name",
                Command::RenameProject {
                    arguments: "id 2 New name".into(),
                },
            ),
            (
                "/project archive id 3 confirm",
                Command::ArchiveProject {
                    arguments: "id 3 confirm".into(),
                },
            ),
            (
                "/project attach id 1 todo resource",
                Command::AttachProjectResource {
                    arguments: "id 1 todo resource".into(),
                },
            ),
            (
                "/project detach id 2 todo resource",
                Command::DetachProjectResource {
                    arguments: "id 2 todo resource".into(),
                },
            ),
            ("/project dashboard", Command::ShowProjectDashboard),
            ("/project review", Command::ShowProjectReview),
            ("/skill", Command::ListSkills),
            (
                "/skill run compare-listing 12 Oak St",
                Command::RunSkill {
                    arguments: "compare-listing 12 Oak St".into(),
                },
            ),
            (
                "/skill history compare-listing",
                Command::SkillHistory {
                    name: Some("compare-listing".into()),
                },
            ),
            (
                "/calendar add Work | C:\\calendar.ics",
                Command::AddCalendar {
                    arguments: "Work | C:\\calendar.ics".to_owned(),
                },
            ),
            ("/calendar", Command::ListCalendars),
            (
                "/calendar refresh source-id 1",
                Command::RefreshCalendar {
                    arguments: "source-id 1".to_owned(),
                },
            ),
            (
                "/calendar sync source-id 1 hourly",
                Command::SetCalendarSync {
                    arguments: "source-id 1 hourly".to_owned(),
                },
            ),
            (
                "/calendar remove source-id 2 confirm",
                Command::RemoveCalendar {
                    arguments: "source-id 2 confirm".to_owned(),
                },
            ),
            (
                "/calendar agenda 7",
                Command::ShowCalendarAgenda {
                    days: Some("7".to_owned()),
                },
            ),
            (
                "/routine policy id external_write",
                Command::SetRoutinePolicy {
                    arguments: "id external_write".into(),
                },
            ),
            (
                "/routine goal id Review the next milestone",
                Command::SetRoutineGoal {
                    arguments: "id Review the next milestone".into(),
                },
            ),
            (
                "/routine run id",
                Command::RunRoutine {
                    id: Some("id".into()),
                },
            ),
            (
                "/routine runs id",
                Command::ListRoutineRuns {
                    id: Some("id".into()),
                },
            ),
            (
                "/routine runs show run-id",
                Command::ShowRoutineRun {
                    id: Some("run-id".into()),
                },
            ),
            ("/routine dashboard", Command::ShowRoutineDashboard),
            (
                "/routine schedule id weekly mon,fri 17:00",
                Command::SetRoutineSchedule {
                    arguments: "id weekly mon,fri 17:00".into(),
                },
            ),
            (
                "/routine model id local-tools",
                Command::SetRoutineModel {
                    arguments: "id local-tools".into(),
                },
            ),
            (
                "/routine scope id todos,reminders",
                Command::SetRoutineScope {
                    arguments: "id todos,reminders".into(),
                },
            ),
            (
                "/routine actions all",
                Command::ListRoutineActions {
                    filter: Some("all".into()),
                },
            ),
            (
                "/routine action show id",
                Command::ShowRoutineAction {
                    id: Some("id".into()),
                },
            ),
            (
                "/routine action approve id",
                Command::DecideRoutineAction {
                    id: Some("id".into()),
                    approve: true,
                },
            ),
            (
                "/routine action reject id",
                Command::DecideRoutineAction {
                    id: Some("id".into()),
                    approve: false,
                },
            ),
            (
                "/timezone UTC",
                Command::Timezone {
                    value: Some("UTC".into()),
                },
            ),
            (
                "/companion profile warm",
                Command::Companion {
                    arguments: "profile warm".into(),
                },
            ),
            ("/today", Command::Today),
            (
                "/today delivery set weekly mon,fri 08:30",
                Command::TodayDelivery {
                    arguments: "set weekly mon,fri 08:30".into(),
                },
            ),
            (
                "/usage 30d",
                Command::Usage {
                    window: Some("30d".into()),
                    all_users: false,
                },
            ),
            (
                "/status 24h",
                Command::Usage {
                    window: Some("24h".into()),
                    all_users: true,
                },
            ),
        ];

        for (input, expected) in cases {
            assert_eq!(parse(input), ParsedInput::Command(expected), "{input}");
        }
    }

    #[test]
    fn creates_the_same_owned_approval_command_for_text_input() {
        assert_eq!(
            parse("/approve 550e8400-e29b-41d4-a716-446655440000"),
            ParsedInput::Command(Command::DecideApproval {
                approval_id: Some("550e8400-e29b-41d4-a716-446655440000".into()),
                decision: ApprovalDecision::Approve,
            })
        );
        assert_eq!(
            parse("/reject"),
            ParsedInput::Command(Command::DecideApproval {
                approval_id: None,
                decision: ApprovalDecision::Reject,
            })
        );
    }

    #[test]
    fn rejects_transport_specific_command_targets() {
        assert_eq!(
            parse("/model@any_transport_target companion"),
            ParsedInput::UnknownCommand
        );
    }

    #[test]
    fn parses_proactive_policy_commands_without_exposing_arguments_in_debug() {
        assert_eq!(
            parse("/proactive quiet 22:00 08:00"),
            ParsedInput::Command(Command::Proactive {
                arguments: "quiet 22:00 08:00".into()
            })
        );
        assert_eq!(
            format!(
                "{:?}",
                Command::Proactive {
                    arguments: "private value".into()
                }
            ),
            "Proactive"
        );
    }

    #[test]
    fn preserves_normal_text_exactly() {
        let input = "  hello, assistant  \n";
        assert_eq!(
            parse(input),
            ParsedInput::Text(Command::SubmitText {
                content: input.to_owned()
            })
        );
    }

    #[test]
    fn preserves_blank_text_for_shared_validation() {
        assert_eq!(
            parse("  \n"),
            ParsedInput::Text(Command::SubmitText {
                content: "  \n".to_owned()
            })
        );
    }

    #[test]
    fn command_debug_exposes_only_variant_names() {
        let sentinel = "sentinel-private-memory";
        for command in [
            Command::Remember {
                content: sentinel.to_owned(),
            },
            Command::EditMemory {
                arguments: sentinel.to_owned(),
            },
            Command::CreateTodo {
                title: sentinel.to_owned(),
            },
            Command::UpdateTodo {
                arguments: sentinel.to_owned(),
            },
            Command::SubmitText {
                content: sentinel.to_owned(),
            },
        ] {
            assert!(!format!("{command:?}").contains(sentinel));
        }
    }

    #[test]
    fn rejects_unknown_commands_and_explains_invalid_arity() {
        assert_eq!(parse("/start token"), ParsedInput::UnknownCommand);
        for old in ["/memory_show id", "/todos", "/routine_action_approve id"] {
            assert_eq!(parse(old), ParsedInput::UnknownCommand, "{old}");
        }
        let docs = |topic: &str| {
            ParsedInput::Command(Command::Docs {
                topic: Some(topic.to_owned()),
            })
        };
        assert_eq!(parse("/new accidental"), docs("new"));
        // An unknown action falls back to the bare group, which then explains the group.
        assert_eq!(parse("/memory nonsense here"), docs("memory"));
        for input in [
            "/disable one extra",
            "/history delete current confirm extra",
            "/provider add one two three four five",
            "/provider disable one extra",
            "/model add one two three four five six seven",
            "/model set one extra",
            "/model default one extra",
            "/model disable one extra",
            "/token revoke one confirm extra",
            "/reminder cancel one confirm extra",
            "/memory all extra",
            "/memory show one extra",
            "/memory forget one confirm extra",
            "/memory export all extra",
            "/memory inference on extra",
            "/todo open any any extra",
            "/todo show one extra",
            "/todo complete one extra",
            "/todo reopen one extra",
            "/todo cancel one confirm extra",
        ] {
            assert!(
                matches!(parse(input), ParsedInput::Command(Command::Docs { .. })),
                "{input}"
            );
        }
    }

    #[test]
    fn grouped_commands_resolve_by_their_longest_path() {
        let cases = [
            ("/memory", Command::ListMemories { filter: None }),
            ("/memory list", Command::ListMemories { filter: None }),
            (
                "/memory all",
                Command::ListMemories {
                    filter: Some("all".into()),
                },
            ),
            (
                "/routine runs show run-id",
                Command::ShowRoutineRun {
                    id: Some("run-id".into()),
                },
            ),
            (
                "/routine  action   approve  action-id",
                Command::DecideRoutineAction {
                    id: Some("action-id".into()),
                    approve: true,
                },
            ),
            (
                "/docs memory show",
                Command::Docs {
                    topic: Some("memory show".into()),
                },
            ),
        ];
        for (input, expected) in cases {
            assert_eq!(parse(input), ParsedInput::Command(expected), "{input}");
        }
    }
}
