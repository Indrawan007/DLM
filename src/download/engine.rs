use anyhow::{Context, Result};
use bytes::Bytes;
use reqwest::Client;
use std::path::{Path, PathBuf};
use tokio::fs::{self, File};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use super::task::{ChunkInfo, DownloadTask, Status};

/// Event yang dikirim dari engine ke TUI
#[derive(Debug, Clone)]
pub enum DownloadEvent {
    Progress {
        task_id: uuid::Uuid,
        downloaded: u64,
        speed_bps: f64,
    },
    ChunkComplete {
        task_id: uuid::Uuid,
        chunk_index: usize,
    },
    Finished {
        task_id: uuid::Uuid,
    },
    Error {
        task_id: uuid::Uuid,
        message: String,
    },
}

pub struct DownloadEngine {
    client: Client,
    temp_dir: PathBuf,
}

impl DownloadEngine {
    pub fn new(temp_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&temp_dir)?;
        let client = Client::builder()
            .user_agent("dlm/0.1")
            .timeout(std::time::Duration::from_secs(30))
            .build()?;
        Ok(Self { client, temp_dir })
    }

    /// Fetch file metadata (size, accept-ranges)
    pub async fn probe(&self, url: &str) -> Result<(u64, bool)> {
        let resp = self.client.head(url).send().await?;
        let size = resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let accept_ranges = resp
            .headers()
            .get("accept-ranges")
            .and_then(|v| v.to_str().ok())
            .map(|v| v == "bytes")
            .unwrap_or(false);
        Ok((size, accept_ranges))
    }

    /// Start chunked download
    pub async fn start_download(
        &self,
        task: &DownloadTask,
        event_tx: mpsc::Sender<DownloadEvent>,
    ) -> Result<()> {
        let task_id = task.id;
        let url = &task.url;
        let num_chunks = task.chunks.len();

        // Spawn satu task per chunk
        let mut handles = Vec::new();

        for chunk in &task.chunks {
            if chunk.status == Status::Completed {
                continue; // Skip chunk yang sudah selesai (resume)
            }

            let client = self.client.clone();
            let url = url.clone();
            let chunk = chunk.clone();
            let temp_path = self.chunk_path(task_id, chunk.index);
            let event_tx = event_tx.clone();

            let handle = tokio::spawn(async move {
                Self::download_chunk(
                    client, &url, &chunk, &temp_path, task_id, event_tx,
                )
                .await
            });
            handles.push(handle);
        }

        // Tunggu semua chunk selesai
        for handle in handles {
            handle.await??;
        }

        // Merge chunks → final file
        event_tx
            .send(DownloadEvent::Finished { task_id })
            .await
            .ok();

        Ok(())
    }

    /// Download satu chunk dengan Range header
    async fn download_chunk(
        client: Client,
        url: &str,
        chunk: &ChunkInfo,
        temp_path: &Path,
        task_id: uuid::Uuid,
        event_tx: mpsc::Sender<DownloadEvent>,
    ) -> Result<()> {
        let start = chunk.start + chunk.downloaded;
        let end = chunk.end;

        let resp = client
            .get(url)
            .header("Range", format!("bytes={}-{}", start, end))
            .send()
            .await
            .context("Failed to send range request")?;

        let mut file = if chunk.downloaded > 0 {
            fs::OpenOptions::new()
                .append(true)
                .open(temp_path)
                .await?
        } else {
            File::create(temp_path).await?
        };

        let mut stream = resp.bytes_stream();
        let mut chunk_downloaded = chunk.downloaded;
        let mut last_instant = std::time::Instant::now();
        let mut bytes_since_last = 0u64;

        use futures_util::StreamExt;
        while let Some(item) = stream.next().await {
            let bytes: Bytes = item?;
            file.write_all(&bytes).await?;
            chunk_downloaded += bytes.len() as u64;
            bytes_since_last += bytes.len() as u64;

            // Kirim progress setiap 250ms
            if last_instant.elapsed().as_millis() >= 250 {
                let speed =
                    bytes_since_last as f64 / last_instant.elapsed().as_secs_f64();
                event_tx
                    .send(DownloadEvent::Progress {
                        task_id,
                        downloaded: chunk_downloaded,
                        speed_bps: speed,
                    })
                    .await
                    .ok();
                bytes_since_last = 0;
                last_instant = std::time::Instant::now();
            }
        }

        file.flush().await?;
        event_tx
            .send(DownloadEvent::ChunkComplete {
                task_id,
                chunk_index: chunk.index,
            })
            .await
            .ok();

        Ok(())
    }

    /// Merge semua chunk jadi satu file final
    pub async fn merge_chunks(
        &self,
        task: &DownloadTask,
        output_path: &Path,
    ) -> Result<()> {
        let mut output = File::create(output_path).await?;

        for chunk in &task.chunks {
            let chunk_path = self.chunk_path(task.id, chunk.index);
            let data = fs::read(&chunk_path).await?;
            output.write_all(&data).await?;
            fs::remove_file(&chunk_path).await.ok();
        }

        output.flush().await?;
        Ok(())
    }

    fn chunk_path(&self, task_id: uuid::Uuid, index: usize) -> PathBuf {
        self.temp_dir.join(format!("{}_{}.part", task_id, index))
    }
}
