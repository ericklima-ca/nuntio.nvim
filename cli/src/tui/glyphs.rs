//! Centralized semantic glyph registry for Nuntio TUI 2.0.
//!
//! All views, menus, navigation rails, status indicators, and the unified command palette
//! consume glyphs exclusively from this module rather than hardcoding symbols.
//!
//! Configurable via `[tui.icons] mode = "nerd" | "unicode" | "ascii" | "none"` in `config.toml`.

use ratatui::style::{Color, Style};
use ratatui::text::Span;

use crate::app::config::IconModePreference;
use crate::tui::theme::Theme;

/// Configurable iconography mode.
/// - `Nerd`: Rich Nerd Font icons (BMP FontAwesome/Codicon codepoints).
/// - `Unicode`: Standard terminal-portable Unicode symbols (safe default).
/// - `Ascii`: Pure 7-bit ASCII characters for maximum portability.
/// - `None`: Minimalist text-only experience (no glyphs rendered).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconMode {
    Nerd,
    #[default]
    Unicode,
    Ascii,
    None,
}

impl IconMode {
    pub const ALL: [IconMode; 4] = [Self::Nerd, Self::Unicode, Self::Ascii, Self::None];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nerd => "nerd",
            Self::Unicode => "unicode",
            Self::Ascii => "ascii",
            Self::None => "none",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Nerd => "Nerd Font",
            Self::Unicode => "Unicode",
            Self::Ascii => "ASCII",
            Self::None => "None",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Unicode => Self::Nerd,
            Self::Nerd => Self::Ascii,
            Self::Ascii => Self::None,
            Self::None => Self::Unicode,
        }
    }
}

impl From<IconModePreference> for IconMode {
    fn from(pref: IconModePreference) -> Self {
        match pref {
            IconModePreference::Nerd => Self::Nerd,
            IconModePreference::Unicode => Self::Unicode,
            IconModePreference::Ascii => Self::Ascii,
            IconModePreference::None => Self::None,
        }
    }
}

/// Centralized semantic glyph vocabulary shared across Nuntio's UI components and action registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Glyph {
    // Primary Navigation
    Workspaces,
    Environments,
    History,
    Vault,
    ApiCatalog,
    Sessions,
    Settings,
    Actions,

    // Request & Response Operations
    Send,
    Cancel,
    Save,
    Copy,
    Source,
    Compare,
    Favorite,
    Delete,
    NewRequest,
    ImportCurl,
    Filter,
    Search,
    Edit,
    Method,
    Auth,
    Tests,
    Attach,
    Reset,
    LoadTest,
    Export,

    // Application States
    Completed,
    Modified,
    Streaming,
    Protected,
    Conflict,
    Failed,
    Temporary,
    Missing,
    ReadyDot,

    // Structure & Controls
    Brand,
    FolderOpen,
    FolderClosed,
    Scratchpad,
    ChevronDown,
    ChevronRight,
    Check,
    Unchecked,
    Close,
    Plus,
    LayoutStacked,
    LayoutSideBySide,
    Sidebar,
    Zoom,
    Jump,
    Refresh,
    Theme,
    Keybindings,
    Transport,
    Help,
    Quit,
}

