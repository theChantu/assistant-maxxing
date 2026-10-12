use super::*;
use crate::pod::{PodOffer, PodState};

pub(super) const POD_POSITION: Vec2 = Vec2::new(-360.0, 140.0);

#[derive(SystemParam)]
pub(super) struct PodInteraction<'w> {
    run: ResMut<'w, RunWorld>,
    checkpoint: ResMut<'w, CheckpointRequest>,
    items: Res<'w, PlayerItems>,
    round: ResMut<'w, CombatRound>,
    visuals: Res<'w, ItemVisualLibrary>,
    characters: Res<'w, CharacterVisualLibrary>,
}

pub(super) fn manage_pods(
    mut commands: Commands,
    keys: Res<ButtonInput<KeyCode>>,
    mut state: PodInteraction,
    mut players: Query<(&mut Player, &Transform)>,
    shots: Query<(Entity, &Transform), With<Projectile>>,
) {
    if state.run.phase != RunPhase::Playing || !state.run.map.current().cleared {
        return;
    }
    let Ok((mut player, transform)) = players.single_mut() else {
        return;
    };
    if state.run.prepare_pod(
        state.items.equipment.equipped().map(|item| item.kind),
        player.health,
        player.max_health,
    ) {
        state.checkpoint.active();
    }
    let Some(pod) = state.run.map.current().pod else {
        return;
    };
    if pod.state != PodState::Sealed {
        return;
    }
    let shot = if pod.partner {
        shots.iter().find_map(|(entity, shot)| {
            overlaps(
                shot.translation.truncate(),
                PROJECTILE_SIZE,
                POD_POSITION,
                Vec2::new(88.0, 70.0),
            )
            .then_some(entity)
        })
    } else {
        None
    };
    let interact = keys.just_pressed(KeyCode::KeyF)
        && transform.translation.truncate().distance(POD_POSITION) <= 110.0;
    if shot.is_none() && !interact {
        return;
    }
    if let Some(entity) = shot {
        commands.entity(entity).despawn();
    }
    let offer = state
        .run
        .open_pod(shot.is_some(), player.health, player.max_health);
    if state
        .run
        .map
        .current()
        .pod
        .is_some_and(|pod| pod.state == PodState::Active)
    {
        spawn_enemy(
            &mut commands,
            0,
            EncounterEnemyKind::AccountabilityPartner,
            state.run.difficulty().health_bonus,
            POD_POSITION,
            &state.characters,
        );
        state.checkpoint.active();
    } else if let Some(offer) = offer {
        match offer {
            PodOffer::Recovery => {
                player.health = player.health.saturating_add(2).min(player.max_health)
            }
            PodOffer::Item(kind) => {
                spawn_item_pickup(
                    &mut commands,
                    &state.visuals,
                    kind,
                    POD_POSITION + Vec2::new(100.0, 0.0),
                );
                state.round.item_prompt_visible = true;
            }
        }
        state.checkpoint.active();
    }
}

#[derive(Component)]
pub(super) struct PodVisual;
#[derive(Component)]
pub(super) struct PodLabel;

