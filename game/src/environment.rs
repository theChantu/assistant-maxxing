use super::*;
use crate::gratitude::{GratitudeClock, GratitudePhase, RADIUS, circle_position};
use crate::support::SupportState;

type RoomKey = (u64, u32, GridPosition, RoomTemplate, RoomKind, bool);
#[derive(Component)]
pub(super) struct EnvironmentRoot(RoomKey);
#[derive(Component)]
pub(super) struct CircleSegment(u8);
#[derive(Component)]
pub(super) struct CircleFill;

const SAGE: Color = Color::srgb(0.25, 0.34, 0.29);
const PAINT: Color = Color::srgb(0.36, 0.41, 0.34);
const CREAM: Color = Color::srgb(0.78, 0.76, 0.64);
const PURPLE: Color = Color::srgb(0.36, 0.28, 0.40);

pub(super) fn room_sign(kind: RoomKind, template: RoomTemplate) -> &'static str {
    match kind {
        RoomKind::Start => "SOCIAL CONNECTION CENTER\nSINGLE OCCUPANCY ONLY",
        RoomKind::Reward => "FULFILLMENT SERVICES\nPLEASE WAIT FOR YOURSELF.",
        RoomKind::Respite => "REST IS PRODUCTIVE.\nPLEASE TRACK IT.",
        RoomKind::Boss => "YOUR PARTNER IS\nYOUR FUTURE SELF.",
        RoomKind::Combat => match template {
            RoomTemplate::Open => "PREPARATION COURT\nPARTICIPATION PENDING",
            RoomTemplate::TwinPillars => {
                "MUNICIPAL CONFIDENCE MONUMENTS\nDO NOT QUESTION THE PROCUREMENT PROCESS."
            }
            RoomTemplate::CenterBlock => "COMPLETE YOUR PREPARATION\nBEFORE PARTICIPATING.",
            _ => "CONNECTION PRACTICE\nPLEASE FACE AWAY FROM OTHERS.",
        },
    }
}

/// Decorative clusters have no collision authority. Solid faces remain inside
/// existing obstacle footprints; chairs and signage occupy the perimeter gutters.
fn dressing(kind: RoomKind, template: RoomTemplate, variant: u8) -> Vec<(Vec2, Vec2, Color)> {
    let mut art = vec![(Vec2::ZERO, ROOM_HALF_SIZE * 2.0, SAGE)];
    for x in [-440.0, 440.0] {
        art.push((Vec2::new(x, 0.0), Vec2::new(4.0, 480.0), PAINT));
    }
    for y in [-240.0, 240.0] {
        art.push((Vec2::new(0.0, y), Vec2::new(880.0, 4.0), PAINT));
    }
    art.push((Vec2::ZERO, Vec2::new(880.0, 4.0), PAINT));
    for x in [-220.0, 220.0] {
        art.push((Vec2::new(x, 0.0), Vec2::new(4.0, 480.0), PAINT));
    }
    for index in 0..4 {
        let y = -180.0 + index as f32 * 80.0;
        // Empty spectator seats face the wall-mounted metrics panel.
        art.push((Vec2::new(-588.0, y), Vec2::new(28.0, 20.0), PURPLE));
        art.push((Vec2::new(-604.0, y), Vec2::new(4.0, 28.0), CREAM));
    }
    art.push((Vec2::new(-620.0, 12.0), Vec2::new(12.0, 120.0), CREAM));
    for index in 0..3 {
        art.push((
            Vec2::new(-620.0, -24.0 + index as f32 * 28.0),
            Vec2::new(8.0, 12.0 + f32::from(variant) * 4.0),
            PURPLE,
        ));
    }
    match kind {
        RoomKind::Reward => {
            art.push((pod_scene::POD_POSITION, Vec2::new(136.0, 104.0), PAINT));
            art.push((
                pod_scene::POD_POSITION + Vec2::new(100.0, -48.0),
                Vec2::new(36.0, 4.0),
                CREAM,
            ));
        }
        RoomKind::Respite => {
            art.push((Vec2::new(584.0, -112.0), Vec2::new(32.0, 96.0), CREAM));
            art.push((Vec2::new(584.0, -136.0), Vec2::new(40.0, 40.0), PURPLE));
        }
        _ => {
            // Competing instructional court markings stay underneath combat.
            for index in 0..3 {
                art.push((
                    Vec2::new(100.0 + index as f32 * 20.0, 120.0),
                    Vec2::new(4.0, 120.0),
                    PAINT,
                ));
            }
        }
    }
    if template == RoomTemplate::BossArena {
        for y in [-110.0, 110.0] {
            art.push((Vec2::new(360.0, y), Vec2::new(48.0, 4.0), CREAM));
        }
    }
    art
}

