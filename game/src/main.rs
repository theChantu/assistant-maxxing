use bevy::{
    prelude::*,
    window::{PrimaryWindow, WindowResolution},
};

const ROOM_HALF_SIZE: Vec2 = Vec2::new(560.0, 300.0);
const PLAYER_SIZE: Vec2 = Vec2::new(30.0, 30.0);
const PROJECTILE_SIZE: Vec2 = Vec2::new(14.0, 6.0);
const DUMMY_SIZE: Vec2 = Vec2::new(42.0, 42.0);

fn main() {
    App::new()
        .insert_resource(ClearColor(Color::srgb(0.035, 0.04, 0.055)))
        .init_resource::<FeelTuning>()
        .init_resource::<SandboxStats>()
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "Assistant Maxxing — Feel Sandbox".to_owned(),
                resolution: WindowResolution::new(1280, 720),
                resizable: false,
                ..default()
            }),
            ..default()
        }))
        .add_systems(Startup, setup)
        .add_systems(
            Update,
            (
                tune_feel,
                move_player,
                aim_player,
                fire_projectiles,
                move_projectiles,
                hit_target_dummies,
                update_readout,
            )
                .chain(),
        )
        .run();
}

#[derive(Resource, Clone, Debug)]
struct FeelTuning {
    player_speed: f32,
    dash_multiplier: f32,
    dash_duration: f32,
    dash_cooldown: f32,
    projectile_speed: f32,
    shots_per_second: f32,
}

impl Default for FeelTuning {
    fn default() -> Self {
        Self {
            player_speed: 260.0,
            dash_multiplier: 3.0,
            dash_duration: 0.14,
            dash_cooldown: 0.65,
            projectile_speed: 720.0,
            shots_per_second: 4.0,
        }
    }
}

impl FeelTuning {
    fn adjust_speed(&mut self, amount: f32) {
        self.player_speed = (self.player_speed + amount).clamp(100.0, 600.0);
    }

    fn adjust_dash(&mut self, amount: f32) {
        self.dash_multiplier = (self.dash_multiplier + amount).clamp(1.0, 8.0);
    }

    fn adjust_projectile_speed(&mut self, amount: f32) {
        self.projectile_speed = (self.projectile_speed + amount).clamp(200.0, 1_600.0);
    }
}

#[derive(Resource, Default)]
struct SandboxStats {
    hits: u32,
}

#[derive(Component)]
struct Player {
    dash_direction: Vec2,
    dash_remaining: f32,
    dash_cooldown_remaining: f32,
    attack_cooldown_remaining: f32,
}

#[derive(Component)]
struct Projectile {
    velocity: Vec2,
    remaining_seconds: f32,
}

#[derive(Component)]
struct TargetDummy {
    health: u8,
}

#[derive(Component)]
struct TuningReadout;

fn setup(mut commands: Commands) {
    commands.spawn(Camera2d);

    commands.spawn((
        Sprite::from_color(Color::srgb(0.1, 0.115, 0.15), ROOM_HALF_SIZE * 2.0),
        Transform::from_xyz(0.0, 0.0, -2.0),
    ));

    let wall_color = Color::srgb(0.3, 0.32, 0.4);
    for (position, size) in [
        (
            Vec2::new(0.0, ROOM_HALF_SIZE.y + 8.0),
            Vec2::new(ROOM_HALF_SIZE.x * 2.0 + 16.0, 16.0),
        ),
        (
            Vec2::new(0.0, -ROOM_HALF_SIZE.y - 8.0),
            Vec2::new(ROOM_HALF_SIZE.x * 2.0 + 16.0, 16.0),
        ),
        (
            Vec2::new(ROOM_HALF_SIZE.x + 8.0, 0.0),
            Vec2::new(16.0, ROOM_HALF_SIZE.y * 2.0),
        ),
        (
            Vec2::new(-ROOM_HALF_SIZE.x - 8.0, 0.0),
            Vec2::new(16.0, ROOM_HALF_SIZE.y * 2.0),
        ),
    ] {
        commands.spawn((
            Sprite::from_color(wall_color, size),
            Transform::from_translation(position.extend(-1.0)),
        ));
    }

    commands
        .spawn((
            Sprite::from_color(Color::srgb(0.35, 0.85, 0.95), PLAYER_SIZE),
            Transform::from_xyz(-260.0, 0.0, 1.0),
            Player {
                dash_direction: Vec2::ZERO,
                dash_remaining: 0.0,
                dash_cooldown_remaining: 0.0,
                attack_cooldown_remaining: 0.0,
            },
        ))
        .with_children(|parent| {
            parent.spawn((
                Sprite::from_color(Color::srgb(0.9, 0.95, 1.0), Vec2::new(22.0, 5.0)),
                Transform::from_xyz(22.0, 0.0, 1.0),
            ));
        });

    for position in [
        Vec2::new(140.0, 0.0),
        Vec2::new(320.0, 140.0),
        Vec2::new(320.0, -140.0),
    ] {
        spawn_target_dummy(&mut commands, position);
    }

    commands.spawn((
        Text::new(""),
        TextColor(Color::srgb(0.9, 0.92, 1.0)),
        Node {
            position_type: PositionType::Absolute,
            top: px(14.0),
            left: px(16.0),
            ..default()
        },
        TuningReadout,
    ));
}

