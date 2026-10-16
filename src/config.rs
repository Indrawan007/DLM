use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub download_dir: PathBuf,
    pub max_concurrent: usize,
    pub chunks_per_file: usize,
    pub retry_count: u32,
    pub timeout_secs: u64,
    pub user_agent: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            download_dir: dirs::download_dir()
                .unwrap_or_else(|| PathBuf::from("~/Downloads")),
            max_concurrent: 3,
            chunks_per_file: 8,
            retry_count: 3,
            timeout_secs: 30,
            user_agent: "dlm/0.1".to_string(),
        }
    }
}

impl Config {
    pub fn load() -> anyhow::Result<Self> {
        let config_path = dirs::config_dir()
            .unwrap_or_default()
            .join("dlm/config.toml");

        if config_path.exists() {
            let content = std::fs::read_to_string(&config_path)?;
            Ok(toml::from_str(&content)?)
        } else {
            let config = Self::default();
            if let Some(parent) = config_path.parent() {
                std::fs::create_dir_all(parent)?;
                std::fs::write(&config_path, toml::to_string_pretty(&config)?)?;
            }
            Ok(config)
        }
    }
}
