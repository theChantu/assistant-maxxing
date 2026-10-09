use anyhow::{Context, Result};
use assistant_maxxing::{
    App, Config, attach_tui, backup_database, initialize_database, local_runtime_available,
    restore_database,
};
use clap::Parser;
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "assistant-maxxing",
    version,
    about = "Modular personal assistant"
)]
struct Args {
    /// Run the application without opening the terminal interface.
    #[arg(long, conflicts_with = "attach")]
    headless: bool,

    /// Require an existing local runtime and attach the terminal interface.
    #[arg(long)]
    attach: bool,

    /// Create a consistent SQLite database backup and exit.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["headless", "attach", "restore_database", "confirm_restore_database"])]
    backup_database: Option<PathBuf>,

    /// Replace the SQLite database from a validated backup and exit.
    #[arg(long, value_name = "PATH", requires = "confirm_restore_database", conflicts_with_all = ["headless", "attach", "backup_database"])]
    restore_database: Option<PathBuf>,

    /// Confirm replacement of the configured SQLite database.
    #[arg(long, requires = "restore_database")]
    confirm_restore_database: bool,

    /// Create the configured SQLite database, apply migrations, and exit.
    #[arg(long, conflicts_with_all = ["headless", "attach", "backup_database", "restore_database", "confirm_restore_database"])]
    migrate_database: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    let args = Args::parse();

    if let Some(destination) = args.backup_database.as_deref() {
        let config = Config::from_env().context("failed to load configuration")?;
        backup_database(&config, destination)
            .await
            .context("database backup failed")?;
        println!("Database backup created at {}", destination.display());
        return Ok(());
    }
    if let Some(source) = args.restore_database.as_deref() {
        let config = Config::from_env().context("failed to load configuration")?;
        restore_database(&config, source)
            .await
            .context("database restore failed")?;
        println!("Database restored from {}", source.display());
        return Ok(());
    }
    if args.migrate_database {
        let config = Config::from_env().context("failed to load configuration")?;
        initialize_database(&config)
            .await
            .context("database migration failed")?;
        println!("Database migrations applied.");
        return Ok(());
    }

    if args.headless {
        tracing_subscriber::fmt::init();
    }

    let control_address = Config::local_ui_bind_address_from_env()
        .context("failed to load local UI configuration")?;
    let runtime_available = local_runtime_available(control_address).await;
    if args.attach || (!args.headless && runtime_available) {
        if !runtime_available {
            anyhow::bail!("no local assistant runtime is available at {control_address}");
        }
        let attach_code =
            rpassword::prompt_password("Attach code: ").context("failed to read attach code")?;
        attach_tui(control_address, attach_code)
            .await
            .context("terminal interface failed")?;
        return Ok(());
    }

    let config = Config::from_env().context("failed to load configuration")?;
    let app = App::new(config)
        .await
        .context("failed to initialize application")?;
    if args.headless {
        app.run().await
    } else {
        app.run_with_tui().await
    }
    .context("application runtime failed")?;

    Ok(())
}
