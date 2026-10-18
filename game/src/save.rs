use std::{
    fmt,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::progression::Profile;
use crate::{item::Equipment, run::RunSession};

const SAVE_SCHEMA_VERSION: u32 = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RunCheckpoint {
    pub(crate) run: RunSession,
    pub(crate) equipment: Equipment,
    pub(crate) player_health: u8,
    pub(crate) player_position: [i16; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum SaveRecord {
    Active(RunCheckpoint),
    Inactive { last_seed: u64 },
}

impl SaveRecord {
    pub(crate) const fn last_seed(&self) -> u64 {
        match self {
            Self::Active(checkpoint) => checkpoint.run.root_seed,
            Self::Inactive { last_seed } => *last_seed,
        }
    }

    fn is_valid(&self) -> bool {
        match self {
            Self::Active(checkpoint) => {
                let max_health = checkpoint
                    .run
                    .upgrades
                    .max_health()
                    .saturating_sub(checkpoint.equipment.effects().max_health_penalty);
                checkpoint.run.is_valid_checkpoint()
                    && checkpoint.equipment.is_valid()
                    && checkpoint.player_health > 0
                    && checkpoint.player_health <= max_health
                    && checkpoint.player_position[0].unsigned_abs() <= 560
                    && checkpoint.player_position[1].unsigned_abs() <= 300
            }
            Self::Inactive { .. } => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoadedSave {
    pub(crate) generation: u64,
    pub(crate) record: SaveRecord,
    pub(crate) profile: Profile,
}

#[derive(Debug)]
pub(crate) enum SaveError {
    Io(std::io::Error),
    Serialize(serde_json::Error),
    Corrupt,
    GenerationExhausted,
}

impl fmt::Display for SaveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(
                formatter,
                "save storage is unavailable ({:?})",
                error.kind()
            ),
            Self::Serialize(error) => write!(
                formatter,
                "save data could not be encoded ({:?})",
                error.classify()
            ),
            Self::Corrupt => formatter.write_str("no valid save checkpoint was found"),
            Self::GenerationExhausted => formatter.write_str("save generation limit was reached"),
        }
    }
}

impl std::error::Error for SaveError {}

impl From<std::io::Error> for SaveError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for SaveError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialize(error)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SaveJournal {
    directory: PathBuf,
}

impl SaveJournal {
    pub(crate) fn at(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    pub(crate) fn local() -> Self {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::at(base.join("assistant-maxxing").join("game"))
    }

    pub(crate) fn load(&self) -> Result<Option<LoadedSave>, SaveError> {
        let mut valid = Vec::new();
        let mut any_slot_exists = false;
        for index in 0..2 {
            let path = self.slot_path(index);
            if !path.exists() {
                continue;
            }
            any_slot_exists = true;
            if let Ok(save) = read_slot(&path) {
                valid.push(save);
            }
        }
        if let Some(save) = valid.into_iter().max_by_key(|save| save.generation) {
            return Ok(Some(save));
        }
        if any_slot_exists {
            Err(SaveError::Corrupt)
        } else {
            Ok(None)
        }
    }

    #[cfg(test)]
    pub(crate) fn store(&self, record: &SaveRecord) -> Result<u64, SaveError> {
        self.store_with_profile(record, &Profile::default())
    }

    pub(crate) fn store_with_profile(
        &self,
        record: &SaveRecord,
        profile: &Profile,
    ) -> Result<u64, SaveError> {
        fs::create_dir_all(&self.directory)?;
        let slots = [
            read_slot(&self.slot_path(0)).ok(),
            read_slot(&self.slot_path(1)).ok(),
        ];
        let newest_generation = slots
            .iter()
            .flatten()
            .map(|slot| slot.generation)
            .max()
            .unwrap_or(0);
        let generation = newest_generation
            .checked_add(1)
            .ok_or(SaveError::GenerationExhausted)?;
        let target = match (&slots[0], &slots[1]) {
            (None, _) => 0,
            (_, None) => 1,
            (Some(first), Some(second)) if first.generation <= second.generation => 0,
            _ => 1,
        };
        let payload = serde_json::to_string(&ProfileSave {
            record: record.clone(),
            profile: profile.clone(),
        })?;
        let envelope = DiskEnvelope {
            schema_version: SAVE_SCHEMA_VERSION,
            generation,
            checksum: checksum(generation, &payload),
            payload,
        };
        let bytes = serde_json::to_vec(&envelope)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(self.slot_path(target))?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        Ok(generation)
    }

    fn slot_path(&self, index: usize) -> PathBuf {
        self.directory.join(format!("run-{index}.json"))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileSave {
    record: SaveRecord,
    profile: Profile,
}

#[derive(Serialize, Deserialize)]
struct DiskEnvelope {
    schema_version: u32,
    generation: u64,
    checksum: String,
    payload: String,
}

fn read_slot(path: &Path) -> Result<LoadedSave, SaveError> {
    let envelope: DiskEnvelope = serde_json::from_slice(&fs::read(path)?)?;
    if envelope.schema_version != SAVE_SCHEMA_VERSION
        || envelope.checksum != checksum(envelope.generation, &envelope.payload)
    {
        return Err(SaveError::Corrupt);
    }
    let saved: ProfileSave = serde_json::from_str(&envelope.payload)?;
    if !saved.record.is_valid() || !saved.profile.is_valid() {
        return Err(SaveError::Corrupt);
    }
    Ok(LoadedSave {
        generation: envelope.generation,
        record: saved.record,
        profile: saved.profile,
    })
}

fn checksum(generation: u64, payload: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SAVE_SCHEMA_VERSION.to_le_bytes());
    hasher.update(generation.to_le_bytes());
    hasher.update(payload.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::RoomKind;

    fn active(seed: u64) -> SaveRecord {
        SaveRecord::Active(RunCheckpoint {
            run: RunSession::new(seed, None),
            equipment: Equipment::default(),
            player_health: 4,
            player_position: [-260, 0],
        })
    }

    #[test]
    fn newest_valid_generation_wins_and_round_trips() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let journal = SaveJournal::at(directory.path());
        journal.store(&active(1)).expect("first save");
        journal.store(&active(2)).expect("second save");

        let loaded = journal.load().expect("load succeeds").expect("save exists");
        assert_eq!(loaded.generation, 2);
        assert_eq!(loaded.record.last_seed(), 2);
    }

    #[test]
    fn profile_and_run_credit_receipt_commit_and_roll_back_together() {
        let directory = tempfile::tempdir().unwrap();
        let journal = SaveJournal::at(directory.path());
        let SaveRecord::Active(mut checkpoint) = active(7) else {
            unreachable!()
        };
        journal
            .store(&SaveRecord::Active(checkpoint.clone()))
            .unwrap();
        checkpoint.run.earned_credits = 8;
        checkpoint.run.banked_credits = 8;
        let profile = Profile {
            credits: 8,
            ..Profile::default()
        };
        journal
            .store_with_profile(&SaveRecord::Active(checkpoint), &profile)
            .unwrap();
        let loaded = journal.load().unwrap().unwrap();
        assert_eq!(loaded.profile.credits, 8);
        let SaveRecord::Active(checkpoint) = loaded.record else {
            unreachable!()
        };
        assert_eq!(
            checkpoint.run.earned_credits - checkpoint.run.banked_credits,
            0
        );
        fs::write(journal.slot_path(1), b"torn").unwrap();
        let loaded = journal.load().unwrap().unwrap();
        assert_eq!(loaded.profile.credits, 0);
        let SaveRecord::Active(checkpoint) = loaded.record else {
            unreachable!()
        };
        assert_eq!(checkpoint.run.banked_credits, 0);
    }

    #[test]
    fn permanent_upgrades_survive_terminal_record_and_failed_purchase_write() {
        let directory = tempfile::tempdir().unwrap();
        let journal = SaveJournal::at(directory.path());
        let mut profile = Profile {
            credits: 30,
            ..Profile::default()
        };
        assert!(profile.buy(0));
        journal
            .store_with_profile(&SaveRecord::Inactive { last_seed: 9 }, &profile)
            .unwrap();
        assert_eq!(journal.load().unwrap().unwrap().profile, profile);
        let blocked = directory.path().join("not-a-directory");
        fs::write(&blocked, b"occupied").unwrap();
        assert!(
            SaveJournal::at(blocked)
                .store_with_profile(&SaveRecord::Inactive { last_seed: 9 }, &profile)
                .is_err()
        );
        assert_eq!(journal.load().unwrap().unwrap().profile, profile);
    }

    #[test]
    fn torn_newest_slot_falls_back_to_previous_generation() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let journal = SaveJournal::at(directory.path());
        journal.store(&active(11)).expect("first save");
        journal.store(&active(12)).expect("second save");
        fs::write(journal.slot_path(1), b"{torn").expect("corrupt newest slot");

        let loaded = journal
            .load()
            .expect("fallback succeeds")
            .expect("save exists");
        assert_eq!(loaded.generation, 1);
        assert_eq!(loaded.record.last_seed(), 11);
    }

    #[test]
    fn tombstone_suppresses_older_active_checkpoint() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let journal = SaveJournal::at(directory.path());
        journal.store(&active(21)).expect("active save");
        journal
            .store(&SaveRecord::Inactive { last_seed: 21 })
            .expect("terminal tombstone");

        let loaded = journal
            .load()
            .expect("load succeeds")
            .expect("record exists");
        assert!(matches!(
            loaded.record,
            SaveRecord::Inactive { last_seed: 21 }
        ));
    }

    #[test]
    fn checksum_mismatch_is_rejected_without_panicking() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let journal = SaveJournal::at(directory.path());
        journal.store(&active(31)).expect("active save");
        let path = journal.slot_path(0);
        let mut bytes = fs::read(&path).expect("read save");
        let index = bytes.len() / 2;
        bytes[index] ^= 1;
        fs::write(path, bytes).expect("write corruption");

        assert!(journal.load().is_err());
    }

    #[test]
    fn terminal_run_state_round_trips_exactly() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let journal = SaveJournal::at(directory.path());
        let mut record = active(41);
        let SaveRecord::Active(checkpoint) = &mut record else {
            unreachable!()
        };
        let (boss, enemy_count) = checkpoint
            .run
            .map
            .iter()
            .find_map(|(position, room)| {
                (room.kind == RoomKind::Boss).then_some((position, room.encounter.len()))
            })
            .expect("boss room exists");
        checkpoint.run.map.set_current_for_test(boss);
        for slot in 0..enemy_count {
            checkpoint.run.defeat_current_enemy(slot);
        }
        journal.store(&record).expect("save decision");

        assert_eq!(
            journal.load().expect("load").expect("record").record,
            record
        );
    }

    #[test]
    fn semantically_invalid_checkpoint_is_rejected() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let journal = SaveJournal::at(directory.path());
        let mut record = active(51);
        let SaveRecord::Active(checkpoint) = &mut record else {
            unreachable!()
        };
        checkpoint.player_health = 0;
        journal
            .store(&record)
            .expect("journal accepts opaque payload");

        assert!(matches!(journal.load(), Err(SaveError::Corrupt)));
    }
}
