use crate::{
    dialogue::{
        DialogueDefinition, DialogueId, DialogueMode, DialogueNode, DialogueNodeId, SpeakerId,
    },
    world::{DungeonMap, GridPosition, RoomKind, RoomTemplate},
};

pub(crate) const MAX_FLOOR_LANDMARKS: usize = 4;
#[cfg(test)]
pub(crate) const LANDMARK_CANVAS_SIZE: i8 = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FloorLandmark {
    OpenPlaySignup,
    SparePaddle,
    SoloTrainer,
    DisciplinePoster,
}

impl FloorLandmark {
    pub(crate) const ALL: [Self; MAX_FLOOR_LANDMARKS] = [
        Self::OpenPlaySignup,
        Self::SparePaddle,
        Self::SoloTrainer,
        Self::DisciplinePoster,
    ];

    pub(crate) const ALL_MASK: u8 = (1 << MAX_FLOOR_LANDMARKS) - 1;

    pub(crate) const fn mask(self) -> u8 {
        match self {
            Self::OpenPlaySignup => 1 << 0,
            Self::SparePaddle => 1 << 1,
            Self::SoloTrainer => 1 << 2,
            Self::DisciplinePoster => 1 << 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LandmarkPlacement {
    pub(crate) kind: FloorLandmark,
    pub(crate) room: GridPosition,
    pub(crate) position: [i16; 2],
}

pub(crate) fn floor_landmarks(
    map: &DungeonMap,
    root_seed: u64,
    floor_number: u32,
) -> Vec<LandmarkPlacement> {
    if floor_number != 1 {
        return Vec::new();
    }

    let role_room = |kind| {
        map.iter()
            .find_map(|(position, room)| (room.kind == kind).then_some((position, room.template)))
    };
    let combat_rooms = map
        .iter()
        .filter_map(|(position, room)| {
            (room.kind == RoomKind::Combat).then_some((position, room.template))
        })
        .collect::<Vec<_>>();
    let solo_room = (!combat_rooms.is_empty()).then(|| {
        let mixed_seed = root_seed ^ root_seed.rotate_left(17) ^ 0x7069_636b_6c65_6261;
        let index = usize::try_from(mixed_seed % combat_rooms.len() as u64)
            .expect("bounded landmark index fits usize");
        combat_rooms[index]
    });

    [
        (FloorLandmark::OpenPlaySignup, role_room(RoomKind::Start)),
        (FloorLandmark::SparePaddle, role_room(RoomKind::Reward)),
        (FloorLandmark::SoloTrainer, solo_room),
        (
            FloorLandmark::DisciplinePoster,
            role_room(RoomKind::Respite),
        ),
    ]
    .into_iter()
    .filter_map(|(kind, room)| {
        room.map(|(room, template)| LandmarkPlacement {
            kind,
            room,
            position: landmark_position(kind, template),
        })
    })
    .collect()
}

const fn landmark_position(kind: FloorLandmark, template: RoomTemplate) -> [i16; 2] {
    match kind {
        FloorLandmark::OpenPlaySignup => [-390, 150],
        FloorLandmark::SparePaddle => [385, -180],
        FloorLandmark::DisciplinePoster => [390, 155],
        FloorLandmark::SoloTrainer => match template {
            RoomTemplate::TwinPillars => [0, -215],
            RoomTemplate::SplitLane => [365, 0],
            RoomTemplate::Open | RoomTemplate::CenterBlock | RoomTemplate::BossArena => [365, 185],
        },
    }
}

pub(crate) fn dialogue_definitions() -> Vec<DialogueDefinition> {
    let mut definitions = vec![DialogueDefinition {
        id: intro_dialogue_id(),
        mode: DialogueMode::Conversation,
        entry: DialogueNodeId::new("unread"),
        nodes: vec![
            DialogueNode {
                id: DialogueNodeId::new("unread"),
                speaker: SpeakerId::new("1 UNREAD MESSAGE"),
                text: "hey. haven't heard from you in a while. you good?".to_owned(),
                choices: vec![],
                next: Some(DialogueNodeId::new("typing")),
            },
            DialogueNode {
                id: DialogueNodeId::new("typing"),
                speaker: SpeakerId::new("JEREMY IS TYPING…"),
                text: "yeah, i've just been—".to_owned(),
                choices: vec![],
                next: Some(DialogueNodeId::new("panic")),
            },
            DialogueNode {
                id: DialogueNodeId::new("panic"),
                speaker: SpeakerId::new("OH FUCK."),
                text: "HE'S ABOUT TO SAY SOMETHING REAL.".to_owned(),
                choices: vec![],
                next: Some(DialogueNodeId::new("deployment")),
            },
            DialogueNode {
                id: DialogueNodeId::new("deployment"),
                speaker: SpeakerId::new("PERSONAL GROWTH™"),
                text: "GET THE $190 PADDLE.\nLOCK HIM IN THE HOBBY HOLE.\nWE CAN STILL TURN THIS INTO A PERSONALITY."
                    .to_owned(),
                choices: vec![],
                next: None,
            },
        ],
    }];
    definitions.extend(
        FloorLandmark::ALL
            .into_iter()
            .map(|kind| DialogueDefinition {
                id: landmark_dialogue_id(kind),
                mode: DialogueMode::Bark,
                entry: DialogueNodeId::new("observation"),
                nodes: vec![DialogueNode {
                    id: DialogueNodeId::new("observation"),
                    speaker: SpeakerId::new("JEREMY"),
                    text: landmark_observation(kind).to_owned(),
                    choices: vec![],
                    next: None,
                }],
            }),
    );
    definitions
}

pub(crate) fn intro_dialogue_id() -> DialogueId {
    DialogueId::new("run.introduction")
}

pub(crate) fn landmark_dialogue_id(kind: FloorLandmark) -> DialogueId {
    DialogueId::new(match kind {
        FloorLandmark::OpenPlaySignup => "floor1.open_play_signup",
        FloorLandmark::SparePaddle => "floor1.spare_paddle",
        FloorLandmark::SoloTrainer => "floor1.solo_trainer",
        FloorLandmark::DisciplinePoster => "floor1.discipline_poster",
    })
}

pub(crate) const fn landmark_observation(kind: FloorLandmark) -> &'static str {
    match kind {
        FloorLandmark::OpenPlaySignup => {
            "Tuesday open play is in my calendar. Tuesday was six weeks ago."
        }
        FloorLandmark::SparePaddle => "The second paddle came in a bundle. Obviously.",
        FloorLandmark::SoloTrainer => {
            "One more drill before I introduced myself. There was always another."
        }
        FloorLandmark::DisciplinePoster => {
            "Apparently isolation becomes discipline if you laminate it."
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExtractionEnding {
    Admission,
    HobbyShapedInvitation,
    UnfinishedDraft,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExtractionEpilogue {
    pub(crate) ending: ExtractionEnding,
    pub(crate) title: &'static str,
    pub(crate) message: &'static str,
    pub(crate) epilogue: &'static str,
}

pub(crate) const fn extraction_epilogue(avoidance: u8, vulnerability: u8) -> ExtractionEpilogue {
    if vulnerability > avoidance {
        ExtractionEpilogue {
            ending: ExtractionEnding::Admission,
            title: "THE ADMISSION",
            message: "Hey. Sorry I disappeared. Want to do something Tuesday?",
            epilogue: "Jeremy sends it before he can turn honesty into another training plan.",
        }
    } else if avoidance > vulnerability {
        ExtractionEpilogue {
            ending: ExtractionEnding::HobbyShapedInvitation,
            title: "THE HOBBY-SHAPED INVITATION",
            message: "You still play pickleball? I have an extra paddle.",
            epilogue: "It is still an invitation. Jeremy does not workshop it for six weeks.",
        }
    } else {
        ExtractionEpilogue {
            ending: ExtractionEnding::UnfinishedDraft,
            title: "THE UNFINISHED DRAFT",
            message: "Hey.",
            epilogue: "Jeremy sends the unfinished draft. It is one word. It is also a reply.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PixelCluster {
    pub(crate) offset: [i8; 2],
    pub(crate) size: [u8; 2],
    pub(crate) color: u8,
}

pub(crate) const fn landmark_art(kind: FloorLandmark) -> &'static [PixelCluster] {
    match kind {
        FloorLandmark::OpenPlaySignup => &[
            PixelCluster {
                offset: [0, 0],
                size: [18, 22],
                color: 0,
            },
            PixelCluster {
                offset: [0, -1],
                size: [14, 18],
                color: 1,
            },
            PixelCluster {
                offset: [-4, 3],
                size: [5, 2],
                color: 2,
            },
            PixelCluster {
                offset: [3, 3],
                size: [5, 2],
                color: 2,
            },
            PixelCluster {
                offset: [-4, -2],
                size: [5, 2],
                color: 2,
            },
            PixelCluster {
                offset: [3, -2],
                size: [5, 2],
                color: 2,
            },
        ],
        FloorLandmark::SparePaddle => &[
            PixelCluster {
                offset: [2, 5],
                size: [13, 13],
                color: 0,
            },
            PixelCluster {
                offset: [2, 5],
                size: [9, 9],
                color: 3,
            },
            PixelCluster {
                offset: [-2, -4],
                size: [4, 10],
                color: 2,
            },
            PixelCluster {
                offset: [-4, -9],
                size: [6, 5],
                color: 0,
            },
            PixelCluster {
                offset: [8, -8],
                size: [5, 5],
                color: 4,
            },
        ],
        FloorLandmark::SoloTrainer => &[
            PixelCluster {
                offset: [0, -4],
                size: [20, 12],
                color: 0,
            },
            PixelCluster {
                offset: [0, -2],
                size: [16, 6],
                color: 2,
            },
            PixelCluster {
                offset: [-6, -10],
                size: [4, 4],
                color: 0,
            },
            PixelCluster {
                offset: [6, -10],
                size: [4, 4],
                color: 0,
            },
            PixelCluster {
                offset: [0, 5],
                size: [5, 7],
                color: 3,
            },
            PixelCluster {
                offset: [0, 10],
                size: [12, 4],
                color: 0,
            },
            PixelCluster {
                offset: [-3, 10],
                size: [3, 2],
                color: 4,
            },
            PixelCluster {
                offset: [3, 10],
                size: [3, 2],
                color: 4,
            },
        ],
        FloorLandmark::DisciplinePoster => &[
            PixelCluster {
                offset: [0, 0],
                size: [18, 22],
                color: 0,
            },
            PixelCluster {
                offset: [0, 0],
                size: [14, 18],
                color: 3,
            },
            PixelCluster {
                offset: [0, 5],
                size: [10, 3],
                color: 1,
            },
            PixelCluster {
                offset: [-3, 0],
                size: [4, 2],
                color: 2,
            },
            PixelCluster {
                offset: [3, 0],
                size: [4, 2],
                color: 2,
            },
            PixelCluster {
                offset: [0, -5],
                size: [9, 2],
                color: 1,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{item::ItemKind, world::FloorSpec};

    fn map(seed: u64) -> DungeonMap {
        DungeonMap::generate(
            seed,
            FloorSpec {
                room_count: 9,
                threat_budget: 4,
                max_enemies: 2,
                health_bonus: 0,
                boss_health_bonus: 0,
                boss_kind: crate::world::EncounterEnemyKind::DinkTank,
                reward_kind: ItemKind::UsedTampon,
            },
        )
    }

    #[test]
    fn floor_one_assigns_four_unique_seed_stable_landmarks() {
        let map = map(42);
        let first = floor_landmarks(&map, 42, 1);
        let second = floor_landmarks(&map, 42, 1);
        assert_eq!(first, second);
        assert_eq!(first.len(), MAX_FLOOR_LANDMARKS);
        for (index, placement) in first.iter().enumerate() {
            assert!(
                first[..index]
                    .iter()
                    .all(|prior| prior.room != placement.room)
            );
        }
        assert!(floor_landmarks(&map, 42, 2).is_empty());
    }

    #[test]
    fn landmark_art_is_bounded_to_a_small_fixed_canvas_and_entity_budget() {
        let half_canvas = LANDMARK_CANVAS_SIZE / 2;
        for kind in FloorLandmark::ALL {
            let art = landmark_art(kind);
            assert!(!art.is_empty());
            assert!(art.len() <= 8);
            for cluster in art {
                let half_width = i8::try_from(cluster.size[0]).expect("small width") / 2;
                let half_height = i8::try_from(cluster.size[1]).expect("small height") / 2;
                assert!(cluster.offset[0].abs() + half_width <= half_canvas);
                assert!(cluster.offset[1].abs() + half_height <= half_canvas);
                assert!(cluster.color <= 4);
            }
        }
    }

    #[test]
    fn landmark_dialogue_is_short_and_non_modal() {
        let definitions = dialogue_definitions();
        assert_eq!(definitions.len(), MAX_FLOOR_LANDMARKS + 1);
        for definition in definitions.into_iter().skip(1) {
            assert_eq!(definition.mode, DialogueMode::Bark);
            assert!(definition.nodes[0].text.chars().count() <= 68);
            definition.validate().expect("valid landmark dialogue");
        }
    }

    #[test]
    fn introduction_establishes_avoidance_through_an_unhinged_interruption() {
        let definitions = dialogue_definitions();
        let introduction = definitions
            .iter()
            .find(|definition| definition.id == intro_dialogue_id())
            .expect("canonical introduction");
        assert_eq!(introduction.mode, DialogueMode::Conversation);
        let text = introduction
            .nodes
            .iter()
            .map(|node| node.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        for required in [
            "heard from you",
            "SOMETHING REAL",
            "$190 PADDLE",
            "HOBBY HOLE",
            "PERSONALITY",
        ] {
            assert!(text.contains(required), "missing premise term: {required}");
        }
        introduction.validate().expect("valid introduction");
    }

    #[test]
    fn extraction_epilogue_is_selected_only_by_the_meter_comparison() {
        assert_eq!(
            extraction_epilogue(1, 2).ending,
            ExtractionEnding::Admission
        );
        assert_eq!(
            extraction_epilogue(2, 1).ending,
            ExtractionEnding::HobbyShapedInvitation
        );
        assert_eq!(
            extraction_epilogue(2, 2).ending,
            ExtractionEnding::UnfinishedDraft
        );
    }

    #[test]
    fn every_extraction_route_sends_a_short_nonempty_reply() {
        for epilogue in [
            extraction_epilogue(0, 1),
            extraction_epilogue(1, 0),
            extraction_epilogue(0, 0),
        ] {
            assert!(!epilogue.title.is_empty());
            assert!(!epilogue.message.is_empty());
            assert!(epilogue.message.chars().count() <= 64);
            assert!(!epilogue.epilogue.is_empty());
        }
    }
}
