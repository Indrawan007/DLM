use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

/// Spawn clipboard monitor (wl-paste --watch)
/// Mengirim URL yang terdeteksi ke channel
pub fn spawn_clipboard_monitor(tx: mpsc::Sender<String>) {
    tokio::spawn(async move {
        // Cek ketersediaan langsung dari wl-paste-nya. Versi lama
        // memanggil `which` yang tidak selalu terpasang sebagai binary.
        let available = Command::new("wl-paste")
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map(|s| s.success())
            .unwrap_or(false);
        if !available {
            crate::diag::log(
                "⚠ wl-paste tidak ditemukan, clipboard monitor nonaktif. Install: wl-clipboard",
            );
            return;
        }

        // Watcher yang mati (compositor restart, wl-paste ter-kill) dihidupkan
        // lagi dengan backoff. Versi lama hanya mencetak "coba restart",
        // tidur 2 detik, lalu task-nya selesai — monitor mati permanen
        // tanpa ada yang menyadarinya.
        let mut last_url = String::new();
        let mut backoff_secs: u64 = 2;
        loop {
            match run_watcher(&tx, &mut last_url).await {
                WatcherExit::ChannelClosed => return,
                WatcherExit::Ended(delivered) => {
                    if delivered {
                        backoff_secs = 2;
                    }
                    crate::diag::log(format!(
                        "⚠ Clipboard monitor mati, restart dalam {backoff_secs}s..."
                    ));
                    tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(30);
                }
            }
        }
    });
}

enum WatcherExit {
    /// App sudah tutup (receiver ter-drop) — berhenti selamanya.
    ChannelClosed,
    /// Watcher berhenti. `true` kalau sempat mengirim minimal satu URL.
    Ended(bool),
}

async fn run_watcher(tx: &mpsc::Sender<String>, last_url: &mut String) -> WatcherExit {
    let mut child = match Command::new("wl-paste")
        .arg("--watch")
        .arg("sh")
        .arg("-c")
        // `; echo` wajib: tanpa newline penutup, output tiap perubahan
        // clipboard menempel jadi satu baris raksasa ("https://ahttps://b")
        // karena pembacaannya berbasis baris.
        .arg("wl-paste --no-newline; echo")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            crate::diag::log(format!("⚠ Gagal start clipboard monitor: {e}"));
            return WatcherExit::Ended(false);
        }
    };

    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => return WatcherExit::Ended(false),
    };

    let mut reader = BufReader::new(stdout).lines();
    let mut delivered = false;

    while let Ok(Some(line)) = reader.next_line().await {
        let trimmed = line.trim().to_string();

        // Filter: hanya URL http/https
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            continue;
        }

        // Filter: skip jika sama dengan URL terakhir (avoid spam).
        // `last_url` hidup di luar watcher, jadi restart tidak
        // menotifikasi ulang isi clipboard yang sama.
        if trimmed == *last_url {
            continue;
        }

        *last_url = trimmed.clone();
        delivered = true;
        if tx.send(trimmed).await.is_err() {
            return WatcherExit::ChannelClosed; // App closed
        }
    }

    let _ = child.wait().await;
    WatcherExit::Ended(delivered)
}
