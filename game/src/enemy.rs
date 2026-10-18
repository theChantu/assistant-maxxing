use bevy::prelude::Vec2;

const LUNGER_ATTACK_RANGE: f32 = 275.0;
const LUNGER_PANIC_RANGE: f32 = 145.0;
const LUNGER_CHASE_SPEED: f32 = 220.0;
const LUNGER_RETREAT_SPEED: f32 = 170.0;
const LUNGER_ATTACK_SPEED: f32 = 760.0;
const COWARD_MINIMUM_DISTANCE: f32 = 250.0;
const COWARD_REPELLED_DISTANCE: f32 = 340.0;
const COWARD_MAXIMUM_DISTANCE: f32 = 430.0;
const COWARD_APPROACH_SPEED: f32 = 150.0;
const COWARD_RETREAT_SPEED: f32 = 220.0;
const BOSS_APPROACH_SPEED: f32 = 165.0;
const BOSS_PHASE_TWO_APPROACH_SPEED: f32 = 215.0;
const BOSS_CHARGE_SPEED: f32 = 700.0;
const BOSS_PHASE_TWO_CHARGE_SPEED: f32 = 860.0;
const MAX_CADENCE_MULTIPLIER: f32 = 1.5;
const BOSS_SPREAD_RADIANS: f32 = 0.24;
const GOON_SPIRAL_PROJECTILES: u8 = 12;
const GOON_SPIRAL_SAFE_HALF_ANGLE: f32 = 0.6;
const GOON_SPIRAL_ROTATION_STEP: f32 = 0.42;
const GOON_PHASE_TWO_ROTATION_STEP: f32 = -0.52;
const LUNGER_TELEGRAPH_DURATION: f32 = 0.55;
const LUNGER_ATTACK_DURATION: f32 = 0.18;
const COWARD_TELEGRAPH_DURATION: f32 = 0.65;
const ENEMY_PROJECTILE_RANGE: f32 = 860.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnemyArchetype {
    Lunger,
    RangedCoward,
    DinkTank,
    GoonKing,
    AccountabilityPartner,
    AffirmationDispenser,
    SupplyCart,
    VolunteerCoordinator,
    VolunteerBoss,
}

