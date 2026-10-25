//! Read-only factory and desk performances. All moving parts are bounded children.
use super::*;
use crate::connection_presentation::PresentationClock;
use crate::volunteer::{ConveyorClock, Room};

const CYCLE: f32 = 8.0;
const CEREMONY: f32 = 1.3;
const PAPER: Color = Color::srgb(0.83, 0.80, 0.63);
const INK: Color = Color::srgb(0.10, 0.17, 0.20);
const STEEL: Color = Color::srgb(0.29, 0.40, 0.43);
const CARD: Color = Color::srgb(0.58, 0.43, 0.26);
const RUBBER: Color = Color::srgb(0.51, 0.33, 0.36);

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct DeskPerformance {
    previous: Option<EnemyCue>,
    remaining: f32,
}
impl DeskPerformance {
    fn observe(&mut self, cue: EnemyCue, interrupted: bool, delta: f32) -> Vec<audio::CenterSound> {
        let previous = self.previous.replace(cue);
        if interrupted {
            self.remaining = 0.0;
            return Vec::new();
        }
        if previous == Some(EnemyCue::Attack) && cue == EnemyCue::Recover {
            self.remaining = CEREMONY;
            return Vec::new();
        }
        let before = CEREMONY - self.remaining;
        self.remaining = (self.remaining - delta.max(0.0)).max(0.0);
        let after = CEREMONY - self.remaining;
        let mut cues = Vec::new();
        if previous.is_some() {
            for (threshold, cue) in [
                (0.25, audio::CenterSound::Latch),
                (0.65, audio::CenterSound::Receipt),
            ] {
                if before < threshold && after >= threshold {
                    cues.push(cue);
                }
            }
        }
        cues
    }
    fn pose(&self, reduced: bool) -> DeskPose {
        if self.remaining == 0.0 {
            return DeskPose::default();
        }
        DeskPose::at(CEREMONY - self.remaining, reduced)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct DeskPose {
    stamp: f32,
    fold: f32,
    complete: bool,
    more: bool,
}
impl DeskPose {
    fn at(age: f32, reduced: bool) -> Self {
        let stamp = if reduced {
            f32::from(age < 0.55)
        } else {
            (1.0 - ((age - 0.25) / 0.25).abs()).clamp(0.0, 1.0)
        };
        let fold = if reduced {
            f32::from(age >= 0.65)
        } else {
            ((age - 0.55) / 0.55).clamp(0.0, 1.0)
        };
        Self {
            stamp,
            fold,
            complete: (0.25..0.65).contains(&age),
            more: age >= 0.65,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct FactoryClock {
    key: Option<(u64, u32, GridPosition)>,
    pub(super) phase: f32,
    desk: DeskPerformance,
    showcase: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Beat {
    Intake,
    Packing,
    Dispatch,
    Board,
    Stamp,
    Unfold,
    Stacked,
    Break,
}
impl Beat {
    fn parse(argument: &str) -> Option<Self> {
        Some(match argument.strip_prefix("--volunteer-beat=")? {
            "intake" => Self::Intake,
            "packing" => Self::Packing,
            "dispatch" => Self::Dispatch,
            "board" => Self::Board,
            "stamp" => Self::Stamp,
            "unfold" => Self::Unfold,
            "stacked" => Self::Stacked,
            "break" => Self::Break,
            _ => return None,
        })
    }
    fn role(self) -> Room {
        match self {
            Self::Stamp | Self::Unfold | Self::Stacked => Room::Boss,
            Self::Break => Room::Respite,
            _ => Room::Combined,
        }
    }
    fn time(self) -> f32 {
        match self {
            Self::Intake => 0.8,
            Self::Packing => 3.0,
            Self::Dispatch => 5.4,
            Self::Board => 6.7,
            Self::Stamp => 0.30,
            Self::Unfold => 0.80,
            Self::Stacked => 1.2,
            Self::Break => 0.0,
        }
    }
}

#[derive(Resource, Default)]
pub(super) struct Showcase {
    beat: Option<Beat>,
    play: bool,
    reduced: bool,
}
impl Showcase {
    pub(super) fn from_args() -> Self {
        Self {
            beat: std::env::args().find_map(|arg| Beat::parse(&arg)),
            play: std::env::args().any(|arg| arg == "--volunteer-play"),
            reduced: std::env::args().any(|arg| arg == "--volunteer-low-motion"),
        }
    }
    pub(super) fn active(&self, lab: &CombatLab) -> bool {
        lab.is_active()
            && self
                .beat
                .is_some_and(|beat| lab.current == Some(CombatLabEncounter::Volunteer(beat.role())))
    }
}
pub(super) fn showcase_role(argument: &str) -> Option<Room> {
    Beat::parse(argument).map(Beat::role)
}

#[derive(SystemParam)]
pub(super) struct FactoryView<'w> {
    run: Res<'w, RunWorld>,
    clock: PresentationClock<'w>,
    showcase: Res<'w, Showcase>,
    lab: Res<'w, CombatLab>,
    keys: Res<'w, ButtonInput<KeyCode>>,
}
pub(super) fn update_factory(
    view: FactoryView,
    mut conveyor: ResMut<ConveyorClock>,
    enemies: Query<&TestEnemy>,
    mut audio: ResMut<AudioCueQueue>,
) {
    let FactoryView {
        run,
        clock,
        showcase,
        lab,
        keys,
    } = view;
    if run.map.current().volunteer.is_none() || !clock.advancing() {
        return;
    }
    let key = (run.root_seed, run.floor_number, run.map.current_position());
    let factory = &mut conveyor.factory;
    if factory.key != Some(key) {
        *factory = FactoryClock {
            key: Some(key),
            ..default()
        };
    }
    if showcase.active(&lab) {
        if keys.just_pressed(KeyCode::KeyN) {
            factory.showcase = (factory.showcase + 0.2).min(8.0);
        }
        if showcase.play {
            factory.showcase = (factory.showcase + clock.time.delta_secs()).min(8.0);
        }
        return;
    }
    if run.phase != RunPhase::Playing {
        factory.desk = default();
        return;
    }
    factory.phase = (factory.phase + clock.time.delta_secs()).rem_euclid(CYCLE);
    if let Some(enemy) = enemies
        .iter()
        .find(|enemy| enemy.brain.archetype() == EnemyArchetype::VolunteerBoss)
    {
        for cue in factory.desk.observe(
            enemy.brain.cue(),
            enemy.stagger_remaining > 0.0,
            clock.time.delta_secs(),
        ) {
            audio.emit(AudioCue::Center(cue), 0x7010);
        }
    }
}

#[derive(Clone, Copy)]
enum Part {
    Parcel(u8),
    Press,
    BoardRow(u8),
    Stamp,
    Paper(u8),
    Ribbon(u8),
    Complete,
    More,
}
#[derive(Component)]
pub(super) struct MovingPart {
    part: Part,
    home: Vec3,
}

fn block(
    commands: &mut Commands,
    root: Entity,
    position: Vec2,
    size: Vec2,
    color: Color,
    z: f32,
    part: Option<Part>,
) {
    let home = position.extend(z);
    let child = commands
        .spawn((
            Sprite::from_color(color, size),
            Transform::from_translation(home),
        ))
        .id();
    if let Some(part) = part {
        commands.entity(child).insert(MovingPart { part, home });
    }
    commands.entity(root).add_child(child);
}
fn label(
    commands: &mut Commands,
    root: Entity,
    text: &str,
    position: Vec2,
    size: f32,
    z: f32,
    part: Option<Part>,
) {
    let home = position.extend(z);
    let child = commands
        .spawn((
            Text2d::new(text),
            TextFont {
                font_size: FontSize::Px(size),
                ..default()
            },
            TextColor(PAPER),
            Transform::from_translation(home),
        ))
        .id();
    if let Some(part) = part {
        commands.entity(child).insert(MovingPart { part, home });
    }
    commands.entity(root).add_child(child);
}

pub(super) fn spawn_facility(commands: &mut Commands, root: Entity, role: Room) {
    if role == Room::Respite {
        block(
            commands,
            root,
            Vec2::new(0.0, 48.0),
            Vec2::new(360.0, 224.0),
            Color::srgb(0.29, 0.34, 0.27),
            -0.6,
            None,
        );
        for x in [-92.0, 92.0] {
            block(
                commands,
                root,
                Vec2::new(x, 32.0),
                Vec2::new(48.0, 48.0),
                STEEL,
                -0.4,
                None,
            );
            block(
                commands,
                root,
                Vec2::new(x, 60.0),
                Vec2::new(48.0, 8.0),
                PAPER,
                -0.39,
                None,
            );
        }
        block(
            commands,
            root,
            Vec2::new(0.0, 24.0),
            Vec2::new(64.0, 48.0),
            CARD,
            -0.4,
            None,
        );
        block(
            commands,
            root,
            Vec2::new(-16.0, 28.0),
            Vec2::new(12.0, 12.0),
            PAPER,
            -0.39,
            None,
        );
        block(
            commands,
            root,
            Vec2::new(16.0, 28.0),
            Vec2::new(12.0, 12.0),
            PAPER,
            -0.39,
            None,
        );
        label(
            commands,
            root,
            "BREAK ROOM\nNO ASSIGNMENT BOARD",
            Vec2::new(0.0, 192.0),
            14.0,
            -0.3,
            None,
        );
        return;
    }
    // All machinery is behind actors and outside the central combat lanes.
    block(
        commands,
        root,
        Vec2::new(0.0, 230.0),
        Vec2::new(1000.0, 104.0),
        INK,
        -0.6,
        None,
    );
    block(
        commands,
        root,
        Vec2::new(0.0, 204.0),
        Vec2::new(880.0, 24.0),
        STEEL,
        -0.5,
        None,
    );
    for x in [-460.0, 460.0] {
        block(
            commands,
            root,
            Vec2::new(x, 148.0),
            Vec2::new(12.0, 128.0),
            RUBBER,
            -0.55,
            None,
        );
        for y in [104.0, 140.0, 176.0] {
            block(
                commands,
                root,
                Vec2::new(x, y),
                Vec2::new(20.0, 8.0),
                PAPER,
                -0.54,
                None,
            );
        }
    }
    for (x, name) in [
        (-340.0, "INTAKE"),
        (0.0, "MEAL PACKING"),
        (340.0, "DISPATCH"),
    ] {
        block(
            commands,
            root,
            Vec2::new(x, 242.0),
            Vec2::new(168.0, 56.0),
            STEEL,
            -0.49,
            None,
        );
        block(
            commands,
            root,
            Vec2::new(x, 230.0),
            Vec2::new(120.0, 24.0),
            INK,
            -0.48,
            None,
        );
        label(commands, root, name, Vec2::new(x, 258.0), 11.0, -0.47, None);
    }
    // Intake bins have taped cardboard faces; a press seals actual meal trays.
    for x in [-392.0, -360.0, -328.0] {
        block(
            commands,
            root,
            Vec2::new(x, 230.0),
            Vec2::new(24.0, 28.0),
            CARD,
            -0.46,
            None,
        );
        block(
            commands,
            root,
            Vec2::new(x, 230.0),
            Vec2::new(4.0, 28.0),
            PAPER,
            -0.45,
            None,
        );
    }
    block(
        commands,
        root,
        Vec2::new(0.0, 234.0),
        Vec2::new(12.0, 32.0),
        RUBBER,
        -0.46,
        Some(Part::Press),
    );
    block(
        commands,
        root,
        Vec2::new(0.0, 220.0),
        Vec2::new(52.0, 8.0),
        PAPER,
        -0.45,
        Some(Part::Press),
    );
    for i in 0..3 {
        block(
            commands,
            root,
            Vec2::new(318.0 + i as f32 * 24.0, 228.0),
            Vec2::new(20.0, 12.0),
            PAPER,
            -0.45,
            None,
        );
        block(
            commands,
            root,
            Vec2::new(-340.0, 204.0),
            Vec2::new(24.0, 16.0),
            CARD,
            -0.44,
            Some(Part::Parcel(i)),
        );
    }
    // A finite three-slot board: completed rows leave; replacement rows unfold.
    block(
        commands,
        root,
        Vec2::new(370.0, -220.0),
        Vec2::new(236.0, 72.0),
        INK,
        -0.5,
        None,
    );
    label(
        commands,
        root,
        "AVAILABILITY IS RENEWABLE",
        Vec2::new(370.0, -194.0),
        10.0,
        -0.45,
        None,
    );
    for i in 0..3 {
        let y = -210.0 - i as f32 * 16.0;
        block(
            commands,
            root,
            Vec2::new(370.0, y),
            Vec2::new(200.0, 12.0),
            PAPER,
            -0.44,
            Some(Part::BoardRow(i)),
        );
        block(
            commands,
            root,
            Vec2::new(310.0, y),
            Vec2::new(40.0, 4.0),
            STEEL,
            -0.43,
            Some(Part::BoardRow(i)),
        );
    }
    for part in [Part::Complete, Part::More] {
        block(
            commands,
            root,
            Vec2::new(370.0, -224.0),
            Vec2::new(180.0, 28.0),
            INK,
            -0.42,
            Some(part),
        );
    }
    label(
        commands,
        root,
        "COMPLETE",
        Vec2::new(370.0, -224.0),
        14.0,
        -0.41,
        Some(Part::Complete),
    );
    label(
        commands,
        root,
        "ONE MORE THING",
        Vec2::new(370.0, -224.0),
        12.0,
        -0.41,
        Some(Part::More),
    );
    label(
        commands,
        root,
        "SUPPLIES READY\nWork completed. Help delivered.",
        Vec2::new(-334.0, -224.0),
        11.0,
        -0.4,
        None,
    );
    for x in [-420.0, -380.0, -340.0] {
        block(
            commands,
            root,
            Vec2::new(x, -194.0),
            Vec2::new(28.0, 20.0),
            CARD,
            -0.45,
            None,
        );
        block(
            commands,
            root,
            Vec2::new(x, -194.0),
            Vec2::new(4.0, 20.0),
            PAPER,
            -0.44,
            None,
        );
    }
}

#[derive(Component)]
pub(super) struct DeskPart;
pub(super) fn spawn_desk(commands: &mut Commands, owner: Entity) {
    let root = commands
        .spawn((Transform::default(), Visibility::Visible, DeskPart))
        .id();
    commands.entity(owner).add_child(root);
    block(
        commands,
        root,
        Vec2::new(0.0, 43.0),
        Vec2::new(8.0, 24.0),
        RUBBER,
        -0.02,
        Some(Part::Stamp),
    );
    block(
        commands,
        root,
        Vec2::new(0.0, 31.0),
        Vec2::new(28.0, 8.0),
        INK,
        -0.01,
        Some(Part::Stamp),
    );
    for i in 0..3 {
        block(
            commands,
            root,
            Vec2::new(-30.0 + i as f32 * 30.0, 30.0),
            Vec2::splat(4.0),
            PAPER,
            -0.06,
            Some(Part::Ribbon(i)),
        );
        block(
            commands,
            root,
            Vec2::new(-30.0 + i as f32 * 30.0, 38.0),
            Vec2::new(24.0, 20.0),
            PAPER,
            -0.05,
            Some(Part::Paper(i)),
        );
        block(
            commands,
            root,
            Vec2::new(-30.0 + i as f32 * 30.0, 38.0),
            Vec2::new(16.0, 4.0),
            STEEL,
            -0.04,
            Some(Part::Paper(i)),
        );
    }
    block(
        commands,
        root,
        Vec2::new(0.0, 72.0),
        Vec2::new(96.0, 20.0),
        INK,
        0.0,
        Some(Part::Complete),
    );
    block(
        commands,
        root,
        Vec2::new(0.0, 116.0),
        Vec2::new(128.0, 20.0),
        INK,
        0.0,
        Some(Part::More),
    );
    label(
        commands,
        root,
        "COMPLETE",
        Vec2::new(0.0, 72.0),
        11.0,
        0.01,
        Some(Part::Complete),
    );
    label(
        commands,
        root,
        "ONE MORE THING",
        Vec2::new(0.0, 116.0),
        11.0,
        0.01,
        Some(Part::More),
    );
}

pub(super) fn animate_factory(
    conveyor: Res<ConveyorClock>,
    clock: PresentationClock,
    lab: Res<CombatLab>,
    showcase: Res<Showcase>,
    mut parts: Query<(
        &MovingPart,
        &ChildOf,
        &mut Transform,
        &mut Visibility,
        Option<&mut Sprite>,
    )>,
    desks: Query<(), With<DeskPart>>,
) {
    let factory = &conveyor.factory;
    let beat = showcase.beat.filter(|_| showcase.active(&lab));
    let reduced = !clock.accessibility.flashes_enabled
        || showcase.reduced
            && lab.is_active()
            && matches!(lab.current, Some(CombatLabEncounter::Volunteer(_)));
    let time = beat.map_or(factory.phase, |beat| beat.time() + factory.showcase);
    let desk = if let Some(beat) = beat.filter(|beat| beat.role() == Room::Boss) {
        DeskPose::at((beat.time() + factory.showcase).min(CEREMONY), reduced)
    } else {
        factory.desk.pose(reduced)
    };
    let phase = time.rem_euclid(CYCLE);
    for (part, parent, mut transform, mut visibility, sprite) in &mut parts {
        transform.translation = part.home;
        transform.scale = Vec3::ONE;
        *visibility = Visibility::Inherited;
        let is_desk = desks.contains(parent.parent());
        let pose = if is_desk {
            desk
        } else {
            DeskPose::at((phase - 6.0).max(0.0), reduced)
        };
        match part.part {
            Part::Parcel(index) => {
                let t = if reduced {
                    [0.0, 0.5, 1.0][usize::from(index)]
                } else {
                    (phase + index as f32 * 2.5).rem_euclid(CYCLE) / CYCLE
                };
                transform.translation.x = ((-340.0 + t * 680.0) / 4.0).round() * 4.0;
                if let Some(mut sprite) = sprite {
                    sprite.color = if t < 0.35 { CARD } else { PAPER };
                    sprite.custom_size = Some(if (0.35..0.68).contains(&t) {
                        Vec2::new(28.0, 8.0)
                    } else {
                        Vec2::new(24.0, 16.0)
                    });
                }
            }
            Part::Press => {
                if !reduced {
                    transform.translation.y -=
                        ((1.0 - ((phase - 3.0) / 0.6).abs()).clamp(0.0, 1.0) * 3.0).round() * 4.0;
                }
            }
            Part::BoardRow(index) => {
                if phase >= 6.65 {
                    transform.translation.y += (pose.fold * 3.0).round() * 4.0;
                }
                if index == 2 && (6.25..6.65).contains(&phase) {
                    *visibility = Visibility::Hidden;
                }
            }
            Part::Stamp => transform.translation.y -= (pose.stamp * 3.0).round() * 4.0,
            Part::Paper(index) => {
                transform.translation.y += (pose.fold * (6.0 + index as f32 * 3.0)).round() * 4.0;
                transform.translation.x += (pose.fold * (index as f32 - 1.0) * 4.0).round() * 4.0;
            }
            Part::Ribbon(index) => {
                let length = 4.0 + (pose.fold * (6.0 + index as f32 * 3.0)).round() * 4.0;
                transform.translation.y += length * 0.5;
                transform.translation.x += (pose.fold * (index as f32 - 1.0) * 4.0).round() * 4.0;
                transform.scale.y = length / 4.0;
            }
            Part::Complete => {
                if !pose.complete || !is_desk && phase < 6.0 {
                    *visibility = Visibility::Hidden;
                }
            }
            Part::More => {
                if !pose.more || !is_desk && phase < 6.0 {
                    *visibility = Visibility::Hidden;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stamp_and_receipt_fire_once_only_after_an_observed_completed_attack() {
        let mut performance = DeskPerformance::default();
        assert!(
            performance
                .observe(EnemyCue::Recover, false, 0.1)
                .is_empty()
        );
        assert_eq!(performance.pose(false), DeskPose::default());
        performance.observe(EnemyCue::Attack, false, 0.1);
        assert!(
            performance
                .observe(EnemyCue::Recover, false, 0.1)
                .is_empty()
        );
        assert_eq!(
            performance.observe(EnemyCue::Recover, false, 0.3),
            vec![audio::CenterSound::Latch]
        );
        assert!(performance.pose(false).complete);
        assert_eq!(
            performance.observe(EnemyCue::Recover, false, 0.4),
            vec![audio::CenterSound::Receipt]
        );
        assert!(performance.pose(false).more);
        assert!(performance.observe(EnemyCue::Chase, false, 5.0).is_empty());
        assert!(performance.observe(EnemyCue::Chase, false, 5.0).is_empty());
    }
    #[test]
    fn interruptions_cancel_the_ceremony_and_warning_cancellation_never_stamps_complete() {
        let mut performance = DeskPerformance::default();
        performance.observe(EnemyCue::Telegraph, false, 0.1);
        performance.observe(EnemyCue::Recover, false, 0.1);
        assert_eq!(performance.pose(false), DeskPose::default());
        performance.observe(EnemyCue::Attack, false, 0.1);
        performance.observe(EnemyCue::Recover, false, 0.1);
        assert!(performance.observe(EnemyCue::Recover, true, 1.0).is_empty());
        assert_eq!(performance.pose(false), DeskPose::default());
    }
    #[test]
    fn poses_remain_bounded_and_reduced_effects_use_discrete_states() {
        for step in 0..1000 {
            let age = step as f32 / 100.0;
            let pose = DeskPose::at(age, false);
            assert!((0.0..=1.0).contains(&pose.fold));
            assert!((0.0..=1.0).contains(&pose.stamp));
            assert!(!(pose.complete && pose.more));
            let reduced = DeskPose::at(age, true);
            assert!(reduced.stamp == 0.0 || reduced.stamp == 1.0);
            assert!(reduced.fold == 0.0 || reduced.fold == 1.0);
        }
    }
    #[test]
    fn factory_is_read_only_bounded_pauses_and_restores_its_snapshot() {
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(100));
        let mut run = RunSession::new(42, None);
        *run.map.current_mut() = volunteer::room_state(Room::Combined, 0, 0);
        app.insert_resource(time)
            .insert_resource(RunWorld(run.clone()))
            .init_resource::<ConveyorClock>()
            .init_resource::<CombatLab>()
            .init_resource::<Showcase>()
            .init_resource::<GameDialogue>()
            .init_resource::<HitStop>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<ButtonInput<KeyCode>>()
            .insert_resource(GameScreen::Gameplay)
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(
                Update,
                (update_factory, volunteer::render_chapter, animate_factory).chain(),
            );
        app.update();
        let mut roots = app.world_mut().query_filtered::<Entity, With<Transform>>();
        let entities = roots.iter(app.world()).collect::<Vec<_>>();
        assert!(entities.len() < 150);
        for _ in 0..400 {
            app.update();
            assert!((0.0..CYCLE).contains(&app.world().resource::<ConveyorClock>().factory.phase));
        }
        assert_eq!(entities, roots.iter(app.world()).collect::<Vec<_>>());
        assert_eq!(app.world().resource::<RunWorld>().0, run);
        let snapshot = app.world().resource::<ConveyorClock>().clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(*app.world().resource::<ConveyorClock>(), snapshot);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        app.update();
        *app.world_mut().resource_mut::<ConveyorClock>() = snapshot.clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        app.update();
        assert_eq!(*app.world().resource::<ConveyorClock>(), snapshot);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Title;
        app.update();
        assert_eq!(roots.iter(app.world()).count(), 0);
    }
    #[test]
    fn held_poses_require_an_active_matching_lab() {
        for argument in [
            "intake", "packing", "dispatch", "board", "stamp", "unfold", "stacked", "break",
        ] {
            let beat = Beat::parse(&format!("--volunteer-beat={argument}")).unwrap();
            let showcase = Showcase {
                beat: Some(beat),
                ..default()
            };
            let lab = CombatLab {
                current: Some(CombatLabEncounter::Volunteer(beat.role())),
                ..default()
            };
            assert!(!showcase.active(&lab));
        }
        assert_eq!(showcase_role("--volunteer-beat=unknown"), None);
    }
}
