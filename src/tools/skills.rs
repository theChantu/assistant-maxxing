use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    model::types::ToolDefinition,
    skill::{
        MAX_DESCRIPTION_BYTES, MAX_INSTRUCTIONS_BYTES, MAX_NAME_BYTES, Skill, SkillDraft,
        SkillError, SkillSaveOutcome, store::SkillStore,
    },
};

use super::{
    Tool, ToolContext, ToolError, ToolFuture, ToolPreparation, ToolPrepareFuture,
    ToolRequestContext, ToolRisk,
};

/// Loads a saved skill so the model can follow it for the current request.
pub(super) struct ViewSkillTool(pub(super) SkillStore);

/// Proposes saving a new skill or a new revision. The owner approves the exact text.
pub(super) struct ProposeSkillTool(pub(super) SkillStore);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewArguments {
    name: String,
    revision: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProposeArguments {
    name: String,
    description: String,
    instructions: String,
    // Added by preparation: the revision this proposal replaces (0 for a new skill).
    expected_revision: Option<u64>,
}

impl Tool for ViewSkillTool {
    fn name(&self) -> &'static str {
        "view_skill"
    }
    fn version(&self) -> u32 {
        1
    }
    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().into(),
            description: "Load one of the owner's saved skills, listed in the system prompt, before doing a task it covers. Follow its instructions for that task. Skills grant no extra permissions.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {"type": "string", "maxLength": MAX_NAME_BYTES},
                    "revision": {"type": "integer", "minimum": 1}
                },
                "required": ["name"],
                "additionalProperties": false
            }),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        view_arguments(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = view_arguments(arguments)?;
            match self.0.get(context.user_id, &args.name, args.revision).await {
                Ok(skill) => Ok(skill_result(&skill)),
                Err(SkillError::NotFound | SkillError::InvalidName) => {
                    let available: Vec<_> = self
                        .0
                        .list(context.user_id)
                        .await
                        .map_err(map_skill_error)?
                        .into_iter()
                        .map(|skill| skill.name)
                        .collect();
                    Ok(json!({"error": "skill_not_found", "available": available}))
                }
                Err(SkillError::RevisionNotFound) => Ok(json!({"error": "revision_not_found"})),
                Err(error) => Err(map_skill_error(error)),
            }
        })
    }
}

impl Tool for ProposeSkillTool {
    fn name(&self) -> &'static str {
        "propose_skill"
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
            description: "Propose saving a reusable procedure when the owner asks to keep a way of doing something, such as \"do the next one the same way\". Write general steps, the inputs it needs, and the expected output; leave out this conversation's private details unless the owner asked to keep them. Reuse an existing skill's name to propose a new revision. The owner approves the exact text before it is saved.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "maxLength": MAX_NAME_BYTES,
                        "description": "Lowercase words joined by hyphens, like compare-listing."
                    },
                    "description": {
                        "type": "string",
                        "maxLength": MAX_DESCRIPTION_BYTES,
                        "description": "One line saying when to use the skill."
                    },
                    "instructions": {"type": "string", "maxLength": MAX_INSTRUCTIONS_BYTES}
                },
                "required": ["name", "description", "instructions"],
                "additionalProperties": false
            }),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        propose_arguments(arguments).map(|_| ())
    }
    fn approval_summary(&self, _: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidCall)
    }
    /// Binds the proposal to the skill's current revision, so approving it later cannot
    /// overwrite a change made in the meantime.
    fn prepare<'a>(
        &'a self,
        context: ToolRequestContext,
        arguments: &'a Value,
    ) -> ToolPrepareFuture<'a> {
        Box::pin(async move {
            let args = propose_arguments(arguments)?;
            let draft = SkillDraft::new(&args.name, 0, &args.description, &args.instructions)
                .map_err(map_skill_error)?;
            let current = match self.0.get(context.user_id, &draft.name, None).await {
                Ok(skill) => Some(skill),
                Err(SkillError::NotFound) => None,
                Err(error) => return Err(map_skill_error(error)),
            };
            let current_revision = current.as_ref().map_or(0, |skill| skill.revision);
            if args
                .expected_revision
                .is_some_and(|expected| expected != current_revision)
            {
                return Ok(ToolPreparation::ImmediateResult(
                    json!({"error": "stale_revision"}),
                ));
            }
            if current.as_ref().is_some_and(|skill| {
                skill.description == draft.description && skill.instructions == draft.instructions
            }) {
                return Ok(ToolPreparation::ImmediateResult(
                    json!({"status": "unchanged", "name": draft.name, "revision": current_revision}),
                ));
            }
            let draft = SkillDraft {
                expected_revision: current_revision,
                ..draft
            };
            Ok(ToolPreparation::Bound {
                arguments: json!({
                    "name": draft.name,
                    "description": draft.description,
                    "instructions": draft.instructions,
                    "expected_revision": draft.expected_revision
                }),
                summary: draft.approval_summary(),
            })
        })
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = propose_arguments(arguments)?;
            let expected = args.expected_revision.ok_or(ToolError::InvalidArguments)?;
            let draft =
                SkillDraft::new(&args.name, expected, &args.description, &args.instructions)
                    .map_err(map_skill_error)?;
            match self
                .0
                .save(
                    context.user_id,
                    &draft,
                    &context.idempotency_key,
                    context.now,
                )
                .await
            {
                Ok(SkillSaveOutcome::Applied(skill) | SkillSaveOutcome::Replayed(skill)) => {
                    Ok(json!({"status": "saved", "name": skill.name, "revision": skill.revision}))
                }
                Ok(SkillSaveOutcome::IdempotencyConflict) => {
                    Ok(json!({"error": "idempotency_conflict"}))
                }
                Err(SkillError::StaleRevision { .. }) => Ok(json!({"error": "stale_revision"})),
                Err(SkillError::Limit) => Ok(json!({"error": "skill_limit"})),
                Err(error) => Err(map_skill_error(error)),
            }
        })
    }
}

