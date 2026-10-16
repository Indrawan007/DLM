use ratatui::{
    prelude::*,
    widgets::*,
};

use crate::app::{AppState, DownloadStatus};

pub fn draw(frame: &mut Frame, state: &AppState) {
    // ── Layout utama ──
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Min(10),  // Konten
            Constraint::Length(3), // Footer
        ])
        .split(frame.area());

    draw_header(frame, chunks[0]);
    draw_content(frame, chunks[1], state);
    draw_footer(frame, chunks[2], state);
}

fn draw_header(frame: &mut Frame, area: Rect) {
    let header = Paragraph::new("  ⬇  DLM v0.1 — Download Manager")
        .style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(header, area);
}

fn draw_content(frame: &mut Frame, area: Rect, state: &AppState) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Download Info ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // Filename
            Constraint::Length(1), // URL
            Constraint::Length(1), // Spacer
            Constraint::Length(3), // Progress bar
            Constraint::Length(1), // Stats (size, speed, ETA)
            Constraint::Length(1), // Spacer
            Constraint::Length(1), // Status
        ])
        .split(inner);

    // ── Filename ──
    let filename = state
        .file_info
        .as_ref()
        .map(|f| f.filename.as_str())
        .unwrap_or("Connecting...");
    frame.render_widget(
        Paragraph::new(format!("  📄  {}", filename))
            .style(Style::default().add_modifier(Modifier::BOLD)),
        rows[0],
    );

    // ── URL (truncated) ──
    let url = state
        .file_info
        .as_ref()
        .map(|f| f.url.as_str())
        .unwrap_or("");
    let display_url = if url.len() > 70 {
        format!("{}...", &url[..67])
    } else {
        url.to_string()
    };
    frame.render_widget(
        Paragraph::new(format!("  🔗  {}", display_url))
            .style(Style::default().fg(Color::DarkGray)),
        rows[1],
    );

    // ── Progress Bar ──
    let progress = state.progress();
    let gauge_label = if state.total > 0 {
        format!("  {:.1}%  ", progress * 100.0)
    } else if state.downloaded > 0 {
        format!("  {}  ", format_bytes(state.downloaded))
    } else {
        "  Waiting...  ".to_string()
    };

    let gauge_color = match &state.status {
        DownloadStatus::Completed => Color::Green,
        DownloadStatus::Error(_) => Color::Red,
        _ => Color::Blue,
    };

    let gauge = Gauge::default()
        .gauge_style(Style::default().fg(gauge_color).bg(Color::DarkGray))
        .ratio(progress)
        .label(gauge_label);
    frame.render_widget(gauge, rows[3]);

    // ── Stats ──
    let stats_text = match &state.status {
        DownloadStatus::Downloading => {
            let sizes = if state.total > 0 {
                format!(
                    "{} / {}",
                    format_bytes(state.downloaded),
                    format_bytes(state.total)
                )
            } else {
                format_bytes(state.downloaded)
            };
            let speed = format_speed(state.speed_bps);
            let eta = state
                .eta_secs()
                .map(|s| format!("ETA {:02}:{:02}", s / 60, s % 60))
                .unwrap_or_else(|| "ETA --:--".to_string());
            format!("  {}    ⚡ {}    {}", sizes, speed, eta)
        }
        DownloadStatus::Completed => {
            format!("  {} total", format_bytes(state.downloaded))
        }
        _ => String::new(),
    };
    frame.render_widget(
        Paragraph::new(stats_text).style(Style::default().fg(Color::Yellow)),
        rows[4],
    );

    // ── Status ──
    let (status_text, status_color) = match &state.status {
        DownloadStatus::Probing => ("🔍  Probing server...", Color::Blue),
        DownloadStatus::Downloading => ("⏬  Downloading", Color::Green),
        DownloadStatus::Completed => ("✅  Completed!", Color::Green),
        DownloadStatus::Error(msg) => {
            // Tampilkan error message di baris status
            let err = format!("❌  Error: {}", msg);
            // Kita return owned String, handle di bawah
            frame.render_widget(
                Paragraph::new(err).style(Style::default().fg(Color::Red)),
                rows[6],
            );
            return; // Early return karena sudah di-render
        }
    };
    frame.render_widget(
        Paragraph::new(format!("  {}", status_text))
            .style(Style::default().fg(status_color)),
        rows[6],
    );
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &AppState) {
    let hint = match &state.status {
        DownloadStatus::Completed => "  [q] Quit  —  Download selesai!",
        DownloadStatus::Error(_) => "  [q] Quit  —  Terjadi kesalahan",
        _ => "  [q] Quit  [Esc] Exit",
    };
    let footer = Paragraph::new(hint)
        .style(Style::default().fg(Color::DarkGray))
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(footer, area);
}

// ─── Helpers ───

fn format_bytes(bytes: u64) -> String {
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

fn format_speed(bps: f64) -> String {
    if bps >= 1_048_576.0 {
        format!("{:.1} MB/s", bps / 1_048_576.0)
    } else if bps >= 1_024.0 {
        format!("{:.1} KB/s", bps / 1_024.0)
    } else {
        format!("{:.0} B/s", bps)
    }
}
