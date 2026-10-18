use super::*;
use crate::connection::{ConnectionRuntime, ConnectionStage};

pub(super) const ORIGIN: Vec2 = Vec2::new(-184.0, 0.0);
const HALF_WIDTH: f32 = 48.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutomaticTrainer {
    Dormant(u16),
    Warning(u16),
    Recovery(u16),
    Parked,
}
impl Default for AutomaticTrainer {
    fn default() -> Self {
        Self::Dormant(180)
    }
}

impl AutomaticTrainer {
    /// One fixed 60 Hz step. The pulse only occurs on a warning edge.
    pub(super) fn tick(&mut self, active: bool) -> bool {
        if !active {
            *self = Self::Parked;
            return false;
        }
        match *self {
            Self::Dormant(1) => *self = Self::Warning(60),
            Self::Dormant(left) => *self = Self::Dormant(left.saturating_sub(1)),
            Self::Warning(1) => {
                *self = Self::Recovery(240);
                return true;
            }
            Self::Warning(left) => *self = Self::Warning(left.saturating_sub(1)),
            Self::Recovery(1) => *self = Self::default(),
            Self::Recovery(left) => *self = Self::Recovery(left.saturating_sub(1)),
            Self::Parked => *self = Self::default(),
        }
        false
    }
    pub(super) fn label(self) -> String {
        match self {
            Self::Dormant(left) => format!("AUTOMATIC ASSISTANCE\nBEGINS IN {}", left.div_ceil(60)),
            Self::Warning(_) => "ASSISTANCE WILL BEGIN SHORTLY.\nSTAND CLEAR".to_owned(),
            Self::Recovery(left) => {
                format!("AUTOMATIC ASSISTANCE\nRESETTING {}", left.div_ceil(60))
            }
            Self::Parked => "AUTOMATIC ASSISTANCE\nPARKED".to_owned(),
        }
    }
}

pub(super) fn reach(obstacles: &[RoomObstacle]) -> f32 {
    let mut distance: f32 = 336.0;
    for obstacle in obstacles {
        if obstacle.center.y.abs() > obstacle.size.y * 0.5 + HALF_WIDTH {
            continue;
        }
        let near = ORIGIN.x - (obstacle.center.x + obstacle.size.x * 0.5);
        let far = ORIGIN.x - (obstacle.center.x - obstacle.size.x * 0.5);
        if far > 0.0 {
            distance = distance.min(near.max(0.0));
        }
    }
    distance
}
fn contains(position: Vec2, reach: f32) -> bool {
    let offset = position - ORIGIN;
    (0.0..=reach).contains(&-offset.x) && offset.y.abs() <= HALF_WIDTH
}

pub(super) fn tick_automatic_trainer(
    run: Res<RunWorld>,
    mut runtime: ResMut<ConnectionRuntime>,
    obstacles: Query<&RoomObstacle>,
    mut players: Query<(&mut Player, &Transform)>,
    mut enemies: Query<(&mut TestEnemy, &Transform)>,
    mut audio: ResMut<AudioCueQueue>,
) {
    let active = run.phase == RunPhase::ConnectionCenter
        && run.connection == Some(ConnectionStage::Diverted)
        && !run.connection_progress.clear(ConnectionStage::Diverted);
    let previous = runtime.automatic;
    let pulse = runtime.automatic.tick(active);
    if matches!(previous, AutomaticTrainer::Dormant(_))
        && matches!(runtime.automatic, AutomaticTrainer::Warning(_))
    {
        audio.emit(
            AudioCue::Center(crate::audio::CenterSound::TrainerWarning),
            0xa070,
        );
    }
    if !pulse {
        return;
    }
    audio.emit(
        AudioCue::Center(crate::audio::CenterSound::TrainerPulse),
        0xa071,
    );
    let distance = reach(&obstacles.iter().copied().collect::<Vec<_>>());
    for (mut player, transform) in &mut players {
        if player.dash_remaining <= 0.0 && contains(transform.translation.truncate(), distance) {
            player.knockback = -Vec2::X * trainer::PLAYER_IMPULSE;
        }
    }
    for (mut enemy, transform) in &mut enemies {
        if enemy.health > 0
            && trainer::eligible(enemy.brain.archetype())
            && contains(transform.translation.truncate(), distance)
        {
            trainer::shove_enemy(&mut enemy, -Vec2::X);
        }
    }
}

