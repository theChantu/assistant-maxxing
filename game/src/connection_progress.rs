//! Saved circuit progress and authored encounter definitions, independent of presentation.
use crate::{connection::ConnectionStage, world::EncounterEnemyKind};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RouteChoice {
    Direct,
    Detour,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConnectionProgress {
    pub(crate) route: Option<RouteChoice>,
    pub(crate) defeated: [u8; 3],
    pub(crate) detour_claimed: bool,
    pub(crate) inspections: u8,
}

pub(crate) fn roster(stage: ConnectionStage) -> &'static [EncounterEnemyKind] {
    use ConnectionStage::*;
    use EncounterEnemyKind::*;
    match stage {
        Diverted => &[Lunger],
        Detour => &[Lunger, Lunger],
        Support => &[Lunger, AffirmationDispenser],
        _ => &[],
    }
}

fn index(stage: ConnectionStage) -> Option<usize> {
    match stage {
        ConnectionStage::Diverted => Some(0),
        ConnectionStage::Detour => Some(1),
        ConnectionStage::Support => Some(2),
        _ => None,
    }
}

impl ConnectionProgress {
    pub(crate) fn defeated(&self, stage: ConnectionStage, slot: usize) -> bool {
        slot < roster(stage).len()
            && index(stage).is_some_and(|index| self.defeated[index] & (1 << slot) != 0)
    }
    pub(crate) fn clear(&self, stage: ConnectionStage) -> bool {
        !roster(stage).is_empty() && (0..roster(stage).len()).all(|slot| self.defeated(stage, slot))
    }
    pub(crate) fn defeat(&mut self, stage: ConnectionStage, slot: usize) -> bool {
        if slot >= roster(stage).len() || self.defeated(stage, slot) {
            return false;
        }
        let Some(index) = index(stage) else {
            return false;
        };
        self.defeated[index] |= 1 << slot;
        true
    }
    pub(crate) fn is_valid(&self, stage: ConnectionStage) -> bool {
        use ConnectionStage::*;
        if self.defeated[0] > 1
            || self.defeated[1] > 3
            || self.defeated[2] > 3
            || self.inspections > 3
        {
            return false;
        }
        if !matches!(stage, Readiness | Approach | Meeting | Complete) && self.inspections != 0 {
            return false;
        }
        let no_detour = self.defeated[1] == 0 && !self.detour_claimed;
        match stage {
            Reception => self == &Self::default(),
            Diverted => self.route.is_none() && no_detour && self.defeated[2] == 0,
            Preparation => {
                self.route.is_none() && self.defeated[0] == 1 && no_detour && self.defeated[2] == 0
            }
            Detour => {
                self.route == Some(RouteChoice::Detour)
                    && self.defeated[0] == 1
                    && self.defeated[2] == 0
                    && self.detour_claimed == (self.defeated[1] == 3)
            }
            DetourReward => {
                self.route == Some(RouteChoice::Detour)
                    && self.defeated == [1, 3, 0]
                    && self.detour_claimed
            }
            Support | Readiness | Approach | Meeting | Complete => {
                self.defeated[0] == 1
                    && (stage == Support || self.defeated[2] == 3)
                    && match self.route {
                        Some(RouteChoice::Direct) => no_detour,
                        Some(RouteChoice::Detour) => self.defeated[1] == 3 && self.detour_claimed,
                        None => false,
                    }
            }
        }
    }
}

pub(crate) const ASSESSMENTS: [&str; 4] = [
    "READINESS ASSESSMENT\n[F] INSPECT",
    "SPONTANEITY\nCERTIFICATION REQUIRED.",
    "PLEASE PREPARE\nTO ACT NATURALLY.",
    "READINESS CANNOT BE CONFIRMED\nWHILE SEEKING CONFIRMATION.",
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_progress_rejects_forged_claims_routes_and_out_of_range_slots() {
        let mut progress = ConnectionProgress {
            route: Some(RouteChoice::Detour),
            defeated: [1, 1, 0],
            detour_claimed: false,
            inspections: 0,
        };
        assert!(progress.is_valid(ConnectionStage::Detour));
        progress.detour_claimed = true;
        assert!(!progress.is_valid(ConnectionStage::Detour));
        progress.defeated[1] = 3;
        assert!(progress.is_valid(ConnectionStage::DetourReward));
        progress.route = Some(RouteChoice::Direct);
        assert!(!progress.is_valid(ConnectionStage::Support));
        progress.route = Some(RouteChoice::Detour);
        progress.defeated[2] = 4;
        assert!(!progress.is_valid(ConnectionStage::Support));
        progress.defeated[2] = 3;
        progress.inspections = 4;
        assert!(!progress.is_valid(ConnectionStage::Readiness));
    }
}
