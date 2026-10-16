use anyhow::Result;
use crate::db::Database;

#[derive(Debug, Clone)]
pub struct Stats {
    pub total_downloads: u64,
    pub completed: u64,
    pub failed: u64,
    pub paused: u64,
    pub total_bytes: u64,
    #[allow(dead_code)]
    pub avg_speed_mbps: f64,
    pub largest_file: String,
    pub largest_size: u64,
    pub today_downloads: u64,
    pub today_bytes: u64,
    /// Set when statistics could not be loaded from the database.
    pub error: Option<String>,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            total_downloads: 0,
            completed: 0,
            failed: 0,
            paused: 0,
            total_bytes: 0,
            avg_speed_mbps: 0.0,
            largest_file: "-".to_string(),
            largest_size: 0,
            today_downloads: 0,
            today_bytes: 0,
            error: None,
        }
    }
}

impl Database {
    pub fn get_stats(&self) -> Result<Stats> {
        let conn = &self.conn;

        let total: u64 = conn
            .query_row("SELECT COUNT(*) FROM downloads", [], |r| r.get(0))?;

        let completed: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM downloads WHERE status = 'completed'",
                [],
                |r| r.get(0),
            )?;

        let failed: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM downloads WHERE status = 'error'",
                [],
                |r| r.get(0),
            )?;

        let paused: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM downloads WHERE status IN ('paused', 'queued')",
                [],
                |r| r.get(0),
            )?;

        let total_bytes: u64 = conn
            .query_row(
                "SELECT COALESCE(SUM(downloaded), 0) FROM downloads WHERE status = 'completed'",
                [],
                |r| r.get(0),
            )?;

        // Largest file
        let (largest_file, largest_size): (String, u64) = conn
            .query_row(
                "SELECT filename, downloaded FROM downloads
                 WHERE status = 'completed'
                 ORDER BY downloaded DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or(("-".to_string(), 0));

        // Today's downloads (simple: created_at starts with today's date)
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let today_downloads: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM downloads WHERE created_at LIKE ?1",
                [format!("{}%", today)],
                |r| r.get(0),
            )
            .unwrap_or(0);

        let today_bytes: u64 = conn
            .query_row(
                "SELECT COALESCE(SUM(downloaded), 0) FROM downloads
                 WHERE created_at LIKE ?1 AND status = 'completed'",
                [format!("{}%", today)],
                |r| r.get(0),
            )
            .unwrap_or(0);

        Ok(Stats {
            total_downloads: total,
            completed,
            failed,
            paused,
            total_bytes,
            avg_speed_mbps: 0.0, // Calculated from live data
            largest_file,
            largest_size,
            today_downloads,
            today_bytes,
            error: None,
        })
    }
}
