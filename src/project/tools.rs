pub(crate) mod notes;
pub(crate) mod resources;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    model::types::ToolDefinition,
    project::{
        Project, ProjectDetails, ProjectError, ProjectHealth, ProjectId, ProjectListFilter,
        ProjectReviewItem, store::ProjectStore,
    },
};

use crate::tools::{Tool, ToolContext, ToolError, ToolFuture, ToolGroup, ToolRisk};

const DEFAULT_LIST_LIMIT: u32 = 10;
const MAX_TOOL_LIST_LIMIT: u32 = 20;
const MAX_RESOURCE_IDS_PER_KIND: usize = 100;

pub(crate) struct CreateProjectTool(pub(crate) ProjectStore);

pub(crate) struct RenameProjectTool(pub(crate) ProjectStore);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RenameArguments {
    project: String,
    new_name: String,
    // Added by preparation when the target is bound to a specific revision.
    expected_revision: Option<u64>,
}

fn rename_arguments(value: &Value) -> Result<RenameArguments, ToolError> {
    let mut args: RenameArguments =
        serde_json::from_value(value.clone()).map_err(|_| ToolError::InvalidArguments)?;
    args.project = crate::project::validate_name(&args.project).map_err(map_project_error)?;
    args.new_name = crate::project::validate_name(&args.new_name).map_err(map_project_error)?;
    Ok(args)
}

impl Tool for RenameProjectTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Projects
    }

    fn name(&self) -> &'static str {
        "rename_project"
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
            description: "Propose renaming an active project. Pass the owner's project name or partial name verbatim; pass an ID only when the owner selected it. If selection is required, ask which project they meant.".into(),
            parameters:json!({
                "type":"object",
                "properties":{"project":{"type":"string"},"new_name":{"type":"string"}},
                "required":["project","new_name"],
                "additionalProperties":false
            }),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        rename_arguments(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    fn prepare<'a>(
        &'a self,
        context: crate::tools::ToolRequestContext,
        arguments: &'a Value,
    ) -> crate::tools::ToolPrepareFuture<'a> {
        use crate::tools::ToolPreparation;
        Box::pin(async move {
            let args = rename_arguments(arguments)?;
            match find_active_project(&self.0, context.user_id, &args.project).await? {
                ProjectMatch::NotFound => Ok(ToolPreparation::ImmediateResult(error_result(
                    "project_not_found",
                ))),
                ProjectMatch::One { project: p, by_id } => {
                    if args
                        .expected_revision
                        .is_some_and(|revision| !by_id || revision != p.revision)
                    {
                        return Ok(ToolPreparation::ImmediateResult(error_result(
                            "stale_revision",
                        )));
                    }
                    Ok(ToolPreparation::Bound {
                        arguments: json!({"project":p.id.to_string(),"new_name":args.new_name,"expected_revision":p.revision}),
                        summary: format!(
                            "Rename project {:?} → {:?} ({}; revision {}).",
                            p.name, args.new_name, p.id, p.revision
                        ),
                    })
                }
                ProjectMatch::Several(candidates) => {
                    let choices: Vec<_> = candidates
                        .iter()
                        .map(|p| {
                            (
                                format!("{} ({})", p.name, p.id),
                                format!("Rename project {} to {:?}", p.id, args.new_name),
                            )
                        })
                        .collect();
                    Ok(ToolPreparation::ImmediateResult(json!({
                        "status":"selection_required",
                        "new_name":args.new_name,
                        "choices":choices
                    })))
                }
            }
        })
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        use crate::project::ProjectMutationOutcome;
        Box::pin(async move {
            let args = rename_arguments(arguments)?;
            let id = args
                .project
                .parse()
                .map_err(|_| ToolError::InvalidArguments)?;
            let revision = args.expected_revision.ok_or(ToolError::InvalidArguments)?;
            match self
                .0
                .rename(
                    context.user_id,
                    id,
                    revision,
                    &args.new_name,
                    &context.idempotency_key,
                    context.now,
                )
                .await
            {
                Ok(ProjectMutationOutcome::Applied(p)) => {
                    Ok(json!({"project_id":p.id.to_string(),"revision":p.revision,"name":p.name}))
                }
                Ok(ProjectMutationOutcome::Replayed(r)) => Ok(
                    json!({"project_id":r.project_id.to_string(),"revision":r.resulting_revision,"name":args.new_name}),
                ),
                Ok(ProjectMutationOutcome::IdempotencyConflict) => {
                    Ok(error_result("idempotency_conflict"))
                }
                Err(ProjectError::StaleRevision { .. }) => Ok(error_result("stale_revision")),
                Err(ProjectError::NotFound | ProjectError::Archived) => {
                    Ok(error_result("project_not_found"))
                }
                Err(e) => Err(map_project_error(e)),
            }
        })
    }
}

