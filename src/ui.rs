use crate::app::{format_bytes, format_duration, format_speed, App, Status};
use crate::diag;
use ratatui::{prelude::*, widgets::*};

pub fn draw(frame: &mut Frame, app: &App) {
    let t = &app.theme;
    // Footer tumbuh satu baris hanya kalau ada diagnostik untuk dilaporkan.
    let footer_height = if diag::latest().is_some() { 4 } else { 3 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(footer_height),
        ])
        .split(frame.area());

    draw_header(frame, chunks[0], app);
    draw_main(frame, chunks[1], app);
    draw_footer(frame, chunks[2], t);

    if app.show_add_dialog {
        draw_add_dialog(frame, app);
    }
    if app.show_delete_confirm {
        draw_delete_confirm(frame, app);
    }
    if app.show_clear_completed_confirm {
        draw_clear_completed_confirm(frame, app);
    }
    if app.show_config_info {
        draw_config_info(frame, app);
    }
    if app.show_stats {
        draw_stats(frame, app);
    } // ★ NEW
    if app.show_log {
        draw_log(frame, app);
    } // ★ NEW
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let active = app.tasks.iter().filter(|t| t.status.is_active()).count();
    let bw = if app.config.bandwidth_limit_mbps > 0.0 {
        format!(" | {:.1}Mbps", app.config.bandwidth_limit_mbps)
    } else {
        String::new()
    };

    frame.render_widget(
        Paragraph::new(format!(
            "  ⬇  DLM v{}  [{} active/{} max{}]",
            crate::VERSION,
            active,
            app.config.max_concurrent,
            bw
        ))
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

    // `as u16` pada usize besar akan overflow; pakai konversi yang jenuh.
    // Di-clamp ke tinggi area supaya terminal sangat pendek tetap aman.
    let rows_needed = u16::try_from(app.tasks.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let lh = rows_needed.min(area.height / 2).max(3).min(area.height);
    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(lh), Constraint::Min(4)])
        .split(area);
    draw_list(frame, layout[0], app);
    draw_detail(frame, layout[1], app);
}

fn draw_list(frame: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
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
            let name = fit_width(&task.filename, 30);
            let line = format!(" {} {}  {}  {:>14}  {:>9}", icon, name, pct, size, speed);
            let style = if i == app.selected {
                Style::default()
                    .fg(Color::White)
                    .bg(t.selected_bg)
                    .add_modifier(Modifier::BOLD)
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
        })
        .collect();

    let active = app.tasks.iter().filter(|t| t.status.is_active()).count();

    // ★ Scroll viewport. Tanpa offset, ratatui selalu merender List mulai dari
    // item 0: pada riwayat yang lebih panjang daripada panel, item yang sedang
    // dipilih tidak pernah terlihat walau navigasinya jalan — TUI terasa macet.
    let visible = area.height.saturating_sub(2).max(1) as usize;
    let offset = app
        .selected
        .saturating_sub(visible - 1)
        .min(app.tasks.len().saturating_sub(1));
    let hidden_below = app.tasks.len().saturating_sub(offset + visible);
    let hint = match (offset > 0, hidden_below > 0) {
        (true, true) => "↕",
        (true, false) => "↑",
        (false, true) => "↓",
        (false, false) => "",
    };

    let mut state = ListState::default().with_offset(offset);
    frame.render_stateful_widget(
        List::new(items).block(Block::default().borders(Borders::ALL).title(format!(
            " Downloads ({}) [{} active/{}] {} ",
            app.tasks.len(),
            active,
            app.config.max_concurrent,
            hint
        ))),
        area,
        &mut state,
    );
}

