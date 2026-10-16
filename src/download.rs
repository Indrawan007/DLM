use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::Client;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Mutex};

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
    Started {
        info: FileInfo,
        num_chunks: usize,
    },
    ChunkProgress {
        chunk_index: usize,
        downloaded: u64,
    },
    Merging,
    Completed,
    Error(String),
}

// ═══════════════════════════════════════════
//  DOWNLOADER
// ═══════════════════════════════════════════

pub struct Downloader {
    client: Client,
    num_chunks: usize,
}

impl Downloader {
    pub fn new(num_chunks: usize) -> Result<Self> {
        let client = Client::builder()
            .user_agent("dlm/0.2")
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(600))
            // ↑ Penting: izinkan banyak koneksi ke host yang sama
            .pool_max_idle_per_host(20)
            .build()
            .context("Gagal membuat HTTP client")?;
        Ok(Self {
            client,
            num_chunks,
        })
    }

    // ── Probe ──

    pub async fn probe(&self, url: &str) -> Result<FileInfo> {
        let filename = extract_filename(url);

        // Coba HEAD dulu
        match self.client.head(url).send().await {
            Ok(resp) if resp.status().is_success() => {
                let total_size = get_content_length(&resp);
                let accept_ranges = check_accept_ranges(&resp);
                return Ok(FileInfo {
                    url: url.to_string(),
                    filename,
                    total_size,
                    accept_ranges,
                });
            }
            _ => {}
        }

        // Fallback: GET probe
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| {
                if e.to_string().contains("dns") {
                    anyhow::anyhow!("DNS gagal: cek koneksi internet")
                } else {
                    anyhow::anyhow!("Probe gagal: {}", e)
                }
            })?;

        if !resp.status().is_success() {
            anyhow::bail!("HTTP {}", resp.status());
        }

        let total_size = get_content_length(&resp);
        let accept_ranges = check_accept_ranges(&resp);

        Ok(FileInfo {
            url: url.to_string(),
            filename,
            total_size,
            accept_ranges,
        })
    }

    // ── Download Dispatcher ──

    pub async fn download(
        &self,
        info: &FileInfo,
        output_dir: &Path,
        tx: mpsc::Sender<DownloadEvent>,
    ) -> Result<()> {
        let output_path = output_dir.join(&info.filename);

        // Single connection jika tidak bisa chunking
        if !info.accept_ranges || info.total_size == 0 || info.total_size < 1_048_576 {
            tx.send(DownloadEvent::Started {
                info: info.clone(),
                num_chunks: 1,
            })
            .await
            .ok();
            return self.download_single(info, &output_path, tx).await;
        }

        // Multi-chunk
        let num_chunks = self.num_chunks.min(info.total_size as usize).max(1);
        tx.send(DownloadEvent::Started {
            info: info.clone(),
            num_chunks,
        })
        .await
        .ok();
        self.download_chunked(info, &output_path, num_chunks, tx)
            .await
    }

    // ── Single Connection ──

    async fn download_single(
        &self,
        info: &FileInfo,
        output_path: &Path,
        tx: mpsc::Sender<DownloadEvent>,
    ) -> Result<()> {
        let resp = self.client.get(&info.url).send().await?;
        if !resp.status().is_success() {
            anyhow::bail!("HTTP {}", resp.status());
        }

        let mut file = File::create(output_path).await?;
        let mut stream = resp.bytes_stream();
        let mut downloaded: u64 = 0;

        while let Some(chunk) = stream.next().await {
            let data = chunk?;
            file.write_all(&data).await?;
            downloaded += data.len() as u64;
            tx.send(DownloadEvent::ChunkProgress {
                chunk_index: 0,
                downloaded,
            })
            .await
            .ok();
        }

        file.flush().await?;
        tx.send(DownloadEvent::Completed).await.ok();
        Ok(())
    }

    // ── Multi-Chunk Download ──

    async fn download_chunked(
        &self,
        info: &FileInfo,
        output_path: &Path,
        num_chunks: usize,
        tx: mpsc::Sender<DownloadEvent>,
    ) -> Result<()> {
        let total_size = info.total_size;
        let chunk_size = total_size / num_chunks as u64;

        let chunks: Vec<ChunkInfo> = (0..num_chunks)
            .map(|i| {
                let start = i as u64 * chunk_size;
                let end = if i == num_chunks - 1 {
                    total_size - 1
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
            .collect();

        let progress: Arc<Mutex<Vec<u64>>> =
            Arc::new(Mutex::new(vec![0u64; num_chunks]));

        let mut handles = Vec::new();

        for chunk in &chunks {
            let client = self.client.clone();
            let url = info.url.clone();
            let chunk = chunk.clone();
            let part_path = part_file_path(output_path, chunk.index);
            let tx = tx.clone();
            let progress = Arc::clone(&progress);

            let handle = tokio::spawn(async move {
                // ★ STAGGER: delay antar chunk agar tidak burst
                tokio::time::sleep(std::time::Duration::from_millis(
                    (chunk.index as u64) * 150,
                ))
                .await;

                // ★ RETRY: coba 3x jika gagal
                download_chunk_with_retry(
                    client, &url, &chunk, &part_path, progress, tx, 3,
                )
                .await
            });
            handles.push(handle);
        }

        // Tunggu semua chunk
        for (i, handle) in handles.into_iter().enumerate() {
            match handle.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    let msg = format!("Chunk {} gagal setelah retry: {:#}", i, e);
                    tx.send(DownloadEvent::Error(msg.clone())).await.ok();
                    anyhow::bail!(msg);
                }
                Err(e) => {
                    let msg = format!("Chunk {} panic: {}", i, e);
                    tx.send(DownloadEvent::Error(msg.clone())).await.ok();
                    anyhow::bail!(msg);
                }
            }
        }

        // Merge
        tx.send(DownloadEvent::Merging).await.ok();
        merge_chunks(output_path, &chunks).await?;
        tx.send(DownloadEvent::Completed).await.ok();
        Ok(())
    }
}

