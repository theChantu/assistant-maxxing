use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::item::{ItemInstance, ItemKind};
use crate::pod::FulfillmentPod;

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
    AccountabilityPartner,
    AffirmationDispenser,
    SupplyCart,
    VolunteerCoordinator,
    VolunteerBoss,
}

impl EncounterEnemyKind {
    pub(crate) const fn is_boss(self) -> bool {
        matches!(self, Self::DinkTank | Self::GoonKing | Self::VolunteerBoss)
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
    pub(crate) volunteer: Option<crate::volunteer::Room>,
    pub(crate) observation: bool,
    pub(crate) trainer: Option<crate::trainer::TrainerPlacement>,
    pub(crate) gratitude: bool,
    pub(crate) pod: Option<FulfillmentPod>,
    pub(crate) token_drop: bool,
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
        if spec.boss_kind == EncounterEnemyKind::VolunteerBoss {
            return Self::volunteer_floor(seed, spec);
        }
        let room_count = spec.room_count.clamp(5, MAX_ROOM_COUNT);
        let start = GridPosition::default();
        let mut rooms = BTreeMap::from([(
            start,
            RoomState {
                volunteer: None,
                observation: false,
                trainer: None,
                gratitude: false,
                pod: None,
                token_drop: false,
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
            let template = match random.index(4) {
                0 => RoomTemplate::CenterBlock,
                1 => RoomTemplate::TwinPillars,
                2 => RoomTemplate::SplitLane,
                _ => RoomTemplate::Open,
            };
            rooms.insert(
                candidate,
                RoomState {
                    volunteer: None,
                    observation: false,
                    trainer: None,
                    gratitude: false,
                    pod: None,
                    token_drop: false,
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
        reward_room.pod = Some(FulfillmentPod::new(
            spec.reward_kind,
            spec.boss_kind != EncounterEnemyKind::DinkTank && random.index(100) < 15,
        ));
        let respite_room = rooms
            .get_mut(&respite_position)
            .expect("respite position exists");
        respite_room.kind = RoomKind::Respite;
        respite_room.cleared = true;
        respite_room.respite_available = true;
        let mut encounter_random = DeterministicRandom::new(seed ^ 0xd1ff_1c01);
        for room in rooms.values_mut() {
            room.encounter = encounter_for(room.kind, room.template, spec, &mut encounter_random);
        }
        let mut ordinary = rooms
            .iter()
            .filter(|(_, room)| room.kind == RoomKind::Combat)
            .map(|(position, _)| (*position, shortest_path(&rooms, start, *position).len()))
            .collect::<Vec<_>>();
        ordinary.sort_by_key(|(position, distance)| (*distance, *position));
        for (index, (position, _)) in ordinary.into_iter().enumerate() {
            // Introduce the circle and support separately before their combined family.
            let family = index % 4;
            let room = rooms.get_mut(&position).expect("ordinary room");
            if family == 0 {
                continue;
            }
            let supported = family >= 2 && spec.threat_budget >= 4 && spec.max_enemies >= 2;
            room.gratitude = family == 1 || (family == 3 && supported);
            room.encounter = vec![EncounterEnemy {
                kind: EncounterEnemyKind::Lunger,
                health_bonus: spec.health_bonus,
                defeated: false,
            }];
            if supported {
                room.encounter.push(EncounterEnemy {
                    kind: EncounterEnemyKind::AffirmationDispenser,
                    health_bonus: spec.health_bonus.min(2),
                    defeated: false,
                });
            }
        }
        let guaranteed = primary_path
            .iter()
            .copied()
            .find(|position| rooms[position].kind == RoomKind::Combat)
            .or_else(|| {
                rooms.iter().find_map(|(position, room)| {
                    (room.kind == RoomKind::Combat).then_some(*position)
                })
            });
        if let Some(position) = guaranteed {
            rooms.get_mut(&position).expect("token room").token_drop = true;
        }
        let optional = rooms.iter().find_map(|(position, room)| {
            (room.kind == RoomKind::Combat && !primary_path.contains(position)).then_some(*position)
        });
        if let Some(position) = optional {
            let room = rooms.get_mut(&position).expect("optional room");
            if random.index(4) == 0 {
                room.token_drop = true;
            }
            if room_count >= 11 {
                room.gratitude = false;
                room.pod = Some(FulfillmentPod::new(spec.reward_kind, false));
            }
        }
        // One authored solo-trainer encounter, selected after pod placement.
        // Keep supported trainers in the lab until their interactive review.
        if let Some(room) = rooms.values_mut().find(|room| {
            room.kind == RoomKind::Combat
                && room.template == RoomTemplate::CenterBlock
                && room.pod.is_none()
        }) {
            room.trainer = Some(if seed & 1 == 0 {
                crate::trainer::TrainerPlacement::East
            } else {
                crate::trainer::TrainerPlacement::West
            });
            room.gratitude = false;
            room.encounter = vec![EncounterEnemy {
                kind: EncounterEnemyKind::Lunger,
                health_bonus: spec.health_bonus,
                defeated: false,
            }];
        }
        if spec.boss_kind == EncounterEnemyKind::DinkTank
            && let Some(room) = rooms.values_mut().find(|room| {
                room.kind == RoomKind::Combat
                    && room.template == RoomTemplate::Open
                    && room.pod.is_none()
                    && room.trainer.is_none()
            })
        {
            room.observation = true;
            room.gratitude = false;
            room.encounter = vec![EncounterEnemy {
                kind: EncounterEnemyKind::Lunger,
                health_bonus: spec.health_bonus,
                defeated: false,
            }];
        }
        Self {
            rooms,
            current: start,
        }
    }

    pub(crate) const fn current_position(&self) -> GridPosition {
        self.current
    }

    fn volunteer_floor(seed: u64, spec: FloorSpec) -> Self {
        use crate::volunteer::Room;
        let mut rooms = BTreeMap::new();
        let mirror = if seed & 1 == 0 { 1 } else { -1 };
        for (index, role) in Room::ROUTE.into_iter().enumerate() {
            let position = GridPosition {
                x: index as i32 * mirror,
                y: 0,
            };
            rooms.insert(
                position,
                crate::volunteer::room_state(role, spec.health_bonus, spec.boss_health_bonus),
            );
        }
        rooms.insert(
            GridPosition {
                x: 3 * mirror,
                y: if seed & 2 == 0 { 1 } else { -1 },
            },
            crate::volunteer::room_state(
                Room::Donations,
                spec.health_bonus,
                spec.boss_health_bonus,
            ),
        );
        Self {
            rooms,
            current: GridPosition::default(),
        }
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
            if room.observation
                && (room.kind != RoomKind::Combat
                    || room.template != RoomTemplate::Open
                    || room.pod.is_some()
                    || room.trainer.is_some()
                    || room.gratitude
                    || room
                        .encounter
                        .iter()
                        .any(|enemy| enemy.kind != EncounterEnemyKind::Lunger))
            {
                return true;
            }
            if room.trainer.is_some()
                && (room.kind != RoomKind::Combat
                    || room.template != RoomTemplate::CenterBlock
                    || room.pod.is_some()
                    || room.gratitude)
            {
                return true;
            }
            let dispensers = room
                .encounter
                .iter()
                .filter(|enemy| enemy.kind == EncounterEnemyKind::AffirmationDispenser)
                .count();
            if dispensers > 1
                || (dispensers > 0
                    && room.encounter.iter().any(|enemy| {
                        enemy.kind == EncounterEnemyKind::RangedCoward || enemy.kind.is_boss()
                    }))
                || (room.gratitude && (room.kind != RoomKind::Combat || room.pod.is_some()))
            {
                return true;
            }
            if room.encounter.len() > 4 {
                return true;
            }
            let partner_roster = room
                .encounter
                .iter()
                .any(|enemy| enemy.kind == EncounterEnemyKind::AccountabilityPartner);
            if let Some(pod) = room.pod {
                if !matches!(room.kind, RoomKind::Combat | RoomKind::Reward)
                    || (pod.state != crate::pod::PodState::Sealed && !pod.prepared)
                    || (pod.state == crate::pod::PodState::Active
                        && (!pod.partner || room.cleared || !partner_roster))
                    || (partner_roster
                        && (!pod.partner
                            || pod.state == crate::pod::PodState::Sealed
                            || room.encounter.len() != 1))
                    || (pod.state == crate::pod::PodState::Open && !room.cleared)
                {
                    return true;
                }
            } else if partner_roster {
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
    while encounter.len() < spec.max_enemies.clamp(1, 4) && budget >= 2 {
        let prefers_coward = match template {
            RoomTemplate::TwinPillars => false,
            RoomTemplate::SplitLane | RoomTemplate::CenterBlock => encounter.is_empty(),
            _ => random.index(2) == 0,
        };
        let has_ranged = encounter
            .iter()
            .any(|enemy| enemy.kind == EncounterEnemyKind::RangedCoward);
        let prefers_coward = prefers_coward && !has_ranged;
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

const fn threat_cost(kind: EncounterEnemyKind) -> u8 {
    match kind {
        EncounterEnemyKind::AffirmationDispenser => 2,
        EncounterEnemyKind::AccountabilityPartner => 3,
        EncounterEnemyKind::Lunger => 2,
        EncounterEnemyKind::RangedCoward => 3,
        EncounterEnemyKind::DinkTank
        | EncounterEnemyKind::GoonKing
        | EncounterEnemyKind::VolunteerBoss => 0,
        EncounterEnemyKind::SupplyCart | EncounterEnemyKind::VolunteerCoordinator => 3,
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
    // Keep the first ordinary room on the boss route available for the guaranteed
    // token. Prefer a side branch for the optional pod and then the respite room.
    let protected = primary_path
        .get(1)
        .copied()
        .filter(|position| *position != boss);
    let mut candidates = rooms
        .keys()
        .copied()
        .filter(|position| {
            *position != GridPosition::default()
                && *position != boss
                && Some(*position) != protected
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|position| (primary_path.contains(position), *position));
    debug_assert!(candidates.len() >= 2);
    (candidates[0], candidates[1])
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
                    RoomTemplate::Open
                        | RoomTemplate::CenterBlock
                        | RoomTemplate::TwinPillars
                        | RoomTemplate::SplitLane
                )),
            }
        }
    }

    #[test]
    fn pod_economy_is_seeded_bounded_and_floor_one_never_has_a_partner() {
        for seed in 0..256 {
            for later in [false, true] {
                let mut floor = spec(13);
                if later {
                    floor.boss_kind = EncounterEnemyKind::GoonKing;
                }
                let dungeon = DungeonMap::generate(seed, floor);
                assert_eq!(dungeon, DungeonMap::generate(seed, floor));
                let boss = dungeon
                    .rooms
                    .iter()
                    .find_map(|(position, room)| (room.kind == RoomKind::Boss).then_some(*position))
                    .unwrap();
                let path = shortest_path(&dungeon.rooms, GridPosition::default(), boss);
                assert!(
                    path.iter()
                        .any(|position| dungeon.rooms[position].token_drop)
                );
                let pods = dungeon
                    .rooms
                    .values()
                    .filter_map(|room| room.pod)
                    .collect::<Vec<_>>();
                assert!((1..=2).contains(&pods.len()));
                assert!(pods.iter().filter(|pod| pod.partner).count() <= usize::from(later));
                assert!(
                    (1..=2).contains(
                        &dungeon
                            .rooms
                            .values()
                            .filter(|room| room.token_drop)
                            .count()
                    )
                );
                assert!(
                    dungeon
                        .rooms
                        .values()
                        .filter(|room| room.token_drop)
                        .all(|room| !room.encounter.is_empty())
                );
            }
        }
    }

    #[test]
    fn hazard_and_support_families_remain_separate_from_safe_rooms_and_ranged_pressure() {
        let mut seen_circle = false;
        let mut seen_support = false;
        let mut seen_combined = false;
        for seed in 0..128 {
            let dungeon = DungeonMap::generate(seed, spec(13));
            for room in dungeon.rooms.values() {
                let support = room
                    .encounter
                    .iter()
                    .filter(|enemy| enemy.kind == EncounterEnemyKind::AffirmationDispenser)
                    .count();
                assert!(support <= 1);
                if room.gratitude {
                    assert_eq!(room.kind, RoomKind::Combat);
                    assert!(room.pod.is_none());
                    assert!(room.encounter.iter().all(|enemy| matches!(
                        enemy.kind,
                        EncounterEnemyKind::Lunger | EncounterEnemyKind::AffirmationDispenser
                    )));
                }
                if support > 0 {
                    assert!(room.encounter.iter().all(|enemy| matches!(
                        enemy.kind,
                        EncounterEnemyKind::Lunger | EncounterEnemyKind::AffirmationDispenser
                    )));
                }
                seen_circle |= room.gratitude && support == 0;
                seen_support |= !room.gratitude && support == 1;
                seen_combined |= room.gratitude && support == 1;
            }
            let restored: DungeonMap =
                serde_json::from_str(&serde_json::to_string(&dungeon).unwrap()).unwrap();
            assert_eq!(restored, dungeon);
        }
        assert!(seen_circle && seen_support && seen_combined);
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
                    assert!(
                        room.encounter
                            .iter()
                            .filter(|enemy| enemy.kind == EncounterEnemyKind::RangedCoward)
                            .count()
                            <= 1
                    );
                }
            }
        }
    }

    #[test]
    fn trainers_are_seeded_solo_encounters_and_survive_serialization() {
        let mut orientations = [false; 2];
        for seed in 0..128 {
            let dungeon = DungeonMap::generate(seed, spec(13));
            let trainers = dungeon
                .rooms
                .values()
                .filter(|room| room.trainer.is_some())
                .collect::<Vec<_>>();
            assert!(trainers.len() <= 1);
            for room in trainers {
                assert_eq!(room.kind, RoomKind::Combat);
                assert_eq!(room.template, RoomTemplate::CenterBlock);
                assert!(!room.gratitude && room.pod.is_none());
                assert_eq!(room.encounter.len(), 1);
                assert_eq!(room.encounter[0].kind, EncounterEnemyKind::Lunger);
                orientations
                    [usize::from(room.trainer == Some(crate::trainer::TrainerPlacement::West))] =
                    true;
            }
            assert_eq!(dungeon, DungeonMap::generate(seed, spec(13)));
            let restored: DungeonMap =
                serde_json::from_str(&serde_json::to_string(&dungeon).unwrap()).unwrap();
            assert_eq!(restored, dungeon);
            assert!(restored.is_valid());
        }
        assert_eq!(orientations, [true, true]);
    }

    #[test]
    fn observation_courts_are_first_floor_only_seeded_and_exclude_other_gimmicks() {
        let mut seen = false;
        for seed in 0..128 {
            let mut floor = spec(13);
            floor.boss_kind = EncounterEnemyKind::DinkTank;
            let dungeon = DungeonMap::generate(seed, floor);
            let courts = dungeon
                .rooms
                .values()
                .filter(|room| room.observation)
                .collect::<Vec<_>>();
            assert!(courts.len() <= 1);
            seen |= !courts.is_empty();
            for room in courts {
                assert_eq!(room.kind, RoomKind::Combat);
                assert_eq!(room.template, RoomTemplate::Open);
                assert!(!room.gratitude && room.trainer.is_none() && room.pod.is_none());
                assert_eq!(room.encounter.len(), 1);
                assert_eq!(room.encounter[0].kind, EncounterEnemyKind::Lunger);
            }
            assert!(dungeon.is_valid());
            assert_eq!(dungeon, DungeonMap::generate(seed, floor));
            let restored: DungeonMap =
                serde_json::from_str(&serde_json::to_string(&dungeon).unwrap()).unwrap();
            assert_eq!(restored, dungeon);
            floor.boss_kind = EncounterEnemyKind::GoonKing;
            assert!(
                DungeonMap::generate(seed, floor)
                    .rooms
                    .values()
                    .all(|room| !room.observation)
            );
        }
        assert!(seen);
    }

    #[test]
    fn pillar_packs_and_firing_lanes_have_distinct_bounded_compositions() {
        for seed in 0..64 {
            let mut random = DeterministicRandom::new(seed);
            let mut floor = spec(13);
            floor.threat_budget = 9;
            floor.max_enemies = 4;
            let pack = encounter_for(
                RoomKind::Combat,
                RoomTemplate::TwinPillars,
                floor,
                &mut random,
            );
            assert_eq!(pack.len(), 4);
            assert!(
                pack.iter()
                    .all(|enemy| enemy.kind == EncounterEnemyKind::Lunger)
            );
            for template in [RoomTemplate::SplitLane, RoomTemplate::CenterBlock] {
                let mixed = encounter_for(RoomKind::Combat, template, floor, &mut random);
                assert_eq!(mixed[0].kind, EncounterEnemyKind::RangedCoward);
                assert!(
                    mixed[1..]
                        .iter()
                        .all(|enemy| enemy.kind == EncounterEnemyKind::Lunger)
                );
                assert_eq!(mixed.len(), 4);
            }
        }
    }
}