fn spawn_target_dummy(commands: &mut Commands, position: Vec2) {
    commands.spawn((
        Sprite::from_color(Color::srgb(0.95, 0.35, 0.45), DUMMY_SIZE),
        Transform::from_translation(position.extend(0.0)),
        TargetDummy { health: 3 },
    ));
}

fn tune_feel(keys: Res<ButtonInput<KeyCode>>, mut tuning: ResMut<FeelTuning>) {
    if keys.just_pressed(KeyCode::ArrowUp) {
        tuning.adjust_speed(25.0);
    }
    if keys.just_pressed(KeyCode::ArrowDown) {
        tuning.adjust_speed(-25.0);
    }
    if keys.just_pressed(KeyCode::ArrowRight) {
        tuning.adjust_dash(0.25);
    }
    if keys.just_pressed(KeyCode::ArrowLeft) {
        tuning.adjust_dash(-0.25);
    }
    if keys.just_pressed(KeyCode::PageUp) {
        tuning.adjust_projectile_speed(50.0);
    }
    if keys.just_pressed(KeyCode::PageDown) {
        tuning.adjust_projectile_speed(-50.0);
    }
    if keys.just_pressed(KeyCode::KeyR) {
        *tuning = FeelTuning::default();
    }
}

fn move_player(
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    tuning: Res<FeelTuning>,
    mut players: Query<(&mut Player, &mut Transform)>,
) {
    let Ok((mut player, mut transform)) = players.single_mut() else {
        return;
    };
    let delta = time.delta_secs();
    player.dash_remaining = (player.dash_remaining - delta).max(0.0);
    player.dash_cooldown_remaining = (player.dash_cooldown_remaining - delta).max(0.0);
    player.attack_cooldown_remaining = (player.attack_cooldown_remaining - delta).max(0.0);

    let direction = movement_direction(&keys);
    if keys.just_pressed(KeyCode::Space)
        && player.dash_cooldown_remaining <= 0.0
        && direction != Vec2::ZERO
    {
        player.dash_direction = direction;
        player.dash_remaining = tuning.dash_duration;
        player.dash_cooldown_remaining = tuning.dash_cooldown;
    }

    let (direction, speed) = if player.dash_remaining > 0.0 {
        (
            player.dash_direction,
            tuning.player_speed * tuning.dash_multiplier,
        )
    } else {
        (direction, tuning.player_speed)
    };
    transform.translation += (direction * speed * delta).extend(0.0);
    transform.translation.x = transform.translation.x.clamp(
        -ROOM_HALF_SIZE.x + PLAYER_SIZE.x / 2.0,
        ROOM_HALF_SIZE.x - PLAYER_SIZE.x / 2.0,
    );
    transform.translation.y = transform.translation.y.clamp(
        -ROOM_HALF_SIZE.y + PLAYER_SIZE.y / 2.0,
        ROOM_HALF_SIZE.y - PLAYER_SIZE.y / 2.0,
    );
}

fn movement_direction(keys: &ButtonInput<KeyCode>) -> Vec2 {
    let horizontal = axis(keys.pressed(KeyCode::KeyA), keys.pressed(KeyCode::KeyD));
    let vertical = axis(keys.pressed(KeyCode::KeyS), keys.pressed(KeyCode::KeyW));
    Vec2::new(horizontal, vertical).normalize_or_zero()
}

const fn axis(negative: bool, positive: bool) -> f32 {
    match (negative, positive) {
        (true, false) => -1.0,
        (false, true) => 1.0,
        _ => 0.0,
    }
}

fn aim_player(
    windows: Query<&Window, With<PrimaryWindow>>,
    mut players: Query<&mut Transform, With<Player>>,
) {
    let (Ok(window), Ok(mut transform)) = (windows.single(), players.single_mut()) else {
        return;
    };
    let Some(cursor) = window.cursor_position() else {
        return;
    };
    let cursor_world = cursor_to_world(cursor, window.size());
    let direction = cursor_world - transform.translation.truncate();
    if direction.length_squared() > 0.01 {
        transform.rotation = Quat::from_rotation_z(direction.to_angle());
    }
}

fn fire_projectiles(
    mut commands: Commands,
    buttons: Res<ButtonInput<MouseButton>>,
    tuning: Res<FeelTuning>,
    mut players: Query<(&mut Player, &Transform)>,
) {
    let Ok((mut player, transform)) = players.single_mut() else {
        return;
    };
    if !buttons.pressed(MouseButton::Left) || player.attack_cooldown_remaining > 0.0 {
        return;
    }
    let direction = transform.rotation * Vec3::X;
    let origin = transform.translation + direction * 28.0;
    commands.spawn((
        Sprite::from_color(Color::srgb(1.0, 0.86, 0.3), PROJECTILE_SIZE),
        Transform {
            translation: origin,
            rotation: transform.rotation,
            ..default()
        },
        Projectile {
            velocity: direction.truncate() * tuning.projectile_speed,
            remaining_seconds: 1.5,
        },
    ));
    player.attack_cooldown_remaining = 1.0 / tuning.shots_per_second;
}