fn draw_detail(frame: &mut Frame, area: Rect, app: &App) {
    let t = &app.theme;
    let task = match app.tasks.get(app.selected) {
        Some(t) => t,
        None => return,
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {} ", task.filename));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    let url = truncate(&task.url, 57);
    frame.render_widget(
        Paragraph::new(format!(" 🔗 {}", url)).style(Style::default().fg(t.muted)),
        rows[0],
    );

    let progress = task.progress();
    let label = match &task.status {
        Status::Probing => "  Probing...  ".into(),
        Status::Queued => "  Queued  ".into(),
        Status::Paused => format!("  {:.1}% PAUSED  ", progress * 100.0),
        Status::Completed => "  100%  ".into(),
        Status::Error(e) => format!("  ERROR: {}  ", e),
        _ => format!("  {:.1}%  ", progress * 100.0),
    };
    let color = match &task.status {
        Status::Completed => t.success,
        Status::Error(_) => t.error,
        Status::Paused => t.warning,
        _ => t.progress,
    };
    frame.render_widget(
        Gauge::default()
            .gauge_style(Style::default().fg(color).bg(t.progress_bg))
            .ratio(progress)
            .label(label),
        rows[1],
    );

    let stats = if task.status.is_active() {
        let eta = task
            .eta_secs()
            .map(|s| format!("ETA {}", format_duration(s as f64)))
            .unwrap_or("ETA --:--".into());
        let mbps = task.speed_bps * 8.0 / 1_000_000.0;
        format!(
            " ⚡ {} ({:.1} Mbps)  {}  {}",
            format_speed(task.speed_bps),
            mbps,
            format_bytes(task.downloaded),
            eta
        )
    } else {
        format!(" {} total", format_bytes(task.downloaded))
    };
    frame.render_widget(
        Paragraph::new(stats).style(Style::default().fg(t.warning)),
        rows[2],
    );

    if task.num_chunks > 1 && !task.chunk_progress.is_empty() {
        let mut line = String::new();
        let overhead = if task.num_chunks > 10 { 11 } else { 10 };
        let per_chunk = (rows[3].width as usize)
            .checked_div(task.num_chunks)
            .unwrap_or(0);
        let bar_width = per_chunk.saturating_sub(overhead).min(10);
        for i in 0..task.num_chunks {
            let d = task.chunk_progress.get(i).copied().unwrap_or(0);
            let s = task.chunk_sizes.get(i).copied().unwrap_or(1);
            // Clamp wajib: downloaded yang sesaat melampaui ukuran chunk
            // (event progress dari worker yang hampir error) membuat
            // `bar_width - filled` underflow dan meledakkan TUI.
            let pct = if s > 0 {
                (d as f64 / s as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            if bar_width > 0 {
                let filled = ((pct * bar_width as f64) as usize).min(bar_width);
                line.push_str(&format!(
                    " C{}[{}{}] {:>3.0}%",
                    i,
                    "█".repeat(filled),
                    "░".repeat(bar_width - filled),
                    pct * 100.0
                ));
            } else {
                line.push_str(&format!(" C{}:{:>3.0}%", i, pct * 100.0));
            }
        }
        frame.render_widget(
            Paragraph::new(line)
                .style(Style::default().fg(t.info))
                .wrap(Wrap { trim: false }),
            rows[3],
        );
    } else if task.is_stream() {
        // Baris detail stream. Angka "total" di panel ini adalah PERKIRAAN dari
        // rata-rata segmen, jadi dua hal yang benar-benar diketahui dari
        // playlist — jumlah segmen dan durasi — ditampilkan di sini supaya user
        // bisa menilai sendiri apakah unduhannya masuk akal.
        let kind = match &task.manifest {
            Some(summary) => summary.kind.label().to_string(),
            // Setelah restart ringkasan manifest belum ada lagi (probe belum
            // jalan), tapi kolom `kind` dari DB sudah tahu ini stream apa.
            None => task.kind.to_uppercase(),
        };
        let segments = if task.segments_total > 0 {
            format!("segmen {}/{}", task.segments_done, task.segments_total)
        } else {
            "segmen belum dihitung".to_string()
        };
        let duration = format_duration(task.duration_secs);
        let quality = task
            .manifest
            .as_ref()
            .and_then(|summary| summary.quality.as_deref());
        let line = stream_detail(&kind, quality, &segments, &duration);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().fg(t.info)),
            rows[3],
        );
    }
}

/// Baris detail satu unduhan stream: `🎬 HLS · 1280x720 @ 2800 kbps · segmen
/// 3/480 · durasi 48:10`.
///
/// Kualitas yang terpilih ikut disebut kalau manifest-nya master playlist.
/// Tanpa itu satu-satunya tempat user bisa melihat "DLM mengunduh yang mana"
/// adalah log diagnostik, dan begitu batas bitrate bisa dipasang dari panel
/// browser, jawaban "yang terbaik" tidak lagi selalu benar.
///
/// Dipisah dari `draw_detail` supaya isinya bisa diuji tanpa terminal.
fn stream_detail(kind: &str, quality: Option<&str>, segments: &str, duration: &str) -> String {
    let mut parts = vec![kind.to_string()];
    if let Some(quality) = quality {
        parts.push(quality.to_string());
    }
    parts.push(segments.to_string());
    parts.push(format!("durasi {duration}"));
    format!(" 🎬 {}", parts.join(" · "))
}

fn draw_footer(frame: &mut Frame, area: Rect, t: &crate::theme::Theme) {
    let mut lines = vec![Line::from(
        "[a]Add [↑↓]Nav [p]Pause [r]Retry [d]Del [c]Clear done [s]Stats [l]Log [i]Info [q]Quit",
    )];
    // Diagnostik terbaru ditampilkan di sini, bukan dicetak ke stderr: tulisan
    // ke terminal saat raw mode + alternate screen aktif akan mengotori layar
    // TUI dan pesannya sendiri hilang tertimpa render berikutnya.
    if let Some(message) = diag::latest() {
        lines.push(
            Line::from(format!(" ⚠ {}", truncate(&message, 110)))
                .style(Style::default().fg(t.warning)),
        );
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().fg(t.muted))
            .block(Block::default().borders(Borders::ALL)),
        area,
    );
}

