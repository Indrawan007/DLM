use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use std::path::{Path, PathBuf};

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
    /// Alasan kegagalan, kosong kalau tidak sedang error.
    pub error_msg: String,
    /// Halaman asal link (dari ekstensi browser), kosong kalau bukan dari browser.
    pub referer: String,
    /// Jenis unduhan: `file` (berkas tunggal) atau `hls`/`dash` (manifest
    /// berisi daftar segmen). Dipakai TUI untuk menandai baris sebelum probe
    /// ulang selesai, dan untuk tahu bahwa `.dlm-part`/`.part.N` bukan
    /// satu-satunya sisa unduhan di disk.
    pub kind: String,
    /// URL media playlist yang dipilih, kosong untuk berkas tunggal.
    pub manifest_url: String,
    /// Durasi stream dalam detik (0 kalau tidak diketahui).
    pub duration_secs: f64,
    /// Batas bitrate pilihan user untuk stream HLS, dalam bit/detik; 0 berarti
    /// tidak dibatasi (kualitas terbaik).
    ///
    /// Dipersisten karena pilihan ini harus bertahan sampai restart: task yang
    /// antri semalaman dan baru jalan besok pagi tidak boleh diam-diam pindah
    /// ke kualitas penuh, dan retry sesudah error juga tidak.
    pub max_bandwidth: u64,
}

/// Skema untuk database baru.
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS downloads (
    id TEXT PRIMARY KEY, url TEXT NOT NULL,
    filename TEXT NOT NULL, total_size INTEGER NOT NULL DEFAULT 0,
    downloaded INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'queued',
    num_chunks INTEGER NOT NULL DEFAULT 8,
    accept_ranges INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    error_msg TEXT NOT NULL DEFAULT '',
    referer TEXT NOT NULL DEFAULT '',
    kind TEXT NOT NULL DEFAULT 'file',
    manifest_url TEXT NOT NULL DEFAULT '',
    duration_secs REAL NOT NULL DEFAULT 0,
    max_bandwidth INTEGER NOT NULL DEFAULT 0
);";

