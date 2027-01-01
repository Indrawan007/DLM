//! Kunci satu-instance: hanya satu DLM yang boleh memegang `dlm.db`.
//!
//! Socket browser sudah menolak pemilik kedua, tetapi itu hanya menjaga
//! socket-nya. Instance kedua tetap memuat database yang sama, melihat unduhan
//! milik instance pertama berstatus `downloading`, menganggapnya sisa crash,
//! lalu ikut mengunduhnya. Pada jalur satu koneksi keduanya menambah byte ke
//! `.part.0` yang sama, dan berkas hasilnya rusak.
//!
//! Kuncinya `flock` pada berkas di sebelah database, bukan berkas berisi PID:
//! kernel melepasnya begitu proses berakhir dengan cara apa pun, jadi crash
//! atau `kill -9` tidak pernah meninggalkan kunci basi yang harus dihapus user.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::diag;

/// Lama menunggu instance lain yang sedang keluar.
///
/// `App::run` memberi worker sampai 2 detik untuk menuntaskan flush sesudah
/// terminal dikembalikan. Tanpa jeda ini, menutup DLM lalu langsung membukanya
/// lagi akan ditolak padahal instance lama sudah hampir selesai.
const RELEASE_GRACE: Duration = Duration::from_secs(3);

/// Jeda antar-percobaan selama [`RELEASE_GRACE`].
const RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Kunci yang berlaku selama nilai ini hidup.
#[derive(Debug)]
pub struct InstanceLock {
    /// `None` kalau filesystem-nya tidak mendukung `flock`.
    _file: Option<File>,
}

impl InstanceLock {
    /// Ambil kunci di `path`, dengan sedikit kesabaran untuk instance yang
    /// sedang keluar. `None` berarti DLM lain memang masih berjalan.
    pub async fn acquire(path: &Path) -> Option<Self> {
        let deadline = Instant::now() + RELEASE_GRACE;
        loop {
            if let Some(lock) = Self::try_acquire(path) {
                return Some(lock);
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(RETRY_INTERVAL).await;
        }
    }

    /// Kunci gagal dipasang (mis. filesystem tanpa `flock`): proses berjalan
    /// tanpa perlindungan satu-instance. Dipakai `main` untuk memperingatkan
    /// user di stderr — kegagalan ini tidak boleh hanya bersembunyi di log.
    pub fn is_degraded(&self) -> bool {
        self._file.is_none()
    }

    /// Satu percobaan tanpa menunggu.
    ///
    /// Hanya "sedang dipegang proses lain" yang ditolak. Kegagalan lain
    /// (direktori read-only, NFS tanpa `flock`) dicatat lalu dilewati: menolak
    /// start di sana membuat DLM tidak bisa dipakai sama sekali, padahal
    /// sebelum kunci ini ada ia berjalan.
    fn try_acquire(path: &Path) -> Option<Self> {
        match lock_file(path) {
            Ok(file) => Some(Self { _file: Some(file) }),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => None,
            Err(error) => {
                diag::log(format!(
                    "⚠ Kunci instance tidak bisa dibuat di {}: {error}",
                    path.display()
                ));
                Some(Self { _file: None })
            }
        }
    }
}

fn lock_file(path: &Path) -> std::io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    // SAFETY: descriptor berasal dari `file` yang masih hidup selama panggilan
    // ini, dan `flock` tidak menyentuh memori proses.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(file)
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::InstanceLock;

    fn lock_path(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dlm-kunci-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("dlm").join("dlm.lock")
    }

    #[test]
    fn a_second_instance_is_refused_until_the_first_exits() {
        let path = lock_path("dua");
        let first = InstanceLock::try_acquire(&path).expect("instance pertama harus jalan");
        assert!(!first.is_degraded(), "kunci yang terpasang bukan degradasi");
        assert!(
            InstanceLock::try_acquire(&path).is_none(),
            "instance kedua tidak boleh memegang database yang sama"
        );
        drop(first);
        assert!(
            InstanceLock::try_acquire(&path).is_some(),
            "kunci harus lepas begitu instance pertama selesai"
        );
    }

    #[tokio::test]
    async fn acquire_waits_for_an_instance_that_is_closing() {
        let path = lock_path("tunggu");
        let first = InstanceLock::try_acquire(&path).expect("instance pertama harus jalan");
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(first);
        });
        assert!(
            InstanceLock::acquire(&path).await.is_some(),
            "keluar lalu langsung membuka lagi tidak boleh ditolak"
        );
    }

    #[test]
    fn a_path_that_cannot_be_locked_does_not_block_startup() {
        // Induknya berkas, bukan direktori: `create_dir_all` pasti gagal.
        let path = lock_path("rusak");
        let parent = path.parent().unwrap();
        std::fs::create_dir_all(parent.parent().unwrap()).unwrap();
        std::fs::write(parent, b"bukan direktori").unwrap();
        let lock = InstanceLock::try_acquire(&path).expect("start tetap diizinkan");
        assert!(
            lock.is_degraded(),
            "tanpa flock, kunci harus terlihat degradasi"
        );
    }
}
