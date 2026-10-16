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
    /// Automatic retries after a failed download (0 disables retries).
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,
    /// Base delay before the first automatic retry; doubles on each attempt.
    #[serde(default = "default_retry_delay_secs")]
    pub retry_delay_secs: u64,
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
        .map(|path| path.join("dlm").to_string_lossy().to_string())
        .unwrap_or_else(|| "~/Downloads/dlm".to_string())
}

fn default_max_concurrent() -> usize {
    2
}

fn default_num_chunks() -> usize {
    4
}

fn default_true() -> bool {
    true
}

fn default_max_retries() -> u32 {
    3
}

fn default_retry_delay_secs() -> u64 {
    5
}

fn default_user_agent() -> String {
    "dlm/0.6".to_string()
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
            socket_server: true,
            max_retries: default_max_retries(),
            retry_delay_secs: default_retry_delay_secs(),
            user_agent: default_user_agent(),
            theme: ThemeConfig::default(),
            hyprland: HyprlandConfig::default(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let config_path = Self::config_path()?;
        let config = if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)?;
            toml::from_str::<Config>(&content)?
        } else {
            let config = Config::default();
            config.save()?;
            config
        };
        Ok(config.normalized())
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
        if self.download_dir == "~" {
            return dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
        }
        if let Some(relative) = self.download_dir.strip_prefix("~/") {
            return dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(relative);
        }
        PathBuf::from(&self.download_dir)
    }

    /// The historical config field is named `mbps`, but this value is
    /// interpreted as mebibytes per second to match DLM's existing behavior.
    pub fn bandwidth_limit_bps(&self) -> u64 {
        if !self.bandwidth_limit_mbps.is_finite() || self.bandwidth_limit_mbps <= 0.0 {
            return 0;
        }
        (self.bandwidth_limit_mbps * 1_048_576.0)
            .min(u64::MAX as f64)
            .max(1.0) as u64
    }

    fn normalized(mut self) -> Self {
        self.max_concurrent = self.max_concurrent.clamp(1, 64);
        self.num_chunks = self.num_chunks.clamp(1, 64);
        self.max_retries = self.max_retries.min(20);
        self.retry_delay_secs = self.retry_delay_secs.clamp(1, 3600);

        if !self.bandwidth_limit_mbps.is_finite() || self.bandwidth_limit_mbps < 0.0 {
            self.bandwidth_limit_mbps = 0.0;
        }
        if self.download_dir.trim().is_empty() {
            self.download_dir = default_download_dir();
        }
        self.user_agent = self
            .user_agent
            .chars()
            .filter(|character| character.is_ascii() && !character.is_ascii_control())
            .take(256)
            .collect();
        if self.user_agent.trim().is_empty() {
            self.user_agent = default_user_agent();
        }

        let size_parts: Vec<u16> = self
            .hyprland
            .window_size
            .split_whitespace()
            .filter_map(|part| part.parse::<u16>().ok())
            .collect();
        if size_parts.len() != 2 || size_parts.iter().any(|part| *part == 0) {
            self.hyprland.window_size = default_window_size();
        } else {
            self.hyprland.window_size = format!("{} {}", size_parts[0], size_parts[1]);
        }

        let workspace: String = self
            .hyprland
            .workspace
            .chars()
            .filter(|character| {
                let character = *character;
                character.is_ascii_alphanumeric()
                    || matches!(character, ':' | '_' | '-' | '.')
            })
            .collect();
        self.hyprland.workspace = if workspace.is_empty() {
            default_workspace()
        } else {
            workspace
        };
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_invalid_limits_and_hyprland_values() {
        let mut config = Config::default();
        config.max_concurrent = 0;
        config.num_chunks = usize::MAX;
        config.bandwidth_limit_mbps = f64::NAN;
        config.user_agent = "browser\r\nX-Injected: true".into();
        config.hyprland.window_size = "900; touch /tmp/x".into();
        config.hyprland.workspace = "special:dlm;exec evil".into();
        let config = config.normalized();

        assert_eq!(config.max_concurrent, 1);
        assert_eq!(config.num_chunks, 64);
        assert_eq!(config.bandwidth_limit_bps(), 0);

        let mut tiny_limit = Config::default();
        tiny_limit.bandwidth_limit_mbps = f64::MIN_POSITIVE;
        assert_eq!(tiny_limit.bandwidth_limit_bps(), 1);
        assert_eq!(config.user_agent, "browserX-Injected: true");
        assert_eq!(config.hyprland.window_size, default_window_size());
        assert_eq!(config.hyprland.workspace, "special:dlmexecevil");
    }
}
