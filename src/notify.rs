use notify_rust::Notification;

use crate::app::truncate_chars;

/// Kirim notifikasi desktop (non-blocking)
pub fn notify_download_complete(filename: &str, size: &str) {
    let title = "✅ Download Selesai";
    let body = format!("{}\nUkuran: {}", filename, size);

    // Spawn di thread terpisah agar tidak block TUI
    let title = title.to_string();
    std::thread::spawn(move || {
        let _ = Notification::new()
            .summary(&title)
            .body(&body)
            .icon("download")
            .timeout(5000)
            .show();
    });
}

pub fn notify_download_error(filename: &str, error: &str) {
    let title = "❌ Download Gagal";
    let body = format!("{}\n{}", filename, error);

    let title = title.to_string();
    std::thread::spawn(move || {
        let _ = Notification::new()
            .summary(&title)
            .body(&body)
            .icon("dialog-error")
            .timeout(5000)
            .show();
    });
}

pub fn notify_clipboard_url(url: &str) {
    let display = truncate_chars(url, 50);

    std::thread::spawn(move || {
        let _ = Notification::new()
            .summary("🔗 URL Terdeteksi di Clipboard")
            .body(&display)
            .icon("edit-paste")
            .timeout(3000)
            .show();
    });
}
