use anyhow::Result;
use crossterm::event::{self, Event as CrosstermEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::prelude::*;
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::clipboard;
use crate::config::Config;
use crate::db::{Database, DbTask};
use crate::diag;
use crate::download::{
    is_transient_error, part_file_path, retry_after_of, seed_chunk_progress_sync, stream_work_dir,
    unified_part_path, Cookie, DownloadEvent, Downloader, FileInfo, FilenameHint, RateLimiter,
};
use crate::notify;
use crate::screen::Screen;
use crate::server;
use crate::stats::Stats;
use crate::stream;
use crate::theme::Theme;
use crate::ui;

/// Percobaan ulang otomatis tingkat-task untuk kegagalan sementara (sesudah
/// retry mandiri per-chunk/segmen habis). Backoff-nya 2, 4, 8, 16 detik.
const MAX_DOWNLOAD_RETRIES: u32 = 5;

/// Batas panjang input URL di dialog, dalam byte.
const MAX_URL_INPUT: usize = 8192;

// ═══════════════════════════════════════════
//  STATUS (same as v0.5)
// ═══════════════════════════════════════════

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Probing,
    Queued,
    Downloading,
    Paused,
    Merging,
    Completed,
    Error(String),
}

impl Status {
    /// Mapping string DB → Status. `downloading`/`merging` crash di tengah jalan
    /// tidak bisa lanjut sebagai Downloading (koneksi sudah mati) → jadi Queued
    /// supaya `fill_queue` bisa resume secara teratur, bukan nyangkut Paused.
    ///
    /// `error_msg` adalah pesan kegagalan yang dipersisten; tanpa itu semua
    /// unduhan gagal tampil sebagai "Previous error" setelah restart dan user
    /// tidak tahu kenapa (403? DNS? disk penuh?).
    pub fn from_db(s: &str, error_msg: &str) -> Self {
        match s {
            "probing" => Status::Probing,
            "queued" => Status::Queued,
            // Crash saat aktif → Queued agar auto-resume lewat antrian, bukan stuck Paused
            "downloading" => Status::Queued,
            "merging" => Status::Queued,
            "paused" => Status::Paused,
            "completed" => Status::Completed,
            "error" => Status::Error(if error_msg.trim().is_empty() {
                "Kegagalan sebelumnya (pesan tidak tersimpan)".into()
            } else {
                error_msg.to_string()
            }),
            _ => Status::Queued,
        }
    }
    pub fn is_active(&self) -> bool {
        matches!(self, Status::Downloading | Status::Merging)
    }
}

// ═══════════════════════════════════════════
//  TASK (same as v0.5)
// ═══════════════════════════════════════════

pub struct DownloadTask {
    pub id: String,
    pub url: String,
    /// URL final hasil redirect, ditemukan saat probe. Dipakai untuk semua
    /// request chunk supaya redirect tidak diikuti ulang sekali per chunk.
    /// Tidak dipersisten: setelah restart lebih aman mengikuti redirect dari
    /// URL asli (URL hasil redirect bisa bertoken dan sudah kedaluwarsa).
    pub resolved_url: Option<String>,
    /// Halaman asal link, kalau unduhan datang dari ekstensi browser.
    pub referer: Option<String>,
    /// Nama berkas usulan dari halaman asal (judul halaman tempat video
    /// diputar). Seperti `App::cookies`, nilainya HANYA di memori — tidak
    /// dipersisten ke SQLite. Setelah restart nama berkas yang sudah
    /// tersimpan di DB tetap dipakai; hint hanya dibutuhkan selama probe
    /// ulang (retry) di sesi yang sama, supaya namanya tidak berubah jadi
    /// token CDN di percobaan kedua.
    pub filename_hint: Option<FilenameHint>,
    /// Batas bitrate pilihan user untuk stream HLS (bit/detik), `None` berarti
    /// kualitas terbaik.
    ///
    /// Berbeda dari cookie dan hint, pilihan ini DIPERSISTEN: ia bukan hasil
    /// probe yang bisa dihitung ulang, melainkan permintaan user, dan task yang
    /// antri lalu dijalankan sesudah restart harus tetap menghormatinya.
    pub max_bandwidth: Option<u64>,
    /// `User-Agent` browser opsional (hanya terisi bila `forward_browser_user_agent`
    /// aktif di config). Hanya hidup di memori — tidak dipersisten ke SQLite.
    pub user_agent: Option<String>,
    pub filename: String,
    pub total_size: u64,
    pub downloaded: u64,
    pub status: Status,
    pub num_chunks: usize,
    pub accept_ranges: bool,
    pub chunk_progress: Vec<u64>,
    pub chunk_sizes: Vec<u64>,
    pub speed_bps: f64,
    pub output_dir: PathBuf,
    /// Ringkasan manifest kalau URL ini ternyata stream HLS/DASH; `None` untuk
    /// berkas tunggal. Hanya hidup di memori: setelah restart diisi ulang oleh
    /// probe, karena daftar segmen bisa berubah dan tidak berguna disimpan.
    pub manifest: Option<stream::ManifestSummary>,
    /// Jenis unduhan yang dipersisten (`file`/`hls`/`dash`). Dibaca dari DB
    /// supaya baris stream masih tertanda setelah restart, sebelum probe ulang
    /// selesai membaca playlist-nya.
    pub kind: String,
    /// Durasi stream dalam detik, 0 untuk berkas tunggal.
    pub duration_secs: f64,
    /// Segmen yang sudah lengkap dan jumlah segmen seluruhnya (stream saja).
    /// Dipakai baris detail TUI, karena "ukuran total" stream adalah perkiraan.
    pub segments_done: usize,
    pub segments_total: usize,
    /// Probe sudah di-spawn agar fill_probe_queue tidak spawn duplikat
    probing_started: bool,
    /// Nomor generasi worker (probe atau download) yang sedang memegang task
    /// ini. Dipakai mencocokkan `DownloadEvent::WorkerExited` supaya event
    /// keluar yang terlambat dari worker LAMA (mis. probe yang baru selesai
    /// normal sesudah `Probed` sudah memindahkan task ke `Downloading`) tidak
    /// menimpa status worker BARU yang sedang berjalan.
    active_worker: Option<u64>,
    /// Kapan progress terakhir ditulis ke DB (throttle penulisan disk)
    last_db_persist: Instant,
    cancel_token: Option<CancellationToken>,
    last_total: u64,
    last_time: Instant,
}

impl DownloadTask {
    /// URL yang benar-benar dipakai untuk mengunduh.
    pub fn request_url(&self) -> &str {
        self.resolved_url.as_deref().unwrap_or(&self.url)
    }

    /// Apakah task ini unduhan stream (bukan berkas tunggal)?
    ///
    /// Dua sumber kebenaran: ringkasan manifest dari probe sesi ini, atau kolom
    /// `kind` yang dibaca dari DB setelah restart. Task yang baru ditambah dan
    /// belum di-probe belum tahu apa-apa, jadi jawabannya `false` — menandainya
    /// sebagai stream akan menampilkan angka segmen yang masih kosong.
    pub fn is_stream(&self) -> bool {
        self.manifest.is_some() || matches!(self.kind.as_str(), "hls" | "dash")
    }

    /// Stream yang ringkasan manifest-nya belum ada, jadi belum boleh diunduh.
    ///
    /// Terjadi setelah restart: `kind` dibaca dari DB, tetapi daftar segmennya
    /// tidak pernah disimpan. Mengunduhnya apa adanya melewati jalur berkas
    /// biasa dan menyimpan TEKS playlist dengan ekstensi video, lengkap dengan
    /// status Completed.
    fn needs_stream_probe(&self) -> bool {
        self.manifest.is_none() && self.is_stream()
    }

    /// Apakah nama berkas task ini sudah hasil probe, bukan placeholder?
    fn has_real_filename(&self) -> bool {
        !self.filename.trim().is_empty() && self.filename != "probing..."
    }

    /// Apakah task ini sedang benar-benar memakai satu slot konkurensi?
    ///
    /// Probing hanya dihitung kalau probe-nya sudah di-spawn
    /// (`probing_started`). Versi lama menghitung SEMUA task berstatus
    /// Probing — termasuk yang masih mengantre probe — jadi kalau jumlah
    /// task Probing melebihi `max_concurrent` (mis. setelah restart dengan
    /// banyak unduhan belum ter-probe di DB), `fill_probe_queue` tidak
    /// pernah bisa memulai probe mana pun: slot terasa penuh padahal tidak
    /// ada probe yang jalan, dan antrian macet selamanya.
    pub fn occupies_slot(&self) -> bool {
        matches!(self.status, Status::Downloading | Status::Merging)
            || (self.status == Status::Probing && self.probing_started)
    }

    /// Apakah `WorkerExited` dari `worker_id` menandakan worker aktif berhenti
    /// tanpa mengirim hasil?
    ///
    /// Wajib mencocokkan `active_worker`, bukan sekadar `occupies_slot()`:
    /// setelah probe mengirim `Probed`, `App` langsung memindahkan task ke
    /// `Downloading` dan men-spawn worker unduhan baru — baru sesudah itu
    /// `spawn_exit_guard` milik probe mengirim `WorkerExited`. Tanpa mencocokkan
    /// identitas worker, `WorkerExited` lama milik probe menimpa unduhan aktif
    /// menjadi `Error` sementara chunk-chunknya tetap mengunduh di belakang.
    pub fn expects_worker_exit(&self, worker_id: u64) -> bool {
        self.active_worker == Some(worker_id) && self.occupies_slot()
    }

    /// Apakah task ini menahan URL-nya dari dikirim ulang?
    ///
    /// Dipakai filter duplikat (mode "ambil alih unduhan browser" mengirim URL
    /// dari beberapa jalur sekaligus). Status yang menahan: apa pun yang masih
    /// dalam perjalanan atau sengaja dijeda. `Completed` dan `Error` TIDAK
    /// menahan — mengunduh ulang berkas yang sudah selesai, atau mencoba lagi
    /// URL yang tadi gagal, adalah hal yang wajar dan bukan duplikat.
    pub fn blocks_duplicate(&self) -> bool {
        status_blocks_duplicate(&self.status)
    }

    /// Apakah task ini mewakili URL yang sama?
    pub fn matches_url(&self, url: &str) -> bool {
        url_is_same(&self.url, self.resolved_url.as_deref(), url)
    }
    pub fn progress(&self) -> f64 {
        if self.total_size == 0 {
            return 0.0;
        }
        (self.downloaded as f64 / self.total_size as f64).min(1.0)
    }
    pub fn eta_secs(&self) -> Option<u64> {
        if self.speed_bps <= 100.0 || self.total_size == 0 {
            return None;
        }
        Some((self.total_size.saturating_sub(self.downloaded) as f64 / self.speed_bps) as u64)
    }
    pub fn recalculate_speed(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_time).as_secs_f64();
        if elapsed >= 0.25 {
            let delta = self.downloaded.saturating_sub(self.last_total);
            let instant = delta as f64 / elapsed;
            // EMA adaptif: alpha tinggi (0.60) saat ramp-up agar angka cepat
            // naik mengikuti kecepatan nyata, lalu alpha 0.35 saat stabil
            // untuk meredam fluktuasi paket bursty.
            if self.speed_bps <= 1.0 {
                self.speed_bps = instant;
            } else if delta == 0 && self.speed_bps < 1_000.0 {
                self.speed_bps = 0.0;
            } else {
                let alpha = if instant > self.speed_bps * 1.5 {
                    0.60
                } else {
                    0.35
                };
                self.speed_bps = self.speed_bps * (1.0 - alpha) + instant * alpha;
            }
            self.last_total = self.downloaded;
            self.last_time = now;
        }
    }
}

/// Status yang membuat sebuah URL dianggap duplikat (lihat
/// `DownloadTask::blocks_duplicate`).
///
/// Dipisah dari `DownloadTask` supaya bisa diuji tanpa membangun task lengkap
/// (yang butuh `PathBuf`, `Instant`, dan `CancellationToken`).
fn status_blocks_duplicate(status: &Status) -> bool {
    matches!(
        status,
        Status::Probing | Status::Queued | Status::Downloading | Status::Paused | Status::Merging
    )
}

/// Apakah sebuah task mewakili URL tertentu?
///
/// Dicocokkan dengan URL **asli** DAN URL final hasil redirect. Browser selalu
/// mengirim URL asli, sementara task yang sudah selesai probe menyimpan URL
/// final — tanpa mencocokkan keduanya, unduhan yang berbelok ke CDN akan lolos
/// dari filter duplikat setelah probe-nya selesai.
fn url_is_same(task_url: &str, resolved_url: Option<&str>, url: &str) -> bool {
    task_url == url || resolved_url == Some(url)
}

/// Dari mana sebuah URL masuk ke antrian.
///
/// Menentukan apakah filter duplikat berlaku. Sumber **otomatis** (browser,
/// clipboard) bisa mengirim URL yang sama berkali-kali tanpa user menyadarinya
/// — takeover mengirim URL sebelum browser membatalkan unduhannya, dan
/// `chrome.downloads.onCreated` bisa terpicu dua kali — jadi duplikatnya
/// ditolak. Ketikan manual user di dialog `[a]` adalah keputusan sadar, jadi
/// selalu diterima (dengan catatan di log).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlSource {
    Manual,
    Clipboard,
    Browser,
}

/// Apakah sumber ini menolak URL yang sudah ada di antrian?
///
/// Dipisah dari `App` supaya kebijakannya bisa diuji tanpa membangun satu
/// aplikasi penuh.
fn source_rejects_duplicates(source: UrlSource) -> bool {
    matches!(source, UrlSource::Clipboard | UrlSource::Browser)
}

// ═══════════════════════════════════════════
//  APP
// ═══════════════════════════════════════════