impl EnemyArchetype {
    pub(crate) const fn is_boss(self) -> bool {
        matches!(self, Self::DinkTank | Self::GoonKing | Self::VolunteerBoss)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnemyCue {
    Chase,
    Telegraph,
    Attack,
    Recover,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum EnemyAttackPattern {
    Lunge,
    SingleShot,
    Charge,
    Spread,
    TissueSpiral,
    Embrace,
    BoundarySweep,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EnemyProjectileRing {
    pub(crate) safe_direction: Vec2,
    pub(crate) rotation_radians: f32,
    pub(crate) projectile_count: u8,
    pub(crate) safe_half_angle: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EnemyAttackPreview {
    pub(crate) pattern: EnemyAttackPattern,
    pub(crate) direction: Vec2,
    pub(crate) progress: f32,
    pub(crate) maximum_distance: f32,
    pub(crate) spread_radians: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EnemyIntent {
    pub(crate) movement_direction: Vec2,
    pub(crate) speed: f32,
    pub(crate) can_damage: bool,
    pub(crate) aim_direction: Option<Vec2>,
    pub(crate) projectile_direction: Option<Vec2>,
    pub(crate) projectile_spread_radians: Option<f32>,
    pub(crate) projectile_ring: Option<EnemyProjectileRing>,
    pub(crate) attack_preview: Option<EnemyAttackPreview>,
    pub(crate) recovery_progress: Option<f32>,
    pub(crate) cue: EnemyCue,
}

impl EnemyIntent {
    pub(crate) const IDLE: Self = Self {
        movement_direction: Vec2::ZERO,
        speed: 0.0,
        can_damage: false,
        aim_direction: None,
        projectile_direction: None,
        projectile_spread_radians: None,
        projectile_ring: None,
        attack_preview: None,
        recovery_progress: None,
        cue: EnemyCue::Chase,
    };
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EnemyObservation {
    pub(crate) distance_to_player: f32,
    pub(crate) direction_to_player: Vec2,
    pub(crate) navigation_direction: Vec2,
    pub(crate) retreat_direction: Vec2,
    pub(crate) has_line_of_sight: bool,
    pub(crate) repelled: bool,
    pub(crate) health_fraction: f32,
    pub(crate) attacks_allowed: bool,
    pub(crate) cadence_multiplier: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EnemyBrain {
    archetype: EnemyArchetype,
    behavior: EnemyBehavior,
}

impl EnemyBrain {
    pub(crate) fn volunteer_attack(attack: u8) -> Self {
        Self {
            archetype: EnemyArchetype::VolunteerBoss,
            behavior: EnemyBehavior::Volunteer(
                crate::volunteer::Brain::new(EnemyArchetype::VolunteerBoss).with_attack(attack),
            ),
        }
    }
    pub(crate) fn volunteer(archetype: EnemyArchetype) -> Self {
        Self {
            archetype,
            behavior: EnemyBehavior::Volunteer(crate::volunteer::Brain::new(archetype)),
        }
    }
    pub(crate) fn assignment(self) -> bool {
        matches!(self.behavior,EnemyBehavior::Volunteer(brain) if brain.assignment())
    }
    pub(crate) const fn affirmation_dispenser() -> Self {
        Self {
            archetype: EnemyArchetype::AffirmationDispenser,
            behavior: EnemyBehavior::Dispenser { recovery: 0.0 },
        }
    }
    pub(crate) const fn accountability_partner() -> Self {
        Self {
            archetype: EnemyArchetype::AccountabilityPartner,
            behavior: EnemyBehavior::Partner(crate::partner::PartnerPhase::Reveal(1.0)),
        }
    }
    pub(crate) fn is_revealing(self) -> bool {
        matches!(
            self.behavior,
            EnemyBehavior::Partner(crate::partner::PartnerPhase::Reveal(_))
        )
    }

    pub(crate) fn reveal_progress(self) -> Option<f32> {
        match self.behavior {
            EnemyBehavior::Partner(crate::partner::PartnerPhase::Reveal(remaining)) => {
                Some((1.0 - remaining).clamp(0.0, 1.0))
            }
            _ => None,
        }
    }
    pub(crate) const fn lunger() -> Self {
        Self {
            archetype: EnemyArchetype::Lunger,
            behavior: EnemyBehavior::Lunger(LungerPhase::Chasing { attack_in: 0.75 }),
        }
    }

    pub(crate) const fn ranged_coward() -> Self {
        Self {
            archetype: EnemyArchetype::RangedCoward,
            behavior: EnemyBehavior::RangedCoward(CowardPhase::Repositioning { shot_in: 0.65 }),
        }
    }

    pub(crate) const fn goon_king() -> Self {
        Self {
            archetype: EnemyArchetype::GoonKing,
            behavior: EnemyBehavior::GoonKing(GoonKingPhase::Pursuing { attack_in: 1.0 }),
        }
    }

    pub(crate) const fn dink_tank() -> Self {
        Self {
            archetype: EnemyArchetype::DinkTank,
            behavior: EnemyBehavior::Boss(BossPhase::Pursuing {
                attack_in: 1.0,
                next_attack: BossAttack::Charge,
            }),
        }
    }

    pub(crate) const fn archetype(self) -> EnemyArchetype {
        self.archetype
    }

    pub(crate) fn with_opening_delay(mut self, delay: f32) -> Self {
        let delay = delay.clamp(0.0, 0.75);
        match &mut self.behavior {
            EnemyBehavior::Volunteer(brain) => brain.delay(delay),
            EnemyBehavior::Lunger(LungerPhase::Chasing { attack_in }) => *attack_in += delay,
            EnemyBehavior::RangedCoward(CowardPhase::Repositioning { shot_in }) => {
                *shot_in += delay;
            }
            EnemyBehavior::Boss(BossPhase::Pursuing { attack_in, .. }) => *attack_in += delay,
            EnemyBehavior::GoonKing(GoonKingPhase::Pursuing { attack_in }) => *attack_in += delay,
            _ => {}
        }
        self
    }

    pub(crate) fn tick(&mut self, delta: f32, observation: EnemyObservation) -> EnemyIntent {
        match self.behavior {
            EnemyBehavior::Volunteer(mut brain) => {
                let intent = brain.tick(delta, observation);
                self.behavior = EnemyBehavior::Volunteer(brain);
                intent
            }
            EnemyBehavior::Dispenser { recovery } => {
                let recovery = (recovery - delta).max(0.0);
                self.behavior = EnemyBehavior::Dispenser { recovery };
                if recovery > 0.0 {
                    EnemyIntent {
                        cue: EnemyCue::Recover,
                        ..EnemyIntent::IDLE
                    }
                } else {
                    EnemyIntent {
                        movement_direction: observation.navigation_direction,
                        speed: if observation.distance_to_player > 150.0
                            || !observation.has_line_of_sight
                        {
                            100.0
                        } else {
                            0.0
                        },
                        ..EnemyIntent::IDLE
                    }
                }
            }
            EnemyBehavior::Partner(phase) => {
                let phase = phase.advance(delta, observation);
                self.behavior = EnemyBehavior::Partner(phase);
                phase.intent(observation)
            }
            EnemyBehavior::Lunger(mut phase) => {
                phase = phase.advance(delta, observation);
                self.behavior = EnemyBehavior::Lunger(phase);
                lunger_intent(phase, observation)
            }
            EnemyBehavior::RangedCoward(mut phase) => {
                phase = phase.advance(delta, observation);
                self.behavior = EnemyBehavior::RangedCoward(phase);
                coward_intent(phase, observation)
            }
            EnemyBehavior::Boss(mut phase) => {
                phase = phase.advance(delta, observation);
                self.behavior = EnemyBehavior::Boss(phase);
                boss_intent(phase, observation)
            }
            EnemyBehavior::GoonKing(mut phase) => {
                phase = phase.advance(delta, observation);
                self.behavior = EnemyBehavior::GoonKing(phase);
                goon_king_intent(phase, observation)
            }
        }
    }

    pub(crate) const fn cue(self) -> EnemyCue {
        match self.behavior {
            EnemyBehavior::Volunteer(brain) => brain.cue(),
            EnemyBehavior::Dispenser { recovery } => {
                if recovery > 0.0 {
                    EnemyCue::Recover
                } else {
                    EnemyCue::Chase
                }
            }
            EnemyBehavior::Partner(phase) => phase.cue(),
            EnemyBehavior::Lunger(LungerPhase::Chasing { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Repositioning { .. })
            | EnemyBehavior::Boss(BossPhase::Pursuing { .. }) => EnemyCue::Chase,
            EnemyBehavior::GoonKing(GoonKingPhase::Pursuing { .. }) => EnemyCue::Chase,
            EnemyBehavior::Lunger(LungerPhase::Telegraphing { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Telegraphing { .. })
            | EnemyBehavior::Boss(BossPhase::ChargeTelegraph { .. })
            | EnemyBehavior::Boss(BossPhase::SpreadTelegraph { .. }) => EnemyCue::Telegraph,
            EnemyBehavior::GoonKing(GoonKingPhase::SpiralTelegraph { .. }) => EnemyCue::Telegraph,
            EnemyBehavior::Lunger(LungerPhase::Lunging { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Firing { .. })
            | EnemyBehavior::Boss(BossPhase::Charging { .. })
            | EnemyBehavior::Boss(BossPhase::FiringSpread { .. }) => EnemyCue::Attack,
            EnemyBehavior::GoonKing(
                GoonKingPhase::FiringSpiral { .. } | GoonKingPhase::BetweenPulses { .. },
            ) => EnemyCue::Attack,
            EnemyBehavior::Lunger(LungerPhase::Recovering { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Recovering { .. })
            | EnemyBehavior::Boss(BossPhase::Recovering { .. }) => EnemyCue::Recover,
            EnemyBehavior::GoonKing(GoonKingPhase::Recovering { .. }) => EnemyCue::Recover,
        }
    }

    pub(crate) fn interrupt_into_recovery(&mut self, duration: f32) {
        self.behavior = match self.behavior {
            EnemyBehavior::Volunteer(mut brain) => {
                brain.interrupt(duration);
                EnemyBehavior::Volunteer(brain)
            }
            EnemyBehavior::Dispenser { .. } => EnemyBehavior::Dispenser { recovery: duration },
            EnemyBehavior::Partner(_) => {
                EnemyBehavior::Partner(crate::partner::PartnerPhase::Recover(duration))
            }
            EnemyBehavior::Lunger(_) => EnemyBehavior::Lunger(LungerPhase::Recovering {
                remaining: duration,
                duration,
            }),
            EnemyBehavior::RangedCoward(_) => {
                EnemyBehavior::RangedCoward(CowardPhase::Recovering {
                    remaining: duration,
                    duration,
                })
            }
            EnemyBehavior::Boss(_) => EnemyBehavior::Boss(BossPhase::Recovering {
                remaining: duration,
                duration,
                next_attack: BossAttack::Spread,
            }),
            EnemyBehavior::GoonKing(_) => EnemyBehavior::GoonKing(GoonKingPhase::Recovering {
                remaining: duration,
                duration,
            }),
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum EnemyBehavior {
    Volunteer(crate::volunteer::Brain),
    Dispenser { recovery: f32 },
    Partner(crate::partner::PartnerPhase),
    Lunger(LungerPhase),
    RangedCoward(CowardPhase),
    Boss(BossPhase),
    GoonKing(GoonKingPhase),
}

fn lunger_intent(phase: LungerPhase, observation: EnemyObservation) -> EnemyIntent {
    match phase {
        LungerPhase::Chasing { .. } => {
            let (movement_direction, speed) =
                if observation.repelled && observation.distance_to_player < 210.0 {
                    (-observation.direction_to_player, LUNGER_RETREAT_SPEED)
                } else if observation.repelled && observation.distance_to_player < 270.0 {
                    (Vec2::ZERO, 0.0)
                } else {
                    (observation.navigation_direction, LUNGER_CHASE_SPEED)
                };
            EnemyIntent {
                movement_direction,
                speed,
                cue: EnemyCue::Chase,
                ..EnemyIntent::IDLE
            }
        }
        LungerPhase::Telegraphing {
            remaining,
            duration,
            direction,
        } => EnemyIntent {
            aim_direction: Some(direction),
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::Lunge,
                direction,
                progress: phase_progress(remaining, duration),
                maximum_distance: LUNGER_ATTACK_SPEED * LUNGER_ATTACK_DURATION,
                spread_radians: 0.0,
            }),
            cue: EnemyCue::Telegraph,
            ..EnemyIntent::IDLE
        },
        LungerPhase::Lunging {
            direction,
            duration,
            ..
        } => EnemyIntent {
            movement_direction: direction,
            speed: LUNGER_ATTACK_SPEED,
            can_damage: true,
            aim_direction: Some(direction),
            projectile_direction: None,
            projectile_spread_radians: None,
            projectile_ring: None,
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::Lunge,
                direction,
                progress: 1.0,
                maximum_distance: LUNGER_ATTACK_SPEED * duration,
                spread_radians: 0.0,
            }),
            recovery_progress: None,
            cue: EnemyCue::Attack,
        },
        LungerPhase::Recovering {
            remaining,
            duration,
        } => EnemyIntent {
            recovery_progress: Some(phase_progress(remaining, duration)),
            cue: EnemyCue::Recover,
            ..EnemyIntent::IDLE
        },
    }
}

fn coward_intent(phase: CowardPhase, observation: EnemyObservation) -> EnemyIntent {
    match phase {
        CowardPhase::Repositioning { .. } => {
            let minimum_distance = if observation.repelled {
                COWARD_REPELLED_DISTANCE
            } else {
                COWARD_MINIMUM_DISTANCE
            };
            let (movement_direction, speed) = if observation.distance_to_player < minimum_distance {
                (observation.retreat_direction, COWARD_RETREAT_SPEED)
            } else if !observation.has_line_of_sight
                || observation.distance_to_player > COWARD_MAXIMUM_DISTANCE
            {
                (observation.navigation_direction, COWARD_APPROACH_SPEED)
            } else {
                (Vec2::ZERO, 0.0)
            };
            EnemyIntent {
                movement_direction,
                speed,
                cue: EnemyCue::Chase,
                ..EnemyIntent::IDLE
            }
        }
        CowardPhase::Telegraphing {
            remaining,
            duration,
            direction,
        } => EnemyIntent {
            aim_direction: Some(direction),
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::SingleShot,
                direction,
                progress: phase_progress(remaining, duration),
                maximum_distance: ENEMY_PROJECTILE_RANGE,
                spread_radians: 0.0,
            }),
            cue: EnemyCue::Telegraph,
            ..EnemyIntent::IDLE
        },
        CowardPhase::Firing { direction } => EnemyIntent {
            aim_direction: Some(direction),
            projectile_direction: Some(direction),
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::SingleShot,
                direction,
                progress: 1.0,
                maximum_distance: ENEMY_PROJECTILE_RANGE,
                spread_radians: 0.0,
            }),
            cue: EnemyCue::Attack,
            ..EnemyIntent::IDLE
        },
        CowardPhase::Recovering {
            remaining,
            duration,
        } => EnemyIntent {
            recovery_progress: Some(phase_progress(remaining, duration)),
            cue: EnemyCue::Recover,
            ..EnemyIntent::IDLE
        },
    }
}

fn boss_intent(phase: BossPhase, observation: EnemyObservation) -> EnemyIntent {
    let phase_two = observation.health_fraction <= 0.5;
    match phase {
        BossPhase::Pursuing { .. } => {
            let (movement_direction, speed) =
                if observation.repelled && observation.distance_to_player < 220.0 {
                    (observation.retreat_direction, 110.0)
                } else {
                    (
                        observation.navigation_direction,
                        if phase_two {
                            BOSS_PHASE_TWO_APPROACH_SPEED
                        } else {
                            BOSS_APPROACH_SPEED
                        },
                    )
                };
            EnemyIntent {
                movement_direction,
                speed,
                cue: EnemyCue::Chase,
                ..EnemyIntent::IDLE
            }
        }
        BossPhase::ChargeTelegraph {
            remaining,
            duration,
            direction,
        } => EnemyIntent {
            aim_direction: Some(direction),
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::Charge,
                direction,
                progress: phase_progress(remaining, duration),
                maximum_distance: boss_charge_speed(phase_two) * boss_charge_duration(phase_two),
                spread_radians: 0.0,
            }),
            cue: EnemyCue::Telegraph,
            ..EnemyIntent::IDLE
        },
        BossPhase::SpreadTelegraph {
            remaining,
            duration,
            direction,
        } => EnemyIntent {
            aim_direction: Some(direction),
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::Spread,
                direction,
                progress: phase_progress(remaining, duration),
                maximum_distance: ENEMY_PROJECTILE_RANGE,
                spread_radians: BOSS_SPREAD_RADIANS,
            }),
            cue: EnemyCue::Telegraph,
            ..EnemyIntent::IDLE
        },
        BossPhase::Charging {
            direction,
            duration,
            ..
        } => EnemyIntent {
            movement_direction: direction,
            speed: boss_charge_speed(phase_two),
            can_damage: true,
            aim_direction: Some(direction),
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::Charge,
                direction,
                progress: 1.0,
                maximum_distance: boss_charge_speed(phase_two) * duration,
                spread_radians: 0.0,
            }),
            cue: EnemyCue::Attack,
            ..EnemyIntent::IDLE
        },
        BossPhase::FiringSpread { direction } => EnemyIntent {
            aim_direction: Some(direction),
            projectile_direction: Some(direction),
            projectile_spread_radians: Some(BOSS_SPREAD_RADIANS),
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::Spread,
                direction,
                progress: 1.0,
                maximum_distance: ENEMY_PROJECTILE_RANGE,
                spread_radians: BOSS_SPREAD_RADIANS,
            }),
            cue: EnemyCue::Attack,
            ..EnemyIntent::IDLE
        },
        BossPhase::Recovering {
            remaining,
            duration,
            ..
        } => EnemyIntent {
            recovery_progress: Some(phase_progress(remaining, duration)),
            cue: EnemyCue::Recover,
            ..EnemyIntent::IDLE
        },
    }
}

