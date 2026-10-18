use super::*;
use crate::observation::{Observation, SEATS};

const SAGE: Color = Color::srgb(0.25, 0.34, 0.29);
const CREAM: Color = Color::srgb(0.78, 0.76, 0.64);
const PURPLE: Color = Color::srgb(0.36, 0.28, 0.40);
const PAINT: Color = Color::srgb(0.36, 0.41, 0.34);
// Clear of both the top-left HUD and the upper-right minimap.
const WINDOW: Vec2 = Vec2::new(200.0, 324.0);
const WINDOW_SIZE: Vec2 = Vec2::new(240.0, 40.0);
const _: () = assert!(WINDOW.x - WINDOW_SIZE.x * 0.5 > 70.0);
const _: () = assert!(WINDOW.x + WINDOW_SIZE.x * 0.5 < MAP_ORIGIN.x - 100.0);

#[derive(Clone, Copy)]
struct Cluster {
    position: Vec3,
    size: Vec2,
    color: Color,
}

fn add(art: &mut Vec<Cluster>, position: Vec2, size: Vec2, z: f32, color: Color) {
    art.push(Cluster {
        position: position.round().extend(z),
        size,
        color,
    });
}

/// All clusters use integer coordinates and a fixed population. Lighting lives
/// below actors/telegraphs; the mask cannot obscure authoritative combat visuals.
fn clusters(scene: &Observation, reduced: bool) -> Vec<Cluster> {
    let mut art = Vec::with_capacity(300);
    let t = scene.elapsed;
    let inspecting = (3.0..11.0).contains(&t);
    add(&mut art, Vec2::ZERO, ROOM_HALF_SIZE * 2.0, -0.8, SAGE);
    let court = if inspecting { Color::NONE } else { PAINT };
    for x in [-440.0, -220.0, 220.0, 440.0] {
        add(
            &mut art,
            Vec2::new(x, 0.0),
            Vec2::new(4.0, 480.0),
            -0.7,
            court,
        );
    }
    for y in [-240.0, 0.0, 240.0] {
        add(
            &mut art,
            Vec2::new(0.0, y),
            Vec2::new(880.0, 4.0),
            -0.7,
            court,
        );
    }
    add(
        &mut art,
        Vec2::ZERO,
        ROOM_HALF_SIZE * 2.0,
        -0.6,
        Color::srgba(0.035, 0.045, 0.07, scene.darkness(reduced)),
    );

    // Measured dotted sight lines, deliberately unlike solid attack lanes.
    let target = scene.target.unwrap_or(Vec2::ZERO);
    let diagram_color = Color::srgba(0.48, 0.55, 0.51, if inspecting { 0.65 } else { 0.0 });
    let progress = ((t - 3.0) / 2.0).clamp(0.0, 1.0);
    for anchor in [
        Vec2::new(-420.0, -220.0),
        Vec2::new(420.0, -220.0),
        Vec2::new(-420.0, 220.0),
        Vec2::new(420.0, 220.0),
    ] {
        for index in 0..32 {
            let fraction = index as f32 / 31.0;
            let point = (anchor.lerp(target, fraction) / 4.0).round() * 4.0;
            add(
                &mut art,
                point,
                Vec2::splat(4.0),
                -0.45,
                if fraction <= progress {
                    diagram_color
                } else {
                    Color::NONE
                },
            );
        }
    }
    for x in [-20.0, 20.0] {
        for y in [-24.0, 24.0] {
            add(
                &mut art,
                target + Vec2::new(x, y),
                Vec2::new(12.0, 4.0),
                -0.44,
                diagram_color,
            );
            add(
                &mut art,
                target + Vec2::new(x, y.signum() * 20.0),
                Vec2::new(4.0, 12.0),
                -0.44,
                diagram_color,
            );
        }
    }

    // Four fixtures switch off once each, then return once each. No flicker loop.
    for index in 0..4 {
        let origin = Vec2::new(-420.0 + index as f32 * 200.0, -276.0);
        let lit = t < 2.0 + index as f32 * 0.25 || t >= 11.0 + index as f32 * 0.5;
        add(&mut art, origin, Vec2::new(100.0, 16.0), 0.12, PURPLE);
        add(
            &mut art,
            origin,
            Vec2::new(80.0, 4.0),
            0.13,
            if lit { CREAM } else { PAINT },
        );
        // Pixel-stepped light pools remain floor-only.
        for row in 0..3 {
            add(
                &mut art,
                origin + Vec2::Y * (24.0 + row as f32 * 16.0),
                Vec2::new(88.0 + row as f32 * 16.0, 16.0),
                -0.55,
                Color::srgba(0.8, 0.78, 0.59, if lit { 0.035 } else { 0.0 }),
            );
        }
    }

    const DIRECTIONS: [Vec2; 8] = [
        Vec2::new(1.0, 0.0),
        Vec2::new(1.0, 1.0),
        Vec2::new(0.0, 1.0),
        Vec2::new(-1.0, 1.0),
        Vec2::new(-1.0, 0.0),
        Vec2::new(-1.0, -1.0),
        Vec2::new(0.0, -1.0),
        Vec2::new(1.0, -1.0),
    ];
    for (index, origin) in SEATS.into_iter().enumerate() {
        let facing = DIRECTIONS[usize::from(scene.seat_pose(index, reduced))];
        let side = Vec2::new(-facing.y, facing.x);
        add(&mut art, origin, Vec2::new(40.0, 40.0), 0.14, PAINT);
        add(
            &mut art,
            origin,
            Vec2::new(28.0, 28.0),
            0.15,
            if inspecting {
                Color::srgb(0.48, 0.31, 0.37)
            } else {
                PURPLE
            },
        );
        for offset in [-1.0, 0.0, 1.0] {
            add(
                &mut art,
                origin - facing * 12.0 + side * offset * 8.0,
                Vec2::splat(8.0),
                0.17,
                CREAM,
            );
        }
        for offset in [-1.0, 1.0] {
            add(
                &mut art,
                origin + side * offset * 12.0 + facing * 4.0,
                Vec2::splat(8.0),
                0.16,
                PURPLE,
            );
        }
        for (offset, size) in [
            (Vec2::new(0.0, 0.0), Vec2::new(4.0, 16.0)),
            (Vec2::new(4.0, 4.0), Vec2::new(8.0, 4.0)),
            (Vec2::new(-4.0, -4.0), Vec2::new(8.0, 4.0)),
        ] {
            add(
                &mut art,
                origin + offset,
                size,
                0.18,
                if inspecting {
                    Color::srgb(0.64, 0.37, 0.38)
                } else {
                    Color::NONE
                },
            );
        }
    }

    add(
        &mut art,
        WINDOW,
        WINDOW_SIZE + Vec2::splat(12.0),
        0.15,
        PURPLE,
    );
    add(
        &mut art,
        WINDOW,
        WINDOW_SIZE,
        0.16,
        Color::srgb(0.20, 0.29, 0.29),
    );
    // An enormous shoulder and a partial head pass behind the glass. Every
    // cluster is clipped to the window before the frosted layers are drawn.
    let crossing = ((t - 6.75) / 4.25).clamp(0.0, 1.0);
    let silhouette = WINDOW + Vec2::new(-260.0 + crossing * 520.0, -28.0);
    for (offset, size) in [
        (Vec2::new(0.0, 56.0), Vec2::new(44.0, 60.0)),
        (Vec2::new(-8.0, 48.0), Vec2::new(60.0, 44.0)),
        (Vec2::new(0.0, 12.0), Vec2::new(112.0, 40.0)),
        (Vec2::new(-16.0, -12.0), Vec2::new(176.0, 32.0)),
    ] {
        let center = silhouette + offset;
        let min = (center - size * 0.5).max(WINDOW - WINDOW_SIZE * 0.5);
        let max = (center + size * 0.5).min(WINDOW + WINDOW_SIZE * 0.5);
        let clipped = (max - min).max(Vec2::ZERO);
        add(
            &mut art,
            (min + max) * 0.5,
            clipped,
            0.17,
            if (6.75..11.0).contains(&t) {
                Color::srgb(0.08, 0.11, 0.14)
            } else {
                Color::NONE
            },
        );
    }
    add(
        &mut art,
        WINDOW,
        WINDOW_SIZE,
        0.18,
        Color::srgba(0.59, 0.65, 0.59, 0.28),
    );
    for index in 0..10 {
        add(
            &mut art,
            WINDOW + Vec2::new(-108.0 + index as f32 * 24.0, 0.0),
            Vec2::new(4.0, 40.0),
            0.19,
            Color::srgba(0.72, 0.75, 0.65, 0.22),
        );
    }
    // Wall-mounted announcement display, deliberately below the window.
    add(
        &mut art,
        Vec2::new(-240.0, 270.0),
        Vec2::new(360.0, 44.0),
        0.15,
        PURPLE,
    );
    art
}

