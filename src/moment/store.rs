use chrono::{DateTime, NaiveDate, Utc};
#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, SqliteTransactionMode, Statement, TransactionOptions,
    TransactionTrait, sea_query::Expr,
};
#[cfg(test)]
use sqlx::SqlitePool;

use crate::{entity::moment as moment_entity, identity::UserId, memory::store::safe_fts_query};

use super::{
    AddMomentOutcome, MAX_LISTED, Moment, MomentError, MomentId, NewMoment, Recall, Source,
    validate_text,
};

const DATE_FORMAT: &str = "%Y-%m-%d";

#[derive(Clone, Debug)]
pub(crate) struct MomentStore {
    db: DatabaseConnection,
}

impl MomentStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    async fn begin_immediate(&self) -> Result<sea_orm::DatabaseTransaction, MomentError> {
        Ok(self
            .db
            .begin_with_options(TransactionOptions {
                sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
                ..Default::default()
            })
            .await?)
    }

    /// Saves a moment. Repeating the same request with the same idempotency key returns the
    /// moment it saved; a different request with that key is a conflict.
    pub(crate) async fn add(&self, moment: &NewMoment) -> Result<AddMomentOutcome, MomentError> {
        let transaction = self.begin_immediate().await?;
        let user_id = moment.user_id.as_i64();
        let existing = moment_entity::Entity::find()
            .filter(moment_entity::Column::UserId.eq(user_id))
            .filter(moment_entity::Column::IdempotencyKey.eq(&moment.idempotency_key))
            .one(&transaction)
            .await?;
        if let Some(row) = existing {
            let existing = Moment::try_from(row)?;
            transaction.commit().await?;
            let same = existing.text == moment.text && existing.happened_on == moment.happened_on;
            return Ok(if same {
                AddMomentOutcome::Existing(existing)
            } else {
                AddMomentOutcome::IdempotencyConflict
            });
        }
        let id = MomentId::new();
        let inserted = moment_entity::Entity::insert(moment_entity::ActiveModel {
            id: Set(id.to_string()),
            user_id: Set(user_id),
            happened_on: Set(moment.happened_on.format(DATE_FORMAT).to_string()),
            text: Set(moment.text.clone()),
            source: Set(moment.source.as_str().to_owned()),
            idempotency_key: Set(moment.idempotency_key.clone()),
            created_at_unix: Set(moment.created_at.timestamp()),
            updated_at_unix: Set(moment.created_at.timestamp()),
        })
        .exec_without_returning(&transaction)
        .await;
        if let Err(error) = inserted {
            return Err(if error.to_string().contains("moment limit reached") {
                MomentError::Limit
            } else {
                error.into()
            });
        }
        let created = fetch(&transaction, user_id, id)
            .await?
            .ok_or(MomentError::NotFound)?;
        transaction.commit().await?;
        Ok(AddMomentOutcome::Created(created))
    }

    /// Changes a moment's text, its date, or both.
    pub(crate) async fn edit(
        &self,
        user_id: UserId,
        id: MomentId,
        text: Option<&str>,
        happened_on: Option<NaiveDate>,
        now: DateTime<Utc>,
    ) -> Result<Moment, MomentError> {
        let transaction = self.begin_immediate().await?;
        let mut update = moment_entity::Entity::update_many()
            .col_expr(
                moment_entity::Column::UpdatedAtUnix,
                Expr::value(now.timestamp()),
            )
            .filter(moment_entity::Column::Id.eq(id.to_string()))
            .filter(moment_entity::Column::UserId.eq(user_id.as_i64()));
        if let Some(text) = text {
            update = update.col_expr(
                moment_entity::Column::Text,
                Expr::value(validate_text(text)?),
            );
        }
        if let Some(date) = happened_on {
            update = update.col_expr(
                moment_entity::Column::HappenedOn,
                Expr::value(date.format(DATE_FORMAT).to_string()),
            );
        }
        if update.exec(&transaction).await?.rows_affected == 0 {
            return Err(MomentError::NotFound);
        }
        let moment = fetch(&transaction, user_id.as_i64(), id)
            .await?
            .ok_or(MomentError::NotFound)?;
        transaction.commit().await?;
        Ok(moment)
    }

    /// Deletes a moment for good. Returns whether there was one.
    pub(crate) async fn forget(&self, user_id: UserId, id: MomentId) -> Result<bool, MomentError> {
        let deleted = moment_entity::Entity::delete_many()
            .filter(moment_entity::Column::Id.eq(id.to_string()))
            .filter(moment_entity::Column::UserId.eq(user_id.as_i64()))
            .exec(&self.db)
            .await?;
        Ok(deleted.rows_affected == 1)
    }

    pub(crate) async fn find(
        &self,
        user_id: UserId,
        id: MomentId,
    ) -> Result<Option<Moment>, MomentError> {
        fetch(&self.db, user_id.as_i64(), id).await
    }

    /// The latest moments, newest first.
    pub(crate) async fn list(&self, user_id: UserId) -> Result<Vec<Moment>, MomentError> {
        self.recall(user_id, &Recall::default(), MAX_LISTED).await
    }

    /// Moments since `since`, newest first.
    pub(crate) async fn recent(
        &self,
        user_id: UserId,
        since: NaiveDate,
        limit: u64,
    ) -> Result<Vec<Moment>, MomentError> {
        let recall = Recall {
            from: Some(since),
            ..Recall::default()
        };
        self.recall(user_id, &recall, limit).await
    }

    /// Moments matching `recall`: by words, best match first, or by date alone, newest first. A
    /// query without searchable words finds nothing.
    pub(crate) async fn recall(
        &self,
        user_id: UserId,
        recall: &Recall,
        limit: u64,
    ) -> Result<Vec<Moment>, MomentError> {
        self::recall(&self.db, user_id, recall, limit).await
    }
}

