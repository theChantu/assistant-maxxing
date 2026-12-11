//! The moments part of a user data archive: its records and how they are exported, validated,
//! and restored.

use std::fmt;

use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    entity::moment as moment_entity,
    user_data::{MAX_RECORDS_PER_SECTION, UserDataError, ensure_bounded},
};

/// The table cleared before a restore replaces this feature's records.
pub(crate) const TABLE: &str = "moments";

pub(crate) async fn export<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
) -> Result<Vec<ArchivedMoment>, UserDataError> {
    let moments = moment_entity::Entity::find()
        .filter(moment_entity::Column::UserId.eq(user_id))
        .order_by_asc(moment_entity::Column::CreatedAtUnix)
        .order_by_asc(moment_entity::Column::Id)
        .limit(u64::try_from(MAX_RECORDS_PER_SECTION + 1).unwrap_or(u64::MAX))
        .all(connection)
        .await?;
    ensure_bounded(&moments)?;
    Ok(moments.into_iter().map(ArchivedMoment::from).collect())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArchivedMoment {
    pub(crate) archive_id: String,
    pub(crate) happened_on: String,
    pub(crate) text: String,
    pub(crate) source: String,
    pub(crate) created_at_unix: i64,
    pub(crate) updated_at_unix: i64,
}

impl fmt::Debug for ArchivedMoment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchivedMoment")
            .field("archive_id", &self.archive_id)
            .field("happened_on", &self.happened_on)
            .field("text", &"[REDACTED]")
            .finish()
    }
}

impl ArchivedMoment {
    pub(crate) fn validate(&self) -> Result<(), UserDataError> {
        if Uuid::parse_str(&self.archive_id).is_err()
            || super::parse_date(&self.happened_on).is_none()
            || super::validate_text(&self.text).ok().as_deref() != Some(self.text.as_str())
            || super::Source::try_from(self.source.as_str()).is_err()
            || self.created_at_unix < 0
            || self.updated_at_unix < self.created_at_unix
        {
            Err(UserDataError::InvalidArchive("moment"))
        } else {
            Ok(())
        }
    }
}

impl From<moment_entity::Model> for ArchivedMoment {
    fn from(row: moment_entity::Model) -> Self {
        Self {
            archive_id: row.id,
            happened_on: row.happened_on,
            text: row.text,
            source: row.source,
            created_at_unix: row.created_at_unix,
            updated_at_unix: row.updated_at_unix,
        }
    }
}

pub(crate) async fn restore<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    moments: &[ArchivedMoment],
    archive_instance: &str,
) -> Result<(), UserDataError> {
    for moment in moments {
        moment_entity::Entity::insert(moment_entity::ActiveModel {
            id: Set(Uuid::new_v4().to_string()),
            user_id: Set(user_id),
            happened_on: Set(moment.happened_on.clone()),
            text: Set(moment.text.clone()),
            source: Set(moment.source.clone()),
            idempotency_key: Set(format!("restore:{archive_instance}:{}", moment.archive_id)),
            created_at_unix: Set(moment.created_at_unix),
            updated_at_unix: Set(moment.updated_at_unix),
        })
        .exec_without_returning(connection)
        .await?;
    }
    Ok(())
}

/// Shared moments in the archive.
pub(crate) struct Section;

impl crate::user_data::section::ArchiveSection for Section {
    type Record = ArchivedMoment;
    const NAME: &'static str = "moments";
    const TABLE: &'static str = TABLE;

    fn export<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
    ) -> crate::user_data::section::SectionFuture<'a, Vec<ArchivedMoment>> {
        Box::pin(export(transaction, user_id))
    }

    fn validate(
        &self,
        moments: &[ArchivedMoment],
        _: &crate::user_data::section::ArchiveCheck,
    ) -> Result<(), UserDataError> {
        let mut seen = std::collections::HashSet::new();
        for record in moments {
            record.validate()?;
            if !seen.insert(record.archive_id.as_str()) {
                return Err(UserDataError::InvalidArchive("duplicate moment"));
            }
        }
        if moments.len() > crate::moment::MAX_MOMENTS {
            return Err(UserDataError::InvalidArchive("moments"));
        }
        Ok(())
    }

    fn restore<'a>(
        &'a self,
        transaction: &'a sea_orm::DatabaseTransaction,
        user_id: i64,
        moments: &'a [ArchivedMoment],
        ids: &'a mut crate::user_data::section::RestoreIds,
    ) -> crate::user_data::section::SectionFuture<'a, ()> {
        Box::pin(async move { restore(transaction, user_id, moments, &ids.archive_instance).await })
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::SqlxSqliteConnector;

    use super::*;
    use crate::moment::store::tests::{add, test_store};

    #[tokio::test]
    async fn moments_round_trip_through_an_archive() {
        let (_directory, pool, store, owner, other) = test_store().await;
        add(&store, owner, "2026-11-15", "Hiked Mount Tam with Sam").await;
        let db = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool);
        let exported = export(&db, owner.as_i64()).await.unwrap();
        assert_eq!(exported.len(), 1);
        exported[0].validate().unwrap();
        assert!(
            !format!("{:?}", exported[0]).contains("Sam"),
            "the text stays out of logs"
        );

        restore(&db, other.as_i64(), &exported, "instance")
            .await
            .unwrap();
        let restored = store.list(other).await.unwrap();
        assert_eq!(restored[0].text, "Hiked Mount Tam with Sam");
        assert_eq!(restored[0].happened_on.to_string(), "2026-11-15");

        let broken = ArchivedMoment {
            text: "two\nlines".into(),
            ..exported[0].clone()
        };
        assert!(broken.validate().is_err());
    }
}
