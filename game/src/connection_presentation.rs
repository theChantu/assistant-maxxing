//! Read-only stage observations drive bounded presentation; no gameplay writes.
use super::*;
use crate::audio::CenterSound;
use crate::connection::{ConnectionRuntime, ConnectionStage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Observation {
    stage: ConnectionStage,
    pending: bool,
    claimed: bool,
    protected: bool,
    detour: bool,
    inspections: u8,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct CenterPresentation {
    pub(super) showcase_time: f32,
    pub(super) showcase_playing: bool,
    pub(super) performance: crate::center_spectacle::Performance,
    previous: Option<Observation>,
    pub(super) acquisition: f32,
    pub(super) scan: f32,
    pub(super) settling: f32,
}

pub(super) fn quiet(stage: ConnectionStage) -> bool {
    matches!(stage, ConnectionStage::Approach | ConnectionStage::Complete)
}

impl CenterPresentation {
    fn rehearse(&mut self, fixture: Option<CombatLabEncounter>) -> Option<CenterSound> {
        match fixture {
            Some(CombatLabEncounter::ConnectionReward) => {
                self.performance.rehearse(ConnectionStage::DetourReward);
                self.acquisition = 1.4;
                Some(CenterSound::Protection)
            }
            Some(CombatLabEncounter::ConnectionApproach) => {
                self.performance.rehearse(ConnectionStage::Approach);
                self.settling = 0.7;
                Some(CenterSound::Release)
            }
            _ => None,
        }
    }
    fn observe(&mut self, next: Observation, delta: f32) -> Vec<CenterSound> {
        let spectacle_cues = self.performance.observe(
            crate::center_spectacle::Input {
                stage: next.stage,
                pending: next.pending,
                claimed: next.claimed,
                protected: next.protected,
                inspections: next.inspections,
                detour: next.detour,
            },
            delta,
        );
        self.acquisition = (self.acquisition - delta).max(0.0);
        self.scan = (self.scan - delta).max(0.0);
        self.settling = (self.settling - delta).max(0.0);
        let Some(previous) = self.previous.replace(next) else {
            // Recovery adopts the stable pose without replaying ceremonies.
            return Vec::new();
        };
        let mut cues = spectacle_cues;
        if next.stage == ConnectionStage::Reception && next.pending && !previous.pending {
            cues.push(CenterSound::Redirect);
        }
        if next.stage != previous.stage && !quiet(previous.stage) {
            cues.push(if quiet(next.stage) {
                CenterSound::Release
            } else {
                CenterSound::Partition
            });
            self.settling = 0.7;
        }
        if next.claimed && !previous.claimed && next.protected {
            self.acquisition = 1.4;
            cues.push(CenterSound::Protection);
        }
        if !next.protected || quiet(next.stage) {
            self.acquisition = 0.0;
        }
        if next.inspections > previous.inspections {
            self.scan = 0.65;
            cues.push(CenterSound::Scan);
        }
        cues
    }
}

#[derive(SystemParam)]
pub(super) struct PresentationPreview<'w> {
    config: Res<'w, crate::center_spectacle::ShowcaseConfig>,
    keys: Res<'w, ButtonInput<KeyCode>>,
    lab: Res<'w, CombatLab>,
}

#[derive(SystemParam)]
pub(super) struct PresentationClock<'w> {
    pub(super) time: Res<'w, Time>,
    pub(super) screen: Res<'w, GameScreen>,
    pub(super) accessibility: Res<'w, AccessibilitySettings>,
    dialogue: Res<'w, GameDialogue>,
    stop: Res<'w, HitStop>,
}

impl PresentationClock<'_> {
    pub(super) fn advancing(&self) -> bool {
        *self.screen == GameScreen::Gameplay
            && !self.dialogue.director.is_modal()
            && (self.accessibility.hit_stop_percent == 0 || self.stop.remaining <= 0.0)
    }
}

