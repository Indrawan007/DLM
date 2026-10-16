use anyhow::Result;
use crossterm::{
    event::{self, Event as CrosstermEvent, KeyCode, KeyEvent},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::prelude::*;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::download::{DownloadEvent, Downloader, FileInfo};
use crate::ui;

// ═══════════════════════════════════════════
//  APP STATE
// ═══════════════════════════════════════════

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadStatus {
    Probing,
    Downloading,
    Merging,
    Completed,
    Error(String),
}

pub struct AppState {
    pub status: DownloadStatus,
    pub file_info: Option<FileInfo>,
    pub num_chunks: usize,
    pub active_chunks: usize,

    // Per-chunk progress: chunk_progress[i] = bytes downloaded
    pub chunk_progress: Vec<u64>,

    // Aggregate
    pub total_size: u64,
    pub total_downloaded: u64,
    pub speed_bps: f64,

    // Speed calculation
    last_total: u64,
    last_time: Instant,

    pub output_dir: PathBuf,
}

impl AppState {
    pub fn new(output_dir: PathBuf) -> Self {
        Self {
            status: DownloadStatus::Probing,
            file_info: None,
            num_chunks: 1,
            active_chunks: 0,
            chunk_progress: vec![0],
            total_size: 0,
            total_downloaded: 0,
            speed_bps: 0.0,
            last_total: 0,
            last_time: Instant::now(),
            output_dir,
        }
    }

    pub fn progress(&self) -> f64 {
        if self.total_size == 0 {
            return 0.0;
        }
        (self.total_downloaded as f64 / self.total_size as f64).min(1.0)
    }

    pub fn eta_secs(&self) -> Option<u64> {
        if self.speed_bps <= 100.0 || self.total_size == 0 {
            return None;
        }
        let remaining = self.total_size.saturating_sub(self.total_downloaded);
        Some((remaining as f64 / self.speed_bps) as u64)
    }

    /// Recalculate aggregate dari per-chunk progress
    pub fn recalculate(&mut self) {
        self.total_downloaded = self.chunk_progress.iter().sum();

        let now = Instant::now();
        let elapsed = now.duration_since(self.last_time).as_secs_f64();

        if elapsed >= 0.3 {
            let delta = self.total_downloaded.saturating_sub(self.last_total);
            self.speed_bps = delta as f64 / elapsed;
            self.last_total = self.total_downloaded;
            self.last_time = now;
        }
    }
}

// ═══════════════════════════════════════════
//  APP
// ═══════════════════════════════════════════

pub struct App {
    pub state: AppState,
    pub should_quit: bool,
    num_chunks: usize,
}

impl App {
    pub fn new(output_dir: PathBuf) -> Self {
        Self {
            state: AppState::new(output_dir),
            should_quit: false,
            num_chunks: 4, // ← Jumlah koneksi paralel
        }
    }

    pub async fn run(&mut self, url: &str) -> Result<()> {
        // ── Setup terminal ──
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;

        // ── Spawn download task ──
        let (tx, mut rx) = mpsc::channel::<DownloadEvent>(256);
        let url = url.to_string();
        let output_dir = self.state.output_dir.clone();
        let num_chunks = self.num_chunks;

        tokio::spawn(async move {
            let downloader = match Downloader::new(num_chunks) {
                Ok(d) => d,
                Err(e) => {
                    tx.send(DownloadEvent::Error(format!("{:#}", e)))
                        .await
                        .ok();
                    return;
                }
            };

            // 1. Probe
            let info = match downloader.probe(&url).await {
                Ok(info) => info,
                Err(e) => {
                    tx.send(DownloadEvent::Error(format!("{:#}", e)))
                        .await
                        .ok();
                    return;
                }
            };

            // 2. Download (auto dispatch: single / chunked)
            if let Err(e) = downloader.download(&info, &output_dir, tx.clone()).await {
                tx.send(DownloadEvent::Error(format!("{:#}", e)))
                    .await
                    .ok();
            }
        });

        // ── Main loop ──
        loop {
            terminal.draw(|f| ui::draw(f, &self.state))?;

            // Keyboard (non-blocking)
            if event::poll(Duration::from_millis(30))? {
                if let CrosstermEvent::Key(key) = event::read()? {
                    self.handle_key(key);
                }
            }

            // Drain download events
            let mut got_event = false;
            while let Ok(ev) = rx.try_recv() {
                self.handle_download_event(ev);
                got_event = true;
            }

            // Recalculate speed jika ada update
            if got_event {
                self.state.recalculate();
            }

            if self.should_quit {
                break;
            }
        }

        // ── Cleanup terminal ──
        disable_raw_mode()?;
        execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
        terminal.show_cursor()?;

        match &self.state.status {
            DownloadStatus::Completed => {
                if let Some(info) = &self.state.file_info {
                    println!(
                        "✅ Download selesai: {}/{}",
                        self.state.output_dir.display(),
                        info.filename
                    );
                    println!(
                        "   Ukuran: {}",
                        format_bytes(self.state.total_downloaded)
                    );
                }
            }
            DownloadStatus::Error(msg) => {
                eprintln!("❌ Error: {}", msg);
            }
            _ => {}
        }

        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('c')
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                self.should_quit = true;
            }
            _ => {}
        }
    }

    fn handle_download_event(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Started { info, num_chunks } => {
                self.state.total_size = info.total_size;
                self.state.file_info = Some(info);
                self.state.num_chunks = num_chunks;
                self.state.active_chunks = num_chunks;
                self.state.chunk_progress = vec![0u64; num_chunks];
                self.state.status = DownloadStatus::Downloading;
            }

            DownloadEvent::ChunkProgress {
                chunk_index,
                downloaded,
            } => {
                if chunk_index < self.state.chunk_progress.len() {
                    self.state.chunk_progress[chunk_index] = downloaded;
                }
            }

            DownloadEvent::Merging => {
                self.state.status = DownloadStatus::Merging;
                self.state.speed_bps = 0.0;
            }

            DownloadEvent::Completed => {
                self.state.status = DownloadStatus::Completed;
                self.state.speed_bps = 0.0;
                self.state.total_downloaded = self.state.total_size;
            }

            DownloadEvent::Error(msg) => {
                self.state.status = DownloadStatus::Error(msg);
            }
        }
    }
}

// ── Helper (pub untuk dipakai ui.rs) ──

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

pub fn format_speed(bps: f64) -> String {
    if bps >= 1_048_576.0 {
        format!("{:.1} MB/s", bps / 1_048_576.0)
    } else if bps >= 1_024.0 {
        format!("{:.1} KB/s", bps / 1_024.0)
    } else if bps > 0.0 {
        format!("{:.0} B/s", bps)
    } else {
        "-- B/s".to_string()
    }
}