#[derive(Component)]
pub(super) struct AutomaticArt;

#[derive(Component)]
pub(super) enum AutomaticPart {
    Piston,
    Lamp,
    Lane { along: f32, edge: bool },
    Label,
}

fn extension(clock: AutomaticTrainer, reduced: bool) -> f32 {
    if reduced {
        return 4.0;
    }
    match clock {
        AutomaticTrainer::Dormant(left) => (f32::from(left) / 180.0 * 2.0).ceil() * 4.0,
        AutomaticTrainer::Warning(_) | AutomaticTrainer::Parked => 0.0,
        AutomaticTrainer::Recovery(left) => (f32::from(left) / 240.0 * 5.0).ceil() * 4.0,
    }
}

type AutomaticParts<'w, 's> = Query<
    'w,
    's,
    (
        &'static AutomaticPart,
        &'static mut Transform,
        Option<&'static mut Sprite>,
        Option<&'static mut Text2d>,
        Option<&'static mut TextColor>,
        &'static mut Visibility,
    ),
>;

#[derive(SystemParam)]
pub(super) struct AutomaticView<'w> {
    run: Res<'w, RunWorld>,
    runtime: Res<'w, ConnectionRuntime>,
    screen: Res<'w, GameScreen>,
    accessibility: Res<'w, AccessibilitySettings>,
    config: Res<'w, crate::center_spectacle::ShowcaseConfig>,
    lab: Res<'w, CombatLab>,
}