pub struct App {
    pub tasks: Vec<DownloadTask>,
    pub selected: usize,
    pub show_add_dialog: bool,
    pub url_input: String,
    /// Alasan penolakan terakhir di dialog `[a]` (mis. skema bukan http).
    ///
    /// Dialog sengaja TIDAK menutup saat URL ditolak, jadi tanpa pesan ini
    /// menekan Enter tampak tidak melakukan apa-apa. Dikosongkan begitu user
    /// mengetik lagi.
    pub add_error: Option<String>,
    pub show_delete_confirm: bool,
    pub show_clear_completed_confirm: bool,
    pub show_config_info: bool,
    pub show_stats: bool, // ★ NEW
    pub show_log: bool,   // ★ NEW: overlay diagnostik
    pub stats: Stats,     // ★ NEW
    pub config: Config,
    pub theme: Theme, // ★ NEW
    /// Posisi kursor di dialog "Add URL", dalam jumlah char (bukan byte)
    /// supaya pergerakan kursor tidak pernah memutus karakter UTF-8.
    pub url_cursor: usize,
    pub output_dir: PathBuf,
    /// Header `Cookie` per task id — HANYA di memori.
    ///
    /// Sengaja tidak dijadikan field `DownloadTask` (yang ikut dipersisten) dan
    /// tidak punya kolom di SQLite: sesi login user tidak boleh mengendap
    /// sebagai plaintext di `downloads.db`. Konsekuensinya, setelah restart
    /// unduhan yang butuh login harus dikirim ulang dari browser.
    cookies: HashMap<String, Cookie>,
    /// Satu limiter dibagi SEMUA unduhan: `bandwidth_limit_mbps` berlaku untuk
    /// total bandwidth aplikasi, bukan per-task.
    limiter: Arc<RateLimiter>,
    /// Satu HTTP client dibagi ke seluruh probe dan unduhan agar connection
    /// pool dan sesi TLS hasil `probe()` langsung terpakai ulang tanpa
    /// handshake ulang maupun memuat ulang sertifikat root per task.
    http_client: reqwest::Client,
    db: Database,
    event_tx: mpsc::Sender<DownloadEvent>,
    event_rx: mpsc::Receiver<DownloadEvent>,
    clipboard_rx: mpsc::Receiver<String>,
    socket_rx: mpsc::Receiver<server::Incoming>,
    /// Unduhan browser yang sedang ditahan menunggu keputusan DLM, per task id.
    ///
    /// Selama ada di sini task-nya masih milik browser: ia baru resmi menjadi
    /// unduhan DLM sesudah probe berhasil. Lihat [`App::settle_handoff`].
    handoffs: HashMap<String, server::Verdict>,
    /// `Some` hanya kalau instance INI yang berhasil bind socket-nya.
    socket_path: Option<PathBuf>,
    /// Task yang sudah dihapus user tapi worker-nya mungkin masih hidup,
    /// beserta path tujuan unduhannya.
    ///
    /// `[d]` membatalkan token lalu langsung menghapus task dari daftar dan
    /// membuang part file-nya. Worker hanya melihat token itu di chunk/segmen
    /// berikutnya — dan chunk yang belum sempat mulai (di-stagger 100 ms)
    /// masih membuat `.part.N` atau segmen baru SESUDAH pembersihan tadi,
    /// sehingga berkas yatim tertinggal di disk tanpa jejak di daftar. Event
    /// terminal dari worker itulah yang memicu pembersihan kedua (lihat
    /// `handle_event`). Dibatasi jumlahnya: kalau event-nya tidak pernah
    /// datang, isinya tidak boleh tumbuh sepanjang sesi.
    removed_paths: Vec<RemovedTask>,
    /// Kunci async per task agar jeda → lanjut cepat tidak pernah memicu
    /// dua worker menulis `.dlm-part`/`.dlm-chunks` yang sama secara bersamaan.
    task_locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    /// Penghitung monotonik untuk identitas setiap worker yang di-spawn
    /// (probe maupun download), dipakai mencocokkan `WorkerExited`.
    next_worker_id: u64,
    should_quit: bool,
}

/// Task yang sudah dihapus dari daftar tapi worker-nya mungkin masih hidup.
#[derive(Debug)]
struct RemovedTask {
    id: String,
    path: PathBuf,
}

/// Parameter untuk men-spawn satu worker probe.
struct ProbeJob {
    task_id: String,
    worker_id: u64,
    url: String,
    referer: Option<String>,
    cookie: Option<Cookie>,
    filename_hint: Option<FilenameHint>,
    max_bandwidth: Option<u64>,
    user_agent: Option<String>,
}

impl App {
    pub fn new() -> Result<Self> {
        let config = Config::load()?;
        let theme = config.theme.to_theme();
        let db = Database::new()?;
        let output_dir = config.resolved_download_dir();
        std::fs::create_dir_all(&output_dir)?;

        let (event_tx, event_rx) = mpsc::channel(2048);
        let (clip_tx, clip_rx) = mpsc::channel(32);
        let (sock_tx, sock_rx) = mpsc::channel(32);

        let http_client = Downloader::build_client(&config.user_agent)?;

        // Satu limiter untuk seluruh aplikasi (lihat catatan di RateLimiter).
        let limiter = Arc::new(RateLimiter::new(config.bandwidth_limit_bps()));
        // Catat limit yang BENAR-BENAR berlaku (hasil konversi satuan config),
        // bukan sekadar mengulang isi config: kalau user menulis 8 di
        // `bandwidth_limit_mbps`, di log terlihat "1.0 MB/s" (8 Mbps).
        if !limiter.is_unlimited() {
            diag::log(format!(
                "🚦 Bandwidth global dibatasi {}",
                format_speed(limiter.limit_bps() as f64)
            ));
        }
        if config.num_chunks < 8 {
            diag::log(format!(
                "💡 config.toml memakai num_chunks = {} (default baru 8; naikkan ke 8–32 agar lebih cepat)",
                config.num_chunks
            ));
        }

        if config.clipboard_monitor {
            clipboard::spawn_clipboard_monitor(clip_tx);
        }

        // ★ Socket server untuk browser extension. `Some(path)` hanya kalau
        // instance ini yang berhasil bind — dipakai untuk cleanup aman (K-05)
        // dan supaya instance kedua tidak menghapus socket milik yang pertama.
        let socket_path = if config.socket_server {
            server::spawn_socket_server(sock_tx)
        } else {
            None
        };

        let mut app = Self {
            tasks: Vec::new(),
            selected: 0,
            show_add_dialog: false,
            url_input: String::new(),
            add_error: None,
            show_delete_confirm: false,
            show_clear_completed_confirm: false,
            show_config_info: false,
            show_stats: false,
            show_log: false,
            stats: Stats::default(),
            url_cursor: 0,
            cookies: HashMap::new(),
            limiter,
            http_client,
            config,
            theme,
            output_dir,
            db,
            event_tx,
            event_rx,
            clipboard_rx: clip_rx,
            socket_rx: sock_rx,
            handoffs: HashMap::new(),
            socket_path,
            removed_paths: Vec::new(),
            task_locks: HashMap::new(),
            next_worker_id: 1,
            should_quit: false,
        };

        app.load_from_db()?;

        // ★ Hyprland integration
        app.setup_hyprland();

        Ok(app)
    }

    // ★ Hyprland: set window rules
    fn setup_hyprland(&self) {
        if !self.config.hyprland.enabled {
            return;
        }

        let cfg = &self.config.hyprland;
        let class = "class:^(dlm)$";

        // `workspace` dan `float_window` dulunya hanya hiasan config: aturan
        // yang dikirim selalu float + size + center, dan workspace tidak
        // pernah di-set sama sekali. Sekarang keduanya benar-benar diterapkan.
        let mut rules: Vec<String> = Vec::new();
        if cfg.float_window {
            rules.push(format!("float,{class}"));
        }
        if !cfg.workspace.trim().is_empty() {
            rules.push(format!("workspace {},{class}", cfg.workspace.trim()));
        }
        if !cfg.window_size.trim().is_empty() {
            rules.push(format!("size {},{class}", cfg.window_size.trim()));
        }
        if cfg.float_window {
            rules.push(format!("center,{class}"));
        }

        for rule in rules {
            // Jalankan hyprctl langsung, bukan lewat `sh -c`: workspace dan
            // ukuran berasal dari config user, sehingga interpolasi ke shell
            // bisa mengubah nilai config menjadi eksekusi perintah. Satu rule
            // dikirim sebagai satu argumen agar spasi pada ukuran tetap utuh.
            match std::process::Command::new("hyprctl")
                .args(["keyword", "windowrulev2", &rule])
                .output()
            {
                Ok(output) => {
                    // hyprctl menulis pesan error ke STDOUT dan tetap exit 0,
                    // jadi kegagalannya dikenali dari isi output (heuristik yang
                    // sama dengan hyprland/dlm.sh).
                    let combined = format!(
                        "{}{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    )
                    .to_lowercase();
                    let failed = !output.status.success()
                        || ["unknown", "invalid", "error"]
                            .iter()
                            .any(|word| combined.contains(word));
                    if failed {
                        diag::log(format!("Hyprland menolak aturan: {rule}"));
                    }
                }
                // hyprctl tidak ada (bukan sesi Hyprland) — bukan kesalahan,
                // cukup dicatat sekali agar user tahu kenapa window-nya biasa saja.
                Err(_) => {
                    diag::log("Hyprland: hyprctl tidak ditemukan, aturan window dilewati");
                    return;
                }
            }
        }

        diag::log("🖥️  Hyprland window rules diterapkan");
    }

    fn load_from_db(&mut self) -> Result<()> {
        for dt in self.db.get_all()? {
            // Stream tidak punya rencana chunk di disk: angkanya hanya lebar
            // jendela segmen, dan versi lama menyimpannya sebagai 1.
            let num_chunks = if matches!(dt.kind.as_str(), "hls" | "dash") {
                self.config.num_chunks
            } else {
                dt.num_chunks
            };
            self.tasks.push(DownloadTask {
                id: dt.id,
                url: dt.url,
                // URL final hasil redirect tidak dipersisten (bisa bertoken dan
                // kedaluwarsa); setelah restart redirect diikuti ulang dari
                // URL asli.
                resolved_url: None,
                referer: non_empty(dt.referer),
                // Tidak dipersisten (sama seperti cookie): nama berkas hasil
                // probe sudah tersimpan di kolom `filename`, jadi setelah
                // restart hint tidak dibutuhkan lagi.
                filename_hint: None,
                max_bandwidth: ceiling_or_none(dt.max_bandwidth),
                user_agent: None,
                filename: dt.filename,
                total_size: dt.total_size,
                downloaded: dt.downloaded,
                status: Status::from_db(&dt.status, &dt.error_msg),
                num_chunks,
                accept_ranges: dt.accept_ranges,
                chunk_progress: vec![],
                chunk_sizes: vec![],
                speed_bps: 0.0,
                output_dir: self.output_dir.clone(),
                // Ringkasan manifest tidak dipersisten (daftar segmen bisa
                // berubah); yang dari DB cukup untuk menandai barisnya.
                manifest: None,
                kind: dt.kind,
                duration_secs: dt.duration_secs,
                segments_done: 0,
                segments_total: 0,
                cancel_token: None,
                probing_started: false,
                active_worker: None,
                last_db_persist: Instant::now(),
                last_total: dt.downloaded,
                last_time: Instant::now(),
            });
        }
        Ok(())
    }

    fn alloc_worker_id(&mut self) -> u64 {
        let id = self.next_worker_id;
        self.next_worker_id = self.next_worker_id.wrapping_add(1).max(1);
        id
    }
    fn slot_count(&self) -> usize {
        self.tasks.iter().filter(|t| t.occupies_slot()).count()
    }

    /// Jumlah slot terpakai oleh task LAIN. Dipakai `try_start_download`:
    /// task yang baru selesai probe masih tercatat memakai slot probe-nya,
    /// jadi menghitung dirinya sendiri akan memblokir transisinya sendiri
    /// ke Downloading setiap kali slot sedang penuh.
    fn slot_count_excluding(&self, task_id: &str) -> usize {
        self.tasks
            .iter()
            .filter(|t| t.id != task_id && t.occupies_slot())
            .count()
    }

    /// Tambah unduhan yang diketik user sendiri di dialog `[a]`.
    ///
    /// Mengembalikan `false` kalau URL-nya ditolak (skema salah / kepanjangan),
    /// supaya pemanggil bisa membiarkan dialog tetap terbuka dan teks yang
    /// sudah diketik tidak hilang.
    fn add_url(&mut self, url: String) -> bool {
        self.add_url_with_context(url, None, None, None, None, None, UrlSource::Manual)
    }

    /// URL yang sudah ada di antrian dan masih berjalan, beserta alasannya.
    ///
    /// Mode "ambil alih unduhan browser" (ekstensi) mengirim URL **sebelum**
    /// browser membatalkan unduhannya, dan `chrome.downloads.onCreated` bisa
    /// terpanggil lebih dari sekali untuk unduhan yang sama. Tanpa filter ini
    /// satu klik menghasilkan dua task yang berebut nama berkas dan menulis ke
    /// `.part.N` yang sama.
    fn duplicate_reason(&self, url: &str) -> Option<&'static str> {
        let task = self
            .tasks
            .iter()
            .find(|task| task.blocks_duplicate() && task.matches_url(url))?;
        Some(match task.status {
            Status::Probing => "sedang di-probe",
            Status::Queued => "sudah di antrian",
            Status::Downloading => "sedang diunduh",
            Status::Paused => "sedang dijeda (tekan [p] untuk lanjut)",
            Status::Merging => "sedang digabung",
            // Tidak tercapai selama `status_blocks_duplicate` menjadi filter
            // di atas; fallback defensif supaya status baru tidak panic.
            Status::Completed | Status::Error(_) => "sudah selesai",
        })
    }

