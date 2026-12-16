use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::diag;
use crate::theme::ThemeConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_download_dir")]
    pub download_dir: String,

    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,

    #[serde(default = "default_num_chunks")]
    pub num_chunks: usize,

    #[serde(default)]
    pub bandwidth_limit_mbps: f64,

    #[serde(default = "default_true")]
    pub notifications: bool,

    #[serde(default = "default_true")]
    pub clipboard_monitor: bool,

    /// Kalau false, URL dari clipboard hanya dinotifikasi (tidak otomatis
    /// masuk antrian unduh). Default false: copy link apa pun tidak boleh
    /// diam-diam memicu download.
    #[serde(default)]
    pub clipboard_auto_add: bool,

    #[serde(default = "default_true")]
    pub socket_server: bool,

    #[serde(default = "default_user_agent")]
    pub user_agent: String,

    /// Bila true, `User-Agent` yang dikirim ekstensi browser diteruskan ke
    /// server saat mengunduh tautan dari browser (membantu CDN yang memblokir
    /// UA non-browser). Default false demi privasi dan kompatibilitas lama.
    #[serde(default)]
    pub forward_browser_user_agent: bool,

    #[serde(default)]
    pub theme: ThemeConfig,

    #[serde(default)]
    pub hyprland: HyprlandConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HyprlandConfig {
    #[serde(default)]
    pub enabled: bool,

    #[serde(default = "default_workspace")]
    pub workspace: String,

    #[serde(default = "default_true")]
    pub float_window: bool,

    #[serde(default = "default_window_size")]
    pub window_size: String,
}

fn default_workspace() -> String {
    "special:dlm".into()
}
fn default_window_size() -> String {
    "900 550".into()
}

impl Default for HyprlandConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            workspace: default_workspace(),
            float_window: true,
            window_size: default_window_size(),
        }
    }
}

fn default_download_dir() -> String {
    dirs::download_dir()
        .map(|p| p.join("dlm").to_string_lossy().to_string())
        .unwrap_or_else(|| "~/Downloads/dlm".to_string())
}
fn default_max_concurrent() -> usize {
    2
}
fn default_num_chunks() -> usize {
    8
}
fn default_true() -> bool {
    true
}
fn default_user_agent() -> String {
    format!("dlm/{}", crate::VERSION)
}

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            max_concurrent: default_max_concurrent(),
            num_chunks: default_num_chunks(),
            bandwidth_limit_mbps: 0.0,
            notifications: true,
            clipboard_monitor: true,
            clipboard_auto_add: false,
            socket_server: true,
            user_agent: default_user_agent(),
            forward_browser_user_agent: false,
            theme: ThemeConfig::default(),
            hyprland: HyprlandConfig::default(),
        }
    }
}

impl Config {
    /// Batas atas jumlah chunk. Di atas ini tiap chunk jadi sangat kecil dan
    /// server bisa menolak banyak koneksi Range sekaligus.
    pub const MAX_CHUNKS: usize = 32;

    pub fn load() -> Result<Self> {
        let config_path = Self::config_path()?;
        Self::load_from(&config_path)
    }

    /// Muat konfigurasi dari path tertentu.
    ///
    /// Dipisah dari [`Self::load`] supaya pemulihan dari TOML rusak bisa diuji
    /// di direktori sementara tanpa menyentuh `~/.config/dlm/config.toml` user.
    pub(crate) fn load_from(config_path: &Path) -> Result<Self> {
        if config_path.exists() {
            let content = std::fs::read_to_string(config_path)?;
            let mut config: Config = match toml::from_str(&content) {
                Ok(parsed) => parsed,
                Err(error) => return Ok(Self::recover_from_broken(config_path, &content, &error)),
            };
            // Kunci yang salah ketik (mis. `max_concurent`) diabaikan serde
            // secara diam-diam. Laporkan ke log `[l]` supaya user tahu
            // pengaturannya tidak berlaku, bukan bertanya-tanya kenapa nilainya
            // tidak berubah.
            let unknown = unknown_keys(&content);
            if !unknown.is_empty() {
                diag::log(format!(
                    "⚠️ Kunci tidak dikenal di config.toml (diabaikan): {}",
                    unknown.join(", ")
                ));
            }
            let before = toml::to_string(&config).unwrap_or_default();
            config.sanitize();
            let after = toml::to_string(&config).unwrap_or_default();
            // Persist koreksi agar file tidak terus salah tiap restart (S-01)
            if before != after {
                let _ = config.save_to(config_path);
            }
            Ok(config)
        } else {
            let config = Config::default();
            config.save_to(config_path)?;
            Ok(config)
        }
    }

