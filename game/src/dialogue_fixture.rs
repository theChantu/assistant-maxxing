use crate::dialogue::{
    DialogueChoice, DialogueCondition, DialogueDefinition, DialogueFlagId, DialogueId,
    DialogueMode, DialogueNode, DialogueNodeId, DialogueOutcome, SpeakerId,
};

pub(crate) fn definitions() -> [DialogueDefinition; 2] {
    let acknowledged = DialogueFlagId::new("developer.dialogue_acknowledged");
    [
        DialogueDefinition {
            id: conversation_id(),
            mode: DialogueMode::Conversation,
            entry: DialogueNodeId::new("question"),
            nodes: vec![
                DialogueNode {
                    id: DialogueNodeId::new("question"),
                    speaker: SpeakerId::new("DEVELOPER FIXTURE"),
                    text: "This is deliberately non-canonical dialogue infrastructure. Did the choice controls survive contact with reality?".to_owned(),
                    choices: vec![
                        DialogueChoice {
                            label: "Record a suspicious success.".to_owned(),
                            conditions: vec![DialogueCondition::FlagUnset(acknowledged.clone())],
                            outcomes: vec![DialogueOutcome::SetFlag(acknowledged.clone())],
                            next: Some(DialogueNodeId::new("recorded")),
                        },
                        DialogueChoice {
                            label: "Erase the suspicious success.".to_owned(),
                            conditions: vec![DialogueCondition::FlagSet(acknowledged.clone())],
                            outcomes: vec![DialogueOutcome::ClearFlag(acknowledged)],
                            next: Some(DialogueNodeId::new("erased")),
                        },
                        DialogueChoice {
                            label: "Leave without creating lore.".to_owned(),
                            conditions: vec![],
                            outcomes: vec![],
                            next: None,
                        },
                    ],
                    next: None,
                },
                DialogueNode {
                    id: DialogueNodeId::new("recorded"),
                    speaker: SpeakerId::new("DEVELOPER FIXTURE"),
                    text: "The flag has been stored. Nothing else in the game was allowed to change."
                        .to_owned(),
                    choices: vec![],
                    next: None,
                },
                DialogueNode {
                    id: DialogueNodeId::new("erased"),
                    speaker: SpeakerId::new("DEVELOPER FIXTURE"),
                    text: "The flag has been cleared with unnecessary ceremony.".to_owned(),
                    choices: vec![],
                    next: None,
                },
            ],
        },
        DialogueDefinition {
            id: bark_id(),
            mode: DialogueMode::Bark,
            entry: DialogueNodeId::new("bark"),
            nodes: vec![DialogueNode {
                id: DialogueNodeId::new("bark"),
                speaker: SpeakerId::new("DEVELOPER FIXTURE"),
                text: "Non-blocking bark successfully escaped containment.".to_owned(),
                choices: vec![],
                next: None,
            }],
        },
    ]
}

pub(crate) fn conversation_id() -> DialogueId {
    DialogueId::new("developer.test_conversation")
}

pub(crate) fn bark_id() -> DialogueId {
    DialogueId::new("developer.test_bark")
}
