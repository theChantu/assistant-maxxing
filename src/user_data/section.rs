//! One feature's part of the portable archive.
//!
//! A feature describes its records once, by implementing [`ArchiveSection`]: what they are called,
//! which table holds them, how to export, check and restore them. [`super::sections::SECTIONS`]
//! lists every feature in restore order, so the archive itself never names a feature.

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    pin::Pin,
};

use chrono_tz::Tz;
use sea_orm::DatabaseTransaction;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use super::{MAX_RECORDS_PER_SECTION, UserDataError};

pub(crate) type SectionFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, UserDataError>> + Send + 'a>>;

/// A feature's records in the archive.
pub(crate) trait ArchiveSection: Sync {
    type Record: Serialize + DeserializeOwned + Send + Sync;

    /// The section's key in the archive, a plural noun such as `"todos"`. Also used in the
    /// restore summary, with underscores read as spaces.
    const NAME: &'static str;
    /// The table whose rows for the owner are replaced on restore.
    const TABLE: &'static str;

    fn export<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        user_id: i64,
    ) -> SectionFuture<'a, Vec<Self::Record>>;

    /// Checks the records on their own and against the sections they refer to.
    fn validate(
        &self,
        records: &[Self::Record],
        archive: &ArchiveCheck,
    ) -> Result<(), UserDataError>;

    /// Recreates the records, reading the new ids of what they refer to from `ids` and noting
    /// their own for the sections restored after them.
    fn restore<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        user_id: i64,
        records: &'a [Self::Record],
        ids: &'a mut RestoreIds,
    ) -> SectionFuture<'a, ()>;
}

/// The archive as a section sees it while being checked: any other section's records, by type.
pub(crate) struct ArchiveCheck<'a> {
    sections: &'a BTreeMap<String, Value>,
}

impl<'a> ArchiveCheck<'a> {
    pub(crate) const fn new(sections: &'a BTreeMap<String, Value>) -> Self {
        Self { sections }
    }

    /// The records of section `S`.
    pub(crate) fn records<S: ArchiveSection>(&self) -> Result<Vec<S::Record>, UserDataError> {
        parse(S::NAME, self.sections.get(S::NAME))
    }
}

/// What restoring has learned so far: the new id given to each archived id, by section, and the
/// owner's details every section may need.
pub(crate) struct RestoreIds {
    maps: HashMap<&'static str, HashMap<String, String>>,
    /// The owner's delivery address for each transport they use.
    pub(crate) delivery_targets: HashMap<String, String>,
    /// Distinguishes this restore's source events from any earlier one.
    pub(crate) archive_instance: String,
    pub(crate) timezone: Tz,
}

impl RestoreIds {
    pub(crate) fn new(
        delivery_targets: HashMap<String, String>,
        archive_instance: String,
        timezone: Tz,
    ) -> Self {
        Self {
            maps: HashMap::new(),
            delivery_targets,
            archive_instance,
            timezone,
        }
    }

    /// Records the new ids given to the archived ids of `kind`, usually a section's name.
    pub(crate) fn record(&mut self, kind: &'static str, map: HashMap<String, String>) {
        self.maps.insert(kind, map);
    }

    /// The new ids for `kind`; empty when nothing of that kind was restored.
    pub(crate) fn map(&self, kind: &str) -> &HashMap<String, String> {
        static EMPTY: std::sync::OnceLock<HashMap<String, String>> = std::sync::OnceLock::new();
        self.maps
            .get(kind)
            .unwrap_or_else(|| EMPTY.get_or_init(HashMap::new))
    }
}

/// A section with its record type erased, so every feature fits in one list.
pub(crate) trait Section: Sync {
    fn name(&self) -> &'static str;
    fn table(&self) -> &'static str;
    fn export<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        user_id: i64,
    ) -> SectionFuture<'a, Value>;
    /// Checks the section and returns how many records it holds.
    fn validate(&self, archive: &ArchiveCheck) -> Result<usize, UserDataError>;
    fn restore<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        user_id: i64,
        archive: &'a BTreeMap<String, Value>,
        ids: &'a mut RestoreIds,
    ) -> SectionFuture<'a, ()>;
}

impl<S: ArchiveSection> Section for S {
    fn name(&self) -> &'static str {
        S::NAME
    }

    fn table(&self) -> &'static str {
        S::TABLE
    }

    fn export<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        user_id: i64,
    ) -> SectionFuture<'a, Value> {
        Box::pin(async move {
            let records = ArchiveSection::export(self, transaction, user_id).await?;
            super::ensure_bounded(&records)?;
            serde_json::to_value(records).map_err(|_| UserDataError::InvalidArchive(S::NAME))
        })
    }

    fn validate(&self, archive: &ArchiveCheck) -> Result<usize, UserDataError> {
        let records = archive.records::<S>()?;
        if records.len() > MAX_RECORDS_PER_SECTION {
            return Err(UserDataError::ArchiveTooLarge);
        }
        ArchiveSection::validate(self, &records, archive)?;
        Ok(records.len())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a DatabaseTransaction,
        user_id: i64,
        archive: &'a BTreeMap<String, Value>,
        ids: &'a mut RestoreIds,
    ) -> SectionFuture<'a, ()> {
        Box::pin(async move {
            let records: Vec<S::Record> = parse(S::NAME, archive.get(S::NAME))?;
            ArchiveSection::restore(self, transaction, user_id, &records, ids).await
        })
    }
}

fn parse<T: DeserializeOwned>(
    name: &'static str,
    value: Option<&Value>,
) -> Result<T, UserDataError> {
    let value = value.ok_or(UserDataError::InvalidArchive(name))?;
    T::deserialize(value).map_err(|_| UserDataError::InvalidArchive(name))
}
