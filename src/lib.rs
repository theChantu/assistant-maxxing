mod api_token;
mod app;
mod app_context;
mod application;
mod assistant;
mod automation;
mod behavior;
mod calendar;
pub mod cli;
mod command;
mod companion;
mod config;
mod conversation;
mod delivery;
mod entity;
pub mod evaluation;
mod follow_up;
mod game_advisor;
mod game_session;
pub mod http;
mod identity;
mod media;
mod memory;
mod model;
mod moment;
mod mood;
mod observability;
mod proactive;
mod project;
#[allow(
    dead_code,
    reason = "the index worker and the searches use it in the next steps"
)]
mod recall;
#[allow(
    dead_code,
    reason = "reminder creation is staged for the natural-language scheduling milestone"
)]
mod reminder;
mod skill;
mod storage;
mod telegram;
mod terminal;
#[cfg(test)]
mod test_folders;
mod today;
mod todo;
mod tools;
mod transport;
mod user_data;
mod web;

pub use app::{App, AppError};
pub use config::{Config, ConfigError, ConfigKey};
pub use storage::OperatorStorageError;

use std::{net::SocketAddr, sync::Arc};

use thiserror::Error;

pub async fn local_runtime_available(address: SocketAddr) -> bool {
    terminal::control::LocalControlClient::is_available(address).await
}

pub async fn attach_tui(address: SocketAddr, attach_code: String) -> Result<(), AttachError> {
    let client = terminal::control::LocalControlClient::new(address, Arc::from(attach_code))?;
    terminal::tui::run(client).await?;
    Ok(())
}

pub async fn backup_database(
    config: &Config,
    destination: &std::path::Path,
) -> Result<(), OperatorStorageError> {
    storage::backup_database(&config.storage, destination).await
}

pub async fn restore_database(
    config: &Config,
    source: &std::path::Path,
) -> Result<(), OperatorStorageError> {
    storage::restore_database(&config.storage, source).await
}

pub async fn initialize_database(config: &Config) -> Result<(), storage::StorageError> {
    storage::connect(&config.storage).await?.close().await?;
    Ok(())
}

#[derive(Debug, Error)]
#[error(transparent)]
pub struct AttachError(#[from] AttachErrorKind);

#[derive(Debug, Error)]
enum AttachErrorKind {
    #[error(transparent)]
    Control(#[from] terminal::control::LocalControlError),
    #[error(transparent)]
    Tui(#[from] terminal::tui::TuiError),
}

impl From<terminal::control::LocalControlError> for AttachError {
    fn from(error: terminal::control::LocalControlError) -> Self {
        Self(AttachErrorKind::Control(error))
    }
}

impl From<terminal::tui::TuiError> for AttachError {
    fn from(error: terminal::tui::TuiError) -> Self {
        Self(AttachErrorKind::Tui(error))
    }
}
