use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;

use crate::app::paths::AppPaths;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyChord {
    pub fn from_event(ev: KeyEvent) -> Self {
        let mut mods = ev.modifiers;
        // Crossterm reports SHIFT alongside uppercase Char('E'); normalize so `E` matches `Char('E')`
        if let KeyCode::Char(c) = ev.code
            && (c.is_ascii_uppercase() || !c.is_ascii_alphanumeric())
        {
            mods.remove(KeyModifiers::SHIFT);
        }
        Self {
            code: ev.code,
            modifiers: mods,
        }
    }

    pub fn char(c: char) -> Self {
        Self {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::NONE,
        }
    }

    pub fn ctrl(c: char) -> Self {
        Self {
            code: KeyCode::Char(c.to_ascii_lowercase()),
            modifiers: KeyModifiers::CONTROL,
        }
    }

    pub fn plain(code: KeyCode) -> Self {
        Self {
            code,
            modifiers: KeyModifiers::NONE,
        }
    }

    pub fn display_label(self) -> String {
        let mut prefix = String::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            prefix.push_str("Ctrl-");
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            prefix.push_str("Alt-");
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            prefix.push_str("Shift-");
        }
        let key = match self.code {
            KeyCode::Char(' ') => "Space".to_string(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "Enter".to_string(),
            KeyCode::Esc => "Esc".to_string(),
            KeyCode::Tab => "Tab".to_string(),
            KeyCode::BackTab => "Shift-Tab".to_string(),
            KeyCode::Up => "Up".to_string(),
            KeyCode::Down => "Down".to_string(),
            KeyCode::Left => "Left".to_string(),
            KeyCode::Right => "Right".to_string(),
            KeyCode::PageUp => "PgUp".to_string(),
            KeyCode::PageDown => "PgDn".to_string(),
            KeyCode::Home => "Home".to_string(),
            KeyCode::End => "End".to_string(),
            KeyCode::Backspace => "Bksp".to_string(),
            KeyCode::Delete => "Del".to_string(),
            KeyCode::F(n) => format!("F{n}"),
            _ => "Key".to_string(),
        };
        if matches!(self.code, KeyCode::BackTab) {
            key
        } else {
            format!("{prefix}{key}")
        }
    }
}

/// Windows reports AltGr as `CONTROL | ALT` alongside the character it produced (e.g. `/` on ABNT2
/// or `@` on German layouts). Strip both so the character is handled as plain text.
///
/// ASCII letters and digits are left alone: AltGr produces symbols and accented letters, so those
/// are real Ctrl-Alt chords. Stripping them would turn Ctrl-Alt-r into `r` (execute request) and
/// make custom `Ctrl-Alt-*` bindings unreachable.
pub fn normalize_altgr(mut ev: KeyEvent) -> KeyEvent {
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    if ev.modifiers.contains(altgr)
        && matches!(ev.code, KeyCode::Char(c) if !c.is_control() && !c.is_ascii_alphanumeric())
    {
        ev.modifiers.remove(altgr);
    }
    ev
}

