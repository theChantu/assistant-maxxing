//! Memory commands: remember, list, inspect, correct, forget, and export memories.

use chrono::TimeDelta;

use crate::{
    command::{export::serialize_export, outcome::NeutralArtifact, prelude::*},
    memory::{
        CreateMemoryOutcome, EditMemoryOutcome, MemoryError, MemoryFilter, MemoryId,
        SupersedeMemoryOutcome,
    },
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "remember",
        "/remember [project=<project-id>] <text>",
        ArgumentCount::Any,
        |args| {
            Command::Memory(MemoryCommand::Remember {
                content: args.text(),
            })
        },
    ),
    spec(
        "memory",
        "/memory [all|explicit|inferred]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Memory(MemoryCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "memory list",
        "/memory list [all|explicit|inferred]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Memory(MemoryCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "memory show",
        "/memory show <id>",
        ArgumentCount::AtMost(1),
        |args| Command::Memory(MemoryCommand::Show { id: args.first() }),
    ),
    spec(
        "memory edit",
        "/memory edit <id> <replacement>",
        ArgumentCount::Any,
        |args| {
            Command::Memory(MemoryCommand::Edit {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "memory supersede",
        "/memory supersede <id> <replacement>",
        ArgumentCount::Any,
        |args| {
            Command::Memory(MemoryCommand::Supersede {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "memory expire",
        "/memory expire <id> <days|never>",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Memory(MemoryCommand::Expire {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "memory forget",
        "/memory forget <id> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Memory(MemoryCommand::Forget {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "memory undo",
        "/memory undo <id> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Memory(MemoryCommand::Undo {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "memory why",
        "/memory why",
        ArgumentCount::Exactly(0),
        |_| Command::Memory(MemoryCommand::Explain),
    ),
    spec(
        "memory export",
        "/memory export [id|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Memory(MemoryCommand::Export {
                target: args.first(),
            })
        },
    ),
    spec(
        "memory inference",
        "/memory inference [on|off]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Memory(MemoryCommand::Inference {
                value: args.first(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum MemoryCommand {
    Remember { content: String },
    List { filter: Option<String> },
    Show { id: Option<String> },
    Edit { arguments: String },
    Supersede { arguments: String },
    Expire { arguments: String },
    Undo { arguments: String },
    Explain,
    Forget { arguments: String },
    Export { target: Option<String> },
    Inference { value: Option<String> },
}

impl MemoryCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Remember { .. } => "Remember",
            Self::List { .. } => "ListMemories",
            Self::Show { .. } => "ShowMemory",
            Self::Edit { .. } => "EditMemory",
            Self::Supersede { .. } => "SupersedeMemory",
            Self::Expire { .. } => "ExpireMemory",
            Self::Forget { .. } => "ForgetMemory",
            Self::Undo { .. } => "UndoCorrection",
            Self::Explain => "ExplainMemories",
            Self::Export { .. } => "ExportMemory",
            Self::Inference { .. } => "MemoryInference",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List { .. }
            | Self::Show { .. }
            | Self::Explain
            | Self::Export { .. }
            | Self::Inference { value: None } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: MemoryCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        MemoryCommand::Remember { content } => {
            let Some((scope, content)) = remember_arguments(&content) else {
                return Ok(validation("Usage: /remember [project=<project-id>] <text>"));
            };
            let outcome = match services
                .remember(user, content, scope, &context.origin.source, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return memory_failure(error),
            };
            Ok(match outcome {
                CreateMemoryOutcome::Created(memory) => {
                    mutated(format!("Remembered: {}", quoted(&memory)))
                }
                CreateMemoryOutcome::Promoted(memory) => mutated(format!(
                    "Remembered, and no longer just inferred: {}",
                    quoted(&memory)
                )),
                CreateMemoryOutcome::Existing(memory) => {
                    mutated(format!("Already remembered: {}", quoted(&memory)))
                }
                CreateMemoryOutcome::Reactivated(memory) => {
                    mutated(format!("Remembered again: {}", quoted(&memory)))
                }
                CreateMemoryOutcome::PreviouslyHandled => mutated(
                    "This remember request was previously handled; its memory is no longer present.",
                ),
                CreateMemoryOutcome::IdempotencyConflict => {
                    conflict("This remember request conflicts with an earlier request.")
                }
            })
        }
        MemoryCommand::List { filter } => {
            let filter_name = filter.as_deref();
            let filter = match filter_name {
                None | Some("all") => MemoryFilter::All,
                Some("explicit") => MemoryFilter::Explicit,
                Some("inferred") => MemoryFilter::Inferred,
                Some(_) => return Ok(validation("Usage: /memory [all|explicit|inferred]")),
            };
            let memories = match services
                .list_memories(user, filter, MEMORY_LIST_LIMIT)
                .await
            {
                Ok(memories) => memories,
                Err(error) => return memory_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::memory::presentation::memory_window(
                    &memories,
                    filter_name,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::memory::presentation::memories(
                    &memories,
                    user.timezone,
                    context.now,
                ))
            })
        }
        MemoryCommand::Show { id } => {
            let Some(id) = id.and_then(|value| value.parse::<MemoryId>().ok()) else {
                return Ok(validation("Usage: /memory show <id>"));
            };
            let memory = match services.show_memory(user, id).await {
                Ok(memory) => memory,
                Err(error) => return memory_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::memory::presentation::memory_detail_window(
                    &memory,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::memory::presentation::memory(
                    &memory,
                    user.timezone,
                    context.now,
                ))
            })
        }
        MemoryCommand::Edit { arguments } => {
            let Some(split_at) = arguments.find(char::is_whitespace) else {
                return Ok(validation("Usage: /memory edit <id> <replacement>"));
            };
            let id = &arguments[..split_at];
            let replacement = arguments[split_at..].trim();
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory edit <id> <replacement>"));
            };
            if replacement.is_empty() {
                return Ok(validation("Usage: /memory edit <id> <replacement>"));
            }
            let outcome = match services
                .edit_memory(user, id, replacement, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return memory_failure(error),
            };
            Ok(match outcome {
                EditMemoryOutcome::Updated(memory) => {
                    mutated(format!("Memory updated: {}", quoted(&memory)))
                }
                EditMemoryOutcome::Promoted(memory) => mutated(format!(
                    "Memory updated, and no longer just inferred: {}",
                    quoted(&memory)
                )),
                EditMemoryOutcome::NotFound => not_found("Memory not found."),
                EditMemoryOutcome::ContentConflict => {
                    conflict("An explicit memory with that content already exists.")
                }
            })
        }
        MemoryCommand::Supersede { arguments } => {
            let Some(split_at) = arguments.find(char::is_whitespace) else {
                return Ok(validation("Usage: /memory supersede <id> <replacement>"));
            };
            let id = &arguments[..split_at];
            let replacement = arguments[split_at..].trim();
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory supersede <id> <replacement>"));
            };
            if replacement.is_empty() {
                return Ok(validation("Usage: /memory supersede <id> <replacement>"));
            }
            let outcome = match services
                .supersede_memory(user, id, replacement, &context.origin.source, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return memory_failure(error),
            };
            Ok(match outcome {
                SupersedeMemoryOutcome::Superseded { replacement, .. } => {
                    mutated(format!("Memory replaced with: {}", quoted(&replacement)))
                }
                SupersedeMemoryOutcome::AlreadySuperseded(_) => {
                    conflict("That memory has already been replaced.")
                }
                SupersedeMemoryOutcome::NotFound => not_found("Memory not found."),
                SupersedeMemoryOutcome::ContentConflict => {
                    conflict("The replacement must differ from the superseded memory.")
                }
                SupersedeMemoryOutcome::PreviouslyHandled => mutated(
                    "This supersession was previously handled; its replacement is no longer present.",
                ),
                SupersedeMemoryOutcome::IdempotencyConflict => {
                    conflict("This supersession conflicts with an earlier request.")
                }
            })
        }
        MemoryCommand::Expire { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, expiration] = fields.as_slice() else {
                return Ok(validation("Usage: /memory expire <id> <days|never>"));
            };
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory expire <id> <days|never>"));
            };
            let expires_at = if *expiration == "never" {
                None
            } else {
                let Ok(days) = expiration.parse::<u32>() else {
                    return Ok(validation("Usage: /memory expire <id> <days|never>"));
                };
                if days == 0 || days > MAX_MEMORY_EXPIRATION_DAYS {
                    return Ok(validation(format!(
                        "Memory expiration must be between 1 and {MAX_MEMORY_EXPIRATION_DAYS} days, or never."
                    )));
                }
                Some(context.occurred_at + TimeDelta::days(i64::from(days)))
            };
            match services
                .set_memory_expiration(user, id, expires_at, context.now)
                .await
            {
                Ok(true) => Ok(mutated(expires_at.map_or_else(
                    || "Memory expiration cleared.".to_owned(),
                    |expires_at| {
                        format!(
                            "Memory will expire {}.",
                            crate::command::readable::short_time(
                                expires_at,
                                user.timezone,
                                context.now
                            )
                        )
                    },
                ))),
                Ok(false) => Ok(not_found("Memory not found.")),
                Err(error) => memory_failure(error),
            }
        }
        MemoryCommand::Explain => match services.answer_memories(user, context.now).await {
            Ok(answer) => Ok(CommandOutcome {
                window: Some(crate::memory::presentation::answer_memories_window(
                    answer.as_ref(),
                    user.timezone,
                    context.now,
                )),
                ..display(crate::memory::presentation::answer_memories(
                    answer.as_ref(),
                    user.timezone,
                    context.now,
                ))
            }),
            Err(error) => memory_failure(error),
        },
        MemoryCommand::Undo { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /memory undo <id> confirm"));
            };
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory undo <id> confirm"));
            };
            match services.undo_correction(user, id, context.now).await {
                Ok(undone) => Ok(mutated(crate::memory::presentation::undone_correction(
                    &undone,
                ))),
                Err(error) => memory_failure(error),
            }
        }
        MemoryCommand::Forget { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, "confirm"] = fields.as_slice() else {
                return Ok(validation("Usage: /memory forget <id> confirm"));
            };
            let Ok(id) = id.parse::<MemoryId>() else {
                return Ok(validation("Usage: /memory forget <id> confirm"));
            };
            match services.forget_memory(user, id).await {
                Ok(true) => Ok(mutated("Memory permanently forgotten.")),
                Ok(false) => Ok(not_found("Memory not found.")),
                Err(error) => memory_failure(error),
            }
        }
        MemoryCommand::Export { target } => {
            let target = match target.as_deref() {
                None | Some("all") => None,
                Some(id) => match id.parse::<MemoryId>() {
                    Ok(id) => Some(id),
                    Err(_) => return Ok(validation("Usage: /memory export [id|all]")),
                },
            };
            let export = match services.export_memories(user, target).await {
                Ok(export) => export,
                Err(error) => return memory_failure(error),
            };
            let Some(bytes) = serialize_export(&export).map_err(CommandError::internal)? else {
                return Ok(input_too_large(
                    "Memory export exceeds the 10 MiB export limit.",
                ));
            };
            let file_name = target
                .map(|id| format!("memory-{id}.json"))
                .unwrap_or_else(|| "memories.json".to_owned());
            Ok(CommandOutcome {
                artifact: Some(NeutralArtifact {
                    file_name,
                    media_type: "application/json".to_owned(),
                    bytes,
                }),
                ..CommandOutcome::default()
            })
        }
        MemoryCommand::Inference { value } => {
            let Some(value) = value else {
                let enabled = match services.memory_inference_enabled(user).await {
                    Ok(enabled) => enabled,
                    Err(error) => return memory_failure(error),
                };
                return Ok(display(inference_status(enabled)));
            };
            let enabled = match value.as_str() {
                "on" => true,
                "off" => false,
                _ => return Ok(validation("Usage: /memory inference [on|off]")),
            };
            if let Err(error) = services
                .set_memory_inference_enabled(user, enabled, context.now)
                .await
            {
                return memory_failure(error);
            }
            Ok(mutated(inference_status(enabled)))
        }
    }
}