// ═══════════════════════════════════════════
//  CHUNK WORKER + RETRY
// ═══════════════════════════════════════════

async fn download_chunk_with_retry(
    client: Client,
    url: &str,
    chunk: &ChunkInfo,
    part_path: &Path,
    progress: Arc<Mutex<Vec<u64>>>,
    tx: mpsc::Sender<DownloadEvent>,
    max_retries: u32,
) -> Result<()> {
    let mut last_error = String::new();

    for attempt in 0..=max_retries {
        if attempt > 0 {
            // Exponential backoff: 1s, 2s, 4s
            let delay = std::time::Duration::from_secs(1 << (attempt - 1));
            eprintln!(
                "  ↻ Chunk {} retry {}/{} (tunggu {}s)...",
                chunk.index,
                attempt,
                max_retries,
                delay.as_secs()
            );
            tokio::time::sleep(delay).await;
        }

        match download_one_chunk(
            client.clone(),
            url,
            chunk,
            part_path,
            Arc::clone(&progress),
            tx.clone(),
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_error = format!("{:#}", e);
                eprintln!(
                    "  ⚠ Chunk {} attempt {} gagal: {}",
                    chunk.index,
                    attempt + 1,
                    last_error
                );
            }
        }
    }

    anyhow::bail!("{}", last_error)
}

async fn download_one_chunk(
    client: Client,
    url: &str,
    chunk: &ChunkInfo,
    part_path: &Path,
    progress: Arc<Mutex<Vec<u64>>>,
    tx: mpsc::Sender<DownloadEvent>,
) -> Result<()> {
    let resp = client
        .get(url)
        .header("Range", format!("bytes={}-{}", chunk.start, chunk.end))
        .send()
        .await
        .with_context(|| format!("Chunk {} connect", chunk.index))?;

    let status = resp.status();
    if status != 206 && !status.is_success() {
        anyhow::bail!("Chunk {} HTTP {}", chunk.index, status);
    }

    let mut file = File::create(part_path)
        .await
        .with_context(|| format!("Buat file {}", part_path.display()))?;

    let mut stream = resp.bytes_stream();
    let mut downloaded: u64 = 0;

    while let Some(data_result) = stream.next().await {
        let data = data_result
            .with_context(|| format!("Chunk {} read", chunk.index))?;
        file.write_all(&data)
            .await
            .with_context(|| format!("Chunk {} write", chunk.index))?;

        downloaded += data.len() as u64;

        {
            let mut p = progress.lock().await;
            p[chunk.index] = downloaded;
        }

        tx.send(DownloadEvent::ChunkProgress {
            chunk_index: chunk.index,
            downloaded,
        })
        .await
        .ok();
    }

    file.flush().await?;

    {
        let mut p = progress.lock().await;
        p[chunk.index] = chunk.size;
    }
    tx.send(DownloadEvent::ChunkProgress {
        chunk_index: chunk.index,
        downloaded: chunk.size,
    })
    .await
    .ok();

    Ok(())
}

// ═══════════════════════════════════════════
//  MERGE
// ═══════════════════════════════════════════

async fn merge_chunks(output_path: &Path, chunks: &[ChunkInfo]) -> Result<()> {
    let mut output = File::create(output_path)
        .await
        .context("Gagal buat file final")?;

    for chunk in chunks {
        let part_path = part_file_path(output_path, chunk.index);
        let mut part_file = File::open(&part_path)
            .await
            .with_context(|| format!("Buka {}", part_path.display()))?;

        tokio::io::copy(&mut part_file, &mut output)
            .await
            .with_context(|| format!("Copy chunk {}", chunk.index))?;

        drop(part_file);
        tokio::fs::remove_file(&part_path).await.ok();
    }

    output.flush().await?;
    Ok(())
}

// ═══════════════════════════════════════════
//  HELPERS
// ═══════════════════════════════════════════

fn part_file_path(output_path: &Path, index: usize) -> PathBuf {
    let mut s = output_path.as_os_str().to_os_string();
    s.push(format!(".part.{}", index));
    PathBuf::from(s)
}

fn get_content_length(resp: &reqwest::Response) -> u64 {
    resp.headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn check_accept_ranges(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get("accept-ranges")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == "bytes")
        .unwrap_or(false)
}

fn extract_filename(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|segs| segs.last())
                .map(|s| s.to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "download".to_string())
}