/// Kolom yang ditambahkan setelah v0.6.0, beserta DDL-nya.
///
/// Setiap entri adalah satu kolom: `init_schema` memeriksa `PRAGMA table_info`
/// dan hanya menjalankan DDL untuk kolom yang belum ada, jadi database dari
/// versi mana pun di antara rilis-rilis ini tetap terbaca.
const MIGRATIONS: [(&str, &str); 6] = [
    (
        "error_msg",
        "ALTER TABLE downloads ADD COLUMN error_msg TEXT NOT NULL DEFAULT ''",
    ),
    (
        "referer",
        "ALTER TABLE downloads ADD COLUMN referer TEXT NOT NULL DEFAULT ''",
    ),
    (
        "kind",
        "ALTER TABLE downloads ADD COLUMN kind TEXT NOT NULL DEFAULT 'file'",
    ),
    (
        "manifest_url",
        "ALTER TABLE downloads ADD COLUMN manifest_url TEXT NOT NULL DEFAULT ''",
    ),
    (
        "duration_secs",
        "ALTER TABLE downloads ADD COLUMN duration_secs REAL NOT NULL DEFAULT 0",
    ),
    (
        "max_bandwidth",
        "ALTER TABLE downloads ADD COLUMN max_bandwidth INTEGER NOT NULL DEFAULT 0",
    ),
];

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
        Self::open_at(&Self::db_path()?)
    }

    fn open_at(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("Gagal buka DB: {}", db_path.display()))?;
        // Jurnal SQLite mewarisi izin berkas utamanya.
        crate::perms::restrict_or_log(db_path);
        init_schema(&conn)?;
        Ok(Self { conn })
    }

    pub(crate) fn db_path() -> Result<PathBuf> {
        Ok(dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dlm")
            .join("dlm.db"))
    }

    /// Konstruktor untuk test: pakai koneksi in-memory, bukan file DB user.
    #[cfg(test)]
    pub(crate) fn with_connection(conn: Connection) -> Result<Self> {
        init_schema(&conn)?;
        Ok(Self { conn })
    }

    pub fn insert(&self, task: &DbTask) -> Result<()> {
        self.conn.execute(
            "INSERT INTO downloads (id,url,filename,total_size,downloaded,status,num_chunks,accept_ranges,created_at,error_msg,referer,kind,manifest_url,duration_secs,max_bandwidth)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![task.id, task.url, task.filename, task.total_size,
                    task.downloaded, task.status, task.num_chunks,
                    task.accept_ranges as i32, task.created_at,
                    task.error_msg, task.referer, task.kind,
                    task.manifest_url, task.duration_secs, task.max_bandwidth],
        )?;
        Ok(())
    }

    /// Simpan hasil pengenalan manifest: jenis, URL playlist yang dipilih, dan
    /// durasi stream.
    ///
    /// Terpisah dari `update_info` karena nilainya baru diketahui setelah probe
    /// membaca playlist-nya, dan untuk unduhan berkas tunggal tidak pernah
    /// berubah dari default-nya.
    pub fn update_stream(
        &self,
        id: &str,
        kind: &str,
        manifest_url: &str,
        duration_secs: f64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE downloads SET kind=?1, manifest_url=?2, duration_secs=?3 WHERE id=?4",
            params![kind, manifest_url, duration_secs, id],
        )?;
        Ok(())
    }

    pub fn update_status(&self, id: &str, status: &str) -> Result<()> {
        // Begitu task tidak lagi berstatus error, pesan kegagalan lama
        // dibersihkan: retry yang berhasil tidak boleh mewarisi error
        // sebelumnya, dan error berikutnya disimpan lewat `update_error`.
        if status == "error" {
            self.conn.execute(
                "UPDATE downloads SET status=?1 WHERE id=?2",
                params![status, id],
            )?;
        } else {
            self.conn.execute(
                "UPDATE downloads SET status=?1, error_msg='' WHERE id=?2",
                params![status, id],
            )?;
        }
        Ok(())
    }

    /// Tandai gagal SEKALIGUS simpan alasannya.
    ///
    /// Dulu hanya status 'error' yang disimpan, jadi setelah restart semua
    /// unduhan gagal tampil sebagai "Previous error" dan user tidak bisa
    /// membedakan 403, DNS mati, atau disk penuh.
    pub fn update_error(&self, id: &str, message: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE downloads SET status='error', error_msg=?1 WHERE id=?2",
            params![message, id],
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

    /// Simpan rencana chunk yang benar-benar dipakai downloader.
    ///
    /// `download()` bisa memangkas `num_chunks` (file kecil) atau turun ke 1
    /// chunk (server tanpa Accept-Ranges). Kalau itu tidak dipersisten, restart
    /// akan menghitung ulang rencana chunk dari config dan sisa `.dlm-part`/`.part.N`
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
            "SELECT id,url,filename,total_size,downloaded,status,num_chunks,accept_ranges,created_at,error_msg,referer,kind,manifest_url,duration_secs,max_bandwidth
             FROM downloads ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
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
                error_msg: row.get(9)?,
                referer: row.get(10)?,
                kind: row.get(11)?,
                manifest_url: row.get(12)?,
                duration_secs: row.get(13)?,
                max_bandwidth: row.get(14)?,
            })
        })?;
        let mut tasks = Vec::new();
        for r in rows {
            match r {
                Ok(dt) => tasks.push(dt),
                Err(e) => crate::diag::log(format!("Baris riwayat rusak, dilewati: {e}")),
            }
        }
        Ok(tasks)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM downloads WHERE id=?1", params![id])?;
        Ok(())
    }
}