/// The result of finding an active project by the owner's words.
pub(crate) enum ProjectMatch {
    NotFound,
    /// `by_id` is set when the query was the project's ID, which a bound approval requires.
    One {
        project: Project,
        by_id: bool,
    },
    Several(Vec<Project>),
}

/// Finds an active project by ID, exact name, or partial name (case-insensitive). An exact
/// name wins over partial matches.
pub(crate) async fn find_active_project(
    store: &ProjectStore,
    user_id: crate::identity::UserId,
    query: &str,
) -> Result<ProjectMatch, ToolError> {
    let projects = store
        .list(
            user_id,
            ProjectListFilter::Active,
            crate::project::MAX_LIST_LIMIT,
        )
        .await
        .map_err(map_project_error)?;
    let id = query.trim().parse::<ProjectId>().ok();
    let query = query.trim().to_lowercase();
    let mut matches: Vec<_> = projects
        .into_iter()
        .filter(|project| match id {
            Some(id) => project.id == id,
            None => project.name.to_lowercase().contains(&query),
        })
        .collect();
    if id.is_none() && matches.iter().any(|p| p.name.to_lowercase() == query) {
        matches.retain(|p| p.name.to_lowercase() == query);
    }
    Ok(match matches.len() {
        0 => ProjectMatch::NotFound,
        1 => ProjectMatch::One {
            project: matches.remove(0),
            by_id: id.is_some(),
        },
        _ => ProjectMatch::Several(matches),
    })
}

fn project_name(arguments: &Value) -> Result<String, ToolError> {
    let name = arguments
        .as_object()
        .filter(|fields| fields.len() == 1)
        .and_then(|fields| fields.get("name"))
        .and_then(Value::as_str)
        .ok_or(ToolError::InvalidArguments)?;
    crate::project::validate_name(name).map_err(map_project_error)
}

impl Tool for CreateProjectTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Projects
    }

    fn name(&self) -> &'static str {
        "create_project"
    }
    fn version(&self) -> u32 {
        1
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::InternalWrite
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Propose creating an empty project with the owner's chosen name.".into(),
            parameters: json!({"type":"object","properties":{"name":{"type":"string","minLength":1,"maxLength":crate::project::MAX_PROJECT_NAME_BYTES}},"required":["name"],"additionalProperties":false}),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        project_name(arguments).map(|_| ())
    }
    fn approval_summary(&self, arguments: &Value) -> Result<String, ToolError> {
        Ok(format!("Create project {:?}.", project_name(arguments)?))
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        use crate::project::ProjectMutationOutcome;
        Box::pin(async move {
            let name = project_name(arguments)?;
            match self
                .0
                .create(
                    context.user_id,
                    &name,
                    &context.idempotency_key,
                    context.now,
                )
                .await
            {
                Ok(ProjectMutationOutcome::Applied(project)) => {
                    Ok(json!({"project_id":project.id.to_string(),"revision":project.revision}))
                }
                Ok(ProjectMutationOutcome::Replayed(receipt)) => Ok(
                    json!({"project_id":receipt.project_id.to_string(),"revision":receipt.resulting_revision}),
                ),
                Ok(ProjectMutationOutcome::IdempotencyConflict) => {
                    Ok(error_result("idempotency_conflict"))
                }
                Err(ProjectError::ActiveLimit) => Ok(error_result("active_project_limit")),
                Err(error) => Err(map_project_error(error)),
            }
        })
    }
}

#[derive(Clone)]
pub(crate) struct ListProjectsTool {
    store: ProjectStore,
}

impl ListProjectsTool {
    pub(crate) const fn new(store: ProjectStore) -> Self {
        Self { store }
    }
}

