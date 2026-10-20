use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

/// Spawn clipboard monitor (wl-paste --watch)
/// Mengirim URL yang terdeteksi ke channel
pub fn spawn_clipboard_monitor(tx: mpsc::Sender<String>) {
    tokio::spawn(async move {
        // Cek apakah wl-paste tersedia
        let check = Command::new("which")
            .arg("wl-paste")
            .output()
            .await;

        if check.is_err() || !check.unwrap().status.success() {
            eprintln!("  ⚠ wl-paste tidak ditemukan. Clipboard monitor disabled.");
            eprintln!("    Install: sudo pacman -S wl-clipboard");
            return;
        }

        let mut child = match Command::new("wl-paste")
            .arg("--watch")
            .arg("sh")
            .arg("-c")
            .arg("wl-paste --no-newline")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("  ⚠ Gagal start clipboard monitor: {}", e);
                return;
            }
        };

        let stdout = match child.stdout.take() {
            Some(s) => s,
            None => return,
        };

        let mut reader = BufReader::new(stdout).lines();
        let mut last_url = String::new();

        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim().to_string();

            // Filter: hanya URL http/https
            if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                continue;
            }

            // Filter: skip jika sama dengan URL terakhir (avoid spam)
            if trimmed == last_url {
                continue;
            }

            last_url = trimmed.clone();
            if tx.send(trimmed).await.is_err() {
                break; // App closed
            }
        }
        // wl-paste --watch mati (killed/compositor restart) → log dan coba restart sekali (S-06)
        eprintln!("  ⚠ Clipboard monitor mati, coba restart dalam 2s...");
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        // Loop restart di-handle App via re-spawn jika perlu; di sini cukup exit agar App tahu channel tertutup
    });
}
