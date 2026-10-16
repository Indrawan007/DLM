use anyhow::{Context, Result};
use futures_util::StreamExt;
use reqwest::Client;
use std::path::Path;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

// ─── Data Types ───

#[derive(Debug, Clone)]
pub struct FileInfo {
    pub url: String,
    pub filename: String,
    pub total_size: u64,
}

#[derive(Debug, Clone)]
pub enum DownloadEvent {
    Started(FileInfo),
    Progress {
        downloaded: u64,
        total: u64,
        speed_bps: f64,
    },
    Completed,
    Error(String),
}

// ─── Downloader ───

pub struct Downloader {
    client: Client,
}

impl Downloader {
    pub fn new() -> Result<Self> {
        let client = Client::builder()
            .user_agent("dlm/0.1")
            .connect_timeout(std::time::Duration::from_secs(10))  // ← tambah ini
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .context("Gagal membuat HTTP client")?;
        Ok(Self { client })
    }

    /// Probe: coba HEAD dulu, kalau gagal fallback ambil info dari GET headers
    pub async fn probe(&self, url: &str) -> Result<FileInfo> {
        let filename = extract_filename(url);

        // ── Coba HEAD ──
        match self.client.head(url).send().await {
            Ok(resp) if resp.status().is_success() => {
                let total_size = get_content_length(&resp);
                return Ok(FileInfo {
                    url: url.to_string(),
                    filename,
                    total_size,
                });
            }
            Ok(resp) => {
                // Server merespons tapi bukan 2xx (misal 405 Method Not Allowed)
                eprintln!(
                    "  ⚠ HEAD ditolak ({}), fallback ke GET...",
                    resp.status()
                );
            }
            Err(e) => {
                // Error koneksi / timeout
                eprintln!("  ⚠ HEAD gagal ({}), fallback ke GET...", e);
            }
        }

        // ── Fallback: GET, ambil headers saja (body di-drop) ──
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| {
                let msg = e.to_string();
                if msg.contains("dns") || msg.contains("lookup") {
                    anyhow::anyhow!(
                        "DNS gagal: tidak bisa resolve hostname.\n\
                        Cek koneksi internet atau DNS-mu.\n\
                        Detail: {}",
                        msg
                    )
                } else if msg.contains("Connect") || msg.contains("timeout") {
                    anyhow::anyhow!(
                        "Koneksi timeout.\n\
                        Server tidak merespons dalam 10 detik.\n\
                        Detail: {}",
                        msg
                    )
                } else {
                    anyhow::anyhow!("GET probe gagal: {}", msg)
                }
            })?;

        if !resp.status().is_success() {
            anyhow::bail!("Server merespons dengan status: {}", resp.status());
        }

        let total_size = get_content_length(&resp);

        Ok(FileInfo {
            url: url.to_string(),
            filename,
            total_size,
        })
    }

    /// Download file via GET streaming
    pub async fn download(
        &self,
        info: &FileInfo,
        output_path: &Path,
        tx: mpsc::Sender<DownloadEvent>,
    ) -> Result<()> {
        let resp = self
            .client
            .get(&info.url)
            .send()
            .await
            .context("Gagal mengirim GET request")?;

        if !resp.status().is_success() {
            let msg = format!("HTTP error: {}", resp.status());
            tx.send(DownloadEvent::Error(msg.clone())).await.ok();
            anyhow::bail!(msg);
        }

        // Update total_size dari GET response (bisa lebih akurat dari HEAD)
        let actual_size = get_content_length(&resp);
        if actual_size > 0 && actual_size != info.total_size {
            tx.send(DownloadEvent::Progress {
                downloaded: 0,
                total: actual_size,
                speed_bps: 0.0,
            })
            .await
            .ok();
        }

        let mut file = File::create(output_path)
            .await
            .context("Gagal membuat file output")?;

        let mut stream = resp.bytes_stream();
        let mut downloaded: u64 = 0;
        let mut last_time = std::time::Instant::now();
        let mut bytes_since_last: u64 = 0;

        while let Some(chunk_result) = stream.next().await {
            let chunk = match chunk_result {
                Ok(c) => c,
                Err(e) => {
                    let msg = format!("Error baca data: {}", e);
                    tx.send(DownloadEvent::Error(msg.clone())).await.ok();
                    anyhow::bail!(msg);
                }
            };

            if let Err(e) = file.write_all(&chunk).await {
                let msg = format!("Error tulis file: {}", e);
                tx.send(DownloadEvent::Error(msg.clone())).await.ok();
                anyhow::bail!(msg);
            }

            let len = chunk.len() as u64;
            downloaded += len;
            bytes_since_last += len;

            // Kirim progress setiap ~200ms
            let elapsed = last_time.elapsed();
            if elapsed.as_millis() >= 200 {
                let speed = bytes_since_last as f64 / elapsed.as_secs_f64();
                tx.send(DownloadEvent::Progress {
                    downloaded,
                    total: if actual_size > 0 { actual_size } else { info.total_size },
                    speed_bps: speed,
                })
                .await
                .ok();
                bytes_since_last = 0;
                last_time = std::time::Instant::now();
            }
        }

        file.flush().await?;

        // Progress final
        let final_total = if actual_size > 0 { actual_size } else { info.total_size };
        tx.send(DownloadEvent::Progress {
            downloaded,
            total: final_total,
            speed_bps: 0.0,
        })
        .await
        .ok();

        tx.send(DownloadEvent::Completed).await.ok();
        Ok(())
    }
}

// ─── Helpers ───

fn get_content_length(resp: &reqwest::Response) -> u64 {
    resp.headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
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
