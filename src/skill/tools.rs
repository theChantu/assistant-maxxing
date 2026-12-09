use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    model::types::ToolDefinition,
    skill::{
        MAX_DESCRIPTION_BYTES, MAX_NAME_BYTES, Skill, SkillDraft, SkillError, SkillSaveOutcome,
        procedure::Procedure, store::SkillStore,
    },
};

use crate::tools::{
    Tool, ToolContext, ToolError, ToolFuture, ToolGroup, ToolPreparation, ToolPrepareFuture,
    ToolRequestContext, ToolRisk,
};

/// Loads a saved skill so the model can follow it for the current request.
pub(crate) struct ViewSkillTool(pub(crate) SkillStore);

/// Proposes saving a new skill or a new revision as a structured procedure. The owner approves
/// the exact rendered text.
pub(crate) struct ProposeSkillTool {
    pub(crate) store: SkillStore,
    /// Tools a procedure may list as required capabilities.
    pub(crate) known_tools: BTreeSet<String>,
}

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
    // The structured procedure the model proposes.
    inputs: Option<Vec<String>>,
    steps: Option<Vec<String>>,
    expected_output: Option<String>,
    capabilities: Option<Vec<String>>,
    examples: Option<Vec<String>>,
    // The bound form written by preparation: the rendered instructions and the revision
    // this proposal replaces (0 for a new skill).
    instructions: Option<String>,
    expected_revision: Option<u64>,
}

impl ProposeArguments {
    /// The instructions to store: as bound, or rendered from the proposed procedure.
    fn instructions(&self, known_tools: &BTreeSet<String>) -> Result<String, ToolError> {
        let structured = [
            self.inputs.is_some(),
            self.steps.is_some(),
            self.expected_output.is_some(),
            self.capabilities.is_some(),
            self.examples.is_some(),
        ];
        match (&self.instructions, self.expected_revision) {
            (Some(instructions), Some(_)) if !structured.contains(&true) => {
                Ok(instructions.clone())
            }
            (None, None) => {
                let procedure = Procedure {
                    inputs: self.inputs.clone().ok_or(ToolError::InvalidArguments)?,
                    steps: self.steps.clone().ok_or(ToolError::InvalidArguments)?,
                    expected_output: self
                        .expected_output
                        .clone()
                        .ok_or(ToolError::InvalidArguments)?,
                    capabilities: self.capabilities.clone().unwrap_or_default(),
                    examples: self.examples.clone().unwrap_or_default(),
                };
                procedure
                    .validate(known_tools)
                    .map_err(|_| ToolError::InvalidArguments)?;
                Ok(procedure.to_markdown())
            }
            _ => Err(ToolError::InvalidArguments),
        }
    }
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
    fn group(&self) -> ToolGroup {
        ToolGroup::Skills
    }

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
            description: "Propose saving a reusable procedure when the owner asks to keep a way of doing something, such as \"do the next one the same way\". Describe it generally: the inputs it needs, one step per item, the expected output, and the tools it relies on. Leave this conversation's private details (addresses, names, prices, messages) out of every field; put them in examples only when the owner explicitly asked to keep them. Reuse an existing skill's name to propose a new revision. The owner approves the exact text before it is saved.".into(),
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
                    "inputs": string_list("What the procedure needs, one item each.", 10),
                    "steps": string_list("The steps in order, one step each.", 20),
                    "expected_output": {
                        "type": "string",
                        "maxLength": 500,
                        "description": "What a finished run produces."
                    },
                    "capabilities": {
                        "type": "array",
                        "maxItems": 10,
                        "uniqueItems": true,
                        "items": {"type": "string", "enum": self.known_tools},
                        "description": "Tools the procedure relies on. Listing a tool grants nothing."
                    },
                    "examples": string_list(
                        "Only details the owner explicitly asked to keep as examples.",
                        5
                    )
                },
                "required": ["name", "description", "inputs", "steps", "expected_output", "capabilities"],
                "additionalProperties": false
            }),
        }
    }
    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        propose_arguments(arguments)?
            .instructions(&self.known_tools)
            .map(|_| ())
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
            let instructions = args.instructions(&self.known_tools)?;
            let draft = SkillDraft::new(&args.name, 0, &args.description, &instructions)
                .map_err(map_skill_error)?;
            let current = match self.store.get(context.user_id, &draft.name, None).await {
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
                summary: match &current {
                    Some(current) => draft.approval_summary_replacing(current),
                    None => draft.approval_summary(),
                },
            })
        })
    }
    fn execute<'a>(&'a self, context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let args = propose_arguments(arguments)?;
            let expected = args.expected_revision.ok_or(ToolError::InvalidArguments)?;
            let instructions = args.instructions(&self.known_tools)?;
            let draft = SkillDraft::new(&args.name, expected, &args.description, &instructions)
                .map_err(map_skill_error)?;
            match self
                .store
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

