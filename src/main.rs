mod app;
mod db;
mod download;
mod ui;

use anyhow::Result;

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = app::App::new()?;
    app.run().await?;
    Ok(())
}
