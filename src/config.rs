use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_download_dir")]
    pub download_dir: String,

    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,

    #[serde(default = "default_num_chunks")]
    pub num_chunks: usize,

    #[serde(default)]
    pub bandwidth_limit_mbps: f64, // 0 = unlimited

    #[serde(default = "default_true")]
    pub notifications: bool,

    #[serde(default = "default_true")]
    pub clipboard_monitor: bool,

    #[serde(default = "default_user_agent")]
    pub user_agent: String,
}

fn default_download_dir() -> String {
    dirs::download_dir()
        .map(|p| p.join("dlm").to_string_lossy().to_string())
        .unwrap_or_else(|| "~/Downloads/dlm".to_string())
}

fn default_max_concurrent() -> usize { 2 }
fn default_num_chunks() -> usize { 4 }
fn default_true() -> bool { true }
fn default_user_agent() -> String { "dlm/0.5".to_string() }

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            max_concurrent: default_max_concurrent(),
            num_chunks: default_num_chunks(),
            bandwidth_limit_mbps: 0.0,
            notifications: true,
            clipboard_monitor: true,
            user_agent: default_user_agent(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let config_path = Self::config_path()?;

        if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)?;
            let config: Config = toml::from_str(&content)?;
            Ok(config)
        } else {
            let config = Config::default();
            config.save()?;
            Ok(config)
        }
    }

    pub fn save(&self) -> Result<()> {
        let config_path = Self::config_path()?;
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let content = format!(
            "# DLM Configuration\n\
             # Edit this file and restart dlm to apply changes.\n\n\
             {}",
            toml::to_string_pretty(self)?
        );
        std::fs::write(&config_path, content)?;
        Ok(())
    }

    pub fn config_path() -> Result<PathBuf> {
        let dir = dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dlm");
        Ok(dir.join("config.toml"))
    }

    /// Resolve download_dir (expand ~)
    pub fn resolved_download_dir(&self) -> PathBuf {
        let dir = &self.download_dir;
        if dir.starts_with("~/") {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
            home.join(&dir[2..])
        } else {
            PathBuf::from(dir)
        }
    }

    /// Bandwidth limit in bytes per second (0 = unlimited)
    pub fn bandwidth_limit_bps(&self) -> u64 {
        if self.bandwidth_limit_mbps <= 0.0 {
            0
        } else {
            (self.bandwidth_limit_mbps * 1_048_576.0) as u64
        }
    }
}
