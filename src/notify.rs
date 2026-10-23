use notify_rust::Notification;

/// Catat gagalnya pengiriman notifikasi ke log diagnostik.
///
/// Hyprland — dan banyak compositor Wayland minimal lain — **tidak membawa
/// daemon notifikasi sendiri**; `mako`, `dunst`, atau `swaync` harus dipasang
/// terpisah. Tanpa daemon, pengiriman notifikasi gagal, dan versi lama
/// menelan errornya tanpa jejak sehingga yang terlihat user hanyalah "tidak
/// ada notifikasi" tanpa petunjuk sebabnya. Sekarang alasannya muncul di
/// ticker footer dan di overlay `[l] Log`.
fn log_failure(error: impl std::fmt::Display) {
    crate::diag::log(format!(
        "Notifikasi desktop gagal (perlu daemon seperti mako/dunst/swaync): {error}"
    ));
}

/// Kirim notifikasi desktop (non-blocking)
pub fn notify_download_complete(filename: &str, size: &str) {
    let title = "✅ Download Selesai";
    let body = format!("{}\nUkuran: {}", filename, size);

    // Spawn di thread terpisah agar tidak block TUI
    let title = title.to_string();
    std::thread::spawn(move || {
        if let Err(error) = Notification::new()
            .summary(&title)
            .body(&body)
            .icon("download")
            .timeout(5000)
            .show()
        {
            log_failure(&error);
        }
    });
}

pub fn notify_download_error(filename: &str, error: &str) {
    let title = "❌ Download Gagal";
    let body = format!("{}\n{}", filename, error);

    let title = title.to_string();
    std::thread::spawn(move || {
        if let Err(error) = Notification::new()
            .summary(&title)
            .body(&body)
            .icon("dialog-error")
            .timeout(5000)
            .show()
        {
            log_failure(&error);
        }
    });
}

pub fn notify_clipboard_url(url: &str) {
    let display = crate::ui::truncate(url, 50);

    std::thread::spawn(move || {
        if let Err(error) = Notification::new()
            .summary("🔗 URL Terdeteksi di Clipboard")
            .body(&display)
            .icon("edit-paste")
            .timeout(3000)
            .show()
        {
            log_failure(&error);
        }
    });
}

/// URL yang dikirim ekstensi browser.
///
/// Terpisah dari `notify_clipboard_url`: versi lama memakai fungsi clipboard
/// dengan prefix "🌐 " sehingga notifikasi browser mengaku "Terdeteksi di
/// Clipboard" padahal user tidak menyalin apa pun.
pub fn notify_browser_url(url: &str) {
    let display = crate::ui::truncate(url, 50);

    std::thread::spawn(move || {
        if let Err(error) = Notification::new()
            .summary("🌐 Diterima dari Browser")
            .body(&display)
            .icon("network-transmit")
            .timeout(3000)
            .show()
        {
            log_failure(&error);
        }
    });
}
