use std::{str::FromStr, time::Duration};

use sqlx::{
    SqlitePool,
    migrate::MigrateError,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use thiserror::Error;

use crate::config::StorageSettings;

pub(crate) async fn connect(settings: &StorageSettings) -> Result<SqlitePool, StorageError> {
    let options = SqliteConnectOptions::from_str(&settings.database_url)?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));

    connect_with_options(options).await
}

pub(crate) async fn connect_with_options(
    options: SqliteConnectOptions,
) -> Result<SqlitePool, StorageError> {
    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;

    sqlx::migrate!().run(&pool).await?;

    Ok(pool)
}

#[derive(Debug, Error)]
pub(crate) enum StorageError {
    #[error("failed to open SQLite database")]
    Database(#[from] sqlx::Error),

    #[error("database migration failed")]
    Migration(#[from] MigrateError),
}