#[derive(SystemParam)]
pub(super) struct EnvironmentView<'w> {
    run: Res<'w, RunWorld>,
    screen: Res<'w, GameScreen>,
    clock: Res<'w, GratitudeClock>,
}

pub(super) fn update_environment(
    mut commands: Commands,
    view: EnvironmentView,
    roots: Query<(Entity, &EnvironmentRoot)>,
    mut segments: Query<(&CircleSegment, &mut Sprite), Without<CircleFill>>,
    mut fills: Query<&mut Sprite, (With<CircleFill>, Without<CircleSegment>)>,
) {
    let room = view.run.map.current();
    let key = (
        view.run.root_seed,
        view.run.floor_number,
        view.run.map.current_position(),
        room.template,
        room.kind,
        room.gratitude,
    );
    let visible = view.run.connection.is_none()
        && !room.observation
        && *view.screen == GameScreen::Gameplay
        && (view.run.floor_number == 1 || room.gratitude);
    let mut found = false;
    for (entity, root) in &roots {
        if visible && root.0 == key {
            found = true;
        } else {
            commands.entity(entity).despawn();
        }
    }
    if visible && !found {
        let decorate = view.run.floor_number == 1;
        let variant = (view.run.root_seed % 3) as u8;
        commands
            .spawn((
                EnvironmentRoot(key),
                Transform::from_xyz(0.0, 0.0, -0.8),
                Visibility::Visible,
            ))
            .with_children(|parent| {
                if decorate {
                    for (index, (position, size, color)) in
                        dressing(room.kind, room.template, variant)
                            .into_iter()
                            .enumerate()
                    {
                        parent.spawn((
                            Sprite::from_color(color, size),
                            Transform::from_translation(position.extend(index as f32 * 0.001)),
                        ));
                    }
                    parent.spawn((
                        Text2d::new(room_sign(room.kind, room.template)),
                        TextFont {
                            font_size: FontSize::Px(12.0),
                            ..default()
                        },
                        TextColor(CREAM),
                        Transform::from_xyz(280.0, 272.0, 1.1),
                    ));
                    for (center, size) in room_obstacle_layout(room.template) {
                        if matches!(
                            room.template,
                            RoomTemplate::CenterBlock | RoomTemplate::SplitLane
                        ) {
                            parent.spawn((
                                Sprite::from_color(PURPLE, size - Vec2::splat(8.0)),
                                Transform::from_translation(center.extend(1.05)),
                            ));
                            parent.spawn((
                                Sprite::from_color(CREAM, Vec2::new(size.x - 24.0, 8.0)),
                                Transform::from_translation(
                                    (center + Vec2::Y * (size.y * 0.5 - 16.0)).extend(1.06),
                                ),
                            ));
                            parent.spawn((
                                Sprite::from_color(PAINT, Vec2::new(20.0, 28.0)),
                                Transform::from_translation(
                                    (center - Vec2::X * (size.x * 0.25)).extend(1.07),
                                ),
                            ));
                        }
                    }
                }
                if room.gratitude {
                    let center = circle_position(room.template);
                    for index in 0..24_u8 {
                        let angle = f32::from(index) * std::f32::consts::TAU / 24.0;
                        parent.spawn((
                            CircleSegment(index),
                            Sprite::from_color(PAINT, Vec2::splat(8.0)),
                            Transform::from_translation(
                                (center + Vec2::from_angle(angle) * RADIUS)
                                    .round()
                                    .extend(0.3),
                            ),
                        ));
                    }
                    for row in -19_i32..=19 {
                        let y = row as f32 * 4.0;
                        let width = ((RADIUS * RADIUS - y * y).sqrt() / 4.0).floor() * 8.0;
                        parent.spawn((
                            CircleFill,
                            Sprite::from_color(Color::NONE, Vec2::new(width, 4.0)),
                            Transform::from_translation((center + Vec2::Y * y).extend(0.2)),
                        ));
                    }
                    parent.spawn((
                        Text2d::new("PLEASE REMAIN PRESENT."),
                        TextFont {
                            font_size: FontSize::Px(12.0),
                            ..default()
                        },
                        TextColor(CREAM),
                        Transform::from_translation((center - Vec2::Y * 104.0).extend(0.3)),
                    ));
                }
            });
    }
    let phase = if view.clock.matches(&view.run) {
        view.clock.phase()
    } else {
        GratitudePhase::Dormant
    };
    for (segment, mut sprite) in &mut segments {
        sprite.color = match phase {
            GratitudePhase::Dormant => PAINT,
            GratitudePhase::Warning
                if f32::from(segment.0) / 24.0 <= view.clock.warning_progress() =>
            {
                Color::srgb(1.0, 0.8, 0.25)
            }
            GratitudePhase::Warning => CREAM,
            GratitudePhase::Active => Color::srgb(0.92, 0.62, 0.27),
        };
    }
    for mut sprite in &mut fills {
        sprite.color = if phase == GratitudePhase::Active {
            Color::srgba(0.92, 0.62, 0.27, 0.25)
        } else {
            Color::NONE
        };
    }
}

