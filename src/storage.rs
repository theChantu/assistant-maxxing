use std::{
    collections::HashSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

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
    (
        "0011_create_user_data_lifecycle",
        include_str!("../migrations/0011_create_user_data_lifecycle.sql"),
    ),
    (
        "0012_create_approval_execution",
        include_str!("../migrations/0012_create_approval_execution.sql"),
    ),
    (
        "0013_create_agent_routines",
        include_str!("../migrations/0013_create_agent_routines.sql"),
    ),
    (
        "0014_add_agent_run_budgets",
        include_str!("../migrations/0014_add_agent_run_budgets.sql"),
    ),
    (
        "0015_create_agent_action_proposals",
        include_str!("../migrations/0015_create_agent_action_proposals.sql"),
    ),
    (
        "0016_add_agent_action_notifications",
        include_str!("../migrations/0016_add_agent_action_notifications.sql"),
    ),
    (
        "0017_add_agent_routine_action_policy",
        include_str!("../migrations/0017_add_agent_routine_action_policy.sql"),
    ),
    (
        "0018_add_agent_routine_action_scope",
        include_str!("../migrations/0018_add_agent_routine_action_scope.sql"),
    ),
    (
        "0019_add_agent_run_trigger_kind",
        include_str!("../migrations/0019_add_agent_run_trigger_kind.sql"),
    ),
    (
        "0020_create_today_deliveries",
        include_str!("../migrations/0020_create_today_deliveries.sql"),
    ),
    (
        "0021_add_reminder_snooze",
        include_str!("../migrations/0021_add_reminder_snooze.sql"),
    ),
    (
        "0022_create_projects",
        include_str!("../migrations/0022_create_projects.sql"),
    ),
    (
        "0023_bound_project_membership",
        include_str!("../migrations/0023_bound_project_membership.sql"),
    ),
    (
        "0024_create_calendars",
        include_str!("../migrations/0024_create_calendars.sql"),
    ),
    (
        "0025_schedule_calendar_refresh",
        include_str!("../migrations/0025_schedule_calendar_refresh.sql"),
    ),
    (
        "0026_create_game_advice_invocations",
        include_str!("../migrations/0026_create_game_advice_invocations.sql"),
    ),
    (
        "0027_create_model_discovery_cache",
        include_str!("../migrations/0027_create_model_discovery_cache.sql"),
    ),
    (
        "0028_provider_credentials",
        include_str!("../migrations/0028_provider_credentials.sql"),
    ),
    (
        "0029_name_initial_openrouter_source",
        include_str!("../migrations/0029_name_initial_openrouter_source.sql"),
    ),
    (
        "0030_chatgpt_plan",
        include_str!("../migrations/0030_chatgpt_plan.sql"),
    ),
    (
        "0031_create_skills",
        include_str!("../migrations/0031_create_skills.sql"),
    ),
    (
        "0032_project_conversations_and_notes",
        include_str!("../migrations/0032_project_conversations_and_notes.sql"),
    ),
    (
        "0033_cached_prompt_tokens",
        include_str!("../migrations/0033_cached_prompt_tokens.sql"),
    ),
    (
        "0034_create_companion_self",
        include_str!("../migrations/0034_create_companion_self.sql"),
    ),
    (
        "0035_create_moments",
        include_str!("../migrations/0035_create_moments.sql"),
    ),
    (
        "0036_create_mood_entries",
        include_str!("../migrations/0036_create_mood_entries.sql"),
    ),
    (
        "0037_create_embeddings",
        include_str!("../migrations/0037_create_embeddings.sql"),
    ),
];

