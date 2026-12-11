//! Tool groups the model loads only when it needs them, so every call doesn't pay for every
//! tool's definition. Core tools are always offered; `use_tools` loads the rest for one turn.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::{Tool, ToolContext, ToolError, ToolFuture, ToolRisk};
use crate::model::types::{ModelMessage, ToolDefinition};

pub(crate) const USE_TOOLS: &str = "use_tools";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum ToolGroup {
    /// Always offered.
    Core,
    Manage,
    Projects,
    Routines,
    Calendar,
    Web,
    History,
    Skills,
    Companion,
}

impl ToolGroup {
    const LOADABLE: [Self; 8] = [
        Self::Manage,
        Self::Projects,
        Self::Routines,
        Self::Calendar,
        Self::Web,
        Self::History,
        Self::Skills,
        Self::Companion,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Manage => "manage",
            Self::Projects => "projects",
            Self::Routines => "routines",
            Self::Calendar => "calendar",
            Self::Web => "web",
            Self::History => "history",
            Self::Skills => "skills",
            Self::Companion => "self",
        }
    }

    /// What the group is for, as the model sees it in `use_tools`.
    const fn summary(self) -> &'static str {
        match self {
            Self::Core => "always available",
            Self::Manage => {
                "list, view, update, snooze or cancel existing todos, reminders and follow-ups, \
                 and explain which memories shaped an answer"
            }
            Self::Projects => "create, review and update projects, their notes and resources",
            Self::Routines => "scheduled routines and automations",
            Self::Calendar => "the owner's calendar agenda and sources",
            Self::Web => "search the web and fetch pages",
            Self::History => "search and open past conversations",
            Self::Skills => "propose a new reusable skill",
            Self::Companion => "propose changes to your about-yourself or about-the-owner notes",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::LOADABLE
            .into_iter()
            .find(|group| group.name() == name)
    }
}

/// Groups the model loaded with `use_tools` anywhere in the messages sent, so a group stays
/// offered for as long as the turn that loaded it is in the history. Dropping it on the next turn
/// would change the tool list, which comes first in the prompt, and miss the provider's prompt
/// cache for everything after it.
pub(crate) fn requested_groups(messages: &[ModelMessage]) -> BTreeSet<ToolGroup> {
    messages
        .iter()
        .flat_map(|message| &message.tool_calls)
        .filter(|call| call.name == USE_TOOLS)
        .flat_map(|call| group_names(&call.arguments))
        .filter_map(ToolGroup::from_name)
        .collect()
}