impl Glyph {
    /// Resolve the glyph string for the configured [`IconMode`].
    /// Returns `""` in [`IconMode::None`] (except structurally required navigation fallbacks
    /// handled explicitly via [`Self::nav_rail_label`]).
    pub const fn str(self, mode: IconMode) -> &'static str {
        match mode {
            IconMode::None => "",
            IconMode::Nerd => match self {
                // Primary Navigation
                Self::Workspaces => "\u{f07c}",
                Self::Environments => "\u{f02c}",
                Self::History => "\u{f1da}",
                Self::Vault => "\u{f132}",
                Self::ApiCatalog => "\u{f02d}",
                Self::Sessions => "\u{f084}",
                Self::Settings => "\u{f013}",
                Self::Actions => "\u{f0e7}",

                // Operations
                Self::Send => "\u{f144}",
                Self::Cancel => "\u{f04d}",
                Self::Save => "\u{f0c7}",
                Self::Copy => "\u{f0c5}",
                Self::Source => "\u{f121}",
                Self::Compare => "\u{f0ec}",
                Self::Favorite => "\u{f005}",
                Self::Delete => "\u{f1f8}",
                Self::NewRequest => "\u{f0fe}",
                Self::ImportCurl => "\u{f0ea}",
                Self::Filter => "\u{f0b0}",
                Self::Search => "\u{f002}",
                Self::Edit => "\u{f040}",
                Self::Method => "\u{f074}",
                Self::Auth => "\u{f084}",
                Self::Tests => "\u{f0c3}",
                Self::Attach => "\u{f0c6}",
                Self::Reset => "\u{f0e2}",
                Self::LoadTest => "\u{f0e4}",
                Self::Export => "\u{f019}",

                // Application States
                Self::Completed => "\u{f058}",
                Self::Modified => "\u{f111}",
                Self::Streaming => "\u{f012}",
                Self::Protected => "\u{f023}",
                Self::Conflict => "\u{f071}",
                Self::Failed => "\u{f057}",
                Self::Temporary => "\u{f0c3}",
                Self::Missing => "\u{f059}",
                Self::ReadyDot => "\u{f111}",

                // Structure & Controls
                Self::Brand => "\u{f219}",
                Self::FolderOpen => "\u{f07c}",
                Self::FolderClosed => "\u{f07b}",
                Self::Scratchpad => "\u{f0c3}",
                Self::ChevronDown => "\u{f078}",
                Self::ChevronRight => "\u{f054}",
                Self::Check => "\u{f00c}",
                Self::Unchecked => "\u{f10c}",
                Self::Close => "\u{f00d}",
                Self::Plus => "\u{f067}",
                Self::LayoutStacked => "\u{f0c9}",
                Self::LayoutSideBySide => "\u{f0db}",
                Self::Sidebar => "\u{f0db}",
                Self::Zoom => "\u{f065}",
                Self::Jump => "\u{f05b}",
                Self::Refresh => "\u{f021}",
                Self::Theme => "\u{f1fc}",
                Self::Keybindings => "\u{f11c}",
                Self::Transport => "\u{f0ac}",
                Self::Help => "\u{f059}",
                Self::Quit => "\u{f011}",
            },
            IconMode::Unicode => match self {
                // Primary Navigation
                Self::Workspaces => "▤",
                Self::Environments => "◇",
                Self::History => "◷",
                Self::Vault => "◈",
                Self::ApiCatalog => "▣",
                Self::Sessions => "◉",
                Self::Settings => "⚙",
                Self::Actions => "⌘",

                // Operations
                Self::Send => "▸",
                Self::Cancel => "■",
                Self::Save => "↓",
                Self::Copy => "⧉",
                Self::Source => "⟨⟩",
                Self::Compare => "⇄",
                Self::Favorite => "★",
                Self::Delete => "✕",
                Self::NewRequest => "+",
                Self::ImportCurl => "⇣",
                Self::Filter => "▽",
                Self::Search => "⌕",
                Self::Edit => "✎",
                Self::Method => "⇄",
                Self::Auth => "⚷",
                Self::Tests => "✓",
                Self::Attach => "⊞",
                Self::Reset => "↺",
                Self::LoadTest => "»",
                Self::Export => "↗",

                // Application States
                Self::Completed => "✓",
                Self::Modified => "●",
                Self::Streaming => "≈",
                Self::Protected => "◆",
                Self::Conflict => "▲",
                Self::Failed => "✕",
                Self::Temporary => "◌",
                Self::Missing => "?",
                Self::ReadyDot => "●",

                // Structure & Controls
                Self::Brand => "◆",
                Self::FolderOpen => "▫",
                Self::FolderClosed => "▪",
                Self::Scratchpad => "◌",
                Self::ChevronDown => "▾",
                Self::ChevronRight => "▸",
                Self::Check => "✓",
                Self::Unchecked => "○",
                Self::Close => "×",
                Self::Plus => "+",
                Self::LayoutStacked => "⬓",
                Self::LayoutSideBySide => "◫",
                Self::Sidebar => "◧",
                Self::Zoom => "⤢",
                Self::Jump => "⌖",
                Self::Refresh => "↻",
                Self::Theme => "◐",
                Self::Keybindings => "⌧",
                Self::Transport => "⇄",
                Self::Help => "?",
                Self::Quit => "⏻",
            },
            IconMode::Ascii => match self {
                // Primary Navigation
                Self::Workspaces => "W",
                Self::Environments => "E",
                Self::History => "H",
                Self::Vault => "V",
                Self::ApiCatalog => "C",
                Self::Sessions => "K",
                Self::Settings => "S",
                Self::Actions => ":",

                // Operations
                Self::Send => ">",
                Self::Cancel => "x",
                Self::Save => "S",
                Self::Copy => "c",
                Self::Source => "<>",
                Self::Compare => "<>",
                Self::Favorite => "*",
                Self::Delete => "d",
                Self::NewRequest => "+",
                Self::ImportCurl => "i",
                Self::Filter => "f",
                Self::Search => "/",
                Self::Edit => "e",
                Self::Method => "m",
                Self::Auth => "a",
                Self::Tests => "t",
                Self::Attach => "@",
                Self::Reset => "u",
                Self::LoadTest => "L",
                Self::Export => "x",

                // Application States
                Self::Completed => "+",
                Self::Modified => "*",
                Self::Streaming => "~",
                Self::Protected => "!",
                Self::Conflict => "!",
                Self::Failed => "x",
                Self::Temporary => "o",
                Self::Missing => "?",
                Self::ReadyDot => "*",

                // Structure & Controls
                Self::Brand => "*",
                Self::FolderOpen => "v",
                Self::FolderClosed => ">",
                Self::Scratchpad => "~",
                Self::ChevronDown => "v",
                Self::ChevronRight => ">",
                Self::Check => "x",
                Self::Unchecked => " ",
                Self::Close => "x",
                Self::Plus => "+",
                Self::LayoutStacked => "=",
                Self::LayoutSideBySide => "|",
                Self::Sidebar => "[",
                Self::Zoom => "z",
                Self::Jump => "j",
                Self::Refresh => "R",
                Self::Theme => "T",
                Self::Keybindings => "?",
                Self::Transport => "t",
                Self::Help => "?",
                Self::Quit => "q",
            },
        }
    }

    /// Navigation-rail marker that stays recognizable even in `IconMode::None` (1-letter mnemonic).
    pub const fn rail_marker(self, mode: IconMode) -> &'static str {
        match mode {
            IconMode::None => self.str(IconMode::Ascii),
            other => self.str(other),
        }
    }

    /// Semantic icon color derived exclusively from semantic theme tokens.
    pub fn semantic_color(self, theme: &Theme) -> Color {
        match self {
            // Success
            Self::Send | Self::Completed | Self::Check | Self::Tests => theme.success,
            // Danger
            Self::Cancel | Self::Delete | Self::Conflict | Self::Failed | Self::Quit => {
                theme.danger
            }
            // Warning
            Self::Modified | Self::Favorite | Self::Protected | Self::Missing | Self::Reset => {
                theme.warning
            }
            // Streaming
            Self::Streaming | Self::LoadTest => theme.streaming,
            // Structural
            Self::Environments
            | Self::ApiCatalog
            | Self::Source
            | Self::Compare
            | Self::Scratchpad
            | Self::Temporary
            | Self::Auth
            | Self::Method => theme.structural,
            // Accent (focus & interactive actions)
            Self::Brand
            | Self::Workspaces
            | Self::Actions
            | Self::Save
            | Self::NewRequest
            | Self::ImportCurl
            | Self::Edit
            | Self::Filter
            | Self::Jump
            | Self::Zoom
            | Self::Plus
            | Self::ReadyDot => theme.accent,
            // Secondary metadata & utility controls
            Self::History
            | Self::Vault
            | Self::Sessions
            | Self::Settings
            | Self::Copy
            | Self::Search
            | Self::Attach
            | Self::Export
            | Self::FolderOpen
            | Self::FolderClosed
            | Self::LayoutStacked
            | Self::LayoutSideBySide
            | Self::Sidebar
            | Self::Refresh
            | Self::Theme
            | Self::Keybindings
            | Self::Transport
            | Self::Help => theme.secondary_foreground,
            // Dimmed chrome controls
            Self::ChevronDown | Self::ChevronRight | Self::Unchecked | Self::Close => theme.dimmed,
        }
    }

    /// Render a glyph with trailing space as a styled span, or `None` when in `IconMode::None`.
    pub fn prefix_span(self, mode: IconMode, theme: &Theme, bg: Color) -> Option<Span<'static>> {
        let s = self.str(mode);
        if s.is_empty() {
            return None;
        }
        Some(Span::styled(
            format!("{s} "),
            Style::default().fg(self.semantic_color(theme)).bg(bg),
        ))
    }

    /// Render a glyph with a caller-overridden foreground color, or `None` in `IconMode::None`.
    pub fn prefix_span_colored(
        self,
        mode: IconMode,
        fg: Color,
        bg: Color,
    ) -> Option<Span<'static>> {
        let s = self.str(mode);
        if s.is_empty() {
            return None;
        }
        Some(Span::styled(
            format!("{s} "),
            Style::default().fg(fg).bg(bg),
        ))
    }
}