impl Tool for ListProjectsTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Projects
    }

    fn name(&self) -> &'static str {
        "list_projects"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "List projects owned by the current user. Active projects are returned by default. This tool cannot change projects or their resources.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": ["active", "archived", "all"],
                        "description": "Defaults to active."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TOOL_LIST_LIMIT,
                        "description": "Defaults to 10."
                    }
                },
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_list(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments = parse_list(arguments)?;
            let projects = self
                .store
                .list(context.user_id, arguments.status.into(), arguments.limit)
                .await
                .map_err(map_project_error)?;
            Ok(json!({
                "projects": projects.iter().map(project_value).collect::<Vec<_>>()
            }))
        })
    }
}

#[derive(Clone)]
pub(crate) struct GetProjectTool {
    store: ProjectStore,
}

impl GetProjectTool {
    pub(crate) const fn new(store: ProjectStore) -> Self {
        Self { store }
    }
}

impl Tool for GetProjectTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Projects
    }

    fn name(&self) -> &'static str {
        "get_project"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Get one project owned by the current user and its attached resource IDs. This tool cannot read resources owned by another user or mutate membership.".to_owned(),
            parameters: project_id_schema(),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_project_id(arguments).map(|_| ())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let project_id = parse_project_id(arguments)?;
            match self.store.show(context.user_id, project_id).await {
                Ok(details) => Ok(details_value(&details)),
                Err(ProjectError::NotFound) => Ok(error_result("project_not_found")),
                Err(error) => Err(map_project_error(error)),
            }
        })
    }
}

#[derive(Clone)]
pub(crate) struct ProjectDashboardTool {
    store: ProjectStore,
}

impl ProjectDashboardTool {
    pub(crate) const fn new(store: ProjectStore) -> Self {
        Self { store }
    }
}

impl Tool for ProjectDashboardTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Projects
    }

    fn name(&self) -> &'static str {
        "project_dashboard"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Read deterministic health counts for the current user's active projects, including open, completed, and overdue todos, active reminders, memories, routines, and routines needing attention. This tool does not call a model or mutate state.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_empty(arguments)
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            parse_empty(arguments)?;
            let projects = self
                .store
                .dashboard(context.user_id, context.now)
                .await
                .map_err(map_project_error)?;
            Ok(json!({
                "projects": projects.iter().map(health_value).collect::<Vec<_>>()
            }))
        })
    }
}

#[derive(Clone)]
pub(crate) struct ProjectReviewTool {
    store: ProjectStore,
}

impl ProjectReviewTool {
    pub(crate) const fn new(store: ProjectStore) -> Self {
        Self { store }
    }
}

impl Tool for ProjectReviewTool {
    fn group(&self) -> ToolGroup {
        ToolGroup::Projects
    }

    fn name(&self) -> &'static str {
        "project_review"
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Review the current user's active projects deterministically. Projects are ordered by attention, missing next action, stalled activity, then on-track status. Returns one selected next todo where available. This tool does not mutate state.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        parse_empty(arguments)
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }

    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            parse_empty(arguments)?;
            let projects = self
                .store
                .review(context.user_id, context.now)
                .await
                .map_err(map_project_error)?;
            Ok(json!({
                "timezone": context.timezone.name(),
                "projects": projects
                    .iter()
                    .map(|item| review_value(item, context.timezone))
                    .collect::<Vec<_>>()
            }))
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArguments {
    #[serde(default)]
    status: ListStatus,
    #[serde(default = "default_list_limit")]
    limit: u32,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ListStatus {
    #[default]
    Active,
    Archived,
    All,
}

impl From<ListStatus> for ProjectListFilter {
    fn from(value: ListStatus) -> Self {
        match value {
            ListStatus::Active => Self::Active,
            ListStatus::Archived => Self::Archived,
            ListStatus::All => Self::All,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectIdArguments {
    project_id: String,
}

fn parse_list(value: &Value) -> Result<ListArguments, ToolError> {
    let arguments: ListArguments =
        serde_json::from_value(value.clone()).map_err(|_| ToolError::InvalidArguments)?;
    if !(1..=MAX_TOOL_LIST_LIMIT).contains(&arguments.limit) {
        return Err(ToolError::InvalidArguments);
    }
    Ok(arguments)
}

fn parse_project_id(value: &Value) -> Result<ProjectId, ToolError> {
    let arguments: ProjectIdArguments =
        serde_json::from_value(value.clone()).map_err(|_| ToolError::InvalidArguments)?;
    arguments
        .project_id
        .parse()
        .map_err(|_| ToolError::InvalidArguments)
}

fn parse_empty(value: &Value) -> Result<(), ToolError> {
    let Some(object) = value.as_object() else {
        return Err(ToolError::InvalidArguments);
    };
    if object.is_empty() {
        Ok(())
    } else {
        Err(ToolError::InvalidArguments)
    }
}

const fn default_list_limit() -> u32 {
    DEFAULT_LIST_LIMIT
}

fn project_id_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "project_id": {
                "type": "string",
                "format": "uuid",
                "maxLength": 36,
                "description": "Project UUID returned by list_projects or project_dashboard."
            }
        },
        "required": ["project_id"],
        "additionalProperties": false
    })
}

