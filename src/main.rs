mod aes;
mod app;
mod clipboard;
mod config;
mod db;
mod diag;
mod download;
mod filename;
mod headers;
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
    if contains_version_flag(std::env::args().skip(1)) {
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
    let Some(instance) = instance::InstanceLock::acquire(&lock_path).await else {
        eprintln!("DLM sudah berjalan di sesi ini. Pakai jendela yang sudah terbuka,");
        eprintln!("atau keluar dari sana dulu dengan [q].");
        std::process::exit(1);
    };
    if instance.is_degraded() {
        eprintln!("⚠ Kunci instance tidak bisa dipakai di filesystem ini — DLM lain");
        eprintln!("  mungkin tetap bisa berjalan bersamaan. Lihat log [l].");
    }

    screen::install_panic_hook();
    let mut app = app::App::new()?;
    app.run().await?;
    Ok(())
}

/// `true` kalau salah satu argumen (di luar nama program) adalah flag versi.
///
/// Dipisah sebagai fungsi supaya bisa dites tanpa menyentuh `env` proses.
fn contains_version_flag(mut args: impl Iterator<Item = String>) -> bool {
    args.any(|arg| matches!(arg.as_str(), "--version" | "-V"))
}

#[cfg(test)]
mod tests {
    use super::contains_version_flag;

    fn argv<'a>(items: &'a [&'a str]) -> impl Iterator<Item = String> + 'a {
        items.iter().map(|item| item.to_string())
    }

    #[test]
    fn version_flag_is_found_in_any_position() {
        assert!(contains_version_flag(argv(&["--version"])));
        assert!(contains_version_flag(argv(&["-V"])));
        assert!(contains_version_flag(argv(&["--lain", "-V"])));
    }

    #[test]
    fn other_arguments_are_not_version_flags() {
        assert!(!contains_version_flag(argv(&[])));
        assert!(!contains_version_flag(argv(&["--versi"])));
        assert!(!contains_version_flag(argv(&["-v"])));
    }
}
