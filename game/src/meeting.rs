//! Saved stages own completion; the placeholder director owns presentation only.
use super::*;
use crate::connection::{ConnectionRuntime, ConnectionStage, EMPTY_CHAIR};
const SIT_SECONDS: f32 = 0.6;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct MeetingRuntime {
    director: CutsceneDirector,
    remaining: f32,
    origin: Vec2,
    preview_applied: bool,
}
impl MeetingRuntime {
    pub(super) fn begin(&mut self, origin: Vec2) {
        self.resume();
        self.origin = origin;
        self.remaining = SIT_SECONDS;
    }
    pub(super) fn resume(&mut self) {
        self.director.play(CutsceneId::MeetingPlaceholder);
        self.remaining = 0.0;
        self.origin = EMPTY_CHAIR;
    }
    fn tick(&mut self, delta: f32, advance: bool, skip: bool) -> bool {
        if skip {
            return self.director.tick(0.0, false, true) == Some(CutsceneCompletion::FinishMeeting);
        }
        if self.remaining > 0.0 {
            self.remaining = (self.remaining - delta.max(0.0)).max(0.0);
            return false;
        }
        self.director.tick(delta, advance, false) == Some(CutsceneCompletion::FinishMeeting)
    }
}

#[derive(SystemParam)]
pub(super) struct MeetingState<'w, 's> {
    time: Res<'w, Time>,
    keys: Res<'w, ButtonInput<KeyCode>>,
    screen: Res<'w, GameScreen>,
    run: ResMut<'w, RunWorld>,
    runtime: ResMut<'w, ConnectionRuntime>,
    checkpoint: ResMut<'w, CheckpointRequest>,
    accessibility: Res<'w, AccessibilitySettings>,
    lab: Res<'w, CombatLab>,
    preview: Res<'w, MeetingPreview>,
    players: Query<'w, 's, (&'static mut Player, &'static mut Transform)>,
}
pub(super) fn update_meeting(mut state: MeetingState) {
    if *state.screen != GameScreen::Gameplay
        || state.run.connection != Some(ConnectionStage::Meeting)
    {
        return;
    }
    if state.runtime.meeting.director.beat_index().is_none() {
        state.runtime.meeting.resume();
    }
    let preview =
        state.lab.is_active() && state.lab.current == Some(CombatLabEncounter::ConnectionMeeting);
    if preview && !state.runtime.meeting.preview_applied {
        match *state.preview {
            MeetingPreview::Sitting => {
                state.runtime.meeting.begin(EMPTY_CHAIR - Vec2::Y * 28.0);
                state.runtime.meeting.remaining = 0.3;
            }
            MeetingPreview::Hold => {
                for _ in 0..3 {
                    state.runtime.meeting.tick(1.0, true, false);
                }
            }
            _ => {}
        }
        state.runtime.meeting.preview_applied = true;
    }
    if preview
        && *state.preview == MeetingPreview::Sitting
        && state.runtime.meeting.remaining > 0.0
        && !state.keys.just_pressed(KeyCode::Enter)
        && !state.keys.just_pressed(KeyCode::Backspace)
    {
        return;
    }
    if !state.accessibility.flashes_enabled
        || preview && *state.preview == MeetingPreview::Reduced
        || preview
            && *state.preview == MeetingPreview::Sitting
            && state.keys.just_pressed(KeyCode::Enter)
    {
        state.runtime.meeting.remaining = 0.0;
    }
    let done = state.runtime.meeting.tick(
        state.time.delta_secs(),
        state.keys.just_pressed(KeyCode::Enter) && !state.screen.is_changed(),
        state.keys.just_pressed(KeyCode::Backspace)
            || preview && *state.preview == MeetingPreview::Handoff,
    );
    if done {
        state.runtime.meeting.remaining = 0.0;
    }
    let progress = 1.0 - state.runtime.meeting.remaining / SIT_SECONDS;
    let position = state.runtime.meeting.origin.lerp(EMPTY_CHAIR, progress);
    if let Ok((mut player, mut transform)) = state.players.single_mut() {
        transform.translation = position.extend(1.0);
        player.knockback = Vec2::ZERO;
        player.dash_remaining = 0.0;
    }
    if done && state.run.advance_connection(ConnectionStage::Meeting) {
        state.checkpoint.active();
    }
}

#[derive(Resource, Default, PartialEq, Eq)]
pub(super) enum MeetingPreview {
    #[default]
    Conversation,
    Sitting,
    Hold,
    Reduced,
    Handoff,
}
impl MeetingPreview {
    pub(super) fn from_args() -> Self {
        std::env::args()
            .find_map(|arg| match arg.as_str() {
                "--meeting-preview=sitting" => Some(Self::Sitting),
                "--meeting-preview=hold" => Some(Self::Hold),
                "--meeting-preview=reduced" => Some(Self::Reduced),
                "--meeting-preview=handoff" => Some(Self::Handoff),
                _ => None,
            })
            .unwrap_or_default()
    }
}

