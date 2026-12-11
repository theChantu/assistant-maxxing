//! Project commands: create, list, resume, catch up on, and organise projects.

use crate::{
    application::{ApplicationServices, ResumeProjectError},
    command::{args::productivity_idempotency_key, prelude::*},
    conversation::{ConversationError, commands::conversation_error},
    identity::User,
    project::{
        ProjectError, ProjectId, ProjectListFilter, ProjectMutationOutcome, ProjectResourceKind,
    },
    transport::SourceEvent,
};

pub(crate) const SPECS: &[CommandSpec] = &[
    spec(
        "project create",
        "/project create <name>",
        ArgumentCount::Any,
        |args| Command::Project(ProjectCommand::Create { name: args.text() }),
    ),
    spec(
        "project",
        "/project [active|archived|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Project(ProjectCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "project list",
        "/project list [active|archived|all]",
        ArgumentCount::AtMost(1),
        |args| {
            Command::Project(ProjectCommand::List {
                filter: args.first(),
            })
        },
    ),
    spec(
        "project show",
        "/project show <project-id>",
        ArgumentCount::AtMost(1),
        |args| Command::Project(ProjectCommand::Show { id: args.first() }),
    ),
    spec(
        "project resume",
        "/project resume <project-id>",
        ArgumentCount::Exactly(1),
        |args| Command::Project(ProjectCommand::Resume { id: args.first() }),
    ),
    spec(
        "project notes",
        "/project notes <project-id>",
        ArgumentCount::Exactly(1),
        |args| Command::Project(ProjectCommand::Notes { id: args.first() }),
    ),
    spec(
        "project catchup",
        "/project catchup <project-id>",
        ArgumentCount::Exactly(1),
        |args| Command::Project(ProjectCommand::CatchUp { id: args.first() }),
    ),
    spec(
        "project rename",
        "/project rename <project-id> <revision> <name>",
        ArgumentCount::Any,
        |args| {
            Command::Project(ProjectCommand::Rename {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "project archive",
        "/project archive <project-id> <revision> confirm",
        ArgumentCount::AtMost(3),
        |args| {
            Command::Project(ProjectCommand::Archive {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "project attach",
        "/project attach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        ArgumentCount::AtMost(4),
        |args| {
            Command::Project(ProjectCommand::Attach {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "project detach",
        "/project detach <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        ArgumentCount::AtMost(4),
        |args| {
            Command::Project(ProjectCommand::Detach {
                arguments: args.text(),
            })
        },
    ),
    spec(
        "project dashboard",
        "/project dashboard",
        ArgumentCount::Exactly(0),
        |_| Command::Project(ProjectCommand::Dashboard),
    ),
    spec(
        "project review",
        "/project review",
        ArgumentCount::Exactly(0),
        |_| Command::Project(ProjectCommand::Review),
    ),
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ProjectCommand {
    Create { name: String },
    List { filter: Option<String> },
    Notes { id: Option<String> },
    Resume { id: Option<String> },
    CatchUp { id: Option<String> },
    Show { id: Option<String> },
    Rename { arguments: String },
    Archive { arguments: String },
    Attach { arguments: String },
    Detach { arguments: String },
    Dashboard,
    Review,
}

impl ProjectCommand {
    /// A content-free name for logs.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Create { .. } => "CreateProject",
            Self::List { .. } => "ListProjects",
            Self::Show { .. } => "ShowProject",
            Self::Notes { .. } => "ShowProjectNotes",
            Self::Resume { .. } => "ResumeProject",
            Self::CatchUp { .. } => "ShowProjectCatchUp",
            Self::Rename { .. } => "RenameProject",
            Self::Archive { .. } => "ArchiveProject",
            Self::Attach { .. } => "AttachProjectResource",
            Self::Detach { .. } => "DetachProjectResource",
            Self::Dashboard => "ShowProjectDashboard",
            Self::Review => "ShowProjectReview",
        }
    }

    pub(crate) fn class(&self) -> CommandClass {
        match self {
            Self::List { .. }
            | Self::Show { .. }
            | Self::Notes { .. }
            | Self::CatchUp { .. }
            | Self::Dashboard
            | Self::Review => CommandClass::Read,
            _ => CommandClass::Mutation,
        }
    }
}

pub(crate) async fn execute(
    services: &ApplicationServices,
    command: ProjectCommand,
    context: CommandContext<'_>,
) -> Result<CommandOutcome, CommandError> {
    let user = context.user;
    match command {
        ProjectCommand::Create { name } => {
            if name.is_empty() {
                return Ok(validation("Usage: /project create <name>"));
            }
            let key = project_idempotency_key(&context.origin.source, "create");
            let outcome = match services
                .create_project(user, &name, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return project_failure(error),
            };
            Ok(project_mutation_outcome(outcome, "Project created"))
        }
        ProjectCommand::List { filter } => {
            let filter_name = filter.as_deref().unwrap_or("active");
            let filter = match filter_name {
                "active" => ProjectListFilter::Active,
                "archived" => ProjectListFilter::Archived,
                "all" => ProjectListFilter::All,
                _ => return Ok(validation("Usage: /project [active|archived|all]")),
            };
            let projects = match services
                .list_projects(user, filter, PROJECT_LIST_LIMIT)
                .await
            {
                Ok(projects) => projects,
                Err(error) => return project_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::project::presentation::project_window(
                    &projects,
                    filter_name,
                )),
                ..display(crate::project::presentation::projects(&projects))
            })
        }
        ProjectCommand::Show { id } => {
            let Some(id) = id.and_then(|value| value.parse::<ProjectId>().ok()) else {
                return Ok(validation("Usage: /project show <project-id>"));
            };
            let details = match services.show_project(user, id).await {
                Ok(details) => details,
                Err(error) => return project_failure(error),
            };
            Ok(CommandOutcome {
                window: Some(crate::project::presentation::project_detail_window(
                    &details,
                    user.timezone,
                    context.now,
                )),
                ..display(crate::project::presentation::project(
                    &details,
                    user.timezone,
                    context.now,
                ))
            })
        }
        ProjectCommand::Resume { id } => {
            let Some(id) = id.and_then(|value| value.parse::<ProjectId>().ok()) else {
                return Ok(validation("Usage: /project resume <project-id>"));
            };
            let key = project_idempotency_key(&context.origin.source, "resume");
            match services.resume_project(user, id, &key, context.now).await {
                Ok(resumed) => Ok(mutated(crate::project::presentation::project_resumed(
                    &resumed,
                    user.timezone,
                    context.now,
                ))),
                Err(ResumeProjectError::Project(error)) => project_failure(error),
                Err(ResumeProjectError::Conversation(ConversationError::NotFound)) => {
                    Ok(not_found("Conversation not found."))
                }
                Err(ResumeProjectError::Conversation(error)) => Err(conversation_error(error)),
                Err(ResumeProjectError::Conflict) => Ok(conflict(
                    "The project changed while it was being resumed. Try again.",
                )),
            }
        }
        ProjectCommand::Notes { id } => {
            let Some(id) = id.and_then(|value| value.parse::<ProjectId>().ok()) else {
                return Ok(validation("Usage: /project notes <project-id>"));
            };
            let project = match services.show_project(user, id).await {
                Ok(details) => details.project,
                Err(error) => return project_failure(error),
            };
            match services.project_notes(user, id).await {
                Ok(notes) => Ok(CommandOutcome {
                    window: Some(crate::project::presentation::project_notes_window(
                        &project,
                        &notes,
                        user.timezone,
                        context.now,
                    )),
                    ..display(crate::project::presentation::project_notes(
                        &notes,
                        user.timezone,
                        context.now,
                    ))
                }),
                Err(error) => project_failure(error),
            }
        }
        ProjectCommand::CatchUp { id } => {
            let Some(id) = id.and_then(|value| value.parse::<ProjectId>().ok()) else {
                return Ok(validation("Usage: /project catchup <project-id>"));
            };
            match services.project_catch_up(user, id, context.now).await {
                Ok(catch_up) => Ok(display(crate::project::presentation::project_catch_up(
                    &catch_up,
                    user.timezone,
                    context.now,
                ))),
                Err(error) => project_failure(error),
            }
        }
        ProjectCommand::Rename { arguments } => {
            let Some((id, remainder)) = split_argument(&arguments) else {
                return Ok(project_rename_usage());
            };
            let Some((revision, name)) = split_argument(remainder) else {
                return Ok(project_rename_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<ProjectId>(), revision.parse::<u64>()) else {
                return Ok(project_rename_usage());
            };
            let key = project_idempotency_key(&context.origin.source, "rename");
            let outcome = match services
                .rename_project(user, id, revision, name, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return project_failure(error),
            };
            Ok(project_mutation_outcome(outcome, "Project renamed"))
        }
        ProjectCommand::Archive { arguments } => {
            let fields = arguments.split_whitespace().collect::<Vec<_>>();
            let [id, revision, "confirm"] = fields.as_slice() else {
                return Ok(project_archive_usage());
            };
            let (Ok(id), Ok(revision)) = (id.parse::<ProjectId>(), revision.parse::<u64>()) else {
                return Ok(project_archive_usage());
            };
            let key = project_idempotency_key(&context.origin.source, "archive");
            let outcome = match services
                .archive_project(user, id, revision, &key, context.now)
                .await
            {
                Ok(outcome) => outcome,
                Err(error) => return project_failure(error),
            };
            Ok(project_mutation_outcome(outcome, "Project archived"))
        }
        ProjectCommand::Attach { arguments } => {
            project_resource_mutation(services, user, &context, &arguments, true).await
        }
        ProjectCommand::Detach { arguments } => {
            project_resource_mutation(services, user, &context, &arguments, false).await
        }
        ProjectCommand::Dashboard => {
            let dashboard = match services.project_dashboard(user, context.now).await {
                Ok(dashboard) => dashboard,
                Err(error) => return project_failure(error),
            };
            Ok(display(crate::project::presentation::project_dashboard(
                &dashboard,
            )))
        }
        ProjectCommand::Review => {
            let review = match services.project_review(user, context.now).await {
                Ok(review) => review,
                Err(error) => return project_failure(error),
            };
            Ok(display(crate::project::presentation::project_review(
                &review,
                user.timezone,
                context.now,
            )))
        }
    }
}

pub(crate) const PROJECT_LIST_LIMIT: u32 = 20;

pub(crate) fn project_failure(error: ProjectError) -> Result<CommandOutcome, CommandError> {
    match error {
        ProjectError::InvalidName
        | ProjectError::InvalidIdempotencyKey
        | ProjectError::InvalidListLimit
        | ProjectError::InvalidResourceKind
        | ProjectError::InvalidNote
        | ProjectError::InvalidSettlement => {
            Ok(validation("Project input is invalid or exceeds its limit."))
        }
        ProjectError::NotFound
        | ProjectError::ResourceNotFound
        | ProjectError::NoteNotFound
        | ProjectError::NoteSourceNotFound => {
            Ok(not_found("Project or project resource not found."))
        }
        ProjectError::Forbidden => Ok(forbidden("This project operation is not permitted.")),
        ProjectError::ActiveLimit => Ok(conflict("The active project limit has been reached.")),
        ProjectError::Archived
        | ProjectError::StaleRevision { .. }
        | ProjectError::ResourceAlreadyAttached
        | ProjectError::ResourceLimit
        | ProjectError::ResourceNotAttached
        | ProjectError::NoteAlreadySettled
        | ProjectError::NoteLimit => Ok(conflict(
            "The project operation conflicts with its current state.",
        )),
        ProjectError::Database(_)
        | ProjectError::InvalidStoredValue(_)
        | ProjectError::InvalidTimestamp
        | ProjectError::InvalidId(_) => Err(CommandError::internal(error)),
    }
}

pub(crate) fn project_mutation_outcome(
    outcome: ProjectMutationOutcome,
    message: &str,
) -> CommandOutcome {
    match outcome {
        ProjectMutationOutcome::Applied(project) => mutated(format!(
            "{message}: {}",
            crate::command::presentation::one_line(&project.name)
        )),
        ProjectMutationOutcome::Replayed(_) => mutated("This project request was already handled."),
        ProjectMutationOutcome::IdempotencyConflict => {
            conflict("This project request conflicts with an earlier request.")
        }
    }
}

pub(crate) async fn project_resource_mutation(
    services: &ApplicationServices,
    user: &User,
    context: &CommandContext<'_>,
    arguments: &str,
    attach: bool,
) -> Result<CommandOutcome, CommandError> {
    let fields = arguments.split_whitespace().collect::<Vec<_>>();
    let [project_id, revision, kind, resource_id] = fields.as_slice() else {
        return Ok(project_resource_usage(attach));
    };
    let (Ok(project_id), Ok(revision), Ok(kind)) = (
        project_id.parse::<ProjectId>(),
        revision.parse::<u64>(),
        kind.parse::<ProjectResourceKind>(),
    ) else {
        return Ok(project_resource_usage(attach));
    };
    let action = if attach { "attach" } else { "detach" };
    let key = project_idempotency_key(&context.origin.source, action);
    let outcome = if attach {
        services
            .attach_project_resource(
                user,
                project_id,
                revision,
                kind,
                resource_id,
                &key,
                context.now,
            )
            .await
    } else {
        services
            .detach_project_resource(
                user,
                project_id,
                revision,
                kind,
                resource_id,
                &key,
                context.now,
            )
            .await
    };
    match outcome {
        Ok(outcome) => Ok(project_mutation_outcome(
            outcome,
            if attach {
                "Project resource attached"
            } else {
                "Project resource detached"
            },
        )),
        Err(error) => project_failure(error),
    }
}

pub(crate) fn project_rename_usage() -> CommandOutcome {
    validation("Usage: /project rename <project-id> <revision> <name>")
}

pub(crate) fn project_archive_usage() -> CommandOutcome {
    validation("Usage: /project archive <project-id> <revision> confirm")
}

pub(crate) fn project_resource_usage(attach: bool) -> CommandOutcome {
    validation(format!(
        "Usage: /project {} <project-id> <revision> <todo|reminder|memory|routine|conversation> <resource-id>",
        if attach { "attach" } else { "detach" }
    ))
}

pub(crate) fn project_idempotency_key(source: &SourceEvent, action: &str) -> String {
    productivity_idempotency_key("project", source, action)
}