    /// Tambah unduhan dari sumber mana pun (dialog, clipboard, socket browser).
    ///
    /// `referer` = halaman asal link, `cookie` = sesi login user,
    /// `filename_hint` = nama berkas usulan dari halaman itu, `max_bandwidth` =
    /// batas bitrate yang dipilih user di panel; semuanya hanya dikirim oleh
    /// browser. Cookie dipetakan ke task id di `self.cookies` dan tidak pernah
    /// menyentuh SQLite; hint disimpan di task dan juga tidak dipersisten.
    /// Batas bitrate justru dipersisten — lihat [`DownloadTask::max_bandwidth`].
    ///
    /// Mengembalikan `true` kalau task benar-benar dibuat.
    #[allow(clippy::too_many_arguments)]
    fn add_url_with_context(
        &mut self,
        url: String,
        referer: Option<String>,
        cookie: Option<Cookie>,
        filename_hint: Option<FilenameHint>,
        max_bandwidth: Option<u64>,
        user_agent: Option<String>,
        source: UrlSource,
    ) -> bool {
        // Validasi terpusat untuk SEMUA sumber URL (dialog, clipboard,
        // socket browser). Dialog membatasi ketikan 2048 char, tapi jalur
        // clipboard/socket sebelumnya lolos tanpa batas panjang dan tanpa
        // cek skema di titik ini.
        let url = url.trim().to_string();
        if url.is_empty() {
            if source == UrlSource::Manual {
                self.add_error = Some("URL kosong — tempel atau ketik link http(s)://".into());
            }
            return false;
        }
        if url.len() > 8192 || !(url.starts_with("http://") || url.starts_with("https://")) {
            let reason = if url.len() > 8192 {
                "URL terlalu panjang (maks 8192 byte)"
            } else {
                "URL harus diawali http:// atau https://"
            };
            // Jangan ditelan diam-diam: user menekan Enter / browser mengirim
            // link, dan kalau tidak ada yang muncul di daftar dia perlu tahu
            // alasannya.
            if source == UrlSource::Manual {
                self.add_error = Some(reason.into());
            }
            diag::log(format!(
                "URL ditolak ({}): {}",
                reason,
                ui::truncate(&url, 60)
            ));
            return false;
        }
        if let Some(reason) = self.duplicate_reason(&url) {
            if source_rejects_duplicates(source) {
                diag::log(format!(
                    "URL duplikat dilewati ({}): {}",
                    reason,
                    ui::truncate(&url, 60)
                ));
                return false;
            }
            diag::log(format!(
                "URL sudah ada ({}), tetap ditambahkan atas permintaan user: {}",
                reason,
                ui::truncate(&url, 60)
            ));
        }
        let referer = referer
            .map(|value| value.trim().to_string())
            .filter(|value| value.starts_with("http://") || value.starts_with("https://"));
        // Isi cookie TIDAK pernah dicatat — hanya panjangnya, supaya log
        // diagnostik tidak jadi tempat bocornya sesi login user.
        if let Some(value) = &cookie {
            diag::log(format!(
                "🔑 Cookie {} byte diterima untuk {} (hanya di memori)",
                value.header_value().len(),
                ui::truncate(&url, 40)
            ));
        }
        // Nama berkas usulan dari halaman asal. Dicatat karena nama final
        // unduhan sering berasal dari sini, dan tanpa catatan log `[l]` tidak
        // bisa menjelaskan kenapa nama berkasnya tidak mirip URL-nya.
        if let Some(hint) = &filename_hint {
            diag::log(format!(
                "🏷️  Nama berkas diusulkan halaman: {}",
                ui::truncate(hint.as_str(), 60)
            ));
        }
        // Batas bitrate dicatat di sini, bukan hanya saat master playlist
        // dibaca: untuk berkas tunggal dan media playlist angkanya tidak
        // berpengaruh sama sekali, dan user yang memasang batas berhak tahu
        // bahwa permintaannya diterima walau tidak ada tangga kualitas.
        if let Some(limit) = max_bandwidth {
            diag::log(format!(
                "🎚️  Batas bitrate diminta user: {} kbps",
                limit / 1000
            ));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Local::now().to_rfc3339();
        let db_task = DbTask {
            id: id.clone(),
            url: url.clone(),
            filename: "probing...".to_string(),
            total_size: 0,
            downloaded: 0,
            status: "probing".to_string(),
            num_chunks: self.config.num_chunks,
            accept_ranges: false,
            created_at: now,
            error_msg: String::new(),
            referer: referer.clone().unwrap_or_default(),
            // Jenisnya baru diketahui setelah probe membaca jawaban server;
            // kolomnya diisi default dulu supaya baris DB selalu konsisten.
            kind: "file".into(),
            manifest_url: String::new(),
            duration_secs: 0.0,
            max_bandwidth: max_bandwidth.unwrap_or(0),
        };
        let _ = self.db.insert(&db_task);
        self.tasks.insert(
            0,
            DownloadTask {
                id: id.clone(),
                url: url.clone(),
                resolved_url: None,
                referer,
                filename_hint,
                max_bandwidth,
                user_agent: if self.config.forward_browser_user_agent {
                    if user_agent.is_some() {
                        diag::log("🕵️ Meneruskan User-Agent browser untuk unduhan ini");
                    }
                    user_agent
                } else {
                    None
                },
                filename: "probing...".to_string(),
                total_size: 0,
                downloaded: 0,
                status: Status::Probing,
                num_chunks: self.config.num_chunks,
                accept_ranges: false,
                chunk_progress: vec![],
                chunk_sizes: vec![],
                speed_bps: 0.0,
                output_dir: self.output_dir.clone(),
                manifest: None,
                kind: "file".into(),
                duration_secs: 0.0,
                segments_done: 0,
                segments_total: 0,
                cancel_token: None,
                probing_started: false,
                active_worker: None,
                last_db_persist: Instant::now(),
                last_total: 0,
                last_time: Instant::now(),
            },
        );
        // Cookie dipetakan ke task id di memori saja — tidak ada kolom cookie
        // di SQLite, jadi tidak ada sesi user yang tertulis ke disk.
        if let Some(cookie) = cookie {
            // Yang dicatat hanya panjang dan origin; nilainya tidak pernah.
            diag::log(format!(
                "🔑 Cookie {} byte untuk origin {} diterima (hanya di memori)",
                cookie.header_value().len(),
                cookie.origin()
            ));
            self.cookies.insert(id.clone(), cookie);
        }
        self.selected = 0;

        self.fill_probe_queue();
        true
    }

    fn spawn_probe(&self, job: ProbeJob) {
        let ProbeJob {
            task_id,
            worker_id,
            url,
            referer,
            cookie,
            filename_hint,
            max_bandwidth,
            user_agent,
        } = job;
        let tx = self.event_tx.clone();
        let nc = self.config.num_chunks;
        let limiter = Arc::clone(&self.limiter);
        let client = self.http_client.clone();
        let exit_tx = tx.clone();
        let exit_id = task_id.clone();

        let worker = tokio::spawn(async move {
            let dl = Downloader::with_client(client, nc, limiter);
            // Diikat lebih dulu: enam argumen dalam satu panggilan sudah
            // melewati batas lebar rustfmt, dan memecah panggilan ini menjadi
            // sembilan baris tidak membuatnya lebih mudah dibaca.
            let hint = filename_hint.as_ref();
            let referer = referer.as_deref();
            let cookie = cookie.as_ref();
            let ua = user_agent.as_deref();
            match dl
                .probe(&url, referer, cookie, hint, max_bandwidth, ua)
                .await
            {
                Ok(info) => {
                    tx.send(DownloadEvent::Probed {
                        task_id,
                        info: Box::new(info),
                    })
                    .await
                    .ok();
                }
                Err(e) => {
                    tx.send(DownloadEvent::ProbeFailed {
                        task_id,
                        error: format!("{:#}", e),
                    })
                    .await
                    .ok();
                }
            }
        });
        spawn_exit_guard(worker, exit_tx, exit_id, worker_id);
    }

    /// Spawn probe untuk task Probing yang belum jalan, dengan batas slot max_concurrent.
    /// Mencegah 100 HEAD paralel tanpa batas (K-02).
    fn fill_probe_queue(&mut self) {
        while self.slot_count() < self.config.max_concurrent {
            let Some(idx) = self
                .tasks
                .iter()
                .position(|t| t.status == Status::Probing && !t.probing_started)
            else {
                break;
            };
            self.start_probe(idx);
        }
    }

    fn start_probe(&mut self, idx: usize) {
        let worker_id = self.alloc_worker_id();
        let task = &mut self.tasks[idx];
        task.probing_started = true;
        task.active_worker = Some(worker_id);
        let task_id = task.id.clone();
        let job = ProbeJob {
            worker_id,
            url: task.url.clone(),
            referer: task.referer.clone(),
            cookie: self.cookies.get(&task_id).cloned(),
            filename_hint: task.filename_hint.clone(),
            max_bandwidth: task.max_bandwidth,
            user_agent: task.user_agent.clone(),
            task_id,
        };
        self.spawn_probe(job);
    }

    // ── Ambil alih unduhan browser ──

    /// Terima satu permintaan dari socket browser.
    fn accept_browser_request(&mut self, incoming: server::Incoming) {
        let server::Incoming { request, reply } = incoming;
        let url = request.url.clone();
        // Browser sudah melanjutkan sendiri selagi permintaannya mengantre.
        if reply.as_ref().is_some_and(|reply| reply.is_closed()) {
            return;
        }
        let existing = self
            .tasks
            .iter()
            .find(|task| task.blocks_duplicate() && task.matches_url(&url))
            .map(|task| task.id.clone());
        let added = self.add_url_with_context(
            request.url,
            request.referer,
            request.cookie,
            request.filename_hint,
            request.max_bandwidth,
            request.user_agent,
            UrlSource::Browser,
        );
        let Some(reply) = reply else {
            if added && self.config.notifications {
                notify::notify_browser_url(&url);
            }
            return;
        };
        if !added {
            // Sudah dikerjakan DLM: browser boleh melepasnya. Kecuali task itu
            // sendiri masih menunggu keputusan, karena bisa saja ditolak.
            let verdict = match existing {
                Some(id) if !self.handoffs.contains_key(&id) => Ok(()),
                Some(_) => Err("URL yang sama masih diperiksa".to_string()),
                None => Err("URL ditolak DLM".to_string()),
            };
            let _ = reply.send(verdict);
            return;
        }
        // `add_url_with_context` menaruh task baru di urutan teratas.
        let Some(task) = self.tasks.first() else {
            return;
        };
        let started = task.probing_started;
        self.handoffs.insert(task.id.clone(), reply);
        // Browser sedang menunggu, jadi pemeriksaannya tidak ikut mengantre di
        // belakang unduhan yang berjalan. Unduhannya sendiri tetap mengantre.
        if !started && self.handoffs.len() <= MAX_HANDOFF_PROBES {
            self.start_probe(0);
        }
    }

    /// Jawab browser yang menahan unduhannya untuk task ini.
    ///
    /// Mengembalikan `true` kalau task-nya tetap (atau memang) milik DLM.
    /// `false` berarti browser yang mengunduh dan task-nya sudah dibuang: baik
    /// karena DLM menolak, maupun karena browser terlanjur berhenti menunggu.
    fn settle_handoff(&mut self, task_id: &str, verdict: Result<(), String>) -> bool {
        let Some(reply) = self.handoffs.remove(task_id) else {
            return true;
        };
        let refusal = verdict.as_ref().err().cloned();
        let delivered = reply.send(verdict).is_ok();
        let Some(index) = self.tasks.iter().position(|task| task.id == task_id) else {
            return false;
        };
        let reason = match refusal {
            Some(reason) => reason,
            None if delivered => {
                if self.config.notifications {
                    notify::notify_browser_url(&self.tasks[index].url);
                }
                return true;
            }
            None => "DLM terlalu lama memeriksanya".to_string(),
        };
        diag::log(format!(
            "↩ {} dikembalikan ke browser: {reason}",
            ui::truncate(&self.tasks[index].url, 48)
        ));
        self.forget_task(index);
        false
    }

    /// Buang task dari daftar dan DB. Berkas di disk tidak disentuh.
    fn forget_task(&mut self, index: usize) {
        let task = self.tasks.remove(index);
        let _ = self.db.delete(&task.id);
        self.cookies.remove(&task.id);
        self.task_locks.remove(&task.id);
        if index < self.selected {
            self.selected -= 1;
        }
        self.selected = self.selected.min(self.tasks.len().saturating_sub(1));
    }

    fn retry_selected(&mut self) {
        let Some(task) = self.tasks.get_mut(self.selected) else {
            return;
        };
        if !matches!(task.status, Status::Error(_)) {
            return;
        }

        let task_id = task.id.clone();
        task.status = Status::Probing;
        task.speed_bps = 0.0;
        task.downloaded = 0;
        task.last_time = Instant::now();
        task.last_total = 0;
        task.chunk_progress.clear();
        task.chunk_sizes.clear();
        task.probing_started = false;
        task.active_worker = None;
        // Buang URL hasil redirect lama: probe ulang akan menemukan redirect
        // baru (URL lama bisa bertoken dan sudah kedaluwarsa).
        task.resolved_url = None;
        let _ = self.db.update_status(&task_id, "probing");

        // Re-probe in case the URL metadata changed or the previous failure
        // happened before a usable filename/size was discovered. Existing part
        // files are retained so the downloader can resume a compatible partial.
        self.fill_probe_queue();
    }

    fn try_start_download(&mut self, task_id: &str) {
        // Jangan hitung task ini sendiri: task yang baru selesai probe
        // masih memegang slot probe-nya, dan slot itulah yang akan berubah
        // jadi slot download.
        if self.slot_count_excluding(task_id) >= self.config.max_concurrent {
            if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                if matches!(task.status, Status::Probing | Status::Paused) {
                    task.status = Status::Queued;
                    task.probing_started = false;
                    task.active_worker = None;
                    let _ = self.db.update_status(task_id, "queued");
                }
            }
            return;
        }
        let Some(idx) = self.tasks.iter().position(|t| t.id == task_id) else {
            return;
        };
        if !matches!(
            self.tasks[idx].status,
            Status::Probing | Status::Queued | Status::Paused
        ) {
            return;
        }

        // Stream dari sesi sebelumnya: baca ulang manifest-nya dulu. `Probed`
        // akan kembali ke fungsi ini dengan ringkasan yang sudah terisi, dan
        // segmen yang sudah ada di disk tetap dipakai.
        if self.tasks[idx].needs_stream_probe() {
            let task = &mut self.tasks[idx];
            task.status = Status::Probing;
            task.probing_started = false;
            task.active_worker = None;
            let _ = self.db.update_status(task_id, "probing");
            self.fill_probe_queue();
            return;
        }

        // Stream yang jelas tidak bisa diunduh (DASH, metode kunci yang tidak
        // bisa dibuka DLM, audio di playlist terpisah) ditolak DI SINI, bukan
        // dari worker: worker akan mengulang kegagalan yang sama beberapa kali
        // lewat retry otomatis, dan pesannya perlu menyebut apa yang terdeteksi
        // beserta durasinya.
        let blocked = self.tasks[idx].manifest.as_ref().and_then(|summary| {
            let reason = summary.blocker()?;
            Some(format!(
                "{} ({} segmen, durasi {}): {}",
                summary.kind.label(),
                summary.segment_count,
                format_duration(summary.duration_secs),
                reason
            ))
        });
        if let Some(message) = blocked {
            let task = &mut self.tasks[idx];
            task.status = Status::Error(message.clone());
            task.cancel_token = None;
            task.probing_started = false;
            task.active_worker = None;
            // Pesannya dipersisten: setelah restart user masih bisa melihat
            // KENAPA stream ini tidak diunduh, bukan hanya status "error".
            let _ = self.db.update_error(task_id, &message);
            diag::log(format!("⚠ {}", ui::truncate(&message, 110)));
            // Tidak memanggil `fill_queue` di sini: fungsi ini dipanggil DARI
            // `fill_queue`, jadi memanggilnya balik berarti rekursi sedalam
            // jumlah antrian. Status task sudah bukan Queued, jadi putaran
            // loop pemanggil akan lanjut ke task berikutnya dengan sendirinya.
            return;
        }

        let worker_id = self.alloc_worker_id();
        let cookie = self.cookies.get(task_id).cloned();
        let task = &mut self.tasks[idx];
        let info = FileInfo {
            // Pakai URL final hasil redirect kalau sudah diketahui: semua
            // chunk meminta URL yang sama tanpa mengikuti redirect ulang.
            url: task.request_url().to_string(),
            filename: task.filename.clone(),
            total_size: task.total_size,
            accept_ranges: task.accept_ranges,
            filename_from_content_disposition: false,
            filename_from_url_query: false,
            referer: task.referer.clone(),
            cookie,
            user_agent: task.user_agent.clone(),
            // Untuk stream: worker memakai ini sebagai penanda bahwa URL-nya
            // playlist, dan membaca ulang daftar segmennya sendiri.
            manifest: task.manifest.clone(),
        };
        let cancel = CancellationToken::new();
        task.cancel_token = Some(cancel.clone());
        task.status = Status::Downloading;
        task.probing_started = false;
        task.active_worker = Some(worker_id);
        task.last_time = Instant::now();
        task.last_total = task.downloaded;
        task.last_db_persist = Instant::now();
        let _ = self.db.update_status(task_id, "downloading");

        let tx = self.event_tx.clone();
        let output_dir = task.output_dir.clone();
        let tid = task_id.to_string();
        let nc = task.num_chunks;
        let limiter = Arc::clone(&self.limiter);
        let client = self.http_client.clone();
        let task_lock = Arc::clone(
            self.task_locks
                .entry(tid.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        );
        let exit_tx = tx.clone();
        let exit_id = tid.clone();

        let worker = tokio::spawn(async move {
            // Tunggu worker sebelumnya selesai meng-flush/menutup `.dlm-part`
            // sebelum membuka berkas yang sama sesudah pause→resume cepat.
            let _task_guard = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                guard = task_lock.lock_owned() => guard,
            };
            if cancel.is_cancelled() {
                return;
            }
            let dl = Downloader::with_client(client, nc, limiter);

            // ★ Retry otomatis tingkat-task untuk kegagalan sementara (sesudah
            // retry mandiri per-chunk/segmen habis). Downloader selalu
            // melanjutkan dari part file di disk, jadi byte yang sudah diterima
            // tidak diunduh ulang.
            let mut attempt = 0u32;
            loop {
                match dl
                    .download(&info, &output_dir, &tid, tx.clone(), cancel.clone())
                    .await
                {
                    Ok(()) => break,
                    Err(e) => {
                        // Pause/hapus dari user: worker sudah mengirim Paused,
                        // jangan dianggap kegagalan.
                        if cancel.is_cancelled() {
                            break;
                        }
                        attempt += 1;
                        if attempt >= MAX_DOWNLOAD_RETRIES || !is_transient_error(&e) {
                            tx.send(DownloadEvent::Error {
                                task_id: tid,
                                msg: format!("{:#}", e),
                            })
                            .await
                            .ok();
                            break;
                        }
                        let wait = retry_after_of(&e)
                            .unwrap_or_else(|| Duration::from_secs(2u64.pow(attempt).min(16)));
                        let detail = format!("{:#}", e);
                        diag::log(format!(
                            "{}: {detail} — retry {}/{} dalam {}s",
                            ui::truncate(&info.filename, 24),
                            attempt,
                            MAX_DOWNLOAD_RETRIES - 1,
                            wait.as_secs()
                        ));
                        // Tidur yang bisa dibatalkan: user tetap bisa pause
                        // saat sedang menunggu backoff.
                        tokio::select! {
                            _ = tokio::time::sleep(wait) => {}
                            _ = cancel.cancelled() => break,
                        }
                    }
                }
            }
        });
        spawn_exit_guard(worker, exit_tx, exit_id, worker_id);
    }

