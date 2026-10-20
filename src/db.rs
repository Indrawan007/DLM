use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct DbTask {
    pub id: String,
    pub url: String,
    pub filename: String,
    pub total_size: u64,
    pub downloaded: u64,
    pub status: String,
    pub num_chunks: usize,
    pub accept_ranges: bool,
    pub created_at: String,
}

pub struct Database {
    /// Tidak diekspos sebagai field publik; modul lain (mis. stats.rs)
    /// mengaksesnya lewat `conn()`.
    conn: Connection,
}

impl Database {
    /// Akses koneksi untuk query agregat (dipakai stats.rs).
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }
}

impl Database {
    pub fn new() -> Result<Self> {
        let db_path = Self::db_path()?;
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&db_path)
            .with_context(|| format!("Gagal buka DB: {}", db_path.display()))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS downloads (
                id TEXT PRIMARY KEY, url TEXT NOT NULL,
                filename TEXT NOT NULL, total_size INTEGER NOT NULL DEFAULT 0,
                downloaded INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'queued',
                num_chunks INTEGER NOT NULL DEFAULT 4,
                accept_ranges INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );",
        )?;
        Ok(Self { conn })
    }

    fn db_path() -> Result<PathBuf> {
        Ok(dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dlm")
            .join("dlm.db"))
    }

    /// Konstruktor untuk test: pakai koneksi in-memory, bukan file DB user.
    #[cfg(test)]
    pub(crate) fn with_connection(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS downloads (
                id TEXT PRIMARY KEY, url TEXT NOT NULL,
                filename TEXT NOT NULL, total_size INTEGER NOT NULL DEFAULT 0,
                downloaded INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'queued',
                num_chunks INTEGER NOT NULL DEFAULT 4,
                accept_ranges INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );",
        )?;
        Ok(Self { conn })
    }

    pub fn insert(&self, task: &DbTask) -> Result<()> {
        self.conn.execute(
            "INSERT INTO downloads (id,url,filename,total_size,downloaded,status,num_chunks,accept_ranges,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![task.id, task.url, task.filename, task.total_size,
                    task.downloaded, task.status, task.num_chunks,
                    task.accept_ranges as i32, task.created_at],
        )?;
        Ok(())
    }

    pub fn update_status(&self, id: &str, status: &str) -> Result<()> {
        self.conn.execute("UPDATE downloads SET status=?1 WHERE id=?2", params![status, id])?;
        Ok(())
    }

    pub fn update_progress(&self, id: &str, downloaded: u64, total_size: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE downloads SET downloaded=?1, total_size=?2 WHERE id=?3",
            params![downloaded, total_size, id],
        )?;
        Ok(())
    }

    pub fn update_info(&self, id: &str, filename: &str, total_size: u64, accept_ranges: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE downloads SET filename=?1, total_size=?2, accept_ranges=?3 WHERE id=?4",
            params![filename, total_size, accept_ranges as i32, id],
        )?;
        Ok(())
    }

    /// Simpan rencana chunk yang benar-benar dipakai downloader.
    ///
    /// `download()` bisa memangkas `num_chunks` (file kecil) atau turun ke 1
    /// chunk (server tanpa Accept-Ranges). Kalau itu tidak dipersisten, restart
    /// akan menghitung ulang rencana chunk dari config dan part file `.part.N`
    /// yang lama jadi tidak cocok lagi untuk di-resume.
    pub fn update_chunks(&self, id: &str, num_chunks: usize, accept_ranges: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE downloads SET num_chunks=?1, accept_ranges=?2 WHERE id=?3",
            params![num_chunks, accept_ranges as i32, id],
        )?;
        Ok(())
    }

    pub fn get_all(&self) -> Result<Vec<DbTask>> {
        let mut stmt = self.conn.prepare(
            "SELECT id,url,filename,total_size,downloaded,status,num_chunks,accept_ranges,created_at
             FROM downloads ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DbTask {
                id: row.get(0)?, url: row.get(1)?, filename: row.get(2)?,
                total_size: row.get(3)?, downloaded: row.get(4)?,
                status: row.get(5)?, num_chunks: row.get(6)?,
                accept_ranges: row.get::<_, i32>(7)? != 0, created_at: row.get(8)?,
            })
        })?;
        let mut tasks = Vec::new();
        for r in rows {
            match r {
                Ok(dt) => tasks.push(dt),
                Err(e) => eprintln!("  ⚠ Row DL corrupt, skip: {}", e),
            }
        }
        Ok(tasks)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM downloads WHERE id=?1", params![id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Database, DbTask};
    use rusqlite::Connection;

    fn db() -> Database {
        Database::with_connection(Connection::open_in_memory().unwrap()).unwrap()
    }

    fn task(id: &str, chunks: usize, status: &str) -> DbTask {
        DbTask {
            id: id.into(),
            url: format!("https://example.com/{id}"),
            filename: format!("{id}.bin"),
            total_size: 10_485_760,
            downloaded: 0,
            status: status.into(),
            num_chunks: chunks,
            accept_ranges: true,
            created_at: "2026-01-01T00:00:00+08:00".into(),
        }
    }

    #[test]
    fn insert_then_get_all_round_trips() {
        let db = db();
        db.insert(&task("a", 4, "queued")).unwrap();
        db.insert(&task("b", 8, "completed")).unwrap();

        let all = db.get_all().unwrap();
        assert_eq!(all.len(), 2);
        let b = all.iter().find(|t| t.id == "b").unwrap();
        assert_eq!(b.num_chunks, 8);
        assert_eq!(b.status, "completed");
        assert!(b.accept_ranges);
    }

    #[test]
    fn update_chunks_persists_the_effective_chunk_plan() {
        let db = db();
        db.insert(&task("a", 8, "downloading")).unwrap();

        // Downloader memangkas rencana chunk (mis. file lebih kecil dari dugaan).
        db.update_chunks("a", 3, false).unwrap();

        let t = db.get_all().unwrap().pop().unwrap();
        assert_eq!(t.num_chunks, 3);
        assert!(!t.accept_ranges);
    }

    #[test]
    fn progress_and_status_updates_are_independent() {
        let db = db();
        db.insert(&task("a", 4, "downloading")).unwrap();

        db.update_progress("a", 1234, 9999).unwrap();
        db.update_status("a", "paused").unwrap();

        let t = db.get_all().unwrap().pop().unwrap();
        assert_eq!(t.downloaded, 1234);
        assert_eq!(t.total_size, 9999);
        assert_eq!(t.status, "paused");
    }

    #[test]
    fn delete_removes_only_the_target_row() {
        let db = db();
        db.insert(&task("a", 4, "completed")).unwrap();
        db.insert(&task("b", 4, "completed")).unwrap();

        db.delete("a").unwrap();

        let all = db.get_all().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, "b");
    }
}