    /// Tangani `config.toml` yang sintaksnya rusak tanpa menggagalkan start.
    ///
    /// Sebelumnya DLM langsung keluar dengan error TOML — dan dari launcher
    /// desktop / scratchpad terminal langsung menutup sebelum pesan sempat
    /// terbaca. Sekarang berkas rusaknya disalin ke `config.toml.invalid`
    /// supaya tidak ada setelan user yang hilang, lalu default dipakai dan
    /// ditulis ulang sehingga start berikutnya normal.
    fn recover_from_broken(
        config_path: &Path,
        broken_content: &str,
        error: &toml::de::Error,
    ) -> Self {
        let mut backup = config_path.as_os_str().to_os_string();
        backup.push(".invalid");
        let backup = PathBuf::from(backup);
        let backed_up = std::fs::write(&backup, broken_content).is_ok();
        let reason = error.to_string();
        let first_line = reason.lines().next().unwrap_or("syntax error");
        let message = if backed_up {
            format!(
                "⚠️ config.toml rusak ({first_line}); disalin ke {} dan direset ke default",
                backup.display()
            )
        } else {
            format!("⚠️ config.toml rusak ({first_line}); memakai default")
        };
        // Dicetak ke stderr (aman: TUI belum masuk raw mode) DAN dicatat ke
        // log `[l]` supaya tetap terbaca saat diluncurkan lewat desktop/Hyprland.
        eprintln!("{message}");
        diag::log(message);
        let config = Config::default();
        let _ = config.save_to(config_path);
        config
    }

    /// Kunci nilai config ke rentang yang aman.
    ///
    /// Tanpa ini, `max_concurrent = 0` membuat `fill_queue()` tidak pernah
    /// memulai unduhan (semua task nyangkut di Queued selamanya) dan
    /// `num_chunks = 0` membuat pembagian chunk gagal.
    pub fn sanitize(&mut self) {
        if self.max_concurrent == 0 {
            self.max_concurrent = default_max_concurrent();
        }
        self.num_chunks = self.num_chunks.clamp(1, Self::MAX_CHUNKS);
        if self.bandwidth_limit_mbps < 0.0 || !self.bandwidth_limit_mbps.is_finite() {
            self.bandwidth_limit_mbps = 0.0;
        }
        if self.download_dir.trim().is_empty() {
            self.download_dir = default_download_dir();
        }
        if self.user_agent.trim().is_empty() {
            self.user_agent = default_user_agent();
        }
        // Rule Hyprland dengan nilai kosong menghasilkan perintah hyprctl yang
        // cacat ("windowrulev2 size ,class:^(dlm)$") dan window-nya malah
        // tidak pernah muncul. Kembalikan ke default.
        if self.hyprland.workspace.trim().is_empty() {
            self.hyprland.workspace = default_workspace();
        }
        if self.hyprland.window_size.trim().is_empty() {
            self.hyprland.window_size = default_window_size();
        }
    }

    fn save_to(&self, config_path: &Path) -> Result<()> {
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)?;
            #[cfg(unix)]
            if parent.file_name() == Some(std::ffi::OsStr::new("dlm")) {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
        let content = format!(
            "# DLM v{} Configuration\n\n{}",
            crate::VERSION,
            toml::to_string_pretty(self)?
        );
        let tmp_path = {
            let mut s = config_path.as_os_str().to_os_string();
            s.push(format!(".tmp.{}", std::process::id()));
            PathBuf::from(s)
        };
        let write_result = (|| -> Result<()> {
            use std::io::Write;
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp_path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp_path, config_path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&tmp_path);
        }
        write_result
    }

    pub fn config_path() -> Result<PathBuf> {
        Ok(dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dlm")
            .join("config.toml"))
    }

    pub fn resolved_download_dir(&self) -> PathBuf {
        let dir = self.download_dir.trim();
        if dir == "~" {
            return dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        }
        match dir.strip_prefix("~/") {
            Some(rest) => dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(rest),
            None => PathBuf::from(dir),
        }
    }