fn group_names(arguments: &Value) -> impl Iterator<Item = &str> {
    arguments
        .get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// Loads tool groups for the rest of the turn. Loading itself changes nothing; the turn offers the
/// group's tools from the next round on.
pub(crate) struct UseToolsTool {
    /// The tool names in each loadable group that has tools.
    groups: BTreeMap<ToolGroup, Vec<&'static str>>,
}

impl UseToolsTool {
    /// `None` when every tool is core, so there is nothing to load.
    pub(crate) fn new(tools: impl IntoIterator<Item = (ToolGroup, &'static str)>) -> Option<Self> {
        let mut groups = BTreeMap::<ToolGroup, Vec<&'static str>>::new();
        for (group, name) in tools {
            if group != ToolGroup::Core {
                groups.entry(group).or_default().push(name);
            }
        }
        for names in groups.values_mut() {
            names.sort_unstable();
        }
        (!groups.is_empty()).then_some(Self { groups })
    }
}

impl Tool for UseToolsTool {
    fn name(&self) -> &'static str {
        USE_TOOLS
    }

    fn version(&self) -> u32 {
        1
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::ReadOnly
    }

    fn definition(&self) -> ToolDefinition {
        let listed = self
            .groups
            .keys()
            .map(|group| format!("{}: {}", group.name(), group.summary()))
            .collect::<Vec<_>>()
            .join("; ");
        let names = self
            .groups
            .keys()
            .map(|group| group.name())
            .collect::<Vec<_>>();
        ToolDefinition {
            name: USE_TOOLS.to_owned(),
            description: format!(
                "Load more tools for this turn when the request needs them. Groups: {listed}."
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "groups": {
                        "type": "array",
                        "items": {"type": "string", "enum": names},
                        "minItems": 1
                    }
                },
                "required": ["groups"],
                "additionalProperties": false
            }),
        }
    }

    fn validate(&self, arguments: &Value) -> Result<(), ToolError> {
        let groups = arguments
            .get("groups")
            .and_then(Value::as_array)
            .filter(|groups| !groups.is_empty() && groups.len() <= ToolGroup::LOADABLE.len())
            .ok_or(ToolError::InvalidArguments)?;
        let known = groups.iter().all(|group| {
            group
                .as_str()
                .and_then(ToolGroup::from_name)
                .is_some_and(|group| self.groups.contains_key(&group))
        });
        if !known
            || arguments
                .as_object()
                .is_some_and(|object| object.len() != 1)
        {
            return Err(ToolError::InvalidArguments);
        }
        Ok(())
    }

    fn approval_summary(&self, _arguments: &Value) -> Result<String, ToolError> {
        Err(ToolError::InvalidApprovalSummary)
    }

    fn execute<'a>(&'a self, _context: ToolContext, arguments: &'a Value) -> ToolFuture<'a> {
        Box::pin(async move {
            let loaded = group_names(arguments)
                .filter_map(ToolGroup::from_name)
                .collect::<BTreeSet<_>>();
            let tools = loaded
                .iter()
                .filter_map(|group| self.groups.get(group))
                .flatten()
                .collect::<Vec<_>>();
            Ok(json!({
                "loaded": loaded.iter().map(|group| group.name()).collect::<Vec<_>>(),
                "tools": tools,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{ToolGroup, USE_TOOLS, UseToolsTool, requested_groups};
    use crate::{
        model::types::{MessageRole, ModelMessage, ToolCall},
        tools::Tool,
    };

    fn load(groups: Value) -> ModelMessage {
        ModelMessage::assistant(
            None,
            vec![ToolCall {
                id: "call".into(),
                name: USE_TOOLS.into(),
                arguments: json!({ "groups": groups }),
            }],
        )
    }

    #[test]
    fn loaded_groups_stay_offered_while_the_loading_turn_is_in_the_history() {
        let user = ModelMessage::text(MessageRole::User, "hi");
        let loaded = vec![user.clone(), load(json!(["calendar", "nonsense"]))];
        assert_eq!(
            requested_groups(&loaded).into_iter().collect::<Vec<_>>(),
            [ToolGroup::Calendar]
        );

        let next_turn = [loaded, vec![user.clone()]].concat();
        assert_eq!(
            requested_groups(&next_turn).into_iter().collect::<Vec<_>>(),
            [ToolGroup::Calendar]
        );
        assert!(
            requested_groups(&[user]).is_empty(),
            "gone once summarised away"
        );
    }

    #[test]
    fn use_tools_lists_only_groups_that_have_tools_and_rejects_others() {
        assert!(UseToolsTool::new([(ToolGroup::Core, "current_time")]).is_none());
        let tool = UseToolsTool::new([
            (ToolGroup::Core, "current_time"),
            (ToolGroup::Web, "web_search"),
            (ToolGroup::Web, "web_fetch"),
        ])
        .unwrap();

        let definition = tool.definition();
        assert!(definition.description.contains("web: search the web"));
        assert!(!definition.description.contains("calendar"));
        assert_eq!(
            definition.parameters["properties"]["groups"]["items"]["enum"],
            json!(["web"])
        );
        assert!(tool.validate(&json!({"groups": ["web"]})).is_ok());
        assert_eq!(ToolGroup::from_name("manage"), Some(ToolGroup::Manage));
        assert_eq!(ToolGroup::from_name("self"), Some(ToolGroup::Companion));
        assert_eq!(ToolGroup::from_name("core"), None);
        for invalid in [
            json!({"groups": []}),
            json!({"groups": ["calendar"]}),
            json!({"groups": ["core"]}),
            json!({"groups": ["web"], "extra": true}),
        ] {
            assert!(tool.validate(&invalid).is_err(), "{invalid}");
        }
    }
}
