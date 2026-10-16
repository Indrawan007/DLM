use anyhow::Result;
use crossterm::{
    event::{self, Event as CrosstermEvent, KeyCode, KeyEvent, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::prelude::*;
use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::db::{Database, DbTask};
use crate::download::{DownloadEvent, Downloader, FileInfo};
use crate::ui;

// ═══════════════════════════════════════════
//  STATUS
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
    pub fn from_db(s: &str) -> Self {
        match s {
            "probing" => Status::Probing,
            "queued" => Status::Queued,
            "downloading" => Status::Paused, // Restart → paused
            "paused" => Status::Paused,
            "completed" => Status::Completed,
            "error" => Status::Error("Previous session error".into()),
            _ => Status::Queued,
        }
    }

    pub fn to_db(&self) -> &str {
        match self {
            Status::Probing => "probing",
            Status::Queued => "queued",
            Status::Downloading => "downloading",
            Status::Paused => "paused",
            Status::Merging => "merging",
            Status::Completed => "completed",
            Status::Error(_) => "error",
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Status::Downloading | Status::Merging)
    }
}

// ═══════════════════════════════════════════
//  DOWNLOAD TASK
// ═══════════════════════════════════════════

pub struct DownloadTask {
    pub id: String,
    pub url: String,
    pub filename: String,
    pub total_size: u64,
    pub downloaded: u64,
    pub status: Status,
    pub num_chunks: usize,
    pub accept_ranges: bool,
    pub chunk_progress: Vec<u64>,
    pub chunk_sizes: Vec<u64>,
    pub speed_bps: f64,
    cancel_token: Option<CancellationToken>,
    last_total: u64,
    last_time: Instant,
}

impl DownloadTask {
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
        if elapsed >= 0.3 {
            let delta = self.downloaded.saturating_sub(self.last_total);
            self.speed_bps = delta as f64 / elapsed;
            self.last_total = self.downloaded;
            self.last_time = now;
        }
    }
}

// ═══════════════════════════════════════════
//  APP
// ═══════════════════════════════════════════

pub struct App {
    pub tasks: Vec<DownloadTask>,
    pub selected: usize,
    pub show_add_dialog: bool,
    pub url_input: String,
    pub show_delete_confirm: bool,
    pub max_concurrent: usize,
    pub output_dir: PathBuf,
    db: Database,
    event_tx: mpsc::Sender<DownloadEvent>,
    event_rx: mpsc::Receiver<DownloadEvent>,
    should_quit: bool,
}

impl App {
    pub fn new() -> Result<Self> {
        let db = Database::new()?;
        let output_dir = dirs::download_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("dlm");
        std::fs::create_dir_all(&output_dir)?;

        let (tx, rx) = mpsc::channel(512);

        let mut app = Self {
            tasks: Vec::new(),
            selected: 0,
            show_add_dialog: false,
            url_input: String::new(),
            show_delete_confirm: false,
            max_concurrent: 2,
            output_dir,
            db,
            event_tx: tx,
            event_rx: rx,
            should_quit: false,
        };

        app.load_from_db()?;
        Ok(app)
    }

    /// Load downloads dari SQLite saat startup
    fn load_from_db(&mut self) -> Result<()> {
        let db_tasks = self.db.get_all()?;
        for dt in db_tasks {
            self.tasks.push(DownloadTask {
                id: dt.id,
                url: dt.url,
                filename: dt.filename,
                total_size: dt.total_size,
                downloaded: dt.downloaded,
                status: Status::from_db(&dt.status),
                num_chunks: dt.num_chunks,
                accept_ranges: dt.accept_ranges,
                chunk_progress: vec![],
                chunk_sizes: vec![],
                speed_bps: 0.0,
                cancel_token: None,
                last_total: dt.downloaded,
                last_time: Instant::now(),
            });
        }
        Ok(())
    }

    /// Hitung jumlah download aktif
    fn active_count(&self) -> usize {
        self.tasks.iter().filter(|t| t.status.is_active()).count()
    }

