use std::collections::VecDeque;

use bevy::prelude::{Entity, Resource};

use crate::{enemy::EnemyArchetype, world::EncounterEnemyKind};

const MAX_PENDING_BARKS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BossReflectionScript {
    pub(crate) speaker: &'static str,
    pub(crate) doctrine: &'static str,
    pub(crate) avoidance_choice: &'static str,
    pub(crate) vulnerability_choice: &'static str,
}

pub(crate) const fn reflection_script(kind: EncounterEnemyKind) -> BossReflectionScript {
    match kind {
        EncounterEnemyKind::VolunteerBoss => BossReflectionScript {
            speaker: "COORDINATION BOSS [IDENTITY TBD]",
            doctrine: "[WORKING REFLECTION] THE WORK HELPED. WHAT WERE YOU PUTTING OFF?",
            avoidance_choice: "ONCE EVERY TASK IS DONE, I'LL MAKE TIME.",
            vulnerability_choice: "I CAN HELP AND STILL ASK SOMEONE TO SPEND TIME WITH ME.",
        },
        EncounterEnemyKind::DinkTank => BossReflectionScript {
            speaker: "THE DINK TANK",
            doctrine: "YOU DON'T WANT FRIENDS. YOU WANT A DOUBLES PARTNER.",
            avoidance_choice: "I'M JUST HERE FOR PICKLEBALL.",
            vulnerability_choice: "I CAME HERE BECAUSE I'M LONELY.",
        },
        EncounterEnemyKind::GoonKing => BossReflectionScript {
            speaker: "THE GOON KING",
            doctrine: "YOU DON'T WANT INTIMACY. YOU'RE JUST RELIEVING STRESS.",
            avoidance_choice: "I'M JUST RELIEVING STRESS.",
            vulnerability_choice: "I WANT SOMEONE TO WANT ME.",
        },
        EncounterEnemyKind::Lunger
        | EncounterEnemyKind::SupplyCart
        | EncounterEnemyKind::VolunteerCoordinator
        | EncounterEnemyKind::RangedCoward
        | EncounterEnemyKind::AccountabilityPartner
        | EncounterEnemyKind::AffirmationDispenser => BossReflectionScript {
            speaker: "JEREMY",
            doctrine: "THIS WAS NOT SUPPOSED TO BE A BOSS.",
            avoidance_choice: "PRETEND THIS IS FINE.",
            vulnerability_choice: "ADMIT SOMETHING BROKE.",
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BossBarkKind {
    Entrance,
    Charge,
    Volley,
    PhaseTwo,
}

#[cfg(test)]
pub(crate) const fn boss_bark_text(
    archetype: EnemyArchetype,
    kind: BossBarkKind,
) -> Option<&'static str> {
    boss_bark_text_with_reflection(archetype, kind, 0, 0)
}

pub(crate) const fn boss_bark_text_with_reflection(
    archetype: EnemyArchetype,
    kind: BossBarkKind,
    avoidance: u8,
    vulnerability: u8,
) -> Option<&'static str> {
    match (archetype, kind) {
        (EnemyArchetype::VolunteerBoss, _) => None,
        (EnemyArchetype::DinkTank, BossBarkKind::Entrance) => Some("WHO NEEDS FRIENDS?"),
        (EnemyArchetype::DinkTank, BossBarkKind::Charge) => Some("DINK ALONE. DIE ALONE."),
        (EnemyArchetype::DinkTank, BossBarkKind::Volley) => Some("YOUR PARTNER CANCELED."),
        (EnemyArchetype::DinkTank, BossBarkKind::PhaseTwo) => Some("LEARN TO LOVE YOURSELF."),
        (EnemyArchetype::GoonKing, BossBarkKind::Entrance) if avoidance > vulnerability => {
            Some("NEW HOBBY. SAME LOCKED DOOR.")
        }
        (EnemyArchetype::GoonKing, BossBarkKind::Entrance) if vulnerability > avoidance => {
            Some("HONESTY? PUT THAT FILTH AWAY.")
        }
        (EnemyArchetype::GoonKing, BossBarkKind::Entrance) => {
            Some("YOU ALREADY KNOW WHY I'M HERE.")
        }
        (EnemyArchetype::GoonKing, BossBarkKind::Charge) => Some("CLEAR YOUR HISTORY."),
        (EnemyArchetype::GoonKing, BossBarkKind::Volley) => {
            Some("PRIVATE BROWSING. PUBLIC CONSEQUENCES.")
        }
        (EnemyArchetype::GoonKing, BossBarkKind::PhaseTwo) => Some("HANDS-FREE MODE DISABLED."),
        (
            EnemyArchetype::Lunger
            | EnemyArchetype::SupplyCart
            | EnemyArchetype::VolunteerCoordinator
            | EnemyArchetype::RangedCoward
            | EnemyArchetype::AccountabilityPartner
            | EnemyArchetype::AffirmationDispenser,
            _,
        ) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BossBarkRequest {
    pub(crate) owner: Entity,
    pub(crate) archetype: EnemyArchetype,
    pub(crate) kind: BossBarkKind,
}

#[derive(Resource, Default)]
pub(crate) struct BossBarkQueue {
    pending: VecDeque<BossBarkRequest>,
}

impl BossBarkQueue {
    pub(crate) fn push(&mut self, request: BossBarkRequest) {
        if let Some(existing) = self
            .pending
            .iter_mut()
            .find(|pending| pending.owner == request.owner)
        {
            if bark_priority(request.kind) > bark_priority(existing.kind) {
                *existing = request;
            }
            return;
        }
        if self.pending.len() == MAX_PENDING_BARKS {
            self.pending.pop_front();
        }
        self.pending.push_back(request);
    }

    pub(crate) fn take_all(&mut self) -> Vec<BossBarkRequest> {
        self.pending.drain(..).collect()
    }
}

const fn bark_priority(kind: BossBarkKind) -> u8 {
    match kind {
        BossBarkKind::Entrance => 0,
        BossBarkKind::Charge | BossBarkKind::Volley => 1,
        BossBarkKind::PhaseTwo => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_approved_boss_has_distinct_lie_and_admission_text() {
        for boss in [
            EncounterEnemyKind::DinkTank,
            EncounterEnemyKind::GoonKing,
            EncounterEnemyKind::VolunteerBoss,
        ] {
            let script = reflection_script(boss);
            assert!(!script.speaker.is_empty());
            assert!(!script.doctrine.is_empty());
            assert_ne!(script.avoidance_choice, script.vulnerability_choice);
        }
    }

    #[test]
    fn every_boss_bark_is_short_and_non_bosses_have_none() {
        for boss in [EnemyArchetype::DinkTank, EnemyArchetype::GoonKing] {
            for kind in [
                BossBarkKind::Entrance,
                BossBarkKind::Charge,
                BossBarkKind::Volley,
                BossBarkKind::PhaseTwo,
            ] {
                let bark = boss_bark_text(boss, kind).expect("approved boss bark");
                assert!(!bark.is_empty());
                assert!(bark.chars().count() <= 40);
            }
        }
        assert_eq!(
            boss_bark_text(EnemyArchetype::Lunger, BossBarkKind::Entrance),
            None
        );
    }

    #[test]
    fn bark_queue_is_bounded_and_deduplicates_adjacent_requests() {
        let mut queue = BossBarkQueue::default();
        for index in 0..20 {
            queue.push(BossBarkRequest {
                owner: Entity::from_bits(index + 1),
                archetype: EnemyArchetype::DinkTank,
                kind: BossBarkKind::Charge,
            });
        }
        assert_eq!(queue.take_all().len(), MAX_PENDING_BARKS);

        let request = BossBarkRequest {
            owner: Entity::from_bits(1),
            archetype: EnemyArchetype::GoonKing,
            kind: BossBarkKind::Entrance,
        };
        queue.push(request);
        queue.push(request);
        assert_eq!(queue.take_all(), vec![request]);
    }

    #[test]
    fn phase_barks_replace_lower_priority_requests_for_the_same_boss() {
        let owner = Entity::from_bits(1);
        let mut queue = BossBarkQueue::default();
        queue.push(BossBarkRequest {
            owner,
            archetype: EnemyArchetype::DinkTank,
            kind: BossBarkKind::Charge,
        });
        queue.push(BossBarkRequest {
            owner,
            archetype: EnemyArchetype::DinkTank,
            kind: BossBarkKind::PhaseTwo,
        });
        queue.push(BossBarkRequest {
            owner,
            archetype: EnemyArchetype::DinkTank,
            kind: BossBarkKind::Volley,
        });

        assert_eq!(
            queue.take_all(),
            vec![BossBarkRequest {
                owner,
                archetype: EnemyArchetype::DinkTank,
                kind: BossBarkKind::PhaseTwo,
            }]
        );
    }

    #[test]
    fn later_boss_entrances_acknowledge_the_leading_reflection_meter() {
        assert_eq!(
            boss_bark_text_with_reflection(EnemyArchetype::GoonKing, BossBarkKind::Entrance, 2, 0,),
            Some("NEW HOBBY. SAME LOCKED DOOR.")
        );
        assert_eq!(
            boss_bark_text_with_reflection(EnemyArchetype::GoonKing, BossBarkKind::Entrance, 0, 2,),
            Some("HONESTY? PUT THAT FILTH AWAY.")
        );
    }
}
