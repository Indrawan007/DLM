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

fn default_header() -> String {
    "Cyan".into()
}
fn default_accent() -> String {
    "Magenta".into()
}
fn default_progress() -> String {
    "Blue".into()
}
fn default_progress_bg() -> String {
    "DarkGray".into()
}
fn default_success() -> String {
    "Green".into()
}
fn default_error() -> String {
    "Red".into()
}
fn default_warning() -> String {
    "Yellow".into()
}
fn default_info() -> String {
    "Cyan".into()
}
fn default_muted() -> String {
    "DarkGray".into()
}
fn default_selected_bg() -> String {
    "Blue".into()
}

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
/// Support: "Red", "Green", "#FF5733", "Rgb(255,87,51)"
fn parse_color(s: &str) -> Color {
    let s = s.trim();

    // Hex format: #RRGGBB
    // `is_ascii` wajib: string 7 byte berawalan '#' yang berisi karakter
    // multibyte (mis. "#✓✓") akan membuat slicing byte [1..3] jatuh di
    // tengah karakter dan PANIC saat startup hanya karena config tema.
    if s.starts_with('#') && s.len() == 7 && s.is_ascii() {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&s[1..3], 16),
            u8::from_str_radix(&s[3..5], 16),
            u8::from_str_radix(&s[5..7], 16),
        ) {
            return Color::Rgb(r, g, b);
        }
    }

    // Rgb format: Rgb(255,87,51) — didokumentasikan sejak lama tapi
    // versi lama tidak pernah benar-benar mem-parsingnya (selalu jatuh
    // ke fallback White).
    let lower = s.to_lowercase();
    if lower.starts_with("rgb(") && lower.ends_with(')') {
        // Slice dari `lower` (prefixnya pasti ASCII "rgb("), bukan dari
        // string asli yang batas bytenya bisa berbeda setelah lowercase.
        let inner = &lower[4..lower.len() - 1];
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 3 {
            if let (Ok(r), Ok(g), Ok(b)) = (
                parts[0].trim().parse(),
                parts[1].trim().parse(),
                parts[2].trim().parse(),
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
        _ => {
            crate::diag::log(format!("⚠ Warna tidak dikenal '{s}', fallback ke White"));
            Color::White
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_color, ThemeConfig};
    use ratatui::style::Color;

    #[test]
    fn parses_named_colors_case_insensitively() {
        assert_eq!(parse_color("Red"), Color::Red);
        assert_eq!(parse_color("darkgray"), Color::DarkGray);
        assert_eq!(parse_color("  LightBlue  "), Color::LightBlue);
    }

    #[test]
    fn parses_hex_colors() {
        assert_eq!(parse_color("#FF5733"), Color::Rgb(255, 87, 51));
        assert_eq!(parse_color("#000000"), Color::Rgb(0, 0, 0));
    }

    #[test]
    fn parses_rgb_function_notation() {
        assert_eq!(parse_color("Rgb(255,87,51)"), Color::Rgb(255, 87, 51));
        assert_eq!(parse_color("rgb(0, 128, 255)"), Color::Rgb(0, 128, 255));
        assert_eq!(parse_color("rgb(999,0,0)"), Color::White);
        assert_eq!(parse_color("rgb(1,2)"), Color::White);
    }

    #[test]
    fn parses_color_aliases_and_rejects_malformed_forms() {
        assert_eq!(parse_color("#ff5733"), Color::Rgb(255, 87, 51));
        assert_eq!(parse_color("GREY"), Color::Gray);
        assert_eq!(parse_color("darkgrey"), Color::DarkGray);
        assert_eq!(parse_color("reset"), Color::Reset);
        assert_eq!(parse_color("RGB(1, 2, 3)"), Color::Rgb(1, 2, 3));
        assert_eq!(parse_color("rgb(0,999,0)"), Color::White);
        assert_eq!(parse_color("#12345"), Color::White);
        assert_eq!(parse_color(""), Color::White);
    }

    #[test]
    fn falls_back_to_white_on_garbage() {
        assert_eq!(parse_color("not-a-color"), Color::White);
        assert_eq!(parse_color("#GGHHII"), Color::White);
        assert_eq!(parse_color("#FFF"), Color::White);
        // 7 byte berawalan '#' tapi multibyte: harus fallback, bukan panic.
        assert_eq!(parse_color("#✓✓"), Color::White);
    }

    #[test]
    fn default_theme_has_no_reset_colors() {
        let theme = ThemeConfig::default().to_theme();
        assert_ne!(theme.header, Color::Reset);
        assert_eq!(theme.success, Color::Green);
        assert_eq!(theme.error, Color::Red);
    }
}
