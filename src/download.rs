use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use reqwest::{Client, Response, StatusCode};
use std::error::Error as StdError;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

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
    Completed { task_id: String, downloaded: u64 },
    Paused { task_id: String },
    Error { task_id: String, msg: String },
}

/// A shared token-bucket-like limiter. The same instance can be passed to all
/// download workers so the configured rate is an aggregate limit, not a
/// per-chunk multiplier.
pub struct BandwidthLimiter {
    limit_bps: u64,
    next_slot: Mutex<Instant>,
}

impl BandwidthLimiter {
    pub fn new(limit_bps: u64) -> Self {
        Self {
            limit_bps,
            next_slot: Mutex::new(Instant::now()),
        }
    }

    async fn consume(&self, bytes: u64) {
        if self.limit_bps == 0 || bytes == 0 {
            return;
        }

        let now = Instant::now();
        let duration = Duration::from_secs_f64(
            (bytes as f64 / self.limit_bps as f64).clamp(0.0, 86_400.0),
        );
        let scheduled_at = {
            let mut next_slot = self.next_slot.lock().await;
            let scheduled_at = (*next_slot).max(now);
            *next_slot = scheduled_at + duration;
            scheduled_at
        };

        if scheduled_at > now {
            tokio::time::sleep_until(tokio::time::Instant::from_std(scheduled_at)).await;
        }
    }
}

#[derive(Debug)]
struct RangeUnsupported;

impl fmt::Display for RangeUnsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("server did not honor the requested byte range")
    }
}

impl StdError for RangeUnsupported {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ContentRange {
    start: u64,
    end: u64,
    total: Option<u64>,
}

pub struct Downloader {
    client: Client,
    num_chunks: usize,
    bandwidth_limiter: Arc<BandwidthLimiter>,
}

impl Downloader {
    pub fn new(
        num_chunks: usize,
        bandwidth_limiter: Arc<BandwidthLimiter>,
        user_agent: &str,
    ) -> Result<Self> {
        let client = Client::builder()
            .user_agent(user_agent)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(20)
            .build()
            .context("Gagal membuat HTTP client")?;
        Ok(Self {
            client,
            num_chunks: num_chunks.max(1),
            bandwidth_limiter,
        })
    }

    pub async fn probe(&self, url: &str) -> Result<FileInfo> {
        let parsed = url::Url::parse(url).context("URL tidak valid")?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            anyhow::bail!("URL harus menggunakan HTTP atau HTTPS");
        }

        let mut fallback_name = extract_filename(url);
        for attempt in 0..3 {
            match self.client.head(url).send().await {
                Ok(response) if response.status().is_success() => {
                    fallback_name = extract_from_disposition(&response)
                        .unwrap_or_else(|| fallback_name.clone());
                    let total_size = get_content_length(&response);
                    if total_size > 0 {
                        return Ok(FileInfo {
                            url: url.to_string(),
                            filename: fallback_name,
                            total_size,
                            accept_ranges: check_accept_ranges(&response),
                        });
                    }
                    // Some servers omit Content-Length on HEAD. A one-byte
                    // range request below can still reveal the complete size.
                    break;
                }
                Ok(_) => break,
                Err(_) if attempt < 2 => {
                    tokio::time::sleep(Duration::from_secs(attempt as u64 + 1)).await;
                }
                Err(_) => break,
            }
        }

        self.probe_via_get(url, &fallback_name).await
    }

