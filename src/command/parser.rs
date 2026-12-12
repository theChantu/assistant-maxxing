use std::fmt;

use super::catalog::{Args, resolve};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParsedInput {
    Command(Command),
    Text(Command),
    UnknownCommand,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Command {
    Docs { topic: Option<String> },
    SubmitText { content: String },
    Memory(crate::memory::commands::MemoryCommand),
    FollowUp(crate::follow_up::commands::FollowUpCommand),
    Moment(crate::moment::commands::MomentCommand),
    Mood(crate::mood::commands::MoodCommand),
    Media(crate::media::commands::MediaCommand),
    Reminder(crate::reminder::commands::ReminderCommand),
    Todo(crate::todo::commands::TodoCommand),
    Project(crate::project::commands::ProjectCommand),
    Skill(crate::skill::commands::SkillCommand),
    Companion(crate::companion::commands::CompanionCommand),
    Calendar(crate::calendar::commands::CalendarCommand),
    Automation(crate::automation::commands::AutomationCommand),
    Routine(crate::automation::routine_commands::RoutineCommand),
    Conversation(crate::conversation::commands::ConversationCommand),
    Model(crate::model::commands::ModelCommand),
    Proactive(crate::proactive::commands::ProactiveCommand),
    Account(crate::command::account::AccountCommand),
    Approval(crate::command::approval::ApprovalCommand),
    Today(crate::command::today::TodayCommand),
    Settings(crate::command::settings::SettingsCommand),
}

impl fmt::Debug for Command {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Settings(command) => command.name(),
            Self::Today(command) => command.name(),
            Self::Approval(command) => command.name(),
            Self::Account(command) => command.name(),
            Self::Proactive(command) => command.name(),
            Self::Model(command) => command.name(),
            Self::Conversation(command) => command.name(),
            Self::Routine(command) => command.name(),
            Self::Automation(command) => command.name(),
            Self::Calendar(command) => command.name(),
            Self::Skill(command) => command.name(),
            Self::Companion(command) => command.name(),
            Self::Project(command) => command.name(),
            Self::Todo(command) => command.name(),
            Self::Reminder(command) => command.name(),
            Self::FollowUp(command) => command.name(),
            Self::Moment(command) => command.name(),
            Self::Mood(command) => command.name(),
            Self::Media(command) => command.name(),
            Self::Memory(command) => command.name(),
            Self::Docs { .. } => "Docs",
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
            Self::Settings(command) => command.class(),
            Self::Today(command) => command.class(),
            Self::Approval(command) => command.class(),
            Self::Account(command) => command.class(),
            Self::Proactive(command) => command.class(),
            Self::Model(command) => command.class(),
            Self::Conversation(command) => command.class(),
            Self::Routine(command) => command.class(),
            Self::Automation(command) => command.class(),
            Self::Calendar(command) => command.class(),
            Self::Skill(command) => command.class(),
            Self::Companion(command) => command.class(),
            Self::Project(command) => command.class(),
            Self::Todo(command) => command.class(),
            Self::Reminder(command) => command.class(),
            Self::Moment(command) => command.class(),
            Self::Mood(command) => command.class(),
            Self::Media(command) => command.class(),
            Self::FollowUp(command) => command.class(),
            Self::Memory(command) => command.class(),
            Self::SubmitText { .. } => CommandClass::Turn,
            Self::Docs { .. } => CommandClass::Read,
        }
    }
}

