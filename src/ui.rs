use ratatui::{prelude::*, widgets::*};
use crate::app::{format_bytes, format_speed, App, Status};

pub fn draw(frame: &mut Frame, app: &App) {
    let t = &app.theme;
    let chunks = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(8), Constraint::Length(3)])
        .split(frame.area());

    draw_header(frame, chunks[0], app);
    draw_main(frame, chunks[1], app);
    draw_footer(frame, chunks[2], t);

    if app.show_add_dialog { draw_add_dialog(frame, app); }
    if app.show_delete_confirm { draw_delete_confirm(frame, app); }
    if app.show_clear_completed_confirm { draw_clear_completed_confirm(frame, app); }
    if app.show_config_info { draw_config_info(frame, app); }
    if app.show_stats { draw_stats(frame, app); } // ★ NEW
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let active = app.tasks.iter().filter(|t| t.status.is_active()).count();
    let bw = if app.config.bandwidth_limit_mbps > 0.0 {
        format!(" | {:.1}Mbps", app.config.bandwidth_limit_mbps)
    } else { String::new() };

    frame.render_widget(
        Paragraph::new(format!("  ⬇  DLM v0.6  [{} active/{} max{}]", active, app.config.max_concurrent, bw))
            .style(Style::default().fg(t.header).add_modifier(Modifier::BOLD))
            .block(Block::default().borders(Borders::ALL)),
        area,
    );
}

fn draw_main(frame: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    if app.tasks.is_empty() {
        frame.render_widget(
            Paragraph::new("\n\n    Belum ada download.\n    [a] Add URL  |  Copy URL ke clipboard  |  Browser extension")
                .style(Style::default().fg(t.muted)).alignment(Alignment::Center)
                .block(Block::default().borders(Borders::ALL).title(" Downloads ")),
            area,
        );
        return;
    }

    let lh = (app.tasks.len() as u16 + 2).min(area.height / 2);
    let layout = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(lh), Constraint::Min(4)]).split(area);
    draw_list(frame, layout[0], app);
    draw_detail(frame, layout[1], app);
}

fn draw_list(frame: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let items: Vec<ListItem> = app.tasks.iter().enumerate().map(|(i, task)| {
        let icon = match &task.status {
            Status::Probing => "🔍", Status::Queued => "⏳",
            Status::Downloading => "⏬", Status::Paused => "⏸ ",
            Status::Merging => "🔧", Status::Completed => "✅",
            Status::Error(_) => "❌",
        };
        let pct = if task.total_size > 0 { format!("{:>5.1}%", task.progress() * 100.0) }
                  else { "  --  ".to_string() };
        let size = if task.total_size > 0 {
            format!("{}/{}", format_bytes(task.downloaded), format_bytes(task.total_size))
        } else { format_bytes(task.downloaded) };
        let speed = if task.status.is_active() { format_speed(task.speed_bps) } else { "--".to_string() };
        let name = truncate(&task.filename, 29);
        let line = format!(" {} {:<30}  {}  {:>14}  {:>8}", icon, name, pct, size, speed);
        let style = if i == app.selected {
            Style::default().fg(Color::White).bg(t.selected_bg).add_modifier(Modifier::BOLD)
        } else {
            match &task.status {
                Status::Completed => Style::default().fg(t.success),
                Status::Error(_) => Style::default().fg(t.error),
                Status::Downloading => Style::default().fg(t.warning),
                Status::Paused => Style::default().fg(t.muted),
                _ => Style::default(),
            }
        };
        ListItem::new(line).style(style)
    }).collect();

    let active = app.tasks.iter().filter(|t| t.status.is_active()).count();
    frame.render_widget(
        List::new(items).block(Block::default().borders(Borders::ALL)
            .title(format!(" Downloads ({}) [{} active/{}] ", app.tasks.len(), active, app.config.max_concurrent))),
        area,
    );
}

