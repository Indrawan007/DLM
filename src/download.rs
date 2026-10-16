use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::Client;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

// ═══════════════════════════════════════════
//  DATA TYPES
// ═══════════════════════════════════════════

#[derive(Debug, Clone)]
pub struct FileInfo {
    pub url: String,
    pub filename: String,
    pub total_size: u64,
    pub accept_ranges: bool,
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
    Probed { task_id: String, info: FileInfo },
    ProbeFailed { task_id: String, error: String },
    Started { task_id: String, num_chunks: usize },
    ChunkProgress { task_id: String, chunk_index: usize, downloaded: u64 },
    Merging { task_id: String },
    Completed { task_id: String },
    Paused { task_id: String },
    Error { task_id: String, msg: String },
}

// ═══════════════════════════════════════════
//  DOWNLOADER
// ═══════════════════════════════════════════

pub struct Downloader {
    client: Client,
    num_chunks: usize,
    speed_limit_bps: u64, // 0 = unlimited
}

impl Downloader {
    pub fn new(num_chunks: usize, speed_limit_bps: u64, user_agent: &str) -> Result<Self> {
        let client = Client::builder()
            .user_agent(user_agent)
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(600))
            .pool_max_idle_per_host(20)
            .build()
            .context("Gagal membuat HTTP client")?;
        Ok(Self {
            client,
            num_chunks,
            speed_limit_bps,
        })
    }

    // ── Probe ──

    pub async fn probe(&self, url: &str) -> Result<FileInfo> {
        let fallback_name = extract_filename(url);

        for attempt in 1..=3 {
            match self.client.head(url).send().await {
                Ok(resp) if resp.status().is_success() => {
                    // ★ Content-Disposition > query param > path
                    let filename = extract_from_disposition(&resp)
                        .unwrap_or_else(|| fallback_name.clone());
                    return Ok(FileInfo {
                        url: url.to_string(),
                        filename,
                        total_size: get_content_length(&resp),
                        accept_ranges: check_accept_ranges(&resp),
                    });
                }
                Ok(_) => return self.probe_via_get(url, &fallback_name).await,
                Err(_) if attempt < 3 => {
                    tokio::time::sleep(std::time::Duration::from_secs(attempt)).await;
                }
                Err(_) => return self.probe_via_get(url, &fallback_name).await,
            }
        }
        anyhow::bail!("Probe gagal")
    }

    async fn probe_via_get(&self, url: &str, fallback_name: &str) -> Result<FileInfo> {
        let resp = self.client.get(url).send().await.map_err(|e| {
            let m = e.to_string();
            if m.contains("dns") {
                anyhow::anyhow!("DNS gagal: cek koneksi internet")
            } else {
                anyhow::anyhow!("Probe gagal: {}", m)
            }
        })?;

        if !resp.status().is_success() {
            anyhow::bail!("HTTP {}", resp.status());
        }

        // ★ Content-Disposition > query param > path
        let filename = extract_from_disposition(&resp)
            .unwrap_or_else(|| fallback_name.to_string());

        Ok(FileInfo {
            url: url.to_string(),
            filename,
            total_size: get_content_length(&resp),
            accept_ranges: check_accept_ranges(&resp),
        })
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
            tx.send(DownloadEvent::Started { task_id: tid.clone(), num_chunks: 1 })
                .await.ok();
            return self.download_single(info, &output_path, &tid, tx, cancel).await;
        }

        let num_chunks = self.num_chunks.min(info.total_size as usize).max(1);
        tx.send(DownloadEvent::Started { task_id: tid.clone(), num_chunks })
            .await.ok();
        self.download_chunked(info, &output_path, num_chunks, &tid, tx, cancel).await
    }

    // ── Single ──

    async fn download_single(
        &self, info: &FileInfo, output_path: &Path, task_id: &str,
        tx: mpsc::Sender<DownloadEvent>, cancel: CancellationToken,
    ) -> Result<()> {
        let part_path = part_file_path(output_path, 0);
        let existing = file_size(&part_path).await;

        let resp = if existing > 0 && info.accept_ranges {
            self.client.get(&info.url)
                .header("Range", format!("bytes={}-", existing))
                .send().await?
        } else {
            self.client.get(&info.url).send().await?
        };

        if !resp.status().is_success() && resp.status() != 206 {
            anyhow::bail!("HTTP {}", resp.status());
        }

        let mut file = if existing > 0 {
            tokio::fs::OpenOptions::new().append(true).open(&part_path).await?
        } else {
            File::create(&part_path).await?
        };

        let mut stream = resp.bytes_stream();
        let mut downloaded = existing;
        let limit = self.speed_limit_bps;
        let mut window_start = Instant::now();
        let mut window_bytes: u64 = 0;

        while let Some(chunk) = stream.next().await {
            if cancel.is_cancelled() {
                file.flush().await?;
                tx.send(DownloadEvent::Paused { task_id: task_id.to_string() }).await.ok();
                return Ok(());
            }

            let data = chunk?;
            let len = data.len() as u64;
            file.write_all(&data).await?;
            downloaded += len;
            window_bytes += len;

            // ★ Bandwidth limiter
            if limit > 0 {
                throttle(&mut window_start, &mut window_bytes, limit).await;
            }

            tx.send(DownloadEvent::ChunkProgress {
                task_id: task_id.to_string(), chunk_index: 0, downloaded,
            }).await.ok();
        }

        file.flush().await?;
        tokio::fs::rename(&part_path, output_path).await?;
        tx.send(DownloadEvent::Completed { task_id: task_id.to_string() }).await.ok();
        Ok(())
    }

    // ── Chunked ──

    async fn download_chunked(
        &self, info: &FileInfo, output_path: &Path, num_chunks: usize,
        task_id: &str, tx: mpsc::Sender<DownloadEvent>, cancel: CancellationToken,
    ) -> Result<()> {
        let total_size = info.total_size;
        let chunk_size = total_size / num_chunks as u64;

        let chunks: Vec<ChunkInfo> = (0..num_chunks).map(|i| {
            let start = i as u64 * chunk_size;
            let end = if i == num_chunks - 1 { total_size - 1 } else { start + chunk_size - 1 };
            ChunkInfo { index: i, start, end, size: end - start + 1 }
        }).collect();

        let progress: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(vec![0u64; num_chunks]));
        let mut handles = Vec::new();

        // ★ Bandwidth limit per-chunk = total / num_chunks
        let per_chunk_limit = if self.speed_limit_bps > 0 {
            self.speed_limit_bps / num_chunks as u64
        } else {
            0
        };

        for chunk in &chunks {
            let client = self.client.clone();
            let url = info.url.clone();
            let chunk = chunk.clone();
            let part_path = part_file_path(output_path, chunk.index);
            let tx = tx.clone();
            let progress = Arc::clone(&progress);
            let cancel = cancel.clone();
            let tid = task_id.to_string();

            handles.push(tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(chunk.index as u64 * 100)).await;
                download_one_chunk(
                    client, &url, &chunk, &part_path, progress, tx, cancel, &tid, per_chunk_limit,
                ).await
            }));
        }

        let mut was_cancelled = false;
        for (i, handle) in handles.into_iter().enumerate() {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    if cancel.is_cancelled() { was_cancelled = true; }
                    else {
                        tx.send(DownloadEvent::Error {
                            task_id: task_id.to_string(),
                            msg: format!("Chunk {} gagal: {:#}", i, e),
                        }).await.ok();
                        return Err(anyhow::anyhow!("Chunk {} failed", i));
                    }
                }
                Err(_) => was_cancelled = true,
            }
        }

        if was_cancelled || cancel.is_cancelled() {
            tx.send(DownloadEvent::Paused { task_id: task_id.to_string() }).await.ok();
            return Ok(());
        }

        tx.send(DownloadEvent::Merging { task_id: task_id.to_string() }).await.ok();
        merge_chunks(output_path, &chunks).await?;
        tx.send(DownloadEvent::Completed { task_id: task_id.to_string() }).await.ok();
        Ok(())
    }
}

