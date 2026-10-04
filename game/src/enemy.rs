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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnemyArchetype {
    Lunger,
    RangedCoward,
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
    pub(crate) cue: EnemyCue,
}

impl EnemyIntent {
    pub(crate) const IDLE: Self = Self {
        movement_direction: Vec2::ZERO,
        speed: 0.0,
        can_damage: false,
        aim_direction: None,
        projectile_direction: None,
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

    pub(crate) const fn archetype(self) -> EnemyArchetype {
        match self.behavior {
            EnemyBehavior::Lunger(_) => EnemyArchetype::Lunger,
            EnemyBehavior::RangedCoward(_) => EnemyArchetype::RangedCoward,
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
        }
    }

    pub(crate) const fn cue(self) -> EnemyCue {
        match self.behavior {
            EnemyBehavior::Lunger(LungerPhase::Chasing { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Repositioning { .. }) => EnemyCue::Chase,
            EnemyBehavior::Lunger(LungerPhase::Telegraphing { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Telegraphing { .. }) => EnemyCue::Telegraph,
            EnemyBehavior::Lunger(LungerPhase::Lunging { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Firing { .. }) => EnemyCue::Attack,
            EnemyBehavior::Lunger(LungerPhase::Recovering { .. })
            | EnemyBehavior::RangedCoward(CowardPhase::Recovering { .. }) => EnemyCue::Recover,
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
        };
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum EnemyBehavior {
    Lunger(LungerPhase),
    RangedCoward(CowardPhase),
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
        let can_shoot = observation.has_line_of_sight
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
}
