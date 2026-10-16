use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Status {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed(String),
    Merging,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: Uuid,
    pub url: String,
    pub filename: String,
    pub total_size: u64,
    pub downloaded: u64,
    pub status: Status,
    pub speed_bps: f64,         // bytes per second
    pub chunks: Vec<ChunkInfo>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkInfo {
    pub index: usize,
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    pub status: Status,
}

impl DownloadTask {
    pub fn progress(&self) -> f64 {
        if self.total_size == 0 {
            return 0.0;
        }
        (self.downloaded as f64 / self.total_size as f64).min(1.0)
    }

    pub fn eta_secs(&self) -> Option<u64> {
        if self.speed_bps <= 0.0 {
            return None;
        }
        let remaining = self.total_size.saturating_sub(self.downloaded);
        Some((remaining as f64 / self.speed_bps) as u64)
    }
}