pub(super) fn update_presentation(
    run: Res<RunWorld>,
    mut runtime: ResMut<ConnectionRuntime>,
    clock: PresentationClock,
    mut audio: ResMut<AudioCueQueue>,
    preview: PresentationPreview,
) {
    if !clock.advancing() {
        return;
    }
    let Some(stage) = run.connection else {
        return;
    };
    if runtime.presentation.previous.is_none() && preview.config.active(&preview.lab).is_some() {
        runtime.presentation.showcase_playing = preview.config.autoplay;
    }
    let next = Observation {
        stage,
        pending: runtime.pending.is_some(),
        claimed: run.connection_progress.detour_claimed,
        protected: run.protective_charge,
        detour: run.connection_progress.route
            == Some(crate::connection_progress::RouteChoice::Detour),
        inspections: run.connection_progress.inspections,
    };
    for cue in runtime.presentation.observe(next, clock.time.delta_secs()) {
        audio.emit(AudioCue::Center(cue), 0xce00 + cue as u32);
    }
    if preview.config.active(&preview.lab).is_some() {
        if preview.keys.just_pressed(KeyCode::KeyP) {
            runtime.presentation.showcase_playing = !runtime.presentation.showcase_playing;
        }
        if preview.keys.just_pressed(KeyCode::KeyN) {
            runtime.presentation.showcase_time =
                (runtime.presentation.showcase_time + 0.2).min(8.0);
        }
        if runtime.presentation.showcase_playing {
            runtime.presentation.showcase_time =
                (runtime.presentation.showcase_time + clock.time.delta_secs()).min(8.0);
        }
    } else if preview.lab.is_active()
        && preview.keys.just_pressed(KeyCode::KeyN)
        && let Some(cue) = runtime.presentation.rehearse(preview.lab.current)
    {
        audio.emit(AudioCue::Center(cue), 0xce20);
    }
}

#[derive(Component)]
pub(super) struct CenterDecor;

#[derive(Component, Clone, Copy)]
pub(super) enum DecorPart {
    ReceptionLight,
    PreparationLight,
    ChairLight,
    Route(u8),
    PartitionEdge,
    PartitionMotor,
    Assessment(u8),
    ScanHead,
    SupportCover,
    Charge(u8),
    DetourSeal(u8),
    Hand,
}

