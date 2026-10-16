use anyhow::Result;
use crossterm::{
    event::{DisableMouseCapture, EnableMouseCapture, KeyCode, KeyEvent},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::prelude::*;
use std::io;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::config::Config;
use crate::download::engine::{DownloadEngine, DownloadEvent};
use crate::download::task::{DownloadTask, Status};
use crate::event::{Event, EventHandler};
use crate::ui;

pub struct App {
    pub config: Config,
    pub tasks: Vec<DownloadTask>,
    pub list_state: ratatui::widgets::ListState,
    pub engine: DownloadEngine,
    pub should_quit: bool,
}

impl App {
    pub async fn new(config: Config) -> Result<Self> {
        let temp_dir = config.download_dir.join(".dlm_tmp");
        let engine = DownloadEngine::new(temp_dir)?;

        Ok(Self {
            config,
            tasks: Vec::new(),
            list_state: ratatui::widgets::ListState::default(),
            engine,
            should_quit: false,
        })
    }

    pub async fn run(&mut self) -> Result<()> {
        // Setup terminal
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;

        let mut events = EventHandler::new(Duration::from_millis(100));
        let (dl_tx, mut dl_rx) = mpsc::channel::<DownloadEvent>(100);

        loop {
            // ── Render ──
            terminal.draw(|f| ui::draw(f, self))?;

            // ── Handle events ──
            tokio::select! {
                Some(event) = events.next() => {
                    match event {
                        Event::Key(key) => self.handle_key(key, dl_tx.clone()).await?,
                        Event::Tick => { /* update speed calculations, etc */ }
                        Event::Quit => self.should_quit = true,
                        _ => {}
                    }
                }
                Some(dl_event) = dl_rx.recv() => {
                    self.handle_download_event(dl_event);
                }
            }

            if self.should_quit {
                break;
            }
        }

        // Restore terminal
        disable_raw_mode()?;
        execute!(
            terminal.backend_mut(),
            LeaveAlternateScreen,
            DisableMouseCapture
        )?;
        terminal.show_cursor()?;

        Ok(())
    }

    fn handle_key(
        &mut self,
        key: KeyEvent,
        _dl_tx: mpsc::Sender<DownloadEvent>,
    ) -> Result<()> {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.should_quit = true,
            KeyCode::Char('a') => {
                // TODO: Buka dialog "Add URL"
                // self.show_add_dialog = true;
            }
            KeyCode::Char('p') => {
                // TODO: Pause selected download
            }
            KeyCode::Char('r') => {
                // TODO: Resume selected download
            }
            KeyCode::Char('d') => {
                // TODO: Delete selected download
            }
            KeyCode::Up => {
                let i = self.list_state.selected().unwrap_or(0).saturating_sub(1);
                self.list_state.select(Some(i));
            }
            KeyCode::Down => {
                let i = self.list_state.selected().unwrap_or(0) + 1;
                if i < self.tasks.len() {
                    self.list_state.select(Some(i));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn handle_download_event(&mut self, event: DownloadEvent) {
        match event {
            DownloadEvent::Progress {
                task_id,
                downloaded,
                speed_bps,
            } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.downloaded = downloaded;
                    task.speed_bps = speed_bps;
                }
            }
            DownloadEvent::Finished { task_id } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.status = Status::Completed;
                    task.speed_bps = 0.0;
                }
                // Kirim notifikasi desktop
                if let Some(task) = self.tasks.iter().find(|t| t.id == task_id) {
                    let _ = notify_rust::Notification::new()
                        .summary("Download Selesai")
                        .body(&task.filename)
                        .show();
                }
            }
            DownloadEvent::Error { task_id, message } => {
                if let Some(task) = self.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.status = Status::Failed(message);
                }
            }
            _ => {}
        }
    }
}
