//! Diagnostik runtime yang aman untuk TUI.
//!
//! `eprintln!` dari task latar (socket server, clipboard watcher) menulis
//! langsung ke terminal. Saat raw mode + alternate screen sudah aktif,
//! tulisan itu mendarat di tengah layar TUI: render berikutnya menimpanya
//! sebagian, jadi yang terlihat user adalah teks acak yang berkedip — dan
//! pesannya sendiri hilang tanpa bisa dibaca lagi.
//!
//! Semua diagnostik karena itu ditampung di ring buffer in-memory,
//! ditampilkan sebagai satu baris ticker di footer, dan bisa dibaca lengkap
//! lewat overlay `[l] Log`.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

/// Jumlah baris maksimum yang disimpan.
const MAX_LINES: usize = 80;

/// Panjang maksimum satu baris, supaya satu pesan raksasa (mis. error HTTP
/// berisi seluruh body) tidak memakan seluruh buffer.
const MAX_LINE_LEN: usize = 300;

fn buffer() -> &'static Mutex<VecDeque<String>> {
    static BUFFER: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
    BUFFER.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Ratakan newline jadi spasi dan batasi panjangnya.
///
/// Pesan multi-baris akan merusak layout footer yang tingginya satu baris.
fn sanitize_line(message: &str) -> String {
    let flat: String = message.chars().take(MAX_LINE_LEN * 4).collect();
    let flat = flat.replace(['\n', '\r'], " ");
    flat.trim().chars().take(MAX_LINE_LEN).collect()
}

/// Catat satu pesan diagnostik. Aman dipanggil dari thread/task mana pun.
///
/// Lock yang keracunan (thread lain panic saat memegangnya) tidak boleh
/// membuat pemanggil ikut panic — diagnostik tidak sepenting itu, jadi
/// guard-nya dipulihkan lewat `into_inner`.
pub fn log(message: impl Into<String>) {
    let line = sanitize_line(&message.into());
    if line.is_empty() {
        return;
    }
    let mut lines = buffer().lock().unwrap_or_else(|e| e.into_inner());
    lines.push_back(line);
    while lines.len() > MAX_LINES {
        lines.pop_front();
    }
}

/// Semua baris, paling lama lebih dulu.
pub fn lines() -> Vec<String> {
    buffer()
        .lock()
        .map(|l| l.iter().cloned().collect())
        .unwrap_or_default()
}

/// Baris terbaru, untuk ticker di footer.
pub fn latest() -> Option<String> {
    buffer().lock().ok().and_then(|l| l.back().cloned())
}

#[cfg(test)]
mod tests {
    use super::{lines, log, sanitize_line, MAX_LINES, MAX_LINE_LEN};

    #[test]
    fn sanitize_line_flattens_newlines_and_caps_length() {
        assert_eq!(
            sanitize_line("baris satu\nbaris dua"),
            "baris satu baris dua"
        );
        assert_eq!(sanitize_line("  sudah rapi  "), "sudah rapi");
        assert_eq!(sanitize_line(""), "");
        // 4x batas: tetap terpotong tepat di MAX_LINE_LEN, tidak lebih.
        assert_eq!(
            sanitize_line(&"y".repeat(MAX_LINE_LEN * 4)).chars().count(),
            MAX_LINE_LEN
        );
    }

    #[test]
    fn buffer_never_grows_past_the_cap() {
        // Test lain (mis. parse warna tidak dikenal) bisa ikut menulis ke
        // buffer ini, jadi assertion-nya dibuat tahan terhadap penulis lain.
        for i in 0..(MAX_LINES * 2) {
            log(format!("diag-fill {i}"));
        }
        let all = lines();
        assert!(
            all.len() <= MAX_LINES,
            "buffer melampaui batas: {}",
            all.len()
        );
        assert!(all.iter().all(|l| !l.is_empty()));
        assert!(all.iter().all(|l| !l.contains('\n')));
    }

    #[test]
    fn empty_messages_are_dropped() {
        let before = lines().len();
        log("   ");
        log("\n");
        assert_eq!(lines().len(), before);
    }
}
