use std::time::Duration;

#[cfg(test)]
use sea_orm::SqlxSqliteConnector;
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, FromQueryResult,
    Statement, TransactionTrait,
};
#[cfg(test)]
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
use thiserror::Error;

use crate::config::StorageSettings;

const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_create_model_catalog",
        include_str!("../migrations/0001_create_model_catalog.sql"),
    ),
    (
        "0002_create_identity",
        include_str!("../migrations/0002_create_identity.sql"),
    ),
    (
        "0003_create_reminders",
        include_str!("../migrations/0003_create_reminders.sql"),
    ),
    (
        "0004_create_conversations",
        include_str!("../migrations/0004_create_conversations.sql"),
    ),
    (
        "0005_create_tools_and_approvals",
        include_str!("../migrations/0005_create_tools_and_approvals.sql"),
    ),
    (
        "0006_create_memory",
        include_str!("../migrations/0006_create_memory.sql"),
    ),
    (
        "0007_create_todos",
        include_str!("../migrations/0007_create_todos.sql"),
    ),
    (
        "0008_create_web_usage",
        include_str!("../migrations/0008_create_web_usage.sql"),
    ),
    (
        "0009_create_automations_and_delivery",
        include_str!("../migrations/0009_create_automations_and_delivery.sql"),
    ),
    (
        "0010_create_terminal_inbox",
        include_str!("../migrations/0010_create_terminal_inbox.sql"),
    ),
];

pub(crate) async fn connect(
    settings: &StorageSettings,
) -> Result<DatabaseConnection, StorageError> {
    let mut options = ConnectOptions::new(&settings.database_url);
    options
        .max_connections(5)
        .connect_timeout(Duration::from_secs(5))
        .map_sqlx_sqlite_opts(|options| {
            options
                .create_if_missing(true)
                .foreign_keys(true)
                .pragma("journal_mode", "WAL")
                .busy_timeout(Duration::from_secs(5))
        });
    let db = Database::connect(options).await?;
    run_migrations(&db).await?;
    Ok(db)
}

#[cfg(test)]
pub(crate) async fn connect_with_options(
    options: SqliteConnectOptions,
) -> Result<SqlitePool, StorageError> {
    let pool = SqlitePool::connect_with(options).await?;
    let db = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone());
    run_migrations(&db).await?;
    Ok(pool)
}

async fn run_migrations(db: &DatabaseConnection) -> Result<(), StorageError> {
    let transaction = db.begin().await?;
    transaction
        .execute_unprepared(
            r#"CREATE TABLE IF NOT EXISTS application_migrations (
                version TEXT PRIMARY KEY NOT NULL,
                applied_at_unix INTEGER NOT NULL
            ) STRICT"#,
        )
        .await?;
    let applied = AppliedMigration::find_by_statement(Statement::from_string(
        DbBackend::Sqlite,
        "SELECT version FROM application_migrations".to_owned(),
    ))
    .all(&transaction)
    .await?
    .into_iter()
    .map(|migration| migration.version)
    .collect::<std::collections::HashSet<_>>();

    for &(version, sql) in MIGRATIONS {
        if applied.contains(version) {
            continue;
        }
        transaction.execute_unprepared(sql).await?;
        transaction
            .execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO application_migrations (version, applied_at_unix) VALUES (?, unixepoch())",
                [version.into()],
            ))
            .await?;
    }
    transaction.commit().await?;
    Ok(())
}

#[derive(FromQueryResult)]
struct AppliedMigration {
    version: String,
}

#[derive(Debug, Error)]
pub(crate) enum StorageError {
    #[error("SQLite database operation failed")]
    Orm(#[from] sea_orm::DbErr),

    #[cfg(test)]
    #[error("failed to open SQLite database")]
    Sqlx(#[from] sqlx::Error),
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    use sqlx::sqlite::SqliteConnectOptions;

    use crate::config::StorageSettings;

    use super::{MIGRATIONS, connect, connect_with_options};

    #[tokio::test]
    async fn production_connector_opens_and_migrates_sqlite() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory
            .path()
            .join("assistant.db")
            .to_string_lossy()
            .replace('\\', "/");
        let db = connect(&StorageSettings {
            database_url: format!("sqlite://{path}"),
        })
        .await
        .unwrap();
        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT COUNT(*) AS count FROM application_migrations".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            row.try_get::<i64>("", "count").unwrap(),
            MIGRATIONS.len() as i64
        );
        db.close().await.unwrap();
    }

    #[tokio::test]
    async fn migrations_are_tracked_and_idempotent() {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("assistant.db"))
            .create_if_missing(true)
            .foreign_keys(true);

        let first = connect_with_options(options.clone()).await.unwrap();
        first.close().await;
        let reopened = connect_with_options(options).await.unwrap();
        let db = sea_orm::SqlxSqliteConnector::from_sqlx_sqlite_pool(reopened.clone());
        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT COUNT(*) AS count FROM application_migrations".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            row.try_get::<i64>("", "count").unwrap(),
            MIGRATIONS.len() as i64
        );
        reopened.close().await;
    }
}