/// Moments matching `recall`, on any connection, so a check-in claim can read them inside its own
/// transaction.
pub(crate) async fn recall<C: ConnectionTrait>(
    connection: &C,
    user_id: UserId,
    recall: &Recall,
    limit: u64,
) -> Result<Vec<Moment>, MomentError> {
    let from = recall.from.map(|date| date.format(DATE_FORMAT).to_string());
    let to = recall.to.map(|date| date.format(DATE_FORMAT).to_string());
    let Some(query) = &recall.query else {
        let mut select = moment_entity::Entity::find()
            .filter(moment_entity::Column::UserId.eq(user_id.as_i64()));
        if let Some(from) = from {
            select = select.filter(moment_entity::Column::HappenedOn.gte(from));
        }
        if let Some(to) = to {
            select = select.filter(moment_entity::Column::HappenedOn.lte(to));
        }
        return select
            .order_by_desc(moment_entity::Column::HappenedOn)
            .order_by_desc(moment_entity::Column::CreatedAtUnix)
            .limit(limit)
            .all(connection)
            .await?
            .into_iter()
            .map(Moment::try_from)
            .collect();
    };
    let fts_query = safe_fts_query(query);
    if fts_query.is_empty() {
        return Ok(Vec::new());
    }
    moment_entity::Entity::find()
        .from_raw_sql(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"
            SELECT moments.id, moments.user_id, moments.happened_on, moments.text,
                   moments.source, moments.idempotency_key, moments.created_at_unix,
                   moments.updated_at_unix
            FROM moments_fts
            JOIN moments ON moments.rowid = moments_fts.rowid
            WHERE moments_fts MATCH ?1 AND moments.user_id = ?2
                AND (?3 IS NULL OR moments.happened_on >= ?3)
                AND (?4 IS NULL OR moments.happened_on <= ?4)
            ORDER BY bm25(moments_fts), moments.happened_on DESC
            LIMIT ?5
            "#,
            [
                fts_query.into(),
                user_id.as_i64().into(),
                from.into(),
                to.into(),
                i64::try_from(limit).unwrap_or(i64::MAX).into(),
            ],
        ))
        .all(connection)
        .await?
        .into_iter()
        .map(Moment::try_from)
        .collect()
}

async fn fetch<C: ConnectionTrait>(
    connection: &C,
    user_id: i64,
    id: MomentId,
) -> Result<Option<Moment>, MomentError> {
    moment_entity::Entity::find_by_id(id.to_string())
        .filter(moment_entity::Column::UserId.eq(user_id))
        .one(connection)
        .await?
        .map(Moment::try_from)
        .transpose()
}

fn timestamp(value: i64) -> Result<DateTime<Utc>, MomentError> {
    DateTime::from_timestamp(value, 0).ok_or(MomentError::InvalidStoredValue("timestamp"))
}

impl TryFrom<moment_entity::Model> for Moment {
    type Error = MomentError;

    fn try_from(row: moment_entity::Model) -> Result<Self, Self::Error> {
        Ok(Self {
            id: row
                .id
                .parse()
                .map_err(|_| MomentError::InvalidStoredValue("id"))?,
            happened_on: NaiveDate::parse_from_str(&row.happened_on, DATE_FORMAT)
                .map_err(|_| MomentError::InvalidStoredValue("happened_on"))?,
            text: row.text,
            source: Source::try_from(row.source.as_str())?,
            created_at: timestamp(row.created_at_unix)?,
            updated_at: timestamp(row.updated_at_unix)?,
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use chrono::TimeZone;
    use sqlx::sqlite::SqliteConnectOptions;
    use tempfile::TempDir;

    use super::*;
    use crate::{
        identity::IdentityStore, moment::MAX_MOMENTS, storage::connect_with_options,
        transport::test_principal,
    };

    pub(crate) fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0)
            .single()
            .unwrap()
    }

    pub(crate) fn date(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, DATE_FORMAT).unwrap()
    }

