use anyhow::{Context, Result};
use assistant_maxxing::{App, Config, attach_tui, local_runtime_available};
use clap::Parser;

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
}

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt::init();
    let args = Args::parse();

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