    fn fill_queue(&mut self) {
        // Coba mulai probe dulu (probe juga pakai slot), baru download antrian
        self.fill_probe_queue();
        while self.slot_count() < self.config.max_concurrent {
            let next = self
                .tasks
                .iter()
                .find(|t| t.status == Status::Queued)
                .map(|t| t.id.clone());
            match next {
                Some(id) => self.try_start_download(&id),
                None => break,
            }
        }
    }

    // ── Main Loop ──

    pub async fn run(&mut self) -> Result<()> {
        // Dipulihkan saat `screen` dijatuhkan, lewat jalan keluar mana pun.
        let screen = Screen::enter()?;
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
        terminal.clear()?;

        // Recover probes interrupted by restart — pakai fill_probe_queue agar tidak burst 100 HEAD
        for task in &mut self.tasks {
            if task.status == Status::Probing {
                task.probing_started = false;
            }
        }
        self.fill_probe_queue();

        // Hanya Queued yang otomatis dilanjutkan saat startup (ini termasuk
        // unduhan yang crash di tengah jalan — `from_db` memetakannya ke
        // Queued). Task Paused TIDAK ikut dimulai: user mem-pause secara
        // sengaja, dan restart aplikasi tidak boleh diam-diam
        // melanjutkannya (versi lama memulai Paused juga, bahkan
        // mengubahnya jadi Queued kalau slot penuh).
        let ids: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| t.status == Status::Queued)
            .map(|t| t.id.clone())
            .collect();
        for id in ids {
            self.try_start_download(&id);
        }

        // Error dari terminal tidak langsung dikembalikan: progress, worker,
        // dan socket di bawah tetap harus dibereskan.
        let outcome = self.event_loop(&mut terminal);

        // Unduhan yang belum diputuskan masih milik browser. Kalau disimpan,
        // DLM akan mengunduhnya juga begitu dibuka lagi.
        let undecided: Vec<String> = self.handoffs.drain().map(|(id, _)| id).collect();
        for id in undecided {
            if let Some(index) = self.tasks.iter().position(|task| task.id == id) {
                self.forget_task(index);
            }
        }

        for task in &self.tasks {
            // Simpan progress terakhir sebelum keluar, supaya angka
            // `downloaded` di DB tidak tertinggal dari yang sebenarnya
            // sudah tertulis di part file.
            let _ = self
                .db
                .update_progress(&task.id, task.downloaded, task.total_size);
            if let Some(token) = &task.cancel_token {
                token.cancel();
            }
        }

        // Kembalikan terminal dulu agar pengguna tidak tertahan di raw mode
        // selagi worker aktif menyelesaikan flush terakhir `PwritePipe`.
        drop(terminal);
        drop(screen);

        let locks: Vec<Arc<tokio::sync::Mutex<()>>> = self.task_locks.values().cloned().collect();
        wait_for_workers_flush(locks, Duration::from_secs(2)).await;

