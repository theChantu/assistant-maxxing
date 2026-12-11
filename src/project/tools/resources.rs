//! Attaching and detaching a project's todos, reminders, memories, and routines from chat.
//! The owner names the project in their own words; the approval shows both resolved targets
//! and is bound to the project's revision.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    model::types::ToolDefinition,
    project::{
        Project, ProjectError, ProjectMutationOutcome, ProjectResourceInfo, ProjectResourceKind,
        store::ProjectStore,
    },
};

use crate::project::tools::{ProjectMatch, error_result, find_active_project, map_project_error};
use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolGroup, ToolPreparation, ToolPrepareFuture,
    ToolRequestContext, ToolRisk,
};

pub(crate) struct ChangeProjectResourceTool(pub(crate) ProjectStore);

/// The resource ID that names the conversation the owner is talking in.
const CURRENT_CONVERSATION: &str = "current";

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Attach,
    Detach,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    project: String,
    action: Action,
    kind: String,
    resource_id: String,
    // Added by preparation: the project revision the approval is bound to.
    expected_revision: Option<u64>,
}

struct Parsed {
    project: String,
    action: Action,
    kind: ProjectResourceKind,
    resource_id: String,
    expected_revision: Option<u64>,
}

fn parse(value: &Value) -> Result<Parsed, ToolError> {
    let args: Arguments =
        serde_json::from_value(value.clone()).map_err(|_| ToolError::InvalidArguments)?;
    let project = args.project.trim();
    let resource_id = args.resource_id.trim();
    let kind: ProjectResourceKind = args.kind.parse().map_err(map_project_error)?;
    let current_conversation =
        kind == ProjectResourceKind::Conversation && resource_id == CURRENT_CONVERSATION;
    if project.is_empty()
        || project.len() > 200
        || (!current_conversation && uuid::Uuid::parse_str(resource_id).is_err())
    {
        return Err(ToolError::InvalidArguments);
    }
    Ok(Parsed {
        project: project.to_owned(),
        action: args.action,
        kind,
        resource_id: resource_id.to_owned(),
        expected_revision: args.expected_revision,
    })
}

/// What the owner approves, naming both targets.
fn summary(args: &Parsed, project: &Project, resource: &ProjectResourceInfo) -> String {
    let (verb, preposition) = match args.action {
        Action::Attach => ("Attach", "to"),
        Action::Detach => ("Detach", "from"),
    };
    let mut summary = format!(
        "{verb} {} {:?} ({}) {preposition} project {:?} ({}; revision {}).",
        args.kind.as_str(),
        resource.label,
        args.resource_id,
        project.name,
        project.id,
        project.revision
    );
    // A memory attached to a project applies only there; say what the change does to it.
    if args.kind == ProjectResourceKind::Memory {
        summary.push_str(match args.action {
            Action::Attach => " It will then apply only in this project.",
            Action::Detach => " It will apply in every conversation again.",
        });
    }
    summary
}

/// Whether the change can apply as proposed, or the result explaining why not.
fn membership_problem(
    args: &Parsed,
    project: &Project,
    resource: &ProjectResourceInfo,
) -> Option<Value> {
    match (args.action, resource.project_id) {
        (Action::Attach, Some(id)) if id == project.id => Some(error_result("already_attached")),
        (Action::Attach, Some(id)) => Some(json!({
            "error": "attached_to_another_project",
            "project_id": id.to_string()
        })),
        (Action::Detach, attached) if attached != Some(project.id) => {
            Some(error_result("not_attached"))
        }
        _ => None,
    }
}

