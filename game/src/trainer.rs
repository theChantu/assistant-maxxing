use super::*;

const WARNING: u16 = 60;
const COOLDOWN: u16 = 240;
const ENEMY_IMPULSE: f32 = 1600.0;
pub(super) const PLAYER_IMPULSE: f32 = 2000.0;
const HALF_WIDTH: f32 = 48.0;

/// Two mirrored, authored placements on the existing CenterBlock footprint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum TrainerPlacement {
    East,
    West,
}

impl TrainerPlacement {
    pub(super) fn direction(self) -> Vec2 {
        Vec2::X * self.sign()
    }
    fn sign(self) -> f32 {
        if self == Self::East { 1.0 } else { -1.0 }
    }
    pub(super) fn panel(self) -> Vec2 {
        Vec2::new(self.sign() * 108.0, 100.0)
    }
    pub(super) fn origin(self) -> Vec2 {
        self.direction() * 80.0
    }

    /// Conservatively clip the whole warning lane at the first intersecting solid face.
    pub(super) fn reach(self, obstacles: &[RoomObstacle]) -> f32 {
        // Stop the activation lane before the door approach. Knockback may carry
        // a target beyond the lane into the perimeter wall.
        let mut end = ROOM_HALF_SIZE.x - 140.0;
        for obstacle in obstacles {
            if obstacle.center.y.abs() > obstacle.size.y * 0.5 + HALF_WIDTH {
                continue;
            }
            let near = obstacle.center.x * self.sign() - obstacle.size.x * 0.5;
            let far = obstacle.center.x * self.sign() + obstacle.size.x * 0.5;
            if far > 80.0 {
                end = end.min(near.max(80.0));
            }
        }
        (end - 80.0).max(0.0)
    }
    pub(super) fn contains(self, position: Vec2, reach: f32) -> bool {
        let along = (position - self.origin()).dot(self.direction());
        (0.0..=reach).contains(&along) && position.y.abs() <= HALF_WIDTH
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Ready,
    Warning(u16),
    Recovery(u16),
    Parked,
}

impl Phase {
    fn activate(&mut self) {
        if *self == Self::Ready {
            *self = Self::Warning(WARNING);
        }
    }
    /// Exactly one fixed tick; only the warning-to-recovery edge emits a pulse.
    fn tick(&mut self) -> bool {
        match *self {
            Self::Warning(1) => {
                *self = Self::Recovery(COOLDOWN);
                true
            }
            Self::Warning(left) => {
                *self = Self::Warning(left.saturating_sub(1));
                false
            }
            Self::Recovery(1) => {
                *self = Self::Ready;
                false
            }
            Self::Recovery(left) => {
                *self = Self::Recovery(left.saturating_sub(1));
                false
            }
            _ => false,
        }
    }
}

type RoomKey = (u64, u32, GridPosition, TrainerPlacement);
#[derive(Clone, Debug, Default, PartialEq, Resource)]
pub(super) struct Trainer {
    key: Option<RoomKey>,
    pub(super) phase: Phase,
    requested: bool,
}

impl Trainer {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
    fn sync(&mut self, run: &RunSession) {
        let key = run.map.current().trainer.map(|placement| {
            (
                run.root_seed,
                run.floor_number,
                run.map.current_position(),
                placement,
            )
        });
        if self.key != key {
            self.reset();
            self.key = key;
        }
        if run.map.current().cleared || run.phase != RunPhase::Playing {
            self.phase = Phase::Parked;
            self.requested = false;
        }
    }
}

pub(super) fn request_activation(
    keys: Res<ButtonInput<KeyCode>>,
    run: Res<RunWorld>,
    mut trainer: ResMut<Trainer>,
) {
    trainer.sync(&run);
    // A request is consumed once, even when a render frame runs multiple fixed steps.
    if keys.just_pressed(KeyCode::KeyF) && trainer.phase == Phase::Ready {
        trainer.requested = true;
    }
}

pub(super) fn eligible(kind: EnemyArchetype) -> bool {
    support::eligible(kind) || kind == EnemyArchetype::AffirmationDispenser
}

pub(super) fn shove_enemy(enemy: &mut TestEnemy, direction: Vec2) {
    enemy.knockback = direction * ENEMY_IMPULSE;
    enemy.brain.interrupt_into_recovery(0.5);
    enemy.intent = EnemyIntent::IDLE;
    if enemy.brain.archetype() == EnemyArchetype::AffirmationDispenser {
        enemy.support = support::SupportState::Cooldown(3.0);
    }
}

pub(super) fn tick_trainer(
    run: Res<RunWorld>,
    mut trainer: ResMut<Trainer>,
    obstacles: Query<&RoomObstacle>,
    mut players: Query<(&mut Player, &Transform)>,
    mut enemies: Query<(&mut TestEnemy, &Transform)>,
    mut audio: ResMut<AudioCueQueue>,
) {
    trainer.sync(&run);
    let requested = std::mem::take(&mut trainer.requested);
    let Some(placement) = run.map.current().trainer else {
        return;
    };
    let pulse = trainer.phase.tick();
    if requested
        && trainer.phase == Phase::Ready
        && players.iter().any(|(_, transform)| {
            transform.translation.truncate().distance(placement.panel()) <= 80.0
        })
    {
        trainer.phase.activate();
        audio.emit(AudioCue::MenuConfirm, 0x7a11);
    }
    if !pulse {
        return;
    }
    audio.emit(AudioCue::WallImpact, 0x7a12);
    let reach = placement.reach(&obstacles.iter().copied().collect::<Vec<_>>());
    for (mut player, transform) in &mut players {
        if player.dash_remaining <= 0.0
            && placement.contains(transform.translation.truncate(), reach)
        {
            player.knockback = placement.direction() * PLAYER_IMPULSE;
        }
    }
    for (mut enemy, transform) in &mut enemies {
        if enemy.health > 0
            && eligible(enemy.brain.archetype())
            && placement.contains(transform.translation.truncate(), reach)
        {
            shove_enemy(&mut enemy, placement.direction());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enemy(brain: EnemyBrain, slot: usize) -> TestEnemy {
        TestEnemy {
            brain,
            encounter_slot: slot,
            health: 6,
            max_health: 6,
            size: ENEMY_SIZE,
            intent: EnemyIntent::IDLE,
            hit_flash_remaining: 0.0,
            knockback: Vec2::ZERO,
            infected: false,
            stagger_remaining: 0.0,
            support: support::SupportState::default(),
            shield_source: None,
            broken_shield_source: None,
        }
    }

    fn fixture() -> (App, Entity) {
        let mut run = RunSession::new(17, None);
        *run.map.current_mut() = CombatLabEncounter::TrainerLunger.room();
        let mut app = App::new();
        let mut time = Time::<Fixed>::from_hz(60.0);
        time.advance_by(std::time::Duration::from_secs_f64(1.0 / 60.0));
        app.insert_resource(RunWorld(run))
            .insert_resource(time)
            .insert_resource(GameScreen::Gameplay)
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .init_resource::<Trainer>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<CombatLab>()
            .init_resource::<PlayerItems>()
            .init_resource::<CombatFeedbackQueue>()
            .init_resource::<BossBarkQueue>()
            .init_resource::<gratitude::GratitudeClock>()
            .init_resource::<HitStop>()
            .add_systems(
                FixedUpdate,
                tick_trainer
                    .run_if(gameplay_simulation_active)
                    .run_if(combat_not_stopped),
            );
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
                Transform::from_translation(TrainerPlacement::East.panel().extend(1.0)),
            ))
            .id();
        for (center, size) in room_obstacle_layout(RoomTemplate::CenterBlock) {
            app.world_mut().spawn(RoomObstacle { center, size });
        }
        app.world_mut().run_schedule(FixedUpdate);
        (app, player)
    }

    fn fire(app: &mut App) {
        app.world_mut().resource_mut::<Trainer>().phase = Phase::Warning(1);
        app.world_mut().run_schedule(FixedUpdate);
    }

    #[test]
    fn pulse_is_non_damaging_single_hit_and_dash_avoids_it() {
        let (mut app, player) = fixture();
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation
            .x = 200.0;
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation
            .y = 0.0;
        let target = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::lunger(), 0),
                Transform::from_xyz(350.0, 0.0, 0.0),
            ))
            .id();
        let excluded = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::accountability_partner(), 2),
                Transform::from_xyz(200.0, 0.0, 0.0),
            ))
            .id();
        fire(&mut app);
        assert_eq!(app.world().get::<Player>(player).unwrap().health, 5);
        assert_eq!(
            app.world().get::<Player>(player).unwrap().knockback,
            Vec2::X * PLAYER_IMPULSE
        );
        assert_eq!(app.world().get::<TestEnemy>(target).unwrap().health, 6);
        assert_eq!(
            app.world().get::<TestEnemy>(excluded).unwrap().knockback,
            Vec2::ZERO
        );
        app.world_mut()
            .get_mut::<TestEnemy>(target)
            .unwrap()
            .knockback = Vec2::ZERO;
        for _ in 0..300 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().knockback,
            Vec2::ZERO
        );
        {
            let mut player = app.world_mut().get_mut::<Player>(player).unwrap();
            player.knockback = Vec2::ZERO;
            player.dash_remaining = 0.1;
        }
        fire(&mut app);
        assert_eq!(
            app.world().get::<Player>(player).unwrap().knockback,
            Vec2::ZERO
        );
    }

    #[test]
    fn shield_survives_pulse_then_existing_wall_slam_strips_it() {
        let (mut app, _) = fixture();
        app.add_systems(Update, update_enemy);
        app.world_mut().resource_mut::<CombatLab>().current =
            Some(CombatLabEncounter::TrainerTarget);
        let source = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::affirmation_dispenser(), 1),
                Transform::from_xyz(480.0, 140.0, 0.0),
            ))
            .id();
        let mut client = enemy(EnemyBrain::lunger(), 0);
        client.shield_source = Some(source);
        let target = app
            .world_mut()
            .spawn((client, Transform::from_xyz(400.0, 0.0, 0.0)))
            .id();
        fire(&mut app);
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            Some(source)
        );
        for _ in 0..30 {
            app.update();
        }
        let client = app.world().get::<TestEnemy>(target).unwrap();
        assert_eq!(client.health, 6);
        assert_eq!(client.shield_source, None);
        assert!(client.stagger_remaining > 0.0);
        assert!(
            app.world().get::<Transform>(target).unwrap().translation.x
                <= ROOM_HALF_SIZE.x - ENEMY_SIZE.x * 0.5
        );
    }

    #[test]
    fn source_interrupt_cleans_link_and_cover_blocks_pulse() {
        let (mut app, _) = fixture();
        let source = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::affirmation_dispenser(), 1),
                Transform::from_xyz(180.0, 0.0, 0.0),
            ))
            .id();
        let target = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::lunger(), 0),
                Transform::from_xyz(350.0, 0.0, 0.0),
            ))
            .id();
        app.world_mut()
            .get_mut::<TestEnemy>(source)
            .unwrap()
            .support = support::SupportState::Shielding { target };
        app.world_mut()
            .get_mut::<TestEnemy>(target)
            .unwrap()
            .shield_source = Some(source);
        app.world_mut().spawn(RoomObstacle {
            center: Vec2::new(280.0, 0.0),
            size: Vec2::splat(40.0),
        });
        fire(&mut app);
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().knockback,
            Vec2::ZERO
        );
        assert_eq!(
            app.world().get::<TestEnemy>(source).unwrap().support,
            support::SupportState::Cooldown(3.0)
        );
        app.add_systems(Update, support::update_support);
        app.update();
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            None
        );
    }

    #[test]
    fn ordinary_shove_travels_about_two_hundred_units_without_damage() {
        let (mut app, _) = fixture();
        app.add_systems(Update, update_enemy);
        app.world_mut().resource_mut::<CombatLab>().current =
            Some(CombatLabEncounter::TrainerTarget);
        let target = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::lunger(), 0),
                Transform::from_xyz(180.0, 0.0, 0.0),
            ))
            .id();
        fire(&mut app);
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().brain.cue(),
            EnemyCue::Recover
        );
        for _ in 0..60 {
            app.update();
        }
        let travel = app.world().get::<Transform>(target).unwrap().translation.x - 180.0;
        assert!((180.0..=220.0).contains(&travel));
        assert_eq!(app.world().get::<TestEnemy>(target).unwrap().health, 6);
    }

    #[test]
    fn activation_requires_panel_and_pause_and_hit_stop_freeze_warning() {
        let (mut app, player) = fixture();
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation = Vec3::new(-400.0, 200.0, 1.0);
        app.world_mut().resource_mut::<Trainer>().requested = true;
        app.world_mut().run_schedule(FixedUpdate);
        assert_eq!(app.world().resource::<Trainer>().phase, Phase::Ready);
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation = TrainerPlacement::East.panel().extend(1.0);
        app.world_mut().resource_mut::<Trainer>().requested = true;
        app.world_mut().run_schedule(FixedUpdate);
        assert_eq!(app.world().resource::<Trainer>().phase, Phase::Warning(60));
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..100 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(app.world().resource::<Trainer>().phase, Phase::Warning(60));
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        app.world_mut().resource_mut::<HitStop>().remaining = 1.0;
        for _ in 0..100 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(app.world().resource::<Trainer>().phase, Phase::Warning(60));
        app.world_mut().resource_mut::<HitStop>().remaining = 0.0;
        app.world_mut().run_schedule(FixedUpdate);
        assert_eq!(app.world().resource::<Trainer>().phase, Phase::Warning(59));
    }

    #[test]
    fn presentation_is_bounded_and_cannot_advance_simulation() {
        let (mut app, _) = fixture();
        app.add_systems(Update, trainer_scene::render_trainer);
        for left in (1..=60).rev() {
            app.world_mut().resource_mut::<Trainer>().phase = Phase::Warning(left);
            let before = app.world().resource::<Trainer>().clone();
            app.update();
            assert_eq!(*app.world().resource::<Trainer>(), before);
            let mut entities = app.world_mut().query::<Entity>();
            assert!(entities.iter(app.world()).count() < 200);
            let mut roots = app
                .world_mut()
                .query_filtered::<Entity, With<trainer_scene::TrainerArt>>();
            assert_eq!(roots.iter(app.world()).count(), 1);
        }
        app.world_mut()
            .resource_mut::<RunWorld>()
            .map
            .current_mut()
            .trainer = None;
        app.update();
        let mut roots = app
            .world_mut()
            .query_filtered::<Entity, With<trainer_scene::TrainerArt>>();
        assert_eq!(roots.iter(app.world()).count(), 0);
    }
    #[test]
    fn full_warning_single_pulse_and_full_cooldown() {
        let mut phase = Phase::Ready;
        phase.activate();
        for _ in 0..59 {
            phase.activate();
            assert!(!phase.tick());
        }
        assert!(phase.tick());
        for _ in 0..239 {
            phase.activate();
            assert!(!phase.tick());
            assert_ne!(phase, Phase::Ready);
        }
        assert!(!phase.tick());
        assert_eq!(phase, Phase::Ready);
        for _ in 0..1000 {
            assert!(!phase.tick());
        }
        phase = Phase::Parked;
        phase.activate();
        assert!(!phase.tick());
        assert_eq!(phase, Phase::Parked);
    }
    #[test]
    fn mirrored_lanes_clip_at_cover_and_leave_panel_and_doors_clear() {
        for placement in [TrainerPlacement::East, TrainerPlacement::West] {
            let obstacles = room_obstacle_layout(RoomTemplate::CenterBlock)
                .into_iter()
                .map(|(center, size)| RoomObstacle { center, size })
                .collect::<Vec<_>>();
            let reach = placement.reach(&obstacles);
            assert!(reach >= 300.0);
            assert!(!placement.contains(placement.panel(), reach));
            assert!(placement.contains(placement.direction() * 400.0, reach));
            assert!(!placement.contains(Vec2::ZERO, reach));
            assert!(!placement.contains(placement.direction() * 200.0 + Vec2::Y * 49.0, reach));
            for direction in RoomDirection::ALL {
                assert!(!placement.contains(room_entry_position(direction), reach));
                assert!(placement.panel().distance(room_entry_position(direction)) > 100.0);
            }
            let blocker = RoomObstacle {
                center: placement.direction() * 300.0,
                size: Vec2::splat(40.0),
            };
            assert_eq!(placement.reach(&[blocker]), 200.0);
            assert!(
                !placement.contains(placement.direction() * 301.0, placement.reach(&[blocker]))
            );
        }
    }
    #[test]
    fn special_targets_excluded_and_room_clear_parks_machine() {
        assert!(!eligible(EnemyArchetype::DinkTank));
        assert!(!eligible(EnemyArchetype::AccountabilityPartner));
        assert!(eligible(EnemyArchetype::AffirmationDispenser));
        let mut run = RunSession::new(42, None);
        run.map.current_mut().trainer = Some(TrainerPlacement::East);
        run.map.current_mut().cleared = false;
        let mut trainer = Trainer::default();
        trainer.sync(&run);
        trainer.phase.activate();
        let saved = trainer.clone();
        trainer.reset();
        trainer.sync(&run);
        assert_eq!(trainer.phase, Phase::Ready);
        trainer = saved;
        assert_eq!(trainer.phase, Phase::Warning(60));
        run.map.current_mut().cleared = true;
        trainer.sync(&run);
        assert_eq!(trainer.phase, Phase::Parked);
    }
}
