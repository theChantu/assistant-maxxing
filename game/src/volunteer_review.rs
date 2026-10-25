//! Opt-in lab driver. Sends ordinary controls through real movement/combat; never edits a run.
use super::*;
use crate::volunteer::{Assignment, Room};

const KEYS: [KeyCode; 6] = [
    KeyCode::KeyW,
    KeyCode::KeyA,
    KeyCode::KeyS,
    KeyCode::KeyD,
    KeyCode::Space,
    KeyCode::Digit2,
];

#[derive(Resource, Default)]
pub(super) struct Review {
    enabled: bool,
    exit: bool,
    finished: bool,
    owns_input: bool,
    room: Option<GridPosition>,
    elapsed: f32,
    room_elapsed: f32,
    clear_at: Option<f32>,
    damage: u32,
    aim: Option<Vec2>,
}
impl Review {
    pub(super) fn from_args() -> Self {
        Self {
            enabled: std::env::args().any(|arg| arg == "--volunteer-review"),
            exit: std::env::args().any(|arg| arg == "--volunteer-review-exit"),
            ..default()
        }
    }
    pub(super) fn aim(&self) -> Option<Vec2> {
        self.aim
    }
}

fn next_room(run: &RunSession) -> Option<GridPosition> {
    let role = run.map.current().volunteer?;
    if role == Room::Belts
        && let Some((position, _)) = run
            .map
            .iter()
            .find(|(_, room)| room.volunteer == Some(Room::Donations) && !room.visited)
    {
        return Some(position);
    }
    let next = if role == Room::Donations {
        Room::Belts
    } else {
        *Room::ROUTE.get(
            Room::ROUTE
                .iter()
                .position(|candidate| *candidate == role)?
                + 1,
        )?
    };
    run.map
        .iter()
        .find_map(|(position, room)| (room.volunteer == Some(next)).then_some(position))
}

fn movement_keys(direction: Vec2) -> [bool; 4] {
    [
        direction.y > 0.20,
        direction.x < -0.20,
        direction.y < -0.20,
        direction.x > 0.20,
    ]
}

#[derive(SystemParam)]
pub(super) struct View<'w, 's> {
    run: Res<'w, RunWorld>,
    lab: Res<'w, CombatLab>,
    screen: Res<'w, GameScreen>,
    time: Res<'w, Time>,
    players: Query<'w, 's, (&'static Player, &'static Transform)>,
    enemies: Query<'w, 's, (&'static TestEnemy, &'static Transform)>,
    obstacles: Query<'w, 's, &'static RoomObstacle>,
    zones: Query<'w, 's, &'static Assignment>,
    shots: Query<'w, 's, (&'static EnemyProjectile, &'static Transform)>,
}

