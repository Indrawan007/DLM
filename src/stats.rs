use anyhow::Result;
use crate::db::Database;

#[derive(Debug, Clone)]
pub struct Stats {
    pub total_downloads: u64,
    pub completed: u64,
    pub failed: u64,
    pub paused: u64,
    pub queued: u64,
    pub total_bytes: u64,
    pub largest_file: String,
    pub largest_size: u64,
    pub today_downloads: u64,
    pub today_bytes: u64,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            total_downloads: 0,
            completed: 0,
            failed: 0,
            paused: 0,
            queued: 0,
            total_bytes: 0,
            largest_file: "-".to_string(),
            largest_size: 0,
            today_downloads: 0,
            today_bytes: 0,
        }
    }
}

impl Database {
    pub fn get_stats(&self) -> Result<Stats> {
        let conn = self.conn();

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

        // 'paused' dan 'queued' dipisah: keduanya bukan kondisi yang sama,
        // dan menghitungnya sebagai satu angka bikin statistik menyesatkan.
        let paused: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM downloads WHERE status = 'paused'",
                [],
                |r| r.get(0),
            )?;

        let queued: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM downloads WHERE status = 'queued'",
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
            queued,
            total_bytes,
            largest_file,
            largest_size,
            today_downloads,
            today_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::db::{Database, DbTask};
    use rusqlite::Connection;

    fn db() -> Database {
        Database::with_connection(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn row(id: &str, status: &str, downloaded: u64, created_at: &str) -> DbTask {
        DbTask {
            id: id.into(),
            url: format!("https://example.com/{id}"),
            filename: format!("{id}.bin"),
            total_size: downloaded,
            downloaded,
            status: status.into(),
            num_chunks: 4,
            accept_ranges: true,
            created_at: created_at.into(),
        }
    }

    #[test]
    fn counts_each_status_separately() {
        let db = db();
        db.insert(&row("a", "completed", 1_000, "2020-01-01T00:00:00+08:00")).unwrap();
        db.insert(&row("b", "error", 0, "2020-01-01T00:00:00+08:00")).unwrap();
        db.insert(&row("c", "paused", 500, "2020-01-01T00:00:00+08:00")).unwrap();
        db.insert(&row("d", "queued", 0, "2020-01-01T00:00:00+08:00")).unwrap();

        let s = db.get_stats().unwrap();
        assert_eq!(s.total_downloads, 4);
        assert_eq!(s.completed, 1);
        assert_eq!(s.failed, 1);
        // paused dan queued tidak lagi digabung jadi satu angka.
        assert_eq!(s.paused, 1);
        assert_eq!(s.queued, 1);
        assert_eq!(s.total_bytes, 1_000);
        assert_eq!(s.largest_file, "a.bin");
        assert_eq!(s.largest_size, 1_000);
    }

    #[test]
    fn empty_database_yields_zeroed_stats() {
        let s = db().get_stats().unwrap();
        assert_eq!(s.total_downloads, 0);
        assert_eq!(s.paused, 0);
        assert_eq!(s.queued, 0);
        assert_eq!(s.total_bytes, 0);
        assert_eq!(s.largest_file, "-");
    }

    #[test]
    fn today_counters_only_match_todays_rows() {
        let today = chrono::Local::now().format("%Y-%m-%dT00:00:00+08:00").to_string();
        let db = db();
        db.insert(&row("new", "completed", 4096, &today)).unwrap();
        db.insert(&row("old", "completed", 8192, "1999-01-01T00:00:00+08:00")).unwrap();

        let s = db.get_stats().unwrap();
        assert_eq!(s.today_downloads, 1);
        assert_eq!(s.today_bytes, 4096);
        assert_eq!(s.completed, 2);
    }
}
