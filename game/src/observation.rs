//! A room-local presentation director. It never mutates authoritative run state.
use super::*;
use crate::audio::ObservationSound;

pub(super) const BEATS: [f32; 7] = [0.0, 2.0, 3.0, 5.0, 8.0, 11.0, 13.0];
pub(super) const END: f32 = 13.0;
pub(super) const SEATS: [Vec2; 4] = [
    Vec2::new(-588.0, -180.0),
    Vec2::new(-588.0, -80.0),
    Vec2::new(-588.0, 40.0),
    Vec2::new(-588.0, 160.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Beat {
    Normal,
    LightsOut,
    Inspection,
    Recognition,
    Announcement,
    Return,
    Aftermath,
}

type RoomKey = (u64, u32, GridPosition);

#[derive(Resource, Clone, Debug, Default, PartialEq)]
pub(super) struct Observation {
    key: Option<RoomKey>,
    pub(super) elapsed: f32,
    pub(super) target: Option<Vec2>,
    pub(super) held: bool,
}

impl Observation {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    fn sync(&mut self, run: &RunSession, preview: bool) {
        let key = run.map.current().observation.then_some((
            run.root_seed,
            run.floor_number,
            run.map.current_position(),
        ));
        if self.key != key {
            self.reset();
            self.key = key;
            if key.is_some() && run.map.current().cleared && !preview {
                self.elapsed = END;
                // A cleared revisit uses a stable final pose, without storing presentation in saves.
                self.target = Some(Vec2::ZERO);
            }
        }
    }

    pub(super) fn beat(&self) -> Beat {
        match self.elapsed {
            t if t < 2.0 => Beat::Normal,
            t if t < 3.0 => Beat::LightsOut,
            t if t < 5.0 => Beat::Inspection,
            t if t < 8.0 => Beat::Recognition,
            t if t < 11.0 => Beat::Announcement,
            t if t < END => Beat::Return,
            _ => Beat::Aftermath,
        }
    }

    fn advance(&mut self, delta: f32, position: Vec2) -> Vec<ObservationSound> {
        if !delta.is_finite() || delta <= 0.0 {
            return Vec::new();
        }
        let previous = self.elapsed;
        self.elapsed = (previous + delta).min(END);
        if self.target.is_none() && self.elapsed >= 3.0 {
            self.target = Some(position.round());
        }
        // Crossing tests preserve event order even after a long frame; there are no loops or retries.
        const EVENTS: [(f32, ObservationSound); 12] = [
            (2.0, ObservationSound::Switch),
            (2.25, ObservationSound::Switch),
            (2.5, ObservationSound::Switch),
            (2.75, ObservationSound::Switch),
            (3.0, ObservationSound::Hum),
            (5.0, ObservationSound::Seat),
            (5.5, ObservationSound::Seat),
            (6.0, ObservationSound::Seat),
            (6.5, ObservationSound::Seat),
            (6.75, ObservationSound::Presence),
            (8.0, ObservationSound::Announcement),
            (11.0, ObservationSound::Restore),
        ];
        EVENTS
            .into_iter()
            .filter_map(|(at, sound)| (previous < at && self.elapsed >= at).then_some(sound))
            .collect()
    }

    fn step(&mut self, position: Vec2) -> Vec<ObservationSound> {
        self.held = true;
        let next = BEATS
            .into_iter()
            .find(|at| *at > self.elapsed + 0.001)
            .unwrap_or(END);
        self.advance(next - self.elapsed, position)
    }

    pub(super) fn darkness(&self, reduced: bool) -> f32 {
        let amount = match self.beat() {
            Beat::Normal | Beat::Aftermath => 0.0,
            Beat::LightsOut => (self.elapsed - 2.0).clamp(0.0, 1.0),
            Beat::Return => ((END - self.elapsed) / 2.0).clamp(0.0, 1.0),
            _ => 1.0,
        };
        amount * if reduced { 0.16 } else { 0.46 }
    }

    /// Authored eight-direction poses; no continuously rotating sprites or tracking.
    pub(super) fn seat_pose(&self, index: usize, reduced: bool) -> u8 {
        let Some(target) = self.target else {
            return 4;
        }; // initially faces away, toward the wall
        let start = 5.0 + index as f32 * 0.5;
        if self.elapsed < start {
            return 4;
        }
        let angle = (target - SEATS[index]).to_angle();
        let final_pose = ((angle / std::f32::consts::FRAC_PI_4).round() as i32).rem_euclid(8) as u8;
        if reduced || self.elapsed >= start + 0.5 {
            return final_pose;
        }
        let steps = ((self.elapsed - start) / 0.125).floor() as i32;
        let difference = (i32::from(final_pose) - 4 + 4).rem_euclid(8) - 4;
        (4 + difference.signum() * steps.min(difference.abs())).rem_euclid(8) as u8
    }
}

#[derive(SystemParam)]
pub(super) struct ObservationInput<'w, 's> {
    time: Res<'w, Time>,
    run: Res<'w, RunWorld>,
    screen: Res<'w, GameScreen>,
    dialogue: Res<'w, GameDialogue>,
    hit_stop: Res<'w, HitStop>,
    accessibility: Res<'w, AccessibilitySettings>,
    lab: Res<'w, CombatLab>,
    keys: Res<'w, ButtonInput<KeyCode>>,
    players: Query<'w, 's, &'static Transform, With<Player>>,
}

pub(super) fn update_observation(
    input: ObservationInput,
    mut scene: ResMut<Observation>,
    mut audio: ResMut<AudioCueQueue>,
) {
    let preview = input.lab.current == Some(CombatLabEncounter::ObservationPreview);
    scene.sync(&input.run, preview);
    if scene.key.is_none()
        || *input.screen != GameScreen::Gameplay
        || input.run.phase != RunPhase::Playing
        || !dialogue_not_modal(input.dialogue)
        || !combat_not_stopped(input.hit_stop, input.accessibility)
    {
        return;
    }
    let position = input
        .players
        .iter()
        .next()
        .map_or(Vec2::ZERO, |transform| transform.translation.truncate());
    let in_lab = matches!(
        input.lab.current,
        Some(CombatLabEncounter::ObservationPreview | CombatLabEncounter::ObservationCombat)
    );
    if in_lab && input.keys.just_pressed(KeyCode::KeyP) {
        scene.held = !scene.held;
    }
    let cues = if in_lab && input.keys.just_pressed(KeyCode::KeyN) {
        scene.step(position)
    } else if !scene.held {
        scene.advance(input.time.delta_secs(), position)
    } else {
        Vec::new()
    };
    for (index, sound) in cues.into_iter().enumerate() {
        audio.emit(AudioCue::Observation(sound), 0x0b5e + index as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        let mut run = RunSession::new(9, None);
        *run.map.current_mut() = CombatLabEncounter::ObservationPreview.room();
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(100));
        app.insert_resource(time)
            .insert_resource(RunWorld(run))
            .insert_resource(GameScreen::Gameplay)
            .init_resource::<Observation>()
            .init_resource::<CombatLab>()
            .init_resource::<GameDialogue>()
            .init_resource::<HitStop>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<ButtonInput<KeyCode>>()
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(
                Update,
                (update_observation, observation_scene::render_observation).chain(),
            );
        app.world_mut().resource_mut::<CombatLab>().current =
            Some(CombatLabEncounter::ObservationPreview);
        app
    }

    #[test]
    fn scene_and_preview_controls_leave_run_unchanged_and_cleanup_is_bounded() {
        let mut app = app();
        let original = app.world().resource::<RunWorld>().0.clone();
        for _ in 0..20 {
            app.world_mut().resource_mut::<Observation>().reset();
            for _ in 0..140 {
                app.update();
            }
            let mut roots = app
                .world_mut()
                .query_filtered::<Entity, With<observation_scene::ObservationRoot>>();
            assert_eq!(roots.iter(app.world()).count(), 1);
            let mut entities = app.world_mut().query::<Entity>();
            assert!(entities.iter(app.world()).count() < 300);
        }
        assert_eq!(app.world().resource::<RunWorld>().0, original);
        app.world_mut()
            .resource_mut::<RunWorld>()
            .map
            .current_mut()
            .observation = false;
        app.update();
        let mut art = app.world_mut().query_filtered::<Entity, Or<(
            With<observation_scene::ObservationRoot>,
            With<observation_scene::ObservationCluster>,
            With<observation_scene::ObservationText>,
        )>>();
        assert_eq!(art.iter(app.world()).count(), 0);
        assert_eq!(
            *app.world().resource::<Observation>(),
            Observation::default()
        );
    }

    #[test]
    fn pause_hit_stop_and_preview_hold_stop_time_and_next_beat_is_single_step() {
        let mut app = app();
        app.update();
        let before = app.world().resource::<Observation>().clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(*app.world().resource::<Observation>(), before);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        app.world_mut().resource_mut::<HitStop>().remaining = 1.0;
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(*app.world().resource::<Observation>(), before);
        app.world_mut().resource_mut::<HitStop>().remaining = 0.0;
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyN);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        assert_eq!(
            app.world().resource::<Observation>().beat(),
            Beat::LightsOut
        );
        for _ in 0..20 {
            app.update();
        }
        assert_eq!(app.world().resource::<Observation>().elapsed, 2.0);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyP);
        app.update();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        assert!(!app.world().resource::<Observation>().held);
        assert!(app.world().resource::<Observation>().elapsed > 2.0);
    }
    #[test]
    fn variable_steps_preserve_cue_order_and_sample_only_once() {
        let mut coarse = Observation::default();
        let all = coarse.advance(20.0, Vec2::new(100.0, 50.0));
        let mut fine = Observation::default();
        let mut cues = Vec::new();
        for _ in 0..140 {
            cues.extend(fine.advance(0.1, Vec2::new(100.0, 50.0)));
        }
        assert_eq!(all, cues);
        assert_eq!(fine.beat(), Beat::Aftermath);
        assert_eq!(fine.target, coarse.target);
        assert!(fine.advance(100.0, Vec2::ZERO).is_empty());
        assert_eq!(fine.target, Some(Vec2::new(100.0, 50.0)));
    }
    #[test]
    fn clear_finishes_current_scene_and_reentry_shows_final_tableau() {
        let mut run = RunSession::new(7, None);
        run.map.current_mut().observation = true;
        run.map.current_mut().cleared = false;
        let mut scene = Observation::default();
        scene.sync(&run, false);
        scene.advance(4.0, Vec2::ZERO);
        run.map.current_mut().cleared = true;
        scene.sync(&run, false);
        assert_eq!(scene.beat(), Beat::Inspection);
        scene.advance(10.0, Vec2::ZERO);
        assert_eq!(scene.beat(), Beat::Aftermath);
        scene.reset();
        scene.sync(&run, false);
        assert_eq!(scene.beat(), Beat::Aftermath);
        scene.reset();
        scene.sync(&run, true);
        assert_eq!(scene.beat(), Beat::Normal);
        run.map.current_mut().observation = false;
        scene.sync(&run, false);
        assert_eq!(scene, Observation::default());
    }
    #[test]
    fn stepping_holds_beats_and_reduced_effects_retain_final_poses() {
        let mut scene = Observation::default();
        for beat in [
            Beat::LightsOut,
            Beat::Inspection,
            Beat::Recognition,
            Beat::Announcement,
            Beat::Return,
            Beat::Aftermath,
        ] {
            scene.step(Vec2::new(200.0, 0.0));
            assert_eq!(scene.beat(), beat);
            assert!(scene.held);
            assert!(scene.darkness(true) <= 0.16);
            assert!(scene.darkness(false) <= 0.46);
        }
        for index in 0..4 {
            assert_eq!(scene.seat_pose(index, true), scene.seat_pose(index, false));
            assert_ne!(scene.seat_pose(index, false), 4);
        }
    }
}