pub(super) fn render_automatic_trainer(
    mut commands: Commands,
    view: AutomaticView,
    roots: Query<Entity, With<AutomaticArt>>,
    mut parts: AutomaticParts,
) {
    let AutomaticView {
        run,
        runtime,
        screen,
        accessibility,
        config,
        lab,
    } = view;
    let visible =
        run.connection.is_some() && matches!(*screen, GameScreen::Gameplay | GameScreen::Paused);
    let showcase = config.active(&lab);
    let clock = if let Some(automatic) =
        showcase.and_then(|beat| beat.trainer(runtime.presentation.showcase_time))
    {
        automatic
    } else if run.connection == Some(ConnectionStage::Diverted) && run.combat_active() {
        runtime.automatic
    } else {
        AutomaticTrainer::Parked
    };
    if !visible {
        for entity in &roots {
            commands.entity(entity).despawn();
        }
        return;
    }
    let gold = Color::srgb(0.95, 0.78, 0.25);
    let purple = Color::srgb(0.36, 0.28, 0.40);
    let reduced = !accessibility.flashes_enabled || showcase.is_some() && config.reduced;
    let distance = reach(&crate::connection::layout(run.connection.unwrap()));
    for (part, mut transform, sprite, text, color, mut visibility) in &mut parts {
        *visibility = Visibility::Visible;
        if let Some(mut text) = text {
            transform.translation.y = if clock == AutomaticTrainer::Parked {
                -68.0
            } else {
                68.0
            };
            let label = clock.label();
            if text.0 != label {
                text.0 = label;
            }
        }
        if let Some(mut color) = color {
            color.0 = if clock == AutomaticTrainer::Parked {
                Color::srgb(0.46, 0.48, 0.38)
            } else {
                gold
            };
        }
        let Some(mut sprite) = sprite else {
            continue;
        };
        match *part {
            AutomaticPart::Piston => {
                let amount = extension(clock, reduced);
                transform.translation.x = -164.0 - amount * 0.5;
                sprite.custom_size = Some(Vec2::new(8.0 + amount, 12.0));
            }
            AutomaticPart::Lamp => {
                sprite.color = if clock == AutomaticTrainer::Parked {
                    purple
                } else {
                    gold
                };
            }
            AutomaticPart::Lane { along, edge } => {
                if along > distance
                    || run
                        .connection
                        .is_some_and(crate::connection_presentation::quiet)
                {
                    *visibility = Visibility::Hidden;
                }
                let lit = match clock {
                    AutomaticTrainer::Warning(left) => {
                        reduced || along <= distance * (1.0 - f32::from(left) / 60.0)
                    }
                    AutomaticTrainer::Recovery(left) => left > 228,
                    _ => false,
                };
                sprite.color = if lit {
                    gold
                } else if edge {
                    Color::srgb(0.36, 0.41, 0.34)
                } else {
                    purple
                };
            }
            AutomaticPart::Label => {}
        }
    }
    if !roots.is_empty() {
        return;
    }
    let extension = extension(clock, reduced);
    commands
        .spawn((AutomaticArt, Transform::default(), Visibility::Visible))
        .with_children(|parent| {
            for (position, size, color) in [
                (Vec2::new(-160.0, 0.0), Vec2::new(24.0, 80.0), purple),
                (
                    Vec2::new(-164.0, 0.0),
                    Vec2::new(8.0, 32.0),
                    if clock == AutomaticTrainer::Parked {
                        purple
                    } else {
                        gold
                    },
                ),
                (
                    Vec2::new(-164.0 - extension * 0.5, -28.0),
                    Vec2::new(8.0 + extension, 12.0),
                    Color::srgb(0.74, 0.44, 0.46),
                ),
                (
                    Vec2::new(-164.0 - extension * 0.5, 28.0),
                    Vec2::new(8.0 + extension, 12.0),
                    Color::srgb(0.74, 0.44, 0.46),
                ),
            ] {
                let mut part = parent.spawn((
                    Sprite::from_color(color, size),
                    Transform::from_translation(position.extend(0.32)),
                    Visibility::Visible,
                ));
                if position.y.abs() == 28.0 {
                    part.insert(AutomaticPart::Piston);
                } else if size.x == 8.0 {
                    part.insert(AutomaticPart::Lamp);
                }
            }
            for index in 0..=14 {
                let along = index as f32 * 24.0;
                for y in [-48.0, 48.0] {
                    parent.spawn((
                        AutomaticPart::Lane { along, edge: true },
                        Visibility::Hidden,
                        Sprite::from_color(Color::srgb(0.36, 0.41, 0.34), Vec2::new(12.0, 4.0)),
                        Transform::from_xyz(ORIGIN.x - along, y, -0.3),
                    ));
                }
                for (x, y) in [(0.0, 0.0), (4.0, -4.0), (4.0, 4.0)] {
                    parent.spawn((
                        AutomaticPart::Lane { along, edge: false },
                        Visibility::Hidden,
                        Sprite::from_color(purple, Vec2::splat(4.0)),
                        Transform::from_xyz(ORIGIN.x - along + x, y, -0.3),
                    ));
                }
            }
            parent.spawn((
                AutomaticPart::Label,
                Visibility::Visible,
                Text2d::new(clock.label()),
                TextFont {
                    font_size: FontSize::Px(12.0),
                    ..default()
                },
                TextColor(if clock == AutomaticTrainer::Parked {
                    Color::srgb(0.46, 0.48, 0.38)
                } else {
                    gold
                }),
                Transform::from_xyz(
                    -350.0,
                    if clock == AutomaticTrainer::Parked {
                        -68.0
                    } else {
                        68.0
                    },
                    0.33,
                ),
            ));
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cycle_has_full_dormancy_warning_recovery_and_one_pulse() {
        let mut clock = AutomaticTrainer::default();
        for _ in 0..180 {
            assert!(!clock.tick(true));
        }
        assert_eq!(clock, AutomaticTrainer::Warning(60));
        for _ in 0..59 {
            assert!(!clock.tick(true));
        }
        assert!(clock.tick(true));
        for _ in 0..240 {
            assert!(!clock.tick(true));
        }
        assert_eq!(clock, AutomaticTrainer::default());
        let mut pulses = 0;
        for _ in 0..4800 {
            pulses += u32::from(clock.tick(true));
        }
        assert_eq!(pulses, 10);
        assert!(!clock.tick(false));
        assert_eq!(clock, AutomaticTrainer::Parked);
    }
    #[test]
    fn lane_has_escape_space_and_clips_at_cover() {
        let reach = reach(&crate::connection::layout(ConnectionStage::Diverted));
        assert!(reach > 250.0);
        assert!(!contains(ConnectionStage::Diverted.entry(), reach));
        assert!(contains(Vec2::new(-380.0, 0.0), reach));
        assert!(!contains(Vec2::new(-380.0, 49.0), reach));
        let blocked = super::reach(&[RoomObstacle {
            center: Vec2::new(-300.0, 0.0),
            size: Vec2::splat(40.0),
        }]);
        assert!(blocked < 120.0);
    }
}
