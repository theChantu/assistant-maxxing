use std::collections::{BTreeMap, BTreeSet, VecDeque};

const MAX_DIALOGUE_NODES: usize = 128;
const MAX_CHOICES_PER_NODE: usize = 8;

macro_rules! string_id {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub(crate) struct $name(String);

        impl $name {
            pub(crate) fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub(crate) fn as_str(&self) -> &str {
                &self.0
            }
        }
    };
}

string_id!(DialogueId);
string_id!(DialogueNodeId);
string_id!(SpeakerId);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DialogueFlagId(String);

impl DialogueFlagId {
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogueMode {
    Bark,
    Conversation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DialogueCondition {
    FlagSet(DialogueFlagId),
    FlagUnset(DialogueFlagId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DialogueOutcome {
    SetFlag(DialogueFlagId),
    ClearFlag(DialogueFlagId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DialogueChoice {
    pub(crate) label: String,
    pub(crate) conditions: Vec<DialogueCondition>,
    pub(crate) outcomes: Vec<DialogueOutcome>,
    pub(crate) next: Option<DialogueNodeId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DialogueNode {
    pub(crate) id: DialogueNodeId,
    pub(crate) speaker: SpeakerId,
    pub(crate) text: String,
    pub(crate) choices: Vec<DialogueChoice>,
    pub(crate) next: Option<DialogueNodeId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DialogueDefinition {
    pub(crate) id: DialogueId,
    pub(crate) mode: DialogueMode,
    pub(crate) entry: DialogueNodeId,
    pub(crate) nodes: Vec<DialogueNode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DialogueValidationError {
    EmptyId,
    EmptyNodes,
    TooManyNodes,
    DuplicateNode(DialogueNodeId),
    MissingNode(DialogueNodeId),
    EmptyText(DialogueNodeId),
    TooManyChoices(DialogueNodeId),
    EmptyChoice(DialogueNodeId),
}

impl DialogueDefinition {
    pub(crate) fn validate(&self) -> Result<(), DialogueValidationError> {
        if self.id.as_str().trim().is_empty() || self.entry.as_str().trim().is_empty() {
            return Err(DialogueValidationError::EmptyId);
        }
        if self.nodes.is_empty() {
            return Err(DialogueValidationError::EmptyNodes);
        }
        if self.nodes.len() > MAX_DIALOGUE_NODES {
            return Err(DialogueValidationError::TooManyNodes);
        }

        let mut node_ids = BTreeSet::new();
        for node in &self.nodes {
            if node.id.as_str().trim().is_empty() || node.speaker.as_str().trim().is_empty() {
                return Err(DialogueValidationError::EmptyId);
            }
            if !node_ids.insert(node.id.clone()) {
                return Err(DialogueValidationError::DuplicateNode(node.id.clone()));
            }
            if node.text.trim().is_empty() {
                return Err(DialogueValidationError::EmptyText(node.id.clone()));
            }
            if node.choices.len() > MAX_CHOICES_PER_NODE {
                return Err(DialogueValidationError::TooManyChoices(node.id.clone()));
            }
            if node
                .choices
                .iter()
                .any(|choice| choice.label.trim().is_empty())
            {
                return Err(DialogueValidationError::EmptyChoice(node.id.clone()));
            }
        }

        for referenced in std::iter::once(&self.entry)
            .chain(self.nodes.iter().filter_map(|node| node.next.as_ref()))
            .chain(self.nodes.iter().flat_map(|node| {
                node.choices
                    .iter()
                    .filter_map(|choice| choice.next.as_ref())
            }))
        {
            if !node_ids.contains(referenced) {
                return Err(DialogueValidationError::MissingNode(referenced.clone()));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveDialogue {
    dialogue: DialogueId,
    node: DialogueNodeId,
    selected_choice: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DialogueRequest {
    dialogue: DialogueId,
}

#[derive(Debug)]
pub(crate) struct DialogueView<'a> {
    pub(crate) id: &'a DialogueId,
    pub(crate) node: &'a DialogueNodeId,
    pub(crate) mode: DialogueMode,
    pub(crate) speaker: &'a SpeakerId,
    pub(crate) text: &'a str,
    pub(crate) choices: Vec<&'a DialogueChoice>,
    pub(crate) selected_choice: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DialogueError {
    InvalidDefinition(DialogueId, DialogueValidationError),
    DuplicateDefinition(DialogueId),
    UnknownDialogue(DialogueId),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct DialogueDirector {
    definitions: BTreeMap<DialogueId, DialogueDefinition>,
    pending: VecDeque<DialogueRequest>,
    active: Option<ActiveDialogue>,
    flags: BTreeSet<DialogueFlagId>,
    seen: BTreeSet<DialogueId>,
}

impl DialogueDirector {
    pub(crate) fn new(
        definitions: impl IntoIterator<Item = DialogueDefinition>,
    ) -> Result<Self, DialogueError> {
        let mut director = Self::default();
        for definition in definitions {
            definition
                .validate()
                .map_err(|error| DialogueError::InvalidDefinition(definition.id.clone(), error))?;
            let id = definition.id.clone();
            if director
                .definitions
                .insert(id.clone(), definition)
                .is_some()
            {
                return Err(DialogueError::DuplicateDefinition(id));
            }
        }
        Ok(director)
    }

    pub(crate) fn queue(&mut self, dialogue: DialogueId) -> Result<bool, DialogueError> {
        self.queue_request(dialogue, false)
    }

    pub(crate) fn queue_once(&mut self, dialogue: DialogueId) -> Result<bool, DialogueError> {
        self.queue_request(dialogue, true)
    }

    pub(crate) fn reset_runtime(&mut self) {
        self.pending.clear();
        self.active = None;
        self.flags.clear();
        self.seen.clear();
    }

    fn queue_request(&mut self, dialogue: DialogueId, once: bool) -> Result<bool, DialogueError> {
        let Some(definition) = self.definitions.get(&dialogue) else {
            return Err(DialogueError::UnknownDialogue(dialogue));
        };
        if (once && self.seen.contains(&dialogue))
            || self
                .active
                .as_ref()
                .is_some_and(|active| active.dialogue == dialogue)
            || self
                .pending
                .iter()
                .any(|request| request.dialogue == dialogue)
        {
            return Ok(false);
        }

        let request = DialogueRequest {
            dialogue: dialogue.clone(),
        };
        let interrupts_bark = definition.mode == DialogueMode::Conversation
            && self.active_mode() == Some(DialogueMode::Bark);
        if interrupts_bark {
            self.end_active();
            self.start(request);
        } else if self.active.is_none() {
            self.start(request);
        } else {
            self.pending.push_back(request);
        }
        Ok(true)
    }

    pub(crate) fn active_view(&self) -> Option<DialogueView<'_>> {
        let active = self.active.as_ref()?;
        let definition = self.definitions.get(&active.dialogue)?;
        let node = definition
            .nodes
            .iter()
            .find(|node| node.id == active.node)?;
        let choices = node
            .choices
            .iter()
            .filter(|choice| self.conditions_met(&choice.conditions))
            .collect::<Vec<_>>();
        Some(DialogueView {
            id: &active.dialogue,
            node: &active.node,
            mode: definition.mode,
            speaker: &node.speaker,
            text: &node.text,
            selected_choice: active.selected_choice.min(choices.len().saturating_sub(1)),
            choices,
        })
    }

    pub(crate) fn active_mode(&self) -> Option<DialogueMode> {
        let active = self.active.as_ref()?;
        self.definitions
            .get(&active.dialogue)
            .map(|definition| definition.mode)
    }

    pub(crate) fn is_modal(&self) -> bool {
        self.active_mode() == Some(DialogueMode::Conversation)
    }

    pub(crate) fn select_previous(&mut self) {
        let choice_count = self.active_view().map_or(0, |view| view.choices.len());
        if choice_count == 0 {
            return;
        }
        if let Some(active) = &mut self.active {
            active.selected_choice = active
                .selected_choice
                .checked_sub(1)
                .unwrap_or(choice_count - 1);
        }
    }

    pub(crate) fn select_next(&mut self) {
        let choice_count = self.active_view().map_or(0, |view| view.choices.len());
        if choice_count == 0 {
            return;
        }
        if let Some(active) = &mut self.active {
            active.selected_choice = (active.selected_choice + 1) % choice_count;
        }
    }

    pub(crate) fn advance(&mut self) {
        let Some(active) = self.active.clone() else {
            return;
        };
        let Some(definition) = self.definitions.get(&active.dialogue) else {
            self.finish_active();
            return;
        };
        let Some(node) = definition.nodes.iter().find(|node| node.id == active.node) else {
            self.finish_active();
            return;
        };
        let available_choices = node
            .choices
            .iter()
            .filter(|choice| self.conditions_met(&choice.conditions))
            .collect::<Vec<_>>();
        let (next, outcomes) = if available_choices.is_empty() {
            (node.next.clone(), Vec::new())
        } else {
            let choice = available_choices[active.selected_choice.min(available_choices.len() - 1)];
            (choice.next.clone(), choice.outcomes.clone())
        };
        self.apply_outcomes(&outcomes);
        if let Some(next) = next {
            if let Some(active) = &mut self.active {
                active.node = next;
                active.selected_choice = 0;
            }
        } else {
            self.finish_active();
        }
    }

    pub(crate) fn dismiss(&mut self) {
        self.finish_active();
    }

    #[cfg(test)]
    fn has_flag(&self, flag: &DialogueFlagId) -> bool {
        self.flags.contains(flag)
    }

    fn conditions_met(&self, conditions: &[DialogueCondition]) -> bool {
        conditions.iter().all(|condition| match condition {
            DialogueCondition::FlagSet(flag) => self.flags.contains(flag),
            DialogueCondition::FlagUnset(flag) => !self.flags.contains(flag),
        })
    }

    fn apply_outcomes(&mut self, outcomes: &[DialogueOutcome]) {
        for outcome in outcomes {
            match outcome {
                DialogueOutcome::SetFlag(flag) => {
                    self.flags.insert(flag.clone());
                }
                DialogueOutcome::ClearFlag(flag) => {
                    self.flags.remove(flag);
                }
            }
        }
    }

    fn start(&mut self, request: DialogueRequest) {
        let Some(definition) = self.definitions.get(&request.dialogue) else {
            return;
        };
        self.active = Some(ActiveDialogue {
            dialogue: request.dialogue,
            node: definition.entry.clone(),
            selected_choice: 0,
        });
    }

    fn finish_active(&mut self) {
        self.end_active();
        if let Some(request) = self.pending.pop_front() {
            self.start(request);
        }
    }

    fn end_active(&mut self) {
        if let Some(active) = self.active.take() {
            self.seen.insert(active.dialogue);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: &str) -> DialogueId {
        DialogueId::new(value)
    }

    fn node(value: &str) -> DialogueNodeId {
        DialogueNodeId::new(value)
    }

    fn definition(mode: DialogueMode) -> DialogueDefinition {
        DialogueDefinition {
            id: id("test"),
            mode,
            entry: node("start"),
            nodes: vec![DialogueNode {
                id: node("start"),
                speaker: SpeakerId::new("tester"),
                text: "Test line.".to_owned(),
                choices: vec![],
                next: None,
            }],
        }
    }

    #[test]
    fn validation_rejects_broken_graphs_and_duplicate_nodes() {
        let mut dialogue = definition(DialogueMode::Conversation);
        dialogue.entry = node("missing");
        assert_eq!(
            dialogue.validate(),
            Err(DialogueValidationError::MissingNode(node("missing")))
        );

        let duplicate = dialogue.nodes[0].clone();
        dialogue.entry = node("start");
        dialogue.nodes.push(duplicate);
        assert_eq!(
            dialogue.validate(),
            Err(DialogueValidationError::DuplicateNode(node("start")))
        );
    }

    #[test]
    fn choices_apply_flags_and_follow_the_selected_branch() {
        let flag = DialogueFlagId::new("agreed");
        let mut dialogue = definition(DialogueMode::Conversation);
        dialogue.nodes[0].choices = vec![
            DialogueChoice {
                label: "No".to_owned(),
                conditions: vec![],
                outcomes: vec![],
                next: None,
            },
            DialogueChoice {
                label: "Yes".to_owned(),
                conditions: vec![],
                outcomes: vec![DialogueOutcome::SetFlag(flag.clone())],
                next: Some(node("confirmed")),
            },
        ];
        dialogue.nodes.push(DialogueNode {
            id: node("confirmed"),
            speaker: SpeakerId::new("tester"),
            text: "Confirmed.".to_owned(),
            choices: vec![],
            next: None,
        });
        let mut director = DialogueDirector::new([dialogue]).expect("valid dialogue");
        director.queue(id("test")).expect("known dialogue");
        director.select_next();
        director.advance();

        assert!(director.has_flag(&flag));
        assert_eq!(
            director.active_view().map(|view| view.node.as_str()),
            Some("confirmed")
        );
    }

    #[test]
    fn flag_conditions_filter_choices_and_clear_outcomes_are_allowlisted() {
        let flag = DialogueFlagId::new("available");
        let mut dialogue = definition(DialogueMode::Conversation);
        dialogue.nodes[0].choices = vec![DialogueChoice {
            label: "Consume flag".to_owned(),
            conditions: vec![DialogueCondition::FlagSet(flag.clone())],
            outcomes: vec![DialogueOutcome::ClearFlag(flag.clone())],
            next: None,
        }];
        let mut director = DialogueDirector::new([dialogue]).expect("valid dialogue");
        director.flags.insert(flag.clone());
        director.queue(id("test")).expect("known dialogue");
        assert_eq!(director.active_view().expect("active").choices.len(), 1);
        director.advance();
        assert!(!director.has_flag(&flag));
    }

    #[test]
    fn once_requests_do_not_replay_after_completion() {
        let mut director = DialogueDirector::new([definition(DialogueMode::Conversation)])
            .expect("valid dialogue");
        assert!(director.queue_once(id("test")).expect("known dialogue"));
        director.advance();
        assert!(!director.queue_once(id("test")).expect("known dialogue"));
        assert!(director.active_view().is_none());
    }

    #[test]
    fn runtime_reset_clears_active_pending_flags_and_seen_state() {
        let flag = DialogueFlagId::new("temporary");
        let second = DialogueDefinition {
            id: id("second"),
            ..definition(DialogueMode::Conversation)
        };
        let mut director = DialogueDirector::new([definition(DialogueMode::Conversation), second])
            .expect("valid dialogue");
        director.flags.insert(flag.clone());
        director.queue_once(id("test")).expect("known dialogue");
        director.queue(id("second")).expect("known dialogue");
        director.reset_runtime();

        assert!(director.active_view().is_none());
        assert!(!director.has_flag(&flag));
        assert!(director.queue_once(id("test")).expect("known dialogue"));
        director.advance();
        assert!(director.active_view().is_none());
    }

    #[test]
    fn conversations_interrupt_barks_while_barks_queue_behind_conversations() {
        let bark = DialogueDefinition {
            id: id("bark"),
            ..definition(DialogueMode::Bark)
        };
        let second_bark = DialogueDefinition {
            id: id("second_bark"),
            ..definition(DialogueMode::Bark)
        };
        let conversation = DialogueDefinition {
            id: id("conversation"),
            ..definition(DialogueMode::Conversation)
        };
        let mut director =
            DialogueDirector::new([bark, second_bark, conversation]).expect("valid catalog");
        director.queue(id("bark")).expect("known bark");
        director
            .queue(id("second_bark"))
            .expect("known second bark");
        director
            .queue(id("conversation"))
            .expect("known conversation");
        assert_eq!(director.active_mode(), Some(DialogueMode::Conversation));

        director.advance();
        assert_eq!(director.active_mode(), Some(DialogueMode::Bark));
        director.advance();
        assert!(director.active_view().is_none());
    }

    #[test]
    fn unknown_dialogue_requests_fail_without_changing_runtime_state() {
        let mut director = DialogueDirector::new([definition(DialogueMode::Conversation)])
            .expect("valid dialogue");
        assert_eq!(
            director.queue(id("missing")),
            Err(DialogueError::UnknownDialogue(id("missing")))
        );
        assert!(director.active_view().is_none());
    }
}
