//! Windows: a command's result as items to browse and act on, for clients that can show them.
//!
//! A command that lists things can describe a window next to its plain text. The terminal opens
//! it over the chat instead of printing the list; other channels keep the text. Each item carries
//! the commands that act on it, built by the server so they always match the current state.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Window {
    pub(crate) title: String,
    /// The command that produced the window, run again to refresh it.
    pub(crate) source: String,
    /// Text above the items, such as a guide or a summary.
    pub(crate) intro: Option<String>,
    /// Other ways to view the same thing, such as open and completed todos: a label and the
    /// command that shows it.
    pub(crate) views: Vec<(String, String)>,
    pub(crate) items: Vec<WindowItem>,
    /// Shown when there are no items.
    pub(crate) empty: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WindowItem {
    pub(crate) label: String,
    /// Short dim text beside the label: a status, a due date, a revision.
    pub(crate) meta: Option<String>,
    /// More about the item, shown while it is selected.
    pub(crate) detail: Vec<String>,
    /// What can be done with it. The first is what Enter does when it is the only one.
    pub(crate) actions: Vec<WindowAction>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WindowAction {
    pub(crate) label: String,
    /// The full command. One that takes text ends with a space, and the text is added to it.
    pub(crate) command: String,
    pub(crate) input: Option<ActionInput>,
    /// Destructive: the window asks first. `command` already carries any `confirm` word the
    /// command needs.
    pub(crate) confirm: bool,
    pub(crate) after: After,
}

/// Text an action asks for before it runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActionInput {
    pub(crate) prompt: String,
    /// What the text starts as, such as the current value being edited.
    pub(crate) initial: String,
}

/// What the window does once an action has run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum After {
    /// Shows the window the command returns, with Esc leading back here.
    Open,
    /// Shows the window the command returns in place of this one, such as another page.
    Replace,
    /// Reports the result in the window and refreshes it.
    Refresh,
    /// Closes the windows and shows the result in the chat.
    Close,
    /// Doesn't run anything: closes the windows and puts the command in the composer to finish.
    Compose,
}

impl Window {
    pub(crate) fn new(title: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            source: source.into(),
            empty: "Nothing here yet.".into(),
            ..Self::default()
        }
    }

    pub(crate) fn intro(mut self, intro: impl Into<String>) -> Self {
        self.intro = Some(intro.into());
        self
    }

    pub(crate) fn empty(mut self, empty: impl Into<String>) -> Self {
        self.empty = empty.into();
        self
    }

    pub(crate) fn view(mut self, label: impl Into<String>, command: impl Into<String>) -> Self {
        self.views.push((label.into(), command.into()));
        self
    }

    pub(crate) fn item(mut self, item: WindowItem) -> Self {
        self.items.push(item);
        self
    }

    /// One row per action, for a window about a single thing: its text is the intro and the
    /// rows are what can be done with it.
    pub(crate) fn actions(mut self, actions: impl IntoIterator<Item = WindowAction>) -> Self {
        self.items
            .extend(actions.into_iter().map(|action| WindowItem {
                label: action.label.clone(),
                actions: vec![action],
                ..WindowItem::default()
            }));
        self
    }

    /// Every action's command, for tests that check they parse.
    #[cfg(test)]
    pub(crate) fn commands(&self) -> impl Iterator<Item = &str> {
        self.items
            .iter()
            .flat_map(|item| item.actions.iter())
            .map(|action| action.command.as_str())
            .chain(self.views.iter().map(|(_, command)| command.as_str()))
    }
}

impl WindowItem {
    pub(crate) fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            ..Self::default()
        }
    }

    pub(crate) fn meta(mut self, meta: impl Into<String>) -> Self {
        self.meta = Some(meta.into());
        self
    }

    pub(crate) fn detail(mut self, line: impl Into<String>) -> Self {
        self.detail.push(line.into());
        self
    }

    pub(crate) fn action(mut self, action: WindowAction) -> Self {
        self.actions.push(action);
        self
    }
}

impl WindowAction {
    pub(crate) fn new(label: impl Into<String>, command: impl Into<String>, after: After) -> Self {
        Self {
            label: label.into(),
            command: command.into(),
            input: None,
            confirm: false,
            after,
        }
    }

    /// Asks for text to add to the command, starting from `initial`.
    pub(crate) fn asking(mut self, prompt: impl Into<String>, initial: impl Into<String>) -> Self {
        self.input = Some(ActionInput {
            prompt: prompt.into(),
            initial: initial.into(),
        });
        self
    }

    /// Asks before running, for actions that can't be taken back.
    pub(crate) fn confirmed(mut self) -> Self {
        self.confirm = true;
        self
    }
}

/// Checks that every command in `window` parses as a command, so a window can't offer an action
/// that fails before it reaches its handler.
#[cfg(test)]
pub(crate) fn assert_commands_parse(window: &Window) {
    use crate::command::{Command, ParsedInput, catalog, parse};
    let composed = window
        .items
        .iter()
        .flat_map(|item| item.actions.iter())
        .filter(|action| action.after == After::Compose)
        .map(|action| action.command.as_str())
        .collect::<Vec<_>>();
    for command in window.commands() {
        if composed.contains(&command) {
            // The owner finishes it in the composer, so it only has to name a command.
            let words = command
                .trim_start_matches('/')
                .split_whitespace()
                .collect::<Vec<_>>();
            assert!(
                catalog::resolve(&words).is_some_and(|(_, used)| used == words.len()),
                "{command:?} doesn't name a command"
            );
            continue;
        }
        let complete = if command.ends_with(' ') {
            format!("{command}x")
        } else {
            command.to_owned()
        };
        let fits = match parse(&complete) {
            // A command given the wrong number of arguments parses as its usage page.
            ParsedInput::Command(Command::Docs { .. }) => command.starts_with("/docs"),
            ParsedInput::Command(_) => true,
            _ => false,
        };
        assert!(fits, "{command:?} doesn't parse as its command");
    }
}