pub fn parse_key_chord(raw: &str) -> Result<KeyChord, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("key binding cannot be empty".to_string());
    }

    // Special literal single-character keys like "-"
    if trimmed == "-" {
        return Ok(KeyChord::char('-'));
    }

    let mut modifiers = KeyModifiers::NONE;
    let parts: Vec<&str> = trimmed.split('-').collect();
    let key_part = if parts.len() > 1 {
        for &m in &parts[..parts.len() - 1] {
            match m.to_ascii_lowercase().as_str() {
                "ctrl" | "c" => modifiers |= KeyModifiers::CONTROL,
                "alt" | "meta" | "m" => modifiers |= KeyModifiers::ALT,
                "shift" | "s" => modifiers |= KeyModifiers::SHIFT,
                other => return Err(format!("unknown modifier '{other}' in '{raw}'")),
            }
        }
        parts[parts.len() - 1]
    } else {
        trimmed
    };

    let code = match key_part.to_ascii_lowercase().as_str() {
        "enter" | "cr" | "return" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "tab" => {
            if modifiers.contains(KeyModifiers::SHIFT) {
                modifiers.remove(KeyModifiers::SHIFT);
                KeyCode::BackTab
            } else {
                KeyCode::Tab
            }
        }
        "backtab" => KeyCode::BackTab,
        "space" => KeyCode::Char(' '),
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "backspace" | "bs" => KeyCode::Backspace,
        "delete" | "del" => KeyCode::Delete,
        _ => {
            let mut chars = key_part.chars();
            let Some(ch) = chars.next() else {
                return Err(format!("missing key in '{raw}'"));
            };
            if chars.next().is_some() {
                return Err(format!("unknown key name '{key_part}' in '{raw}'"));
            }
            if modifiers.contains(KeyModifiers::SHIFT) && ch.is_ascii_alphabetic() {
                modifiers.remove(KeyModifiers::SHIFT);
                KeyCode::Char(ch.to_ascii_uppercase())
            } else {
                KeyCode::Char(ch)
            }
        }
    };

    Ok(KeyChord { code, modifiers })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BindableAction {
    MoveDown,
    MoveUp,
    MoveLeft,
    MoveRight,
    NextPanel,
    PrevPanel,
    Activate,
    Search,
    ExecuteRequest,
    CancelExecution,
    EditSource,
    OpenEnvironments,
    OpenProjects,
    OpenHistory,
    OpenSettings,
    OpenFilter,
    OpenCommandPalette,
    FuzzyFindRequest,
    EnterJumpMode,
    SaveRequest,
    NewRequestTab,
    CloseRequestTab,
    NextRequestTab,
    PrevRequestTab,
    EditUrl,
    SelectMethod,
    ToggleSidebar,
    ToggleLayoutOrientation,
    ToggleNavRail,
    ToggleIconMode,
    OpenPersonalWorkspace,
    CreatePersonalWorkspace,
    ToggleFavorite,
    RefreshWorkspace,
    CopyContextual,
    CopyAsCurl,
    EditBody,
    EditBodyExternal,
    AttachUploadFile,
    NewScratchpadRequest,
    ClearDrafts,
    ToggleZoomPanel,
    ToggleAutoReload,
    OpenCookieJar,
    RunLoadTest,
    OpenOpenApiExplorer,
    ImportOpenApiSpec,
    OpenActiveExecutions,
    ExportResponse,
    TogglePrettyRaw,
    ToggleJsonTree,
    ToggleJsonTable,
    ToggleWrap,
    ToggleFollowTail,
    TogglePauseDisplay,
    ToggleRevealSecrets,
    CycleTheme,
    ToggleTransport,
    CompareHistory,
    ResetOverride,
    ResetAllOverrides,
    Help,
    Back,
    Quit,
}

