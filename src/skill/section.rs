//! Lists the owner's skills on tool-capable turns. The tool registry must also have the skill
//! tools registered, since `view_skill` loads a skill's instructions on demand.

use super::store::SkillStore;
use crate::conversation::sections::{ContextSection, SectionFuture, TurnInfo};

pub(crate) struct SkillIndex(pub(crate) SkillStore);

impl ContextSection for SkillIndex {
    fn render<'a>(&'a self, turn: &'a TurnInfo<'a>) -> SectionFuture<'a> {
        Box::pin(async move {
            if !turn.tools_available {
                return Ok(None);
            }
            Ok(super::prompt_index(&self.0.list(turn.user_id).await?))
        })
    }
}
