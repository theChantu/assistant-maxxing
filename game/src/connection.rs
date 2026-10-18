//! Milestone-one Connection Center: a bounded, saved graybox interlude.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ConnectionStage {
    Reception,
    Diverted,
    Preparation,
    Readiness,
    Approach,
    Complete,
}

impl ConnectionStage {
    pub(crate) const ALL: [Self; 6] = [
        Self::Reception,
        Self::Diverted,
        Self::Preparation,
        Self::Readiness,
        Self::Approach,
        Self::Complete,
    ];
    pub(crate) fn next(self) -> Option<Self> {
        Self::ALL
            .iter()
            .position(|stage| *stage == self)
            .and_then(|index| Self::ALL.get(index + 1))
            .copied()
    }
    pub(super) fn entry(self) -> Vec2 {
        match self {
            Self::Reception => Vec2::new(-460.0, 100.0),
            Self::Diverted => Vec2::new(-280.0, -160.0),
            Self::Preparation => Vec2::new(-40.0, -160.0),
            Self::Readiness => Vec2::new(80.0, -160.0),
            Self::Approach => Vec2::new(260.0, -160.0),
            Self::Complete => EMPTY_CHAIR,
        }
    }
}

pub(super) const SIDE_DOOR: Vec2 = Vec2::new(140.0, -170.0);
pub(super) const EMPTY_CHAIR: Vec2 = Vec2::new(400.0, 90.0);

/// Stable layouts only. The first partition has a direct passage and a lower
/// bypass; the second has a permanently closed assessment gate and a side door.
pub(super) fn layout(stage: ConnectionStage) -> Vec<RoomObstacle> {
    let mut result = Vec::new();
    for x in [-160.0, 180.0] {
        for (y, height) in [(-255.0, 90.0), (-30.0, 160.0), (225.0, 150.0)] {
            result.push(RoomObstacle {
                center: Vec2::new(x, y),
                size: Vec2::new(24.0, height),
            });
        }
    }
    result.push(RoomObstacle {
        center: Vec2::new(180.0, 100.0),
        size: Vec2::new(24.0, 100.0),
    });
    if stage == ConnectionStage::Reception {
        result.push(RoomObstacle {
            center: Vec2::new(-160.0, -160.0),
            size: Vec2::new(24.0, 100.0),
        });
    } else {
        result.push(RoomObstacle {
            center: Vec2::new(-160.0, 100.0),
            size: Vec2::new(24.0, 100.0),
        });
    }
    if !matches!(stage, ConnectionStage::Approach | ConnectionStage::Complete) {
        result.push(RoomObstacle {
            center: Vec2::new(180.0, -160.0),
            size: Vec2::new(24.0, 100.0),
        });
    }
    result
}

fn newly_solid(from: ConnectionStage, to: ConnectionStage) -> Vec<RoomObstacle> {
    let before = layout(from);
    layout(to)
        .into_iter()
        .filter(|next| {
            !before
                .iter()
                .any(|old| old.center == next.center && old.size == next.size)
        })
        .collect()
}