impl BindableAction {
    pub fn from_config_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "move_down" => Some(Self::MoveDown),
            "move_up" => Some(Self::MoveUp),
            "move_left" => Some(Self::MoveLeft),
            "move_right" => Some(Self::MoveRight),
            "next_panel" => Some(Self::NextPanel),
            "prev_panel" => Some(Self::PrevPanel),
            "activate" => Some(Self::Activate),
            "search" => Some(Self::Search),
            "execute_request" | "run" => Some(Self::ExecuteRequest),
            "cancel_execution" | "cancel" => Some(Self::CancelExecution),
            "edit_source" | "edit" => Some(Self::EditSource),
            "open_environments" | "environments" => Some(Self::OpenEnvironments),
            "open_projects" | "projects" => Some(Self::OpenProjects),
            "open_history" | "history" => Some(Self::OpenHistory),
            "open_settings" | "settings" => Some(Self::OpenSettings),
            "open_filter" | "filter" => Some(Self::OpenFilter),
            "command_palette" => Some(Self::OpenCommandPalette),
            "fuzzy_find" => Some(Self::FuzzyFindRequest),
            "jump_mode" | "jump" => Some(Self::EnterJumpMode),
            "save_request" | "save" => Some(Self::SaveRequest),
            "new_request_tab" => Some(Self::NewRequestTab),
            "close_tab" => Some(Self::CloseRequestTab),
            "next_tab" => Some(Self::NextRequestTab),
            "prev_tab" => Some(Self::PrevRequestTab),
            "edit_url" | "focus_url" => Some(Self::EditUrl),
            "select_method" | "method" => Some(Self::SelectMethod),
            "toggle_sidebar" => Some(Self::ToggleSidebar),
            "toggle_layout" | "toggle_layout_orientation" => Some(Self::ToggleLayoutOrientation),
            "toggle_nav_rail" | "toggle_rail" => Some(Self::ToggleNavRail),
            "toggle_icons" | "toggle_icon_mode" => Some(Self::ToggleIconMode),
            "open_personal_workspace" => Some(Self::OpenPersonalWorkspace),
            "create_personal_workspace" => Some(Self::CreatePersonalWorkspace),
            "toggle_favorite" => Some(Self::ToggleFavorite),
            "refresh_workspace" | "refresh" => Some(Self::RefreshWorkspace),
            "copy" => Some(Self::CopyContextual),
            "copy_as_curl" | "curl" => Some(Self::CopyAsCurl),
            "edit_body" | "edit_body_inline" => Some(Self::EditBody),
            "edit_body_external" => Some(Self::EditBodyExternal),
            "attach_file" | "upload_file" | "file_picker" => Some(Self::AttachUploadFile),
            "new_request" | "scratchpad" | "import_curl" => Some(Self::NewScratchpadRequest),
            "clear_drafts" | "clear_scratchpad" => Some(Self::ClearDrafts),
            "zoom_panel" | "toggle_zoom" => Some(Self::ToggleZoomPanel),
            "toggle_auto_reload" | "auto_reload" => Some(Self::ToggleAutoReload),
            "cookie_jar" | "cookies" => Some(Self::OpenCookieJar),
            "load_test" | "load" | "benchmark" => Some(Self::RunLoadTest),
            "openapi" | "swagger" | "endpoints" => Some(Self::OpenOpenApiExplorer),
            "import_openapi" | "openapi_import" => Some(Self::ImportOpenApiSpec),
            "active_executions" | "active" => Some(Self::OpenActiveExecutions),
            "export" => Some(Self::ExportResponse),
            "toggle_pretty" => Some(Self::TogglePrettyRaw),
            "toggle_json_tree" => Some(Self::ToggleJsonTree),
            "toggle_json_table" => Some(Self::ToggleJsonTable),
            "toggle_wrap" => Some(Self::ToggleWrap),
            "toggle_follow_tail" => Some(Self::ToggleFollowTail),
            "toggle_pause_display" => Some(Self::TogglePauseDisplay),
            "toggle_reveal_secrets" => Some(Self::ToggleRevealSecrets),
            "cycle_theme" => Some(Self::CycleTheme),
            "toggle_transport" | "switch_transport" => Some(Self::ToggleTransport),
            "compare_history" => Some(Self::CompareHistory),
            "reset_override" => Some(Self::ResetOverride),
            "reset_all_overrides" => Some(Self::ResetAllOverrides),
            "help" => Some(Self::Help),
            "back" => Some(Self::Back),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::MoveDown => "Move selection / scroll down",
            Self::MoveUp => "Move selection / scroll up",
            Self::MoveLeft => "Previous tab / collapse node",
            Self::MoveRight => "Next tab / expand node",
            Self::NextPanel => "Focus next panel",
            Self::PrevPanel => "Focus previous panel",
            Self::Activate => "Open / inspect / edit item",
            Self::Search => "Search within current panel",
            Self::ExecuteRequest => "Execute selected request explicitly",
            Self::CancelExecution => "Cancel active execution",
            Self::EditSource => "Open request source in external editor",
            Self::OpenEnvironments => "Open environment manager & provenance",
            Self::OpenProjects => "Open project selector",
            Self::OpenHistory => "Open execution history browser",
            Self::OpenSettings => "Open settings & configuration provenance",
            Self::OpenFilter => "Filter response with jq",
            Self::OpenCommandPalette => "Open searchable command palette",
            Self::FuzzyFindRequest => "Fuzzy-find request in workspace (prefix `>` for commands)",
            Self::EnterJumpMode => "Enter Jump Mode (fast focus hints over visible regions)",
            Self::SaveRequest => "Save modified or temporary request to .http file",
            Self::NewRequestTab => "New blank request tab in composer",
            Self::CloseRequestTab => "Close active request tab",
            Self::NextRequestTab => "Switch to next open request tab",
            Self::PrevRequestTab => "Switch to previous open request tab",
            Self::EditUrl => "Edit request URL inline (supports {{var}} autocomplete & cURL paste)",
            Self::SelectMethod => "Select HTTP / gRPC request method",
            Self::ToggleSidebar => "Toggle workspace sidebar (distraction-free mode)",
            Self::ToggleLayoutOrientation => {
                "Toggle Stacked vs Side-by-Side request/response layout"
            }
            Self::ToggleNavRail => "Toggle primary navigation rail",
            Self::ToggleIconMode => "Switch icon rendering mode (Unicode <-> ASCII)",
            Self::OpenPersonalWorkspace => "Open default Personal local workspace",
            Self::CreatePersonalWorkspace => "Create a new Personal local workspace",
            Self::ToggleFavorite => "Toggle favorite on selected request/project",
            Self::RefreshWorkspace => "Refresh workspace files from disk",
            Self::CopyContextual => "Copy selected value / body / header",
            Self::CopyAsCurl => "Copy selected request as cURL command",
            Self::EditBody => "Edit temporary request body in-TUI (syntax highlighted)",
            Self::EditBodyExternal => "Edit temporary request body in external $EDITOR",
            Self::AttachUploadFile => "Pick/attach file upload or body include",
            Self::NewScratchpadRequest => "New in-memory scratchpad request or import cURL",
            Self::ClearDrafts => "Clear all unsaved temporary scratchpad drafts for this workspace",
            Self::ToggleZoomPanel => "Toggle zoom / maximize focused panel",
            Self::ToggleAutoReload => "Toggle automatic reload on external file edits",
            Self::OpenCookieJar => "Inspect & manage persistent session cookie jar",
            Self::RunLoadTest => "Run load test benchmark (# @load / # @scenario)",
            Self::OpenOpenApiExplorer => "Browse OpenAPI / Swagger endpoints & generate requests",
            Self::ImportOpenApiSpec => "Import OpenAPI / Swagger spec from local file or URL",
            Self::OpenActiveExecutions => "Open Active Requests / Streams drawer",
            Self::ExportResponse => "Export raw response body to file",
            Self::TogglePrettyRaw => "Toggle pretty JSON / raw body",
            Self::ToggleJsonTree => "Toggle interactive JSON tree view",
            Self::ToggleJsonTable => "Toggle JSON array table view",
            Self::ToggleWrap => "Toggle line wrapping",
            Self::ToggleFollowTail => "Toggle SSE follow-tail",
            Self::TogglePauseDisplay => "Toggle param/header enabled or pause SSE display",
            Self::ToggleRevealSecrets => "Temporarily reveal masked secrets",
            Self::CycleTheme => "Switch color theme live",
            Self::ToggleTransport => "Switch HTTP transport explicitly (Native <-> Curl)",
            Self::CompareHistory => "Compare current response with selected history entry",
            Self::ResetOverride => "Reset selected temporary override",
            Self::ResetAllOverrides => "Reset all temporary overrides for request",
            Self::Help => "Toggle contextual help",
            Self::Back => "Close overlay / return to workspace",
            Self::Quit => "Close view or quit Nuntio",
        }
    }
}

