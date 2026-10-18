//! Graybox presentation only. Solid partition sprites are built by connection.rs.
use super::*;
use crate::connection::{
    ASSESSMENT_PANEL, CONTINUE_PANEL, ConnectionRuntime, ConnectionStage, DETOUR_PANEL,
    EMPTY_CHAIR, SIDE_DOOR,
};

#[derive(Component)]
pub(super) struct CenterArt(String);

#[derive(SystemParam)]
pub(super) struct CenterView<'w, 's> {
    run: Res<'w, RunWorld>,
    runtime: Res<'w, ConnectionRuntime>,
    screen: Res<'w, GameScreen>,
    players: Query<'w, 's, &'static Transform, With<Player>>,
    lab: Res<'w, CombatLab>,
}

pub(super) fn render_connection(
    mut commands: Commands,
    view: CenterView,
    roots: Query<(Entity, &CenterArt)>,
) {
    let stage = view
        .run
        .connection
        .filter(|_| *view.screen == GameScreen::Gameplay);
    let Some(stage) = stage else {
        for (entity, _) in &roots {
            commands.entity(entity).despawn();
        }
        return;
    };
    let position = view
        .players
        .iter()
        .next()
        .map_or(Vec2::ZERO, |transform| transform.translation.truncate());
    let near_door = position.distance(SIDE_DOOR) < 60.0;
    let near_continue = position.distance(CONTINUE_PANEL) < 60.0;
    let near_detour = position.distance(DETOUR_PANEL) < 60.0;
    let near_assessment = position.distance(ASSESSMENT_PANEL) < 60.0;
    let near_chair = position.distance(EMPTY_CHAIR) < 64.0;
    let wave = stage == ConnectionStage::Reception
        && view.runtime.elapsed < 3.0
        && ((view.runtime.elapsed * 2.0) as u32).is_multiple_of(2);
    let pending = view
        .runtime
        .pending
        .map(|pending| (pending.target, (pending.remaining * 4.0).ceil() as u8));
    let key = format!(
        "{}:{}:{stage:?}:{pending:?}:{near_door}:{near_chair}:{near_continue}:{near_detour}:{near_assessment}:{wave}:{}:{}:{}",
        view.run.root_seed,
        view.run.floor_number,
        view.lab.is_active(),
        view.run.connection_progress.inspections,
        view.run.protective_charge
    );
    let mut found = false;
    for (entity, root) in &roots {
        if root.0 == key {
            found = true;
        } else {
            commands.entity(entity).despawn();
        }
    }
    if found {
        return;
    }
    let cream = Color::srgb(0.78, 0.76, 0.64);
    let purple = Color::srgb(0.36, 0.28, 0.40);
    let paint = Color::srgb(0.36, 0.41, 0.34);
    let prompt = if let Some(pending) = view.runtime.pending {
        if pending.remaining > 0.0 {
            "PARTITION CHANGING - STAND CLEAR"
        } else if stage == ConnectionStage::Reception {
            "RETURN LEFT TO THE PREPARATION AREA - PARTITION WAITING FOR CLEARANCE"
        } else {
            "OPENING ROUTE"
        }
    } else {
        match stage {
            ConnectionStage::Reception => "Walk toward the empty chair.",
            ConnectionStage::Diverted => {
                "Clear the Lunger. Automatic assistance pushes LEFT; dash clear or bait a wall slam."
            }
            ConnectionStage::Preparation if near_detour => {
                "[F] PREPARE FURTHER - optional fight; absorbs your next damaging hit."
            }
            ConnectionStage::Preparation if near_continue => {
                "[F] CONTINUE - decline the detour and proceed to the support encounter."
            }
            ConnectionStage::Preparation => {
                "Choose: CONTINUE toward the chairs, or PREPARE FURTHER to the left."
            }
            ConnectionStage::Detour => {
                "Clear both Lungers for one protective charge. No timer; they are still waiting."
            }
            ConnectionStage::DetourReward if near_continue => {
                "[F] CONTINUE - protection secured until used or the run ends."
            }
            ConnectionStage::DetourReward => {
                "PROTECTION SECURED - follow the route right to CONTINUE."
            }
            ConnectionStage::Support => {
                "Break the support link or flank the Dispenser. The gate opens after the encounter."
            }
            ConnectionStage::Readiness if near_door => "[F] GO ANYWAY",
            ConnectionStage::Readiness if near_assessment => {
                "[F] INSPECT READINESS - optional; the side door needs no approval."
            }
            ConnectionStage::Readiness => "The side door is ordinary. You can use it.",
            ConnectionStage::Approach if near_chair => {
                "[F] REACH THE CHAIR - meeting dialogue placeholder"
            }
            ConnectionStage::Approach => "Walk to the empty chair.",
            ConnectionStage::Complete => "MEETING PLACEHOLDER - narrative not yet authored.",
        }
    };
    commands
        .spawn((CenterArt(key), Transform::default(), Visibility::Visible))
        .with_children(|parent| {
            for (position, size, color, z) in [
                (
                    Vec2::ZERO,
                    ROOM_HALF_SIZE * 2.0,
                    Color::srgb(0.22, 0.29, 0.26),
                    -0.8,
                ),
                (
                    Vec2::new(390.0, 50.0),
                    Vec2::new(280.0, 320.0),
                    Color::srgb(0.33, 0.36, 0.28),
                    -0.7,
                ),
                (EMPTY_CHAIR, Vec2::new(40.0, 40.0), purple, 0.3),
                (
                    EMPTY_CHAIR + Vec2::Y * 20.0,
                    Vec2::new(40.0, 8.0),
                    cream,
                    0.31,
                ),
                (Vec2::new(470.0, 90.0), Vec2::new(40.0, 40.0), purple, 0.3),
                (Vec2::new(470.0, 110.0), Vec2::new(40.0, 8.0), cream, 0.31),
                (
                    Vec2::new(470.0, 100.0),
                    Vec2::new(24.0, 32.0),
                    Color::srgb(0.55, 0.56, 0.53),
                    0.4,
                ),
                (Vec2::new(470.0, 124.0), Vec2::splat(16.0), cream, 0.41),
                (
                    Vec2::new(490.0, if wave { 120.0 } else { 100.0 }),
                    Vec2::new(8.0, 20.0),
                    cream,
                    0.4,
                ),
                (Vec2::new(180.0, 100.0), Vec2::new(32.0, 72.0), purple, 0.3),
            ] {
                parent.spawn((
                    Sprite::from_color(color, size),
                    Transform::from_translation(position.extend(z)),
                ));
            }
            // Quiet floor wayfinding follows the safe lower route. It is not collision.
            // A distinct door leaf makes the ordinary exit legible even before its prompt.
            if !matches!(stage, ConnectionStage::Approach | ConnectionStage::Complete) {
                parent.spawn((
                    Sprite::from_color(Color::srgb(0.61, 0.55, 0.39), Vec2::new(28.0, 88.0)),
                    Transform::from_xyz(180.0, -160.0, 0.3),
                ));
                parent.spawn((
                    Sprite::from_color(cream, Vec2::new(8.0, 12.0)),
                    Transform::from_xyz(168.0, -160.0, 0.31),
                ));
            }
            for y in [-212.0, -108.0] {
                parent.spawn((
                    Sprite::from_color(cream, Vec2::new(32.0, 4.0)),
                    Transform::from_xyz(180.0, y, 0.3),
                ));
            }
            for index in 0..19 {
                parent.spawn((
                    Sprite::from_color(paint, Vec2::new(20.0, 4.0)),
                    Transform::from_xyz(-300.0 + index as f32 * 40.0, -160.0, -0.5),
                ));
            }
            if view.runtime.pending.is_some() && stage == ConnectionStage::Reception {
                parent.spawn((
                    Sprite::from_color(
                        Color::srgba(0.95, 0.78, 0.25, 0.45),
                        Vec2::new(48.0, 124.0),
                    ),
                    Transform::from_xyz(-160.0, 100.0, 0.35),
                ));
            }
            let announcement =
                if stage == ConnectionStage::Reception && view.runtime.pending.is_none() {
                    "CONNECTION CENTER\nPREPARATION CIRCUIT"
                } else if matches!(stage,ConnectionStage::Approach | ConnectionStage::Complete) {
                    "PREPARATION SESSION CLOSED."
                } else {
                    "YOU ARE NOT YET READY FOR\nAN UNSTRUCTURED INTERACTION."
                };
            let gate = if matches!(stage,ConnectionStage::Approach | ConnectionStage::Complete) {
                "ASSESSMENT SESSION CLOSED."
            } else if stage == ConnectionStage::Readiness {
                crate::connection_progress::ASSESSMENTS[usize::from(view.run.connection_progress.inspections)]
            } else {
                "READINESS ASSESSMENT"
            };
            for (text, position, size) in [
                (announcement, Vec2::new(-340.0, 230.0), 12.0),
                (
                    "PREPARATION CIRCUIT",
                    Vec2::new(0.0, 230.0),
                    12.0,
                ),
                (
                    "WAITING FIGURE\n[IDENTITY TBD]",
                    Vec2::new(440.0, 180.0),
                    12.0,
                ),
                (gate, Vec2::new(0.0, 180.0), 12.0),
                (if matches!(stage,ConnectionStage::Preparation | ConnectionStage::DetourReward) { "CONTINUE\n[F] COMMIT TO MAIN ROUTE" } else { "SIDE DOOR\nGO ANYWAY" }, Vec2::new(65.0, -240.0), 12.0),
                (if stage == ConnectionStage::Preparation { "[F] PREPARE FURTHER\nONE ADDITIONAL LAYER OF PROTECTION.\nNext damaging hit absorbed; lasts until used or run ends." } else { "" },Vec2::new(-340.0,-260.0),10.0),
                (prompt, Vec2::new(0.0, -326.0), 14.0),
                (
                    if view.lab.is_active() {
                        "R restart fixture - F12 next fixture - Escape restore original run"
                    } else {
                        ""
                    },
                    Vec2::new(0.0, -348.0),
                    12.0,
                ),
            ] {
                parent.spawn((
                    Text2d::new(text),
                    TextFont {
                        font_size: FontSize::Px(size),
                        ..default()
                    },
                    TextColor(cream),
                    Transform::from_translation(position.extend(0.5)),
                ));
            }
        });
}
