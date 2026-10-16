use ratatui::{
    prelude::*,
    widgets::*,
};

use crate::app::App;

pub fn draw(frame: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),  // Header
            Constraint::Min(5),    // Download list
            Constraint::Length(3), // Footer / status bar
        ])
        .split(frame.area());

    // ── Header ──
    let header = Paragraph::new("  ⬇  DLM — Download Manager")
        .style(Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD))
        .block(Block::default().borders(Borders::ALL));
    frame.render_widget(header, chunks[0]);

    // ── Download List ──
    let items: Vec<ListItem> = app
        .tasks
        .iter()
        .map(|task| {
            let progress = task.progress();
            let bar_width = 30;
            let filled = (progress * bar_width as f64) as usize;
            let bar = format!(
                "[{}{}] {:>5.1}%",
                "█".repeat(filled),
                "░".repeat(bar_width - filled),
                progress * 100.0
            );

            let speed = format_speed(task.speed_bps);
            let eta = task
                .eta_secs()
                .map(|s| format!("ETA: {:02}:{:02}", s / 60, s % 60))
                .unwrap_or_else(|| "ETA: --:--".to_string());

            let status_icon = match &task.status {
                crate::download::task::Status::Downloading => "⏬",
                crate::download::task::Status::Paused => "⏸",
                crate::download::task::Status::Completed => "✅",
                crate::download::task::Status::Failed(_) => "❌",
                crate::download::task::Status::Queued => "⏳",
                crate::download::task::Status::Merging => "🔧",
            };

            let line = format!(
                " {} {}  {}  {}  {}",
                status_icon, task.filename, bar, speed, eta
            );

            let style = match &task.status {
                crate::download::task::Status::Completed => {
                    Style::default().fg(Color::Green)
                }
                crate::download::task::Status::Failed(_) => {
                    Style::default().fg(Color::Red)
                }
                crate::download::task::Status::Downloading => {
                    Style::default().fg(Color::Yellow)
                }
                _ => Style::default(),
            };

            ListItem::new(line).style(style)
        })
        .collect();

    let list = List::new(items)
        .block(
            Block::default()
                .title(" Downloads ")
                .borders(Borders::ALL),
        )
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED));

    frame.render_stateful_widget(list, chunks[1], &mut app.list_state.clone());

    // ── Footer ──
    let footer = Paragraph::new(
        " [a] Add  [p] Pause  [r] Resume  [d] Delete  [q] Quit  [?] Help",
    )
    .style(Style::default().fg(Color::DarkGray))
    .block(Block::default().borders(Borders::ALL));
    frame.render_widget(footer, chunks[2]);
}

fn format_speed(bps: f64) -> String {
    if bps >= 1_048_576.0 {
        format!("{:.1} MB/s", bps / 1_048_576.0)
    } else if bps >= 1024.0 {
        format!("{:.1} KB/s", bps / 1024.0)
    } else {
        format!("{:.0} B/s", bps)
    }
}