// ═══════════════════════════════════════════
//  ★ BANDWIDTH THROTTLE
// ═══════════════════════════════════════════

/// Simple window-based rate limiter.
/// Jika bytes dalam window melebihi limit, sleep sisa waktu window.
async fn throttle(window_start: &mut Instant, window_bytes: &mut u64, limit_bps: u64) {
    if limit_bps == 0 {
        return;
    }

    let window_secs = 0.5; // 500ms window
    let max_bytes_per_window = (limit_bps as f64 * window_secs) as u64;

    if *window_bytes >= max_bytes_per_window {
        let elapsed = window_start.elapsed().as_secs_f64();
        let expected = *window_bytes as f64 / limit_bps as f64;
        if expected > elapsed {
            let sleep_dur = std::time::Duration::from_secs_f64(expected - elapsed);
            tokio::time::sleep(sleep_dur).await;
        }
        *window_start = Instant::now();
        *window_bytes = 0;
    } else if window_start.elapsed().as_secs_f64() >= window_secs {
        *window_start = Instant::now();
        *window_bytes = 0;
    }
}

// ═══════════════════════════════════════════
//  CHUNK WORKER
// ═══════════════════════════════════════════

async fn download_one_chunk(
    client: Client, url: &str, chunk: &ChunkInfo, part_path: &Path,
    progress: Arc<Mutex<Vec<u64>>>, tx: mpsc::Sender<DownloadEvent>,
    cancel: CancellationToken, task_id: &str, speed_limit_bps: u64,
) -> Result<()> {
    let existing = file_size(part_path).await;
    let actual_start = chunk.start + existing;

    if actual_start > chunk.end {
        let mut p = progress.lock().await;
        p[chunk.index] = chunk.size;
        tx.send(DownloadEvent::ChunkProgress {
            task_id: task_id.to_string(), chunk_index: chunk.index, downloaded: chunk.size,
        }).await.ok();
        return Ok(());
    }

    let resp = client.get(url)
        .header("Range", format!("bytes={}-{}", actual_start, chunk.end))
        .send().await
        .with_context(|| format!("Chunk {} connect", chunk.index))?;

    if resp.status() != 206 && !resp.status().is_success() {
        anyhow::bail!("Chunk {} HTTP {}", chunk.index, resp.status());
    }

    let mut file = if existing > 0 {
        tokio::fs::OpenOptions::new().append(true).open(part_path).await?
    } else {
        File::create(part_path).await?
    };

    let mut stream = resp.bytes_stream();
    let mut downloaded = existing;
    let mut window_start = Instant::now();
    let mut window_bytes: u64 = 0;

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
        window_bytes += len;

        // ★ Bandwidth limiter per-chunk
        if speed_limit_bps > 0 {
            throttle(&mut window_start, &mut window_bytes, speed_limit_bps).await;
        }

        {
            let mut p = progress.lock().await;
            p[chunk.index] = downloaded;
        }

        tx.send(DownloadEvent::ChunkProgress {
            task_id: task_id.to_string(), chunk_index: chunk.index, downloaded,
        }).await.ok();
    }

    file.flush().await?;
    {
        let mut p = progress.lock().await;
        p[chunk.index] = chunk.size;
    }
    tx.send(DownloadEvent::ChunkProgress {
        task_id: task_id.to_string(), chunk_index: chunk.index, downloaded: chunk.size,
    }).await.ok();
    Ok(())
}

