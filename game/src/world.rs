use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::item::{ItemInstance, ItemKind};

const MAX_ROOM_COUNT: usize = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RoomKind {
    Start,
    Combat,
    Reward,
    Respite,
    Boss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RoomTemplate {
    Open,
    CenterBlock,
    TwinPillars,
    SplitLane,
    BossArena,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum EncounterEnemyKind {
    Lunger,
    RangedCoward,
    DinkTank,
    GoonKing,
}

impl EncounterEnemyKind {
    pub(crate) const fn is_boss(self) -> bool {
        matches!(self, Self::DinkTank | Self::GoonKing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EncounterOutcome {
    pub(crate) room_cleared: bool,
    pub(crate) newly_cleared: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct EncounterEnemy {
    pub(crate) kind: EncounterEnemyKind,
    pub(crate) health_bonus: u8,
    pub(crate) defeated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RoomState {
    pub(crate) kind: RoomKind,
    pub(crate) template: RoomTemplate,
    pub(crate) visited: bool,
    pub(crate) cleared: bool,
    pub(crate) item_reward: Option<ItemInstance>,
    pub(crate) respite_available: bool,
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

    #[cfg(test)]
    pub(crate) fn reset_encounter(&mut self) {
        if self.cleared {
            return;
        }
        for enemy in &mut self.encounter {
            enemy.defeated = false;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FloorSpec {
    pub(crate) room_count: usize,
    pub(crate) threat_budget: u8,
    pub(crate) max_enemies: usize,
    pub(crate) health_bonus: u8,
    pub(crate) boss_health_bonus: u8,
    pub(crate) boss_kind: EncounterEnemyKind,
    pub(crate) reward_kind: ItemKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DungeonMap {
    #[serde(with = "room_map_serde")]
    rooms: BTreeMap<GridPosition, RoomState>,
    current: GridPosition,
}

mod room_map_serde {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    use super::{GridPosition, RoomState};

    pub(super) fn serialize<S>(
        rooms: &BTreeMap<GridPosition, RoomState>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        rooms.iter().collect::<Vec<_>>().serialize(serializer)
    }

    pub(super) fn deserialize<'de, D>(
        deserializer: D,
    ) -> Result<BTreeMap<GridPosition, RoomState>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let entries = Vec::<(GridPosition, RoomState)>::deserialize(deserializer)?;
        let entry_count = entries.len();
        let rooms = entries.into_iter().collect::<BTreeMap<_, _>>();
        if rooms.len() != entry_count {
            return Err(D::Error::custom("duplicate room position"));
        }
        Ok(rooms)
    }
}

impl DungeonMap {
    pub(crate) fn generate(seed: u64, spec: FloorSpec) -> Self {
        let room_count = spec.room_count.clamp(5, MAX_ROOM_COUNT);
        let start = GridPosition::default();
        let mut rooms = BTreeMap::from([(
            start,
            RoomState {
                kind: RoomKind::Start,
                template: RoomTemplate::Open,
                visited: true,
                cleared: true,
                item_reward: None,
                respite_available: false,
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
                    kind: RoomKind::Combat,
                    template,
                    visited: false,
                    cleared: false,
                    item_reward: None,
                    respite_available: false,
                    encounter: Vec::new(),
                },
            );
        }

        let boss = farthest_room(&rooms, start);
        let boss_room = rooms.get_mut(&boss).expect("boss room exists");
        boss_room.kind = RoomKind::Boss;
        boss_room.template = RoomTemplate::BossArena;
        let primary_path = shortest_path(&rooms, start, boss);
        let (reward_position, respite_position) = role_positions(&rooms, &primary_path, boss);
        let reward_room = rooms
            .get_mut(&reward_position)
            .expect("reward position exists");
        reward_room.kind = RoomKind::Reward;
        reward_room.item_reward = Some(ItemInstance::new(spec.reward_kind));
        let respite_room = rooms
            .get_mut(&respite_position)
            .expect("respite position exists");
        respite_room.kind = RoomKind::Respite;
        respite_room.cleared = true;
        respite_room.respite_available = true;
        let distances = room_distances(&rooms, start);
        let boss_depth = distances.get(&boss).copied().unwrap_or(1).max(1);
        let mut encounter_random = DeterministicRandom::new(seed ^ 0xd1ff_1c01);
        for (position, room) in &mut rooms {
            let depth = distances.get(position).copied().unwrap_or(boss_depth);
            let mut room_spec = spec;
            room_spec.threat_budget =
                encounter_threat_budget(spec.threat_budget, room.kind, depth, boss_depth);
            room_spec.max_enemies =
                encounter_enemy_limit(spec.max_enemies, room.kind, depth, boss_depth);
            room.encounter =
                encounter_for(room.kind, room.template, room_spec, &mut encounter_random);
        }
        Self {
            rooms,
            current: start,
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

    pub(crate) fn defeat_current_enemy(&mut self, slot: usize) -> EncounterOutcome {
        let room = self
            .rooms
            .get_mut(&self.current)
            .expect("current room exists");
        let was_cleared = room.cleared;
        let room_cleared = room.defeat_enemy(slot);
        EncounterOutcome {
            room_cleared,
            newly_cleared: room_cleared && !was_cleared,
        }
    }

    pub(crate) fn use_current_respite(&mut self) -> bool {
        let room = self.current_mut();
        if room.kind != RoomKind::Respite || !room.respite_available {
            return false;
        }
        room.respite_available = false;
        true
    }

    pub(crate) fn is_valid(&self) -> bool {
        if self.rooms.len() < 5
            || self.rooms.len() > MAX_ROOM_COUNT
            || !self.rooms.contains_key(&self.current)
        {
            return false;
        }
        for kind in [
            RoomKind::Start,
            RoomKind::Reward,
            RoomKind::Respite,
            RoomKind::Boss,
        ] {
            if self.rooms.values().filter(|room| room.kind == kind).count() != 1 {
                return false;
            }
        }
        if self.rooms.values().any(|room| {
            if room.encounter.len() > 4 {
                return true;
            }
            match room.kind {
                RoomKind::Start | RoomKind::Respite => !room.cleared || !room.encounter.is_empty(),
                RoomKind::Combat | RoomKind::Reward => {
                    room.encounter.is_empty()
                        || room.encounter.iter().any(|enemy| enemy.kind.is_boss())
                        || room.cleared != room.encounter.iter().all(|enemy| enemy.defeated)
                }
                RoomKind::Boss => {
                    room.encounter.len() != 1
                        || !room.encounter[0].kind.is_boss()
                        || room.cleared != room.encounter[0].defeated
                }
            }
        }) {
            return false;
        }
        let start = self
            .rooms
            .iter()
            .find_map(|(position, room)| (room.kind == RoomKind::Start).then_some(*position))
            .expect("validated start count is one");
        let mut reached = BTreeMap::from([(start, ())]);
        let mut queue = VecDeque::from([start]);
        while let Some(position) = queue.pop_front() {
            for direction in Direction::ALL {
                let neighbor = position.neighbor(direction);
                if self.rooms.contains_key(&neighbor) && reached.insert(neighbor, ()).is_none() {
                    queue.push_back(neighbor);
                }
            }
        }
        reached.len() == self.rooms.len()
    }

    #[cfg(test)]
    pub(crate) fn set_current_for_test(&mut self, position: GridPosition) {
        assert!(self.rooms.contains_key(&position));
        self.current = position;
    }
}

fn encounter_for(
    kind: RoomKind,
    template: RoomTemplate,
    spec: FloorSpec,
    random: &mut DeterministicRandom,
) -> Vec<EncounterEnemy> {
    use EncounterEnemyKind::{Lunger, RangedCoward};

    if kind == RoomKind::Boss {
        return vec![EncounterEnemy {
            kind: spec.boss_kind,
            health_bonus: spec.boss_health_bonus,
            defeated: false,
        }];
    }
    if matches!(kind, RoomKind::Start | RoomKind::Respite) {
        return Vec::new();
    }
    let mut budget = spec.threat_budget.max(2);
    let mut encounter: Vec<EncounterEnemy> = Vec::new();
    while encounter.len() < spec.max_enemies.max(1) && budget >= 2 {
        let prefers_coward = match template {
            RoomTemplate::TwinPillars => true,
            RoomTemplate::SplitLane => false,
            _ => random.index(2) == 0,
        };
        let repeated_kind = if encounter.len() >= 2
            && encounter[encounter.len() - 1].kind == encounter[encounter.len() - 2].kind
        {
            Some(encounter[encounter.len() - 1].kind)
        } else {
            None
        };
        let has_ranged = encounter
            .iter()
            .any(|enemy| enemy.kind == EncounterEnemyKind::RangedCoward);
        let prefers_coward = match repeated_kind {
            Some(EncounterEnemyKind::RangedCoward) => false,
            Some(EncounterEnemyKind::Lunger) if budget >= 3 && !has_ranged => true,
            Some(EncounterEnemyKind::Lunger) => break,
            _ => prefers_coward && !has_ranged,
        };
        let kind = if prefers_coward && budget >= 3 {
            RangedCoward
        } else {
            Lunger
        };
        let cost = threat_cost(kind);
        encounter.push(EncounterEnemy {
            kind,
            health_bonus: spec.health_bonus,
            defeated: false,
        });
        budget = budget.saturating_sub(cost);
    }
    encounter
}

fn encounter_threat_budget(floor_budget: u8, kind: RoomKind, depth: u32, boss_depth: u32) -> u8 {
    if matches!(kind, RoomKind::Start | RoomKind::Respite | RoomKind::Boss) {
        return floor_budget;
    }
    let depth_relief = if depth <= 1 {
        2
    } else if depth.saturating_mul(2) <= boss_depth {
        1
    } else {
        0
    };
    let reward_relief = if matches!(kind, RoomKind::Reward) {
        1
    } else {
        0
    };
    floor_budget
        .saturating_sub(depth_relief)
        .saturating_sub(reward_relief)
        .max(2)
}

fn encounter_enemy_limit(floor_limit: usize, kind: RoomKind, depth: u32, boss_depth: u32) -> usize {
    if matches!(kind, RoomKind::Start | RoomKind::Respite | RoomKind::Boss) {
        return floor_limit;
    }
    if depth <= 1 || depth.saturating_mul(2) <= boss_depth || matches!(kind, RoomKind::Reward) {
        floor_limit.saturating_sub(1).max(1)
    } else {
        floor_limit.max(1)
    }
}

const fn threat_cost(kind: EncounterEnemyKind) -> u8 {
    match kind {
        EncounterEnemyKind::Lunger => 2,
        EncounterEnemyKind::RangedCoward => 3,
        EncounterEnemyKind::DinkTank | EncounterEnemyKind::GoonKing => 0,
    }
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

fn shortest_path(
    rooms: &BTreeMap<GridPosition, RoomState>,
    start: GridPosition,
    destination: GridPosition,
) -> Vec<GridPosition> {
    let mut queue = VecDeque::from([start]);
    let mut previous = BTreeMap::from([(start, None)]);
    while let Some(position) = queue.pop_front() {
        if position == destination {
            break;
        }
        for direction in Direction::ALL {
            let neighbor = position.neighbor(direction);
            if rooms.contains_key(&neighbor) && !previous.contains_key(&neighbor) {
                previous.insert(neighbor, Some(position));
                queue.push_back(neighbor);
            }
        }
    }
    let mut path = vec![destination];
    let mut cursor = destination;
    while cursor != start {
        cursor = previous
            .get(&cursor)
            .copied()
            .flatten()
            .expect("generated destination is connected to start");
        path.push(cursor);
    }
    path.reverse();
    path
}

fn role_positions(
    rooms: &BTreeMap<GridPosition, RoomState>,
    primary_path: &[GridPosition],
    boss: GridPosition,
) -> (GridPosition, GridPosition) {
    let mut candidates = primary_path
        .iter()
        .copied()
        .filter(|position| *position != GridPosition::default() && *position != boss)
        .collect::<Vec<_>>();
    for position in rooms.keys().copied() {
        if position != GridPosition::default()
            && position != boss
            && !candidates.contains(&position)
        {
            candidates.push(position);
        }
    }
    debug_assert!(candidates.len() >= 2);
    let reward_index = candidates.len() / 3;
    let reward = candidates[reward_index.min(candidates.len() - 1)];
    let respite = candidates
        .iter()
        .copied()
        .skip((candidates.len() * 2 / 3).min(candidates.len() - 1))
        .find(|position| *position != reward)
        .or_else(|| {
            candidates
                .iter()
                .copied()
                .find(|position| *position != reward)
        })
        .expect("floor has distinct reward and respite candidates");
    (reward, respite)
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
    room_distances(rooms, start)
        .into_iter()
        .max_by_key(|(position, distance)| (*distance, *position))
        .map(|(position, _)| position)
        .expect("generated dungeon contains the start room")
}

fn room_distances(
    rooms: &BTreeMap<GridPosition, RoomState>,
    start: GridPosition,
) -> BTreeMap<GridPosition, u32> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(room_count: usize) -> FloorSpec {
        FloorSpec {
            room_count,
            threat_budget: 6,
            max_enemies: 3,
            health_bonus: 1,
            boss_health_bonus: 4,
            boss_kind: EncounterEnemyKind::DinkTank,
            reward_kind: ItemKind::UsedTampon,
        }
    }

    #[test]
    fn generation_is_deterministic_connected_and_reciprocal() {
        let first = DungeonMap::generate(42, spec(9));
        let second = DungeonMap::generate(42, spec(9));
        assert_eq!(first, second);
        assert_eq!(first.rooms.len(), 9);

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
        assert_eq!(reached.len(), 9);
    }

    #[test]
    fn moving_away_and_back_preserves_room_state() {
        let mut dungeon = DungeonMap::generate(7, spec(9));
        let direction = dungeon.doors(dungeon.current_position())[0];
        assert!(dungeon.move_current(direction));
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
        assert_eq!(collected_item.map(|item| item.kind), None);
    }

    #[test]
    fn item_left_in_a_room_remains_there() {
        let mut dungeon = DungeonMap::generate(7, spec(9));
        dungeon.current = dungeon
            .rooms
            .iter()
            .find_map(|(position, room)| (room.kind == RoomKind::Reward).then_some(*position))
            .expect("reward room exists");
        let item = dungeon.current().item_reward.clone();
        let direction = dungeon.doors(dungeon.current_position())[0];
        assert!(dungeon.move_current(direction));
        assert!(dungeon.move_current(direction.opposite()));
        assert_eq!(
            dungeon.current().item_reward.as_ref().map(|item| item.kind),
            item.map(|item| item.kind)
        );
    }

    #[test]
    fn exactly_one_start_and_boss_are_generated() {
        let dungeon = DungeonMap::generate(99, spec(9));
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
                .filter(|room| room.kind == RoomKind::Reward)
                .count(),
            1
        );
        assert_eq!(
            dungeon
                .rooms
                .values()
                .filter(|room| room.kind == RoomKind::Respite)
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
        assert_eq!(DungeonMap::generate(1, spec(0)).rooms.len(), 5);
        assert_eq!(
            DungeonMap::generate(1, spec(usize::MAX)).rooms.len(),
            MAX_ROOM_COUNT
        );
    }

    #[test]
    fn generated_rooms_keep_authored_template_categories() {
        let dungeon = DungeonMap::generate(123, spec(9));
        for room in dungeon.rooms.values() {
            match room.kind {
                RoomKind::Start => assert_eq!(room.template, RoomTemplate::Open),
                RoomKind::Boss => assert_eq!(room.template, RoomTemplate::BossArena),
                RoomKind::Combat | RoomKind::Reward | RoomKind::Respite => assert!(matches!(
                    room.template,
                    RoomTemplate::CenterBlock | RoomTemplate::TwinPillars | RoomTemplate::SplitLane
                )),
            }
        }
    }

    #[test]
    fn encounter_clear_requires_every_enemy_and_reset_restores_partial_progress() {
        let mut dungeon = DungeonMap::generate(123, spec(9));
        dungeon.current = dungeon
            .rooms
            .iter()
            .find_map(|(position, room)| {
                (room.kind == RoomKind::Combat && room.encounter.len() >= 2).then_some(*position)
            })
            .expect("multi-enemy combat room exists");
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
        let dungeon = DungeonMap::generate(123, spec(9));

        assert!(dungeon.rooms.values().any(|room| room.encounter.len() > 1));
        assert!(dungeon.rooms.values().any(|room| {
            room.encounter
                .iter()
                .any(|enemy| enemy.kind == EncounterEnemyKind::RangedCoward)
        }));
    }

    #[test]
    fn encounters_ramp_with_room_depth_and_reward_rooms_get_relief() {
        assert_eq!(encounter_threat_budget(6, RoomKind::Combat, 1, 4), 4);
        assert_eq!(encounter_threat_budget(6, RoomKind::Combat, 2, 4), 5);
        assert_eq!(encounter_threat_budget(6, RoomKind::Combat, 3, 4), 6);
        assert_eq!(encounter_threat_budget(6, RoomKind::Reward, 3, 4), 5);

        assert_eq!(encounter_enemy_limit(3, RoomKind::Combat, 1, 4), 2);
        assert_eq!(encounter_enemy_limit(3, RoomKind::Combat, 2, 4), 2);
        assert_eq!(encounter_enemy_limit(3, RoomKind::Combat, 3, 4), 3);
        assert_eq!(encounter_enemy_limit(3, RoomKind::Reward, 3, 4), 2);
    }

    #[test]
    fn generated_encounters_never_stack_ranged_enemies() {
        for seed in 0..64 {
            let dungeon = DungeonMap::generate(seed, spec(13));
            assert!(dungeon.rooms.values().all(|room| {
                room.encounter
                    .iter()
                    .filter(|enemy| enemy.kind == EncounterEnemyKind::RangedCoward)
                    .count()
                    <= 1
            }));
        }
    }

    #[test]
    fn boss_clear_is_reported_once() {
        let mut dungeon = DungeonMap::generate(123, spec(9));
        dungeon.current = dungeon
            .rooms
            .iter()
            .find_map(|(position, room)| (room.kind == RoomKind::Boss).then_some(*position))
            .expect("boss room exists");

        let outcome = dungeon.defeat_current_enemy(0);
        assert!(outcome.room_cleared);
        assert!(outcome.newly_cleared);
        assert!(!dungeon.defeat_current_enemy(0).newly_cleared);
    }

    #[test]
    fn respite_is_consumed_exactly_once() {
        let mut dungeon = DungeonMap::generate(123, spec(9));
        dungeon.current = dungeon
            .rooms
            .iter()
            .find_map(|(position, room)| (room.kind == RoomKind::Respite).then_some(*position))
            .expect("respite room exists");
        assert!(dungeon.use_current_respite());
        assert!(!dungeon.use_current_respite());
    }

    #[test]
    fn generated_roles_and_encounters_remain_bounded_across_seeds() {
        for seed in 0..100 {
            let floor_spec = spec(13);
            let dungeon = DungeonMap::generate(seed, floor_spec);
            assert!(dungeon.is_valid());
            for room in dungeon.rooms.values() {
                assert!(room.encounter.len() <= floor_spec.max_enemies);
                if room.kind != RoomKind::Boss {
                    let spent = room
                        .encounter
                        .iter()
                        .map(|enemy| threat_cost(enemy.kind))
                        .sum::<u8>();
                    assert!(spent <= floor_spec.threat_budget);
                    for window in room.encounter.windows(3) {
                        assert!(
                            !(window[0].kind == window[1].kind && window[1].kind == window[2].kind)
                        );
                    }
                }
            }
        }
    }
}
