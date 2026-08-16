use anyhow::{Context, Result};
use assistant_maxxing::{App, Config};

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt::init();

    let config = Config::from_env().context("failed to load configuration")?;
    App::new(config)
        .await
        .context("failed to initialize application")?
        .run()
        .await
        .context("application runtime failed")?;

    Ok(())
}