/// Persistent pixel-cluster rig. Animation changes only small transforms/colors.
pub(super) fn render_decor(
    mut commands: Commands,
    view: crate::center_spectacle::SpectacleView,
    roots: Query<Entity, With<CenterDecor>>,
    mut parts: Query<(&DecorPart, &mut Sprite, &mut Transform, &mut Visibility), Without<Player>>,
    players: Query<&Transform, With<Player>>,
) {
    let crate::center_spectacle::SpectacleView {
        run,
        runtime,
        clock,
        config,
        lab,
    } = view;
    let Some(mut stage) = run
        .connection
        .filter(|_| matches!(*clock.screen, GameScreen::Gameplay | GameScreen::Paused))
    else {
        for entity in &roots {
            commands.entity(entity).despawn();
        }
        return;
    };
    if roots.is_empty() {
        commands
            .spawn((CenterDecor, Transform::default(), Visibility::Visible))
            .with_children(|parent| {
                let mut block =
                    |position: Vec2, size: Vec2, color: Color, z: f32, part: Option<DecorPart>| {
                        let mut entity = parent.spawn((
                            Sprite::from_color(color, size),
                            Transform::from_translation(position.extend(z)),
                            Visibility::Visible,
                        ));
                        if let Some(part) = part {
                            entity.insert((part, Visibility::Hidden));
                        }
                    };
                let purple = Color::srgb(0.30, 0.24, 0.34);
                let cream = Color::srgb(0.78, 0.76, 0.64);
                // Warm, stepped pools of floor light rather than full-screen overlays.
                for (center, size, part) in [
                    (
                        Vec2::new(-350.0, 100.0),
                        Vec2::new(280.0, 104.0),
                        DecorPart::ReceptionLight,
                    ),
                    (
                        Vec2::new(0.0, 0.0),
                        Vec2::new(240.0, 280.0),
                        DecorPart::PreparationLight,
                    ),
                    (
                        Vec2::new(430.0, 90.0),
                        Vec2::new(184.0, 160.0),
                        DecorPart::ChairLight,
                    ),
                ] {
                    block(center, size, cream, -0.65, Some(part));
                    block(
                        center,
                        Vec2::new(size.x + 24.0, size.y - 32.0),
                        cream,
                        -0.66,
                        Some(part),
                    );
                }
                // Recessed service housing, seams, pipe clusters, solitary upholstery.
                for x in [-500.0, -212.0, 220.0] {
                    block(
                        Vec2::new(x, 260.0),
                        Vec2::new(12.0, 48.0),
                        purple,
                        -0.42,
                        None,
                    );
                    for y in [240.0, 260.0, 280.0] {
                        block(Vec2::new(x, y), Vec2::new(20.0, 8.0), cream, -0.41, None);
                    }
                }
                for x in [-440.0, -252.0] {
                    for (offset, size, color) in [
                        (Vec2::ZERO, Vec2::new(36.0, 28.0), purple),
                        (Vec2::new(0.0, 16.0), Vec2::new(36.0, 8.0), cream),
                        (Vec2::new(-12.0, -20.0), Vec2::new(4.0, 12.0), purple),
                        (Vec2::new(12.0, -20.0), Vec2::new(4.0, 12.0), purple),
                    ] {
                        block(Vec2::new(x, 184.0) + offset, size, color, -0.4, None);
                    }
                }
                for index in 0..19 {
                    for (offset, size) in [
                        (Vec2::ZERO, Vec2::new(12.0, 4.0)),
                        (Vec2::new(8.0, 4.0), Vec2::splat(4.0)),
                        (Vec2::new(8.0, -4.0), Vec2::splat(4.0)),
                    ] {
                        block(
                            Vec2::new(-300.0 + f32::from(index) * 40.0, -184.0) + offset,
                            size,
                            cream,
                            -0.4,
                            Some(DecorPart::Route(index)),
                        );
                    }
                }
                for y in [48.0, 76.0, 104.0, 132.0] {
                    block(
                        Vec2::new(-184.0, y),
                        Vec2::new(4.0, 16.0),
                        cream,
                        0.32,
                        Some(DecorPart::PartitionEdge),
                    );
                    block(
                        Vec2::new(-136.0, y),
                        Vec2::new(4.0, 16.0),
                        cream,
                        0.32,
                        Some(DecorPart::PartitionEdge),
                    );
                }
                for x in [-160.0, 180.0] {
                    block(
                        Vec2::new(x, -260.0),
                        Vec2::new(36.0, 28.0),
                        purple,
                        0.31,
                        None,
                    );
                    block(
                        Vec2::new(x, -260.0),
                        Vec2::new(8.0, 12.0),
                        cream,
                        0.32,
                        Some(DecorPart::PartitionMotor),
                    );
                }
                // Optional protection gets a deliberately oversized certificate frame.
                for (offset, size) in [
                    (Vec2::new(0.0, 48.0), Vec2::new(72.0, 4.0)),
                    (Vec2::new(0.0, -48.0), Vec2::new(72.0, 4.0)),
                    (Vec2::new(-48.0, 0.0), Vec2::new(4.0, 72.0)),
                    (Vec2::new(48.0, 0.0), Vec2::new(4.0, 72.0)),
                ] {
                    block(
                        crate::connection::DETOUR_PANEL + offset,
                        size,
                        cream,
                        -0.45,
                        Some(DecorPart::DetourSeal(0)),
                    );
                }
                for index in 0..8 {
                    let angle = f32::from(index) * std::f32::consts::FRAC_PI_4;
                    let position = crate::connection::DETOUR_PANEL
                        + Vec2::new(angle.cos(), angle.sin()) * 40.0;
                    block(
                        position.round(),
                        Vec2::splat(8.0),
                        cream,
                        -0.3,
                        Some(DecorPart::DetourSeal(index)),
                    );
                    block(
                        Vec2::ZERO,
                        Vec2::splat(4.0),
                        cream,
                        1.3,
                        Some(DecorPart::Charge(index)),
                    );
                }
                // Assessment console and three finite indicator cells.
                let panel = crate::connection::ASSESSMENT_PANEL;
                block(panel, Vec2::new(48.0, 36.0), purple, 0.25, None);
                block(
                    panel + Vec2::new(0.0, 16.0),
                    Vec2::new(48.0, 4.0),
                    cream,
                    0.26,
                    None,
                );
                for index in 0..3 {
                    block(
                        panel + Vec2::new(-12.0 + f32::from(index) * 12.0, 0.0),
                        Vec2::new(8.0, 12.0),
                        cream,
                        0.27,
                        Some(DecorPart::Assessment(index)),
                    );
                }
                block(
                    panel,
                    Vec2::new(36.0, 4.0),
                    cream,
                    0.28,
                    Some(DecorPart::ScanHead),
                );
                // This shadow outlines the existing authoritative support cover only.
                block(
                    Vec2::new(0.0, 36.0),
                    Vec2::new(80.0, 96.0),
                    purple,
                    -0.3,
                    Some(DecorPart::SupportCover),
                );
                block(
                    Vec2::new(490.0, 100.0),
                    Vec2::new(8.0, 20.0),
                    cream,
                    0.4,
                    Some(DecorPart::Hand),
                );
                // Table between the chairs, small cups, and grounded chair feet.
                block(
                    Vec2::new(436.0, 56.0),
                    Vec2::new(28.0, 20.0),
                    purple,
                    0.3,
                    None,
                );
                for x in [428.0, 444.0] {
                    block(Vec2::new(x, 60.0), Vec2::splat(4.0), cream, 0.32, None);
                }
                for x in [388.0, 412.0, 458.0, 482.0] {
                    block(Vec2::new(x, 64.0), Vec2::new(4.0, 12.0), purple, 0.3, None);
                }
            });
    }
    let showcase = config.active(&lab);
    let sampled = showcase.map(|beat| beat.sample(runtime.presentation.showcase_time));
    let mut input = crate::center_spectacle::input(&run, &runtime).unwrap();
    let performance = if let Some((sample_input, performance)) = &sampled {
        input = *sample_input;
        stage = input.stage;
        performance
    } else {
        &runtime.presentation.performance
    };
    let acquisition = if showcase.is_some() {
        performance.treatment.min(1.4)
    } else {
        runtime.presentation.acquisition
    };
    let reduced = !clock.accessibility.flashes_enabled || showcase.is_some() && config.reduced;
    let quiet = quiet(stage);
    let shutdown = performance.shutdown_progress(stage);
    let pending = input.pending;
    let player = players
        .iter()
        .next()
        .map_or(Vec2::ZERO, |t| t.translation.truncate());
    for (part, mut sprite, mut transform, mut visibility) in &mut parts {
        *visibility = Visibility::Visible;
        let dim = Color::srgb(0.32, 0.36, 0.30);
        let cream = Color::srgb(0.68, 0.65, 0.49);
        sprite.color = match *part {
            DecorPart::ReceptionLight => {
                if stage == ConnectionStage::Reception {
                    Color::srgb(0.32, 0.36, 0.29)
                } else {
                    Color::srgb(0.25, 0.31, 0.27)
                }
            }
            DecorPart::PreparationLight => {
                if quiet && shutdown > 0.4 {
                    Color::srgb(0.24, 0.29, 0.26)
                } else {
                    Color::srgb(0.29, 0.32, 0.29)
                }
            }
            DecorPart::ChairLight => {
                let warmth = if quiet { shutdown } else { 0.0 };
                Color::srgb(0.38 + warmth * 0.05, 0.39 + warmth * 0.03, 0.29)
            }
            DecorPart::Route(index) => {
                if quiet && shutdown > 0.7 || stage == ConnectionStage::Reception && !pending {
                    dim
                } else if index < 12 {
                    cream
                } else {
                    dim
                }
            }
            DecorPart::PartitionEdge => {
                if pending && stage == ConnectionStage::Reception {
                    Color::srgb(0.9, 0.7, 0.3)
                } else {
                    dim
                }
            }
            DecorPart::PartitionMotor => {
                let offset = if reduced {
                    0.0
                } else {
                    (runtime.presentation.settling / 0.7 * 8.0).round()
                };
                transform.translation.y = -260.0 + offset;
                if quiet { dim } else { cream }
            }
            DecorPart::Assessment(index) => {
                if quiet {
                    dim
                } else if runtime.presentation.scan > 0.0 && !reduced {
                    Color::srgb(0.72, 0.67, 0.48)
                } else if index < input.inspections {
                    cream
                } else {
                    Color::srgb(0.42, 0.34, 0.43)
                }
            }
            DecorPart::ScanHead => {
                if runtime.presentation.scan <= 0.0 || quiet {
                    *visibility = Visibility::Hidden;
                }
                transform.translation.y = crate::connection::ASSESSMENT_PANEL.y
                    + if reduced {
                        12.0
                    } else {
                        ((1.0 - runtime.presentation.scan / 0.65) * 20.0 - 10.0).round()
                    };
                cream
            }
            DecorPart::SupportCover => {
                if stage != ConnectionStage::Support {
                    *visibility = Visibility::Hidden;
                }
                Color::srgb(0.16, 0.22, 0.20)
            }
            DecorPart::DetourSeal(index) => {
                if input.claimed {
                    Color::srgb(0.45, 0.56, 0.42)
                } else if matches!(
                    stage,
                    ConnectionStage::Preparation | ConnectionStage::Detour
                ) && index.is_multiple_of(2)
                {
                    cream
                } else {
                    dim
                }
            }
            DecorPart::Charge(index) => {
                if acquisition <= 0.0 || !input.protected {
                    *visibility = Visibility::Hidden;
                }
                let radius = if reduced {
                    30.0
                } else {
                    30.0 + (1.4 - acquisition) * 16.0
                };
                let angle = f32::from(index) * std::f32::consts::FRAC_PI_4;
                transform.translation = (player + Vec2::new(angle.cos(), angle.sin()) * radius)
                    .round()
                    .extend(1.3);
                Color::srgb(0.76, 0.80, 0.53)
            }
            DecorPart::Hand => {
                transform.translation.y = if stage == ConnectionStage::Reception
                    && runtime.elapsed < 3.0
                    && !reduced
                    && ((runtime.elapsed * 2.0) as u32).is_multiple_of(2)
                {
                    120.0
                } else {
                    100.0
                };
                Color::srgb(0.78, 0.76, 0.64)
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn observation(stage: ConnectionStage) -> Observation {
        Observation {
            stage,
            pending: false,
            claimed: false,
            protected: false,
            detour: false,
            inspections: 0,
        }
    }
    #[test]
    fn recovery_is_silent_and_transition_edges_are_one_shot() {
        let mut director = CenterPresentation::default();
        let mut state = observation(ConnectionStage::Reception);
        assert!(director.observe(state, 0.0).is_empty());
        state.pending = true;
        assert_eq!(director.observe(state, 0.1), vec![CenterSound::Redirect]);
        for _ in 0..20 {
            assert!(director.observe(state, 0.1).is_empty());
        }
        state.stage = ConnectionStage::Diverted;
        state.pending = false;
        assert_eq!(director.observe(state, 0.0), vec![CenterSound::Partition]);
        state.claimed = true;
        state.protected = true;
        assert_eq!(director.observe(state, 0.0), vec![CenterSound::Protection]);
        assert!(director.acquisition > 0.0);
        assert!(CenterPresentation::default().observe(state, 0.0).is_empty());
        state.stage = ConnectionStage::Readiness;
        state.inspections = 1;
        assert!(director.observe(state, 0.0).contains(&CenterSound::Scan));
        state.stage = ConnectionStage::Approach;
        assert_eq!(director.observe(state, 0.0), vec![CenterSound::Release]);
        for _ in 0..100 {
            director.observe(state, 0.1);
        }
        state.stage = ConnectionStage::Complete;
        assert!(director.observe(state, 0.0).is_empty());
        assert_eq!(
            (director.acquisition, director.scan, director.settling),
            (0.0, 0.0, 0.0)
        );
    }

    fn scene_app() -> App {
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(100));
        app.insert_resource(time)
            .init_resource::<RunWorld>()
            .init_resource::<ConnectionRuntime>()
            .init_resource::<GameDialogue>()
            .init_resource::<HitStop>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<CombatLab>()
            .init_resource::<crate::center_spectacle::ShowcaseConfig>()
            .init_resource::<ButtonInput<KeyCode>>()
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .insert_resource(GameScreen::Gameplay)
            .add_systems(
                Update,
                (
                    update_presentation,
                    render_decor,
                    automatic_trainer::render_automatic_trainer,
                    crate::center_spectacle::render_spectacle,
                )
                    .chain(),
            );
        app
    }

    #[test]
    fn presentation_freezes_on_pause_and_hitstop_and_never_writes_run_state() {
        let mut app = scene_app();
        connection::prepare_preview(
            &mut app.world_mut().resource_mut::<RunWorld>(),
            ConnectionStage::Detour,
        );
        app.update();
        app.world_mut()
            .resource_mut::<RunWorld>()
            .connection_progress
            .detour_claimed = true;
        app.world_mut().resource_mut::<RunWorld>().protective_charge = true;
        let original = app.world().resource::<RunWorld>().0.clone();
        app.update();
        assert_eq!(
            app.world()
                .resource::<ConnectionRuntime>()
                .presentation
                .acquisition,
            1.4
        );
        let snapshot = app.world().resource::<ConnectionRuntime>().clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(*app.world().resource::<ConnectionRuntime>(), snapshot);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        app.world_mut().resource_mut::<HitStop>().remaining = 1.0;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(*app.world().resource::<ConnectionRuntime>(), snapshot);
        app.world_mut().resource_mut::<HitStop>().remaining = 0.0;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(
            app.world()
                .resource::<ConnectionRuntime>()
                .presentation
                .acquisition,
            0.0
        );
        assert_eq!(app.world().resource::<RunWorld>().0, original);
        // The lab already snapshots the entire ConnectionRuntime, including these clocks.
        *app.world_mut().resource_mut::<ConnectionRuntime>() = snapshot.clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Title;
        app.update();
        assert_eq!(*app.world().resource::<ConnectionRuntime>(), snapshot);
    }

    #[test]
    fn persistent_rigs_are_bounded_reused_and_removed_on_preview_exit() {
        let mut app = scene_app();
        for _ in 0..4 {
            connection::prepare_preview(
                &mut app.world_mut().resource_mut::<RunWorld>(),
                ConnectionStage::Diverted,
            );
            app.world_mut().resource_mut::<ConnectionRuntime>().reset();
            *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
            app.update();
            app.update();
            let mut entities = app.world_mut().query_filtered::<Entity, With<Transform>>();
            let initial = entities.iter(app.world()).collect::<Vec<_>>();
            assert!(initial.len() < 650);
            for tick in 0..500 {
                app.world_mut()
                    .resource_mut::<ConnectionRuntime>()
                    .automatic =
                    automatic_trainer::AutomaticTrainer::Warning((60 - tick % 60) as u16);
                app.update();
            }
            assert_eq!(entities.iter(app.world()).collect::<Vec<_>>(), initial);
            *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Title;
            app.update();
            assert_eq!(entities.iter(app.world()).count(), 0);
        }
    }

    #[test]
    fn reduced_effects_keep_warning_lanes_and_static_acquisition_readable() {
        let mut app = scene_app();
        connection::prepare_preview(
            &mut app.world_mut().resource_mut::<RunWorld>(),
            ConnectionStage::Diverted,
        );
        app.world_mut()
            .resource_mut::<AccessibilitySettings>()
            .flashes_enabled = false;
        app.world_mut()
            .resource_mut::<ConnectionRuntime>()
            .automatic = automatic_trainer::AutomaticTrainer::Warning(60);
        app.update();
        app.update();
        let mut sprites = app
            .world_mut()
            .query::<(&automatic_trainer::AutomaticPart, &Sprite, &Visibility)>();
        let gold = Color::srgb(0.95, 0.78, 0.25);
        assert!(
            sprites
                .iter(app.world())
                .filter(|(part, _, visibility)| matches!(
                    part,
                    automatic_trainer::AutomaticPart::Lane { .. }
                ) && **visibility == Visibility::Visible)
                .all(|(_, sprite, _)| sprite.color == gold)
        );
        app.world_mut().resource_mut::<RunWorld>().protective_charge = true;
        app.world_mut()
            .resource_mut::<ConnectionRuntime>()
            .presentation
            .acquisition = 1.4;
        app.update();
        let mut parts = app
            .world_mut()
            .query::<(&DecorPart, &Transform, &Visibility)>();
        let charge_positions = parts
            .iter(app.world())
            .filter(|(part, _, _)| matches!(part, DecorPart::Charge(_)))
            .map(|(_, transform, visibility)| (transform.translation, *visibility))
            .collect::<Vec<_>>();
        app.update();
        assert_eq!(
            charge_positions,
            parts
                .iter(app.world())
                .filter(|(part, _, _)| matches!(part, DecorPart::Charge(_)))
                .map(|(_, transform, visibility)| (transform.translation, *visibility))
                .collect::<Vec<_>>()
        );
        assert!(charge_positions.iter().all(|(position, visibility)| {
            (position.truncate().length() - 30.0).abs() < 1.0 && *visibility == Visibility::Visible
        }));
    }

    #[test]
    fn rehearsal_only_accepts_the_two_isolated_presentation_fixtures() {
        let mut director = CenterPresentation::default();
        for fixture in CombatLabEncounter::ALL {
            let before = director.clone();
            let cue = director.rehearse(Some(fixture));
            if matches!(
                fixture,
                CombatLabEncounter::ConnectionReward | CombatLabEncounter::ConnectionApproach
            ) {
                assert!(cue.is_some());
            } else {
                assert!(cue.is_none());
                assert_eq!(director, before);
            }
        }
    }
}
