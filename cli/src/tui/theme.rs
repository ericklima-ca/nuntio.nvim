use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use ratatui::style::Color;
use serde::Deserialize;

use crate::app::paths::AppPaths;
pub use crate::tui::glyphs::{Glyph, IconMode, Icons};

/// Semantic color tokens for Nuntio TUI 2.0.
///
/// Guiding principle: **High information density with low visual noise.**
///
/// Organized into explicit semantic roles:
/// - **Surfaces**: `canvas`, `sidebar`, `surface`, `elevated_surface`, `input_background`
/// - **Information hierarchy**: `foreground` (Primary), `secondary_foreground` (Secondary),
///   `dimmed` / `muted` (Dimmed)
/// - **Interaction & focus**: `accent`, `focused_border`, `selection_background`, `selection_foreground`
/// - **Operational states**: `success`, `warning`, `danger` (`error`), `streaming`
/// - **Structural meaning**: `structural` (`variable`)
/// - **Independent HTTP/protocol method namespace**: `method_get`, `method_post`, `method_put`,
///   `method_patch`, `method_delete`, `method_head`, `method_options`, `method_grpc`,
///   `method_sse`, `method_load`
/// - **Syntax tokens**: `syntax_key`, `syntax_string`, `syntax_number`, `syntax_boolean`, `syntax_null`
///
/// Every token can be redefined by custom TOML themes under `~/.config/nuntio/themes/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    /// Primary content canvas (`#141820` in default dark).
    pub canvas: Color,
    /// Backward-compatible alias for content background (`canvas` or `Color::Reset` in terminal mode).
    pub background: Color,
    /// Secondary sidebar & chrome surface (`#1A202B` in default dark).
    pub sidebar: Color,
    /// Elevated control / bar surface (`#222B39` in default dark).
    pub surface: Color,
    /// Floating modal / popup surface (`#252E3C` in default dark).
    pub elevated_surface: Color,
    /// Interactive input bar / field fill (`#293545` in default dark).
    pub input_background: Color,
    /// Primary foreground: request names, URLs, parameters, and response data.
    pub foreground: Color,
    /// Secondary foreground: timings, payload sizes, timestamps, and variable provenance.
    pub secondary_foreground: Color,
    /// Dimmed foreground: inactive controls, separators, and decorative elements.
    pub dimmed: Color,
    /// Muted foreground (secondary metadata / compatibility alias).
    pub muted: Color,
    pub border: Color,
    pub focused_border: Color,
    pub selection_background: Color,
    pub selection_foreground: Color,
    /// Accent: focus, navigation, active tabs, and interactive controls.
    pub accent: Color,
    /// Success: successful responses, passed assertions, and connected services.
    pub success: Color,
    /// Warning: unsaved changes, deprecated endpoints, and pending operations.
    pub warning: Color,
    /// Danger: errors, failed assertions, production, and destructive actions.
    pub danger: Color,
    /// Compatibility alias for `danger`.
    pub error: Color,
    /// Structural: variables, schemas, request dependencies, and protocol objects.
    pub structural: Color,
    /// Compatibility alias for `structural`.
    pub variable: Color,
    /// Streaming: active SSE connections, gRPC streams, and live execution.
    pub streaming: Color,
    /// Independent HTTP & protocol method color namespace.
    pub method_get: Color,
    pub method_post: Color,
    pub method_put: Color,
    pub method_patch: Color,
    pub method_delete: Color,
    pub method_head: Color,
    pub method_options: Color,
    pub method_grpc: Color,
    pub method_sse: Color,
    pub method_load: Color,
    pub syntax_key: Color,
    pub syntax_string: Color,
    pub syntax_number: Color,
    pub syntax_boolean: Color,
    pub syntax_null: Color,
}

#[derive(Debug, Deserialize)]
struct ThemeFile {
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    colors: BTreeMap<String, String>,
}