/// Makes the sqlite-vec extension (`vec0` tables and `vec_*` functions) available to every SQLite
/// connection opened from now on in this process. Idempotent; call it before opening a pool.
pub(crate) fn register_sqlite_vec() {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once(|| {
        type EntryPoint = unsafe extern "C" fn(
            *mut libsqlite3_sys::sqlite3,
            *mut *mut std::ffi::c_char,
            *const libsqlite3_sys::sqlite3_api_routines,
        ) -> std::ffi::c_int;
        // SAFETY: `sqlite3_vec_init` is the extension's C entry point, which has exactly the
        // `EntryPoint` signature SQLite calls auto extensions with; the `sqlite-vec` crate only
        // declares it without arguments. Registration happens once, before any connection that
        // relies on it is opened.
        unsafe {
            let entry_point = std::mem::transmute::<*const (), EntryPoint>(
                sqlite_vec::sqlite3_vec_init as *const (),
            );
            libsqlite3_sys::sqlite3_auto_extension(Some(entry_point));
        }
    });
}

pub(crate) async fn connect(
    settings: &StorageSettings,
) -> Result<DatabaseConnection, StorageError> {
    register_sqlite_vec();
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

pub(crate) async fn backup_database(
    settings: &StorageSettings,
    destination: &Path,
) -> Result<(), OperatorStorageError> {
    let source = database_path(&settings.database_url)?;
    ensure_distinct_paths(&source, destination)?;
    if destination.exists() {
        return Err(OperatorStorageError::DestinationExists(
            destination.to_path_buf(),
        ));
    }
    let parent = parent_directory(destination);
    if !parent.is_dir() {
        return Err(OperatorStorageError::MissingParent(parent.to_path_buf()));
    }
    let db = connect(settings).await?;
    let escaped = destination.to_string_lossy().replace('\'', "''");
    let result = db
        .execute_unprepared(&format!("VACUUM INTO '{escaped}'"))
        .await;
    db.close().await?;
    result?;
    Ok(())
}

pub(crate) async fn restore_database(
    settings: &StorageSettings,
    source: &Path,
) -> Result<(), OperatorStorageError> {
    let destination = database_path(&settings.database_url)?;
    ensure_distinct_paths(source, &destination)?;
    validate_backup(source).await?;
    let parent = parent_directory(&destination);
    if !parent.is_dir() {
        return Err(OperatorStorageError::MissingParent(parent.to_path_buf()));
    }

    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    let mut input = fs::File::open(source)?;
    io::copy(&mut input, &mut temporary)?;
    temporary.as_file_mut().flush()?;
    temporary.as_file().sync_all()?;
    let staging = parent.join(format!(".assistant-restore-{}.tmp", uuid::Uuid::new_v4()));
    temporary
        .persist_noclobber(&staging)
        .map_err(|error| error.error)?;
    let previous = parent.join(format!(".assistant-previous-{}.tmp", uuid::Uuid::new_v4()));
    let had_previous = destination.exists();
    if had_previous {
        fs::rename(&destination, &previous)?;
    }
    if let Err(error) = remove_sqlite_sidecars(&destination) {
        if had_previous {
            let _ = fs::rename(&previous, &destination);
        }
        let _ = fs::remove_file(&staging);
        return Err(error.into());
    }
    if let Err(error) = fs::rename(&staging, &destination) {
        if had_previous {
            let _ = fs::rename(&previous, &destination);
        }
        let _ = fs::remove_file(&staging);
        return Err(error.into());
    }
    if had_previous {
        fs::remove_file(previous)?;
    }
    Ok(())
}

async fn validate_backup(path: &Path) -> Result<(), OperatorStorageError> {
    if !path.is_file() {
        return Err(OperatorStorageError::InvalidBackup);
    }
    register_sqlite_vec();
    let mut options = ConnectOptions::new(database_url_for_path(path));
    options
        .max_connections(1)
        .connect_timeout(Duration::from_secs(5))
        .map_sqlx_sqlite_opts(|options| options.read_only(true).foreign_keys(true));
    let db = Database::connect(options)
        .await
        .map_err(|_| OperatorStorageError::InvalidBackup)?;
    let integrity = db
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            "PRAGMA integrity_check".to_owned(),
        ))
        .await
        .map_err(|_| OperatorStorageError::InvalidBackup)?
        .ok_or(OperatorStorageError::InvalidBackup)?
        .try_get::<String>("", "integrity_check")
        .map_err(|_| OperatorStorageError::InvalidBackup)?;
    let versions = AppliedMigration::find_by_statement(Statement::from_string(
        DbBackend::Sqlite,
        "SELECT version FROM application_migrations".to_owned(),
    ))
    .all(&db)
    .await
    .map_err(|_| OperatorStorageError::InvalidBackup)?
    .into_iter()
    .map(|row| row.version)
    .collect::<HashSet<_>>();
    db.close()
        .await
        .map_err(|_| OperatorStorageError::InvalidBackup)?;
    let expected = MIGRATIONS
        .iter()
        .map(|(version, _)| (*version).to_owned())
        .collect::<HashSet<_>>();
    if integrity != "ok" || versions != expected {
        return Err(OperatorStorageError::InvalidBackup);
    }
    Ok(())
}