        // ★ Cleanup socket — hanya hapus jika discovery masih milik kita (hindari hapus instance lain)
        if let Some(our_path) = &self.socket_path {
            let disc_path = dirs::config_dir().map(|c| c.join("dlm").join("socket.path"));
            let should_remove = disc_path
                .as_ref()
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|s| s.trim() == our_path.to_string_lossy().as_ref())
                .unwrap_or(false);
            // Jika tidak ada discovery file (mis. bind gagal), tetap coba hapus socket kita
            let no_disc = disc_path.as_ref().map(|p| !p.exists()).unwrap_or(true);
            if should_remove || no_disc {
                let _ = std::fs::remove_file(our_path);
                if let Some(dp) = disc_path {
                    let _ = std::fs::remove_file(dp);
                }
            } else {
                diag::log("Socket discovery milik instance lain, tidak dihapus");
            }
        }

        if outcome.is_ok() {
            // Bukan `println!`, yang panic kalau terminalnya sudah ditutup.
            let _ = writeln!(
                io::stdout(),
                "👋 DLM ditutup. {} download tersimpan.",
                self.tasks.len()
            );
        }
        outcome
    }

    fn event_loop(&mut self, terminal: &mut Terminal<CrosstermBackend<io::Stdout>>) -> Result<()> {
        loop {
            terminal.draw(|f| ui::draw(f, self))?;

            if event::poll(Duration::from_millis(30))? {
                match event::read()? {
                    CrosstermEvent::Key(key) => self.handle_key(key),
                    CrosstermEvent::Paste(text) => self.handle_paste(text),
                    _ => {}
                }
            }

            // Clipboard
            while let Ok(url) = self.clipboard_rx.try_recv() {
                if self.config.clipboard_monitor {
                    // Auto-add itu opt-in: menyalin link tidak boleh diam-diam
                    // memicu download. Tanpa flag ini, user cukup tekan [a]
                    // lalu paste.
                    if self.config.clipboard_auto_add {
                        if self.add_url_with_context(
                            url.clone(),
                            None,
                            None,
                            None,
                            None,
                            None,
                            UrlSource::Clipboard,
                        ) && self.config.notifications
                        {
                            notify::notify_clipboard_url(&url);
                        }
                    } else if self.config.notifications {
                        notify::notify_clipboard_url(&url);
                    }
                }
            }

            // ★ Socket (browser extension)
            while let Ok(incoming) = self.socket_rx.try_recv() {
                self.accept_browser_request(incoming);
            }

            // Download events
            while let Ok(ev) = self.event_rx.try_recv() {
                self.handle_event(ev);
            }
            // Hitung ulang speed SETIAP putaran, bukan hanya saat ada event:
            // kalau koneksi macet total (tidak ada ChunkProgress masuk),
            // speed versi lama membeku di nilai terakhir selamanya dan ETA
            // terlihat sehat padahal unduhan sudah mati.
            for task in &mut self.tasks {
                if task.status.is_active() {
                    task.recalculate_speed();
                }
            }

            if self.should_quit {
                return Ok(());
            }
        }
    }

    // ── Keys ──

    fn handle_key(&mut self, key: KeyEvent) {
        if self.show_add_dialog {
            self.handle_add_dialog_key(key);
            return;
        }
        if self.show_delete_confirm {
            self.handle_delete_confirm_key(key);
            return;
        }
        if self.show_clear_completed_confirm {
            self.handle_clear_completed_confirm_key(key);
            return;
        }
        if self.show_config_info {
            self.show_config_info = false;
            return;
        }
        if self.show_stats {
            self.show_stats = false;
            return;
        } // ★ any key closes
        if self.show_log {
            self.show_log = false;
            return;
        } // ★ any key closes

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.tasks.is_empty() && self.selected < self.tasks.len() - 1 {
                    self.selected += 1;
                }
            }
            KeyCode::Char('a') => {
                self.show_add_dialog = true;
                self.url_input.clear();
                self.url_cursor = 0;
                self.add_error = None;
            }
            KeyCode::Char('p') => {
                let mut paused_now = false;
                let mut resume_id = None;
                if let Some(task) = self.tasks.get_mut(self.selected) {
                    match &task.status {
                        Status::Downloading => {
                            if let Some(token) = &task.cancel_token {
                                token.cancel();
                            }
                            task.status = Status::Paused;
                            task.speed_bps = 0.0;
                            task.cancel_token = None;
                            task.active_worker = None;
                            let _ = self.db.update_status(&task.id, "paused");
                            let _ =
                                self.db
                                    .update_progress(&task.id, task.downloaded, task.total_size);
                            paused_now = true;
                        }
                        Status::Paused | Status::Queued => {
                            resume_id = Some(task.id.clone());
                        }
                        _ => {}
                    }
                }
                if let Some(id) = resume_id {
                    self.try_start_download(&id);
                }
                if paused_now {
                    // Slot baru saja bebas: langsung mulai antrian
                    // berikutnya. Versi lama menunggu event Paused dari
                    // worker — yang baru sadar ada cancel saat chunk
                    // berikutnya tiba, jadi slot bisa menganggur lama
                    // kalau koneksi sedang macet.
                    self.fill_queue();
                }
            }
            KeyCode::Char('r') | KeyCode::Char('R') => self.retry_selected(),
            KeyCode::Char('d') => {
                if !self.tasks.is_empty() {
                    self.show_delete_confirm = true;
                }
            }
            KeyCode::Char('c') | KeyCode::Char('C') => {
                if self
                    .tasks
                    .iter()
                    .any(|task| task.status == Status::Completed)
                {
                    self.show_clear_completed_confirm = true;
                }
            }
            KeyCode::Char('i') => {
                self.show_config_info = true;
            }
            KeyCode::Char('s') => {
                // ★ Stats
                self.stats = self.db.get_stats().unwrap_or_default();
                self.show_stats = true;
            }
            KeyCode::Char('l') | KeyCode::Char('L') => {
                // ★ Log diagnostik: pengganti eprintln yang dulu mengotori
                // layar TUI (mis. "wl-paste tidak ditemukan", retry unduhan).
                self.show_log = true;
            }
            _ => {}
        }
    }

    fn handle_add_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.close_add_dialog(),
            KeyCode::Enter => {
                let url = self.url_input.trim().to_string();
                // Validasi (dan pencatatan penolakan) dilakukan add_url. Hanya
                // tutup dialog kalau URL diterima — kalau salah ketik (mis.
                // lupa https://), biarkan terbuka supaya user tidak harus
                // mengetik ulang dari nol.
                if self.add_url(url) {
                    self.close_add_dialog();
                }
            }
            KeyCode::Backspace => {
                self.add_error = None;
                if self.url_cursor > 0 {
                    let index = cursor_byte_index(&self.url_input, self.url_cursor - 1);
                    self.url_input.remove(index);
                    self.url_cursor -= 1;
                }
            }
            KeyCode::Delete => {
                self.add_error = None;
                if self.url_cursor < self.url_input.chars().count() {
                    let index = cursor_byte_index(&self.url_input, self.url_cursor);
                    self.url_input.remove(index);
                }
            }
            KeyCode::Left => self.url_cursor = self.url_cursor.saturating_sub(1),
            KeyCode::Right => {
                self.url_cursor = (self.url_cursor + 1).min(self.url_input.chars().count())
            }
            KeyCode::Home => self.url_cursor = 0,
            KeyCode::End => self.url_cursor = self.url_input.chars().count(),
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                // Ctrl+U: kosongkan input (kebiasaan readline).
                self.url_input.clear();
                self.url_cursor = 0;
                self.add_error = None;
            }
            KeyCode::Char(c)
                if !c.is_control()
                // Batasi panjang agar paste raksasa tidak OOM (S-03)
                && self.url_input.len() < MAX_URL_INPUT =>
            {
                self.add_error = None;
                let index = cursor_byte_index(&self.url_input, self.url_cursor);
                self.url_input.insert(index, c);
                self.url_cursor += 1;
            }
            _ => {}
        }
    }

    fn close_add_dialog(&mut self) {
        self.show_add_dialog = false;
        self.url_input.clear();
        self.url_cursor = 0;
        self.add_error = None;
    }

    /// Sisipkan teks hasil paste pada posisi kursor.
    ///
    /// Clipboard sering berisi lebih dari sekadar URL (newline, spasi, teks
    /// pengantar dari "Copy link address" beberapa situs). Diambil token
    /// pertama yang memang terlihat seperti URL; panjangnya tetap dibatasi
    /// `MAX_URL_INPUT` dan pemotongannya tidak pernah memutus karakter UTF-8.
    fn handle_paste(&mut self, text: String) {
        if !self.show_add_dialog {
            return;
        }
        self.add_error = None;
        let candidate = text
            .split_whitespace()
            .find(|part| part.starts_with("http://") || part.starts_with("https://"))
            .or_else(|| text.split_whitespace().next())
            .unwrap_or("");
        let room = MAX_URL_INPUT.saturating_sub(self.url_input.len());
        let mut take = candidate.len().min(room);
        while take > 0 && !candidate.is_char_boundary(take) {
            take -= 1;
        }
        if take == 0 {
            return;
        }
        let index = cursor_byte_index(&self.url_input, self.url_cursor);
        self.url_input.insert_str(index, &candidate[..take]);
        self.url_cursor += candidate[..take].chars().count();
    }

    fn handle_delete_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.delete_selected();
                self.show_delete_confirm = false;
            }
            _ => {
                self.show_delete_confirm = false;
            }
        }
    }

    fn delete_selected(&mut self) {
        if self.selected >= self.tasks.len() {
            return;
        }
        let task = &self.tasks[self.selected];
        if let Some(token) = &task.cancel_token {
            token.cancel();
        }
        let output_path = task.output_dir.join(&task.filename);
        // Probing pertama belum punya nama, jadi belum punya sisa berkas. Probe
        // ulang (retry, atau stream sesudah restart) sudah punya keduanya.
        if task.status != Status::Probing || task.has_real_filename() {
            remove_part_files(&output_path);
        }
        // Berkas bernama sama tanpa akhiran `.dlm-part` TIDAK dihapus: DLM baru
        // menulis nama itu lewat rename sesudah isinya utuh, jadi kalau task
        // ini belum selesai, berkas itu milik unduhan lain atau milik user.
        let _ = self.db.delete(&task.id);
        // Browser yang masih menunggu keputusan melanjutkan unduhannya sendiri.
        self.handoffs.remove(&task.id);
        self.cookies.remove(&task.id);
        self.task_locks.remove(&task.id);
        // Worker mungkin masih hidup sesaat; catat pathnya supaya event
        // terminalnya bisa membersihkan part file / segmen yang dibuat ulang.
        if task.status != Status::Completed && task.status != Status::Probing {
            const MAX_PENDING_CLEANUP: usize = 64;
            self.removed_paths.push(RemovedTask {
                id: task.id.clone(),
                path: output_path,
            });
            if self.removed_paths.len() > MAX_PENDING_CLEANUP {
                self.removed_paths.remove(0);
            }
        }
        self.tasks.remove(self.selected);
        if self.selected >= self.tasks.len() && self.selected > 0 {
            self.selected -= 1;
        }
        // Task yang dihapus bisa saja sedang memegang slot: isi slotnya
        // dengan antrian berikutnya sekarang juga, jangan tunggu event
        // lain yang mungkin tidak pernah datang.
        self.fill_queue();
    }

    fn handle_clear_completed_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => self.clear_completed(),
            _ => {}
        }
        self.show_clear_completed_confirm = false;
    }

    fn clear_completed(&mut self) {
        let completed_ids: Vec<String> = self
            .tasks
            .iter()
            .filter(|task| task.status == Status::Completed)
            .map(|task| task.id.clone())
            .collect();
        if completed_ids.is_empty() {
            return;
        }

        let removed_before_selection = self
            .tasks
            .iter()
            .take(self.selected)
            .filter(|task| task.status == Status::Completed)
            .count();
        for id in completed_ids {
            let _ = self.db.delete(&id);
            self.cookies.remove(&id);
            self.task_locks.remove(&id);
        }

        // Clear completed entries from the manager only. Keep the actual
        // downloaded files on disk, just like deleting one completed entry.
        self.tasks.retain(|task| task.status != Status::Completed);
        self.selected = self
            .selected
            .saturating_sub(removed_before_selection)
            .min(self.tasks.len().saturating_sub(1));
    }

    // ── Events (same logic as v0.5, abbreviated) ──

    /// Bersihkan part file (dan direktori segmen HLS) milik task yang sudah
    /// dihapus user, ketika event terminal dari worker-nya akhirnya datang.
    ///
    /// Tanpa ini, menghapus unduhan yang sedang berjalan bisa meninggalkan
    /// `.part.N` atau `.<nama>.segments/` yatim: chunk/segmen yang belum sempat
    /// mulai membuat berkas baru sesudah `delete_selected` menyapu yang lama.
    fn cleanup_removed_task(&mut self, event: &DownloadEvent) {
        let task_id = match event {
            DownloadEvent::Paused { task_id }
            | DownloadEvent::Completed { task_id }
            | DownloadEvent::Error { task_id, .. }
            | DownloadEvent::WorkerExited { task_id, .. } => task_id,
            _ => return,
        };
        if self.tasks.iter().any(|task| task.id == task_id.as_str()) {
            return;
        }
        if let Some(index) = self
            .removed_paths
            .iter()
            .position(|removed| removed.id == task_id.as_str())
        {
            let removed = self.removed_paths.remove(index);
            remove_part_files(&removed.path);
            // File final TIDAK disentuh: kalau task sempat selesai sebelum
            // pembatalan terbaca, berkasnya utuh dan user tetap memilikinya.
            diag::log(format!(
                "🧹 Sisa part file dibersihkan untuk task yang dihapus: {}",
                ui::truncate(&removed.path.display().to_string(), 60)
            ));
        }
    }

    fn handle_event(&mut self, event: DownloadEvent) {
        self.cleanup_removed_task(&event);
        match event {
            DownloadEvent::Probed { task_id, info } => {
                let info = *info;
                let was_stream = self.tasks.iter().any(|t| t.id == task_id && t.is_stream());
                if was_stream && info.manifest.is_none() {
                    // Token kedaluwarsa atau sesi login habis: server membalas
                    // halaman biasa, bukan playlist. Menyimpannya sebagai video
                    // menghasilkan berkas palsu yang tampak selesai.
                    self.handle_event(DownloadEvent::ProbeFailed {
                        task_id,
                        error: STREAM_LOST_MSG.to_string(),
                    });
                    return;
                }
                if let Some(idx) = self.tasks.iter().position(|t| t.id == task_id) {
                    // Nama dari server atau query URL didahulukan.
                    // Jika tidak tersedia, pertahankan nama yang sudah ada saat retry.
                    let own_name = self.tasks[idx].filename.clone();
                    let has_own_name = self.tasks[idx].has_real_filename();
                    // Direktori segmen diturunkan dari nama berkas. Nama stream
                    // yang berganti saat probe ulang membuat segmen lama yatim
                    // dan unduhannya mulai dari nol.
                    let keeps_name = was_stream && has_own_name;
                    let candidate = if !keeps_name
                        && (info.filename_from_content_disposition
                            || info.filename_from_url_query
                            || !has_own_name)
                    {
                        info.filename.clone()
                    } else {
                        own_name.clone()
                    };

                    // Cegah tabrakan nama: dua unduhan dengan nama file sama
                    // akan berbagi part file `.part.N` dan saling menimpa
                    // hasil akhir. Nama yang sudah dimiliki task ini sendiri
                    // (kasus retry/resume, part file-nya sudah di disk)
                    // tidak diganti selama tidak ada task lain yang
                    // memakainya juga.
                    let used_by_other = self
                        .tasks
                        .iter()
                        .enumerate()
                        .any(|(i, t)| i != idx && t.filename == candidate);
                    let owns_name =
                        candidate == own_name && own_name != "probing..." && !used_by_other;
                    let filename = if owns_name {
                        candidate
                    } else {
                        unique_filename(&candidate, |name| {
                            let target = self.output_dir.join(name);
                            self.tasks
                                .iter()
                                .enumerate()
                                .any(|(i, t)| i != idx && t.filename == name)
                                || target.exists()
                                || unified_part_path(&target).exists()
                                || part_file_path(&target, 0).exists()
                        })
                    };

                    let request_url = info.url.clone();
                    let manifest = info.manifest.clone();
                    let task = &mut self.tasks[idx];
                    task.filename = filename.clone();
                    task.total_size = info.total_size;
                    task.accept_ranges = info.accept_ranges;
                    task.probing_started = false;
                    task.active_worker = None;
                    // Simpan URL final hasil redirect (kalau berbeda) supaya
                    // tiap chunk tidak mengikuti redirect ulang sendiri-sendiri.
                    task.resolved_url = if request_url != task.url {
                        Some(request_url)
                    } else {
                        None
                    };
                    let _ = self.db.update_info(
                        &task_id,
                        &filename,
                        info.total_size,
                        info.accept_ranges,
                    );
                    if let Some(summary) = &manifest {
                        // URL ini ternyata stream, bukan berkas tunggal. Jenis
                        // dan durasi ikut dipersisten supaya setelah restart
                        // barisnya masih tertanda sebelum probe ulang selesai;
                        // cookie tetap tidak pernah menyentuh DB.
                        task.kind = summary.kind.db_value().to_string();
                        task.duration_secs = summary.duration_secs;
                        task.segments_total = summary.segment_count;
                        task.segments_done = 0;
                        let _ = self.db.update_stream(
                            &task_id,
                            summary.kind.db_value(),
                            &summary.playlist_url,
                            summary.duration_secs,
                        );
                        let blocker = summary.blocker();
                        diag::log(format!(
                            "🎬 {} {} — {}",
                            summary.kind.label(),
                            ui::truncate(&filename, 28),
                            summary.detail
                        ));
                        if let Some(reason) = blocker {
                            // Ditandai sekarang, bukan saat worker mencobanya:
                            // alasan penolakan adalah sifat manifest-nya, dan
                            // user berhak melihatnya sebelum slot unduhan
                            // terpakai untuk sesuatu yang tidak akan berhasil.
                            diag::log(format!("⚠ {reason}"));
                        }
                    }
                    task.manifest = manifest;
                }
                let refusal = self
                    .tasks
                    .iter()
                    .find(|t| t.id == task_id)
                    .and_then(|t| t.manifest.as_ref())
                    .and_then(|summary| summary.blocker());
                if self.settle_handoff(&task_id, refusal.map_or(Ok(()), Err)) {
                    self.try_start_download(&task_id);
                }
                self.fill_queue();
            }
            DownloadEvent::ProbeFailed { task_id, error } => {
                self.settle_handoff(&task_id, Err(error.clone()));
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.status = Status::Error(error.clone());
                    task.probing_started = false;
                    task.active_worker = None;
                    // Pesannya ikut dipersisten: setelah restart user masih
                    // bisa melihat KENAPA unduhan ini gagal.
                    let _ = self.db.update_error(&task_id, &error);
                }
                self.fill_queue();
            }
            DownloadEvent::Started {
                task_id,
                num_chunks,
            } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    // Jaga-jaga dari event rusak: 0 akan jadi div-by-zero di bawah.
                    let num_chunks = num_chunks.max(1);
                    // Untuk stream angka 1 hanya ukuran vektor progress.
                    // Menyimpannya sebagai rencana membuat unduhan yang dijeda
                    // lalu dilanjutkan turun ke satu koneksi.
                    let stream = task.is_stream();
                    if !stream {
                        task.num_chunks = num_chunks;
                    }
                    let cs = task.total_size / num_chunks as u64;
                    task.chunk_sizes = (0..num_chunks)
                        .map(|i| {
                            if i == num_chunks - 1 {
                                task.total_size - cs * (num_chunks - 1) as u64
                            } else {
                                cs
                            }
                        })
                        .collect();

                    // Seed chunk_progress dari part file yang benar-benar ada
                    // di disk. Versi lama menolkan vec ini, dan karena
                    // `downloaded` = jumlah chunk_progress, progress bar
                    // sempat ANJLOK ke ~1/n lalu naik lagi setiap kali
                    // unduhan di-resume atau di-retry.
                    let output_path = task.output_dir.join(&task.filename);
                    task.chunk_progress =
                        seed_chunk_progress_sync(&output_path, task.total_size, num_chunks);
                    task.downloaded = task.chunk_progress.iter().sum();

                    // Simpan rencana chunk yang benar-benar dipakai, supaya
                    // setelah restart part file lama masih bisa di-resume.
                    if !stream {
                        let _ = self
                            .db
                            .update_chunks(&task_id, num_chunks, task.accept_ranges);
                    }
                }
            }
            DownloadEvent::ChunkProgress {
                task_id,
                chunk_index,
                downloaded,
            } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    // Abaikan event terlambat dari worker lama sesudah pause/selesai/error.
                    if !task.status.is_active() {
                        return;
                    }
                    if chunk_index < task.chunk_progress.len() {
                        task.chunk_progress[chunk_index] = downloaded;
                    }
                    task.downloaded = task.chunk_progress.iter().sum();
                    // Throttle berbasis WAKTU. Heuristik modulo lama
                    // (`downloaded % 1MB < 64KB`) tidak bisa diprediksi:
                    // dengan ukuran chunk jaringan tertentu ia menulis ke
                    // SQLite hampir di setiap event, dengan ukuran lain bisa
                    // tidak menulis sama sekali selama bermegabyte-megabyte.
                    if task.last_db_persist.elapsed() >= Duration::from_secs(1) {
                        task.last_db_persist = Instant::now();
                        let _ = self
                            .db
                            .update_progress(&task_id, task.downloaded, task.total_size);
                    }
                }
            }
            DownloadEvent::StreamProgress {
                task_id,
                total_bytes,
                segments_done,
                segments_total,
            } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.segments_done = segments_done;
                    task.segments_total = segments_total;
                    // Ukuran total stream adalah PERKIRAAN dari rata-rata segmen
                    // (playlist tidak pernah menyebut byte). `max(downloaded)`
                    // menjaga progress bar tidak pernah bergerak mundur saat
                    // perkiraannya dikoreksi turun, dan 0 berarti "belum ada
                    // dasar memperkirakan" — total lama dibiarkan supaya tampilan
                    // tidak berkedip ke `--` di awal unduhan.
                    if total_bytes > 0 {
                        task.total_size = total_bytes.max(task.downloaded);
                    }
                }
            }
            DownloadEvent::Merging { task_id } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.status = Status::Merging;
                    task.speed_bps = 0.0;
                }
            }
            DownloadEvent::Completed { task_id } => {
                let mut fn_ = String::new();
                let mut sz = String::new();
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.status = Status::Completed;
                    task.speed_bps = 0.0;
                    task.cancel_token = None;
                    task.active_worker = None;
                    if task.total_size > 0 {
                        task.downloaded = task.total_size;
                    } else {
                        // Ukuran file memang tidak pernah diketahui (server
                        // tanpa Content-Length): jangan paksa `downloaded`
                        // jadi 0 — catat ukuran aktualnya sebagai total.
                        task.total_size = task.downloaded;
                    }
                    fn_ = task.filename.clone();
                    sz = format_bytes(task.downloaded);
                    let _ = self.db.update_status(&task_id, "completed");
                    let _ = self
                        .db
                        .update_progress(&task_id, task.downloaded, task.total_size);
                }
                // Sesi login tidak dibutuhkan lagi setelah berkasnya utuh.
                // Membuangnya di sini membatasi berapa lama cookie hidup di
                // memori. (Task `Error` sengaja TIDAK dibuang: [r] perlu
                // cookie yang sama untuk mencoba ulang situs ber-login.)
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.user_agent = None;
                }
                self.cookies.remove(&task_id);
                self.task_locks.remove(&task_id);
                if self.config.notifications && !fn_.is_empty() {
                    notify::notify_download_complete(&fn_, &sz);
                }
                self.fill_queue();
            }
            DownloadEvent::Paused { task_id } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    // Pembatalan worker hanya datang dari [p] (yang sudah
                    // mengubah status ke Paused secara sinkron). Jika user
                    // langsung menekan [p] lagi untuk resume sebelum worker
                    // lama selesai keluar, event Paused terlambat dari worker
                    // lama TIDAK boleh mengembalikan worker baru ke Paused.
                    if task.status == Status::Paused {
                        let _ = self
                            .db
                            .update_progress(&task_id, task.downloaded, task.total_size);
                    }
                }
                self.fill_queue();
            }
            DownloadEvent::Error { task_id, msg } => {
                let mut fn_ = String::new();
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    if task.status != Status::Paused {
                        fn_ = task.filename.clone();
                        task.status = Status::Error(msg.clone());
                        task.speed_bps = 0.0;
                        task.cancel_token = None;
                        task.active_worker = None;
                        // Pesan error ikut dipersisten (dulu hanya status
                        // 'error', jadi setelah restart semua kegagalan tampil
                        // sebagai "Previous error" tanpa penjelasan).
                        let _ = self.db.update_error(&task_id, &msg);
                        let _ = self
                            .db
                            .update_progress(&task_id, task.downloaded, task.total_size);
                    }
                }
                if self.config.notifications && !fn_.is_empty() {
                    notify::notify_download_error(&fn_, &msg);
                }
                self.fill_queue();
            }
            DownloadEvent::WorkerExited { task_id, worker_id } => {
                // Worker sudah selesai. Hanya tandai error jika yang keluar
                // adalah worker yang MASIH aktif memegang task ini
                // (`expects_worker_exit`). Event keluar terlambat milik probe
                // yang baru selesai normal — atau worker lama yang tadi
                // dijeda — membawa `worker_id` lama sehingga dilewati tanpa
                // mengganggu unduhan yang sedang berjalan.
                let stale = self
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == task_id && t.expects_worker_exit(worker_id))
                    .map(|task| {
                        task.status = Status::Error(WORKER_EXITED_MSG.to_string());
                        task.speed_bps = 0.0;
                        task.cancel_token = None;
                        task.probing_started = false;
                        task.active_worker = None;
                        task.filename.clone()
                    });
                let stale =
                    stale.filter(|_| self.settle_handoff(&task_id, Err(WORKER_EXITED_MSG.into())));
                if let Some(filename) = stale {
                    // update_error juga menyetel status='error' di DB, sama
                    // seperti arm ProbeFailed — jadi setelah restart penyebabnya
                    // masih terbaca, bukan "Previous error" kosong.
                    let _ = self.db.update_error(&task_id, WORKER_EXITED_MSG);
                    diag::log(format!(
                        "{}: {WORKER_EXITED_MSG}",
                        ui::truncate(&filename, 24)
                    ));
                    if self.config.notifications {
                        notify::notify_download_error(&filename, WORKER_EXITED_MSG);
                    }
                }
                self.fill_queue();
            }
        }
    }
}

