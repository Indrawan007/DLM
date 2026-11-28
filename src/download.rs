use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::Client;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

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
    Probed {
        task_id: String,
        info: FileInfo,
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
    /// tanpa sempat mengirim hasil apa pun. App memakainya untuk mendeteksi
    /// task yang menggantung: tanpa event ini, worker yang panic meninggalkan
    /// task berstatus aktif selamanya (0 B/s, tanpa pesan error) dan slot
    /// konkurensinya tidak pernah bebas.
    WorkerExited {
        task_id: String,
    },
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
    pub fn new(num_chunks: usize, limiter: Arc<RateLimiter>, user_agent: &str) -> Result<Self> {
        let client = Client::builder()
            .user_agent(user_agent)
            .connect_timeout(std::time::Duration::from_secs(15))
            // BUKAN `.timeout()` (batas TOTAL satu request): sebelumnya
            // unduhan sah yang berjalan >600 detik (file besar / koneksi
            // lambat) selalu gagal tepat di menit ke-10. `read_timeout`
            // hanya menembak kalau tidak ada byte yang terbaca selama 120
            // detik — itu baru benar-benar koneksi macet.
            .read_timeout(std::time::Duration::from_secs(120))
            .pool_max_idle_per_host(20)
            .build()
            .context("Gagal membuat HTTP client")?;
        Ok(Self {
            client,
            num_chunks,
            limiter,
        })
    }

    /// Probe metadata file. `referer` dan `cookie` dipasang sebagai header
    /// `Referer` / `Cookie` kalau link datang dari browser; `filename_hint`
    /// adalah nama berkas usulan dari halaman asal (lihat [`FilenameHint`]).
    pub async fn probe(
        &self,
        url: &str,
        referer: Option<&str>,
        cookie: Option<&Cookie>,
        filename_hint: Option<&FilenameHint>,
    ) -> Result<FileInfo> {
        let mut info = self.probe_headers(url, referer, cookie).await?;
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
        referer: Option<&str>,
        cookie: Option<&Cookie>,
    ) -> Result<FileInfo> {
        let (fallback_filename, fallback_from_query) = extract_filename(url);

        for attempt in 1..=3 {
            match with_context_headers(self.client.head(url), url, referer, cookie)
                .timeout(std::time::Duration::from_secs(30))
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    let mut head_info = file_info_from_response(
                        &resp,
                        &fallback_filename,
                        fallback_from_query,
                        referer,
                        cookie,
                    );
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
                            referer,
                            cookie,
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
                Ok(_) => {
                    return self
                        .probe_via_get(
                            url,
                            &fallback_filename,
                            fallback_from_query,
                            referer,
                            cookie,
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
                            referer,
                            cookie,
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
        referer: Option<&str>,
        cookie: Option<&Cookie>,
    ) -> Result<FileInfo> {
        // Minta 1 byte pertama saja. Kita cuma butuh header (Content-Disposition,
        // Accept-Ranges), dan tanpa Range server akan mengirim seluruh body —
        // koneksi yang dibuang di tengah jalan tetap menyedot bandwidth user
        // sampai reqwest menutupnya.
        let resp = with_context_headers(
            self.client.get(url).header("Range", "bytes=0-0"),
            url,
            referer,
            cookie,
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
                        referer,
                        cookie,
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

        let mut info = file_info_from_response(
            &resp,
            fallback_filename,
            fallback_from_query,
            referer,
            cookie,
        );
        if resp.status() == reqwest::StatusCode::PARTIAL_CONTENT {
            // Content-Length di sini ukuran 1 byte range, bukan ukuran file.
            // Ukuran sebenarnya diambil dari header Content-Range ("bytes 0-0/N").
            info.total_size = content_range_total(&resp).unwrap_or(0);
        }
        drop(resp);
        Ok(info)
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

        if !info.accept_ranges || info.total_size == 0 || info.total_size < 1_048_576 {
            tx.send(DownloadEvent::Started {
                task_id: tid.clone(),
                num_chunks: 1,
            })
            .await
            .ok();
            return self
                .download_single(info, &output_path, &tid, tx, cancel)
                .await;
        }

        let num_chunks = self.num_chunks.min(info.total_size as usize).max(1);
        tx.send(DownloadEvent::Started {
            task_id: tid.clone(),
            num_chunks,
        })
        .await
        .ok();
        self.download_chunked(info, &output_path, num_chunks, &tid, tx, cancel)
            .await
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
        let mut existing = file_size(&part_path).await;

        if info.total_size > 0 && existing == info.total_size {
            tokio::fs::rename(&part_path, output_path).await?;
            tx.send(DownloadEvent::Completed {
                task_id: task_id.to_string(),
            })
            .await
            .ok();
            return Ok(());
        }
        if info.total_size > 0 && existing > info.total_size {
            tokio::fs::remove_file(&part_path).await?;
            existing = 0;
        }

        let mut requested_range = existing > 0 && info.accept_ranges;
        let resp = loop {
            let request = with_context_headers(
                self.client.get(&info.url),
                &info.url,
                info.referer.as_deref(),
                info.cookie.as_ref(),
            );
            let resp = if requested_range {
                request
                    .header("Range", format!("bytes={}-", existing))
                    .send()
                    .await?
            } else {
                request.send().await?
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
                        tokio::fs::rename(&part_path, output_path).await?;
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
                    let _ = tokio::fs::remove_file(&part_path).await;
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
                return Err(transient(format!("HTTP {status}")));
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
        let mut file = if resume_from > 0 {
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(&part_path)
                .await?
        } else {
            File::create(&part_path).await?
        };

        let mut stream = resp.bytes_stream();
        let mut downloaded = resume_from;

        while let Some(chunk) = stream.next().await {
            if cancel.is_cancelled() {
                file.flush().await?;
                tx.send(DownloadEvent::Paused {
                    task_id: task_id.to_string(),
                })
                .await
                .ok();
                return Ok(());
            }

            let data = chunk?;
            let len = data.len() as u64;
            file.write_all(&data).await?;
            downloaded += len;
            if info.total_size > 0 && downloaded > info.total_size {
                anyhow::bail!(
                    "Server mengirim lebih dari ukuran file ({} > {} byte)",
                    downloaded,
                    info.total_size
                );
            }

            // ★ Bandwidth limiter global (dibagi dengan semua unduhan aktif)
            self.limiter.acquire(len).await;

            tx.send(DownloadEvent::ChunkProgress {
                task_id: task_id.to_string(),
                chunk_index: 0,
                downloaded,
            })
            .await
            .ok();
        }

        file.flush().await?;

        // Stream berakhir BUKAN jaminan file utuh: server yang menutup
        // koneksi di tengah jalan juga mengakhiri stream. Tanpa cek ini
        // file terpotong di-rename dan ditandai Completed. Part file
        // dibiarkan di disk agar retry bisa resume dari titik ini.
        if info.total_size > 0 && downloaded != info.total_size {
            return Err(transient(format!(
                "Unduhan terputus: baru {} dari {} byte",
                downloaded, info.total_size
            )));
        }

        // fsync SEBELUM rename: tanpa ini rename bisa tercatat di jurnal
        // lebih dulu daripada isi file, dan mati listrik sesaat sesudahnya
        // meninggalkan file final berukuran 0 byte.
        sync_file(&mut file).await?;
        drop(file);
        tokio::fs::rename(&part_path, output_path).await?;
        sync_dir(output_path).await;
        tx.send(DownloadEvent::Completed {
            task_id: task_id.to_string(),
        })
        .await
        .ok();
        Ok(())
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
        let total_size = info.total_size;
        let chunks = chunk_plan(total_size, num_chunks);

        let progress: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(vec![0u64; num_chunks]));
        let mut handles = Vec::new();

        for chunk in chunks.iter() {
            let client = self.client.clone();
            let url = info.url.clone();
            let chunk = chunk.clone();
            let part_path = part_file_path(output_path, chunk.index);
            let shared = ChunkShared {
                progress: Arc::clone(&progress),
                tx: tx.clone(),
                cancel: cancel.clone(),
                task_id: task_id.to_string(),
                // Satu limiter yang sama untuk SEMUA chunk dan SEMUA task:
                // limit di config berlaku untuk total bandwidth aplikasi,
                // bukan per-unduhan.
                limiter: Arc::clone(&self.limiter),
                referer: info.referer.clone(),
                cookie: info.cookie.clone(),
            };

            handles.push(tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(chunk.index as u64 * 100))
                    .await;
                download_one_chunk(&client, &url, &chunk, &part_path, shared).await
            }));
        }

        let mut was_cancelled = false;
        let mut handles = handles.into_iter().enumerate();
        while let Some((i, handle)) = handles.next() {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(_e)) if cancel.is_cancelled() => was_cancelled = true,
                Ok(Err(e)) => {
                    let remaining: Vec<_> = handles.map(|(_, pending)| pending).collect();
                    for pending in &remaining {
                        pending.abort();
                    }
                    for pending in remaining {
                        let _ = pending.await;
                    }
                    return Err(anyhow::anyhow!("Chunk {} gagal: {:#}", i, e));
                }
                Err(_e) if cancel.is_cancelled() => was_cancelled = true,
                Err(e) => {
                    let remaining: Vec<_> = handles.map(|(_, pending)| pending).collect();
                    for pending in &remaining {
                        pending.abort();
                    }
                    for pending in remaining {
                        let _ = pending.await;
                    }
                    return Err(anyhow::anyhow!("Chunk {} worker gagal: {}", i, e));
                }
            }
        }

        if was_cancelled || cancel.is_cancelled() {
            tx.send(DownloadEvent::Paused {
                task_id: task_id.to_string(),
            })
            .await
            .ok();
            return Ok(());
        }

        tx.send(DownloadEvent::Merging {
            task_id: task_id.to_string(),
        })
        .await
        .ok();
        merge_chunks(output_path, &chunks).await?;
        tx.send(DownloadEvent::Completed {
            task_id: task_id.to_string(),
        })
        .await
        .ok();
        Ok(())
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

/// Terapkan header kontekstual dari browser: `Referer` dan `Cookie`.
///
/// Link yang dikirim ekstensi browser sering dilindungi hotlink protection:
/// tanpa `Referer` halaman asal, server membalas 403 walau URL-nya valid.
/// Banyak situs juga baru mau melayani berkasnya kalau request membawa sesi
/// login user, jadi `Cookie` ikut dipasang di probe maupun di setiap chunk.
fn with_context_headers(
    request: reqwest::RequestBuilder,
    url: &str,
    referer: Option<&str>,
    cookie: Option<&Cookie>,
) -> reqwest::RequestBuilder {
    let request = match referer {
        Some(value) if !value.trim().is_empty() => request.header("Referer", value),
        _ => request,
    };
    // Cookie HANYA untuk origin asalnya. `url` di sini adalah URL yang
    // benar-benar diminta (untuk chunk: URL final hasil redirect), jadi kalau
    // unduhan berbelok ke host lain, sesi login user tidak ikut terkirim.
    match cookie {
        Some(value) if value.applies_to(url) => request.header("Cookie", value.header_value()),
        _ => request,
    }
}

// ═══════════════════════════════════════════
//  CHUNK WORKER
// ═══════════════════════════════════════════

/// Konteks yang dipakai bersama oleh semua worker chunk.
///
/// Dibundel supaya `download_one_chunk` tidak punya sepuluh argumen; tiap
/// worker tetap memegang clone-nya sendiri.
struct ChunkShared {
    progress: Arc<Mutex<Vec<u64>>>,
    tx: mpsc::Sender<DownloadEvent>,
    cancel: CancellationToken,
    task_id: String,
    limiter: Arc<RateLimiter>,
    referer: Option<String>,
    cookie: Option<Cookie>,
}

async fn download_one_chunk(
    client: &Client,
    url: &str,
    chunk: &ChunkInfo,
    part_path: &Path,
    shared: ChunkShared,
) -> Result<()> {
    let ChunkShared {
        progress,
        tx,
        cancel,
        task_id,
        limiter,
        referer,
        cookie,
    } = &shared;
    let mut existing = file_size(part_path).await;
    if existing > chunk.size {
        // Discard incompatible/corrupt partial data before retrying this range.
        tokio::fs::remove_file(part_path).await?;
        existing = 0;
    }
    let actual_start = chunk.start + existing;

    if actual_start > chunk.end {
        let mut p = progress.lock().await;
        p[chunk.index] = chunk.size;
        tx.send(DownloadEvent::ChunkProgress {
            task_id: task_id.to_string(),
            chunk_index: chunk.index,
            downloaded: chunk.size,
        })
        .await
        .ok();
        return Ok(());
    }

    let resp = with_context_headers(
        client
            .get(url)
            .header("Range", format!("bytes={}-{}", actual_start, chunk.end)),
        url,
        referer.as_deref(),
        cookie.as_ref(),
    )
    .send()
    .await
    .with_context(|| format!("Chunk {} connect", chunk.index))?;

    if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
        let status = resp.status();
        // Server sibuk / koneksi diputus server: layak dicoba lagi. 4xx lain
        // (403, 404) permanen — retry hanya membuang waktu user.
        if is_retryable_status(status) {
            return Err(transient(format!("Chunk {} HTTP {status}", chunk.index)));
        }
        anyhow::bail!("Chunk {} expected HTTP 206, got {status}", chunk.index);
    }

    // 206 untuk range yang salah = isi chunk bergeser = file hasil merge
    // korup diam-diam. Tolak sebelum satu byte pun ditulis.
    if let Some(start) = content_range_start(&resp) {
        if start != actual_start {
            anyhow::bail!(
                "Chunk {} server mengirim range mulai byte {}, diminta {}",
                chunk.index,
                start,
                actual_start
            );
        }
    }

    let mut file = if existing > 0 {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(part_path)
            .await?
    } else {
        File::create(part_path).await?
    };

    let mut stream = resp.bytes_stream();
    let mut downloaded = existing;

    while let Some(data_result) = stream.next().await {
        if cancel.is_cancelled() {
            file.flush().await?;
            let mut p = progress.lock().await;
            p[chunk.index] = downloaded;
            return Ok(());
        }

        let data = data_result?;
        let len = data.len() as u64;
        file.write_all(&data).await?;
        downloaded += len;
        if downloaded > chunk.size {
            anyhow::bail!(
                "Chunk {} melebihi ukuran rangenya ({} > {} byte)",
                chunk.index,
                downloaded,
                chunk.size
            );
        }

        // ★ Bandwidth limiter global (satu bucket untuk semua chunk & task)
        limiter.acquire(len).await;

        {
            let mut p = progress.lock().await;
            p[chunk.index] = downloaded;
        }

        tx.send(DownloadEvent::ChunkProgress {
            task_id: task_id.to_string(),
            chunk_index: chunk.index,
            downloaded,
        })
        .await
        .ok();
    }

    file.flush().await?;

    // Versi lama di sini memaksa progress = chunk.size dan melaporkan
    // chunk selesai, berapa pun byte yang benar-benar diterima. Koneksi
    // yang putus diam-diam menghasilkan chunk pendek yang lolos ke merge
    // dan mengkorupsi file akhir.
    if downloaded != chunk.size {
        return Err(transient(format!(
            "Chunk {} tidak lengkap: {} dari {} byte",
            chunk.index, downloaded, chunk.size
        )));
    }
    {
        let mut p = progress.lock().await;
        p[chunk.index] = downloaded;
    }
    tx.send(DownloadEvent::ChunkProgress {
        task_id: task_id.to_string(),
        chunk_index: chunk.index,
        downloaded,
    })
    .await
    .ok();
    Ok(())
}

// ═══════════════════════════════════════════
//  MERGE + HELPERS
// ═══════════════════════════════════════════

async fn merge_chunks(output_path: &Path, chunks: &[ChunkInfo]) -> Result<()> {
    // Verifikasi SEMUA part utuh sebelum menyentuh apa pun.
    for chunk in chunks {
        let part_path = part_file_path(output_path, chunk.index);
        let size = file_size(&part_path).await;
        if size != chunk.size {
            anyhow::bail!(
                "Part {} ukurannya {} byte, seharusnya {} — merge dibatalkan",
                chunk.index,
                size,
                chunk.size
            );
        }
    }

    // Gabung ke file SEMENTARA, rename di akhir. Versi lama menulis
    // langsung ke nama final dan menghapus tiap part begitu selesai
    // disalin: kegagalan di tengah merge (disk penuh, I/O error)
    // meninggalkan file final yang terpotong DAN part-part awal yang
    // sudah terhapus, jadi retry harus mengunduh ulang dari nol.
    // Sekarang part file hanya dihapus setelah file utuh ter-rename.
    let tmp_path = {
        let mut s = output_path.as_os_str().to_os_string();
        s.push(".merge-tmp");
        PathBuf::from(s)
    };
    let mut output = File::create(&tmp_path).await?;
    for chunk in chunks {
        let part_path = part_file_path(output_path, chunk.index);
        let mut part_file = File::open(&part_path).await?;
        let copied = tokio::io::copy(&mut part_file, &mut output).await?;
        if copied != chunk.size {
            drop(part_file);
            drop(output);
            let _ = tokio::fs::remove_file(&tmp_path).await;
            anyhow::bail!(
                "Part {} tersalin {} dari {} byte — merge dibatalkan",
                chunk.index,
                copied,
                chunk.size
            );
        }
    }
    // fsync file + direktori sebelum part dihapus. Tanpa ini, mati listrik
    // sesaat setelah rename bisa meninggalkan file final 0 byte DAN part file
    // yang sudah terhapus — unduhan harus diulang dari nol.
    sync_file(&mut output).await?;
    drop(output);
    tokio::fs::rename(&tmp_path, output_path).await?;
    sync_dir(output_path).await;
    for chunk in chunks {
        let part_path = part_file_path(output_path, chunk.index);
        tokio::fs::remove_file(&part_path).await.ok();
    }
    Ok(())
}

pub fn part_file_path(output_path: &Path, index: usize) -> PathBuf {
    let mut s = output_path.as_os_str().to_os_string();
    s.push(format!(".part.{}", index));
    PathBuf::from(s)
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

// ═══════════════════════════════════════════
//  KLASIFIKASI ERROR UNTUK RETRY
// ═══════════════════════════════════════════

/// Error yang layak dicoba lagi otomatis: jaringan putus di tengah stream,
/// atau server yang sedang sibuk.
///
/// Dibungkus jadi tipe sendiri — bukan dicocokkan dari teks pesan — supaya
/// keputusan retry tidak diam-diam rusak saat wording error diubah.
#[derive(Debug)]
struct TransientError(String);

impl std::fmt::Display for TransientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TransientError {}

fn transient(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(TransientError(message.into()))
}

/// Apakah kegagalan ini sementara, sehingga layak di-retry otomatis?
///
/// Dipakai `app.rs` untuk memutuskan retry unduhan. Retry selalu melanjutkan
/// dari part file yang ada di disk, jadi tidak ada byte yang diunduh ulang.
pub fn is_transient_error(err: &anyhow::Error) -> bool {
    if err.downcast_ref::<TransientError>().is_some() {
        return true;
    }
    // Kegagalan jaringan dari reqwest sering terbungkus `.context(...)`,
    // jadi periksa error-nya sendiri dan akar penyebabnya.
    if let Some(reqwest_err) = err.downcast_ref::<reqwest::Error>() {
        return is_transient_reqwest(reqwest_err);
    }
    match err.root_cause().downcast_ref::<reqwest::Error>() {
        Some(reqwest_err) => is_transient_reqwest(reqwest_err),
        None => false,
    }
}

fn is_transient_reqwest(err: &reqwest::Error) -> bool {
    err.is_connect() || err.is_timeout() || err.is_body()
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
    referer: Option<&str>,
    cookie: Option<&Cookie>,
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
    if let Some(cookie) = cookie.filter(|value| !value.applies_to(&resolved_url)) {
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
        referer: referer
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        cookie: cookie.cloned(),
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
        parse_content_range_total, parse_unsatisfied_content_range, refill_and_spend,
        sanitize_filename, supports_ranges, transient, Cookie, FileInfo, FilenameHint, RateLimiter,
        BURST_SECS,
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
}
