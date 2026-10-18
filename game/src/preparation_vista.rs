//! A view beyond the Center, never a playable room. Three cached pixel canvases
//! supply the depth; a small persistent rig supplies glass and distant routines.
use super::*;
use crate::{
    audio::CenterSound,
    center_spectacle::{Showcase, SpectacleView},
    connection::ConnectionStage,
    connection_presentation::quiet,
};
use bevy::{
    asset::RenderAssetUsages,
    image::ImageSampler,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};

const WIDTH: usize = 256;
const HEIGHT: usize = 32;
const SCALE: f32 = 4.0;
const CENTER: Vec2 = Vec2::new(0.0, 212.0);
const REVEAL_SECONDS: f32 = 3.6;
const ROUTINE_PERIOD: f32 = 12.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct VistaDirector {
    previous: Option<ConnectionStage>,
    exposed: bool,
    remaining: f32,
    hint: f32,
    phase: f32,
}

impl VistaDirector {
    pub(super) fn rehearse(&mut self) {
        self.exposed = true;
        self.remaining = REVEAL_SECONDS;
        self.phase = 0.0;
    }
    pub(super) fn observe(&mut self, stage: ConnectionStage, delta: f32) -> Vec<CenterSound> {
        let Some(previous) = self.previous.replace(stage) else {
            self.exposed = quiet(stage);
            return Vec::new();
        };
        if matches!(stage, ConnectionStage::Meeting | ConnectionStage::Complete) {
            self.exposed = true;
            self.remaining = 0.0;
        } else if previous == ConnectionStage::Readiness && stage == ConnectionStage::Approach {
            self.rehearse();
            return Vec::new();
        }
        let before = self.remaining;
        self.remaining = (self.remaining - delta).max(0.0);
        self.hint = (self.hint - delta).max(0.0);
        if stage != previous
            && matches!(
                stage,
                ConnectionStage::Diverted
                    | ConnectionStage::Detour
                    | ConnectionStage::Support
                    | ConnectionStage::Readiness
            )
        {
            self.hint = 0.8;
        }
        if self.exposed && self.remaining == 0.0 {
            self.phase = (self.phase + delta).rem_euclid(ROUTINE_PERIOD);
        }
        let mut cues = Vec::new();
        if !matches!(stage, ConnectionStage::Meeting | ConnectionStage::Complete) {
            for (threshold, cue) in [
                (3.2, CenterSound::VistaPane),
                (0.4, CenterSound::VistaDistance),
            ] {
                if before > threshold && self.remaining <= threshold {
                    cues.push(cue);
                }
            }
        }
        cues
    }
    fn progress(&self) -> f32 {
        if self.exposed {
            1.0 - self.remaining / REVEAL_SECONDS
        } else {
            0.0
        }
    }
    fn glass_alpha(&self, pane: u8, reduced: bool) -> f32 {
        if !self.exposed {
            return if self.hint > 0.0 && pane == 1 {
                0.85
            } else {
                0.97
            };
        }
        let progress = self.progress();
        if reduced {
            return if progress < 0.45 {
                0.97
            } else if progress < 0.85 {
                0.55
            } else {
                0.03
            };
        }
        // Broad panes clear from the gate outward, in five quiet pixel-art steps.
        let order = match pane {
            2 => 0.0,
            1 => 1.0,
            3 => 2.0,
            _ => 3.0,
        };
        let clearing = ((progress - 0.12 - order * 0.14) / 0.3).clamp(0.0, 1.0);
        0.97 - (clearing * 5.0).floor() / 5.0 * 0.94
    }
    fn layer_alpha(&self, layer: u8) -> f32 {
        if !self.exposed {
            return if self.hint > 0.0 { 0.7 } else { 0.35 };
        }
        let start = match layer {
            0 => 0.4,
            1 => 0.25,
            _ => 0.1,
        };
        0.3 + ((self.progress() - start) / 0.4).clamp(0.0, 1.0) * 0.7
    }
    fn routine(&self, index: u8, reduced: bool) -> f32 {
        if !self.exposed || self.remaining > 0.0 || reduced {
            return 0.0;
        }
        let slot = (self.phase / 4.0).floor() as u8;
        let local = self.phase % 4.0;
        if slot != index || local >= 1.6 {
            return 0.0;
        }
        (1.0 - (local / 0.8 - 1.0).abs()).max(0.0)
    }
    fn preview(beat: Showcase, elapsed: f32) -> Option<Self> {
        use Showcase::*;
        let (exposed, at, hint) = match beat {
            VistaConcealed => (false, 0.0, 0.0),
            VistaHint => (false, 0.0, (0.8 - elapsed).max(0.0)),
            VistaStart => (true, elapsed, 0.0),
            VistaPartial | VistaReduced => (true, 1.8 + elapsed, 0.0),
            VistaFull => (true, 3.6 + elapsed, 0.0),
            VistaAftermath | Settled => (true, 6.0 + elapsed, 0.0),
            Shutdown | Interrupted => (true, 0.2 + elapsed, 0.0),
            _ => return None,
        };
        Some(Self {
            exposed,
            remaining: if exposed {
                (REVEAL_SECONDS - at).max(0.0)
            } else {
                0.0
            },
            hint,
            phase: (at - REVEAL_SECONDS).max(0.0).rem_euclid(ROUTINE_PERIOD),
            ..default()
        })
    }
}

