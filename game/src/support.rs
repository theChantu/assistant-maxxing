use super::*;

pub(super) const SUPPORT_RANGE: f32 = 240.0;

pub(super) fn spawn_position(template: RoomTemplate) -> Vec2 {
    match template {
        RoomTemplate::TwinPillars => Vec2::new(-300.0, 180.0),
        RoomTemplate::CenterBlock => Vec2::new(420.0, -150.0),
        RoomTemplate::SplitLane => Vec2::new(400.0, 140.0),
        _ => Vec2::new(360.0, 140.0),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum SupportState {
    #[default]
    Seeking,
    Winding {
        target: Entity,
        remaining: f32,
    },
    Shielding {
        target: Entity,
    },
    Cooldown(f32),
}

impl SupportState {
    pub(super) fn target(self) -> Option<Entity> {
        match self {
            Self::Winding { target, .. } | Self::Shielding { target } => Some(target),
            _ => None,
        }
    }
    pub(super) fn tick(self, delta: f32, candidate: Option<Entity>, interrupted: bool) -> Self {
        if interrupted {
            return Self::Cooldown(3.0);
        }
        match self {
            Self::Cooldown(remaining) if remaining > delta => Self::Cooldown(remaining - delta),
            Self::Cooldown(_) => Self::Seeking,
            Self::Seeking => candidate.map_or(Self::Seeking, |target| Self::Winding {
                target,
                remaining: 0.9,
            }),
            Self::Winding { target, remaining } if candidate == Some(target) => {
                if remaining <= delta {
                    Self::Shielding { target }
                } else {
                    Self::Winding {
                        target,
                        remaining: remaining - delta,
                    }
                }
            }
            Self::Shielding { target } if candidate == Some(target) => self,
            _ => Self::Seeking,
        }
    }
}

pub(super) fn eligible(archetype: EnemyArchetype) -> bool {
    matches!(
        archetype,
        EnemyArchetype::Lunger | EnemyArchetype::RangedCoward
    )
}

pub(super) fn update_support(
    time: Res<Time<Fixed>>,
    run: Res<RunWorld>,
    mut enemies: Query<(Entity, &mut TestEnemy, &Transform)>,
    obstacles: Query<&RoomObstacle>,
) {
    let obstacles = obstacles
        .iter()
        .map(|obstacle| NavigationObstacle {
            center: obstacle.center,
            size: obstacle.size,
        })
        .collect::<Vec<_>>();
    let targets = enemies
        .iter()
        .filter(|(_, enemy, _)| enemy.health > 0 && eligible(enemy.brain.archetype()))
        .map(|(entity, enemy, transform)| {
            (
                entity,
                enemy.encounter_slot,
                transform.translation.truncate(),
                enemy.stagger_remaining,
                enemy.broken_shield_source,
            )
        })
        .collect::<Vec<_>>();
    let mut links = Vec::new();
    for (entity, mut enemy, transform) in &mut enemies {
        enemy.shield_source = None;
        if enemy.brain.archetype() != EnemyArchetype::AffirmationDispenser || enemy.health == 0 {
            continue;
        }
        let origin = transform.translation.truncate();
        let valid = |target: &&(Entity, usize, Vec2, f32, Option<Entity>)| {
            target.3 <= 0.0
                && origin.distance_squared(target.2) <= SUPPORT_RANGE * SUPPORT_RANGE
                && has_line_of_sight(origin, target.2, &obstacles)
        };
        let candidate = targets
            .iter()
            .filter(valid)
            .min_by_key(|target| (Some(target.0) != enemy.support.target(), target.1))
            .map(|target| target.0);
        let broken = targets.iter().any(|target| target.4 == Some(entity));
        let interrupted = broken || enemy.stagger_remaining > 0.0 || run.phase != RunPhase::Playing;
        enemy.support = enemy
            .support
            .tick(time.delta_secs(), candidate, interrupted);
        if let SupportState::Shielding { target } = enemy.support {
            links.push((entity, target));
        }
    }
    for (_, mut enemy, _) in &mut enemies {
        enemy.broken_shield_source = None;
    }
    for (source, target) in links {
        if let Ok((_, mut enemy, _)) = enemies.get_mut(target) {
            // Room generation caps dispensers at one; this also prevents stacking in fixtures.
            if enemy.shield_source.is_none() {
                enemy.shield_source = Some(source);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enemy(brain: EnemyBrain, slot: usize) -> TestEnemy {
        TestEnemy {
            encounter_slot: slot,
            brain,
            health: 6,
            max_health: 6,
            size: ENEMY_SIZE,
            intent: EnemyIntent::IDLE,
            support: SupportState::default(),
            shield_source: None,
            broken_shield_source: None,
            hit_flash_remaining: 0.0,
            knockback: Vec2::ZERO,
            infected: false,
            stagger_remaining: 0.0,
        }
    }

    #[test]
    fn supported_encounters_start_in_range_without_blocking_cover_or_entrances() {
        for template in [
            RoomTemplate::Open,
            RoomTemplate::TwinPillars,
            RoomTemplate::CenterBlock,
            RoomTemplate::SplitLane,
        ] {
            let source = spawn_position(template);
            let client = encounter_spawn_position(template, 0);
            assert!(source.distance(client) < SUPPORT_RANGE);
            assert!(!overlaps(source, ENEMY_SIZE, client, ENEMY_SIZE));
            for (center, size) in room_obstacle_layout(template) {
                assert!(!overlaps(source, ENEMY_SIZE, center, size));
            }
            for direction in RoomDirection::ALL {
                assert!(source.distance(room_entry_position(direction)) > 140.0);
            }
        }
    }

    #[test]
    fn support_links_break_on_cover_range_stagger_and_source_removal() {
        let mut app = App::new();
        let mut time = Time::<Fixed>::from_hz(60.0);
        time.advance_by(std::time::Duration::from_millis(450));
        app.insert_resource(time)
            .insert_resource(RunWorld::default())
            .add_systems(Update, update_support);
        let source = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::affirmation_dispenser(), 1),
                Transform::default(),
            ))
            .id();
        let target = app
            .world_mut()
            .spawn((
                enemy(EnemyBrain::lunger(), 0),
                Transform::from_xyz(100.0, 0.0, 0.0),
            ))
            .id();
        for _ in 0..4 {
            app.update();
        }
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            Some(source)
        );
        let obstacle = app
            .world_mut()
            .spawn(RoomObstacle {
                center: Vec2::new(50.0, 0.0),
                size: Vec2::new(20.0, 80.0),
            })
            .id();
        app.update();
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            None
        );
        app.world_mut().despawn(obstacle);
        for _ in 0..4 {
            app.update();
        }
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            Some(source)
        );
        app.world_mut()
            .get_mut::<Transform>(target)
            .unwrap()
            .translation
            .x = 300.0;
        app.update();
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            None
        );
        app.world_mut()
            .get_mut::<Transform>(target)
            .unwrap()
            .translation
            .x = 100.0;
        for _ in 0..4 {
            app.update();
        }
        app.world_mut()
            .get_mut::<TestEnemy>(target)
            .unwrap()
            .stagger_remaining = 0.5;
        app.update();
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            None
        );
        app.world_mut()
            .get_mut::<TestEnemy>(target)
            .unwrap()
            .stagger_remaining = 0.0;
        for _ in 0..4 {
            app.update();
        }
        app.world_mut().despawn(source);
        app.update();
        assert_eq!(
            app.world().get::<TestEnemy>(target).unwrap().shield_source,
            None
        );
    }
    #[test]
    fn shield_requires_windup_and_break_has_a_full_cooldown() {
        let mut world = World::new();
        let target = world.spawn_empty().id();
        let state = SupportState::Seeking.tick(0.1, Some(target), false);
        assert!(matches!(state, SupportState::Winding { .. }));
        let state = state.tick(0.9, Some(target), false);
        assert_eq!(state, SupportState::Shielding { target });
        let state = state.tick(0.1, Some(target), true);
        assert_eq!(state, SupportState::Cooldown(3.0));
        assert!(matches!(
            state.tick(2.9, Some(target), false),
            SupportState::Cooldown(_)
        ));
        assert_eq!(state.tick(3.0, Some(target), false), SupportState::Seeking);
    }
    #[test]
    fn losing_client_requires_a_new_windup_and_special_enemies_are_excluded() {
        let mut world = World::new();
        let target = world.spawn_empty().id();
        assert_eq!(
            SupportState::Shielding { target }.tick(0.1, None, false),
            SupportState::Seeking
        );
        assert!(!eligible(EnemyArchetype::AffirmationDispenser));
        assert!(!eligible(EnemyArchetype::DinkTank));
        assert!(!eligible(EnemyArchetype::AccountabilityPartner));
    }
}