fn project_value(project: &Project) -> Value {
    json!({
        "id": project.id.to_string(),
        "revision": project.revision,
        "name": project.name,
        "status": project.status.as_str(),
        "created_at": project.created_at.to_rfc3339(),
        "updated_at": project.updated_at.to_rfc3339(),
        "archived_at": project.archived_at.map(|value| value.to_rfc3339())
    })
}

fn details_value(details: &ProjectDetails) -> Value {
    let truncated = [
        details.resources.todo_ids.len(),
        details.resources.reminder_ids.len(),
        details.resources.memory_ids.len(),
        details.resources.routine_ids.len(),
        details.resources.conversation_ids.len(),
    ]
    .into_iter()
    .any(|count| count > MAX_RESOURCE_IDS_PER_KIND);
    json!({
        "project": project_value(&details.project),
        "resources": {
            "todo_ids": bounded_ids(&details.resources.todo_ids),
            "reminder_ids": bounded_ids(&details.resources.reminder_ids),
            "memory_ids": bounded_ids(&details.resources.memory_ids),
            "routine_ids": bounded_ids(&details.resources.routine_ids),
            "conversation_ids": bounded_ids(&details.resources.conversation_ids),
            "truncated": truncated
        }
    })
}

fn health_value(health: &ProjectHealth) -> Value {
    json!({
        "project": project_value(&health.project),
        "open_todos": health.open_todos,
        "completed_todos": health.completed_todos,
        "overdue_todos": health.overdue_todos,
        "active_reminders": health.active_reminders,
        "memories": health.memories,
        "routines": health.routines,
        "attention_routines": health.attention_routines
    })
}

fn review_value(item: &ProjectReviewItem, timezone: chrono_tz::Tz) -> Value {
    json!({
        "project": project_value(&item.health.project),
        "review_status": item.status.as_str(),
        "latest_activity_at": item.latest_activity_at.with_timezone(&timezone).to_rfc3339(),
        "open_todos": item.health.open_todos,
        "completed_todos": item.health.completed_todos,
        "overdue_todos": item.health.overdue_todos,
        "active_reminders": item.health.active_reminders,
        "memories": item.health.memories,
        "routines": item.health.routines,
        "attention_routines": item.health.attention_routines,
        "next_action": item.next_action.as_ref().map(|todo| json!({
            "todo_id": todo.todo_id.to_string(),
            "title": todo.title,
            "priority": todo.priority.as_str(),
            "due_at": todo.due_at.map(|value| value.with_timezone(&timezone).to_rfc3339())
        }))
    })
}

fn bounded_ids(values: &[String]) -> Vec<&str> {
    values
        .iter()
        .take(MAX_RESOURCE_IDS_PER_KIND)
        .map(String::as_str)
        .collect()
}

pub(crate) fn map_project_error(error: ProjectError) -> ToolError {
    match error {
        ProjectError::InvalidListLimit
        | ProjectError::InvalidName
        | ProjectError::InvalidIdempotencyKey
        | ProjectError::InvalidResourceKind
        | ProjectError::InvalidNote
        | ProjectError::InvalidSettlement
        | ProjectError::InvalidId(_) => ToolError::InvalidArguments,
        ProjectError::Forbidden => ToolError::Execution,
        ProjectError::NotFound | ProjectError::ResourceNotFound => ToolError::Execution,
        ProjectError::ActiveLimit
        | ProjectError::Archived
        | ProjectError::StaleRevision { .. }
        | ProjectError::ResourceAlreadyAttached
        | ProjectError::ResourceLimit
        | ProjectError::ResourceNotAttached
        | ProjectError::NoteNotFound
        | ProjectError::NoteSourceNotFound
        | ProjectError::NoteAlreadySettled
        | ProjectError::NoteLimit
        | ProjectError::Database(_)
        | ProjectError::InvalidStoredValue(_)
        | ProjectError::InvalidTimestamp => ToolError::Execution,
    }
}