/// Permintaan ambil-alih yang boleh diperiksa di luar jatah `max_concurrent`.
///
/// Dibatasi supaya halaman yang memicu puluhan unduhan sekaligus tidak berubah
/// menjadi puluhan request serentak; sisanya menunggu slot seperti biasa.
const MAX_HANDOFF_PROBES: usize = 8;

/// Pesan untuk task yang worker-nya berhenti tanpa mengirim hasil apa pun.
const WORKER_EXITED_MSG: &str = "Worker berhenti tanpa hasil (kemungkinan crash internal)";

/// Pesan untuk stream yang URL-nya tidak lagi membalas playlist.
const STREAM_LOST_MSG: &str = "Server tidak lagi mengirim playlist HLS (token atau sesi login \
     mungkin kedaluwarsa); kirim ulang videonya dari browser";

/// Awasi sebuah worker dan kirim `WorkerExited` begitu ia selesai — normal
/// maupun panic.
///
/// `JoinHandle::await` menghasilkan `Err` kalau worker panic, dan dalam kasus
/// itu semua `tx.send(...)` di dalam worker tidak pernah dijalankan. Tanpa
/// supervisor ini task-nya menggantung selamanya di status aktif (0 B/s, tanpa
/// pesan error) dan slot konkurensinya tidak pernah bebas — kelas bug "antrian
/// macet" yang tidak terlihat dari TUI dan tidak bisa di-retry karena statusnya
/// bukan Error.
fn spawn_exit_guard(
    worker: tokio::task::JoinHandle<()>,
    tx: mpsc::Sender<DownloadEvent>,
    task_id: String,
    worker_id: u64,
) {
    tokio::spawn(async move {
        if let Err(join_error) = worker.await {
            diag::log(format!("Worker berhenti tak normal: {join_error}"));
        }
        tx.send(DownloadEvent::WorkerExited { task_id, worker_id })
            .await
            .ok();
    });
}

/// Cari nama file yang belum dipakai, menyisipkan ` (N)` sebelum ekstensi:
/// `video.mp4` -> `video (1).mp4` -> `video (2).mp4`.
///
/// Tanpa ini, dua unduhan bernama sama berbagi file `.part.N` yang sama
/// (saling mengkorupsi isi) dan hasil akhirnya saling menimpa.
fn unique_filename(candidate: &str, is_taken: impl Fn(&str) -> bool) -> String {
    if !is_taken(candidate) {
        return candidate.to_string();
    }
    let (stem, ext) = match candidate.rfind('.') {
        Some(pos) if pos > 0 && pos + 1 < candidate.len() => (&candidate[..pos], &candidate[pos..]),
        _ => (candidate, ""),
    };
    for n in 1..10_000 {
        let name = format!("{stem} ({n}){ext}");
        if !is_taken(&name) {
            return name;
        }
    }
    // Praktis tidak akan tercapai; tetap kembalikan sesuatu yang unik.
    format!("{stem} ({}){ext}", uuid::Uuid::new_v4())
}

/// Hapus semua part file `<nama>.part.N` milik sebuah unduhan.
///
/// Dulunya loop-nya berhenti di index 16, jadi task dengan `num_chunks > 16`
/// meninggalkan part file yatim di folder download. Sekarang index-nya dibaca
/// dari `num_chunks` task, plus satu sapuan direktori untuk part file dari
/// konfigurasi chunk yang lebih lama.
fn remove_part_files(output_path: &Path) {
    let dir = match output_path.parent() {
        Some(dir) => dir.to_path_buf(),
        None => return,
    };
    let file_name = match output_path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => return,
    };
    let prefix = format!("{file_name}.part.");

    // Fallback 0..128 untuk file lama dengan MAX_CHUNKS lebih besar, jaga-jaga read_dir gagal
    let mut indexes: Vec<usize> = (0..128).collect();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(suffix) = name.strip_prefix(&prefix) {
                if let Ok(index) = suffix.parse::<usize>() {
                    indexes.push(index);
                }
            }
        }
    }

    indexes.sort_unstable();
    indexes.dedup();
    for index in indexes {
        let _ = std::fs::remove_file(crate::download::part_file_path(output_path, index));
    }

    // Hapus berkas pwrite tunggal dan sidecar state segmen dinamis jika ada.
    let unified = crate::download::unified_part_path(output_path);
    let mut unified_migrate = unified.as_os_str().to_os_string();
    unified_migrate.push(".migrate");
    let _ = std::fs::remove_file(&unified);
    let _ = std::fs::remove_file(PathBuf::from(unified_migrate));

    let layout = crate::download::chunk_layout_path(output_path);
    let mut layout_tmp = layout.as_os_str().to_os_string();
    layout_tmp.push(".tmp");
    let _ = std::fs::remove_file(&layout);
    let _ = std::fs::remove_file(PathBuf::from(layout_tmp));

    let remote = crate::download::remote_identity_path(output_path);
    let mut remote_tmp = remote.as_os_str().to_os_string();
    remote_tmp.push(".tmp");
    let _ = std::fs::remove_file(&remote);
    let _ = std::fs::remove_file(PathBuf::from(remote_tmp));

    // Unduhan stream tidak meninggalkan `.part.N` melainkan direktori kerja
    // berisi satu berkas per segmen. Tanpa baris ini, menghapus unduhan stream
    // yang belum selesai meninggalkan ratusan berkas tersembunyi di folder
    // Downloads user — dan mereka tidak pernah dibersihkan oleh apa pun.
    let _ = std::fs::remove_dir_all(stream_work_dir(output_path));
}

/// Index byte dari posisi kursor ke-`char_index` (kursor dihitung dalam char).
///
/// Kursor sengaja disimpan sebagai jumlah char supaya pergerakannya tidak
/// pernah jatuh di tengah karakter UTF-8; fungsi ini menerjemahkannya ke index
/// byte yang dibutuhkan `String::insert`/`remove`. Nilai di luar rentang
/// di-clamp ke ujung string, jadi tidak mungkin panic.
pub fn cursor_byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

/// 0 di kolom `max_bandwidth` berarti "tidak dibatasi".
///
/// Angka itu tidak boleh ikut terbawa sebagai batas: `pick_variant` dengan
/// batas 0 bit/detik tidak gagal, melainkan memilih kualitas TERENDAH, jadi
/// seluruh riwayat lama diam-diam turun kualitasnya sesudah upgrade.
fn ceiling_or_none(value: u64) -> Option<u64> {
    match value {
        0 => None,
        limit => Some(limit),
    }
}