    /// Tambah URL baru ke queue
    fn add_url(&mut self, url: String) {
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Local::now().to_rfc3339();

        let db_task = DbTask {
            id: id.clone(),
            url: url.clone(),
            filename: "probing...".to_string(),
            total_size: 0,
            downloaded: 0,
            status: "probing".to_string(),
            num_chunks: 4,
            accept_ranges: false,
            created_at: now,
        };

        if let Err(e) = self.db.insert(&db_task) {
            eprintln!("DB insert error: {}", e);
            return;
        }

        self.tasks.insert(
            0,
            DownloadTask {
                id: id.clone(),
                url: url.clone(),
                filename: "probing...".to_string(),
                total_size: 0,
                downloaded: 0,
                status: Status::Probing,
                num_chunks: 4,
                accept_ranges: false,
                chunk_progress: vec![],
                chunk_sizes: vec![],
                speed_bps: 0.0,
                cancel_token: None,
                last_total: 0,
                last_time: Instant::now(),
            },
        );
        self.selected = 0;

        // Spawn probe task
        let tx = self.event_tx.clone();
        tokio::spawn(async move {
            let dl = match Downloader::new(4) {
                Ok(d) => d,
                Err(e) => {
                    tx.send(DownloadEvent::ProbeFailed {
                        task_id: id,
                        error: format!("{:#}", e),
                    })
                    .await
                    .ok();
                    return;
                }
            };

            match dl.probe(&url).await {
                Ok(info) => {
                    tx.send(DownloadEvent::Probed {
                        task_id: id,
                        info,
                    })
                    .await
                    .ok();
                }
                Err(e) => {
                    tx.send(DownloadEvent::ProbeFailed {
                        task_id: id,
                        error: format!("{:#}", e),
                    })
                    .await
                    .ok();
                }
            }
        });
    }

    /// Start download untuk task (jika slot tersedia)
    fn try_start_download(&mut self, task_id: &str) {
        if self.active_count() >= self.max_concurrent {
            // Set ke queued
            if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                if task.status == Status::Probing || task.status == Status::Paused {
                    task.status = Status::Queued;
                    let _ = self.db.update_status(task_id, "queued");
                }
            }
            return;
        }

        let task = match self.tasks.iter_mut().find(|t| t.id == task_id) {
            Some(t) => t,
            None => return,
        };

        if task.status != Status::Probing
            && task.status != Status::Queued
            && task.status != Status::Paused
        {
            return;
        }

        let info = FileInfo {
            url: task.url.clone(),
            filename: task.filename.clone(),
            total_size: task.total_size,
            accept_ranges: task.accept_ranges,
        };

        let cancel = CancellationToken::new();
        task.cancel_token = Some(cancel.clone());
        task.status = Status::Downloading;
        task.last_time = Instant::now();
        task.last_total = task.downloaded;
        let _ = self.db.update_status(task_id, "downloading");

        let tx = self.event_tx.clone();
        let output_dir = self.output_dir.clone();
        let tid = task_id.to_string();
        let num_chunks = task.num_chunks;

