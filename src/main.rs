mod aes;
mod app;
mod clipboard;
mod config;
mod db;
mod diag;
mod download;
mod instance;
mod notify;
mod perms;
mod screen;
mod server;
mod stats;
mod stream;
mod theme;
mod ui;

use anyhow::Result;

/// Versi aplikasi.
///
/// Satu-satunya sumber kebenaran adalah `version` di `Cargo.toml` — dibaca saat
/// compile lewat `env!`. Header TUI, komentar file config, dan User-Agent HTTP
/// semuanya memakai konstanta ini, jadi menaikkan versi cukup mengubah satu
/// baris di `Cargo.toml` (plus manifest ekstensi, yang dijaga `tests/version_check.sh`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[tokio::main]
async fn main() -> Result<()> {
    // `dlm --version` / `dlm -V` mencetak versi lalu keluar tanpa menyentuh
    // terminal (tanpa raw mode / alternate screen), jadi aman dipanggil dari
    // script atau `dlm --version | head -1`.
    if std::env::args()
        .skip(1)
        .any(|a| matches!(a.as_str(), "--version" | "-V"))
    {
        println!("dlm {}", VERSION);
        return Ok(());
    }

    // Harus sebelum `App::new`: ia membuka database dan langsung memasukkan
    // unduhan yang terputus ke antrian. Kuncinya hidup sampai proses berakhir.
    let lock_path = db::Database::db_path()?.with_file_name("dlm.lock");
    // Direktorinya dikunci sebelum ada berkas yang dibuat di dalamnya, jadi
    // database baru tidak sempat terbaca user lain di antara dibuat dan dibatasi.
    if let Some(dir) = lock_path.parent() {
        std::fs::create_dir_all(dir)?;
        perms::restrict_or_log(dir);
    }
    let Some(_instance) = instance::InstanceLock::acquire(&lock_path).await else {
        eprintln!("DLM sudah berjalan di sesi ini. Pakai jendela yang sudah terbuka,");
        eprintln!("atau keluar dari sana dulu dengan [q].");
        std::process::exit(1);
    };

    screen::install_panic_hook();
    let mut app = app::App::new()?;
    app.run().await?;
    Ok(())
}
