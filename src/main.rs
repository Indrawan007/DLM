mod app;
mod clipboard;
mod config;
mod db;
mod diag;
mod download;
mod notify;
mod server;
mod stats;
mod theme;
mod ui;

use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = app::App::new()?;
    app.run().await?;
    Ok(())
}
