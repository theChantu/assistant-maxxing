//! The embedding tables: which items still need a vector, saving vectors, and how much of an
//! owner's data is indexed.

#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, FromQueryResult, Statement};
#[cfg(test)]
use sqlx::SqlitePool;

use crate::identity::UserId;

/// What kind of item a vector belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemKind {
    Memory,
    Moment,
    Message,
}

impl ItemKind {
    /// Memories first (they shape every turn), then moments, then history.
    pub(crate) const INDEX_ORDER: [Self; 3] = [Self::Memory, Self::Moment, Self::Message];

    /// Items without a current vector from `?1`'s model, newest first, at most `?2`.
    fn pending_sql(self) -> &'static str {
        match self {
            Self::Memory => {
                r#"SELECT m.id, m.user_id, m.content AS text, m.updated_at_unix AS version
                   FROM memories m
                   LEFT JOIN memory_embeddings e ON e.memory_id = m.id
                   WHERE m.lifecycle_status = 'active'
                       AND (e.memory_id IS NULL OR e.model <> ?1
                           OR e.source_updated_at_unix <> m.updated_at_unix)
                   ORDER BY m.updated_at_unix DESC, m.id
                   LIMIT ?2"#
            }
            Self::Moment => {
                r#"SELECT m.id, m.user_id, m.text, m.updated_at_unix AS version
                   FROM moments m
                   LEFT JOIN moment_embeddings e ON e.moment_id = m.id
                   WHERE e.moment_id IS NULL OR e.model <> ?1
                       OR e.source_updated_at_unix <> m.updated_at_unix
                   ORDER BY m.updated_at_unix DESC, m.id
                   LIMIT ?2"#
            }
            Self::Message => {
                r#"SELECT m.id, m.user_id, m.content AS text, 0 AS version
                   FROM messages m
                   LEFT JOIN message_embeddings e ON e.message_id = m.id
                   WHERE m.role IN ('user', 'assistant') AND m.content IS NOT NULL
                       AND (e.message_id IS NULL OR e.model <> ?1)
                   ORDER BY m.created_at_unix DESC, m.sequence DESC
                   LIMIT ?2"#
            }
        }
    }

    /// Saves `?1`'s vector (`?5`) if the item still exists in the state it was read in; a vector
    /// for an item deleted or edited meanwhile is dropped, and the next pass catches up. A
    /// message's vector goes to `message_vectors` separately; this records it.
    fn save_sql(self) -> &'static str {
        match self {
            Self::Memory => {
                r#"INSERT INTO memory_embeddings
                       (memory_id, user_id, model, source_updated_at_unix, vector)
                   SELECT ?1, ?2, ?3, ?4, ?5
                   WHERE EXISTS (SELECT 1 FROM memories WHERE id = ?1 AND user_id = ?2
                       AND lifecycle_status = 'active' AND updated_at_unix = ?4)
                   ON CONFLICT (memory_id) DO UPDATE SET model = excluded.model,
                       source_updated_at_unix = excluded.source_updated_at_unix,
                       vector = excluded.vector"#
            }
            Self::Moment => {
                r#"INSERT INTO moment_embeddings
                       (moment_id, user_id, model, source_updated_at_unix, vector)
                   SELECT ?1, ?2, ?3, ?4, ?5
                   WHERE EXISTS (SELECT 1 FROM moments WHERE id = ?1 AND user_id = ?2
                       AND updated_at_unix = ?4)
                   ON CONFLICT (moment_id) DO UPDATE SET model = excluded.model,
                       source_updated_at_unix = excluded.source_updated_at_unix,
                       vector = excluded.vector"#
            }
            Self::Message => {
                r#"INSERT INTO message_embeddings (message_id, user_id, model)
                   SELECT ?1, ?2, ?3
                   WHERE ?4 = 0 AND ?5 IS NOT NULL
                       AND EXISTS (SELECT 1 FROM messages WHERE id = ?1 AND user_id = ?2)
                   ON CONFLICT (message_id) DO UPDATE SET model = excluded.model"#
            }
        }
    }
}