/// Kolom TEXT kosong di DB dibaca sebagai `None`, bukan `Some("")`.
fn non_empty(value: String) -> Option<String> {
    match value.trim() {
        "" => None,
        _ => Some(value),
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const GB: f64 = 1_073_741_824.0;
    const MB: f64 = 1_048_576.0;
    const KB: f64 = 1_024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// Durasi dalam detik → `mm:ss`, atau `h:mm:ss` kalau lebih dari sejam.
///
/// Untuk stream, durasi playlist adalah satu-satunya angka PASTI yang diketahui
/// sebelum semua segmen masuk (ukuran total tidak), jadi inilah yang ditampilkan
/// di baris detail dan di pesan penolakan.
pub fn format_duration(seconds: f64) -> String {
    // NaN/inf bisa masuk dari `#EXTINF` yang rusak: perlakukan sebagai 0,
    // jangan sampai menghasilkan "−1:59" atau format aneh lainnya.
    let total = if seconds.is_finite() && seconds > 0.0 {
        seconds as u64
    } else {
        0
    };
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

/// Format kecepatan dalam satuan desimal SI (`1 MB/s = 1_000_000 B/s = 8 Mbps`)
/// agar selaras dengan `Config::bandwidth_limit_bps()` dan angka ISP/speedtest.
pub fn format_speed(bps: f64) -> String {
    if bps >= 1_000_000.0 {
        format!("{:.1} MB/s", bps / 1_000_000.0)
    } else if bps >= 1_000.0 {
        format!("{:.1} KB/s", bps / 1_000.0)
    } else if bps > 0.0 {
        format!("{:.0} B/s", bps)
    } else {
        "--".to_string()
    }
}

/// Tunggu secara paralel agar seluruh worker aktif melepas `task_lock`
/// (selesai meng-flush `.dlm-part`/`.dlm-chunks`) maksimal selama `limit`.
async fn wait_for_workers_flush(locks: Vec<Arc<tokio::sync::Mutex<()>>>, limit: Duration) {
    if locks.is_empty() {
        return;
    }
    let handles: Vec<_> = locks
        .into_iter()
        .map(|lock| {
            tokio::spawn(async move {
                let _ = lock.lock().await;
            })
        })
        .collect();
    let waiters = handles.iter().map(|h| h.abort_handle()).collect::<Vec<_>>();
    let done = tokio::time::timeout(limit, async {
        for handle in handles {
            let _ = handle.await;
        }
    })
    .await;
    if done.is_err() {
        for abort in waiters {
            abort.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ceiling_or_none, cursor_byte_index, format_bytes, format_duration, format_speed, non_empty,
        remove_part_files, source_rejects_duplicates, status_blocks_duplicate, unique_filename,
        url_is_same, wait_for_workers_flush, App, DownloadTask, Status, UrlSource,
    };
    use crate::download::{DownloadEvent, FileInfo};
    use std::fs;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dlm-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn removes_part_files_beyond_the_old_sixteen_index_cap() {
        let dir = temp_dir("many-chunks");
        let target = dir.join("big.iso");
        // Index 0..40: jauh melewati batas 16 yang lama.
        for i in 0..40 {
            fs::write(format!("{}.part.{i}", target.display()), b"x").unwrap();
        }

        remove_part_files(&target);

        let left: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(left.is_empty(), "part file tersisa: {left:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn leaves_unrelated_and_sibling_files_alone() {
        let dir = temp_dir("neighbors");
        let target = dir.join("big.iso");
        fs::write(format!("{}.part.0", target.display()), b"x").unwrap();
        // Nama lain yang punya prefix sama: harus TIDAK ikut terhapus.
        fs::write(
            format!("{}.part.0", dir.join("big.iso.bak").display()),
            b"x",
        )
        .unwrap();
        fs::write(dir.join("other.zip"), b"x").unwrap();

        remove_part_files(&target);

        assert!(!Path::new(&format!("{}.part.0", target.display())).exists());
        assert!(dir.join("big.iso.bak.part.0").exists());
        assert!(dir.join("other.zip").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tolerates_missing_directory_and_bare_filename() {
        let dir = temp_dir("missing");
        // Folder yang tidak ada: tidak boleh panic.
        remove_part_files(&dir.join("tidak-ada").join("file.bin"));
        // Path tanpa parent: tidak boleh panic.
        remove_part_files(Path::new("file.bin"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_filename_avoids_collisions() {
        let taken = ["video.mp4", "video (1).mp4", "arsip", ".gitignore"];
        let is_taken = |n: &str| taken.contains(&n);
        // Bebas -> apa adanya.
        assert_eq!(unique_filename("lain.zip", is_taken), "lain.zip");
        // Tabrakan -> (N) sebelum ekstensi, melompati yang sudah dipakai.
        assert_eq!(unique_filename("video.mp4", is_taken), "video (2).mp4");
        // Tanpa ekstensi -> suffix di ujung.
        assert_eq!(unique_filename("arsip", is_taken), "arsip (1)");
        // Dotfile: titik di posisi 0 bukan pemisah ekstensi.
        assert_eq!(unique_filename(".gitignore", is_taken), ".gitignore (1)");
    }

    /// Task lengkap untuk test yang butuh lebih dari satu field.
    fn sample_task() -> DownloadTask {
        DownloadTask {
            id: "t".into(),
            url: "https://cdn.test/vod/index.m3u8".into(),
            resolved_url: None,
            referer: None,
            filename_hint: None,
            max_bandwidth: None,
            user_agent: None,
            filename: "index.ts".into(),
            total_size: 0,
            downloaded: 0,
            status: Status::Queued,
            num_chunks: 1,
            accept_ranges: false,
            chunk_progress: vec![],
            chunk_sizes: vec![],
            speed_bps: 0.0,
            output_dir: std::path::PathBuf::from("/tmp"),
            manifest: None,
            kind: "file".into(),
            duration_secs: 0.0,
            segments_done: 0,
            segments_total: 0,
            cancel_token: None,
            probing_started: false,
            active_worker: None,
            last_db_persist: std::time::Instant::now(),
            last_total: 0,
            last_time: std::time::Instant::now(),
        }
    }

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(0.0), "00:00");
        assert_eq!(format_duration(9.999), "00:09");
        assert_eq!(format_duration(65.0), "01:05");
        assert_eq!(format_duration(1861.234), "31:01");
        assert_eq!(format_duration(3600.0), "1:00:00");
        let long = 3.0 * 3600.0 + 25.0 * 60.0 + 7.0;
        assert_eq!(format_duration(long), "3:25:07");
        // Nilai rusak dari `#EXTINF` tidak boleh berubah jadi format aneh.
        assert_eq!(format_duration(f64::NAN), "00:00");
        assert_eq!(format_duration(f64::INFINITY), "00:00");
        assert_eq!(format_duration(-30.0), "00:00");
    }

    #[test]
    fn a_stream_task_is_recognised_from_probe_and_from_the_db() {
        let mut task = sample_task();
        assert!(!task.is_stream(), "task baru belum tahu apa-apa");

        // Setelah restart hanya kolom `kind` yang tersisa dari sesi sebelumnya.
        task.kind = "hls".into();
        assert!(task.is_stream());
        task.kind = "dash".into();
        assert!(task.is_stream());
        task.kind = "file".into();
        assert!(!task.is_stream());

        // Setelah probe, ringkasan manifest yang jadi penanda.
        task.manifest = Some(crate::stream::ManifestSummary {
            kind: crate::stream::Kind::Hls,
            playlist_url: "https://cdn.test/vod/index.m3u8".into(),
            segment_count: 3,
            duration_secs: 18.0,
            ended: true,
            encrypted: false,
            unsupported_key: None,
            external_audio: false,
            container: "ts",
            detail: "3 segmen".into(),
            quality: Some("1280x720 @ 2800 kbps".into()),
        });
        assert!(task.is_stream());
    }

    #[test]
    fn removes_the_stream_work_directory_too() {
        // Unduhan stream meninggalkan satu berkas per segmen di direktori kerja
        // tersembunyi, bukan `.part.N`. Menghapus unduhannya harus membersihkan
        // keduanya, kalau tidak folder Downloads user penuh sisa segmen.
        let dir = temp_dir("stream-work");
        let target = dir.join("index.ts");
        let work = crate::download::stream_work_dir(&target);
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("seg-00000"), b"AAAA").unwrap();
        fs::write(work.join("seg-00001.part"), b"BB").unwrap();
        fs::write(format!("{}.part.0", target.display()), b"x").unwrap();
        let unified = crate::download::unified_part_path(&target);
        fs::write(&unified, b"pwrite").unwrap();
        fs::write(format!("{}.migrate", unified.display()), b"mig").unwrap();
        let layout = crate::download::chunk_layout_path(&target);
        fs::write(&layout, "dlm-pwrite-v1 10\n0:0:9:0\n").unwrap();
        fs::write(format!("{}.tmp", layout.display()), "dlm-pwrite-v1 10\n").unwrap();
        fs::write(dir.join("lain.ts"), b"y").unwrap();

        remove_part_files(&target);

        assert!(!work.exists(), "direktori segmen harus hilang");
        assert!(!Path::new(&format!("{}.part.0", target.display())).exists());
        assert!(!unified.exists(), "berkas pwrite tunggal harus hilang");
        assert!(!Path::new(&format!("{}.migrate", unified.display())).exists());
        assert!(!layout.exists(), "sidecar layout chunk harus hilang");
        assert!(!Path::new(&format!("{}.tmp", layout.display())).exists());
        assert!(dir.join("lain.ts").exists(), "berkas lain tidak boleh ikut");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_sizes_and_speeds() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(2_048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1_048_576), "5.0 MB");
        assert_eq!(format_bytes(3 * 1_073_741_824), "3.00 GB");
        assert_eq!(format_speed(0.0), "--");
        assert_eq!(format_speed(512.0), "512 B/s");
        assert_eq!(format_speed(2_000.0), "2.0 KB/s");
        assert_eq!(format_speed(125_000.0), "125.0 KB/s");
        assert_eq!(format_speed(1_000_000.0), "1.0 MB/s");
        assert_eq!(format_speed(3_000_000.0), "3.0 MB/s");
    }

    // ── Kursor dialog URL (temuan #15) ──

    #[test]
    fn cursor_byte_index_maps_chars_to_bytes_without_splitting() {
        assert_eq!(cursor_byte_index("", 0), 0);
        assert_eq!(cursor_byte_index("abc", 0), 0);
        assert_eq!(cursor_byte_index("abc", 2), 2);
        // Di luar rentang -> clamp ke ujung, bukan panic.
        assert_eq!(cursor_byte_index("abc", 99), 3);
        // "✓" = 3 byte: char ke-1 harus mulai di byte 3.
        assert_eq!(cursor_byte_index("✓ab", 1), 3);
        assert_eq!(cursor_byte_index("a✓b", 2), 1 + 3);
        assert_eq!(cursor_byte_index("🎬🎬", 1), 4);
        // Index hasil mapping selalu jatuh di batas karakter.
        let text = "a✓🎬z";
        for char_index in 0..=text.chars().count() {
            let byte_index = cursor_byte_index(text, char_index);
            assert!(
                text.is_char_boundary(byte_index),
                "bukan batas char: {byte_index}"
            );
        }
    }

    #[test]
    fn empty_db_text_columns_become_none() {
        assert_eq!(non_empty(String::new()), None);
        assert_eq!(non_empty("   ".to_string()), None);
        assert_eq!(
            non_empty("https://a.test".to_string()).as_deref(),
            Some("https://a.test")
        );
    }

    // ── batas bitrate pilihan user ──

    #[test]
    fn a_zero_ceiling_means_unlimited_not_zero_bit_per_second() {
        assert_eq!(ceiling_or_none(0), None);
        assert_eq!(ceiling_or_none(1_500_000), Some(1_500_000));
    }

    // ── Pesan error yang dipersisten (temuan #5) ──

    #[test]
    fn persisted_error_message_survives_a_restart() {
        match Status::from_db("error", "Chunk 0 expected HTTP 206, got 403") {
            Status::Error(msg) => assert_eq!(msg, "Chunk 0 expected HTTP 206, got 403"),
            other => panic!("status salah: {other:?}"),
        }
        // DB lama tanpa kolom pesan: tetap ada penjelasan, bukan string kosong.
        match Status::from_db("error", "") {
            Status::Error(msg) => assert!(!msg.trim().is_empty(), "pesan tidak boleh kosong"),
            other => panic!("status salah: {other:?}"),
        }
    }

    #[test]
    fn interrupted_active_states_resume_as_queued_not_paused() {
        // Crash saat aktif harus auto-resume; pause sengaja harus tetap pause.
        assert_eq!(Status::from_db("downloading", ""), Status::Queued);
        assert_eq!(Status::from_db("merging", ""), Status::Queued);
        assert_eq!(Status::from_db("paused", ""), Status::Paused);
        assert_eq!(Status::from_db("status-tidak-dikenal", ""), Status::Queued);
        assert_eq!(Status::from_db("completed", ""), Status::Completed);
    }

    #[test]
    fn penjaga_worker_mati_hanya_menyentuh_task_yang_dipegang_worker() {
        // `WorkerExited` selalu dikirim supervisor, termasuk sesudah unduhan
        // selesai dengan normal. Jadi syaratnya harus tepat: task yang sudah
        // punya hasil tidak boleh ditandai gagal, sementara task yang masih
        // dipegang worker — termasuk Probing yang probe-nya sudah di-spawn —
        // harus tertangkap, karena tanpa itu antrian macet permanen.
        fn task(status: Status, probing_started: bool, active_worker: Option<u64>) -> DownloadTask {
            DownloadTask {
                id: "t".into(),
                url: "https://cdn.test/f".into(),
                resolved_url: None,
                referer: None,
                filename_hint: None,
                max_bandwidth: None,
                user_agent: None,
                filename: "f".into(),
                total_size: 0,
                downloaded: 0,
                status,
                num_chunks: 4,
                accept_ranges: false,
                chunk_progress: vec![],
                chunk_sizes: vec![],
                speed_bps: 0.0,
                output_dir: std::path::PathBuf::from("/tmp"),
                manifest: None,
                kind: "file".into(),
                duration_secs: 0.0,
                segments_done: 0,
                segments_total: 0,
                cancel_token: None,
                probing_started,
                active_worker,
                last_db_persist: std::time::Instant::now(),
                last_total: 0,
                last_time: std::time::Instant::now(),
            }
        }

        // Harus tertangkap: ada worker aktif yang cocok id-nya.
        assert!(task(Status::Probing, true, Some(1)).expects_worker_exit(1));
        assert!(task(Status::Downloading, false, Some(2)).expects_worker_exit(2));
        assert!(task(Status::Merging, false, Some(3)).expects_worker_exit(3));

        // Kasus bug nyata: probe (worker 1) selesai normal, `Probed` sudah
        // memindahkan task ke Downloading dengan worker baru (worker 2), lalu
        // `WorkerExited(1)` milik probe tiba belakangan. Tidak boleh menimpa
        // unduhan yang sedang berjalan!
        assert!(!task(Status::Downloading, false, Some(2)).expects_worker_exit(1));
        assert!(!task(Status::Merging, false, Some(2)).expects_worker_exit(1));

        // Kasus pause lalu cepat-cepat resume: worker lama (2) keluar setelah
        // worker baru (3) berjalan — harus diabaikan.
        assert!(!task(Status::Downloading, false, Some(3)).expects_worker_exit(2));

        // Tidak boleh disentuh: tidak ada worker aktif, atau hasilnya sudah ada.
        assert!(!task(Status::Probing, false, None).expects_worker_exit(1));
        assert!(!task(Status::Probing, false, Some(1)).expects_worker_exit(1));
        assert!(!task(Status::Queued, false, None).expects_worker_exit(1));
        assert!(!task(Status::Paused, false, None).expects_worker_exit(2));
        assert!(!task(Status::Completed, false, None).expects_worker_exit(2));
        assert!(!task(Status::Error("sudah gagal".into()), false, None).expects_worker_exit(2));
    }

    #[test]
    fn hanya_status_berjalan_yang_menahan_url_duplikat() {
        for status in [
            Status::Probing,
            Status::Queued,
            Status::Downloading,
            Status::Paused,
            Status::Merging,
        ] {
            assert!(
                status_blocks_duplicate(&status),
                "{status:?} seharusnya menahan URL duplikat"
            );
        }
        // Completed dan Error tidak menahan: mengunduh ulang berkas selesai
        // atau mencoba lagi URL yang gagal harus tetap diizinkan.
        assert!(!status_blocks_duplicate(&Status::Completed));
        assert!(!status_blocks_duplicate(&Status::Error("timeout".into())));
    }

    #[test]
    fn hanya_sumber_otomatis_yang_menolak_duplikat() {
        assert!(source_rejects_duplicates(UrlSource::Browser));
        assert!(source_rejects_duplicates(UrlSource::Clipboard));
        assert!(!source_rejects_duplicates(UrlSource::Manual));
    }

    #[test]
    fn cocok_dengan_url_asli_maupun_url_hasil_redirect() {
        let original = "https://example.com/get/latest";
        let final_url = "https://cdn.example.com/files/app-1.0.tar.gz";
        assert!(url_is_same(original, Some(final_url), original));
        assert!(url_is_same(original, Some(final_url), final_url));
        assert!(!url_is_same(
            original,
            Some(final_url),
            "https://example.com/other"
        ));
        assert!(url_is_same(original, None, original));
        assert!(!url_is_same(original, None, final_url));
    }

    #[tokio::test]
    async fn wait_for_workers_flush_waits_for_release_and_times_out_cleanly() {
        let fast = Arc::new(tokio::sync::Mutex::new(()));
        let fast_guard = fast.clone().lock_owned().await;
        let releaser = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            drop(fast_guard);
        });
        let t0 = Instant::now();
        wait_for_workers_flush(vec![fast], Duration::from_secs(1)).await;
        assert!(t0.elapsed() >= Duration::from_millis(25));
        releaser.await.unwrap();

        let stuck = Arc::new(tokio::sync::Mutex::new(()));
        let _stuck_guard = stuck.clone().lock_owned().await;
        let t1 = Instant::now();
        wait_for_workers_flush(vec![stuck], Duration::from_millis(40)).await;
        assert!(t1.elapsed() >= Duration::from_millis(35));
        assert!(t1.elapsed() < Duration::from_millis(500));
    }

    // ── Stream yang dilanjutkan sesudah restart ──

    /// `App` tanpa terminal, socket, maupun database milik user.
    fn test_app(output_dir: std::path::PathBuf) -> App {
        let config = crate::config::Config {
            notifications: false,
            ..Default::default()
        };
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let (event_tx, event_rx) = tokio::sync::mpsc::channel(2048);
        let (_, clipboard_rx) = tokio::sync::mpsc::channel(1);
        let (_, socket_rx) = tokio::sync::mpsc::channel(1);
        App {
            tasks: Vec::new(),
            selected: 0,
            show_add_dialog: false,
            url_input: String::new(),
            add_error: None,
            show_delete_confirm: false,
            show_clear_completed_confirm: false,
            show_config_info: false,
            show_stats: false,
            show_log: false,
            stats: crate::stats::Stats::default(),
            theme: config.theme.to_theme(),
            http_client: crate::download::Downloader::build_client("dlm-uji").unwrap(),
            config,
            url_cursor: 0,
            output_dir,
            cookies: std::collections::HashMap::new(),
            limiter: Arc::new(crate::download::RateLimiter::new(0)),
            db: crate::db::Database::with_connection(conn).unwrap(),
            event_tx,
            event_rx,
            clipboard_rx,
            socket_rx,
            handoffs: std::collections::HashMap::new(),
            socket_path: None,
            removed_paths: Vec::new(),
            task_locks: std::collections::HashMap::new(),
            next_worker_id: 1,
            should_quit: false,
        }
    }

    /// Baris DB stream yang aplikasinya tertutup di tengah unduhan.
    fn interrupted_stream(url: String, status: &str) -> crate::db::DbTask {
        crate::db::DbTask {
            id: "s".into(),
            url,
            filename: "Judul Video.ts".into(),
            total_size: 8,
            downloaded: 4,
            status: status.into(),
            num_chunks: 1,
            accept_ranges: false,
            created_at: "2026-01-01T00:00:00+08:00".into(),
            error_msg: String::new(),
            referer: String::new(),
            kind: "hls".into(),
            manifest_url: String::new(),
            duration_secs: 12.0,
            max_bandwidth: 0,
        }
    }

    /// Playlist dua segmen; segmen pertama sengaja dijawab isi yang salah.
    async fn serve_two_segments() -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let (kind, body) = if request.contains("/seg0.ts") {
                    ("video/mp2t", "SALAH")
                } else if request.contains("/seg1.ts") {
                    ("video/mp2t", "DUA.")
                } else {
                    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nseg0.ts\n\
                                    #EXTINF:6,\nseg1.ts\n#EXT-X-ENDLIST\n";
                    ("application/vnd.apple.mpegurl", playlist)
                };
                let mut response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                if !request.starts_with("HEAD") {
                    response.push_str(body);
                }
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        base
    }

    #[tokio::test]
    async fn a_stream_resumed_after_restart_downloads_segments_not_the_playlist() {
        let dir = temp_dir("stream-restart");
        let target = dir.join("Judul Video.ts");
        let work = crate::download::stream_work_dir(&target);
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("seg-00000"), "SATU").unwrap();

        let base = serve_two_segments().await;
        let mut app = test_app(dir.clone());
        // `filename=` di query menang atas nama lama untuk berkas biasa. Untuk
        // stream itu akan memisahkan task dari segmennya.
        let url = format!("{base}/index.m3u8?filename=lain.m3u8");
        app.db
            .insert(&interrupted_stream(url, "downloading"))
            .unwrap();
        app.load_from_db().unwrap();
        app.try_start_download("s");
        assert_eq!(app.tasks[0].status, Status::Probing);

        while !matches!(app.tasks[0].status, Status::Completed | Status::Error(_)) {
            let event = tokio::time::timeout(Duration::from_secs(20), app.event_rx.recv())
                .await
                .expect("unduhan macet")
                .unwrap();
            app.handle_event(event);
        }

        assert_eq!(app.tasks[0].status, Status::Completed);
        // "SATU" hanya bisa berasal dari segmen yang sudah ada di disk.
        assert_eq!(fs::read_to_string(&target).unwrap(), "SATUDUA.");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_stream_whose_url_stopped_serving_a_playlist_is_an_error() {
        let dir = temp_dir("stream-lost");
        let mut app = test_app(dir.clone());
        let url = "https://cdn.test/play?token=x".to_string();
        app.db
            .insert(&interrupted_stream(url.clone(), "probing"))
            .unwrap();
        app.load_from_db().unwrap();

        app.handle_event(DownloadEvent::Probed {
            task_id: "s".into(),
            info: Box::new(FileInfo {
                url,
                filename: "play.html".into(),
                filename_from_content_disposition: false,
                filename_from_url_query: false,
                total_size: 900,
                accept_ranges: false,
                referer: None,
                cookie: None,
                user_agent: None,
                manifest: None,
            }),
        });

        assert!(matches!(&app.tasks[0].status, Status::Error(msg) if msg.contains("playlist")));
        assert_eq!(app.db.get_all().unwrap()[0].status, "error");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deleting_a_stream_while_it_is_reprobed_removes_its_segments() {
        let dir = temp_dir("stream-delete");
        let work = crate::download::stream_work_dir(&dir.join("Judul Video.ts"));
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("seg-00000"), "SATU").unwrap();
        let mut app = test_app(dir.clone());
        let url = "https://cdn.test/index.m3u8".to_string();
        app.db.insert(&interrupted_stream(url, "probing")).unwrap();
        app.load_from_db().unwrap();

        app.delete_selected();

        assert!(app.tasks.is_empty());
        assert!(!work.exists(), "segmen yatim tertinggal di folder unduhan");
        let _ = fs::remove_dir_all(&dir);
    }

    // ── Ambil alih unduhan browser ──

    /// Ajukan ambil-alih; penerimanya adalah browser yang sedang menunggu.
    fn request_takeover(
        app: &mut App,
        url: &str,
    ) -> tokio::sync::oneshot::Receiver<Result<(), String>> {
        let (reply, verdict) = tokio::sync::oneshot::channel();
        app.accept_browser_request(crate::server::Incoming {
            request: crate::server::Request {
                url: url.into(),
                referer: None,
                cookie: None,
                filename_hint: None,
                max_bandwidth: None,
                user_agent: None,
                takeover: true,
            },
            reply: Some(reply),
        });
        verdict
    }

    fn probed(task_id: &str, url: &str) -> DownloadEvent {
        DownloadEvent::Probed {
            task_id: task_id.into(),
            info: Box::new(FileInfo {
                url: url.into(),
                filename: "berkas.iso".into(),
                filename_from_content_disposition: false,
                filename_from_url_query: false,
                total_size: 900,
                accept_ranges: true,
                referer: None,
                cookie: None,
                user_agent: None,
                manifest: None,
            }),
        }
    }

    const TAKEN: &str = "https://cdn.test/berkas.iso";

    #[tokio::test]
    async fn a_takeover_dlm_cannot_serve_goes_back_to_the_browser() {
        let dir = temp_dir("takeover-tolak");
        let mut app = test_app(dir.clone());
        let mut verdict = request_takeover(&mut app, TAKEN);
        // Belum ada jawaban sebelum servernya diperiksa: dulu browser sudah
        // membatalkan dan menghapus unduhannya di titik ini.
        assert!(verdict.try_recv().is_err());

        let task_id = app.tasks[0].id.clone();
        app.handle_event(DownloadEvent::ProbeFailed {
            task_id,
            error: "HTTP 403".into(),
        });

        assert_eq!(verdict.try_recv().unwrap(), Err("HTTP 403".to_string()));
        assert!(app.tasks.is_empty());
        assert!(app.db.get_all().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_takeover_is_confirmed_once_the_server_answers_dlm() {
        let dir = temp_dir("takeover-terima");
        let mut app = test_app(dir.clone());
        let mut verdict = request_takeover(&mut app, TAKEN);
        let task_id = app.tasks[0].id.clone();
        // Permintaan kedua untuk URL yang sama tidak boleh dijawab `ok` selagi
        // yang pertama masih bisa ditolak.
        let mut twin = request_takeover(&mut app, TAKEN);
        assert!(twin.try_recv().unwrap().is_err());

        app.handle_event(probed(&task_id, TAKEN));
        assert_eq!(verdict.try_recv().unwrap(), Ok(()));
        assert_eq!(app.tasks[0].status, Status::Downloading);

        // Sesudah resmi milik DLM, browser boleh melepas duplikatnya.
        let mut again = request_takeover(&mut app, TAKEN);
        assert_eq!(again.try_recv().unwrap(), Ok(()));
        assert_eq!(app.tasks.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_browser_that_stopped_waiting_is_not_downloaded_twice() {
        let dir = temp_dir("takeover-telat");
        let mut app = test_app(dir.clone());
        let verdict = request_takeover(&mut app, TAKEN);
        let task_id = app.tasks[0].id.clone();
        drop(verdict);

        app.handle_event(probed(&task_id, TAKEN));

        assert!(app.tasks.is_empty(), "browser sudah mengunduh sendiri");
        assert!(app.db.get_all().unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_takeover_is_checked_even_when_every_slot_is_busy() {
        let dir = temp_dir("takeover-penuh");
        let mut app = test_app(dir.clone());
        app.config.max_concurrent = 1;
        let mut busy = sample_task();
        busy.status = Status::Downloading;
        app.tasks.push(busy);

        let mut verdict = request_takeover(&mut app, TAKEN);
        assert!(app.tasks[0].probing_started, "browser menunggu tanpa batas");
        let task_id = app.tasks[0].id.clone();
        app.handle_event(probed(&task_id, TAKEN));

        // Diterima, tapi mengunduhnya tetap menunggu giliran.
        assert_eq!(verdict.try_recv().unwrap(), Ok(()));
        assert_eq!(app.tasks[0].status, Status::Queued);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deleting_an_unfinished_task_keeps_the_file_it_never_wrote() {
        let dir = temp_dir("hapus-milik-lain");
        let target = dir.join("Judul Video.ts");
        fs::write(&target, "milik unduhan lain").unwrap();
        let part = crate::download::unified_part_path(&target);
        fs::write(&part, "separuh").unwrap();
        let mut app = test_app(dir.clone());
        let url = "https://cdn.test/index.m3u8".to_string();
        app.db.insert(&interrupted_stream(url, "error")).unwrap();
        app.load_from_db().unwrap();

        app.delete_selected();

        assert!(app.tasks.is_empty());
        assert!(!part.exists(), "sisa unduhannya sendiri tetap dibersihkan");
        assert_eq!(fs::read_to_string(&target).unwrap(), "milik unduhan lain");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_resumed_stream_keeps_its_parallel_connections() {
        let dir = temp_dir("stream-koneksi");
        let mut app = test_app(dir.clone());
        let url = "https://cdn.test/index.m3u8".to_string();
        // Baris dari versi lama: `num_chunks` tersimpan 1.
        app.db.insert(&interrupted_stream(url, "paused")).unwrap();
        app.load_from_db().unwrap();
        let configured = app.config.num_chunks;
        assert!(configured > 1);
        assert_eq!(app.tasks[0].num_chunks, configured);

        app.handle_event(DownloadEvent::Started {
            task_id: "s".into(),
            num_chunks: 1,
        });

        assert_eq!(app.tasks[0].num_chunks, configured);
        assert_eq!(app.tasks[0].chunk_progress.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