impl Theme {
    pub const BUILTIN_NAMES: &'static [&'static str] =
        &["default", "light", "terminal", "high-contrast"];

    /// Refined TUI 2.0 dark workbench theme with layered surface depth and semantic hierarchy.
    pub fn default_dark() -> Self {
        Self {
            name: "default".to_string(),
            canvas: Color::Rgb(20, 24, 32),                  // #141820
            background: Color::Rgb(20, 24, 32),              // #141820
            sidebar: Color::Rgb(26, 32, 43),                 // #1A202B
            surface: Color::Rgb(34, 43, 57),                 // #222B39
            elevated_surface: Color::Rgb(37, 46, 60),        // #252E3C
            input_background: Color::Rgb(41, 53, 69),        // #293545
            foreground: Color::Rgb(230, 236, 246),           // #E6ECF6 (Primary)
            secondary_foreground: Color::Rgb(174, 187, 208), // #AEBBD0 (Secondary)
            dimmed: Color::Rgb(108, 121, 142),               // #6C798E (Dimmed)
            muted: Color::Rgb(132, 145, 165),                // #8491A5
            border: Color::Rgb(52, 62, 76),                  // #343E4C
            focused_border: Color::Rgb(131, 182, 255),       // #83B6FF
            selection_background: Color::Rgb(41, 59, 85),    // #293B55
            selection_foreground: Color::Rgb(242, 246, 255),
            accent: Color::Rgb(131, 182, 255),     // #83B6FF
            success: Color::Rgb(139, 213, 170),    // #8BD5AA
            warning: Color::Rgb(239, 196, 119),    // #EFC477
            danger: Color::Rgb(239, 135, 148),     // #EF8794
            error: Color::Rgb(239, 135, 148),      // #EF8794
            structural: Color::Rgb(188, 166, 237), // #BCA6ED
            variable: Color::Rgb(188, 166, 237),   // #BCA6ED
            streaming: Color::Rgb(112, 214, 223),  // #70D6DF
            method_get: Color::Rgb(139, 213, 170),
            method_post: Color::Rgb(131, 182, 255),
            method_put: Color::Rgb(239, 196, 119),
            method_patch: Color::Rgb(188, 166, 237),
            method_delete: Color::Rgb(239, 135, 148),
            method_head: Color::Rgb(140, 160, 180),
            method_options: Color::Rgb(112, 214, 223),
            method_grpc: Color::Rgb(182, 152, 242),
            method_sse: Color::Rgb(112, 214, 223),
            method_load: Color::Rgb(242, 172, 114),
            syntax_key: Color::Rgb(131, 182, 255),
            syntax_string: Color::Rgb(139, 213, 170),
            syntax_number: Color::Rgb(239, 196, 119),
            syntax_boolean: Color::Rgb(188, 166, 237),
            syntax_null: Color::Rgb(132, 145, 165),
        }
    }

    pub fn default_light() -> Self {
        Self {
            name: "light".to_string(),
            canvas: Color::Rgb(250, 251, 253),
            background: Color::Rgb(250, 251, 253),
            sidebar: Color::Rgb(242, 244, 248),
            surface: Color::Rgb(234, 238, 245),
            elevated_surface: Color::Rgb(245, 247, 251),
            input_background: Color::Rgb(228, 234, 244),
            foreground: Color::Rgb(28, 35, 48),
            secondary_foreground: Color::Rgb(66, 78, 98),
            dimmed: Color::Rgb(128, 138, 156),
            muted: Color::Rgb(104, 114, 132),
            border: Color::Rgb(198, 206, 220),
            focused_border: Color::Rgb(32, 102, 210),
            selection_background: Color::Rgb(210, 226, 248),
            selection_foreground: Color::Rgb(18, 26, 42),
            accent: Color::Rgb(32, 102, 210),
            success: Color::Rgb(22, 134, 68),
            warning: Color::Rgb(176, 112, 16),
            danger: Color::Rgb(196, 44, 64),
            error: Color::Rgb(196, 44, 64),
            structural: Color::Rgb(120, 62, 186),
            variable: Color::Rgb(120, 62, 186),
            streaming: Color::Rgb(18, 132, 148),
            method_get: Color::Rgb(22, 130, 74),
            method_post: Color::Rgb(30, 98, 204),
            method_put: Color::Rgb(166, 108, 18),
            method_patch: Color::Rgb(126, 68, 188),
            method_delete: Color::Rgb(192, 46, 66),
            method_head: Color::Rgb(92, 106, 126),
            method_options: Color::Rgb(22, 124, 138),
            method_grpc: Color::Rgb(116, 56, 184),
            method_sse: Color::Rgb(18, 132, 148),
            method_load: Color::Rgb(186, 94, 22),
            syntax_key: Color::Rgb(28, 92, 190),
            syntax_string: Color::Rgb(26, 126, 66),
            syntax_number: Color::Rgb(168, 92, 14),
            syntax_boolean: Color::Rgb(132, 56, 184),
            syntax_null: Color::Rgb(112, 120, 136),
        }
    }

    /// ANSI-16 terminal-native theme for 16-color / transparent-background terminals.
    pub fn terminal_native() -> Self {
        Self {
            name: "terminal".to_string(),
            canvas: Color::Reset,
            background: Color::Reset,
            sidebar: Color::Reset,
            surface: Color::Reset,
            elevated_surface: Color::Reset,
            input_background: Color::Reset,
            foreground: Color::Reset,
            secondary_foreground: Color::Gray,
            dimmed: Color::DarkGray,
            muted: Color::DarkGray,
            border: Color::DarkGray,
            focused_border: Color::Blue,
            selection_background: Color::Blue,
            selection_foreground: Color::White,
            accent: Color::Blue,
            success: Color::Green,
            warning: Color::Yellow,
            danger: Color::Red,
            error: Color::Red,
            structural: Color::Magenta,
            variable: Color::Magenta,
            streaming: Color::Cyan,
            method_get: Color::Green,
            method_post: Color::Blue,
            method_put: Color::Yellow,
            method_patch: Color::Magenta,
            method_delete: Color::Red,
            method_head: Color::Gray,
            method_options: Color::Cyan,
            method_grpc: Color::Magenta,
            method_sse: Color::Cyan,
            method_load: Color::Yellow,
            syntax_key: Color::Blue,
            syntax_string: Color::Green,
            syntax_number: Color::Yellow,
            syntax_boolean: Color::Magenta,
            syntax_null: Color::DarkGray,
        }
    }

    pub fn high_contrast() -> Self {
        Self {
            name: "high-contrast".to_string(),
            canvas: Color::Black,
            background: Color::Black,
            sidebar: Color::Black,
            surface: Color::Black,
            elevated_surface: Color::Black,
            input_background: Color::DarkGray,
            foreground: Color::White,
            secondary_foreground: Color::White,
            dimmed: Color::Gray,
            muted: Color::Gray,
            border: Color::Gray,
            focused_border: Color::LightCyan,
            selection_background: Color::White,
            selection_foreground: Color::Black,
            accent: Color::LightCyan,
            success: Color::LightGreen,
            warning: Color::LightYellow,
            danger: Color::LightRed,
            error: Color::LightRed,
            structural: Color::LightMagenta,
            variable: Color::LightMagenta,
            streaming: Color::LightCyan,
            method_get: Color::LightGreen,
            method_post: Color::LightBlue,
            method_put: Color::LightYellow,
            method_patch: Color::LightMagenta,
            method_delete: Color::LightRed,
            method_head: Color::White,
            method_options: Color::LightCyan,
            method_grpc: Color::LightMagenta,
            method_sse: Color::LightCyan,
            method_load: Color::LightYellow,
            syntax_key: Color::LightCyan,
            syntax_string: Color::LightGreen,
            syntax_number: Color::LightYellow,
            syntax_boolean: Color::LightMagenta,
            syntax_null: Color::Gray,
        }
    }

    pub fn builtin(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "default" | "dark" | "default-dark" => Some(Self::default_dark()),
            "light" | "default-light" => Some(Self::default_light()),
            "terminal" | "terminal-native" | "ansi" => Some(Self::terminal_native()),
            "high-contrast" | "high_contrast" => Some(Self::high_contrast()),
            _ => None,
        }
    }

    /// Load a built-in or custom TOML theme (`~/.config/nuntio/themes/<name>.toml`).
    /// Invalid custom themes produce warnings and fall back safely without breaking the TUI.
    pub fn load(name: &str, paths: &AppPaths) -> (Self, Vec<String>) {
        if let Some(theme) = Self::builtin(name) {
            return (theme, Vec::new());
        }

        // Prevent path traversal in custom theme names
        if name.contains('/') || name.contains('\\') || name.contains("..") {
            return (
                Self::default_dark(),
                vec![format!(
                    "invalid theme name '{name}'; falling back to 'default'"
                )],
            );
        }

        let file_path = paths.themes_dir().join(format!("{name}.toml"));
        Self::load_from_file(name, &file_path)
    }

    pub fn load_from_file(name: &str, file_path: &Path) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let raw = match fs::read_to_string(file_path) {
            Ok(s) => s,
            Err(_) => {
                warnings.push(format!(
                    "theme '{name}' not found at {}; falling back to 'default'",
                    file_path.display()
                ));
                return (Self::default_dark(), warnings);
            }
        };

        let parsed: ThemeFile = match toml::from_str(&raw) {
            Ok(p) => p,
            Err(e) => {
                warnings.push(format!(
                    "invalid theme TOML in {}: {e}; falling back to 'default'",
                    file_path.display()
                ));
                return (Self::default_dark(), warnings);
            }
        };

        let mut theme = parsed
            .base
            .as_deref()
            .and_then(Self::builtin)
            .unwrap_or_else(Self::default_dark);
        theme.name = name.to_string();

        for (token, raw_color) in parsed.colors {
            let color = match parse_color(&raw_color) {
                Ok(c) => c,
                Err(err) => {
                    warnings.push(format!("theme '{name}' token '{token}': {err}"));
                    continue;
                }
            };
            match token.as_str() {
                "canvas" | "background" => {
                    theme.canvas = color;
                    theme.background = color;
                }
                "sidebar" => theme.sidebar = color,
                "surface" => theme.surface = color,
                "elevated_surface" => theme.elevated_surface = color,
                "input_background" => theme.input_background = color,
                "primary" | "foreground" => theme.foreground = color,
                "secondary" | "secondary_foreground" => theme.secondary_foreground = color,
                "dimmed" => theme.dimmed = color,
                "muted" => theme.muted = color,
                "border" => theme.border = color,
                "focused_border" => theme.focused_border = color,
                "selection_background" => theme.selection_background = color,
                "selection_foreground" => theme.selection_foreground = color,
                "accent" => theme.accent = color,
                "success" => theme.success = color,
                "warning" => theme.warning = color,
                "danger" | "error" => {
                    theme.danger = color;
                    theme.error = color;
                }
                "structural" | "variable" => {
                    theme.structural = color;
                    theme.variable = color;
                }
                "streaming" => theme.streaming = color,
                "method_get" => theme.method_get = color,
                "method_post" => theme.method_post = color,
                "method_put" => theme.method_put = color,
                "method_patch" => theme.method_patch = color,
                "method_delete" => theme.method_delete = color,
                "method_head" => theme.method_head = color,
                "method_options" => theme.method_options = color,
                "method_grpc" => theme.method_grpc = color,
                "method_sse" => theme.method_sse = color,
                "method_load" => theme.method_load = color,
                "syntax_key" => theme.syntax_key = color,
                "syntax_string" => theme.syntax_string = color,
                "syntax_number" => theme.syntax_number = color,
                "syntax_boolean" => theme.syntax_boolean = color,
                "syntax_null" => theme.syntax_null = color,
                other => {
                    warnings.push(format!("theme '{name}': unknown color token '{other}'"));
                }
            }
        }

        (theme, warnings)
    }

    /// Independent HTTP & protocol method identity color lookup.
    pub fn method_color(&self, method: &str) -> Color {
        match method.to_ascii_uppercase().as_str() {
            "GET" => self.method_get,
            "POST" => self.method_post,
            "PUT" => self.method_put,
            "PATCH" => self.method_patch,
            "DELETE" => self.method_delete,
            "HEAD" => self.method_head,
            "OPTIONS" => self.method_options,
            "GRPC" => self.method_grpc,
            "SSE" => self.method_sse,
            "LOAD" => self.method_load,
            _ => self.muted,
        }
    }

    pub fn status_color(&self, status: u16) -> Color {
        match status {
            200..=299 => self.success,
            300..=399 => self.accent,
            400..=499 => self.warning,
            500..=599 => self.danger,
            _ => self.muted,
        }
    }

    pub fn response_status_color(&self, status: crate::protocol::ResponseStatus) -> Color {
        match status {
            crate::protocol::ResponseStatus::Http(code) => self.status_color(code),
            crate::protocol::ResponseStatus::Grpc(crate::protocol::GrpcCode::Ok) => self.success,
            crate::protocol::ResponseStatus::Grpc(_) => self.danger,
        }
    }

    /// Foreground color with strong contrast when rendered on solid accent/status badge fills.
    pub fn on_accent_fg(&self) -> Color {
        match self.name.as_str() {
            "light" | "terminal" => Color::White,
            _ => Color::Rgb(16, 20, 28),
        }
    }

    pub fn next_builtin_name(current: &str) -> &'static str {
        let idx = Self::BUILTIN_NAMES
            .iter()
            .position(|&n| n.eq_ignore_ascii_case(current))
            .map(|i| (i + 1) % Self::BUILTIN_NAMES.len())
            .unwrap_or(0);
        Self::BUILTIN_NAMES[idx]
    }
}

