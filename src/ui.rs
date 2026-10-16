use ratatui::{prelude::*, widgets::*};

use crate::app::{format_bytes, format_speed, App, Status};

pub fn draw(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Min(8),   // List + Detail
            Constraint::Length(3), // Footer
        ])
        .split(frame.area());

    draw_header(frame, chunks[0]);
    draw_main(frame, chunks[1], app);
    draw_footer(frame, chunks[2]);

    // Overlays
    if app.show_add_dialog {
        draw_add_dialog(frame, app);
    }
    if app.show_delete_confirm {
        draw_delete_confirm(frame, app);
    }
}

fn draw_header(frame: &mut Frame, area: Rect) {
    let header = Paragraph::new(format!(
        "  ⬇  DLM v0.4 — Queue Manager  ({} active / {} max)",
        app_active_count_placeholder(),
        2
    ))
    .style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
    .block(Block::default().borders(Borders::ALL));
    frame.render_widget(header, area);
}

// Helper untuk header (count dihitung di draw_main)
fn app_active_count_placeholder() -> String {
    "?".to_string()
}

fn draw_main(frame: &mut Frame, area: Rect, app: &App) {
    if app.tasks.is_empty() {
        let empty = Paragraph::new(
            "\n\n    Belum ada download.\n    Tekan [a] untuk menambah URL.",
        )
        .style(Style::default().fg(Color::DarkGray))
        .alignment(Alignment::Center)
        .block(Block::default().borders(Borders::ALL).title(" Downloads "));
        frame.render_widget(empty, area);
        return;
    }

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(app.tasks.len() as u16 + 2), // List
            Constraint::Min(4),                              // Detail
        ])
        .split(area);

    draw_list(frame, layout[0], app);
    draw_detail(frame, layout[1], app);
}

fn draw_list(frame: &mut Frame, area: Rect, app: &App) {
    let items: Vec<ListItem> = app
        .tasks
        .iter()
        .enumerate()
        .map(|(i, task)| {
            let icon = match &task.status {
                Status::Probing => "🔍",
                Status::Queued => "⏳",
                Status::Downloading => "⏬",
                Status::Paused => "⏸ ",
                Status::Merging => "🔧",
                Status::Completed => "✅",
                Status::Error(_) => "❌",
            };

            let pct = if task.total_size > 0 {
                format!("{:>5.1}%", task.progress() * 100.0)
            } else {
                "  --  ".to_string()
            };

            let size = if task.total_size > 0 {
                format!(
                    "{}/{}",
                    format_bytes(task.downloaded),
                    format_bytes(task.total_size)
                )
            } else {
                format_bytes(task.downloaded)
            };

            let speed = if task.status.is_active() {
                format_speed(task.speed_bps)
            } else {
                "--".to_string()
            };

            let name = if task.filename.len() > 30 {
                format!("{}...", &task.filename[..27])
            } else {
                task.filename.clone()
            };

            let line = format!(
                " {} {:<30}  {}  {:>14}  {:>8}",
                icon, name, pct, size, speed
            );

            let style = if i == app.selected {
                Style::default()
                    .fg(Color::White)
                    .bg(Color::Blue)
                    .add_modifier(Modifier::BOLD)
            } else {
                match &task.status {
                    Status::Completed => Style::default().fg(Color::Green),
                    Status::Error(_) => Style::default().fg(Color::Red),
                    Status::Downloading => Style::default().fg(Color::Yellow),
                    Status::Paused => Style::default().fg(Color::DarkGray),
                    _ => Style::default(),
                }
            };

            ListItem::new(line).style(style)
        })
        .collect();

    let active = app.tasks.iter().filter(|t| t.status.is_active()).count();
    let title = format!(
        " Downloads ({})  [{} active/{} max] ",
        app.tasks.len(),
        active,
        app.max_concurrent
    );

    let list = List::new(items).block(Block::default().borders(Borders::ALL).title(title));
    frame.render_widget(list, area);
}