fn goon_king_intent(phase: GoonKingPhase, observation: EnemyObservation) -> EnemyIntent {
    let phase_two = observation.health_fraction <= 0.5;
    match phase {
        GoonKingPhase::Pursuing { .. } => EnemyIntent {
            movement_direction: observation.navigation_direction,
            speed: if phase_two {
                BOSS_PHASE_TWO_APPROACH_SPEED
            } else {
                BOSS_APPROACH_SPEED
            },
            cue: EnemyCue::Chase,
            ..EnemyIntent::IDLE
        },
        GoonKingPhase::SpiralTelegraph {
            remaining,
            duration,
            safe_direction,
        } => EnemyIntent {
            aim_direction: Some(safe_direction),
            attack_preview: Some(EnemyAttackPreview {
                pattern: EnemyAttackPattern::TissueSpiral,
                direction: safe_direction,
                progress: phase_progress(remaining, duration),
                maximum_distance: ENEMY_PROJECTILE_RANGE,
                spread_radians: GOON_SPIRAL_SAFE_HALF_ANGLE,
            }),
            cue: EnemyCue::Telegraph,
            ..EnemyIntent::IDLE
        },
        GoonKingPhase::FiringSpiral {
            safe_direction,
            rotation_radians,
            ..
        } => {
            let rotated_safe_direction = rotate(safe_direction, rotation_radians);
            EnemyIntent {
                aim_direction: Some(rotated_safe_direction),
                projectile_ring: Some(EnemyProjectileRing {
                    safe_direction,
                    rotation_radians,
                    projectile_count: GOON_SPIRAL_PROJECTILES,
                    safe_half_angle: GOON_SPIRAL_SAFE_HALF_ANGLE,
                }),
                attack_preview: Some(EnemyAttackPreview {
                    pattern: EnemyAttackPattern::TissueSpiral,
                    direction: rotated_safe_direction,
                    progress: 1.0,
                    maximum_distance: ENEMY_PROJECTILE_RANGE,
                    spread_radians: GOON_SPIRAL_SAFE_HALF_ANGLE,
                }),
                cue: EnemyCue::Attack,
                ..EnemyIntent::IDLE
            }
        }
        GoonKingPhase::BetweenPulses {
            safe_direction,
            rotation_radians,
            ..
        } => {
            let rotated_safe_direction = rotate(safe_direction, rotation_radians);
            EnemyIntent {
                aim_direction: Some(rotated_safe_direction),
                attack_preview: Some(EnemyAttackPreview {
                    pattern: EnemyAttackPattern::TissueSpiral,
                    direction: rotated_safe_direction,
                    progress: 1.0,
                    maximum_distance: ENEMY_PROJECTILE_RANGE,
                    spread_radians: GOON_SPIRAL_SAFE_HALF_ANGLE,
                }),
                cue: EnemyCue::Attack,
                ..EnemyIntent::IDLE
            }
        }
        GoonKingPhase::Recovering {
            remaining,
            duration,
        } => EnemyIntent {
            recovery_progress: Some(phase_progress(remaining, duration)),
            cue: EnemyCue::Recover,
            ..EnemyIntent::IDLE
        },
    }
}

