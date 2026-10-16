use anyhow::Result;
use crossterm::{
    cursor::Show,
    event::{self, Event as CrosstermEvent, KeyCode, KeyEvent, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_util::future::join_all;
use ratatui::prelude::*;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::clipboard;
use crate::config::Config;
use crate::db::{Database, DbTask};
use crate::download::{BandwidthLimiter, DownloadEvent, Downloader, FileInfo};
use crate::notify;
use crate::server;
use crate::stats::Stats;
use crate::theme::Theme;
use crate::ui;

/// Upper bound for the backoff between automatic retries.
const MAX_RETRY_DELAY_SECS: u64 = 300;

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Probing,
    Queued,
    Downloading,
    Pausing,
    Paused,
    Merging,
    Completed,
    Error(String),
}

impl Status {
    pub fn from_db(value: &str) -> Self {
        match value {
            "probing" => Status::Probing,
            "queued" => Status::Queued,
            "downloading" | "paused" => Status::Paused,
            "completed" => Status::Completed,
            "error" => Status::Error("Previous error".into()),
            _ => Status::Queued,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self, Status::Downloading | Status::Pausing | Status::Merging)
    }
}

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
    pub output_dir: PathBuf,
    cancel_token: Option<CancellationToken>,
    worker: Option<JoinHandle<()>>,
    probe_worker: Option<JoinHandle<()>>,
    last_total: u64,
    last_time: Instant,
    /// Automatic retries already scheduled for this task.
    pub retry_count: u32,
    /// When the next automatic retry should start, if one is pending.
    pub retry_at: Option<Instant>,
}