impl Tool for ChangeProjectResourceTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Projects
    }

    fn name(&self) -> &'static str {
        "change_project_resource"
    }
    fn version(&self) -> u32 {
        1
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: "Propose attaching an owned todo, reminder, memory, routine, or conversation to an active project, or detaching it. Pass the owner's project name or partial name verbatim, or an ID only when the owner selected it. Get the resource ID from a list or search tool first. If selection is required, ask which project they meant. A resource belongs to at most one project.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "project": {"type": "string"},
                    "action": {"type": "string", "enum": ["attach", "detach"]},
                    "kind": {"type": "string", "enum": ["todo", "reminder", "memory", "routine", "conversation"]},
                    "resource_id": {"type": "string", "description": "The todo, reminder, memory, routine, or conversation ID. For the conversation you are in, use \"current\"."}
                },
                "required": ["project", "action", "kind", "resource_id"],
                "additionalProperties": false
            }),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let mut args = parse(arguments)?;
            if args.resource_id == CURRENT_CONVERSATION {
                let Some(source) = &context.source else {
                    return Ok(ToolPreparation::ImmediateResult(error_result(
                        "no_current_conversation",
                    )));
                };
                args.resource_id.clone_from(&source.conversation_id);
            }
            let project = match find_active_project(&self.0, context.user_id, &args.project).await?
            {
                ProjectMatch::NotFound => {
                    return Ok(ToolPreparation::ImmediateResult(error_result(
                        "project_not_found",
                    )));
                }
                ProjectMatch::Several(candidates) => {
                    let choices: Vec<_> = candidates
                        .iter()
                        .map(|p| format!("{} ({})", p.name, p.id))
                        .collect();
                    return Ok(ToolPreparation::ImmediateResult(json!({
                        "status": "selection_required",
                        "choices": choices
                    })));
                }
                ProjectMatch::One { project, by_id } => {
                    if args
                        .expected_revision
                        .is_some_and(|revision| !by_id || revision != project.revision)
                    {
                        return Ok(ToolPreparation::ImmediateResult(error_result(
                            "stale_revision",
                        )));
                    }
                    project
                }
            };
            let Some(resource) = self
                .0
                .resource(context.user_id, args.kind, &args.resource_id)
                .await
                .map_err(map_project_error)?
            else {
                return Ok(ToolPreparation::ImmediateResult(error_result(
                    "resource_not_found",
                )));
            };
            if let Some(problem) = membership_problem(&args, &project, &resource) {
                return Ok(ToolPreparation::ImmediateResult(problem));
            }
            Ok(ToolPreparation::Bound {
                arguments: json!({
                    "project": project.id.to_string(),
                    "action": args.action,
                    "kind": args.kind.as_str(),
                    "resource_id": args.resource_id,
                    "expected_revision": project.revision
                }),
                summary: summary(&args, &project, &resource),
            })
        })
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = parse(arguments)?;
            let project_id = args
                .project
                .parse()
                .map_err(|_| ToolError::InvalidArguments)?;
            let revision = args.expected_revision.ok_or(ToolError::InvalidArguments)?;
            let outcome = match args.action {
                Action::Attach => {
                    self.0
                        .attach(
                            context.user_id,
                            project_id,
                            revision,
                            args.kind,
                            &args.resource_id,
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
                Action::Detach => {
                    self.0
                        .detach(
                            context.user_id,
                            project_id,
                            revision,
                            args.kind,
                            &args.resource_id,
                            &context.idempotency_key,
                            context.now,
                        )
                        .await
                }
            };
            match outcome {
                Ok(ProjectMutationOutcome::Applied(project)) => Ok(json!({
                    "status": "saved",
                    "project_id": project.id.to_string(),
                    "revision": project.revision
                })),
                Ok(ProjectMutationOutcome::Replayed(receipt)) => Ok(json!({
                    "status": "saved",
                    "project_id": receipt.project_id.to_string(),
                    "revision": receipt.resulting_revision
                })),
                Ok(ProjectMutationOutcome::IdempotencyConflict) => {
                    Ok(error_result("idempotency_conflict"))
                }
                Err(ProjectError::StaleRevision { .. }) => Ok(error_result("stale_revision")),
                Err(ProjectError::NotFound | ProjectError::Archived) => {
                    Ok(error_result("project_not_found"))
                }
                Err(ProjectError::ResourceNotFound) => Ok(error_result("resource_not_found")),
                Err(ProjectError::ResourceAlreadyAttached) => {
                    Ok(error_result("attached_to_another_project"))
                }
                Err(ProjectError::ResourceNotAttached) => Ok(error_result("not_attached")),
                Err(ProjectError::ResourceLimit) => Ok(error_result("resource_limit")),
                Err(error) => Err(map_project_error(error)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        identity::{IdentityStore, UserId},
        storage::connect_with_options,
        todo::{CreateTodoRequest, TodoMutationOutcome, store::TodoStore},
        transport::{test_delivery_target, test_principal},
    };

    use super::*;

    fn now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap()
    }

    async fn add_user(pool: &sqlx::SqlitePool, external_id: &str) -> UserId {
        IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal(external_id), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id
    }

    async fn add_todo(pool: &sqlx::SqlitePool, user: UserId, title: &str) -> String {
        match TodoStore::new(pool.clone())
            .create(user, &CreateTodoRequest::new(title), title, now())
            .await
            .unwrap()
        {
            TodoMutationOutcome::Applied(todo) => todo.id.to_string(),
            _ => panic!("todo creation should apply"),
        }
    }

    async fn add_project(store: &ProjectStore, user: UserId, name: &str) -> Project {
        match store.create(user, name, name, now()).await.unwrap() {
            ProjectMutationOutcome::Applied(project) => project,
            _ => panic!("project creation should apply"),
        }
    }

    fn request(user_id: UserId) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: chrono_tz::UTC,
            now: now(),
            source: None,
        }
    }

    fn context(user_id: UserId, key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::UTC,
            now: now(),
            idempotency_key: key.to_owned(),
            source: None,
            user_web_urls: Arc::new(Vec::new()),
        }
    }

    #[tokio::test]
    async fn the_current_conversation_is_attached_by_its_real_id() {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let owner = add_user(&pool, "owner").await;
        let store = ProjectStore::new(pool.clone());
        let project = add_project(&store, owner, "Apartment search").await;
        let text = "Let's compare Elm St and Oak Ave.";
        let inbound = crate::conversation::store::ConversationStore::new(pool.clone())
            .append_inbound(
                owner,
                &crate::transport::SourceEvent::new(
                    crate::transport::Transport::new("test").unwrap(),
                    crate::transport::ExternalId::new("scope").unwrap(),
                    crate::transport::OperationId::new("1").unwrap(),
                    text.as_bytes(),
                ),
                text,
                now(),
            )
            .await
            .unwrap();
        let tool = ChangeProjectResourceTool(store);
        let attach = json!({
            "project": "Apartment search",
            "action": "attach",
            "kind": "conversation",
            "resource_id": "current"
        });

        let mut in_conversation = request(owner);
        in_conversation.source = Some(crate::memory::MemorySource::new(
            inbound.conversation_id.clone(),
            inbound.message_id.clone(),
        ));
        let ToolPreparation::Bound { arguments, summary } =
            tool.prepare(in_conversation, &attach).await.unwrap()
        else {
            panic!("the current conversation should bind");
        };
        assert_eq!(arguments["resource_id"], inbound.conversation_id);
        assert_eq!(
            summary,
            format!(
                "Attach conversation \"2026-12-06: Let's compare Elm St and Oak Ave.\" ({}) to project \"Apartment search\" ({}; revision 1).",
                inbound.conversation_id, project.id
            )
        );
        // Without a conversation (as in a routine) there is nothing to attach.
        assert_eq!(
            tool.prepare(request(owner), &attach).await.unwrap(),
            ToolPreparation::ImmediateResult(json!({"error": "no_current_conversation"}))
        );
        // "current" names only a conversation.
        let mut todo = attach.clone();
        todo["kind"] = json!("todo");
        assert!(tool.validate(&todo).is_err());
    }

    #[tokio::test]
    async fn a_memory_card_says_attaching_limits_it_to_the_project() {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let owner = add_user(&pool, "owner").await;
        let store = ProjectStore::new(pool.clone());
        let project = add_project(&store, owner, "Apartment search").await;
        let crate::memory::CreateMemoryOutcome::Created(memory) =
            crate::memory::store::MemoryStore::new(pool.clone())
                .create_explicit(
                    owner,
                    "Parking matters",
                    crate::memory::MemoryCategory::Preference,
                    crate::memory::MemoryScope::General,
                    "memory",
                    None,
                    now(),
                )
                .await
                .unwrap()
        else {
            panic!("memory should be created");
        };
        let tool = ChangeProjectResourceTool(store.clone());
        let attach = json!({
            "project": "Apartment search",
            "action": "attach",
            "kind": "memory",
            "resource_id": memory.id.to_string()
        });
        let ToolPreparation::Bound { arguments, summary } =
            tool.prepare(request(owner), &attach).await.unwrap()
        else {
            panic!("attaching a memory should bind");
        };
        assert!(summary.ends_with(" It will then apply only in this project."));
        tool.execute(context(owner, "attach-memory"), &arguments)
            .await
            .unwrap();

        let mut detach = attach.clone();
        detach["action"] = json!("detach");
        let ToolPreparation::Bound { summary, .. } =
            tool.prepare(request(owner), &detach).await.unwrap()
        else {
            panic!("detaching a memory should bind");
        };
        assert!(summary.contains(&project.id.to_string()));
        assert!(summary.ends_with(" It will apply in every conversation again."));
    }

    #[tokio::test]
    async fn attach_and_detach_name_both_targets_and_bind_the_project_revision() {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let owner = add_user(&pool, "owner").await;
        let other = add_user(&pool, "other").await;
        let store = ProjectStore::new(pool.clone());
        let project = add_project(&store, owner, "Apartment search").await;
        add_project(&store, owner, "Apartment search notes").await;
        let todo = add_todo(&pool, owner, "Call the landlord").await;
        let tool = ChangeProjectResourceTool(store.clone());
        let attach = json!({
            "project": "apartment search",
            "action": "attach",
            "kind": "todo",
            "resource_id": todo
        });

        let ToolPreparation::Bound { arguments, summary } =
            tool.prepare(request(owner), &attach).await.unwrap()
        else {
            panic!("an exact name should bind one project");
        };
        assert_eq!(
            summary,
            format!(
                "Attach todo \"Call the landlord\" ({todo}) to project \"Apartment search\" ({}; revision 1).",
                project.id
            )
        );
        assert_eq!(arguments["project"], project.id.to_string());
        assert_eq!(arguments["expected_revision"], 1);
        // Approval re-prepares the bound arguments; they must bind identically.
        assert_eq!(
            tool.prepare(request(owner), &arguments).await.unwrap(),
            ToolPreparation::Bound {
                arguments: arguments.clone(),
                summary
            }
        );
        assert_eq!(
            tool.execute(context(owner, "attach"), &arguments)
                .await
                .unwrap()["revision"],
            2
        );

        // The approved proposal is now stale, and attaching again changes nothing.
        assert_eq!(
            tool.prepare(request(owner), &arguments).await.unwrap(),
            ToolPreparation::ImmediateResult(json!({"error": "stale_revision"}))
        );
        assert_eq!(
            tool.prepare(request(owner), &attach).await.unwrap(),
            ToolPreparation::ImmediateResult(json!({"error": "already_attached"}))
        );

        // A partial name matching two projects asks which one.
        let mut ambiguous = attach.clone();
        ambiguous["project"] = json!("apartment");
        let ToolPreparation::ImmediateResult(selection) =
            tool.prepare(request(owner), &ambiguous).await.unwrap()
        else {
            panic!("two matches need a selection");
        };
        assert_eq!(selection["status"], "selection_required");
        assert_eq!(selection["choices"].as_array().unwrap().len(), 2);

        // Another owner can't see the project or the todo.
        add_project(&store, other, "Apartment search").await;
        assert_eq!(
            tool.prepare(request(other), &attach).await.unwrap(),
            ToolPreparation::ImmediateResult(json!({"error": "resource_not_found"}))
        );

        let mut detach = attach.clone();
        detach["action"] = json!("detach");
        let ToolPreparation::Bound { arguments, summary } =
            tool.prepare(request(owner), &detach).await.unwrap()
        else {
            panic!("an attached todo can be detached");
        };
        assert!(summary.starts_with("Detach todo \"Call the landlord\""));
        assert!(summary.ends_with("revision 2)."));
        tool.execute(context(owner, "detach"), &arguments)
            .await
            .unwrap();
        assert_eq!(
            tool.prepare(request(owner), &detach).await.unwrap(),
            ToolPreparation::ImmediateResult(json!({"error": "not_attached"}))
        );
        assert!(
            tool.validate(
                &json!({"project": "x", "action": "move", "kind": "todo", "resource_id": todo})
            )
            .is_err()
        );
    }
}
