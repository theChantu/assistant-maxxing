//! Skill commands: run, inspect, revise, import, and export taught procedures.

use crate::{
    command::{catalog::complete_skill, outcome::NeutralArtifact, prelude::*},
    conversation::commands::{append_turn_outcome, conversation_error},
    skill::{
        MAX_DESCRIPTION_BYTES, MAX_INSTRUCTIONS_BYTES, Skill, SkillError,
        file::{MAX_SKILL_FILE_BYTES, SkillFileError},
    },
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec("skill", "/skill", ArgumentCount::Exactly(0), |_| {
        Command::Skill(SkillCommand::List)
    }),
    spec(
        "skill list",
        "/skill list",
        ArgumentCount::Exactly(0),
        |_| Command::Skill(SkillCommand::List),
    ),
    spec(
        "skill run",
        "/skill run <name> [request]",
        ArgumentCount::Any,
        |args| {
            Command::Skill(SkillCommand::Run {
                arguments: args.text(),
            })
        },
    )
    .with_completion(complete_skill),
    spec(
        "skill show",
        "/skill show <name> [revision]",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Skill(SkillCommand::Show {
                arguments: args.text(),
            })
        },
    )
    .with_completion(complete_skill),
    spec(
        "skill history",
        "/skill history <name>",
        ArgumentCount::AtMost(1),
        |args| Command::Skill(SkillCommand::History { name: args.first() }),
    )
    .with_completion(complete_skill),
    spec(
        "skill rollback",
        "/skill rollback <name> <revision>",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Skill(SkillCommand::Rollback {
                arguments: args.text(),
            })
        },
    )
    .with_completion(complete_skill),
    spec(
        "skill diff",
        "/skill diff <name> <from-revision> [to-revision]",
        ArgumentCount::AtMost(3),
        |args| {
            Command::Skill(SkillCommand::Diff {
                arguments: args.text(),
            })
        },
    )
    .with_completion(complete_skill),
    spec(
        "skill delete",
        "/skill delete <name> confirm",
        ArgumentCount::AtMost(2),
        |args| {
            Command::Skill(SkillCommand::Delete {
                arguments: args.text(),
            })
        },
    )
    .with_completion(complete_skill),
    spec(
        "skill export",
        "/skill export <name>",
        ArgumentCount::Exactly(1),
        |args| Command::Skill(SkillCommand::Export { name: args.first() }),
    )
    .with_completion(complete_skill),
    spec(
        "skill import",
        "/skill import <https-url|absolute-path> [confirm <code>]",
        ArgumentCount::Any,
        |args| {
            Command::Skill(SkillCommand::Import {
                arguments: args.text(),
            })
        },
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum SkillCommand {
    List,
    Run { arguments: String },
    Show { arguments: String },
    History { name: Option<String> },
    Diff { arguments: String },
    Rollback { arguments: String },
    Delete { arguments: String },
    Export { name: Option<String> },
    Import { arguments: String },
}

impl SkillCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::List => "ListSkills",
            Self::Run { .. } => "RunSkill",
            Self::Show { .. } => "ShowSkill",
            Self::History { .. } => "SkillHistory",
            Self::Rollback { .. } => "RollbackSkill",
            Self::Delete { .. } => "DeleteSkill",
            Self::Diff { .. } => "DiffSkill",
            Self::Export { .. } => "ExportSkill",
            Self::Import { .. } => "ImportSkill",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            // Running a skill is a conversation turn.
            Self::Run { .. } => CommandClass::Turn,
            Self::List
            | Self::Show { .. }
            | Self::History { .. }
            | Self::Export { .. }
            | Self::Diff { .. } => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: SkillCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        SkillCommand::List => match services.list_skills(user).await {
            Ok(skills) => Ok(CommandOutcome {
                window: Some(crate::skill::presentation::skill_window(&skills)),
                ..display(crate::skill::presentation::skills(&skills))
            }),
            Err(error) => skill_failure(error),
        },
        SkillCommand::Run { arguments } => {
            let Some((name, request)) = split_argument(&arguments)
                .or_else(|| (!arguments.trim().is_empty()).then_some((arguments.trim(), "")))
            else {
                return Ok(validation("Usage: /skill run <name> [request]"));
            };
            let skill = match services.show_skill(user, name, None).await {
                Ok(skill) => skill,
                Err(error) => return skill_failure(error),
            };
            let turn = services
                .submit_turn(
                    user,
                    context.origin,
                    &skill_request(&skill, request),
                    context.now,
                )
                .await
                .map_err(conversation_error)?;
            let mut outcome = CommandOutcome::default();
            append_turn_outcome(&mut outcome, turn, user.timezone, context.now);
            Ok(outcome)
        }
        SkillCommand::Show { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let (name, revision) = match fields.as_slice() {
                [name] => (*name, None),
                [name, revision] => match revision.parse::<u64>() {
                    Ok(revision) if revision > 0 => (*name, Some(revision)),
                    _ => return Ok(validation("Usage: /skill show <name> [revision]")),
                },
                _ => return Ok(validation("Usage: /skill show <name> [revision]")),
            };
            match services.show_skill(user, name, revision).await {
                Ok(skill) => Ok(CommandOutcome {
                    window: Some(crate::skill::presentation::skill_detail_window(
                        &skill,
                        user.timezone,
                        context.now,
                    )),
                    ..display(crate::skill::presentation::skill(
                        &skill,
                        user.timezone,
                        context.now,
                    ))
                }),
                Err(error) => skill_failure(error),
            }
        }
        SkillCommand::History { name } => {
            let Some(name) = name else {
                return Ok(validation("Usage: /skill history <name>"));
            };
            match services.skill_history(user, &name).await {
                Ok(revisions) => {
                    let name = name.to_ascii_lowercase();
                    Ok(CommandOutcome {
                        window: Some(crate::skill::presentation::skill_history_window(
                            &name,
                            &revisions,
                            user.timezone,
                            context.now,
                        )),
                        ..display(crate::skill::presentation::skill_history(
                            &name,
                            &revisions,
                            user.timezone,
                            context.now,
                        ))
                    })
                }
                Err(error) => skill_failure(error),
            }
        }
        SkillCommand::Rollback { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [name, revision] = fields.as_slice() else {
                return Ok(validation("Usage: /skill rollback <name> <revision>"));
            };
            let Ok(revision) = revision.parse::<u64>() else {
                return Ok(validation("Usage: /skill rollback <name> <revision>"));
            };
            match services
                .rollback_skill(user, name, revision, context.now)
                .await
            {
                Ok(skill) => Ok(mutated(format!(
                    "Skill {} restored from revision {revision} as revision {}.",
                    skill.name, skill.revision
                ))),
                Err(error) => skill_failure(error),
            }
        }
        SkillCommand::Delete { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [name, "confirm"] = fields.as_slice() else {
                return Ok(validation(
                    "Usage: /skill delete <name> confirm. This deletes every revision.",
                ));
            };
            match services.delete_skill(user, name).await {
                Ok(()) => Ok(mutated(format!(
                    "Skill {} and its history were deleted.",
                    name.to_ascii_lowercase()
                ))),
                Err(error) => skill_failure(error),
            }
        }
        SkillCommand::Diff { arguments } => {
            let usage = || validation("Usage: /skill diff <name> <from-revision> [to-revision]");
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let (name, from, to) = match fields.as_slice() {
                [name, from] => (*name, from.parse::<u64>(), Ok(None)),
                [name, from, to] => (*name, from.parse::<u64>(), to.parse::<u64>().map(Some)),
                _ => return Ok(usage()),
            };
            let (Ok(from), Ok(to)) = (from, to) else {
                return Ok(usage());
            };
            let (old, new) = match (
                services.show_skill(user, name, Some(from)).await,
                services.show_skill(user, name, to).await,
            ) {
                (Ok(old), Ok(new)) => (old, new),
                (Err(error), _) | (_, Err(error)) => return skill_failure(error),
            };
            Ok(display(crate::skill::presentation::skill_diff(&old, &new)))
        }
        SkillCommand::Export { name } => {
            let Some(name) = name else {
                return Ok(validation("Usage: /skill export <name>"));
            };
            match services.export_skill(user, &name).await {
                Ok(text) => Ok(CommandOutcome {
                    artifact: Some(NeutralArtifact {
                        file_name: "SKILL.md".to_owned(),
                        media_type: "text/markdown".to_owned(),
                        bytes: text.into_bytes(),
                    }),
                    ..CommandOutcome::default()
                }),
                Err(error) => skill_failure(error),
            }
        }
        SkillCommand::Import { arguments } => {
            let (source, code) = split_import_confirmation(&arguments);
            if source.is_empty() {
                return Ok(validation(
                    "Usage: /skill import <https-url|absolute-path> [confirm <code>]",
                ));
            }
            let Some(code) = code else {
                let preview = match services.preview_skill_import(user, source).await {
                    Ok(preview) => preview,
                    Err(error) => return skill_file_failure(error),
                };
                return Ok(display(format!(
                    "{}\n\nTo save it, run /skill import {source} confirm {}",
                    preview.draft.review_text(),
                    preview.code
                )));
            };
            match services.import_skill(user, source, code, context.now).await {
                Ok(skill) => Ok(mutated(format!(
                    "Imported skill {} as revision {}.",
                    skill.name, skill.revision
                ))),
                Err(error) => skill_file_failure(error),
            }
        }
    }
}

