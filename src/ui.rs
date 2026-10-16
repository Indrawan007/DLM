use ratatui::{prelude::*, widgets::*};

use crate::app::{format_bytes, format_speed, AppState, DownloadStatus};

pub fn draw(frame: &mut Frame, state: &AppState) {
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
    let header = Paragraph::new("  ⬇  DLM v0.2 — Multi-Chunk Download Manager")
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
            Constraint::Length(1), // Connections info
            Constraint::Length(1), // Spacer
            Constraint::Length(3), // Progress bar
            Constraint::Length(1), // Stats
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

    // ── URL ──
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

    // ── Connections info ──
    let conn_info = if state.num_chunks > 1 {
        let ranges = state
            .file_info
            .as_ref()
            .map(|f| f.accept_ranges)
            .unwrap_or(false);
        if ranges {
            format!(
                "  🔀  {} parallel connections  (Range: bytes)",
                state.num_chunks
            )
        } else {
            "  ⚠  Server tidak support Range — single connection".to_string()
        }
    } else {
        "  🔗  Single connection".to_string()
    };
    frame.render_widget(
        Paragraph::new(conn_info).style(Style::default().fg(Color::Magenta)),
        rows[2],
    );

    // ── Progress Bar ──
    let progress = state.progress();
    let gauge_label = match &state.status {
        DownloadStatus::Merging => "  Merging chunks...  ".to_string(),
        DownloadStatus::Completed => "  100%  ".to_string(),
        _ if state.total_size > 0 => {
            format!("  {:.1}%  ", progress * 100.0)
        }
        _ if state.total_downloaded > 0 => {
            format!("  {}  ", format_bytes(state.total_downloaded))
        }
        _ => "  Waiting...  ".to_string(),
    };

    let gauge_color = match &state.status {
        DownloadStatus::Completed => Color::Green,
        DownloadStatus::Error(_) => Color::Red,
        DownloadStatus::Merging => Color::Yellow,
        _ => Color::Blue,
    };

    let gauge = Gauge::default()
        .gauge_style(Style::default().fg(gauge_color).bg(Color::DarkGray))
        .ratio(progress)
        .label(gauge_label);
    frame.render_widget(gauge, rows[4]);

    // ── Stats ──
    let stats_text = match &state.status {
        DownloadStatus::Downloading => {
            let sizes = if state.total_size > 0 {
                format!(
                    "{} / {}",
                    format_bytes(state.total_downloaded),
                    format_bytes(state.total_size)
                )
            } else {
                format_bytes(state.total_downloaded)
            };
            let speed = format_speed(state.speed_bps);
            let eta = state
                .eta_secs()
                .map(|s| format!("ETA {:02}:{:02}", s / 60, s % 60))
                .unwrap_or_else(|| "ETA --:--".to_string());
            format!("  {}    ⚡ {}    {}", sizes, speed, eta)
        }
        DownloadStatus::Merging => {
            "  🔧  Menggabungkan chunks jadi satu file...".to_string()
        }
        DownloadStatus::Completed => {
            format!("  {} total", format_bytes(state.total_downloaded))
        }
        _ => String::new(),
    };
    frame.render_widget(
        Paragraph::new(stats_text).style(Style::default().fg(Color::Yellow)),
        rows[5],
    );

    // ── Status ──
    let (status_text, status_color) = match &state.status {
        DownloadStatus::Probing => ("🔍  Probing server...", Color::Blue),
        DownloadStatus::Downloading => ("⏬  Downloading", Color::Green),
        DownloadStatus::Merging => ("🔧  Merging chunks...", Color::Yellow),
        DownloadStatus::Completed => ("✅  Completed!", Color::Green),
        DownloadStatus::Error(msg) => {
            let err = format!("❌  Error: {}", msg);
            frame.render_widget(
                Paragraph::new(err).style(Style::default().fg(Color::Red)),
                rows[7],
            );
            return;
        }
    };
    frame.render_widget(
        Paragraph::new(format!("  {}", status_text))
            .style(Style::default().fg(status_color)),
        rows[7],
    );
}

fn draw_footer(frame: &mut Frame, area: Rect, state: &AppState) {
    let hint = match &state.status {
        DownloadStatus::Completed => "  [q] Quit  —  Download selesai!",
        DownloadStatus::Error(_) => "  [q] Quit  —  Terjadi kesalahan",
        DownloadStatus::Merging => "  ⏳  Tunggu, sedang merging...",
        _ => "  [q] Quit  [Esc] Exit",
    };
    let footer = Paragraph::new(hint)
        .style(Style::default().fg(Color::DarkGray))
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(footer, area);
}
