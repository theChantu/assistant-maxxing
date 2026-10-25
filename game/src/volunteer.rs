//! Volunteer logistics chapter. Role names are provisional, never recipient caricatures.
use super::*;
use serde::{Deserialize, Serialize};

const WARNING_SECONDS: f32 = 1.2;
const ACTIVE_SECONDS: f32 = 0.6;
const DELIVERY_SPEED: f32 = 640.0;

pub(super) fn preview_role(argument: &str) -> Option<Room> {
    if argument == "--volunteer-review" {
        return Some(Room::Arrival);
    }
    if let Some(role) = crate::volunteer_scene::showcase_role(argument) {
        return Some(role);
    }
    Some(match argument.strip_prefix("--volunteer-preview")? {
        "" | "=arrival" => Room::Arrival,
        "=cart" => Room::Cart,
        "=coordinator" => Room::Coordinator,
        "=belts" => Room::Belts,
        "=cart-belts" => Room::CartBelts,
        "=dispatch" => Room::Dispatch,
        "=combined" => Room::Combined,
        "=respite" => Room::Respite,
        "=boss" | "=phase2" | "=charge" | "=volley" | "=reflection" | "=handoff" => Room::Boss,
        "=donations" => Room::Donations,
        _ => return None,
    })
}

#[derive(Resource, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Preview {
    #[default]
    Live,
    PhaseTwo,
    Charge,
    Volley,
    Reflection,
    Handoff,
}
impl Preview {
    pub(super) fn from_args() -> Self {
        std::env::args()
            .find_map(|arg| {
                Some(match arg.as_str() {
                    "--volunteer-preview=phase2" => Self::PhaseTwo,
                    "--volunteer-preview=charge" => Self::Charge,
                    "--volunteer-preview=volley" => Self::Volley,
                    "--volunteer-preview=reflection" => Self::Reflection,
                    "--volunteer-preview=handoff" => Self::Handoff,
                    _ => return None,
                })
            })
            .unwrap_or_default()
    }
}
pub(super) fn initialize_preview(
    lab: Res<CombatLab>,
    preview: Res<Preview>,
    mut enemies: Query<&mut TestEnemy, Added<TestEnemy>>,
) {
    if !lab.is_active() || lab.current != Some(CombatLabEncounter::Volunteer(Room::Boss)) {
        return;
    }
    for mut enemy in &mut enemies {
        if enemy.brain.archetype() != EnemyArchetype::VolunteerBoss {
            continue;
        }
        if *preview == Preview::PhaseTwo {
            enemy.health = enemy.max_health / 2;
        }
        if matches!(*preview, Preview::Charge | Preview::Volley) {
            enemy.brain =
                EnemyBrain::volunteer_attack(if *preview == Preview::Charge { 1 } else { 2 });
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Room {
    Arrival,
    Cart,
    Coordinator,
    Belts,
    CartBelts,
    Dispatch,
    Combined,
    Respite,
    Boss,
    Donations,
}
impl Room {
    pub(crate) const ROUTE: [Self; 9] = [
        Self::Arrival,
        Self::Cart,
        Self::Coordinator,
        Self::Belts,
        Self::CartBelts,
        Self::Dispatch,
        Self::Combined,
        Self::Respite,
        Self::Boss,
    ];
    fn belts(self) -> bool {
        matches!(
            self,
            Self::Belts | Self::CartBelts | Self::Combined | Self::Boss
        )
    }
    fn label(self) -> &'static str {
        match self {
            Self::Arrival => {
                "VOLUNTEER COORDINATION / WORKING CHAPTER\nDonation intake / meal packing / dispatch"
            }
            Self::Cart => {
                "DELIVERY TRAINING\nSupply carts commit to straight runs. Bait a wall slam."
            }
            Self::Coordinator => {
                "URGENT ASSIGNMENTS\nLeave the marked area before dispatch. Interrupt the coordinator."
            }
            Self::Belts => "SORTING FLOOR\nAmber: prepare / green: transport / dark: recovery",
            Self::CartBelts => "DELIVERY LANES\nConveyors carry volunteers and equipment alike.",
            Self::Dispatch => "DISPATCH DESK\nClear the assignment or move around it.",
            Self::Combined => "OUTBOUND LOGISTICS\nCart, coordinator, sorting lanes.",
            Self::Respite => "VOLUNTEER BREAK ROOM\nThe work helped. You are allowed to rest.",
            Self::Boss => {
                "COORDINATION BOSS [IDENTITY TBD]\nAssignments / delivery run / dispatch volley"
            }
            Self::Donations => "DONATION STORAGE\nSupplies ready for collection.",
        }
    }
}

pub(crate) fn room_state(role: Room, health: u8, boss_health: u8) -> RoomState {
    use EncounterEnemyKind::*;
    let kinds: &[EncounterEnemyKind] = match role {
        Room::Cart | Room::CartBelts | Room::Donations => &[SupplyCart],
        Room::Coordinator => &[VolunteerCoordinator],
        Room::Belts => &[Lunger],
        Room::Dispatch => &[VolunteerCoordinator, RangedCoward],
        Room::Combined => &[SupplyCart, VolunteerCoordinator],
        Room::Boss => &[VolunteerBoss],
        _ => &[],
    };
    let kind = match role {
        Room::Arrival => RoomKind::Start,
        Room::Respite => RoomKind::Respite,
        Room::Boss => RoomKind::Boss,
        Room::Donations => RoomKind::Reward,
        _ => RoomKind::Combat,
    };
    RoomState {
        volunteer: Some(role),
        observation: false,
        trainer: None,
        gratitude: false,
        pod: None,
        token_drop: role == Room::Cart,
        kind,
        template: match role {
            Room::Boss => RoomTemplate::BossArena,
            Room::Dispatch | Room::Combined => RoomTemplate::TwinPillars,
            Room::CartBelts => RoomTemplate::SplitLane,
            _ => RoomTemplate::Open,
        },
        visited: role == Room::Arrival,
        cleared: kinds.is_empty(),
        item_reward: (role == Room::Donations)
            .then(|| item::ItemInstance::new(ItemKind::UsedTampon)),
        respite_available: role == Room::Respite,
        encounter: kinds
            .iter()
            .map(|kind| world::EncounterEnemy {
                kind: *kind,
                health_bonus: if kind.is_boss() { boss_health } else { health },
                defeated: false,
            })
            .collect(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Idle,
    Warning,
    Active,
    Recovery,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Brain {
    kind: EnemyArchetype,
    step: Step,
    remaining: f32,
    direction: Vec2,
    attack: u8,
    fired: bool,
}
impl Brain {
    pub(crate) fn delay(&mut self, delay: f32) {
        self.remaining += delay;
    }
    pub(crate) fn with_attack(mut self, attack: u8) -> Self {
        self.attack = attack % 3;
        self
    }
    pub(crate) fn new(kind: EnemyArchetype) -> Self {
        Self {
            kind,
            step: Step::Idle,
            remaining: if kind == EnemyArchetype::SupplyCart {
                0.55
            } else {
                WARNING_SECONDS
            },
            direction: Vec2::X,
            attack: 0,
            fired: false,
        }
    }
    pub(crate) fn assignment(self) -> bool {
        self.kind == EnemyArchetype::VolunteerCoordinator
            || self.kind == EnemyArchetype::VolunteerBoss && self.attack == 0
    }
    pub(crate) const fn cue(self) -> EnemyCue {
        match self.step {
            Step::Idle => EnemyCue::Chase,
            Step::Warning => EnemyCue::Telegraph,
            Step::Active => EnemyCue::Attack,
            Step::Recovery => EnemyCue::Recover,
        }
    }
    pub(crate) fn interrupt(&mut self, duration: f32) {
        self.step = Step::Recovery;
        self.remaining = duration.max(0.1);
    }
    pub(crate) fn tick(&mut self, delta: f32, observation: EnemyObservation) -> EnemyIntent {
        self.remaining = (self.remaining - delta.max(0.0)).max(0.0);
        if self.remaining == 0.0 {
            match self.step {
                Step::Idle
                    if observation.attacks_allowed
                        && observation.has_line_of_sight
                        && (self.kind != EnemyArchetype::SupplyCart
                            || observation.distance_to_player <= 420.0) =>
                {
                    self.step = Step::Warning;
                    self.remaining = WARNING_SECONDS;
                    self.fired = false;
                    self.direction = observation.direction_to_player;
                    if self.kind == EnemyArchetype::SupplyCart {
                        self.direction = if self.direction.x.abs() > self.direction.y.abs() {
                            Vec2::new(self.direction.x.signum(), 0.0)
                        } else {
                            Vec2::new(0.0, self.direction.y.signum())
                        };
                    }
                }
                Step::Idle => {}
                Step::Warning => {
                    self.step = Step::Active;
                    self.remaining = ACTIVE_SECONDS;
                }
                Step::Active => {
                    self.step = Step::Recovery;
                    self.remaining = 1.3;
                }
                Step::Recovery => {
                    self.step = Step::Idle;
                    self.remaining = 0.8;
                    if self.kind == EnemyArchetype::VolunteerBoss {
                        self.attack = (self.attack
                            + if observation.health_fraction <= 0.5 {
                                2
                            } else {
                                1
                            })
                            % 3;
                    }
                }
            }
        }
        let assignment = self.assignment();
        let volley = self.kind == EnemyArchetype::VolunteerBoss && self.attack == 2;
        let mut intent = EnemyIntent {
            cue: self.cue(),
            ..EnemyIntent::IDLE
        };
        match self.step {
            Step::Idle => {
                intent.movement_direction = observation.navigation_direction;
                intent.speed = if observation.distance_to_player > 260.0 {
                    if self.kind == EnemyArchetype::SupplyCart {
                        190.0
                    } else {
                        110.0
                    }
                } else {
                    0.0
                };
            }
            Step::Warning | Step::Active => {
                if !assignment {
                    intent.attack_preview = Some(enemy::EnemyAttackPreview {
                        pattern: if volley {
                            EnemyAttackPattern::Spread
                        } else {
                            EnemyAttackPattern::Charge
                        },
                        direction: self.direction,
                        progress: if self.step == Step::Warning {
                            1.0 - self.remaining / WARNING_SECONDS
                        } else {
                            1.0
                        },
                        maximum_distance: 384.0,
                        spread_radians: if volley { 0.38 } else { 0.0 },
                    });
                }
                if self.step == Step::Active && !assignment {
                    if volley && !self.fired {
                        intent.projectile_direction = Some(self.direction);
                        intent.projectile_spread_radians = Some(0.38);
                        self.fired = true;
                    } else if !volley {
                        intent.movement_direction = self.direction;
                        intent.speed = DELIVERY_SPEED;
                        intent.can_damage = true;
                    }
                }
            }
            Step::Recovery => {
                intent.recovery_progress = Some((1.0 - self.remaining / 1.3).clamp(0.0, 1.0))
            }
        }
        intent
    }
}

#[derive(Component)]
pub(super) struct Assignment {
    owner: Entity,
    remaining: f32,
    center: Vec2,
}
impl Assignment {
    pub(super) fn review_escape(&self, position: Vec2) -> Option<Vec2> {
        let relative = position - self.center;
        let half = (ZONE_SIZE + PLAYER_SIZE) * 0.5 + Vec2::splat(24.0);
        if relative.x.abs() >= half.x || relative.y.abs() >= half.y {
            return None;
        }
        Some(if half.x - relative.x.abs() < half.y - relative.y.abs() {
            Vec2::X * if relative.x >= 0.0 { 1.0 } else { -1.0 }
        } else {
            Vec2::Y * if relative.y >= 0.0 { 1.0 } else { -1.0 }
        })
    }
}

pub(super) fn cleanup_assignments(
    mut commands: Commands,
    run: Res<RunWorld>,
    zones: Query<(Entity, &Assignment)>,
    enemies: Query<&TestEnemy>,
) {
    for (entity, zone) in &zones {
        if !run.combat_active() || enemies.get(zone.owner).is_err() {
            commands.entity(entity).despawn();
        }
    }
}
const ZONE_SIZE: Vec2 = Vec2::new(128.0, 96.0);
#[derive(Component)]
pub(super) struct AssignmentLabel(Entity);
fn assignment_centers(target: Vec2, phase_two: bool) -> Vec<Vec2> {
    let first = bounded_entity_position(target, ZONE_SIZE);
    let mut centers = vec![first];
    if phase_two {
        centers.push(first + Vec2::X * if first.x >= 0.0 { -192.0 } else { 192.0 });
    }
    centers
}
pub(super) fn spawn_assignment(
    commands: &mut Commands,
    owner: Entity,
    target: Vec2,
    phase_two: bool,
) {
    for center in assignment_centers(target, phase_two) {
        let zone = commands
            .spawn((
                Assignment {
                    owner,
                    remaining: WARNING_SECONDS + ACTIVE_SECONDS,
                    center,
                },
                Sprite::from_color(Color::srgb(0.65, 0.49, 0.16), ZONE_SIZE),
                Transform::from_translation(center.extend(0.24)),
            ))
            .id();
        commands.entity(zone).with_children(|parent| {
            parent.spawn((
                AssignmentLabel(zone),
                Text2d::new("URGENT NEED\nDISPATCH ZONE"),
                TextFont {
                    font_size: FontSize::Px(12.0),
                    ..default()
                },
                Transform::from_xyz(0.0, 0.0, 0.01),
            ));
        });
    }
}

pub(super) fn tick_assignments(
    mut commands: Commands,
    time: Res<Time>,
    mut state: PlayerDamageState,
    mut zones: Query<(Entity, &mut Assignment, &mut Sprite)>,
    enemies: Query<&TestEnemy>,
    mut players: Query<(&mut Player, &Transform)>,
    mut labels: Query<(&AssignmentLabel, &mut Text2d)>,
) {
    let Ok((mut player, transform)) = players.single_mut() else {
        return;
    };
    for (entity, mut zone, mut sprite) in &mut zones {
        let valid = enemies.get(zone.owner).is_ok_and(|enemy| {
            enemy.health > 0
                && enemy.brain.assignment()
                && matches!(enemy.brain.cue(), EnemyCue::Telegraph | EnemyCue::Attack)
        });
        if !valid || !state.run.combat_active() {
            commands.entity(entity).despawn();
            continue;
        }
        zone.remaining = (zone.remaining - time.delta_secs()).max(0.0);
        if zone.remaining == 0.0 {
            commands.entity(entity).despawn();
            continue;
        }
        let active = zone.remaining <= ACTIVE_SECONDS;
        sprite.color = if active {
            Color::srgb(0.75, 0.22, 0.12)
        } else {
            Color::srgb(0.65, 0.49, 0.16)
        };
        if active
            && player.invulnerability_remaining <= 0.0
            && player.dash_remaining <= 0.0
            && overlaps(
                transform.translation.truncate(),
                PLAYER_SIZE,
                zone.center,
                ZONE_SIZE,
            )
        {
            damage_player_once(
                &mut player,
                transform.translation.truncate(),
                (transform.translation.truncate() - zone.center).normalize_or_zero(),
                &mut state.shake,
                &mut state.feedback,
                &mut state.run,
                &mut state.checkpoint,
            );
        }
    }
    for (label, mut text) in &mut labels {
        if let Ok((_, zone, _)) = zones.get(label.0) {
            text.0 = if zone.remaining <= ACTIVE_SECONDS {
                "DISPATCH\nACTIVE"
            } else {
                "URGENT NEED\nMOVE OUT"
            }
            .to_owned();
        }
    }
}

#[derive(Resource, Default, Clone, Debug, PartialEq)]
pub(super) struct ConveyorClock {
    pub(super) factory: crate::volunteer_scene::FactoryClock,
    key: Option<(u64, u32, world::GridPosition)>,
    phase: f32,
}
pub(super) fn belt_push(phase: f32, position: Vec2) -> Vec2 {
    if !(2.0..4.5).contains(&phase) {
        return Vec2::ZERO;
    }
    if position.x.abs() < 400.0 && (position.y - 100.0).abs() < 32.0 {
        Vec2::X * 105.0
    } else if position.x.abs() < 400.0 && (position.y + 100.0).abs() < 32.0 {
        -Vec2::X * 105.0
    } else {
        Vec2::ZERO
    }
}
pub(super) fn tick_conveyors(
    time: Res<Time<Fixed>>,
    run: Res<RunWorld>,
    mut clock: ResMut<ConveyorClock>,
    mut players: Query<(&Player, &mut Transform), Without<TestEnemy>>,
    mut enemies: Query<(&TestEnemy, &mut Transform), Without<Player>>,
    obstacles: Query<&RoomObstacle>,
) {
    let key = (run.root_seed, run.floor_number, run.map.current_position());
    if clock.key != Some(key) {
        clock.key = Some(key);
        clock.phase = 0.0;
    }
    if !run.map.current().volunteer.is_some_and(Room::belts) || run.map.current().cleared {
        return;
    }
    clock.phase = (clock.phase + time.delta_secs()).rem_euclid(6.0);
    let solids = obstacles.iter().copied().collect::<Vec<_>>();
    for (player, mut transform) in &mut players {
        if player.dash_remaining > 0.0 {
            continue;
        }
        let position = transform.translation.truncate();
        transform.translation = move_around_obstacles(
            position,
            belt_push(clock.phase, position) * time.delta_secs(),
            PLAYER_SIZE,
            &solids,
        )
        .extend(transform.translation.z);
    }
    for (enemy, mut transform) in &mut enemies {
        let position = transform.translation.truncate();
        transform.translation = move_around_obstacles(
            position,
            belt_push(clock.phase, position) * time.delta_secs(),
            enemy.size,
            &solids,
        )
        .extend(transform.translation.z);
    }
}

#[derive(Component)]
pub(super) struct ChapterArt(ChapterKey);
type ChapterKey = (
    u64,
    u32,
    GridPosition,
    Room,
    RunPhase,
    bool,
    u8,
    (bool, bool),
);
pub(super) fn position_preview_hud(
    lab: Res<CombatLab>,
    mut bars: Query<&mut Node, With<BossHealthReadout>>,
) {
    for mut node in &mut bars {
        let volunteer =
            lab.is_active() && matches!(lab.current, Some(CombatLabEncounter::Volunteer(_)));
        node.top = px(16.0);
        node.left = percent(if volunteer { 64.0 } else { 31.0 });
        node.width = percent(if volunteer { 34.0 } else { 38.0 });
    }
}
#[derive(SystemParam)]
pub(super) struct ChapterPreview<'w> {
    lab: Res<'w, CombatLab>,
    showcase: Option<Res<'w, crate::volunteer_scene::Showcase>>,
}
pub(super) fn render_chapter(
    mut commands: Commands,
    run: Res<RunWorld>,
    clock: Res<ConveyorClock>,
    screen: Res<GameScreen>,
    old: Query<(Entity, &ChapterArt)>,
    obstacles: Query<&RoomObstacle>,
    preview: ChapterPreview,
) {
    let lab = &preview.lab;
    let held = preview
        .showcase
        .as_ref()
        .is_some_and(|showcase| showcase.active(lab));
    let visible = matches!(*screen, GameScreen::Gameplay | GameScreen::Paused);
    let Some(role) = run.map.current().volunteer.filter(|_| visible) else {
        for (entity, _) in &old {
            commands.entity(entity).despawn();
        }
        return;
    };
    let belt_state = if !role.belts() || run.map.current().cleared {
        0
    } else if (2.0..4.5).contains(&clock.phase) {
        2
    } else if (1.0..2.0).contains(&clock.phase) {
        1
    } else {
        0
    };
    let key = (
        run.root_seed,
        run.floor_number,
        run.map.current_position(),
        role,
        run.phase,
        run.map.current().cleared,
        belt_state,
        (lab.is_active(), held),
    );
    if old.iter().any(|(_, art)| art.0 == key) {
        return;
    }
    for (entity, _) in &old {
        commands.entity(entity).despawn();
    }
    let root=commands.spawn((ChapterArt(key),Transform::default(),Visibility::Visible)).with_children(|parent| {
        parent.spawn((Sprite::from_color(Color::srgb(0.18,0.23,0.27),ROOM_HALF_SIZE*2.0),Transform::from_xyz(0.0,0.0,-0.75)));
        if role.belts() {
            for y in [-100.0,100.0] {
                let active=(2.0..4.5).contains(&clock.phase) && !run.map.current().cleared;
                let color=if active {Color::srgb(0.30,0.51,0.46)}else if (1.0..2.0).contains(&clock.phase) {Color::srgb(0.66,0.51,0.19)}else{Color::srgb(0.24,0.29,0.31)};
                parent.spawn((Sprite::from_color(color,Vec2::new(800.0,64.0)),Transform::from_xyz(0.0,y,-0.4)));
                for x in (-384..400).step_by(32) {
                    parent.spawn((Sprite::from_color(Color::srgb(0.12,0.17,0.20),Vec2::new(4.0,52.0)),Transform::from_xyz(x as f32,y,-0.39)));
                }
                parent.spawn((Text2d::new(if y>0.0 {"> > > > > > > > > > > > > > > > > > > >"}else{"< < < < < < < < < < < < < < < < < < < <"}),TextFont {font_size:FontSize::Px(16.0),..default()},Transform::from_xyz(0.0,y,-0.38)));
            }
        }
        parent.spawn((Text2d::new(role.label()),TextFont {font_size:FontSize::Px(14.0),..default()},TextColor(Color::srgb(0.89,0.85,0.67)),Transform::from_xyz(0.0,-270.0,0.1)));
        parent.spawn((Text2d::new(if role==Room::Respite {"BREAKS DO NOT REQUIRE A BUSINESS CASE."}else{"SHIFT COMPLETE: PENDING ONE MORE THING."}),TextFont {font_size:FontSize::Px(12.0),..default()},TextColor(Color::srgb(0.69,0.73,0.70)),Transform::from_xyz(0.0,-210.0,0.1)));
        if lab.is_active() {
            parent.spawn((Text2d::new(if held {"N step 0.2 seconds / P pause / R reset / Escape restore original run"}else{"R restart / P pause / F12 next fixture / Escape restore original run"}),TextFont {font_size:FontSize::Px(11.0),..default()},Transform::from_xyz(0.0,-300.0,0.1)));
        }
        for obstacle in &obstacles {
            parent.spawn((Sprite::from_color(Color::srgb(0.39,0.36,0.26),obstacle.size),Transform::from_translation(obstacle.center.extend(0.40))));
            parent.spawn((Sprite::from_color(Color::srgb(0.64,0.58,0.40),Vec2::new(8.0,obstacle.size.y)),Transform::from_translation(obstacle.center.extend(0.41))));
        }
        if lab.is_active() && matches!(run.phase,RunPhase::BossReflection|RunPhase::ExtractionDecision) {
            let script=boss_narrative::reflection_script(EncounterEnemyKind::VolunteerBoss);
            let text=if run.phase==RunPhase::BossReflection {format!("{}\n{}\n[1] {}\n[2] {}",script.speaker,script.doctrine,script.avoidance_choice,script.vulnerability_choice)}else{"EXTRACTION / DESCENT HANDOFF\nPreview complete. Escape restores the original run.".to_owned()};
            parent.spawn((Sprite::from_color(Color::srgb(0.07,0.10,0.12),Vec2::new(1050.0,150.0)),Transform::from_xyz(0.0,-170.0,8.0)));
            parent.spawn((Text2d::new(text),TextFont {font_size:FontSize::Px(14.0),..default()},Transform::from_xyz(0.0,-170.0,8.1)));
        }
    }).id();
    crate::volunteer_scene::spawn_facility(&mut commands, root, role);
}

pub(super) fn spawn_enemy_art(commands: &mut Commands, owner: Entity, kind: EncounterEnemyKind) {
    let (canvas, clusters) = enemy_clusters(kind);
    commands.entity(owner).with_children(|parent| {
        for (layer, &(x, y, width, height, color)) in clusters.iter().enumerate() {
            let size = Vec2::new(f32::from(width), f32::from(height));
            let center = Vec2::new(f32::from(x), f32::from(y)) + size * 0.5;
            let position = (center - canvas * 0.5) * Vec2::new(2.0, -2.0);
            parent.spawn((
                Sprite::from_color(ART_PALETTE[color], size * 2.0),
                Transform::from_translation(position.extend(0.02 + layer as f32 * 0.001)),
            ));
        }
    });
    if kind == EncounterEnemyKind::VolunteerBoss {
        crate::volunteer_scene::spawn_desk(commands, owner);
    }
}

type Cluster = (u8, u8, u8, u8, usize);
const ART_PALETTE: [Color; 8] = [
    Color::srgb(0.10, 0.14, 0.18),
    Color::srgb(0.28, 0.43, 0.51),
    Color::srgb(0.61, 0.44, 0.23),
    Color::srgb(0.84, 0.70, 0.42),
    Color::srgb(0.88, 0.87, 0.72),
    Color::srgb(0.55, 0.33, 0.37),
    Color::srgb(0.79, 0.58, 0.54),
    Color::srgb(0.41, 0.53, 0.47),
];
fn enemy_clusters(kind: EncounterEnemyKind) -> (Vec2, &'static [Cluster]) {
    match kind {
        EncounterEnemyKind::SupplyCart => (
            Vec2::new(24.0, 24.0),
            &[
                (8, 1, 7, 6, 0),
                (9, 2, 5, 4, 6),
                (7, 7, 10, 7, 1),
                (2, 10, 20, 11, 0),
                (3, 11, 18, 8, 7),
                (3, 20, 5, 3, 0),
                (16, 20, 5, 3, 0),
                (4, 12, 8, 6, 2),
                (7, 12, 2, 6, 3),
                (13, 9, 7, 9, 2),
                (15, 9, 2, 9, 4),
                (2, 9, 3, 3, 6),
                (20, 9, 3, 3, 6),
                (1, 18, 22, 2, 4),
            ],
        ),
        EncounterEnemyKind::VolunteerCoordinator => (
            Vec2::new(24.0, 24.0),
            &[
                (7, 1, 7, 6, 0),
                (8, 2, 5, 4, 6),
                (6, 7, 11, 13, 1),
                (7, 20, 3, 3, 0),
                (13, 20, 3, 3, 0),
                (11, 8, 11, 13, 0),
                (12, 9, 9, 11, 4),
                (15, 8, 3, 2, 2),
                (13, 12, 6, 1, 1),
                (13, 15, 5, 1, 1),
                (13, 18, 4, 1, 1),
                (2, 10, 4, 8, 5),
                (2, 17, 7, 3, 2),
                (5, 10, 3, 3, 6),
                (20, 13, 3, 4, 6),
            ],
        ),
        _ => (
            Vec2::new(40.0, 32.0),
            &[
                (14, 1, 12, 9, 0),
                (16, 2, 8, 6, 7),
                (13, 10, 14, 8, 1),
                (2, 13, 36, 15, 0),
                (3, 14, 34, 12, 2),
                (4, 26, 6, 5, 0),
                (30, 26, 6, 5, 0),
                (5, 9, 8, 15, 4),
                (6, 12, 6, 1, 1),
                (6, 15, 5, 1, 1),
                (6, 18, 6, 1, 1),
                (6, 21, 4, 1, 1),
                (27, 6, 8, 18, 4),
                (28, 9, 6, 1, 1),
                (28, 12, 5, 1, 1),
                (28, 15, 6, 1, 1),
                (28, 18, 4, 1, 1),
                (15, 17, 10, 6, 7),
                (17, 18, 6, 2, 0),
                (16, 24, 8, 2, 3),
                (0, 12, 3, 10, 5),
                (37, 12, 3, 10, 5),
                (1, 12, 5, 3, 6),
                (34, 12, 5, 3, 6),
            ],
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::Direction;

    fn hazard_app() -> (App, Entity, Entity) {
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(100));
        let mut run = RunSession::new(17, None);
        *run.map.current_mut() = room_state(Room::Coordinator, 0, 0);
        run.protective_charge = true;
        app.insert_resource(time)
            .insert_resource(RunWorld(run))
            .init_resource::<CameraShake>()
            .init_resource::<CombatFeedbackQueue>()
            .init_resource::<CheckpointRequest>()
            .insert_resource(PlayerItems {
                equipment: Equipment::default(),
                inspect_open: false,
            })
            .add_systems(Update, tick_assignments);
        let player = app
            .world_mut()
            .spawn((
                Player {
                    base_max_health: 5,
                    health: 5,
                    max_health: 5,
                    dash_direction: Vec2::ZERO,
                    dash_remaining: 0.0,
                    dash_cooldown_remaining: 0.0,
                    attack_cooldown_remaining: 0.0,
                    invulnerability_remaining: 0.0,
                    knockback: Vec2::ZERO,
                    sleep_remaining: 0.0,
                    aim_sway_phase: 0.0,
                    aim_sway_intensity: 0.0,
                },
                Transform::default(),
            ))
            .id();
        let mut brain = EnemyBrain::volunteer(EnemyArchetype::VolunteerCoordinator);
        let intent = brain.tick(1.2, observation());
        let owner = app
            .world_mut()
            .spawn(TestEnemy {
                support: default(),
                shield_source: None,
                broken_shield_source: None,
                encounter_slot: 0,
                health: 6,
                max_health: 6,
                size: ENEMY_SIZE,
                brain,
                intent,
                hit_flash_remaining: 0.0,
                knockback: Vec2::ZERO,
                infected: false,
                stagger_remaining: 0.0,
            })
            .id();
        app.world_mut().spawn((
            Assignment {
                owner,
                remaining: 1.8,
                center: Vec2::ZERO,
            },
            Sprite::from_color(Color::WHITE, ZONE_SIZE),
        ));
        (app, player, owner)
    }
    #[test]
    fn assignment_warning_dodge_protection_and_damage_share_normal_hit_rules() {
        let (mut app, player, _) = hazard_app();
        for _ in 0..10 {
            app.update();
        }
        assert_eq!(app.world().get::<Player>(player).unwrap().health, 5);
        assert!(app.world().resource::<RunWorld>().protective_charge);
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .dash_remaining = 1.0;
        for _ in 0..3 {
            app.update();
        }
        assert!(app.world().resource::<RunWorld>().protective_charge);
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .dash_remaining = 0.0;
        app.update();
        assert!(!app.world().resource::<RunWorld>().protective_charge);
        assert_eq!(app.world().get::<Player>(player).unwrap().health, 5);
        assert_eq!(app.world().resource::<RunWorld>().stats.damage_taken, 0);
        app.update();
        assert_eq!(app.world().get::<Player>(player).unwrap().health, 5);
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .invulnerability_remaining = 0.0;
        app.update();
        assert_eq!(app.world().get::<Player>(player).unwrap().health, 4);
        assert_eq!(app.world().resource::<RunWorld>().stats.damage_taken, 1);
        for _ in 0..5 {
            app.update();
        }
        let mut query = app.world_mut().query::<&Assignment>();
        assert_eq!(query.iter(app.world()).count(), 0);
    }
    #[test]
    fn interrupted_or_defeated_owners_cancel_their_pending_assignments() {
        for defeat in [false, true] {
            let (mut app, player, owner) = hazard_app();
            if defeat {
                app.world_mut().despawn(owner);
            } else {
                app.world_mut()
                    .get_mut::<TestEnemy>(owner)
                    .unwrap()
                    .brain
                    .interrupt_into_recovery(1.3);
            }
            app.update();
            let mut query = app.world_mut().query::<&Assignment>();
            assert_eq!(query.iter(app.world()).count(), 0);
            assert_eq!(app.world().get::<Player>(player).unwrap().health, 5);
            assert!(app.world().resource::<RunWorld>().protective_charge);
        }
    }
    fn observation() -> EnemyObservation {
        EnemyObservation {
            distance_to_player: 300.0,
            direction_to_player: Vec2::new(0.8, 0.6),
            navigation_direction: Vec2::X,
            retreat_direction: -Vec2::X,
            has_line_of_sight: true,
            repelled: false,
            health_fraction: 1.0,
            attacks_allowed: true,
            cadence_multiplier: 1.2,
        }
    }
    #[test]
    fn conveyors_transport_both_sides_but_preserve_dash_and_pause_escape() {
        let (mut app, player, enemy) = hazard_app();
        *app.world_mut().resource_mut::<RunWorld>().map.current_mut() =
            room_state(Room::Belts, 0, 0);
        let run = app.world().resource::<RunWorld>();
        let key = (run.root_seed, run.floor_number, run.map.current_position());
        app.insert_resource(ConveyorClock {
            key: Some(key),
            phase: 2.0,
            ..default()
        })
        .insert_resource(GameScreen::Gameplay);
        let mut fixed = Time::<Fixed>::default();
        fixed.advance_by(std::time::Duration::from_millis(100));
        app.insert_resource(fixed);
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation = Vec3::new(0.0, 100.0, 1.0);
        app.world_mut()
            .entity_mut(enemy)
            .insert(Transform::from_xyz(100.0, 100.0, 0.5));
        app.add_systems(
            Update,
            tick_conveyors
                .run_if(gameplay_simulation_active)
                .after(tick_assignments),
        );
        app.update();
        assert_eq!(
            app.world().get::<Transform>(player).unwrap().translation.x,
            10.5
        );
        assert_eq!(
            app.world().get::<Transform>(enemy).unwrap().translation.x,
            110.5
        );
        app.world_mut()
            .get_mut::<Player>(player)
            .unwrap()
            .dash_remaining = 1.0;
        app.update();
        assert_eq!(
            app.world().get::<Transform>(player).unwrap().translation.x,
            10.5
        );
        assert_eq!(
            app.world().get::<Transform>(enemy).unwrap().translation.x,
            121.0
        );
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        let clock = app.world().resource::<ConveyorClock>().clone();
        app.update();
        assert_eq!(*app.world().resource::<ConveyorClock>(), clock);
        assert_eq!(
            app.world().get::<Transform>(enemy).unwrap().translation.x,
            121.0
        );
    }
    #[test]
    fn chapter_rig_is_read_only_bounded_cached_and_removed_on_exit() {
        let mut app = App::new();
        app.init_resource::<RunWorld>()
            .init_resource::<ConveyorClock>()
            .init_resource::<CombatLab>()
            .insert_resource(GameScreen::Gameplay)
            .add_systems(Update, render_chapter);
        for role in Room::ROUTE {
            *app.world_mut().resource_mut::<RunWorld>().map.current_mut() = room_state(role, 0, 0);
            let run = app.world().resource::<RunWorld>().0.clone();
            app.update();
            let mut entities = app.world_mut().query_filtered::<Entity, With<Transform>>();
            let before = entities.iter(app.world()).collect::<Vec<_>>();
            for _ in 0..30 {
                app.update();
            }
            assert_eq!(before, entities.iter(app.world()).collect::<Vec<_>>());
            assert!(before.len() < 150);
            assert_eq!(app.world().resource::<RunWorld>().0, run);
        }
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Title;
        app.update();
        let mut entities = app.world_mut().query_filtered::<Entity, With<Transform>>();
        assert_eq!(entities.iter(app.world()).count(), 0);
    }
    #[test]
    fn volunteer_pixel_clusters_fit_their_canvases_and_preview_roles_are_explicit() {
        for kind in [
            EncounterEnemyKind::SupplyCart,
            EncounterEnemyKind::VolunteerCoordinator,
            EncounterEnemyKind::VolunteerBoss,
        ] {
            let (canvas, clusters) = enemy_clusters(kind);
            assert!(clusters.len() < 32);
            for &(x, y, w, h, color) in clusters {
                assert!(w > 0 && h > 0);
                assert!(f32::from(x + w) <= canvas.x && f32::from(y + h) <= canvas.y);
                assert!(color < ART_PALETTE.len());
            }
        }
        assert_eq!(preview_role("--volunteer-preview"), Some(Room::Arrival));
        for beat in ["phase2", "charge", "volley", "reflection", "handoff"] {
            assert_eq!(
                preview_role(&format!("--volunteer-preview={beat}")),
                Some(Room::Boss)
            );
        }
        assert_eq!(preview_role("--volunteer-preview=unknown"), None);
    }
    #[test]
    fn cart_locks_a_cardinal_delivery_and_cannot_damage_during_warning_or_recovery() {
        let mut brain = Brain::new(EnemyArchetype::SupplyCart);
        let warning = brain.tick(1.2, observation());
        assert_eq!(warning.cue, EnemyCue::Telegraph);
        assert!(!warning.can_damage);
        let mut moved = observation();
        moved.direction_to_player = -Vec2::Y;
        let attack = brain.tick(1.2, moved);
        assert!(attack.can_damage);
        assert_eq!(attack.movement_direction, Vec2::X);
        brain.interrupt(0.9);
        let recovery = brain.tick(0.1, moved);
        assert!(!recovery.can_damage);
        assert_eq!(recovery.speed, 0.0);
    }
    #[test]
    fn cart_closes_distance_before_committing_and_teaches_its_run_early() {
        let mut brain = Brain::new(EnemyArchetype::SupplyCart);
        let mut input = observation();
        input.distance_to_player = 700.0;
        let approach = brain.tick(2.0, input);
        assert_eq!(approach.cue, EnemyCue::Chase);
        assert_eq!(approach.speed, 190.0);
        assert!(approach.attack_preview.is_none());
        input.distance_to_player = 400.0;
        assert_eq!(brain.tick(0.01, input).cue, EnemyCue::Telegraph);
        assert!(brain.tick(WARNING_SECONDS, input).can_damage);
        let mut fresh = Brain::new(EnemyArchetype::SupplyCart);
        assert_eq!(fresh.tick(0.55, input).cue, EnemyCue::Telegraph);
    }
    #[test]
    fn assignments_respect_attack_permission_and_boss_uses_all_three_attacks_in_both_phases() {
        let mut denied = observation();
        denied.attacks_allowed = false;
        let mut coordinator = Brain::new(EnemyArchetype::VolunteerCoordinator);
        assert_eq!(coordinator.tick(10.0, denied).cue, EnemyCue::Chase);
        assert_eq!(
            coordinator.tick(0.0, observation()).cue,
            EnemyCue::Telegraph
        );
        assert!(coordinator.assignment());
        for health in [1.0, 0.4] {
            let mut brain = Brain::new(EnemyArchetype::VolunteerBoss);
            let mut seen = [false; 3];
            let mut shots = 0;
            let mut input = observation();
            input.health_fraction = health;
            for _ in 0..3000 {
                let intent = brain.tick(0.02, input);
                assert!(brain.remaining.is_finite());
                assert!(intent.speed <= 640.0);
                if intent.cue == EnemyCue::Attack {
                    seen[usize::from(brain.attack)] = true;
                }
                if intent.projectile_direction.is_some() {
                    shots += 1;
                    assert_eq!(brain.attack, 2);
                }
            }
            assert!(seen.into_iter().all(|seen| seen));
            assert!((1..=6).contains(&shots));
        }
    }
    #[test]
    fn conveyor_warning_recovery_edges_and_escape_corridors_are_safe() {
        assert_eq!(belt_push(1.5, Vec2::new(0.0, 100.0)), Vec2::ZERO);
        assert_eq!(belt_push(2.0, Vec2::new(0.0, 100.0)), Vec2::X * 105.0);
        assert_eq!(belt_push(2.0, Vec2::new(0.0, -100.0)), -Vec2::X * 105.0);
        assert_eq!(belt_push(4.5, Vec2::new(0.0, 100.0)), Vec2::ZERO);
        for y in [-280.0, 0.0, 280.0] {
            assert_eq!(belt_push(3.0, Vec2::new(0.0, y)), Vec2::ZERO);
        }
        assert_eq!(belt_push(3.0, Vec2::new(410.0, 100.0)), Vec2::ZERO);
    }
    #[test]
    fn phase_two_keeps_the_target_threatened_and_a_player_sized_gap_between_zones() {
        for x in [-1000.0, -400.0, 0.0, 400.0, 1000.0] {
            let centers = assignment_centers(Vec2::new(x, 0.0), true);
            assert_eq!(centers.len(), 2);
            assert_eq!(
                centers[0],
                bounded_entity_position(Vec2::new(x, 0.0), ZONE_SIZE)
            );
            assert!(centers[0].distance(centers[1]) - ZONE_SIZE.x > PLAYER_SIZE.x);
            for center in centers {
                assert_eq!(center, bounded_entity_position(center, ZONE_SIZE));
            }
        }
    }
    #[test]
    fn complete_chapter_is_deterministic_saved_and_has_a_single_reflection_handoff() {
        for seed in 0..32 {
            let mut run = RunSession::new(seed, None);
            run.phase = RunPhase::ExtractionDecision;
            assert!(run.descend(None));
            let mut same = RunSession::new(seed, None);
            same.phase = RunPhase::ExtractionDecision;
            same.descend(None);
            assert_eq!(run.map, same.map);
            assert_eq!(run.map.iter().count(), 10);
            assert!(run.is_valid_checkpoint());
            let direction = if run
                .map
                .doors(GridPosition::default())
                .contains(&Direction::East)
            {
                Direction::East
            } else {
                Direction::West
            };
            for role in Room::ROUTE {
                assert_eq!(run.map.current().volunteer, Some(role));
                let slots = run.map.current().encounter.len();
                for slot in 0..slots {
                    run.defeat_current_enemy(slot);
                    let saved = serde_json::to_vec(&run).unwrap();
                    run = serde_json::from_slice(&saved).unwrap();
                    assert!(run.is_valid_checkpoint());
                    assert!(run.map.current().encounter[slot].defeated);
                }
                if role != Room::Boss {
                    assert!(run.map.move_current(direction));
                }
            }
            assert_eq!(run.phase, RunPhase::BossReflection);
            assert!(run.resolve_boss_reflection(BossReflectionChoice::AdmitNeed));
            let expected = run.clone();
            assert!(!run.resolve_boss_reflection(BossReflectionChoice::AdmitNeed));
            assert_eq!(run, expected);
            assert_eq!(run.phase, RunPhase::ExtractionDecision);
            assert!(run.descend(None));
            assert_eq!(run.floor_number, 3);
            assert!(run.map.iter().any(|(_, room)| {
                room.encounter
                    .iter()
                    .any(|enemy| enemy.kind == EncounterEnemyKind::GoonKing)
            }));
        }
    }
    #[test]
    fn all_room_spawn_footprints_and_door_entries_remain_clear() {
        for role in Room::ROUTE {
            let room = room_state(role, 0, 2);
            let solids = room_obstacle_layout(room.template);
            for (slot, enemy) in room.encounter.iter().enumerate() {
                let size = match enemy.kind {
                    EncounterEnemyKind::SupplyCart => Vec2::new(48.0, 40.0),
                    EncounterEnemyKind::VolunteerBoss => Vec2::new(80.0, 64.0),
                    _ => Vec2::new(40.0, 48.0),
                };
                let position = encounter_spawn_position(room.template, slot);
                for (center, obstacle_size) in &solids {
                    assert!(
                        !overlaps(position, size, *center, *obstacle_size),
                        "{role:?}"
                    );
                }
            }
        }
    }
}