    async fn probe_via_get(&self, url: &str, fallback_name: &str) -> Result<FileInfo> {
        let response = self
            .client
            .get(url)
            .header(RANGE, "bytes=0-0")
            .send()
            .await
            .map_err(|error| {
                let message = error.to_string();
                if message.to_lowercase().contains("dns") {
                    anyhow::anyhow!("DNS gagal: cek koneksi internet")
                } else {
                    anyhow::anyhow!("Probe gagal: {message}")
                }
            })?;

        let filename = extract_from_disposition(&response)
            .unwrap_or_else(|| fallback_name.to_string());

        if response.status() == StatusCode::PARTIAL_CONTENT {
            let range = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range)
                .filter(|range| range.start == 0 && range.end == 0)
                .context("Server mengirim Content-Range yang tidak valid saat probe")?;
            return Ok(FileInfo {
                url: url.to_string(),
                filename,
                total_size: range.total.unwrap_or(0),
                accept_ranges: true,
            });
        }

        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            if let Some(total_size) = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_unsatisfied_content_range)
            {
                if total_size == 0 {
                    return Ok(FileInfo {
                        url: url.to_string(),
                        filename,
                        total_size,
                        accept_ranges: true,
                    });
                }
            }
        }

        if !response.status().is_success() {
            anyhow::bail!("HTTP {} saat memeriksa URL", response.status());
        }

        Ok(FileInfo {
            url: url.to_string(),
            filename,
            total_size: get_content_length(&response),
            accept_ranges: check_accept_ranges(&response),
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
        tokio::fs::create_dir_all(output_dir).await?;
        let filename = sanitize_filename(&info.filename);
        let output_path = output_dir.join(filename);
        let tid = task_id.to_string();

        // Recover the small crash window where the final file was committed
        // but the completion event/database update did not run yet. Never
        // overwrite an unrelated file silently.
        match tokio::fs::metadata(&output_path).await {
            Ok(metadata) if metadata.is_file() => {
                let size = metadata.len();
                if info.total_size == 0 || size == info.total_size {
                    let _ = cleanup_partial_files(&output_path).await;
                    tx.send(DownloadEvent::Completed { task_id: tid, downloaded: size })
                        .await
                        .ok();
                    return Ok(());
                }
                anyhow::bail!(
                    "File tujuan sudah ada dengan ukuran berbeda: {}",
                    output_path.display()
                );
            }
            Ok(_) => anyhow::bail!("Path tujuan bukan file: {}", output_path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let _ = tokio::fs::remove_file(merge_file_path(&output_path)).await;

        if cancel.is_cancelled() {
            tx.send(DownloadEvent::Paused { task_id: tid }).await.ok();
            return Ok(());
        }

        if !info.accept_ranges || info.total_size == 0 || info.total_size < 1_048_576 {
            tx.send(DownloadEvent::Started { task_id: tid.clone(), num_chunks: 1 })
                .await
                .ok();
            return self
                .download_single(info, &output_path, &tid, tx, cancel)
                .await;
        }

        let size_as_usize = usize::try_from(info.total_size).unwrap_or(usize::MAX);
        let num_chunks = self.num_chunks.min(size_as_usize).max(1);
        tx.send(DownloadEvent::Started {
            task_id: tid.clone(),
            num_chunks,
        })
        .await
        .ok();

        match self
            .download_chunked(info, &output_path, num_chunks, &tid, tx.clone(), cancel.clone())
            .await
        {
            Ok(()) => Ok(()),
            Err(error) if error.downcast_ref::<RangeUnsupported>().is_some() => {
                // A few servers advertise ranges but ignore them. Reuse the
                // first range (which starts at byte zero) if possible, discard
                // the other ranges, and safely fall back to one connection.
                for index in 1..num_chunks {
                    let _ = tokio::fs::remove_file(part_file_path(&output_path, index)).await;
                }
                tx.send(DownloadEvent::Started {
                    task_id: tid.clone(),
                    num_chunks: 1,
                })
                .await
                .ok();
                self.download_single(info, &output_path, &tid, tx, cancel).await
            }
            Err(error) => Err(error),
        }
    }

    async fn download_single(
        &self,
        info: &FileInfo,
        output_path: &Path,
        task_id: &str,
        tx: mpsc::Sender<DownloadEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let part_path = part_file_path(output_path, 0);
        // Without range support the body can only be fetched from byte zero, so
        // any existing partial data is discarded below (File::create) and must
        // not be reported as progress.
        let mut existing = if info.accept_ranges {
            file_size(&part_path).await
        } else {
            0
        };

        if info.total_size > 0 && existing > info.total_size {
            truncate_file(&part_path).await?;
            existing = 0;
        }
        if existing > 0 {
            tx.send(DownloadEvent::ChunkProgress {
                task_id: task_id.to_string(),
                chunk_index: 0,
                downloaded: existing,
            })
            .await
            .ok();
        }
        if info.total_size > 0 && existing == info.total_size {
            promote_file(&part_path, output_path).await?;
            let _ = cleanup_partial_files(output_path).await;
            tx.send(DownloadEvent::Completed {
                task_id: task_id.to_string(),
                downloaded: existing,
            })
            .await
            .ok();
            return Ok(());
        }

        let mut resumed = false;
        let mut range_total = None;
        let response = if existing > 0 && info.accept_ranges {
            let ranged = match send_cancellable(
                self.client
                    .get(&info.url)
                    .header(RANGE, format!("bytes={existing}-")),
                &cancel,
            )
            .await?
            {
                Some(response) => response,
                None => {
                    tx.send(DownloadEvent::Paused { task_id: task_id.to_string() })
                        .await
                        .ok();
                    return Ok(());
                }
            };

            if ranged.status() == StatusCode::RANGE_NOT_SATISFIABLE
                && parse_unsatisfied_content_range_header(&ranged) == Some(existing)
            {
                promote_file(&part_path, output_path).await?;
                let _ = cleanup_partial_files(output_path).await;
                tx.send(DownloadEvent::Completed {
                    task_id: task_id.to_string(),
                    downloaded: existing,
                })
                .await
                .ok();
                return Ok(());
            }

            if let Some(content_range) = valid_resume_range(&ranged, existing, info.total_size) {
                resumed = true;
                range_total = content_range.total;
                ranged
            } else {
                drop(ranged);
                match send_cancellable(self.client.get(&info.url), &cancel).await? {
                    Some(response) => response,
                    None => {
                        tx.send(DownloadEvent::Paused { task_id: task_id.to_string() })
                            .await
                            .ok();
                        return Ok(());
                    }
                }
            }
        } else {
            match send_cancellable(self.client.get(&info.url), &cancel).await? {
                Some(response) => response,
                None => {
                    tx.send(DownloadEvent::Paused { task_id: task_id.to_string() })
                        .await
                        .ok();
                    return Ok(());
                }
            }
        };

        if resumed {
            if response.status() != StatusCode::PARTIAL_CONTENT {
                anyhow::bail!("Server mengirim respons range yang tidak valid");
            }
        } else if response.status() != StatusCode::OK {
            anyhow::bail!("HTTP {} saat mengunduh", response.status());
        }

        let expected_size = if info.total_size > 0 {
            info.total_size
        } else if resumed {
            range_total.unwrap_or(0)
        } else {
            get_content_length(&response)
        };
        let mut file = if resumed {
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(&part_path)
                .await?
        } else {
            File::create(&part_path).await?
        };

        let mut stream = response.bytes_stream();
        let mut downloaded = if resumed { existing } else { 0 };
        loop {
            let next = tokio::select! {
                _ = cancel.cancelled() => {
                    file.flush().await?;
                    tx.send(DownloadEvent::Paused { task_id: task_id.to_string() }).await.ok();
                    return Ok(());
                }
                next = stream.next() => next,
            };
            let Some(data) = next else { break };
            let data = data?;
            let len = data.len() as u64;
            file.write_all(&data).await?;
            downloaded = downloaded.saturating_add(len);
            if expected_size > 0 && downloaded > expected_size {
                file.flush().await?;
                anyhow::bail!("Server mengirim data melebihi ukuran yang diharapkan");
            }
            tx.send(DownloadEvent::ChunkProgress {
                task_id: task_id.to_string(),
                chunk_index: 0,
                downloaded,
            })
            .await
            .ok();
            let allowed = tokio::select! {
                _ = cancel.cancelled() => false,
                _ = self.bandwidth_limiter.consume(len) => true,
            };
            if !allowed {
                file.flush().await?;
                tx.send(DownloadEvent::Paused { task_id: task_id.to_string() })
                    .await
                    .ok();
                return Ok(());
            }
        }

        if expected_size > 0 && downloaded != expected_size {
            anyhow::bail!(
                "Ukuran unduhan tidak cocok: diterima {downloaded} byte, diharapkan {expected_size} byte"
            );
        }

        file.flush().await?;
        file.sync_all().await?;
        drop(file);
        promote_file(&part_path, output_path).await?;
        let _ = cleanup_partial_files(output_path).await;
        tx.send(DownloadEvent::Completed {
            task_id: task_id.to_string(),
            downloaded,
        })
        .await
        .ok();
        Ok(())
    }

    async fn download_chunked(
        &self,
        info: &FileInfo,
        output_path: &Path,
        num_chunks: usize,
        task_id: &str,
        tx: mpsc::Sender<DownloadEvent>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let chunk_size = info.total_size / num_chunks as u64;
        let chunks: Vec<ChunkInfo> = (0..num_chunks)
            .map(|index| {
                let start = index as u64 * chunk_size;
                let end = if index == num_chunks - 1 {
                    info.total_size - 1
                } else {
                    start + chunk_size - 1
                };
                ChunkInfo {
                    index,
                    start,
                    end,
                    size: end - start + 1,
                }
            })
            .collect();

        let chunk_cancel = cancel.child_token();
        let total_size = info.total_size;
        let mut handles = futures_util::stream::FuturesUnordered::new();
        for chunk in &chunks {
            let client = self.client.clone();
            let url = info.url.clone();
            let chunk = chunk.clone();
            let part_path = part_file_path(output_path, chunk.index);
            let tx = tx.clone();
            let chunk_cancel = chunk_cancel.clone();
            let worker_cancel = chunk_cancel.clone();
            let tid = task_id.to_string();
            let limiter = Arc::clone(&self.bandwidth_limiter);

            handles.push(tokio::spawn(async move {
                tokio::select! {
                    _ = chunk_cancel.cancelled() => Ok(()),
                    _ = tokio::time::sleep(Duration::from_millis(chunk.index as u64 * 100)) => {
                        download_one_chunk(
                            client,
                            &url,
                            &chunk,
                            &part_path,
                            tx,
                            worker_cancel,
                            &tid,
                            limiter,
                            total_size,
                        )
                        .await
                    }
                }
            }));
        }

        let mut first_error = None;
        while let Some(result) = handles.next().await {
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let is_range_unsupported = error.downcast_ref::<RangeUnsupported>().is_some();
                    if first_error.is_none() || is_range_unsupported {
                        first_error = Some(error);
                    }
                    chunk_cancel.cancel();
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(anyhow::anyhow!("Worker chunk gagal: {error}"));
                    }
                    chunk_cancel.cancel();
                }
            }
        }

        if cancel.is_cancelled() {
            tx.send(DownloadEvent::Paused {
                task_id: task_id.to_string(),
            })
            .await
            .ok();
            return Ok(());
        }
        if let Some(error) = first_error {
            return Err(error);
        }

        tx.send(DownloadEvent::Merging {
            task_id: task_id.to_string(),
        })
        .await
        .ok();
        if !merge_chunks(output_path, &chunks, &cancel).await? {
            tx.send(DownloadEvent::Paused {
                task_id: task_id.to_string(),
            })
            .await
            .ok();
            return Ok(());
        }
        let _ = cleanup_partial_files(output_path).await;

        tx.send(DownloadEvent::Completed {
            task_id: task_id.to_string(),
            downloaded: info.total_size,
        })
        .await
        .ok();
        Ok(())
    }
}