fn draw_detail(frame: &mut Frame, area: Rect, app: &App) {
    let task = match app.tasks.get(app.selected) {
        Some(t) => t,
        None => return,
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Detail: {} ", task.filename));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // URL
            Constraint::Length(1), // Progress bar
            Constraint::Length(1), // Stats
            Constraint::Min(1),   // Chunk bars
        ])
        .split(inner);

    // URL
    let url = if task.url.len() > 60 {
        format!("{}...", &task.url[..57])
    } else {
        task.url.clone()
    };
    frame.render_widget(
        Paragraph::new(format!(" 🔗 {}", url)).style(Style::default().fg(Color::DarkGray)),
        rows[0],
    );

    // Progress bar
    let progress = task.progress();
    let label = match &task.status {
        Status::Probing => "  Probing...  ".to_string(),
        Status::Queued => "  Queued  ".to_string(),
        Status::Paused => format!("  {:.1}% PAUSED  ", progress * 100.0),
        Status::Completed => "  100%  ".to_string(),
        Status::Error(e) => format!("  ERROR: {}  ", e),
        _ => format!("  {:.1}%  ", progress * 100.0),
    };
    let color = match &task.status {
        Status::Completed => Color::Green,
        Status::Error(_) => Color::Red,
        Status::Paused => Color::Yellow,
        _ => Color::Blue,
    };
    let gauge = Gauge::default()
        .gauge_style(Style::default().fg(color).bg(Color::DarkGray))
        .ratio(progress)
        .label(label);
    frame.render_widget(gauge, rows[1]);

    // Stats
    let stats = if task.status.is_active() {
        let eta = task
            .eta_secs()
            .map(|s| format!("ETA {:02}:{:02}", s / 60, s % 60))
            .unwrap_or_else(|| "ETA --:--".to_string());
        format!(
            " ⚡ {}  {}  {}",
            format_speed(task.speed_bps),
            format_bytes(task.downloaded),
            eta
        )
    } else {
        format!(" {} total", format_bytes(task.downloaded))
    };
    frame.render_widget(
        Paragraph::new(stats).style(Style::default().fg(Color::Yellow)),
        rows[2],
    );

    // Per-chunk bars (compact, 2 per line)
    if task.num_chunks > 1 && !task.chunk_progress.is_empty() {
        let mut line = String::new();
        for i in 0..task.num_chunks {
            let d = task.chunk_progress.get(i).copied().unwrap_or(0);
            let t = task.chunk_sizes.get(i).copied().unwrap_or(1);
            let pct = if t > 0 { d as f64 / t as f64 } else { 0.0 };
            let bar_len = 10;
            let filled = (pct * bar_len as f64) as usize;
            line.push_str(&format!(
                " C{}[{}{}] {:>3.0}% ",
                i,
                "█".repeat(filled),
                "░".repeat(bar_len - filled),
                pct * 100.0
            ));
        }
        frame.render_widget(
            Paragraph::new(line).style(Style::default().fg(Color::Cyan)),
            rows[3],
        );
    }
}

fn draw_footer(frame: &mut Frame, area: Rect) {
    let footer = Paragraph::new(
        "  [a] Add  [↑↓] Navigate  [p] Pause/Resume  [d] Delete  [q] Quit",
    )
    .style(Style::default().fg(Color::DarkGray))
    .block(Block::default().borders(Borders::ALL));
    frame.render_widget(footer, area);
}

// ── Dialogs ──

fn draw_add_dialog(frame: &mut Frame, app: &App) {
    let area = centered_rect(60, 7, frame.area());

    // Clear background
    frame.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Add Download ")
        .style(Style::default().fg(Color::Green));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new(" URL:").style(Style::default().fg(Color::Yellow)),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new(format!(" {}█", app.url_input))
            .style(Style::default().fg(Color::White)),
        rows[1],
    );
    frame.render_widget(
        Paragraph::new(" [Enter] Confirm   [Esc] Cancel")
            .style(Style::default().fg(Color::DarkGray)),
        rows[2],
    );
}

fn draw_delete_confirm(frame: &mut Frame, app: &App) {
    let area = centered_rect(40, 5, frame.area());
    frame.render_widget(Clear, area);

    let name = app
        .tasks
        .get(app.selected)
        .map(|t| t.filename.as_str())
        .unwrap_or("?");

    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Confirm Delete ")
        .style(Style::default().fg(Color::Red));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(inner);

    let display_name = if name.len() > 30 {
        format!("{}...", &name[..27])
    } else {
        name.to_string()
    };

    frame.render_widget(
        Paragraph::new(format!(" Hapus \"{}\"?", display_name))
            .style(Style::default().fg(Color::White)),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new(" [y] Yes   [n/Esc] No")
            .style(Style::default().fg(Color::DarkGray)),
        rows[1],
    );
}

fn centered_rect(percent_x: u16, height: u16, r: Rect) -> Rect {
    let width = r.width * percent_x / 100;
    let x = r.x + (r.width.saturating_sub(width)) / 2;
    let y = r.y + (r.height.saturating_sub(height)) / 2;
    Rect::new(x, y, width, height)
}
