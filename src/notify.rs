use notify_rust::Notification;
use std::sync::{mpsc, OnceLock};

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

/// Satu notifikasi yang menunggu giliran di thread pekerja.
struct Payload {
    title: String,
    body: String,
    icon: &'static str,
    timeout_ms: i32,
}

/// Pengirim antrean notifikasi, dibuat malas tepat sekali seumur proses.
///
/// Versi lama melempar thread OS baru di setiap notifikasi. Jumlahnya
/// memang kecil secara praktik (notifikasi lahir dari penyelesaian task,
/// dan URL clipboard ter-dedup), tetapi pola tak terbatas itu diganti satu
/// thread pekerja + channel antrean `std::sync::mpsc` — pola aktor yang
/// sama dengan modul lain (audit L-09). Pengiriman dari thread TUI tetap
/// non-blocking: `send` ke antrean in-memory tidak menunggu daemon
/// notifikasi sama sekali.
fn sender() -> mpsc::Sender<Payload> {
    static SENDER: OnceLock<mpsc::Sender<Payload>> = OnceLock::new();
    SENDER
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Payload>();
            std::thread::spawn(move || {
                while let Ok(payload) = rx.recv() {
                    if let Err(error) = Notification::new()
                        .summary(&payload.title)
                        .body(&payload.body)
                        .icon(payload.icon)
                        .timeout(payload.timeout_ms)
                        .show()
                    {
                        log_failure(&error);
                    }
                }
            });
            tx
        })
        .clone()
}

/// Masukkan satu notifikasi ke antrean pekerja. Kegagalan antrean (thread
/// pekerja sudah mati) ditelan: notifikasi informasi, bukan jalur kritis.
fn enqueue(title: &str, body: String, icon: &'static str, timeout_ms: i32) {
    let _ = sender().send(Payload {
        title: title.to_string(),
        body,
        icon,
        timeout_ms,
    });
}

/// Kirim notifikasi desktop (non-blocking)
pub fn notify_download_complete(filename: &str, size: &str) {
    let body = format!("{}\nUkuran: {}", filename, size);
    enqueue("✅ Download Selesai", body, "download", 5000);
}

pub fn notify_download_error(filename: &str, error: &str) {
    let body = format!("{}\n{}", filename, error);
    enqueue("❌ Download Gagal", body, "dialog-error", 5000);
}

pub fn notify_clipboard_url(url: &str) {
    let display = crate::ui::truncate(url, 50);
    enqueue(
        "🔗 URL Terdeteksi di Clipboard",
        display,
        "edit-paste",
        3000,
    );
}

/// URL yang dikirim ekstensi browser.
///
/// Terpisah dari `notify_clipboard_url`: versi lama memakai fungsi clipboard
/// dengan prefix "🌐 " sehingga notifikasi browser mengaku "Terdeteksi di
/// Clipboard" padahal user tidak menyalin apa pun.
pub fn notify_browser_url(url: &str) {
    let display = crate::ui::truncate(url, 50);
    enqueue(
        "🌐 Diterima dari Browser",
        display,
        "network-transmit",
        3000,
    );
}