/// Whether a settings command's arguments only show the current settings.
pub(crate) fn shows_settings(arguments: &str) -> bool {
    arguments.is_empty() || arguments == "show"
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

    ParsedInput::Command((spec.parse)(&Args::new(arguments)))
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
        assert_eq!(
            Command::Conversation(crate::conversation::commands::ConversationCommand::List).class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Todo(crate::todo::commands::TodoCommand::List {
                arguments: String::new()
            })
            .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Todo(crate::todo::commands::TodoCommand::Show { id: None }).class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Memory(crate::memory::commands::MemoryCommand::Inference { value: None })
                .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Settings(crate::command::settings::SettingsCommand::Timezone { value: None })
                .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Conversation(crate::conversation::commands::ConversationCommand::New).class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::Memory(crate::memory::commands::MemoryCommand::Inference {
                value: Some("on".into())
            })
            .class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::Settings(crate::command::settings::SettingsCommand::Timezone {
                value: Some("UTC".into())
            })
            .class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "show".into()
            })
            .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                arguments: "on".into()
            })
            .class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::Companion(crate::companion::commands::CompanionCommand::Show {
                revision: None
            })
            .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Companion(crate::companion::commands::CompanionCommand::Profile {
                value: Some("warm".into())
            })
            .class(),
            CommandClass::Mutation
        );
        assert_eq!(
            Command::Today(crate::command::today::TodayCommand::Delivery {
                arguments: "show".into()
            })
            .class(),
            CommandClass::Read
        );
        assert_eq!(
            Command::Today(crate::command::today::TodayCommand::Delivery {
                arguments: "set daily 08:00".into()
            })
            .class(),
            CommandClass::Mutation
        );
    }

    #[test]
    fn parses_every_owned_command_family() {
        let cases = [
            (
                "/invite",
                Command::Account(crate::command::account::AccountCommand::Invite),
            ),
            (
                "/token create work laptop",
                Command::Account(crate::command::account::AccountCommand::CreateToken {
                    label: "work laptop".into(),
                }),
            ),
            (
                "/token",
                Command::Account(crate::command::account::AccountCommand::ListTokens),
            ),
            (
                "/token revoke 550e8400-e29b-41d4-a716-446655440000 confirm",
                Command::Account(crate::command::account::AccountCommand::RevokeToken {
                    arguments: "550e8400-e29b-41d4-a716-446655440000 confirm".into(),
                }),
            ),
            (
                "/disable 123",
                Command::Account(crate::command::account::AccountCommand::DisableUser {
                    external_id: Some("123".into()),
                }),
            ),
            (
                "/new",
                Command::Conversation(crate::conversation::commands::ConversationCommand::New),
            ),
            (
                "/retry",
                Command::Conversation(crate::conversation::commands::ConversationCommand::Retry {
                    message_id: None,
                }),
            ),
            (
                "/retry id",
                Command::Conversation(crate::conversation::commands::ConversationCommand::Retry {
                    message_id: Some("id".into()),
                }),
            ),
            (
                "/revert id",
                Command::Conversation(crate::conversation::commands::ConversationCommand::Revert {
                    message_id: "id".into(),
                }),
            ),
            (
                "/history",
                Command::Conversation(crate::conversation::commands::ConversationCommand::List),
            ),
            (
                "/history search parking is",
                Command::Conversation(crate::conversation::commands::ConversationCommand::Search {
                    query: "parking is".into(),
                }),
            ),
            (
                "/history open id",
                Command::Conversation(crate::conversation::commands::ConversationCommand::Open {
                    conversation_id: Some("id".into()),
                }),
            ),
            (
                "/history delete current confirm",
                Command::Conversation(crate::conversation::commands::ConversationCommand::Delete {
                    arguments: "current confirm".into(),
                }),
            ),
            (
                "/history export all",
                Command::Conversation(crate::conversation::commands::ConversationCommand::Export {
                    target: Some("all".into()),
                }),
            ),
            (
                "/provider",
                Command::Model(crate::model::commands::ModelCommand::ListProviders),
            ),
            (
                "/model",
                Command::Model(crate::model::commands::ModelCommand::List),
            ),
            (
                "/model set companion",
                Command::Model(crate::model::commands::ModelCommand::Select {
                    alias: Some("companion".into()),
                }),
            ),
            (
                "/model reset",
                Command::Model(crate::model::commands::ModelCommand::Reset),
            ),
            (
                "/model catalog",
                Command::Model(crate::model::commands::ModelCommand::Catalog),
            ),
            (
                "/provider add args",
                Command::Model(crate::model::commands::ModelCommand::AddProvider {
                    arguments: "args".into(),
                }),
            ),
            (
                "/provider disable local",
                Command::Model(crate::model::commands::ModelCommand::DisableProvider {
                    name: Some("local".into()),
                }),
            ),
            (
                "/model add args",
                Command::Model(crate::model::commands::ModelCommand::Add {
                    arguments: "args".into(),
                }),
            ),
            (
                "/model default fast",
                Command::Model(crate::model::commands::ModelCommand::SetDefault {
                    alias: Some("fast".into()),
                }),
            ),
            (
                "/model disable old",
                Command::Model(crate::model::commands::ModelCommand::Disable {
                    alias: Some("old".into()),
                }),
            ),
            (
                "/approval",
                Command::Approval(crate::command::approval::ApprovalCommand::List),
            ),
            (
                "/approval audit 24h",
                Command::Approval(crate::command::approval::ApprovalCommand::Audit {
                    window: Some("24h".into()),
                    all_users: false,
                }),
            ),
            (
                "/approval status 30d",
                Command::Approval(crate::command::approval::ApprovalCommand::Audit {
                    window: Some("30d".into()),
                    all_users: true,
                }),
            ),
            (
                "/reminder all",
                Command::Reminder(crate::reminder::commands::ReminderCommand::List {
                    filter: Some("all".into()),
                }),
            ),
            (
                "/reminder cancel id confirm",
                Command::Reminder(crate::reminder::commands::ReminderCommand::Cancel {
                    arguments: "id confirm".into(),
                }),
            ),
            (
                "/reminder snooze id 1h",
                Command::Reminder(crate::reminder::commands::ReminderCommand::Snooze {
                    arguments: "id 1h".into(),
                }),
            ),
            (
                "/remember prefers green tea",
                Command::Memory(crate::memory::commands::MemoryCommand::Remember {
                    content: "prefers green tea".into(),
                }),
            ),
            (
                "/memory inferred",
                Command::Memory(crate::memory::commands::MemoryCommand::List {
                    filter: Some("inferred".into()),
                }),
            ),
            (
                "/memory show id",
                Command::Memory(crate::memory::commands::MemoryCommand::Show {
                    id: Some("id".into()),
                }),
            ),
            (
                "/memory edit id replacement with spaces",
                Command::Memory(crate::memory::commands::MemoryCommand::Edit {
                    arguments: "id replacement with spaces".into(),
                }),
            ),
            (
                "/memory supersede id replacement with spaces",
                Command::Memory(crate::memory::commands::MemoryCommand::Supersede {
                    arguments: "id replacement with spaces".into(),
                }),
            ),
            (
                "/memory expire id 30",
                Command::Memory(crate::memory::commands::MemoryCommand::Expire {
                    arguments: "id 30".into(),
                }),
            ),
            (
                "/memory forget id confirm",
                Command::Memory(crate::memory::commands::MemoryCommand::Forget {
                    arguments: "id confirm".into(),
                }),
            ),
            (
                "/memory export all",
                Command::Memory(crate::memory::commands::MemoryCommand::Export {
                    target: Some("all".into()),
                }),
            ),
            (
                "/memory inference on",
                Command::Memory(crate::memory::commands::MemoryCommand::Inference {
                    value: Some("on".into()),
                }),
            ),
            (
                "/todo create Write a release summary",
                Command::Todo(crate::todo::commands::TodoCommand::Create {
                    title: "Write a release summary".into(),
                }),
            ),
            (
                "/todo completed high overdue",
                Command::Todo(crate::todo::commands::TodoCommand::List {
                    arguments: "completed high overdue".into(),
                }),
            ),
            (
                "/todo show id",
                Command::Todo(crate::todo::commands::TodoCommand::Show {
                    id: Some("id".into()),
                }),
            ),
            (
                "/todo update id notes replacement with spaces",
                Command::Todo(crate::todo::commands::TodoCommand::Update {
                    arguments: "id notes replacement with spaces".into(),
                }),
            ),
            (
                "/todo complete id",
                Command::Todo(crate::todo::commands::TodoCommand::Complete {
                    id: Some("id".into()),
                }),
            ),
            (
                "/todo reopen id",
                Command::Todo(crate::todo::commands::TodoCommand::Reopen {
                    id: Some("id".into()),
                }),
            ),
            (
                "/todo cancel id confirm",
                Command::Todo(crate::todo::commands::TodoCommand::Cancel {
                    arguments: "id confirm".into(),
                }),
            ),
            (
                "/project create Release launch",
                Command::Project(crate::project::commands::ProjectCommand::Create {
                    name: "Release launch".into(),
                }),
            ),
            (
                "/project archived",
                Command::Project(crate::project::commands::ProjectCommand::List {
                    filter: Some("archived".into()),
                }),
            ),
            (
                "/project show id",
                Command::Project(crate::project::commands::ProjectCommand::Show {
                    id: Some("id".into()),
                }),
            ),
            (
                "/project rename id 2 New name",
                Command::Project(crate::project::commands::ProjectCommand::Rename {
                    arguments: "id 2 New name".into(),
                }),
            ),
            (
                "/project archive id 3 confirm",
                Command::Project(crate::project::commands::ProjectCommand::Archive {
                    arguments: "id 3 confirm".into(),
                }),
            ),
            (
                "/project attach id 1 todo resource",
                Command::Project(crate::project::commands::ProjectCommand::Attach {
                    arguments: "id 1 todo resource".into(),
                }),
            ),
            (
                "/project detach id 2 todo resource",
                Command::Project(crate::project::commands::ProjectCommand::Detach {
                    arguments: "id 2 todo resource".into(),
                }),
            ),
            (
                "/project dashboard",
                Command::Project(crate::project::commands::ProjectCommand::Dashboard),
            ),
            (
                "/project review",
                Command::Project(crate::project::commands::ProjectCommand::Review),
            ),
            (
                "/skill",
                Command::Skill(crate::skill::commands::SkillCommand::List),
            ),
            (
                "/skill run compare-listing 12 Oak St",
                Command::Skill(crate::skill::commands::SkillCommand::Run {
                    arguments: "compare-listing 12 Oak St".into(),
                }),
            ),
            (
                "/skill history compare-listing",
                Command::Skill(crate::skill::commands::SkillCommand::History {
                    name: Some("compare-listing".into()),
                }),
            ),
            (
                "/calendar add Work | C:\\calendar.ics",
                Command::Calendar(crate::calendar::commands::CalendarCommand::Add {
                    arguments: "Work | C:\\calendar.ics".to_owned(),
                }),
            ),
            (
                "/calendar",
                Command::Calendar(crate::calendar::commands::CalendarCommand::List),
            ),
            (
                "/calendar refresh source-id 1",
                Command::Calendar(crate::calendar::commands::CalendarCommand::Refresh {
                    arguments: "source-id 1".to_owned(),
                }),
            ),
            (
                "/calendar sync source-id 1 hourly",
                Command::Calendar(crate::calendar::commands::CalendarCommand::Sync {
                    arguments: "source-id 1 hourly".to_owned(),
                }),
            ),
            (
                "/calendar remove source-id 2 confirm",
                Command::Calendar(crate::calendar::commands::CalendarCommand::Remove {
                    arguments: "source-id 2 confirm".to_owned(),
                }),
            ),
            (
                "/calendar agenda 7",
                Command::Calendar(crate::calendar::commands::CalendarCommand::Agenda {
                    days: Some("7".to_owned()),
                }),
            ),
            (
                "/routine policy id external_write",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::SetPolicy {
                        arguments: "id external_write".into(),
                    },
                ),
            ),
            (
                "/routine goal id Review the next milestone",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::SetGoal {
                        arguments: "id Review the next milestone".into(),
                    },
                ),
            ),
            (
                "/routine run id",
                Command::Routine(crate::automation::routine_commands::RoutineCommand::Run {
                    id: Some("id".into()),
                }),
            ),
            (
                "/routine runs id",
                Command::Routine(crate::automation::routine_commands::RoutineCommand::Runs {
                    id: Some("id".into()),
                }),
            ),
            (
                "/routine runs show run-id",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::ShowRun {
                        id: Some("run-id".into()),
                    },
                ),
            ),
            (
                "/routine dashboard",
                Command::Routine(crate::automation::routine_commands::RoutineCommand::Dashboard),
            ),
            (
                "/routine schedule id weekly mon,fri 17:00",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::SetSchedule {
                        arguments: "id weekly mon,fri 17:00".into(),
                    },
                ),
            ),
            (
                "/routine model id local-tools",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::SetModel {
                        arguments: "id local-tools".into(),
                    },
                ),
            ),
            (
                "/routine scope id todos,reminders",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::SetScope {
                        arguments: "id todos,reminders".into(),
                    },
                ),
            ),
            (
                "/routine actions all",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::Actions {
                        filter: Some("all".into()),
                    },
                ),
            ),
            (
                "/routine action show id",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::ShowAction {
                        id: Some("id".into()),
                    },
                ),
            ),
            (
                "/routine action approve id",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::DecideAction {
                        id: Some("id".into()),
                        approve: true,
                    },
                ),
            ),
            (
                "/routine action reject id",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::DecideAction {
                        id: Some("id".into()),
                        approve: false,
                    },
                ),
            ),
            (
                "/timezone UTC",
                Command::Settings(crate::command::settings::SettingsCommand::Timezone {
                    value: Some("UTC".into()),
                }),
            ),
            (
                "/companion profile warm",
                Command::Companion(crate::companion::commands::CompanionCommand::Profile {
                    value: Some("warm".into()),
                }),
            ),
            (
                "/companion",
                Command::Companion(crate::companion::commands::CompanionCommand::Show {
                    revision: None,
                }),
            ),
            (
                "/companion show 3",
                Command::Companion(crate::companion::commands::CompanionCommand::Show {
                    revision: Some("3".into()),
                }),
            ),
            (
                "/companion low_energy off",
                Command::Companion(crate::companion::commands::CompanionCommand::LowEnergy {
                    value: Some("off".into()),
                }),
            ),
            (
                "/companion about you Training for a marathon, in May",
                Command::Companion(crate::companion::commands::CompanionCommand::Edit {
                    field: crate::companion::commands::SelfField::AboutYou,
                    value: "Training for a marathon, in May".into(),
                }),
            ),
            (
                "/companion traits curious, dry humour",
                Command::Companion(crate::companion::commands::CompanionCommand::Edit {
                    field: crate::companion::commands::SelfField::Traits,
                    value: "curious, dry humour".into(),
                }),
            ),
            (
                "/companion undo",
                Command::Companion(crate::companion::commands::CompanionCommand::Undo),
            ),
            (
                "/companion rollback 2",
                Command::Companion(crate::companion::commands::CompanionCommand::Rollback {
                    revision: Some("2".into()),
                }),
            ),
            (
                "/today",
                Command::Today(crate::command::today::TodayCommand::Show),
            ),
            (
                "/today delivery set weekly mon,fri 08:30",
                Command::Today(crate::command::today::TodayCommand::Delivery {
                    arguments: "set weekly mon,fri 08:30".into(),
                }),
            ),
            (
                "/usage 30d",
                Command::Settings(crate::command::settings::SettingsCommand::Usage {
                    window: Some("30d".into()),
                    all_users: false,
                }),
            ),
            (
                "/status 24h",
                Command::Settings(crate::command::settings::SettingsCommand::Usage {
                    window: Some("24h".into()),
                    all_users: true,
                }),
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
            ParsedInput::Command(Command::Approval(
                crate::command::approval::ApprovalCommand::Decide {
                    approval_id: Some("550e8400-e29b-41d4-a716-446655440000".into()),
                    decision: ApprovalDecision::Approve,
                }
            ))
        );
        assert_eq!(
            parse("/reject"),
            ParsedInput::Command(Command::Approval(
                crate::command::approval::ApprovalCommand::Decide {
                    approval_id: None,
                    decision: ApprovalDecision::Reject,
                }
            ))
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
            ParsedInput::Command(Command::Proactive(
                crate::proactive::commands::ProactiveCommand::Settings {
                    arguments: "quiet 22:00 08:00".into()
                }
            ))
        );
        assert_eq!(
            format!(
                "{:?}",
                Command::Proactive(crate::proactive::commands::ProactiveCommand::Settings {
                    arguments: "private value".into()
                })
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
            Command::Memory(crate::memory::commands::MemoryCommand::Remember {
                content: sentinel.to_owned(),
            }),
            Command::Memory(crate::memory::commands::MemoryCommand::Edit {
                arguments: sentinel.to_owned(),
            }),
            Command::Todo(crate::todo::commands::TodoCommand::Create {
                title: sentinel.to_owned(),
            }),
            Command::Todo(crate::todo::commands::TodoCommand::Update {
                arguments: sentinel.to_owned(),
            }),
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
            (
                "/memory",
                Command::Memory(crate::memory::commands::MemoryCommand::List { filter: None }),
            ),
            (
                "/memory list",
                Command::Memory(crate::memory::commands::MemoryCommand::List { filter: None }),
            ),
            (
                "/memory all",
                Command::Memory(crate::memory::commands::MemoryCommand::List {
                    filter: Some("all".into()),
                }),
            ),
            (
                "/routine runs show run-id",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::ShowRun {
                        id: Some("run-id".into()),
                    },
                ),
            ),
            (
                "/routine  action   approve  action-id",
                Command::Routine(
                    crate::automation::routine_commands::RoutineCommand::DecideAction {
                        id: Some("action-id".into()),
                        approve: true,
                    },
                ),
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
