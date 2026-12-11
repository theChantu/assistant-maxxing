//! The companion part of a user data archive: every revision of the self, oldest first, so a
//! restore keeps its history, provenance, and undo.

use std::fmt;

use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    SelfFields, Source,
    store::{RevisionRow, list_json, revision_from_row},
};
use crate::user_data::{UserDataError, hash_hex};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "companion_self_revisions";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedSelfRevision {
    pub(crate) revision: u64,
    pub(crate) fields: SelfFields,
    pub(crate) source: Source,
    pub(crate) restored_from: Option<u64>,
    pub(crate) created_at_unix: i64,
}

impl fmt::Debug for ArchivedSelfRevision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedSelfRevision")
            .field("revision", &self.revision)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// Revisions must be numbered 1, 2, 3, … and each must pass the same checks as a new save.
pub(crate) fn validate(revisions: &[ArchivedSelfRevision]) -> Result<(), UserDataError> {
    let invalid = || UserDataError::InvalidArchive("companion revision");
    for (index, revision) in revisions.iter().enumerate() {
        let expected = u64::try_from(index + 1).map_err(|_| invalid())?;
        let validated = revision.fields.clone().validated().map_err(|_| invalid())?;
        if revision.revision != expected
            || validated != revision.fields
            || revision.restored_from.is_some_and(|from| from >= expected)
            || revision.created_at_unix < 0
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedSelfRevision>, UserDataError> {
    let rows = RevisionRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT revision, name, traits_json, interests_json, about_me, about_you, source,
             restored_from, created_at_unix
         FROM companion_self_revisions WHERE user_id = ? ORDER BY revision",
        [user_id.into()],
    ))
    .all(connection)
    .await?;
    rows.into_iter()
        .map(|row| {
            let revision = revision_from_row(row)
                .map_err(|_| UserDataError::InvalidArchive("companion revision"))?;
            Ok(ArchivedSelfRevision {
                revision: revision.revision,
                fields: revision.fields,
                source: revision.source,
                restored_from: revision.restored_from,
                created_at_unix: revision.created_at.timestamp(),
            })
        })
        .collect()
}

/// Recreates every revision. Restored revisions get fresh idempotency receipts, so a save
/// replayed after a restore cannot match an archived revision.
pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    revisions: &[ArchivedSelfRevision],
) -> Result<(), UserDataError> {
    let invalid = || UserDataError::InvalidArchive("companion revision");
    for revision in revisions {
        let receipt = hash_hex(Uuid::new_v4().as_bytes());
        let fields = &revision.fields;
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO companion_self_revisions (user_id, revision, name, traits_json,
                     interests_json, about_me, about_you, source, restored_from,
                     idempotency_key_sha256, payload_sha256, created_at_unix)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                [
                    user_id.into(),
                    i64::try_from(revision.revision)
                        .map_err(|_| invalid())?
                        .into(),
                    fields.name.clone().into(),
                    list_json(&fields.traits).into(),
                    list_json(&fields.interests).into(),
                    fields.about_me.clone().into(),
                    fields.about_you.clone().into(),
                    revision.source.as_str().into(),
                    revision
                        .restored_from
                        .map(i64::try_from)
                        .transpose()
                        .map_err(|_| invalid())?
                        .into(),
                    receipt.clone().into(),
                    receipt.into(),
                    revision.created_at_unix.into(),
                ],
            ))
            .await?;
    }
    Ok(())
}

/// The companion's self: every revision of its name, traits and notes.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedSelfRevision;
    const NAME: &'static str = "companion";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedSelfRevision>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        revisions: &[ArchivedSelfRevision],
        _: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        validate(revisions)
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        revisions: &'a [ArchivedSelfRevision],
        _: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move { restore(transaction, user_id, revisions).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revision(number: u64, name: &str) -> ArchivedSelfRevision {
        ArchivedSelfRevision {
            revision: number,
            fields: SelfFields {
                name: Some(name.into()),
                ..SelfFields::default()
            },
            source: Source::Owner,
            restored_from: None,
            created_at_unix: 1,
        }
    }

    #[test]
    fn revisions_must_be_consecutive_and_valid() {
        assert!(validate(&[revision(1, "Ada"), revision(2, "Bea")]).is_ok());
        assert!(validate(&[revision(2, "Ada")]).is_err());
        assert!(validate(&[revision(1, &"x".repeat(40))]).is_err());
        assert!(validate(&[revision(1, " padded ")]).is_err());
        let mut restored = revision(1, "Ada");
        restored.restored_from = Some(1);
        assert!(validate(&[restored]).is_err());
    }
}