fn view_arguments(value: &Value) -> Result<ViewArguments, ToolError> {
    let args: ViewArguments =
        serde_json::from_value(value.clone()).map_err(|_| ToolError::InvalidArguments)?;
    if args.name.trim().is_empty() || args.name.len() > MAX_NAME_BYTES || args.revision == Some(0) {
        return Err(ToolError::InvalidArguments);
    }
    Ok(args)
}

fn propose_arguments(value: &Value) -> Result<ProposeArguments, ToolError> {
    serde_json::from_value(value.clone()).map_err(|_| ToolError::InvalidArguments)
}

fn skill_result(skill: &Skill) -> Value {
    json!({
        "name": skill.name,
        "revision": skill.revision,
        "description": skill.description,
        "instructions": skill.instructions,
    })
}

fn map_skill_error(error: SkillError) -> ToolError {
    match error {
        SkillError::InvalidName
        | SkillError::InvalidDescription
        | SkillError::InvalidInstructions
        | SkillError::InvalidIdempotencyKey => ToolError::InvalidArguments,
        _ => ToolError::Execution,
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::{
        identity::{IdentityStore, UserId},
        storage::connect_with_options,
        transport::{ExternalId, Principal, Transport, test_delivery_target},
    };

    use super::*;

    async fn store() -> (tempfile::TempDir, SkillStore, UserId) {
        let directory = tempfile::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let owner = IdentityStore::new(pool.clone())
            .bootstrap_admin(
                &Principal::new(Transport::telegram(), ExternalId::new("owner").unwrap()),
                chrono_tz::UTC,
                Utc::now(),
            )
            .await
            .unwrap()
            .id;
        (directory, SkillStore::new(pool), owner)
    }

    fn request(user_id: UserId) -> ToolRequestContext {
        ToolRequestContext {
            user_id,
            timezone: chrono_tz::UTC,
            now: Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap(),
        }
    }

    fn context(user_id: UserId, key: &str) -> ToolContext {
        ToolContext {
            user_id,
            delivery_target: test_delivery_target("owner"),
            timezone: chrono_tz::UTC,
            now: Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap(),
            idempotency_key: key.into(),
            source: None,
            user_web_urls: Default::default(),
        }
    }

    fn proposal(instructions: &str) -> Value {
        json!({
            "name": "Compare-Listing",
            "description": "Compare a rental listing",
            "instructions": instructions
        })
    }

    async fn bind(tool: &ProposeSkillTool, user: UserId, arguments: &Value) -> ToolPreparation {
        tool.prepare(request(user), arguments).await.unwrap()
    }

    #[tokio::test]
    async fn a_proposal_is_bound_to_the_current_revision_and_shows_the_full_text() {
        let (_dir, skills, owner) = store().await;
        let tool = ProposeSkillTool(skills.clone());
        let ToolPreparation::Bound { arguments, summary } =
            bind(&tool, owner, &proposal("List rent, fees, commute.")).await
        else {
            panic!("expected a bound proposal");
        };
        assert_eq!(arguments["name"], "compare-listing");
        assert_eq!(arguments["expected_revision"], 0);
        assert!(summary.starts_with("Save new skill \"compare-listing\""));
        assert!(summary.ends_with("List rent, fees, commute."));

        // Approval re-prepares the bound arguments; they must bind identically.
        assert_eq!(
            bind(&tool, owner, &arguments).await,
            ToolPreparation::Bound {
                arguments: arguments.clone(),
                summary
            }
        );
        let saved = tool
            .execute(context(owner, "k1"), &arguments)
            .await
            .unwrap();
        assert_eq!(
            saved,
            json!({"status": "saved", "name": "compare-listing", "revision": 1})
        );

        // The approved proposal is now stale, and an identical one changes nothing.
        assert_eq!(
            bind(&tool, owner, &arguments).await,
            ToolPreparation::ImmediateResult(json!({"error": "stale_revision"}))
        );
        assert_eq!(
            bind(&tool, owner, &proposal("List rent, fees, commute.")).await,
            ToolPreparation::ImmediateResult(
                json!({"status": "unchanged", "name": "compare-listing", "revision": 1})
            )
        );
        let ToolPreparation::Bound { summary, .. } =
            bind(&tool, owner, &proposal("Mark missing fees as unknown.")).await
        else {
            panic!("expected a bound revision");
        };
        assert!(summary.starts_with("Replace skill revision 1 of \"compare-listing\""));
    }

    #[tokio::test]
    async fn viewing_returns_instructions_or_the_available_names() {
        let (_dir, skills, owner) = store().await;
        let propose = ProposeSkillTool(skills.clone());
        let ToolPreparation::Bound { arguments, .. } =
            bind(&propose, owner, &proposal("Mark missing fees as unknown.")).await
        else {
            panic!("expected a bound proposal");
        };
        propose
            .execute(context(owner, "k1"), &arguments)
            .await
            .unwrap();

        let view = ViewSkillTool(skills);
        let found = view
            .execute(context(owner, "v1"), &json!({"name": "compare-listing"}))
            .await
            .unwrap();
        assert_eq!(found["revision"], 1);
        assert_eq!(found["instructions"], "Mark missing fees as unknown.");
        let missing = view
            .execute(context(owner, "v2"), &json!({"name": "groceries"}))
            .await
            .unwrap();
        assert_eq!(
            missing,
            json!({"error": "skill_not_found", "available": ["compare-listing"]})
        );
        assert!(view.validate(&json!({"name": "x", "revision": 0})).is_err());
    }
}