fn draw_detail(frame: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let task = match app.tasks.get(app.selected) { Some(t) => t, None => return };
    let block = Block::default().borders(Borders::ALL).title(format!(" {} ", task.filename));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)])
        .split(inner);

    let url = truncate(&task.url, 57);
    frame.render_widget(Paragraph::new(format!(" 🔗 {}", url)).style(Style::default().fg(t.muted)), rows[0]);

    let progress = task.progress();
    let label = match &task.status {
        Status::Probing => "  Probing...  ".into(), Status::Queued => "  Queued  ".into(),
        Status::Paused => format!("  {:.1}% PAUSED  ", progress * 100.0),
        Status::Completed => "  100%  ".into(),
        Status::Error(e) => format!("  ERROR: {}  ", e),
        _ => format!("  {:.1}%  ", progress * 100.0),
    };
    let color = match &task.status {
        Status::Completed => t.success, Status::Error(_) => t.error,
        Status::Paused => t.warning, _ => t.progress,
    };
    frame.render_widget(
        Gauge::default().gauge_style(Style::default().fg(color).bg(t.progress_bg)).ratio(progress).label(label),
        rows[1],
    );

    let stats = if task.status.is_active() {
        let eta = task.eta_secs().map(|s| format!("ETA {:02}:{:02}", s/60, s%60)).unwrap_or("ETA --:--".into());
        format!(" ⚡ {}  {}  {}", format_speed(task.speed_bps), format_bytes(task.downloaded), eta)
    } else { format!(" {} total", format_bytes(task.downloaded)) };
    frame.render_widget(Paragraph::new(stats).style(Style::default().fg(t.warning)), rows[2]);

    if task.num_chunks > 1 && !task.chunk_progress.is_empty() {
        let mut line = String::new();
        for i in 0..task.num_chunks {
            let d = task.chunk_progress.get(i).copied().unwrap_or(0);
            let s = task.chunk_sizes.get(i).copied().unwrap_or(1);
            // Clamp wajib: downloaded yang sesaat melampaui ukuran chunk
            // (event progress dari worker yang hampir error) membuat
            // `10 - filled` underflow dan meledakkan TUI.
            let pct = if s > 0 { (d as f64 / s as f64).clamp(0.0, 1.0) } else { 0.0 };
            let filled = (pct * 10.0) as usize;
            line.push_str(&format!(" C{}[{}{}] {:>3.0}%", i, "█".repeat(filled), "░".repeat(10-filled), pct*100.0));
        }
        frame.render_widget(Paragraph::new(line).style(Style::default().fg(t.info)), rows[3]);
    }
}

fn draw_footer(frame: &mut Frame, area: Rect, t: &crate::theme::Theme) {
    frame.render_widget(
        Paragraph::new("[a]Add [↑↓]Nav [p]Pause [r]Retry [d]Del [c]Clear done [s]Stats [i]Info [q]Quit")
            .style(Style::default().fg(t.muted)).block(Block::default().borders(Borders::ALL)),
        area,
    );
}

// ── Dialogs ──

fn draw_add_dialog(frame: &mut Frame, app: &App) {
    let area = centered_rect(60, 7, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let block = Block::default().borders(Borders::ALL).title(" Add Download ").style(Style::default().fg(t.success));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1), Constraint::Length(1)]).split(inner);
    frame.render_widget(Paragraph::new(" URL:").style(Style::default().fg(t.warning)), rows[0]);
    frame.render_widget(Paragraph::new(format!(" {}█", app.url_input)), rows[1]);
    frame.render_widget(Paragraph::new(" [Enter] Confirm  [Esc] Cancel").style(Style::default().fg(t.muted)), rows[2]);
}

fn draw_delete_confirm(frame: &mut Frame, app: &App) {
    let area = centered_rect(40, 5, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let name = app.tasks.get(app.selected).map(|t| t.filename.as_str()).unwrap_or("?");
    let block = Block::default().borders(Borders::ALL).title(" Confirm ").style(Style::default().fg(t.error));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = Layout::default().direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)]).split(inner);
    let dn = truncate(name, 29);
    frame.render_widget(Paragraph::new(format!(" Hapus \"{}\"?", dn)), rows[0]);
    frame.render_widget(Paragraph::new(" [y] Yes  [n] No").style(Style::default().fg(t.muted)), rows[1]);
}