#[derive(Component)]
pub(super) struct SupportVisual {
    owner: Entity,
    shielded: bool,
    rupture: f32,
}
#[derive(Component)]
pub(super) struct SupportTongue;
#[derive(Component)]
pub(super) struct SupportStar;
#[derive(Component)]
pub(super) struct SupportText;

#[derive(Component)]
pub(super) struct DispenserMechanism {
    owner: Entity,
    part: DispenserPart,
}
enum DispenserPart {
    Shutter(f32),
    Bellows(u8),
    Lamp,
}

pub(super) fn spawn_dispenser_art(commands: &mut Commands, owner: Entity) {
    commands.entity(owner).with_children(|parent| {
        for (position, size, color) in [
            (Vec2::new(0.0, 4.0), Vec2::new(32.0, 36.0), CREAM),
            (Vec2::new(0.0, 8.0), Vec2::new(20.0, 12.0), SAGE),
            (Vec2::new(0.0, -8.0), Vec2::new(24.0, 4.0), PURPLE),
            (Vec2::new(-12.0, -24.0), Vec2::splat(8.0), PURPLE),
            (Vec2::new(12.0, -24.0), Vec2::splat(8.0), PURPLE),
        ] {
            parent.spawn((
                Sprite::from_color(color, size),
                Transform::from_translation(position.extend(0.03)),
            ));
        }
        for side in [-1.0, 1.0] {
            parent.spawn((
                DispenserMechanism {
                    owner,
                    part: DispenserPart::Shutter(side),
                },
                Sprite::from_color(CREAM, Vec2::new(10.0, 12.0)),
                Transform::from_xyz(side * 5.0, 8.0, 0.05),
            ));
        }
        for index in 0..4 {
            parent.spawn((
                DispenserMechanism {
                    owner,
                    part: DispenserPart::Bellows(index),
                },
                Sprite::from_color(Color::srgb(0.62, 0.36, 0.42), Vec2::new(4.0, 4.0)),
                Transform::from_xyz(-9.0 + f32::from(index) * 6.0, -14.0, 0.05),
            ));
        }
        parent.spawn((
            DispenserMechanism {
                owner,
                part: DispenserPart::Lamp,
            },
            Sprite::from_color(SAGE, Vec2::splat(4.0)),
            Transform::from_xyz(0.0, 20.0, 0.05),
        ));
    });
    commands.spawn((
        SupportVisual {
            owner,
            shielded: false,
            rupture: 0.0,
        },
        SupportTongue,
        Sprite::from_color(Color::srgb(0.74, 0.44, 0.46), Vec2::new(1.0, 8.0)),
        Transform::default(),
        Visibility::Hidden,
    ));
    commands
        .spawn((
            SupportVisual {
                owner,
                shielded: false,
                rupture: 0.0,
            },
            SupportStar,
            Transform::default(),
            Visibility::Hidden,
        ))
        .with_children(|parent| {
            for (size, angle) in [
                (Vec2::new(24.0, 8.0), 0.0),
                (Vec2::new(24.0, 8.0), std::f32::consts::FRAC_PI_2),
                (Vec2::splat(16.0), std::f32::consts::FRAC_PI_4),
            ] {
                parent.spawn((
                    Sprite::from_color(Color::srgb(1.0, 0.83, 0.25), size),
                    Transform::from_xyz(0.0, 0.0, 0.01).with_rotation(Quat::from_rotation_z(angle)),
                ));
            }
        });
    commands.spawn((
        SupportVisual {
            owner,
            shielded: false,
            rupture: 0.0,
        },
        SupportText,
        Text2d::new(""),
        TextFont {
            font_size: FontSize::Px(12.0),
            ..default()
        },
        TextColor(CREAM),
        Transform::default(),
        Visibility::Hidden,
    ));
}