fn string_list(description: &str, max_items: usize) -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "maxItems": max_items,
        "items": {"type": "string", "minLength": 1, "maxLength": 500},
        "description": description
    })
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
            source: None,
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

    fn tool(skills: &SkillStore) -> ProposeSkillTool {
        ProposeSkillTool {
            store: skills.clone(),
            known_tools: ["web_fetch".to_owned()].into(),
        }
    }

    fn proposal(fees_step: &str) -> Value {
        json!({
            "name": "Compare-Listing",
            "description": "Compare a rental listing",
            "inputs": ["A rental listing"],
            "steps": ["Read the rent.", fees_step, "Estimate the commute."],
            "expected_output": "Rent, fees, and commute.",
            "capabilities": ["web_fetch"]
        })
    }

    async fn bind(tool: &ProposeSkillTool, user: UserId, arguments: &Value) -> ToolPreparation {
        tool.prepare(request(user), arguments).await.unwrap()
    }

    #[tokio::test]
    async fn a_proposal_renders_its_procedure_and_binds_the_current_revision() {
        let (_dir, skills, owner) = store().await;
        let tool = tool(&skills);
        let ToolPreparation::Bound { arguments, summary } =
            bind(&tool, owner, &proposal("Record the fees.")).await
        else {
            panic!("expected a bound proposal");
        };
        assert_eq!(arguments["name"], "compare-listing");
        assert_eq!(arguments["expected_revision"], 0);
        assert!(summary.starts_with("Save new skill \"compare-listing\""));
        assert!(summary.contains("## Steps\n1. Read the rent.\n2. Record the fees."));
        assert!(summary.ends_with("## Required capabilities\n- web_fetch"));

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
            bind(&tool, owner, &proposal("Record the fees.")).await,
            ToolPreparation::ImmediateResult(
                json!({"status": "unchanged", "name": "compare-listing", "revision": 1})
            )
        );

        // A revision shows only what changed.
        let ToolPreparation::Bound { summary, .. } =
            bind(&tool, owner, &proposal("Mark missing fees as unknown.")).await
        else {
            panic!("expected a bound revision");
        };
        assert!(summary.starts_with("Replace skill revision 1 of \"compare-listing\""));
        assert!(summary.contains(concat!(
            "Instruction changes from revision 1:\n",
            "  … 4 unchanged line(s)\n",
            "  1. Read the rent.\n",
            "- 2. Record the fees.\n",
            "+ 2. Mark missing fees as unknown.\n",
            "  3. Estimate the commute.\n",
            "  … 6 unchanged line(s)"
        )));
    }

    #[tokio::test]
    async fn proposals_must_be_structured_and_name_known_tools() {
        let (_dir, skills, _) = store().await;
        let tool = tool(&skills);
        let mut unknown_tool = proposal("Record the fees.");
        unknown_tool["capabilities"] = json!(["run_shell"]);
        let mut free_form = proposal("Record the fees.");
        free_form["instructions"] = json!("Do anything.");
        let mut missing_steps = proposal("Record the fees.");
        missing_steps.as_object_mut().unwrap().remove("steps");
        for arguments in [unknown_tool, free_form, missing_steps] {
            assert!(tool.validate(&arguments).is_err(), "{arguments}");
        }
        let mut with_example = proposal("Record the fees.");
        with_example["examples"] = json!(["12 Oak St had no listed fees."]);
        assert!(tool.validate(&with_example).is_ok());
    }

    #[tokio::test]
    async fn viewing_returns_instructions_or_the_available_names() {
        let (_dir, skills, owner) = store().await;
        let propose = tool(&skills);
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
        assert!(
            found["instructions"]
                .as_str()
                .unwrap()
                .contains("2. Mark missing fees as unknown.")
        );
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