pub(super) fn update_pod_visuals(
    mut commands: Commands,
    run: Res<RunWorld>,
    screen: Res<GameScreen>,
    time: Res<Time>,
    mut roots: Query<(Entity, &mut Transform), With<PodVisual>>,
    mut labels: Query<&mut Text2d, With<PodLabel>>,
) {
    let pod = run
        .map
        .current()
        .pod
        .filter(|pod| pod.state != PodState::Active);
    if *screen != GameScreen::Gameplay || !run.map.current().cleared || pod.is_none() {
        for (entity, _) in &roots {
            commands.entity(entity).despawn();
        }
        return;
    }
    let pod = pod.expect("visible pod");
    let label = if pod.state == PodState::Sealed && run.map.current().item_reward.is_some() {
        "FULFILLMENT POD\nCOLLECT YOUR LOOSE ITEM FIRST.".to_owned()
    } else if pod.state == PodState::Open {
        "FULFILLMENT DELIVERED".to_owned()
    } else {
        format!(
            "FULFILLMENT POD\n{}\nF · 1 VALIDATION TOKEN\n{}/{} TOKENS",
            pod.label(),
            run.tokens,
            run.upgrades.token_capacity()
        )
    };
    if roots.is_empty() {
        commands
            .spawn((
                PodVisual,
                Transform::from_translation(POD_POSITION.extend(0.35)),
                Visibility::Visible,
            ))
            .with_children(|parent| {
                for (index, (offset, size, color)) in [
                    (
                        Vec2::ZERO,
                        Vec2::new(88.0, 64.0),
                        Color::srgb(0.35, 0.43, 0.34),
                    ),
                    (
                        Vec2::new(0.0, 4.0),
                        Vec2::new(80.0, 48.0),
                        Color::srgb(0.88, 0.85, 0.71),
                    ),
                    (
                        Vec2::new(0.0, 0.0),
                        Vec2::new(80.0, 8.0),
                        Color::srgb(0.43, 0.28, 0.30),
                    ),
                    (
                        Vec2::new(0.0, 0.0),
                        Vec2::new(20.0, 12.0),
                        Color::srgb(0.73, 0.57, 0.29),
                    ),
                    (
                        Vec2::new(-28.0, -36.0),
                        Vec2::new(16.0, 8.0),
                        Color::srgb(0.71, 0.45, 0.44),
                    ),
                    (
                        Vec2::new(28.0, -36.0),
                        Vec2::new(16.0, 8.0),
                        Color::srgb(0.71, 0.45, 0.44),
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    parent.spawn((
                        Sprite::from_color(color, size),
                        Transform::from_translation(offset.extend(0.01 * index as f32)),
                    ));
                }
                parent.spawn((
                    PodLabel,
                    Text2d::new(label.clone()),
                    TextFont {
                        font_size: FontSize::Px(14.0),
                        ..default()
                    },
                    TextColor(Color::srgb(0.92, 0.91, 0.8)),
                    Transform::from_xyz(0.0, 82.0, 2.0),
                ));
            });
    }
    // A false pod visibly breathes and periodically displays its coercive fine print.
    for (_, mut transform) in &mut roots {
        transform.scale.y = if pod.partner && pod.state == PodState::Sealed {
            1.0 + (time.elapsed_secs() * 2.0).sin().max(0.0) * 0.08
        } else {
            1.0
        };
    }
    for mut text in &mut labels {
        **text = if pod.partner && (time.elapsed_secs() as u32).is_multiple_of(4) {
            format!("{label}\nYOUR DISCOMFORT IS RESISTANCE.")
        } else {
            label.clone()
        };
    }
}

#[derive(Component)]
pub(super) struct PartnerArm {
    owner: Entity,
    side: f32,
    hand: bool,
}
#[derive(Component)]
pub(super) struct PartnerLabel {
    owner: Entity,
}

pub(super) fn spawn_partner_art(commands: &mut Commands, owner: Entity) {
    commands.entity(owner).with_children(|parent| {
        parent.spawn((
            Sprite::from_color(Color::srgb(0.89, 0.85, 0.71), Vec2::new(64.0, 48.0)),
            Transform::from_xyz(0.0, 0.0, 0.02),
        ));
        parent.spawn((
            Sprite::from_color(Color::srgb(0.35, 0.20, 0.23), Vec2::new(56.0, 12.0)),
            Transform::from_xyz(0.0, 0.0, 0.03),
        ));
        for side in [-1.0, 1.0] {
            parent.spawn((
                PartnerArm {
                    owner,
                    side,
                    hand: false,
                },
                Sprite::from_color(Color::srgb(0.81, 0.67, 0.57), Vec2::new(16.0, 100.0)),
                Transform::default(),
            ));
            parent
                .spawn((
                    PartnerArm {
                        owner,
                        side,
                        hand: true,
                    },
                    Sprite::from_color(Color::srgb(0.88, 0.75, 0.63), Vec2::new(28.0, 24.0)),
                    Transform::default(),
                ))
                .with_children(|hand| {
                    for y in [-8.0, 0.0, 8.0] {
                        hand.spawn((
                            Sprite::from_color(Color::srgb(0.48, 0.64, 0.48), Vec2::new(8.0, 4.0)),
                            Transform::from_xyz(12.0, y, 0.01),
                        ));
                    }
                });
        }
    });
    commands.spawn((
        PartnerLabel { owner },
        Text2d::new("ACCOUNTABILITY PARTNER"),
        TextFont {
            font_size: FontSize::Px(14.0),
            ..default()
        },
        TextColor(Color::srgb(0.9, 0.85, 0.7)),
        Transform::default(),
    ));
}

type ArmQuery<'w, 's> = Query<
    'w,
    's,
    (
        &'static PartnerArm,
        &'static mut Transform,
        &'static mut Sprite,
    ),
    (Without<TestEnemy>, Without<PartnerLabel>),
>;
type LabelQuery<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static PartnerLabel,
        &'static mut Transform,
        &'static mut Text2d,
    ),
    (Without<TestEnemy>, Without<PartnerArm>),
>;

pub(super) fn update_partner_art(
    mut commands: Commands,
    enemies: Query<(&TestEnemy, &Transform)>,
    obstacles: Query<&RoomObstacle>,
    mut arms: ArmQuery,
    mut labels: LabelQuery,
) {
    let obstacles = obstacles.iter().copied().collect::<Vec<_>>();
    for (arm, mut transform, mut sprite) in &mut arms {
        let Ok((enemy, origin)) = enemies.get(arm.owner) else {
            continue;
        };
        let preview = enemy.intent.attack_preview;
        let direction = preview.map_or(Vec2::new(arm.side, 0.0), |preview| {
            if preview.pattern == EnemyAttackPattern::BoundarySweep {
                preview.direction
            } else {
                rotate_direction(preview.direction, arm.side * 0.6)
            }
        });
        let reach = if let Some(progress) = enemy.brain.reveal_progress() {
            24.0 + progress * 116.0
        } else {
            preview.map_or(60.0, |preview| preview.maximum_distance)
        };
        let reach = predicted_attack_distance(
            origin.translation.truncate(),
            direction,
            reach,
            8.0,
            &obstacles,
        );
        sprite.custom_size = Some(if arm.hand {
            Vec2::new(28.0, 24.0)
        } else {
            Vec2::new(reach, 16.0)
        });
        transform.translation = (direction
            * if arm.hand {
                (reach - 14.0).max(0.0)
            } else {
                reach * 0.5
            })
        .round()
        .extend(0.04);
        transform.rotation = Quat::from_rotation_z(direction.to_angle());
    }
    for (entity, label, mut transform, mut text) in &mut labels {
        let Ok((enemy, origin)) = enemies.get(label.owner) else {
            commands.entity(entity).despawn();
            continue;
        };
        transform.translation =
            boss_bark_position(origin.translation.truncate() + Vec2::Y * 88.0).extend(5.0);
        **text = if enemy.brain.is_revealing() {
            "ACCOUNTABILITY PARTNER\nI'M NOT LETTING YOU GIVE UP ON YOURSELF."
        } else if enemy.intent.cue == EnemyCue::Telegraph {
            "ACCOUNTABILITY PARTNER\nLET'S SIT WITH THAT."
        } else {
            "ACCOUNTABILITY PARTNER"
        }
        .to_owned();
    }
}
