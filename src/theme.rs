use ratatui::style::Color;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeConfig {
    #[serde(default = "default_header")]
    pub header: String,
    #[serde(default = "default_accent")]
    pub accent: String,
    #[serde(default = "default_progress")]
    pub progress: String,
    #[serde(default = "default_progress_bg")]
    pub progress_bg: String,
    #[serde(default = "default_success")]
    pub success: String,
    #[serde(default = "default_error")]
    pub error: String,
    #[serde(default = "default_warning")]
    pub warning: String,
    #[serde(default = "default_info")]
    pub info: String,
    #[serde(default = "default_muted")]
    pub muted: String,
    #[serde(default = "default_selected_bg")]
    pub selected_bg: String,
}

fn default_header() -> String { "Cyan".into() }
fn default_accent() -> String { "Magenta".into() }
fn default_progress() -> String { "Blue".into() }
fn default_progress_bg() -> String { "DarkGray".into() }
fn default_success() -> String { "Green".into() }
fn default_error() -> String { "Red".into() }
fn default_warning() -> String { "Yellow".into() }
fn default_info() -> String { "Cyan".into() }
fn default_muted() -> String { "DarkGray".into() }
fn default_selected_bg() -> String { "Blue".into() }

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            header: default_header(),
            accent: default_accent(),
            progress: default_progress(),
            progress_bg: default_progress_bg(),
            success: default_success(),
            error: default_error(),
            warning: default_warning(),
            info: default_info(),
            muted: default_muted(),
            selected_bg: default_selected_bg(),
        }
    }
}

impl ThemeConfig {
    pub fn to_theme(&self) -> Theme {
        Theme {
            header: parse_color(&self.header),
            accent: parse_color(&self.accent),
            progress: parse_color(&self.progress),
            progress_bg: parse_color(&self.progress_bg),
            success: parse_color(&self.success),
            error: parse_color(&self.error),
            warning: parse_color(&self.warning),
            info: parse_color(&self.info),
            muted: parse_color(&self.muted),
            selected_bg: parse_color(&self.selected_bg),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Theme {
    pub header: Color,
    pub accent: Color,
    pub progress: Color,
    pub progress_bg: Color,
    pub success: Color,
    pub error: Color,
    pub warning: Color,
    pub info: Color,
    pub muted: Color,
    pub selected_bg: Color,
}

impl Default for Theme {
    fn default() -> Self {
        ThemeConfig::default().to_theme()
    }
}

/// Parse color string → ratatui::Color
/// Support: named colors (e.g. "Red", "DarkGray") and "#RRGGBB"
fn parse_color(s: &str) -> Color {
    let s = s.trim();

    // Hex format: #RRGGBB
    // Only slice after checking the value is pure ASCII; byte slicing a
    // non-ASCII string at the wrong offset panics.
    if let Some(hex) = s.strip_prefix('#') {
        if hex.len() == 6 && hex.is_ascii() {
            if let (Ok(r), Ok(g), Ok(b)) = (
                u8::from_str_radix(&hex[0..2], 16),
                u8::from_str_radix(&hex[2..4], 16),
                u8::from_str_radix(&hex[4..6], 16),
            ) {
                return Color::Rgb(r, g, b);
            }
        }
    }

    // Named colors
    match s.to_lowercase().as_str() {
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "lightred" => Color::LightRed,
        "lightgreen" => Color::LightGreen,
        "lightyellow" => Color::LightYellow,
        "lightblue" => Color::LightBlue,
        "lightmagenta" => Color::LightMagenta,
        "lightcyan" => Color::LightCyan,
        "white" => Color::White,
        "reset" => Color::Reset,
        _ => Color::White, // fallback
    }
}