pub(crate) fn error_result(code: &str) -> Value {
    json!({"error": code})
}

/// This feature's tools.
pub(crate) fn tools(
    ctx: &crate::app_context::AppContext,
) -> Vec<std::sync::Arc<dyn crate::tools::Tool>> {
    vec![
        std::sync::Arc::new(ListProjectsTool::new(ctx.projects.clone())),
        std::sync::Arc::new(CreateProjectTool(ctx.projects.clone())),
        std::sync::Arc::new(RenameProjectTool(ctx.projects.clone())),
        std::sync::Arc::new(GetProjectTool::new(ctx.projects.clone())),
        std::sync::Arc::new(ProjectDashboardTool::new(ctx.projects.clone())),
        std::sync::Arc::new(ProjectReviewTool::new(ctx.projects.clone())),
        std::sync::Arc::new(crate::project::tools::resources::ChangeProjectResourceTool(
            ctx.projects.clone(),
        )),
        std::sync::Arc::new(crate::project::tools::notes::RecordProjectNoteTool(
            ctx.projects.clone(),
        )),
        std::sync::Arc::new(crate::project::tools::notes::ProjectCatchUpTool(
            ctx.projects.clone(),
        )),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{TimeZone, Utc};
    use serde_json::{Value, json};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        automation::{RoutineActionPolicy, RoutineActionScope},
        identity::{IdentityStore, UserId},
        project::{ProjectMutationOutcome, store::ProjectStore},
        storage::connect_with_options,
        tools::{Tool, ToolContext, ToolRegistry, ToolRisk},
        transport::{test_delivery_target, test_principal},
    };

    use super::{
        GetProjectTool, ListProjectsTool, ProjectDashboardTool, ProjectReviewTool, parse_empty,
        parse_list, parse_project_id,
    };

    #[tokio::test]
    async fn read_tools_are_strict_owner_scoped_and_return_bounded_shapes() {
        let (_directory, pool, owner) = database().await;
        let other = add_user(&pool, "other").await;
        let store = ProjectStore::new(pool);
        let owner_project = applied(
            store
                .create(owner, "Owner project", "owner-project", now())
                .await
                .unwrap(),
        );
        applied(
            store
                .create(other, "Other private project", "other-project", now())
                .await
                .unwrap(),
        );
        let list = ListProjectsTool::new(store.clone());
        let get = GetProjectTool::new(store.clone());
        let dashboard = ProjectDashboardTool::new(store.clone());
        let review = ProjectReviewTool::new(store);

        for tool in [
            &list as &dyn Tool,
            &get as &dyn Tool,
            &dashboard as &dyn Tool,
            &review as &dyn Tool,
        ] {
            assert_eq!(tool.risk(), ToolRisk::ReadOnly);
            assert_eq!(tool.definition().parameters["additionalProperties"], false);
            assert!(tool.approval_summary(&json!({})).is_err());
        }

        let listed = list.execute(context(owner), &json!({})).await.unwrap();
        assert_eq!(listed["projects"].as_array().unwrap().len(), 1);
        assert_eq!(listed["projects"][0]["name"], "Owner project");
        assert!(!listed.to_string().contains("Other private project"));

        let details = get
            .execute(
                context(owner),
                &json!({"project_id": owner_project.id.to_string()}),
            )
            .await
            .unwrap();
        assert_eq!(details["project"]["revision"], 1);
        assert_eq!(details["resources"]["truncated"], false);

        let missing = get
            .execute(
                context(owner),
                &json!({"project_id": uuid::Uuid::new_v4().to_string()}),
            )
            .await
            .unwrap();
        assert_eq!(missing, json!({"error": "project_not_found"}));

        let health = dashboard.execute(context(owner), &json!({})).await.unwrap();
        assert_eq!(health["projects"].as_array().unwrap().len(), 1);
        assert_eq!(health["projects"][0]["open_todos"], 0);
        let reviewed = review.execute(context(owner), &json!({})).await.unwrap();
        assert_eq!(reviewed["projects"][0]["review_status"], "no_next_action");
    }

    #[test]
    fn project_tool_arguments_reject_unknown_null_and_unbounded_values() {
        assert!(parse_list(&json!({})).is_ok());
        assert!(parse_list(&json!({"status": "all", "limit": 20})).is_ok());
        assert!(parse_list(&json!({"status": null})).is_err());
        assert!(parse_list(&json!({"limit": 21})).is_err());
        assert!(parse_list(&json!({"extra": true})).is_err());
        assert!(parse_project_id(&json!({"project_id": "invalid"})).is_err());
        assert!(parse_project_id(&json!({"project_id": 7})).is_err());
        assert!(parse_empty(&json!({})).is_ok());
        assert!(parse_empty(&json!({"extra": true})).is_err());
        assert!(parse_empty(&Value::Null).is_err());
    }

    #[tokio::test]
    async fn rename_binds_the_exact_owned_match_and_cannot_overwrite_a_newer_revision() {
        use crate::tools::{ToolPreparation, ToolRequestContext};
        let (_dir, pool, owner) = database().await;
        let other = add_user(&pool, "other").await;
        let store = ProjectStore::new(pool);
        let project = applied(
            store
                .create(owner, "Apartment search", "one", now())
                .await
                .unwrap(),
        );
        store
            .create(owner, "Apartment search notes", "two", now())
            .await
            .unwrap();
        store
            .create(other, "Apartment search", "three", now())
            .await
            .unwrap();
        let tool = super::RenameProjectTool(store.clone());
        let request = ToolRequestContext {
            user_id: owner,
            timezone: chrono_tz::UTC,
            now: now(),
            source: None,
        };
        let ToolPreparation::Bound { arguments, .. } = tool
            .prepare(
                request.clone(),
                &json!({"project":"apartment SEARCH","new_name":"Moving"}),
            )
            .await
            .unwrap()
        else {
            panic!("expected one exact owned match")
        };
        assert_eq!(arguments["project"], project.id.to_string());
        assert_eq!(arguments["expected_revision"], project.revision);
        store
            .rename(
                owner,
                project.id,
                project.revision,
                "Newer name",
                "edit",
                now(),
            )
            .await
            .unwrap();
        assert_eq!(
            tool.execute(context(owner), &arguments).await.unwrap()["error"],
            "stale_revision"
        );
        assert_eq!(
            store.show(owner, project.id).await.unwrap().project.name,
            "Newer name"
        );
        let result = tool
            .prepare(request, &json!({"project":"missing","new_name":"Moving"}))
            .await
            .unwrap();
        assert_eq!(
            result,
            ToolPreparation::ImmediateResult(json!({"error":"project_not_found"}))
        );
    }

    #[tokio::test]
    async fn project_reads_are_not_added_to_autonomous_routine_scope() {
        let (_directory, pool, _owner) = database().await;
        let store = ProjectStore::new(pool);
        let registry = ToolRegistry::new(vec![
            Arc::new(ListProjectsTool::new(store.clone())),
            Arc::new(GetProjectTool::new(store.clone())),
            Arc::new(ProjectDashboardTool::new(store.clone())),
            Arc::new(ProjectReviewTool::new(store)),
        ])
        .unwrap();

        assert!(
            registry
                .autonomous_definitions(RoutineActionPolicy::ReadOnly, RoutineActionScope::ALL)
                .is_empty()
        );
    }

    fn context(user_id: UserId) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::UTC,
            now: now(),
            idempotency_key: "unused-read-key".to_owned(),
            source: None,
            user_web_urls: Arc::new(Vec::new()),
        }
    }

    fn applied(outcome: ProjectMutationOutcome) -> crate::project::Project {
        match outcome {
            ProjectMutationOutcome::Applied(project) => project,
            _ => panic!("project creation should apply"),
        }
    }

    async fn database() -> (tempfile::TempDir, sqlx::SqlitePool, UserId) {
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
        (directory, pool, owner)
    }

    async fn add_user(pool: &sqlx::SqlitePool, external_id: &str) -> UserId {
        IdentityStore::new(pool.clone())
            .bootstrap_admin(&test_principal(external_id), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id
    }

    fn now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 9, 28, 12, 0, 0)
            .single()
            .unwrap()
    }
}
