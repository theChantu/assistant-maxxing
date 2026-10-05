use std::collections::{BTreeMap, VecDeque};

use crate::item::{ItemInstance, ItemKind};

pub(crate) const DEFAULT_ROOM_COUNT: usize = 9;
const MAX_ROOM_COUNT: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct GridPosition {
    pub(crate) x: i32,
    pub(crate) y: i32,
}

impl GridPosition {
    fn neighbor(self, direction: Direction) -> Self {
        let (x, y) = direction.offset();
        Self {
            x: self.x + x,
            y: self.y + y,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    North,
    East,
    South,
    West,
}

impl Direction {
    pub(crate) const ALL: [Self; 4] = [Self::North, Self::East, Self::South, Self::West];

    #[cfg(test)]
    const fn opposite(self) -> Self {
        match self {
            Self::North => Self::South,
            Self::East => Self::West,
            Self::South => Self::North,
            Self::West => Self::East,
        }
    }

    const fn offset(self) -> (i32, i32) {
        match self {
            Self::North => (0, 1),
            Self::East => (1, 0),
            Self::South => (0, -1),
            Self::West => (-1, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoomKind {
    Start,
    Normal,
    Boss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoomTemplate {
    Open,
    CenterBlock,
    TwinPillars,
    SplitLane,
    BossArena,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EncounterEnemyKind {
    Lunger,
    RangedCoward,
    BossPlaceholder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EncounterOutcome {
    pub(crate) room_cleared: bool,
    pub(crate) floor_completed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EncounterEnemy {
    pub(crate) kind: EncounterEnemyKind,
    pub(crate) defeated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoomState {
    pub(crate) kind: RoomKind,
    pub(crate) template: RoomTemplate,
    pub(crate) visited: bool,
    pub(crate) cleared: bool,
    pub(crate) item_reward: Option<ItemInstance>,
    pub(crate) encounter: Vec<EncounterEnemy>,
}

impl RoomState {
    pub(crate) fn defeat_enemy(&mut self, slot: usize) -> bool {
        let Some(enemy) = self.encounter.get_mut(slot) else {
            return false;
        };
        enemy.defeated = true;
        self.cleared = self.encounter.iter().all(|enemy| enemy.defeated);
        self.cleared
    }

    pub(crate) fn reset_encounter(&mut self) {
        if self.cleared {
            return;
        }
        for enemy in &mut self.encounter {
            enemy.defeated = false;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DungeonMap {
    rooms: BTreeMap<GridPosition, RoomState>,
    current: GridPosition,
    completed: bool,
}

impl DungeonMap {
    pub(crate) fn generate(seed: u64, room_count: usize) -> Self {
        let room_count = room_count.clamp(2, MAX_ROOM_COUNT);
        let start = GridPosition::default();
        let mut rooms = BTreeMap::from([(
            start,
            RoomState {
                kind: RoomKind::Start,
                template: RoomTemplate::Open,
                visited: true,
                cleared: false,
                item_reward: Some(ItemInstance::new(ItemKind::UsedTampon)),
                encounter: Vec::new(),
            },
        )]);
        let mut random = DeterministicRandom::new(seed);

        while rooms.len() < room_count {
            let candidate = next_open_position(&rooms, &mut random);
            let template = match random.index(3) {
                0 => RoomTemplate::CenterBlock,
                1 => RoomTemplate::TwinPillars,
                _ => RoomTemplate::SplitLane,
            };
            rooms.insert(
                candidate,
                RoomState {
                    kind: RoomKind::Normal,
                    template,
                    visited: false,
                    cleared: false,
                    item_reward: None,
                    encounter: Vec::new(),
                },
            );
        }

        let boss = farthest_room(&rooms, start);
        let boss_room = rooms.get_mut(&boss).expect("boss room exists");
        boss_room.kind = RoomKind::Boss;
        boss_room.template = RoomTemplate::BossArena;
        boss_room.item_reward = Some(ItemInstance::new(ItemKind::SpikedDrink));
        for room in rooms.values_mut() {
            room.encounter = encounter_for(room.kind, room.template);
        }
        Self {
            rooms,
            current: start,
            completed: false,
        }
    }

    pub(crate) const fn current_position(&self) -> GridPosition {
        self.current
    }

    pub(crate) fn current(&self) -> &RoomState {
        self.rooms.get(&self.current).expect("current room exists")
    }

    pub(crate) fn current_mut(&mut self) -> &mut RoomState {
        self.rooms
            .get_mut(&self.current)
            .expect("current room exists")
    }

    pub(crate) fn room(&self, position: GridPosition) -> Option<&RoomState> {
        self.rooms.get(&position)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (GridPosition, &RoomState)> {
        self.rooms.iter().map(|(position, room)| (*position, room))
    }

    pub(crate) fn doors(&self, position: GridPosition) -> Vec<Direction> {
        Direction::ALL
            .into_iter()
            .filter(|direction| self.rooms.contains_key(&position.neighbor(*direction)))
            .collect()
    }

    pub(crate) fn move_current(&mut self, direction: Direction) -> bool {
        let destination = self.current.neighbor(direction);
        let Some(room) = self.rooms.get_mut(&destination) else {
            return false;
        };
        room.visited = true;
        self.current = destination;
        true
    }

    pub(crate) fn destination_is_unvisited(&self, direction: Direction) -> bool {
        self.rooms
            .get(&self.current.neighbor(direction))
            .is_some_and(|room| !room.visited)
    }

    pub(crate) const fn is_complete(&self) -> bool {
        self.completed
    }

    pub(crate) fn defeat_current_enemy(&mut self, slot: usize) -> EncounterOutcome {
        let room = self
            .rooms
            .get_mut(&self.current)
            .expect("current room exists");
        let room_cleared = room.defeat_enemy(slot);
        EncounterOutcome {
            room_cleared,
            floor_completed: self.completed,
        }
    }

    pub(crate) fn finish_floor(&mut self) -> bool {
        if self.current().kind != RoomKind::Boss || !self.current().cleared {
            return false;
        }
        self.completed = true;
        true
    }

    pub(crate) fn remove_item_rewards(&mut self, kind: ItemKind) {
        for room in self.rooms.values_mut() {
            if room
                .item_reward
                .as_ref()
                .is_some_and(|item| item.kind == kind)
            {
                room.item_reward = None;
            }
        }
    }
}

fn encounter_for(kind: RoomKind, template: RoomTemplate) -> Vec<EncounterEnemy> {
    use EncounterEnemyKind::{BossPlaceholder, Lunger, RangedCoward};

    let kinds: &[EncounterEnemyKind] = match kind {
        RoomKind::Start => &[Lunger],
        RoomKind::Boss => &[BossPlaceholder],
        RoomKind::Normal => match template {
            RoomTemplate::CenterBlock => &[Lunger, RangedCoward],
            RoomTemplate::TwinPillars => &[RangedCoward, RangedCoward],
            RoomTemplate::SplitLane => &[Lunger, Lunger],
            RoomTemplate::Open | RoomTemplate::BossArena => &[Lunger, RangedCoward],
        },
    };
    kinds
        .iter()
        .map(|kind| EncounterEnemy {
            kind: *kind,
            defeated: false,
        })
        .collect()
}

fn next_open_position(
    rooms: &BTreeMap<GridPosition, RoomState>,
    random: &mut DeterministicRandom,
) -> GridPosition {
    let positions = rooms.keys().copied().collect::<Vec<_>>();
    let position_offset = random.index(positions.len());
    let direction_offset = random.index(Direction::ALL.len());
    for position_index in 0..positions.len() {
        let origin = positions[(position_index + position_offset) % positions.len()];
        for direction_index in 0..Direction::ALL.len() {
            let direction =
                Direction::ALL[(direction_index + direction_offset) % Direction::ALL.len()];
            let candidate = origin.neighbor(direction);
            if !rooms.contains_key(&candidate) {
                return candidate;
            }
        }
    }
    unreachable!("a finite room set always has an open boundary")
}

#[derive(Clone, Copy)]
struct DeterministicRandom {
    state: u64,
}

impl DeterministicRandom {
    const fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn next(&mut self) -> u64 {
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        self.state = self.state.wrapping_mul(0x2545_F491_4F6C_DD1D);
        self.state
    }

    fn index(&mut self, length: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(length).expect("length fits in u64"))
            .expect("bounded index fits in usize")
    }
}

fn farthest_room(rooms: &BTreeMap<GridPosition, RoomState>, start: GridPosition) -> GridPosition {
    let mut queue = VecDeque::from([(start, 0_u32)]);
    let mut distances = BTreeMap::from([(start, 0_u32)]);
    while let Some((position, distance)) = queue.pop_front() {
        for direction in Direction::ALL {
            let neighbor = position.neighbor(direction);
            if rooms.contains_key(&neighbor) && !distances.contains_key(&neighbor) {
                distances.insert(neighbor, distance + 1);
                queue.push_back((neighbor, distance + 1));
            }
        }
    }
    distances
        .into_iter()
        .max_by_key(|(position, distance)| (*distance, *position))
        .map(|(position, _)| position)
        .expect("generated dungeon contains the start room")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_is_deterministic_connected_and_reciprocal() {
        let first = DungeonMap::generate(42, DEFAULT_ROOM_COUNT);
        let second = DungeonMap::generate(42, DEFAULT_ROOM_COUNT);
        assert_eq!(first, second);
        assert_eq!(first.rooms.len(), DEFAULT_ROOM_COUNT);

        let mut reached = BTreeMap::from([(GridPosition::default(), ())]);
        let mut queue = VecDeque::from([GridPosition::default()]);
        while let Some(position) = queue.pop_front() {
            for direction in first.doors(position) {
                let neighbor = position.neighbor(direction);
                assert!(first.doors(neighbor).contains(&direction.opposite()));
                if reached.insert(neighbor, ()).is_none() {
                    queue.push_back(neighbor);
                }
            }
        }
        assert_eq!(reached.len(), DEFAULT_ROOM_COUNT);
    }

    #[test]
    fn moving_away_and_back_preserves_room_state() {
        let mut dungeon = DungeonMap::generate(7, DEFAULT_ROOM_COUNT);
        let enemy_count = dungeon.current().encounter.len();
        for slot in 0..enemy_count {
            dungeon.current_mut().defeat_enemy(slot);
        }
        let collected_item = dungeon.current_mut().item_reward.take();
        let direction = dungeon.doors(dungeon.current_position())[0];

        assert!(dungeon.move_current(direction));
        assert!(dungeon.move_current(direction.opposite()));
        assert!(dungeon.current().visited);
        assert!(dungeon.current().cleared);
        assert!(dungeon.current().item_reward.is_none());
        assert_eq!(
            collected_item.map(|item| item.kind),
            Some(ItemKind::UsedTampon)
        );
    }

    #[test]
    fn item_left_in_a_room_remains_there() {
        let mut dungeon = DungeonMap::generate(7, DEFAULT_ROOM_COUNT);
        let enemy_count = dungeon.current().encounter.len();
        for slot in 0..enemy_count {
            dungeon.current_mut().defeat_enemy(slot);
        }
        let direction = dungeon.doors(dungeon.current_position())[0];

        assert!(dungeon.move_current(direction));
        assert!(dungeon.move_current(direction.opposite()));
        assert_eq!(
            dungeon.current().item_reward.as_ref().map(|item| item.kind),
            Some(ItemKind::UsedTampon)
        );
    }

    #[test]
    fn exactly_one_start_and_boss_are_generated() {
        let dungeon = DungeonMap::generate(99, DEFAULT_ROOM_COUNT);
        assert_eq!(
            dungeon
                .rooms
                .values()
                .filter(|room| room.kind == RoomKind::Start)
                .count(),
            1
        );
        assert_eq!(
            dungeon
                .rooms
                .values()
                .filter(|room| room.kind == RoomKind::Boss)
                .count(),
            1
        );
    }

    #[test]
    fn requested_floor_size_is_bounded() {
        assert_eq!(DungeonMap::generate(1, 0).rooms.len(), 2);
        assert_eq!(
            DungeonMap::generate(1, usize::MAX).rooms.len(),
            MAX_ROOM_COUNT
        );
    }

    #[test]
    fn generated_rooms_keep_authored_template_categories() {
        let dungeon = DungeonMap::generate(123, DEFAULT_ROOM_COUNT);
        for room in dungeon.rooms.values() {
            match room.kind {
                RoomKind::Start => assert_eq!(room.template, RoomTemplate::Open),
                RoomKind::Boss => assert_eq!(room.template, RoomTemplate::BossArena),
                RoomKind::Normal => assert!(matches!(
                    room.template,
                    RoomTemplate::CenterBlock | RoomTemplate::TwinPillars | RoomTemplate::SplitLane
                )),
            }
        }
    }

    #[test]
    fn encounter_clear_requires_every_enemy_and_reset_restores_partial_progress() {
        let mut dungeon = DungeonMap::generate(123, DEFAULT_ROOM_COUNT);
        let direction = dungeon.doors(dungeon.current_position())[0];
        assert!(dungeon.move_current(direction));
        assert!(dungeon.current().encounter.len() >= 2);

        assert!(!dungeon.current_mut().defeat_enemy(0));
        assert!(!dungeon.current().cleared);
        dungeon.current_mut().reset_encounter();
        assert!(
            dungeon
                .current()
                .encounter
                .iter()
                .all(|enemy| !enemy.defeated)
        );

        let enemy_count = dungeon.current().encounter.len();
        for slot in 0..enemy_count {
            let cleared = dungeon.current_mut().defeat_enemy(slot);
            assert_eq!(cleared, slot + 1 == enemy_count);
        }
        dungeon.current_mut().reset_encounter();
        assert!(
            dungeon
                .current()
                .encounter
                .iter()
                .all(|enemy| enemy.defeated)
        );
    }

    #[test]
    fn generated_floor_contains_multi_enemy_and_ranged_encounters() {
        let dungeon = DungeonMap::generate(123, DEFAULT_ROOM_COUNT);

        assert!(dungeon.rooms.values().any(|room| room.encounter.len() > 1));
        assert!(dungeon.rooms.values().any(|room| {
            room.encounter
                .iter()
                .any(|enemy| enemy.kind == EncounterEnemyKind::RangedCoward)
        }));
    }

    #[test]
    fn boss_reward_is_resolved_before_floor_completion() {
        let mut dungeon = DungeonMap::generate(123, DEFAULT_ROOM_COUNT);
        dungeon.current = dungeon
            .rooms
            .iter()
            .find_map(|(position, room)| (room.kind == RoomKind::Boss).then_some(*position))
            .expect("boss room exists");

        let outcome = dungeon.defeat_current_enemy(0);
        assert!(outcome.room_cleared);
        assert!(!outcome.floor_completed);
        assert_eq!(
            dungeon.current().item_reward.as_ref().map(|item| item.kind),
            Some(ItemKind::SpikedDrink)
        );
        assert!(dungeon.finish_floor());
        assert!(dungeon.is_complete());
    }

    #[test]
    fn duplicate_item_rewards_can_be_removed_from_a_new_floor() {
        let mut dungeon = DungeonMap::generate(123, DEFAULT_ROOM_COUNT);
        dungeon.remove_item_rewards(ItemKind::SpikedDrink);

        assert!(dungeon.rooms.values().all(|room| {
            room.item_reward
                .as_ref()
                .is_none_or(|item| item.kind != ItemKind::SpikedDrink)
        }));
        assert!(dungeon.rooms.values().any(|room| {
            room.item_reward
                .as_ref()
                .is_some_and(|item| item.kind == ItemKind::UsedTampon)
        }));
    }
}