fn move_projectiles(
    mut commands: Commands,
    time: Res<Time>,
    mut projectiles: Query<(Entity, &mut Projectile, &mut Transform)>,
) {
    let delta = time.delta_secs();
    for (entity, mut projectile, mut transform) in &mut projectiles {
        transform.translation += (projectile.velocity * delta).extend(0.0);
        projectile.remaining_seconds -= delta;
        if projectile.remaining_seconds <= 0.0
            || transform.translation.x.abs() > ROOM_HALF_SIZE.x
            || transform.translation.y.abs() > ROOM_HALF_SIZE.y
        {
            commands.entity(entity).despawn();
        }
    }
}

fn hit_target_dummies(
    mut commands: Commands,
    mut stats: ResMut<SandboxStats>,
    projectiles: Query<(Entity, &Transform), With<Projectile>>,
    mut dummies: Query<(&mut TargetDummy, &Transform, &mut Sprite)>,
) {
    for (projectile_entity, projectile_transform) in &projectiles {
        for (mut dummy, dummy_transform, mut sprite) in &mut dummies {
            if overlaps(
                projectile_transform.translation.truncate(),
                PROJECTILE_SIZE,
                dummy_transform.translation.truncate(),
                DUMMY_SIZE,
            ) {
                commands.entity(projectile_entity).despawn();
                stats.hits = stats.hits.saturating_add(1);
                dummy.health = dummy.health.saturating_sub(1);
                if dummy.health == 0 {
                    dummy.health = 3;
                    sprite.color = Color::srgb(0.95, 0.35, 0.45);
                } else {
                    sprite.color = Color::srgb(1.0, 0.65, 0.7);
                }
                break;
            }
        }
    }
}

fn overlaps(first: Vec2, first_size: Vec2, second: Vec2, second_size: Vec2) -> bool {
    let distance = (first - second).abs();
    distance.x <= (first_size.x + second_size.x) / 2.0
        && distance.y <= (first_size.y + second_size.y) / 2.0
}

fn cursor_to_world(cursor: Vec2, window_size: Vec2) -> Vec2 {
    Vec2::new(
        cursor.x - window_size.x / 2.0,
        window_size.y / 2.0 - cursor.y,
    )
}

fn update_readout(
    tuning: Res<FeelTuning>,
    stats: Res<SandboxStats>,
    mut readouts: Query<&mut Text, With<TuningReadout>>,
) {
    let Ok(mut readout) = readouts.single_mut() else {
        return;
    };
    **readout = format!(
        "FEEL SANDBOX — nothing here is canon\n\
         WASD move · mouse aim/fire · Space dash · R reset\n\
         ↑/↓ move speed · ←/→ dash multiplier · PgUp/PgDn projectile speed\n\n\
         move speed: {:.0}\n\
         dash multiplier: {:.2}x\n\
         dash duration: {:.0} ms\n\
         dash cooldown: {:.2} s\n\
         projectile speed: {:.0}\n\
         hits: {}",
        tuning.player_speed,
        tuning.dash_multiplier,
        tuning.dash_duration * 1_000.0,
        tuning.dash_cooldown,
        tuning.projectile_speed,
        stats.hits,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuning_values_remain_playable_and_bounded() {
        let mut tuning = FeelTuning::default();
        tuning.adjust_speed(-10_000.0);
        tuning.adjust_dash(100.0);
        tuning.adjust_projectile_speed(-10_000.0);

        assert_eq!(tuning.player_speed, 100.0);
        assert_eq!(tuning.dash_multiplier, 8.0);
        assert_eq!(tuning.projectile_speed, 200.0);
    }

    #[test]
    fn collisions_include_touching_edges() {
        assert!(overlaps(
            Vec2::ZERO,
            Vec2::splat(10.0),
            Vec2::new(10.0, 0.0),
            Vec2::splat(10.0),
        ));
        assert!(!overlaps(
            Vec2::ZERO,
            Vec2::splat(10.0),
            Vec2::new(10.1, 0.0),
            Vec2::splat(10.0),
        ));
    }

    #[test]
    fn cursor_coordinates_are_centered_and_y_up() {
        assert_eq!(
            cursor_to_world(Vec2::new(640.0, 360.0), Vec2::new(1280.0, 720.0)),
            Vec2::ZERO,
        );
        assert_eq!(
            cursor_to_world(Vec2::ZERO, Vec2::new(1280.0, 720.0)),
            Vec2::new(-640.0, 360.0),
        );
    }
}