pub(super) fn update_dispenser_mechanism(
    enemies: Query<&TestEnemy>,
    clock: crate::connection_presentation::PresentationClock,
    mut parts: Query<(&DispenserMechanism, &mut Sprite, &mut Transform)>,
) {
    for (mechanism, mut sprite, mut transform) in &mut parts {
        let Ok(enemy) = enemies.get(mechanism.owner) else {
            continue;
        };
        let opening = match enemy.support {
            SupportState::Seeking => 0.2,
            SupportState::Winding { remaining, .. } => (1.0 - remaining / 0.9).clamp(0.0, 1.0),
            SupportState::Shielding { .. } => 1.0,
            SupportState::Cooldown(_) => 0.0,
        };
        let opening = if clock.accessibility.flashes_enabled {
            opening
        } else {
            opening.floor()
        };
        match mechanism.part {
            DispenserPart::Shutter(side) => {
                transform.translation.x = side * (5.0 + (opening * 8.0).round())
            }
            DispenserPart::Bellows(index) => {
                sprite.custom_size = Some(Vec2::new(
                    4.0,
                    4.0 + (opening * (if index % 2 == 0 { 8.0 } else { 4.0 })).round(),
                ))
            }
            DispenserPart::Lamp => {
                sprite.color = match enemy.support {
                    SupportState::Shielding { .. } => Color::srgb(0.87, 0.66, 0.29),
                    SupportState::Cooldown(_) => PURPLE,
                    _ => SAGE,
                }
            }
        }
    }
}

type SupportArtQuery<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static mut SupportVisual,
        &'static mut Transform,
        &'static mut Visibility,
        Option<&'static mut Sprite>,
        Option<&'static mut Text2d>,
        Option<&'static SupportTongue>,
        Option<&'static SupportStar>,
    ),
    Without<TestEnemy>,
>;

