use crate::enemy::{
    EnemyAttackPattern, EnemyAttackPreview, EnemyCue, EnemyIntent, EnemyObservation,
};
use bevy::prelude::Vec2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PartnerPhase {
    Reveal(f32),
    Pursue(f32),
    Warning {
        remaining: f32,
        direction: Vec2,
        sweep: bool,
    },
    Attack {
        remaining: f32,
        direction: Vec2,
        sweep: bool,
    },
    Recover(f32),
}

impl PartnerPhase {
    pub(crate) const fn cue(self) -> EnemyCue {
        match self {
            Self::Reveal(_) | Self::Warning { .. } => EnemyCue::Telegraph,
            Self::Pursue(_) => EnemyCue::Chase,
            Self::Attack { .. } => EnemyCue::Attack,
            Self::Recover(_) => EnemyCue::Recover,
        }
    }
    pub(crate) fn advance(self, delta: f32, observation: EnemyObservation) -> Self {
        match self {
            Self::Reveal(t) if t <= delta => Self::Pursue(0.6),
            Self::Reveal(t) => Self::Reveal(t - delta),
            Self::Pursue(t)
                if t <= delta
                    && observation.attacks_allowed
                    && observation.distance_to_player < 330.0
                    && observation.has_line_of_sight =>
            {
                Self::Warning {
                    remaining: 0.75,
                    direction: observation.direction_to_player,
                    sweep: observation.distance_to_player > 165.0,
                }
            }
            Self::Pursue(t) => Self::Pursue((t - delta).max(0.0)),
            Self::Warning {
                remaining,
                direction,
                sweep,
            } if remaining <= delta => Self::Attack {
                remaining: if sweep { 0.8 } else { 0.35 },
                direction,
                sweep,
            },
            Self::Warning {
                remaining,
                direction,
                sweep,
            } => Self::Warning {
                remaining: remaining - delta,
                direction,
                sweep,
            },
            Self::Attack { remaining, .. } if remaining <= delta => Self::Recover(1.0),
            Self::Attack {
                remaining,
                direction,
                sweep,
            } => Self::Attack {
                remaining: remaining - delta,
                direction,
                sweep,
            },
            Self::Recover(t) if t <= delta => Self::Pursue(0.55),
            Self::Recover(t) => Self::Recover(t - delta),
        }
    }
    pub(crate) fn intent(self, observation: EnemyObservation) -> EnemyIntent {
        match self {
            Self::Pursue(_) => EnemyIntent {
                movement_direction: observation.navigation_direction,
                speed: 145.0,
                ..EnemyIntent::IDLE
            },
            Self::Reveal(_) => EnemyIntent {
                cue: EnemyCue::Telegraph,
                ..EnemyIntent::IDLE
            },
            Self::Recover(remaining) => EnemyIntent {
                cue: EnemyCue::Recover,
                recovery_progress: Some((1.0 - remaining).clamp(0.0, 1.0)),
                ..EnemyIntent::IDLE
            },
            Self::Warning {
                remaining,
                direction,
                sweep,
            }
            | Self::Attack {
                remaining,
                direction,
                sweep,
            } => {
                let attacking = matches!(self, Self::Attack { .. });
                let direction = if sweep && attacking {
                    let angle = -0.6 + (1.0 - remaining / 0.8) * 1.2;
                    Vec2::from_angle(angle).rotate(direction)
                } else {
                    direction
                };
                EnemyIntent {
                    cue: self.cue(),
                    can_damage: attacking,
                    speed: if attacking && !sweep { 250.0 } else { 0.0 },
                    movement_direction: if attacking && !sweep {
                        direction
                    } else {
                        Vec2::ZERO
                    },
                    aim_direction: Some(direction),
                    attack_preview: Some(EnemyAttackPreview {
                        pattern: if sweep {
                            EnemyAttackPattern::BoundarySweep
                        } else {
                            EnemyAttackPattern::Embrace
                        },
                        direction,
                        progress: if attacking {
                            1.0
                        } else {
                            1.0 - remaining / 0.75
                        },
                        maximum_distance: if sweep {
                            260.0
                        } else if attacking {
                            100.0
                        } else {
                            190.0
                        },
                        spread_radians: if sweep { 0.6 } else { 0.0 },
                    }),
                    ..EnemyIntent::IDLE
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn observation() -> EnemyObservation {
        EnemyObservation {
            distance_to_player: 250.0,
            direction_to_player: Vec2::X,
            navigation_direction: Vec2::X,
            retreat_direction: -Vec2::X,
            has_line_of_sight: true,
            repelled: false,
            health_fraction: 1.0,
            attacks_allowed: true,
            cadence_multiplier: 1.5,
        }
    }
    #[test]
    fn reveal_cannot_damage_and_committed_sweep_does_not_retarget() {
        let observation = observation();
        let reveal = PartnerPhase::Reveal(1.0);
        assert!(!reveal.intent(observation).can_damage);
        let warning = PartnerPhase::Pursue(0.0).advance(0.1, observation);
        let changed = EnemyObservation {
            direction_to_player: Vec2::Y,
            ..observation
        };
        let attack = warning.advance(0.75, changed);
        let preview = attack.intent(changed).attack_preview.unwrap();
        assert_eq!(preview.pattern, EnemyAttackPattern::BoundarySweep);
        assert!(preview.direction.x > 0.8);
        assert!(matches!(
            attack.advance(0.8, changed),
            PartnerPhase::Recover(_)
        ));
    }
    #[test]
    fn close_targets_get_an_embrace_and_cover_prevents_attack_start() {
        let close = EnemyObservation {
            distance_to_player: 100.0,
            ..observation()
        };
        let warning = PartnerPhase::Pursue(0.0).advance(0.1, close);
        assert_eq!(
            warning.intent(close).attack_preview.unwrap().pattern,
            EnemyAttackPattern::Embrace
        );
        assert!(matches!(
            PartnerPhase::Pursue(0.0).advance(
                1.0,
                EnemyObservation {
                    has_line_of_sight: false,
                    ..close
                }
            ),
            PartnerPhase::Pursue(_)
        ));
    }
}