/// Overlay log diagnostik (`[l]`), pengganti semua `eprintln!` yang dulu
/// mengotori layar TUI.
fn draw_log(frame: &mut Frame, app: &App) {
    let area = centered_rect(72, 18, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 📜 Log ")
        .style(Style::default().fg(t.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let width = inner.width as usize;
    let messages = diag::lines();
    let body_rows = (inner.height as usize).saturating_sub(2);
    // Urutan kronologis, pesan terbaru di bawah; yang tidak muat dipotong dari
    // depan supaya yang terlihat selalu kejadian terakhir.
    let start = messages.len().saturating_sub(body_rows);
    let mut lines: Vec<String> = messages[start..]
        .iter()
        .map(|message| format!("  {}", truncate(message, width.saturating_sub(2))))
        .collect();
    if messages.is_empty() {
        lines.push("  Tidak ada pesan diagnostik.".to_string());
    }
    lines.push(String::new());
    lines.push("  [any key] Close".to_string());

    frame.render_widget(
        Paragraph::new(lines.join("\n")).style(Style::default().fg(Color::White)),
        inner,
    );
}

// ── Dialogs ──

fn draw_add_dialog(frame: &mut Frame, app: &App) {
    let area = centered_rect(60, 7, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Add Download ")
        .style(Style::default().fg(t.success));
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
        Paragraph::new(" URL:").style(Style::default().fg(t.warning)),
        rows[0],
    );
    frame.render_widget(
        Paragraph::new(render_url_input(app, inner.width as usize)),
        rows[1],
    );
    // Kalau URL terakhir ditolak, dialog tetap terbuka dan baris bantuan
    // diganti alasannya — tanpa itu menekan Enter tampak tidak berefek.
    match &app.add_error {
        Some(error) => frame.render_widget(
            Paragraph::new(format!(
                " {}",
                fit_width(error, (inner.width as usize).saturating_sub(1))
            ))
            .style(Style::default().fg(t.error).add_modifier(Modifier::BOLD)),
            rows[2],
        ),
        None => frame.render_widget(
            Paragraph::new(" [Enter] Confirm  [Esc] Cancel  [←→] Kursor")
                .style(Style::default().fg(t.muted)),
            rows[2],
        ),
    }
}

/// Render baris input URL beserta kursor `█`.
///
/// Sekalian jadi jendela horizontal: URL lebih panjang daripada dialog
/// sebelumnya terpotong di ujung kanan sehingga kursor (dan bagian URL yang
/// sedang diedit) tidak terlihat sama sekali.
fn render_url_input(app: &App, width: usize) -> String {
    let chars: Vec<char> = app.url_input.chars().collect();
    let cursor = app.url_cursor.min(chars.len());
    // 1 kolom padding kiri + 1 kolom untuk blok kursor.
    let available = width.saturating_sub(2).max(1);
    let start = cursor.saturating_sub(available - 1);
    let shown: String = chars[start..].iter().collect();
    let byte = crate::app::cursor_byte_index(&shown, cursor - start);
    format!(" {}█{}", &shown[..byte], &shown[byte..])
}

fn draw_delete_confirm(frame: &mut Frame, app: &App) {
    let area = centered_rect(40, 5, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let name = app
        .tasks
        .get(app.selected)
        .map(|t| t.filename.as_str())
        .unwrap_or("?");
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Confirm ")
        .style(Style::default().fg(t.error));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(inner);
    let dn = truncate(name, 29);
    frame.render_widget(Paragraph::new(format!(" Hapus \"{}\"?", dn)), rows[0]);
    frame.render_widget(
        Paragraph::new(" [y] Yes  [n] No").style(Style::default().fg(t.muted)),
        rows[1],
    );
}

fn draw_clear_completed_confirm(frame: &mut Frame, app: &App) {
    let area = centered_rect(58, 6, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let count = app
        .tasks
        .iter()
        .filter(|task| task.status == Status::Completed)
        .count();
    let block = Block::default()
        .borders(Borders::ALL)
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
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" Config ")
        .style(Style::default().fg(t.accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cfg = &app.config;
    let bw = if cfg.bandwidth_limit_mbps > 0.0 {
        format!("{:.1} Mbps", cfg.bandwidth_limit_mbps)
    } else {
        "∞".into()
    };
    let lines = vec![
        format!("  📁 Dir       : {}", cfg.download_dir),
        format!("  🔀 Concurrent: {}", cfg.max_concurrent),
        format!("  📦 Chunks    : {}", cfg.num_chunks),
        format!("  📊 BW Limit  : {}", bw),
        format!("  🔔 Notify    : {}", cfg.notifications),
        format!("  📋 Clipboard : {}", cfg.clipboard_monitor),
        format!("  📥 Auto-add  : {}", cfg.clipboard_auto_add),
        format!("  🌐 Socket    : {}", cfg.socket_server),
        format!(
            "  🔌 Socket path: {}",
            crate::server::socket_path().display()
        ),
        format!("  🕵️  Fwd UA    : {}", cfg.forward_browser_user_agent),
        format!("  🖥️  Hyprland  : {}", cfg.hyprland.enabled),
        String::new(),
        "  [any key] Close".into(),
    ];
    let lines = fit_lines(lines, inner.height as usize);
    frame.render_widget(Paragraph::new(lines.join("\n")), inner);
}

// ★ NEW: Stats overlay
fn draw_stats(frame: &mut Frame, app: &App) {
    let area = centered_rect(50, 16, frame.area());
    frame.render_widget(Clear, area);
    let t = &app.theme;
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" 📊 Statistics ")
        .style(Style::default().fg(t.accent));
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
        format!(
            "  Largest File    : {} ({})",
            truncate(
                &s.largest_file,
                (inner.width as usize).saturating_sub(33).max(8),
            ),
            format_bytes(s.largest_size)
        ),
        String::new(),
        format!("  Today Downloads : {}", s.today_downloads),
        format!("  Today Data      : {}", format_bytes(s.today_bytes)),
        String::new(),
        "  [any key] Close".into(),
    ];
    let lines = fit_lines(lines, inner.height as usize);
    frame.render_widget(
        Paragraph::new(lines.join("\n")).style(Style::default().fg(Color::White)),
        inner,
    );
}

fn centered_rect(pct: u16, h: u16, r: Rect) -> Rect {
    // Perkalian dilakukan dalam u32: `r.width * pct` pada u16 bisa melewati
    // 65535 di terminal yang sangat lebar (>910 kolom) — panic di build debug,
    // nilai salah di build release.
    let w = (u32::from(r.width) * u32::from(pct.min(100)) / 100).min(u32::from(r.width)) as u16;
    // Tinggi juga di-clamp: dialog yang lebih tinggi daripada terminal
    // menggambar keluar area (isi dan petunjuk "[any key] Close" terpotong).
    let h = h.min(r.height);
    Rect::new(
        r.x + (r.width.saturating_sub(w)) / 2,
        r.y + (r.height.saturating_sub(h)) / 2,
        w,
        h,
    )
}

/// Batasi daftar baris agar muat di `height`, dengan baris TERAKHIR
/// (petunjuk "[any key] Close") selalu dipertahankan.
///
/// Overlay statistik dan config punya tinggi isi yang tetap; di terminal
/// pendek isinya dulu terpotong dari bawah, jadi satu-satunya petunjuk cara
/// menutup overlay justru yang hilang.
fn fit_lines(mut lines: Vec<String>, height: usize) -> Vec<String> {
    if height == 0 {
        return Vec::new();
    }
    if lines.len() <= height {
        return lines;
    }
    let hint = lines.pop();
    lines.truncate(height - 1);
    if let Some(hint) = hint {
        lines.push(hint);
    }
    lines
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

/// Lebar tampilan satu char dalam kolom terminal.
///
/// Proyek ini tidak memakai crate `unicode-width`, jadi ini perkiraan untuk
/// dua kasus yang benar-benar muncul di nama file: karakter lebar (CJK, kana,
/// hangul, emoji) yang memakan 2 kolom, dan combining mark / zero-width yang
/// memakan 0 kolom.
fn char_width(character: char) -> usize {
    match character as u32 {
        // Zero width: combining marks, ZWSP/ZWNJ/ZWJ/ penanda arah, BOM,
        // dan variation selector.
        0x0300..=0x036F | 0x200B..=0x200F | 0x2060 | 0xFE00..=0xFE0F | 0xFEFF => 0,
        // Wide/fullwidth: jamo, CJK, kana, hangul, fullwidth forms, emoji.
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F680..=0x1F9FF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// Jumlah kolom terminal yang dipakai `text`.
pub fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// Potong atau isi `text` supaya lebar TAMPILANNYA tepat `width` kolom.
///
/// `format!("{:<30}", ..)` menghitung char, bukan kolom: nama file CJK
/// ("视频.mp4") tampil hampir dua kali lebih lebar sehingga semua kolom
/// sesudahnya bergeser dan baris daftar tidak lagi sejajar.
pub fn fit_width(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let total = display_width(text);
    if total <= width {
        let mut padded = text.to_string();
        padded.push_str(&" ".repeat(width - total));
        return padded;
    }

    // Terpotong: sisakan 1 kolom untuk ellipsis, dan jangan pernah memotong
    // di tengah karakter (char lebar butuh 2 kolom utuh).
    let budget = width - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for character in text.chars() {
        let char_w = char_width(character);
        if used + char_w > budget {
            break;
        }
        out.push(character);
        used += char_w;
    }
    out.push('…');
    used += 1;
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        centered_rect, char_width, display_width, fit_lines, fit_width, stream_detail, truncate,
    };
    use ratatui::layout::Rect;

    #[test]
    fn centered_rect_tidak_melebihi_area() {
        // Terminal sangat lebar: `width * pct` pada u16 akan overflow.
        let lebar = Rect::new(0, 0, 1000, 40);
        let r = centered_rect(60, 10, lebar);
        assert_eq!(r.width, 600);
        assert!(r.height <= lebar.height);

        // Dialog lebih tinggi daripada terminal: dulu digambar keluar area.
        let pendek = Rect::new(0, 0, 80, 8);
        let r = centered_rect(60, 20, pendek);
        assert_eq!(r.height, 8, "tinggi harus di-clamp ke area");

        // pct di atas 100 tidak boleh melebihi lebar area.
        let r = centered_rect(250, 5, pendek);
        assert_eq!(r.width, 80);
    }

    #[test]
    fn fit_lines_selalu_mempertahankan_petunjuk_terakhir() {
        let lines: Vec<String> = (0..10).map(|i| format!("baris {i}")).collect();
        // Muat semua: tidak ada yang dibuang.
        assert_eq!(fit_lines(lines.clone(), 20).len(), 10);
        // Terlalu tinggi: dipotong, tapi baris terakhir tetap ada.
        let pas = fit_lines(lines.clone(), 4);
        assert_eq!(pas.len(), 4);
        assert_eq!(pas.last().unwrap(), "baris 9");
        // Tinggi 1: hanya petunjuk yang tersisa.
        assert_eq!(fit_lines(lines, 1), vec!["baris 9".to_string()]);
        assert!(fit_lines(vec!["a".into()], 0).is_empty());
    }

    #[test]
    fn the_stream_detail_names_the_quality_that_was_chosen() {
        // Baris ini satu-satunya tempat user melihat kualitas mana yang
        // benar-benar diunduh, jadi isinya diuji tanpa terminal.
        assert_eq!(
            stream_detail("HLS", Some("1280x720 @ 2800 kbps"), "segmen 3/3", "18:00"),
            " 🎬 HLS · 1280x720 @ 2800 kbps · segmen 3/3 · durasi 18:00"
        );
        // Media playlist langsung tidak punya tangga kualitas, jadi barisnya
        // tetap seperti semula: menulis "kualitas tidak diketahui" hanya
        // memperpanjang baris tanpa menambah informasi.
        assert_eq!(
            stream_detail("HLS", None, "segmen 3/3", "18:00"),
            " 🎬 HLS · segmen 3/3 · durasi 18:00"
        );
        // Label rata-rata ikut terbawa apa adanya, karena kata "rata-rata"
        // itulah yang menjelaskan kenapa angkanya berbeda dari playlist.
        let average = "640x360 @ 1100 kbps rata-rata";
        assert_eq!(
            stream_detail("HLS", Some(average), "segmen 1/1", "0:06"),
            " 🎬 HLS · 640x360 @ 1100 kbps rata-rata · segmen 1/1 · durasi 0:06"
        );
    }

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

    // ── Lebar tampilan kolom (temuan #18) ──

    #[test]
    fn char_width_matches_terminal_columns() {
        assert_eq!(char_width('a'), 1);
        assert_eq!(char_width('✓'), 1);
        assert_eq!(char_width('视'), 2);
        assert_eq!(char_width('🎬'), 2);
        assert_eq!(char_width('\u{0301}'), 0); // combining acute accent
        assert_eq!(char_width('\u{200B}'), 0); // zero width space
    }

    #[test]
    fn display_width_counts_columns_not_chars_or_bytes() {
        assert_eq!(display_width(""), 0);
        assert_eq!(display_width("abc"), 3);
        assert_eq!(display_width("视频文件"), 8);
        assert_eq!(display_width("🎬🎬"), 4);
        assert_eq!(display_width("e\u{0301}"), 1);
        // "✓" 3 byte tapi 1 kolom.
        assert_eq!(display_width("✓.zip"), 5);
    }

    #[test]
    fn fit_width_pads_ascii_to_exact_column_count() {
        assert_eq!(fit_width("ab", 5), "ab   ");
        assert_eq!(fit_width("abcde", 5), "abcde");
        assert_eq!(fit_width("", 4), "    ");
        assert_eq!(fit_width("apa saja", 0), "");
        assert_eq!(display_width(&fit_width("ab", 5)), 5);
    }

    #[test]
    fn fit_width_keeps_cjk_columns_aligned() {
        // Pas 8 kolom: tidak dipotong, tidak ditambah spasi.
        assert_eq!(fit_width("视频文件", 8), "视频文件");
        assert_eq!(display_width(&fit_width("视频文件", 8)), 8);
        // Lebih panjang: dipotong tapi lebarnya tetap TEPAT 8 kolom.
        let cut = fit_width("视频文件panjang", 8);
        assert_eq!(display_width(&cut), 8);
        assert!(cut.contains('…'));
        // Char lebar tidak boleh terpotong setengah: 7 kolom tidak muat 4 char
        // CJK (8 kolom), jadi hanya 3 char + ellipsis.
        assert_eq!(display_width(&fit_width("视频文件", 7)), 7);
    }

    #[test]
    fn fit_width_never_splits_a_wide_char() {
        for width in 0..=12 {
            let fitted = fit_width("🎬🎬🎬🎬", width);
            assert_eq!(display_width(&fitted), width, "lebar {width}: {fitted:?}");
        }
    }

    #[test]
    fn fit_width_result_is_stable_for_list_rows() {
        // Semua baris daftar harus selebar persis 30 kolom, apa pun nama
        // file-nya, supaya kolom persen/ukuran/kecepatan tetap sejajar.
        for name in [
            "video.mp4",
            "视频文件.mp4",
            "🎬movie🎬.mkv",
            "a".repeat(80).as_str(),
            "Laporan ✓.zip",
        ] {
            assert_eq!(display_width(&fit_width(name, 30)), 30, "nama: {name:?}");
        }
    }
}
