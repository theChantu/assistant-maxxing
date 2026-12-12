use super::parser::Command;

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

pub(crate) fn complete_setup_target(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 0, CompletionSource::SetupTargets)
}

pub(crate) fn complete_provider(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 0, CompletionSource::Providers)
}

pub(crate) fn complete_provider_second(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 1, CompletionSource::Providers)
}

/// `/model use <source> <model>`: the source, then that source's cached models.
pub(crate) fn complete_model_use(preceding: &[&str]) -> Option<CompletionSource> {
    match preceding {
        [] => Some(CompletionSource::Providers),
        [source] => Some(CompletionSource::CachedModels((*source).into())),
        _ => None,
    }
}

pub(crate) fn complete_model_alias(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 0, CompletionSource::ModelAliases)
}

pub(crate) fn complete_model_alias_second(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 1, CompletionSource::ModelAliases)
}

pub(crate) fn complete_skill(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 0, CompletionSource::Skills)
}

pub(crate) fn complete_skill_second(preceding: &[&str]) -> Option<CompletionSource> {
    nth(preceding, 1, CompletionSource::Skills)
}

pub(crate) const ROUTINE_CREATE_USAGE: &str =
    "/routine create <daily HH:MM|weekly mon,wed HH:MM> [actions=<policy>] [tools=<scope>] <goal>";

/// Commands that belong to no single feature.
const CORE_COMMANDS: &[CommandSpec] = &[spec(
    "docs",
    "/docs [command]",
    ArgumentCount::AtMost(MAX_PATH_WORDS),
    |args| Command::Docs {
        topic: args.optional_text(),
    },
)];

pub(crate) const fn spec(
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

/// Every command, in the order help and suggestions list them: everyday companion commands first,
/// administration last.
pub(crate) fn commands() -> &'static [CommandSpec] {
    static ALL: std::sync::LazyLock<Vec<CommandSpec>> = std::sync::LazyLock::new(|| {
        [
            CORE_COMMANDS,
            crate::conversation::commands::SPECS,
            crate::memory::commands::SPECS,
            crate::follow_up::commands::SPECS,
            crate::moment::commands::SPECS,
            crate::mood::commands::SPECS,
            crate::reminder::commands::SPECS,
            crate::todo::commands::SPECS,
            super::today::SPECS,
            crate::project::commands::SPECS,
            crate::skill::commands::SPECS,
            crate::calendar::commands::SPECS,
            crate::automation::routine_commands::SPECS,
            crate::automation::commands::SPECS,
            super::approval::SPECS,
            crate::proactive::commands::SPECS,
            crate::companion::commands::SPECS,
            super::settings::SPECS,
            crate::media::commands::SPECS,
            crate::model::commands::SPECS,
            super::account::SPECS,
        ]
        .concat()
    });
    &ALL
}

/// Commands are a single word (`/new`) or a group and an action path (`/memory show`,
/// `/routine action approve`). A bare group such as `/memory` lists its items.
pub(crate) const MAX_PATH_WORDS: usize = 3;

pub(crate) fn find(name: &str) -> Option<&'static CommandSpec> {
    commands().iter().find(|spec| spec.name == name)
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
    commands().iter().filter(move |spec| spec.group() == group)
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

/// `/docs` as a window: the guide above every command group. Opening a group lists its commands.
pub(crate) fn docs_window(guide: &str) -> super::window::Window {
    use super::window::{After, Window, WindowAction, WindowItem};
    let mut window = Window::new("Docs", "/docs").intro(guide);
    for name in top_level() {
        let specs = in_group(name).collect::<Vec<_>>();
        let mut item = WindowItem::new(format!("/{name}"));
        for spec in &specs {
            item = item.detail(spec.usage);
        }
        item = match specs.as_slice() {
            [spec] => item.action(use_action(spec)),
            specs => item
                .meta(format!("{} commands", specs.len()))
                .action(WindowAction::new(
                    "Open",
                    format!("/docs {name}"),
                    After::Open,
                )),
        };
        window = window.item(item);
    }
    window
}

/// `/docs <topic>` as a window: each matching command with its usage, ready to use.
pub(crate) fn topic_window(topic: &str) -> Option<super::window::Window> {
    use super::window::{Window, WindowItem};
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
    if specs.is_empty() {
        return None;
    }
    let mut window = Window::new(format!("/{topic}"), format!("/docs {topic}"));
    for spec in specs {
        window = window.item(
            WindowItem::new(format!("/{}", spec.name))
                .detail(spec.usage)
                .action(use_action(spec)),
        );
    }
    Some(window)
}