impl DownloadTask {
    pub fn progress(&self) -> f64 {
        if self.total_size == 0 {
            return 0.0;
        }
        (self.downloaded as f64 / self.total_size as f64).clamp(0.0, 1.0)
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
pub struct App {
    pub tasks: Vec<DownloadTask>,
    pub selected: usize,
    pub show_add_dialog: bool,
    pub url_input: String,
    pub show_delete_confirm: bool,
    pub show_config_info: bool,
    pub show_stats: bool,
    pub stats: Stats,
    pub config: Config,
    pub theme: Theme,
    pub output_dir: PathBuf,
    db: Database,
    bandwidth_limiter: Arc<BandwidthLimiter>,
    event_tx: mpsc::Sender<DownloadEvent>,
    event_rx: mpsc::Receiver<DownloadEvent>,
    clipboard_rx: mpsc::Receiver<String>,
    socket_rx: mpsc::Receiver<String>,
    clipboard_cancel: CancellationToken,
    clipboard_worker: Option<JoinHandle<()>>,
    socket_cancel: CancellationToken,
    socket_worker: Option<JoinHandle<()>>,
    should_quit: bool,
}


impl App {
    pub fn new() -> Result<Self> {
        let config = Config::load()?;
        let theme = config.theme.to_theme();
        let db = Database::new()?;
        let output_dir = config.resolved_download_dir();
        std::fs::create_dir_all(&output_dir)?;
        let bandwidth_limiter = Arc::new(BandwidthLimiter::new(config.bandwidth_limit_bps()));

        let (event_tx, event_rx) = mpsc::channel(512);
        let (clip_tx, clip_rx) = mpsc::channel(32);
        let (sock_tx, sock_rx) = mpsc::channel(32);

        let clipboard_cancel = CancellationToken::new();
        let clipboard_worker = if config.clipboard_monitor {
            Some(clipboard::spawn_clipboard_monitor(
                clip_tx,
                clipboard_cancel.clone(),
            ))
        } else {
            None
        };

        let socket_cancel = CancellationToken::new();
        let socket_worker = if config.socket_server {
            Some(server::spawn_socket_server(
                sock_tx,
                socket_cancel.clone(),
            ))
        } else {
            None
        };

        let mut app = Self {
            tasks: Vec::new(),
            selected: 0,
            show_add_dialog: false,
            url_input: String::new(),
            show_delete_confirm: false,
            show_config_info: false,
            show_stats: false,
            stats: Stats::default(),
            config,
            theme,
            output_dir,
            db,
            bandwidth_limiter,
            event_tx,
            event_rx,
            clipboard_rx: clip_rx,
            socket_rx: sock_rx,
            clipboard_cancel,
            clipboard_worker,
            socket_cancel,
            socket_worker,
            should_quit: false,
        };

        app.load_from_db()?;
        app.setup_hyprland();
        Ok(app)
    }

    fn setup_hyprland(&self) {
        let cfg = &self.config.hyprland;
        if !cfg.enabled {
            return;
        }

        let mut rules = Vec::new();
        if cfg.float_window {
            rules.push("float,class:^(dlm)$".to_string());
        }
        if !cfg.window_size.trim().is_empty() {
            rules.push(format!("size {},class:^(dlm)$", cfg.window_size.trim()));
        }
        rules.push("center,class:^(dlm)$".to_string());
        if !cfg.workspace.trim().is_empty() {
            rules.push(format!("workspace {},class:^(dlm)$", cfg.workspace.trim()));
        }

        for rule in rules {
            // Pass the rule as one argument; never interpolate configuration
            // values through a shell.
            let _ = std::process::Command::new("hyprctl")
                .args(["keyword", "windowrulev2"])
                .arg(rule)
                .output();
        }

        // Window rules affect newly created windows. Also apply the configured
        // layout to the already-open terminal window running DLM.
        if cfg.float_window {
            let _ = std::process::Command::new("hyprctl")
                .args(["dispatch", "setfloating", "active"])
                .output();
        }
        let size: Vec<&str> = cfg.window_size.split_whitespace().collect();
        if let [width, height] = size.as_slice() {
            let _ = std::process::Command::new("hyprctl")
                .args(["dispatch", "resizeactive", "exact", *width, *height])
                .output();
        }
        let _ = std::process::Command::new("hyprctl")
            .args(["dispatch", "centerwindow", "active"])
            .output();
        if !cfg.workspace.trim().is_empty() {
            let _ = std::process::Command::new("hyprctl")
                .args(["dispatch", "movetoworkspace", cfg.workspace.trim(), "active"])
                .output();
        }
        eprintln!("  🖥️  Hyprland rules applied");
    }

    fn load_from_db(&mut self) -> Result<()> {
        for db_task in self.db.get_all()? {
            self.tasks.push(DownloadTask {
                id: db_task.id,
                url: db_task.url,
                filename: db_task.filename,
                total_size: db_task.total_size,
                downloaded: db_task.downloaded,
                status: Status::from_db(&db_task.status),
                num_chunks: db_task.num_chunks.clamp(1, 64),
                accept_ranges: db_task.accept_ranges,
                chunk_progress: Vec::new(),
                chunk_sizes: Vec::new(),
                speed_bps: 0.0,
                output_dir: self.output_dir.clone(),
                cancel_token: None,
                worker: None,
                probe_worker: None,
                last_total: db_task.downloaded,
                last_time: Instant::now(),
                retry_count: 0,
                retry_at: None,
            });
        }
        Ok(())
    }

    fn active_count(&self) -> usize {
        self.tasks.iter().filter(|task| task.status.is_active()).count()
    }

    pub fn add_url(&mut self, url: String) {
        let url = url.trim().to_string();
        if !is_http_url(&url) {
            eprintln!("URL tidak valid (gunakan HTTP atau HTTPS).");
            return;
        }

        let id = uuid::Uuid::new_v4().to_string();
        let db_task = DbTask {
            id: id.clone(),
            url,
            filename: "probing...".to_string(),
            total_size: 0,
            downloaded: 0,
            status: "probing".to_string(),
            num_chunks: self.config.num_chunks,
            accept_ranges: false,
            created_at: chrono::Local::now().to_rfc3339(),
        };
        if let Err(error) = self.db.insert(&db_task) {
            eprintln!("Gagal menyimpan tugas ke database: {error:#}");
        }
        self.tasks.insert(
            0,
            DownloadTask {
                id: id.clone(),
                url: db_task.url,
                filename: "probing...".to_string(),
                total_size: 0,
                downloaded: 0,
                status: Status::Probing,
                num_chunks: self.config.num_chunks,
                accept_ranges: false,
                chunk_progress: Vec::new(),
                chunk_sizes: Vec::new(),
                speed_bps: 0.0,
                output_dir: self.output_dir.clone(),
                cancel_token: None,
                worker: None,
                probe_worker: None,
                last_total: 0,
                last_time: Instant::now(),
                retry_count: 0,
                retry_at: None,
            },
        );
        self.selected = 0;
        self.start_probe(&id);
    }

    fn start_probe(&mut self, task_id: &str) {
        let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) else {
            return;
        };
        if !matches!(&task.status, Status::Probing | Status::Error(_)) || task.probe_worker.is_some() {
            return;
        }

        let url = task.url.clone();
        let task_id = task.id.clone();
        let num_chunks = task.num_chunks;
        let user_agent = self.config.user_agent.clone();
        let limiter = Arc::clone(&self.bandwidth_limiter);
        task.status = Status::Probing;
        report_db_error("menyimpan status probing", self.db.update_status(&task_id, "probing"));

        let tx = self.event_tx.clone();
        let event_id = task_id.clone();
        let worker = tokio::spawn(async move {
            let downloader = match Downloader::new(num_chunks, limiter, &user_agent) {
                Ok(downloader) => downloader,
                Err(error) => {
                    tx.send(DownloadEvent::ProbeFailed {
                        task_id: event_id,
                        error: format!("{error:#}"),
                    })
                    .await
                    .ok();
                    return;
                }
            };
            match downloader.probe(&url).await {
                Ok(info) => {
                    tx.send(DownloadEvent::Probed {
                        task_id: event_id,
                        info,
                    })
                    .await
                    .ok();
                }
                Err(error) => {
                    tx.send(DownloadEvent::ProbeFailed {
                        task_id: event_id,
                        error: format!("{error:#}"),
                    })
                    .await
                    .ok();
                }
            }
        });
        task.probe_worker = Some(worker);
    }

    fn try_start_download(&mut self, task_id: &str) {
        if self.active_count() >= self.config.max_concurrent {
            if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                if matches!(&task.status, Status::Probing | Status::Paused | Status::Queued) {
                    task.status = Status::Queued;
                    report_db_error("menyimpan status antrean", self.db.update_status(task_id, "queued"));
                }
            }
            return;
        }

        let (info, output_dir, num_chunks, task_id, cancel, user_agent, limiter) = {
            let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) else {
                return;
            };
            if !matches!(&task.status, Status::Probing | Status::Queued | Status::Paused) {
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

            (
                info,
                task.output_dir.clone(),
                task.num_chunks.max(1),
                task.id.clone(),
                cancel,
                self.config.user_agent.clone(),
                Arc::clone(&self.bandwidth_limiter),
            )
        };
        report_db_error("menyimpan status unduhan", self.db.update_status(&task_id, "downloading"));

        let tx = self.event_tx.clone();
        let worker_tx = tx.clone();
        let worker_id = task_id.clone();
        let worker = tokio::spawn(async move {
            let downloader = match Downloader::new(num_chunks, limiter, &user_agent) {
                Ok(downloader) => downloader,
                Err(error) => {
                    worker_tx
                        .send(DownloadEvent::Error {
                            task_id: worker_id,
                            msg: format!("{error:#}"),
                        })
                        .await
                        .ok();
                    return;
                }
            };
            if let Err(error) = downloader
                .download(&info, &output_dir, &worker_id, tx.clone(), cancel)
                .await
            {
                tx.send(DownloadEvent::Error {
                    task_id: worker_id,
                    msg: format!("{error:#}"),
                })
                .await
                .ok();
            }
        });
        if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
            task.worker = Some(worker);
        }
    }

    fn fill_queue(&mut self) {
        while self.active_count() < self.config.max_concurrent {
            let next = self
                .tasks
                .iter()
                .find(|task| task.status == Status::Queued)
                .map(|task| task.id.clone());
            match next {
                Some(id) => self.try_start_download(&id),
                None => break,
            }
        }
    }

    pub async fn run(&mut self) -> Result<()> {
        enable_raw_mode()?;
        let cleanup = TerminalCleanup;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;

        let probing: Vec<String> = self
            .tasks
            .iter()
            .filter(|task| task.status == Status::Probing)
            .map(|task| task.id.clone())
            .collect();
        for id in probing {
            self.start_probe(&id);
        }

        let resumable: Vec<String> = self
            .tasks
            .iter()
            .filter(|task| matches!(&task.status, Status::Paused | Status::Queued))
            .map(|task| task.id.clone())
            .collect();
        for id in resumable {
            self.try_start_download(&id);
        }

        loop {
            terminal.draw(|frame| ui::draw(frame, self))?;

            if event::poll(Duration::from_millis(30))? {
                if let CrosstermEvent::Key(key) = event::read()? {
                    self.handle_key(key);
                }
            }

            while let Ok(url) = self.clipboard_rx.try_recv() {
                if self.config.notifications {
                    notify::notify_clipboard_url(&url);
                }
                self.add_url(url);
            }

            while let Ok(url) = self.socket_rx.try_recv() {
                if self.config.notifications {
                    notify::notify_clipboard_url(&format!("🌐 {url}"));
                }
                self.add_url(url);
            }

            // Snapshot finished workers BEFORE draining events. A worker always
            // sends its final event before it finishes, so anything it sent is
            // already in the channel by the time the drain below runs.
            let finished_workers: Vec<String> = self
                .tasks
                .iter()
                .filter(|task| {
                    (task.status.is_active()
                        && task.worker.as_ref().is_some_and(|worker| worker.is_finished()))
                        || (task.status == Status::Probing
                            && task
                                .probe_worker
                                .as_ref()
                                .is_some_and(|worker| worker.is_finished()))
                })
                .map(|task| task.id.clone())
                .collect();

            let mut received_event = false;
            while let Ok(event) = self.event_rx.try_recv() {
                self.handle_event(event);
                received_event = true;
            }
            self.recover_stalled_workers(finished_workers);
            self.process_scheduled_retries();
            if received_event {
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

        self.clipboard_cancel.cancel();
        self.socket_cancel.cancel();
        let mut workers = Vec::new();
        for task in &mut self.tasks {
            if let Some(token) = &task.cancel_token {
                token.cancel();
            }
            if let Some(probe_worker) = task.probe_worker.take() {
                probe_worker.abort();
            }
            if let Some(worker) = task.worker.take() {
                workers.push(worker);
            }
        }

        if !workers.is_empty() {
            let _ = timeout(Duration::from_secs(3), join_all(workers)).await;
        }
        if let Some(worker) = self.clipboard_worker.take() {
            let _ = timeout(Duration::from_secs(1), worker).await;
        }
        if let Some(worker) = self.socket_worker.take() {
            let _ = timeout(Duration::from_secs(1), worker).await;
        }

        drop(terminal);
        drop(cleanup);
        println!("👋 DLM ditutup. {} download tersimpan.", self.tasks.len());
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if self.show_add_dialog {
            self.handle_add_dialog_key(key);
            return;
        }
        if self.show_delete_confirm {
            self.handle_delete_confirm_key(key);
            return;
        }
        if self.show_config_info {
            self.show_config_info = false;
            return;
        }
        if self.show_stats {
            self.show_stats = false;
            return;
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.selected > 0 {
                    self.selected -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.tasks.is_empty() && self.selected + 1 < self.tasks.len() {
                    self.selected += 1;
                }
            }
            KeyCode::Char('a') => {
                self.show_add_dialog = true;
                self.url_input.clear();
            }
            KeyCode::Char('p') => {
                let mut start_id = None;
                if let Some(task) = self.tasks.get_mut(self.selected) {
                    match task.status.clone() {
                        Status::Downloading | Status::Merging => {
                            if let Some(token) = &task.cancel_token {
                                token.cancel();
                            }
                            task.status = Status::Pausing;
                            report_db_error(
                                "menyimpan status jeda",
                                self.db.update_status(&task.id, "paused"),
                            );
                        }
                        Status::Paused | Status::Queued => start_id = Some(task.id.clone()),
                        _ => {}
                    }
                }
                if let Some(id) = start_id {
                    self.try_start_download(&id);
                }
            }
            KeyCode::Char('r') => self.retry_selected(),
            KeyCode::Char('d') => {
                if !self.tasks.is_empty() {
                    self.show_delete_confirm = true;
                }
            }
            KeyCode::Char('i') => self.show_config_info = true,
            KeyCode::Char('s') => {
                self.stats = match self.db.get_stats() {
                    Ok(stats) => stats,
                    Err(error) => {
                        let mut stats = Stats::default();
                        stats.error = Some(format!("{error:#}"));
                        stats
                    }
                };
                self.show_stats = true;
            }
            _ => {}
        }
    }

    fn retry_selected(&mut self) {
        let Some(task) = self.tasks.get_mut(self.selected) else {
            return;
        };
        if !matches!(&task.status, Status::Error(_)) {
            return;
        }

        let id = task.id.clone();
        task.retry_count = 0;
        task.retry_at = None;
        if task.filename == "probing..." {
            task.status = Status::Probing;
            self.start_probe(&id);
        } else {
            task.status = Status::Paused;
            self.try_start_download(&id);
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
                if !url.is_empty() {
                    self.add_url(url);
                }
                self.show_add_dialog = false;
                self.url_input.clear();
            }
            KeyCode::Backspace => {
                self.url_input.pop();
            }
            KeyCode::Char(character) => self.url_input.push(character),
            _ => {}
        }
    }

    fn handle_delete_confirm_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                self.delete_selected();
                self.show_delete_confirm = false;
            }
            _ => self.show_delete_confirm = false,
        }
    }

    fn delete_selected(&mut self) {
        if self.selected >= self.tasks.len() {
            return;
        }

        let task = self.tasks.remove(self.selected);
        let id = task.id.clone();
        if let Some(token) = task.cancel_token {
            token.cancel();
        }
        if let Some(worker) = task.probe_worker {
            worker.abort();
        }
        let output_path = task.output_dir.join(task.filename);
        let worker = task.worker;
        report_db_error("menghapus tugas", self.db.delete(&id));

        tokio::spawn(async move {
            if let Some(mut worker) = worker {
                if timeout(Duration::from_secs(3), &mut worker).await.is_err() {
                    worker.abort();
                    let _ = worker.await;
                }
            }
            let _ = crate::download::cleanup_partial_files(&output_path).await;
        });

        if self.selected >= self.tasks.len() && self.selected > 0 {
            self.selected -= 1;
        }
    }

    fn unique_filename(&self, task_id: &str, requested: &str) -> String {
        let requested = Path::new(requested)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("download");
        let path = Path::new(requested);
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.is_empty())
            .unwrap_or("download");
        let extension = path.extension().and_then(|extension| extension.to_str());
        let extension_suffix = extension.map(|extension| format!(".{extension}")).unwrap_or_default();

        for index in 0u64.. {
            let candidate = if index == 0 {
                requested.to_string()
            } else {
                format!("{stem} ({index}){extension_suffix}")
            };
            let used_by_task = self
                .tasks
                .iter()
                .any(|task| task.id != task_id && task.filename == candidate);
            if !used_by_task && !self.output_dir.join(&candidate).exists() {
                return candidate;
            }
        }
        unreachable!("u64 filename counter exhausted")
    }

    /// Schedules an automatic retry with exponential backoff. Returns false when
    /// retries are exhausted or disabled, in which case the failure is final.
    fn schedule_retry(&mut self, task_id: &str) -> bool {
        let max_retries = self.config.max_retries;
        let base_delay = self.config.retry_delay_secs;
        let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) else {
            return false;
        };
        if task.retry_count >= max_retries {
            return false;
        }
        task.retry_count += 1;
        let factor = 1u64 << (task.retry_count - 1).min(8);
        let delay = base_delay.saturating_mul(factor).min(MAX_RETRY_DELAY_SECS);
        task.retry_at = Some(Instant::now() + Duration::from_secs(delay));
        true
    }

    /// Starts tasks whose automatic retry time has arrived.
    fn process_scheduled_retries(&mut self) {
        let now = Instant::now();
        let due: Vec<String> = self
            .tasks
            .iter()
            .filter(|task| task.retry_at.is_some_and(|at| at <= now))
            .map(|task| task.id.clone())
            .collect();
        for id in due {
            let mut probe = false;
            if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                task.retry_at = None;
                if task.filename == "probing..." {
                    task.status = Status::Probing;
                    probe = true;
                } else {
                    task.status = Status::Paused;
                }
            }
            if probe {
                self.start_probe(&id);
            } else {
                self.try_start_download(&id);
            }
        }
    }

    /// A worker that panicked (or otherwise exited without sending a terminal
    /// event) would leave its task active forever and hold a concurrency slot.
    /// Mark such tasks as failed so the queue keeps moving.
    fn recover_stalled_workers(&mut self, task_ids: Vec<String>) {
        const MESSAGE: &str = "Worker berhenti tanpa hasil (kemungkinan crash internal)";
        for id in task_ids {
            let mut filename = None;
            if let Some(task) = self.tasks.iter_mut().find(|task| task.id == id) {
                if task.status.is_active()
                    && task.worker.as_ref().is_some_and(|worker| worker.is_finished())
                {
                    task.worker = None;
                    task.cancel_token = None;
                    task.speed_bps = 0.0;
                    task.status = Status::Error(MESSAGE.to_string());
                    filename = Some(task.filename.clone());
                } else if task.status == Status::Probing
                    && task
                        .probe_worker
                        .as_ref()
                        .is_some_and(|worker| worker.is_finished())
                {
                    task.probe_worker = None;
                    task.status = Status::Error(MESSAGE.to_string());
                    filename = Some(task.filename.clone());
                }
            }
            let Some(filename) = filename else {
                continue;
            };
            report_db_error(
                "menyimpan status error worker",
                self.db.update_status(&id, "error"),
            );
            let retrying = self.schedule_retry(&id);
            if self.config.notifications && !retrying {
                notify::notify_download_error(&filename, MESSAGE);
            }
            self.fill_queue();
        }
    }

    fn handle_event(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Probed { task_id, info } => {
                let filename = self.unique_filename(&task_id, &info.filename);
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                    task.probe_worker.take();
                    task.filename = filename.clone();
                    task.total_size = info.total_size;
                    task.accept_ranges = info.accept_ranges;
                    report_db_error(
                        "menyimpan metadata unduhan",
                        self.db.update_info(
                            &task_id,
                            &filename,
                            info.total_size,
                            info.accept_ranges,
                        ),
                    );
                }
                self.try_start_download(&task_id);
            }
            DownloadEvent::ProbeFailed { task_id, error } => {
                let mut filename = String::new();
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                    task.probe_worker.take();
                    task.status = Status::Error(error.clone());
                    filename = task.filename.clone();
                    report_db_error(
                        "menyimpan status error probe",
                        self.db.update_status(&task_id, "error"),
                    );
                }
                let retrying = !filename.is_empty() && self.schedule_retry(&task_id);
                if self.config.notifications && !filename.is_empty() && !retrying {
                    notify::notify_download_error(&filename, &error);
                }
            }
            DownloadEvent::Started { task_id, num_chunks } => {
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                    task.num_chunks = num_chunks.max(1);
                    task.chunk_progress = vec![0; task.num_chunks];
                    let chunk_size = task.total_size / task.num_chunks as u64;
                    task.chunk_sizes = (0..task.num_chunks)
                        .map(|index| {
                            if index + 1 == task.num_chunks {
                                task.total_size - chunk_size * (task.num_chunks - 1) as u64
                            } else {
                                chunk_size
                            }
                        })
                        .collect();
                    task.downloaded = 0;
                    task.speed_bps = 0.0;
                    task.last_total = 0;
                    task.last_time = Instant::now();
                }
            }
            DownloadEvent::ChunkProgress {
                task_id,
                chunk_index,
                downloaded,
            } => {
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                    if chunk_index < task.chunk_progress.len() {
                        task.chunk_progress[chunk_index] = downloaded;
                    }
                    task.downloaded = task
                        .chunk_progress
                        .iter()
                        .copied()
                        .fold(0u64, u64::saturating_add);
                    if task.downloaded % 1_048_576 < 65_536 {
                        report_db_error(
                            "menyimpan progres unduhan",
                            self.db.update_progress(
                                &task_id,
                                task.downloaded,
                                task.total_size,
                            ),
                        );
                    }
                }
            }
            DownloadEvent::Merging { task_id } => {
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                    task.status = Status::Merging;
                    task.speed_bps = 0.0;
                }
            }
            DownloadEvent::Completed {
                task_id,
                downloaded,
            } => {
                let mut filename = String::new();
                let mut display_size = String::new();
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                    task.status = Status::Completed;
                    task.speed_bps = 0.0;
                    task.downloaded = downloaded;
                    if task.total_size == 0 {
                        task.total_size = downloaded;
                    }
                    filename = task.filename.clone();
                    display_size = format_bytes(downloaded);
                    task.cancel_token = None;
                    task.worker.take();
                    report_db_error(
                        "menyimpan status selesai",
                        self.db.update_status(&task_id, "completed"),
                    );
                    report_db_error(
                        "menyimpan progres selesai",
                        self.db.update_progress(&task_id, downloaded, task.total_size),
                    );
                }
                if self.config.notifications && !filename.is_empty() {
                    notify::notify_download_complete(&filename, &display_size);
                }
                self.fill_queue();
            }
            DownloadEvent::Paused { task_id } => {
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                    task.status = Status::Paused;
                    task.speed_bps = 0.0;
                    task.cancel_token = None;
                    task.worker.take();
                    report_db_error(
                        "menyimpan status jeda",
                        self.db.update_status(&task_id, "paused"),
                    );
                    report_db_error(
                        "menyimpan progres jeda",
                        self.db.update_progress(&task_id, task.downloaded, task.total_size),
                    );
                }
                self.fill_queue();
            }
            DownloadEvent::Error { task_id, msg } => {
                let mut filename = String::new();
                let was_pausing = self
                    .tasks
                    .iter()
                    .find(|task| task.id == task_id)
                    .is_some_and(|task| task.status == Status::Pausing);
                if let Some(task) = self.tasks.iter_mut().find(|task| task.id == task_id) {
                    task.status = if was_pausing {
                        Status::Paused
                    } else {
                        filename = task.filename.clone();
                        Status::Error(msg.clone())
                    };
                    task.speed_bps = 0.0;
                    task.cancel_token = None;
                    task.worker.take();
                    report_db_error(
                        "menyimpan status tugas",
                        self.db.update_status(
                            &task_id,
                            if was_pausing { "paused" } else { "error" },
                        ),
                    );
                    report_db_error(
                        "menyimpan progres tugas",
                        self.db.update_progress(&task_id, task.downloaded, task.total_size),
                    );
                }
                let retrying = !filename.is_empty() && self.schedule_retry(&task_id);
                if self.config.notifications && !filename.is_empty() && !retrying {
                    notify::notify_download_error(&filename, &msg);
                }
                self.fill_queue();
            }
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.clipboard_cancel.cancel();
        self.socket_cancel.cancel();
        for task in &mut self.tasks {
            if let Some(token) = &task.cancel_token {
                token.cancel();
            }
            if let Some(worker) = task.probe_worker.take() {
                worker.abort();
            }
        }
    }
}