type RoomKey = (u64, u32, GridPosition);
#[derive(Component)]
pub(super) struct ObservationRoot(RoomKey);
#[derive(Component)]
pub(super) struct ObservationCluster(usize);
#[derive(Component)]
pub(super) struct ObservationText(bool);

#[derive(SystemParam)]
pub(super) struct SceneView<'w> {
    run: Res<'w, RunWorld>,
    screen: Res<'w, GameScreen>,
    scene: Res<'w, Observation>,
    accessibility: Res<'w, AccessibilitySettings>,
    lab: Res<'w, CombatLab>,
}

pub(super) fn render_observation(
    mut commands: Commands,
    view: SceneView,
    roots: Query<(Entity, &ObservationRoot)>,
    mut sprites: Query<(&ObservationCluster, &mut Sprite, &mut Transform)>,
    mut texts: Query<(&ObservationText, &mut Text2d)>,
) {
    let visible = view.run.connection.is_none()
        && view.run.map.current().observation
        && *view.screen == GameScreen::Gameplay;
    let key = (
        view.run.root_seed,
        view.run.floor_number,
        view.run.map.current_position(),
    );
    let mut found = false;
    for (entity, root) in &roots {
        if visible && root.0 == key {
            found = true;
        } else {
            commands.entity(entity).despawn();
        }
    }
    if !visible {
        return;
    }
    let art = clusters(&view.scene, !view.accessibility.flashes_enabled);
    let announcement = if view.scene.elapsed >= 8.0 {
        "YOUR PRIVACY IS IMPORTANT TO US.\nPLEASE REMAIN VISIBLE."
    } else {
        "OBSERVATION COURT\nYOUR PROGRESS IS PERSONAL."
    };
    let lab = matches!(
        view.lab.current,
        Some(CombatLabEncounter::ObservationPreview | CombatLabEncounter::ObservationCombat)
    );
    let controls = if lab {
        format!(
            "OBSERVATION PREVIEW · {:?}{}\nR restart · N next beat · P play/pause",
            view.scene.beat(),
            if view.scene.held { " · HELD" } else { "" }
        )
    } else {
        String::new()
    };
    if !found {
        commands
            .spawn((
                ObservationRoot(key),
                Transform::default(),
                Visibility::Visible,
            ))
            .with_children(|parent| {
                for (index, piece) in art.iter().enumerate() {
                    parent.spawn((
                        ObservationCluster(index),
                        Sprite::from_color(piece.color, piece.size),
                        Transform::from_translation(piece.position),
                    ));
                }
                for (is_controls, text, position) in [
                    (false, announcement.to_owned(), Vec2::new(-240.0, 270.0)),
                    (true, controls.clone(), Vec2::new(0.0, -326.0)),
                ] {
                    parent.spawn((
                        ObservationText(is_controls),
                        Text2d::new(text),
                        TextFont {
                            font_size: FontSize::Px(12.0),
                            ..default()
                        },
                        TextColor(CREAM),
                        Transform::from_translation(position.extend(0.2)),
                    ));
                }
            });
    } else {
        for (part, mut sprite, mut transform) in &mut sprites {
            let piece = art[part.0];
            if sprite.color != piece.color {
                sprite.color = piece.color;
            }
            if sprite.custom_size != Some(piece.size) {
                sprite.custom_size = Some(piece.size);
            }
            if transform.translation != piece.position {
                transform.translation = piece.position;
            }
        }
        for (label, mut text) in &mut texts {
            let desired = if label.0 {
                controls.as_str()
            } else {
                announcement
            };
            if text.0 != desired {
                text.0 = desired.to_owned();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn art_is_fixed_population_pixel_aligned_and_floor_effects_stay_below_combat() {
        let mut scene = Observation::default();
        let count = clusters(&scene, false).len();
        assert!(count < 300);
        for frame in 0..140 {
            scene.elapsed = frame as f32 * 0.1;
            scene.target = Some(Vec2::new(104.0, 52.0));
            for reduced in [false, true] {
                let art = clusters(&scene, reduced);
                assert_eq!(art.len(), count);
                for part in art {
                    assert_eq!(part.position.truncate(), part.position.truncate().round());
                    assert!(part.position.z < 0.3);
                    assert!(part.size.min_element() >= 0.0);
                }
            }
        }
    }
}
