use std::{
    fmt,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

use bevy::prelude::Resource;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const SETTINGS_SCHEMA_VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preferences {
    pub(crate) muted: bool,
    pub(crate) master_percent: u8,
    pub(crate) effects_percent: u8,
    pub(crate) music_percent: u8,
    pub(crate) screen_shake_percent: u8,
    pub(crate) hit_stop_percent: u8,
    pub(crate) flashes_enabled: bool,
    pub(crate) telegraph_percent: u8,
    pub(crate) companion_enabled: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            muted: false,
            master_percent: 75,
            effects_percent: 80,
            music_percent: 35,
            screen_shake_percent: 100,
            hit_stop_percent: 100,
            flashes_enabled: true,
            telegraph_percent: 100,
            companion_enabled: false,
        }
    }
}

impl Preferences {
    fn is_valid(&self) -> bool {
        [
            self.master_percent,
            self.effects_percent,
            self.music_percent,
            self.screen_shake_percent,
            self.hit_stop_percent,
        ]
        .into_iter()
        .all(|value| value <= 100)
            && (50..=100).contains(&self.telegraph_percent)
    }
}

#[derive(Resource, Clone, Debug, PartialEq, Eq)]
pub(crate) struct AccessibilitySettings {
    pub(crate) screen_shake_percent: u8,
    pub(crate) hit_stop_percent: u8,
    pub(crate) flashes_enabled: bool,
    pub(crate) telegraph_percent: u8,
}

impl AccessibilitySettings {
    pub(crate) fn from_preferences(preferences: &Preferences) -> Self {
        Self {
            screen_shake_percent: preferences.screen_shake_percent,
            hit_stop_percent: preferences.hit_stop_percent,
            flashes_enabled: preferences.flashes_enabled,
            telegraph_percent: preferences.telegraph_percent,
        }
    }

    pub(crate) fn screen_shake_factor(&self) -> f32 {
        f32::from(self.screen_shake_percent) / 100.0
    }

    pub(crate) fn hit_stop_factor(&self) -> f32 {
        f32::from(self.hit_stop_percent) / 100.0
    }

    pub(crate) fn telegraph_factor(&self) -> f32 {
        f32::from(self.telegraph_percent) / 100.0
    }
}

#[derive(Debug)]
pub(crate) enum PreferenceError {
    Io(std::io::Error),
    Serialize(serde_json::Error),
    Corrupt,
    GenerationExhausted,
}

impl fmt::Display for PreferenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(
                formatter,
                "settings storage is unavailable ({:?})",
                error.kind()
            ),
            Self::Serialize(error) => write!(
                formatter,
                "settings could not be encoded ({:?})",
                error.classify()
            ),
            Self::Corrupt => formatter.write_str("no valid settings record was found"),
            Self::GenerationExhausted => {
                formatter.write_str("settings generation limit was reached")
            }
        }
    }
}

impl From<std::io::Error> for PreferenceError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for PreferenceError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialize(error)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PreferenceStore {
    directory: PathBuf,
}

