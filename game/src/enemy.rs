use bevy::prelude::Vec2;

const LUNGER_ATTACK_RANGE: f32 = 235.0;
const LUNGER_PANIC_RANGE: f32 = 145.0;
const LUNGER_CHASE_SPEED: f32 = 190.0;
const LUNGER_RETREAT_SPEED: f32 = 170.0;
const LUNGER_ATTACK_SPEED: f32 = 680.0;
const COWARD_MINIMUM_DISTANCE: f32 = 250.0;
const COWARD_REPELLED_DISTANCE: f32 = 340.0;
const COWARD_MAXIMUM_DISTANCE: f32 = 430.0;
const COWARD_APPROACH_SPEED: f32 = 150.0;
const COWARD_RETREAT_SPEED: f32 = 220.0;
const BOSS_APPROACH_SPEED: f32 = 125.0;
const BOSS_PHASE_TWO_APPROACH_SPEED: f32 = 165.0;
const BOSS_CHARGE_SPEED: f32 = 640.0;
const BOSS_PHASE_TWO_CHARGE_SPEED: f32 = 780.0;
const BOSS_SPREAD_RADIANS: f32 = 0.24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnemyArchetype {
    Lunger,
    RangedCoward,
    BossPlaceholder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnemyCue {
    Chase,
    Telegraph,
    Attack,
    Recover,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EnemyIntent {
    pub(crate) movement_direction: Vec2,
    pub(crate) speed: f32,
    pub(crate) can_damage: bool,
    pub(crate) aim_direction: Option<Vec2>,
    pub(crate) projectile_direction: Option<Vec2>,
    pub(crate) projectile_spread_radians: Option<f32>,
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
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EnemyBrain {
    behavior: EnemyBehavior,
}

impl EnemyBrain {
    pub(crate) const fn lunger() -> Self {
        Self {
            behavior: EnemyBehavior::Lunger(LungerPhase::Chasing { attack_in: 1.0 }),
        }
    }

    pub(crate) const fn ranged_coward() -> Self {
        Self {
            behavior: EnemyBehavior::RangedCoward(CowardPhase::Repositioning { shot_in: 0.8 }),
        }
    }

    pub(crate) const fn boss_placeholder() -> Self {
        Self {
            behavior: EnemyBehavior::Boss(BossPhase::Pursuing {
                attack_in: 1.2,
                next_attack: BossAttack::Charge,
            }),
        }
    }

    pub(crate) const fn archetype(self) -> EnemyArchetype {
        match self.behavior {
            EnemyBehavior::Lunger(_) => EnemyArchetype::Lunger,
            EnemyBehavior::RangedCoward(_) => EnemyArchetype::RangedCoward,
            EnemyBehavior::Boss(_) => EnemyArchetype::BossPlaceholder,
        }
    }

    pub(crate) fn tick(&mut self, delta: f32, observation: EnemyObservation) -> EnemyIntent {
        match self.behavior {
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
        }
    }

    pub(crate) const fn cue(self) -> EnemyCue {
        match self.behavior {
            EnemyBehavior::Lunger(LungerPhase::Chasing { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Repositioning { .. })
            | EnemyBehavior::Boss(BossPhase::Pursuing { .. }) => EnemyCue::Chase,
            EnemyBehavior::Lunger(LungerPhase::Telegraphing { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Telegraphing { .. })
            | EnemyBehavior::Boss(BossPhase::ChargeTelegraph { .. })
            | EnemyBehavior::Boss(BossPhase::SpreadTelegraph { .. }) => EnemyCue::Telegraph,
            EnemyBehavior::Lunger(LungerPhase::Lunging { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Firing { .. })
            | EnemyBehavior::Boss(BossPhase::Charging { .. })
            | EnemyBehavior::Boss(BossPhase::FiringSpread { .. }) => EnemyCue::Attack,
            EnemyBehavior::Lunger(LungerPhase::Recovering { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Recovering { .. })
            | EnemyBehavior::Boss(BossPhase::Recovering { .. }) => EnemyCue::Recover,
        }
    }

    pub(crate) fn interrupt_into_recovery(&mut self, duration: f32) {
        self.behavior = match self.behavior {
            EnemyBehavior::Lunger(_) => EnemyBehavior::Lunger(LungerPhase::Recovering {
                remaining: duration,
            }),
            EnemyBehavior::RangedCoward(_) => {
                EnemyBehavior::RangedCoward(CowardPhase::Recovering {
                    remaining: duration,
                })
            }
            EnemyBehavior::Boss(_) => EnemyBehavior::Boss(BossPhase::Recovering {
                remaining: duration,
                next_attack: BossAttack::Spread,
            }),
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum EnemyBehavior {
    Lunger(LungerPhase),
    RangedCoward(CowardPhase),
    Boss(BossPhase),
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
        LungerPhase::Telegraphing { direction, .. } => EnemyIntent {
            aim_direction: Some(direction),
            cue: EnemyCue::Telegraph,
            ..EnemyIntent::IDLE
        },
        LungerPhase::Lunging { direction, .. } => EnemyIntent {
            movement_direction: direction,
            speed: LUNGER_ATTACK_SPEED,
            can_damage: true,
            aim_direction: Some(direction),
            projectile_direction: None,
            projectile_spread_radians: None,
            cue: EnemyCue::Attack,
        },
        LungerPhase::Recovering { .. } => EnemyIntent {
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
        CowardPhase::Telegraphing { direction, .. } => EnemyIntent {
            aim_direction: Some(direction),
            cue: EnemyCue::Telegraph,
            ..EnemyIntent::IDLE
        },
        CowardPhase::Firing { direction } => EnemyIntent {
            aim_direction: Some(direction),
            projectile_direction: Some(direction),
            cue: EnemyCue::Attack,
            ..EnemyIntent::IDLE
        },
        CowardPhase::Recovering { .. } => EnemyIntent {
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
        BossPhase::ChargeTelegraph { direction, .. }
        | BossPhase::SpreadTelegraph { direction, .. } => EnemyIntent {
            aim_direction: Some(direction),
            cue: EnemyCue::Telegraph,
            ..EnemyIntent::IDLE
        },
        BossPhase::Charging { direction, .. } => EnemyIntent {
            movement_direction: direction,
            speed: if phase_two {
                BOSS_PHASE_TWO_CHARGE_SPEED
            } else {
                BOSS_CHARGE_SPEED
            },
            can_damage: true,
            aim_direction: Some(direction),
            cue: EnemyCue::Attack,
            ..EnemyIntent::IDLE
        },
        BossPhase::FiringSpread { direction } => EnemyIntent {
            aim_direction: Some(direction),
            projectile_direction: Some(direction),
            projectile_spread_radians: Some(BOSS_SPREAD_RADIANS),
            cue: EnemyCue::Attack,
            ..EnemyIntent::IDLE
        },
        BossPhase::Recovering { .. } => EnemyIntent {
            cue: EnemyCue::Recover,
            ..EnemyIntent::IDLE
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum LungerPhase {
    Chasing { attack_in: f32 },
    Telegraphing { remaining: f32, direction: Vec2 },
    Lunging { remaining: f32, direction: Vec2 },
    Recovering { remaining: f32 },
}

impl LungerPhase {
    fn advance(self, delta: f32, observation: EnemyObservation) -> Self {
        let can_attack = observation.distance_to_player <= LUNGER_ATTACK_RANGE
            && observation.attacks_allowed
            && (!observation.repelled || observation.distance_to_player <= LUNGER_PANIC_RANGE);
        match self {
            Self::Chasing { attack_in } if can_attack && attack_in <= delta => Self::Telegraphing {
                remaining: 0.55,
                direction: observation.direction_to_player,
            },
            Self::Chasing { attack_in } if can_attack => Self::Chasing {
                attack_in: attack_in - delta,
            },
            chasing @ Self::Chasing { .. } => chasing,
            Self::Telegraphing {
                remaining,
                direction,
            } if remaining <= delta => Self::Lunging {
                remaining: 0.18,
                direction,
            },
            Self::Telegraphing {
                remaining,
                direction,
            } => Self::Telegraphing {
                remaining: remaining - delta,
                direction,
            },
            Self::Lunging { remaining, .. } if remaining <= delta => {
                Self::Recovering { remaining: 0.65 }
            }
            Self::Lunging {
                remaining,
                direction,
            } => Self::Lunging {
                remaining: remaining - delta,
                direction,
            },
            Self::Recovering { remaining } if remaining <= delta => {
                Self::Chasing { attack_in: 0.8 }
            }
            Self::Recovering { remaining } => Self::Recovering {
                remaining: remaining - delta,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CowardPhase {
    Repositioning { shot_in: f32 },
    Telegraphing { remaining: f32, direction: Vec2 },
    Firing { direction: Vec2 },
    Recovering { remaining: f32 },
}

impl CowardPhase {
    fn advance(self, delta: f32, observation: EnemyObservation) -> Self {
        let can_shoot = observation.attacks_allowed
            && observation.has_line_of_sight
            && observation.distance_to_player >= COWARD_MINIMUM_DISTANCE
            && observation.distance_to_player <= COWARD_MAXIMUM_DISTANCE;
        match self {
            Self::Repositioning { shot_in } if can_shoot && shot_in <= delta => {
                Self::Telegraphing {
                    remaining: 0.65,
                    direction: observation.direction_to_player,
                }
            }
            Self::Repositioning { shot_in } if can_shoot => Self::Repositioning {
                shot_in: shot_in - delta,
            },
            repositioning @ Self::Repositioning { .. } => repositioning,
            Self::Telegraphing {
                remaining,
                direction,
            } if remaining <= delta => Self::Firing { direction },
            Self::Telegraphing {
                remaining,
                direction,
            } => Self::Telegraphing {
                remaining: remaining - delta,
                direction,
            },
            Self::Firing { .. } => Self::Recovering { remaining: 0.45 },
            Self::Recovering { remaining } if remaining <= delta => {
                Self::Repositioning { shot_in: 1.0 }
            }
            Self::Recovering { remaining } => Self::Recovering {
                remaining: remaining - delta,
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
        direction: Vec2,
    },
    Charging {
        remaining: f32,
        direction: Vec2,
    },
    SpreadTelegraph {
        remaining: f32,
        direction: Vec2,
    },
    FiringSpread {
        direction: Vec2,
    },
    Recovering {
        remaining: f32,
        next_attack: BossAttack,
    },
}

impl BossPhase {
    fn advance(self, delta: f32, observation: EnemyObservation) -> Self {
        let phase_two = observation.health_fraction <= 0.5;
        match self {
            Self::Pursuing {
                attack_in,
                next_attack: BossAttack::Charge,
            } if attack_in <= delta && observation.attacks_allowed => Self::ChargeTelegraph {
                remaining: if phase_two { 0.5 } else { 0.7 },
                direction: observation.direction_to_player,
            },
            Self::Pursuing {
                attack_in,
                next_attack: BossAttack::Spread,
            } if attack_in <= delta
                && observation.attacks_allowed
                && observation.has_line_of_sight =>
            {
                Self::SpreadTelegraph {
                    remaining: if phase_two { 0.45 } else { 0.65 },
                    direction: observation.direction_to_player,
                }
            }
            Self::Pursuing {
                attack_in,
                next_attack,
            } => Self::Pursuing {
                attack_in: (attack_in - delta).max(0.0),
                next_attack,
            },
            Self::ChargeTelegraph {
                remaining,
                direction,
            } if remaining <= delta => Self::Charging {
                remaining: if phase_two { 0.34 } else { 0.28 },
                direction,
            },
            Self::ChargeTelegraph {
                remaining,
                direction,
            } => Self::ChargeTelegraph {
                remaining: remaining - delta,
                direction,
            },
            Self::Charging { remaining, .. } if remaining <= delta => Self::Recovering {
                remaining: if phase_two { 0.5 } else { 0.7 },
                next_attack: BossAttack::Spread,
            },
            Self::Charging {
                remaining,
                direction,
            } => Self::Charging {
                remaining: remaining - delta,
                direction,
            },
            Self::SpreadTelegraph {
                remaining,
                direction,
            } if remaining <= delta => Self::FiringSpread { direction },
            Self::SpreadTelegraph {
                remaining,
                direction,
            } => Self::SpreadTelegraph {
                remaining: remaining - delta,
                direction,
            },
            Self::FiringSpread { .. } => Self::Recovering {
                remaining: if phase_two { 0.5 } else { 0.7 },
                next_attack: BossAttack::Charge,
            },
            Self::Recovering {
                remaining,
                next_attack,
            } if remaining <= delta => Self::Pursuing {
                attack_in: if phase_two { 0.6 } else { 0.9 },
                next_attack,
            },
            Self::Recovering {
                remaining,
                next_attack,
            } => Self::Recovering {
                remaining: remaining - delta,
                next_attack,
            },
        }
    }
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
                    0.99,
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
        let mut brain = EnemyBrain::boss_placeholder();
        assert_eq!(brain.tick(1.2, observation()).cue, EnemyCue::Telegraph);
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
        assert_eq!(brain.tick(0.9, observation()).cue, EnemyCue::Telegraph);
        let spread = brain.tick(0.65, observation());
        assert_eq!(spread.projectile_direction, Some(Vec2::X));
        assert_eq!(spread.projectile_spread_radians, Some(BOSS_SPREAD_RADIANS));
    }

    #[test]
    fn boss_second_phase_increases_charge_speed() {
        let mut full_health = EnemyBrain::boss_placeholder();
        full_health.tick(1.2, observation());
        let first_phase = full_health.tick(0.7, observation());

        let mut half_health = EnemyBrain::boss_placeholder();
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
            EnemyBrain::boss_placeholder().tick(10.0, sleeping).cue,
            EnemyCue::Chase
        );
    }
}
