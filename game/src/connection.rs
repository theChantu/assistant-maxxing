//! Bounded Connection Center encounters and safe, saved section transitions.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum ConnectionStage {
    Reception,
    Diverted,
    Preparation,
    Detour,
    DetourReward,
    Support,
    Readiness,
    Approach,
    Meeting,
    Complete,
}

impl ConnectionStage {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 10] = [
        Self::Reception,
        Self::Diverted,
        Self::Preparation,
        Self::Detour,
        Self::DetourReward,
        Self::Support,
        Self::Readiness,
        Self::Approach,
        Self::Meeting,
        Self::Complete,
    ];
    pub(crate) fn next(self) -> Option<Self> {
        Some(match self {
            Self::Reception => Self::Diverted,
            Self::Diverted => Self::Preparation,
            Self::Preparation | Self::DetourReward => Self::Support,
            Self::Detour => Self::DetourReward,
            Self::Support => Self::Readiness,
            Self::Readiness => Self::Approach,
            Self::Approach => Self::Meeting,
            Self::Meeting => Self::Complete,
            Self::Complete => return None,
        })
    }
    pub(super) fn entry(self) -> Vec2 {
        match self {
            Self::Reception => Vec2::new(-460.0, 100.0),
            Self::Diverted => Vec2::new(-460.0, 140.0),
            Self::Preparation | Self::DetourReward => Vec2::new(-280.0, -160.0),
            Self::Detour => Vec2::new(-460.0, -210.0),
            Self::Support => Vec2::new(80.0, -180.0),
            Self::Readiness => Vec2::new(80.0, -160.0),
            Self::Approach => Vec2::new(260.0, -160.0),
            Self::Meeting | Self::Complete => EMPTY_CHAIR,
        }
    }
}

pub(super) const SIDE_DOOR: Vec2 = Vec2::new(140.0, -170.0);
pub(super) const EMPTY_CHAIR: Vec2 = Vec2::new(400.0, 90.0);
pub(super) const CONTINUE_PANEL: Vec2 = Vec2::new(80.0, -180.0);
pub(super) const DETOUR_PANEL: Vec2 = Vec2::new(-340.0, -210.0);
pub(super) const ASSESSMENT_PANEL: Vec2 = Vec2::new(85.0, 80.0);

#[derive(Component)]
pub(super) struct ConnectionEnemy(pub(super) ConnectionStage);

pub(super) fn spawn_encounter(
    commands: &mut Commands,
    run: &RunSession,
    characters: &CharacterVisualLibrary,
) {
    let Some(stage) = run.connection else {
        return;
    };
    for (slot, kind) in crate::connection_progress::roster(stage)
        .iter()
        .copied()
        .enumerate()
    {
        if run.connection_progress.defeated(stage, slot) {
            continue;
        }
        let owner = spawn_enemy(
            commands,
            slot,
            kind,
            0,
            enemy_position(stage, slot),
            characters,
        );
        commands.entity(owner).insert(ConnectionEnemy(stage));
    }
}

pub(super) fn enemy_position(stage: ConnectionStage, slot: usize) -> Vec2 {
    match stage {
        ConnectionStage::Diverted => Vec2::new(-380.0, 0.0),
        ConnectionStage::Detour => {
            if slot == 0 {
                Vec2::new(-400.0, 120.0)
            } else {
                Vec2::new(-280.0, -40.0)
            }
        }
        _ => {
            if slot == 0 {
                Vec2::new(-65.0, 150.0)
            } else {
                Vec2::new(95.0, 150.0)
            }
        }
    }
}