fn rotate(direction: Vec2, radians: f32) -> Vec2 {
    let (sin, cos) = radians.sin_cos();
    Vec2::new(
        direction.x * cos - direction.y * sin,
        direction.x * sin + direction.y * cos,
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum LungerPhase {
    Chasing {
        attack_in: f32,
    },
    Telegraphing {
        remaining: f32,
        duration: f32,
        direction: Vec2,
    },
    Lunging {
        remaining: f32,
        duration: f32,
        direction: Vec2,
    },
    Recovering {
        remaining: f32,
        duration: f32,
    },
}

impl LungerPhase {
    fn advance(self, delta: f32, observation: EnemyObservation) -> Self {
        let paced_delta = delta
            * observation
                .cadence_multiplier
                .clamp(1.0, MAX_CADENCE_MULTIPLIER);
        let can_attack = observation.distance_to_player <= LUNGER_ATTACK_RANGE
            && observation.attacks_allowed
            && (!observation.repelled || observation.distance_to_player <= LUNGER_PANIC_RANGE);
        match self {
            Self::Chasing { attack_in } if can_attack && attack_in <= paced_delta => {
                Self::Telegraphing {
                    remaining: LUNGER_TELEGRAPH_DURATION,
                    duration: LUNGER_TELEGRAPH_DURATION,
                    direction: observation.direction_to_player,
                }
            }
            Self::Chasing { attack_in } if can_attack => Self::Chasing {
                attack_in: attack_in - paced_delta,
            },
            chasing @ Self::Chasing { .. } => chasing,
            Self::Telegraphing {
                remaining,
                duration: _,
                direction,
            } if remaining <= delta => Self::Lunging {
                remaining: LUNGER_ATTACK_DURATION,
                duration: LUNGER_ATTACK_DURATION,
                direction,
            },
            Self::Telegraphing {
                remaining,
                duration,
                direction,
            } => Self::Telegraphing {
                remaining: remaining - delta,
                duration,
                direction,
            },
            Self::Lunging { remaining, .. } if remaining <= delta => Self::Recovering {
                remaining: 0.45,
                duration: 0.45,
            },
            Self::Lunging {
                remaining,
                duration,
                direction,
            } => Self::Lunging {
                remaining: remaining - delta,
                duration,
                direction,
            },
            Self::Recovering { remaining, .. } if remaining <= paced_delta => {
                Self::Chasing { attack_in: 0.55 }
            }
            Self::Recovering {
                remaining,
                duration,
            } => Self::Recovering {
                remaining: remaining - paced_delta,
                duration,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CowardPhase {
    Repositioning {
        shot_in: f32,
    },
    Telegraphing {
        remaining: f32,
        duration: f32,
        direction: Vec2,
    },
    Firing {
        direction: Vec2,
    },
    Recovering {
        remaining: f32,
        duration: f32,
    },
}

impl CowardPhase {
    fn advance(self, delta: f32, observation: EnemyObservation) -> Self {
        let paced_delta = delta
            * observation
                .cadence_multiplier
                .clamp(1.0, MAX_CADENCE_MULTIPLIER);
        let can_shoot = observation.attacks_allowed
            && observation.has_line_of_sight
            && observation.distance_to_player >= COWARD_MINIMUM_DISTANCE
            && observation.distance_to_player <= COWARD_MAXIMUM_DISTANCE;
        match self {
            Self::Repositioning { shot_in } if can_shoot && shot_in <= paced_delta => {
                Self::Telegraphing {
                    remaining: COWARD_TELEGRAPH_DURATION,
                    duration: COWARD_TELEGRAPH_DURATION,
                    direction: observation.direction_to_player,
                }
            }
            Self::Repositioning { shot_in } if can_shoot => Self::Repositioning {
                shot_in: shot_in - paced_delta,
            },
            repositioning @ Self::Repositioning { .. } => repositioning,
            Self::Telegraphing {
                remaining,
                duration: _,
                direction,
            } if remaining <= delta => Self::Firing { direction },
            Self::Telegraphing {
                remaining,
                duration,
                direction,
            } => Self::Telegraphing {
                remaining: remaining - delta,
                duration,
                direction,
            },
            Self::Firing { .. } => Self::Recovering {
                remaining: 0.3,
                duration: 0.3,
            },
            Self::Recovering { remaining, .. } if remaining <= paced_delta => {
                Self::Repositioning { shot_in: 0.65 }
            }
            Self::Recovering {
                remaining,
                duration,
            } => Self::Recovering {
                remaining: remaining - paced_delta,
                duration,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum GoonKingPhase {
    Pursuing {
        attack_in: f32,
    },
    SpiralTelegraph {
        remaining: f32,
        duration: f32,
        safe_direction: Vec2,
    },
    FiringSpiral {
        pulses_remaining: u8,
        safe_direction: Vec2,
        rotation_radians: f32,
    },
    BetweenPulses {
        remaining: f32,
        pulses_remaining: u8,
        safe_direction: Vec2,
        rotation_radians: f32,
    },
    Recovering {
        remaining: f32,
        duration: f32,
    },
}

impl GoonKingPhase {
    fn advance(self, delta: f32, observation: EnemyObservation) -> Self {
        let phase_two = observation.health_fraction <= 0.5;
        let paced_delta = delta
            * observation
                .cadence_multiplier
                .clamp(1.0, MAX_CADENCE_MULTIPLIER);
        let telegraph_duration = if phase_two { 0.65 } else { 0.85 };
        let pulse_count = if phase_two { 5 } else { 3 };
        let pulse_interval = if phase_two { 0.2 } else { 0.3 };
        let rotation_step = if phase_two {
            GOON_PHASE_TWO_ROTATION_STEP
        } else {
            GOON_SPIRAL_ROTATION_STEP
        };
        match self {
            Self::Pursuing { attack_in }
                if attack_in <= paced_delta && observation.attacks_allowed =>
            {
                Self::SpiralTelegraph {
                    remaining: telegraph_duration,
                    duration: telegraph_duration,
                    safe_direction: observation.direction_to_player,
                }
            }
            Self::Pursuing { attack_in } => Self::Pursuing {
                attack_in: (attack_in - paced_delta).max(0.0),
            },
            Self::SpiralTelegraph {
                remaining,
                safe_direction,
                ..
            } if remaining <= delta => Self::FiringSpiral {
                pulses_remaining: pulse_count,
                safe_direction,
                rotation_radians: 0.0,
            },
            Self::SpiralTelegraph {
                remaining,
                duration,
                safe_direction,
            } => Self::SpiralTelegraph {
                remaining: remaining - delta,
                duration,
                safe_direction,
            },
            Self::FiringSpiral {
                pulses_remaining, ..
            } if pulses_remaining <= 1 => Self::Recovering {
                remaining: if phase_two { 0.48 } else { 0.65 },
                duration: if phase_two { 0.48 } else { 0.65 },
            },
            Self::FiringSpiral {
                pulses_remaining,
                safe_direction,
                rotation_radians,
            } => Self::BetweenPulses {
                remaining: pulse_interval,
                pulses_remaining: pulses_remaining - 1,
                safe_direction,
                rotation_radians: rotation_radians + rotation_step,
            },
            Self::BetweenPulses {
                remaining,
                pulses_remaining,
                safe_direction,
                rotation_radians,
            } if remaining <= delta => Self::FiringSpiral {
                pulses_remaining,
                safe_direction,
                rotation_radians,
            },
            Self::BetweenPulses {
                remaining,
                pulses_remaining,
                safe_direction,
                rotation_radians,
            } => Self::BetweenPulses {
                remaining: remaining - delta,
                pulses_remaining,
                safe_direction,
                rotation_radians,
            },
            Self::Recovering { remaining, .. } if remaining <= paced_delta => Self::Pursuing {
                attack_in: if phase_two { 0.45 } else { 0.7 },
            },
            Self::Recovering {
                remaining,
                duration,
            } => Self::Recovering {
                remaining: remaining - paced_delta,
                duration,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BossAttack {
    Charge,
    Spread,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BossPhase {
    Pursuing {
        attack_in: f32,
        next_attack: BossAttack,
    },
    ChargeTelegraph {
        remaining: f32,
        duration: f32,
        direction: Vec2,
    },
    Charging {
        remaining: f32,
        duration: f32,
        direction: Vec2,
    },
    SpreadTelegraph {
        remaining: f32,
        duration: f32,
        direction: Vec2,
    },
    FiringSpread {
        direction: Vec2,
    },
    Recovering {
        remaining: f32,
        duration: f32,
        next_attack: BossAttack,
    },
}

impl BossPhase {
    fn advance(self, delta: f32, observation: EnemyObservation) -> Self {
        let phase_two = observation.health_fraction <= 0.5;
        let paced_delta = delta
            * observation
                .cadence_multiplier
                .clamp(1.0, MAX_CADENCE_MULTIPLIER);
        match self {
            Self::Pursuing {
                attack_in,
                next_attack: BossAttack::Charge,
            } if attack_in <= paced_delta && observation.attacks_allowed => {
                let duration = if phase_two { 0.5 } else { 0.7 };
                Self::ChargeTelegraph {
                    remaining: duration,
                    duration,
                    direction: observation.direction_to_player,
                }
            }
            Self::Pursuing {
                attack_in,
                next_attack: BossAttack::Spread,
            } if attack_in <= paced_delta
                && observation.attacks_allowed
                && observation.has_line_of_sight =>
            {
                let duration = if phase_two { 0.45 } else { 0.65 };
                Self::SpreadTelegraph {
                    remaining: duration,
                    duration,
                    direction: observation.direction_to_player,
                }
            }
            Self::Pursuing {
                attack_in,
                next_attack,
            } => Self::Pursuing {
                attack_in: (attack_in - paced_delta).max(0.0),
                next_attack,
            },
            Self::ChargeTelegraph {
                remaining,
                duration: _,
                direction,
            } if remaining <= delta => Self::Charging {
                remaining: boss_charge_duration(phase_two),
                duration: boss_charge_duration(phase_two),
                direction,
            },
            Self::ChargeTelegraph {
                remaining,
                duration,
                direction,
            } => Self::ChargeTelegraph {
                remaining: remaining - delta,
                duration,
                direction,
            },
            Self::Charging { remaining, .. } if remaining <= delta => Self::Recovering {
                remaining: boss_recovery_duration(phase_two),
                duration: boss_recovery_duration(phase_two),
                next_attack: BossAttack::Spread,
            },
            Self::Charging {
                remaining,
                duration,
                direction,
            } => Self::Charging {
                remaining: remaining - delta,
                duration,
                direction,
            },
            Self::SpreadTelegraph {
                remaining,
                duration: _,
                direction,
            } if remaining <= delta => Self::FiringSpread { direction },
            Self::SpreadTelegraph {
                remaining,
                duration,
                direction,
            } => Self::SpreadTelegraph {
                remaining: remaining - delta,
                duration,
                direction,
            },
            Self::FiringSpread { .. } => Self::Recovering {
                remaining: boss_recovery_duration(phase_two),
                duration: boss_recovery_duration(phase_two),
                next_attack: BossAttack::Charge,
            },
            Self::Recovering {
                remaining,
                duration: _,
                next_attack,
            } if remaining <= paced_delta => Self::Pursuing {
                attack_in: if phase_two { 0.4 } else { 0.65 },
                next_attack,
            },
            Self::Recovering {
                remaining,
                duration,
                next_attack,
            } => Self::Recovering {
                remaining: remaining - paced_delta,
                duration,
                next_attack,
            },
        }
    }
}

fn phase_progress(remaining: f32, duration: f32) -> f32 {
    (1.0 - remaining / duration.max(f32::EPSILON)).clamp(0.0, 1.0)
}

fn boss_charge_speed(phase_two: bool) -> f32 {
    if phase_two {
        BOSS_PHASE_TWO_CHARGE_SPEED
    } else {
        BOSS_CHARGE_SPEED
    }
}

fn boss_charge_duration(phase_two: bool) -> f32 {
    if phase_two { 0.34 } else { 0.28 }
}

fn boss_recovery_duration(phase_two: bool) -> f32 {
    if phase_two { 0.4 } else { 0.55 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation() -> EnemyObservation {
        EnemyObservation {
            distance_to_player: 300.0,
            direction_to_player: Vec2::X,
            navigation_direction: Vec2::Y,
            retreat_direction: -Vec2::X,
            has_line_of_sight: true,
            repelled: false,
            health_fraction: 1.0,
            attacks_allowed: true,
            cadence_multiplier: 1.0,
        }
    }

    #[test]
    fn lunger_telegraphs_commits_and_recovers() {
        let mut brain = EnemyBrain::lunger();
        let telegraph = brain.tick(
            1.0,
            EnemyObservation {
                distance_to_player: 200.0,
                ..observation()
            },
        );
        assert_eq!(telegraph.cue, EnemyCue::Telegraph);
        assert_eq!(telegraph.aim_direction, Some(Vec2::X));
        assert!(!telegraph.can_damage);
        let preview = telegraph
            .attack_preview
            .expect("lunger previews its attack");
        assert_eq!(preview.pattern, EnemyAttackPattern::Lunge);
        assert_eq!(preview.direction, Vec2::X);
        assert_eq!(preview.progress, 0.0);

        let attack = brain.tick(
            0.55,
            EnemyObservation {
                distance_to_player: 200.0,
                direction_to_player: -Vec2::Y,
                ..observation()
            },
        );
        assert_eq!(attack.cue, EnemyCue::Attack);
        assert_eq!(attack.movement_direction, Vec2::X);
        assert_eq!(attack.speed, LUNGER_ATTACK_SPEED);
        assert!(attack.can_damage);

        let recovery = brain.tick(0.18, observation());
        assert_eq!(recovery.cue, EnemyCue::Recover);
        assert!(!recovery.can_damage);
    }

    #[test]
    fn opening_delay_staggers_an_enemies_first_attack() {
        let mut brain = EnemyBrain::lunger().with_opening_delay(0.5);
        let delayed = brain.tick(
            1.0,
            EnemyObservation {
                distance_to_player: 200.0,
                ..observation()
            },
        );
        assert_eq!(delayed.cue, EnemyCue::Chase);

        let telegraph = brain.tick(
            0.5,
            EnemyObservation {
                distance_to_player: 200.0,
                ..observation()
            },
        );
        assert_eq!(telegraph.cue, EnemyCue::Telegraph);
    }

    #[test]
    fn ranged_coward_requires_line_of_sight_and_commits_its_shot() {
        let mut brain = EnemyBrain::ranged_coward();
        let blocked = brain.tick(
            2.0,
            EnemyObservation {
                has_line_of_sight: false,
                ..observation()
            },
        );
        assert_eq!(blocked.cue, EnemyCue::Chase);
        assert_eq!(blocked.movement_direction, Vec2::Y);

        let telegraph = brain.tick(0.8, observation());
        assert_eq!(telegraph.cue, EnemyCue::Telegraph);
        assert_eq!(telegraph.aim_direction, Some(Vec2::X));
        assert_eq!(
            telegraph.attack_preview.map(|preview| preview.pattern),
            Some(EnemyAttackPattern::SingleShot)
        );
        let shot = brain.tick(
            0.65,
            EnemyObservation {
                direction_to_player: Vec2::Y,
                ..observation()
            },
        );
        assert_eq!(shot.cue, EnemyCue::Attack);
        assert_eq!(shot.projectile_direction, Some(Vec2::X));
    }

    #[test]
    fn ranged_coward_retreats_but_remains_dangerous_when_repelled() {
        let mut brain = EnemyBrain::ranged_coward();
        let retreat = brain.tick(
            0.1,
            EnemyObservation {
                distance_to_player: 200.0,
                repelled: true,
                ..observation()
            },
        );
        assert_eq!(retreat.movement_direction, -Vec2::X);
        assert_eq!(retreat.speed, COWARD_RETREAT_SPEED);
        assert_eq!(retreat.projectile_direction, None);

        let telegraph = brain.tick(
            0.8,
            EnemyObservation {
                distance_to_player: 350.0,
                repelled: true,
                ..observation()
            },
        );
        assert_eq!(telegraph.cue, EnemyCue::Telegraph);
    }

    #[test]
    fn repelled_lunger_attacks_when_cornered() {
        let mut brain = EnemyBrain::lunger();
        let telegraph = brain.tick(
            1.0,
            EnemyObservation {
                distance_to_player: 130.0,
                repelled: true,
                ..observation()
            },
        );

        assert_eq!(telegraph.cue, EnemyCue::Telegraph);
    }

    #[test]
    fn lunger_waits_until_the_player_is_in_range() {
        let mut brain = EnemyBrain::lunger();
        assert_eq!(brain.tick(10.0, observation()).cue, EnemyCue::Chase);
        assert_eq!(
            brain
                .tick(
                    0.74,
                    EnemyObservation {
                        distance_to_player: 200.0,
                        ..observation()
                    }
                )
                .cue,
            EnemyCue::Chase
        );
        assert_eq!(
            brain
                .tick(
                    0.01,
                    EnemyObservation {
                        distance_to_player: 200.0,
                        ..observation()
                    }
                )
                .cue,
            EnemyCue::Telegraph
        );
    }

    #[test]
    fn boss_alternates_committed_charge_and_spread_attacks() {
        let mut brain = EnemyBrain::dink_tank();
        let charge_warning = brain.tick(1.2, observation());
        assert_eq!(charge_warning.cue, EnemyCue::Telegraph);
        assert_eq!(
            charge_warning.attack_preview.map(|preview| preview.pattern),
            Some(EnemyAttackPattern::Charge)
        );
        let charge = brain.tick(
            0.7,
            EnemyObservation {
                direction_to_player: Vec2::Y,
                ..observation()
            },
        );
        assert!(charge.can_damage);
        assert_eq!(charge.movement_direction, Vec2::X);

        assert_eq!(brain.tick(0.28, observation()).cue, EnemyCue::Recover);
        assert_eq!(brain.tick(0.7, observation()).cue, EnemyCue::Chase);
        let spread_warning = brain.tick(0.9, observation());
        assert_eq!(spread_warning.cue, EnemyCue::Telegraph);
        assert_eq!(
            spread_warning.attack_preview.map(|preview| preview.pattern),
            Some(EnemyAttackPattern::Spread)
        );
        let spread = brain.tick(0.65, observation());
        assert_eq!(spread.projectile_direction, Some(Vec2::X));
        assert_eq!(spread.projectile_spread_radians, Some(BOSS_SPREAD_RADIANS));
    }

    #[test]
    fn boss_second_phase_increases_charge_speed() {
        let mut full_health = EnemyBrain::dink_tank();
        full_health.tick(1.2, observation());
        let first_phase = full_health.tick(0.7, observation());

        let mut half_health = EnemyBrain::dink_tank();
        half_health.tick(
            1.2,
            EnemyObservation {
                health_fraction: 0.5,
                ..observation()
            },
        );
        let second_phase = half_health.tick(
            0.5,
            EnemyObservation {
                health_fraction: 0.5,
                ..observation()
            },
        );

        assert!(second_phase.speed > first_phase.speed);
    }

    #[test]
    fn goon_king_uses_stationary_rotating_tissue_rings_instead_of_dink_attacks() {
        let mut brain = EnemyBrain::goon_king();
        let warning = brain.tick(1.2, observation());
        assert_eq!(warning.cue, EnemyCue::Telegraph);
        assert_eq!(
            warning.attack_preview.map(|preview| preview.pattern),
            Some(EnemyAttackPattern::TissueSpiral)
        );

        let first_pulse = brain.tick(0.85, observation());
        let first_ring = first_pulse.projectile_ring.expect("first tissue ring");
        assert_eq!(first_pulse.cue, EnemyCue::Attack);
        assert_eq!(first_pulse.movement_direction, Vec2::ZERO);
        assert!(!first_pulse.can_damage);
        assert_eq!(first_pulse.projectile_direction, None);
        assert_eq!(first_ring.projectile_count, GOON_SPIRAL_PROJECTILES);
        assert_eq!(first_ring.rotation_radians, 0.0);

        let between = brain.tick(0.01, observation());
        assert_eq!(between.cue, EnemyCue::Attack);
        assert_eq!(between.projectile_ring, None);
        let second_pulse = brain.tick(0.3, observation());
        assert_eq!(
            second_pulse
                .projectile_ring
                .expect("second tissue ring")
                .rotation_radians,
            GOON_SPIRAL_ROTATION_STEP
        );
    }

    #[test]
    fn goon_king_phase_two_reverses_and_accelerates_the_spiral() {
        let phase_two = EnemyObservation {
            health_fraction: 0.5,
            ..observation()
        };
        let mut brain = EnemyBrain::goon_king();
        brain.tick(1.2, phase_two);
        let first = brain.tick(0.65, phase_two);
        assert!(first.projectile_ring.is_some());
        brain.tick(0.01, phase_two);
        let second = brain.tick(0.2, phase_two);
        assert_eq!(
            second
                .projectile_ring
                .expect("phase-two second ring")
                .rotation_radians,
            GOON_PHASE_TWO_ROTATION_STEP
        );
    }

    #[test]
    fn approved_bosses_keep_distinct_controller_identity() {
        assert_eq!(
            EnemyBrain::dink_tank().archetype(),
            EnemyArchetype::DinkTank
        );
        assert_eq!(
            EnemyBrain::goon_king().archetype(),
            EnemyArchetype::GoonKing
        );
        assert!(EnemyBrain::dink_tank().archetype().is_boss());
        assert!(EnemyBrain::goon_king().archetype().is_boss());
    }

    #[test]
    fn sleeping_player_blocks_new_attack_telegraphs() {
        let sleeping = EnemyObservation {
            distance_to_player: 130.0,
            attacks_allowed: false,
            ..observation()
        };

        assert_eq!(
            EnemyBrain::lunger().tick(10.0, sleeping).cue,
            EnemyCue::Chase
        );
        assert_eq!(
            EnemyBrain::ranged_coward().tick(10.0, sleeping).cue,
            EnemyCue::Chase
        );
        assert_eq!(
            EnemyBrain::goon_king().tick(10.0, sleeping).cue,
            EnemyCue::Chase
        );
    }

    #[test]
    fn telegraph_progress_is_bounded_and_monotonic() {
        let mut brain = EnemyBrain::lunger();
        let start = brain.tick(
            1.0,
            EnemyObservation {
                distance_to_player: 200.0,
                ..observation()
            },
        );
        let middle = brain.tick(
            LUNGER_TELEGRAPH_DURATION * 0.5,
            EnemyObservation {
                distance_to_player: 200.0,
                ..observation()
            },
        );
        let start_progress = start.attack_preview.expect("preview exists").progress;
        let middle_progress = middle.attack_preview.expect("preview exists").progress;

        assert!((0.0..=1.0).contains(&start_progress));
        assert!((0.0..=1.0).contains(&middle_progress));
        assert!(middle_progress > start_progress);
    }

    #[test]
    fn spread_preview_matches_projectile_spread() {
        let mut brain = EnemyBrain::dink_tank();
        brain.tick(1.2, observation());
        brain.tick(0.7, observation());
        brain.tick(0.28, observation());
        brain.tick(0.7, observation());
        let warning = brain.tick(0.9, observation());
        let preview = warning.attack_preview.expect("spread preview exists");

        assert_eq!(preview.pattern, EnemyAttackPattern::Spread);
        assert_eq!(preview.spread_radians, BOSS_SPREAD_RADIANS);
    }
}