    /// Mbps → Bps: 1 Mbps = 1_000_000 bit/s = 125_000 byte/s
    /// Versi lama pakai 1_048_576 (MiB) → 8× lebih cepat dari yang user maksud.
    pub fn bandwidth_limit_bps(&self) -> u64 {
        if self.bandwidth_limit_mbps <= 0.0 {
            0
        } else {
            (self.bandwidth_limit_mbps * 1_000_000.0 / 8.0) as u64
        }
    }
}

/// Kunci di TOML user yang tidak ada di skema `Config` (termasuk di dalam
/// tabel bersarang seperti `[theme]` dan `[hyprland]`).
fn unknown_keys(content: &str) -> Vec<String> {
    // Perbandingan lewat teks TOML, bukan `Value::try_from`: `to_string` +
    // `from_str` sudah dipakai di seluruh berkas ini, jadi tidak ada API baru
    // yang perlu diasumsikan ada.
    let Ok(defaults_text) = toml::to_string(&Config::default()) else {
        return Vec::new();
    };
    let (Ok(actual), Ok(known)) = (
        toml::from_str::<toml::Value>(content),
        toml::from_str::<toml::Value>(&defaults_text),
    ) else {
        return Vec::new();
    };
    let mut unknown = Vec::new();
    collect_unknown_keys("", &actual, &known, &mut unknown);
    unknown.sort();
    unknown
}