fn database_path(database_url: &str) -> Result<PathBuf, OperatorStorageError> {
    let raw = database_url
        .strip_prefix("sqlite://")
        .or_else(|| database_url.strip_prefix("sqlite:"))
        .ok_or(OperatorStorageError::UnsupportedDatabaseUrl)?;
    let raw = raw.split('?').next().unwrap_or(raw);
    if raw.is_empty() || raw == ":memory:" {
        return Err(OperatorStorageError::UnsupportedDatabaseUrl);
    }
    #[cfg(windows)]
    let raw = if raw.starts_with('/') && raw.as_bytes().get(2) == Some(&b':') {
        &raw[1..]
    } else {
        raw
    };
    Ok(PathBuf::from(raw))
}

fn database_url_for_path(path: &Path) -> String {
    format!("sqlite://{}", path.to_string_lossy().replace('\\', "/"))
}

fn ensure_distinct_paths(left: &Path, right: &Path) -> Result<(), OperatorStorageError> {
    if let (Ok(left), Ok(right)) = (fs::canonicalize(left), fs::canonicalize(right))
        && left == right
    {
        return Err(OperatorStorageError::SamePath);
    }
    let current = std::env::current_dir()?;
    let absolute = |path: &Path| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            current.join(path)
        }
    };
    if absolute(left) == absolute(right) {
        Err(OperatorStorageError::SamePath)
    } else {
        Ok(())
    }
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn remove_sqlite_sidecars(database: &Path) -> io::Result<()> {
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", database.to_string_lossy()));
        match fs::remove_file(sidecar) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) async fn connect_with_options(
    options: SqliteConnectOptions,
) -> Result<SqlitePool, StorageError> {
    register_sqlite_vec();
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
pub enum StorageError {
    #[error("SQLite database operation failed")]
    Orm(#[from] sea_orm::DbErr),

    #[cfg(test)]
    #[error("failed to open SQLite database")]
    Sqlx(#[from] sqlx::Error),
}

#[derive(Debug, Error)]
pub enum OperatorStorageError {
    #[error("database backup or restore only supports file-backed SQLite URLs")]
    UnsupportedDatabaseUrl,
    #[error("backup source and destination must be different files")]
    SamePath,
    #[error("backup destination already exists: {0}")]
    DestinationExists(PathBuf),
    #[error("backup destination parent directory does not exist: {0}")]
    MissingParent(PathBuf),
    #[error("backup is not an intact Assistant Maxxing database at the current schema version")]
    InvalidBackup,
    #[error("database operation failed")]
    Storage(#[from] StorageError),
    #[error("database file operation failed")]
    Io(#[from] io::Error),
    #[error("SQLite operation failed")]
    Database(#[from] sea_orm::DbErr),
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectionTrait, DbBackend, SqlxSqliteConnector, Statement};
    use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};

    use crate::config::StorageSettings;

    use super::{
        MIGRATIONS, OperatorStorageError, backup_database, connect, connect_with_options,
        restore_database,
    };

    #[tokio::test]
    async fn production_connector_opens_and_migrates_sqlite() {
        let directory = crate::test_folders::tempdir().unwrap();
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
    async fn sqlite_vec_is_available_and_reads_our_vectors() {
        let directory = crate::test_folders::tempdir().unwrap();
        let pool = connect_with_options(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true),
        )
        .await
        .unwrap();
        let version: String = sqlx::query_scalar("SELECT vec_version()")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(version.starts_with('v'), "{version}");
        sqlx::query(
            "CREATE VIRTUAL TABLE probe USING vec0(
                user_id integer partition key,
                at integer,
                embedding float[3] distance_metric=cosine
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (rowid, vector) in [(7_i64, [1.0_f32, 0.0, 0.0]), (9, [0.0, 1.0, 0.0])] {
            sqlx::query("INSERT INTO probe (rowid, user_id, at, embedding) VALUES (?, 1, 5, ?)")
                .bind(rowid)
                .bind(crate::recall::vector::encode(&vector))
                .execute(&pool)
                .await
                .unwrap();
        }
        let nearest: Vec<(i64, f64)> = sqlx::query_as(
            "SELECT rowid, distance FROM probe
             WHERE embedding MATCH ? AND k = 2 AND user_id = 1 AND at >= 0 AND at < 10
             ORDER BY distance",
        )
        .bind(crate::recall::vector::encode(&[0.9, 0.1, 0.0]))
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(nearest[0].0, 7);
        assert!(nearest[0].1 < nearest[1].1);
    }

    #[tokio::test]
    async fn migrations_are_tracked_and_idempotent() {
        let directory = crate::test_folders::tempdir().unwrap();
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

    #[tokio::test]
    async fn action_notification_migration_preserves_delivery_state() {
        let directory = crate::test_folders::tempdir().unwrap();
        // The later migrations create vec0 tables.
        super::register_sqlite_vec();
        let pool = SqlitePool::connect_with(
            SqliteConnectOptions::new()
                .filename(directory.path().join("assistant.db"))
                .create_if_missing(true)
                .foreign_keys(true),
        )
        .await
        .unwrap();
        let db = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone());
        for &(version, sql) in MIGRATIONS {
            if version == "0016_add_agent_action_notifications" {
                break;
            }
            db.execute_unprepared(sql).await.unwrap();
        }
        db.execute_unprepared(
            r#"
            INSERT INTO users (id, role, status, created_at_unix, updated_at_unix)
                VALUES (1, 'member', 'active', 1, 1);
            INSERT INTO user_identities (id, user_id, transport, external_id, created_at_unix)
                VALUES ('00000000-0000-0000-0000-000000000001', 1, 'terminal', 'owner', 1);
            INSERT INTO reminders (
                id, user_id, delivery_transport, delivery_address, content,
                creation_idempotency_key, due_at_unix, status, created_at_unix
            ) VALUES (
                '00000000-0000-0000-0000-000000000002', 1, 'terminal', 'owner',
                'private reminder', 'create-reminder', 2, 'queued', 1
            );
            INSERT INTO delivery_outbox (
                id, user_id, delivery_transport, delivery_address, payload_kind, text_content,
                source_kind, reminder_id, automation_occurrence_id, proactive_run_id,
                purpose, status, available_at_unix, claim_token, claimed_at_unix,
                created_at_unix, sent_at_unix, terminal_at_unix, failure_kind
            ) VALUES (
                '00000000-0000-0000-0000-000000000003', 1, 'terminal', 'owner', 'text',
                'private reminder', 'reminder', '00000000-0000-0000-0000-000000000002',
                NULL, NULL, 'notification', 'sending', 2,
                '00000000-0000-0000-0000-000000000004', 2, 2, NULL, NULL, NULL
            );
            INSERT INTO delivery_attempts (
                id, outbox_id, user_id, attempt_number, claim_token, status,
                started_at_unix, finished_at_unix, failure_kind
            ) VALUES (
                '00000000-0000-0000-0000-000000000005',
                '00000000-0000-0000-0000-000000000003', 1, 1,
                '00000000-0000-0000-0000-000000000004', 'running', 2, NULL, NULL
            );
            INSERT INTO terminal_inbox (
                id, user_id, delivery_transport, delivery_address, content,
                status, created_at_unix, read_at_unix
            ) VALUES (
                '00000000-0000-0000-0000-000000000003', 1, 'terminal', 'owner',
                'private reminder', 'unread', 2, NULL
            );
            "#,
        )
        .await
        .unwrap();

        let notification_migration = MIGRATIONS
            .iter()
            .find(|(version, _)| *version == "0016_add_agent_action_notifications")
            .unwrap();
        db.execute_unprepared(notification_migration.1)
            .await
            .unwrap();

        for table in ["delivery_outbox", "delivery_attempts", "terminal_inbox"] {
            let row = db
                .query_one_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    format!("SELECT COUNT(*) AS count FROM {table}"),
                ))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.try_get::<i64>("", "count").unwrap(), 1, "{table}");
        }
        let outbox = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT text_content, status, agent_action_proposal_id FROM delivery_outbox"
                    .to_owned(),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            outbox.try_get::<String>("", "text_content").unwrap(),
            "private reminder"
        );
        assert_eq!(outbox.try_get::<String>("", "status").unwrap(), "sending");
        assert!(
            outbox
                .try_get::<Option<String>>("", "agent_action_proposal_id")
                .unwrap()
                .is_none()
        );
        let violations = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "PRAGMA foreign_key_check".to_owned(),
            ))
            .await
            .unwrap();
        assert!(violations.is_empty());
        pool.close().await;
    }

    #[tokio::test]
    async fn operator_backup_and_restore_replace_the_database_atomically() {
        let directory = crate::test_folders::tempdir().unwrap();
        let database = directory.path().join("assistant.db");
        let backup = directory.path().join("assistant-backup.db");
        let settings = StorageSettings {
            database_url: format!("sqlite://{}", database.to_string_lossy().replace('\\', "/")),
        };
        let db = connect(&settings).await.unwrap();
        db.execute_unprepared(
            "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('member', 'active', 1, 1)",
        )
        .await
        .unwrap();
        db.close().await.unwrap();

        backup_database(&settings, &backup).await.unwrap();
        let db = connect(&settings).await.unwrap();
        db.execute_unprepared(
            "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('member', 'active', 2, 2)",
        )
        .await
        .unwrap();
        db.close().await.unwrap();

        restore_database(&settings, &backup).await.unwrap();
        let db = connect(&settings).await.unwrap();
        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT COUNT(*) AS count FROM users".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<i64>("", "count").unwrap(), 1);
        db.close().await.unwrap();
    }

    #[tokio::test]
    async fn invalid_operator_backup_does_not_replace_the_database() {
        let directory = crate::test_folders::tempdir().unwrap();
        let database = directory.path().join("assistant.db");
        let backup = directory.path().join("invalid.db");
        std::fs::write(&backup, b"not sqlite").unwrap();
        let settings = StorageSettings {
            database_url: format!("sqlite://{}", database.to_string_lossy().replace('\\', "/")),
        };
        let db = connect(&settings).await.unwrap();
        db.execute_unprepared(
            "INSERT INTO users (role, status, created_at_unix, updated_at_unix) VALUES ('member', 'active', 1, 1)",
        )
        .await
        .unwrap();
        db.close().await.unwrap();

        let error = restore_database(&settings, &backup).await.unwrap_err();
        assert!(matches!(error, OperatorStorageError::InvalidBackup));
        let db = connect(&settings).await.unwrap();
        let row = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT COUNT(*) AS count FROM users".to_owned(),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<i64>("", "count").unwrap(), 1);
        db.close().await.unwrap();
    }
}