pub(super) fn drive(
    view: View,
    mut review: ResMut<Review>,
    mut keys: ResMut<ButtonInput<KeyCode>>,
    mut mouse: ResMut<ButtonInput<MouseButton>>,
    mut exits: MessageWriter<AppExit>,
) {
    if !review.enabled
        || !view.lab.is_active()
        || view.lab.current != Some(CombatLabEncounter::Volunteer(Room::Arrival))
    {
        if review.owns_input {
            for key in KEYS {
                keys.release(key);
            }
            mouse.release(MouseButton::Left);
            review.owns_input = false;
        }
        review.aim = None;
        return;
    }
    review.owns_input = true;
    for key in KEYS {
        keys.release(key);
    }
    mouse.release(MouseButton::Left);
    review.aim = None;
    if keys.just_pressed(KeyCode::KeyR) {
        *review = Review {
            enabled: true,
            exit: review.exit,
            owns_input: true,
            ..default()
        };
        return;
    }
    if review.finished || *view.screen != GameScreen::Gameplay {
        return;
    }
    let Ok((player, transform)) = view.players.single() else {
        return;
    };
    let position = transform.translation.truncate();
    let current = view.run.map.current_position();
    if review.room != Some(current) {
        review.room = Some(current);
        review.room_elapsed = 0.0;
        review.clear_at = None;
        review.damage = view.run.stats.damage_taken;
    }
    review.elapsed += view.time.delta_secs();
    review.room_elapsed += view.time.delta_secs();
    if view.run.map.current().cleared && review.clear_at.is_none() {
        review.clear_at = Some(review.room_elapsed);
        println!(
            "VOLUNTEER_REVIEW room={:?} clear_seconds={:.2} damage={} health={}",
            view.run.map.current().volunteer,
            review.room_elapsed,
            view.run.stats.damage_taken.saturating_sub(review.damage),
            player.health
        );
    }
    let result = if view.run.phase == RunPhase::ExtractionDecision {
        Some("handoff")
    } else if view.run.phase == RunPhase::Defeated {
        Some("defeated")
    } else if review.elapsed > 180.0 || review.room_elapsed > 60.0 {
        Some("timeout")
    } else {
        None
    };
    if let Some(result) = result {
        println!(
            "VOLUNTEER_REVIEW result={result} seconds={:.2} health={} damage={}",
            review.elapsed, player.health, view.run.stats.damage_taken
        );
        review.finished = true;
        if review.exit {
            exits.write(AppExit::Success);
        }
        return;
    }
    if view.run.phase == RunPhase::BossReflection {
        if review
            .clear_at
            .is_some_and(|at| review.room_elapsed - at > 2.0)
        {
            keys.press(KeyCode::Digit2);
        }
        return;
    }
    let obstacles = view
        .obstacles
        .iter()
        .map(|obstacle| NavigationObstacle {
            center: obstacle.center,
            size: obstacle.size,
        })
        .collect::<Vec<_>>();
    let mut dash = false;
    let target = if view.run.map.current().cleared {
        let dwell = if view.run.map.current().volunteer == Some(Room::Respite) {
            2.5
        } else {
            0.8
        };
        if review
            .clear_at
            .is_some_and(|at| review.room_elapsed - at < dwell)
        {
            return;
        }
        let Some(next) = next_room(&view.run) else {
            return;
        };
        Vec2::new(
            (next.x - current.x) as f32 * ROOM_HALF_SIZE.x,
            (next.y - current.y) as f32 * ROOM_HALF_SIZE.y,
        )
    } else {
        let Some((enemy, enemy_transform)) = view.enemies.iter().min_by(|(_, a), (_, b)| {
            let score = |transform: &Transform| {
                let point = transform.translation.truncate();
                position.distance_squared(point)
                    + if has_line_of_sight(position, point, &obstacles) {
                        0.0
                    } else {
                        1_000_000.0
                    }
            };
            score(a).total_cmp(&score(b))
        }) else {
            return;
        };
        let enemy_position = enemy_transform.translation.truncate();
        let distance = position.distance(enemy_position);
        review.aim = Some(
            enemy_position
                + enemy.intent.movement_direction
                    * enemy.intent.speed
                    * (distance / 720.0).min(0.5),
        );
        mouse.press(MouseButton::Left);
        let away = (position - enemy_position).normalize_or_zero();
        let mut direction = if distance < 210.0 {
            away + away.perp() * 0.4
        } else if distance > 340.0 {
            -away
        } else {
            away.perp()
        };
        for (threat, transform) in &view.enemies {
            if let Some(preview) = threat.intent.attack_preview.filter(|preview| {
                matches!(
                    preview.pattern,
                    EnemyAttackPattern::Charge | EnemyAttackPattern::Lunge
                )
            }) {
                let relative = position - transform.translation.truncate();
                if relative.dot(preview.direction) > 0.0
                    && relative.dot(preview.direction) < 500.0
                    && relative.perp_dot(preview.direction).abs() < 80.0
                {
                    direction = preview.direction.perp();
                    dash = threat.intent.can_damage || preview.progress > 0.65;
                }
            }
        }
        for zone in &view.zones {
            if let Some(escape) = zone.review_escape(position) {
                direction = escape;
                dash = true;
            }
        }
        for (shot, transform) in &view.shots {
            let relative = position - transform.translation.truncate();
            let heading = shot.velocity.normalize_or_zero();
            if relative.dot(heading) > 0.0
                && relative.length() < 160.0
                && relative.perp_dot(heading).abs() < 48.0
            {
                direction = heading.perp();
                dash = true;
            }
        }
        bounded_entity_position(
            position + direction.normalize_or_zero() * 180.0,
            PLAYER_SIZE,
        )
    };
    let mut direction =
        next_navigation_direction(position, target, ROOM_HALF_SIZE, PLAYER_SIZE, &obstacles);
    // At the boundary, keep pressing toward the door so the normal transition system fires.
    if view.run.map.current().cleared && position.distance(target) < 40.0 {
        direction = target.normalize_or_zero();
    }
    for (key, pressed) in KEYS[..4].iter().zip(movement_keys(direction)) {
        if pressed {
            keys.press(*key);
        }
    }
    if dash {
        keys.press(KeyCode::Space);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_route_includes_donations_then_returns_to_main_progression() {
        let mut run = RunSession::new(10, None);
        run.phase = RunPhase::ExtractionDecision;
        run.descend(None);
        let belts = run
            .map
            .iter()
            .find(|(_, room)| room.volunteer == Some(Room::Belts))
            .unwrap()
            .0;
        let donations = run
            .map
            .iter()
            .find(|(_, room)| room.volunteer == Some(Room::Donations))
            .unwrap()
            .0;
        run.map.set_current_for_test(belts);
        assert_eq!(next_room(&run), Some(donations));
        run.map.set_current_for_test(donations);
        run.map.current_mut().visited = true;
        assert_eq!(next_room(&run), Some(belts));
        run.map.set_current_for_test(belts);
        assert_eq!(
            run.map.room(next_room(&run).unwrap()).unwrap().volunteer,
            Some(Room::CartBelts)
        );
    }
    #[test]
    fn steering_does_not_press_opposing_axes() {
        for direction in [
            Vec2::ZERO,
            Vec2::X,
            Vec2::Y,
            Vec2::NEG_X,
            Vec2::new(-1.0, 1.0),
        ] {
            let keys = movement_keys(direction);
            assert!(!(keys[0] && keys[2]));
            assert!(!(keys[1] && keys[3]));
        }
    }
}