#[derive(Component)]
pub(super) struct SeatedPlayer(Visibility);
#[derive(Component)]
pub(super) struct SeatedArt;
pub(super) fn render_seating(
    mut commands: Commands,
    run: Res<RunWorld>,
    runtime: Res<ConnectionRuntime>,
    screen: Res<GameScreen>,
    mut players: Query<(Entity, &mut Visibility, Option<&SeatedPlayer>), With<Player>>,
    art: Query<Entity, With<SeatedArt>>,
) {
    let seated = matches!(
        run.connection,
        Some(ConnectionStage::Meeting | ConnectionStage::Complete)
    ) && matches!(*screen, GameScreen::Gameplay | GameScreen::Paused);
    for (entity, mut visibility, original) in &mut players {
        if seated {
            if original.is_none() {
                commands.entity(entity).insert(SeatedPlayer(*visibility));
            }
            *visibility = Visibility::Hidden;
        } else if let Some(original) = original {
            *visibility = original.0;
            commands.entity(entity).remove::<SeatedPlayer>();
        }
    }
    for entity in &art {
        commands.entity(entity).despawn();
    }
    if !seated {
        return;
    }
    let progress = 1.0 - runtime.meeting.remaining / SIT_SECONDS;
    let center = runtime.meeting.origin.lerp(EMPTY_CHAIR, progress);
    let lift = (runtime.meeting.remaining / SIT_SECONDS * 8.0).round();
    commands
        .spawn((
            SeatedArt,
            Transform::from_translation(center.extend(1.1)),
            Visibility::Visible,
        ))
        .with_children(|parent| {
            for (offset, size, color) in [
                (
                    Vec2::new(0.0, 14.0 + lift),
                    Vec2::splat(12.0),
                    Color::srgb(0.75, 0.81, 0.73),
                ),
                (
                    Vec2::new(0.0, 0.0 + lift),
                    Vec2::new(20.0, 16.0),
                    Color::srgb(0.35, 0.85, 0.95),
                ),
                (
                    Vec2::new(-7.0, -12.0),
                    Vec2::new(6.0, 12.0),
                    Color::srgb(0.22, 0.38, 0.42),
                ),
                (
                    Vec2::new(7.0, -12.0),
                    Vec2::new(6.0, 12.0),
                    Color::srgb(0.22, 0.38, 0.42),
                ),
                (
                    Vec2::new(12.0, 0.0),
                    Vec2::new(8.0, 4.0),
                    Color::srgb(0.75, 0.81, 0.73),
                ),
            ] {
                parent.spawn((
                    Sprite::from_color(color, size),
                    Transform::from_translation(offset.extend(0.0)),
                ));
            }
        });
}

#[derive(Component)]
pub(super) struct MeetingCaption;
pub(super) fn render_meeting(
    mut commands: Commands,
    run: Res<RunWorld>,
    runtime: Res<ConnectionRuntime>,
    screen: Res<GameScreen>,
    captions: Query<Entity, With<MeetingCaption>>,
    lab: Res<CombatLab>,
) {
    for entity in &captions {
        commands.entity(entity).despawn();
    }
    let handoff = lab.is_active()
        && lab.current == Some(CombatLabEncounter::ConnectionMeeting)
        && run.connection == Some(ConnectionStage::Complete);
    if (run.connection != Some(ConnectionStage::Meeting) && !handoff)
        || !matches!(*screen, GameScreen::Gameplay | GameScreen::Paused)
    {
        return;
    }
    let text = if handoff {
        "EXTRACTION / DESCENT HANDOFF\n[The normal run now offers extraction or descent. Preview stops here.]"
    } else if runtime.meeting.remaining > 0.0 {
        "SITTING"
    } else {
        runtime
            .meeting
            .director
            .presentation()
            .map_or("", |view| view.text)
    };
    let exit = if lab.is_active() {
        "[P] PAUSE   [ESC] EXIT PREVIEW"
    } else {
        "[ESC] PAUSE"
    };
    let controls = if handoff {
        "[R] RESET   [ESC] RESTORE ORIGINAL RUN".to_owned()
    } else {
        format!("[ENTER] CONTINUE   [BACKSPACE] SKIP   {exit}")
    };
    commands
        .spawn((
            MeetingCaption,
            Sprite::from_color(Color::srgb(0.07, 0.10, 0.09), Vec2::new(820.0, 136.0)),
            Transform::from_xyz(0.0, -216.0, 9.0),
        ))
        .with_children(|parent| {
            parent.spawn((
                Text2d::new(format!(
                    "PSYCHOLOGICAL REPRESENTATION / UNAUTHORED SCENE\n{text}\n\n{controls}"
                )),
                TextFont {
                    font_size: FontSize::Px(14.0),
                    ..default()
                },
                TextColor(Color::srgb(0.95, 0.92, 0.78)),
                Transform::from_xyz(0.0, 0.0, 1.0),
            ));
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seating_blocks_advancement_and_hold_requires_input() {
        let mut meeting = MeetingRuntime::default();
        meeting.begin(Vec2::ZERO);
        assert!(!meeting.tick(0.6, true, false));
        for _ in 0..3 {
            assert!(!meeting.tick(1.0, true, false));
        }
        assert_eq!(meeting.director.beat_index(), Some(3));
        assert!(!meeting.tick(100.0, false, false));
        assert!(meeting.tick(1.0, true, false));
        assert!(!meeting.tick(1.0, true, false));
    }
    #[test]
    fn skip_and_resume_have_stable_boundaries() {
        let mut meeting = MeetingRuntime::default();
        meeting.begin(Vec2::ZERO);
        assert!(meeting.tick(0.0, false, true));
        assert!(!meeting.tick(0.0, false, true));
        meeting.resume();
        assert_eq!(meeting.remaining, 0.0);
        assert_eq!(meeting.origin, EMPTY_CHAIR);
        assert_eq!(meeting.director.beat_index(), Some(0));
        let snapshot = meeting.clone();
        meeting.tick(1.0, true, false);
        assert_ne!(meeting, snapshot);
        meeting = snapshot.clone();
        assert_eq!(meeting, snapshot);
    }
}
