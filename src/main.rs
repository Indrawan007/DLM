mod app;
mod download;
mod ui;

use anyhow::{Context, Result};
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<()> {
    // ── Parse argument ──
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("Usage: dlm <URL>");
        eprintln!("Example: dlm https://example.com/file.zip");
        std::process::exit(1);
    }
    let url = &args[1];

    // Validasi URL sederhana
    if !url.starts_with("http://") && !url.starts_with("https://") {
        eprintln!("Error: URL harus dimulai dengan http:// atau https://");
        std::process::exit(1);
    }

    // ── Tentukan direktori download ──
    let download_dir = dirs_fallback();
    std::fs::create_dir_all(&download_dir)
        .context("Gagal membuat direktori download")?;

    // ── Jalankan App ──
    let mut app = app::App::new(download_dir);
    app.run(url).await?;

    Ok(())
}

/// Fallback download directory
fn dirs_fallback() -> PathBuf {
    // Coba ~/Downloads, fallback ke ~/dlm
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    let downloads = PathBuf::from(&home).join("Downloads");
    if downloads.exists() {
        downloads
    } else {
        PathBuf::from(&home).join("dlm")
    }
}