pub(crate) const MAX_MEMORY_EXPIRATION_DAYS: u32 = 3_650;

pub(crate) const MEMORY_LIST_LIMIT: u32 = 20;

/// Splits `/remember [project=<project-id>] <text>` into its scope and text.
pub(crate) fn remember_arguments(arguments: &str) -> Option<(crate::memory::MemoryScope, &str)> {
    use crate::memory::MemoryScope;

    let arguments = arguments.trim();
    let (scope, content) = match arguments.strip_prefix("project=") {
        Some(rest) => {
            let (id, content) = rest.split_once(char::is_whitespace)?;
            (MemoryScope::Project(id.parse().ok()?), content.trim())
        }
        None => (MemoryScope::General, arguments),
    };
    (!content.is_empty()).then_some((scope, content))
}

pub(crate) fn memory_failure(error: MemoryError) -> Result<CommandOutcome, CommandError> {
    match error {
        MemoryError::InvalidContent
        | MemoryError::ObviousSecret
        | MemoryError::InvalidQuery
        | MemoryError::InvalidListLimit
        | MemoryError::InvalidContextLimit
        | MemoryError::InvalidConfidence
        | MemoryError::InvalidExtractorMetadata
        | MemoryError::InvalidExpiration
        | MemoryError::InvalidIdempotencyKey
        | MemoryError::InvalidSelection
        | MemoryError::TooManyCandidates => {
            Ok(validation("Memory input is invalid or exceeds its limit."))
        }
        MemoryError::NotFound => Ok(not_found("Memory not found.")),
        MemoryError::ProjectNotFound => Ok(not_found("Project not found or archived.")),
        MemoryError::ProjectMemoryLimit => Ok(conflict(
            "This project already has its maximum number of attached memories.",
        )),
        MemoryError::ScopeConflict(id) => Ok(conflict(format!(
            "Memory {id} already says this in another scope. Move it with /project attach or /project detach."
        ))),
        MemoryError::Forbidden => Ok(forbidden("This memory operation is not permitted.")),
        MemoryError::ExportTooLarge => {
            Ok(input_too_large("Memory export exceeds the export limit."))
        }
        MemoryError::InferenceUnavailable => Ok(conflict(
            "Automatic memory inference is unavailable because its extraction model is missing, disabled, or unsupported.",
        )),
        MemoryError::InferenceDisabled
        | MemoryError::JobTransitionConflict
        | MemoryError::InvocationMemoryConflict => Ok(conflict(
            "The memory operation conflicts with its current state.",
        )),
        MemoryError::Orm(_)
        | MemoryError::Catalog(_)
        | MemoryError::InvalidStoredValue(_)
        | MemoryError::InvalidTimestamp
        | MemoryError::InvalidId(_) => Err(CommandError::internal(error)),
    }
}

pub(crate) fn inference_status(enabled: bool) -> &'static str {
    if enabled {
        "Automatic inferred memory retrieval and extraction is on."
    } else {
        "Automatic inferred memory retrieval and extraction is off. Existing inferred memories are retained."
    }
}

/// A memory's content on one line, short enough to confirm what was saved.
fn quoted(memory: &crate::memory::MemoryRecord) -> String {
    crate::command::presentation::truncate_chars(
        &crate::command::presentation::one_line(&memory.content),
        96,
    )
}
