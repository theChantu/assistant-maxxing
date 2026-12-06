//! The structure a taught skill is proposed in: what it needs, the steps, what it produces,
//! and which tools it relies on. It is rendered to Markdown instructions, which is what a
//! skill stores, so imported free-form skills and taught ones load the same way.

use std::{collections::BTreeSet, fmt::Write};

use super::SkillError;

const MAX_INPUTS: usize = 10;
const MAX_STEPS: usize = 20;
const MAX_CAPABILITIES: usize = 10;
const MAX_EXAMPLES: usize = 5;
const MAX_ITEM_BYTES: usize = 500;

/// A procedure proposed by the model. `capabilities` are tool names the procedure relies on;
/// listing them documents the skill and grants nothing. `examples` hold details from the
/// conversation and are only filled in when the owner asked to keep them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Procedure {
    pub(crate) inputs: Vec<String>,
    pub(crate) steps: Vec<String>,
    pub(crate) expected_output: String,
    pub(crate) capabilities: Vec<String>,
    pub(crate) examples: Vec<String>,
}

impl Procedure {
    /// Validates every part. `known_tools` are the tools a capability may name.
    pub(crate) fn validate(&self, known_tools: &BTreeSet<String>) -> Result<(), SkillError> {
        let items_valid = |items: &[String], min: usize, max: usize| {
            (min..=max).contains(&items.len()) && items.iter().all(|item| valid_item(item))
        };
        let capabilities_valid = self.capabilities.len() <= MAX_CAPABILITIES
            && self
                .capabilities
                .iter()
                .all(|capability| known_tools.contains(capability))
            && self.capabilities.iter().collect::<BTreeSet<_>>().len() == self.capabilities.len();
        if items_valid(&self.inputs, 1, MAX_INPUTS)
            && items_valid(&self.steps, 1, MAX_STEPS)
            && valid_item(&self.expected_output)
            && items_valid(&self.examples, 0, MAX_EXAMPLES)
            && capabilities_valid
        {
            Ok(())
        } else {
            Err(SkillError::InvalidInstructions)
        }
    }

    /// The Markdown instructions stored for this procedure.
    pub(crate) fn to_markdown(&self) -> String {
        let mut text = String::from("## Inputs\n");
        for input in &self.inputs {
            let _ = writeln!(text, "- {}", input.trim());
        }
        text.push_str("\n## Steps\n");
        for (index, step) in self.steps.iter().enumerate() {
            let _ = writeln!(text, "{}. {}", index + 1, step.trim());
        }
        let _ = write!(
            text,
            "\n## Expected output\n{}\n\n## Required capabilities\n",
            self.expected_output.trim()
        );
        if self.capabilities.is_empty() {
            text.push_str("- none\n");
        }
        for capability in &self.capabilities {
            let _ = writeln!(text, "- {capability}");
        }
        if !self.examples.is_empty() {
            text.push_str("\n## Examples\n");
            for example in &self.examples {
                let _ = writeln!(text, "- {}", example.trim());
            }
        }
        text.trim_end().to_owned()
    }
}

/// One non-empty line, so the rendered Markdown keeps its structure.
fn valid_item(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && value.len() <= MAX_ITEM_BYTES && !value.contains(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> BTreeSet<String> {
        ["web_fetch", "web_search"].map(str::to_owned).into()
    }

    fn listing() -> Procedure {
        Procedure {
            inputs: vec!["A rental listing URL or text".into()],
            steps: vec![
                "Read rent and fees from the listing.".into(),
                "Mark missing fees as unknown, never as zero.".into(),
                "Estimate the commute to work.".into(),
            ],
            expected_output: "A table of rent, fees, and commute.".into(),
            capabilities: vec!["web_fetch".into()],
            examples: Vec::new(),
        }
    }

    #[test]
    fn renders_a_readable_procedure() {
        assert_eq!(
            listing().to_markdown(),
            "## Inputs\n- A rental listing URL or text\n\n## Steps\n1. Read rent and fees from the listing.\n2. Mark missing fees as unknown, never as zero.\n3. Estimate the commute to work.\n\n## Expected output\nA table of rent, fees, and commute.\n\n## Required capabilities\n- web_fetch"
        );
        let with_example = Procedure {
            capabilities: Vec::new(),
            examples: vec!["12 Oak St: fees unknown".into()],
            ..listing()
        };
        assert!(with_example.to_markdown().ends_with(
            "## Required capabilities\n- none\n\n## Examples\n- 12 Oak St: fees unknown"
        ));
    }

    #[test]
    fn rejects_empty_parts_multiline_items_and_unknown_tools() {
        assert!(listing().validate(&tools()).is_ok());
        let invalid = [
            Procedure {
                steps: Vec::new(),
                ..listing()
            },
            Procedure {
                inputs: vec!["two\nlines".into()],
                ..listing()
            },
            Procedure {
                expected_output: " ".into(),
                ..listing()
            },
            Procedure {
                capabilities: vec!["run_shell".into()],
                ..listing()
            },
            Procedure {
                capabilities: vec!["web_fetch".into(), "web_fetch".into()],
                ..listing()
            },
            Procedure {
                examples: vec!["e".into(); MAX_EXAMPLES + 1],
                ..listing()
            },
        ];
        for procedure in invalid {
            assert!(procedure.validate(&tools()).is_err(), "{procedure:?}");
        }
    }
}
