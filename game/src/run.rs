use serde::{Deserialize, Serialize};

use crate::{
    item::ItemKind,
    narrative::FloorLandmark,
    world::{DungeonMap, EncounterEnemyKind, EncounterOutcome, FloorSpec, RoomKind},
};

pub(crate) const MAX_DIFFICULTY_TIER: u32 = 8;
pub(crate) const MAX_REFLECTION_METER: u8 = 8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DifficultyProfile {
    pub(crate) tier: u32,
    pub(crate) room_count: usize,
    pub(crate) threat_budget: u8,
    pub(crate) max_enemies: usize,
    pub(crate) health_bonus: u8,
    pub(crate) boss_health_bonus: u8,
    pub(crate) cadence_multiplier: f32,
}

impl DifficultyProfile {
    pub(crate) fn for_floor(floor_number: u32) -> Self {
        let tier = floor_number.saturating_sub(1).min(MAX_DIFFICULTY_TIER);
        Self {
            tier,
            room_count: 9 + usize::try_from((tier / 2).min(4)).expect("tier fits usize"),
            threat_budget: u8::try_from(4 + tier.min(6)).expect("bounded budget fits u8"),
            max_enemies: 2 + usize::try_from((tier / 3).min(2)).expect("tier fits usize"),
            health_bonus: u8::try_from((tier / 2).min(4)).expect("bounded health fits u8"),
            boss_health_bonus: u8::try_from((tier * 2).min(16))
                .expect("bounded boss health fits u8"),
            cadence_multiplier: 1.15 + tier as f32 * 0.04,
        }
    }