async fn send_cancellable(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
) -> Result<Option<Response>> {
    tokio::select! {
        _ = cancel.cancelled() => Ok(None),
        response = request.send() => Ok(Some(response?)),
    }
}

async fn download_one_chunk(
    client: Client,
    url: &str,
    chunk: &ChunkInfo,
    part_path: &Path,
    tx: mpsc::Sender<DownloadEvent>,
    cancel: CancellationToken,
    task_id: &str,
    bandwidth_limiter: Arc<BandwidthLimiter>,
    total_size: u64,
) -> Result<()> {
    let mut existing = file_size(part_path).await;
    if existing > chunk.size {
        truncate_file(part_path).await?;
        existing = 0;
    }

    if existing > 0 {
        tx.send(DownloadEvent::ChunkProgress {
            task_id: task_id.to_string(),
            chunk_index: chunk.index,
            downloaded: existing,
        })
        .await
        .ok();
    }
    if existing == chunk.size {
        return Ok(());
    }

    let actual_start = chunk.start + existing;
    let response = send_cancellable(
        client
            .get(url)
            .header(RANGE, format!("bytes={actual_start}-{}", chunk.end)),
        &cancel,
    )
    .await?
    .ok_or_else(|| anyhow::anyhow!("Download dibatalkan"))
    .with_context(|| format!("Gagal menyambung untuk chunk {}", chunk.index))?;

    if response.status() == StatusCode::OK {
        return Err(anyhow::Error::new(RangeUnsupported));
    }
    if response.status() != StatusCode::PARTIAL_CONTENT {
        anyhow::bail!("Chunk {} menerima HTTP {}", chunk.index, response.status());
    }
    if !valid_content_range(
        &response,
        actual_start,
        Some(chunk.end),
        Some(total_size),
    ) {
        return Err(anyhow::Error::new(RangeUnsupported));
    }

    let mut file = if existing > 0 {
        tokio::fs::OpenOptions::new()
            .append(true)
            .open(part_path)
            .await?
    } else {
        File::create(part_path).await?
    };
    let mut stream = response.bytes_stream();
    let mut downloaded = existing;

    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                file.flush().await?;
                return Ok(());
            }
            next = stream.next() => next,
        };
        let Some(data) = next else { break };
        let data = data?;
        let len = data.len() as u64;
        file.write_all(&data).await?;
        downloaded = downloaded.saturating_add(len);
        if downloaded > chunk.size {
            anyhow::bail!("Chunk {} melebihi ukuran yang diharapkan", chunk.index);
        }
        tx.send(DownloadEvent::ChunkProgress {
            task_id: task_id.to_string(),
            chunk_index: chunk.index,
            downloaded,
        })
        .await
        .ok();
        let allowed = tokio::select! {
            _ = cancel.cancelled() => false,
            _ = bandwidth_limiter.consume(len) => true,
        };
        if !allowed {
            file.flush().await?;
            return Ok(());
        }
    }

    if downloaded != chunk.size {
        anyhow::bail!(
            "Chunk {} tidak lengkap: diterima {downloaded} dari {} byte",
            chunk.index,
            chunk.size
        );
    }

    file.flush().await?;
    file.sync_all().await?;
    Ok(())
}

