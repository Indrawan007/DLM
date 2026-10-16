use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

    #[serde(default = "default_true")]
    pub socket_server: bool,

    #[serde(default = "default_user_agent")]
    pub user_agent: String,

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

fn default_workspace() -> String { "special:dlm".into() }
fn default_window_size() -> String { "900 550".into() }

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
fn default_max_concurrent() -> usize { 2 }
fn default_num_chunks() -> usize { 4 }
fn default_true() -> bool { true }
fn default_user_agent() -> String { "dlm/0.6".to_string() }

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: default_download_dir(),
            max_concurrent: default_max_concurrent(),
            num_chunks: default_num_chunks(),
            bandwidth_limit_mbps: 0.0,
            notifications: true,
            clipboard_monitor: true,
            socket_server: true,
            user_agent: default_user_agent(),
            theme: ThemeConfig::default(),
            hyprland: HyprlandConfig::default(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let config_path = Self::config_path()?;
        if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)?;
            Ok(toml::from_str(&content)?)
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
            "# DLM v0.6 Configuration\n\n{}",
            toml::to_string_pretty(self)?
        );
        std::fs::write(&config_path, content)?;
        Ok(())
    }

    pub fn config_path() -> Result<PathBuf> {
        Ok(dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dlm")
            .join("config.toml"))
    }

    pub fn resolved_download_dir(&self) -> PathBuf {
        let dir = &self.download_dir;
        if dir.starts_with("~/") {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(&dir[2..])
        } else {
            PathBuf::from(dir)
        }
    }

    pub fn bandwidth_limit_bps(&self) -> u64 {
        if self.bandwidth_limit_mbps <= 0.0 { 0 }
        else { (self.bandwidth_limit_mbps * 1_048_576.0) as u64 }
    }
}
