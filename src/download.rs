use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::Client;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::{mpsc, Mutex};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::aes;
use crate::stream;

// ═══════════════════════════════════════════
//  DATA TYPES
// ═══════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct FileInfo {
    /// URL yang benar-benar dipakai untuk request. Setelah probe, ini adalah
    /// URL FINAL hasil redirect — bukan URL asli yang user berikan.
    pub url: String,
    pub filename: String,
    pub filename_from_content_disposition: bool,
    pub filename_from_url_query: bool,
    pub total_size: u64,
    pub accept_ranges: bool,
    /// Halaman asal link (dikirim ekstensi browser). Banyak situs menolak
    /// request tanpa `Referer` (hotlink protection) dengan 403.
    pub referer: Option<String>,
    /// Header `Cookie` untuk situs yang baru melayani berkasnya setelah login.
    /// HANYA hidup di memori — tidak pernah dipersisten ke SQLite.
    pub cookie: Option<Cookie>,
    /// `User-Agent` browser opsional (hanya terisi bila `forward_browser_user_agent`
    /// aktif di config). HANYA hidup di memori — tidak pernah dipersisten ke SQLite.
    pub user_agent: Option<String>,
    /// Ringkasan manifest, kalau URL-nya ternyata playlist HLS/DASH dan bukan
    /// berkas tunggal. `Some` berarti jalur unduh biasa tidak berlaku: body-nya
    /// teks playlist, dan menyimpannya apa adanya memberi user berkas berekstensi
    /// video yang tidak bisa diputar.
    pub manifest: Option<stream::ManifestSummary>,
}

/// Panjang maksimum header `User-Agent` dari browser yang diterima, dalam byte.
pub const MAX_USER_AGENT_LEN: usize = 512;

/// Validasi header `User-Agent` kiriman browser.
///
/// Menolak karakter kontrol SEBELUM trim (sama seperti `Cookie` dan
/// `FilenameHint`) agar protokol socket satu baris maupun header HTTP tidak
/// bisa diinjeksi CR/LF, serta menolak nilai non-ASCII tampak yang ditolak
/// `reqwest::header::HeaderValue`.
pub fn clean_user_agent(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let value = raw.trim();
    if value.is_empty() || value.len() > MAX_USER_AGENT_LEN {
        return None;
    }
    reqwest::header::HeaderValue::from_str(value).ok()?;
    Some(value.to_string())
}

/// Kumpulan header kontekstual per permintaan (referer, cookie origin-bound,
/// dan `User-Agent` opsional dari browser).
#[derive(Clone, Copy, Default)]
struct RequestHeaders<'a> {
    referer: Option<&'a str>,
    cookie: Option<&'a Cookie>,
    user_agent: Option<&'a str>,
}

/// Panjang maksimum header `Cookie` yang diterima, dalam byte.
pub const MAX_COOKIE_LEN: usize = 32_768;

/// Header `Cookie` milik satu unduhan.
///
/// Dibungkus tipe sendiri supaya isinya tidak mungkin ikut tercetak: `Debug`
/// ditulis manual dan menyensor nilainya, jadi `{:?}` pada `Request` atau
/// `FileInfo` — termasuk yang tidak sengaja masuk log diagnostik — tidak
/// pernah membocorkan sesi login user.
///
/// Sengaja **tidak dipersisten**: cookie hanya hidup di memori selama aplikasi
/// berjalan (lihat `App::cookies`). Konsekuensinya setelah restart unduhan yang
/// butuh login harus dikirim ulang dari browser; sebagai gantinya tidak ada sesi
/// user yang mengendap sebagai plaintext di `downloads.db`.
///
/// Selain itu cookie **terikat pada origin tempat ia dikumpulkan** dan hanya
/// dipasang pada request ke origin yang sama. Unduhan sering ter-redirect ke
/// CDN di host lain, dan URL final itulah yang dipakai semua request chunk —
/// tanpa pengikat ini, sesi login user untuk `situs.com` ikut terkirim ke
/// `cdn.pihak-ketiga.com`.
#[derive(Clone, PartialEq, Eq)]
pub struct Cookie {
    value: String,
    /// Origin (`https://host[:port]`) tempat cookie ini dikumpulkan browser.
    origin: String,
}

impl Cookie {
    /// Bangun dari header `Cookie` mentah (`nama=nilai; nama2=nilai2`) untuk
    /// `origin_url` — URL yang cookie-nya diambil oleh browser.
    ///
    /// `None` kalau kosong, lebih dari `MAX_COOKIE_LEN` byte, mengandung
    /// karakter kontrol, atau `origin_url` bukan http(s) yang bisa diparse.
    ///
    /// Karakter kontrol penting ditolak: socket DLM memakai protokol satu baris
    /// per request, jadi CR/LF di dalam cookie akan memecah satu request menjadi
    /// dua dan membuka jalan untuk menyuntik request lain.
    pub fn for_url(raw: &str, origin_url: &str) -> Option<Self> {
        // Karakter kontrol diperiksa SEBELUM trim. Kalau trim() dijalankan
        // lebih dulu, "sess=abc\r" akan "dirapikan" menjadi nilai yang tampak
        // sah — padahal pengirimnya jelas mengirim sesuatu yang tidak wajar,
        // dan menormalkan input mencurigakan bukan tugas lapisan ini.
        if raw.chars().any(|char| char.is_control()) {
            return None;
        }
        let value = raw.trim();
        if value.is_empty() || value.len() > MAX_COOKIE_LEN {
            return None;
        }
        let parsed = url::Url::parse(origin_url).ok()?;
        // Hanya http(s): skema lain tidak punya origin yang bisa dicocokkan
        // dengan request unduhan, dan memang tidak pernah sampai ke sini
        // (server menolak skema non-http lebih dulu).
        if !matches!(parsed.scheme(), "http" | "https") {
            return None;
        }
        let origin = parsed.origin().ascii_serialization();
        if origin == "null" {
            return None;
        }
        Some(Self {
            value: value.to_string(),
            origin,
        })
    }

    /// Apakah cookie ini boleh dipasang pada request ke `request_url`?
    ///
    /// Hanya kalau origin-nya identik (skema + host + port). URL rusak atau
    /// origin yang berbeda berarti cookie TIDAK dikirim — gagal aman.
    pub fn applies_to(&self, request_url: &str) -> bool {
        match url::Url::parse(request_url) {
            Ok(parsed) => parsed.origin().ascii_serialization() == self.origin,
            Err(_) => false,
        }
    }

    /// Nilai yang dipasang di header `Cookie`.
    pub fn header_value(&self) -> &str {
        &self.value
    }

    /// Origin tempat cookie ini dikumpulkan. Bukan rahasia (hanya skema+host),
    /// dan berguna untuk mendiagnosis "kenapa cookie saya tidak dikirim".
    pub fn origin(&self) -> &str {
        &self.origin
    }
}

impl std::fmt::Debug for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Cookie(<{} byte ke {}, disensor>)",
            self.value.len(),
            self.origin
        )
    }
}

/// Panjang maksimum nama berkas usulan dari ekstensi browser, dalam byte.
///
/// Jauh lebih kecil daripada `MAX_COOKIE_LEN`, dan memang tidak perlu besar:
/// ini calon nama berkas, dan batas kebanyakan filesystem adalah 255 byte per
/// komponen nama. `truncate_filename` nanti memotongnya lagi ke 200 byte.
pub const MAX_HINT_LEN: usize = 256;

/// Nama berkas usulan dari halaman tempat unduhan berasal.
///
/// URL video hasil CDN sering tidak mengandung nama yang berarti
/// (`https://cdn.example.com/a1b2c3d4?token=…` → `a1b2c3d4`), sementara judul
/// halaman tempat video itu diputar justru deskriptif. Ekstensi browser
/// mengirim judul tersebut sebagai usulan, dan DLM memakainya HANYA kalau
/// server tidak menyebut nama sendiri lewat `Content-Disposition`.
///
/// Dibungkus tipe sendiri supaya nilainya tidak mungkin masuk ke jalur
/// penamaan berkas tanpa lewat [`FilenameHint::parse`]:
///
/// - Karakter kontrol ditolak **sebelum** trim, meniru `Cookie::for_url`.
///   Protokol socket DLM satu baris per request, jadi CR/LF di dalam field apa
///   pun memecah satu request menjadi dua dan membuka jalan menyuntik URL lain
///   ke antrian.
/// - Isinya disaring `sanitize_filename`, yang mengambil komponen terakhir
///   saja: `../../.bashrc` dari halaman jahat menjadi `.bashrc`, bukan path
///   yang keluar dari `download_dir`.
/// - Sengaja **tidak** diperlakukan sebagai nama otoritatif. Flag
///   `filename_from_content_disposition` / `filename_from_url_query` di
///   `FileInfo` menentukan apakah probe boleh berhenti di HEAD dan apakah
///   `Accept-Ranges` hasilnya bisa dipercaya — usulan dari halaman tidak
///   memberi informasi itu, jadi hint tidak boleh menyalakan keduanya.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilenameHint(String);

impl FilenameHint {
    /// Bangun hint dari nilai mentah kiriman browser.
    ///
    /// Mengembalikan `None` kalau cacat. Hint yang cacat DIBUANG tanpa membuat
    /// seluruh request ditolak — sama seperti perlakuan `referer` dan `cookie`
    /// di `server::parse_request`: unduhannya sendiri tetap sah.
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.chars().any(|character| character.is_control()) {
            return None;
        }
        if raw.len() > MAX_HINT_LEN {
            return None;
        }
        Some(Self(sanitize_filename(raw)?))
    }

    /// Nama berkas usulan, sudah tersanitasi.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Hint ditambah ekstensi dari nama turunan URL, kalau hint tidak punya.
    ///
    /// Judul halaman hampir tidak pernah mengandung ekstensi, dan berkas video
    /// tanpa `.mp4` tidak dikenali pemutar maupun file manager — hasilnya
    /// terasa seperti bug walau isinya benar. Ekstensi hanya ditambahkan kalau
    /// hint memang tidak punya DAN nama fallback punya yang masuk akal.
    pub fn with_extension_from(&self, fallback: &str) -> String {
        if extension_of(&self.0).is_some() {
            return self.0.clone();
        }
        match extension_of(fallback) {
            Some(ext) => truncate_filename(&format!("{}{}", self.0, ext)),
            None => self.0.clone(),
        }
    }
}

/// Ekstensi berkas di ujung nama, kalau ada dan masuk akal.
///
/// Sengaja ketat. Judul halaman bisa mengandung titik di tengah kalimat
/// ("Versi 2. Sekarang lebih cepat!"), dan tanpa aturan ini potongan "Versi 2."
/// akan diperlakukan sebagai nama yang sudah berekstensi. Syaratnya: titik
/// bukan karakter pertama (`.bashrc` adalah nama, bukan ekstensi), sisanya
/// pendek, dan seluruhnya alfanumerik ASCII.
fn extension_of(name: &str) -> Option<&str> {
    let position = name.rfind('.')?;
    if position == 0 {
        return None;
    }
    let ext = &name[position..];
    // Satu titik + 1..=10 karakter ekstensi.
    if ext.len() < 2 || ext.len() > 11 {
        return None;
    }
    if ext[1..]
        .chars()
        .all(|character| character.is_ascii_alphanumeric())
    {
        Some(ext)
    } else {
        None
    }
}

/// Terapkan nama berkas usulan dari browser ke hasil probe.
///
/// Hanya berlaku kalau server tidak menyebut nama sendiri — `Content-Disposition`
/// selalu menang karena server yang tahu isi berkasnya, sementara judul halaman
/// hanya tebakan dari tempat video itu diputar.
///
/// `filename_from_url_query` ikut dimatikan saat hint terpakai, karena namanya
/// sekarang bukan lagi berasal dari query URL. Kedua flag itu dibaca
/// `probe` untuk memutuskan apakah HEAD sudah cukup, dan dibaca `App` saat
/// retry untuk memutuskan apakah nama lama boleh diganti — membiarkannya
/// menyala akan membuat usulan dari halaman diperlakukan sebagai nama
/// otoritatif, persis yang tidak boleh terjadi.
fn apply_filename_hint(info: &mut FileInfo, filename_hint: Option<&FilenameHint>) {
    let Some(hint) = filename_hint else {
        return;
    };
    if info.filename_from_content_disposition {
        return;
    }
    info.filename = hint.with_extension_from(&info.filename);
    info.filename_from_url_query = false;
}

#[derive(Debug, Clone)]
pub struct ChunkInfo {
    pub index: usize,
    pub start: u64,
    pub end: u64,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub enum DownloadEvent {
    /// Hasil probe satu URL.
    ///
    /// [`FileInfo`] dibungkus `Box`. Event ini lewat di channel yang sama
    /// dengan `ChunkProgress` dan `StreamProgress` yang dikirim berpuluh kali
    /// per detik; tanpa `Box` setiap event kecil itu ikut memindahkan seluruh
    /// isi `FileInfo` (URL, nama berkas, ringkasan manifest) bersamanya. Sejak
    /// 0.16.0 `FileInfo` memuat label kualitas terpilih, dan clippy menolak
    /// perbedaan ukuran antar-variant sebesar itu.
    Probed {
        task_id: String,
        info: Box<FileInfo>,
    },
    ProbeFailed {
        task_id: String,
        error: String,
    },
    Started {
        task_id: String,
        num_chunks: usize,
    },
    ChunkProgress {
        task_id: String,
        chunk_index: usize,
        downloaded: u64,
    },
    /// Kemajuan unduhan stream: ukuran total (perkiraan sampai penggabungan
    /// selesai) dan jumlah segmen yang sudah lengkap.
    ///
    /// Playlist HLS tidak pernah menyebut ukuran byte, hanya jumlah segmen dan
    /// durasi. Tanpa event ini progress bar stream selamanya 0% dan ETA tidak
    /// pernah muncul, karena `total_size` hasil probe memang 0. Angkanya
    /// perkiraan dari rata-rata segmen yang sudah masuk, dan dikoreksi jadi
    /// ukuran berkas sebenarnya begitu penggabungan selesai.
    StreamProgress {
        task_id: String,
        total_bytes: u64,
        segments_done: usize,
        segments_total: usize,
    },
    Merging {
        task_id: String,
    },
    Completed {
        task_id: String,
    },
    Paused {
        task_id: String,
    },
    Error {
        task_id: String,
        msg: String,
    },
    /// Worker sudah selesai — normal maupun panic.
    ///
    /// Selalu dikirim oleh supervisor di `app.rs`, bahkan kalau worker mati
    /// tanpa sempat mengirim hasil apa pun. `worker_id` adalah nomor generasi
    /// milik worker yang keluar: tanpanya, `WorkerExited` dari probe yang baru
    /// selesai normal (tiba satu tick sesudah `Probed` sudah memindahkan task
    /// ke `Downloading` dengan worker baru) akan salah menandai unduhan aktif
    /// sebagai error sementara chunk-chunknya tetap berjalan di belakang.
    WorkerExited {
        task_id: String,
        worker_id: u64,
    },
}

// ═══════════════════════════════════════════
//  STREAM HLS: SEGMENT STATE
// ═══════════════════════════════════════════

/// Jumlah percobaan untuk SATU segmen sebelum kegagalan diteruskan ke atas.
///
/// Kecil dan cepat: segmen berukuran megabyte, jadi mengulang satu segmen jauh
/// lebih murah daripada mengulang seluruh unduhan — tetapi retry tanpa batas
/// akan menyembunyikan playlist yang memang sudah kedaluwarsa.
const MAX_SEGMENT_ATTEMPTS: u32 = 6;

/// Buffer tulis disk per koneksi (256 KiB).
///
/// Tanpa buffer, `tokio::fs::File::write_all` memicu satu syscall blocking
/// (plus round-trip threadpool) untuk setiap paket TCP (~4–16 KiB). Buffer
/// 256 KiB memangkas syscall tulis 16×–64× pada kecepatan tinggi, dan selalu
/// di-`flush` sebelum jeda, retry, atau rename.
const WRITE_BUF_SIZE: usize = 256 * 1024;

/// Batas atas buffer tulis adaptif `pwrite` per worker pada koneksi cepat.
const MAX_WRITE_BUF_SIZE: usize = 2 * 1024 * 1024;

/// Ambang waktu pengisian buffer untuk menaikkan/menurunkan ukuran buffer adaptif.
const FAST_BUF_FILL_THRESHOLD: Duration = Duration::from_millis(100);
const SLOW_BUF_FILL_THRESHOLD: Duration = Duration::from_millis(500);

/// Buffer tulis lebih besar untuk jalur single-stream pada berkas >= 4 MiB
/// (hanya satu file handle sehingga hemat RAM sambil memangkas syscall 4×).
const SINGLE_STREAM_LARGE_BUF_SIZE: usize = 1024 * 1024;
const SINGLE_STREAM_LARGE_THRESHOLD: u64 = 4 * 1024 * 1024;

/// Interval minimum pembaruan event `ChunkProgress` ke TUI per koneksi.
///
/// Mengirim event pada setiap paket TCP membanjiri channel `mpsc` dan membuat
/// kecepatan unduh tertahan oleh frame rate TUI. Throttling 75 ms menjaga
/// progress bar halus (~13 FPS per chunk) tanpa backpressure ke jaringan.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(75);

/// Interval pelaporan kemajuan tengah-segmen HLS ke TUI.
const HLS_PROGRESS_INTERVAL: Duration = Duration::from_millis(150);

/// Ambang ukuran minimum untuk masuk jalur multi-chunk (256 KiB).
const MULTI_CHUNK_MIN_SIZE: u64 = 256 * 1024;

/// Ukuran minimum setengah potongan saat memecah sisa range (work stealing).
/// Segmen hanya dibelah bila sisa byte-nya >= 2 * nilai ini (1 MiB), sehingga
/// kedua bagian hasil pecahan masing-masing minimal 512 KiB.
const MIN_STEAL_HALF_BYTES: u64 = 512 * 1024;

/// Batas maksimum total segmen dinamis (awal + hasil work stealing) agar
/// overhead HTTP dan ukuran sidecar `.dlm-chunks` tetap terkendali.
const MAX_DYNAMIC_SEGMENTS: usize = 128;

/// Ukuran batch ciphertext AES-128 sebelum didekripsi di blocking threadpool.
const DECRYPT_BATCH_SIZE: usize = 256 * 1024;

/// Jeda minimum antar-penyimpanan periodik sidecar state `<nama>.dlm-chunks`
/// selama unduhan `pwrite` berjalan. Split, pause, error, dan selesai tetap
/// menyimpan segera tanpa menunggu interval ini.
const STATE_PERSIST_INTERVAL: Duration = Duration::from_secs(1);

/// Header format sidecar state `pwrite` (`<nama>.dlm-chunks`).
const PWRITE_LAYOUT_HEADER: &str = "dlm-pwrite-v1";

/// Nilai default header ramah-CDN yang ikut dikirim pada setiap request.
const CDN_ACCEPT_HEADER: &str = "*/*";
const CDN_ACCEPT_LANGUAGE_HEADER: &str = "en-US,en;q=0.9";

/// Batas percobaan ulang berturut-turut TANPA kemajuan untuk satu chunk
/// (atau single-stream) sebelum kegagalan diteruskan ke atas.
const MAX_CHUNK_CONSECUTIVE_RETRIES: u32 = 6;

/// Batas total percobaan ulang untuk satu chunk walau terus maju, sebagai
/// pagar agar server yang memutus koneksi tiap beberapa kilobyte tidak
/// berputar selamanya.
const MAX_CHUNK_TOTAL_RETRIES: u32 = 32;

/// Kemajuan minimum (64 KiB) dalam satu percobaan agar penghitung kegagalan
/// berturut-turut di-reset — koneksi yang jatuh setelah mengunduh puluhan atau
/// ratusan megabyte dapat terus melanjutkan berkas multi-GB tanpa gagal dini.
const PROGRESS_RESET_BYTES: u64 = 64 * 1024;

/// Batas atas jeda header `Retry-After` yang dihormati otomatis (detik).
const MAX_RETRY_AFTER_SECS: u64 = 30;

/// Batas ukuran jawaban server kunci, dalam byte.
///
/// Kunci AES-128 SELALU 16 byte (RFC 8216 §4.3.4.4), jadi angka ini bukan
/// kelonggaran melainkan pagar: URI kunci yang ternyata dilayani halaman login
/// atau pesan galat CDN bisa mengirim ratusan kilobyte, dan body sebesar itu
/// tidak perlu dibaca untuk tahu bahwa jawabannya bukan kunci.
const MAX_KEY_BYTES: u64 = 65_536;

/// Hasil satu percobaan mengunduh satu segmen.
enum SegmentOutcome {
    /// Seluruh segmen masuk dan sudah di-fsync; part file di-rename jadi
    /// segmen lengkap. Isinya jumlah byte.
    Complete(u64),
    /// Dibatalkan user. Part file dibiarkan di disk dan TIDAK di-rename, jadi
    /// resume tidak pernah menganggap segmen setengah jadi sebagai lengkap.
    Cancelled,
}

/// Kemajuan unduhan stream yang dilaporkan ke TUI.
struct StreamState {
    /// Byte yang sudah ada di direktori kerja, termasuk dari sesi sebelumnya.
    bytes: u64,
    /// Segmen yang sudah lengkap.
    done: usize,
    /// Segmen yang harus ada (termasuk init segment kalau playlist memakainya).
    total: usize,
    last_report: Instant,
}

impl StreamState {
    fn new(total: usize) -> Self {
        StreamState {
            bytes: 0,
            done: 0,
            total,
            last_report: Instant::now(),
        }
    }

    /// Perkiraan ukuran total dari rata-rata segmen yang sudah masuk.
    ///
    /// Playlist tidak pernah menyebut ukuran byte; satu-satunya angka pasti
    /// adalah jumlah segmen. 0 berarti "belum ada dasar untuk memperkirakan",
    /// dan itu yang membuat TUI menampilkan `--` alih-alih persentase bohong.
    fn estimate(&self) -> u64 {
        if self.done == 0 || self.total == 0 {
            return 0;
        }
        let average = self.bytes / self.done as u64;
        // `.max(self.bytes)`: perkiraan tidak boleh lebih kecil dari yang
        // sudah benar-benar diunduh, kalau tidak progress bar bergerak mundur.
        average.saturating_mul(self.total as u64).max(self.bytes)
    }

    /// Kirim kemajuan ke TUI.
    ///
    /// `ChunkProgress` dikirim setiap segmen (murah, dan itulah satuan kemajuan
    /// yang sebenarnya), sedangkan `StreamProgress` di-throttle per waktu —
    /// app.rs memakainya untuk memperbarui `total_size`, dan menulis perkiraan
    /// baru puluhan kali per detik hanya membuat angkanya berkedip.
    async fn report(&mut self, tx: &mpsc::Sender<DownloadEvent>, task_id: &str, force: bool) {
        tx.send(DownloadEvent::ChunkProgress {
            task_id: task_id.to_string(),
            chunk_index: 0,
            downloaded: self.bytes,
        })
        .await
        .ok();
        if !force && self.last_report.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.last_report = Instant::now();
        tx.send(DownloadEvent::StreamProgress {
            task_id: task_id.to_string(),
            total_bytes: self.estimate(),
            segments_done: self.done,
            segments_total: self.total,
        })
        .await
        .ok();
    }
}

// ═══════════════════════════════════════════
//  DOWNLOADER
// ═══════════════════════════════════════════

pub struct Downloader {
    client: Client,
    num_chunks: usize,
    /// Pembatas bandwidth GLOBAL, dibagi dengan semua unduhan aktif.
    limiter: Arc<RateLimiter>,
}

impl Downloader {
    /// Bangun `reqwest::Client` teroptimasi untuk dibagi ke seluruh probe dan
    /// unduhan dalam satu sesi aplikasi.
    ///
    /// Membagi satu `Client` memungkinkan koneksi TCP/TLS hasil `probe()`
    /// langsung dipakai ulang oleh chunk pertama dan antrian berikutnya tanpa
    /// mengulang handshake TLS maupun memuat ulang root store per task.
    pub fn build_client(user_agent: &str) -> Result<Client> {
        let mut default_headers = reqwest::header::HeaderMap::new();
        default_headers.insert(
            reqwest::header::ACCEPT,
            reqwest::header::HeaderValue::from_static(CDN_ACCEPT_HEADER),
        );
        default_headers.insert(
            reqwest::header::ACCEPT_LANGUAGE,
            reqwest::header::HeaderValue::from_static(CDN_ACCEPT_LANGUAGE_HEADER),
        );
        Client::builder()
            .user_agent(user_agent)
            .default_headers(default_headers)
            // Tanpa ini `reqwest` mengganti `Referer` di setiap redirect dengan
            // URL sebelumnya. Halaman asal yang dikirim browser hilang (CDN
            // dengan hotlink protection membalas 403), dan token di URL
            // unduhan ikut terkirim ke host tujuan redirect.
            .referer(false)
            .connect_timeout(Duration::from_secs(15))
            // BUKAN `.timeout()` (batas TOTAL satu request): unduhan berkas
            // besar sah berjalan berjam-jam. `read_timeout` 30 detik hanya
            // menembak kalau tidak ada satu byte pun yang masuk selama 30 detik
            // — 4× lebih cepat mendeteksi soket macet dibanding 120 detik lalu
            // langsung menyambung ulang secara mandiri dari byte terakhir.
            .read_timeout(Duration::from_secs(30))
            // Matikan algoritma Nagle agar request Range/segmen kecil dan ACK
            // terkirim segera tanpa penundaan 40 ms.
            .tcp_nodelay(true)
            // Keepalive TCP mencegah router NAT/firewall ISP memutus soket
            // diam-diam saat server sempat jeda mengirim data.
            .tcp_keepalive(Duration::from_secs(20))
            .pool_max_idle_per_host(32)
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .context("Gagal membuat HTTP client")
    }

    pub fn with_client(client: Client, num_chunks: usize, limiter: Arc<RateLimiter>) -> Self {
        Self {
            client,
            num_chunks,
            limiter,
        }
    }

    #[cfg(test)]
    pub fn new(num_chunks: usize, limiter: Arc<RateLimiter>, user_agent: &str) -> Result<Self> {
        let client = Self::build_client(user_agent)?;
        Ok(Self::with_client(client, num_chunks, limiter))
    }

    /// Probe metadata file. `referer` dan `cookie` dipasang sebagai header
    /// `Referer` / `Cookie` kalau link datang dari browser; `filename_hint`
    /// adalah nama berkas usulan dari halaman asal (lihat [`FilenameHint`]).
    /// `max_bandwidth` adalah batas bitrate pilihan user dalam bit/detik —
    /// `None` berarti "kualitas terbaik". Angkanya hanya berpengaruh pada
    /// master playlist HLS: berkas tunggal tidak punya tangga kualitas, dan
    /// media playlist langsung sudah berupa satu kualitas.
    pub async fn probe(
        &self,
        url: &str,
        referer: Option<&str>,
        cookie: Option<&Cookie>,
        filename_hint: Option<&FilenameHint>,
        max_bandwidth: Option<u64>,
        user_agent: Option<&str>,
    ) -> Result<FileInfo> {
        let headers = RequestHeaders {
            referer,
            cookie,
            user_agent,
        };
        let mut info = self.probe_headers(url, headers, max_bandwidth).await?;
        apply_filename_hint(&mut info, filename_hint);
        Ok(info)
    }

    /// Seluruh kerja probe: HEAD, lalu GET ber-`Range` kalau jawaban HEAD
    /// belum cukup.
    ///
    /// Dipisah dari `probe` supaya hint nama berkas diterapkan SEKALI di satu
    /// tempat keluar. Fungsi ini punya empat jalur `return Ok(...)` yang
    /// berbeda, dan menerapkan hint di masing-masingnya adalah cara pasti
    /// untuk melupakan salah satunya.
    async fn probe_headers(
        &self,
        url: &str,
        headers: RequestHeaders<'_>,
        max_bandwidth: Option<u64>,
    ) -> Result<FileInfo> {
        let (fallback_filename, fallback_from_query) = extract_filename(url);

        for attempt in 1..=3 {
            match with_context_headers(self.client.head(url), url, headers)
                .timeout(std::time::Duration::from_secs(30))
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    let mut head_info = file_info_from_response(
                        &resp,
                        &fallback_filename,
                        fallback_from_query,
                        headers,
                    );
                    // Manifest HLS/DASH dikenali SEBELUM logika nama berkas dan
                    // Range di bawah: body-nya teks playlist, jadi memperlakukan
                    // respons ini sebagai berkas akan menyimpan playlist itu
                    // sebagai hasil unduhan.
                    let content_type = content_type_of(&resp);
                    let kind = stream::manifest_kind(&content_type, &head_info.url);
                    if let Some(kind) = kind {
                        let target = head_info.url.clone();
                        drop(resp);
                        return self
                            .probe_manifest(&target, headers, kind, max_bandwidth)
                            .await;
                    }
                    let filename_is_authoritative = head_info.filename_from_content_disposition
                        || head_info.filename_from_url_query;
                    // HEAD yang sudah memberi nama pasti DAN sudah terbukti
                    // mendukung Range tidak butuh request kedua.
                    if filename_is_authoritative && head_info.accept_ranges {
                        return Ok(head_info);
                    }

                    // Some servers omit Content-Disposition on HEAD but include it
                    // on GET. Banyak juga yang mendukung Range (membalas 206)
                    // tanpa mengirim header Accept-Ranges di HEAD — tanpa
                    // probe kedua, unduhan seperti itu selamanya jatuh ke
                    // single-stream. Read response headers only; the response
                    // body is dropped.
                    if let Ok(get_info) = self
                        .probe_via_get(
                            url,
                            &fallback_filename,
                            fallback_from_query,
                            headers,
                            max_bandwidth,
                        )
                        .await
                    {
                        if get_info.filename_from_content_disposition {
                            return Ok(get_info);
                        }
                        // GET Range (206 + Content-Range) lebih akurat daripada HEAD Content-Length
                        // yang bisa ter-compress atau chunked. Prioritaskan GET jika ada.
                        if get_info.total_size != 0 {
                            head_info.total_size = get_info.total_size;
                        }
                        head_info.accept_ranges |= get_info.accept_ranges;
                        // URL final dari GET lebih bisa dipercaya untuk
                        // request chunk berikutnya (lihat catatan resolved URL).
                        head_info.url = get_info.url;
                    }
                    return Ok(head_info);
                }
                Ok(resp) if is_retryable_status(resp.status()) && attempt < 3 => {
                    let wait = retry_after_header(&resp)
                        .map(|d| d.min(Duration::from_secs(5)))
                        .unwrap_or_else(|| Duration::from_secs(attempt));
                    drop(resp);
                    tokio::time::sleep(wait).await;
                }
                Ok(_) => {
                    return self
                        .probe_via_get(
                            url,
                            &fallback_filename,
                            fallback_from_query,
                            headers,
                            max_bandwidth,
                        )
                        .await
                }
                Err(_) if attempt < 3 => {
                    tokio::time::sleep(std::time::Duration::from_secs(attempt)).await;
                }
                Err(_) => {
                    return self
                        .probe_via_get(
                            url,
                            &fallback_filename,
                            fallback_from_query,
                            headers,
                            max_bandwidth,
                        )
                        .await
                }
            }
        }
        anyhow::bail!("Probe gagal")
    }

    async fn probe_via_get(
        &self,
        url: &str,
        fallback_filename: &str,
        fallback_from_query: bool,
        headers: RequestHeaders<'_>,
        max_bandwidth: Option<u64>,
    ) -> Result<FileInfo> {
        // Minta 1 byte pertama saja. Kita cuma butuh header (Content-Disposition,
        // Accept-Ranges), dan tanpa Range server akan mengirim seluruh body —
        // koneksi yang dibuang di tengah jalan tetap menyedot bandwidth user
        // sampai reqwest menutupnya.
        let resp = with_context_headers(
            self.client.get(url).header("Range", "bytes=0-0"),
            url,
            headers,
        )
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| {
            let m = e.to_string();
            if m.contains("dns") {
                anyhow::anyhow!("DNS gagal: cek koneksi internet")
            } else {
                anyhow::anyhow!("Probe gagal: {}", m)
            }
        })?;

        // 416 = range `bytes=0-0` tidak bisa dipuaskan. Satu-satunya sebab yang
        // wajar adalah berkasnya KOSONG (0 byte) — itu bukan kegagalan, dan
        // header `Content-Range: bytes */0` memastikannya. Tanpa cabang ini
        // unduhan berkas 0 byte mati dengan pesan "HTTP 416" yang membingungkan.
        if resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            if let Some(remote_total) = unsatisfied_content_range_total(&resp) {
                if remote_total == 0 {
                    let mut info = file_info_from_response(
                        &resp,
                        fallback_filename,
                        fallback_from_query,
                        headers,
                    );
                    info.total_size = 0;
                    info.accept_ranges = false;
                    drop(resp);
                    return Ok(info);
                }
                anyhow::bail!("HTTP 416: server menolak range probe, ukuran {remote_total} byte");
            }
        }

        // 200 = server mengabaikan Range (body penuh, di-drop di sini),
        // 206 = server mengirim 1 byte sesuai permintaan.
        if !resp.status().is_success() {
            anyhow::bail!("HTTP {}", resp.status());
        }

        let mut info =
            file_info_from_response(&resp, fallback_filename, fallback_from_query, headers);
        if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            // Content-Length di sini ukuran 1 byte range, bukan ukuran file.
            // Ukuran sebenarnya diambil dari header Content-Range ("bytes 0-0/N").
            info.total_size = content_range_total(&resp).unwrap_or(0);
        }
        // HEAD sering gagal atau tidak dipakai sama sekali, jadi pengenalan
        // manifest diulang di sini: server yang mengirim .m3u8 sebagai
        // `application/octet-stream` baru ketahuan dari GET ini.
        let content_type = content_type_of(&resp);
        let kind = stream::manifest_kind(&content_type, &info.url);
        if let Some(kind) = kind {
            let target = info.url.clone();
            drop(resp);
            return self
                .probe_manifest(&target, headers, kind, max_bandwidth)
                .await;
        }
        drop(resp);
        Ok(info)
    }

    /// Baca manifest dan bangun [`FileInfo`] untuk stream.
    ///
    /// Kebalikan dari probe berkas: di sini body-nya justru yang dibutuhkan,
    /// karena isinya daftar segmen. Untuk master playlist, kualitas terbaik
    /// dipilih dulu lalu media playlist-nya dibaca — tanpa itu DLM tidak tahu
    /// jumlah segmen, durasi, maupun container hasil penggabungan.
    async fn probe_manifest(
        &self,
        url: &str,
        headers: RequestHeaders<'_>,
        kind: stream::Kind,
        max_bandwidth: Option<u64>,
    ) -> Result<FileInfo> {
        if kind == stream::Kind::Dash {
            // MPD menaruh video dan audio di `Representation` terpisah dan
            // keduanya wajib di-mux. Jalur native belum punya muxer, jadi
            // menolak di sini lebih baik daripada menyimpan XML-nya sebagai
            // berkas video.
            anyhow::bail!(
                "{} adalah manifest DASH: video dan audionya terpisah dan harus \
                 di-mux, yang belum didukung jalur native",
                crate::ui::truncate(url, 72)
            );
        }
        let (body, manifest_url) = self.fetch_text(url, headers).await?;
        match stream::parse_playlist(&body, &manifest_url)? {
            stream::Playlist::Media(media) => Ok(stream_file_info(
                &manifest_url,
                &manifest_url,
                &media,
                false,
                headers,
            )),
            stream::Playlist::Master(master) => {
                let external_audio = master.external_audio;
                let Some(variant) = stream::pick_variant(&master.variants, max_bandwidth) else {
                    anyhow::bail!("master playlist tidak memuat kualitas yang bisa dipilih");
                };
                let variant_url = variant.url.clone();
                // Label kualitas dihitung lebih dulu: `variant` hanya pinjaman
                // dari `master`, sedangkan labelnya harus bertahan sampai
                // `FileInfo` dibangun sesudah playlist variant dibaca.
                let by_average = stream::rate_basis(&master.variants);
                let quality = variant.summarize(by_average);
                let ceiling = match max_bandwidth {
                    Some(limit) => format!(" (batas {} kbps)", limit / 1000),
                    None => String::new(),
                };
                // Daftar kualitas dan pilihan DLM dicatat SEBELUM playlist
                // variant diambil. Mengambilnya adalah permintaan jaringan yang
                // bisa gagal (token kedaluwarsa, butuh cookie lain), dan kalau
                // itu terjadi user tetap perlu tahu pilihan mana yang dicoba.
                // Batas bitrate ikut disebut: tanpa itu "dipilih 640x360"
                // terlihat seperti kesalahan, bukan seperti permintaan user.
                crate::diag::log(format!(
                    "🎬 HLS master{ceiling}: {}",
                    crate::ui::truncate(&master.describe(Some(variant)), 240)
                ));
                let (body, media_url) = self.fetch_text(&variant_url, headers).await?;
                match stream::parse_playlist(&body, &media_url)? {
                    stream::Playlist::Media(media) => {
                        let mut info = stream_file_info(
                            &manifest_url,
                            &media_url,
                            &media,
                            external_audio,
                            headers,
                        );
                        if let Some(summary) = &mut info.manifest {
                            summary.quality = Some(quality);
                        }
                        Ok(info)
                    }
                    stream::Playlist::Master(_) => anyhow::bail!(
                        "kualitas yang dipilih ({}) ternyata master playlist juga",
                        crate::ui::truncate(&media_url, 72)
                    ),
                }
            }
        }
    }

    /// Ambil body teks dengan batas byte, beserta URL final sesudah redirect.
    ///
    /// Batasnya dijaga SELAMA membaca, bukan sesudahnya — alasan yang sama
    /// dengan `BufReader::take` di `src/server.rs`: satu URL nakal tidak boleh
    /// memaksa alokasi tak terbatas.
    async fn fetch_text(&self, url: &str, headers: RequestHeaders<'_>) -> Result<(String, String)> {
        let resp = with_context_headers(self.client.get(url), url, headers)
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .context("Gagal mengambil manifest")?;
        if !resp.status().is_success() {
            let status = resp.status();
            anyhow::bail!("HTTP {status} saat mengambil manifest");
        }
        // URL final dipakai sebagai dasar URI relatif di dalam playlist: kalau
        // manifest berbelok ke CDN lain, segmennya berada di CDN itu.
        let final_url = resp.url().to_string();
        let limit = stream::MAX_MANIFEST_BYTES as u64;
        if let Some(length) = resp.content_length().filter(|length| *length > limit) {
            anyhow::bail!("manifest {length} byte, melebihi batas {limit} byte");
        }

        let mut buffer: Vec<u8> = Vec::new();
        let mut chunks = resp.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.context("Gagal membaca manifest")?;
            buffer.extend_from_slice(&chunk);
            // Memotongnya di sini menghasilkan playlist yang sah tapi lebih
            // pendek: videonya "selesai" dengan bagian akhir yang hilang.
            if buffer.len() as u64 > limit {
                anyhow::bail!("manifest melebihi batas {limit} byte");
            }
        }
        Ok((String::from_utf8_lossy(&buffer).into_owned(), final_url))
    }

    // ── Download ──

    pub async fn download(
        &self,
        info: &FileInfo,
        output_dir: &Path,
        task_id: &str,
        tx: mpsc::Sender<DownloadEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let output_path = output_dir.join(&info.filename);
        let tid = task_id.to_string();

        // Manifest HLS/DASH bukan berkas tunggal: body-nya teks playlist.
        // Mengunduhnya lewat jalur berkas akan menyimpan playlist itu dengan
        // ekstensi video — hasilnya terlihat seperti unduhan berhasil tapi
        // tidak bisa diputar, dan itu lebih buruk daripada gagal terang-terangan.
        if let Some(manifest) = &info.manifest {
            if let Some(reason) = manifest.blocker() {
                anyhow::bail!(
                    "{} ({} segmen): {}",
                    manifest.kind.label(),
                    manifest.segment_count,
                    reason
                );
            }
            return self
                .download_stream(info, &output_path, &tid, tx, cancel)
                .await;
        }

        let mut chunked = info.accept_ranges && info.total_size >= MULTI_CHUNK_MIN_SIZE;
        let mut restarts = 0u32;
        loop {
            let num_chunks = if chunked {
                self.num_chunks.min(info.total_size as usize).max(1)
            } else {
                1
            };
            tx.send(DownloadEvent::Started {
                task_id: tid.clone(),
                num_chunks,
            })
            .await
            .ok();
            let result = if chunked {
                self.download_chunked(
                    info,
                    &output_path,
                    num_chunks,
                    &tid,
                    tx.clone(),
                    cancel.clone(),
                )
                .await
            } else {
                self.download_single(info, &output_path, &tid, tx.clone(), cancel.clone())
                    .await
            };
            let Err(error) = result else {
                return Ok(());
            };
            let Some(changed) = remote_changed_of(&error) else {
                return Err(error);
            };
            let size_changed = changed.new_size.is_some();

            // Byte versi lama tidak bisa dipakai lagi, dan menyimpannya hanya
            // membuat percobaan berikutnya gagal dengan alasan yang sama.
            discard_partial(&output_path).await;
            restarts += 1;
            // Ukuran baru harus lewat probe ulang ([r]): seluruh rencana chunk
            // dan progress bar dihitung dari ukuran lama.
            if size_changed || restarts > MAX_REMOTE_RESTARTS {
                return Err(error);
            }
            // Versi yang berganti lagi di tengah unduhan segar biasanya
            // beberapa server yang tidak sepakat soal ETag. Satu koneksi berarti
            // satu jawaban, jadi isinya tidak mungkin campuran.
            if restarts == MAX_REMOTE_RESTARTS {
                chunked = false;
            }
            crate::diag::log(format!(
                "↻ {} diulang dari awal: {error:#}",
                crate::ui::truncate(&info.filename, 24)
            ));
        }
    }

    // ── Single ──

    async fn download_single(
        &self,
        info: &FileInfo,
        output_path: &Path,
        task_id: &str,
        tx: mpsc::Sender<DownloadEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let part_path = part_file_path(output_path, 0);
        let mut consecutive_failures = 0u32;
        let mut total_retries = 0u32;

        loop {
            if cancel.is_cancelled() {
                tx.send(DownloadEvent::Paused {
                    task_id: task_id.to_string(),
                })
                .await
                .ok();
                return Ok(());
            }
            let before = file_size(&part_path).await;
            match self
                .download_single_attempt(info, output_path, task_id, &tx, &cancel)
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) => {
                    if cancel.is_cancelled() {
                        tx.send(DownloadEvent::Paused {
                            task_id: task_id.to_string(),
                        })
                        .await
                        .ok();
                        return Ok(());
                    }
                    if !is_transient_error(&error) {
                        return Err(error);
                    }
                    let after = file_size(&part_path).await;
                    if info.accept_ranges && after.saturating_sub(before) >= PROGRESS_RESET_BYTES {
                        consecutive_failures = 0;
                    } else {
                        consecutive_failures += 1;
                    }
                    total_retries += 1;
                    if consecutive_failures >= MAX_CHUNK_CONSECUTIVE_RETRIES
                        || total_retries > MAX_CHUNK_TOTAL_RETRIES
                    {
                        return Err(error);
                    }
                    let wait = retry_backoff(consecutive_failures.max(1), 0, &error);
                    crate::diag::log(format!(
                        "↻ {} lanjut otomatis (#{}, {:.1}s): {:#}",
                        crate::ui::truncate(&info.filename, 24),
                        total_retries,
                        wait.as_secs_f64(),
                        error
                    ));
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            tx.send(DownloadEvent::Paused {
                                task_id: task_id.to_string(),
                            })
                            .await
                            .ok();
                            return Ok(());
                        }
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
            }
        }
    }

    async fn download_single_attempt(
        &self,
        info: &FileInfo,
        output_path: &Path,
        task_id: &str,
        tx: &mpsc::Sender<DownloadEvent>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let part_path = part_file_path(output_path, 0);
        let part_path = part_path.as_path();
        let mut existing = file_size(part_path).await;

        if info.total_size > 0 && existing == info.total_size {
            if let Ok(mut file) = File::open(part_path).await {
                let _ = sync_file(&mut file).await;
            }
            tokio::fs::rename(part_path, output_path).await?;
            remove_remote_identity(output_path).await;
            sync_dir(output_path).await;
            tx.send(DownloadEvent::ChunkProgress {
                task_id: task_id.to_string(),
                chunk_index: 0,
                downloaded: existing,
            })
            .await
            .ok();
            tx.send(DownloadEvent::Completed {
                task_id: task_id.to_string(),
            })
            .await
            .ok();
            return Ok(());
        }
        if info.total_size > 0 && existing > info.total_size {
            tokio::fs::remove_file(part_path).await?;
            existing = 0;
        }

        let mut requested_range = existing > 0 && info.accept_ranges;
        let resp = loop {
            let request = with_context_headers(
                self.client.get(&info.url),
                &info.url,
                RequestHeaders {
                    referer: info.referer.as_deref(),
                    cookie: info.cookie.as_ref(),
                    user_agent: info.user_agent.as_deref(),
                },
            );
            let send_fut = if requested_range {
                request
                    .header("Range", format!("bytes={}-", existing))
                    .send()
            } else {
                request.send()
            };
            let resp = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    tx.send(DownloadEvent::Paused {
                        task_id: task_id.to_string(),
                    })
                    .await
                    .ok();
                    return Ok(());
                }
                result = send_fut => result?,
            };

            // 416 Range Not Satisfiable: server menolak Range kita, dan header
            // `Content-Range: bytes */N` memberi tahu ukuran berkas sebenarnya.
            //   N == existing -> part file sudah LENGKAP. Tanpa penanganan ini
            //                    unduhan gagal "HTTP 416" padahal berkasnya utuh
            //                    (416 adalah 4xx, jadi tidak di-retry otomatis).
            //   N != existing -> part file basi: berkas di server berubah atau
            //                    menyusut. Buang dan ulangi tanpa Range.
            // Maksimal dua putaran: sesudah requested_range = false, request
            // berikutnya tidak mengirim Range jadi tidak mungkin 416 lagi.
            if requested_range && resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
                if let Some(remote_total) = unsatisfied_content_range_total(&resp) {
                    drop(resp);
                    if remote_total == existing {
                        tokio::fs::rename(part_path, output_path).await?;
                        remove_remote_identity(output_path).await;
                        sync_dir(output_path).await;
                        tx.send(DownloadEvent::Completed {
                            task_id: task_id.to_string(),
                        })
                        .await
                        .ok();
                        return Ok(());
                    }
                    let detail =
                        format!("part file {existing} byte != ukuran server {remote_total} byte");
                    crate::diag::log(format!(
                        "{}: {detail} — diulang dari awal",
                        crate::ui::truncate(&info.filename, 24)
                    ));
                    let _ = tokio::fs::remove_file(part_path).await;
                    existing = 0;
                    requested_range = false;
                    continue;
                }
            }
            break resp;
        };

        if !resp.status().is_success() {
            let status = resp.status();
            if is_retryable_status(status) {
                return Err(transient_after(
                    format!("HTTP {status}"),
                    retry_after_header(&resp),
                ));
            }
            anyhow::bail!("HTTP {status}");
        }

        // Server membalas 206 tapi untuk range yang BERBEDA dari yang kita
        // minta -> meng-append body-nya akan mengkorupsi file. Tolak.
        if requested_range && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            if let Some(start) = content_range_start(&resp) {
                if start != existing {
                    anyhow::bail!("Server mengirim range mulai byte {start}, diminta {existing}");
                }
            }
        }

        // If the server ignored a Range request (HTTP 200), restart this part
        // instead of appending a full response to the existing partial file.
        let resume_from =
            if requested_range && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
                existing
            } else {
                0
            };
        let current = RemoteIdentity::from_response(&resp);
        if resume_from > 0 {
            // Menyambung ke byte lama hanya sah kalau berkas di server masih
            // versi yang sama. Ukuran saja tidak cukup membuktikannya.
            let saved = load_remote_identity(output_path).await;
            current.check(saved.as_ref(), info.total_size)?;
            if saved.is_none() {
                save_remote_identity(output_path, &current).await;
            }
        }
        let file = if resume_from > 0 {
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(part_path)
                .await?
        } else {
            // Identitas baru ditulis SESUDAH part file dikosongkan. Urutan
            // sebaliknya, kalau terputus di tengahnya, memberi byte versi lama
            // identitas versi baru.
            let file = File::create(part_path).await?;
            save_remote_identity(output_path, &current).await;
            file
        };
        let buf_cap = if info.total_size >= SINGLE_STREAM_LARGE_THRESHOLD {
            SINGLE_STREAM_LARGE_BUF_SIZE
        } else {
            WRITE_BUF_SIZE
        };
        let mut writer = BufWriter::with_capacity(buf_cap, file);

        let mut stream = resp.bytes_stream();
        let mut downloaded = resume_from;
        let mut last_report = Instant::now();

        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    writer.flush().await?;
                    let _ = tx.try_send(DownloadEvent::ChunkProgress {
                        task_id: task_id.to_string(),
                        chunk_index: 0,
                        downloaded,
                    });
                    tx.send(DownloadEvent::Paused {
                        task_id: task_id.to_string(),
                    })
                    .await
                    .ok();
                    return Ok(());
                }
                item = stream.next() => item,
            };
            let Some(chunk) = next else {
                break;
            };

            let data = match chunk {
                Ok(bytes) => bytes,
                Err(err) => {
                    let _ = writer.flush().await;
                    return Err(anyhow::Error::new(err).context("Stream unduhan terputus"));
                }
            };
            let len = data.len() as u64;
            writer.write_all(&data).await?;
            downloaded += len;
            if info.total_size > 0 && downloaded > info.total_size {
                anyhow::bail!(
                    "Server mengirim lebih dari ukuran file ({} > {} byte)",
                    downloaded,
                    info.total_size
                );
            }

            // ★ Bandwidth limiter global (dibagi dengan semua unduhan aktif)
            if !self.limiter.is_unlimited() {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        writer.flush().await?;
                        tx.send(DownloadEvent::Paused {
                            task_id: task_id.to_string(),
                        })
                        .await
                        .ok();
                        return Ok(());
                    }
                    _ = self.limiter.acquire(len) => {}
                }
            }

            if last_report.elapsed() >= PROGRESS_INTERVAL {
                let _ = tx.try_send(DownloadEvent::ChunkProgress {
                    task_id: task_id.to_string(),
                    chunk_index: 0,
                    downloaded,
                });
                last_report = Instant::now();
            }
        }

        writer.flush().await?;

        // Stream berakhir BUKAN jaminan file utuh: server yang menutup
        // koneksi di tengah jalan juga mengakhiri stream. Tanpa cek ini
        // file terpotong di-rename dan ditandai Completed. Part file
        // dibiarkan di disk agar retry bisa resume dari titik ini.
        if info.total_size > 0 && downloaded != info.total_size {
            let _ = tx.try_send(DownloadEvent::ChunkProgress {
                task_id: task_id.to_string(),
                chunk_index: 0,
                downloaded,
            });
            return Err(transient(format!(
                "Unduhan terputus: baru {} dari {} byte",
                downloaded, info.total_size
            )));
        }

        tx.send(DownloadEvent::ChunkProgress {
            task_id: task_id.to_string(),
            chunk_index: 0,
            downloaded,
        })
        .await
        .ok();

        // fsync SEBELUM rename: tanpa ini rename bisa tercatat di jurnal
        // lebih dulu daripada isi file, dan mati listrik sesaat sesudahnya
        // meninggalkan file final berukuran 0 byte.
        let mut file = writer.into_inner();
        sync_file(&mut file).await?;
        drop(file);
        tokio::fs::rename(part_path, output_path).await?;
        remove_remote_identity(output_path).await;
        sync_dir(output_path).await;
        tx.send(DownloadEvent::Completed {
            task_id: task_id.to_string(),
        })
        .await
        .ok();
        Ok(())
    }

    // ── Stream HLS: segmen demi segmen ──

    /// Unduh stream HLS tanpa proses anak.
    ///
    /// Segmen diambil SATU PER SATU dalam urutan playlist. Bukan karena paralel
    /// tidak mungkin, tapi karena dua hal yang justru diminta Opsi B — resume
    /// per segmen dan `RateLimiter` global — paling mudah dibenarkan untuk satu
    /// segmen pada satu waktu. Jendela unduhan paralel bisa menyusul tanpa
    /// mengubah format berkas di disk.
    ///
    /// Hasil akhirnya concat byte: MPEG-TS memang dirancang supaya beberapa
    /// segmen yang disambung tetap menjadi aliran TS yang sah, jadi tidak ada
    /// muxer (dan tidak ada `ffmpeg`) yang dibutuhkan. Untuk fMP4, init segment
    /// ditulis paling depan lalu fragmen-fragmennya mengikuti.
    async fn download_stream(
        &self,
        info: &FileInfo,
        output_path: &Path,
        task_id: &str,
        tx: mpsc::Sender<DownloadEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let tid = task_id.to_string();
        // `num_chunks` 1 bukan rencana chunk: app.rs memakai event ini untuk
        // menyiapkan vektor `chunk_progress`, dan tanpa itu setiap
        // ChunkProgress di bawah dibuang karena indeksnya di luar vektor kosong.
        tx.send(DownloadEvent::Started {
            task_id: tid.clone(),
            num_chunks: 1,
        })
        .await
        .ok();

        // Playlist dibaca ULANG saat unduhan dimulai. Ringkasan dari probe
        // sengaja tidak memuat daftar segmen: URL segmen bisa berubah (live),
        // dan unduhan yang dilanjutkan berjam-jam kemudian butuh daftar yang
        // masih berlaku, bukan hasil parse yang sudah basi.
        let headers = RequestHeaders {
            referer: info.referer.as_deref(),
            cookie: info.cookie.as_ref(),
            user_agent: info.user_agent.as_deref(),
        };
        let (body, playlist_url) = self.fetch_text(&info.url, headers).await?;
        let media = match stream::parse_playlist(&body, &playlist_url)? {
            stream::Playlist::Media(media) => media,
            stream::Playlist::Master(_) => anyhow::bail!(
                "URL playlist sekarang membalas master playlist, bukan daftar segmen; \
                 coba probe ulang"
            ),
        };
        let external_audio = info
            .manifest
            .as_ref()
            .map(|manifest| manifest.external_audio)
            .unwrap_or(false);
        let summary = stream::ManifestSummary::from_media(&media, &playlist_url, external_audio);
        // Penolakan diperiksa terhadap playlist yang BARU dibaca: stream yang
        // saat probe belum terenkripsi bisa saja berubah, dan sebaliknya.
        if let Some(reason) = summary.blocker() {
            anyhow::bail!("{}: {reason}", summary.kind.label());
        }
        if !media.ended {
            // Playlist live tidak pernah "selesai". Yang diunduh adalah snapshot
            // segmen yang terdaftar sekarang, dan itu harus dikatakan — kalau
            // tidak user menunggu 100% yang tidak akan pernah datang.
            crate::diag::log(format!(
                "🎬 {} belum berakhir (live): {} segmen saat ini diunduh sebagai snapshot",
                crate::ui::truncate(&playlist_url, 48),
                media.segments.len()
            ));
        }
        if info
            .manifest
            .as_ref()
            .map(|manifest| manifest.container)
            .is_some_and(|container| container != summary.container)
        {
            // Nama berkas sudah tercatat di DB dan di TUI, jadi tidak diganti
            // di tengah jalan; cukup diperingatkan.
            crate::diag::log(format!(
                "⚠ container playlist berubah jadi {}, nama berkas tetap {}",
                summary.container, info.filename
            ));
        }

        let work_dir = stream_work_dir(output_path);
        tokio::fs::create_dir_all(&work_dir)
            .await
            .with_context(|| format!("Gagal membuat direktori kerja {}", work_dir.display()))?;

        // Urutan berkas = urutan putar. Init segment (`#EXT-X-MAP`) wajib paling
        // depan: tanpa header itu fragmen fMP4 sesudahnya tidak bisa diurai.
        // Rentang byte ikut dibawa: banyak playlist memotong SATU berkas besar
        // menjadi banyak segmen, dan tanpa header Range setiap segmen akan
        // mengunduh berkas itu seluruhnya.
        let mut plan: Vec<(String, &str, Option<stream::ByteRange>)> =
            Vec::with_capacity(media.segments.len() + 1);
        // Kunci tiap posisi, sejajar dengan `plan`. Disusun di sini karena IV
        // bawaan bergantung pada NOMOR segmen, dan nomor itu = nilai
        // `#EXT-X-MEDIA-SEQUENCE` + posisi segmen di dalam daftar `#EXTINF`.
        let mut pending_keys: Vec<Option<SegmentKey>> = Vec::with_capacity(plan.capacity());
        // Playlist live bergeser: indeks ke-0 hari ini bukan segmen yang sama
        // dengan indeks ke-0 saat unduhannya dijeda. Yang sudah pernah diunduh
        // sebagai live tetap memakai nama itu walau siarannya kini berakhir.
        let live = !media.ended || has_live_segments(&work_dir).await;
        if !media.init_changes.is_empty() {
            crate::diag::log(format!(
                "⚠ {}: header video berganti {} kali di tengah playlist (biasanya \
                 iklan). Pemutar yang hanya membaca header pertama bisa salah \
                 menampilkan bagian itu",
                crate::ui::truncate(&info.filename, 28),
                media.init_changes.len()
            ));
        }
        if let Some(init) = &media.init_segment {
            let name = if live {
                live_file_name("init", 0, init)
            } else if media.init_changes.is_empty() {
                stream::INIT_SEGMENT_NAME.to_string()
            } else {
                // Versi lama menyimpan header TERAKHIR sebagai `init`.
                format!("{}-utama", stream::INIT_SEGMENT_NAME)
            };
            plan.push((
                name,
                init.url.as_str(),
                init.byte_range,
            ));
            // Init segment tidak punya nomor urut sendiri, jadi kalau ia
            // terenkripsi playlist WAJIB menyebut IV (RFC 8216 §4.3.4.4).
            let request = segment_key(init.key.as_ref(), None)?;
            pending_keys.push(request);
        }
        let mut init_changes = media.init_changes.iter().peekable();
        for (index, segment) in media.segments.iter().enumerate() {
            let sequence = media.media_sequence.saturating_add(index as u64);
            while let Some((_, init)) = init_changes.next_if(|(start, _)| *start <= index) {
                let name = if live {
                    live_file_name("header", sequence, init)
                } else {
                    format!("{}-{index:05}", stream::INIT_SEGMENT_NAME)
                };
                plan.push((name, init.url.as_str(), init.byte_range));
                pending_keys.push(segment_key(init.key.as_ref(), None)?);
            }
            let name = if live {
                live_file_name("seg", sequence, segment)
            } else {
                stream::segment_name(index)
            };
            plan.push((name, segment.url.as_str(), segment.byte_range));
            let request = segment_key(segment.key.as_ref(), Some(sequence))?;
            pending_keys.push(request);
        }

        // Resume: segmen yang berkasnya sudah ada (tanpa akhiran `.part`) tidak
        // diunduh ulang. Byte-nya dihitung lebih dulu supaya progress di TUI
        // langsung benar, bukan mulai dari nol lalu melompat.
        //
        // Satu lintasan yang sama sekaligus menyusun daftar segmen yang masih
        // harus diambil, lengkap dengan `position`-nya di dalam `plan` (init
        // segment ikut terhitung). Nomor itulah yang disebut pesan error, jadi
        // nomornya tidak boleh bergeser walau pengambilannya tidak berurutan.
        let mut state = StreamState::new(plan.len());
        let mut todo: Vec<PendingSegment> = Vec::with_capacity(plan.len());
        for (position, (name, url, byte_range)) in plan.iter().enumerate() {
            let destination = work_dir.join(name);
            let size = file_size(&destination).await;
            if size > 0 {
                state.bytes += size;
                state.done += 1;
                continue;
            }
            // Isinya owned semua, termasuk URL yang di-`String` alih-alih
            // dipinjam dari `plan`. Closure yang argumennya berisi pinjaman
            // membuat future di dalamnya higher-ranked terhadap lifetime itu,
            // dan rustc lalu gagal membuktikan `Send` untuk seluruh
            // `download_stream` — errornya ("implementation of `FnOnce` is not
            // general enough") muncul jauh dari sini, di setiap `tokio::spawn`
            // yang membungkus unduhan. `cipher` diisi sesudah lintasan ini,
            // karena kunci hanya perlu diambil untuk segmen yang belum ada.
            todo.push(PendingSegment {
                position,
                url: (*url).to_string(),
                destination,
                byte_range: *byte_range,
                cipher: None,
            });
        }
        if state.done > 0 {
            crate::diag::log(format!(
                "↻ {} dari {} segmen sudah ada di disk, dilanjutkan",
                state.done, state.total
            ));
        }
        state.report(&tx, &tid, true).await;

        // Kunci AES-128 diunduh sekarang, sebelum jendela dibuka, dan hanya
        // untuk segmen yang benar-benar akan diunduh: unduhan yang dilanjutkan
        // dengan seluruh segmen sudah di disk tidak boleh menyentuh server
        // kunci sama sekali.
        //
        // Satu URI diambil SEKALI lalu dipakai bersama. Selain menghemat
        // ratusan request identik, ini juga soal kebenaran: server kunci yang
        // memakai nonce sekali pakai bisa membalas kunci BERBEDA (atau 403)
        // untuk permintaan kedua, dan segmen yang tadinya sudah benar jadi
        // tidak bisa dibuka.
        //
        // Cache-nya daftar kecil yang dipindai linear, bukan `HashMap`:
        // playlist nyata menyebut satu atau dua URI kunci.
        let mut cache: Vec<(String, [u8; aes::KEY_SIZE])> = Vec::new();
        let mut terenkripsi = 0usize;
        for pending in todo.iter_mut() {
            // Pause harus berhenti DI SINI, bukan sesudah seluruh URI selesai.
            // Playlist dengan rotasi kunci bisa menyebut puluhan URI, dan satu
            // permintaan boleh memakan 30 detik dikali empat percobaan: tanpa
            // pemeriksaan ini, menekan [p] saat fase kunci berjalan berarti
            // menunggu semuanya lebih dulu, baru unduhannya benar-benar diam.
            // Jalur keluarnya sama dengan jendela paralel di bawah — `Paused`,
            // dan resume nanti mengambil kunci hanya untuk segmen yang belum
            // ada di disk.
            if cancel.is_cancelled() {
                tx.send(DownloadEvent::Paused {
                    task_id: tid.clone(),
                })
                .await
                .ok();
                return Ok(());
            }
            let Some(request) = &pending_keys[pending.position] else {
                continue;
            };
            let uri = request.uri.clone();
            let known = cache.iter().position(|(cached, _)| *cached == uri);
            let key = match known {
                Some(index) => cache[index].1,
                None => {
                    let fetched = self.fetch_key(&uri, headers, &cancel).await?;
                    cache.push((uri.clone(), fetched));
                    fetched
                }
            };
            pending.cipher = Some(SegmentCipher {
                key,
                iv: request.iv,
            });
            terenkripsi += 1;
        }
        if terenkripsi > 0 {
            crate::diag::log(format!(
                "🔑 {} segmen AES-128, {} URI kunci diunduh",
                terenkripsi,
                cache.len()
            ));
        }

        // Jendela paralel. Paralel aman di sini karena tiga hal yang sudah
        // benar lebih dulu: nama part file diturunkan dari INDEKS segmen
        // (`segment_name`), jadi tidak mungkin ada dua penulis untuk satu
        // berkas, dan rename baru terjadi sesudah isinya utuh; penggabungan
        // membaca berkas menurut URUTAN `plan`, bukan urutan selesai; dan
        // `RateLimiter`-nya global — batas bandwidth pilihan user tetap satu
        // angka untuk seluruh jendela, bukan dikalikan per segmen.
        let window = segment_window(self.num_chunks);
        // Penghitung bersama byte yang sedang diterima di tengah segmen aktif,
        // supaya TUI menerima kemajuan halus tanpa menunggu segmen utuh selesai.
        let in_flight = Arc::new(AtomicU64::new(0));
        // Diikat lebih dulu: blok `async move` menangkap dengan memindahkan,
        // sementara token yang sama masih dibutuhkan `select!` di bawah.
        let token = &cancel;
        let live_bytes = &in_flight;
        // Di-`Box::pin` supaya `next()` di bawah selalu bisa dipakai: stream
        // hasil `buffer_unordered` tidak dijamin `Unpin`, dan `StreamExt::next`
        // menuntutnya.
        let mut results = Box::pin(
            futures_util::stream::iter(todo)
                .map(|segment| async move {
                    // Disalin lebih dulu: closure pesan error tidak boleh
                    // meminjam `segment` lagi sesudah await-nya selesai, dan
                    // nomor segmen yang disebut pesan tetap nomor menurut
                    // playlist walau segmennya selesai tidak berurutan.
                    let nomor = segment.position + 1;
                    self.fetch_segment(&segment, info, token, Arc::clone(live_bytes))
                        .await
                        .with_context(|| format!("segmen ke-{nomor} gagal"))
                })
                .buffer_unordered(window),
        );

        let mut progress_tick = tokio::time::interval(HLS_PROGRESS_INTERVAL);
        progress_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Lewati tick pertama yang langsung berbunyi agar transfer sangat cepat
        // tidak memicu laporan tengah-segmen palsu.
        progress_tick.tick().await;

        // Segmen selesai dalam urutan apa pun, tapi yang dihitung di sini hanya
        // "satu lagi selesai" — `state` tetap satu pemilik dan tidak perlu
        // dikunci. `results.next()` menghasilkan `None` untuk dua hal berbeda
        // (stream habis, atau token berbunyi lebih dulu), dan yang
        // membedakannya adalah apakah seluruh segmen sudah masuk.
        let mut dibatalkan = false;
        while !dibatalkan {
            let berikutnya = tokio::select! {
                _ = cancel.cancelled() => None,
                _ = progress_tick.tick() => {
                    let live = in_flight.load(Ordering::Relaxed);
                    if live > 0 {
                        let _ = tx.try_send(DownloadEvent::ChunkProgress {
                            task_id: tid.clone(),
                            chunk_index: 0,
                            downloaded: state.bytes.saturating_add(live),
                        });
                    }
                    continue;
                }
                item = results.next() => item,
            };
            let Some(outcome) = berikutnya else {
                dibatalkan = state.done < state.total;
                break;
            };
            match outcome? {
                SegmentOutcome::Complete(bytes) => {
                    state.bytes += bytes;
                    state.done += 1;
                }
                // Segmen ini melihat token di tengah body, sedikit lebih dulu
                // daripada `select!` di atas. Akhir ceritanya sama.
                SegmentOutcome::Cancelled => dibatalkan = true,
            }
            if !dibatalkan {
                state.report(&tx, &tid, false).await;
            }
        }
        if dibatalkan {
            // Keluar dari loop menjatuhkan stream beserta seluruh segmen yang
            // sedang terbang. Part file-nya tetap di disk dan TIDAK di-rename,
            // jadi resume tidak pernah menganggap segmen setengah jadi sebagai
            // segmen lengkap.
            tx.send(DownloadEvent::Paused {
                task_id: tid.clone(),
            })
            .await
            .ok();
            return Ok(());
        }

        tx.send(DownloadEvent::Merging {
            task_id: tid.clone(),
        })
        .await
        .ok();
        let names: Vec<String> = plan.iter().map(|(name, _, _)| name.clone()).collect();
        let merged = merge_segments(output_path, &work_dir, &names).await?;
        // Ukuran PASTI, bukan perkiraan lagi. Tanpa kiriman ini, handler
        // `Completed` di app.rs akan memakai angka perkiraan sebagai ukuran
        // berkas yang ditampilkan ke user.
        state.bytes = merged;
        state.done = state.total;
        state.report(&tx, &tid, true).await;
        crate::diag::log(format!(
            "🎬 {} segmen digabung jadi {} ({})",
            names.len(),
            crate::ui::truncate(&info.filename, 28),
            crate::app::format_bytes(merged)
        ));
        tx.send(DownloadEvent::Completed { task_id: tid })
            .await
            .ok();
        Ok(())
    }

    /// Unduh satu segmen sampai lengkap, dengan retry untuk kegagalan sementara.
    ///
    /// Part file hanya di-rename setelah seluruh segmen masuk dan di-flush,
    /// jadi berkas tanpa akhiran `.part` selalu berarti "segmen ini utuh" —
    /// itulah penanda resume-nya, dan alasan satu segmen yang terpotong tidak
    /// pernah masuk ke hasil penggabungan. Untuk segmen terenkripsi "utuh"
    /// berarti juga sudah TERDEKRIPSI: isi direktori kerja selalu plaintext,
    /// jadi resume tidak pernah menggabungkan ciphertext dengan plaintext.
    async fn fetch_segment(
        &self,
        segment: &PendingSegment,
        info: &FileInfo,
        cancel: &CancellationToken,
        in_flight: Arc<AtomicU64>,
    ) -> Result<SegmentOutcome> {
        let part_path = segment_part_path(&segment.destination);
        let mut attempt = 0u32;
        loop {
            // Satu percobaan = satu future yang dibuat dari nol: part file
            // ditulis ulang tiap percobaan, jadi tidak ada state yang dibawa
            // antar percobaan kecuali nomor attempt di atas.
            let percobaan =
                self.fetch_segment_once(segment, &part_path, info, cancel, Arc::clone(&in_flight));
            match percobaan.await {
                Ok(SegmentOutcome::Cancelled) => return Ok(SegmentOutcome::Cancelled),
                Ok(SegmentOutcome::Complete(bytes)) => {
                    tokio::fs::rename(&part_path, &segment.destination).await?;
                    return Ok(SegmentOutcome::Complete(bytes));
                }
                Err(error) => {
                    if cancel.is_cancelled() {
                        return Ok(SegmentOutcome::Cancelled);
                    }
                    attempt += 1;
                    // 4xx permanen (403/404/410) pada segmen hampir selalu
                    // berarti token URL-nya kedaluwarsa: retry hanya menunda
                    // pesan error yang justru perlu dibaca user.
                    if !is_transient_error(&error) || attempt >= MAX_SEGMENT_ATTEMPTS {
                        return Err(error);
                    }
                    crate::diag::log(format!(
                        "↻ {} dicoba ulang ({attempt}/{}): {error}",
                        crate::ui::truncate(&segment.url, 48),
                        MAX_SEGMENT_ATTEMPTS
                    ));
                    let backoff = retry_backoff(attempt, segment.position, &error);
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = cancel.cancelled() => return Ok(SegmentOutcome::Cancelled),
                    }
                }
            }
        }
    }

    /// Satu percobaan mengambil satu segmen ke part file-nya.
    ///
    /// Untuk segmen terenkripsi, byte yang datang dari jaringan adalah
    /// ciphertext dan yang ditulis ke part file adalah plaintext-nya. Dekripsi
    /// dibatch per `DECRYPT_BATCH_SIZE` dan dijalankan di blocking threadpool
    /// supaya loop jaringan tidak tertahan komputasi AES software, tanpa perlu
    /// menahan seluruh segmen utuh di memori.
    async fn fetch_segment_once(
        &self,
        segment: &PendingSegment,
        part_path: &Path,
        info: &FileInfo,
        cancel: &CancellationToken,
        in_flight: Arc<AtomicU64>,
    ) -> Result<SegmentOutcome> {
        let url = segment.url.as_str();
        let byte_range = segment.byte_range;
        let mut request = with_context_headers(
            self.client.get(url),
            url,
            RequestHeaders {
                referer: info.referer.as_deref(),
                cookie: info.cookie.as_ref(),
                user_agent: info.user_agent.as_deref(),
            },
        );
        if let Some(range) = byte_range {
            request = request.header("Range", range.header_value());
        }
        let resp = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(SegmentOutcome::Cancelled),
            result = request.send() => result
                .with_context(|| format!("gagal menghubungi {}", crate::ui::truncate(url, 48)))?,
        };
        let status = resp.status();
        if !status.is_success() {
            if is_retryable_status(status) {
                return Err(transient_after(
                    format!("HTTP {status}"),
                    retry_after_header(&resp),
                ));
            }
            anyhow::bail!("HTTP {status}");
        }
        // Segmen ber-Range wajib dibalas 206. Server yang mengabaikan Range
        // mengirim SELURUH berkas dengan 200, dan menyimpannya berarti satu
        // berkas besar ditulis sekali per segmen lalu digabung — hasilnya
        // berukuran berlipat dan tidak bisa diputar. Menolak di sini jauh lebih
        // murah daripada menjelaskan berkas raksasa itu sesudahnya.
        if let Some(range) = byte_range {
            if status != reqwest::StatusCode::PARTIAL_CONTENT {
                anyhow::bail!(
                    "server membalas {status} untuk Range {}, bukan 206; \
                     segmen yang berbagi berkas tidak bisa dipisah",
                    range.header_value()
                );
            }
            // 206 untuk rentang yang BERBEDA sama buruknya dengan 200: byte
            // yang ditulis bukan byte milik segmen ini.
            if let Some(start) = content_range_start(&resp) {
                if start != range.offset {
                    anyhow::bail!(
                        "server mengirim rentang mulai byte {start}, diminta {}",
                        range.offset
                    );
                }
            }
        }

        // Part file dibuat ulang setiap percobaan: segmen yang terpotong tidak
        // boleh di-append, karena concat menuntut tiap segmen utuh.
        let file = File::create(part_path).await?;
        let mut writer = BufWriter::with_capacity(WRITE_BUF_SIZE, file);
        let mut chunks = resp.bytes_stream();
        // Dua penghitung yang berbeda dan tidak boleh ditukar: `written` adalah
        // byte CIPHERTEXT yang datang dari jaringan (dipakai memeriksa panjang
        // `#EXT-X-BYTERANGE` dan batas bandwidth), `disimpan` adalah byte
        // PLAINTEXT yang masuk part file (dipakai progress dan hasil akhir).
        let mut written = 0u64;
        let mut disimpan = 0u64;
        let mut live_guard = InFlightGuard::new(in_flight);
        let mut decrypt_state: Option<(SegmentDecryptor, Vec<u8>, Vec<u8>)> = segment
            .cipher
            .map(|cipher| (SegmentDecryptor::new(cipher), Vec::new(), Vec::new()));
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    drop(writer);
                    return Ok(SegmentOutcome::Cancelled);
                }
                item = chunks.next() => item,
            };
            let Some(chunk) = next else {
                break;
            };
            let data = chunk.context("koneksi segmen terputus")?;
            match decrypt_state.take() {
                Some((dec, mut cbuf, pbuf)) => {
                    cbuf.extend_from_slice(&data);
                    decrypt_state = Some(if cbuf.len() >= DECRYPT_BATCH_SIZE {
                        let (dec, mut cbuf, pbuf) = decrypt_batch(dec, cbuf, pbuf, false).await?;
                        cbuf.clear();
                        if !pbuf.is_empty() {
                            writer.write_all(&pbuf).await?;
                            let plain_len = pbuf.len() as u64;
                            disimpan += plain_len;
                            live_guard.add(plain_len);
                        }
                        (dec, cbuf, pbuf)
                    } else {
                        (dec, cbuf, pbuf)
                    });
                }
                None => {
                    writer.write_all(&data).await?;
                    let len = data.len() as u64;
                    disimpan += len;
                    live_guard.add(len);
                }
            }
            written += data.len() as u64;
            // Limiter yang sama dengan unduhan berkas: batas di config berlaku
            // untuk TOTAL bandwidth aplikasi, bukan per-unduhan. Yang dihitung
            // adalah byte jaringan, jadi enkripsi tidak membuatnya lebih murah.
            if !self.limiter.is_unlimited() {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        drop(writer);
                        return Ok(SegmentOutcome::Cancelled);
                    }
                    _ = self.limiter.acquire(data.len() as u64) => {}
                }
            }
        }
        if let Some(range) = byte_range {
            // Panjang segmen diketahui persis dari playlist, jadi jawaban yang
            // terputus dikenali di sini — bukan dari video yang patah sesudah
            // ratusan segmen digabung.
            if written != range.length {
                return Err(transient(format!(
                    "segmen terpotong: {written} dari {} byte",
                    range.length
                )));
            }
        }
        if written == 0 {
            // Segmen kosong hampir selalu jawaban server yang terpotong.
            return Err(transient("server mengirim segmen kosong"));
        }
        // Blok terakhir baru bisa dikerjakan di sini: padding PKCS#7 ada di
        // blok itu, jadi panjang plaintext yang sebenarnya baru diketahui
        // sesudah seluruh ciphertext masuk.
        if let Some((dec, cbuf, pbuf)) = decrypt_state.take() {
            let (_, _, pbuf) = decrypt_batch(dec, cbuf, pbuf, true).await?;
            if !pbuf.is_empty() {
                writer.write_all(&pbuf).await?;
                let plain_len = pbuf.len() as u64;
                disimpan += plain_len;
                live_guard.add(plain_len);
            }
        }
        // Flush sebelum rename (tanpa fsync per segmen: ratusan/ribuan fsync
        // menghambat I/O disk pada SSD/HDD). `merge_segments_blocking` tetap
        // memanggil `sync_all()` penuh pada berkas akhir dan direktori sebelum
        // direktori segmen dihapus, dan `download_stream` mengulang segmen 0
        // byte saat resume.
        writer.flush().await?;
        drop(writer);
        live_guard.clear();
        Ok(SegmentOutcome::Complete(disimpan))
    }

    /// Unduh kunci AES-128 untuk segmen terenkripsi, dengan retry untuk
    /// kegagalan sementara.
    ///
    /// Kunci diambil SEKALI per URI, bukan sekali per segmen: playlist biasa
    /// menyebut satu URI untuk ratusan segmen, dan beberapa server kunci memakai
    /// nonce sekali pakai — permintaan kedua bisa dibalas kunci yang berbeda atau
    /// 403, yang akan merusak segmen yang sudah benar.
    async fn fetch_key(
        &self,
        url: &str,
        headers: RequestHeaders<'_>,
        cancel: &CancellationToken,
    ) -> Result<[u8; aes::KEY_SIZE]> {
        let mut attempt = 0u32;
        loop {
            match self.fetch_key_once(url, headers).await {
                Ok(key) => return Ok(key),
                Err(error) => {
                    if cancel.is_cancelled() {
                        return Err(error);
                    }
                    attempt += 1;
                    if !is_transient_error(&error) || attempt >= MAX_SEGMENT_ATTEMPTS {
                        return Err(error);
                    }
                    crate::diag::log(format!(
                        "↻ kunci {} dicoba ulang ({attempt}/{}): {error}",
                        crate::ui::truncate(url, 48),
                        MAX_SEGMENT_ATTEMPTS
                    ));
                    let backoff = retry_backoff(attempt, 0, &error);
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = cancel.cancelled() => return Err(error),
                    }
                }
            }
        }
    }

    /// Satu percobaan mengambil kunci.
    ///
    /// Batas ukuran jawabannya kecil dengan sengaja. Kunci AES-128 SELALU 16
    /// byte, jadi jawaban yang jauh lebih besar hampir pasti bukan kunci:
    /// halaman login, pesan galat CDN yang dibungkus HTTP 200, atau redirect ke
    /// beranda. Menyimpan 200 KB hanya untuk mendapati kuncinya salah membuang
    /// memori dan menutupi penyebabnya, karena 16 byte pertama HTML itu akan
    /// dipakai sebagai kunci dan gejalanya jadi "padding rusak" di segmen.
    async fn fetch_key_once(
        &self,
        url: &str,
        headers: RequestHeaders<'_>,
    ) -> Result<[u8; aes::KEY_SIZE]> {
        let resp = with_context_headers(self.client.get(url), url, headers)
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
            .with_context(|| format!("gagal menghubungi {}", crate::ui::truncate(url, 48)))?;
        let status = resp.status();
        if !status.is_success() {
            if is_retryable_status(status) {
                return Err(transient_after(
                    format!("HTTP {status} saat mengambil kunci"),
                    retry_after_header(&resp),
                ));
            }
            anyhow::bail!("HTTP {status} saat mengambil kunci AES-128");
        }
        // Ditolak SEBELUM body-nya dibaca: server yang menjawab URI kunci
        // dengan halaman login bisa mengirim ratusan kilobyte, dan mengunduh
        // itu hanya untuk mendapati panjangnya bukan 16 byte membuang memori
        // sekaligus menunda pesan error-nya sampai ke user.
        //
        // Tanpa header `Content-Length` pemeriksaan ini lolos sendiri dan
        // panjang yang sebenarnya ketahuan dari pemeriksaan "harus 16 byte" di
        // bawah — sama jelasnya, hanya saja sesudah body-nya sudah masuk.
        let declared = resp.content_length().unwrap_or(0);
        if declared > MAX_KEY_BYTES {
            anyhow::bail!(
                "server kunci mengaku mengirim {declared} byte, di atas batas \
                 {MAX_KEY_BYTES} byte; kemungkinan halaman HTML, bukan kunci"
            );
        }
        // `Content-Length` tidak selalu ada — jawaban `Transfer-Encoding:
        // chunked` tidak menyebutkannya — jadi pagar di atas tidak selalu bisa
        // dibaca sebelum body. Batas yang sama ditegakkan lagi sambil body
        // diterima, persis pola `fetch_text` untuk manifest. Tanpa ini, URI
        // kunci yang dibelokkan ke halaman error berukuran ratusan megabyte
        // ditelan seluruhnya lebih dulu, dan memori itu tidak membeli apa pun:
        // jawabannya tetap ditolak karena panjangnya bukan 16 byte.
        let mut bytes: Vec<u8> = Vec::with_capacity(aes::KEY_SIZE);
        let mut chunks = resp.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let data = chunk.context("gagal membaca kunci")?;
            // Kunci ikut dihitung ke batas bandwidth: byte yang benar-benar
            // lewat jaringan harus selalu terlihat oleh limiter, sekecil apa pun.
            self.limiter.acquire(data.len() as u64).await;
            bytes.extend_from_slice(&data);
            if bytes.len() as u64 > MAX_KEY_BYTES {
                anyhow::bail!(
                    "jawaban server kunci sudah melewati {MAX_KEY_BYTES} byte dan \
                     masih berlanjut; kemungkinan halaman HTML, bukan kunci"
                );
            }
        }
        if bytes.len() != aes::KEY_SIZE {
            // Pesan ini menyebut ukuran apa adanya karena penyebabnya hampir
            // selalu terlihat dari angkanya: 0 byte = kunci kosong, belasan
            // sampai ribuan byte = halaman error atau JSON pembungkus.
            anyhow::bail!(
                "kunci dari {} berukuran {} byte, seharusnya {} byte",
                crate::ui::truncate(url, 48),
                bytes.len(),
                aes::KEY_SIZE
            );
        }
        let mut key = [0u8; aes::KEY_SIZE];
        key.copy_from_slice(&bytes);
        Ok(key)
    }

    // ── Chunked ──

    async fn download_chunked(
        &self,
        info: &FileInfo,
        output_path: &Path,
        num_chunks: usize,
        task_id: &str,
        tx: mpsc::Sender<DownloadEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        self.download_chunked_with_config(
            info,
            output_path,
            num_chunks,
            task_id,
            tx,
            cancel,
            MIN_STEAL_HALF_BYTES,
            MAX_DYNAMIC_SEGMENTS,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_chunked_with_config(
        &self,
        info: &FileInfo,
        output_path: &Path,
        num_chunks: usize,
        task_id: &str,
        tx: mpsc::Sender<DownloadEvent>,
        cancel: CancellationToken,
        min_split_half: u64,
        max_segments: usize,
    ) -> Result<()> {
        let total_size = info.total_size;
        let part_path = unified_part_path(output_path);
        // Bila ada unduhan v0.21.0 yang berhenti di tengah jalan (`.part.N`),
        // migrasikan sekali ke `.dlm-part` + sidecar `dlm-pwrite-v1`.
        migrate_legacy_parts_if_present(output_path, total_size, num_chunks).await;

        let saved_state = if file_size(&part_path).await == total_size {
            load_pwrite_layout(output_path, total_size).await
        } else {
            None
        };
        let resumed = saved_state.is_some();
        let offset_file = open_or_create_pwrite_file(&part_path, total_size, resumed).await?;
        let coordinator = match saved_state {
            Some(saved) => WorkCoordinator::from_saved(
                saved,
                total_size,
                num_chunks,
                min_split_half,
                max_segments,
            ),
            None => {
                // Jangan sampai sidecar lama yang tidak cocok ikut terpakai.
                let _ = tokio::fs::remove_file(chunk_layout_path(output_path)).await;
                WorkCoordinator::new(
                    chunk_plan(total_size, num_chunks),
                    total_size,
                    num_chunks,
                    min_split_half,
                    max_segments,
                )
            }
        };
        let remote = if resumed {
            load_remote_identity(output_path).await
        } else {
            // Tidak ada byte lama yang dipakai, jadi identitas lama tidak
            // berlaku untuk unduhan ini.
            remove_remote_identity(output_path).await;
            None
        };
        let coordinator = Arc::new(Mutex::new(coordinator));
        let layout_lock = Arc::new(Mutex::new(()));
        // Token anak: pembatalan user pada `cancel` otomatis membatalkan semua
        // chunk, dan bila SATU chunk gagal permanen kita membatalkan
        // `chunk_cancel` agar chunk lain langsung meng-flush buffer lalu keluar
        // bersih (tanpa `abort()` mendadak yang membuang buffer tulis).
        let chunk_cancel = cancel.child_token();
        let shared = ChunkShared {
            tx: tx.clone(),
            cancel: chunk_cancel.clone(),
            task_id: task_id.to_string(),
            // Satu limiter yang sama untuk SEMUA chunk dan SEMUA task:
            // limit di config berlaku untuk total bandwidth aplikasi,
            // bukan per-unduhan.
            limiter: Arc::clone(&self.limiter),
            referer: info.referer.clone(),
            cookie: info.cookie.clone(),
            user_agent: info.user_agent.clone(),
            coordinator: Arc::clone(&coordinator),
            layout_lock: Arc::clone(&layout_lock),
            output_path: output_path.to_path_buf(),
            total_size,
            offset_file: Arc::clone(&offset_file),
            persist_epoch: Instant::now(),
            last_persist_ms: Arc::new(AtomicU64::new(0)),
            remote: Arc::new(Mutex::new(remote)),
        };
        if resumed {
            emit_bucket_progress(&shared, true).await;
        } else {
            // Simpan layout awal agar crash sesaat sesudah chunk pertama menulis
            // tetap punya peta range yang sah.
            persist_layout(&shared, true).await;
        }

        let mut join_set: JoinSet<(usize, Result<()>)> = JoinSet::new();
        for worker_index in 0..num_chunks {
            let client = self.client.clone();
            let url = info.url.clone();
            let worker_shared = shared.clone();
            // Tanpa stagger untuk <= 8 koneksi agar ramp-up langsung penuh;
            // stagger ringan hanya dipakai saat koneksi > 8.
            let delay = if num_chunks > 8 {
                Duration::from_millis((worker_index as u64 * 10).min(150))
            } else {
                Duration::ZERO
            };
            join_set.spawn(run_chunk_worker(
                worker_index,
                client,
                url,
                delay,
                worker_shared,
            ));
        }

        let mut first_error: Option<anyhow::Error> = None;
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok((_, Ok(()))) => {}
                Ok((i, Err(e))) => {
                    if !cancel.is_cancelled() && first_error.is_none() {
                        // Pertahankan rantai error (`context`, BUKAN format
                        // string `{:#}`): tanpa ini `TransientError` dan
                        // `reqwest::Error` terhapus sehingga retry di `app.rs`
                        // tidak pernah berjalan untuk unduhan multi-chunk.
                        first_error = Some(e.context(format!("Chunk {i} gagal")));
                        chunk_cancel.cancel();
                    }
                }
                Err(e) => {
                    if !cancel.is_cancelled() && first_error.is_none() {
                        first_error = Some(anyhow::anyhow!("Chunk worker gagal: {e}"));
                        chunk_cancel.cancel();
                    }
                }
            }
        }

        // Pastikan state terbaru tersimpan ke sidecar bila ada split/jeda/gagal.
        persist_layout(&shared, true).await;

        if cancel.is_cancelled() {
            tx.send(DownloadEvent::Paused {
                task_id: task_id.to_string(),
            })
            .await
            .ok();
            return Ok(());
        }

        if let Some(err) = first_error {
            return Err(err);
        }

        if !coordinator
            .lock()
            .await
            .all_segments_flushed_and_done(total_size)
        {
            anyhow::bail!("Unduhan belum lengkap sebelum finalisasi — rename dibatalkan");
        }
        // Lepas seluruh referensi `offset_file` di `shared` sebelum finalisasi
        // supaya fd benar-benar tertutup sesudah `sync_all()` dan sebelum `rename`.
        drop(shared);
        tx.send(DownloadEvent::Merging {
            task_id: task_id.to_string(),
        })
        .await
        .ok();
        finalize_pwrite_file(output_path, &part_path, total_size, offset_file).await?;
        tx.send(DownloadEvent::Completed {
            task_id: task_id.to_string(),
        })
        .await
        .ok();
        Ok(())
    }
}

// ═══════════════════════════════════════════
//  DYNAMIC SEGMENTATION (WORK STEALING)
// ═══════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegState {
    Pending,
    Active,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SavedSegment {
    part_id: usize,
    start: u64,
    end: u64,
    flushed: u64,
}

#[derive(Debug, Clone)]
struct DynamicSegment {
    part_id: usize,
    start: u64,
    end: u64,
    /// Byte yang sudah direservasi oleh worker pemilik agar work stealing tidak
    /// memotong di bawah byte yang sedang berada di buffer memori.
    /// Selalu memenuhi `0 <= flushed <= claimed <= end - start + 1`.
    claimed: u64,
    /// Byte yang sudah benar-benar tertulis lewat `pwrite` ke `.dlm-part`.
    /// Hanya nilai ini yang dipersisten ke sidecar untuk resume yang aman.
    flushed: u64,
    state: SegState,
}

impl DynamicSegment {
    fn len(&self) -> u64 {
        self.end.saturating_sub(self.start).saturating_add(1)
    }

    fn remaining(&self) -> u64 {
        self.len().saturating_sub(self.claimed)
    }

    fn to_chunk_info(&self) -> ChunkInfo {
        ChunkInfo {
            index: self.part_id,
            start: self.start,
            end: self.end,
            size: self.len(),
        }
    }

    fn to_saved(&self) -> SavedSegment {
        SavedSegment {
            part_id: self.part_id,
            start: self.start,
            end: self.end,
            flushed: self.flushed.min(self.len()),
        }
    }
}

/// Koordinator range dinamis untuk work stealing dan penulisan langsung (`pwrite`).
///
/// Seluruh segmen dipartisi rapat di `[0, total_size - 1]` tanpa celah maupun
/// tumpang tindih. Saat worker kehabisan tugas, sisa segmen aktif terbesar
/// (bila >= `2 * min_split_half`) dibelah tepat di atas byte yang sudah
/// diklaim pemiliknya, sehingga kedua worker tidak pernah menulis offset yang
/// sama di `.dlm-part`. Progres dilaporkan lewat proyeksi interval ke bucket
/// awal (`0..num_chunks`) agar jumlah `chunk_progress` di `App` selalu tepat.
struct WorkCoordinator {
    min_split_half: u64,
    max_segments: usize,
    segments: Vec<DynamicSegment>,
    next_part_id: usize,
    buckets: Vec<ChunkInfo>,
    last_sent: Vec<u64>,
    last_report: Instant,
    last_persist: Instant,
    state_dirty: bool,
}

impl WorkCoordinator {
    fn new(
        initial_chunks: Vec<ChunkInfo>,
        total_size: u64,
        num_buckets: usize,
        min_split_half: u64,
        max_segments: usize,
    ) -> Self {
        let saved = initial_chunks
            .into_iter()
            .map(|c| SavedSegment {
                part_id: c.index,
                start: c.start,
                end: c.end,
                flushed: 0,
            })
            .collect();
        Self::from_saved(saved, total_size, num_buckets, min_split_half, max_segments)
    }

    fn from_saved(
        saved_segments: Vec<SavedSegment>,
        total_size: u64,
        num_buckets: usize,
        min_split_half: u64,
        max_segments: usize,
    ) -> Self {
        let next_part_id = saved_segments
            .iter()
            .map(|c| c.part_id)
            .max()
            .map(|m| m.saturating_add(1))
            .unwrap_or(0);
        let segments = saved_segments
            .into_iter()
            .map(|s| {
                let len = s.end.saturating_sub(s.start).saturating_add(1);
                let flushed = s.flushed.min(len);
                let state = if flushed == len {
                    SegState::Done
                } else {
                    SegState::Pending
                };
                DynamicSegment {
                    part_id: s.part_id,
                    start: s.start,
                    end: s.end,
                    claimed: flushed,
                    flushed,
                    state,
                }
            })
            .collect();
        let buckets = chunk_plan(total_size, num_buckets);
        let last_sent = vec![u64::MAX; buckets.len()];
        Self {
            min_split_half: min_split_half.max(1),
            max_segments: max_segments.max(1),
            segments,
            next_part_id,
            buckets,
            last_sent,
            last_report: Instant::now(),
            last_persist: Instant::now(),
            state_dirty: true,
        }
    }

    /// Ambil segmen `Pending` berikutnya, atau belah sisa terbesar dari
    /// segmen `Active`. Mengembalikan `(segmen, apakah_hasil_split)`.
    fn claim_next_or_split(&mut self) -> Option<(ChunkInfo, bool)> {
        if let Some(seg) = self
            .segments
            .iter_mut()
            .find(|s| s.state == SegState::Pending)
        {
            seg.state = SegState::Active;
            return Some((seg.to_chunk_info(), false));
        }
        if self.segments.len() >= self.max_segments {
            return None;
        }
        let min_remaining = self.min_split_half.saturating_mul(2);
        let (victim_idx, remaining) = self
            .segments
            .iter()
            .enumerate()
            .filter(|(_, s)| s.state == SegState::Active)
            .map(|(i, s)| (i, s.remaining()))
            .max_by_key(|&(_, rem)| rem)?;
        if remaining < min_remaining {
            return None;
        }
        let half = remaining / 2;
        if half == 0 {
            return None;
        }
        let new_part_id = self.next_part_id;
        self.next_part_id = self.next_part_id.saturating_add(1);
        let victim = &mut self.segments[victim_idx];
        let new_end = victim.end;
        let new_start = victim
            .start
            .saturating_add(victim.claimed)
            .saturating_add(half);
        victim.end = new_start - 1;
        let new_seg = DynamicSegment {
            part_id: new_part_id,
            start: new_start,
            end: new_end,
            claimed: 0,
            flushed: 0,
            state: SegState::Active,
        };
        let info = new_seg.to_chunk_info();
        self.segments.push(new_seg);
        self.state_dirty = true;
        Some((info, true))
    }

    /// Cari indeks `Vec` dan batas segmen sekali saat attempt dimulai.
    ///
    /// `self.segments` bersifat append-only (tidak pernah menghapus atau
    /// mengurut ulang elemen), sehingga indeks `Vec` stabil sepanjang unduhan
    /// dan seluruh operasi hot-path berjalan `O(1)`.
    fn segment_lookup(&self, part_id: usize) -> Option<(usize, u64, u64, u64, u64)> {
        let (idx, seg) = self
            .segments
            .iter()
            .enumerate()
            .find(|(_, s)| s.part_id == part_id)?;
        Some((idx, seg.start, seg.end, seg.len(), seg.flushed))
    }

    fn segment_len_at(&self, seg_idx: usize) -> u64 {
        self.segments
            .get(seg_idx)
            .map(DynamicSegment::len)
            .unwrap_or(0)
    }

    fn segment_flushed(&self, part_id: usize) -> u64 {
        self.segments
            .iter()
            .find(|s| s.part_id == part_id)
            .map(|s| s.flushed)
            .unwrap_or(0)
    }

    /// Klaim byte yang baru diterima DAN hitung pembaruan progress TUI dalam
    /// satu akuisisi mutex. Saat belum melewati `PROGRESS_INTERVAL`, `Vec`
    /// yang dikembalikan kosong (tanpa alokasi heap).
    fn claim_bytes_and_progress_at(
        &mut self,
        seg_idx: usize,
        available: u64,
    ) -> (u64, bool, Vec<(usize, u64)>) {
        let Some(seg) = self.segments.get_mut(seg_idx) else {
            return (0, true, Vec::new());
        };
        let remaining = seg.remaining();
        let take = available.min(remaining);
        seg.claimed = seg.claimed.saturating_add(take);
        let finished = seg.claimed >= seg.len();
        let updates = self.changed_buckets(false);
        (take, finished, updates)
    }

    #[cfg(test)]
    fn claim_bytes(&mut self, part_id: usize, available: u64) -> (u64, bool) {
        let Some(seg_idx) = self.segments.iter().position(|s| s.part_id == part_id) else {
            return (0, true);
        };
        let Some(seg) = self.segments.get_mut(seg_idx) else {
            return (0, true);
        };
        let remaining = seg.remaining();
        let take = available.min(remaining);
        seg.claimed = seg.claimed.saturating_add(take);
        let finished = seg.claimed >= seg.len();
        (take, finished)
    }

    fn set_flushed_at(&mut self, seg_idx: usize, flushed: u64) -> (u64, u64) {
        let Some(seg) = self.segments.get_mut(seg_idx) else {
            return (0, 0);
        };
        let len = seg.len();
        let clamped = flushed.min(len);
        if clamped != seg.flushed {
            seg.flushed = clamped;
            self.state_dirty = true;
        }
        seg.claimed = seg.claimed.max(seg.flushed);
        (seg.end, len)
    }

    fn rollback_claimed_to_flushed_at(&mut self, seg_idx: usize) -> (u64, u64) {
        let Some(seg) = self.segments.get_mut(seg_idx) else {
            return (0, 0);
        };
        let len = seg.len();
        seg.claimed = seg.flushed.min(len);
        (seg.flushed, len)
    }

    fn rollback_claimed_to_flushed(&mut self, part_id: usize) -> (u64, u64) {
        let Some(seg_idx) = self.segments.iter().position(|s| s.part_id == part_id) else {
            return (0, 0);
        };
        self.rollback_claimed_to_flushed_at(seg_idx)
    }

    fn mark_done_at(&mut self, seg_idx: usize) {
        if let Some(seg) = self.segments.get_mut(seg_idx) {
            let len = seg.len();
            seg.claimed = len;
            seg.flushed = len;
            seg.state = SegState::Done;
            self.state_dirty = true;
        }
    }

    #[cfg(test)]
    fn mark_done(&mut self, part_id: usize) {
        if let Some(seg_idx) = self.segments.iter().position(|s| s.part_id == part_id) {
            self.mark_done_at(seg_idx);
        }
    }

    fn all_segments_flushed_and_done(&self, total_size: u64) -> bool {
        let sorted = self.sorted_saved();
        if sorted.is_empty() {
            return false;
        }
        let mut cursor = 0u64;
        for seg in &sorted {
            let len = seg.end.saturating_sub(seg.start).saturating_add(1);
            if seg.start != cursor || seg.flushed != len {
                return false;
            }
            cursor = seg.end.saturating_add(1);
        }
        cursor == total_size
            && self
                .segments
                .iter()
                .all(|seg| seg.state == SegState::Done && seg.flushed == seg.len())
    }

    fn sorted_saved(&self) -> Vec<SavedSegment> {
        let mut list: Vec<SavedSegment> =
            self.segments.iter().map(DynamicSegment::to_saved).collect();
        list.sort_by_key(|c| c.start);
        list
    }

    fn changed_buckets(&mut self, force: bool) -> Vec<(usize, u64)> {
        if !force && self.last_report.elapsed() < PROGRESS_INTERVAL {
            return Vec::new();
        }
        self.last_report = Instant::now();
        let intervals = self
            .segments
            .iter()
            .filter(|seg| seg.claimed > 0)
            .map(|seg| (seg.start, seg.claimed));
        let totals = project_intervals_to_buckets(&self.buckets, intervals);
        let mut updates = Vec::new();
        for (i, total) in totals.into_iter().enumerate() {
            if force || self.last_sent[i] != total {
                self.last_sent[i] = total;
                updates.push((i, total));
            }
        }
        updates
    }

    #[cfg(test)]
    fn sorted_chunks(&self) -> Vec<ChunkInfo> {
        let mut list: Vec<ChunkInfo> = self
            .segments
            .iter()
            .map(DynamicSegment::to_chunk_info)
            .collect();
        list.sort_by_key(|c| c.start);
        list
    }
}

fn project_intervals_to_buckets(
    buckets: &[ChunkInfo],
    intervals: impl IntoIterator<Item = (u64, u64)>,
) -> Vec<u64> {
    let mut totals = vec![0u64; buckets.len()];
    for (start, len) in intervals {
        if len == 0 {
            continue;
        }
        let end_excl = start.saturating_add(len);
        for (i, bucket) in buckets.iter().enumerate() {
            let b_end_excl = bucket.start.saturating_add(bucket.size);
            let lo = start.max(bucket.start);
            let hi = end_excl.min(b_end_excl);
            if hi > lo {
                totals[i] = totals[i].saturating_add(hi - lo);
            }
        }
    }
    totals
}

/// Baca progres awal per bucket dari sidecar `dlm-pwrite-v1` (jika berkas
/// `.dlm-part` utuh), atau jatuh kembali ke ukuran berkas `.part.N` lama.
///
/// Dipakai handler `DownloadEvent::Started` di `app.rs` agar resume/retry
/// unduhan `pwrite` tidak pernah sempat mereset tampilan progress bar ke 0%.
pub fn seed_chunk_progress_sync(
    output_path: &Path,
    total_size: u64,
    num_chunks: usize,
) -> Vec<u64> {
    let count = num_chunks.max(1);
    if total_size > 0 {
        let part_len = std::fs::metadata(unified_part_path(output_path))
            .map(|m| m.len())
            .unwrap_or(0);
        if part_len == total_size {
            if let Ok(text) = std::fs::read_to_string(chunk_layout_path(output_path)) {
                if let Some(saved) = parse_pwrite_layout(&text, total_size) {
                    let buckets = chunk_plan(total_size, count);
                    let intervals = saved
                        .into_iter()
                        .filter(|s| s.flushed > 0)
                        .map(|s| (s.start, s.flushed));
                    return project_intervals_to_buckets(&buckets, intervals);
                }
            }
        }
    }
    let sizes: Vec<u64> = if total_size > 0 {
        chunk_plan(total_size, count)
            .into_iter()
            .map(|c| c.size)
            .collect()
    } else {
        Vec::new()
    };
    (0..count)
        .map(|i| {
            let on_disk = part_file_size_sync(output_path, i);
            if total_size == 0 {
                on_disk
            } else {
                on_disk.min(*sizes.get(i).unwrap_or(&0))
            }
        })
        .collect()
}

/// Path berkas unduhan sementara tunggal untuk penulisan offset langsung (`pwrite`).
///
/// Seluruh chunk menulis paralel langsung ke offset masing-masing di berkas ini,
/// sehingga tidak ada berkas `.part.N` terpisah maupun fase penyalinan/merge 2×.
/// Saat seluruh segmen lengkap, berkas ini di-`fsync` lalu di-`rename` atomik
/// menjadi `output_path`.
pub fn unified_part_path(output_path: &Path) -> PathBuf {
    let mut s = output_path.as_os_str().to_os_string();
    s.push(".dlm-part");
    PathBuf::from(s)
}

fn unified_part_migrate_path(output_path: &Path) -> PathBuf {
    let mut s = unified_part_path(output_path).into_os_string();
    s.push(".migrate");
    PathBuf::from(s)
}

/// Path sidecar state segmen dinamis (`<nama>.dlm-chunks`) untuk resume aman
/// dengan penulisan offset langsung (`pwrite`) dan work stealing.
pub fn chunk_layout_path(output_path: &Path) -> PathBuf {
    let mut s = output_path.as_os_str().to_os_string();
    s.push(".dlm-chunks");
    PathBuf::from(s)
}

fn chunk_layout_tmp_path(output_path: &Path) -> PathBuf {
    let mut s = chunk_layout_path(output_path).into_os_string();
    s.push(".tmp");
    PathBuf::from(s)
}

fn serialize_pwrite_layout(total_size: u64, segments: &[SavedSegment]) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let _ = writeln!(out, "{PWRITE_LAYOUT_HEADER} {total_size}");
    for seg in segments {
        let _ = writeln!(
            out,
            "{}:{}:{}:{}",
            seg.part_id, seg.start, seg.end, seg.flushed
        );
    }
    out
}

fn parse_pwrite_layout(text: &str, total_size: u64) -> Option<Vec<SavedSegment>> {
    if total_size == 0 {
        return None;
    }
    let mut lines = text.lines();
    let header = lines.next()?.trim();
    let expected_header = format!("{PWRITE_LAYOUT_HEADER} {total_size}");
    if header != expected_header {
        return None;
    }
    let mut segments = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split(':');
        let part_id: usize = parts.next()?.parse().ok()?;
        let start: u64 = parts.next()?.parse().ok()?;
        let end: u64 = parts.next()?.parse().ok()?;
        let flushed: u64 = parts.next()?.parse().ok()?;
        let len = end.saturating_sub(start).saturating_add(1);
        if parts.next().is_some()
            || start > end
            || end >= total_size
            || flushed > len
            || !seen_ids.insert(part_id)
        {
            return None;
        }
        segments.push(SavedSegment {
            part_id,
            start,
            end,
            flushed,
        });
    }
    if segments.is_empty() {
        return None;
    }
    segments.sort_by_key(|s| s.start);
    if segments[0].start != 0 || segments[segments.len() - 1].end != total_size - 1 {
        return None;
    }
    for pair in segments.windows(2) {
        if pair[0].end.saturating_add(1) != pair[1].start {
            return None;
        }
    }
    Some(segments)
}

fn parse_legacy_chunk_layout(text: &str, total_size: u64) -> Option<Vec<ChunkInfo>> {
    if total_size == 0 {
        return None;
    }
    let mut chunks = Vec::new();
    let mut seen_ids = std::collections::HashSet::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split(':');
        let index: usize = parts.next()?.parse().ok()?;
        let start: u64 = parts.next()?.parse().ok()?;
        let end: u64 = parts.next()?.parse().ok()?;
        if parts.next().is_some() || start > end || end >= total_size || !seen_ids.insert(index) {
            return None;
        }
        chunks.push(ChunkInfo {
            index,
            start,
            end,
            size: end.saturating_sub(start).saturating_add(1),
        });
    }
    if chunks.is_empty() {
        return None;
    }
    chunks.sort_by_key(|c| c.start);
    if chunks[0].start != 0 || chunks[chunks.len() - 1].end != total_size - 1 {
        return None;
    }
    for pair in chunks.windows(2) {
        if pair[0].end.saturating_add(1) != pair[1].start {
            return None;
        }
    }
    Some(chunks)
}

async fn save_pwrite_layout(
    output_path: &Path,
    total_size: u64,
    segments: &[SavedSegment],
) -> Result<()> {
    let path = chunk_layout_path(output_path);
    let tmp = chunk_layout_tmp_path(output_path);
    let text = serialize_pwrite_layout(total_size, segments);
    tokio::fs::write(&tmp, text).await?;
    tokio::fs::rename(&tmp, &path).await?;
    Ok(())
}

async fn load_pwrite_layout(output_path: &Path, total_size: u64) -> Option<Vec<SavedSegment>> {
    let path = chunk_layout_path(output_path);
    let text = tokio::fs::read_to_string(&path).await.ok()?;
    let parsed = parse_pwrite_layout(&text, total_size);
    if parsed.is_none() {
        crate::diag::log(format!(
            "⚠ State chunk {} tidak valid, diabaikan",
            path.display()
        ));
    }
    parsed
}

// ═══════════════════════════════════════════
//  IDENTITAS BERKAS DI SERVER (RESUME AMAN)
// ═══════════════════════════════════════════

/// Berapa kali satu unduhan boleh diulang dari nol karena berkasnya berubah.
/// Percobaan terakhir memakai satu koneksi.
const MAX_REMOTE_RESTARTS: u32 = 2;

/// Header sidecar identitas (`<nama>.dlm-remote`).
const REMOTE_IDENTITY_HEADER: &str = "dlm-remote-v1";

/// Panjang maksimum `ETag`/`Last-Modified` yang disimpan, dalam byte.
const MAX_VALIDATOR_LEN: usize = 1024;

/// `Last-Modified` yang lebih baru dari ini terhadap `Date` tidak dipercaya
/// (RFC 9110 §8.8.2.2): server yang membuat jawabannya saat itu juga mengisi
/// "sekarang", sehingga nilainya berganti di setiap request.
const LAST_MODIFIED_SETTLE_SECS: i64 = 60;

/// Versi berkas di server, sejauh yang disebut header jawabannya.
///
/// Disimpan di sebelah part file supaya resume bisa membedakan "lanjutan berkas
/// yang sama" dari "berkas lain di URL yang sama". Tanpa ini berkas yang
/// diperbarui dengan ukuran sama tersambung ke byte versi lama tanpa satu pun
/// pemeriksaan yang gagal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RemoteIdentity {
    total: Option<u64>,
    etag: Option<String>,
    last_modified: Option<String>,
}

impl RemoteIdentity {
    fn from_response(resp: &reqwest::Response) -> Self {
        let header = |name: &str| {
            let value = resp.headers().get(name)?.to_str().ok()?.trim();
            let usable = !value.is_empty() && value.len() <= MAX_VALIDATOR_LEN;
            usable.then(|| value.to_string())
        };
        let total = if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            content_range_total(resp)
        } else {
            resp.content_length()
        };
        let date = header("date");
        RemoteIdentity {
            total,
            etag: header("etag"),
            last_modified: header("last-modified")
                .filter(|value| last_modified_is_settled(value, date.as_deref())),
        }
    }

    /// Tolak kalau jawaban ini jelas berasal dari versi berkas yang berbeda.
    ///
    /// `saved` kosong untuk part file dari DLM lama; hanya ukurannya yang bisa
    /// diperiksa, dan `expected_size` 0 berarti ukurannya memang tidak diketahui.
    fn check(&self, saved: Option<&Self>, expected_size: u64) -> Result<()> {
        if let Some(size) = self.total {
            let known = match expected_size {
                0 => saved.and_then(|saved| saved.total),
                _ => Some(expected_size),
            };
            if known.is_some_and(|known| known != size) {
                return Err(RemoteChanged::resized(size));
            }
        }
        if saved.is_some_and(|saved| saved.is_other_version(self)) {
            return Err(anyhow::Error::new(RemoteChanged { new_size: None }));
        }
        Ok(())
    }

    /// Bandingkan validatornya. Tanpa validator di kedua sisi jawabannya
    /// `false`: tidak ada bukti berubah, dan menolak di situ akan mematikan
    /// resume untuk semua server yang tidak mengirim header ini.
    ///
    /// `Last-Modified` yang sama mengalahkan `ETag` yang berbeda. CDN dengan
    /// banyak server sering menghitung `ETag` per mesin untuk berkas yang sama.
    fn is_other_version(&self, current: &Self) -> bool {
        let same_etag = match (&self.etag, &current.etag) {
            (Some(old), Some(new)) => {
                Some(old.trim_start_matches("W/") == new.trim_start_matches("W/"))
            }
            _ => None,
        };
        if same_etag == Some(true) {
            return false;
        }
        match (&self.last_modified, &current.last_modified) {
            (Some(old), Some(new)) => old != new,
            _ => same_etag == Some(false),
        }
    }

    fn serialize(&self) -> String {
        let mut out = format!("{REMOTE_IDENTITY_HEADER}\n");
        if let Some(total) = self.total {
            out.push_str(&format!("total={total}\n"));
        }
        if let Some(etag) = &self.etag {
            out.push_str(&format!("etag={etag}\n"));
        }
        if let Some(value) = &self.last_modified {
            out.push_str(&format!("last-modified={value}\n"));
        }
        out
    }

    fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()? != REMOTE_IDENTITY_HEADER {
            return None;
        }
        let mut identity = RemoteIdentity::default();
        for line in lines {
            match line.split_once('=')? {
                ("total", value) => identity.total = Some(value.parse().ok()?),
                ("etag", value) => identity.etag = Some(value.to_string()),
                ("last-modified", value) => identity.last_modified = Some(value.to_string()),
                _ => return None,
            }
        }
        Some(identity)
    }
}

/// Apakah `Last-Modified` cukup lama untuk dipakai sebagai penanda versi?
fn last_modified_is_settled(value: &str, date: Option<&str>) -> bool {
    let Ok(modified) = chrono::DateTime::parse_from_rfc2822(value) else {
        return false;
    };
    let Some(date) = date.and_then(|date| chrono::DateTime::parse_from_rfc2822(date).ok()) else {
        return true;
    };
    date.signed_duration_since(modified).num_seconds() >= LAST_MODIFIED_SETTLE_SECS
}

/// Berkas di server bukan lagi versi yang sedang diunduh.
///
/// Sengaja bukan `TransientError`: mengulang request yang sama akan membandingkan
/// hal yang sama dan gagal lagi. `Downloader::download` yang memutuskan apakah
/// unduhannya diulang dari nol.
#[derive(Debug)]
struct RemoteChanged {
    /// Ukuran barunya, kalau ukurannya yang berubah.
    new_size: Option<u64>,
}

impl RemoteChanged {
    fn resized(size: u64) -> anyhow::Error {
        anyhow::Error::new(RemoteChanged {
            new_size: Some(size),
        })
    }
}

impl std::fmt::Display for RemoteChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.new_size {
            Some(size) => write!(
                f,
                "berkas di server berubah (kini {size} byte); tekan [r] untuk mengunduh ulang"
            ),
            None => f.write_str("berkas di server berubah sejak unduhan dimulai"),
        }
    }
}

impl std::error::Error for RemoteChanged {}

fn remote_changed_of(err: &anyhow::Error) -> Option<&RemoteChanged> {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<RemoteChanged>())
}

/// Path sidecar identitas berkas server (`<nama>.dlm-remote`).
pub fn remote_identity_path(output_path: &Path) -> PathBuf {
    let mut s = output_path.as_os_str().to_os_string();
    s.push(".dlm-remote");
    PathBuf::from(s)
}

fn remote_identity_tmp_path(output_path: &Path) -> PathBuf {
    let mut s = remote_identity_path(output_path).into_os_string();
    s.push(".tmp");
    PathBuf::from(s)
}

async fn load_remote_identity(output_path: &Path) -> Option<RemoteIdentity> {
    let text = tokio::fs::read_to_string(remote_identity_path(output_path))
        .await
        .ok()?;
    RemoteIdentity::parse(&text)
}

/// Kegagalan menyimpan tidak menghentikan unduhan: akibatnya hanya resume
/// berikutnya kehilangan pemeriksaan ini, sama seperti part file dari DLM lama.
async fn save_remote_identity(output_path: &Path, identity: &RemoteIdentity) {
    let tmp = remote_identity_tmp_path(output_path);
    let saved = match tokio::fs::write(&tmp, identity.serialize()).await {
        Ok(()) => tokio::fs::rename(&tmp, remote_identity_path(output_path)).await,
        Err(err) => Err(err),
    };
    if let Err(err) = saved {
        crate::diag::log(format!("⚠ Gagal menyimpan identitas berkas server: {err}"));
        // Identitas versi sebelumnya tidak boleh tertinggal untuk byte yang baru.
        remove_remote_identity(output_path).await;
    }
}

async fn remove_remote_identity(output_path: &Path) {
    let _ = tokio::fs::remove_file(remote_identity_path(output_path)).await;
    let _ = tokio::fs::remove_file(remote_identity_tmp_path(output_path)).await;
}

/// Buang semua sisa unduhan berkas (bukan segmen stream) supaya percobaan
/// berikutnya benar-benar mulai dari nol.
///
/// `.part.N` ikut disapu: sisa format lama yang tertinggal akan dimigrasikan
/// kembali ke `.dlm-part` dan mengembalikan byte versi lama.
async fn discard_partial(output_path: &Path) {
    for path in [
        unified_part_path(output_path),
        unified_part_migrate_path(output_path),
        chunk_layout_path(output_path),
        chunk_layout_tmp_path(output_path),
    ] {
        let _ = tokio::fs::remove_file(path).await;
    }
    for index in 0..MAX_DYNAMIC_SEGMENTS {
        let _ = tokio::fs::remove_file(part_file_path(output_path, index)).await;
    }
    remove_remote_identity(output_path).await;
}

async fn persist_layout(shared: &ChunkShared, force: bool) {
    if !force {
        let last_ms = shared.last_persist_ms.load(Ordering::Relaxed);
        if last_ms != 0 {
            let now_ms = shared.persist_epoch.elapsed().as_millis() as u64 + 1;
            if now_ms.saturating_sub(last_ms) < STATE_PERSIST_INTERVAL.as_millis() as u64 {
                return;
            }
        }
    }
    let _guard = shared.layout_lock.lock().await;
    let snapshot = {
        let mut coord = shared.coordinator.lock().await;
        if !coord.state_dirty {
            return;
        }
        if !force && coord.last_persist.elapsed() < STATE_PERSIST_INTERVAL {
            return;
        }
        coord.state_dirty = false;
        coord.last_persist = Instant::now();
        coord.sorted_saved()
    };
    if let Err(err) = save_pwrite_layout(&shared.output_path, shared.total_size, &snapshot).await {
        shared.coordinator.lock().await.state_dirty = true;
        crate::diag::log(format!("⚠ Gagal menyimpan state chunk: {err}"));
    } else {
        let saved_ms = shared.persist_epoch.elapsed().as_millis() as u64 + 1;
        shared.last_persist_ms.store(saved_ms, Ordering::Relaxed);
    }
}

/// Buka atau buat berkas `.dlm-part` untuk penulisan paralel ber-offset.
///
/// Pada unduhan baru, ukuran berkas disetel langsung ke `total_size` lewat
/// `set_len` (sparse di Linux/ext4/btrfs/tmpfs, sehingga instan dan hemat ruang
/// sampai byte benar-benar ditulis).
async fn open_or_create_pwrite_file(
    part_path: &Path,
    total_size: u64,
    resumed: bool,
) -> Result<Arc<std::fs::File>> {
    let path = part_path.to_path_buf();
    let file = tokio::task::spawn_blocking(move || -> Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(!resumed)
            .open(&path)
            .with_context(|| format!("Gagal membuka {}", path.display()))?;
        if !resumed || file.metadata()?.len() != total_size {
            file.set_len(total_size)
                .with_context(|| format!("Gagal menyiapkan ukuran {}", path.display()))?;
        }
        Ok(file)
    })
    .await
    .context("Task pembukaan berkas pwrite gagal")??;
    Ok(Arc::new(file))
}

#[cfg(unix)]
fn pwrite_all_blocking(file: &std::fs::File, offset: u64, data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(data, offset)
}

#[cfg(not(unix))]
fn pwrite_all_blocking(file: &std::fs::File, offset: u64, data: &[u8]) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let mut handle = file.try_clone()?;
    handle.seek(SeekFrom::Start(offset))?;
    handle.write_all(data)
}

/// Tulis `buf` ke offset tertentu pada `.dlm-part` melalui blocking threadpool,
/// lalu kembalikan `buf` kosong agar dapat dipakai ulang tanpa alokasi baru.
async fn pwrite_chunk_buf(
    file: Arc<std::fs::File>,
    offset: u64,
    mut buf: Vec<u8>,
) -> Result<(usize, Vec<u8>)> {
    let len = buf.len();
    if len == 0 {
        return Ok((0, buf));
    }
    tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
        pwrite_all_blocking(&file, offset, &buf)?;
        buf.clear();
        Ok(buf)
    })
    .await
    .context("Task penulisan offset gagal")?
    .map(|reused| (len, reused))
}

/// Sinkronkan `.dlm-part`, rename atomik ke `output_path` tanpa penyalinan,
/// lalu bersihkan berkas sidecar state.
async fn finalize_pwrite_file(
    output_path: &Path,
    part_path: &Path,
    total_size: u64,
    file: Arc<std::fs::File>,
) -> Result<()> {
    let out = output_path.to_path_buf();
    let part = part_path.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let actual_len = file.metadata()?.len();
        if actual_len != total_size {
            anyhow::bail!(
                "Berkas sementara ukurannya {actual_len} byte, seharusnya {total_size} — finalisasi dibatalkan"
            );
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&part, &out)?;
        sync_dir_blocking(&out);
        Ok(())
    })
    .await
    .context("Task finalisasi berkas gagal")??;

    tokio::fs::remove_file(chunk_layout_path(output_path))
        .await
        .ok();
    tokio::fs::remove_file(chunk_layout_tmp_path(output_path))
        .await
        .ok();
    remove_remote_identity(output_path).await;
    Ok(())
}

/// Migrasikan sisa unduhan multi-chunk format lama (`.part.N` dari v0.21.0 atau
/// lebih awal) ke satu berkas `.dlm-part` + sidecar `dlm-pwrite-v1` sekali saja.
async fn migrate_legacy_parts_if_present(output_path: &Path, total_size: u64, num_chunks: usize) {
    let oversized = migrate_legacy_parts_with_report(output_path, total_size, num_chunks).await;
    for (idx, src_len, max_size) in oversized {
        crate::diag::log(format!(
            "⚠ Migrasi .part.{idx} ({src_len} B) melebihi batas chunk ({max_size} B), dilewati"
        ));
    }
}

async fn migrate_legacy_parts_with_report(
    output_path: &Path,
    total_size: u64,
    num_chunks: usize,
) -> Vec<(usize, u64, u64)> {
    let part_path = unified_part_path(output_path);
    if part_path.exists() || total_size == 0 {
        return Vec::new();
    }
    let layout_text = tokio::fs::read_to_string(chunk_layout_path(output_path))
        .await
        .ok();
    let legacy_chunks = layout_text
        .as_deref()
        .and_then(|text| parse_legacy_chunk_layout(text, total_size))
        .unwrap_or_else(|| chunk_plan(total_size, num_chunks));
    // Cek SEMUA indeks legacy, bukan hanya `.part.0`: chunk 0 bisa gagal
    // sebelum berkasnya dibuat sementara chunk 1..N sudah menyimpan ratusan MB.
    let has_any_legacy = legacy_chunks
        .iter()
        .any(|c| part_file_path(output_path, c.index).exists());
    if !has_any_legacy {
        return Vec::new();
    }

    let out_owned = output_path.to_path_buf();
    let chunks_owned = legacy_chunks.clone();
    type MigrationResult = (Vec<SavedSegment>, Vec<(usize, u64, u64)>);
    let migrated = tokio::task::spawn_blocking(move || -> Result<MigrationResult> {
        let migrate_tmp = unified_part_migrate_path(&out_owned);
        let result = (|| -> Result<MigrationResult> {
            let dest = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(&migrate_tmp)?;
            dest.set_len(total_size)?;
            let mut saved = Vec::with_capacity(chunks_owned.len());
            let mut oversized = Vec::new();
            let mut copy_buf = vec![0u8; 256 * 1024];
            for chunk in &chunks_owned {
                let p = part_file_path(&out_owned, chunk.index);
                let mut flushed = 0u64;
                if let Ok(mut src) = std::fs::File::open(&p) {
                    let src_len = src.metadata().map(|m| m.len()).unwrap_or(0);
                    if src_len > chunk.size {
                        oversized.push((chunk.index, src_len, chunk.size));
                    } else if src_len > 0 {
                        let mut offset = chunk.start;
                        loop {
                            let n = std::io::Read::read(&mut src, &mut copy_buf)?;
                            if n == 0 {
                                break;
                            }
                            pwrite_all_blocking(&dest, offset, &copy_buf[..n])?;
                            offset += n as u64;
                            flushed += n as u64;
                        }
                    }
                }
                saved.push(SavedSegment {
                    part_id: chunk.index,
                    start: chunk.start,
                    end: chunk.end,
                    flushed,
                });
            }
            dest.sync_all()?;
            drop(dest);
            std::fs::rename(&migrate_tmp, unified_part_path(&out_owned))?;
            sync_dir_blocking(&out_owned);
            Ok((saved, oversized))
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&migrate_tmp);
        }
        result
    })
    .await;

    match migrated {
        Ok(Ok((saved, oversized))) => {
            match save_pwrite_layout(output_path, total_size, &saved).await {
                Ok(()) => {
                    for chunk in &legacy_chunks {
                        let _ =
                            tokio::fs::remove_file(part_file_path(output_path, chunk.index)).await;
                    }
                    crate::diag::log(format!(
                        "↻ Migrasi {} berkas .part.N lama ke pwrite tunggal selesai",
                        legacy_chunks.len()
                    ));
                }
                Err(err) => {
                    // Hapus `.dlm-part` hasil migrasi agar percobaan berikutnya bisa
                    // mengulang migrasi dari `.part.N` yang masih utuh.
                    let _ = tokio::fs::remove_file(&part_path).await;
                    crate::diag::log(format!("⚠ Gagal menulis state migrasi .part.N: {err}"));
                }
            }
            oversized
        }
        Ok(Err(err)) => {
            crate::diag::log(format!("⚠ Migrasi .part.N lama gagal: {err}"));
            Vec::new()
        }
        Err(err) => {
            crate::diag::log(format!("⚠ Task migrasi .part.N lama gagal: {err}"));
            Vec::new()
        }
    }
}

/// Hitung ukuran target buffer tulis `pwrite` berikutnya secara adaptif.
///
/// Koneksi cepat yang memenuhi buffer <= 100 ms menggandakan target hingga
/// `MAX_WRITE_BUF_SIZE` (2 MiB) untuk memangkas dispatch `spawn_blocking` dan
/// syscall `pwrite`. Koneksi lambat (>= 500 ms) menurunkan kembali ke 256 KiB.
fn next_write_buf_target(current: usize, fill_elapsed: Duration) -> usize {
    if fill_elapsed <= FAST_BUF_FILL_THRESHOLD {
        current
            .saturating_mul(2)
            .clamp(WRITE_BUF_SIZE, MAX_WRITE_BUF_SIZE)
    } else if fill_elapsed >= SLOW_BUF_FILL_THRESHOLD {
        (current / 2).clamp(WRITE_BUF_SIZE, MAX_WRITE_BUF_SIZE)
    } else {
        current.clamp(WRITE_BUF_SIZE, MAX_WRITE_BUF_SIZE)
    }
}

async fn emit_bucket_updates(shared: &ChunkShared, updates: Vec<(usize, u64)>, force: bool) {
    for (chunk_index, downloaded) in updates {
        let event = DownloadEvent::ChunkProgress {
            task_id: shared.task_id.clone(),
            chunk_index,
            downloaded,
        };
        if force {
            shared.tx.send(event).await.ok();
        } else {
            let _ = shared.tx.try_send(event);
        }
    }
}

async fn emit_bucket_progress(shared: &ChunkShared, force: bool) {
    let updates = shared.coordinator.lock().await.changed_buckets(force);
    if !updates.is_empty() {
        emit_bucket_updates(shared, updates, force).await;
    }
}

async fn run_chunk_worker(
    worker_index: usize,
    client: Client,
    url: String,
    initial_delay: Duration,
    shared: ChunkShared,
) -> (usize, Result<()>) {
    if !initial_delay.is_zero() {
        tokio::select! {
            biased;
            _ = shared.cancel.cancelled() => return (worker_index, Ok(())),
            _ = tokio::time::sleep(initial_delay) => {}
        }
    }

    let mut current_part_id = worker_index;
    loop {
        if shared.cancel.is_cancelled() {
            return (current_part_id, Ok(()));
        }
        let next = {
            let mut coord = shared.coordinator.lock().await;
            coord.claim_next_or_split()
        };
        let Some((chunk, did_split)) = next else {
            return (current_part_id, Ok(()));
        };
        current_part_id = chunk.index;
        if did_split {
            // Simpan state SEBELUM worker baru mulai menulis offset baru supaya
            // resume sesudah crash/pause selalu mengetahui batas segmen terbaru.
            persist_layout(&shared, true).await;
            crate::diag::log(format!(
                "⚡ Work stealing: worker {worker_index} membantu chunk {} ({}..={})",
                chunk.index, chunk.start, chunk.end
            ));
        }
        if let Err(err) = download_one_chunk(&client, &url, chunk.index, &shared).await {
            return (chunk.index, Err(err));
        }
        emit_bucket_progress(&shared, false).await;
    }
}

// ═══════════════════════════════════════════
//  CHUNK PLAN
// ═══════════════════════════════════════════

/// Bagi `total_size` byte menjadi `num_chunks` range byte yang berurutan.
///
/// Chunk terakhir menyerap sisa pembagian supaya tidak ada byte yang hilang
/// (off-by-one di sini = file hasil merge korup).
fn chunk_plan(total_size: u64, num_chunks: usize) -> Vec<ChunkInfo> {
    // File kosong: 1 chunk kosong (size 0), bukan size 1 (versi lama salah).
    if total_size == 0 {
        return vec![ChunkInfo {
            index: 0,
            start: 0,
            end: 0,
            size: 0,
        }];
    }
    // Satu chunk minimal 1 byte, jadi jumlah chunk tidak boleh melebihi jumlah
    // byte. Tanpa batas ini `start + chunk_size - 1` bisa underflow saat
    // chunk_size = 0 (mis. file 3 byte diminta dipecah jadi 8 chunk).
    let num_chunks = num_chunks.clamp(1, total_size as usize);
    let chunk_size = (total_size / num_chunks as u64).max(1);

    (0..num_chunks)
        .map(|i| {
            let start = i as u64 * chunk_size;
            let end = if i == num_chunks - 1 {
                total_size.saturating_sub(1)
            } else {
                start + chunk_size - 1
            };
            ChunkInfo {
                index: i,
                start,
                end,
                size: end - start + 1,
            }
        })
        .collect()
}

// ═══════════════════════════════════════════
//  ★ BANDWIDTH LIMITER (TOKEN BUCKET GLOBAL)
// ═══════════════════════════════════════════

/// Kredit burst maksimum, dalam detik dari limit. Setengah detik cukup untuk
/// menyerap read jaringan yang datang bergelombang tanpa melewati limit.
const BURST_SECS: f64 = 0.5;

/// Tidur maksimum per pengambilan token. Dibatasi supaya worker tetap sering
/// memeriksa `CancellationToken` walau limitnya sangat kecil.
const MAX_SLEEP_SECS: f64 = 5.0;

/// Pembatas bandwidth token-bucket yang DIBAGI oleh semua unduhan aktif.
///
/// Versi lama memberi setiap task `bandwidth_limit_bps()` penuh (lalu
/// memecahnya per-chunk di dalam task itu saja). Akibatnya dengan
/// `max_concurrent = 2` dan `bandwidth_limit_mbps = 8`, pemakaian riil bisa
/// mencapai 16 Mbps — dua kali yang dijanjikan config. Sekarang satu
/// `Arc<RateLimiter>` dipegang bersama oleh semua Downloader, sehingga limit
/// berlaku untuk total bandwidth aplikasi.
#[derive(Debug)]
pub struct RateLimiter {
    limit_bps: u64,
    bucket: Mutex<Bucket>,
}

/// Keadaan token bucket.
///
/// Token dan timestamp-nya harus berubah dalam satu critical section: kalau
/// dipisah, dua worker yang refill bersamaan bisa menggandakan kredit dan
/// melewati limit.
#[derive(Debug)]
struct Bucket {
    /// Kredit byte yang tersedia. Negatif = utang yang dibayar dengan tidur.
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    /// `limit_bps` = 0 berarti tanpa batas (`acquire` langsung kembali).
    ///
    /// Mengembalikan `Self` biasa; pemanggil yang mau membaginya antar worker
    /// membungkusnya dengan `Arc::new(..)` sendiri.
    pub fn new(limit_bps: u64) -> Self {
        Self {
            limit_bps,
            bucket: Mutex::new(Bucket {
                tokens: 0.0,
                last: Instant::now(),
            }),
        }
    }

    pub fn limit_bps(&self) -> u64 {
        self.limit_bps
    }

    pub fn is_unlimited(&self) -> bool {
        self.limit_bps == 0
    }

    /// Tunggu sampai `bytes` boleh dikirim menurut limit global.
    pub async fn acquire(&self, bytes: u64) {
        if self.is_unlimited() || bytes == 0 {
            return;
        }
        let wait = {
            let mut bucket = self.bucket.lock().await;
            let now = Instant::now();
            let elapsed = now.duration_since(bucket.last).as_secs_f64();
            bucket.last = now;
            let (tokens, wait) = refill_and_spend(bucket.tokens, elapsed, self.limit_bps, bytes);
            bucket.tokens = tokens;
            wait
        };
        if wait > 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(wait.min(MAX_SLEEP_SECS))).await;
        }
    }
}

/// Aritmetika token bucket, dipisah jadi fungsi murni supaya bisa diuji tanpa
/// bergantung pada waktu nyata.
///
/// Mengembalikan `(token_baru, detik_yang_harus_ditunggu)`. Utang dibiarkan
/// negatif lalu "dibayar" dengan tidur, jadi tidak mungkin deadlock walau satu
/// read jaringan lebih besar daripada kapasitas burst.
fn refill_and_spend(tokens: f64, elapsed_secs: f64, limit_bps: u64, bytes: u64) -> (f64, f64) {
    if limit_bps == 0 {
        return (tokens, 0.0);
    }
    let limit = limit_bps as f64;
    let burst = limit * BURST_SECS;
    let elapsed = if elapsed_secs.is_finite() && elapsed_secs > 0.0 {
        elapsed_secs
    } else {
        0.0
    };
    let refilled = (tokens + elapsed * limit).min(burst);
    let after = refilled - bytes as f64;
    if after >= 0.0 {
        (after, 0.0)
    } else {
        (after, -after / limit)
    }
}

/// Terapkan header kontekstual dari browser: `Referer`, `Cookie`, dan
/// `User-Agent` opsional.
///
/// Link yang dikirim ekstensi browser sering dilindungi hotlink protection:
/// tanpa `Referer` halaman asal, server membalas 403 walau URL-nya valid.
/// Banyak situs juga baru mau melayani berkasnya kalau request membawa sesi
/// login user, jadi `Cookie` ikut dipasang di probe maupun di setiap chunk.
fn with_context_headers(
    request: reqwest::RequestBuilder,
    url: &str,
    headers: RequestHeaders<'_>,
) -> reqwest::RequestBuilder {
    let request = match headers.referer {
        Some(value) if !value.trim().is_empty() && !value.chars().any(char::is_control) => {
            request.header("Referer", value)
        }
        _ => request,
    };
    let request = match headers.user_agent {
        Some(value) if !value.trim().is_empty() => request.header("User-Agent", value),
        _ => request,
    };
    // Cookie HANYA untuk origin asalnya. `url` di sini adalah URL yang
    // benar-benar diminta (untuk chunk: URL final hasil redirect), jadi kalau
    // unduhan berbelok ke host lain, sesi login user tidak ikut terkirim.
    match headers.cookie {
        Some(value) if value.applies_to(url) => request.header("Cookie", value.header_value()),
        _ => request,
    }
}

// ═══════════════════════════════════════════
//  CHUNK WORKER (DIRECT OFFSET PWRITE)
// ═══════════════════════════════════════════

/// Konteks yang dipakai bersama oleh semua worker chunk.
///
/// Dibundel supaya `download_one_chunk` tidak punya banyak argumen; tiap
/// worker tetap memegang clone-nya sendiri.
#[derive(Clone)]
struct ChunkShared {
    tx: mpsc::Sender<DownloadEvent>,
    cancel: CancellationToken,
    task_id: String,
    limiter: Arc<RateLimiter>,
    referer: Option<String>,
    cookie: Option<Cookie>,
    user_agent: Option<String>,
    coordinator: Arc<Mutex<WorkCoordinator>>,
    layout_lock: Arc<Mutex<()>>,
    output_path: PathBuf,
    total_size: u64,
    offset_file: Arc<std::fs::File>,
    persist_epoch: Instant,
    last_persist_ms: Arc<AtomicU64>,
    /// Versi berkas server yang byte-nya sedang dikumpulkan. `None` sampai
    /// jawaban pertama datang; sesudah itu semua chunk harus cocok dengannya.
    remote: Arc<Mutex<Option<RemoteIdentity>>>,
}

/// Unduh satu chunk sampai utuh dengan penulisan offset langsung (`pwrite`)
/// dan retry mandiri untuk kegagalan sementara.
///
/// Satu blip jaringan pada satu chunk tidak lagi membunuh chunk-chunk lain
/// yang sehat: chunk ini langsung mem-`pwrite` buffer ke `.dlm-part`,
/// menyimpan offset yang sudah aman ke sidecar, menunggu backoff ber-jitter
/// (atau `Retry-After`), lalu menyambung dari byte terakhir.
async fn download_one_chunk(
    client: &Client,
    url: &str,
    part_id: usize,
    shared: &ChunkShared,
) -> Result<()> {
    let mut consecutive_failures = 0u32;
    let mut total_retries = 0u32;

    loop {
        if shared.cancel.is_cancelled() {
            return Ok(());
        }
        let before = shared.coordinator.lock().await.segment_flushed(part_id);
        match download_one_chunk_attempt(client, url, part_id, shared).await {
            Ok(()) => return Ok(()),
            Err(error) => {
                if shared.cancel.is_cancelled() {
                    return Ok(());
                }
                if !is_transient_error(&error) {
                    return Err(error);
                }
                let after = {
                    let mut coord = shared.coordinator.lock().await;
                    let (flushed, _) = coord.rollback_claimed_to_flushed(part_id);
                    flushed
                };
                persist_layout(shared, true).await;
                if after.saturating_sub(before) >= PROGRESS_RESET_BYTES {
                    consecutive_failures = 0;
                } else {
                    consecutive_failures += 1;
                }
                total_retries += 1;
                if consecutive_failures >= MAX_CHUNK_CONSECUTIVE_RETRIES
                    || total_retries > MAX_CHUNK_TOTAL_RETRIES
                {
                    return Err(error);
                }
                let wait = retry_backoff(consecutive_failures.max(1), part_id, &error);
                crate::diag::log(format!(
                    "↻ Chunk {part_id} lanjut otomatis (#{total_retries}, {:.1}s): {error:#}",
                    wait.as_secs_f64(),
                ));
                tokio::select! {
                    biased;
                    _ = shared.cancel.cancelled() => return Ok(()),
                    _ = tokio::time::sleep(wait) => {}
                }
            }
        }
    }
}

type PendingPwrite = tokio::task::JoinHandle<Result<(usize, Vec<u8>)>>;

/// Pipa double-buffer per worker untuk tumpang-tindih baca jaringan dan
/// `pwrite` disk (maksimal satu penulisan latar belakang per worker).
///
/// Offset `flushed` hanya naik setelah `JoinHandle` selesai menulis dengan
/// sukses, dan `claimed` tetap di depan `flushed` sehingga work stealing
/// tidak pernah membelah offset yang sedang ditulis.
struct PwritePipe {
    start: u64,
    seg_idx: usize,
    flushed: u64,
    buf: Vec<u8>,
    spare: Vec<u8>,
    pending: Option<PendingPwrite>,
    buf_target: usize,
    fill_start: Instant,
}

impl PwritePipe {
    fn new(start: u64, seg_idx: usize, existing: u64) -> Self {
        Self {
            start,
            seg_idx,
            flushed: existing,
            buf: Vec::with_capacity(WRITE_BUF_SIZE),
            spare: Vec::new(),
            pending: None,
            buf_target: WRITE_BUF_SIZE,
            fill_start: Instant::now(),
        }
    }

    fn push(&mut self, slice: &[u8]) {
        self.buf.extend_from_slice(slice);
    }

    async fn drain_pending(&mut self, shared: &ChunkShared, force_persist: bool) -> Result<u64> {
        let Some(handle) = self.pending.take() else {
            if force_persist {
                persist_layout(shared, true).await;
            }
            return Ok(shared.coordinator.lock().await.segment_len_at(self.seg_idx));
        };
        let (written, reused) = handle.await.context("Task penulisan offset gagal")??;
        self.flushed = self.flushed.saturating_add(written as u64);
        self.spare = reused;
        let (_, current_len) = shared
            .coordinator
            .lock()
            .await
            .set_flushed_at(self.seg_idx, self.flushed);
        persist_layout(shared, force_persist).await;
        Ok(current_len)
    }

    async fn submit_if_full(&mut self, shared: &ChunkShared) -> Result<()> {
        if self.buf.len() < self.buf_target {
            return Ok(());
        }
        self.drain_pending(shared, false).await?;
        self.buf_target = next_write_buf_target(self.buf_target, self.fill_start.elapsed());
        self.fill_start = Instant::now();
        let to_write = std::mem::replace(&mut self.buf, std::mem::take(&mut self.spare));
        if self.buf.capacity() < self.buf_target {
            self.buf.reserve(self.buf_target);
        }
        let write_offset = self.start.saturating_add(self.flushed);
        let file = Arc::clone(&shared.offset_file);
        self.pending = Some(tokio::spawn(pwrite_chunk_buf(file, write_offset, to_write)));
        Ok(())
    }

    async fn flush_all(&mut self, shared: &ChunkShared, force_persist: bool) -> Result<u64> {
        if self.buf.is_empty() {
            return self.drain_pending(shared, force_persist).await;
        }
        let _ = self.drain_pending(shared, false).await?;
        let to_write = std::mem::take(&mut self.buf);
        let write_offset = self.start.saturating_add(self.flushed);
        let (written, reused) =
            pwrite_chunk_buf(Arc::clone(&shared.offset_file), write_offset, to_write).await?;
        self.flushed = self.flushed.saturating_add(written as u64);
        self.buf = reused;
        let (_, current_len) = shared
            .coordinator
            .lock()
            .await
            .set_flushed_at(self.seg_idx, self.flushed);
        persist_layout(shared, force_persist).await;
        Ok(current_len)
    }
}

async fn download_one_chunk_attempt(
    client: &Client,
    url: &str,
    part_id: usize,
    shared: &ChunkShared,
) -> Result<()> {
    let ChunkShared {
        cancel,
        limiter,
        referer,
        cookie,
        user_agent,
        ..
    } = shared;

    let (seg_idx, start, end, _seg_size, existing) = {
        let coord = shared.coordinator.lock().await;
        let Some(bounds) = coord.segment_lookup(part_id) else {
            return Ok(());
        };
        bounds
    };
    let actual_start = start.saturating_add(existing);

    if actual_start > end {
        shared.coordinator.lock().await.mark_done_at(seg_idx);
        persist_layout(shared, true).await;
        emit_bucket_progress(shared, true).await;
        return Ok(());
    }

    let send_fut = with_context_headers(
        client
            .get(url)
            .header("Range", format!("bytes={}-{}", actual_start, end)),
        url,
        RequestHeaders {
            referer: referer.as_deref(),
            cookie: cookie.as_ref(),
            user_agent: user_agent.as_deref(),
        },
    )
    .send();

    let resp = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Ok(()),
        result = send_fut => result.with_context(|| format!("Chunk {part_id} connect"))?,
    };

    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        let status = resp.status();
        // Server sibuk / koneksi diputus server: layak dicoba lagi. 4xx lain
        // (403, 404) permanen — retry hanya membuang waktu user.
        if is_retryable_status(status) {
            return Err(transient_after(
                format!("Chunk {part_id} HTTP {status}"),
                retry_after_header(&resp),
            ));
        }
        // Berkas menyusut: range yang diminta sudah di luar ujungnya.
        if let Some(size) = unsatisfied_content_range_total(&resp) {
            if size != shared.total_size {
                return Err(RemoteChanged::resized(size));
            }
        }
        anyhow::bail!("Chunk {part_id} expected HTTP 206, got {status}");
    }

    // 206 untuk range yang salah = isi chunk bergeser = berkas akhir korup
    // diam-diam. Tolak sebelum satu byte pun ditulis ke `.dlm-part`.
    if let Some(resp_start) = content_range_start(&resp) {
        if resp_start != actual_start {
            anyhow::bail!(
                "Chunk {part_id} server mengirim range mulai byte {resp_start}, diminta {actual_start}"
            );
        }
    }

    // Sama pentingnya dengan range yang benar: byte dari versi berkas yang
    // berbeda tidak boleh bercampur dalam satu `.dlm-part`.
    {
        let current = RemoteIdentity::from_response(&resp);
        let mut known = shared.remote.lock().await;
        current.check(known.as_ref(), shared.total_size)?;
        if known.is_none() {
            save_remote_identity(&shared.output_path, &current).await;
            *known = Some(current);
        }
    }

    let mut stream = resp.bytes_stream();
    let mut downloaded = existing;
    let mut pipe = PwritePipe::new(start, seg_idx, existing);

    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = pipe.flush_all(shared, true).await?;
                shared
                    .coordinator
                    .lock()
                    .await
                    .rollback_claimed_to_flushed_at(seg_idx);
                emit_bucket_progress(shared, true).await;
                return Ok(());
            }
            item = stream.next() => item,
        };
        let Some(data_result) = next else {
            break;
        };

        let data = match data_result {
            Ok(bytes) => bytes,
            Err(err) => {
                // Tuntaskan tulis latar belakang & flush buffer aktif sebelum
                // kembali supaya retry langsung menyambung tanpa mengulang.
                if let Err(io_err) = pipe.flush_all(shared, true).await {
                    shared
                        .coordinator
                        .lock()
                        .await
                        .rollback_claimed_to_flushed_at(seg_idx);
                    return Err(io_err);
                }
                shared
                    .coordinator
                    .lock()
                    .await
                    .rollback_claimed_to_flushed_at(seg_idx);
                return Err(
                    anyhow::Error::new(err).context(format!("Chunk {part_id} stream terputus"))
                );
            }
        };
        if data.is_empty() {
            continue;
        }
        let (take, finished, updates) = {
            let mut coord = shared.coordinator.lock().await;
            coord.claim_bytes_and_progress_at(seg_idx, data.len() as u64)
        };
        if take == 0 {
            break;
        }
        pipe.push(&data[..take as usize]);
        downloaded = downloaded.saturating_add(take);

        if !finished {
            let submit = pipe.submit_if_full(shared).await;
            if let Err(err) = submit {
                shared
                    .coordinator
                    .lock()
                    .await
                    .rollback_claimed_to_flushed_at(seg_idx);
                return Err(err);
            }
        }

        // ★ Bandwidth limiter global (satu bucket untuk semua chunk & task)
        if !limiter.is_unlimited() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let _ = pipe.flush_all(shared, true).await?;
                    shared
                        .coordinator
                        .lock()
                        .await
                        .rollback_claimed_to_flushed_at(seg_idx);
                    emit_bucket_progress(shared, true).await;
                    return Ok(());
                }
                _ = limiter.acquire(take) => {}
            }
        }

        if !updates.is_empty() {
            emit_bucket_updates(shared, updates, false).await;
        }

        if finished {
            // Batas segmen sudah tercapai (termasuk bila dipotong work stealing):
            // buang sisa paket dari range lama agar tidak tumpang tindih.
            break;
        }
    }

    let current_len = match pipe.flush_all(shared, false).await {
        Ok(len) => len,
        Err(err) => {
            shared
                .coordinator
                .lock()
                .await
                .rollback_claimed_to_flushed_at(seg_idx);
            return Err(err);
        }
    };

    // Periksa terhadap panjang segmen TERKINI di koordinator (bisa lebih kecil
    // bila bagian ekornya sudah dicuri worker lain).
    if pipe.flushed != current_len || downloaded != current_len {
        shared
            .coordinator
            .lock()
            .await
            .rollback_claimed_to_flushed_at(seg_idx);
        persist_layout(shared, true).await;
        emit_bucket_progress(shared, true).await;
        return Err(transient(format!(
            "Chunk {part_id} tidak lengkap: {} dari {current_len} byte",
            pipe.flushed
        )));
    }
    shared.coordinator.lock().await.mark_done_at(seg_idx);
    persist_layout(shared, false).await;
    emit_bucket_progress(shared, true).await;
    Ok(())
}

// ═══════════════════════════════════════════
//  PART PATH HELPER
// ═══════════════════════════════════════════

pub fn part_file_path(output_path: &Path, index: usize) -> PathBuf {
    let mut s = output_path.as_os_str().to_os_string();
    s.push(format!(".part.{}", index));
    PathBuf::from(s)
}

/// Kunci + IV satu segmen, sudah dalam bentuk siap pakai.
///
/// `Copy` dan hanya 32 byte, jadi bisa ikut dipindahkan ke dalam closure
/// jendela paralel tanpa pinjaman apa pun — alasan yang sama dengan `String`
/// untuk URL segmen di M4 4d: argumen closure yang berisi referensi membuat
/// rustc gagal membuktikan `Send` untuk seluruh `download_stream`.
#[derive(Clone, Copy)]
struct SegmentCipher {
    key: [u8; aes::KEY_SIZE],
    iv: [u8; aes::BLOCK_SIZE],
}

/// Satu segmen yang masih harus diunduh.
///
/// Struct, bukan tuple: isinya dipindahkan ke dalam closure jendela paralel dan
/// seluruh field-nya owned. `position` ikut dibawa supaya pesan error tetap
/// menyebut nomor segmen menurut playlist walau segmennya selesai tidak
/// berurutan.
struct PendingSegment {
    /// Posisi di `plan`, termasuk init segment kalau ada.
    position: usize,
    url: String,
    destination: PathBuf,
    byte_range: Option<stream::ByteRange>,
    /// `None` untuk segmen yang tidak terenkripsi.
    cipher: Option<SegmentCipher>,
}

/// Kunci satu posisi di `plan` sebagaimana tertulis di playlist, sebelum URI-nya
/// benar-benar diunduh.
///
/// `Debug` diturunkan karena tes menolak hasil yang salah lewat `expect_err`
/// atas `Result<Option<SegmentKey>>`, dan `expect_err` menuntut sisi `Ok` bisa
/// dicetak. Yang ikut tercetak hanya URI dan IV — byte kuncinya sendiri tidak
/// pernah disimpan di struct ini, jadi tidak ada rahasia yang bocor ke log tes.
#[derive(Debug)]
struct SegmentKey {
    uri: String,
    iv: [u8; aes::BLOCK_SIZE],
}

/// Terjemahkan `#EXT-X-KEY` satu segmen menjadi kunci + IV yang pasti.
///
/// `sequence` adalah nomor urut segmen menurut `#EXT-X-MEDIA-SEQUENCE`. Untuk
/// init segment nomornya `None`: init segment bukan bagian dari urutan `#EXTINF`,
/// dan RFC 8216 §4.3.4.4 mewajibkan atribut `IV` tertulis kalau `#EXT-X-MAP`
/// ikut terenkripsi. Tanpa IV tidak ada angka yang bisa dipakai menebak —
/// memakai nomor segmen pertama atau nol sama-sama karangan, dan hasilnya
/// berkas yang tidak bisa diputar.
fn segment_key(
    key: Option<&stream::KeyMethod>,
    sequence: Option<u64>,
) -> Result<Option<SegmentKey>> {
    let Some(key) = key else {
        return Ok(None);
    };
    let stream::KeyMethod::Aes128 { uri, iv } = key else {
        // Sudah ditolak lebih dulu oleh `ManifestSummary::blocker`; cabang ini
        // hanya tercapai kalau playlist berubah antara probe dan unduhan.
        anyhow::bail!("metode kunci {} tidak bisa dibuka DLM", key.describe());
    };
    let iv_bytes = match (iv.as_deref(), sequence) {
        (Some(text), _) => stream::parse_iv(text)?,
        (None, Some(number)) => stream::sequence_iv(number),
        (None, None) => anyhow::bail!(
            "init segment terenkripsi AES-128 tanpa atribut IV; RFC 8216 §4.3.4.4 \
             mewajibkannya untuk #EXT-X-MAP"
        ),
    };
    Ok(Some(SegmentKey {
        uri: uri.clone(),
        iv: iv_bytes,
    }))
}

/// Dekripsi AES-128-CBC yang berjalan sambil byte segmen tiba.
///
/// Segmen HLS berukuran ratusan kilobyte sampai beberapa megabyte, dan jendela
/// paralel bisa memegang `num_chunks` segmen sekaligus — jadi menahan seluruh
/// segmen di memori sebelum menulis apa pun akan mengalikan pemakaian memori
/// dengan lebar jendela. CBC tidak menuntut itu: tiap blok hanya butuh blok
/// ciphertext sebelumnya, jadi yang disimpan di sini cuma sisa yang belum genap
/// satu blok (paling banyak 15 byte) dan IV yang sedang berjalan.
///
/// Blok TERAKHIR ditahan sampai aliran selesai, karena di situlah padding
/// PKCS#7 berada dan hanya di situ panjang plaintext yang sebenarnya diketahui.
struct SegmentDecryptor {
    aes: aes::Aes128,
    iv: [u8; aes::BLOCK_SIZE],
    /// Ciphertext yang belum genap satu blok.
    carry: Vec<u8>,
    /// Byte plaintext yang sudah dikeluarkan sejauh ini.
    emitted: u64,
}

impl SegmentDecryptor {
    fn new(cipher: SegmentCipher) -> Self {
        SegmentDecryptor {
            aes: aes::Aes128::new(&cipher.key),
            iv: cipher.iv,
            carry: Vec::with_capacity(aes::BLOCK_SIZE * 2),
            emitted: 0,
        }
    }

    /// Masukkan ciphertext yang baru datang; plaintext yang sudah pasti
    /// dikeluarkan lewat `out` (yang dikosongkan lebih dulu).
    ///
    /// `out` dipakai ulang antar chunk supaya tidak ada alokasi per chunk.
    fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        out.clear();
        self.carry.extend_from_slice(data);
        // SATU blok selalu ditahan di `carry`, yaitu blok terakhir dari apa
        // yang sudah masuk. Blok itu baru boleh dibuka di `finish`: PKCS#7
        // menaruh padding di sana, jadi sampai aliran benar-benar selesai
        // tidak ada yang tahu berapa byte dari blok itu yang plaintext asli.
        let ditahan = self.carry.len().saturating_sub(aes::BLOCK_SIZE);
        let whole = ditahan - ditahan % aes::BLOCK_SIZE;
        // `whole` kelipatan 16, jadi ekor yang dikembalikan `as_chunks` di sini
        // selalu kosong: tidak ada ciphertext yang terlewat tanpa kabar.
        for block in self.carry[..whole].as_chunks::<{ aes::BLOCK_SIZE }>().0 {
            let plain = self.aes.cbc_decrypt_block(block, &mut self.iv);
            out.extend_from_slice(&plain);
        }
        self.carry.drain(..whole);
        self.emitted += out.len() as u64;
    }

    /// Dekripsi blok terakhir dan buang padding PKCS#7.
    ///
    /// Gagal di sini berarti kuncinya salah — bukan gangguan jaringan — jadi
    /// kesalahannya tidak dibuat "sementara": mencoba lagi dengan kunci yang
    /// sama tidak akan mengubah apa pun, dan user perlu tahu bahwa yang keliru
    /// adalah kuncinya.
    fn finish(&mut self, out: &mut Vec<u8>) -> Result<()> {
        out.clear();
        // `push` selalu menyisakan tepat satu blok, jadi sesudah seluruh
        // ciphertext masuk `carry` harus berisi 16 byte persis. Sisa yang lebih
        // panjang berarti panjang ciphertext-nya sendiri yang bukan kelipatan
        // 16: jawaban server terpotong, atau segmennya bukan AES-128-CBC.
        if self.carry.len() != aes::BLOCK_SIZE {
            let total = self.emitted + self.carry.len() as u64;
            // Pesannya menyebut kedua syaratnya, karena `total` nol juga bisa
            // sampai ke sini dan nol JUSTRU kelipatan 16 — yang kurang adalah
            // bloknya. (Produksi menolak segmen kosong lebih dulu sebagai
            // kegagalan sementara; cabang ini pagar untuk pemanggil lain.)
            anyhow::bail!(
                "ciphertext {total} byte bukan AES-128-CBC yang utuh: panjangnya \
                 harus kelipatan 16 dan sedikitnya satu blok"
            );
        }
        let tail = self.carry.as_slice();
        let block: [u8; aes::BLOCK_SIZE] = tail.try_into().expect("16 byte");
        let plain = self.aes.cbc_decrypt_block(&block, &mut self.iv);
        let keep = aes::strip_pkcs7(&plain).context("kunci atau IV salah untuk segmen ini")?;
        out.extend_from_slice(&plain[..keep]);
        self.emitted += keep as u64;
        Ok(())
    }
}

/// Menjaga penghitung byte yang sedang diunduh di tengah segmen HLS.
///
/// Selalu mengurangi jumlah yang pernah ditambahkan saat keluar dari scope
/// (selesai, error, retry, atau batal), sehingga angka live progress tidak
/// pernah bocor atau dihitung ganda.
struct InFlightGuard {
    counter: Arc<AtomicU64>,
    added: u64,
}

impl InFlightGuard {
    fn new(counter: Arc<AtomicU64>) -> Self {
        Self { counter, added: 0 }
    }

    fn add(&mut self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        self.counter.fetch_add(bytes, Ordering::Relaxed);
        self.added = self.added.saturating_add(bytes);
    }

    fn clear(&mut self) {
        if self.added > 0 {
            self.counter.fetch_sub(self.added, Ordering::Relaxed);
            self.added = 0;
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Jalankan satu batch dekripsi AES-128-CBC di blocking threadpool agar loop
/// penerimaan jaringan tidak tertahan komputasi dekripsi software.
async fn decrypt_batch(
    mut decryptor: SegmentDecryptor,
    cipher_buf: Vec<u8>,
    mut plain_buf: Vec<u8>,
    finish: bool,
) -> Result<(SegmentDecryptor, Vec<u8>, Vec<u8>)> {
    tokio::task::spawn_blocking(move || -> Result<_> {
        if finish {
            if !cipher_buf.is_empty() {
                let mut rest = Vec::new();
                decryptor.push(&cipher_buf, &mut plain_buf);
                decryptor.finish(&mut rest)?;
                plain_buf.extend_from_slice(&rest);
            } else {
                decryptor.finish(&mut plain_buf)?;
            }
        } else {
            decryptor.push(&cipher_buf, &mut plain_buf);
        }
        Ok((decryptor, cipher_buf, plain_buf))
    })
    .await
    .context("Task dekripsi segmen gagal")?
}

/// Lebar jendela unduhan segmen: berapa segmen diambil pada satu waktu.
///
/// Memakai `num_chunks` dari config — knob "berapa koneksi paralel untuk SATU
/// unduhan" yang sudah ada, sudah di-clamp `1..=32`, dan sudah terdokumentasi di
/// README — supaya unduhan stream tidak memperkenalkan angka ajaibnya sendiri
/// maupun key config baru untuk hal yang sama.
///
/// `.max(1)` di sini bukan hiasan: `buffer_unordered(0)` tidak pernah
/// menghasilkan item sama sekali, jadi jendela nol bukan "satu per satu"
/// melainkan unduhan yang menggantung selamanya tanpa error. `Config` sudah
/// meng-clamp nilainya, tapi `Downloader` bisa dibangun dari angka mana pun.
fn segment_window(num_chunks: usize) -> usize {
    num_chunks.max(1)
}

/// Direktori kerja segmen untuk satu unduhan stream.
///
/// Diturunkan dari nama berkas tujuan (bukan dari task id) supaya
/// `remove_part_files` di app.rs bisa menemukannya lagi dari task yang sudah
/// dimuat ulang setelah restart, dan prefix titik membuatnya tidak muncul di
/// file manager sebagai folder biasa di tengah Downloads user.
pub fn stream_work_dir(output_path: &Path) -> PathBuf {
    let name = output_path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "stream".to_string());
    output_path.with_file_name(format!(".{name}.segments"))
}

/// Awalan nama berkas segmen yang diunduh dari playlist live.
const LIVE_PREFIX: &str = "live-";

/// Nama berkas segmen live: nomor urut siaran plus sidik jari alamatnya.
///
/// Nomor urut saja tidak cukup, karena server yang dimulai ulang menghitung
/// lagi dari nol. Query tidak ikut dihitung: di sanalah token yang berganti
/// setiap playlist dibaca ulang. Sidik jari yang meleset hanya membuat segmen
/// itu diunduh lagi, tidak pernah membuat isinya tertukar.
fn live_file_name(kind: &str, sequence: u64, segment: &stream::Segment) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    segment.url.split('?').next().hash(&mut hasher);
    if let Some(range) = segment.byte_range {
        (range.offset, range.length).hash(&mut hasher);
    }
    format!(
        "{LIVE_PREFIX}{kind}-{sequence:010}-{:016x}",
        hasher.finish()
    )
}

/// Direktori kerja ini berisi segmen dari playlist live.
async fn has_live_segments(work_dir: &Path) -> bool {
    let Ok(mut entries) = tokio::fs::read_dir(work_dir).await else {
        return false;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if entry.file_name().to_string_lossy().starts_with(LIVE_PREFIX) {
            return true;
        }
    }
    false
}

/// Part file satu segmen: `<nama segmen>.part` di dalam direktori kerja.
fn segment_part_path(destination: &Path) -> PathBuf {
    let mut s = destination.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

/// Gabungkan segmen dalam urutan playlist menjadi satu berkas.
///
/// Concat byte, bukan muxing: MPEG-TS dirancang supaya beberapa segmen yang
/// disambung tetap menjadi aliran TS yang sah, dan init segment fMP4 yang
/// diikuti fragmen-fragmennya menghasilkan fragmented MP4 yang juga sah.
/// Keduanya diputar VLC/mpv tanpa `ffmpeg` — itulah alasan jalur native ini
/// dipilih (Opsi B di `docs/rencana-fitur-download-video.md`).
///
/// Pola keamanannya mengikuti `finalize_pwrite_file`: verifikasi dulu, gabung ke
/// berkas sementara, rename di akhir, dan baru hapus direktori kerja setelah
/// berkas final utuh. Kalau gagal di tengah, segmen-segmen masih ada di disk
/// dan retry melanjutkan tanpa mengunduh ulang.
async fn merge_segments(output_path: &Path, work_dir: &Path, names: &[String]) -> Result<u64> {
    for name in names {
        let path = work_dir.join(name);
        if file_size(&path).await == 0 {
            anyhow::bail!("segmen {name} hilang atau kosong — penggabungan dibatalkan");
        }
    }

    let output_owned = output_path.to_path_buf();
    let work_owned = work_dir.to_path_buf();
    let names_owned = names.to_vec();
    let total = tokio::task::spawn_blocking(move || {
        merge_segments_blocking(&output_owned, &work_owned, &names_owned)
    })
    .await
    .context("Task penggabungan segmen gagal")??;

    // Segmen baru dihapus setelah berkas final utuh dan ter-rename.
    if let Err(error) = tokio::fs::remove_dir_all(work_dir).await {
        crate::diag::log(format!(
            "⚠ direktori segmen {} tidak terhapus: {error}",
            work_dir.display()
        ));
    }
    Ok(total)
}

fn merge_segments_blocking(output_path: &Path, work_dir: &Path, names: &[String]) -> Result<u64> {
    let tmp_path = {
        let mut s = output_path.as_os_str().to_os_string();
        s.push(".merge-tmp");
        PathBuf::from(s)
    };
    let result = (|| -> Result<u64> {
        let mut output = std::fs::File::create(&tmp_path)?;
        let mut total = 0u64;
        for name in names {
            let path = work_dir.join(name);
            let expected = std::fs::metadata(&path)?.len();
            let mut segment = std::fs::File::open(&path)?;
            let copied = std::io::copy(&mut segment, &mut output)?;
            if copied != expected {
                anyhow::bail!(
                    "segmen {name} tersalin {copied} dari {expected} byte — \
                     penggabungan dibatalkan"
                );
            }
            total += copied;
        }
        std::io::Write::flush(&mut output)?;
        output.sync_all()?;
        drop(output);
        std::fs::rename(&tmp_path, output_path)?;
        sync_dir_blocking(output_path);
        Ok(total)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result
}

/// Paksa isi file keluar dari page cache ke media penyimpanan.
async fn sync_file(file: &mut File) -> Result<()> {
    file.flush().await?;
    file.sync_all().await?;
    Ok(())
}

/// Paksa entri direktori (hasil rename) ke disk. Kegagalan di sini tidak
/// fatal: datanya sendiri sudah aman, hanya metadata rename yang tertunda.
async fn sync_dir(path: &Path) {
    let Some(dir) = path.parent() else { return };
    if let Ok(handle) = tokio::fs::File::open(dir).await {
        let _ = handle.sync_all().await;
    }
}

fn sync_dir_blocking(path: &Path) {
    let Some(dir) = path.parent() else { return };
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
}

// ═══════════════════════════════════════════
//  KLASIFIKASI ERROR UNTUK RETRY
// ═══════════════════════════════════════════

/// Error yang layak dicoba lagi otomatis: jaringan putus di tengah stream,
/// atau server yang sedang sibuk.
///
/// Dibungkus jadi tipe sendiri — bukan dicocokkan dari teks pesan — supaya
/// keputusan retry tidak diam-diam rusak saat wording error diubah.
#[derive(Debug)]
struct TransientError {
    message: String,
    retry_after: Option<Duration>,
}

impl std::fmt::Display for TransientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TransientError {}

fn transient(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(TransientError {
        message: message.into(),
        retry_after: None,
    })
}

fn transient_after(message: impl Into<String>, retry_after: Option<Duration>) -> anyhow::Error {
    anyhow::Error::new(TransientError {
        message: message.into(),
        retry_after,
    })
}

/// Baca header `Retry-After` (format detik bulat) dari respons server,
/// dibatasi `1..=MAX_RETRY_AFTER_SECS` agar nilai ekstrem tidak membekukan
/// unduhan terlalu lama.
fn retry_after_header(resp: &reqwest::Response) -> Option<Duration> {
    let raw = resp.headers().get("retry-after")?.to_str().ok()?;
    parse_retry_after(raw)
}

fn parse_retry_after(header: &str) -> Option<Duration> {
    let secs: u64 = header.trim().parse().ok()?;
    Some(Duration::from_secs(secs.clamp(1, MAX_RETRY_AFTER_SECS)))
}

/// Ambil saran jeda `Retry-After` dari rantai error, kalau ada.
pub fn retry_after_of(err: &anyhow::Error) -> Option<Duration> {
    err.chain()
        .find_map(|cause| cause.downcast_ref::<TransientError>()?.retry_after)
}

/// Hitung jeda retry: utamakan `Retry-After` dari server bila ada, jika tidak
/// pakai backoff eksponensial `1, 2, 4, 8, 16` detik ditambah jitter
/// deterministik per koneksi agar banyak chunk tidak menghantam server pada
/// milidetik yang sama.
fn retry_backoff(attempt: u32, jitter_seed: usize, err: &anyhow::Error) -> Duration {
    if let Some(server_wait) = retry_after_of(err) {
        return server_wait;
    }
    let exp_secs = 1u64 << attempt.saturating_sub(1).min(4);
    let jitter_ms = ((jitter_seed as u64).wrapping_mul(233) + u64::from(attempt) * 97) % 750;
    Duration::from_secs(exp_secs) + Duration::from_millis(jitter_ms)
}

/// Apakah kegagalan ini sementara, sehingga layak di-retry otomatis?
///
/// Memeriksa seluruh rantai penyebab (`err.chain()`), bukan hanya lapisan
/// teratas dan akar: error yang dibungkus beberapa lapisan `.context(...)`
/// tetap terklasifikasi benar.
pub fn is_transient_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        if cause.downcast_ref::<TransientError>().is_some() {
            return true;
        }
        if let Some(reqwest_err) = cause.downcast_ref::<reqwest::Error>() {
            return is_transient_reqwest(reqwest_err);
        }
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            return is_transient_io(io_err);
        }
        false
    })
}

fn is_transient_reqwest(err: &reqwest::Error) -> bool {
    err.is_connect() || err.is_timeout() || err.is_body() || err.is_request()
}

fn is_transient_io(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    matches!(
        err.kind(),
        ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::UnexpectedEof
            | ErrorKind::BrokenPipe
            | ErrorKind::TimedOut
            | ErrorKind::Interrupted
    )
}

/// Status HTTP yang layak dicoba lagi. 4xx selain ini (401/403/404/410)
/// bersifat permanen: retry hanya memperlambat munculnya pesan error.
fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 425 | 429 | 500 | 502 | 503 | 504)
}

pub async fn file_size(path: &Path) -> u64 {
    tokio::fs::metadata(path)
        .await
        .map(|m| m.len())
        .unwrap_or(0)
}

/// Ukuran part file `.part.<index>`, 0 kalau belum ada.
///
/// Versi sinkron untuk dipakai event loop TUI (seed progress saat unduhan
/// dimulai). Ini hanya `stat` di filesystem lokal — mikrodetik, jauh lebih
/// murah daripada memblokir runtime lewat `spawn_blocking`.
pub fn part_file_size_sync(output_path: &Path, index: usize) -> u64 {
    std::fs::metadata(part_file_path(output_path, index))
        .map(|m| m.len())
        .unwrap_or(0)
}

fn get_content_length(resp: &reqwest::Response) -> u64 {
    resp.headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

/// Ukuran file total dari header `Content-Range: bytes 0-0/12345`.
///
/// Pada respons 206, `Content-Length` adalah ukuran range yang dikirim (untuk
/// probe: 1 byte), jadi ukuran file asli harus dibaca dari sini.
fn content_range_total(resp: &reqwest::Response) -> Option<u64> {
    let value = resp.headers().get("content-range")?.to_str().ok()?;
    parse_content_range_total(value)
}

fn parse_content_range_total(header: &str) -> Option<u64> {
    header.rsplit('/').next()?.trim().parse().ok()
}

/// Ukuran file dari header `Content-Range: bytes */12345` yang dikirim server
/// bersama jawaban **416 Range Not Satisfiable**.
///
/// 416 bukan selalu kegagalan: server memakainya untuk bilang "range yang kamu
/// minta tidak ada". Header-nya justru membocorkan ukuran file sebenarnya, dan
/// dari situ bisa dibedakan dua kasus yang perlakuannya bertolak belakang —
/// part file sudah lengkap (selesaikan unduhannya!) atau part file basi karena
/// berkas di server berubah (buang, ulangi dari nol).
fn unsatisfied_content_range_total(resp: &reqwest::Response) -> Option<u64> {
    let value = resp.headers().get("content-range")?.to_str().ok()?;
    parse_unsatisfied_content_range(value)
}

fn parse_unsatisfied_content_range(header: &str) -> Option<u64> {
    let (units, rest) = header.trim().split_once('/')?;
    // Hanya bentuk "bytes */N". Header 206 biasa ("bytes 0-0/N") harus ditolak:
    // kalau tidak, "ukuran total" akan dibaca dari range yang salah arti.
    if !units.trim_end().eq_ignore_ascii_case("bytes *") {
        return None;
    }
    rest.trim().parse::<u64>().ok()
}

/// Byte awal dari header `Content-Range: bytes 100-199/250`.
fn content_range_start(resp: &reqwest::Response) -> Option<u64> {
    let value = resp.headers().get("content-range")?.to_str().ok()?;
    parse_content_range_start(value)
}

fn parse_content_range_start(header: &str) -> Option<u64> {
    let mut parts = header.split_whitespace();
    let _unit = parts.next()?; // "bytes"
    let range = parts.next()?; // "100-199/250"
    let (start, _) = range.split_once('-')?;
    start.trim().parse().ok()
}

fn check_accept_ranges(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get("accept-ranges")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "bytes")
        .unwrap_or(false)
}

/// Dukungan Range terbukti dari header `Accept-Ranges: bytes` ATAU dari
/// respons 206 itu sendiri.
///
/// Banyak CDN/object storage tidak mengirim `Accept-Ranges` di HEAD tapi tetap
/// membalas 206 pada request ber-`Range`. Versi lama hanya membaca header,
/// jadi server seperti itu selamanya dianggap tidak mendukung Range dan
/// unduhannya jatuh ke single-stream — fitur multi-koneksi mati diam-diam.
fn supports_ranges(accept_ranges_header: bool, got_partial_content: bool) -> bool {
    accept_ranges_header || got_partial_content
}

fn file_info_from_response(
    response: &reqwest::Response,
    fallback_filename: &str,
    fallback_from_query: bool,
    headers: RequestHeaders<'_>,
) -> FileInfo {
    let header_filename = response
        .headers()
        .get("content-disposition")
        .and_then(|value| value.to_str().ok())
        .and_then(content_disposition_filename);
    let filename_from_content_disposition = header_filename.is_some();
    let filename = header_filename.unwrap_or_else(|| fallback_filename.to_string());

    // URL FINAL setelah semua redirect diikuti. Request berikutnya (satu
    // per chunk!) memakai URL ini, jadi redirect tidak diulang berkali-kali
    // dan URL bertoken sekali-pakai tidak diminta ulang.
    let resolved_url = response.url().to_string();
    // Konsekuensinya: cookie milik origin asal bisa jadi tidak berlaku lagi
    // untuk host hasil redirect, dan `with_context_headers` akan menahannya.
    // Catat sekali di sini (bukan per chunk) — unduhan yang butuh login
    // biasanya berakhir 403 di titik ini, dan tanpa catatan tersebut
    // penyebabnya tidak terlihat dari TUI.
    if let Some(cookie) = headers
        .cookie
        .filter(|value| !value.applies_to(&resolved_url))
    {
        crate::diag::log(format!(
            "🔒 Cookie origin {} TIDAK dikirim ke {} (berbeda setelah redirect)",
            cookie.origin(),
            crate::ui::truncate(&resolved_url, 60)
        ));
    }

    FileInfo {
        url: resolved_url,
        filename,
        filename_from_content_disposition,
        filename_from_url_query: !filename_from_content_disposition && fallback_from_query,
        total_size: get_content_length(response),
        accept_ranges: supports_ranges(
            check_accept_ranges(response),
            response.status() == reqwest::StatusCode::PARTIAL_CONTENT,
        ),
        referer: headers
            .referer
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        cookie: headers.cookie.cloned(),
        user_agent: headers.user_agent.and_then(clean_user_agent),
        manifest: None,
    }
}

/// Nilai header `Content-Type`, lowercase, kosong kalau tidak ada.
///
/// Header ini yang memutuskan apakah sebuah URL adalah manifest stream atau
/// berkas biasa, dan pembandingnya (`application/vnd.apple.mpegurl`,
/// `application/dash+xml`) tidak konsisten huruf besarnya antar server.
fn content_type_of(response: &reqwest::Response) -> String {
    response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// `FileInfo` untuk stream HLS.
///
/// Ukuran total tidak diketahui (segmen diunduh satu per satu) dan Range tidak
/// berlaku untuk playlist — dua hal yang justru dipakai jalur unduh berkas
/// biasa untuk memutuskan single-stream atau multi-chunk.
fn stream_file_info(
    manifest_url: &str,
    media_url: &str,
    media: &stream::MediaPlaylist,
    external_audio: bool,
    headers: RequestHeaders<'_>,
) -> FileInfo {
    let (fallback, from_query) = extract_filename(manifest_url);
    // Nama turunan manifest berakhiran `.m3u8`, padahal yang diunduh adalah
    // segmennya. Ekstensi diganti dengan container hasil penggabungan: berkas
    // video bernama `.m3u8` tidak dikenali pemutar maupun file manager.
    let stem = match fallback.rfind('.') {
        Some(dot) if dot > 0 => &fallback[..dot],
        _ => fallback.as_str(),
    };
    let summary = stream::ManifestSummary::from_media(media, media_url, external_audio);
    // Yang dicatat bentuk playlist-nya, bukan isi cookie maupun URL lengkapnya.
    crate::diag::log(format!("🎬 HLS {stem}: {}", summary.detail));
    FileInfo {
        url: media_url.to_string(),
        filename: format!("{stem}.{}", summary.container),
        filename_from_content_disposition: false,
        filename_from_url_query: from_query,
        total_size: 0,
        accept_ranges: false,
        referer: headers
            .referer
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        cookie: headers.cookie.cloned(),
        user_agent: headers.user_agent.and_then(clean_user_agent),
        manifest: Some(summary),
    }
}

fn content_disposition_filename(header: &str) -> Option<String> {
    let mut regular_filename = None;
    let mut extended_filename = None;

    for parameter in split_content_disposition_parameters(header)
        .into_iter()
        .skip(1)
    {
        let Some((key, value)) = parameter.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "filename*" => {
                extended_filename = unquote_header_value(value).and_then(decode_extended_filename);
            }
            "filename" => {
                regular_filename = unquote_header_value(value);
            }
            _ => {}
        }
    }

    extended_filename
        .or(regular_filename)
        .and_then(|filename| sanitize_filename(&filename))
}

fn split_content_disposition_parameters(header: &str) -> Vec<&str> {
    let mut parameters = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escaped = false;

    for (index, character) in header.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match character {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                parameters.push(header[start..index].trim());
                start = index + character.len_utf8();
            }
            _ => {}
        }
    }
    parameters.push(header[start..].trim());
    parameters
}

fn unquote_header_value(value: &str) -> Option<String> {
    let value = value.trim();
    if !value.starts_with('"') && !value.ends_with('"') {
        return Some(value.to_string());
    }
    if value.len() < 2 || !value.starts_with('"') || !value.ends_with('"') {
        return None;
    }

    let mut result = String::new();
    let mut escaped = false;
    for character in value[1..value.len() - 1].chars() {
        if escaped {
            result.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else {
            result.push(character);
        }
    }
    if escaped {
        None
    } else {
        Some(result)
    }
}

fn decode_extended_filename(value: String) -> Option<String> {
    let (charset, value) = value.split_once('\'')?;
    let (_, encoded_filename) = value.split_once('\'')?;
    let decoded = percent_decode(encoded_filename)?;

    match charset.trim().to_ascii_lowercase().as_str() {
        "utf-8" => String::from_utf8(decoded).ok(),
        "us-ascii" => String::from_utf8(decoded).ok().filter(|s| s.is_ascii()),
        "iso-8859-1" => Some(decoded.into_iter().map(char::from).collect()),
        _ => None,
    }
}

fn percent_decode(value: &str) -> Option<Vec<u8>> {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return None;
            }
            let high = hex_value(bytes[index + 1])?;
            let low = hex_value(bytes[index + 2])?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    Some(decoded)
}

fn sanitize_filename(filename: &str) -> Option<String> {
    let leaf = filename.trim().rsplit(['/', '\\']).next()?.trim();
    let safe: String = leaf
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let safe = safe.trim();
    if safe.is_empty() || safe == "." || safe == ".." {
        None
    } else {
        Some(truncate_filename(safe))
    }
}

/// Batas kebanyakan filesystem adalah 255 byte per komponen nama. Nama
/// dari Content-Disposition/URL bisa jauh lebih panjang dan membuat
/// pembuatan file gagal ENAMETOOLONG — unduhan pasti error sebelum mulai.
/// Potong ke 200 byte (sisanya memberi ruang untuk suffix `.part.N` /
/// ` (1)`), mempertahankan ekstensi dan batas karakter UTF-8.
fn truncate_filename(name: &str) -> String {
    const MAX_FILENAME_BYTES: usize = 200;
    if name.len() <= MAX_FILENAME_BYTES {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(pos) if pos > 0 && name.len() - pos <= 21 => (&name[..pos], &name[pos..]),
        _ => (name, ""),
    };
    let budget = MAX_FILENAME_BYTES - ext.len();
    let mut end = budget.min(stem.len());
    while end > 0 && !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &stem[..end], ext)
}

fn extract_filename(url: &str) -> (String, bool) {
    let parsed = url::Url::parse(url).ok();
    let query_filename = parsed.as_ref().and_then(|parsed| {
        parsed.query_pairs().find_map(|(key, value)| {
            if key.eq_ignore_ascii_case("filename") || key.eq_ignore_ascii_case("file_name") {
                sanitize_filename(value.as_ref())
            } else {
                None
            }
        })
    });
    if let Some(filename) = query_filename {
        return (filename, true);
    }

    let path_filename = parsed.and_then(|parsed| {
        let encoded = parsed.path_segments()?.next_back()?.to_string();
        let decoded = percent_decode(&encoded)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .unwrap_or(encoded);
        sanitize_filename(&decoded)
    });

    (
        path_filename.unwrap_or_else(|| "download".to_string()),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::{
        apply_filename_hint, chunk_plan, content_disposition_filename, extract_filename,
        is_retryable_status, is_transient_error, parse_content_range_start,
        parse_content_range_total, parse_retry_after, parse_unsatisfied_content_range,
        refill_and_spend, retry_after_of, retry_backoff, sanitize_filename, segment_key,
        segment_window, supports_ranges, transient, transient_after, Cookie, FileInfo,
        FilenameHint, RateLimiter, SegmentCipher, SegmentDecryptor, BURST_SECS,
    };

    #[test]
    fn file_info_debug_redacts_the_cookie() {
        // `FileInfo` ikut tercetak lewat `{:?}` di beberapa jalur error, jadi
        // cookie di dalamnya tidak boleh terbawa.
        let info = FileInfo {
            url: "https://cdn.test/f.zip".into(),
            filename: "f.zip".into(),
            filename_from_content_disposition: false,
            filename_from_url_query: false,
            total_size: 10,
            accept_ranges: true,
            referer: Some("https://situs.test/halaman".into()),
            cookie: Cookie::for_url("sessionid=RAHASIA-USER", "https://cdn.test/f.zip"),
            user_agent: None,
            manifest: None,
        };
        let rendered = format!("{info:?}");
        assert!(!rendered.contains("RAHASIA"), "bocor: {rendered}");
        assert!(
            rendered.contains("f.zip"),
            "field lain harus tetap terlihat"
        );
        assert!(rendered.contains("disensor"), "Debug: {rendered}");
    }

    #[test]
    fn cookie_for_url_trims_and_rejects_the_obvious_junk() {
        assert_eq!(
            Cookie::for_url("  sess=abc  ", "https://situs.test/f.zip")
                .map(|c| c.header_value().to_string()),
            Some("sess=abc".to_string())
        );
        assert_eq!(Cookie::for_url("", "https://situs.test/f"), None);
        assert_eq!(Cookie::for_url("   ", "https://situs.test/f"), None);
        // Origin yang tidak bisa dipakai: cookie ditolak, bukan diterima tanpa
        // pengikat (tanpa pengikat ia akan ikut ke host mana pun).
        assert_eq!(Cookie::for_url("sess=abc", "bukan url"), None);
        assert_eq!(Cookie::for_url("sess=abc", "data:text/html,x"), None);
        assert_eq!(Cookie::for_url("sess=abc", "file:///etc/passwd"), None);
        assert_eq!(Cookie::for_url("sess=abc", "ftp://situs.test/f"), None);
    }

    #[test]
    fn cookie_hanya_dikirim_ke_origin_asalnya() {
        // Ini yang mencegah kebocoran: probe menyimpan URL FINAL hasil redirect,
        // dan URL itulah yang dipakai semua request chunk. Tanpa pengikat
        // origin, sesi login user untuk satu host terkirim ke host lain.
        let cookie = Cookie::for_url("sess=abc", "https://situs.test/unduh/f.zip").unwrap();
        assert_eq!(cookie.origin(), "https://situs.test");

        assert!(cookie.applies_to("https://situs.test/cdn/berkas.bin"));
        assert!(cookie.applies_to("https://situs.test"));

        assert!(!cookie.applies_to("https://cdn.pihak-ketiga.test/f.zip"));
        assert!(!cookie.applies_to("https://sub.situs.test/f.zip"));
        assert!(!cookie.applies_to("http://situs.test/f.zip"));
        assert!(!cookie.applies_to("https://situs.test:8443/f.zip"));
        assert!(!cookie.applies_to("bukan url"));
    }

    #[test]
    fn unsatisfied_content_range_hanya_menerima_bentuk_416() {
        // Bentuk yang sah: server melaporkan ukuran file saat menolak range.
        assert_eq!(
            parse_unsatisfied_content_range("bytes */12345"),
            Some(12345)
        );
        assert_eq!(parse_unsatisfied_content_range("bytes */0"), Some(0));
        assert_eq!(parse_unsatisfied_content_range("  bytes */77  "), Some(77));
        assert_eq!(parse_unsatisfied_content_range("BYTES */7"), Some(7));

        // Header 206 biasa BUKAN 416: harus ditolak, kalau tidak "ukuran total"
        // dibaca dari range yang artinya berbeda.
        assert_eq!(parse_unsatisfied_content_range("bytes 0-0/12345"), None);
        assert_eq!(parse_unsatisfied_content_range("bytes 100-199/250"), None);

        // Rusak / tidak bermakna.
        assert_eq!(parse_unsatisfied_content_range("bytes */*"), None);
        assert_eq!(parse_unsatisfied_content_range("bytes */"), None);
        assert_eq!(parse_unsatisfied_content_range("bytes */-5"), None);
        assert_eq!(parse_unsatisfied_content_range("items */3"), None);
        assert_eq!(parse_unsatisfied_content_range(""), None);
    }

    #[test]
    fn port_non_default_adalah_bagian_dari_origin() {
        let cookie = Cookie::for_url("sess=abc", "https://situs.test:8443/f.zip").unwrap();
        assert_eq!(cookie.origin(), "https://situs.test:8443");
        assert!(cookie.applies_to("https://situs.test:8443/lain.bin"));
        assert!(!cookie.applies_to("https://situs.test/f.zip"));
    }

    #[test]
    fn prefers_rfc5987_filename() {
        let header =
            "attachment; filename=\"fallback.zip\"; filename*=UTF-8''My%20File%20%E2%9C%93.zip";
        assert_eq!(
            content_disposition_filename(header).as_deref(),
            Some("My File ✓.zip")
        );
    }

    #[test]
    fn handles_quoted_filename_and_strips_directories() {
        let header = "attachment; filename=\"folder\\\\report.pdf\"";
        assert_eq!(
            content_disposition_filename(header).as_deref(),
            Some("report.pdf")
        );
    }

    #[test]
    fn prefers_explicit_filename_query_over_random_path() {
        let (filename, from_query) =
            extract_filename("https://example.com/8f72ab9c?filename=video%20final.mp4");
        assert_eq!(filename, "video final.mp4");
        assert!(from_query);
    }

    #[test]
    fn decodes_filename_from_url_path() {
        let (filename, from_query) = extract_filename("https://example.com/video%20final.mp4");
        assert_eq!(filename, "video final.mp4");
        assert!(!from_query);
    }

    #[test]
    fn reads_total_size_from_content_range() {
        assert_eq!(
            parse_content_range_total("bytes 0-0/10485760"),
            Some(10_485_760)
        );
        assert_eq!(parse_content_range_total("bytes 0-99/250"), Some(250));
        // Ukuran tidak diketahui -> None, bukan 0 diam-diam.
        assert_eq!(parse_content_range_total("bytes 0-0/*"), None);
        assert_eq!(parse_content_range_total(""), None);
        assert_eq!(parse_content_range_total("bytes 0-0/"), None);
    }

    #[test]
    fn reads_start_from_content_range() {
        assert_eq!(parse_content_range_start("bytes 0-0/250"), Some(0));
        assert_eq!(parse_content_range_start("bytes 100-199/250"), Some(100));
        assert_eq!(parse_content_range_start("bytes */250"), None);
        assert_eq!(parse_content_range_start(""), None);
        assert_eq!(parse_content_range_start("garbage"), None);
    }

    #[test]
    fn long_filenames_are_truncated_to_filesystem_limit() {
        let long = format!("dir/{}.zip", "a".repeat(400));
        let name = sanitize_filename(&long).unwrap();
        assert_eq!(name.len(), 200);
        assert!(name.ends_with(".zip"));

        // Multi-byte: tidak boleh terpotong di tengah karakter.
        let unicode = format!("{}.pdf", "\u{2713}".repeat(200));
        let name = sanitize_filename(&unicode).unwrap();
        assert!(name.len() <= 200);
        assert!(name.ends_with(".pdf"));
    }

    #[test]
    fn chunk_plan_covers_every_byte_exactly_once() {
        for total in [1u64, 7, 1_000, 1_048_576, 1_048_577, 10_485_763] {
            for n in [1usize, 2, 3, 4, 8, 32] {
                let plan = chunk_plan(total, n);
                // n bisa dipangkas: satu chunk minimal 1 byte.
                let expected_chunks = (n as u64).min(total.max(1)) as usize;
                assert_eq!(plan.len(), expected_chunks);
                assert_eq!(plan.first().unwrap().start, 0);
                assert_eq!(plan.last().unwrap().end, total - 1);
                let covered: u64 = plan.iter().map(|c| c.size).sum();
                assert_eq!(covered, total, "total={total} chunks={n}");
                for pair in plan.windows(2) {
                    assert_eq!(pair[0].end + 1, pair[1].start, "celah di total={total}");
                }
            }
        }
    }

    #[test]
    fn chunk_plan_never_panics_on_degenerate_input() {
        // File kosong: 1 chunk kosong (size 0), bukan 1 byte palsu.
        let empty = chunk_plan(0, 4);
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].size, 0);
        assert_eq!(empty[0].start, 0);
        // num_chunks 0 tidak masuk akal -> dipaksa 1.
        assert_eq!(chunk_plan(100, 0).len(), 1);
        assert_eq!(chunk_plan(100, 0)[0].end, 99);
        // Chunk lebih banyak daripada byte: dipangkas, bukan underflow.
        assert_eq!(chunk_plan(3, 8).len(), 3);
    }

    #[test]
    fn chunk_sizes_are_balanced_within_one_byte() {
        let plan = chunk_plan(1_000_003, 4);
        let sizes: Vec<u64> = plan.iter().map(|c| c.size).collect();
        let max = *sizes.iter().max().unwrap();
        let min = *sizes.iter().min().unwrap();
        assert!(max - min <= 3, "tidak seimbang: {sizes:?}");
    }

    // ── Dukungan Range (temuan #2) ──

    #[test]
    fn partial_content_proves_range_support_without_the_header() {
        // Server yang mengirim header: terdeteksi lewat jalur mana pun.
        assert!(supports_ranges(true, false));
        assert!(supports_ranges(true, true));
        // Server yang TIDAK mengirim Accept-Ranges tapi membalas 206.
        assert!(supports_ranges(false, true));
        // Benar-benar tidak mendukung Range.
        assert!(!supports_ranges(false, false));
    }

    // ── Bandwidth limiter global (temuan #1) ──

    #[test]
    fn burst_credit_is_capped_at_a_fraction_of_a_second() {
        // Idle 60 detik tidak boleh menabung kredit lebih dari BURST_SECS.
        let limit = 1_000_000u64;
        let (tokens, wait) = refill_and_spend(0.0, 60.0, limit, 0);
        assert_eq!(tokens, limit as f64 * BURST_SECS);
        assert_eq!(wait, 0.0);
    }

    #[test]
    fn spending_within_credit_never_waits() {
        let (tokens, wait) = refill_and_spend(500_000.0, 0.0, 1_000_000, 500_000);
        assert_eq!(tokens, 0.0);
        assert_eq!(wait, 0.0);
    }

    #[test]
    fn overspending_becomes_debt_paid_with_sleep() {
        // 500 KB pada limit 1 MB/s dari bucket kosong = utang 0.5 detik.
        let (tokens, wait) = refill_and_spend(0.0, 0.0, 1_000_000, 500_000);
        assert_eq!(tokens, -500_000.0);
        assert!((wait - 0.5).abs() < 1e-9, "wait={wait}");
        // Utang lunas tepat setelah 0.5 detik berlalu.
        let (tokens, wait) = refill_and_spend(tokens, 0.5, 1_000_000, 0);
        assert_eq!(tokens, 0.0);
        assert_eq!(wait, 0.0);
    }

    #[test]
    fn unlimited_and_nan_elapsed_are_safe() {
        // limit 0 = tanpa batas: tidak pernah menunggu, berapapun byte-nya.
        assert_eq!(refill_and_spend(0.0, 0.0, 0, 10_000_000).1, 0.0);
        // Elapsed NaN/negatif/tak terhingga (clock aneh) tidak boleh meracuni
        // bucket: semuanya diperlakukan sebagai "belum ada waktu berlalu".
        assert_eq!(refill_and_spend(0.0, f64::NAN, 1_000_000, 0), (0.0, 0.0));
        assert_eq!(refill_and_spend(0.0, -5.0, 1_000_000, 0), (0.0, 0.0));
        assert_eq!(
            refill_and_spend(0.0, f64::INFINITY, 1_000_000, 0),
            (0.0, 0.0)
        );
    }

    #[tokio::test]
    async fn unlimited_limiter_returns_immediately() {
        let limiter = RateLimiter::new(0);
        assert!(limiter.is_unlimited());
        assert_eq!(limiter.limit_bps(), 0);
        // Tidak boleh tidur walau byte-nya raksasa.
        limiter.acquire(u64::MAX).await;
    }

    #[tokio::test]
    async fn shared_limiter_caps_the_total_not_each_consumer() {
        // 1 MB/s TOTAL untuk dua konsumen, masing-masing 500 KB.
        let limiter = std::sync::Arc::new(RateLimiter::new(1_000_000));
        let started = std::time::Instant::now();
        let mut handles = Vec::new();
        for _ in 0..2 {
            let shared = std::sync::Arc::clone(&limiter);
            handles.push(tokio::spawn(async move {
                for _ in 0..5 {
                    shared.acquire(100_000).await;
                }
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }
        let elapsed = started.elapsed();
        // 1 MB pada 1 MB/s tidak mungkin lebih cepat dari ~1 detik. Versi lama
        // (limit per task) selesai sekitar 0.5 detik karena tiap task mendapat
        // 1 MB/s-nya sendiri — persis bug yang diperbaiki di sini.
        assert!(
            elapsed >= std::time::Duration::from_millis(700),
            "limit global tidak berlaku: {elapsed:?}"
        );
    }

    // ── Klasifikasi retry (temuan #4) ──

    #[test]
    fn only_busy_or_client_timeout_statuses_are_retryable() {
        use reqwest::StatusCode;
        for status in [
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert!(is_retryable_status(status), "{status} harus retryable");
        }
        for status in [
            StatusCode::OK,
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
            StatusCode::GONE,
        ] {
            assert!(
                !is_retryable_status(status),
                "{status} tidak boleh retryable"
            );
        }
    }

    #[test]
    fn marked_transient_errors_are_retryable_and_others_are_not() {
        assert!(is_transient_error(&transient(
            "Chunk 2 tidak lengkap: 10 dari 100 byte"
        )));
        // Error yang dibungkus context tetap terdeteksi lewat root cause.
        let wrapped = transient("koneksi putus").context("saat mengunduh chunk 0");
        assert!(is_transient_error(&wrapped));
        // Kegagalan permanen tidak boleh di-retry.
        assert!(!is_transient_error(&anyhow::anyhow!(
            "Chunk 0 expected HTTP 206, got 403"
        )));
        assert!(!is_transient_error(&anyhow::anyhow!(
            "Part 0 ukurannya 5 byte, seharusnya 100 — merge dibatalkan"
        )));
    }

    /// FileInfo minimal untuk menguji penerapan hint, tanpa jaringan.
    fn probed(filename: &str, from_content_disposition: bool, from_url_query: bool) -> FileInfo {
        FileInfo {
            url: "https://cdn.test/a1b2c3d4".into(),
            filename: filename.into(),
            filename_from_content_disposition: from_content_disposition,
            filename_from_url_query: from_url_query,
            total_size: 1_000,
            accept_ranges: true,
            referer: Some("https://situs.test/halaman".into()),
            cookie: None,
            user_agent: None,
            manifest: None,
        }
    }

    #[test]
    fn filename_hint_keeps_only_the_last_path_component() {
        // Halaman jahat bisa mengirim judul apa pun. Yang sampai ke jalur
        // penamaan berkas harus selalu nama polos, bukan path.
        for (raw, expected) in [
            ("../../.bashrc", ".bashrc"),
            ("/etc/passwd", "passwd"),
            ("C:\\Users\\x\\video.mp4", "video.mp4"),
            ("  Judul Video  ", "Judul Video"),
        ] {
            let hint = FilenameHint::parse(raw).expect("hint seharusnya diterima");
            assert_eq!(hint.as_str(), expected, "hint {raw:?}");
        }

        // Nama yang tidak berarti ditolak seluruhnya, bukan disimpan.
        for raw in ["", "   ", ".", "..", "/"] {
            assert!(
                FilenameHint::parse(raw).is_none(),
                "hint {raw:?} harus ditolak"
            );
        }
    }

    #[test]
    fn filename_hint_with_control_characters_is_rejected() {
        // Protokol socket DLM satu baris per request. CR/LF di dalam field apa
        // pun akan memecah request menjadi dua dan menyelundupkan URL lain ke
        // antrian — sama seperti alasan `Cookie::for_url` menolak karakter kontrol.
        assert!(FilenameHint::parse("judul\r\n{\"url\":\"https://jahat.test\"}").is_none());
        assert!(FilenameHint::parse("judul\n").is_none());
        assert!(FilenameHint::parse("judul\r").is_none());
        assert!(FilenameHint::parse("kolom\ttab").is_none());
        // Karakter kontrol diperiksa, bukan dirapikan: nilai yang sesudah
        // dibersihkan jadi sah pun tetap ditolak.
        assert!(FilenameHint::parse("\u{7f}judul").is_none());
    }

    #[test]
    fn oversized_filename_hint_is_rejected() {
        let pas = "a".repeat(super::MAX_HINT_LEN);
        assert!(
            FilenameHint::parse(&pas).is_some(),
            "tepat di batas harus diterima"
        );
        let lebih = "a".repeat(super::MAX_HINT_LEN + 1);
        assert!(
            FilenameHint::parse(&lebih).is_none(),
            "lewat batas harus ditolak"
        );
    }

    #[test]
    fn filename_hint_borrows_the_extension_from_the_url_name() {
        // Judul halaman hampir tidak pernah berekstensi, dan berkas video
        // tanpa `.mp4` tidak dikenali pemutar maupun file manager.
        let hint = FilenameHint::parse("Judul Video").expect("hint sah");
        assert_eq!(hint.with_extension_from("a1b2c3d4.mp4"), "Judul Video.mp4");
        assert_eq!(
            hint.with_extension_from("a1b2c3d4.webm"),
            "Judul Video.webm"
        );

        // Hint yang sudah berekstensi tidak ditimpa.
        let punya = FilenameHint::parse("Klip.webm").expect("hint sah");
        assert_eq!(punya.with_extension_from("a1b2c3d4.mp4"), "Klip.webm");

        // Fallback tanpa ekstensi yang masuk akal tidak menyumbang apa pun.
        assert_eq!(hint.with_extension_from("a1b2c3d4"), "Judul Video");
        assert_eq!(hint.with_extension_from(".bashrc"), "Judul Video");
        assert_eq!(hint.with_extension_from("download"), "Judul Video");
    }

    #[test]
    fn a_dot_inside_a_title_is_not_an_extension() {
        // Tanpa aturan ini "Versi 2." diperlakukan sudah berekstensi dan
        // berkasnya tersimpan tanpa `.mp4`.
        let hint = FilenameHint::parse("Versi 2. Sekarang lebih cepat").expect("hint sah");
        let dipakai = hint.with_extension_from("clip.mp4");
        assert_eq!(dipakai, "Versi 2. Sekarang lebih cepat.mp4");
    }

    #[test]
    fn content_disposition_beats_the_hint() {
        // Server tahu isi berkasnya; halaman hanya menebak.
        let mut info = probed("dari-server.mp4", true, false);
        let hint = FilenameHint::parse("Judul Halaman").expect("hint sah");
        apply_filename_hint(&mut info, Some(&hint));
        assert_eq!(info.filename, "dari-server.mp4");
        assert!(info.filename_from_content_disposition);
    }

    #[test]
    fn hint_is_not_an_authoritative_filename() {
        // `filename_from_url_query` harus MATI setelah hint terpakai. Flag itu
        // yang membuat probe berhenti di HEAD dan yang membuat App berani
        // mengganti nama saat retry — kalau menyala, usulan dari halaman
        // diperlakukan sebagai nama otoritatif.
        let mut info = probed("a1b2c3d4.mp4", false, true);
        let hint = FilenameHint::parse("Judul Halaman").expect("hint sah");
        apply_filename_hint(&mut info, Some(&hint));
        assert_eq!(info.filename, "Judul Halaman.mp4");
        assert!(!info.filename_from_url_query);
        assert!(!info.filename_from_content_disposition);
    }

    #[test]
    fn without_a_hint_the_probe_result_is_untouched() {
        let mut info = probed("a1b2c3d4.mp4", false, true);
        apply_filename_hint(&mut info, None);
        assert_eq!(info.filename, "a1b2c3d4.mp4");
        assert!(info.filename_from_url_query, "flag tidak boleh berubah");
    }

    // ── Stream HLS: ditolak, bukan disimpan sebagai berkas video ──

    /// `FileInfo` berbentuk hasil probe sebuah playlist HLS.
    fn hls(segment_count: usize, metode_kunci: Option<&str>, external_audio: bool) -> FileInfo {
        let mut info = probed("index.ts", false, false);
        info.manifest = Some(crate::stream::ManifestSummary {
            kind: crate::stream::Kind::Hls,
            playlist_url: "https://cdn.test/vod/index.m3u8".into(),
            segment_count,
            duration_secs: 1800.0,
            ended: true,
            encrypted: metode_kunci.is_some(),
            unsupported_key: metode_kunci.map(str::to_string),
            external_audio,
            container: "ts",
            detail: format!("{segment_count} segmen; VOD"),
            quality: None,
        });
        info
    }

    /// Playlist media sederhana untuk menguji pembentukan `FileInfo`.
    fn media_playlist(segments: usize, init_segment: bool) -> crate::stream::MediaPlaylist {
        let init = if init_segment {
            Some(crate::stream::Segment {
                url: "https://cdn.test/vod/init.mp4".into(),
                duration: 0.0,
                byte_range: None,
                key: None,
            })
        } else {
            None
        };
        crate::stream::MediaPlaylist {
            segments: (0..segments)
                .map(|index| crate::stream::Segment {
                    url: format!("https://cdn.test/vod/seg{index}.ts"),
                    duration: 6.0,
                    byte_range: None,
                    key: None,
                })
                .collect(),
            total_duration: 6.0 * segments as f64,
            target_duration: Some(6.0),
            media_sequence: 0,
            ended: true,
            playlist_type: Some("VOD".into()),
            init_segment: init,
            init_changes: vec![],
            keys: vec![],
            discontinuities: 0,
        }
    }

    #[test]
    fn the_output_name_uses_the_container_not_the_playlist_extension() {
        // Menyimpan hasil penggabungan segmen sebagai `index.m3u8` menghasilkan
        // berkas video yang tidak dikenali pemutar maupun file manager.
        let url = "https://cdn.test/vod/index.m3u8?token=abc";
        let info = super::stream_file_info(
            url,
            url,
            &media_playlist(2, false),
            false,
            super::RequestHeaders {
                referer: Some("https://situs.test/nonton"),
                ..Default::default()
            },
        );
        assert_eq!(info.filename, "index.ts");
        assert_eq!(info.url, url, "playlist yang diunduh tetap tercatat");
        // Ukuran total tidak diketahui sebelum semua segmen masuk, dan Range
        // tidak berlaku untuk playlist — keduanya harus terlihat dari hasil
        // probe supaya jalur multi-chunk tidak dicoba.
        assert_eq!(info.total_size, 0);
        assert!(!info.accept_ranges);
        assert!(!info.filename_from_content_disposition);
        assert!(!info.filename_from_url_query);
        assert_eq!(info.referer.as_deref(), Some("https://situs.test/nonton"));
        assert!(info.cookie.is_none(), "cookie tidak pernah dibuat di sini");

        let manifest = info.manifest.expect("ringkasan manifest terisi");
        assert_eq!(manifest.kind, crate::stream::Kind::Hls);
        assert_eq!(manifest.segment_count, 2);
        assert_eq!(manifest.duration_secs, 12.0);
        assert!(manifest.ended);
        assert!(!manifest.encrypted);
        assert!(!manifest.external_audio);
        assert_eq!(manifest.container, "ts");
        assert!(manifest.blocker().is_none(), "playlist ini bisa diunduh");
    }

    #[test]
    fn an_fmp4_playlist_names_its_output_mp4() {
        // `#EXT-X-MAP` berarti fragmen MP4, bukan TS: concat-nya tetap sah
        // dengan ekstensi `.mp4`.
        let info = super::stream_file_info(
            "https://cdn.test/vod/master.m3u8",
            "https://cdn.test/vod/1080p.m3u8",
            &media_playlist(3, true),
            false,
            super::RequestHeaders::default(),
        );
        assert_eq!(info.filename, "master.mp4");
        assert_eq!(info.manifest.expect("manifest").container, "mp4");
    }

    #[test]
    fn the_hint_from_the_page_can_rename_a_stream_too() {
        // Halaman tahu judul videonya; manifest hanya tahu nama berkas CDN.
        let url = "https://cdn.test/vod/a1b2c3d4.m3u8";
        let mut info = super::stream_file_info(
            url,
            url,
            &media_playlist(1, false),
            false,
            super::RequestHeaders::default(),
        );
        let hint = FilenameHint::parse("Judul Video").expect("hint sah");
        apply_filename_hint(&mut info, Some(&hint));
        assert_eq!(info.filename, "Judul Video.ts");
    }

    #[test]
    fn the_work_dir_is_hidden_and_derived_from_the_output_name() {
        // `remove_part_files` di app.rs harus bisa menemukan sisa segmen dari
        // task yang dimuat ulang setelah restart, jadi namanya diturunkan dari
        // nama berkas tujuan, bukan dari task id yang tidak terlihat di disk.
        let output = std::path::Path::new("/unduh/Film.ts");
        let work = super::stream_work_dir(output);
        assert_eq!(work, std::path::PathBuf::from("/unduh/.Film.ts.segments"));
        let part = super::segment_part_path(&work.join("seg-00000"));
        assert_eq!(
            part,
            std::path::PathBuf::from("/unduh/.Film.ts.segments/seg-00000.part")
        );
    }

    #[test]
    fn the_size_estimate_grows_from_the_average_segment() {
        let mut state = super::StreamState::new(4);
        assert_eq!(state.estimate(), 0, "belum ada dasar untuk memperkirakan");
        state.bytes = 1_000;
        state.done = 1;
        assert_eq!(state.estimate(), 4_000);
        state.bytes = 3_000;
        state.done = 3;
        assert_eq!(state.estimate(), 4_000, "rata-rata 1000 x 4 segmen");
        // Selesai: tepat jumlah byte yang ada, bukan perkiraan lagi.
        state.bytes = 12_000;
        state.done = 4;
        assert_eq!(state.estimate(), 12_000);
        // Perkiraan tidak boleh lebih kecil dari yang sudah benar-benar
        // diunduh, kalau tidak progress bar bergerak mundur.
        state.bytes = 10_000;
        state.done = 4;
        assert_eq!(state.estimate(), 10_000);
    }

    /// Direktori sementara unik per test.
    ///
    /// Wajib unik: `cargo test` menjalankan test paralel secara default, jadi
    /// direktori bersama akan saling dihapus di tengah test lain dan hasilnya
    /// tidak bisa direproduksi.
    fn work_dir_for_test(label: &str) -> std::path::PathBuf {
        let name = format!("dlm-uji-stream-{}-{label}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("direktori sementara jadi");
        dir
    }

    /// Jalankan `download` sampai selesai dan kumpulkan semua event-nya.
    ///
    /// Worker di-spawn supaya channel bisa dikuras bersamaan: `download`
    /// mengirim satu `ChunkProgress` per segmen dan akan terblokir kalau tidak
    /// ada yang membacanya — di aplikasi sungguhan yang membaca adalah event
    /// loop `app.rs`. Direktori sengaja TIDAK dibuat di sini: test resume perlu
    /// menyiapkan isinya lebih dulu.
    ///
    /// Jendela segmennya 1, jadi seluruh tes yang memakai helper ini menguji
    /// jalur "satu segmen pada satu waktu" walau jalur kodenya sekarang bisa
    /// paralel; tes jendela lebar memanggil [`run_download_window`].
    async fn run_download(
        info: &FileInfo,
        dir: &std::path::Path,
        cancel: tokio_util::sync::CancellationToken,
    ) -> (anyhow::Result<()>, Vec<super::DownloadEvent>) {
        run_download_window(info, dir, cancel, 1).await
    }

    /// Sama seperti [`run_download`] tetapi memilih lebar jendela segmen, yaitu
    /// `num_chunks` yang dilihat `Downloader`.
    async fn run_download_window(
        info: &FileInfo,
        dir: &std::path::Path,
        cancel: tokio_util::sync::CancellationToken,
        window: usize,
    ) -> (anyhow::Result<()>, Vec<super::DownloadEvent>) {
        let worker_dir = dir.to_path_buf();
        let owned = info.clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let limiter = std::sync::Arc::new(RateLimiter::new(0));
        let downloader = super::Downloader::new(window, limiter, "dlm-uji").unwrap();
        let handle = tokio::spawn(async move {
            downloader
                .download(&owned, &worker_dir, "t1", tx, cancel)
                .await
        });
        let mut events = Vec::new();
        // `recv()` berhenti sendiri begitu worker selesai dan `tx` jatuh.
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        let result = handle.await.expect("worker stream tidak boleh panic");
        (result, events)
    }

    /// Pegangan ke server uji: alamatnya, plus dua hal yang bisa diamati dari
    /// luar.
    ///
    /// `serve_with` hanya butuh alamatnya. Tes jalur paralel butuh keduanya,
    /// karena "diunduh bersamaan" tidak terlihat dari berkas hasilnya: berkas
    /// yang benar bisa datang dari unduhan sekuensial maupun paralel.
    struct TestServer {
        base: String,
        /// Jumlah request yang dilayani bersamaan, tertinggi yang pernah
        /// terlihat.
        peak: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        /// Path yang jawabannya sudah dilepas, dalam urutan pelepasan.
        finished: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    /// Server HTTP/1.1 minimal di 127.0.0.1 untuk menguji jalur stream.
    ///
    /// Ditulis tangan karena yang dibutuhkan hanya "jawab request dengan body
    /// ini, lalu tutup koneksi" — bukan dependensi test baru. Setiap jawaban
    /// memakai `Connection: close` supaya keep-alive tidak perlu diurus, HEAD
    /// dijawab tanpa body (seperti HTTP yang benar), dan path yang tidak dikenal
    /// dibalas 404: test yang salah ketik gagal terang-terangan, bukan
    /// diam-diam mengunduh sesuatu yang lain.
    ///
    /// Mengembalikan base URL server, misalnya `http://127.0.0.1:39211`.
    async fn serve(routes: Vec<(String, String, Vec<u8>)>) -> String {
        // Mengabaikan Range adalah DEFAULT, bukan kelalaian: seluruh tes
        // unduhan berkas ditulis terhadap server uji yang seperti itu, dan
        // membalik defaultnya diam-diam mengubah `accept_ranges` hasil probe
        // (206 dibaca sebagai "server mendukung Range") sehingga unduhan yang
        // tadinya satu arus pindah ke jalur chunk. Tes BYTERANGE meminta
        // server yang patuh lewat [`serve_with`].
        serve_with(routes, false).await
    }

    /// Seperti [`serve`], dengan pilihan untuk MENGHORMATI header `Range`
    /// (206 + `Content-Range`). `honor_range = false` memainkan peran server
    /// yang mengabaikannya.
    ///
    /// Server yang mengabaikan Range itu ada di dunia nyata, dan untuk playlist
    /// `#EXT-X-BYTERANGE` jawabannya (200 berisi seluruh berkas) harus ditolak —
    /// bukan disimpan sebagai satu segmen.
    ///
    /// `hold` menahan setiap jawaban menurut path-nya. Jeda itulah yang membuat
    /// tes bisa membedakan unduhan sekuensial dari yang paralel: tanpa jeda dua
    /// request di loopback hampir tidak pernah tumpang tindih, jadi puncak
    /// in-flight selalu 1 walau jendelanya lebar.
    ///
    /// Mengembalikan [`TestServer`]: alamatnya di `base`, misalnya
    /// `http://127.0.0.1:39211`.
    async fn serve_holding<F>(
        routes: Vec<(String, String, Vec<u8>)>,
        honor_range: bool,
        hold: F,
    ) -> TestServer
    where
        // `Copy` karena tiap koneksi di-spawn sebagai task sendiri dan
        // memerlukannya; `Send + 'static` karena `tokio::spawn` menuntutnya.
        F: Fn(&str) -> std::time::Duration + Copy + Send + 'static,
    {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let in_flight = std::sync::Arc::new(AtomicUsize::new(0));
        let peak = std::sync::Arc::new(AtomicUsize::new(0));
        let finished = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        // Di-clone lebih dulu: loop accept di bawah menangkap Arc-nya dengan
        // memindahkan, padahal dua di antaranya harus ikut dikembalikan.
        let peak_out = peak.clone();
        let finished_out = finished.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let routes = routes.clone();
                let hold_this = hold;
                let in_flight = in_flight.clone();
                let peak = peak.clone();
                let finished = finished.clone();
                tokio::spawn(async move {
                    let berjalan = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(berjalan, Ordering::SeqCst);
                    let mut buffer = [0u8; 8192];
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                    let mut fields = request.split_whitespace();
                    let method = fields.next().unwrap_or("GET").to_string();
                    let target = fields.next().unwrap_or("/").to_string();
                    // Query string bukan bagian dari path. Server sungguhan
                    // mencocokkan path lebih dulu, dan tes pengenalan manifest
                    // justru memakai URL bertoken (`/manifest?token=abc`) —
                    // tanpa pemotongan ini rute tidak pernah cocok dan server
                    // uji membalas 404 untuk request yang sebenarnya sah.
                    let path = match target.split_once('?') {
                        Some((path, _)) => path,
                        None => target.as_str(),
                    };
                    let hit = routes.iter().find(|(route, _, _)| *route == path);
                    let requested = request.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if !name.eq_ignore_ascii_case("Range") {
                            return None;
                        }
                        Some(value.trim().to_string())
                    });
                    let (status, content_type, body, content_range) = match hit {
                        Some((_, content_type, body)) => {
                            let whole = body.as_slice();
                            let wanted = if honor_range {
                                requested
                                    .as_deref()
                                    .and_then(|header| byte_range_of(header, whole.len()))
                            } else {
                                None
                            };
                            match wanted {
                                Some((start, end)) => (
                                    "206 Partial Content",
                                    content_type.as_str(),
                                    &whole[start..=end],
                                    Some(format!("bytes {start}-{end}/{}", whole.len())),
                                ),
                                None => ("200 OK", content_type.as_str(), whole, None),
                            }
                        }
                        None => ("404 Not Found", "text/plain", [].as_slice(), None),
                    };
                    let jeda = hold_this(path);
                    if !jeda.is_zero() {
                        tokio::time::sleep(jeda).await;
                    }
                    // Dicatat dan dilepas SEBELUM body ditulis: begitu body
                    // sampai, klien bebas memulai segmen berikutnya, dan
                    // pencacah yang belum turun akan memperlihatkan puncak
                    // "jendela + 1" yang sebenarnya tidak pernah terjadi.
                    finished.lock().unwrap().push(path.to_string());
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    // Penanda "tanpa Content-Length" dilepas di sini dan
                    // header panjangnya tidak ditulis. `Connection: close`
                    // membuat klien membaca body sampai koneksi ditutup —
                    // bentuk yang dilihat reqwest dari jawaban chunked.
                    let (content_type, declare_length) =
                        match content_type.strip_prefix(TANPA_CONTENT_LENGTH) {
                            Some(sisa) => (sisa, false),
                            None => (content_type, true),
                        };
                    let mut head = format!("HTTP/1.1 {status}\r\n");
                    head.push_str(&format!("Content-Type: {content_type}\r\n"));
                    if declare_length {
                        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
                    }
                    if let Some(range) = &content_range {
                        head.push_str(&format!("Content-Range: {range}\r\n"));
                    }
                    head.push_str("Connection: close\r\n\r\n");
                    socket.write_all(head.as_bytes()).await.ok();
                    if method != "HEAD" {
                        socket.write_all(body).await.ok();
                    }
                    socket.flush().await.ok();
                });
            }
        });
        TestServer {
            base,
            peak: peak_out,
            finished: finished_out,
        }
    }

    /// Bentuk yang dipakai hampir semua tes: menjawab tanpa jeda dan hanya
    /// mengembalikan alamatnya.
    async fn serve_with(routes: Vec<(String, String, Vec<u8>)>, honor_range: bool) -> String {
        serve_holding(routes, honor_range, |_| std::time::Duration::ZERO)
            .await
            .base
    }

    /// Satu rute server uji: path, Content-Type, dan body.
    fn route(path: &str, content_type: &str, body: &[u8]) -> (String, String, Vec<u8>) {
        (path.to_string(), content_type.to_string(), body.to_vec())
    }

    /// Penanda pada Content-Type rute: jawaban dikirim tanpa `Content-Length`.
    /// Dititipkan ke Content-Type karena bentuk tuple rute sudah dipakai di
    /// puluhan tes, dan menambah unsur berarti mengubah semuanya.
    const TANPA_CONTENT_LENGTH: &str = "x-tanpa-panjang;";

    /// Rute yang panjang jawabannya tidak diumumkan lebih dulu.
    ///
    /// Server sungguhan melakukan ini setiap kali menjawab dengan
    /// `Transfer-Encoding: chunked`, jadi jalur kode yang tidak bisa membaca
    /// `Content-Length` perlu tesnya sendiri.
    fn route_streamed(path: &str, content_type: &str, body: &[u8]) -> (String, String, Vec<u8>) {
        (
            path.to_string(),
            format!("{TANPA_CONTENT_LENGTH}{content_type}"),
            body.to_vec(),
        )
    }

    /// Playlist VOD dengan `n` segmen bernama `s0.ts` sampai `s<n-1>.ts`.
    ///
    /// Tes jendela paralel butuh segmen lebih banyak daripada jendelanya,
    /// supaya "beberapa sekaligus" bisa dibedakan dari "satu per satu".
    fn playlist_of(n: usize) -> String {
        let mut text = String::from("#EXTM3U\n");
        text.push_str("#EXT-X-TARGETDURATION:6\n#EXT-X-PLAYLIST-TYPE:VOD\n");
        for index in 0..n {
            text.push_str(&format!("#EXTINF:6.0,\ns{index}.ts\n"));
        }
        text.push_str("#EXT-X-ENDLIST\n");
        text
    }

    /// `hold` untuk [`serve_holding`]: tahan jawaban segmen selama `ms`, jawab
    /// manifest seketika.
    ///
    /// Manifest dilewatkan karena probe dan pembacaan ulang playlist terjadi
    /// SEBELUM segmen pertama diminta: menahannya hanya memperlambat tes dan
    /// menggeser saat pembatalan relatif terhadap segmen yang sedang terbang.
    fn hold_segments(ms: u64) -> impl Fn(&str) -> std::time::Duration + Copy + Send + 'static {
        move |path| {
            if path.ends_with(".m3u8") {
                std::time::Duration::ZERO
            } else {
                std::time::Duration::from_millis(ms)
            }
        }
    }

    /// Header `Range: bytes=<awal>-<akhir>` → pasangan inklusif, dipotong ke
    /// panjang body. `None` kalau headernya tidak ada, rusak, atau tidak bisa
    /// dipenuhi; server sungguhan membalas 416 untuk yang terakhir, tapi tes
    /// tidak membutuhkan ketelitian sampai ke sana.
    fn byte_range_of(header: &str, len: usize) -> Option<(usize, usize)> {
        let (start, end) = header.strip_prefix("bytes=")?.split_once('-')?;
        let start: usize = start.trim().parse().ok()?;
        let end: usize = end.trim().parse().ok()?;
        if start > end || start >= len {
            return None;
        }
        Some((start, end.min(len - 1)))
    }

    const PLAYLIST_TYPE: &str = "application/vnd.apple.mpegurl";

    /// Playlist VOD tiga segmen dengan isi yang mudah dikenali.
    const VOD_PLAYLIST: &str = "\
#EXTM3U
#EXT-X-VERSION:3
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXTINF:6.0,
seg0.ts
#EXTINF:6.0,
seg1.ts
#EXTINF:4.5,
seg2.ts
#EXT-X-ENDLIST
";

    /// Playlist `#EXT-X-BYTERANGE`: SATU berkas besar dipotong tiga segmen, dan
    /// segmen kedua tidak menyebut offset (melanjutkan ujung segmen pertama).
    const RANGED_PLAYLIST: &[u8] = b"\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXTINF:6.0,
#EXT-X-BYTERANGE:4@0
movie.ts
#EXTINF:6.0,
#EXT-X-BYTERANGE:6
movie.ts
#EXTINF:6.0,
#EXT-X-BYTERANGE:4@10
movie.ts
#EXT-X-ENDLIST
";

    /// Master playlist dua kualitas. Angka bitratenya berjauhan supaya batas
    /// apa pun di antaranya memilih dengan tegas, tidak bergantung pembulatan.
    const TWO_QUALITY_MASTER: &str = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360
low.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1280x720
vod.m3u8
";

    /// Media playlist varian rendah: SATU segmen dengan byte yang tidak mirip
    /// segmen varian mana pun, jadi isi berkas hasilnya membuktikan varian
    /// mana yang benar-benar diunduh.
    const LOW_QUALITY_PLAYLIST: &str = "#EXTM3U\n#EXTINF:6.0,\nlow.ts\n#EXT-X-ENDLIST\n";

    /// Berkas yang dipotong `RANGED_PLAYLIST`. 20 byte, tapi hanya 14 byte
    /// pertamanya yang disebut playlist — selisih itu yang membuktikan Range
    /// benar-benar dikirim.
    const SHARED_BODY: &[u8] = b"AAAABBBBBBCCCCDDDDEEEE";

    /// Probe sungguhan (HEAD, lalu GET kalau perlu) terhadap server uji.
    ///
    /// Referer ikut dikirim karena stream justru membutuhkannya: banyak CDN
    /// menolak request segmen tanpa `Referer` halaman pemutarnya.
    async fn probe_url(url: &str) -> FileInfo {
        let limiter = std::sync::Arc::new(RateLimiter::new(0));
        let downloader = super::Downloader::new(1, limiter, "dlm-uji").unwrap();
        downloader
            .probe(
                url,
                Some("https://situs.test/nonton"),
                None,
                None,
                None,
                None,
            )
            .await
            .expect("probe playlist berhasil")
    }

    /// Probe dengan batas bitrate pilihan user (bit/detik).
    ///
    /// `None` berarti "kualitas terbaik" dan itu yang dipakai seluruh tes lain,
    /// jadi helper ini ada supaya batasnya diuji lewat jalur yang sama persis
    /// dengan yang dilewati permintaan dari panel browser.
    async fn probe_url_limited(url: &str, max_bandwidth: Option<u64>) -> FileInfo {
        let limiter = std::sync::Arc::new(RateLimiter::new(0));
        let downloader = super::Downloader::new(1, limiter, "dlm-uji").unwrap();
        downloader
            .probe(
                url,
                Some("https://situs.test/nonton"),
                None,
                None,
                max_bandwidth,
                None,
            )
            .await
            .expect("probe playlist berhasil")
    }

    /// Probe lalu unduh sampai selesai di direktori sementara berlabel `label`.
    async fn probe_and_download(
        routes: Vec<(String, String, Vec<u8>)>,
        path: &str,
        label: &str,
    ) -> (
        FileInfo,
        anyhow::Result<()>,
        std::path::PathBuf,
        Vec<super::DownloadEvent>,
    ) {
        let base = serve(routes).await;
        let info = probe_url(&format!("{base}{path}")).await;
        let dir = work_dir_for_test(label);
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, events) = run_download(&info, &dir, cancel).await;
        (info, result, dir, events)
    }

    #[tokio::test]
    async fn a_playlist_served_as_octet_stream_is_still_recognised() {
        // Banyak server mengirim `.m3u8` sebagai `application/octet-stream`.
        // Kalau pengenalan berhenti di Content-Type, DLM menyimpan playlist itu
        // sebagai berkas video — persis kegagalan yang ingin dicegah.
        let base = serve(vec![route(
            "/vod/index.m3u8",
            "application/octet-stream",
            VOD_PLAYLIST.as_bytes(),
        )])
        .await;
        let info = probe_url(&format!("{base}/vod/index.m3u8")).await;

        let manifest = info.manifest.expect("manifest dikenali dari ekor URL");
        assert_eq!(manifest.kind, crate::stream::Kind::Hls);
        assert_eq!(manifest.segment_count, 3);
        assert_eq!(manifest.duration_secs, 16.5);
        assert!(manifest.ended);
        assert!(!manifest.encrypted);
        assert_eq!(manifest.container, "ts");
        assert!(manifest.blocker().is_none());
        // Nama berkas: ekstensi playlist diganti container hasil penggabungan.
        assert_eq!(info.filename, "index.ts");
        assert_eq!(info.total_size, 0, "ukuran total stream tidak diketahui");
        assert!(!info.accept_ranges);
        assert_eq!(info.referer.as_deref(), Some("https://situs.test/nonton"));
        // URL segmen diselesaikan terhadap URL FINAL playlist, jadi yang
        // tercatat adalah playlist-nya sendiri, bukan manifest induknya.
        assert!(info.url.ends_with("/vod/index.m3u8"), "{}", info.url);
    }

    #[tokio::test]
    async fn a_content_type_recognises_a_manifest_without_an_extension() {
        // URL bertoken seperti `/manifest?token=…` tidak punya ekor `.m3u8`;
        // hanya Content-Type yang bisa mengenalinya.
        let base = serve(vec![route(
            "/manifest",
            PLAYLIST_TYPE,
            VOD_PLAYLIST.as_bytes(),
        )])
        .await;
        let info = probe_url(&format!("{base}/manifest?token=abc")).await;
        let manifest = info.manifest.expect("dikenali dari Content-Type");
        assert_eq!(manifest.segment_count, 3);
        assert_eq!(info.filename, "manifest.ts");
    }

    #[tokio::test]
    async fn hls_segments_are_downloaded_and_merged_in_playlist_order() {
        let routes = vec![
            route("/vod/index.m3u8", PLAYLIST_TYPE, VOD_PLAYLIST.as_bytes()),
            route("/vod/seg0.ts", "video/mp2t", b"AAAA"),
            route("/vod/seg1.ts", "video/mp2t", b"BBBBBB"),
            route("/vod/seg2.ts", "video/mp2t", b"CC"),
        ];
        let (info, result, dir, events) =
            probe_and_download(routes, "/vod/index.m3u8", "gabung").await;
        result.expect("unduhan stream berhasil");

        // Concat MPEG-TS tidak butuh muxer: byte segmen dalam urutan playlist
        // sudah menjadi aliran yang sah. Urutan yang salah tidak terlihat dari
        // ukuran berkas, jadi isinya diperiksa langsung.
        let output = dir.join(&info.filename);
        assert_eq!(std::fs::read(&output).unwrap(), b"AAAABBBBBBCC");
        // Direktori kerja dibersihkan setelah berkas final utuh.
        assert!(!super::stream_work_dir(&output).exists(), "sisa segmen");

        // Event yang dibutuhkan TUI. `Started` wajib lebih dulu: tanpa itu
        // vektor `chunk_progress` di app.rs kosong dan semua ChunkProgress
        // dibuang karena indeksnya di luar vektor.
        let first = events.first().expect("ada event");
        assert!(
            matches!(first, super::DownloadEvent::Started { num_chunks: 1, .. }),
            "event pertama: {first:?}"
        );
        let progress = events
            .iter()
            .filter(|event| matches!(event, super::DownloadEvent::ChunkProgress { .. }))
            .count();
        // Lima, bukan empat: laporan awal sebelum segmen pertama diambil, satu
        // per segmen, lalu laporan akhir sesudah penggabungan. app.rs memakai
        // ChunkProgress untuk memperbarui `downloaded`, jadi laporan akhir itulah
        // yang membuat ukuran di TUI sama dengan berkas di disk.
        assert_eq!(progress, 5, "awal + 3 segmen + akhir: {events:?}");
        // Laporan terakhir harus memakai ukuran PASTI hasil penggabungan, bukan
        // perkiraan: angka inilah yang ditampilkan sebagai ukuran berkas.
        let final_report = events.iter().rev().find_map(|event| match event {
            super::DownloadEvent::StreamProgress {
                total_bytes,
                segments_done,
                segments_total,
                ..
            } => Some((*total_bytes, *segments_done, *segments_total)),
            _ => None,
        });
        assert_eq!(final_report, Some((12, 3, 3)));
        let last = events.last().expect("ada event");
        assert!(
            matches!(last, super::DownloadEvent::Completed { .. }),
            "event terakhir: {last:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_master_playlist_downloads_its_best_variant() {
        // Pemilihan kualitas terjadi saat probe: user melihat SATU unduhan,
        // bukan tiga pilihan, dan yang diambil adalah bitrate tertinggi. URI di
        // master playlist relatif, jadi penyelesaian URI ikut teruji.
        let master = TWO_QUALITY_MASTER.as_bytes();
        let low = LOW_QUALITY_PLAYLIST.as_bytes();
        let routes = vec![
            route("/hls/master.m3u8", PLAYLIST_TYPE, master),
            route("/hls/low.m3u8", PLAYLIST_TYPE, low),
            route("/hls/low.ts", "video/mp2t", b"rendah"),
            route("/hls/vod.m3u8", PLAYLIST_TYPE, VOD_PLAYLIST.as_bytes()),
            route("/hls/seg0.ts", "video/mp2t", b"AAAA"),
            route("/hls/seg1.ts", "video/mp2t", b"BBBBBB"),
            route("/hls/seg2.ts", "video/mp2t", b"CC"),
        ];
        let (info, result, dir, _) = probe_and_download(routes, "/hls/master.m3u8", "master").await;
        result.expect("stream dari master playlist berhasil");

        let manifest = info.manifest.expect("manifest");
        assert_eq!(manifest.segment_count, 3, "kualitas terbaik yang dipilih");
        assert!(manifest.playlist_url.ends_with("/hls/vod.m3u8"));
        // Kualitas yang terpilih ikut dilaporkan, karena "terbaik" saja tidak
        // bisa dipercaya begitu batas bitrate bisa dipasang user.
        assert_eq!(manifest.quality.as_deref(), Some("1280x720 @ 2800 kbps"));
        // Nama berkas diturunkan dari manifest yang diminta user, bukan dari
        // playlist kualitas yang dipilih di belakang layar.
        assert_eq!(info.filename, "master.ts");
        let merged = std::fs::read(dir.join(&info.filename)).unwrap();
        assert_eq!(merged, b"AAAABBBBBBCC", "varian rendah tidak boleh ikut");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_resumed_stream_only_fetches_the_missing_segments() {
        // Resume stream bukan "lanjut dari byte terakhir": satu berkas untuk
        // 900 segmen tidak punya titik lanjut yang berarti. Satuannya segmen —
        // yang sudah utuh di disk tidak diunduh ulang, dan yang setengah jadi
        // (masih `.part`) diulang dari awal.
        let dir = work_dir_for_test("resume");
        let output_path = dir.join("index.ts");
        let work_dir = super::stream_work_dir(&output_path);
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::write(work_dir.join("seg-00000"), b"AAAA").unwrap();
        std::fs::write(work_dir.join("seg-00001.part"), b"BB").unwrap();

        // Server sengaja menjawab seg0 dengan isi BERBEDA: kalau "XXXX" ikut
        // tergabung, berarti segmen yang sudah ada diunduh ulang.
        let routes = vec![
            route("/vod/index.m3u8", PLAYLIST_TYPE, VOD_PLAYLIST.as_bytes()),
            route("/vod/seg0.ts", "video/mp2t", b"XXXX"),
            route("/vod/seg1.ts", "video/mp2t", b"BBBBBB"),
            route("/vod/seg2.ts", "video/mp2t", b"CC"),
        ];
        let base = serve(routes).await;
        let mut info = probed("index.ts", false, false);
        info.url = format!("{base}/vod/index.m3u8");
        let playlist_url = info.url.clone();
        info.manifest = Some(crate::stream::ManifestSummary::from_media(
            &media_playlist(3, false),
            &playlist_url,
            false,
        ));
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, events) = run_download(&info, &dir, cancel).await;
        result.expect("resume stream berhasil");

        assert_eq!(
            std::fs::read(dir.join("index.ts")).unwrap(),
            b"AAAABBBBBBCC",
            "segmen dari sesi sebelumnya dipakai apa adanya"
        );
        // Laporan pertama sudah menghitung segmen yang ada di disk, jadi TUI
        // tidak menampilkan 0% untuk unduhan yang sebenarnya sudah 1/3 selesai.
        let first_report = events.iter().find_map(|event| match event {
            super::DownloadEvent::StreamProgress { segments_done, .. } => Some(*segments_done),
            _ => None,
        });
        assert_eq!(first_report, Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── jendela unduhan paralel per segmen (M4 butir 4d) ──

    #[tokio::test]
    async fn segments_are_fetched_in_parallel_up_to_the_window() {
        // Enam segmen dengan jendela tiga. Yang dibuktikan di sini bukan
        // hasilnya — berkas yang isinya benar bisa datang dari unduhan
        // sekuensial maupun paralel — melainkan bahwa server benar-benar
        // melayani beberapa segmen sekaligus, dan tidak pernah lebih banyak
        // daripada jendelanya.
        let routes = vec![
            route("/p/index.m3u8", PLAYLIST_TYPE, playlist_of(6).as_bytes()),
            route("/p/s0.ts", "video/mp2t", b"AA"),
            route("/p/s1.ts", "video/mp2t", b"BBBB"),
            route("/p/s2.ts", "video/mp2t", b"CC"),
            route("/p/s3.ts", "video/mp2t", b"DDDDDD"),
            route("/p/s4.ts", "video/mp2t", b"EE"),
            route("/p/s5.ts", "video/mp2t", b"FFFF"),
        ];
        let server = serve_holding(routes, false, hold_segments(40)).await;
        let info = probe_url(&format!("{}/p/index.m3u8", server.base)).await;
        let dir = work_dir_for_test("paralel");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, events) = run_download_window(&info, &dir, cancel, 3).await;
        result.expect("stream dengan jendela paralel berhasil");

        // Isi berkas mengikuti urutan playlist, walau segmen mana pun bisa
        // selesai lebih dulu. Ukuran saja tidak cukup: susunan yang terbalik
        // berukuran sama persis.
        let output = dir.join(&info.filename);
        assert_eq!(std::fs::read(&output).unwrap(), b"AABBBBCCDDDDDDEEFFFF");
        let last = events.last().expect("ada event");
        assert!(
            matches!(last, super::DownloadEvent::Completed { .. }),
            "event terakhir: {last:?}"
        );
        let peak = server.peak.load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            peak >= 2,
            "segmen masih diambil satu per satu: puncak {peak}"
        );
        assert!(peak <= 3, "jendela dilewati: puncak {peak}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn out_of_order_completion_still_merges_in_playlist_order() {
        // Jendela empat untuk empat segmen, dan segmen PERTAMA dilepas paling
        // akhir (150 ms versus 10 ms). Menggabungkan menurut urutan selesai
        // adalah godaan yang wajar begitu unduhannya paralel, dan hasilnya
        // video yang rusak dengan ukuran berkas yang terlihat benar.
        let routes = vec![
            route("/p/index.m3u8", PLAYLIST_TYPE, playlist_of(4).as_bytes()),
            route("/p/s0.ts", "video/mp2t", b"AAAA"),
            route("/p/s1.ts", "video/mp2t", b"BB"),
            route("/p/s2.ts", "video/mp2t", b"CCCC"),
            route("/p/s3.ts", "video/mp2t", b"DD"),
        ];
        let server = serve_holding(routes, false, |path| {
            if path.ends_with(".m3u8") {
                std::time::Duration::ZERO
            } else if path.ends_with("s0.ts") {
                std::time::Duration::from_millis(150)
            } else {
                std::time::Duration::from_millis(10)
            }
        })
        .await;
        let info = probe_url(&format!("{}/p/index.m3u8", server.base)).await;
        let dir = work_dir_for_test("acak");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download_window(&info, &dir, cancel, 4).await;
        result.expect("stream dengan jendela empat berhasil");

        // Urutan pelepasan diklaim lebih dulu, supaya tes ini tidak lulus
        // diam-diam di mesin yang kebetulan menyelesaikan segmen berurutan.
        let selesai = server.finished.lock().unwrap().clone();
        let segmen: Vec<&str> = selesai
            .iter()
            .map(String::as_str)
            .filter(|path| path.ends_with(".ts"))
            .collect();
        assert_eq!(segmen.len(), 4, "yang dilayani: {selesai:?}");
        assert_eq!(segmen[3], "/p/s0.ts", "harus lepas terakhir: {selesai:?}");

        let output = dir.join(&info.filename);
        assert_eq!(std::fs::read(&output).unwrap(), b"AAAABBCCCCDD");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelling_mid_window_drops_the_segments_in_flight() {
        // Enam segmen, jendela tiga, setiap segmen ditahan 500 ms. Token
        // dibatalkan sesudah puncak in-flight mencapai tiga, jadi yang diuji
        // benar-benar "tiga segmen sedang terbang lalu user menjeda" — bukan
        // tidur 100 ms lalu berharap mesinnya cukup cepat.
        let routes = vec![
            route("/p/index.m3u8", PLAYLIST_TYPE, playlist_of(6).as_bytes()),
            route("/p/s0.ts", "video/mp2t", b"AA"),
            route("/p/s1.ts", "video/mp2t", b"BB"),
            route("/p/s2.ts", "video/mp2t", b"CC"),
            route("/p/s3.ts", "video/mp2t", b"DD"),
            route("/p/s4.ts", "video/mp2t", b"EE"),
            route("/p/s5.ts", "video/mp2t", b"FF"),
        ];
        let server = serve_holding(routes, false, hold_segments(500)).await;
        let info = probe_url(&format!("{}/p/index.m3u8", server.base)).await;
        let dir = work_dir_for_test("batal-jendela");
        let cancel = tokio_util::sync::CancellationToken::new();
        let pemantau = cancel.clone();
        let puncak = server.peak.clone();
        tokio::spawn(async move {
            for _ in 0..2000 {
                if puncak.load(std::sync::atomic::Ordering::SeqCst) >= 3 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            pemantau.cancel();
        });
        let (result, events) = run_download_window(&info, &dir, cancel, 3).await;
        result.expect("pembatalan bukan kegagalan");
        let peak = server.peak.load(std::sync::atomic::Ordering::SeqCst);
        assert!(peak >= 3, "jendela tidak pernah penuh: puncak {peak}");

        let last = events.last().expect("ada event");
        assert!(
            matches!(last, super::DownloadEvent::Paused { .. }),
            "event terakhir: {last:?}"
        );
        // Tidak ada berkas final, dan tidak ada segmen yang ditandai lengkap:
        // rename baru terjadi sesudah seluruh byte masuk dan di-fsync. Part
        // file yang tertinggal itulah penanda resume.
        let output = dir.join(&info.filename);
        assert!(!output.exists(), "tidak boleh ada berkas final");
        let work = super::stream_work_dir(&output);
        assert!(work.exists(), "direktori kerja dibiarkan untuk resume");
        let lengkap = std::fs::read_dir(&work)
            .expect("direktori kerja terbaca")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .filter(|name| !name.to_string_lossy().ends_with(".part"))
            .count();
        assert_eq!(lengkap, 0, "segmen setengah jadi terlihat lengkap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn one_failed_segment_aborts_the_whole_window() {
        // Empat segmen dengan jendela empat. Segmen ke-3 tidak punya rute (404
        // permanen, dijawab seketika) sementara tiga lainnya ditahan 300 ms,
        // jadi kegagalannya datang saat tiga segmen lain masih terbang.
        // Seluruh unduhan harus berhenti: video yang bolong di tengah lebih
        // merusak daripada tidak ada video, dan ukurannya tidak mengkhianati.
        let routes = vec![
            route("/p/index.m3u8", PLAYLIST_TYPE, playlist_of(4).as_bytes()),
            route("/p/s0.ts", "video/mp2t", b"AAAA"),
            route("/p/s1.ts", "video/mp2t", b"BB"),
            route("/p/s3.ts", "video/mp2t", b"DD"),
            // /p/s2.ts sengaja tidak ada.
        ];
        let server = serve_holding(routes, false, |path| {
            if path.ends_with("s2.ts") || path.ends_with(".m3u8") {
                std::time::Duration::ZERO
            } else {
                std::time::Duration::from_millis(300)
            }
        })
        .await;
        let info = probe_url(&format!("{}/p/index.m3u8", server.base)).await;
        let dir = work_dir_for_test("gagal-jendela");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download_window(&info, &dir, cancel, 4).await;
        let error = result.expect_err("segmen yang mati harus menggagalkan unduhan");
        let message = format!("{error:#}");
        assert!(message.contains("404"), "{message}");
        // Nomornya tetap nomor di PLAYLIST, walau yang kembali lebih dulu ke
        // loop adalah kegagalan itu dan bukan segmen pertama.
        assert!(message.contains("segmen ke-3"), "{message}");
        assert!(!is_transient_error(&error), "404 tidak di-retry: {message}");
        assert!(!dir.join(&info.filename).exists(), "tanpa berkas final");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_resumed_stream_skips_existing_segments_in_parallel_too() {
        // Resume dan jendela paralel bertemu di satu tempat yang mudah salah:
        // daftar segmen yang harus diambil disusun SEKALI, sebelum jendelanya
        // dibuka. Kalau segmen yang sudah utuh ikut masuk daftar, ia diunduh
        // ulang dan puncak in-flight-nya bertambah satu.
        let dir = work_dir_for_test("resume-paralel");
        let output_path = dir.join("index.ts");
        let work_dir = super::stream_work_dir(&output_path);
        std::fs::create_dir_all(&work_dir).unwrap();
        std::fs::write(work_dir.join("seg-00000"), b"AAAA").unwrap();
        std::fs::write(work_dir.join("seg-00001.part"), b"BB").unwrap();

        // Server sengaja menjawab seg0 dengan isi BERBEDA: kalau "XXXX" ikut
        // tergabung, berarti segmen yang sudah ada diunduh ulang.
        let routes = vec![
            route("/vod/index.m3u8", PLAYLIST_TYPE, VOD_PLAYLIST.as_bytes()),
            route("/vod/seg0.ts", "video/mp2t", b"XXXX"),
            route("/vod/seg1.ts", "video/mp2t", b"BBBBBB"),
            route("/vod/seg2.ts", "video/mp2t", b"CC"),
        ];
        let server = serve_holding(routes, false, hold_segments(120)).await;
        let mut info = probed("index.ts", false, false);
        info.url = format!("{}/vod/index.m3u8", server.base);
        let playlist_url = info.url.clone();
        info.manifest = Some(crate::stream::ManifestSummary::from_media(
            &media_playlist(3, false),
            &playlist_url,
            false,
        ));
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, events) = run_download_window(&info, &dir, cancel, 3).await;
        result.expect("resume dengan jendela paralel berhasil");

        assert_eq!(
            std::fs::read(dir.join("index.ts")).unwrap(),
            b"AAAABBBBBBCC",
            "segmen dari sesi sebelumnya dipakai apa adanya"
        );
        // Hanya dua segmen yang kurang, jadi puncaknya dua. Tiga berarti
        // segmen yang sudah utuh di disk ikut diminta ulang.
        let peak = server.peak.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(peak, 2, "segmen yang sudah ada diminta ulang");
        let first_report = events.iter().find_map(|event| match event {
            super::DownloadEvent::StreamProgress { segments_done, .. } => Some(*segments_done),
            _ => None,
        });
        assert_eq!(first_report, Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_segment_window_is_never_zero() {
        // `buffer_unordered(0)` tidak pernah menghasilkan item sama sekali,
        // jadi jendela nol bukan "satu segmen pada satu waktu" melainkan
        // unduhan yang menggantung selamanya tanpa error apa pun. `Config`
        // sudah meng-clamp `num_chunks`, tapi `Downloader` bisa dibangun dari
        // angka mana pun — termasuk oleh tes.
        assert_eq!(segment_window(0), 1);
        assert_eq!(segment_window(1), 1);
        assert_eq!(segment_window(4), 4);
        assert_eq!(segment_window(32), 32);
    }

    #[tokio::test]
    async fn an_fmp4_playlist_with_two_headers_keeps_both() {
        let playlist = "#EXTM3U\n#EXT-X-MAP:URI=\"iklan.mp4\"\n#EXTINF:5,\na0.m4s\n\
                        #EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"film.mp4\"\n\
                        #EXTINF:6,\nf0.m4s\n#EXTINF:6,\nf1.m4s\n#EXT-X-ENDLIST\n";
        let routes = vec![
            route("/v/index.m3u8", PLAYLIST_TYPE, playlist.as_bytes()),
            route("/v/iklan.mp4", "video/mp4", b"[IKLAN]"),
            route("/v/film.mp4", "video/mp4", b"[FILM]"),
            route("/v/a0.m4s", "video/mp4", b"a0"),
            route("/v/f0.m4s", "video/mp4", b"f0"),
            route("/v/f1.m4s", "video/mp4", b"f1"),
        ];
        let (info, result, dir, _) = probe_and_download(routes, "/v/index.m3u8", "dua-init").await;
        result.expect("unduhan berhasil");
        assert_eq!(
            std::fs::read_to_string(dir.join(&info.filename)).unwrap(),
            "[FILM][IKLAN]a0[FILM]f0f1"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Lanjutkan unduhan live yang dijeda sesudah `s10` dan `s11` masuk, dengan
    /// `playlist` sebagai isi playlist saat dilanjutkan.
    async fn resume_live(label: &str, playlist: &str) -> String {
        let before = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:10\n\
                      #EXTINF:2,\ns10.ts?t=lama\n#EXTINF:2,\ns11.ts?t=lama\n";
        let crate::stream::Playlist::Media(before) =
            crate::stream::parse_playlist(before, "http://uji.test/live/i.m3u8").unwrap()
        else {
            panic!("harus media playlist");
        };
        let base = serve(vec![
            route("/live/i.m3u8", PLAYLIST_TYPE, playlist.as_bytes()),
            route("/live/s11.ts", "video/mp2t", b"SALAH"),
            route("/live/s12.ts", "video/mp2t", b"dua-belas."),
        ])
        .await;
        let info = probe_url(&format!("{base}/live/i.m3u8")).await;
        let dir = work_dir_for_test(label);
        let work = super::stream_work_dir(&dir.join(&info.filename));
        std::fs::create_dir_all(&work).unwrap();
        // Sisa versi lama: bernama indeks, dan tidak ada yang tahu isinya.
        std::fs::write(work.join("seg-00000"), "USANG").unwrap();
        for (sequence, mut segment) in (10..).zip(before.segments) {
            let body = if sequence == 10 { "sepuluh." } else { "sebelas." };
            segment.url = segment.url.replace("http://uji.test", &base);
            let name = super::live_file_name("seg", sequence, &segment);
            std::fs::write(work.join(name), body).unwrap();
        }
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&info, &dir, cancel).await;
        result.expect("unduhan live berhasil");
        let merged = std::fs::read_to_string(dir.join(&info.filename)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        merged
    }

    #[tokio::test]
    async fn a_resumed_live_stream_matches_segments_by_sequence_not_by_position() {
        // Jendela siaran sudah bergeser satu segmen dan tokennya berganti.
        // Dulu `s10` di indeks 0 dipakai lagi sebagai `s11`.
        let window = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:11\n\
                      #EXTINF:2,\ns11.ts?t=baru\n#EXTINF:2,\ns12.ts?t=baru\n";
        assert_eq!(
            resume_live("live-geser", window).await,
            "sebelas.dua-belas."
        );
        // Siarannya berakhir selagi unduhannya dijeda.
        let ended = format!("{window}#EXT-X-ENDLIST\n");
        assert_eq!(
            resume_live("live-usai", &ended).await,
            "sebelas.dua-belas."
        );
    }

    #[tokio::test]
    async fn an_fmp4_playlist_writes_the_init_segment_first() {
        // fMP4 tidak bisa diputar tanpa init segment di depan, dan hasilnya
        // fragmented MP4 — jadi ekstensinya `.mp4`, bukan `.ts`.
        let playlist = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:6.0,
frag0.m4s
#EXTINF:6.0,
frag1.m4s
#EXT-X-ENDLIST
";
        let routes = vec![
            route("/vod/index.m3u8", PLAYLIST_TYPE, playlist.as_bytes()),
            route("/vod/init.mp4", "video/mp4", b"INIT"),
            route("/vod/frag0.m4s", "video/mp4", b"frag-nol"),
            route("/vod/frag1.m4s", "video/mp4", b"frag-satu"),
        ];
        let (info, result, dir, _) = probe_and_download(routes, "/vod/index.m3u8", "fmp4").await;
        result.expect("stream fMP4 berhasil");
        assert_eq!(info.filename, "index.mp4");
        assert_eq!(info.manifest.expect("manifest").container, "mp4");
        assert_eq!(
            std::fs::read(dir.join(&info.filename)).unwrap(),
            b"INITfrag-nolfrag-satu"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_bandwidth_ceiling_picks_the_lower_variant() {
        // Batas bitrate datang dari panel browser sebagai SATU angka. Yang
        // diuji di sini bukan pemilihannya (sudah diuji di stream.rs) tapi
        // bahwa angkanya benar-benar sampai ke sana: berhenti di socket, di
        // host, atau di salah satu lapisan probe semuanya terlihat sama dari
        // luar — unduhan berkualitas penuh.
        let master = TWO_QUALITY_MASTER.as_bytes();
        let low = LOW_QUALITY_PLAYLIST.as_bytes();
        let routes = vec![
            route("/hls/master.m3u8", PLAYLIST_TYPE, master),
            route("/hls/low.m3u8", PLAYLIST_TYPE, low),
            route("/hls/low.ts", "video/mp2t", b"rendah"),
            route("/hls/vod.m3u8", PLAYLIST_TYPE, VOD_PLAYLIST.as_bytes()),
            route("/hls/seg0.ts", "video/mp2t", b"AAAA"),
            route("/hls/seg1.ts", "video/mp2t", b"BBBBBB"),
            route("/hls/seg2.ts", "video/mp2t", b"CC"),
        ];
        let base = serve(routes).await;
        // 1 Mbps: cukup untuk 640x360 (800 kbps), tidak untuk 720p (2,8 Mbps).
        let info = probe_url_limited(&format!("{base}/hls/master.m3u8"), Some(1_000_000)).await;
        let manifest = info.manifest.as_ref().expect("manifest");
        let chosen = &manifest.playlist_url;
        assert!(chosen.ends_with("/hls/low.m3u8"), "{chosen}");
        assert_eq!(manifest.segment_count, 1);
        assert_eq!(manifest.quality.as_deref(), Some("640x360 @ 800 kbps"));

        let dir = work_dir_for_test("batas");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&info, &dir, cancel).await;
        result.expect("stream dengan batas bitrate berhasil");
        let merged = std::fs::read(dir.join(&info.filename)).unwrap();
        assert_eq!(merged, b"rendah", "segmen 720p tidak boleh ikut");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_ceiling_below_every_variant_falls_back_instead_of_refusing() {
        // Batas yang keketatan bukan alasan menolak unduhan: user tetap dapat
        // kualitas terendah. Rute `vod.m3u8` sengaja TIDAK disediakan, jadi
        // kalau pemilihannya meleset probe mati dengan 404 — tes ini sekaligus
        // membuktikan yang diambil benar-benar varian terendah.
        let master = TWO_QUALITY_MASTER.as_bytes();
        let low = LOW_QUALITY_PLAYLIST.as_bytes();
        let routes = vec![
            route("/hls/master.m3u8", PLAYLIST_TYPE, master),
            route("/hls/low.m3u8", PLAYLIST_TYPE, low),
            route("/hls/low.ts", "video/mp2t", b"rendah"),
        ];
        let base = serve(routes).await;
        let info = probe_url_limited(&format!("{base}/hls/master.m3u8"), Some(1)).await;
        let manifest = info.manifest.as_ref().expect("manifest");
        assert_eq!(manifest.quality.as_deref(), Some("640x360 @ 800 kbps"));
        assert_eq!(manifest.segment_count, 1);
        assert_eq!(manifest.blocker(), None);
    }

    #[tokio::test]
    async fn byterange_segments_are_cut_out_of_one_shared_file() {
        // Bentuk yang umum pada fMP4 dan pada arsip TV: satu berkas besar,
        // banyak segmen. Tanpa header Range setiap segmen mengunduh seluruh
        // berkas dan hasil penggabungannya adalah pengulangan 20 byte tiga
        // kali — berukuran tiga kali lipat dan tidak bisa diputar. Jadi yang
        // diperiksa bukan "berhasil", tapi isinya.
        let routes = vec![
            route("/vod/index.m3u8", PLAYLIST_TYPE, RANGED_PLAYLIST),
            route("/vod/movie.ts", "video/mp2t", SHARED_BODY),
        ];
        // Server yang menghormati Range: ini satu-satunya tes yang butuh.
        let base = serve_with(routes, true).await;
        let info = probe_url(&format!("{base}/vod/index.m3u8")).await;
        let dir = work_dir_for_test("rentang");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&info, &dir, cancel).await;
        result.expect("stream BYTERANGE berhasil");
        assert_eq!(info.manifest.expect("manifest").segment_count, 3);
        let output = dir.join(&info.filename);
        // AAAA + BBBBBB + CCCC: tiga rentang, berurutan, tanpa byte sisanya.
        assert_eq!(std::fs::read(&output).unwrap(), b"AAAABBBBBBCCCC");
        assert!(!super::stream_work_dir(&output).exists(), "sisa segmen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_server_that_ignores_range_is_refused_for_shared_segments() {
        // 200 berisi seluruh berkas BUKAN segmen ini. Menyimpannya diam-diam
        // menghasilkan berkas berlipat yang terlihat seperti unduhan berhasil,
        // jadi lebih baik gagal dengan pesan yang menyebut Range.
        let routes = vec![
            route("/vod/index.m3u8", PLAYLIST_TYPE, RANGED_PLAYLIST),
            route("/vod/movie.ts", "video/mp2t", SHARED_BODY),
        ];
        let base = serve_with(routes, false).await;
        let info = probe_url(&format!("{base}/vod/index.m3u8")).await;
        let dir = work_dir_for_test("range-diabaikan");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&info, &dir, cancel).await;
        let error = result.expect_err("harus ditolak");
        // Worker mengirim `format!("{error:#}")` ke app.rs, jadi rantai penuh
        // itulah yang dilihat user.
        let message = format!("{error:#}");
        assert!(message.contains("bukan 206"), "{message}");
        assert!(message.contains("segmen ke-1"), "{message}");
        // Segmen tidak pernah ditulis, jadi tidak ada sisa yang bisa ikut
        // tergabung pada percobaan berikutnya.
        let work = super::stream_work_dir(&dir.join(&info.filename));
        assert!(!work.join(crate::stream::segment_name(0)).exists(), "sisa");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_missing_segment_fails_naming_its_position() {
        // URL segmen yang kedaluwarsa adalah kegagalan paling umum. "HTTP 404"
        // tanpa nomor segmen tidak memberi tahu apakah segmen pertama atau
        // ke-800 yang mati, jadi posisinya ikut disebut.
        let routes = vec![
            route("/vod/index.m3u8", PLAYLIST_TYPE, VOD_PLAYLIST.as_bytes()),
            route("/vod/seg0.ts", "video/mp2t", b"AAAA"),
        ];
        let (info, result, dir, _) = probe_and_download(routes, "/vod/index.m3u8", "hilang").await;
        let error = result.expect_err("segmen hilang harus gagal");
        // Worker mengirim `format!("{error:#}")` ke app.rs, jadi rantai penuhlah
        // yang dilihat user: konteks posisi segmen DAN penyebabnya. Menguji
        // `to_string()` saja berarti menguji kalimat yang tidak pernah
        // ditampilkan ke siapa pun.
        let message = format!("{error:#}");
        assert!(message.contains("404"), "{message}");
        assert!(message.contains("segmen ke-2"), "{message}");
        // 404 permanen: tidak boleh di-retry diam-diam sampai tiga kali.
        assert!(!is_transient_error(&error), "{message}");
        assert!(!dir.join(&info.filename).exists(), "tanpa berkas final");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn cancelling_before_the_first_segment_pauses_without_fetching() {
        let playlist = "#EXTM3U\n#EXTINF:6.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
        let routes = vec![
            route("/vod/index.m3u8", PLAYLIST_TYPE, playlist.as_bytes()),
            route("/vod/seg0.ts", "video/mp2t", b"AAAA"),
        ];
        let base = serve(routes).await;
        let mut info = probed("index.ts", false, false);
        info.url = format!("{base}/vod/index.m3u8");
        let playlist_url = info.url.clone();
        info.manifest = Some(crate::stream::ManifestSummary::from_media(
            &media_playlist(1, false),
            &playlist_url,
            false,
        ));
        let dir = work_dir_for_test("batal");
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let (result, events) = run_download(&info, &dir, cancel).await;
        result.expect("pembatalan bukan kegagalan");
        let last = events.last().expect("ada event");
        assert!(
            matches!(last, super::DownloadEvent::Paused { .. }),
            "event terakhir: {last:?}"
        );
        assert!(!dir.join("index.ts").exists(), "tidak boleh ada berkas");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_oversized_manifest_is_refused_instead_of_read_whole() {
        // Batasnya diperiksa dari Content-Length SEBELUM body dibaca: satu URL
        // nakal tidak boleh memaksa DLM menelan ratusan megabyte playlist.
        // Tanpa Content-Length batasnya baru ketahuan di tengah body, dan yang
        // sudah terbaca tidak boleh dipakai sebagai playlist yang lebih pendek.
        let huge = format!("#EXTM3U\n{}", "#EXTINF:6.0,\nseg.ts\n".repeat(450_000));
        assert!(
            huge.len() > crate::stream::MAX_MANIFEST_BYTES,
            "test-nya sendiri yang salah: {}",
            huge.len()
        );
        let routes = vec![
            route("/vod/huge.m3u8", PLAYLIST_TYPE, huge.as_bytes()),
            route_streamed("/vod/chunked.m3u8", PLAYLIST_TYPE, huge.as_bytes()),
        ];
        let base = serve(routes).await;
        let limiter = std::sync::Arc::new(RateLimiter::new(0));
        let downloader = super::Downloader::new(1, limiter, "dlm-uji").unwrap();
        for path in ["huge", "chunked"] {
            let url = format!("{base}/vod/{path}.m3u8");
            let error = downloader
                .probe(&url, None, None, None, None, None)
                .await
                .expect_err("manifest raksasa ditolak");
            assert!(
                error.to_string().contains("melebihi batas"),
                "{path}: {error}"
            );
        }
    }

    #[tokio::test]
    async fn an_encrypted_playlist_is_refused_before_any_segment_is_fetched() {
        // Pesan yang menyalahkan jaringan akan membuat user menekan retry
        // berulang kali untuk sesuatu yang tidak akan pernah berhasil.
        let dir = work_dir_for_test("enkripsi");
        let cancel = tokio_util::sync::CancellationToken::new();
        let info = hls(10, Some("SAMPLE-AES"), false);
        let (result, events) = run_download(&info, &dir, cancel).await;
        let message = result.expect_err("stream terenkripsi ditolak").to_string();
        assert!(message.contains("enkripsi"), "{message}");
        assert!(events.is_empty(), "tidak boleh ada event: {events:?}");
        assert!(!dir.join("index.ts").exists(), "tanpa berkas");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn audio_in_a_separate_playlist_is_refused_because_the_result_would_be_silent() {
        let dir = work_dir_for_test("audio");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&hls(10, None, true), &dir, cancel).await;
        let message = result.expect_err("audio terpisah ditolak").to_string();
        assert!(message.contains("bisu"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_empty_playlist_is_refused() {
        // Playlist kosong (live yang belum mulai) akan menghasilkan berkas
        // 0 byte yang terlihat seperti unduhan berhasil.
        let dir = work_dir_for_test("kosong");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&hls(0, None, false), &dir, cancel).await;
        let message = result.expect_err("playlist kosong ditolak").to_string();
        assert!(message.contains("tidak memuat segmen"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_dash_manifest_is_refused_because_muxing_is_not_available() {
        // Menolak di depan lebih jujur daripada menyimpan XML MPD dengan
        // ekstensi video: track video dan audio DASH terpisah dan wajib di-mux.
        let mut info = probed("manifest.ts", false, false);
        info.manifest = Some(crate::stream::ManifestSummary {
            kind: crate::stream::Kind::Dash,
            playlist_url: "https://cdn.test/dash/manifest.mpd".into(),
            segment_count: 12,
            duration_secs: 600.0,
            ended: true,
            encrypted: false,
            unsupported_key: None,
            external_audio: false,
            container: "ts",
            detail: "12 segmen".into(),
            quality: None,
        });
        let dir = work_dir_for_test("dash");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&info, &dir, cancel).await;
        let message = result.expect_err("DASH ditolak").to_string();
        assert!(message.contains("DASH"), "{message}");
        assert!(message.contains("mux"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── AES-128: kunci, IV, dan dekripsi segmen HLS (M4 butir 4a) ──
    //
    // Seluruh ciphertext di bawah adalah FIXTURE: dibangkitkan pycryptodome
    // (implementasi AES lain, bukan modul yang diuji) dan diverifikasi dua arah,
    // enkripsi lalu dekripsi mengembalikan plaintext aslinya. Jadi tes di bagian
    // ini tidak pernah membandingkan `src/aes.rs` dengan keluarannya sendiri —
    // kalau ada yang keliru di S-box, di inversinya, atau di urutan ronde, byte
    // hasilnya berbeda dan tesnya gagal.
    //
    // Dua kunci fixture dipakai bergantian:
    //   KEY1 = ASCII `0123456789abcdef`
    //   KEY2 = ASCII `kunci-kedua-1234`
    // IV-nya nomor urut segmen sebagai 16 byte big-endian (RFC 8216 §5.2).
    const KEY_SATU: &[u8] = b"0123456789abcdef";
    const KEY_DUA: &[u8] = b"kunci-kedua-1234";

    /// `AAAA` + padding, KEY1, IV 0.
    const A0_CT: &str = "bf9970ef08619e83d1ff08b9e81d9b89";
    /// `BBBBBB` + padding, KEY1, IV 1.
    const A1_CT: &str = "1bf5fa3cd079139ad338daa42e1d45dd";
    /// `CC` + padding, KEY1, IV 2.
    const A2_CT: &str = "ab6ce4939524ba2ebf3fef269e0c1c68";
    /// `0123456789abcdef` — plaintext tepat satu blok, jadi paddingnya satu
    /// blok penuh dan ciphertext-nya 32 byte. KEY1, IV 1.
    const B1_CT: &str = "\
        f1cdcb107d4a9e9136a54e561c0e43ee\
        28fda0f34d43d449c0e274998a75187e";
    /// `DDDDDDDD` + padding, KEY2, IV 2.
    const C2_CT: &str = "d84a10753e55cbef2954b70eecb09177";
    /// `EEEE` + padding, KEY1, IV 5.
    const D0_CT: &str = "0ac167e753a2f2a76e895ab7aad471b3";
    /// `FFFFFFFFFF` + padding, KEY1, IV 6.
    const D1_CT: &str = "3129f1599fd2cf8cea093da0ef660c21";
    /// 100 byte `(i * 7 + 3) % 256` + padding → 112 byte ciphertext, KEY1,
    /// IV 0. Satu-satunya fixture multi-blok: hanya ini yang memaksa dekriptor
    /// bekerja lebih dari satu kali dalam satu segmen.
    const E0_CT: &str = "\
        815b697bfb386c7e247bc856a3928371\
        299ba4aa8103eaa2355c80bba25d35ac\
        1f19c7eb49268f3b437d8f2f0c0e46ed\
        77b6e60083619090d9faa9b5815f86a7\
        0336f3b6856bff1acb725fa9f129fb2a\
        351c8924302fb974bf95421e07983fb7\
        e1c4b7ba57fdf57ffedeb32f31cd3f59";

    /// Hex tanpa spasi → byte, supaya fixture bisa ditulis persis seperti di
    /// catatannya dan mudah dibandingkan dengan sumbernya.
    fn hex(text: &str) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(text.len() / 2);
        for index in (0..text.len()).step_by(2) {
            let pair = &text[index..index + 2];
            bytes.push(u8::from_str_radix(pair, 16).expect("hex sah"));
        }
        bytes
    }

    /// Playlist AES-128 tiga segmen tanpa atribut `IV`: IV tiap segmen harus
    /// diturunkan dari nomor urutnya, cocok dengan fixture A0/A1/A2.
    const KEYED_PLAYLIST: &str = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-KEY:METHOD=AES-128,URI=\"key\"
#EXTINF:6.0,
s0.ts
#EXTINF:6.0,
s1.ts
#EXTINF:4.5,
s2.ts
#EXT-X-ENDLIST
";

    /// Playlist yang sama dengan `#EXT-X-MEDIA-SEQUENCE:5`: nomor urut segmen
    /// pertama bukan nol lagi, jadi IV-nya bergeser lima (fixture D0/D1).
    const SHIFTED_PLAYLIST: &str = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-MEDIA-SEQUENCE:5
#EXT-X-KEY:METHOD=AES-128,URI=\"key\"
#EXTINF:6.0,
s0.ts
#EXTINF:6.0,
s1.ts
#EXT-X-ENDLIST
";

    /// Rotasi kunci di tengah playlist: `#EXT-X-KEY` kedua mengganti yang
    /// pertama dan menyebut IV eksplisit (fixture A0 lalu C2).
    const ROTATING_PLAYLIST: &str = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-KEY:METHOD=AES-128,URI=\"key1\"
#EXTINF:6.0,
s0.ts
#EXT-X-KEY:METHOD=AES-128,URI=\"key2\",IV=0x00000000000000000000000000000002
#EXTINF:6.0,
s1.ts
#EXT-X-ENDLIST
";

    /// Init segment terenkripsi. Kuncinya menyebut IV eksplisit — wajib, karena
    /// `#EXT-X-MAP` tidak punya nomor urut (fixture B1 untuk init, A0 untuk
    /// segmen pertama).
    const INIT_KEYED_PLAYLIST: &str = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-KEY:METHOD=AES-128,URI=\"key\",IV=0x00000000000000000000000000000001
#EXT-X-MAP:URI=\"init.mp4\"
#EXT-X-KEY:METHOD=AES-128,URI=\"key\"
#EXTINF:6.0,
s0.ts
#EXT-X-ENDLIST
";

    /// Init segment terenkripsi TANPA IV. Tidak ada nomor urut yang bisa
    /// menebaknya, jadi harus ditolak sebelum satu byte pun diunduh.
    const INIT_WITHOUT_IV_PLAYLIST: &str = "\
#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-PLAYLIST-TYPE:VOD
#EXT-X-KEY:METHOD=AES-128,URI=\"key\"
#EXT-X-MAP:URI=\"init.mp4\"
#EXTINF:6.0,
s0.ts
#EXT-X-ENDLIST
";

    /// Hasil satu unduhan yang diamati dari sisi server.
    struct Observed {
        server: TestServer,
        info: FileInfo,
        result: anyhow::Result<()>,
        dir: std::path::PathBuf,
    }

    /// Probe lalu unduh, dan kembalikan juga pegangan ke server uji.
    ///
    /// [`probe_and_download`] tidak cukup untuk bagian ini: "satu URI kunci
    /// diambil sekali untuk ratusan segmen" hanya terlihat dari sisi server.
    async fn download_observed(
        routes: Vec<(String, String, Vec<u8>)>,
        path: &str,
        label: &str,
    ) -> Observed {
        let server = serve_holding(routes, false, |_| std::time::Duration::ZERO).await;
        let info = probe_url(&format!("{}{path}", server.base)).await;
        let dir = work_dir_for_test(label);
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&info, &dir, cancel).await;
        Observed {
            server,
            info,
            result,
            dir,
        }
    }

    /// Berapa kali server uji menjawab satu path.
    fn requests_for(server: &TestServer, path: &str) -> usize {
        let selesai = server.finished.lock().unwrap();
        selesai.iter().filter(|item| *item == path).count()
    }

    #[test]
    fn the_iv_written_in_the_playlist_beats_the_segment_number() {
        let uri = "https://kunci.test/satu";
        let tertulis = crate::stream::KeyMethod::Aes128 {
            uri: uri.into(),
            iv: Some("0x00000000000000000000000000000009".into()),
        };
        // Nomor urutnya 0, tapi IV yang tertulis menyebut 9 — yang tertulis yang
        // menang. Situs memakai IV eksplisit justru supaya segmen bisa diambil
        // tidak berurutan tanpa mengubah hasil dekripsi.
        let request = segment_key(Some(&tertulis), Some(0))
            .expect("IV eksplisit sah")
            .expect("segmen terenkripsi pasti punya kunci");
        assert_eq!(request.uri, uri);
        assert_eq!(request.iv, crate::stream::sequence_iv(9));

        let tanpa_iv = crate::stream::KeyMethod::Aes128 {
            uri: uri.into(),
            iv: None,
        };
        let request = segment_key(Some(&tanpa_iv), Some(5))
            .expect("IV dari nomor urut")
            .expect("segmen terenkripsi pasti punya kunci");
        assert_eq!(request.uri, uri);
        assert_eq!(request.iv, crate::stream::sequence_iv(5));

        // Segmen yang tidak punya `#EXT-X-KEY` berlaku tidak meminta kunci.
        assert!(segment_key(None, Some(0)).expect("tanpa kunci").is_none());
    }

    #[test]
    fn an_encrypted_init_segment_without_iv_cites_the_rule_it_breaks() {
        let tanpa_iv = crate::stream::KeyMethod::Aes128 {
            uri: "https://kunci.test/satu".into(),
            iv: None,
        };
        let error = segment_key(Some(&tanpa_iv), None).expect_err("init segment tanpa IV");
        let message = error.to_string();
        // Bukan "kunci salah" yang samar. Yang kurang adalah atribut IV pada
        // `#EXT-X-KEY` yang berlaku untuk `#EXT-X-MAP`, dan itu bisa diperbaiki
        // oleh siapa pun yang membaca pesannya.
        assert!(message.contains("IV"), "{message}");
        assert!(message.contains("#EXT-X-MAP"), "{message}");
    }

    #[test]
    fn a_key_method_dlm_cannot_open_is_named_even_on_the_download_path() {
        // Di jalur normal `ManifestSummary::blocker` menolak lebih dulu. Cabang
        // ini tercapai kalau playlist live berubah antara probe dan unduhan,
        // jadi ia tetap harus menyebut metodenya — bukan diam-diam memakai
        // nomor segmen sebagai IV lalu menghasilkan berkas rusak.
        let metode = crate::stream::KeyMethod::SampleAes;
        let error = segment_key(Some(&metode), Some(0)).expect_err("SAMPLE-AES ditolak");
        assert!(error.to_string().contains("SAMPLE-AES"), "{error}");
    }

    #[test]
    fn the_decryptor_survives_chunk_edges_that_ignore_block_boundaries() {
        // Chunk dari jaringan tidak pernah rapi 16 byte: TLS memotong di mana
        // saja. Ciphertext 112 byte disuapkan 7 byte sekali supaya setiap batas
        // blok jatuh di tengah chunk, dan plaintextnya harus tetap persis.
        let cipher = SegmentCipher {
            key: KEY_SATU.try_into().expect("16 byte"),
            iv: crate::stream::sequence_iv(0),
        };
        let mut decryptor = SegmentDecryptor::new(cipher);
        let mut out: Vec<u8> = Vec::new();
        let mut plain: Vec<u8> = Vec::new();
        for chunk in hex(E0_CT).chunks(7) {
            decryptor.push(chunk, &mut out);
            plain.extend_from_slice(&out);
        }
        decryptor.finish(&mut out).expect("padding sah");
        plain.extend_from_slice(&out);

        let expected: Vec<u8> = (0..100u32)
            .map(|index| ((index * 7 + 3) % 256) as u8)
            .collect();
        assert_eq!(plain, expected);
        assert_eq!(plain.len(), 100, "padding terbuang, bukan ikut tertulis");
    }

    #[test]
    fn a_segment_that_is_not_a_whole_number_of_blocks_is_reported() {
        // Server yang memutus jawaban di tengah blok menghasilkan ciphertext
        // yang panjangnya bukan kelipatan 16. Menebak — membuang sisanya —
        // memberi user video rusak tanpa penjelasan apa pun.
        let cipher = SegmentCipher {
            key: KEY_SATU.try_into().expect("16 byte"),
            iv: crate::stream::sequence_iv(0),
        };
        let mut decryptor = SegmentDecryptor::new(cipher);
        let mut out: Vec<u8> = Vec::new();
        decryptor.push(&hex(E0_CT)[..20], &mut out);
        let error = decryptor
            .finish(&mut out)
            .expect_err("20 byte bukan kelipatan 16");
        assert!(error.to_string().contains("kelipatan 16"), "{error}");
        assert!(!is_transient_error(&error), "bukan gangguan jaringan");
    }

    #[tokio::test]
    async fn aes128_segments_reach_disk_decrypted() {
        let routes = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, KEYED_PLAYLIST.as_bytes()),
            route("/hls/key", "application/octet-stream", KEY_SATU),
            route("/hls/s0.ts", "video/mp2t", &hex(A0_CT)),
            route("/hls/s1.ts", "video/mp2t", &hex(A1_CT)),
            route("/hls/s2.ts", "video/mp2t", &hex(A2_CT)),
        ];
        let uji = download_observed(routes, "/hls/vod.m3u8", "aes-dasar").await;
        uji.result.expect("playlist AES-128 diunduh");

        let manifest = uji.info.manifest.expect("manifest");
        assert!(manifest.encrypted, "playlist ini memang terenkripsi");
        assert!(manifest.blocker().is_none(), "AES-128 bukan alasan menolak");

        // AAAA + BBBBBB + CC. Padding tiap segmen terbuang, jadi hasilnya persis
        // plaintext asli dan bukan kelipatan 16 byte — itulah bedanya "terbuka"
        // dari "ciphertext disimpan apa adanya".
        let output = uji.dir.join(&uji.info.filename);
        assert_eq!(std::fs::read(&output).unwrap(), b"AAAABBBBBBCC");
        assert!(!super::stream_work_dir(&output).exists(), "sisa segmen");
        // Satu URI untuk tiga segmen = SATU request kunci.
        assert_eq!(requests_for(&uji.server, "/hls/key"), 1);
        let _ = std::fs::remove_dir_all(&uji.dir);
    }

    #[tokio::test]
    async fn the_media_sequence_shifts_the_iv_of_every_segment() {
        // Playlist live dan arsip TV mulai dari nomor yang bukan nol. Kalau
        // IV-nya dihitung dari posisi di dalam daftar (0, 1, 2) dan bukan dari
        // `#EXT-X-MEDIA-SEQUENCE` + posisi, setiap segmen terbuka jadi sampah
        // walau kuncinya sudah benar.
        let routes = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, SHIFTED_PLAYLIST.as_bytes()),
            route("/hls/key", "application/octet-stream", KEY_SATU),
            route("/hls/s0.ts", "video/mp2t", &hex(D0_CT)),
            route("/hls/s1.ts", "video/mp2t", &hex(D1_CT)),
        ];
        let uji = download_observed(routes, "/hls/vod.m3u8", "aes-urutan").await;
        uji.result.expect("playlist dengan MEDIA-SEQUENCE diunduh");
        assert_eq!(uji.info.manifest.expect("manifest").segment_count, 2);
        assert_eq!(
            std::fs::read(uji.dir.join(&uji.info.filename)).unwrap(),
            b"EEEEFFFFFFFFFF"
        );
        let _ = std::fs::remove_dir_all(&uji.dir);
    }

    #[tokio::test]
    async fn a_second_ext_x_key_rotates_the_key_mid_playlist() {
        // Rotasi kunci terjadi tiap beberapa menit di siaran berbayar. Kunci
        // yang berlaku untuk satu segmen adalah `#EXT-X-KEY` terakhir SEBELUM
        // segmen itu, dan boleh menyebut IV sendiri.
        let routes = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, ROTATING_PLAYLIST.as_bytes()),
            route("/hls/key1", "application/octet-stream", KEY_SATU),
            route("/hls/key2", "application/octet-stream", KEY_DUA),
            route("/hls/s0.ts", "video/mp2t", &hex(A0_CT)),
            route("/hls/s1.ts", "video/mp2t", &hex(C2_CT)),
        ];
        let uji = download_observed(routes, "/hls/vod.m3u8", "aes-rotasi").await;
        uji.result.expect("rotasi kunci diunduh");
        assert_eq!(
            std::fs::read(uji.dir.join(&uji.info.filename)).unwrap(),
            b"AAAADDDDDDDD"
        );
        // Masing-masing URI diambil sekali, tidak lebih.
        assert_eq!(requests_for(&uji.server, "/hls/key1"), 1);
        assert_eq!(requests_for(&uji.server, "/hls/key2"), 1);
        let _ = std::fs::remove_dir_all(&uji.dir);
    }

    #[tokio::test]
    async fn an_encrypted_init_segment_keeps_its_padding_block_out() {
        // `#EXT-X-MAP` ikut terenkripsi pada HLS fMP4. Fixturnya sengaja
        // plaintext tepat satu blok: PKCS#7 lalu menambah SATU BLOK PENUH
        // padding, jadi ciphertext-nya 32 byte untuk 16 byte isi. Kalau blok
        // padding itu tidak dibuang, hasilnya punya 16 byte sampah persis di
        // depan kotak `moov` dan pemutar menolaknya tanpa pesan yang jelas.
        let routes = vec![
            route(
                "/hls/vod.m3u8",
                PLAYLIST_TYPE,
                INIT_KEYED_PLAYLIST.as_bytes(),
            ),
            route("/hls/key", "application/octet-stream", KEY_SATU),
            route("/hls/init.mp4", "video/mp4", &hex(B1_CT)),
            route("/hls/s0.ts", "video/mp4", &hex(A0_CT)),
        ];
        let uji = download_observed(routes, "/hls/vod.m3u8", "aes-init").await;
        uji.result.expect("init segment terenkripsi diunduh");
        assert_eq!(uji.info.manifest.expect("manifest").container, "mp4");
        assert_eq!(
            std::fs::read(uji.dir.join(&uji.info.filename)).unwrap(),
            b"0123456789abcdefAAAA"
        );
        let _ = std::fs::remove_dir_all(&uji.dir);
    }

    #[tokio::test]
    async fn an_encrypted_init_segment_without_iv_is_refused_before_anything_is_fetched() {
        let routes = vec![
            route(
                "/hls/vod.m3u8",
                PLAYLIST_TYPE,
                INIT_WITHOUT_IV_PLAYLIST.as_bytes(),
            ),
            route("/hls/key", "application/octet-stream", KEY_SATU),
            route("/hls/init.mp4", "video/mp4", &hex(B1_CT)),
            route("/hls/s0.ts", "video/mp4", &hex(A0_CT)),
        ];
        let uji = download_observed(routes, "/hls/vod.m3u8", "aes-init-tanpa-iv").await;
        let error = uji.result.expect_err("init segment tanpa IV ditolak");
        let message = format!("{error:#}");
        assert!(message.contains("#EXT-X-MAP"), "{message}");
        // Tidak ada yang diunduh. Menolak di depan lebih murah daripada
        // mengunduh init segment lalu mendapati hasilnya tidak bisa diputar.
        assert_eq!(requests_for(&uji.server, "/hls/init.mp4"), 0);
        assert_eq!(requests_for(&uji.server, "/hls/s0.ts"), 0);
        let _ = std::fs::remove_dir_all(&uji.dir);
    }

    #[tokio::test]
    async fn a_wrong_key_is_reported_as_a_wrong_key_not_as_a_flaky_network() {
        let routes = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, KEYED_PLAYLIST.as_bytes()),
            // Kunci yang salah untuk fixture kelompok A.
            route("/hls/key", "application/octet-stream", KEY_DUA),
            route("/hls/s0.ts", "video/mp2t", &hex(A0_CT)),
        ];
        let uji = download_observed(routes, "/hls/vod.m3u8", "aes-kunci-salah").await;
        let error = uji.result.expect_err("kunci salah harus gagal");
        let message = format!("{error:#}");
        // Kunci yang salah muncul sebagai padding yang rusak. Itu BUKAN
        // kegagalan sementara: mengulang dengan kunci yang sama tidak akan
        // pernah berhasil, jadi empat percobaan hanya menunda satu-satunya
        // informasi yang dibutuhkan user.
        assert!(message.contains("kunci atau IV salah"), "{message}");
        assert!(message.contains("0x4b"), "{message}");
        assert!(!is_transient_error(&error), "bukan kegagalan sementara");
        assert_eq!(requests_for(&uji.server, "/hls/s0.ts"), 1, "tanpa retry");
        let _ = std::fs::remove_dir_all(&uji.dir);
    }

    #[tokio::test]
    async fn a_key_answer_that_is_not_sixteen_bytes_names_its_length() {
        let routes = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, KEYED_PLAYLIST.as_bytes()),
            // Bentuk yang nyata: proxy kunci menjawab JSON pembungkus, bukan 16
            // byte mentahnya.
            route("/hls/key", "application/json", &[b'7'; 32]),
            route("/hls/s0.ts", "video/mp2t", &hex(A0_CT)),
        ];
        let uji = download_observed(routes, "/hls/vod.m3u8", "aes-kunci-32").await;
        let error = uji.result.expect_err("kunci 32 byte ditolak");
        let message = format!("{error:#}");
        assert!(message.contains("32 byte"), "{message}");
        assert!(message.contains("16 byte"), "{message}");
        let _ = std::fs::remove_dir_all(&uji.dir);
    }

    #[tokio::test]
    async fn a_key_uri_that_answers_a_web_page_is_refused_before_its_body_is_read() {
        // URI kunci yang kedaluwarsa sering dibelokkan ke halaman login dengan
        // HTTP 200. Membaca puluhan kilobyte hanya untuk mendapati kuncinya
        // salah juga menyembunyikan penyebabnya: 16 byte pertama HTML itu akan
        // dipakai sebagai kunci dan gejalanya pindah jadi "padding rusak".
        let halaman = vec![b'.'; super::MAX_KEY_BYTES as usize + 2_048];
        let routes = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, KEYED_PLAYLIST.as_bytes()),
            route("/hls/key", "text/html", &halaman),
            route("/hls/s0.ts", "video/mp2t", &hex(A0_CT)),
        ];
        let uji = download_observed(routes, "/hls/vod.m3u8", "aes-kunci-html").await;
        let error = uji.result.expect_err("halaman HTML bukan kunci");
        let message = format!("{error:#}");
        assert!(message.contains("bukan kunci"), "{message}");
        assert!(
            !message.contains("padding"),
            "gejalanya bukan di segmen: {message}"
        );
        let _ = std::fs::remove_dir_all(&uji.dir);

        // Halaman yang sama, tapi dikirim tanpa `Content-Length` — yang dilihat
        // klien dari jawaban chunked. Pagar yang membaca panjang lebih dulu
        // tidak berlaku di sini, jadi batasnya harus ditegakkan sambil body
        // diterima: jawaban besar tetap ditolak sebagai bukan kunci, bukan
        // ditelan sampai habis lalu dilaporkan sebagai padding rusak.
        let tanpa_panjang = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, KEYED_PLAYLIST.as_bytes()),
            route_streamed("/hls/key", "text/html", &halaman),
            route("/hls/s0.ts", "video/mp2t", &hex(A0_CT)),
        ];
        let uji = download_observed(tanpa_panjang, "/hls/vod.m3u8", "aes-kunci-chunked").await;
        let error = uji
            .result
            .expect_err("halaman HTML tanpa Content-Length tetap ditolak");
        let message = format!("{error:#}");
        assert!(message.contains("bukan kunci"), "{message}");
        assert!(
            !message.contains("padding"),
            "gejalanya bukan di segmen: {message}"
        );
        // Kalimat ini hanya bisa datang dari pagar yang ditegakkan sambil body
        // diterima. Tanpanya tes ini tetap lolos kalau `Content-Length` entah
        // bagaimana terbaca dan cabang LAMA yang menolak — artinya cabang barunya
        // tidak terbukti pernah bekerja.
        assert!(
            message.contains("masih berlanjut"),
            "yang menolak harus pagar streaming: {message}"
        );
        let _ = std::fs::remove_dir_all(&uji.dir);
    }

    #[tokio::test]
    async fn a_resumed_encrypted_stream_never_asks_the_key_server() {
        // Unduhan yang dilanjutkan dengan seluruh segmen sudah di disk tidak
        // butuh kunci lagi: isinya sudah plaintext. Selain menghemat request,
        // inilah yang membuat resume tetap selesai sesudah token kunci
        // kedaluwarsa — yang justru sering terjadi karena jeda unduhan panjang.
        let routes = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, KEYED_PLAYLIST.as_bytes()),
            // "/hls/key" sengaja TIDAK terdaftar: kalau kodenya masih
            // menanyakannya, server menjawab 404 dan tes ini gagal terang-
            // terangan, bukan lolos diam-diam.
            route("/hls/s0.ts", "video/mp2t", &hex(A0_CT)),
        ];
        let server = serve_holding(routes, false, |_| std::time::Duration::ZERO).await;
        let info = probe_url(&format!("{}/hls/vod.m3u8", server.base)).await;
        let dir = work_dir_for_test("aes-resume");
        let output = dir.join(&info.filename);
        let work = super::stream_work_dir(&output);
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(work.join(crate::stream::segment_name(0)), b"AAAA").unwrap();
        std::fs::write(work.join(crate::stream::segment_name(1)), b"BBBBBB").unwrap();
        std::fs::write(work.join(crate::stream::segment_name(2)), b"CC").unwrap();

        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&info, &dir, cancel).await;
        result.expect("resume tanpa menyentuh server kunci");
        assert_eq!(std::fs::read(&output).unwrap(), b"AAAABBBBBBCC");
        assert_eq!(requests_for(&server, "/hls/key"), 0);
        assert_eq!(requests_for(&server, "/hls/s0.ts"), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_cancelled_download_never_asks_the_key_server() {
        // Kebalikan dari tes di atas: bukan "semua segmen sudah ada" yang
        // membuat kunci tidak perlu, melainkan user yang menekan [p] sebelum
        // fase kunci selesai. Playlist ini menyebut DUA URI kunci, jadi tanpa
        // pemeriksaan token di fase itu DLM mengambil keduanya lebih dulu —
        // masing-masing boleh memakan 30 detik dan empat percobaan — baru sadar
        // bahwa unduhannya sudah dibatalkan.
        let routes = vec![
            route("/hls/vod.m3u8", PLAYLIST_TYPE, ROTATING_PLAYLIST.as_bytes()),
            route("/hls/key1", "application/octet-stream", KEY_SATU),
            route("/hls/key2", "application/octet-stream", KEY_DUA),
            route("/hls/s0.ts", "video/mp2t", &hex(A0_CT)),
            route("/hls/s1.ts", "video/mp2t", &hex(C2_CT)),
        ];
        let server = serve_holding(routes, false, |_| std::time::Duration::ZERO).await;
        let info = probe_url(&format!("{}/hls/vod.m3u8", server.base)).await;
        let dir = work_dir_for_test("aes-batal");
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        let (result, events) = run_download(&info, &dir, cancel).await;

        result.expect("batal atas permintaan user bukan kegagalan");
        assert_eq!(requests_for(&server, "/hls/key1"), 0, "kunci tidak diminta");
        assert_eq!(requests_for(&server, "/hls/key2"), 0, "kunci tidak diminta");
        // Jendela paralel tidak pernah dibuka, jadi segmen pun tidak diminta.
        assert_eq!(
            requests_for(&server, "/hls/s0.ts"),
            0,
            "segmen tidak diminta"
        );
        // Event TERAKHIR, bukan sekadar "ada": sesudah `Paused` tidak boleh ada
        // apa pun lagi, dan bentuk assertion-nya sama dengan dua tes
        // pembatalan di jalur jendela paralel.
        let last = events.last().expect("ada event");
        assert!(
            matches!(last, super::DownloadEvent::Paused { .. }),
            "task-nya Paused, bukan gagal: {last:?}"
        );
        // Tidak ada yang digabung dan tidak ada part file yang di-rename:
        // resume nanti mulai dari nol untuk playlist ini, dan itu benar.
        assert!(!dir.join(&info.filename).exists(), "tidak ada berkas hasil");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Ketahanan retry & kecepatan jalur multi-chunk ──

    #[test]
    fn parse_retry_after_clamps_to_safe_bounds() {
        use std::time::Duration;
        assert_eq!(parse_retry_after("5"), Some(Duration::from_secs(5)));
        assert_eq!(parse_retry_after("  12 "), Some(Duration::from_secs(12)));
        // 0 detik dibulatkan ke minimum 1 detik; angka raksasa dibatasi 30 detik.
        assert_eq!(parse_retry_after("0"), Some(Duration::from_secs(1)));
        assert_eq!(parse_retry_after("999"), Some(Duration::from_secs(30)));
        // Format HTTP-date atau sampah diabaikan dan jatuh ke backoff biasa.
        assert_eq!(parse_retry_after(""), None);
        assert_eq!(parse_retry_after("-5"), None);
        assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);

        let wrapped =
            transient_after("Chunk 3 HTTP 429", Some(Duration::from_secs(7))).context("Chunk 3");
        assert_eq!(retry_after_of(&wrapped), Some(Duration::from_secs(7)));
        assert_eq!(retry_backoff(1, 2, &wrapped), Duration::from_secs(7));
        // Tanpa Retry-After, jitter deterministik membedakan jeda antar chunk.
        let plain = transient("koneksi putus");
        assert_ne!(retry_backoff(1, 0, &plain), retry_backoff(1, 1, &plain));
    }

    #[test]
    fn transient_io_errors_are_detected_through_context() {
        use std::io::{Error, ErrorKind};

        let reset = anyhow::Error::new(Error::new(ErrorKind::ConnectionReset, "reset"))
            .context("Chunk 2 stream terputus")
            .context("Chunk 2 gagal");
        assert!(is_transient_error(&reset));

        let eof = anyhow::Error::new(Error::new(ErrorKind::UnexpectedEof, "eof"))
            .context("Stream unduhan terputus");
        assert!(is_transient_error(&eof));

        let denied = anyhow::Error::new(Error::new(ErrorKind::PermissionDenied, "denied"))
            .context("gagal menulis part");
        assert!(!is_transient_error(&denied));
    }

    #[tokio::test]
    async fn chunked_download_survives_transient_503_and_midstream_drop() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: usize = 1_200_000; // > 1 MiB agar masuk jalur multi-chunk
        const CHUNK: usize = TOTAL / 4; // 300_000 byte per chunk
        let payload: Arc<Vec<u8>> = Arc::new((0..TOTAL).map(|i| ((i * 31) % 251) as u8).collect());
        let counts: Arc<Mutex<[usize; 4]>> = Arc::new(Mutex::new([0; 4]));
        let c2_resume_start: Arc<Mutex<Option<usize>>> = Arc::new(Mutex::new(None));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/big.bin", listener.local_addr().unwrap());

        let srv_payload = Arc::clone(&payload);
        let srv_counts = Arc::clone(&counts);
        let srv_c2_start = Arc::clone(&c2_resume_start);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let data = Arc::clone(&srv_payload);
                let counts = Arc::clone(&srv_counts);
                let c2_start = Arc::clone(&srv_c2_start);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range_hdr = req.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("Range") {
                            Some(v.trim())
                        } else {
                            None
                        }
                    });
                    let Some((start, end)) = range_hdr.and_then(|h| byte_range_of(h, data.len()))
                    else {
                        let _ = socket
                            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
                            .await;
                        return;
                    };
                    let idx = (start / CHUNK).min(3);
                    let hit = {
                        let mut guard = counts.lock().unwrap();
                        guard[idx] += 1;
                        guard[idx]
                    };
                    // Chunk 1: gagal 503 + Retry-After: 1 pada permintaan pertama.
                    if idx == 1 && hit == 1 {
                        let _ = socket
                            .write_all(
                                b"HTTP/1.1 503 Service Unavailable\r\n\
                                  Retry-After: 1\r\n\
                                  Content-Length: 0\r\n\
                                  Connection: close\r\n\r\n",
                            )
                            .await;
                        return;
                    }
                    // Chunk 2: kirim 100_000 byte lalu putus koneksi tiba-tiba
                    // pada permintaan pertama; permintaan kedua harus resume dari
                    // offset 600_000 + 100_000 = 700_000.
                    if idx == 2 && hit == 1 {
                        let slice = &data[start..=end];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\n\
                             Content-Range: bytes {start}-{end}/{}\r\n\
                             Content-Length: {}\r\n\
                             Connection: close\r\n\r\n",
                            data.len(),
                            slice.len()
                        );
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(&slice[..100_000]).await;
                        let _ = socket.flush().await;
                        return;
                    }
                    if idx == 2 && hit == 2 {
                        *c2_start.lock().unwrap() = Some(start);
                    }
                    let slice = &data[start..=end];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\n\
                         Content-Range: bytes {start}-{end}/{}\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        data.len(),
                        slice.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(slice).await;
                    let _ = socket.flush().await;
                });
            }
        });

        let info = FileInfo {
            url,
            filename: "big.bin".into(),
            filename_from_content_disposition: false,
            filename_from_url_query: false,
            total_size: TOTAL as u64,
            accept_ranges: true,
            referer: None,
            cookie: None,
            user_agent: None,
            manifest: None,
        };
        let dir = work_dir_for_test("chunked-retry");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, events) = run_download_window(&info, &dir, cancel, 4).await;
        result.expect("unduhan multi-chunk harus pulih mandiri dari 503 dan drop");

        let output = dir.join("big.bin");
        assert_eq!(std::fs::read(&output).unwrap(), *payload);
        // Tidak ada file sementara tersisa setelah finalisasi pwrite atomis.
        assert!(!super::unified_part_path(&output).exists());
        assert!(!super::chunk_layout_path(&output).exists());
        for i in 0..4 {
            assert!(!super::part_file_path(&output, i).exists());
        }
        // Chunk sehat (0 dan 3) TIDAK pernah dibatalkan atau diunduh ulang!
        let final_counts = *counts.lock().unwrap();
        assert_eq!(final_counts[0], 1, "chunk 0 sehat tidak boleh diulang");
        assert_eq!(final_counts[1], 2, "chunk 1 retry sekali setelah 503");
        assert_eq!(final_counts[2], 2, "chunk 2 resume sekali setelah drop");
        assert_eq!(final_counts[3], 1, "chunk 3 sehat tidak boleh diulang");
        assert_eq!(
            *c2_resume_start.lock().unwrap(),
            Some(CHUNK * 2 + 100_000),
            "chunk 2 harus menyambung persis dari byte yang sudah di-flush"
        );
        assert!(matches!(
            events.last(),
            Some(super::DownloadEvent::Completed { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn chunked_download_aborts_cleanly_on_permanent_403() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: usize = 1_200_000;
        const CHUNK: usize = TOTAL / 4;
        let payload = vec![0xABu8; TOTAL];

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/forbidden.bin", listener.local_addr().unwrap());

        let srv_payload = std::sync::Arc::new(payload);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let data = std::sync::Arc::clone(&srv_payload);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range_hdr = req.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("Range") {
                            Some(v.trim())
                        } else {
                            None
                        }
                    });
                    let Some((start, end)) = range_hdr.and_then(|h| byte_range_of(h, data.len()))
                    else {
                        return;
                    };
                    if start >= CHUNK * 3 {
                        let _ = socket
                            .write_all(
                                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        return;
                    }
                    let slice = &data[start..=end];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\n\
                         Content-Range: bytes {start}-{end}/{}\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        data.len(),
                        slice.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(slice).await;
                });
            }
        });

        let info = FileInfo {
            url,
            filename: "forbidden.bin".into(),
            filename_from_content_disposition: false,
            filename_from_url_query: false,
            total_size: TOTAL as u64,
            accept_ranges: true,
            referer: None,
            cookie: None,
            user_agent: None,
            manifest: None,
        };
        let dir = work_dir_for_test("chunked-403");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download_window(&info, &dir, cancel, 4).await;
        let err = result.expect_err("403 pada chunk 3 harus menggagalkan unduhan");
        let msg = format!("{err:#}");
        assert!(msg.contains("Chunk 3"), "{msg}");
        assert!(msg.contains("403"), "{msg}");
        assert!(!is_transient_error(&err), "403 bersifat permanen");
        assert!(!dir.join("forbidden.bin").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Dynamic segmentation (work stealing) & batched AES decrypt ──

    #[test]
    fn work_coordinator_splits_largest_active_segment_without_overlap() {
        let initial = chunk_plan(1_000, 2);
        let mut coord = super::WorkCoordinator::new(initial, 1_000, 2, 100, 8);

        let (c0, s0) = coord.claim_next_or_split().expect("ambil chunk 0");
        assert!(!s0);
        assert_eq!((c0.index, c0.start, c0.end), (0, 0, 499));
        let (c1, s1) = coord.claim_next_or_split().expect("ambil chunk 1");
        assert!(!s1);
        assert_eq!((c1.index, c1.start, c1.end), (1, 500, 999));

        // Chunk 0 baru mengunduh 100 byte (sisa 400); chunk 1 selesai.
        assert_eq!(coord.claim_bytes(0, 100), (100, false));
        coord.mark_done(1);

        // Worker bebas mencuri setengah sisa chunk 0: [300, 499].
        let (stolen, did_split) = coord.claim_next_or_split().expect("harus split");
        assert!(did_split);
        assert_eq!((stolen.index, stolen.start, stolen.end), (2, 300, 499));

        let sorted = coord.sorted_chunks();
        assert_eq!(sorted.len(), 3);
        assert_eq!(sorted[0].start, 0);
        assert_eq!(sorted.last().unwrap().end, 999);
        assert_eq!(sorted.iter().map(|c| c.size).sum::<u64>(), 1_000);
        for pair in sorted.windows(2) {
            assert_eq!(pair[0].end + 1, pair[1].start);
        }

        // Klaim lebih besar daripada sisa baru chunk 0 harus dipotong tepat di 299.
        assert_eq!(coord.claim_bytes(0, 300), (200, true));
        coord.mark_done(0);
        // Sisa chunk 2 adalah 200 byte (< 2 * 100? tepat 200 -> boleh split jadi 100+100).
        // Setelah itu sisa masing-masing 100 byte (< 200) -> tidak split lagi.
        let (stolen2, did_split2) = coord.claim_next_or_split().expect("split tepat 2*min");
        assert!(did_split2);
        assert_eq!((stolen2.index, stolen2.start, stolen2.end), (3, 400, 499));
        assert!(coord.claim_next_or_split().is_none());

        // Proyeksi bucket wajib sama persis dengan total byte yang diklaim.
        assert_eq!(coord.claim_bytes(2, 50), (50, false));
        assert_eq!(coord.claim_bytes(3, 100), (100, true));
        let updates = coord.changed_buckets(true);
        assert_eq!(updates, vec![(0, 450), (1, 500)]);
    }

    #[test]
    fn chunk_layout_round_trip_and_rejects_corrupt_data() {
        let chunks = [
            super::ChunkInfo {
                index: 0,
                start: 0,
                end: 299,
                size: 300,
            },
            super::ChunkInfo {
                index: 2,
                start: 300,
                end: 499,
                size: 200,
            },
            super::ChunkInfo {
                index: 1,
                start: 500,
                end: 999,
                size: 500,
            },
        ];
        let saved = vec![
            super::SavedSegment {
                part_id: chunks[0].index,
                start: chunks[0].start,
                end: chunks[0].end,
                flushed: 120,
            },
            super::SavedSegment {
                part_id: chunks[1].index,
                start: chunks[1].start,
                end: chunks[1].end,
                flushed: 200,
            },
            super::SavedSegment {
                part_id: chunks[2].index,
                start: chunks[2].start,
                end: chunks[2].end,
                flushed: 0,
            },
        ];
        let text = super::serialize_pwrite_layout(1_000, &saved);
        let parsed = super::parse_pwrite_layout(&text, 1_000).expect("state pwrite sah");
        assert_eq!(parsed, saved);

        // Header salah, ukuran beda, flushed > len, celah, overlap, id duplikat ditolak.
        assert!(super::parse_pwrite_layout(&text, 999).is_none());
        assert!(super::parse_pwrite_layout(
            "dlm-pwrite-v1 1000\n0:0:299:301\n1:300:999:0\n",
            1_000
        )
        .is_none());
        assert!(
            super::parse_pwrite_layout("dlm-pwrite-v1 1000\n0:0:299:0\n1:301:999:0\n", 1_000)
                .is_none()
        );
        assert!(
            super::parse_pwrite_layout("dlm-pwrite-v1 1000\n0:0:500:0\n1:500:999:0\n", 1_000)
                .is_none()
        );
        assert!(
            super::parse_pwrite_layout("dlm-pwrite-v1 1000\n0:0:499:0\n0:500:999:0\n", 1_000)
                .is_none()
        );
        assert!(super::parse_pwrite_layout("0:0:499\n1:500:999\n", 1_000).is_none());
        assert!(super::parse_pwrite_layout("", 1_000).is_none());

        // Parser legacy 3-kolom untuk migrasi v0.21.0 tetap berfungsi ketat.
        let legacy = super::parse_legacy_chunk_layout("0:0:299\n2:300:499\n1:500:999\n", 1_000)
            .expect("layout legacy sah");
        assert_eq!(legacy.len(), 3);
        assert_eq!(legacy[1].index, 2);
        assert!(super::parse_legacy_chunk_layout("0:0:299\n1:301:999\n", 1_000).is_none());
    }

    #[tokio::test]
    async fn work_stealing_completes_file_when_one_chunk_stalls() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: usize = 400_000;
        let payload: Arc<Vec<u8>> =
            Arc::new((0..TOTAL).map(|i| ((i * 37 + 13) % 253) as u8).collect());
        let stole_from_chunk0 = Arc::new(AtomicBool::new(false));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/steal.bin", listener.local_addr().unwrap());

        let srv_payload = Arc::clone(&payload);
        let srv_stole = Arc::clone(&stole_from_chunk0);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let data = Arc::clone(&srv_payload);
                let stole = Arc::clone(&srv_stole);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range_hdr = req.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("Range") {
                            Some(v.trim())
                        } else {
                            None
                        }
                    });
                    let Some((start, end)) = range_hdr.and_then(|h| byte_range_of(h, data.len()))
                    else {
                        return;
                    };
                    if start > 0 && start < TOTAL / 2 {
                        stole.store(true, Ordering::SeqCst);
                    }
                    let slice = &data[start..=end];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\n\
                         Content-Range: bytes {start}-{end}/{}\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        data.len(),
                        slice.len()
                    );
                    if socket.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    if start == 0 {
                        // Perlambat chunk 0 agar worker 1 mencuri ekornya.
                        for part in slice.chunks(10_000) {
                            if socket.write_all(part).await.is_err() {
                                return;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                        }
                    } else {
                        let _ = socket.write_all(slice).await;
                    }
                    let _ = socket.flush().await;
                });
            }
        });

        let info = FileInfo {
            url,
            filename: "steal.bin".into(),
            filename_from_content_disposition: false,
            filename_from_url_query: false,
            total_size: TOTAL as u64,
            accept_ranges: true,
            referer: None,
            cookie: None,
            user_agent: None,
            manifest: None,
        };
        let dir = work_dir_for_test("work-stealing");
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        let limiter = Arc::new(RateLimiter::new(0));
        let dl = super::Downloader::new(2, limiter, "dlm-uji").unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let output_dir = dir.clone();
        let handle = tokio::spawn(async move {
            dl.download_chunked_with_config(
                &info,
                &output_dir.join(&info.filename),
                2,
                "t1",
                tx,
                cancel,
                32 * 1024,
                8,
            )
            .await
        });
        let mut bucket_last = [0u64; 2];
        let mut saw_complete = false;
        while let Some(ev) = rx.recv().await {
            match ev {
                super::DownloadEvent::ChunkProgress {
                    chunk_index,
                    downloaded,
                    ..
                } => {
                    bucket_last[chunk_index] = downloaded;
                }
                super::DownloadEvent::Completed { .. } => saw_complete = true,
                _ => {}
            }
        }
        handle.await.unwrap().expect("work stealing harus sukses");
        assert!(saw_complete);
        assert!(
            stole_from_chunk0.load(Ordering::SeqCst),
            "worker 1 harus mencuri ekor chunk 0 yang lambat"
        );
        assert_eq!(bucket_last.iter().sum::<u64>(), TOTAL as u64);
        let output = dir.join("steal.bin");
        assert_eq!(std::fs::read(&output).unwrap(), *payload);
        assert!(!super::unified_part_path(&output).exists());
        assert!(!super::chunk_layout_path(&output).exists());
        for i in 0..4 {
            assert!(!super::part_file_path(&output, i).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn batched_aes_decrypt_matches_streaming_decryptor() {
        let key: [u8; crate::aes::KEY_SIZE] = KEY_SATU.try_into().expect("16 byte");
        let iv = crate::stream::sequence_iv(0);
        let cipher = SegmentCipher { key, iv };

        // Uji multi-batch melewati DECRYPT_BATCH_SIZE dengan ekor tak rata.
        let large: Vec<u8> = (0..(super::DECRYPT_BATCH_SIZE * 2 + 37))
            .map(|i| ((i * 19 + 5) % 256) as u8)
            .collect();
        let mut ref_dec = SegmentDecryptor::new(cipher);
        let mut ref_out = Vec::new();
        ref_dec.push(&large, &mut ref_out);

        let mut batched_out = Vec::new();
        let mut dec = SegmentDecryptor::new(cipher);
        let mut pbuf = Vec::new();
        for piece in large.chunks(super::DECRYPT_BATCH_SIZE) {
            let (next_dec, _, next_pbuf) = super::decrypt_batch(dec, piece.to_vec(), pbuf, false)
                .await
                .expect("batch decrypt berhasil");
            batched_out.extend_from_slice(&next_pbuf);
            dec = next_dec;
            pbuf = next_pbuf;
        }
        assert_eq!(batched_out, ref_out);

        // Uji finish PKCS#7 pada fixture E0_CT yang terpecah dua.
        let fixture = hex(E0_CT);
        let (dec, _, mut out1) = super::decrypt_batch(
            SegmentDecryptor::new(cipher),
            fixture[..50].to_vec(),
            Vec::new(),
            false,
        )
        .await
        .expect("batch pertama");
        let (_, _, out2) = super::decrypt_batch(dec, fixture[50..].to_vec(), Vec::new(), true)
            .await
            .expect("batch terakhir");
        out1.extend_from_slice(&out2);
        let expected: Vec<u8> = (0..100u32)
            .map(|index| ((index * 7 + 3) % 256) as u8)
            .collect();
        assert_eq!(out1, expected);
    }

    #[tokio::test]
    async fn migrates_legacy_part_files_into_unified_pwrite_file() {
        let dir = work_dir_for_test("legacy-migrate");
        let output = dir.join("video.bin");
        let payload: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(super::part_file_path(&output, 0), &payload[..200]).unwrap();
        std::fs::write(super::part_file_path(&output, 1), &payload[500..650]).unwrap();

        super::migrate_legacy_parts_if_present(&output, 1_000, 2).await;

        assert!(super::unified_part_path(&output).exists());
        assert!(!super::part_file_path(&output, 0).exists());
        assert!(!super::part_file_path(&output, 1).exists());
        let saved = super::load_pwrite_layout(&output, 1_000)
            .await
            .expect("state hasil migrasi sah");
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].flushed, 200);
        assert_eq!(saved[1].flushed, 150);
        let raw = std::fs::read(super::unified_part_path(&output)).unwrap();
        assert_eq!(raw.len(), 1_000);
        assert_eq!(&raw[..200], &payload[..200]);
        assert_eq!(&raw[500..650], &payload[500..650]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_user_agent_rejects_control_chars_and_oversized() {
        let ok = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36";
        assert_eq!(super::clean_user_agent(ok).as_deref(), Some(ok));
        assert!(super::clean_user_agent("").is_none());
        assert!(super::clean_user_agent("   ").is_none());
        assert!(super::clean_user_agent("Mozilla/5.0\r\nEvil: 1").is_none());
        assert!(super::clean_user_agent("Mozilla/5.0\n").is_none());
        assert!(super::clean_user_agent(&"A".repeat(super::MAX_USER_AGENT_LEN + 1)).is_none());
    }

    #[tokio::test]
    async fn cdn_headers_and_optional_browser_user_agent_are_sent() {
        use std::sync::{Arc, Mutex};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/ua.bin", listener.local_addr().unwrap());
        let seen_srv = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let seen_req = Arc::clone(&seen_srv);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut ua = String::new();
                    let mut accept = String::new();
                    let mut lang = String::new();
                    for line in req.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("user-agent") {
                                ua = v.trim().to_string();
                            } else if k.eq_ignore_ascii_case("accept") {
                                accept = v.trim().to_string();
                            } else if k.eq_ignore_ascii_case("accept-language") {
                                lang = v.trim().to_string();
                            }
                        }
                    }
                    seen_req.lock().unwrap().push((ua, accept, lang));
                    let resp = "HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=\"ua.bin\"\r\nContent-Length: 4\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\ntest";
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });

        let limiter = Arc::new(RateLimiter::new(0));
        let dl = super::Downloader::new(1, limiter, "dlm-uji").unwrap();
        let info_default = dl.probe(&url, None, None, None, None, None).await.unwrap();
        assert!(info_default.user_agent.is_none());

        let browser_ua = "Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/135.0";
        let info_fwd = dl
            .probe(&url, None, None, None, None, Some(browser_ua))
            .await
            .unwrap();
        assert_eq!(info_fwd.user_agent.as_deref(), Some(browser_ua));

        let captured = seen.lock().unwrap().clone();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].0, "dlm-uji");
        assert_eq!(captured[0].1, super::CDN_ACCEPT_HEADER);
        assert_eq!(captured[0].2, super::CDN_ACCEPT_LANGUAGE_HEADER);
        assert_eq!(captured[1].0, browser_ua);
        assert_eq!(captured[1].1, super::CDN_ACCEPT_HEADER);
        assert_eq!(captured[1].2, super::CDN_ACCEPT_LANGUAGE_HEADER);
    }

    #[test]
    fn adaptive_write_buf_scales_up_on_fast_fill_and_down_on_slow_fill() {
        use std::time::Duration;
        let base = super::WRITE_BUF_SIZE;
        let cap = super::MAX_WRITE_BUF_SIZE;
        assert_eq!(
            super::next_write_buf_target(base, Duration::from_millis(20)),
            base * 2
        );
        assert_eq!(
            super::next_write_buf_target(cap, Duration::from_millis(10)),
            cap
        );
        assert_eq!(
            super::next_write_buf_target(base * 4, Duration::from_millis(600)),
            base * 2
        );
        assert_eq!(
            super::next_write_buf_target(base, Duration::from_millis(900)),
            base
        );
        assert_eq!(
            super::next_write_buf_target(base * 2, Duration::from_millis(250)),
            base * 2
        );
    }

    #[test]
    fn fused_claim_bytes_and_progress_projects_and_throttles() {
        use std::time::Instant;
        let chunks = super::chunk_plan(1_000, 2);
        let mut coord = super::WorkCoordinator::new(chunks, 1_000, 2, 100, 8);
        let (idx0, _, _, _, _) = coord.segment_lookup(0).unwrap();
        let (idx1, _, _, _, _) = coord.segment_lookup(1).unwrap();
        // Baru dibuat: belum melewati PROGRESS_INTERVAL sehingga updates kosong.
        let (take, finished, updates) = coord.claim_bytes_and_progress_at(idx0, 200);
        assert_eq!((take, finished), (200, false));
        assert!(updates.is_empty());

        // Simulasikan interval sudah lewat agar snapshot bucket langsung keluar.
        coord.last_report = Instant::now() - super::PROGRESS_INTERVAL;
        let (take, finished, updates) = coord.claim_bytes_and_progress_at(idx1, 500);
        assert_eq!((take, finished), (500, true));
        assert_eq!(updates, vec![(0, 200), (1, 500)]);

        // Panggilan berikutnya segera kembali kosong tanpa alokasi.
        let (_, _, updates_next) = coord.claim_bytes_and_progress_at(idx0, 50);
        assert!(updates_next.is_empty());
    }

    #[tokio::test]
    async fn double_buffered_pwrite_round_trips_large_multi_chunk_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const TOTAL: usize = 3 * 1024 * 1024 + 12345;
        let payload: std::sync::Arc<Vec<u8>> = std::sync::Arc::new(
            (0..TOTAL)
                .map(|i| ((i.wrapping_mul(37)) ^ (i >> 9)) as u8)
                .collect(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/large.bin", listener.local_addr().unwrap());
        let srv_payload = std::sync::Arc::clone(&payload);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let data = std::sync::Arc::clone(&srv_payload);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let range_hdr = req.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        if k.eq_ignore_ascii_case("Range") {
                            Some(v.trim())
                        } else {
                            None
                        }
                    });
                    let Some((start, end)) = range_hdr.and_then(|h| byte_range_of(h, data.len()))
                    else {
                        return;
                    };
                    let slice = &data[start..=end];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\n\
                         Content-Range: bytes {start}-{end}/{}\r\n\
                         Content-Length: {}\r\n\
                         Connection: close\r\n\r\n",
                        data.len(),
                        slice.len()
                    );
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(slice).await;
                    let _ = socket.flush().await;
                });
            }
        });

        let info = FileInfo {
            url,
            filename: "large.bin".into(),
            filename_from_content_disposition: false,
            filename_from_url_query: false,
            total_size: TOTAL as u64,
            accept_ranges: true,
            referer: None,
            cookie: None,
            user_agent: None,
            manifest: None,
        };
        let dir = work_dir_for_test("double-buf-pwrite");
        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download_window(&info, &dir, cancel, 4).await;
        result.expect("unduhan multi-chunk double-buffer harus berhasil");

        let output = dir.join("large.bin");
        assert_eq!(std::fs::read(&output).unwrap(), *payload);
        assert!(!super::unified_part_path(&output).exists());
        assert!(!super::chunk_layout_path(&output).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn migrates_legacy_parts_even_when_part_zero_is_missing() {
        let dir = work_dir_for_test("legacy-migrate-no-p0");
        let output = dir.join("movie.bin");
        let payload: Vec<u8> = (0..1000u32).map(|i| (i % 241) as u8).collect();
        // Hanya `.part.1` yang ada (mis. chunk 0 gagal sebelum membuat berkas).
        std::fs::write(super::part_file_path(&output, 1), &payload[500..775]).unwrap();

        super::migrate_legacy_parts_if_present(&output, 1_000, 2).await;

        assert!(super::unified_part_path(&output).exists());
        assert!(!super::part_file_path(&output, 1).exists());
        let saved = super::load_pwrite_layout(&output, 1_000)
            .await
            .expect("state migrasi sah");
        assert_eq!(saved[0].flushed, 0);
        assert_eq!(saved[1].flushed, 275);
        let raw = std::fs::read(super::unified_part_path(&output)).unwrap();
        assert_eq!(&raw[500..775], &payload[500..775]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn seed_chunk_progress_sync_reads_pwrite_sidecar_and_falls_back_to_legacy() {
        let dir = work_dir_for_test("seed-progress");
        let output = dir.join("data.bin");
        let part = super::unified_part_path(&output);
        let f = std::fs::File::create(&part).unwrap();
        f.set_len(1_000).unwrap();
        let saved = [
            super::SavedSegment {
                part_id: 0,
                start: 0,
                end: 299,
                flushed: 250,
            },
            super::SavedSegment {
                part_id: 2,
                start: 300,
                end: 499,
                flushed: 100,
            },
            super::SavedSegment {
                part_id: 1,
                start: 500,
                end: 999,
                flushed: 400,
            },
        ];
        std::fs::write(
            super::chunk_layout_path(&output),
            super::serialize_pwrite_layout(1_000, &saved),
        )
        .unwrap();
        // Bucket 0 = 0..=499 (250 + 100 = 350), bucket 1 = 500..=999 (400).
        assert_eq!(
            super::seed_chunk_progress_sync(&output, 1_000, 2),
            vec![350, 400]
        );

        // Tanpa `.dlm-part`, kembali membaca berkas `.part.N` lama.
        std::fs::remove_file(&part).unwrap();
        std::fs::write(super::part_file_path(&output, 0), vec![0u8; 120]).unwrap();
        std::fs::write(super::part_file_path(&output, 1), vec![0u8; 80]).unwrap();
        assert_eq!(
            super::seed_chunk_progress_sync(&output, 1_000, 2),
            vec![120, 80]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn probe_headers_retries_transient_503_before_succeeding() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut methods = Vec::new();
            for i in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("").to_string();
                methods.push(first_line);
                if i == 0 {
                    let resp = concat!(
                        "HTTP/1.1 503 Service Unavailable\r\n",
                        "Retry-After: 1\r\n",
                        "Content-Length: 0\r\n",
                        "Connection: close\r\n\r\n"
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let resp = concat!(
                        "HTTP/1.1 200 OK\r\n",
                        "Content-Length: 4096\r\n",
                        "Accept-Ranges: bytes\r\n",
                        "Content-Disposition: attachment; filename=\"ok.bin\"\r\n",
                        "Connection: close\r\n\r\n"
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
            methods
        });

        let dl =
            super::Downloader::new(2, std::sync::Arc::new(RateLimiter::new(0)), "dlm-uji").unwrap();
        let url = format!("http://{addr}/ok.bin");
        let info = dl
            .probe(&url, None, None, None, None, None)
            .await
            .expect("probe harus pulih dari 503 sementara di HEAD");
        assert_eq!(info.filename, "ok.bin");
        assert_eq!(info.total_size, 4096);
        assert!(info.accept_ranges);

        let methods = server.await.unwrap();
        assert_eq!(methods.len(), 2);
        assert!(methods[0].starts_with("HEAD "));
        assert!(methods[1].starts_with("HEAD "));
    }

    #[tokio::test]
    async fn migrate_legacy_parts_reports_and_skips_oversized_part() {
        let dir = work_dir_for_test("legacy-migrate-oversized");
        let output = dir.join("oversized.bin");
        // Chunk 0 berukuran 500 B, jadi `.part.0` 600 B harus dilewati dan dilaporkan.
        std::fs::write(super::part_file_path(&output, 0), vec![7u8; 600]).unwrap();
        std::fs::write(super::part_file_path(&output, 1), vec![9u8; 100]).unwrap();

        let oversized = super::migrate_legacy_parts_with_report(&output, 1_000, 2).await;

        assert_eq!(oversized, vec![(0, 600, 500)]);
        let saved = super::load_pwrite_layout(&output, 1_000)
            .await
            .expect("state migrasi sah");
        assert_eq!(saved[0].flushed, 0);
        assert_eq!(saved[1].flushed, 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Resume hanya ke versi berkas yang sama ──

    /// Isi dan identitas satu versi berkas di server uji.
    #[derive(Clone)]
    struct Version {
        body: Vec<u8>,
        /// Header identitas mentah, tiap baris diakhiri CRLF.
        validators: &'static str,
    }

    const OLD_FILE: &str = "ETag: \"v1\"\r\nLast-Modified: Wed, 01 Jan 2025 00:00:00 GMT\r\n";
    const NEW_FILE: &str = "ETag: \"v2\"\r\nLast-Modified: Thu, 02 Jan 2025 00:00:00 GMT\r\n";

    /// Server ber-Range yang juga menerima `bytes=N-`. Mengembalikan URL dan
    /// daftar header `Range` yang diterimanya.
    async fn serve_version(
        version: Version,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/data.bin", listener.local_addr().unwrap());
        let ranges = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&ranges);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let version = version.clone();
                let seen = std::sync::Arc::clone(&seen);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let range = request.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("range")
                            .then(|| value.trim().to_string())
                    });
                    seen.lock()
                        .unwrap()
                        .push(range.clone().unwrap_or_else(|| "-".into()));
                    let len = version.body.len();
                    let (status, span) = match range {
                        None => ("200 OK", 0..len),
                        Some(range) => {
                            let (start, end) = range[6..].split_once('-').unwrap();
                            let start: usize = start.parse().unwrap();
                            let end = end.parse::<usize>().map_or(len, |end| (end + 1).min(len));
                            if start >= len {
                                let head = format!(
                                    "HTTP/1.1 416 Range Not Satisfiable\r\n\
                                     Content-Range: bytes */{len}\r\n\
                                     Content-Length: 0\r\nConnection: close\r\n\r\n"
                                );
                                let _ = socket.write_all(head.as_bytes()).await;
                                return;
                            }
                            ("206 Partial Content", start..end)
                        }
                    };
                    let mut head = format!("HTTP/1.1 {status}\r\n{}", version.validators);
                    if status.starts_with("206") {
                        head.push_str(&format!(
                            "Content-Range: bytes {}-{}/{len}\r\n",
                            span.start,
                            span.end - 1
                        ));
                    }
                    head.push_str(&format!(
                        "Content-Length: {}\r\nConnection: close\r\n\r\n",
                        span.len()
                    ));
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&version.body[span]).await;
                });
            }
        });
        (url, ranges)
    }

    fn versioned_info(url: &str, total_size: usize) -> FileInfo {
        FileInfo {
            url: url.to_string(),
            filename: "data.bin".into(),
            filename_from_content_disposition: false,
            filename_from_url_query: false,
            total_size: total_size as u64,
            accept_ranges: true,
            referer: None,
            cookie: None,
            user_agent: None,
            manifest: None,
        }
    }

    const OLD_SIDECAR: &str = "dlm-remote-v1\netag=\"v1\"\n\
         last-modified=Wed, 01 Jan 2025 00:00:00 GMT\n";

    /// Separuh pertama berkas lama lewat jalur satu koneksi.
    fn leave_single_partial(output: &std::path::Path, old: &[u8], sidecar: Option<&str>) {
        std::fs::write(super::part_file_path(output, 0), &old[..old.len() / 2]).unwrap();
        if let Some(sidecar) = sidecar {
            std::fs::write(super::remote_identity_path(output), sidecar).unwrap();
        }
    }

    /// Separuh pertama berkas lama lewat jalur multi-chunk.
    fn leave_chunked_partial(output: &std::path::Path, old: &[u8]) {
        let half = old.len() / 2;
        let mut part = vec![0u8; old.len()];
        part[..half].copy_from_slice(&old[..half]);
        std::fs::write(super::unified_part_path(output), part).unwrap();
        let saved = [
            super::SavedSegment {
                part_id: 0,
                start: 0,
                end: half as u64 - 1,
                flushed: half as u64,
            },
            super::SavedSegment {
                part_id: 1,
                start: half as u64,
                end: old.len() as u64 - 1,
                flushed: 0,
            },
        ];
        std::fs::write(
            super::chunk_layout_path(output),
            super::serialize_pwrite_layout(old.len() as u64, &saved),
        )
        .unwrap();
        std::fs::write(super::remote_identity_path(output), OLD_SIDECAR).unwrap();
    }

    fn files_in(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    }

    const SMALL: usize = 100_000;
    const LARGE: usize = 1_000_000;

    #[tokio::test]
    async fn single_resume_restarts_when_a_same_size_file_was_replaced() {
        let (url, _) = serve_version(Version {
            body: vec![b'B'; SMALL],
            validators: NEW_FILE,
        })
        .await;
        let dir = work_dir_for_test("ganti-single");
        leave_single_partial(&dir.join("data.bin"), &[b'A'; SMALL], Some(OLD_SIDECAR));

        let cancel = tokio_util::sync::CancellationToken::new();
        let (result, _) = run_download(&versioned_info(&url, SMALL), &dir, cancel).await;

        result.expect("berkas yang diganti harus diunduh ulang");
        let bytes = std::fs::read(dir.join("data.bin")).unwrap();
        assert!(bytes == vec![b'B'; SMALL], "isi lama dan baru tercampur");
        assert_eq!(files_in(&dir), ["data.bin"], "sidecar harus dibersihkan");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn chunked_resume_restarts_when_a_same_size_file_was_replaced() {
        let (url, _) = serve_version(Version {
            body: vec![b'B'; LARGE],
            validators: NEW_FILE,
        })
        .await;
        let dir = work_dir_for_test("ganti-chunk");
        leave_chunked_partial(&dir.join("data.bin"), &vec![b'A'; LARGE]);

        let cancel = tokio_util::sync::CancellationToken::new();
        let info = versioned_info(&url, LARGE);
        let (result, _) = run_download_window(&info, &dir, cancel, 4).await;

        result.expect("berkas yang diganti harus diunduh ulang");
        let bytes = std::fs::read(dir.join("data.bin")).unwrap();
        assert!(bytes == vec![b'B'; LARGE], "isi lama dan baru tercampur");
        assert_eq!(files_in(&dir), ["data.bin"], "sidecar harus dibersihkan");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_unchanged_file_still_resumes_from_the_saved_offset() {
        let body: Vec<u8> = (0..SMALL).map(|i| (i % 251) as u8).collect();
        // Sidecar `None` = part file peninggalan DLM lama, yang belum punya
        // identitas. Keduanya harus tetap menyambung, bukan mulai dari nol.
        for sidecar in [Some(OLD_SIDECAR), None] {
            let (url, ranges) = serve_version(Version {
                body: body.clone(),
                validators: OLD_FILE,
            })
            .await;
            let dir = work_dir_for_test("lanjut-single");
            leave_single_partial(&dir.join("data.bin"), &body, sidecar);

            let cancel = tokio_util::sync::CancellationToken::new();
            let (result, _) = run_download(&versioned_info(&url, SMALL), &dir, cancel).await;

            result.expect("resume harus berhasil");
            assert!(std::fs::read(dir.join("data.bin")).unwrap() == body);
            assert_eq!(*ranges.lock().unwrap(), ["bytes=50000-"]);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn an_unchanged_file_still_resumes_its_chunks() {
        let body: Vec<u8> = (0..LARGE).map(|i| (i % 251) as u8).collect();
        let (url, ranges) = serve_version(Version {
            body: body.clone(),
            validators: OLD_FILE,
        })
        .await;
        let dir = work_dir_for_test("lanjut-chunk");
        leave_chunked_partial(&dir.join("data.bin"), &body);

        let cancel = tokio_util::sync::CancellationToken::new();
        let info = versioned_info(&url, LARGE);
        let (result, _) = run_download_window(&info, &dir, cancel, 2).await;

        result.expect("resume harus berhasil");
        assert!(std::fs::read(dir.join("data.bin")).unwrap() == body);
        assert!(
            !ranges
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.starts_with("bytes=0-")),
            "separuh yang sudah ada tidak boleh diunduh ulang"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_resized_file_fails_with_a_reason_and_leaves_no_stale_bytes() {
        for (old_size, new_size) in [
            (SMALL, SMALL + 500),
            (LARGE, LARGE + 500),
            // Menyusut sampai range yang diminta sudah di luar berkasnya.
            (LARGE, LARGE / 4),
        ] {
            let (url, _) = serve_version(Version {
                body: vec![b'B'; new_size],
                validators: NEW_FILE,
            })
            .await;
            let dir = work_dir_for_test("ukuran-berubah");
            let output = dir.join("data.bin");
            if old_size == SMALL {
                leave_single_partial(&output, &vec![b'A'; old_size], Some(OLD_SIDECAR));
            } else {
                leave_chunked_partial(&output, &vec![b'A'; old_size]);
            }

            let cancel = tokio_util::sync::CancellationToken::new();
            let info = versioned_info(&url, old_size);
            let (result, _) = run_download_window(&info, &dir, cancel, 2).await;

            let error = result.expect_err("ukuran lama tidak berlaku lagi");
            let message = format!("{error:#}");
            assert!(
                message.contains(&format!("kini {new_size} byte")),
                "{message}"
            );
            assert!(!is_transient_error(&error), "mengulang tidak akan menolong");
            assert!(files_in(&dir).is_empty(), "sisa: {:?}", files_in(&dir));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn remote_identity_only_reports_a_change_with_evidence() {
        let identity = |etag: Option<&str>, modified: Option<&str>| super::RemoteIdentity {
            total: None,
            etag: etag.map(str::to_string),
            last_modified: modified.map(str::to_string),
        };
        let base = identity(Some("\"a\""), Some("Senin"));
        assert!(!base.is_other_version(&base));
        assert!(base.is_other_version(&identity(Some("\"b\""), Some("Selasa"))));
        // Mirror CDN: ETag dihitung per mesin, tanggal berkasnya sama.
        assert!(!base.is_other_version(&identity(Some("\"b\""), Some("Senin"))));
        // Berkas disalin ulang tanpa berubah isi: ETag yang menentukan.
        assert!(!base.is_other_version(&identity(Some("W/\"a\""), Some("Selasa"))));
        assert!(base.is_other_version(&identity(None, Some("Selasa"))));
        assert!(base.is_other_version(&identity(Some("\"b\""), None)));
        // Tidak ada yang bisa dibandingkan: bukan bukti perubahan.
        assert!(!base.is_other_version(&identity(None, None)));
        assert!(!identity(None, None).is_other_version(&base));
    }

    #[test]
    fn remote_identity_survives_the_sidecar_round_trip() {
        let identity = super::RemoteIdentity {
            total: Some(42),
            etag: Some("\"a=b\"".into()),
            last_modified: Some("Wed, 01 Jan 2025 00:00:00 GMT".into()),
        };
        let text = identity.serialize();
        assert_eq!(super::RemoteIdentity::parse(&text), Some(identity));
        assert_eq!(super::RemoteIdentity::parse(""), None);
        assert_eq!(super::RemoteIdentity::parse("format-lain\ntotal=1\n"), None);
    }

    #[test]
    fn a_last_modified_generated_per_request_is_not_a_version() {
        let now = "Wed, 01 Jan 2025 00:00:10 GMT";
        assert!(!super::last_modified_is_settled(now, Some(now)));
        assert!(!super::last_modified_is_settled("kemarin", Some(now)));
        let earlier = "Tue, 31 Dec 2024 00:00:00 GMT";
        assert!(super::last_modified_is_settled(earlier, Some(now)));
        assert!(super::last_modified_is_settled(earlier, None));
    }

    // ── Referer melewati redirect ──

    /// Server yang membalas satu jawaban tetap dan mencatat request-nya.
    async fn serve_fixed(
        response: String,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = std::sync::Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase());
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (base, requests)
    }

    #[tokio::test]
    async fn a_redirect_keeps_the_page_referer_and_never_leaks_the_url_token() {
        let cdn_response = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (cdn, at_cdn) = serve_fixed(cdn_response.into()).await;
        let (site, at_site) = serve_fixed(format!(
            "HTTP/1.1 302 Found\r\nLocation: {cdn}/berkas\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
        ))
        .await;
        let url = format!("{site}/unduh?token=rahasia");
        let cookie = Cookie::for_url("sesi=rahasia", &url);
        let client = super::Downloader::build_client("dlm-uji").unwrap();

        for referer in [Some("https://halaman.test/film"), None] {
            let headers = super::RequestHeaders {
                referer,
                cookie: cookie.as_ref(),
                user_agent: None,
            };
            super::with_context_headers(client.get(&url), &url, headers)
                .send()
                .await
                .unwrap();

            let request = at_cdn.lock().unwrap().pop().expect("redirect diikuti");
            let sent = request
                .lines()
                .find_map(|line| line.strip_prefix("referer: "));
            assert_eq!(sent, referer);
            assert!(!request.contains("rahasia"), "bocor ke CDN: {request}");
        }
        let first = at_site.lock().unwrap().remove(0);
        assert!(first.contains("cookie: sesi=rahasia"), "{first}");
    }
}
