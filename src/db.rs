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
    pub conn: Connection,
}

impl Database {
    pub fn new() -> Result<Self> {
        let db_path = Self::db_path()?;
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(&db_path)
            .with_context(|| format!("Gagal membuka database: {}", db_path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS downloads (
                id TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                filename TEXT NOT NULL,
                total_size INTEGER NOT NULL DEFAULT 0,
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

    pub fn insert(&self, task: &DbTask) -> Result<()> {
        self.conn.execute(
            "INSERT INTO downloads
             (id,url,filename,total_size,downloaded,status,num_chunks,accept_ranges,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                task.id,
                task.url,
                task.filename,
                task.total_size,
                task.downloaded,
                task.status,
                task.num_chunks,
                task.accept_ranges as i32,
                task.created_at
            ],
        )?;
        Ok(())
    }

    pub fn update_status(&self, id: &str, status: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE downloads SET status=?1 WHERE id=?2",
            params![status, id],
        )?;
        Ok(())
    }

    pub fn update_progress(&self, id: &str, downloaded: u64, total_size: u64) -> Result<()> {
        self.conn.execute(
            "UPDATE downloads SET downloaded=?1, total_size=?2 WHERE id=?3",
            params![downloaded, total_size, id],
        )?;
        Ok(())
    }

    pub fn update_info(
        &self,
        id: &str,
        filename: &str,
        total_size: u64,
        accept_ranges: bool,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE downloads SET filename=?1, total_size=?2, accept_ranges=?3 WHERE id=?4",
            params![filename, total_size, accept_ranges as i32, id],
        )?;
        Ok(())
    }

    pub fn get_all(&self) -> Result<Vec<DbTask>> {
        let mut statement = self.conn.prepare(
            "SELECT id,url,filename,total_size,downloaded,status,num_chunks,accept_ranges,created_at
             FROM downloads ORDER BY created_at DESC",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(DbTask {
                id: row.get(0)?,
                url: row.get(1)?,
                filename: row.get(2)?,
                total_size: row.get(3)?,
                downloaded: row.get(4)?,
                status: row.get(5)?,
                num_chunks: row.get(6)?,
                accept_ranges: row.get::<_, i32>(7)? != 0,
                created_at: row.get(8)?,
            })
        })?;
        let tasks = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(tasks)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM downloads WHERE id=?1", params![id])?;
        Ok(())
    }
}