/// Replaces the message's row in `message_vectors` (which has no upsert).
async fn save_message_vector<C: ConnectionTrait>(
    connection: &C,
    message_id: &str,
    vector: &[f32],
) -> Result<(), DbErr> {
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "DELETE FROM message_vectors WHERE rowid = (SELECT rowid FROM messages WHERE id = ?1)",
            [message_id.into()],
        ))
        .await?;
    connection
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"INSERT INTO message_vectors (rowid, user_id, created_at_unix, embedding)
               SELECT rowid, user_id, created_at_unix, ?2 FROM messages WHERE id = ?1"#,
            [message_id.into(), super::vector::encode(vector).into()],
        ))
        .await?;
    Ok(())
}

/// An item whose vector is missing or stale.
#[derive(Clone, Debug, FromQueryResult, PartialEq, Eq)]
pub(crate) struct PendingItem {
    pub(crate) id: String,
    pub(crate) user_id: i64,
    pub(crate) text: String,
    /// The source row's `updated_at_unix` (always 0 for messages, which never change).
    pub(crate) version: i64,
}

/// How much of one owner's searchable data has a current vector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct IndexProgress {
    pub(crate) indexed: u64,
    pub(crate) total: u64,
}

#[derive(FromQueryResult)]
struct ProgressRow {
    indexed: i64,
    total: i64,
}

#[derive(Clone, Debug)]
pub(crate) struct EmbeddingStore {
    db: DatabaseConnection,
}

impl EmbeddingStore {
    pub(crate) fn from_connection(db: DatabaseConnection) -> Self {
        Self { db }
    }

    #[cfg(test)]
    pub(crate) fn new(pool: SqlitePool) -> Self {
        Self {
            db: SqlxSqliteConnector::from_sqlx_sqlite_pool(pool),
        }
    }

    /// Up to `limit` items of `kind`, across every owner, that need a vector from `model`.
    pub(crate) async fn pending(
        &self,
        kind: ItemKind,
        model: &str,
        limit: u32,
    ) -> Result<Vec<PendingItem>, DbErr> {
        PendingItem::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            kind.pending_sql(),
            [model.into(), limit.into()],
        ))
        .all(&self.db)
        .await
    }

    /// Saves one vector per item, in one transaction.
    pub(crate) async fn save(
        &self,
        kind: ItemKind,
        model: &str,
        items: &[PendingItem],
        vectors: &[Vec<f32>],
    ) -> Result<(), DbErr> {
        use sea_orm::TransactionTrait;
        let transaction = self.db.begin().await?;
        for (item, vector) in items.iter().zip(vectors) {
            let saved = transaction
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    kind.save_sql(),
                    [
                        item.id.clone().into(),
                        item.user_id.into(),
                        model.into(),
                        item.version.into(),
                        super::vector::encode(vector).into(),
                    ],
                ))
                .await?
                .rows_affected()
                > 0;
            if saved && kind == ItemKind::Message {
                save_message_vector(&transaction, &item.id, vector).await?;
            }
        }
        transaction.commit().await
    }

    /// How many of the owner's active memories, moments and messages have a vector from
    /// `model`.
    pub(crate) async fn progress(
        &self,
        user_id: UserId,
        model: &str,
    ) -> Result<IndexProgress, DbErr> {
        let row = ProgressRow::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            r#"SELECT
                   (SELECT COUNT(*) FROM memory_embeddings e
                       JOIN memories m ON m.id = e.memory_id
                       WHERE e.user_id = ?1 AND e.model = ?2
                           AND e.source_updated_at_unix = m.updated_at_unix)
                 + (SELECT COUNT(*) FROM moment_embeddings e
                       JOIN moments m ON m.id = e.moment_id
                       WHERE e.user_id = ?1 AND e.model = ?2
                           AND e.source_updated_at_unix = m.updated_at_unix)
                 + (SELECT COUNT(*) FROM message_embeddings
                       WHERE user_id = ?1 AND model = ?2) AS indexed,
                   (SELECT COUNT(*) FROM memories
                       WHERE user_id = ?1 AND lifecycle_status = 'active')
                 + (SELECT COUNT(*) FROM moments WHERE user_id = ?1)
                 + (SELECT COUNT(*) FROM messages
                       WHERE user_id = ?1 AND role IN ('user', 'assistant')
                           AND content IS NOT NULL) AS total"#,
            [user_id.as_i64().into(), model.into()],
        ))
        .one(&self.db)
        .await?
        .unwrap_or(ProgressRow {
            indexed: 0,
            total: 0,
        });
        Ok(IndexProgress {
            indexed: u64::try_from(row.indexed).unwrap_or(0),
            total: u64::try_from(row.total).unwrap_or(0),
        })
    }
}