    fn floor_spec(self, reward_kind: ItemKind, boss_kind: EncounterEnemyKind) -> FloorSpec {
        FloorSpec {
            room_count: self.room_count,
            threat_budget: self.threat_budget,
            max_enemies: self.max_enemies,
            health_bonus: self.health_bonus,
            boss_health_bonus: self.boss_health_bonus,
            boss_kind,
            reward_kind,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RunPhase {
    Playing,
    BossReflection,
    ExtractionDecision,
    Extracted,
    Defeated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BossReflectionChoice {
    HideBehindHobby,
    AdmitNeed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReflectionMeters {
    pub(crate) avoidance: u8,
    pub(crate) vulnerability: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RunStats {
    pub(crate) rooms_cleared: u32,
    pub(crate) floors_cleared: u32,
    pub(crate) enemies_defeated: u32,
    pub(crate) damage_taken: u32,
    pub(crate) shots_hit: u32,
    pub(crate) elapsed_millis: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RunSession {
    pub(crate) root_seed: u64,
    pub(crate) floor_number: u32,
    pub(crate) map: DungeonMap,
    pub(crate) phase: RunPhase,
    pub(crate) stats: RunStats,
    pub(crate) score: u64,
    pub(crate) reflection: ReflectionMeters,
    observed_landmarks: u8,
}

impl RunSession {
    pub(crate) fn new(root_seed: u64, equipped: Option<ItemKind>) -> Self {
        let floor_number = 1;
        Self {
            root_seed,
            floor_number,
            map: generate_floor(root_seed, floor_number, equipped),
            phase: RunPhase::Playing,
            stats: RunStats::default(),
            score: 0,
            reflection: ReflectionMeters::default(),
            observed_landmarks: 0,
        }
    }

    pub(crate) fn difficulty(&self) -> DifficultyProfile {
        DifficultyProfile::for_floor(self.floor_number)
    }

    pub(crate) fn add_elapsed_millis(&mut self, millis: u64) {
        if self.phase == RunPhase::Playing {
            self.stats.elapsed_millis = self.stats.elapsed_millis.saturating_add(millis);
        }
    }

    pub(crate) fn record_damage(&mut self) {
        if self.phase == RunPhase::Playing {
            self.stats.damage_taken = self.stats.damage_taken.saturating_add(1);
        }
    }

    pub(crate) fn record_hit(&mut self) {
        if self.phase == RunPhase::Playing {
            self.stats.shots_hit = self.stats.shots_hit.saturating_add(1);
        }
    }

    pub(crate) fn defeat_current_enemy(&mut self, slot: usize) -> EncounterOutcome {
        if self.phase != RunPhase::Playing
            || self
                .map
                .current()
                .encounter
                .get(slot)
                .is_none_or(|enemy| enemy.defeated)
        {
            return EncounterOutcome {
                room_cleared: self.map.current().cleared,
                newly_cleared: false,
            };
        }
        self.stats.enemies_defeated = self.stats.enemies_defeated.saturating_add(1);
        let room_points = self
            .map
            .current()
            .encounter
            .iter()
            .map(|enemy| u64::from(enemy_threat(enemy.kind)) * 100)
            .sum::<u64>();
        let room_kind = self.map.current().kind;
        let outcome = self.map.defeat_current_enemy(slot);
        if outcome.newly_cleared {
            self.stats.rooms_cleared = self.stats.rooms_cleared.saturating_add(1);
            self.score = self.score.saturating_add(room_points);
            if room_kind == RoomKind::Boss {
                self.stats.floors_cleared = self.stats.floors_cleared.saturating_add(1);
                self.score = self
                    .score
                    .saturating_add(u64::from(self.floor_number).saturating_mul(1_000));
                self.phase = RunPhase::BossReflection;
            }
        }
        outcome
    }

    pub(crate) fn resolve_boss_reflection(&mut self, choice: BossReflectionChoice) -> bool {
        if self.phase != RunPhase::BossReflection {
            return false;
        }
        match choice {
            BossReflectionChoice::HideBehindHobby => {
                self.reflection.avoidance = self
                    .reflection
                    .avoidance
                    .saturating_add(1)
                    .min(MAX_REFLECTION_METER);
            }
            BossReflectionChoice::AdmitNeed => {
                self.reflection.vulnerability = self
                    .reflection
                    .vulnerability
                    .saturating_add(1)
                    .min(MAX_REFLECTION_METER);
            }
        }
        self.phase = RunPhase::ExtractionDecision;
        true
    }

    pub(crate) const fn has_observed_landmark(&self, landmark: FloorLandmark) -> bool {
        self.observed_landmarks & landmark.mask() != 0
    }

    pub(crate) fn observe_landmark(&mut self, landmark: FloorLandmark) -> bool {
        if self.floor_number != 1 || self.has_observed_landmark(landmark) {
            return false;
        }
        self.observed_landmarks |= landmark.mask();
        true
    }

    pub(crate) fn descend(&mut self, equipped: Option<ItemKind>) -> bool {
        if self.phase != RunPhase::ExtractionDecision {
            return false;
        }
        self.floor_number = self.floor_number.saturating_add(1);
        self.map = generate_floor(self.root_seed, self.floor_number, equipped);
        self.phase = RunPhase::Playing;
        true
    }

    pub(crate) fn extract(&mut self) -> bool {
        if self.phase != RunPhase::ExtractionDecision {
            return false;
        }
        self.phase = RunPhase::Extracted;
        true
    }

    pub(crate) fn defeat(&mut self) -> bool {
        if self.phase != RunPhase::Playing {
            return false;
        }
        self.phase = RunPhase::Defeated;
        true
    }

    pub(crate) fn is_valid_checkpoint(&self) -> bool {
        let phase_matches_room = match self.phase {
            RunPhase::Playing => {
                self.map.current().kind != RoomKind::Boss || !self.map.current().cleared
            }
            RunPhase::BossReflection | RunPhase::ExtractionDecision => {
                self.map.current().kind == RoomKind::Boss && self.map.current().cleared
            }
            RunPhase::Extracted | RunPhase::Defeated => false,
        };
        self.floor_number > 0
            && self.reflection.avoidance <= MAX_REFLECTION_METER
            && self.reflection.vulnerability <= MAX_REFLECTION_METER
            && self.observed_landmarks & !FloorLandmark::ALL_MASK == 0
            && phase_matches_room
            && self.map.is_valid()
    }
}

pub(crate) fn reward_for_floor(floor_number: u32, equipped: Option<ItemKind>) -> ItemKind {
    let kinds = [
        ItemKind::UsedTampon,
        ItemKind::SpikedDrink,
        ItemKind::FoundInMomsDrawer,
    ];
    let start = floor_number.saturating_sub(1) as usize % kinds.len();
    for offset in 0..kinds.len() {
        let candidate = kinds[(start + offset) % kinds.len()];
        if Some(candidate) != equipped {
            return candidate;
        }
    }
    unreachable!("the reward pool contains more than one item kind")
}

fn generate_floor(root_seed: u64, floor_number: u32, equipped: Option<ItemKind>) -> DungeonMap {
    let profile = DifficultyProfile::for_floor(floor_number);
    DungeonMap::generate(
        floor_seed(root_seed, floor_number),
        profile.floor_spec(
            reward_for_floor(floor_number, equipped),
            boss_for_floor(floor_number),
        ),
    )
}

fn floor_seed(root_seed: u64, floor_number: u32) -> u64 {
    let mut value = root_seed ^ u64::from(floor_number).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

const fn enemy_threat(kind: EncounterEnemyKind) -> u8 {
    match kind {
        EncounterEnemyKind::Lunger => 2,
        EncounterEnemyKind::RangedCoward => 3,
        EncounterEnemyKind::DinkTank | EncounterEnemyKind::GoonKing => 10,
    }
}

pub(crate) const fn boss_for_floor(floor_number: u32) -> EncounterEnemyKind {
    if floor_number <= 1 {
        EncounterEnemyKind::DinkTank
    } else {
        EncounterEnemyKind::GoonKing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn difficulty_grows_then_plateaus() {
        let first = DifficultyProfile::for_floor(1);
        let capped = DifficultyProfile::for_floor(MAX_DIFFICULTY_TIER + 1);
        let later = DifficultyProfile::for_floor(10_000);
        assert!(capped.threat_budget > first.threat_budget);
        assert_eq!(capped, later);
        assert!(capped.max_enemies <= 4);
        assert_eq!(first.cadence_multiplier, 1.15);
        assert!(capped.cadence_multiplier <= 1.5);
    }

    #[test]
    fn reward_never_duplicates_equipped_kind() {
        assert_eq!(
            reward_for_floor(1, Some(ItemKind::UsedTampon)),
            ItemKind::SpikedDrink
        );
        assert_eq!(
            reward_for_floor(2, Some(ItemKind::SpikedDrink)),
            ItemKind::FoundInMomsDrawer
        );
        assert_eq!(
            reward_for_floor(3, Some(ItemKind::FoundInMomsDrawer)),
            ItemKind::UsedTampon
        );
    }

    #[test]
    fn approved_boss_roster_starts_with_dink_tank_then_uses_goon_king() {
        assert_eq!(boss_for_floor(1), EncounterEnemyKind::DinkTank);
        assert_eq!(boss_for_floor(2), EncounterEnemyKind::GoonKing);
        assert_eq!(boss_for_floor(u32::MAX), EncounterEnemyKind::GoonKing);

        let mut run = RunSession::new(42, None);
        let first_boss = run
            .map
            .iter()
            .find_map(|(_, room)| (room.kind == RoomKind::Boss).then(|| room.encounter[0].kind));
        assert_eq!(first_boss, Some(EncounterEnemyKind::DinkTank));

        run.phase = RunPhase::ExtractionDecision;
        assert!(run.descend(None));
        let second_boss = run
            .map
            .iter()
            .find_map(|(_, room)| (room.kind == RoomKind::Boss).then(|| room.encounter[0].kind));
        assert_eq!(second_boss, Some(EncounterEnemyKind::GoonKing));
    }

    #[test]
    fn extraction_and_descent_are_explicit_terminal_choices() {
        let mut run = RunSession::new(42, None);
        assert!(!run.descend(None));
        run.phase = RunPhase::ExtractionDecision;
        assert!(run.descend(None));
        assert_eq!(run.floor_number, 2);
        assert_eq!(run.phase, RunPhase::Playing);

        run.phase = RunPhase::ExtractionDecision;
        assert!(run.extract());
        assert!(!run.extract());
        assert!(!run.defeat());
    }

    #[test]
    fn death_is_terminal_and_idempotent() {
        let mut run = RunSession::new(7, None);
        assert!(run.defeat());
        assert_eq!(run.phase, RunPhase::Defeated);
        assert!(!run.defeat());
        assert!(!run.descend(None));
    }

    #[test]
    fn boss_reflection_is_required_once_and_both_meters_are_capped() {
        let mut run = RunSession::new(7, None);
        run.phase = RunPhase::BossReflection;
        assert!(!run.extract());
        assert!(run.resolve_boss_reflection(BossReflectionChoice::HideBehindHobby));
        assert_eq!(run.reflection.avoidance, 1);
        assert_eq!(run.phase, RunPhase::ExtractionDecision);
        assert!(!run.resolve_boss_reflection(BossReflectionChoice::AdmitNeed));

        for _ in 0..20 {
            run.phase = RunPhase::BossReflection;
            assert!(run.resolve_boss_reflection(BossReflectionChoice::AdmitNeed));
        }
        assert_eq!(run.reflection.vulnerability, MAX_REFLECTION_METER);
        assert!(run.reflection.avoidance <= MAX_REFLECTION_METER);

        run.phase = RunPhase::Playing;
        run.reflection.avoidance = MAX_REFLECTION_METER + 1;
        assert!(!run.is_valid_checkpoint());
    }

    #[test]
    fn floor_one_landmark_observations_are_idempotent_and_checkpoint_safe() {
        let mut run = RunSession::new(7, None);
        for landmark in FloorLandmark::ALL {
            assert!(!run.has_observed_landmark(landmark));
            assert!(run.observe_landmark(landmark));
            assert!(run.has_observed_landmark(landmark));
            assert!(!run.observe_landmark(landmark));
        }
        assert!(run.is_valid_checkpoint());

        run.observed_landmarks = FloorLandmark::ALL_MASK | (1 << 7);
        assert!(!run.is_valid_checkpoint());
    }

    #[test]
    fn floor_generation_uses_stable_seed_derivation() {
        let first = RunSession::new(99, None);
        let second = RunSession::new(99, None);
        assert_eq!(first.map, second.map);
        assert_ne!(floor_seed(99, 1), floor_seed(99, 2));
    }

    #[test]
    fn cleared_rooms_and_enemies_cannot_be_scored_twice() {
        let mut run = RunSession::new(123, None);
        let (position, enemy_count) = run
            .map
            .iter()
            .find_map(|(position, room)| {
                (!room.encounter.is_empty() && room.kind != RoomKind::Boss)
                    .then_some((position, room.encounter.len()))
            })
            .expect("combat room exists");
        run.map.set_current_for_test(position);
        for slot in 0..enemy_count {
            run.defeat_current_enemy(slot);
        }
        let score = run.score;
        let rooms = run.stats.rooms_cleared;
        let kills = run.stats.enemies_defeated;

        run.defeat_current_enemy(0);
        assert_eq!(run.score, score);
        assert_eq!(run.stats.rooms_cleared, rooms);
        assert_eq!(run.stats.enemies_defeated, kills);
    }
}
