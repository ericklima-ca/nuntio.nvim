use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use ratatui::style::Color;
use serde::Deserialize;

use crate::app::paths::AppPaths;

/// Semantic color tokens for Nuntio TUI.
/// Individual widgets must reference semantic tokens rather than hardcoding colors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    pub background: Color,
    pub surface: Color,
    pub foreground: Color,
    pub muted: Color,
    pub border: Color,
    pub focused_border: Color,
    pub selection_background: Color,
    pub selection_foreground: Color,
    pub accent: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub streaming: Color,
    pub method_get: Color,
    pub method_post: Color,
    pub method_put: Color,
    pub method_patch: Color,
    pub method_delete: Color,
    pub method_head: Color,
    pub method_options: Color,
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

    /// Refined dark slate/blue default theme (works cleanly on truecolor and 256-color terminals).
    pub fn default_dark() -> Self {
        Self {
            name: "default".to_string(),
            background: Color::Reset,
            surface: Color::Rgb(30, 34, 42),
            foreground: Color::Rgb(218, 224, 236),
            muted: Color::Rgb(132, 142, 162),
            border: Color::Rgb(68, 76, 92),
            focused_border: Color::Rgb(116, 174, 250),
            selection_background: Color::Rgb(46, 62, 88),
            selection_foreground: Color::Rgb(242, 246, 255),
            accent: Color::Rgb(116, 174, 250),
            success: Color::Rgb(126, 214, 152),
            warning: Color::Rgb(242, 198, 108),
            error: Color::Rgb(240, 122, 138),
            streaming: Color::Rgb(106, 214, 224),
            method_get: Color::Rgb(118, 196, 156),
            method_post: Color::Rgb(120, 174, 245),
            method_put: Color::Rgb(230, 186, 112),
            method_patch: Color::Rgb(192, 158, 240),
            method_delete: Color::Rgb(232, 124, 136),
            method_head: Color::Rgb(140, 160, 180),
            method_options: Color::Rgb(132, 196, 206),
            syntax_key: Color::Rgb(130, 182, 248),
            syntax_string: Color::Rgb(152, 212, 148),
            syntax_number: Color::Rgb(238, 184, 120),
            syntax_boolean: Color::Rgb(202, 156, 244),
            syntax_null: Color::Rgb(142, 150, 168),
        }
    }

    pub fn default_light() -> Self {
        Self {
            name: "light".to_string(),
            background: Color::Reset,
            surface: Color::Rgb(240, 242, 246),
            foreground: Color::Rgb(34, 40, 52),
            muted: Color::Rgb(104, 114, 132),
            border: Color::Rgb(186, 194, 208),
            focused_border: Color::Rgb(32, 102, 210),
            selection_background: Color::Rgb(214, 228, 248),
            selection_foreground: Color::Rgb(18, 26, 42),
            accent: Color::Rgb(32, 102, 210),
            success: Color::Rgb(24, 134, 68),
            warning: Color::Rgb(176, 112, 16),
            error: Color::Rgb(196, 44, 64),
            streaming: Color::Rgb(18, 132, 148),
            method_get: Color::Rgb(24, 130, 74),
            method_post: Color::Rgb(30, 98, 204),
            method_put: Color::Rgb(166, 108, 18),
            method_patch: Color::Rgb(126, 68, 188),
            method_delete: Color::Rgb(192, 46, 66),
            method_head: Color::Rgb(92, 106, 126),
            method_options: Color::Rgb(22, 124, 138),
            syntax_key: Color::Rgb(28, 92, 190),
            syntax_string: Color::Rgb(26, 126, 66),
            syntax_number: Color::Rgb(168, 92, 14),
            syntax_boolean: Color::Rgb(132, 56, 184),
            syntax_null: Color::Rgb(112, 120, 136),
        }
    }

    /// ANSI-16 terminal-native theme for 16-color / reduced-color terminals.
    pub fn terminal_native() -> Self {
        Self {
            name: "terminal".to_string(),
            background: Color::Reset,
            surface: Color::Reset,
            foreground: Color::Reset,
            muted: Color::DarkGray,
            border: Color::DarkGray,
            focused_border: Color::Blue,
            selection_background: Color::Blue,
            selection_foreground: Color::White,
            accent: Color::Blue,
            success: Color::Green,
            warning: Color::Yellow,
            error: Color::Red,
            streaming: Color::Cyan,
            method_get: Color::Green,
            method_post: Color::Blue,
            method_put: Color::Yellow,
            method_patch: Color::Magenta,
            method_delete: Color::Red,
            method_head: Color::Gray,
            method_options: Color::Cyan,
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
            background: Color::Black,
            surface: Color::Black,
            foreground: Color::White,
            muted: Color::Gray,
            border: Color::Gray,
            focused_border: Color::LightCyan,
            selection_background: Color::White,
            selection_foreground: Color::Black,
            accent: Color::LightCyan,
            success: Color::LightGreen,
            warning: Color::LightYellow,
            error: Color::LightRed,
            streaming: Color::LightCyan,
            method_get: Color::LightGreen,
            method_post: Color::LightBlue,
            method_put: Color::LightYellow,
            method_patch: Color::LightMagenta,
            method_delete: Color::LightRed,
            method_head: Color::White,
            method_options: Color::LightCyan,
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
                "background" => theme.background = color,
                "surface" => theme.surface = color,
                "foreground" => theme.foreground = color,
                "muted" => theme.muted = color,
                "border" => theme.border = color,
                "focused_border" => theme.focused_border = color,
                "selection_background" => theme.selection_background = color,
                "selection_foreground" => theme.selection_foreground = color,
                "accent" => theme.accent = color,
                "success" => theme.success = color,
                "warning" => theme.warning = color,
                "error" => theme.error = color,
                "streaming" => theme.streaming = color,
                "method_get" => theme.method_get = color,
                "method_post" => theme.method_post = color,
                "method_put" => theme.method_put = color,
                "method_patch" => theme.method_patch = color,
                "method_delete" => theme.method_delete = color,
                "method_head" => theme.method_head = color,
                "method_options" => theme.method_options = color,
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

    pub fn method_color(&self, method: &str) -> Color {
        match method.to_ascii_uppercase().as_str() {
            "GET" => self.method_get,
            "POST" => self.method_post,
            "PUT" => self.method_put,
            "PATCH" => self.method_patch,
            "DELETE" => self.method_delete,
            "HEAD" => self.method_head,
            "OPTIONS" => self.method_options,
            "GRPC" => self.accent,
            "LOAD" => self.streaming,
            _ => self.muted,
        }
    }

    pub fn status_color(&self, status: u16) -> Color {
        match status {
            200..=299 => self.success,
            300..=399 => self.accent,
            400..=499 => self.warning,
            500..=599 => self.error,
            _ => self.muted,
        }
    }

    pub fn response_status_color(&self, status: crate::protocol::ResponseStatus) -> Color {
        match status {
            crate::protocol::ResponseStatus::Http(code) => self.status_color(code),
            crate::protocol::ResponseStatus::Grpc(crate::protocol::GrpcCode::Ok) => self.success,
            crate::protocol::ResponseStatus::Grpc(_) => self.error,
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
    fn loads_custom_theme_with_inherited_defaults_and_safe_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        fs::create_dir_all(paths.themes_dir()).unwrap();
        fs::write(
            paths.themes_dir().join("custom.toml"),
            r##"
base = "default"
[colors]
background = "terminal"
accent = "#89B4FA"
bad_color = "#ZZZZZZ"
"##,
        )
        .unwrap();

        let (theme, warnings) = Theme::load("custom", &paths);
        assert_eq!(theme.name, "custom");
        assert_eq!(theme.background, Color::Reset);
        assert_eq!(theme.accent, Color::Rgb(0x89, 0xB4, 0xFA));
        assert_eq!(warnings.len(), 1);

        // Missing theme falls back safely
        let (fallback, warn2) = Theme::load("nonexistent", &paths);
        assert_eq!(fallback.name, "default");
        assert!(!warn2.is_empty());
    }
}
