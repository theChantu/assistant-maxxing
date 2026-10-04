use bevy::prelude::Vec2;

const LUNGER_ATTACK_RANGE: f32 = 235.0;
const LUNGER_CHASE_SPEED: f32 = 190.0;
const LUNGER_RETREAT_SPEED: f32 = 170.0;
const LUNGER_ATTACK_SPEED: f32 = 680.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnemyArchetype {
    Lunger,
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
    pub(crate) cue: EnemyCue,
}

impl EnemyIntent {
    pub(crate) const IDLE: Self = Self {
        movement_direction: Vec2::ZERO,
        speed: 0.0,
        can_damage: false,
        cue: EnemyCue::Chase,
    };
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EnemyObservation {
    pub(crate) distance_to_player: f32,
    pub(crate) direction_to_player: Vec2,
    pub(crate) navigation_direction: Vec2,
    pub(crate) repelled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EnemyBrain {
    pub(crate) archetype: EnemyArchetype,
    phase: LungerPhase,
}

impl EnemyBrain {
    pub(crate) const fn lunger() -> Self {
        Self {
            archetype: EnemyArchetype::Lunger,
            phase: LungerPhase::Chasing { attack_in: 1.0 },
        }
    }

    pub(crate) fn tick(&mut self, delta: f32, observation: EnemyObservation) -> EnemyIntent {
        match self.archetype {
            EnemyArchetype::Lunger => self.tick_lunger(delta, observation),
        }
    }

    pub(crate) const fn cue(self) -> EnemyCue {
        match self.phase {
            LungerPhase::Chasing { .. } => EnemyCue::Chase,
            LungerPhase::Telegraphing { .. } => EnemyCue::Telegraph,
            LungerPhase::Lunging { .. } => EnemyCue::Attack,
            LungerPhase::Recovering { .. } => EnemyCue::Recover,
        }
    }

    pub(crate) fn interrupt_into_recovery(&mut self, duration: f32) {
        self.phase = LungerPhase::Recovering {
            remaining: duration,
        };
    }

    fn tick_lunger(&mut self, delta: f32, observation: EnemyObservation) -> EnemyIntent {
        self.phase = self.phase.advance(delta, observation);
        match self.phase {
            LungerPhase::Chasing { .. } => chase_intent(observation),
            LungerPhase::Telegraphing { .. } => EnemyIntent {
                cue: EnemyCue::Telegraph,
                ..EnemyIntent::IDLE
            },
            LungerPhase::Lunging { direction, .. } => EnemyIntent {
                movement_direction: direction,
                speed: LUNGER_ATTACK_SPEED,
                can_damage: true,
                cue: EnemyCue::Attack,
            },
            LungerPhase::Recovering { .. } => EnemyIntent {
                cue: EnemyCue::Recover,
                ..EnemyIntent::IDLE
            },
        }
    }
}

fn chase_intent(observation: EnemyObservation) -> EnemyIntent {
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
        can_damage: false,
        cue: EnemyCue::Chase,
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
        match self {
            Self::Chasing { attack_in }
                if !observation.repelled
                    && observation.distance_to_player <= LUNGER_ATTACK_RANGE
                    && attack_in <= delta =>
            {
                Self::Telegraphing {
                    remaining: 0.55,
                    direction: observation.direction_to_player,
                }
            }
            Self::Chasing { attack_in }
                if !observation.repelled
                    && observation.distance_to_player <= LUNGER_ATTACK_RANGE =>
            {
                Self::Chasing {
                    attack_in: attack_in - delta,
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn observation() -> EnemyObservation {
        EnemyObservation {
            distance_to_player: 300.0,
            direction_to_player: Vec2::X,
            navigation_direction: Vec2::Y,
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
    fn repelled_lunger_retreats_then_holds_distance() {
        let mut retreating = EnemyBrain::lunger();
        let retreat = retreating.tick(
            0.1,
            EnemyObservation {
                distance_to_player: 180.0,
                repelled: true,
                ..observation()
            },
        );
        assert_eq!(retreat.movement_direction, -Vec2::X);
        assert_eq!(retreat.speed, LUNGER_RETREAT_SPEED);

        let mut holding = EnemyBrain::lunger();
        let hold = holding.tick(
            0.1,
            EnemyObservation {
                distance_to_player: 240.0,
                repelled: true,
                ..observation()
            },
        );
        assert_eq!(hold.movement_direction, Vec2::ZERO);
    }

    #[test]
    fn lunger_chase_speed_applies_pressure_without_matching_the_player() {
        let mut brain = EnemyBrain::lunger();
        let chase = brain.tick(0.1, observation());

        assert_eq!(chase.speed, LUNGER_CHASE_SPEED);
        assert!(chase.speed < 260.0);
    }

    #[test]
    fn lunger_waits_until_the_player_is_in_range() {
        let mut brain = EnemyBrain::lunger();
        let distant = brain.tick(10.0, observation());
        assert_eq!(distant.cue, EnemyCue::Chase);

        let close = brain.tick(
            0.99,
            EnemyObservation {
                distance_to_player: 200.0,
                ..observation()
            },
        );
        assert_eq!(close.cue, EnemyCue::Chase);
        let telegraph = brain.tick(
            0.01,
            EnemyObservation {
                distance_to_player: 200.0,
                ..observation()
            },
        );
        assert_eq!(telegraph.cue, EnemyCue::Telegraph);
    }
}
