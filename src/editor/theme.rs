//! Visual palette, layout constants, and small formatting helpers for the editor UI.
//! Designed around a warm dark theme with WCAG-friendly text contrast.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{Pixels, Point, point, rgba};

use crate::model::Runtime;
use crate::runtime::Status;

// ---- palette (high-contrast warm dark theme) ----
pub const BG: u32 = 0x181716; // canvas & deep recessed surfaces
pub const PANEL: u32 = 0x1f1e1c; // toolbar, sidebar
pub const SURFACE: u32 = 0x282724; // cards, nodes, assistant bubbles
pub const RAISED: u32 = 0x34322e; // hover, elevated controls
pub const CODE_BG: u32 = 0x141312; // fenced code block body
pub const CODE_HEADER_BG: u32 = 0x201f1d; // fenced code block header
pub const USER_BUBBLE_BG: u32 = 0x352c26; // warm tinted user message bubble
pub const INLINE_CODE_BG: u32 = 0x36342f; // inline code span background
pub const BORDER: u32 = 0x3e3c38;
pub const BORDER_STRONG: u32 = 0x5c5852;
pub const TEXT: u32 = 0xf4f1eb; // primary text (~14.5:1 on PANEL)
pub const MUTED: u32 = 0xc5c0b6; // secondary text (~8.7:1 on PANEL)
pub const FAINT: u32 = 0x989389; // tertiary metadata (~5.2:1 on PANEL)
pub const ACCENT: u32 = 0xe38464; // warm coral accent
pub const ACCENT_SOFT: u32 = 0xf5bda8; // soft coral for active chip text
pub const BLUE: u32 = 0x8fb2f0;
pub const GREEN: u32 = 0x7dcc95;
pub const RED: u32 = 0xf2776b;
pub const PURPLE: u32 = 0xc2aaea;
pub const AMBER: u32 = 0xe8c27a; // inline code & thinking accent

// ---- fonts (gpui shows a font it can't find in its own fallback: Helvetica on macOS) ----
/// Code, paths, the terminal.
pub const MONO: &str = if cfg!(target_os = "macos") { "Menlo" } else { "Consolas" };
/// Everything else. gpui's name for the system font on macOS, which also has Hangul.
pub const UI_FONT: &str = if cfg!(target_os = "macos") { ".SystemUIFont" } else { "Malgun Gothic" };

// ---- type scale (px; nothing in the UI goes below FS_META) ----
/// Timestamps, counts, hints, badges: anything secondary. Pair with FAINT or MUTED.
pub const FS_META: f32 = 11.0;
/// Controls, chips, list rows, labels.
pub const FS_BODY_SM: f32 = 12.0;
/// Reading text: answers, inputs.
pub const FS_BODY: f32 = 13.5;
/// Panel titles (node name, section headers that lead a panel).
pub const FS_TITLE: f32 = 15.0;

// ---- layout constants ----
pub const PORT: f32 = 12.0;
/// Group frame: padding around the members and the header strip above them.
pub const GROUP_PAD: f32 = 14.0;
pub const GROUP_HEAD: f32 = 34.0;
pub const NAV_W: f32 = 248.0;
pub const SIDEBAR_DEFAULT_W: f32 = 520.0;
pub const SIDEBAR_MIN_W: f32 = 380.0;
pub const SIDEBAR_MAX_W: f32 = 800.0;
pub const LOG_RENDER_MAX: usize = 400;

pub fn sub(a: Point<Pixels>, b: Point<Pixels>) -> Point<Pixels> {
    point(a.x - b.x, a.y - b.y)
}

pub fn add(a: Point<Pixels>, b: Point<Pixels>) -> Point<Pixels> {
    point(a.x + b.x, a.y + b.y)
}

pub fn alpha(color: u32, a: u32) -> gpui::Rgba {
    rgba((color << 8) | a)
}

pub fn preview(s: &str, max: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max { flat.chars().take(max).collect::<String>() + "…" } else { flat }
}

pub fn folder_name(path: &str) -> String {
    let p = std::path::Path::new(path.trim());
    p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| path.trim().to_string())
}

pub fn status_color(s: Status) -> u32 {
    match s {
        Status::Idle => FAINT,
        Status::Running => ACCENT,
        Status::Waiting => BLUE,
        Status::Error => RED,
        Status::Archived => FAINT,
    }
}

/// Default models per runtime, remembered across projects in `%APPDATA%\ai-graph\defaults.json`.
fn app_defaults_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("ai-graph").join("defaults.json"))
}

pub fn load_app_defaults() -> HashMap<Runtime, String> {
    app_defaults_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_app_defaults(models: &HashMap<Runtime, String>) {
    if let Some(p) = app_defaults_path() {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).ok();
        }
        if let Ok(j) = serde_json::to_string_pretty(models) {
            std::fs::write(p, j).ok();
        }
    }
}

/// Token counts as "950", "12.3k", "4.1M".
pub fn fmt_tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::fmt_tokens;

    #[test]
    fn formats_tokens() {
        assert_eq!(fmt_tokens(950), "950");
        assert_eq!(fmt_tokens(12_345), "12.3k");
        assert_eq!(fmt_tokens(4_100_000), "4.1M");
    }
}
