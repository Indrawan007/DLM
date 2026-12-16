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

    const MAX_CLIPBOARD_LINE: usize = 8192 + 64;
    let mut reader = BufReader::new(stdout);
    let mut delivered = false;

    while let Some(line) = read_bounded_line(&mut reader, MAX_CLIPBOARD_LINE).await {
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

/// Baca satu baris sampai batas `max_bytes`. Jika baris lebih panjang (mis.
/// pengguna menyalin berkas teks/base64 raksasa), sisanya dikuras tanpa
/// menumpuk di memori lalu dikembalikan sebagai string kosong agar dilewati.
async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut oversized = false;
    loop {
        let chunk = match reader.fill_buf().await {
            Ok(bytes) => bytes,
            Err(_) => return None,
        };
        if chunk.is_empty() {
            break;
        }
        let newline_pos = chunk.iter().position(|&b| b == b'\n');
        let take = newline_pos.map(|pos| pos + 1).unwrap_or(chunk.len());
        if !oversized {
            if buf.len().saturating_add(take) <= max_bytes {
                buf.extend_from_slice(&chunk[..take]);
            } else {
                oversized = true;
                buf.clear();
            }
        }
        reader.consume(take);
        if newline_pos.is_some() {
            break;
        }
    }
    if buf.is_empty() && !oversized {
        return None;
    }
    if oversized {
        return Some(String::new());
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::read_bounded_line;
    use std::io::Cursor;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn read_bounded_line_skips_oversized_and_keeps_following_url() {
        let data = format!("{}\nhttps://ok.test/file\n", "x".repeat(200));
        let mut reader = BufReader::new(Cursor::new(data.into_bytes()));
        assert_eq!(
            read_bounded_line(&mut reader, 64).await,
            Some(String::new())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 64).await.as_deref(),
            Some("https://ok.test/file\n")
        );
        assert_eq!(read_bounded_line(&mut reader, 64).await, None);
    }
}