#[derive(Debug, Clone)]
pub struct KeyMap {
    bindings: HashMap<KeyChord, BindableAction>,
}

#[derive(Debug, Deserialize)]
struct KeybindingsFile {
    #[serde(default)]
    bindings: BTreeMap<String, String>,
}

impl KeyMap {
    pub fn defaults(vim_keybindings: bool) -> Self {
        let mut bindings = HashMap::new();

        // Standard navigation
        bindings.insert(KeyChord::plain(KeyCode::Down), BindableAction::MoveDown);
        bindings.insert(KeyChord::plain(KeyCode::Up), BindableAction::MoveUp);
        bindings.insert(KeyChord::plain(KeyCode::Left), BindableAction::MoveLeft);
        bindings.insert(KeyChord::plain(KeyCode::Right), BindableAction::MoveRight);
        if vim_keybindings {
            bindings.insert(KeyChord::char('j'), BindableAction::MoveDown);
            bindings.insert(KeyChord::char('k'), BindableAction::MoveUp);
            bindings.insert(KeyChord::char('h'), BindableAction::MoveLeft);
            bindings.insert(KeyChord::char('l'), BindableAction::MoveRight);
        }

        bindings.insert(KeyChord::plain(KeyCode::Tab), BindableAction::NextPanel);
        bindings.insert(KeyChord::plain(KeyCode::BackTab), BindableAction::PrevPanel);
        bindings.insert(KeyChord::plain(KeyCode::Enter), BindableAction::Activate);
        bindings.insert(KeyChord::plain(KeyCode::Esc), BindableAction::Back);

        // Core workflow bindings (Section 25)
        bindings.insert(KeyChord::char('/'), BindableAction::Search);
        bindings.insert(KeyChord::char('r'), BindableAction::ExecuteRequest);
        bindings.insert(KeyChord::char('c'), BindableAction::CancelExecution);
        bindings.insert(KeyChord::char('e'), BindableAction::EditSource);
        bindings.insert(KeyChord::char('E'), BindableAction::OpenEnvironments);
        bindings.insert(KeyChord::char('p'), BindableAction::OpenProjects);
        bindings.insert(KeyChord::char('f'), BindableAction::OpenFilter);
        bindings.insert(KeyChord::char('H'), BindableAction::OpenHistory);
        bindings.insert(KeyChord::char('S'), BindableAction::OpenSettings);
        bindings.insert(KeyChord::char('y'), BindableAction::CopyContextual);
        bindings.insert(KeyChord::char('C'), BindableAction::CopyAsCurl);
        bindings.insert(KeyChord::ctrl('e'), BindableAction::EditBody);
        bindings.insert(KeyChord::ctrl('o'), BindableAction::EnterJumpMode);
        bindings.insert(KeyChord::ctrl('s'), BindableAction::SaveRequest);
        bindings.insert(KeyChord::ctrl('n'), BindableAction::NewRequestTab);
        bindings.insert(KeyChord::ctrl('w'), BindableAction::CloseRequestTab);
        bindings.insert(KeyChord::ctrl('l'), BindableAction::EditUrl);
        bindings.insert(KeyChord::char('m'), BindableAction::SelectMethod);
        bindings.insert(KeyChord::ctrl('b'), BindableAction::ToggleSidebar);
        bindings.insert(
            KeyChord::char('\\'),
            BindableAction::ToggleLayoutOrientation,
        );
        bindings.insert(KeyChord::char('N'), BindableAction::NewScratchpadRequest);
        bindings.insert(KeyChord::char('z'), BindableAction::ToggleZoomPanel);
        bindings.insert(KeyChord::char('J'), BindableAction::OpenCookieJar);
        bindings.insert(KeyChord::char('L'), BindableAction::RunLoadTest);
        bindings.insert(KeyChord::char('O'), BindableAction::OpenOpenApiExplorer);
        bindings.insert(KeyChord::char('A'), BindableAction::OpenActiveExecutions);
        bindings.insert(KeyChord::char('?'), BindableAction::Help);
        bindings.insert(KeyChord::char('q'), BindableAction::Quit);

        // Productivity & inspection bindings
        bindings.insert(KeyChord::char(':'), BindableAction::OpenCommandPalette);
        bindings.insert(KeyChord::ctrl('p'), BindableAction::FuzzyFindRequest);
        bindings.insert(KeyChord::char('*'), BindableAction::ToggleFavorite);
        bindings.insert(KeyChord::char('R'), BindableAction::RefreshWorkspace);
        bindings.insert(KeyChord::char('x'), BindableAction::ExportResponse);
        bindings.insert(KeyChord::char('P'), BindableAction::TogglePrettyRaw);
        bindings.insert(KeyChord::char('t'), BindableAction::ToggleJsonTree);
        bindings.insert(KeyChord::char('b'), BindableAction::ToggleJsonTable);
        bindings.insert(KeyChord::char('w'), BindableAction::ToggleWrap);
        bindings.insert(KeyChord::char('F'), BindableAction::ToggleFollowTail);
        bindings.insert(KeyChord::char(' '), BindableAction::TogglePauseDisplay);
        bindings.insert(KeyChord::char('v'), BindableAction::ToggleRevealSecrets);
        bindings.insert(KeyChord::char('T'), BindableAction::CycleTheme);
        bindings.insert(KeyChord::char('D'), BindableAction::CompareHistory);
        bindings.insert(KeyChord::char('u'), BindableAction::ResetOverride);
        bindings.insert(KeyChord::char('U'), BindableAction::ResetAllOverrides);

        Self { bindings }
    }