async fn merge_chunks(
    output_path: &Path,
    chunks: &[ChunkInfo],
    cancel: &CancellationToken,
) -> Result<bool> {
    let temp_path = merge_file_path(output_path);
    let mut output = File::create(&temp_path).await?;

    let merge_result: Result<bool> = async {
        let mut total_written = 0u64;
        for chunk in chunks {
            if cancel.is_cancelled() {
                return Ok(false);
            }
            let part_path = part_file_path(output_path, chunk.index);
            let metadata = tokio::fs::metadata(&part_path)
                .await
                .with_context(|| format!("File chunk {} tidak ditemukan", chunk.index))?;
            if metadata.len() != chunk.size {
                anyhow::bail!(
                    "Ukuran chunk {} tidak valid: {} dari {} byte",
                    chunk.index,
                    metadata.len(),
                    chunk.size
                );
            }

            let mut part_file = File::open(&part_path).await?;
            let copied = tokio::select! {
                _ = cancel.cancelled() => return Ok(false),
                result = tokio::io::copy(&mut part_file, &mut output) => result?,
            };
            if copied != chunk.size {
                anyhow::bail!("Chunk {} berubah saat proses penggabungan", chunk.index);
            }
            total_written = total_written.saturating_add(copied);
        }

        if total_written != chunks.iter().map(|chunk| chunk.size).sum::<u64>() {
            anyhow::bail!("Ukuran file hasil penggabungan tidak valid");
        }
        if cancel.is_cancelled() {
            return Ok(false);
        }
        output.flush().await?;
        output.sync_all().await?;
        Ok(true)
    }
    .await;

    match merge_result {
        Ok(true) => {
            drop(output);
            promote_file(&temp_path, output_path).await?;
            for chunk in chunks {
                let _ = tokio::fs::remove_file(part_file_path(output_path, chunk.index)).await;
            }
            Ok(true)
        }
        Ok(false) => {
            drop(output);
            let _ = tokio::fs::remove_file(&temp_path).await;
            Ok(false)
        }
        Err(error) => {
            drop(output);
            let _ = tokio::fs::remove_file(&temp_path).await;
            Err(error)
        }
    }
}