fn collect_unknown_keys(
    prefix: &str,
    actual: &toml::Value,
    known: &toml::Value,
    out: &mut Vec<String>,
) {
    let (Some(actual_table), Some(known_table)) = (actual.as_table(), known.as_table()) else {
        return;
    };
    for (key, value) in actual_table {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        match known_table.get(key) {
            None => out.push(path),
            Some(known_value) => collect_unknown_keys(&path, value, known_value, out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{unknown_keys, Config};

    fn cfg() -> Config {
        Config::default()
    }

    #[test]
    fn broken_config_is_backed_up_and_replaced_with_defaults() {
        let dir =
            std::env::temp_dir().join(format!("dlm-test-broken-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let broken = "max_concurrent = [unclosed\n";
        std::fs::write(&path, broken).unwrap();

        let loaded = Config::load_from(&path).unwrap();
        assert_eq!(loaded.max_concurrent, 2);

        // Isi asli yang rusak harus diselamatkan ke .invalid, sementara file
        // utama sudah diganti default yang valid.
        let backup = dir.join("config.toml.invalid");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), broken);
        let rewritten = std::fs::read_to_string(&path).unwrap();
        let reparsed: Config = toml::from_str(&rewritten).unwrap();
        assert_eq!(reparsed.max_concurrent, 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_keys_are_reported_including_nested_sections() {
        assert!(unknown_keys("max_concurrent = 2\n").is_empty());
        // Salah ketik di akar dan di dalam [theme] sama-sama terdeteksi.
        let found = unknown_keys("max_concurent = 2\n\n[theme]\nhedaer = \"Red\"\n");
        assert_eq!(found, vec!["max_concurent", "theme.hedaer"]);
        // Nilai yang sah tidak dilaporkan sebagai asing.
        assert!(unknown_keys("download_dir = \"/tmp\"\n[hyprland]\nenabled = true\n").is_empty());
    }

    #[test]
    fn zero_max_concurrent_is_replaced_with_a_usable_default() {
        let mut c = cfg();
        c.max_concurrent = 0;
        c.sanitize();
        assert_eq!(c.max_concurrent, 2);
    }

    #[test]
    fn zero_chunks_and_oversized_chunks_are_clamped() {
        let mut c = cfg();
        c.num_chunks = 0;
        c.sanitize();
        assert_eq!(c.num_chunks, 1);

        c.num_chunks = 10_000;
        c.sanitize();
        assert_eq!(c.num_chunks, Config::MAX_CHUNKS);
    }

    #[test]
    fn negative_or_nan_bandwidth_limit_becomes_unlimited() {
        let mut c = cfg();
        c.bandwidth_limit_mbps = -5.0;
        c.sanitize();
        assert_eq!(c.bandwidth_limit_bps(), 0);

        c.bandwidth_limit_mbps = f64::NAN;
        c.sanitize();
        assert!(c.bandwidth_limit_mbps.is_sign_positive());
        assert_eq!(c.bandwidth_limit_mbps, 0.0);

        c.bandwidth_limit_mbps = f64::INFINITY;
        c.sanitize();
        assert_eq!(c.bandwidth_limit_mbps, 0.0);
    }

    #[test]
    fn tilde_alone_resolves_to_home() {
        let mut c = cfg();
        c.download_dir = "~".into();
        assert_eq!(c.resolved_download_dir(), dirs::home_dir().unwrap());
        c.download_dir = "~/Downloads/x".into();
        assert_eq!(
            c.resolved_download_dir(),
            dirs::home_dir().unwrap().join("Downloads/x")
        );
    }

    #[test]
    fn empty_download_dir_and_user_agent_are_restored() {
        let mut c = cfg();
        c.download_dir = "   ".into();
        c.user_agent = "".into();
        c.sanitize();
        assert!(!c.download_dir.trim().is_empty());
        // Versi tidak ditulis di sini: assertion ini ikut benar sendiri
        // setiap kali versi di Cargo.toml dinaikkan.
        assert_eq!(c.user_agent, format!("dlm/{}", crate::VERSION));
    }

    #[test]
    fn forward_browser_user_agent_defaults_off_and_round_trips() {
        assert!(!cfg().forward_browser_user_agent);
        let parsed: Config = toml::from_str("forward_browser_user_agent = true\n").unwrap();
        assert!(parsed.forward_browser_user_agent);
    }

    #[test]
    fn clipboard_auto_add_defaults_to_off() {
        assert!(!cfg().clipboard_auto_add);
        assert!(cfg().clipboard_monitor);
    }

    #[test]
    fn missing_keys_in_toml_fall_back_to_defaults() {
        // Config lama (tanpa clipboard_auto_add) harus tetap bisa dibaca.
        let parsed: Config = toml::from_str("max_concurrent = 3\n").unwrap();
        assert_eq!(parsed.max_concurrent, 3);
        assert!(!parsed.clipboard_auto_add);
        assert_eq!(parsed.num_chunks, 8);
    }

    #[test]
    fn mbps_to_bps_conversion_is_correct() {
        let mut c = cfg();
        c.bandwidth_limit_mbps = 8.0;
        assert_eq!(c.bandwidth_limit_bps(), 1_000_000); // 8 Mbps = 1 MB/s
        c.bandwidth_limit_mbps = 1.0;
        assert_eq!(c.bandwidth_limit_bps(), 125_000);
        c.bandwidth_limit_mbps = 0.0;
        assert_eq!(c.bandwidth_limit_bps(), 0);
    }

    #[test]
    fn empty_hyprland_rules_fall_back_to_defaults() {
        // Nilai kosong membuat perintah hyprctl cacat; harus dikoreksi.
        let mut c = cfg();
        c.hyprland.enabled = true;
        c.hyprland.workspace = "   ".into();
        c.hyprland.window_size = "".into();
        c.sanitize();
        assert_eq!(c.hyprland.workspace, "special:dlm");
        assert_eq!(c.hyprland.window_size, "900 550");
    }

    #[test]
    fn hyprland_defaults_are_off_but_complete() {
        let c = cfg();
        // Mati secara default: DLM tidak boleh mengubah aturan window user
        // tanpa diminta.
        assert!(!c.hyprland.enabled);
        assert!(c.hyprland.float_window);
        assert!(!c.hyprland.workspace.trim().is_empty());
        assert!(!c.hyprland.window_size.trim().is_empty());
    }

    #[test]
    fn hyprland_settings_survive_a_config_round_trip() {
        // `workspace` dan `float_window` dulunya tidak pernah dibaca ulang
        // setelah di-set user; pastikan keduanya ikut tersimpan.
        let mut c = cfg();
        c.hyprland.enabled = true;
        c.hyprland.workspace = "special:unduh".into();
        c.hyprland.float_window = false;
        c.hyprland.window_size = "1200 700".into();

        let serialized = toml::to_string(&c).unwrap();
        let parsed: Config = toml::from_str(&serialized).unwrap();

        assert!(parsed.hyprland.enabled);
        assert_eq!(parsed.hyprland.workspace, "special:unduh");
        assert!(!parsed.hyprland.float_window);
        assert_eq!(parsed.hyprland.window_size, "1200 700");
    }
}
