use ratatui::{prelude::*, widgets::*};

use crate::app::{format_bytes, format_speed, AppState, DownloadStatus};

pub fn draw(frame: &mut Frame, state: &AppState) {
    // Dynamic layout: lebih banyak chunk = lebih banyak baris
    let num_chunk_rows = if state.num_chunks > 1 {
        state.num_chunks as u16
    } else {
        0
    };

    let mut constraints = vec![
        Constraint::Length(3), // Header
        Constraint::Length(2), // Filename
        Constraint::Length(1), // URL
        Constraint::Length(1), // Connections
        Constraint::Length(1), // Spacer
        Constraint::Length(3), // Main progress
        Constraint::Length(1), // Stats
    ];

    if num_chunk_rows > 0 {
        constraints.push(Constraint::Length(1)); // Spacer
        for _ in 0..num_chunk_rows {
            constraints.push(Constraint::Length(1)); // Per-chunk bar
        }
    }

    constraints.push(Constraint::Min(1));   // Filler
    constraints.push(Constraint::Length(3)); // Footer

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(frame.area());

    let mut row = 0;

    // ── Header ──
    let header = Paragraph::new("  ⬇  DLM v0.3 — Pause/Resume Download Manager")
        .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(header, chunks[row]);
    row += 1;

    // ── Filename ──
    let filename = state
        .file_info
        .as_ref()
        .map(|f| f.filename.as_str())
        .unwrap_or("Connecting...");
    frame.render_widget(
        Paragraph::new(format!("  📄  {}", filename))
            .style(Style::default().add_modifier(Modifier::BOLD)),
        chunks[row],
    );
    row += 1;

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
        chunks[row],
    );
    row += 1;

    // ── Connections ──
    let conn_info = if state.num_chunks > 1 {
        format!("  🔀  {} parallel connections", state.num_chunks)
    } else {
        "  🔗  Single connection".to_string()
    };
    frame.render_widget(
        Paragraph::new(conn_info).style(Style::default().fg(Color::Magenta)),
        chunks[row],
    );
    row += 1;

    // Spacer
    row += 1;

    // ── Main Progress Bar ──
    let progress = state.progress();
    let gauge_label = match &state.status {
        DownloadStatus::Merging => "  Merging...  ".to_string(),
        DownloadStatus::Paused => format!("  {:.1}% (PAUSED)  ", progress * 100.0),
        DownloadStatus::Completed => "  100%  ".to_string(),
        _ if state.total_size > 0 => format!("  {:.1}%  ", progress * 100.0),
        _ if state.total_downloaded > 0 => {
            format!("  {}  ", format_bytes(state.total_downloaded))
        }
        _ => "  Waiting...  ".to_string(),
    };

    let gauge_color = match &state.status {
        DownloadStatus::Completed => Color::Green,
        DownloadStatus::Error(_) => Color::Red,
        DownloadStatus::Paused => Color::Yellow,
        DownloadStatus::Merging => Color::Yellow,
        _ => Color::Blue,
    };

    let gauge = Gauge::default()
        .gauge_style(Style::default().fg(gauge_color).bg(Color::DarkGray))
        .ratio(progress)
        .label(gauge_label);
    frame.render_widget(gauge, chunks[row]);
    row += 1;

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
            format!(
                "  {}    ⚡ {}    {}",
                sizes,
                format_speed(state.speed_bps),
                state
                    .eta_secs()
                    .map(|s| format!("ETA {:02}:{:02}", s / 60, s % 60))
                    .unwrap_or_else(|| "ETA --:--".to_string())
            )
        }
        DownloadStatus::Paused => {
            format!(
                "  {} / {}    ⏸  PAUSED",
                format_bytes(state.total_downloaded),
                format_bytes(state.total_size)
            )
        }
        DownloadStatus::Merging => "  🔧  Menggabungkan chunks...".to_string(),
        DownloadStatus::Completed => {
            format!("  {} total", format_bytes(state.total_downloaded))
        }
        _ => String::new(),
    };
    frame.render_widget(
        Paragraph::new(stats_text).style(Style::default().fg(Color::Yellow)),
        chunks[row],
    );
    row += 1;

    // ── Per-Chunk Progress Bars ──
    if state.num_chunks > 1 {
        row += 1; // spacer

        for i in 0..state.num_chunks {
            let downloaded = state
                .chunk_progress
                .get(i)
                .copied()
                .unwrap_or(0);
            let total = state
                .chunk_sizes
                .get(i)
                .copied()
                .unwrap_or(1);

            let ratio = if total > 0 {
                (downloaded as f64 / total as f64).min(1.0)
            } else {
                0.0
            };

            let chunk_color = if ratio >= 1.0 {
                Color::Green
            } else if state.status == DownloadStatus::Paused {
                Color::Yellow
            } else {
                Color::Cyan
            };

            let label = format!(
                " C{} {:>5.1}%  {}/{}",
                i,
                ratio * 100.0,
                format_bytes(downloaded),
                format_bytes(total)
            );

            let bar = Gauge::default()
                .gauge_style(Style::default().fg(chunk_color).bg(Color::DarkGray))
                .ratio(ratio)
                .label(label);

            if row < chunks.len() {
                frame.render_widget(bar, chunks[row]);
            }
            row += 1;
        }
    }

    // ── Footer ──
    let footer_area = chunks[chunks.len() - 1];
    let hint = match &state.status {
        DownloadStatus::Downloading => "  [p] Pause  [q] Quit",
        DownloadStatus::Paused => "  [p] Resume  [q] Quit",
        DownloadStatus::Completed => "  [q] Quit  —  Download selesai!",
        DownloadStatus::Error(_) => "  [q] Quit  —  Terjadi kesalahan",
        DownloadStatus::Merging => "  ⏳  Tunggu, sedang merging...",
        _ => "  [q] Quit",
    };
    let footer = Paragraph::new(hint)
        .style(Style::default().fg(Color::DarkGray))
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(footer, footer_area);
}