async fn promote_file(source: &Path, destination: &Path) -> Result<()> {
    // A hard link is atomic and fails if the destination already exists, so a
    // completed download cannot silently replace a user's existing file.
    match tokio::fs::hard_link(source, destination).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            anyhow::bail!("File tujuan sudah ada: {}", destination.display());
        }
        Err(_) => {
            // Some filesystems (FAT/exFAT/NTFS mounts, certain network shares)
            // do not support hard links. Fall back to a rename that still
            // refuses to overwrite an existing file.
            if tokio::fs::try_exists(destination).await.unwrap_or(true) {
                anyhow::bail!("File tujuan sudah ada: {}", destination.display());
            }
            tokio::fs::rename(source, destination)
                .await
                .with_context(|| format!("Tidak dapat menyimpan file ke {}", destination.display()))?;
            return Ok(());
        }
    }
    let _ = tokio::fs::remove_file(source).await;
    Ok(())
}

async fn truncate_file(path: &Path) -> Result<()> {
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .await?;
    file.sync_all().await?;
    Ok(())
}

pub fn part_file_path(output_path: &Path, index: usize) -> PathBuf {
    let mut path = output_path.as_os_str().to_os_string();
    path.push(format!(".part.{index}"));
    PathBuf::from(path)
}

pub fn merge_file_path(output_path: &Path) -> PathBuf {
    let mut path = output_path.as_os_str().to_os_string();
    path.push(".merge.tmp");
    PathBuf::from(path)
}

