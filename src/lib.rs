mod app;
mod application;
mod assistant;
mod config;
mod conversation;
mod identity;
mod model;
#[allow(
    dead_code,
    reason = "reminder creation is staged for the natural-language scheduling milestone"
)]
mod reminder;
mod storage;
mod telegram;
mod tools;
mod transport;

pub use app::{App, AppError};
pub use config::{Config, ConfigError, ConfigKey};