/// The chat message sent when the owner runs a skill. The owner approved these instructions,
/// so they are sent as the owner's own request rather than as untrusted data.
pub(crate) fn skill_request(skill: &Skill, request: &str) -> String {
    let request = request.trim();
    let request = if request.is_empty() {
        "(none; follow the skill as written)"
    } else {
        request
    };
    format!(
        "Use my saved skill \"{}\" (revision {}) for this request.\nSkill instructions:\n{}\n\nRequest: {request}",
        skill.name, skill.revision, skill.instructions
    )
}

pub(crate) fn skill_failure(error: SkillError) -> Result<CommandOutcome, CommandError> {
    match error {
        SkillError::InvalidName => Ok(validation(
            "Skill names use lowercase letters, digits, and hyphens, like compare-listing.",
        )),
        SkillError::NotFound => Ok(not_found("Skill not found. Run /skill to list yours.")),
        SkillError::RevisionNotFound => Ok(not_found(
            "That skill revision doesn't exist. Run /skill history <name> to list them.",
        )),
        SkillError::AlreadyCurrent => Ok(conflict("That revision is already the current one.")),
        SkillError::Forbidden => Ok(forbidden("This skill operation is not permitted.")),
        SkillError::InvalidDescription
        | SkillError::InvalidInstructions
        | SkillError::InvalidIdempotencyKey => Ok(validation("Skill input is invalid.")),
        SkillError::Limit | SkillError::StaleRevision { .. } => Ok(conflict(
            "The skill operation conflicts with its current state.",
        )),
        SkillError::Database(_) | SkillError::InvalidStoredValue(_) => {
            Err(CommandError::internal(error))
        }
    }
}