/// Buat tabel kalau belum ada, lalu tambahkan kolom yang belum ada.
///
/// `CREATE TABLE IF NOT EXISTS` TIDAK mengubah tabel yang sudah ada, jadi
/// tanpa migrasi ini database dari versi lama akan membuat setiap query yang
/// menyebut `error_msg`/`referer` gagal dengan "no such column" — riwayat
/// unduhan user hilang seluruhnya setelah upgrade.
fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;

    let mut existing = std::collections::HashSet::new();
    {
        let mut stmt = conn.prepare("PRAGMA table_info(downloads)")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            existing.insert(row.get::<_, String>(1)?);
        }
    }

    for (column, ddl) in MIGRATIONS {
        if !existing.contains(column) {
            conn.execute(ddl, [])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Database, DbTask, MIGRATIONS, SCHEMA};
    use rusqlite::Connection;

    #[test]
    fn schema_never_stores_cookies() {
        // Jaminan "cookie hanya hidup di memori" dijaga di sini: tidak boleh
        // ada kolom cookie di skema maupun di migrasi. Cookie sesi user yang
        // tertulis ke downloads.db berarti plaintext di disk — persis yang
        // sengaja dihindari. Kalau suatu hari kolom itu memang dibutuhkan,
        // test ini akan gagal dan keputusannya harus diambil secara sadar.
        assert!(
            !SCHEMA.to_lowercase().contains("cookie"),
            "skema downloads tidak boleh punya kolom cookie"
        );
        for (column, ddl) in MIGRATIONS {
            assert!(
                !column.to_lowercase().contains("cookie"),
                "migrasi menambah kolom cookie"
            );
            assert!(
                !ddl.to_lowercase().contains("cookie"),
                "DDL migrasi menyebut cookie: {ddl}"
            );
        }
    }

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
            error_msg: String::new(),
            referer: String::new(),
            kind: "file".into(),
            manifest_url: String::new(),
            duration_secs: 0.0,
            max_bandwidth: 0,
        }
    }

    /// Skema v0.6.0 lama, untuk menguji jalur migrasi.
    const LEGACY_SCHEMA: &str = "CREATE TABLE downloads (
        id TEXT PRIMARY KEY, url TEXT NOT NULL,
        filename TEXT NOT NULL, total_size INTEGER NOT NULL DEFAULT 0,
        downloaded INTEGER NOT NULL DEFAULT 0,
        status TEXT NOT NULL DEFAULT 'queued',
        num_chunks INTEGER NOT NULL DEFAULT 4,
        accept_ranges INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL
    );";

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

    // ── Pesan error & referer dipersisten (temuan #5 dan #8) ──

    #[test]
    fn error_message_survives_the_round_trip() {
        let db = db();
        db.insert(&task("a", 4, "probing")).unwrap();

        db.update_error("a", "Chunk 0 expected HTTP 206, got 403")
            .unwrap();

        let t = db.get_all().unwrap().pop().unwrap();
        assert_eq!(t.status, "error");
        assert_eq!(t.error_msg, "Chunk 0 expected HTTP 206, got 403");
    }

    #[test]
    fn leaving_error_state_clears_the_stale_message() {
        let db = db();
        db.insert(&task("a", 4, "probing")).unwrap();
        db.update_error("a", "server sibuk").unwrap();

        // Retry: status berubah, pesan lama tidak boleh ikut terbawa.
        db.update_status("a", "queued").unwrap();
        let t = db.get_all().unwrap().pop().unwrap();
        assert_eq!(t.status, "queued");
        assert_eq!(t.error_msg, "");
    }

    #[test]
    fn referer_is_stored_and_read_back() {
        let db = db();
        let mut t = task("a", 4, "probing");
        t.referer = "https://situs.test/halaman".into();
        db.insert(&t).unwrap();

        let read = db.get_all().unwrap().pop().unwrap();
        assert_eq!(read.referer, "https://situs.test/halaman");
    }

    #[test]
    fn legacy_database_is_migrated_instead_of_breaking() {
        // DB dari versi lama: tabel sudah ada TANPA kolom baru.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(LEGACY_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO downloads (id,url,filename,total_size,downloaded,status,num_chunks,accept_ranges,created_at)
             VALUES ('lama','https://example.com/lama','lama.bin',10,5,'error',4,1,'2026-01-01T00:00:00+08:00')",
            [],
        )
        .unwrap();

        // Tanpa migrasi, get_all() di sini gagal dengan "no such column".
        let db = Database::with_connection(conn).unwrap();
        let all = db.get_all().unwrap();
        assert_eq!(all.len(), 1, "baris lama harus tetap terbaca");
        assert_eq!(all[0].id, "lama");
        assert_eq!(all[0].downloaded, 5);
        assert_eq!(all[0].error_msg, "");
        assert_eq!(all[0].referer, "");
        assert_eq!(all[0].kind, "file", "baris lama adalah unduhan berkas");
        assert_eq!(all[0].manifest_url, "");
        assert_eq!(all[0].duration_secs, 0.0);
        // Baris lama dibuat sebelum batas bitrate ada: 0 = tidak dibatasi,
        // jadi riwayat lama tetap mengunduh kualitas terbaik seperti semula.
        assert_eq!(all[0].max_bandwidth, 0);

        // Kolom baru benar-benar bisa dipakai setelah migrasi.
        db.update_error("lama", "DNS gagal").unwrap();
        assert_eq!(db.get_all().unwrap()[0].error_msg, "DNS gagal");
        db.update_stream("lama", "hls", "https://cdn.test/vod/index.m3u8", 1800.5)
            .unwrap();
        let migrated = db.get_all().unwrap().pop().unwrap();
        assert_eq!(migrated.kind, "hls");
        assert_eq!(migrated.manifest_url, "https://cdn.test/vod/index.m3u8");
        assert_eq!(migrated.duration_secs, 1800.5);
    }

    #[test]
    fn stream_columns_round_trip_and_leave_plain_files_alone() {
        let db = db();
        db.insert(&task("berkas", 4, "completed")).unwrap();
        let mut stream = task("stream", 1, "queued");
        stream.kind = "hls".into();
        stream.manifest_url = "https://cdn.test/vod/720p.m3u8".into();
        stream.duration_secs = 1861.234;
        db.insert(&stream).unwrap();

        let all = db.get_all().unwrap();
        let file = all.iter().find(|t| t.id == "berkas").unwrap();
        assert_eq!(file.kind, "file");
        assert!(file.manifest_url.is_empty());
        assert_eq!(file.duration_secs, 0.0);
        let read = all.iter().find(|t| t.id == "stream").unwrap();
        assert_eq!(read.kind, "hls");
        assert_eq!(read.manifest_url, "https://cdn.test/vod/720p.m3u8");
        // REAL di SQLite: jangan sampai durasi dipotong jadi bilangan bulat,
        // kalau tidak total durasi playlist selalu meleset beberapa detik.
        assert!((read.duration_secs - 1861.234).abs() < 1e-6);
        assert_eq!(read.max_bandwidth, 0, "tidak dibatasi");
    }

    #[test]
    fn the_bandwidth_ceiling_survives_the_round_trip() {
        // Batas bitrate adalah PILIHAN user, jadi ia tidak boleh hilang saat
        // restart: task yang antri dan baru jalan besok pagi harus tetap
        // mengunduh kualitas yang diminta, bukan kualitas penuh.
        let db = db();
        let mut stream = task("dibatasi", 1, "queued");
        stream.kind = "hls".into();
        stream.max_bandwidth = 1_500_000;
        db.insert(&stream).unwrap();

        let read = db.get_all().unwrap().pop().unwrap();
        assert_eq!(read.max_bandwidth, 1_500_000);
        assert_eq!(read.id, "dibatasi");
    }

    #[test]
    fn migration_list_covers_every_new_schema_column() {
        // Skema baru dan daftar migrasi harus menyebut kolom yang sama. Kalau
        // sebuah kolom masuk SCHEMA tapi tidak ke MIGRATIONS, database dari
        // versi lama akan gagal di query pertama yang menyebut kolom itu —
        // persis bug "no such column" yang membuat riwayat hilang saat upgrade.
        for (column, ddl) in MIGRATIONS {
            assert!(SCHEMA.contains(column), "{column} tidak ada di SCHEMA");
            assert!(
                ddl.contains(&format!("ADD COLUMN {column} ")),
                "DDL tidak menambah kolom {column}: {ddl}"
            );
        }
    }

    #[test]
    fn an_existing_world_readable_database_becomes_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dlm-db-izin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("dlm.db");
        // Database dari DLM lama: sudah ada isinya, izinnya mengikuti umask.
        Database::open_at(&path)
            .unwrap()
            .insert(&task("a", 4, "completed"))
            .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let db = Database::open_at(&path).unwrap();

        assert_eq!(crate::perms::mode_of(&path), 0o600);
        assert_eq!(db.get_all().unwrap().len(), 1, "riwayat harus tetap ada");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_is_idempotent() {
        // init_schema dijalankan setiap start; membuka DB yang sudah
        // termigrasi tidak boleh error karena "duplicate column name".
        let conn = Connection::open_in_memory().unwrap();
        super::init_schema(&conn).unwrap();
        super::init_schema(&conn).unwrap();
        let db = Database::with_connection(conn).unwrap();
        assert_eq!(db.get_all().unwrap().len(), 0);
    }
}