struct TerminalCleanup;

impl Drop for TerminalCleanup {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, LeaveAlternateScreen, Show);
    }
}

fn report_db_error(operation: &str, result: Result<()>) {
    if let Err(error) = result {
        eprintln!("  ⚠ Gagal {operation}: {error:#}");
    }
}

fn is_http_url(value: &str) -> bool {
    url::Url::parse(value)
        .map(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
        .unwrap_or(false)
}

pub fn format_bytes(bytes: u64) -> String {
    const GB: f64 = 1_073_741_824.0;
    const MB: f64 = 1_048_576.0;
    const KB: f64 = 1_024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.2} GiB", value / GB)
    } else if value >= MB {
        format!("{:.1} MiB", value / MB)
    } else if value >= KB {
        format!("{:.1} KiB", value / KB)
    } else {
        format!("{} B", bytes)
    }
}

/// Shortens `value` to at most `limit` characters (not bytes), appending "..."
/// when truncated. Slicing by byte index would panic on multi-byte UTF-8.
pub fn truncate_chars(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    let kept: String = value.chars().take(limit.saturating_sub(3)).collect();
    format!("{kept}...")
}

pub fn format_speed(bytes_per_second: f64) -> String {
    if bytes_per_second >= 1_048_576.0 {
        format!("{:.1} MiB/s", bytes_per_second / 1_048_576.0)
    } else if bytes_per_second >= 1_024.0 {
        format!("{:.1} KiB/s", bytes_per_second / 1_024.0)
    } else if bytes_per_second > 0.0 {
        format!("{:.0} B/s", bytes_per_second)
    } else {
        "--".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_url_validation_rejects_bad_schemes_and_missing_hosts() {
        assert!(is_http_url("https://example.com/file.zip"));
        assert!(is_http_url("http://127.0.0.1:8080/file"));
        assert!(!is_http_url("ftp://example.com/file"));
        assert!(!is_http_url("http://"));
        assert!(!is_http_url("not a URL"));
    }

    #[test]
    fn progress_is_clamped() {
        let task = DownloadTask {
            id: "test".to_string(),
            url: "https://example.com/file".to_string(),
            filename: "file".to_string(),
            total_size: 10,
            downloaded: 15,
            status: Status::Downloading,
            num_chunks: 1,
            accept_ranges: false,
            chunk_progress: vec![],
            chunk_sizes: vec![],
            speed_bps: 0.0,
            output_dir: PathBuf::new(),
            cancel_token: None,
            worker: None,
            probe_worker: None,
            last_total: 0,
            last_time: Instant::now(),
                retry_count: 0,
                retry_at: None,
        };
        assert_eq!(task.progress(), 1.0);
    }
}