pub(super) fn update_support_art(
    mut commands: Commands,
    enemies: Query<(&TestEnemy, &Transform)>,
    clock: crate::connection_presentation::PresentationClock,
    mut audio: ResMut<AudioCueQueue>,
    mut art: SupportArtQuery,
) {
    let reduced = !clock.accessibility.flashes_enabled;
    let advancing = clock.advancing();
    for (entity, mut visual, mut transform, mut visibility, sprite, text, tongue, star) in &mut art
    {
        let Ok((source, origin)) = enemies.get(visual.owner) else {
            commands.entity(entity).despawn();
            continue;
        };
        let target = source
            .support
            .target()
            .and_then(|target| enemies.get(target).ok());
        let shielded = target.is_some_and(|(enemy, _)| enemy.shield_source == Some(visual.owner));
        if advancing {
            visual.rupture = (visual.rupture - clock.time.delta_secs()).max(0.0);
            if visual.shielded && !shielded {
                visual.rupture = 0.22;
                if tongue.is_some() {
                    audio.emit(
                        AudioCue::Center(crate::audio::CenterSound::LinkBreak),
                        0xce10,
                    );
                }
            }
            visual.shielded = shielded;
        }
        if let Some(mut text) = text {
            transform.translation =
                boss_bark_position(origin.translation.truncate() + Vec2::Y * 60.0).extend(4.0);
            text.0 = match source.support {
                SupportState::Winding { .. } => "YOU DON'T OWE ANYONE VULNERABILITY.",
                SupportState::Cooldown(_) => "RECALIBRATING AFFIRMATION",
                _ => "",
            }
            .to_owned();
            *visibility = if *clock.screen == GameScreen::Gameplay && !text.0.is_empty() {
                Visibility::Visible
            } else {
                Visibility::Hidden
            };
            continue;
        }
        if visual.rupture > 0.0 && star.is_some() {
            *visibility = if matches!(*clock.screen, GameScreen::Gameplay | GameScreen::Paused) {
                Visibility::Visible
            } else {
                Visibility::Hidden
            };
            transform.scale = Vec3::splat(if reduced {
                0.65
            } else {
                0.65 + visual.rupture * 2.0
            });
            continue;
        }
        transform.scale = Vec3::ONE;
        let visible = matches!(*clock.screen, GameScreen::Gameplay | GameScreen::Paused)
            && target.is_some_and(|(enemy, _)| enemy.health > 0);
        *visibility = if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        };
        let Some((client, target)) = target.filter(|_| visible) else {
            continue;
        };
        let start = origin.translation.truncate();
        let end = target.translation.truncate();
        if tongue.is_some() {
            let progress = match source.support {
                SupportState::Winding { remaining, .. } => 1.0 - remaining / 0.9,
                _ => 1.0,
            };
            let vector = (end - start) * progress.clamp(0.0, 1.0);
            transform.translation = (start + vector * 0.5).round().extend(0.65);
            transform.rotation = Quat::from_rotation_z(vector.to_angle());
            if let Some(mut sprite) = sprite {
                sprite.custom_size =
                    Some(Vec2::new(vector.length(), if shielded { 6.0 } else { 4.0 }));
                sprite.color = if shielded {
                    Color::srgb(0.74, 0.58, 0.40)
                } else {
                    Color::srgb(0.60, 0.39, 0.43)
                };
            }
            if matches!(source.support, SupportState::Shielding { .. }) && !shielded {
                *visibility = Visibility::Hidden;
            }
        } else if star.is_some() {
            transform.translation = (end + Vec2::Y * (client.size.y * 0.5 + 16.0))
                .round()
                .extend(1.2);
            *visibility = if shielded {
                Visibility::Visible
            } else {
                Visibility::Hidden
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn support_interruption_is_local_freezes_on_pause_and_cleans_up_with_source() {
        let mut app = App::new();
        let mut time = Time::<()>::default();
        time.advance_by(std::time::Duration::from_millis(50));
        app.insert_resource(time)
            .insert_resource(GameScreen::Gameplay)
            .init_resource::<GameDialogue>()
            .init_resource::<HitStop>()
            .init_resource::<AudioCueQueue>()
            .init_resource::<CharacterVisualLibrary>()
            .insert_resource(AccessibilitySettings::from_preferences(
                &Preferences::default(),
            ))
            .add_systems(
                Startup,
                |mut commands: Commands, characters: Res<CharacterVisualLibrary>| {
                    spawn_enemy(
                        &mut commands,
                        0,
                        EncounterEnemyKind::Lunger,
                        0,
                        Vec2::ZERO,
                        &characters,
                    );
                    spawn_enemy(
                        &mut commands,
                        1,
                        EncounterEnemyKind::AffirmationDispenser,
                        0,
                        Vec2::new(100.0, 0.0),
                        &characters,
                    );
                },
            )
            .add_systems(
                Update,
                (update_support_art, update_dispenser_mechanism).chain(),
            );
        app.update();
        let mut enemies = app.world_mut().query::<(Entity, &TestEnemy)>();
        let source = enemies
            .iter(app.world())
            .find(|(_, enemy)| enemy.encounter_slot == 1)
            .unwrap()
            .0;
        let target = enemies
            .iter(app.world())
            .find(|(_, enemy)| enemy.encounter_slot == 0)
            .unwrap()
            .0;
        app.world_mut()
            .get_mut::<TestEnemy>(source)
            .unwrap()
            .support = SupportState::Shielding { target };
        app.world_mut()
            .get_mut::<TestEnemy>(target)
            .unwrap()
            .shield_source = Some(source);
        app.update();
        let mut shutters = app.world_mut().query::<(&DispenserMechanism, &Transform)>();
        assert!(
            shutters
                .iter(app.world())
                .filter(|(part, _)| matches!(part.part, DispenserPart::Shutter(_)))
                .all(|(_, transform)| transform.translation.x.abs() == 13.0)
        );
        app.world_mut()
            .get_mut::<TestEnemy>(source)
            .unwrap()
            .support = SupportState::Cooldown(3.0);
        app.world_mut()
            .get_mut::<TestEnemy>(target)
            .unwrap()
            .shield_source = None;
        app.update();
        let mut stars = app
            .world_mut()
            .query_filtered::<(&SupportVisual, &Visibility), With<SupportStar>>();
        assert_eq!(stars.single(app.world()).unwrap().0.rupture, 0.22);
        assert!(
            shutters
                .iter(app.world())
                .filter(|(part, _)| matches!(part.part, DispenserPart::Shutter(_)))
                .all(|(_, transform)| transform.translation.x.abs() == 5.0)
        );
        assert_eq!(*stars.single(app.world()).unwrap().1, Visibility::Visible);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Paused;
        for _ in 0..10 {
            app.update();
        }
        assert_eq!(stars.single(app.world()).unwrap().0.rupture, 0.22);
        *app.world_mut().resource_mut::<GameScreen>() = GameScreen::Gameplay;
        for _ in 0..10 {
            app.update();
        }
        assert_eq!(stars.single(app.world()).unwrap().0.rupture, 0.0);
        assert_eq!(*stars.single(app.world()).unwrap().1, Visibility::Hidden);
        assert_eq!(
            app.world().get::<TestEnemy>(source).unwrap().support,
            SupportState::Cooldown(3.0)
        );
        app.world_mut().despawn(source);
        app.update();
        let mut art = app.world_mut().query::<&SupportVisual>();
        assert_eq!(art.iter(app.world()).count(), 0);
    }
    #[test]
    fn decorations_are_bounded_and_circle_footprints_leave_open_routes() {
        for template in [
            RoomTemplate::Open,
            RoomTemplate::CenterBlock,
            RoomTemplate::TwinPillars,
            RoomTemplate::SplitLane,
        ] {
            assert!(dressing(RoomKind::Combat, template, 2).len() < 40);
            let center = circle_position(template);
            for (position, size) in room_obstacle_layout(template) {
                assert!(!overlaps(center, Vec2::splat(RADIUS * 2.0), position, size));
            }
            for direction in RoomDirection::ALL {
                assert!(center.distance(room_entry_position(direction)) > RADIUS + 100.0);
            }
            assert!(center.x.abs() + RADIUS < ROOM_HALF_SIZE.x - 100.0);
            assert!(center.y.abs() + RADIUS < ROOM_HALF_SIZE.y - 100.0);
        }
    }
}