// ═══════════════════════════════════════════
//  MERGE + HELPERS
// ═══════════════════════════════════════════

async fn merge_chunks(output_path: &Path, chunks: &[ChunkInfo]) -> Result<()> {
    let mut output = File::create(output_path).await?;
    for chunk in chunks {
        let part_path = part_file_path(output_path, chunk.index);
        let mut part_file = File::open(&part_path).await?;
        tokio::io::copy(&mut part_file, &mut output).await?;
        drop(part_file);
        tokio::fs::remove_file(&part_path).await.ok();
    }
    output.flush().await?;
    Ok(())
}

pub fn part_file_path(output_path: &Path, index: usize) -> PathBuf {
    let mut s = output_path.as_os_str().to_os_string();
    s.push(format!(".part.{}", index));
    PathBuf::from(s)
}

pub async fn file_size(path: &Path) -> u64 {
    tokio::fs::metadata(path).await.map(|m| m.len()).unwrap_or(0)
}

fn get_content_length(resp: &reqwest::Response) -> u64 {
    resp.headers().get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn check_accept_ranges(resp: &reqwest::Response) -> bool {
    resp.headers().get("accept-ranges")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "bytes")
        .unwrap_or(false)
}

/// Parse nama file dari header Content-Disposition
/// Format: attachment; filename="QuanxiH.zip"
///         attachment; filename*=UTF-8''QuanxiH.zip
fn extract_from_disposition(resp: &reqwest::Response) -> Option<String> {
    let header = resp.headers().get("content-disposition")?.to_str().ok()?;

    // Coba filename*= dulu (RFC 5987, support UTF-8)
    if let Some(pos) = header.find("filename*=") {
        let rest = &header[pos + 10..];
        // Format: UTF-8''NamaFile.zip atau utf-8''NamaFile.zip
        if let Some(pos2) = rest.find("''") {
            let name = rest[pos2 + 2..].trim_matches(|c| c == '"' || c == ' ' || c == ';');
            if !name.is_empty() {
                return Some(sanitize_filename(name));
            }
        }
    }

    // Coba filename="..." atau filename=...
    if let Some(pos) = header.find("filename=") {
        let rest = &header[pos + 9..];
        let name = if rest.starts_with('"') {
            // Quoted: filename="QuanxiH.zip"
            rest[1..].split('"').next().unwrap_or("")
        } else {
            // Unquoted: filename=QuanxiH.zip
            rest.split(|c: char| c == ';' || c == ' ').next().unwrap_or("")
        };
        if !name.is_empty() {
            return Some(sanitize_filename(name));
        }
    }

    None
}