/// Splits `<source> confirm <code>` from the right, so sources may contain spaces.
pub(crate) fn split_import_confirmation(arguments: &str) -> (&str, Option<&str>) {
    let arguments = arguments.trim();
    if let Some((rest, code)) = arguments.rsplit_once(char::is_whitespace)
        && let Some(source) = rest.trim_end().strip_suffix("confirm")
        && source.ends_with(char::is_whitespace)
    {
        return (source.trim_end(), Some(code));
    }
    (arguments, None)
}

pub(crate) fn skill_file_failure(error: SkillFileError) -> Result<CommandOutcome, CommandError> {
    match error {
        SkillFileError::Skill(SkillError::InvalidDescription) => Ok(validation(format!(
            "The skill description must be 1 to {MAX_DESCRIPTION_BYTES} bytes."
        ))),
        SkillFileError::Skill(SkillError::InvalidInstructions) => Ok(validation(format!(
            "The skill instructions must be 1 to {MAX_INSTRUCTIONS_BYTES} bytes. Shorten the file's body and try again."
        ))),
        SkillFileError::Skill(error) => skill_failure(error),
        SkillFileError::InvalidSource => Ok(validation(
            "Import from an https:// URL. The owner may also use an absolute file path.",
        )),
        SkillFileError::Unavailable => Ok(not_found("The skill file could not be read.")),
        SkillFileError::TooLarge => Ok(input_too_large(format!(
            "Skill files are limited to {MAX_SKILL_FILE_BYTES} bytes."
        ))),
        SkillFileError::ConfirmationMismatch => Ok(conflict(
            "The file or the skill changed since the preview. Run /skill import <source> again to review it.",
        )),
        SkillFileError::MissingFrontmatter
        | SkillFileError::MissingField(_)
        | SkillFileError::InvalidField(_)
        | SkillFileError::NotUtf8 => Ok(validation(format!(
            "That isn't a valid SKILL.md file: {error}."
        ))),
    }
}
