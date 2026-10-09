use crate::world::EncounterEnemyKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BossReflectionScript {
    pub(crate) speaker: &'static str,
    pub(crate) doctrine: &'static str,
    pub(crate) avoidance_choice: &'static str,
    pub(crate) vulnerability_choice: &'static str,
}

pub(crate) const fn reflection_script(kind: EncounterEnemyKind) -> BossReflectionScript {
    match kind {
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
        EncounterEnemyKind::Lunger | EncounterEnemyKind::RangedCoward => BossReflectionScript {
            speaker: "JEREMY",
            doctrine: "THIS WAS NOT SUPPOSED TO BE A BOSS.",
            avoidance_choice: "PRETEND THIS IS FINE.",
            vulnerability_choice: "ADMIT SOMETHING BROKE.",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_approved_boss_has_distinct_lie_and_admission_text() {
        for boss in [EncounterEnemyKind::DinkTank, EncounterEnemyKind::GoonKing] {
            let script = reflection_script(boss);
            assert!(!script.speaker.is_empty());
            assert!(!script.doctrine.is_empty());
            assert_ne!(script.avoidance_choice, script.vulnerability_choice);
        }
    }
}
