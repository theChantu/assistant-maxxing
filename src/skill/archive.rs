//! The skill part of a user data archive: its records and how they are exported,
//! validated, and restored.

use std::fmt;

use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::user_data::{UserDataError, hash_hex};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "skills";

/// A skill with its full revision history, oldest first. The last revision is current.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedSkill {
    pub(crate) name: String,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
    pub(crate) revisions: Vec<ArchivedSkillRevision>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedSkillRevision {
    pub(crate) revision: u64,
    pub(crate) description: String,
    pub(crate) instructions: String,
    pub(crate) restored_from: Option<u64>,
    pub(crate) created_at_unix: i64,
}

impl fmt::Debug for ArchivedSkill {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedSkill")
            .field("name", &self.name)
            .field("revision_count", &self.revisions.len())
            .finish()
    }
}

impl ArchivedSkill {
    /// Revisions must be numbered 1, 2, 3, … and each must pass the same checks as a new save.
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
        let invalid = || UserDataError::InvalidArchive("skill");
        if crate::skill::validate_name(&self.name).ok().as_deref() != Some(self.name.as_str())
            || self.revisions.is_empty()
            || self.created_at_unix < 0
            || self.updated_at_unix < self.created_at_unix
        {
            return Err(invalid());
        }
        for (index, revision) in self.revisions.iter().enumerate() {
            let expected = u64::try_from(index + 1).map_err(|_| invalid())?;
            let draft = crate::skill::SkillDraft::new(
                &self.name,
                0,
                &revision.description,
                &revision.instructions,
            )
            .map_err(|_| invalid())?;
            if revision.revision != expected
                || draft.description != revision.description
                || draft.instructions != revision.instructions
                || revision
                    .restored_from
                    .is_some_and(|from| from == 0 || from >= expected)
                || revision.created_at_unix < 0
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
#[derive(FromQueryResult)]
struct SkillExportRow {
    name: String,
    skill_created_at_unix: i64,
    skill_updated_at_unix: i64,
    revision: i64,
    description: String,
    instructions: String,
    restored_from: Option<i64>,
    created_at_unix: i64,
}

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedSkill>, UserDataError> {
    let rows = SkillExportRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        r#"
        SELECT s.name, s.created_at_unix AS skill_created_at_unix,
            s.updated_at_unix AS skill_updated_at_unix, r.revision, r.description,
            r.instructions, r.restored_from, r.created_at_unix
        FROM skills s JOIN skill_revisions r ON r.skill_id = s.id AND r.user_id = s.user_id
        WHERE s.user_id = ? ORDER BY s.name, r.revision
        "#,
        [user_id.into()],
    ))
    .all(connection)
    .await?;
    let invalid = || UserDataError::InvalidArchive("skill revision");
    let mut skills: Vec<ArchivedSkill> = Vec::new();
    for row in rows {
        let revision = ArchivedSkillRevision {
            revision: u64::try_from(row.revision).map_err(|_| invalid())?,
            description: row.description,
            instructions: row.instructions,
            restored_from: row
                .restored_from
                .map(|value| u64::try_from(value).map_err(|_| invalid()))
                .transpose()?,
            created_at_unix: row.created_at_unix,
        };
        match skills.last_mut() {
            Some(skill) if skill.name == row.name => skill.revisions.push(revision),
            _ => skills.push(ArchivedSkill {
                name: row.name,
                created_at_unix: row.skill_created_at_unix,
                updated_at_unix: row.skill_updated_at_unix,
                revisions: vec![revision],
            }),
        }
    }
    Ok(skills)
}

/// Recreates skills with their full history. Restored revisions get fresh idempotency
/// receipts, so a save replayed after a restore cannot match an archived revision.
pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    skills: &[ArchivedSkill],
) -> Result<(), UserDataError> {
    let invalid = || UserDataError::InvalidArchive("skill revision");
    for skill in skills {
        let skill_id = Uuid::new_v4().to_string();
        let current = i64::try_from(skill.revisions.len()).map_err(|_| invalid())?;
        connection
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO skills (id, user_id, name, revision, created_at_unix, updated_at_unix) VALUES (?, ?, ?, ?, ?, ?)",
                [
                    skill_id.clone().into(),
                    user_id.into(),
                    skill.name.clone().into(),
                    current.into(),
                    skill.created_at_unix.into(),
                    skill.updated_at_unix.into(),
                ],
            ))
            .await?;
        for revision in &skill.revisions {
            let receipt = hash_hex(Uuid::new_v4().as_bytes());
            connection
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    r#"
                    INSERT INTO skill_revisions (skill_id, user_id, revision, description,
                        instructions, restored_from, idempotency_key_sha256, payload_sha256,
                        created_at_unix)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                    "#,
                    [
                        skill_id.clone().into(),
                        user_id.into(),
                        i64::try_from(revision.revision)
                            .map_err(|_| invalid())?
                            .into(),
                        revision.description.clone().into(),
                        revision.instructions.clone().into(),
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
    }
    Ok(())
}

/// Skills and their revisions in the archive.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedSkill;
    const NAME: &'static str = "skills";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedSkill>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        skills: &[ArchivedSkill],
        _: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        if u64::try_from(skills.len()).unwrap_or(u64::MAX) > crate::skill::MAX_SKILLS_PER_USER {
            return Err(UserDataError::ArchiveTooLarge);
        }
        let mut names = std::collections::HashSet::new();
        for skill in skills {
            skill.validate()?;
            if !names.insert(skill.name.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate skill"));
            }
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        skills: &'a [ArchivedSkill],
        _: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move { restore(transaction, user_id, skills).await })
    }
}

#[cfg(test)]
mod tests {
    use super::{ArchivedSkill, ArchivedSkillRevision};

    #[test]
    fn archived_skills_need_numbered_history_and_valid_text() {
        let revision = |revision, restored_from| ArchivedSkillRevision {
            revision,
            description: "Compare a rental listing".to_owned(),
            instructions: "Compare rent.".to_owned(),
            restored_from,
            created_at_unix: 0,
        };
        let skill = |name: &str, revisions| ArchivedSkill {
            name: name.to_owned(),
            created_at_unix: 0,
            updated_at_unix: 0,
            revisions,
        };
        assert!(
            skill(
                "compare-listing",
                vec![revision(1, None), revision(2, Some(1))]
            )
            .validate()
            .is_ok()
        );
        for invalid in [
            skill("compare-listing", vec![]),
            skill("Compare-Listing", vec![revision(1, None)]),
            skill("compare-listing", vec![revision(2, None)]),
            skill(
                "compare-listing",
                vec![revision(1, None), revision(2, Some(2))],
            ),
            skill(
                "compare-listing",
                vec![ArchivedSkillRevision {
                    instructions: " padded ".to_owned(),
                    ..revision(1, None)
                }],
            ),
        ] {
            assert!(invalid.validate().is_err(), "{invalid:?}");
        }
    }
}