pub async fn cleanup_partial_files(output_path: &Path) -> Result<()> {
    let parent = output_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let Some(filename) = output_path.file_name().and_then(|name| name.to_str()) else {
        anyhow::bail!("Nama file output tidak valid");
    };
    let prefix = format!("{filename}.part.");
    let mut entries = tokio::fs::read_dir(parent).await?;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        if name
            .to_str()
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|suffix| suffix.parse::<usize>().ok())
            .is_some()
        {
            let _ = tokio::fs::remove_file(entry.path()).await;
        }
    }
    let _ = tokio::fs::remove_file(merge_file_path(output_path)).await;
    Ok(())
}

pub async fn file_size(path: &Path) -> u64 {
    tokio::fs::metadata(path)
        .await
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn valid_resume_range(response: &Response, requested_start: u64, known_total: u64) -> Option<ContentRange> {
    let expected_end = (known_total > 0).then_some(known_total - 1);
    let expected_total = (known_total > 0).then_some(known_total);
    let header = response
        .headers()
        .get(CONTENT_RANGE)?
        .to_str()
        .ok()?;
    let range = parse_content_range(header)?;

    (response.status() == StatusCode::PARTIAL_CONTENT
        && range.start == requested_start
        && expected_end.map_or(true, |end| range.end == end)
        && expected_total.map_or(true, |total| range.total == Some(total)))
    .then_some(range)
}

fn valid_content_range(
    response: &Response,
    expected_start: u64,
    expected_end: Option<u64>,
    expected_total: Option<u64>,
) -> bool {
    let Some(range) = response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_content_range)
    else {
        return false;
    };

    response.status() == StatusCode::PARTIAL_CONTENT
        && range.start == expected_start
        && expected_end.map_or(true, |end| range.end == end)
        && expected_total.map_or(true, |total| range.total == Some(total))
}