pub fn parse_color(raw: &str) -> Result<Color, String> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        if hex.len() != 6 {
            return Err(format!("invalid hex color '{raw}': expected #RRGGBB"));
        }
        let r =
            u8::from_str_radix(&hex[0..2], 16).map_err(|_| format!("invalid hex color '{raw}'"))?;
        let g =
            u8::from_str_radix(&hex[2..4], 16).map_err(|_| format!("invalid hex color '{raw}'"))?;
        let b =
            u8::from_str_radix(&hex[4..6], 16).map_err(|_| format!("invalid hex color '{raw}'"))?;
        return Ok(Color::Rgb(r, g, b));
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("ansi(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let idx: u8 = inner
            .trim()
            .parse()
            .map_err(|_| format!("invalid ansi color '{raw}': expected 0..=255"))?;
        return Ok(Color::Indexed(idx));
    }

    match lower.as_str() {
        "terminal" | "reset" | "default" => Ok(Color::Reset),
        "black" => Ok(Color::Black),
        "red" => Ok(Color::Red),
        "green" => Ok(Color::Green),
        "yellow" => Ok(Color::Yellow),
        "blue" => Ok(Color::Blue),
        "magenta" => Ok(Color::Magenta),
        "cyan" => Ok(Color::Cyan),
        "gray" | "grey" => Ok(Color::Gray),
        "dark-gray" | "darkgray" | "dark_gray" => Ok(Color::DarkGray),
        "light-red" | "lightred" => Ok(Color::LightRed),
        "light-green" | "lightgreen" => Ok(Color::LightGreen),
        "light-yellow" | "lightyellow" => Ok(Color::LightYellow),
        "light-blue" | "lightblue" => Ok(Color::LightBlue),
        "light-magenta" | "lightmagenta" => Ok(Color::LightMagenta),
        "light-cyan" | "lightcyan" => Ok(Color::LightCyan),
        "white" => Ok(Color::White),
        _ => Err(format!("unsupported color '{raw}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_custom_theme_with_semantic_roles_and_safe_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        fs::create_dir_all(paths.themes_dir()).unwrap();
        fs::write(
            paths.themes_dir().join("custom.toml"),
            r##"
base = "default"
[colors]
background = "terminal"
sidebar = "#1A202B"
primary = "#EEF2FA"
secondary = "#A0AEC4"
dimmed = "#66748A"
accent = "#89B4FA"
danger = "#F38BA8"
structural = "#CBA6F7"
method_grpc = "#B4BEFE"
method_load = "#FAB387"
bad_color = "#ZZZZZZ"
"##,
        )
        .unwrap();

        let (theme, warnings) = Theme::load("custom", &paths);
        assert_eq!(theme.name, "custom");
        assert_eq!(theme.background, Color::Reset);
        assert_eq!(theme.canvas, Color::Reset);
        assert_eq!(theme.sidebar, Color::Rgb(0x1A, 0x20, 0x2B));
        assert_eq!(theme.foreground, Color::Rgb(0xEE, 0xF2, 0xFA));
        assert_eq!(theme.secondary_foreground, Color::Rgb(0xA0, 0xAE, 0xC4));
        assert_eq!(theme.dimmed, Color::Rgb(0x66, 0x74, 0x8A));
        assert_eq!(theme.accent, Color::Rgb(0x89, 0xB4, 0xFA));
        assert_eq!(theme.danger, Color::Rgb(0xF3, 0x8B, 0xA8));
        assert_eq!(theme.error, Color::Rgb(0xF3, 0x8B, 0xA8));
        assert_eq!(theme.structural, Color::Rgb(0xCB, 0xA6, 0xF7));
        assert_eq!(theme.variable, Color::Rgb(0xCB, 0xA6, 0xF7));
        assert_eq!(theme.method_color("GRPC"), Color::Rgb(0xB4, 0xBE, 0xFE));
        assert_eq!(theme.method_color("LOAD"), Color::Rgb(0xFA, 0xB3, 0x87));
        assert_eq!(warnings.len(), 1);

        // Missing theme falls back safely
        let (fallback, warn2) = Theme::load("nonexistent", &paths);
        assert_eq!(fallback.name, "default");
        assert!(!warn2.is_empty());
    }

    #[test]
    fn provides_ascii_icon_fallbacks() {
        let ascii = Icons::for_mode(IconMode::Ascii);
        assert!(ascii.brand.is_ascii());
        assert!(ascii.nav_workspace.is_ascii());
        assert!(ascii.send.is_ascii());
        assert!(ascii.modified.is_ascii());
    }
}
