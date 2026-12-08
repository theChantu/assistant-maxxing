//! Tells the model which project the conversation belongs to.

use crate::conversation::sections::{ContextSection, SectionFuture, TurnInfo};

pub(crate) struct ProjectSection;

impl ContextSection for ProjectSection {
    fn render<'a>(&'a self, turn: &'a TurnInfo<'a>) -> SectionFuture<'a> {
        Box::pin(async move { Ok(turn.project.map(|(id, name)| prompt(*id, name))) })
    }
}

/// The name is owner data, so it is given as JSON rather than as part of the instructions.
fn prompt(id: super::ProjectId, name: &str) -> String {
    format!(
        "This conversation belongs to a project. Project memories apply only here. When the owner \
         corrects you, decide whether the correction is for this answer only (just revise it; save \
         nothing), for this project (remember_memory with scope \"project\"), or general \
         (scope \"general\"); ask if unclear. Project data:\n{}",
        serde_json::json!({ "project_id": id.to_string(), "name": name })
    )
}