        tokio::spawn(async move {
            let dl = match Downloader::new(num_chunks) {
                Ok(d) => d,
                Err(e) => {
                    tx.send(DownloadEvent::Error {
                        task_id: tid,
                        msg: format!("{:#}", e),
                    })
                    .await
                    .ok();
                    return;
                }
            };

            if let Err(e) = dl.download(&info, &output_dir, &tid, tx.clone(), cancel).await {
                tx.send(DownloadEvent::Error {
                    task_id: tid,
                    msg: format!("{:#}", e),
                })
                .await
                .ok();
            }
        });
    }

    /// Start queued downloads jika ada slot kosong
    fn fill_queue(&mut self) {
        while self.active_count() < self.max_concurrent {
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
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;

        // Auto-start downloads yang paused/queued dari sesi sebelumnya
        let ids: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| t.status == Status::Paused || t.status == Status::Queued)
            .map(|t| t.id.clone())
            .collect();
        for id in ids {
            self.try_start_download(&id);
        }

        loop {
            terminal.draw(|f| ui::draw(f, self))?;

            if event::poll(Duration::from_millis(30))? {
                if let CrosstermEvent::Key(key) = event::read()? {
                    self.handle_key(key);
                }
            }

            // Drain events
            let mut got = false;
            while let Ok(ev) = self.event_rx.try_recv() {
                self.handle_event(ev);
                got = true;
            }
            if got {
                for task in &mut self.tasks {
                    if task.status.is_active() {
                        task.recalculate_speed();
                    }
                }
            }

            if self.should_quit {
                break;
            }
        }

        // Cancel semua download aktif
        for task in &self.tasks {
            if let Some(token) = &task.cancel_token {
                token.cancel();
            }
        }

        disable_raw_mode()?;
        execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
        terminal.show_cursor()?;

        println!("👋 DLM ditutup. {} download tersimpan.", self.tasks.len());
        Ok(())
    }

    // ── Key Handling ──

    fn handle_key(&mut self, key: KeyEvent) {
        // Dialog aktif? Handle dialog keys
        if self.show_add_dialog {
            self.handle_add_dialog_key(key);
            return;
        }
        if self.show_delete_confirm {
            self.handle_delete_confirm_key(key);
            return;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
            }

            // Navigation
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

            // Add
            KeyCode::Char('a') => {
                self.show_add_dialog = true;
                self.url_input.clear();
            }

            // Pause / Resume
            KeyCode::Char('p') => {
                if let Some(task) = self.tasks.get_mut(self.selected) {
                    match &task.status {
                        Status::Downloading => {
                            if let Some(token) = &task.cancel_token {
                                token.cancel();
                            }
                            task.status = Status::Paused;
                            task.speed_bps = 0.0;
                            let _ = self.db.update_status(&task.id, "paused");
                        }
                        Status::Paused | Status::Queued => {
                            let id = task.id.clone();
                            self.try_start_download(&id);
                        }
                        _ => {}
                    }
                }
            }

            // Delete
            KeyCode::Char('d') => {
                if !self.tasks.is_empty() {
                    self.show_delete_confirm = true;
                }
            }

            _ => {}
        }
    }

    fn handle_add_dialog_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.show_add_dialog = false;
                self.url_input.clear();
            }
            KeyCode::Enter => {
                let url = self.url_input.trim().to_string();
                if url.starts_with("http://") || url.starts_with("https://") {
                    self.add_url(url);
                }
                self.show_add_dialog = false;
                self.url_input.clear();
            }
            KeyCode::Backspace => {
                self.url_input.pop();
            }
            KeyCode::Char(c) => {
                self.url_input.push(c);
            }
            _ => {}
        }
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

        // Cancel jika aktif
        if let Some(token) = &task.cancel_token {
            token.cancel();
        }

        // Hapus .part files
        let output_path = self.output_dir.join(&task.filename);
        for i in 0..16 {
            let part = crate::download::part_file_path(&output_path, i);
            let _ = std::fs::remove_file(&part);
        }
        // Hapus file final jika belum completed
        if task.status != Status::Completed {
            let _ = std::fs::remove_file(&output_path);
        }

        // Hapus dari DB
        let _ = self.db.delete(&task.id);

        // Hapus dari Vec
        self.tasks.remove(self.selected);
        if self.selected >= self.tasks.len() && self.selected > 0 {
            self.selected -= 1;
        }
    }

    // ── Event Handling ──

    fn handle_event(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Probed { task_id, info } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.filename = info.filename.clone();
                    task.total_size = info.total_size;
                    task.accept_ranges = info.accept_ranges;
                    let _ = self.db.update_info(
                        &task_id,
                        &info.filename,
                        info.total_size,
                        info.accept_ranges,
                    );
                }
                self.try_start_download(&task_id);
            }

            DownloadEvent::ProbeFailed { task_id, error } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.status = Status::Error(error);
                    let _ = self.db.update_status(&task_id, "error");
                }
            }

            DownloadEvent::Started {
                task_id,
                num_chunks,
            } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.num_chunks = num_chunks;
                    task.chunk_progress = vec![0; num_chunks];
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
                }
            }

            DownloadEvent::ChunkProgress {
                task_id,
                chunk_index,
                downloaded,
            } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    if chunk_index < task.chunk_progress.len() {
                        task.chunk_progress[chunk_index] = downloaded;
                    }
                    task.downloaded = task.chunk_progress.iter().sum();
                    // Update DB setiap ~1 MB
                    if task.downloaded % 1_048_576 < 65_536 {
                        let _ = self
                            .db
                            .update_progress(&task_id, task.downloaded, task.total_size);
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
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.status = Status::Completed;
                    task.speed_bps = 0.0;
                    task.downloaded = task.total_size;
                    let _ = self.db.update_status(&task_id, "completed");
                    let _ = self
                        .db
                        .update_progress(&task_id, task.downloaded, task.total_size);
                }
                self.fill_queue();
            }

            DownloadEvent::Paused { task_id } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    if task.status != Status::Paused {
                        task.status = Status::Paused;
                        task.speed_bps = 0.0;
                        let _ = self.db.update_status(&task_id, "paused");
                    }
                }
                self.fill_queue();
            }

            DownloadEvent::Error { task_id, msg } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    if task.status != Status::Paused {
                        task.status = Status::Error(msg);
                        let _ = self.db.update_status(&task_id, "error");
                    }
                }
                self.fill_queue();
            }
        }
    }
}

// ── Helpers ──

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
        "--".to_string()
    }
}
