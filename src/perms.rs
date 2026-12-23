//! Izin berkas milik DLM: hanya bisa dibaca user pemiliknya.
//!
//! `~/.config/dlm` berisi riwayat unduhan, dan URL unduhan sering membawa token
//! di query-nya. Umask bawaan kebanyakan distro membuat berkas baru `0644`,
//! jadi tanpa ini user lain di mesin yang sama bisa membacanya selama direktori
//! home-nya terbuka.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Cabut semua akses grup dan user lain dari `path` (berkas atau direktori).
///
/// Bit pemilik tidak disentuh: `0644` menjadi `0600`, `0755` menjadi `0700`,
/// dan `0400` yang sengaja dibuat read-only tetap `0400`.
pub fn restrict_to_owner(path: &Path) -> std::io::Result<()> {
    let mode = std::fs::metadata(path)?.permissions().mode() & 0o7777;
    if mode & 0o077 == 0 {
        return Ok(());
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o700))
}

/// Seperti [`restrict_to_owner`], tetapi kegagalannya hanya dicatat.
///
/// Config yang di-symlink ke direktori read-only (Nix, dotfiles milik root)
/// tidak bisa diubah izinnya, dan itu bukan alasan untuk menolak start.
pub fn restrict_or_log(path: &Path) {
    if let Err(error) = restrict_to_owner(path) {
        crate::diag::log(format!(
            "⚠ Izin {} tidak bisa dibatasi ke pemilik: {error}",
            path.display()
        ));
    }
}

#[cfg(test)]
pub(crate) fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(test)]
mod tests {
    use super::{mode_of, restrict_to_owner};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_group_and_other_access_is_removed() {
        let dir = std::env::temp_dir().join(format!("dlm-izin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f");
        std::fs::write(&file, b"x").unwrap();
        for (before, after) in [
            (0o644, 0o600),
            (0o755, 0o700),
            (0o600, 0o600),
            (0o444, 0o400),
        ] {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(before)).unwrap();
            restrict_to_owner(&file).unwrap();
            assert_eq!(mode_of(&file), after, "dari {before:o}");
        }
        assert!(restrict_to_owner(&dir.join("tidak-ada")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