    /// Load default keybindings merged with optional `~/.config/nuntio/keybindings.toml`.
    /// Detects unknown action names, invalid keys, and conflicting bindings within the file.
    pub fn load(vim_keybindings: bool, paths: &AppPaths) -> (Self, Vec<String>) {
        let mut map = Self::defaults(vim_keybindings);
        let file = paths.keybindings_file();
        if !file.exists() {
            return (map, Vec::new());
        }
        let warnings = map.apply_file(&file);
        (map, warnings)
    }

    pub fn apply_file(&mut self, path: &Path) -> Vec<String> {
        let mut warnings = Vec::new();
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                warnings.push(format!("failed to read {}: {e}", path.display()));
                return warnings;
            }
        };
        let parsed: KeybindingsFile = match toml::from_str(&raw) {
            Ok(p) => p,
            Err(e) => {
                warnings.push(format!(
                    "invalid keybindings TOML in {}: {e}",
                    path.display()
                ));
                return warnings;
            }
        };

        let mut seen_custom: HashMap<KeyChord, String> = HashMap::new();
        for (action_name, key_str) in parsed.bindings {
            let Some(action) = BindableAction::from_config_name(&action_name) else {
                warnings.push(format!("unknown keybinding action '{action_name}'"));
                continue;
            };
            let chord = match parse_key_chord(&key_str) {
                Ok(c) => c,
                Err(err) => {
                    warnings.push(format!("keybinding '{action_name}': {err}"));
                    continue;
                }
            };
            if let Some(prev_action) = seen_custom.get(&chord) {
                warnings.push(format!(
                    "conflicting custom keybinding '{}': bound to both '{prev_action}' and '{action_name}'",
                    chord.display_label()
                ));
                continue;
            }
            seen_custom.insert(chord, action_name);
            // Remove existing primary binding for this action if rebinding
            self.bindings.retain(|_, existing| *existing != action);
            self.bindings.insert(chord, action);
        }

        warnings
    }

    pub fn resolve(&self, ev: KeyEvent) -> Option<BindableAction> {
        self.bindings.get(&KeyChord::from_event(ev)).copied()
    }

    pub fn key_for(&self, action: BindableAction) -> Option<String> {
        let mut keys: Vec<String> = self
            .bindings
            .iter()
            .filter(|(_, a)| **a == action)
            .map(|(chord, _)| chord.display_label())
            .collect();
        keys.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
        keys.into_iter().next()
    }

    pub fn help_entries(&self) -> Vec<(String, &'static str)> {
        let mut grouped: BTreeMap<BindableAction, Vec<String>> = BTreeMap::new();
        for (chord, action) in &self.bindings {
            grouped
                .entry(*action)
                .or_default()
                .push(chord.display_label());
        }
        grouped
            .into_iter()
            .map(|(action, mut keys)| {
                keys.sort();
                (keys.join(" / "), action.description())
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn altgr_symbols_become_plain_text_but_ctrl_alt_chords_survive() {
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;

        for c in ['/', '@', '{', '\\', '€', 'ą'] {
            let ev = normalize_altgr(KeyEvent::new(KeyCode::Char(c), altgr));
            assert_eq!(ev.code, KeyCode::Char(c));
            assert_eq!(ev.modifiers, KeyModifiers::NONE, "AltGr symbol {c:?}");
        }

        // Real chords keep their modifiers, so Ctrl-Alt-r never resolves to `r` (execute request)
        let km = KeyMap::defaults(true);
        for c in ['r', 'c', 'R', '1'] {
            let ev = normalize_altgr(KeyEvent::new(KeyCode::Char(c), altgr));
            assert_eq!(ev.modifiers, altgr, "Ctrl-Alt chord {c:?}");
            assert_eq!(km.resolve(ev), None);
        }

        // A lone Ctrl or Alt is never AltGr
        for mods in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let ev = normalize_altgr(KeyEvent::new(KeyCode::Char('/'), mods));
            assert_eq!(ev.modifiers, mods);
        }
    }

    #[test]
    fn parses_chords_and_detects_custom_conflicts() {
        assert_eq!(parse_key_chord("Ctrl-p").unwrap(), KeyChord::ctrl('p'));
        assert_eq!(
            parse_key_chord("Shift-Tab").unwrap(),
            KeyChord::plain(KeyCode::BackTab)
        );

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keybindings.toml");
        fs::write(
            &file,
            r#"
[bindings]
execute_request = "x"
cancel_execution = "x"
unknown_cmd = "z"
"#,
        )
        .unwrap();

        let mut km = KeyMap::defaults(true);
        let warnings = km.apply_file(&file);
        assert_eq!(warnings.len(), 2);
        assert!(warnings.iter().any(|w| w.contains("conflicting")));
        assert!(warnings.iter().any(|w| w.contains("unknown")));
    }
}