fn parse_content_range(value: &str) -> Option<ContentRange> {
    let value = value.trim();
    let range = value
        .get(..6)?
        .eq_ignore_ascii_case("bytes ")
        .then(|| &value[6..])?;
    let (range, total) = range.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.parse().ok()?;
    let end = end.parse().ok()?;
    if end < start {
        return None;
    }
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse().ok()?)
    };
    if total.is_some_and(|total| end >= total) {
        return None;
    }
    Some(ContentRange { start, end, total })
}

fn parse_unsatisfied_content_range(value: &str) -> Option<u64> {
    let value = value.trim();
    if !value.get(..8)?.eq_ignore_ascii_case("bytes */") {
        return None;
    }
    value[8..].parse().ok()
}

fn parse_unsatisfied_content_range_header(response: &Response) -> Option<u64> {
    response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_unsatisfied_content_range)
}

fn get_content_length(response: &Response) -> u64 {
    response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

fn check_accept_ranges(response: &Response) -> bool {
    response
        .headers()
        .get("accept-ranges")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(',').any(|item| item.trim().eq_ignore_ascii_case("bytes")))
        .unwrap_or(false)
}

fn extract_from_disposition(response: &Response) -> Option<String> {
    let header = response
        .headers()
        .get("content-disposition")?
        .to_str()
        .ok()?;

    for part in header.split(';').skip(1) {
        let Some((key, value)) = part.trim().split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim().trim_matches('"');
        if key.eq_ignore_ascii_case("filename*") {
            let encoded = value.split_once("''").map(|(_, value)| value).unwrap_or(value);
            let decoded = percent_decode_utf8(encoded);
            if !decoded.is_empty() {
                return Some(sanitize_filename(&decoded));
            }
        }
    }

    for part in header.split(';').skip(1) {
        let Some((key, value)) = part.trim().split_once('=') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case("filename") {
            let name = value.trim().trim_matches('"');
            if !name.is_empty() {
                return Some(sanitize_filename(name));
            }
        }
    }
    None
}

fn extract_filename(url: &str) -> String {
    let parsed = match url::Url::parse(url) {
        Ok(url) => url,
        Err(_) => return "download".to_string(),
    };

    for key in ["f", "filename", "name", "file", "fn", "title"] {
        if let Some((_, value)) = parsed.query_pairs().find(|(name, _)| name == key) {
            if !value.is_empty() {
                return sanitize_filename(&value);
            }
        }
    }

    if let Some(segment) = parsed.path_segments().and_then(|segments| segments.last()) {
        if !segment.is_empty() {
            return sanitize_filename(&percent_decode_utf8(segment));
        }
    }
    "download".to_string()
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|character| {
            let character = *character;
            !character.is_control()
                && !matches!(character, '/' | '\\' | '\0' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "download".to_string()
    } else {
        cleaned.to_string()
    }
}

fn percent_decode_utf8(input: &str) -> String {
    fn hex_value(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[index + 1]), hex_value(bytes[index + 2])) {
                decoded.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_range() {
        assert_eq!(
            parse_content_range("bytes 10-19/100"),
            Some(ContentRange {
                start: 10,
                end: 19,
                total: Some(100),
            })
        );
        assert_eq!(parse_content_range("bytes 19-10/100"), None);
        assert_eq!(parse_content_range("items 0-1/10"), None);
    }

    #[test]
    fn decodes_utf8_filename_and_keeps_plus_sign() {
        assert_eq!(percent_decode_utf8("hello%20%E4%B8%96%E7%95%8C+file"), "hello 世界+file");
        assert_eq!(sanitize_filename("../unsafe\\name?.zip"), "..unsafename.zip");
    }

    #[test]
    fn parses_zero_length_unsatisfied_range() {
        assert_eq!(parse_unsatisfied_content_range("bytes */0"), Some(0));
        assert_eq!(parse_unsatisfied_content_range("bytes */abc"), None);
    }
}