impl PreferenceStore {
    pub(crate) fn at(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    pub(crate) fn local() -> Self {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::at(base.join("assistant-maxxing").join("game").join("settings"))
    }

    pub(crate) fn load(&self) -> Result<Option<(u64, Preferences)>, PreferenceError> {
        let mut valid = Vec::new();
        let mut any_exists = false;
        for index in 0..2 {
            let path = self.slot_path(index);
            if !path.exists() {
                continue;
            }
            any_exists = true;
            if let Ok(record) = read_slot(&path) {
                valid.push(record);
            }
        }
        if let Some(record) = valid.into_iter().max_by_key(|(generation, _)| *generation) {
            Ok(Some(record))
        } else if any_exists {
            Err(PreferenceError::Corrupt)
        } else {
            Ok(None)
        }
    }

    pub(crate) fn store(&self, preferences: &Preferences) -> Result<u64, PreferenceError> {
        if !preferences.is_valid() {
            return Err(PreferenceError::Corrupt);
        }
        fs::create_dir_all(&self.directory)?;
        let slots = [
            read_slot(&self.slot_path(0)).ok(),
            read_slot(&self.slot_path(1)).ok(),
        ];
        let generation = slots
            .iter()
            .flatten()
            .map(|(generation, _)| *generation)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(PreferenceError::GenerationExhausted)?;
        let target = match (&slots[0], &slots[1]) {
            (None, _) => 0,
            (_, None) => 1,
            (Some((first, _)), Some((second, _))) if first <= second => 0,
            _ => 1,
        };
        let payload = serde_json::to_string(preferences)?;
        let envelope = SettingsEnvelope {
            schema_version: SETTINGS_SCHEMA_VERSION,
            generation,
            checksum: checksum(generation, &payload),
            payload,
        };
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(self.slot_path(target))?;
        file.write_all(&serde_json::to_vec(&envelope)?)?;
        file.sync_all()?;
        Ok(generation)
    }

    fn slot_path(&self, index: usize) -> PathBuf {
        self.directory.join(format!("preferences-{index}.json"))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsEnvelope {
    schema_version: u32,
    generation: u64,
    checksum: String,
    payload: String,
}

fn read_slot(path: &Path) -> Result<(u64, Preferences), PreferenceError> {
    let envelope: SettingsEnvelope = serde_json::from_slice(&fs::read(path)?)?;
    if envelope.schema_version != SETTINGS_SCHEMA_VERSION
        || envelope.checksum != checksum(envelope.generation, &envelope.payload)
    {
        return Err(PreferenceError::Corrupt);
    }
    let preferences: Preferences = serde_json::from_str(&envelope.payload)?;
    if !preferences.is_valid() {
        return Err(PreferenceError::Corrupt);
    }
    Ok((envelope.generation, preferences))
}

fn checksum(generation: u64, payload: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SETTINGS_SCHEMA_VERSION.to_le_bytes());
    hasher.update(generation.to_le_bytes());
    hasher.update(payload.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_round_trip_and_newest_generation_wins() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = PreferenceStore::at(directory.path());
        store.store(&Preferences::default()).expect("first record");
        let changed = Preferences {
            muted: true,
            screen_shake_percent: 50,
            ..Preferences::default()
        };
        store.store(&changed).expect("second record");

        assert_eq!(store.load().expect("load"), Some((2, changed)));
    }

    #[test]
    fn corrupt_newest_record_falls_back() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = PreferenceStore::at(directory.path());
        store.store(&Preferences::default()).expect("first record");
        store.store(&Preferences::default()).expect("second record");
        fs::write(store.slot_path(1), b"{torn").expect("corrupt newest");

        assert_eq!(
            store.load().expect("fallback"),
            Some((1, Preferences::default()))
        );
    }

    #[test]
    fn invalid_levels_are_rejected() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = PreferenceStore::at(directory.path());
        let invalid = Preferences {
            telegraph_percent: 0,
            ..Preferences::default()
        };
        assert!(matches!(
            store.store(&invalid),
            Err(PreferenceError::Corrupt)
        ));
    }

    #[test]
    fn accessibility_factors_match_persisted_percentages() {
        let preferences = Preferences {
            screen_shake_percent: 50,
            hit_stop_percent: 0,
            telegraph_percent: 75,
            ..Preferences::default()
        };
        let settings = AccessibilitySettings::from_preferences(&preferences);
        assert_eq!(settings.screen_shake_factor(), 0.5);
        assert_eq!(settings.hit_stop_factor(), 0.0);
        assert_eq!(settings.telegraph_factor(), 0.75);
    }

    #[test]
    fn llm_companion_defaults_off_and_round_trips_without_credentials() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = PreferenceStore::at(directory.path());
        let mut preferences = Preferences::default();
        assert!(!preferences.companion_enabled);
        preferences.companion_enabled = true;
        store.store(&preferences).expect("store preferences");
        let (_, loaded) = store.load().expect("load preferences").expect("record");
        assert!(loaded.companion_enabled);
        let encoded = serde_json::to_string(&loaded).expect("serialize preferences");
        assert!(!encoded.contains("token"));
        assert!(!encoded.contains("url"));
    }

    #[test]
    fn preference_payload_rejects_unknown_fields() {
        let mut value = serde_json::to_value(Preferences::default()).expect("serialize settings");
        value
            .as_object_mut()
            .expect("settings object")
            .insert("legacy_knob".to_owned(), serde_json::json!(true));
        assert!(serde_json::from_value::<Preferences>(value).is_err());
    }
}
