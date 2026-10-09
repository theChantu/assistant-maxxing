use bevy::{
    asset::{embedded_asset, load_embedded_asset},
    prelude::*,
};

const PIXEL_CANVAS_SIZE: Vec2 = Vec2::new(16.0, 20.0);
const BOSS_PIXEL_CANVAS_SIZE: Vec2 = Vec2::new(32.0, 32.0);
const DISPLAY_SCALE: f32 = 3.0;
const DISPLAY_SIZE: Vec2 = Vec2::new(
    PIXEL_CANVAS_SIZE.x * DISPLAY_SCALE,
    PIXEL_CANVAS_SIZE.y * DISPLAY_SCALE,
);

pub(crate) struct CharacterVisualPlugin;

impl Plugin for CharacterVisualPlugin {
    fn build(&self, app: &mut App) {
        embedded_asset!(app, "src", "character_art/player_a.png");
        embedded_asset!(app, "src", "character_art/lunger_a.png");
        embedded_asset!(app, "src", "character_art/coward_a.png");
        embedded_asset!(app, "src", "character_art/goon_king_a.png");
        app.add_systems(Startup, initialize_character_fixtures)
            .add_systems(
                Update,
                (toggle_character_fixtures, animate_character_fixtures),
            );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CharacterFixtureKind {
    Player,
    Lunger,
    Coward,
    GoonKing,
}

impl CharacterFixtureKind {
    const ALL: [Self; 4] = [Self::Player, Self::Lunger, Self::Coward, Self::GoonKing];

    const fn index(self) -> usize {
        match self {
            Self::Player => 0,
            Self::Lunger => 1,
            Self::Coward => 2,
            Self::GoonKing => 3,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Player => "PLAYER A",
            Self::Lunger => "LUNGER A",
            Self::Coward => "COWARD A · FLASHER",
            Self::GoonKing => "THE GOON KING A",
        }
    }

    const fn position(self) -> Vec2 {
        match self {
            Self::Player => Vec2::new(-150.0, 90.0),
            Self::Lunger => Vec2::new(0.0, 90.0),
            Self::Coward => Vec2::new(150.0, 90.0),
            Self::GoonKing => Vec2::new(0.0, -70.0),
        }
    }

    const fn display_size(self) -> Vec2 {
        match self {
            Self::Player | Self::Lunger | Self::Coward => DISPLAY_SIZE,
            Self::GoonKing => Vec2::new(
                BOSS_PIXEL_CANVAS_SIZE.x * DISPLAY_SCALE,
                BOSS_PIXEL_CANVAS_SIZE.y * DISPLAY_SCALE,
            ),
        }
    }

    const fn label_offset(self) -> f32 {
        match self {
            Self::Player | Self::Lunger | Self::Coward => -42.0,
            Self::GoonKing => -62.0,
        }
    }
}

#[derive(Resource)]
struct CharacterFixtureLibrary {
    textures: Vec<Handle<Image>>,
}

#[derive(Component)]
struct CharacterFixture {
    kind: CharacterFixtureKind,
    base_position: Vec2,
}

fn initialize_character_fixtures(mut commands: Commands, asset_server: Res<AssetServer>) {
    commands.insert_resource(CharacterFixtureLibrary {
        textures: vec![
            load_embedded_asset!(asset_server.as_ref(), "character_art/player_a.png"),
            load_embedded_asset!(asset_server.as_ref(), "character_art/lunger_a.png"),
            load_embedded_asset!(asset_server.as_ref(), "character_art/coward_a.png"),
            load_embedded_asset!(asset_server.as_ref(), "character_art/goon_king_a.png"),
        ],
    });
}

fn toggle_character_fixtures(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    library: Res<CharacterFixtureLibrary>,
    fixtures: Query<Entity, With<CharacterFixture>>,
) {
    if !keys.just_pressed(KeyCode::F2) {
        return;
    }

    if fixtures.is_empty() {
        for kind in CharacterFixtureKind::ALL {
            let position = kind.position();
            let mut sprite = Sprite::from_image(
                library
                    .textures
                    .get(kind.index())
                    .expect("every character fixture has a texture")
                    .clone(),
            );
            sprite.custom_size = Some(kind.display_size());
            commands
                .spawn((
                    sprite,
                    Transform::from_translation(position.extend(6.0)),
                    CharacterFixture {
                        kind,
                        base_position: position,
                    },
                ))
                .with_children(|parent| {
                    parent.spawn((
                        Text2d::new(kind.label()),
                        TextColor(Color::WHITE),
                        Transform::from_xyz(0.0, kind.label_offset(), 0.5)
                            .with_scale(Vec3::splat(0.55)),
                    ));
                });
        }
    } else {
        for entity in &fixtures {
            commands.entity(entity).despawn();
        }
    }
}

fn animate_character_fixtures(
    time: Res<Time>,
    mut fixtures: Query<(&CharacterFixture, &mut Transform)>,
) {
    let tick = (time.elapsed_secs() * 4.0).floor() as u32;
    for (fixture, mut transform) in &mut fixtures {
        let pose = fixture_pose(fixture.kind, tick);
        transform.translation.x = fixture.base_position.x + pose.offset.x;
        transform.translation.y = fixture.base_position.y + pose.offset.y;
        transform.rotation = Quat::from_rotation_z(pose.rotation);
        transform.scale = pose.scale.extend(1.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FixturePose {
    offset: Vec2,
    rotation: f32,
    scale: Vec2,
}

fn fixture_pose(kind: CharacterFixtureKind, tick: u32) -> FixturePose {
    let frame = (tick + kind.index() as u32) % 4;
    let lifted = matches!(frame, 1 | 2);
    let lean = match (kind, frame) {
        (CharacterFixtureKind::Lunger, 1) => -0.045,
        (CharacterFixtureKind::Lunger, 2) => 0.045,
        (CharacterFixtureKind::Coward, 1) => 0.025,
        (CharacterFixtureKind::Coward, 2) => -0.025,
        (CharacterFixtureKind::GoonKing, 1) => -0.02,
        (CharacterFixtureKind::GoonKing, 2) => 0.02,
        _ => 0.0,
    };
    let squash = if frame == 2 { 0.04 } else { 0.0 };
    FixturePose {
        offset: Vec2::new(0.0, if lifted { 2.0 } else { 0.0 }),
        rotation: lean,
        scale: Vec2::new(1.0 + squash, 1.0 - squash),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn character_canvas_uses_exact_integer_scaling() {
        assert_eq!(DISPLAY_SIZE, PIXEL_CANVAS_SIZE * DISPLAY_SCALE);
        assert_eq!(
            CharacterFixtureKind::GoonKing.display_size(),
            BOSS_PIXEL_CANVAS_SIZE * DISPLAY_SCALE
        );
        assert_eq!(DISPLAY_SCALE.fract(), 0.0);
    }

    #[test]
    fn fixture_motion_is_periodic_and_bounded() {
        for kind in CharacterFixtureKind::ALL {
            for tick in 0..4 {
                let pose = fixture_pose(kind, tick);
                assert_eq!(pose, fixture_pose(kind, tick + 4));
                assert!(pose.offset.abs().max_element() <= 2.0);
                assert!(pose.rotation.abs() <= 0.05);
                assert!(pose.scale.min_element() >= 0.95);
                assert!(pose.scale.max_element() <= 1.05);
            }
        }
    }
}
