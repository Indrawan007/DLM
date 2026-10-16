mod app;
mod config;
mod download;
mod event;
mod queue;
mod ui;
mod notify;

use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    let config = config::Config::load()?;
    let mut app = app::App::new(config).await?;
    app.run().await?;
    Ok(())
}
