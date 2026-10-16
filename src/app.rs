use anyhow::Result;
use crossterm::{
    event::{self, Event as CrosstermEvent, KeyCode, KeyEvent},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::prelude::*;
use std::io;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::download::{DownloadEvent, Downloader, FileInfo};
use crate::ui;

// ─── App State ───

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadStatus {
    Probing,
    Downloading,
    Completed,
    Error(String),
}

pub struct AppState {
    pub status: DownloadStatus,
    pub file_info: Option<FileInfo>,
    pub downloaded: u64,
    pub total: u64,
    pub speed_bps: f64,
    pub output_dir: PathBuf,
}

impl AppState {
    pub fn new(output_dir: PathBuf) -> Self {
        Self {
            status: DownloadStatus::Probing,
            file_info: None,
            downloaded: 0,
            total: 0,
            speed_bps: 0.0,
            output_dir,
        }
    }

    pub fn progress(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        (self.downloaded as f64 / self.total as f64).min(1.0)
    }

    pub fn eta_secs(&self) -> Option<u64> {
        if self.speed_bps <= 0.0 || self.total == 0 {
            return None;
        }
        let remaining = self.total.saturating_sub(self.downloaded);
        Some((remaining as f64 / self.speed_bps) as u64)
    }
}

// ─── App ───

pub struct App {
    pub state: AppState,
    pub should_quit: bool,
}

impl App {
    pub fn new(output_dir: PathBuf) -> Self {
        Self {
            state: AppState::new(output_dir),
            should_quit: false,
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
        let (tx, mut rx) = mpsc::channel::<DownloadEvent>(32);
        let url = url.to_string();
        let output_dir = self.state.output_dir.clone();

        tokio::spawn(async move {
            let downloader = match Downloader::new() {
                Ok(d) => d,
                Err(e) => {
                    tx.send(DownloadEvent::Error(format!("Init error: {:#}", e)))
                        .await
                        .ok();
                    return;
                }
            };

            // 1. Probe
            let info = match downloader.probe(&url).await {
                Ok(info) => info,
                Err(e) => {
                    tx.send(DownloadEvent::Error(format!("Probe gagal: {:#}", e)))
                        .await
                        .ok();
                    return;
                }
            };

            let output_path = output_dir.join(&info.filename);
            tx.send(DownloadEvent::Started(info.clone())).await.ok();

            // 2. Download
            if let Err(e) = downloader.download(&info, &output_path, tx.clone()).await {
                tx.send(DownloadEvent::Error(format!("{:#}", e)))
                    .await
                    .ok();
            }
        });

        // ── Main loop ──
        loop {
            // Render TUI
            terminal.draw(|f| ui::draw(f, &self.state))?;

            // Poll keyboard (non-blocking, max 50ms)
            if event::poll(Duration::from_millis(50))? {
                if let CrosstermEvent::Key(key) = event::read()? {
                    self.handle_key(key);
                }
            }

            // Drain semua download events
            while let Ok(ev) = rx.try_recv() {
                self.handle_download_event(ev);
            }

            if self.should_quit {
                break;
            }
        }

        // ── Restore terminal ──
        disable_raw_mode()?;
        execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
        terminal.show_cursor()?;

        // Print hasil ke stdout setelah TUI ditutup
        match &self.state.status {
            DownloadStatus::Completed => {
                if let Some(info) = &self.state.file_info {
                    println!("✅ Download selesai: {}/{}",
                        self.state.output_dir.display(), info.filename);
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
            KeyCode::Char('q') | KeyCode::Esc => {
                self.should_quit = true;
            }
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
            DownloadEvent::Started(info) => {
                self.state.total = info.total_size;
                self.state.file_info = Some(info);
                self.state.status = DownloadStatus::Downloading;
            }
            DownloadEvent::Progress {
                downloaded,
                total,
                speed_bps,
            } => {
                self.state.downloaded = downloaded;
                if total > 0 {
                    self.state.total = total;
                }
                self.state.speed_bps = speed_bps;
            }
            DownloadEvent::Completed => {
                self.state.status = DownloadStatus::Completed;
                self.state.speed_bps = 0.0;
            }
            DownloadEvent::Error(msg) => {
                self.state.status = DownloadStatus::Error(msg);
            }
        }
    }
}