fn safe_to_commit(from: ConnectionStage, to: ConnectionStage, actors: &[(Vec2, Vec2)]) -> bool {
    newly_solid(from, to).iter().all(|obstacle| {
        actors
            .iter()
            .all(|(position, size)| !entity_overlaps(*position, *size, *obstacle))
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PendingPartition {
    pub(super) target: ConnectionStage,
    pub(super) remaining: f32,
}

#[derive(Resource, Clone, Debug, Default, PartialEq)]
pub(super) struct ConnectionRuntime {
    key: Option<(u64, u32)>,
    pub(super) pending: Option<PendingPartition>,
    pub(super) elapsed: f32,
}

impl ConnectionRuntime {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

pub(super) fn spawn_layout(commands: &mut Commands, stage: ConnectionStage) {
    for obstacle in layout(stage) {
        commands.spawn((
            Sprite::from_color(Color::srgb(0.39, 0.42, 0.43), obstacle.size),
            Transform::from_translation(obstacle.center.extend(0.2)),
            obstacle,
        ));
    }
}

#[derive(SystemParam)]
pub(super) struct ConnectionState<'w, 's> {
    run: ResMut<'w, RunWorld>,
    runtime: ResMut<'w, ConnectionRuntime>,
    checkpoint: ResMut<'w, CheckpointRequest>,
    screen: Res<'w, GameScreen>,
    time: Res<'w, Time>,
    keys: Res<'w, ButtonInput<KeyCode>>,
    dialogue: Res<'w, GameDialogue>,
    hit_stop: Res<'w, HitStop>,
    accessibility: Res<'w, AccessibilitySettings>,
    players: Query<'w, 's, (&'static mut Player, &'static mut Transform), Without<TestEnemy>>,
    enemies: Query<'w, 's, (&'static TestEnemy, &'static Transform), Without<Player>>,
}

pub(super) fn update_connection(
    mut commands: Commands,
    mut state: ConnectionState,
    entities: FloorEntities,
) {
    let Some(stage) = state.run.connection else {
        state.runtime.reset();
        return;
    };
    if *state.screen != GameScreen::Gameplay {
        return;
    }
    let key = (state.run.root_seed, state.run.floor_number);
    if state.runtime.key != Some(key) {
        // Entry and crash recovery always reconstruct a stable section checkpoint.
        despawn_floor_entities(&mut commands, &entities);
        spawn_layout(&mut commands, stage);
        if let Ok((mut player, mut transform)) = state.players.single_mut() {
            transform.translation = stage.entry().extend(1.0);
            player.knockback = Vec2::ZERO;
            player.dash_remaining = 0.0;
        }
        state.runtime.reset();
        state.runtime.key = Some(key);
        state.checkpoint.active();
    }
    if state.run.phase != RunPhase::ConnectionCenter
        || !dialogue_not_modal(state.dialogue)
        || !combat_not_stopped(state.hit_stop, state.accessibility)
    {
        return;
    }
    let delta = state.time.delta_secs();
    state.runtime.elapsed = (state.runtime.elapsed + delta).min(60.0);
    let Ok((_, transform)) = state.players.single() else {
        return;
    };
    let position = transform.translation.truncate();
    if let Some(mut pending) = state.runtime.pending {
        pending.remaining = (pending.remaining - delta).max(0.0);
        let mut actors = state
            .players
            .iter()
            .map(|(_, transform)| (transform.translation.truncate(), PLAYER_SIZE))
            .collect::<Vec<_>>();
        actors.extend(
            state
                .enemies
                .iter()
                .map(|(enemy, transform)| (transform.translation.truncate(), enemy.size)),
        );
        if pending.remaining == 0.0 && safe_to_commit(stage, pending.target, &actors) {
            if state.run.advance_connection(stage) {
                for entity in &entities.obstacles {
                    commands.entity(entity).despawn();
                }
                spawn_layout(&mut commands, pending.target);
                state.checkpoint.active();
            }
            state.runtime.pending = None;
        } else {
            state.runtime.pending = Some(pending);
        }
        return;
    }
    let advance = match stage {
        ConnectionStage::Reception => position.x > -420.0,
        ConnectionStage::Diverted => position.x > -60.0,
        ConnectionStage::Preparation => position.x > 80.0,
        ConnectionStage::Readiness => {
            position.distance(SIDE_DOOR) < 72.0 && state.keys.just_pressed(KeyCode::KeyF)
        }
        ConnectionStage::Approach => {
            position.distance(EMPTY_CHAIR) < 64.0 && state.keys.just_pressed(KeyCode::KeyF)
        }
        ConnectionStage::Complete => false,
    };
    if advance && let Some(target) = stage.next() {
        state.runtime.pending = Some(PendingPartition {
            target,
            remaining: match stage {
                ConnectionStage::Reception => 0.75,
                ConnectionStage::Readiness => 0.9,
                _ => 0.0,
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after_boss() -> RunSession {
        let mut run = RunSession::new(55, None);
        let boss = run
            .map
            .iter()
            .find_map(|(position, room)| (room.kind == RoomKind::Boss).then_some(position))
            .unwrap();
        run.map.set_current_for_test(boss);
        run.defeat_current_enemy(0);
        assert_eq!(run.phase, RunPhase::BossReflection);
        run.resolve_boss_reflection(BossReflectionChoice::AdmitNeed);
        run
    }

    #[test]
    fn interlude_follows_reflection_once_and_has_no_rewards_or_meter_changes() {
        let mut run = after_boss();
        let reflection = run.reflection;
        let stats = run.stats.clone();
        let credits = run.earned_credits;
        let score = run.score;
        assert!(!run.extract());
        assert!(!run.descend(None));
        for stage in ConnectionStage::ALL {
            assert_eq!(run.connection, Some(stage));
            assert!(run.is_valid_checkpoint());
            let advanced = run.advance_connection(stage);
            assert_eq!(advanced, stage != ConnectionStage::Complete);
            assert!(!run.advance_connection(stage));
        }
        assert_eq!(run.phase, RunPhase::ExtractionDecision);
        assert_eq!(run.reflection, reflection);
        assert_eq!(run.stats, stats);
        assert_eq!(run.earned_credits, credits);
        assert_eq!(run.score, score);
        assert!(run.descend(None));
        assert_eq!(run.connection, None);
        let boss = run
            .map
            .iter()
            .find_map(|(position, room)| (room.kind == RoomKind::Boss).then_some(position))
            .unwrap();
        run.map.set_current_for_test(boss);
        run.defeat_current_enemy(0);
        run.resolve_boss_reflection(BossReflectionChoice::AdmitNeed);
        assert_eq!(run.phase, RunPhase::ExtractionDecision);
        assert_eq!(run.connection, None);
    }

    #[test]
    fn every_stable_section_roundtrips_through_the_actual_journal() {
        let directory = tempfile::tempdir().unwrap();
        let journal = SaveJournal::at(directory.path());
        let mut run = after_boss();
        for stage in ConnectionStage::ALL {
            let entry = stage.entry();
            let record = SaveRecord::Active(RunCheckpoint {
                run: run.clone(),
                equipment: Equipment::default(),
                player_health: 5,
                player_position: [entry.x as i16, entry.y as i16],
            });
            journal.store(&record).unwrap();
            assert_eq!(journal.load().unwrap().unwrap().record, record);
            assert!(layout(stage).iter().all(|obstacle| !entity_overlaps(
                entry,
                PLAYER_SIZE,
                *obstacle
            )));
            run.advance_connection(stage);
        }
    }

    fn app() -> (App, Entity) {
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(100));
        app.insert_resource(time)
            .insert_resource(RunWorld(after_boss()))
            .insert_resource(GameScreen::Gameplay)
            .init_resource::<ConnectionRuntime>()
            .init_resource::<CheckpointRequest>()
            .init_resource::<GameDialogue>()
            .init_resource::<HitStop>()
            .init_resource::<CombatLab>()
            .init_resource::<ButtonInput<KeyCode>>()
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(
                Update,
                (update_connection, connection_scene::render_connection).chain(),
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
                Transform::default(),
            ))
            .id();
        app.update();
        (app, player)
    }

    #[test]
    fn occupied_warning_waits_and_checkpoint_commit_rebuilds_collision_atomically() {
        let (mut app, player) = app();
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation = Vec3::new(-160.0, 100.0, 1.0);
        for _ in 0..30 {
            app.update();
        }
        assert_eq!(
            app.world().resource::<RunWorld>().connection,
            Some(ConnectionStage::Reception)
        );
        assert!(
            app.world()
                .resource::<ConnectionRuntime>()
                .pending
                .is_some()
        );
        let mut solids = app.world_mut().query::<&RoomObstacle>();
        assert!(
            !solids
                .iter(app.world())
                .any(|obstacle| obstacle.center == Vec2::new(-160.0, 100.0))
        );
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation = Vec3::new(-280.0, 100.0, 1.0);
        app.update();
        assert_eq!(
            app.world().resource::<RunWorld>().connection,
            Some(ConnectionStage::Diverted)
        );
        assert!(app.world().resource::<CheckpointRequest>().active);
        assert!(
            solids
                .iter(app.world())
                .any(|obstacle| obstacle.center == Vec2::new(-160.0, 100.0))
        );
        assert!(
            !solids
                .iter(app.world())
                .any(|obstacle| obstacle.center == Vec2::new(-160.0, -160.0))
        );
        assert_eq!(
            app.world().get::<Transform>(player).unwrap().translation,
            Vec3::new(-280.0, 100.0, 1.0)
        );
    }

    #[test]
    fn restart_discards_pending_motion_and_restores_safe_section_entry() {
        let (mut app, player) = app();
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation
            .x = -300.0;
        app.update();
        let before = app.world().resource::<ConnectionRuntime>().clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(*app.world().resource::<ConnectionRuntime>(), before);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        app.world_mut().resource_mut::<HitStop>().remaining = 1.0;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(*app.world().resource::<ConnectionRuntime>(), before);
        app.world_mut().resource_mut::<HitStop>().remaining = 0.0;
        app.world_mut().resource_mut::<ConnectionRuntime>().reset();
        app.update();
        assert_eq!(
            app.world()
                .get::<Transform>(player)
                .unwrap()
                .translation
                .truncate(),
            ConnectionStage::Reception.entry()
        );
        assert!(
            app.world()
                .resource::<ConnectionRuntime>()
                .pending
                .is_none()
        );
    }

    #[test]
    fn ordinary_approach_is_diverted_before_reaching_the_closing_partition() {
        let (mut app, player) = app();
        app.init_resource::<FeelTuning>()
            .init_resource::<gratitude::GratitudeClock>()
            .add_systems(
                Update,
                move_player
                    .after(update_connection)
                    .before(connection_scene::render_connection),
            );
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyD);
        for _ in 0..24 {
            app.update();
        }
        assert_eq!(
            app.world().resource::<RunWorld>().connection,
            Some(ConnectionStage::Diverted)
        );
        assert!(app.world().get::<Transform>(player).unwrap().translation.x < -160.0);
        assert_eq!(app.world().get::<Player>(player).unwrap().health, 5);
    }

    #[test]
    fn side_door_requires_nearby_interaction_then_chair_completes_exactly_once() {
        let (mut app, player) = app();
        for stage in [
            ConnectionStage::Reception,
            ConnectionStage::Diverted,
            ConnectionStage::Preparation,
        ] {
            app.world_mut()
                .resource_mut::<RunWorld>()
                .advance_connection(stage);
        }
        app.world_mut().resource_mut::<ConnectionRuntime>().reset();
        app.update();
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation = Vec3::new(-300.0, 100.0, 1.0);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyF);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        assert!(
            app.world()
                .resource::<ConnectionRuntime>()
                .pending
                .is_none()
        );
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation = SIDE_DOOR.extend(1.0);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::KeyF);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyF);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        for _ in 0..12 {
            app.update();
        }
        assert_eq!(
            app.world().resource::<RunWorld>().connection,
            Some(ConnectionStage::Approach)
        );
        app.world_mut()
            .get_mut::<Transform>(player)
            .unwrap()
            .translation = EMPTY_CHAIR.extend(1.0);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::KeyF);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyF);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        app.update();
        assert_eq!(
            app.world().resource::<RunWorld>().phase,
            RunPhase::ExtractionDecision
        );
        let final_run = app.world().resource::<RunWorld>().0.clone();
        for _ in 0..50 {
            app.update();
        }
        assert_eq!(app.world().resource::<RunWorld>().0, final_run);
        let mut art = app.world_mut().query::<Entity>();
        assert!(art.iter(app.world()).count() < 120);
    }
    #[test]
    fn closing_partition_waits_for_every_occupant_and_opening_never_crushes() {
        let occupied = [(Vec2::new(-160.0, 100.0), PLAYER_SIZE)];
        assert!(!safe_to_commit(
            ConnectionStage::Reception,
            ConnectionStage::Diverted,
            &occupied
        ));
        assert!(safe_to_commit(
            ConnectionStage::Reception,
            ConnectionStage::Diverted,
            &[(Vec2::new(-260.0, 100.0), PLAYER_SIZE)]
        ));
        assert!(safe_to_commit(
            ConnectionStage::Readiness,
            ConnectionStage::Approach,
            &[(Vec2::new(180.0, -160.0), ENEMY_SIZE)]
        ));
    }
    #[test]
    fn each_checkpoint_has_a_walkable_route_to_its_next_objective() {
        for stage in ConnectionStage::ALL {
            let obstacles = layout(stage);
            assert!(obstacles.len() <= 9);
            assert!(obstacles.iter().all(|obstacle| !entity_overlaps(
                stage.entry(),
                PLAYER_SIZE,
                *obstacle
            )));
            let goal = match stage {
                ConnectionStage::Reception => Vec2::new(-300.0, 100.0),
                ConnectionStage::Diverted => ConnectionStage::Preparation.entry(),
                ConnectionStage::Preparation => ConnectionStage::Readiness.entry(),
                ConnectionStage::Readiness => SIDE_DOOR,
                _ => EMPTY_CHAIR,
            };
            // Follow the real obstacle-aware navigator/movement resolver, not a
            // separate approximation of doorway widths.
            let nav = obstacles
                .iter()
                .map(|obstacle| NavigationObstacle {
                    center: obstacle.center,
                    size: obstacle.size,
                })
                .collect::<Vec<_>>();
            let mut position = stage.entry();
            for _ in 0..1500 {
                if position.distance(goal) < 12.0 {
                    break;
                }
                let direction =
                    next_navigation_direction(position, goal, ROOM_HALF_SIZE, PLAYER_SIZE, &nav);
                position =
                    move_around_obstacles(position, direction * 4.0, PLAYER_SIZE, &obstacles);
            }
            assert!(
                position.distance(goal) < 12.0,
                "unreachable {stage:?}: {position:?} -> {goal:?}"
            );
        }
    }
}
