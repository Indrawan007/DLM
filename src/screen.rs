//! Masuk dan keluar dari tampilan layar penuh.
//!
//! Terminal yang ditinggal dalam raw mode tidak menampilkan ketikan dan tidak
//! mengenali baris baru sampai user menjalankan `reset`. Pemulihannya karena
//! itu terikat pada `Drop`, sehingga terjadi di setiap jalan keluar: tombol
//! `[q]`, error menggambar atau membaca keyboard, maupun panic.

use crossterm::{
    cursor::Show,
    event::{DisableBracketedPaste, EnableBracketedPaste},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

/// Layar penuh sedang aktif di proses ini.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Layar penuh yang sedang aktif; dipulihkan saat dijatuhkan.
pub struct Screen<W: Write> {
    out: W,
    active: &'static AtomicBool,
}

impl Screen<io::Stdout> {
    pub fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        // Dibuat sebelum urutan escape dikirim: kalau pengirimannya gagal,
        // raw mode yang sudah menyala tetap dimatikan lagi.
        ACTIVE.store(true, Ordering::SeqCst);
        let mut screen = Self {
            out: io::stdout(),
            active: &ACTIVE,
        };
        // Bracketed paste membuat terminal mengirim seluruh isi clipboard
        // sebagai SATU event `Paste`. Tanpa ini paste URL panjang datang
        // sebagai rentetan key event (lambat, dan bisa terpotong), sementara
        // newline yang ikut ter-copy langsung men-submit dialog.
        execute!(screen.out, EnterAlternateScreen, EnableBracketedPaste)?;
        Ok(screen)
    }
}

impl<W: Write> Drop for Screen<W> {
    fn drop(&mut self) {
        restore(&mut self.out, self.active);
    }
}

/// Kembalikan terminal, tepat sekali.
///
/// Meninggalkan alternate screen dua kali mengembalikan kursor ke posisi lama,
/// dan prompt shell lalu menimpa pesan panic yang baru dicetak.
fn restore(out: &mut impl Write, active: &AtomicBool) {
    if !active.swap(false, Ordering::SeqCst) {
        return;
    }
    let _ = disable_raw_mode();
    let _ = execute!(out, DisableBracketedPaste, LeaveAlternateScreen, Show);
}

/// Buat pesan panic terbaca. Panggil dari thread yang menggambar TUI.
///
/// Hook bawaan mencetak SEBELUM `Drop` berjalan, jadi pesannya jatuh ke
/// alternate screen dan lenyap bersamanya. Panic di task latar tidak
/// menghentikan aplikasi; pesannya masuk log `[l]`, bukan ke tengah layar.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    let ui_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |info| {
        if ACTIVE.load(Ordering::SeqCst) && std::thread::current().id() != ui_thread {
            crate::diag::log(format!("💥 {info}"));
            return;
        }
        restore(&mut io::stdout(), &ACTIVE);
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::{restore, Screen};
    use std::io::Write;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Terminal(Arc<Mutex<Vec<u8>>>);

    impl Terminal {
        fn output(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl Write for Terminal {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn terminal_dipulihkan_walau_keluar_karena_error_atau_panic() {
        static ACTIVE: AtomicBool = AtomicBool::new(true);
        let terminal = Terminal::default();
        let screen = Screen {
            out: terminal.clone(),
            active: &ACTIVE,
        };
        let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _screen = screen;
            panic!("sengaja: menguji pemulihan terminal");
        }));
        assert!(crashed.is_err());

        let restored = "\u{1b}[?2004l\u{1b}[?1049l\u{1b}[?25h";
        assert_eq!(terminal.output(), restored);
        // Pemulihan kedua tidak mengirim apa pun lagi.
        restore(&mut terminal.clone(), &ACTIVE);
        assert_eq!(terminal.output(), restored);
    }
}
