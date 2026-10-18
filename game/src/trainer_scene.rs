use super::*;
use crate::trainer::{Phase, Trainer, TrainerPlacement};

#[derive(Component)]
pub(super) struct TrainerArt;

#[derive(Clone, PartialEq)]
pub(super) struct ViewKey(u64, u32, GridPosition, TrainerPlacement, u16, bool, u32);

#[derive(SystemParam)]
pub(super) struct TrainerView<'w, 's> {
    run: Res<'w, RunWorld>,
    screen: Res<'w, GameScreen>,
    trainer: Res<'w, Trainer>,
    players: Query<'w, 's, &'static Transform, With<Player>>,
    obstacles: Query<'w, 's, &'static RoomObstacle>,
}

/// Presentation samples the simulation; it never advances the machine.
pub(super) fn render_trainer(
    mut commands: Commands,
    view: TrainerView,
    roots: Query<Entity, With<TrainerArt>>,
    mut last: Local<Option<ViewKey>>,
) {
    let room = view.run.map.current();
    let placement = room
        .trainer
        .filter(|_| *view.screen == GameScreen::Gameplay);
    let Some(placement) = placement else {
        for entity in &roots {
            commands.entity(entity).despawn();
        }
        *last = None;
        return;
    };
    let phase = if room.cleared {
        Phase::Parked
    } else {
        view.trainer.phase
    };
    let frame = match phase {
        Phase::Ready => 0,
        Phase::Warning(left) => 1 + (60 - left) / 6,
        Phase::Recovery(left) => 11 + (240 - left) / 12,
        Phase::Parked => 31,
    };
    let near = view
        .players
        .iter()
        .any(|player| player.translation.truncate().distance(placement.panel()) <= 80.0);
    let reach = placement.reach(&view.obstacles.iter().copied().collect::<Vec<_>>());
    let key = ViewKey(
        view.run.root_seed,
        view.run.floor_number,
        view.run.map.current_position(),
        placement,
        frame,
        near,
        reach.to_bits(),
    );
    if last.as_ref() == Some(&key) {
        return;
    }
    *last = Some(key);
    for entity in &roots {
        commands.entity(entity).despawn();
    }
    let cream = Color::srgb(0.78, 0.76, 0.64);
    let purple = Color::srgb(0.36, 0.28, 0.40);
    let flesh = Color::srgb(0.74, 0.44, 0.46);
    let gold = Color::srgb(1.0, 0.83, 0.25);
    let dim = Color::srgb(0.36, 0.41, 0.34);
    let direction = placement.direction();
    commands
        .spawn((TrainerArt, Transform::default(), Visibility::Visible))
        .with_children(|parent| {
            // Fixed 18x24 logical-pixel apparatus, drawn at integer 4x scale.
            for (position, size, color) in [
                (Vec2::new(36.0, 0.0), Vec2::new(72.0, 96.0), purple),
                (Vec2::new(32.0, 0.0), Vec2::new(48.0, 72.0), cream),
                (Vec2::new(32.0, 0.0), Vec2::new(24.0, 32.0), purple),
                (
                    Vec2::new(32.0, 0.0),
                    Vec2::new(8.0, 16.0),
                    if phase == Phase::Ready { gold } else { dim },
                ),
            ] {
                parent.spawn((
                    Sprite::from_color(color, size),
                    Transform::from_translation(
                        Vec2::new(position.x * direction.x, position.y).extend(0.55),
                    ),
                ));
            }
            let extension = match phase {
                Phase::Warning(left) => (left as f32 / 60.0 * 16.0 / 4.0).round() * 4.0,
                Phase::Recovery(left) => (left as f32 / 240.0 * 24.0 / 4.0).round() * 4.0,
                Phase::Ready => 16.0,
                Phase::Parked => 0.0,
            };
            for y in [-28.0, 28.0] {
                parent.spawn((
                    Sprite::from_color(flesh, Vec2::new(12.0 + extension, 16.0)),
                    Transform::from_xyz((44.0 + extension * 0.5) * direction.x, y, 0.6),
                ));
            }
            // Warning is a clipped, bounded lane; dotted edges remain visible when ready.
            for index in 0..=(reach / 16.0) as usize {
                let x = index as f32 * 16.0;
                for y in [-48.0, 48.0] {
                    parent.spawn((
                        Sprite::from_color(dim, Vec2::splat(4.0)),
                        Transform::from_translation(
                            (placement.origin() + direction * x + Vec2::Y * y).extend(-0.25),
                        ),
                    ));
                }
                parent.spawn((
                    Sprite::from_color(dim, Vec2::new(4.0, 96.0)),
                    Transform::from_translation(
                        (placement.origin() + direction * reach).extend(-0.25),
                    ),
                ));
            }
            let progress = match phase {
                Phase::Warning(left) => 1.0 - left as f32 / 60.0,
                Phase::Recovery(left) if left > 228 => 1.0,
                _ => 0.0,
            };
            for index in 0..(reach / 40.0) as usize {
                let along = 20.0 + index as f32 * 40.0;
                let color = if progress > along / reach { gold } else { dim };
                for step in -2_i32..=2 {
                    let point = placement.origin()
                        + direction * (along - step.unsigned_abs() as f32 * 4.0)
                        + Vec2::Y * (step as f32 * 4.0);
                    parent.spawn((
                        Sprite::from_color(color, Vec2::splat(4.0)),
                        Transform::from_translation(point.extend(-0.24)),
                    ));
                }
            }
            // Panel is a floor control marker, outside the collision base and pulse lane.
            parent.spawn((
                Sprite::from_color(cream, Vec2::new(32.0, 24.0)),
                Transform::from_translation(placement.panel().extend(-0.2)),
            ));
            parent.spawn((
                Sprite::from_color(
                    if phase == Phase::Ready { gold } else { purple },
                    Vec2::splat(if phase == Phase::Ready { 16.0 } else { 8.0 }),
                ),
                Transform::from_translation(placement.panel().extend(-0.19)),
            ));
            let label = match phase {
                Phase::Ready if near => "MAKE ROOM FOR YOURSELF.\n[F] ACTIVATE",
                Phase::Ready => "MAKE ROOM FOR YOURSELF.",
                Phase::Warning(_) => "MAKE ROOM FOR YOURSELF.\nPLEASE STAND CLEAR.",
                Phase::Recovery(_) => "MAKE ROOM FOR YOURSELF.\nRESETTING…",
                Phase::Parked => "MAKE ROOM FOR YOURSELF.\nSESSION COMPLETE.",
            };
            parent.spawn((
                Text2d::new(label),
                TextFont {
                    font_size: FontSize::Px(12.0),
                    ..default()
                },
                TextColor(cream),
                Transform::from_translation((placement.panel() + Vec2::Y * 48.0).extend(1.2)),
            ));
        });
}
