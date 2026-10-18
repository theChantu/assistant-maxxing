use serde::{Deserialize, Serialize};

use crate::{
    item::ItemKind,
    narrative::FloorLandmark,
    pod::{PodOffer, PodState},
    progression::{MAX_RUN_CREDITS, Upgrades},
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
    ConnectionCenter,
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
    pub(crate) connection: Option<crate::connection::ConnectionStage>,
    pub(crate) connection_progress: crate::connection_progress::ConnectionProgress,
    pub(crate) protective_charge: bool,
    pub(crate) upgrades: Upgrades,
    pub(crate) tokens: u8,
    pub(crate) earned_credits: u32,
    pub(crate) banked_credits: u32,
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
            connection: None,
            connection_progress: Default::default(),
            protective_charge: false,
            upgrades: Upgrades::default(),
            tokens: 0,
            earned_credits: 0,
            banked_credits: 0,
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
        if matches!(self.phase, RunPhase::Playing | RunPhase::ConnectionCenter) {
            self.stats.elapsed_millis = self.stats.elapsed_millis.saturating_add(millis);
        }
    }

    pub(crate) fn record_damage(&mut self) {
        if self.combat_active() {
            self.stats.damage_taken = self.stats.damage_taken.saturating_add(1);
        }
    }

    pub(crate) fn record_hit(&mut self) {
        if self.combat_active() {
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
        let partner =
            self.map.current().encounter[slot].kind == EncounterEnemyKind::AccountabilityPartner;
        let outcome = self.map.defeat_current_enemy(slot);
        if outcome.newly_cleared {
            if partner {
                if let Some(pod) = self.map.current_mut().pod.as_mut() {
                    pod.state = PodState::Open;
                }
                self.release_pod_item();
                return outcome;
            }
            if self.map.current().token_drop {
                self.tokens = self
                    .tokens
                    .saturating_add(1)
                    .min(self.upgrades.token_capacity());
                self.map.current_mut().token_drop = false;
            }
            self.earned_credits = self
                .earned_credits
                .saturating_add(if room_kind == RoomKind::Boss { 5 } else { 1 })
                .min(MAX_RUN_CREDITS);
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

    pub(crate) fn combat_active(&self) -> bool {
        self.phase == RunPhase::Playing
            || (self.phase == RunPhase::ConnectionCenter
                && self.connection.is_some_and(|stage| {
                    !crate::connection_progress::roster(stage).is_empty()
                        && !self.connection_progress.clear(stage)
                }))
    }

    pub(crate) fn defeat_connection_enemy(
        &mut self,
        stage: crate::connection::ConnectionStage,
        slot: usize,
    ) -> EncounterOutcome {
        let accepted = self.phase == RunPhase::ConnectionCenter
            && self.connection == Some(stage)
            && self.connection_progress.defeat(stage, slot);
        let cleared = self.connection == Some(stage) && self.connection_progress.clear(stage);
        if accepted {
            self.stats.enemies_defeated = self.stats.enemies_defeated.saturating_add(1);
            if stage == crate::connection::ConnectionStage::Detour
                && cleared
                && !self.connection_progress.detour_claimed
            {
                self.connection_progress.detour_claimed = true;
                self.protective_charge = true;
            }
        }
        EncounterOutcome {
            room_cleared: cleared,
            newly_cleared: accepted && cleared,
        }
    }

    pub(crate) fn choose_connection_route(
        &mut self,
        route: crate::connection_progress::RouteChoice,
    ) -> bool {
        use crate::{connection::ConnectionStage, connection_progress::RouteChoice};
        if self.phase != RunPhase::ConnectionCenter
            || self.connection != Some(ConnectionStage::Preparation)
            || self.connection_progress.route.is_some()
            || !self.connection_progress.clear(ConnectionStage::Diverted)
        {
            return false;
        }
        self.connection_progress.route = Some(route);
        self.connection = Some(if route == RouteChoice::Direct {
            ConnectionStage::Support
        } else {
            ConnectionStage::Detour
        });
        true
    }

    pub(crate) fn inspect_readiness(&mut self) -> bool {
        if self.phase != RunPhase::ConnectionCenter
            || self.connection != Some(crate::connection::ConnectionStage::Readiness)
            || self.connection_progress.inspections >= 3
        {
            return false;
        }
        self.connection_progress.inspections += 1;
        true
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
        if self.floor_number == 1 {
            self.connection_progress = Default::default();
            self.connection = Some(crate::connection::ConnectionStage::Reception);
            self.phase = RunPhase::ConnectionCenter;
        } else {
            self.phase = RunPhase::ExtractionDecision;
        }
        true
    }

    /// Expected-stage comparison makes repeated inputs and stale transitions inert.
    pub(crate) fn advance_connection(
        &mut self,
        expected: crate::connection::ConnectionStage,
    ) -> bool {
        if self.phase != RunPhase::ConnectionCenter || self.connection != Some(expected) {
            return false;
        }
        if expected == crate::connection::ConnectionStage::Preparation
            || (!crate::connection_progress::roster(expected).is_empty()
                && !self.connection_progress.clear(expected))
        {
            return false;
        }
        let Some(next) = expected.next() else {
            return false;
        };
        self.connection = Some(next);
        if next == crate::connection::ConnectionStage::Complete {
            self.phase = RunPhase::ExtractionDecision;
        }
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
        self.connection = None;
        self.connection_progress = Default::default();
        self.map = generate_floor(self.root_seed, self.floor_number, equipped);
        self.phase = RunPhase::Playing;
        true
    }

    pub(crate) fn extract(&mut self) -> bool {
        if self.phase != RunPhase::ExtractionDecision {
            return false;
        }
        self.phase = RunPhase::Extracted;
        self.earned_credits = self
            .earned_credits
            .saturating_add(self.stats.floors_cleared.min(5) * 3)
            .min(MAX_RUN_CREDITS);
        true
    }

    pub(crate) fn defeat(&mut self) -> bool {
        if !matches!(self.phase, RunPhase::Playing | RunPhase::ConnectionCenter) {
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
            RunPhase::BossReflection
            | RunPhase::ExtractionDecision
            | RunPhase::ConnectionCenter => {
                self.map.current().kind == RoomKind::Boss && self.map.current().cleared
            }
            RunPhase::Extracted | RunPhase::Defeated => false,
        };
        self.floor_number > 0
            && self
                .connection
                .map_or(self.connection_progress == Default::default(), |stage| {
                    self.connection_progress.is_valid(stage)
                })
            && match (self.phase, self.connection) {
                (RunPhase::ConnectionCenter, Some(stage)) => {
                    self.floor_number == 1 && stage != crate::connection::ConnectionStage::Complete
                }
                (RunPhase::ConnectionCenter, None) => false,
                (RunPhase::ExtractionDecision, None) => self.floor_number > 1,
                (RunPhase::ExtractionDecision, Some(stage)) => {
                    self.floor_number == 1 && stage == crate::connection::ConnectionStage::Complete
                }
                (_, Some(_)) => false,
                _ => true,
            }
            && self.upgrades.is_valid()
            && self.tokens <= self.upgrades.token_capacity()
            && self.earned_credits <= MAX_RUN_CREDITS
            && self.banked_credits <= self.earned_credits
            && self.reflection.avoidance <= MAX_REFLECTION_METER
            && self.reflection.vulnerability <= MAX_REFLECTION_METER
            && self.observed_landmarks & !FloorLandmark::ALL_MASK == 0
            && phase_matches_room
            && self.map.is_valid()
    }

    pub(crate) fn prepare_pod(
        &mut self,
        equipped: Option<ItemKind>,
        health: u8,
        maximum: u8,
    ) -> bool {
        if !self.map.current().cleared {
            return false;
        }
        let Some(pod) = self.map.current_mut().pod.as_mut() else {
            return false;
        };
        if pod.prepared || pod.state != PodState::Sealed {
            return false;
        }
        pod.offer = if !pod.partner && maximum.saturating_sub(health) >= 2 {
            PodOffer::Recovery
        } else {
            PodOffer::Item(reward_for_floor(self.floor_number, equipped))
        };
        pod.prepared = true;
        true
    }

    /// A false pod reveals for free; genuine purchases change wallet and state together.
    pub(crate) fn open_pod(&mut self, provoke: bool, health: u8, maximum: u8) -> Option<PodOffer> {
        if self.phase != RunPhase::Playing
            || !self.map.current().cleared
            || self.map.current().item_reward.is_some()
        {
            return None;
        }
        let pod = self.map.current().pod?;
        if pod.state != PodState::Sealed || !pod.prepared {
            return None;
        }
        if pod.partner {
            let health_bonus = self.difficulty().health_bonus;
            let room = self.map.current_mut();
            room.pod.as_mut()?.state = PodState::Active;
            room.encounter = vec![crate::world::EncounterEnemy {
                kind: EncounterEnemyKind::AccountabilityPartner,
                health_bonus,
                defeated: false,
            }];
            room.cleared = false;
            return None;
        }
        if provoke
            || self.tokens == 0
            || (pod.offer == PodOffer::Recovery && maximum.saturating_sub(health) < 2)
        {
            return None;
        }
        self.tokens -= 1;
        self.map.current_mut().pod.as_mut()?.state = PodState::Open;
        self.release_pod_item();
        Some(pod.offer)
    }

    fn release_pod_item(&mut self) {
        if let Some(pod) = self.map.current().pod
            && let PodOffer::Item(kind) = pod.offer
        {
            self.map.current_mut().item_reward = Some(crate::item::ItemInstance::new(kind));
        }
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
        EncounterEnemyKind::AffirmationDispenser => 2,
        EncounterEnemyKind::AccountabilityPartner => 3,
        EncounterEnemyKind::Lunger => 2,
        EncounterEnemyKind::RangedCoward => 3,
        EncounterEnemyKind::SupplyCart | EncounterEnemyKind::VolunteerCoordinator => 3,
        EncounterEnemyKind::VolunteerBoss => 10,
        EncounterEnemyKind::DinkTank | EncounterEnemyKind::GoonKing => 10,
    }
}

pub(crate) const fn boss_for_floor(floor_number: u32) -> EncounterEnemyKind {
    if floor_number <= 1 {
        EncounterEnemyKind::DinkTank
    } else if floor_number == 2 {
        EncounterEnemyKind::VolunteerBoss
    } else {
        EncounterEnemyKind::GoonKing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleared_pod(partner: bool) -> RunSession {
        let mut run = RunSession::new(41, None);
        let position = run
            .map
            .iter()
            .find_map(|(position, room)| room.pod.is_some().then_some(position))
            .unwrap();
        run.map.set_current_for_test(position);
        for slot in 0..run.map.current().encounter.len() {
            run.defeat_current_enemy(slot);
        }
        run.map.current_mut().pod.as_mut().unwrap().partner = partner;
        run.prepare_pod(None, 5, 5);
        run
    }

    #[test]
    fn pod_purchase_spends_once_and_preserves_reward_on_repeat_and_reload() {
        let mut run = cleared_pod(false);
        run.tokens = 2;
        let offer = run.open_pod(false, 5, 5).unwrap();
        assert!(matches!(offer, PodOffer::Item(_)));
        assert_eq!(run.tokens, 1);
        let mut loaded: RunSession =
            serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        assert!(loaded.open_pod(false, 5, 5).is_none());
        assert_eq!(loaded.tokens, 1);
        assert!(loaded.map.current().item_reward.is_some());
        assert!(loaded.is_valid_checkpoint());
    }

    #[test]
    fn false_pod_reveals_without_currency_and_does_not_credit_room_twice() {
        let mut run = cleared_pod(true);
        run.tokens = 0;
        let earned = run.earned_credits;
        let rooms = run.stats.rooms_cleared;
        let score = run.score;
        run.open_pod(true, 5, 5);
        assert!(!run.map.current().cleared);
        assert!(run.is_valid_checkpoint());
        run.defeat_current_enemy(0);
        assert!(run.map.current().item_reward.is_some());
        assert_eq!(run.stats.rooms_cleared, rooms);
        assert_eq!(run.earned_credits, earned);
        assert_eq!(run.score, score);
        assert_eq!(run.tokens, 0);
        assert!(!run.defeat_current_enemy(0).newly_cleared);
        assert!(run.is_valid_checkpoint());
    }

    #[test]
    fn genuine_pod_cannot_be_shot_open_or_bought_with_empty_wallet() {
        let mut run = cleared_pod(false);
        run.tokens = 0;
        assert!(run.open_pod(false, 5, 5).is_none());
        run.tokens = 1;
        assert!(run.open_pod(true, 5, 5).is_none());
        assert_eq!(run.tokens, 1);
        assert_eq!(run.map.current().pod.unwrap().state, PodState::Sealed);
    }

    #[test]
    fn extraction_bonus_is_capped_once_and_death_adds_no_bonus() {
        let mut run = RunSession::new(9, None);
        run.earned_credits = 20;
        run.stats.floors_cleared = 1000;
        run.phase = RunPhase::ExtractionDecision;
        assert!(run.extract());
        assert_eq!(run.earned_credits, 35);
        assert!(!run.extract());
        assert_eq!(run.earned_credits, 35);
        let mut death = RunSession::new(9, None);
        death.earned_credits = 20;
        death.stats.floors_cleared = 1000;
        assert!(death.defeat());
        assert_eq!(death.earned_credits, 20);
    }

    #[test]
    fn recovery_offer_is_fixed_and_cannot_be_wasted_after_healing() {
        let mut run = cleared_pod(false);
        run.map.current_mut().pod.as_mut().unwrap().prepared = false;
        run.tokens = 1;
        run.prepare_pod(None, 2, 5);
        assert_eq!(run.map.current().pod.unwrap().offer, PodOffer::Recovery);
        assert!(run.open_pod(false, 4, 5).is_none());
        assert_eq!(run.tokens, 1);
        assert_eq!(run.open_pod(false, 2, 5), Some(PodOffer::Recovery));
    }

    #[test]
    fn earned_credits_and_wallet_are_bounded_and_do_not_reward_repeated_clears() {
        let mut run = RunSession::new(3, None);
        let position = run
            .map
            .iter()
            .find_map(|(position, room)| room.token_drop.then_some(position))
            .unwrap();
        run.map.set_current_for_test(position);
        run.tokens = 3;
        run.earned_credits = MAX_RUN_CREDITS;
        for slot in 0..run.map.current().encounter.len() {
            run.defeat_current_enemy(slot);
        }
        assert_eq!(run.tokens, 3);
        assert_eq!(run.earned_credits, MAX_RUN_CREDITS);
        assert!(!run.map.current().token_drop);
        assert!(!run.defeat_current_enemy(0).newly_cleared);
    }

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
    fn boss_roster_introduces_volunteer_chapter_before_goon_king() {
        assert_eq!(boss_for_floor(1), EncounterEnemyKind::DinkTank);
        assert_eq!(boss_for_floor(2), EncounterEnemyKind::VolunteerBoss);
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
        assert_eq!(second_boss, Some(EncounterEnemyKind::VolunteerBoss));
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
        assert_eq!(run.phase, RunPhase::ConnectionCenter);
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
