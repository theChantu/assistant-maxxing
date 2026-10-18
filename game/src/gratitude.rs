use super::*;

pub(super) const RADIUS: f32 = 80.0;
const WARNING_TICKS: u32 = 75;
const ACTIVE_TICKS: u32 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GratitudePhase {
    Dormant,
    Warning,
    Active,
}

#[derive(Clone, Debug, Resource, Default, PartialEq)]
pub(super) struct GratitudeClock {
    key: Option<(u64, u32, GridPosition)>,
    tick: u32,
    dormant_ticks: u32,
}

pub(super) fn circle_position(template: RoomTemplate) -> Vec2 {
    match template {
        RoomTemplate::CenterBlock => Vec2::new(260.0, 0.0),
        RoomTemplate::SplitLane => Vec2::new(240.0, 0.0),
        _ => Vec2::ZERO,
    }
}

impl GratitudeClock {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
    pub(super) fn advance(&mut self, run: &RunSession) -> bool {
        if !run.map.current().gratitude
            || run.map.current().cleared
            || run.phase != RunPhase::Playing
        {
            self.reset();
            return false;
        }
        let key = (run.root_seed, run.floor_number, run.map.current_position());
        if self.key != Some(key) {
            self.key = Some(key);
            let room = run.map.current_position();
            let variant = (run.root_seed
                ^ (room.x as u64).wrapping_mul(31)
                ^ (room.y as u64).wrapping_mul(73))
                % 3;
            self.dormant_ticks = 240 + variant as u32 * 60;
            self.tick = 0;
        }
        let previous = self.phase();
        self.tick = (self.tick + 1) % (self.dormant_ticks + WARNING_TICKS + ACTIVE_TICKS);
        previous != GratitudePhase::Warning && self.phase() == GratitudePhase::Warning
    }
    pub(super) fn phase(&self) -> GratitudePhase {
        if self.key.is_none() || self.tick < self.dormant_ticks {
            GratitudePhase::Dormant
        } else if self.tick < self.dormant_ticks + WARNING_TICKS {
            GratitudePhase::Warning
        } else {
            GratitudePhase::Active
        }
    }
    pub(super) fn warning_progress(&self) -> f32 {
        self.tick.saturating_sub(self.dormant_ticks) as f32 / WARNING_TICKS as f32
    }
    pub(super) fn matches(&self, run: &RunSession) -> bool {
        self.key == Some((run.root_seed, run.floor_number, run.map.current_position()))
            && run.map.current().gratitude
            && !run.map.current().cleared
            && run.phase == RunPhase::Playing
    }
    pub(super) fn movement_factor(&self, run: &RunSession, position: Vec2, dashing: bool) -> f32 {
        if !dashing
            && self.matches(run)
            && self.phase() == GratitudePhase::Active
            && position.distance_squared(circle_position(run.map.current().template))
                <= RADIUS * RADIUS
        {
            0.65
        } else {
            1.0
        }
    }
}

pub(super) fn tick_gratitude(
    mut clock: ResMut<GratitudeClock>,
    run: Res<RunWorld>,
    mut audio: ResMut<AudioCueQueue>,
) {
    if clock.advance(&run) {
        audio.emit(AudioCue::MenuConfirm, 0x6a71);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn room() -> RunSession {
        let mut run = RunSession::new(1, None);
        run.map.current_mut().gratitude = true;
        run.map.current_mut().cleared = false;
        run
    }
    #[test]
    fn cycle_has_full_warning_then_two_seconds_of_slow_and_dash_is_immune() {
        let mut run = room();
        let mut clock = GratitudeClock::default();
        let mut warnings = 0;
        while clock.phase() != GratitudePhase::Warning {
            warnings += usize::from(clock.advance(&run));
        }
        assert_eq!(warnings, 1);
        for _ in 0..74 {
            clock.advance(&run);
            assert_eq!(clock.phase(), GratitudePhase::Warning);
        }
        clock.advance(&run);
        assert_eq!(clock.movement_factor(&run, Vec2::ZERO, false), 0.65);
        assert_eq!(clock.movement_factor(&run, Vec2::ZERO, true), 1.0);
        assert_eq!(clock.movement_factor(&run, Vec2::X * 81.0, false), 1.0);
        for _ in 0..119 {
            clock.advance(&run);
        }
        assert_eq!(clock.phase(), GratitudePhase::Active);
        clock.advance(&run);
        assert_eq!(clock.phase(), GratitudePhase::Dormant);
        run.map.current_mut().cleared = true;
        clock.advance(&run);
        assert_eq!(clock.movement_factor(&run, Vec2::ZERO, false), 1.0);
    }
    #[test]
    fn restarting_or_changing_rooms_starts_dormant_without_rerolling_cycle() {
        let run = room();
        let mut clock = GratitudeClock::default();
        clock.advance(&run);
        let duration = clock.dormant_ticks;
        for _ in 0..400 {
            clock.advance(&run);
        }
        clock.reset();
        clock.advance(&run);
        assert_eq!(clock.dormant_ticks, duration);
        assert_eq!(clock.phase(), GratitudePhase::Dormant);
    }

    #[test]
    fn pause_and_hit_stop_gate_the_authoritative_clock() {
        let mut app = App::new();
        app.insert_resource(RunWorld(room()))
            .insert_resource(GameScreen::Gameplay)
            .init_resource::<GratitudeClock>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<HitStop>()
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(
                FixedUpdate,
                tick_gratitude
                    .run_if(gameplay_simulation_active)
                    .run_if(combat_not_stopped),
            );
        app.world_mut().run_schedule(FixedUpdate);
        let before = app.world().resource::<GratitudeClock>().clone();
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..100 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(*app.world().resource::<GratitudeClock>(), before);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        app.world_mut().resource_mut::<HitStop>().remaining = 1.0;
        for _ in 0..100 {
            app.world_mut().run_schedule(FixedUpdate);
        }
        assert_eq!(*app.world().resource::<GratitudeClock>(), before);
        app.world_mut().resource_mut::<HitStop>().remaining = 0.0;
        app.world_mut().run_schedule(FixedUpdate);
        assert_ne!(*app.world().resource::<GratitudeClock>(), before);
    }
}