/// Convenience view over commonly referenced chrome glyphs, backed directly by [`Glyph`].
#[derive(Debug, Clone, Copy)]
pub struct Icons {
    pub brand: &'static str,
    pub nav_workspace: &'static str,
    pub nav_environments: &'static str,
    pub nav_history: &'static str,
    pub nav_catalog: &'static str,
    pub nav_sessions: &'static str,
    pub nav_settings: &'static str,
    pub caret_open: &'static str,
    pub caret_closed: &'static str,
    /// Vertical guide linking tree rows to the node they belong to.
    pub indent_guide: &'static str,
    pub dropdown: &'static str,
    pub send: &'static str,
    pub check: &'static str,
    pub unchecked: &'static str,
    pub modified: &'static str,
    pub ready_dot: &'static str,
    pub close: &'static str,
    pub star: &'static str,
    pub search: &'static str,
}

impl Icons {
    pub const fn for_mode(mode: IconMode) -> Self {
        Self {
            brand: Glyph::Brand.str(mode),
            nav_workspace: Glyph::Workspaces.rail_marker(mode),
            nav_environments: Glyph::Environments.rail_marker(mode),
            nav_history: Glyph::History.rail_marker(mode),
            nav_catalog: Glyph::ApiCatalog.rail_marker(mode),
            nav_sessions: Glyph::Sessions.rail_marker(mode),
            nav_settings: Glyph::Settings.rail_marker(mode),
            caret_open: match mode {
                IconMode::None => "-",
                _ => Glyph::ChevronDown.str(mode),
            },
            caret_closed: match mode {
                IconMode::None => "+",
                _ => Glyph::ChevronRight.str(mode),
            },
            indent_guide: match mode {
                IconMode::Ascii => "|",
                IconMode::None => " ",
                _ => "│",
            },
            dropdown: match mode {
                IconMode::None => "",
                _ => Glyph::ChevronDown.str(mode),
            },
            send: Glyph::Send.str(mode),
            check: match mode {
                IconMode::None => "x",
                _ => Glyph::Check.str(mode),
            },
            unchecked: match mode {
                IconMode::None => " ",
                _ => Glyph::Unchecked.str(mode),
            },
            modified: match mode {
                IconMode::None => "*",
                _ => Glyph::Modified.str(mode),
            },
            ready_dot: Glyph::ReadyDot.str(mode),
            close: match mode {
                IconMode::None => "x",
                _ => Glyph::Close.str(mode),
            },
            star: Glyph::Favorite.str(mode),
            search: Glyph::Search.str(mode),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_provides_ascii_fallback_and_clean_none_mode() {
        let all_glyphs = [
            Glyph::Workspaces,
            Glyph::Environments,
            Glyph::History,
            Glyph::Vault,
            Glyph::ApiCatalog,
            Glyph::Sessions,
            Glyph::Settings,
            Glyph::Actions,
            Glyph::Send,
            Glyph::Cancel,
            Glyph::Save,
            Glyph::Copy,
            Glyph::Source,
            Glyph::Compare,
            Glyph::Favorite,
            Glyph::Delete,
            Glyph::Completed,
            Glyph::Modified,
            Glyph::Streaming,
            Glyph::Protected,
            Glyph::Conflict,
            Glyph::Failed,
            Glyph::Brand,
            Glyph::FolderOpen,
            Glyph::FolderClosed,
            Glyph::Scratchpad,
        ];
        let theme = Theme::default_dark();
        for g in all_glyphs {
            assert!(!g.str(IconMode::Nerd).is_empty());
            assert!(!g.str(IconMode::Unicode).is_empty());
            let ascii = g.str(IconMode::Ascii);
            assert!(!ascii.is_empty() && ascii.is_ascii());
            assert_eq!(g.str(IconMode::None), "");
            assert!(
                g.prefix_span(IconMode::None, &theme, theme.canvas)
                    .is_none()
            );
            assert!(
                g.prefix_span(IconMode::Nerd, &theme, theme.canvas)
                    .is_some()
            );
        }
    }

    #[test]
    fn icon_mode_cycles_through_all_four_modes() {
        let mut mode = IconMode::Unicode;
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.push(mode);
            mode = mode.next();
        }
        assert_eq!(
            seen,
            vec![
                IconMode::Unicode,
                IconMode::Nerd,
                IconMode::Ascii,
                IconMode::None
            ]
        );
        assert_eq!(mode, IconMode::Unicode);
    }
}
