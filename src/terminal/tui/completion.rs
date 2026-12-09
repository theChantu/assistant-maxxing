use super::*;

pub(super) struct CommandHints {
    pub(super) specs: Vec<&'static CommandSpec>,
    pub(super) argument_mode: bool,
}

impl CommandHints {
    /// One row per hint: the command's full path, or its usage once arguments are being typed.
    pub(super) fn labels(&self) -> Vec<String> {
        self.specs
            .iter()
            .map(|spec| {
                if self.argument_mode {
                    spec.usage.to_owned()
                } else {
                    format!("/{}", spec.name)
                }
            })
            .collect()
    }
}

pub(super) fn command_hints(input: &str) -> Option<CommandHints> {
    let command = input.strip_prefix('/')?;
    if !command.contains(char::is_whitespace) {
        // Typing the first word: one hint per group or single command.
        let specs = crate::command::catalog::top_level()
            .into_iter()
            .filter(|name| name.starts_with(command))
            .filter_map(group_hint)
            .take(MAX_COMMAND_HINTS)
            .collect::<Vec<_>>();
        return (!specs.is_empty()).then_some(CommandHints {
            specs,
            argument_mode: false,
        });
    }
    // Inside a group: the actions whose path starts with what has been typed so far.
    let typed = command.split_whitespace().collect::<Vec<_>>().join(" ");
    let prefix = if command.ends_with(char::is_whitespace) {
        format!("{typed} ")
    } else {
        typed
    };
    let actions = commands()
        .iter()
        .filter(|spec| spec.name.starts_with(&prefix))
        .take(MAX_COMMAND_HINTS)
        .collect::<Vec<_>>();
    if !actions.is_empty() {
        return Some(CommandHints {
            specs: actions,
            argument_mode: false,
        });
    }
    // A complete command followed by its arguments: show its usage.
    let words = command.split_whitespace().collect::<Vec<_>>();
    let (spec, _) = crate::command::catalog::resolve(&words)?;
    Some(CommandHints {
        specs: vec![spec],
        argument_mode: true,
    })
}

/// The hint for a group or single command: the bare group's listing, else its first command.
pub(super) fn group_hint(name: &'static str) -> Option<&'static CommandSpec> {
    crate::command::catalog::find(name).or_else(|| crate::command::catalog::in_group(name).next())
}

/// Whether completing `spec` from its first word should open the group's actions.
pub(super) fn opens_group(spec: &CommandSpec) -> bool {
    !spec.name.contains(' ')
        && crate::command::catalog::in_group(spec.group())
            .nth(1)
            .is_some()
}

// The input cursor is always at the end. Keep everything preceding the current token verbatim.
pub(super) fn argument_slot(input: &str) -> Option<(CompletionSource, usize)> {
    let Some(end) = input.rfind(char::is_whitespace) else {
        let name = input.strip_prefix('/')?;
        let spec = crate::command::catalog::find(name)?;
        let source = spec.completion_source(&[])?;
        // Keep command-name navigation for prefixes such as /model and /model browse.
        if commands()
            .iter()
            .any(|other| other.name != name && other.name.starts_with(name))
        {
            return None;
        }
        return Some((source, input.len()));
    };
    let start = end + input[end..].chars().next()?.len_utf8();
    let preceding = input[..end]
        .strip_prefix('/')?
        .split_whitespace()
        .collect::<Vec<_>>();
    let (spec, used) = crate::command::catalog::resolve(&preceding)?;
    Some((spec.completion_source(&preceding[used..])?, start))
}

#[derive(Default)]
pub(super) struct ArgumentCompletions {
    pub(super) source: Option<CompletionSource>,
    pub(super) values: Vec<CompletionValue>,
    pub(super) pending:
        Option<tokio::task::JoinHandle<Result<Vec<CompletionValue>, LocalControlError>>>,
}

impl Drop for ArgumentCompletions {
    fn drop(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
    }
}