/// Every command to filter and run, with the ones in `recent` (what the owner typed, newest last)
/// first.
pub(crate) fn palette_window<'a>(
    recent: impl DoubleEndedIterator<Item = &'a str>,
) -> super::window::Window {
    use super::window::{Window, WindowItem};
    let mut used = Vec::new();
    for input in recent.rev() {
        let Some(path) = input.trim().strip_prefix('/') else {
            continue;
        };
        let words = path.split_whitespace().collect::<Vec<_>>();
        if let Some((spec, _)) = resolve(&words)
            && !used
                .iter()
                .any(|known: &&CommandSpec| known.name == spec.name)
        {
            used.push(spec);
        }
        if used.len() == 5 {
            break;
        }
    }
    let item = |spec: &CommandSpec, recent: bool| {
        let arguments = spec
            .usage
            .strip_prefix(&format!("/{}", spec.name))
            .unwrap_or(spec.usage)
            .trim();
        let meta = match (recent, arguments.is_empty()) {
            (true, _) => "recent".to_owned(),
            (false, true) => String::new(),
            (false, false) => arguments.to_owned(),
        };
        let mut item = WindowItem::new(format!("/{}", spec.name)).detail(spec.usage);
        if !meta.is_empty() {
            item = item.meta(meta);
        }
        item.action(use_action(spec))
    };
    let mut window = Window::new("Commands", "/docs").empty("No commands.");
    for spec in &used {
        window = window.item(item(spec, true));
    }
    for spec in commands() {
        if !used.iter().any(|known| known.name == spec.name) {
            window = window.item(item(spec, false));
        }
    }
    window
}

/// Using a command from the docs: run it when it needs nothing more, otherwise start it in the
/// composer.
fn use_action(spec: &CommandSpec) -> super::window::WindowAction {
    use super::window::{After, WindowAction};
    if spec.arguments.accepts(0) && !spec.arguments.accepts(1) {
        WindowAction::new("Run", format!("/{}", spec.name), After::Open)
    } else {
        WindowAction::new("Write", format!("/{} ", spec.name), After::Compose)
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
    for spec in commands() {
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
        Args, ArgumentCount, MAX_PATH_WORDS, commands, find, in_group, index, resolve, top_level,
        usage,
    };
    use crate::command::Command;

    fn parsed(spec: &super::CommandSpec, arguments: &str) -> Command {
        (spec.parse)(&Args::new(arguments))
    }

    #[test]
    fn catalog_names_are_unique_and_transport_neutral() {
        let mut names = HashSet::new();

        for command in commands() {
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
            Command::Memory(crate::memory::commands::MemoryCommand::List {
                filter: Some("all".into())
            })
        );
        assert!(resolve(&["memory_show", "id"]).is_none());
    }

    #[test]
    fn docs_list_groups_and_explain_one_command_or_group() {
        let index = index();
        assert!(index.starts_with("/docs  /new  /retry  /revert  /remember"));
        assert!(index.lines().any(|line| line
            == "/memory: show, edit, supersede, expire, forget, undo, why, export, inference"));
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
            Command::Conversation(crate::conversation::commands::ConversationCommand::Export {
                target: Some("all".into())
            })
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

    #[test]
    fn the_docs_windows_list_every_group_and_offer_commands_that_parse() {
        use crate::command::window::After;
        let window = super::docs_window("guide");
        assert_eq!(window.items.len(), top_level().len());
        crate::command::window::assert_commands_parse(&window);
        let todo = window
            .items
            .iter()
            .find(|item| item.label == "/todo")
            .unwrap();
        assert_eq!(todo.actions[0].command, "/docs todo");
        assert_eq!(todo.actions[0].after, After::Open);

        let topic = super::topic_window("todo").unwrap();
        crate::command::window::assert_commands_parse(&topic);
        let create = topic
            .items
            .iter()
            .find(|item| item.label == "/todo create")
            .unwrap();
        assert_eq!(
            create.actions[0].after,
            After::Compose,
            "it needs a title first"
        );
        let new = super::topic_window("new").unwrap();
        assert_eq!(new.items[0].actions[0].command, "/new");
        assert!(super::topic_window("nope").is_none());
    }

    #[test]
    fn the_palette_lists_recent_commands_first_and_every_command_once() {
        use crate::command::window::After;
        let recent = ["hello", "/todo open", "/new", "/todo all", "/nonsense"];
        let window = super::palette_window(recent.into_iter());
        crate::command::window::assert_commands_parse(&window);
        let labels = window
            .items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>();
        assert_eq!(labels[..2], ["/todo", "/new"]);
        assert_eq!(window.items[0].meta.as_deref(), Some("recent"));
        assert_eq!(labels.len(), commands().len(), "no command is listed twice");
        let new = &window.items[1].actions[0];
        assert_eq!((new.command.as_str(), new.after), ("/new", After::Open));
        let create = window
            .items
            .iter()
            .find(|item| item.label == "/todo create")
            .unwrap();
        assert_eq!(create.meta.as_deref(), Some("<title>"));
        assert_eq!(create.actions[0].after, After::Compose);
    }
}