    pub(crate) async fn test_store() -> (TempDir, SqlitePool, MomentStore, UserId, UserId) {
        let directory = tempfile::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let identities = IdentityStore::new(pool.clone());
        let owner = identities
            .bootstrap_admin(&test_principal("owner"), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id;
        let other = identities
            .bootstrap_admin(&test_principal("other"), chrono_tz::UTC, now())
            .await
            .unwrap()
            .id;
        (
            directory,
            pool.clone(),
            MomentStore::new(pool),
            owner,
            other,
        )
    }

    pub(crate) async fn add(store: &MomentStore, user: UserId, on: &str, text: &str) -> Moment {
        let request = NewMoment::new(
            user,
            date(on),
            text,
            Source::Owner,
            &format!("{on}:{text}"),
            now(),
        )
        .unwrap();
        match store.add(&request).await.unwrap() {
            AddMomentOutcome::Created(moment) => moment,
            other => panic!("expected a new moment, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn saving_is_idempotent_and_editing_and_forgetting_stay_with_the_owner() {
        let (_directory, _pool, store, owner, other) = test_store().await;
        let request = NewMoment::new(
            owner,
            date("2026-11-15"),
            "Hiked Mount Tam with Sam",
            Source::Owner,
            "key",
            now(),
        )
        .unwrap();
        let AddMomentOutcome::Created(created) = store.add(&request).await.unwrap() else {
            panic!("expected a new moment");
        };
        assert!(matches!(
            store.add(&request).await.unwrap(),
            AddMomentOutcome::Existing(existing) if existing.id == created.id
        ));
        let changed = NewMoment {
            text: "Something else".into(),
            ..request
        };
        assert!(matches!(
            store.add(&changed).await.unwrap(),
            AddMomentOutcome::IdempotencyConflict
        ));

        assert!(matches!(
            store
                .edit(other, created.id, Some("mine now"), None, now())
                .await,
            Err(MomentError::NotFound)
        ));
        let edited = store
            .edit(owner, created.id, None, Some(date("2026-11-16")), now())
            .await
            .unwrap();
        assert_eq!(edited.happened_on, date("2026-11-16"));
        assert_eq!(edited.text, "Hiked Mount Tam with Sam");
        assert!(matches!(
            store
                .edit(owner, created.id, Some("two\nlines"), None, now())
                .await,
            Err(MomentError::InvalidInput)
        ));

        assert!(!store.forget(other, created.id).await.unwrap());
        assert!(store.forget(owner, created.id).await.unwrap());
        assert!(store.find(owner, created.id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn moments_are_found_by_words_or_dates_and_only_the_owner_s() {
        let (_directory, _pool, store, owner, other) = test_store().await;
        add(&store, owner, "2026-11-15", "Hiked Mount Tam with Sam").await;
        add(&store, owner, "2026-12-01", "First snow in the garden").await;
        add(&store, other, "2026-11-20", "Hiking with Sam's brother").await;

        let words = Recall {
            query: Some("the hike with Sam".into()),
            ..Recall::default()
        };
        let found = store.recall(owner, &words, 5).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].happened_on, date("2026-11-15"));

        let december = Recall {
            from: Some(date("2026-12-01")),
            ..Recall::default()
        };
        let found = store.recall(owner, &december, 5).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].text, "First snow in the garden");

        let listed = store.list(owner).await.unwrap();
        assert_eq!(listed[0].text, "First snow in the garden", "newest first");
        let stop_words = Recall {
            query: Some("the and of".into()),
            ..Recall::default()
        };
        assert!(
            store
                .recall(owner, &stop_words, 5)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn an_owner_can_keep_at_most_five_hundred_moments() {
        let (_directory, _pool, store, owner, _other) = test_store().await;
        for index in 0..MAX_MOMENTS {
            add(&store, owner, "2026-11-15", &format!("moment {index}")).await;
        }
        let one_more = NewMoment::new(
            owner,
            date("2026-11-15"),
            "one more",
            Source::Owner,
            "last",
            now(),
        )
        .unwrap();
        assert!(matches!(
            store.add(&one_more).await,
            Err(MomentError::Limit)
        ));
    }
}