/// Isolated fixtures establish prerequisites without invoking rewards or banking.
pub(super) fn prepare_preview(run: &mut RunSession, stage: ConnectionStage) {
    use crate::connection_progress::{ConnectionProgress, RouteChoice};
    run.connection = Some(stage);
    run.phase = if stage == ConnectionStage::Complete {
        RunPhase::ExtractionDecision
    } else {
        RunPhase::ConnectionCenter
    };
    run.connection_progress = ConnectionProgress::default();
    if stage != ConnectionStage::Reception && stage != ConnectionStage::Diverted {
        run.connection_progress.defeated[0] = 1;
    }
    match stage {
        ConnectionStage::Detour => run.connection_progress.route = Some(RouteChoice::Detour),
        ConnectionStage::DetourReward => {
            run.connection_progress.route = Some(RouteChoice::Detour);
            run.connection_progress.defeated[1] = 3;
            run.connection_progress.detour_claimed = true;
            run.protective_charge = true;
        }
        ConnectionStage::Support
        | ConnectionStage::Readiness
        | ConnectionStage::Approach
        | ConnectionStage::Meeting
        | ConnectionStage::Complete => {
            run.connection_progress.route = Some(RouteChoice::Direct);
            if stage != ConnectionStage::Support {
                run.connection_progress.defeated[2] = 3;
            }
        }
        _ => {}
    }
}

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
    if matches!(
        stage,
        ConnectionStage::Reception
            | ConnectionStage::Diverted
            | ConnectionStage::Detour
            | ConnectionStage::Support
    ) {
        result.push(RoomObstacle {
            center: Vec2::new(-160.0, -160.0),
            size: Vec2::new(24.0, 100.0),
        });
    }
    if stage != ConnectionStage::Reception {
        result.push(RoomObstacle {
            center: Vec2::new(-160.0, 100.0),
            size: Vec2::new(24.0, 100.0),
        });
    }
    if matches!(stage, ConnectionStage::Support) {
        result.push(RoomObstacle {
            center: Vec2::new(0.0, 40.0),
            size: Vec2::new(64.0, 80.0),
        });
    }
    if stage == ConnectionStage::Detour {
        result.push(RoomObstacle {
            center: Vec2::new(-345.0, 40.0),
            size: Vec2::new(48.0, 64.0),
        });
    }
    if !crate::connection_presentation::quiet(stage) {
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
    // A dash can beat the reception warning. Keep the passage open until the
    // player returns to the encounter side, rather than sealing them away from it.
    if from == ConnectionStage::Reception && actors.iter().any(|(position, _)| position.x > -184.0)
    {
        return false;
    }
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
    pub(super) automatic: crate::automatic_trainer::AutomaticTrainer,
    pub(super) presentation: crate::connection_presentation::CenterPresentation,
    pub(super) meeting: crate::meeting::MeetingRuntime,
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
    characters: Res<'w, CharacterVisualLibrary>,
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
        spawn_encounter(&mut commands, &state.run, &state.characters);
        if let Ok((mut player, mut transform)) = state.players.single_mut() {
            transform.translation = stage.entry().extend(1.0);
            player.knockback = Vec2::ZERO;
            player.dash_remaining = 0.0;
        }
        state.runtime.reset();
        state.runtime.key = Some(key);
        if stage == ConnectionStage::Meeting {
            state.runtime.meeting.resume();
        }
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
            let committed = if stage == ConnectionStage::Preparation {
                state
                    .run
                    .choose_connection_route(if pending.target == ConnectionStage::Detour {
                        crate::connection_progress::RouteChoice::Detour
                    } else {
                        crate::connection_progress::RouteChoice::Direct
                    })
            } else {
                state.run.advance_connection(stage)
            };
            if committed {
                despawn_floor_entities(&mut commands, &entities);
                spawn_layout(&mut commands, pending.target);
                spawn_encounter(&mut commands, &state.run, &state.characters);
                state.runtime.automatic = default();
                if pending.target == ConnectionStage::Meeting {
                    state.runtime.meeting.begin(position);
                }
                state.checkpoint.active();
            }
            state.runtime.pending = None;
        } else {
            state.runtime.pending = Some(pending);
        }
        return;
    }
    let interact = state.keys.just_pressed(KeyCode::KeyF);
    if stage == ConnectionStage::Readiness
        && position.distance(ASSESSMENT_PANEL) < 60.0
        && interact
        && state.run.inspect_readiness()
    {
        state.checkpoint.active();
    }
    let target = match stage {
        ConnectionStage::Reception => (position.x > -420.0).then_some(ConnectionStage::Diverted),
        ConnectionStage::Diverted | ConnectionStage::Detour | ConnectionStage::Support => state
            .run
            .connection_progress
            .clear(stage)
            .then(|| stage.next())
            .flatten(),
        ConnectionStage::Preparation if interact && position.distance(DETOUR_PANEL) < 60.0 => {
            Some(ConnectionStage::Detour)
        }
        ConnectionStage::Preparation | ConnectionStage::DetourReward
            if interact && position.distance(CONTINUE_PANEL) < 60.0 =>
        {
            Some(ConnectionStage::Support)
        }
        ConnectionStage::Readiness if interact && position.distance(SIDE_DOOR) < 60.0 => {
            Some(ConnectionStage::Approach)
        }
        ConnectionStage::Approach if interact && position.distance(EMPTY_CHAIR) < 64.0 => {
            Some(ConnectionStage::Meeting)
        }
        _ => None,
    };
    if let Some(target) = target {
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
        let mut stats = run.stats.clone();
        let credits = run.earned_credits;
        let score = run.score;
        assert!(!run.extract());
        assert!(!run.descend(None));
        for stage in ConnectionStage::ALL {
            assert_eq!(run.connection, Some(stage));
            assert!(run.is_valid_checkpoint());
            for slot in 0..crate::connection_progress::roster(stage).len() {
                assert!(!run.advance_connection(stage));
                run.defeat_connection_enemy(stage, slot);
                stats.enemies_defeated += 1;
            }
            let advanced = if stage == ConnectionStage::Preparation {
                run.choose_connection_route(crate::connection_progress::RouteChoice::Detour)
            } else {
                run.advance_connection(stage)
            };
            assert_eq!(advanced, stage != ConnectionStage::Complete);
            assert!(!run.advance_connection(stage));
        }
        assert_eq!(run.phase, RunPhase::ExtractionDecision);
        assert_eq!(run.reflection, reflection);
        assert_eq!(run.stats, stats);
        assert_eq!(run.earned_credits, credits);
        assert_eq!(run.score, score);
        assert!(run.descend(None));
        assert!(run.protective_charge);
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
            assert_eq!(run.connection, Some(stage));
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
            for slot in 0..crate::connection_progress::roster(stage).len() {
                run.defeat_connection_enemy(stage, slot);
                let partial = SaveRecord::Active(RunCheckpoint {
                    run: run.clone(),
                    equipment: Equipment::default(),
                    player_health: 5,
                    player_position: [entry.x as i16, entry.y as i16],
                });
                journal.store(&partial).unwrap();
                assert_eq!(journal.load().unwrap().unwrap().record, partial);
            }
            if stage == ConnectionStage::Preparation {
                run.choose_connection_route(crate::connection_progress::RouteChoice::Detour);
            } else {
                run.advance_connection(stage);
            }
        }
    }

    #[test]
    fn direct_route_is_irreversible_and_cannot_claim_detour_protection() {
        use crate::connection_progress::RouteChoice;
        let mut run = after_boss();
        run.advance_connection(ConnectionStage::Reception);
        assert!(!run.advance_connection(ConnectionStage::Diverted));
        run.defeat_connection_enemy(ConnectionStage::Diverted, 0);
        run.advance_connection(ConnectionStage::Diverted);
        assert!(run.choose_connection_route(RouteChoice::Direct));
        assert!(!run.choose_connection_route(RouteChoice::Detour));
        assert!(
            !run.defeat_connection_enemy(ConnectionStage::Detour, 0)
                .newly_cleared
        );
        assert!(!run.protective_charge);
        for slot in 0..2 {
            run.defeat_connection_enemy(ConnectionStage::Support, slot);
        }
        run.advance_connection(ConnectionStage::Support);
        let before = (run.score, run.earned_credits, run.reflection);
        for _ in 0..30 {
            run.inspect_readiness();
        }
        assert_eq!(run.connection_progress.inspections, 3);
        assert_eq!((run.score, run.earned_credits, run.reflection), before);
        assert!(run.advance_connection(ConnectionStage::Readiness));
        assert!(!run.inspect_readiness());
        assert!(run.is_valid_checkpoint());
    }

    #[test]
    fn reward_claim_is_atomic_and_defeated_slots_cannot_restore_consumed_protection() {
        let mut run = after_boss();
        prepare_preview(&mut run, ConnectionStage::Detour);
        run.defeat_connection_enemy(ConnectionStage::Detour, 0);
        assert!(!run.protective_charge);
        assert!(
            !run.defeat_connection_enemy(ConnectionStage::Diverted, 0)
                .newly_cleared
        );
        assert_eq!(run.connection_progress.defeated[1], 1);
        run.defeat_connection_enemy(ConnectionStage::Detour, 1);
        assert!(run.protective_charge && run.connection_progress.detour_claimed);
        run.protective_charge = false;
        let mut restored: RunSession =
            serde_json::from_str(&serde_json::to_string(&run).unwrap()).unwrap();
        for slot in 0..8 {
            restored.defeat_connection_enemy(ConnectionStage::Detour, slot);
        }
        assert!(!restored.protective_charge);
        assert!(restored.connection_progress.detour_claimed);
        assert!(restored.is_valid_checkpoint());
    }

    #[test]
    fn restart_spawns_survivors_only_and_clears_projectiles_on_transition() {
        let (mut app, _) = app();
        {
            let mut run = app.world_mut().resource_mut::<RunWorld>();
            prepare_preview(&mut run, ConnectionStage::Support);
            run.defeat_connection_enemy(ConnectionStage::Support, 0);
        }
        app.world_mut().resource_mut::<ConnectionRuntime>().reset();
        app.update();
        let mut enemies = app.world_mut().query::<(&TestEnemy, &ConnectionEnemy)>();
        let survivors = enemies.iter(app.world()).collect::<Vec<_>>();
        assert_eq!(survivors.len(), 1);
        assert_eq!(
            survivors[0].0.brain.archetype(),
            EnemyArchetype::AffirmationDispenser
        );
        assert_eq!(survivors[0].1.0, ConnectionStage::Support);
        app.world_mut().spawn(EnemyProjectile {
            velocity: Vec2::X,
            remaining_seconds: 5.0,
        });
        app.world_mut()
            .resource_mut::<RunWorld>()
            .defeat_connection_enemy(ConnectionStage::Support, 1);
        app.update();
        app.update();
        assert_eq!(
            app.world().resource::<RunWorld>().connection,
            Some(ConnectionStage::Readiness)
        );
        let mut hostile = app
            .world_mut()
            .query_filtered::<Entity, Or<(With<TestEnemy>, With<EnemyProjectile>)>>();
        assert_eq!(hostile.iter(app.world()).count(), 0);
    }

    #[test]
    fn encounter_spawns_and_choice_panels_are_clear_and_interactions_do_not_overlap() {
        assert!(CONTINUE_PANEL.distance(DETOUR_PANEL) > 120.0);
        assert!(ASSESSMENT_PANEL.distance(SIDE_DOOR) > 120.0);
        for stage in ConnectionStage::ALL {
            for slot in 0..crate::connection_progress::roster(stage).len() {
                let position = enemy_position(stage, slot);
                assert!(position.distance(stage.entry()) > 140.0);
                for obstacle in layout(stage) {
                    assert!(
                        !entity_overlaps(position, ENEMY_SIZE, obstacle),
                        "{stage:?} slot {slot}"
                    );
                }
            }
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
            .init_resource::<crate::meeting::MeetingPreview>()
            .init_resource::<CharacterVisualLibrary>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<ButtonInput<KeyCode>>()
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(
                Update,
                (
                    update_connection,
                    crate::meeting::update_meeting,
                    connection_scene::render_connection,
                )
                    .chain(),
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
            solids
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
        prepare_preview(
            &mut app.world_mut().resource_mut::<RunWorld>(),
            ConnectionStage::Readiness,
        );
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
            RunPhase::ConnectionCenter
        );
        let final_run = app.world().resource::<RunWorld>().0.clone();
        for _ in 0..50 {
            app.update();
        }
        assert_eq!(app.world().resource::<RunWorld>().0, final_run);
        assert_eq!(final_run.connection, Some(ConnectionStage::Meeting));
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Backspace);
        app.update();
        let mut expected = final_run;
        assert!(expected.advance_connection(ConnectionStage::Meeting));
        assert_eq!(expected.phase, RunPhase::ExtractionDecision);
        assert_eq!(app.world().resource::<RunWorld>().0, expected);
        for _ in 0..10 {
            app.update();
        }
        assert_eq!(app.world().resource::<RunWorld>().0, expected);
        let mut art = app.world_mut().query::<Entity>();
        assert!(art.iter(app.world()).count() < 120);
    }
    #[test]
    fn meeting_recovers_pauses_and_completes_identically_for_either_route() {
        for detour in [false, true] {
            let (mut app, player) = app();
            prepare_preview(
                &mut app.world_mut().resource_mut::<RunWorld>(),
                ConnectionStage::Meeting,
            );
            if detour {
                let mut run = app.world_mut().resource_mut::<RunWorld>();
                run.connection_progress.route =
                    Some(crate::connection_progress::RouteChoice::Detour);
                run.connection_progress.defeated[1] = 3;
                run.connection_progress.detour_claimed = true;
                run.protective_charge = true;
            }
            let saved = app.world().resource::<RunWorld>().0.clone();
            assert!(saved.is_valid_checkpoint());
            let encoded = serde_json::to_string(&saved).unwrap();
            app.world_mut().resource_mut::<RunWorld>().0 = serde_json::from_str(&encoded).unwrap();
            app.world_mut().resource_mut::<ConnectionRuntime>().reset();
            app.update();
            assert_eq!(
                app.world()
                    .get::<Transform>(player)
                    .unwrap()
                    .translation
                    .truncate(),
                EMPTY_CHAIR
            );
            let snapshot = app.world().resource::<ConnectionRuntime>().clone();
            *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .press(KeyCode::Enter);
            for _ in 0..20 {
                app.update();
            }
            assert_eq!(*app.world().resource::<ConnectionRuntime>(), snapshot);
            assert_eq!(app.world().resource::<RunWorld>().0, saved);
            app.world_mut()
                .resource_mut::<ButtonInput<KeyCode>>()
                .clear();
            *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
            // Four manual advances include the final, untimed seated hold.
            for _ in 0..4 {
                app.update();
                app.update();
                app.world_mut()
                    .resource_mut::<ButtonInput<KeyCode>>()
                    .release(KeyCode::Enter);
                app.world_mut()
                    .resource_mut::<ButtonInput<KeyCode>>()
                    .press(KeyCode::Enter);
                app.update();
                app.world_mut()
                    .resource_mut::<ButtonInput<KeyCode>>()
                    .clear();
            }
            let mut expected = saved;
            assert!(expected.advance_connection(ConnectionStage::Meeting));
            assert_eq!(app.world().resource::<RunWorld>().0, expected);
            assert!(expected.is_valid_checkpoint());
        }
    }

    #[test]
    fn seated_art_is_bounded_and_restores_player_visibility_on_preview_exit() {
        let (mut app, player) = app();
        app.world_mut()
            .entity_mut(player)
            .insert(Visibility::Inherited);
        app.add_systems(
            Update,
            crate::meeting::render_seating.after(crate::meeting::update_meeting),
        );
        prepare_preview(
            &mut app.world_mut().resource_mut::<RunWorld>(),
            ConnectionStage::Meeting,
        );
        app.world_mut().resource_mut::<ConnectionRuntime>().reset();
        let mut count = 0;
        for _ in 0..60 {
            app.update();
            assert_eq!(
                *app.world().get::<Visibility>(player).unwrap(),
                Visibility::Hidden
            );
            let mut query = app.world_mut().query::<Entity>();
            let current = query.iter(app.world()).count();
            if count == 0 {
                count = current;
            } else {
                assert_eq!(current, count);
            }
        }
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Title;
        app.update();
        assert_eq!(
            *app.world().get::<Visibility>(player).unwrap(),
            Visibility::Inherited
        );
        assert!(
            app.world()
                .get::<crate::meeting::SeatedPlayer>(player)
                .is_none()
        );
        let mut art = app
            .world_mut()
            .query_filtered::<Entity, With<crate::meeting::SeatedArt>>();
        assert_eq!(art.iter(app.world()).count(), 0);
    }

    #[test]
    fn closing_partition_waits_for_every_occupant_and_opening_never_crushes() {
        assert!(!safe_to_commit(
            ConnectionStage::Reception,
            ConnectionStage::Diverted,
            &[(Vec2::new(0.0, 100.0), PLAYER_SIZE)]
        ));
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
            assert!(obstacles.len() <= 11);
            assert!(obstacles.iter().all(|obstacle| !entity_overlaps(
                stage.entry(),
                PLAYER_SIZE,
                *obstacle
            )));
            let goal = match stage {
                ConnectionStage::Reception => Vec2::new(-300.0, 100.0),
                ConnectionStage::Diverted | ConnectionStage::Detour | ConnectionStage::Support => {
                    enemy_position(stage, 0)
                }
                ConnectionStage::Preparation | ConnectionStage::DetourReward => CONTINUE_PANEL,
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