fn extract_filename(url: &str) -> String {
    let parsed = match url::Url::parse(url) {
        Ok(u) => u,
        Err(_) => return "download".to_string(),
    };

    // ★ Prioritas 1: Query parameter (?f=, ?filename=, ?name=, ?file=)
    for key in &["f", "filename", "name", "file", "fn", "title"] {
        if let Some(val) = parsed.query_pairs().find(|(k, _)| k == key) {
            let name = val.1.to_string();
            if !name.is_empty() {
                return sanitize_filename(&name);
            }
        }
    }

    // ★ Prioritas 2: Path segment terakhir
    if let Some(seg) = parsed.path_segments().and_then(|s| s.last()) {
        if !seg.is_empty() {
            return sanitize_filename(seg);
        }
    }

    "download".to_string()
}

/// Hapus karakter yang tidak aman untuk nama file
fn sanitize_filename(name: &str) -> String {
    let name = urlencoding_decode(name);
    let cleaned: String = name
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | '\0' | '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .collect();
    if cleaned.is_empty() {
        "download".to_string()
    } else {
        cleaned
    }
}

/// Decode URL-encoded string (misal: %20 → spasi)
fn urlencoding_decode(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            let hex: String = chars.by_ref().take(2).collect();
            if hex.len() == 2 {
                if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                    result.push(byte as char);
                    continue;
                }
            }
            result.push('%');
            result.push_str(&hex);
        } else if c == '+' {
            result.push(' ');
        } else {
            result.push(c);
        }
    }
    result
}