// One transparent entry and eight deliberate, subdued facility colors.
const PALETTE: [[u8; 4]; 9] = [
    [0, 0, 0, 0],
    [22, 31, 31, 255],
    [34, 43, 42, 255],
    [48, 56, 51, 255],
    [60, 43, 65, 255],
    [91, 57, 67, 255],
    [128, 131, 107, 255],
    [160, 151, 113, 255],
    [77, 86, 72, 255],
];

struct Canvas(Vec<u8>);
impl Canvas {
    fn new() -> Self {
        Self(vec![0; WIDTH * HEIGHT * 4])
    }
    fn rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: usize) {
        for py in y.max(0)..(y + height).min(HEIGHT as i32) {
            for px in x.max(0)..(x + width).min(WIDTH as i32) {
                let offset = (py as usize * WIDTH + px as usize) * 4;
                self.0[offset..offset + 4].copy_from_slice(&PALETTE[color]);
            }
        }
    }
    fn chair(&mut self, x: i32, y: i32, size: i32) {
        self.rect(x, y, size + 1, 1, 6);
        self.rect(x, y + 1, size + 1, size, 4);
        self.rect(x, y + size + 1, 1, 1, 2);
        self.rect(x + size, y + size + 1, 1, 1, 2);
    }
}

fn canvas(layer: usize) -> Vec<u8> {
    let mut image = Canvas::new();
    match layer {
        0 => {
            image.rect(0, 0, WIDTH as i32, HEIGHT as i32, 1);
            // A continuous floor and colossal upper truss establish a common space.
            image.rect(0, 5, WIDTH as i32, 27, 2);
            for x in (0..256).step_by(32) {
                image.rect(x, 0, 2, 10, 4);
                image.rect(x + 2, 1, 2, 5, 5);
                image.rect(x, 3, 30, 1, 3);
            }
            for x in (5..248).step_by(9) {
                image.rect(x, 6, 5, 1, 3);
                image.chair(x, 8, 1);
                image.chair(x + 4, 8, 1);
                image.rect(x + 2, 5, 1, 1, 6);
            }
            // Sparse rising floor lanes converge toward the center horizon.
            for start in (0..256).step_by(24) {
                for y in 10..32 {
                    let x = 128 + (start - 128) * (y - 4) / 28;
                    image.rect(x, y, 1, 1, 3);
                }
            }
        }
        1 => {
            for (index, x) in (5..246).step_by(18).enumerate() {
                image.rect(x - 2, 13, 13, 1, 3);
                image.rect(x - 2, 13, 1, 9, 4);
                image.rect(x + 10, 13, 1, 9, 4);
                image.chair(x, 17, 1);
                image.chair(x + 5, 17, 1);
                image.rect(x + 3, 12, 2, 1, 6);
                if index % 3 == 0 {
                    image.rect(x - 1, 14, 2, 2, 5);
                }
            }
        }
        _ => {
            for (index, x) in (8..245).step_by(24).enumerate() {
                image.rect(x - 4, 23, 17, 8, 3);
                image.rect(x - 3, 21, 2, 10, 4);
                image.rect(x + 11, 21, 2, 10, 4);
                image.rect(x - 3, 21, 16, 1, 6);
                image.rect(x - 1, 22, 2, 3, 5);
                image.rect(x + 9, 22, 2, 3, 5);
                image.chair(x, 25, 2);
                // The fifth near station has one genuinely movable empty chair.
                if index != 5 {
                    image.chair(x + 6, 25, 2);
                }
                image.rect(x + 4, 29, 1, 1, 7);
            }
            for x in [1, 85, 169, 253] {
                image.rect(x, 0, 2, 32, 1);
                image.rect(x + 2, 2, 1, 28, 4);
                for y in [3, 12, 21] {
                    image.rect(x, y, 4, 2, 5);
                }
            }
        }
    }
    image.0
}