fn draw_clear_completed_confirm(frame: &mut Frame, app: &App) {
    let area = centered_rect(58, 6, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let count = app.tasks.iter().filter(|task| task.status == Status::Completed).count();
    let block = Block::default().borders(Borders::ALL)
        .title(" Hapus Download Selesai ")
        .style(Style::default().fg(t.error));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines = [
        format!(" Hapus {count} item selesai dari daftar?"),
        " File hasil download tetap disimpan.".to_string(),
        " [y] Hapus dari daftar  [n] Batal".to_string(),
    ];
    frame.render_widget(
        Paragraph::new(lines.join("\n")).style(Style::default().fg(Color::White)),
        inner,
    );
}

fn draw_config_info(frame: &mut Frame, app: &App) {
    let area = centered_rect(55, 15, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let block = Block::default().borders(Borders::ALL).title(" Config ").style(Style::default().fg(t.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cfg = &app.config;
    let bw = if cfg.bandwidth_limit_mbps > 0.0 { format!("{:.1} Mbps", cfg.bandwidth_limit_mbps) } else { "∞".into() };
    let lines = vec![
        format!("  📁 Dir       : {}", cfg.download_dir),
        format!("  🔀 Concurrent: {}", cfg.max_concurrent),
        format!("  📦 Chunks    : {}", cfg.num_chunks),
        format!("  📊 BW Limit  : {}", bw),
        format!("  🔔 Notify    : {}", cfg.notifications),
        format!("  📋 Clipboard : {}", cfg.clipboard_monitor),
        format!("  📥 Auto-add  : {}", cfg.clipboard_auto_add),
        format!("  🌐 Socket    : {}", cfg.socket_server),
        format!("  🔌 Socket path: {}", crate::server::socket_path().display()),
        format!("  🖥️  Hyprland  : {}", cfg.hyprland.enabled),
        String::new(),
        "  [any key] Close".into(),
    ];
    frame.render_widget(Paragraph::new(lines.join("\n")), inner);
}

// ★ NEW: Stats overlay
fn draw_stats(frame: &mut Frame, app: &App) {
    let area = centered_rect(50, 16, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let block = Block::default().borders(Borders::ALL)
        .title(" 📊 Statistics ").style(Style::default().fg(t.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let s = &app.stats;
    let lines = vec![
        format!("  Total Downloads : {}", s.total_downloads),
        format!("  ✅ Completed    : {}", s.completed),
        format!("  ❌ Failed       : {}", s.failed),
        format!("  ⏸  Paused       : {}", s.paused),
        format!("  ⏳ Queued       : {}", s.queued),
        String::new(),
        format!("  Total Downloaded: {}", format_bytes(s.total_bytes)),
        format!("  Largest File    : {} ({})", s.largest_file, format_bytes(s.largest_size)),
        String::new(),
        format!("  Today Downloads : {}", s.today_downloads),
        format!("  Today Data      : {}", format_bytes(s.today_bytes)),
        String::new(),
        "  [any key] Close".into(),
    ];
    frame.render_widget(Paragraph::new(lines.join("\n")).style(Style::default().fg(Color::White)), inner);
}

fn centered_rect(pct: u16, h: u16, r: Rect) -> Rect {
    let w = r.width * pct / 100;
    Rect::new(r.x + (r.width.saturating_sub(w)) / 2, r.y + (r.height.saturating_sub(h)) / 2, w, h)
}

/// Potong string ke maksimal `max` byte tanpa memutus karakter UTF-8.
///
/// Slicing byte langsung (`&s[..27]`) akan panic kalau posisi potong jatuh di
/// tengah karakter multi-byte — dan nama file dari Content-Disposition bebas
/// berisi UTF-8 (mis. "Laporan ✓.zip"), jadi pemotongan wajib lewat sini.
pub fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::truncate;

    #[test]
    fn keeps_short_text_untouched() {
        assert_eq!(truncate("video.mp4", 30), "video.mp4");
    }

    #[test]
    fn truncates_ascii_and_appends_ellipsis() {
        assert_eq!(truncate("0123456789", 6), "012345…");
    }

    #[test]
    fn never_splits_a_multibyte_char() {
        // "✓" = 3 byte. Potong di tengah karakter harus mundur ke batas aman,
        // bukan panic seperti `&s[..4]`.
        let name = "ab✓cd.zip";
        for max in 0..=name.len() + 2 {
            let out = truncate(name, max);
            assert!(out.chars().all(|c| !c.is_control()));
            // Tidak pernah lebih panjang dari batas + ellipsis (1 char).
            assert!(out.chars().count() <= max + 1);
        }
        assert_eq!(truncate("Laporan ✓.zip", 9), "Laporan …");
    }

    #[test]
    fn handles_emoji_and_zero_width() {
        // "🎬" = 4 byte, jadi batas 4 jatuh pas di akhir karakter pertama.
        assert_eq!(truncate("🎬🎬🎬🎬", 4), "🎬…");
        // Batas 3 dan 5 jatuh di tengah karakter -> mundur ke batas aman.
        assert_eq!(truncate("🎬🎬🎬🎬", 3), "…");
        assert_eq!(truncate("🎬🎬🎬🎬", 5), "🎬…");
        assert_eq!(truncate("", 5), "");
    }
}