#[derive(Resource)]
pub(super) struct VistaAssets {
    layers: [Handle<Image>; 3],
}

pub(super) fn initialize_vista(mut commands: Commands, mut images: ResMut<Assets<Image>>) {
    let layers = std::array::from_fn(|layer| {
        let mut image = Image::new_fill(
            Extent3d {
                width: WIDTH as u32,
                height: HEIGHT as u32,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &canvas(layer),
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.sampler = ImageSampler::nearest();
        images.add(image)
    });
    commands.insert_resource(VistaAssets { layers });
}

#[derive(Component)]
pub(super) struct VistaRoot;
#[derive(Component, Clone, Copy)]
pub(super) enum VistaPart {
    Layer(u8),
    Glass(u8),
    Stamp,
    Chair,
    Screen,
}
#[derive(Component)]
pub(super) struct VistaHome(Vec3);

fn pixel_position(x: f32, y: f32) -> Vec2 {
    CENTER + Vec2::new(x - WIDTH as f32 * 0.5, HEIGHT as f32 * 0.5 - y) * SCALE
}

pub(super) fn render_vista(
    mut commands: Commands,
    view: SpectacleView,
    assets: Res<VistaAssets>,
    roots: Query<Entity, With<VistaRoot>>,
    mut pieces: Query<(&VistaPart, &VistaHome, &mut Sprite, &mut Transform)>,
) {
    if view.run.connection.is_none()
        || !matches!(
            *view.clock.screen,
            GameScreen::Gameplay | GameScreen::Paused
        )
    {
        for entity in &roots {
            commands.entity(entity).despawn();
        }
        return;
    }
    let showcase = view.config.active(&view.lab);
    let sampled = showcase
        .and_then(|beat| VistaDirector::preview(beat, view.runtime.presentation.showcase_time));
    let director = sampled.as_ref().unwrap_or(&view.runtime.presentation.vista);
    let reduced = !view.clock.accessibility.flashes_enabled
        || showcase.is_some() && view.config.reduced
        || showcase == Some(Showcase::VistaReduced);
    if roots.is_empty() {
        commands
            .spawn((VistaRoot, Transform::default(), Visibility::Visible))
            .with_children(|parent| {
                for (index, handle) in assets.layers.iter().enumerate() {
                    let position = CENTER.extend(-0.61 + index as f32 * 0.01);
                    parent.spawn((
                        VistaPart::Layer(index as u8),
                        VistaHome(position),
                        Sprite {
                            image: handle.clone(),
                            custom_size: Some(Vec2::new(WIDTH as f32, HEIGHT as f32) * SCALE),
                            color: Color::srgba(1.0, 1.0, 1.0, director.layer_alpha(index as u8)),
                            ..default()
                        },
                        Transform::from_translation(position),
                    ));
                }
                // Three small, empty-station routines, drawn on the same four-pixel grid.
                for (part, position, size, color) in [
                    (
                        VistaPart::Stamp,
                        pixel_position(36.0, 22.0),
                        Vec2::new(8.0, 4.0),
                        Color::srgb(0.50, 0.51, 0.42),
                    ),
                    (
                        VistaPart::Chair,
                        pixel_position(135.5, 25.5),
                        Vec2::new(12.0, 4.0),
                        Color::srgb(0.50, 0.51, 0.42),
                    ),
                    (
                        VistaPart::Chair,
                        pixel_position(135.5, 27.0),
                        Vec2::new(12.0, 8.0),
                        Color::srgb(0.24, 0.17, 0.25),
                    ),
                    (
                        VistaPart::Chair,
                        pixel_position(134.5, 28.5),
                        Vec2::splat(4.0),
                        Color::srgb(0.13, 0.17, 0.16),
                    ),
                    (
                        VistaPart::Chair,
                        pixel_position(136.5, 28.5),
                        Vec2::splat(4.0),
                        Color::srgb(0.13, 0.17, 0.16),
                    ),
                    (
                        VistaPart::Screen,
                        pixel_position(205.0, 26.0),
                        Vec2::new(4.0, 24.0),
                        Color::srgb(0.36, 0.39, 0.32),
                    ),
                ] {
                    let position = position.extend(-0.575);
                    parent.spawn((
                        part,
                        VistaHome(position),
                        Sprite::from_color(color, size),
                        Transform::from_translation(position),
                    ));
                }
                for index in 0..4 {
                    let position =
                        Vec2::new(-384.0 + f32::from(index) * 256.0, CENTER.y).extend(-0.55);
                    parent.spawn((
                        VistaPart::Glass(index),
                        VistaHome(position),
                        Sprite::from_color(
                            Color::srgba(0.40, 0.48, 0.44, director.glass_alpha(index, reduced)),
                            Vec2::new(256.0, 128.0),
                        ),
                        Transform::from_translation(position),
                    ));
                }
                // Heavy sill, upper lintel, mullions and restrained glass highlights.
                for (position, size, color) in [
                    (
                        Vec2::new(0.0, 284.0),
                        Vec2::new(1056.0, 16.0),
                        Color::srgb(0.19, 0.24, 0.23),
                    ),
                    (
                        Vec2::new(0.0, 140.0),
                        Vec2::new(1056.0, 16.0),
                        Color::srgb(0.22, 0.27, 0.25),
                    ),
                    (
                        Vec2::new(0.0, 148.0),
                        Vec2::new(1040.0, 4.0),
                        Color::srgb(0.55, 0.57, 0.46),
                    ),
                    (
                        Vec2::new(-520.0, 212.0),
                        Vec2::new(16.0, 144.0),
                        Color::srgb(0.19, 0.24, 0.23),
                    ),
                    (
                        Vec2::new(520.0, 212.0),
                        Vec2::new(16.0, 144.0),
                        Color::srgb(0.19, 0.24, 0.23),
                    ),
                ] {
                    parent.spawn((
                        Sprite::from_color(color, size),
                        Transform::from_translation(position.extend(-0.52)),
                    ));
                }
                for x in [-256.0, 0.0, 256.0] {
                    parent.spawn((
                        Sprite::from_color(Color::srgb(0.20, 0.27, 0.25), Vec2::new(8.0, 128.0)),
                        Transform::from_xyz(x, 212.0, -0.52),
                    ));
                }
                for x in [-480.0, -224.0, 32.0, 288.0] {
                    parent.spawn((
                        Sprite::from_color(
                            Color::srgba(0.67, 0.72, 0.62, 0.10),
                            Vec2::new(80.0, 4.0),
                        ),
                        Transform::from_xyz(x, 268.0, -0.54),
                    ));
                }
            });
    }
    for (part, home, mut sprite, mut transform) in &mut pieces {
        transform.translation = home.0;
        match *part {
            VistaPart::Layer(layer) => {
                sprite.color = Color::srgba(1.0, 1.0, 1.0, director.layer_alpha(layer))
            }
            VistaPart::Glass(pane) => {
                sprite.color = Color::srgba(0.40, 0.48, 0.44, director.glass_alpha(pane, reduced))
            }
            VistaPart::Stamp => {
                transform.translation.y -= (director.routine(0, reduced) * 2.0).round() * SCALE
            }
            VistaPart::Chair => {
                transform.translation.x += (director.routine(1, reduced) * 2.0).round() * SCALE
            }
            VistaPart::Screen => {
                sprite.custom_size = Some(Vec2::new(
                    4.0 + (director.routine(2, reduced) * 9.0).round() * SCALE,
                    24.0,
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_committed_side_door_starts_the_reveal_and_sounds_cross_once() {
        let mut vista = VistaDirector::default();
        assert!(vista.observe(ConnectionStage::Readiness, 0.0).is_empty());
        // Pending clearance and arbitrary numbers of inspections leave the stage unchanged.
        for _ in 0..100 {
            assert!(vista.observe(ConnectionStage::Readiness, 0.1).is_empty());
        }
        assert_eq!(vista.progress(), 0.0);
        assert!(vista.observe(ConnectionStage::Approach, 0.0).is_empty());
        assert_eq!(vista.remaining, REVEAL_SECONDS);
        assert_eq!(
            vista.observe(ConnectionStage::Approach, 0.5),
            vec![CenterSound::VistaPane]
        );
        assert_eq!(
            vista.observe(ConnectionStage::Approach, 4.0),
            vec![CenterSound::VistaDistance]
        );
        assert_eq!(vista.progress(), 1.0);
        for _ in 0..100 {
            assert!(vista.observe(ConnectionStage::Approach, 0.1).is_empty());
        }
        let mut wrong_transition = VistaDirector::default();
        wrong_transition.observe(ConnectionStage::Support, 0.0);
        wrong_transition.observe(ConnectionStage::Approach, 0.0);
        assert!(!wrong_transition.exposed);
    }

    #[test]
    fn restart_and_early_completion_adopt_the_silent_aftermath() {
        for stage in [ConnectionStage::Approach, ConnectionStage::Complete] {
            let mut vista = VistaDirector::default();
            assert!(vista.observe(stage, 0.0).is_empty());
            assert_eq!(vista.progress(), 1.0);
            assert!(vista.observe(stage, 0.1).is_empty());
        }
        let mut vista = VistaDirector::default();
        vista.observe(ConnectionStage::Readiness, 0.0);
        vista.observe(ConnectionStage::Approach, 0.0);
        assert!(vista.observe(ConnectionStage::Complete, 10.0).is_empty());
        assert_eq!(vista.progress(), 1.0);
    }

    #[test]
    fn panes_clear_monotonically_and_low_motion_has_three_stable_states() {
        let mut vista = VistaDirector::default();
        vista.rehearse();
        let mut previous = [1.0; 4];
        let mut reduced_states = Vec::new();
        for step in 0..=100 {
            vista.remaining = REVEAL_SECONDS * (1.0 - step as f32 / 100.0);
            for pane in 0..4 {
                let alpha = vista.glass_alpha(pane, false);
                assert!((0.0..=1.0).contains(&alpha));
                assert!(alpha <= previous[pane as usize]);
                previous[pane as usize] = alpha;
                assert_eq!(vista.glass_alpha(pane, true), vista.glass_alpha(0, true));
            }
            let alpha = vista.glass_alpha(0, true);
            if !reduced_states.contains(&alpha) {
                reduced_states.push(alpha);
            }
        }
        assert_eq!(reduced_states, vec![0.97, 0.55, 0.03]);
        assert!(previous.iter().all(|alpha| *alpha < 0.04));
    }

    #[test]
    fn distant_routines_remain_bounded_and_never_run_more_than_one_at_once() {
        let mut vista = VistaDirector::default();
        vista.observe(ConnectionStage::Approach, 0.0);
        let mut observed = [false; 3];
        for _ in 0..100_000 {
            assert!(vista.observe(ConnectionStage::Approach, 0.13).is_empty());
            assert!((0.0..ROUTINE_PERIOD).contains(&vista.phase));
            let mut active = 0;
            for index in 0..3 {
                let movement = vista.routine(index, false);
                assert!((0.0..=1.0).contains(&movement));
                if movement > 0.0 {
                    observed[index as usize] = true;
                    active += 1;
                }
                assert_eq!(vista.routine(index, true), 0.0);
            }
            assert!(active <= 1);
        }
        assert!(observed.into_iter().all(|seen| seen));
    }

    fn app() -> App {
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(100));
        app.insert_resource(time)
            .init_resource::<Assets<Image>>()
            .init_resource::<RunWorld>()
            .init_resource::<connection::ConnectionRuntime>()
            .init_resource::<GameDialogue>()
            .init_resource::<HitStop>()
            .init_resource::<CombatLab>()
            .init_resource::<center_spectacle::ShowcaseConfig>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<ButtonInput<KeyCode>>()
            .insert_resource(GameScreen::Gameplay)
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(Startup, initialize_vista)
            .add_systems(
                Update,
                (connection_presentation::update_presentation, render_vista).chain(),
            );
        app
    }

    #[test]
    fn cached_canvases_and_persistent_rig_survive_stages_without_gameplay_writes() {
        let mut app = app();
        let mut entities = app.world_mut().query_filtered::<Entity, With<Transform>>();
        let mut ids = Vec::new();
        for stage in ConnectionStage::ALL {
            connection::prepare_preview(&mut app.world_mut().resource_mut::<RunWorld>(), stage);
            let original = app.world().resource::<RunWorld>().0.clone();
            app.update();
            app.update();
            assert_eq!(app.world().resource::<Assets<Image>>().len(), 3);
            assert_eq!(app.world().resource::<RunWorld>().0, original);
            let current = entities.iter(app.world()).collect::<Vec<_>>();
            assert!(current.len() < 36);
            if ids.is_empty() {
                ids = current;
            } else {
                assert_eq!(ids, current);
            }
        }
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Title;
        app.update();
        assert_eq!(entities.iter(app.world()).count(), 0);
        assert_eq!(app.world().resource::<Assets<Image>>().len(), 3);
        for layer in 0..3 {
            let pixels = canvas(layer);
            assert_eq!(pixels.len(), WIDTH * HEIGHT * 4);
            assert!(
                pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|pixel| PALETTE.iter().any(|color| pixel == color))
            );
        }
    }

    #[test]
    fn pause_hitstop_and_restored_snapshot_preserve_reveal_and_routine_clocks() {
        let mut app = app();
        connection::prepare_preview(
            &mut app.world_mut().resource_mut::<RunWorld>(),
            ConnectionStage::Readiness,
        );
        app.update();
        app.world_mut()
            .resource_mut::<RunWorld>()
            .advance_connection(ConnectionStage::Readiness);
        app.update();
        app.update();
        let snapshot = app
            .world()
            .resource::<connection::ConnectionRuntime>()
            .clone();
        assert!(snapshot.presentation.vista.remaining > 0.0);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(
            *app.world().resource::<connection::ConnectionRuntime>(),
            snapshot
        );
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        app.world_mut().resource_mut::<HitStop>().remaining = 1.0;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(
            *app.world().resource::<connection::ConnectionRuntime>(),
            snapshot
        );
        app.world_mut().resource_mut::<HitStop>().remaining = 0.0;
        for _ in 0..40 {
            app.update();
        }
        assert_eq!(
            app.world()
                .resource::<connection::ConnectionRuntime>()
                .presentation
                .vista
                .progress(),
            1.0
        );
        *app.world_mut()
            .resource_mut::<connection::ConnectionRuntime>() = snapshot.clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        app.update();
        assert_eq!(
            *app.world().resource::<connection::ConnectionRuntime>(),
            snapshot
        );
    }

    #[test]
    fn every_inspection_state_can_leave_and_near_chairs_are_outside_the_vista() {
        for inspections in 0..=3 {
            let mut app = app();
            connection::prepare_preview(
                &mut app.world_mut().resource_mut::<RunWorld>(),
                ConnectionStage::Readiness,
            );
            app.world_mut()
                .resource_mut::<RunWorld>()
                .connection_progress
                .inspections = inspections;
            app.update();
            assert!(
                app.world_mut()
                    .resource_mut::<RunWorld>()
                    .advance_connection(ConnectionStage::Readiness)
            );
            app.update();
            assert_eq!(
                app.world()
                    .resource::<connection::ConnectionRuntime>()
                    .presentation
                    .vista
                    .remaining,
                REVEAL_SECONDS
            );
        }
        assert!(connection::EMPTY_CHAIR.y + 28.0 < CENTER.y - HEIGHT as f32 * SCALE * 0.5);
        for beat in [
            Showcase::VistaConcealed,
            Showcase::VistaHint,
            Showcase::VistaStart,
            Showcase::VistaPartial,
            Showcase::VistaFull,
            Showcase::VistaAftermath,
            Showcase::VistaReduced,
        ] {
            assert!(VistaDirector::preview(beat, 0.0).is_some());
        }
    }
}
