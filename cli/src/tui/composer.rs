//! Interactive Request Composer helpers: inline URL bar editor with safe `{{var}}`
//! autocomplete, paste-cURL detection, Auth projection over standard headers, and
//! explicit request lifecycle states (`Saved`, `Modified`, `Temporary`, `Conflict`, `Missing`).

use base64::Engine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::environments::InspectedEnv;
use crate::app::sanitize::sanitize_terminal_inline;
use crate::document::RequestBlock;

pub const COMPOSER_METHODS: &[&str] = &[
    "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "GRPC",
];

/// Explicit persistence/sync state of a request in the workbench (ADR 0009).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestLifecycleState {
    Saved,
    Modified,
    Temporary,
    Conflict,
    Missing,
}

impl RequestLifecycleState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Saved => "Saved",
            Self::Modified => "Modified",
            Self::Temporary => "Temporary",
            Self::Conflict => "Conflict",
            Self::Missing => "Missing",
        }
    }
}

/// Safe variable completion suggestion shown when typing `{{` in the URL bar.
/// Secret values are NEVER exposed in completion previews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarCompletionItem {
    pub name: String,
    pub preview: String,
    pub source_label: String,
    pub sensitive: bool,
}

/// Outcome of handling a key inside the inline URL composer editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlEditorOutcome {
    Continue,
    CommitUrl(String),
    ImportCurl(String),
    Cancel,
}

/// Inline single-line URL composer state (Insert mode).
#[derive(Debug, Clone)]
pub struct UrlEditorState {
    pub text: String,
    pub cursor_col: usize,
    pub original_text: String,
    pub suggestions: Vec<VarCompletionItem>,
    pub suggestion_idx: usize,
    pub popup_open: bool,
}

impl UrlEditorState {
    pub fn new(initial: String, env: &InspectedEnv) -> Self {
        let cursor_col = initial.chars().count();
        let mut st = Self {
            original_text: initial.clone(),
            text: initial,
            cursor_col,
            suggestions: Vec::new(),
            suggestion_idx: 0,
            popup_open: false,
        };
        st.recompute_suggestions(env);
        st
    }

    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    fn byte_index_at(text: &str, char_col: usize) -> usize {
        text.char_indices()
            .nth(char_col)
            .map(|(i, _)| i)
            .unwrap_or(text.len())
    }

    pub fn has_visible_popup(&self) -> bool {
        self.popup_open && !self.suggestions.is_empty()
    }

    /// Find an open `{{prefix` immediately preceding `cursor_col`.
    fn active_template_prefix(&self) -> Option<(usize, String)> {
        let byte_pos = Self::byte_index_at(&self.text, self.cursor_col);
        let before = &self.text[..byte_pos];
        let open = before.rfind("{{")?;
        let after_open = &before[open + 2..];
        if after_open.contains("}}") || after_open.contains(' ') {
            return None;
        }
        let open_char_col = self.text[..open].chars().count();
        Some((open_char_col, after_open.to_string()))
    }

    pub fn recompute_suggestions(&mut self, env: &InspectedEnv) {
        let Some((_, prefix)) = self.active_template_prefix() else {
            self.suggestions.clear();
            self.popup_open = false;
            self.suggestion_idx = 0;
            return;
        };
        let lower = prefix.to_ascii_lowercase();
        let mut items: Vec<VarCompletionItem> = env
            .non_os_variables()
            .into_iter()
            .filter(|v| lower.is_empty() || v.name.to_ascii_lowercase().contains(&lower))
            .map(|v| {
                // SECURITY INVARIANT: never reveal secret values in autocomplete previews!
                let preview = if v.sensitive {
                    "•••••••• [secret]".to_string()
                } else {
                    let safe = sanitize_terminal_inline(&v.display_value(false));
                    if safe.chars().count() > 28 {
                        format!("{}…", safe.chars().take(27).collect::<String>())
                    } else {
                        safe
                    }
                };
                VarCompletionItem {
                    name: v.name.clone(),
                    preview,
                    source_label: v.source.short_label().to_string(),
                    sensitive: v.sensitive,
                }
            })
            .collect();
        items.sort_by(|a, b| {
            let a_pref = a.name.to_ascii_lowercase().starts_with(&lower);
            let b_pref = b.name.to_ascii_lowercase().starts_with(&lower);
            b_pref.cmp(&a_pref).then_with(|| a.name.cmp(&b.name))
        });
        items.truncate(12);
        self.suggestions = items;
        self.suggestion_idx = 0;
        self.popup_open = !self.suggestions.is_empty();
    }

    pub fn accept_suggestion(&mut self, env: &InspectedEnv) -> bool {
        let Some((open_col, _)) = self.active_template_prefix() else {
            return false;
        };
        let Some(chosen) = self.suggestions.get(self.suggestion_idx).cloned() else {
            return false;
        };
        let start_b = Self::byte_index_at(&self.text, open_col);
        let end_b = Self::byte_index_at(&self.text, self.cursor_col);
        let replacement = format!("{{{{{}}}}}", chosen.name);
        self.text.replace_range(start_b..end_b, &replacement);
        self.cursor_col = open_col + replacement.chars().count();
        self.popup_open = false;
        self.recompute_suggestions(env);
        true
    }

    pub fn handle_key(&mut self, ev: KeyEvent, env: &InspectedEnv) -> UrlEditorOutcome {
        let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        match ev.code {
            KeyCode::Esc => {
                if self.popup_open {
                    self.popup_open = false;
                    UrlEditorOutcome::Continue
                } else {
                    UrlEditorOutcome::Cancel
                }
            }
            KeyCode::Tab if self.has_visible_popup() => {
                self.accept_suggestion(env);
                UrlEditorOutcome::Continue
            }
            KeyCode::Down if self.has_visible_popup() => {
                self.suggestion_idx = (self.suggestion_idx + 1) % self.suggestions.len();
                UrlEditorOutcome::Continue
            }
            KeyCode::Up if self.has_visible_popup() => {
                self.suggestion_idx =
                    (self.suggestion_idx + self.suggestions.len() - 1) % self.suggestions.len();
                UrlEditorOutcome::Continue
            }
            KeyCode::Enter => {
                if self.has_visible_popup() {
                    self.accept_suggestion(env);
                    return UrlEditorOutcome::Continue;
                }
                let trimmed = self.text.trim();
                let normalized = trimmed
                    .strip_prefix("https://")
                    .or_else(|| trimmed.strip_prefix("http://"))
                    .filter(|rest| {
                        looks_like_curl_command(rest)
                            || rest.starts_with("http://")
                            || rest.starts_with("https://")
                    })
                    .unwrap_or(trimmed);
                if looks_like_curl_command(normalized) {
                    UrlEditorOutcome::ImportCurl(normalized.to_string())
                } else {
                    UrlEditorOutcome::CommitUrl(normalized.to_string())
                }
            }
            KeyCode::Left => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
                self.recompute_suggestions(env);
                UrlEditorOutcome::Continue
            }
            KeyCode::Right => {
                self.cursor_col = (self.cursor_col + 1).min(self.char_len());
                self.recompute_suggestions(env);
                UrlEditorOutcome::Continue
            }
            KeyCode::Home => {
                self.cursor_col = 0;
                self.recompute_suggestions(env);
                UrlEditorOutcome::Continue
            }
            KeyCode::End => {
                self.cursor_col = self.char_len();
                self.recompute_suggestions(env);
                UrlEditorOutcome::Continue
            }
            KeyCode::Char('a') if ctrl => {
                self.cursor_col = 0;
                self.recompute_suggestions(env);
                UrlEditorOutcome::Continue
            }
            KeyCode::Char('e') if ctrl => {
                self.cursor_col = self.char_len();
                self.recompute_suggestions(env);
                UrlEditorOutcome::Continue
            }
            KeyCode::Char('u') if ctrl => {
                let b = Self::byte_index_at(&self.text, self.cursor_col);
                self.text.drain(..b);
                self.cursor_col = 0;
                self.recompute_suggestions(env);
                UrlEditorOutcome::Continue
            }
            KeyCode::Char('w') if ctrl => {
                if self.cursor_col > 0 {
                    let chars: Vec<char> = self.text.chars().collect();
                    let mut idx = self.cursor_col;
                    while idx > 0 && chars[idx - 1].is_whitespace() {
                        idx -= 1;
                    }
                    while idx > 0 && !chars[idx - 1].is_whitespace() && chars[idx - 1] != '/' {
                        idx -= 1;
                    }
                    let s = Self::byte_index_at(&self.text, idx);
                    let e = Self::byte_index_at(&self.text, self.cursor_col);
                    self.text.drain(s..e);
                    self.cursor_col = idx;
                    self.recompute_suggestions(env);
                }
                UrlEditorOutcome::Continue
            }
            KeyCode::Backspace => {
                if self.cursor_col > 0 {
                    let s = Self::byte_index_at(&self.text, self.cursor_col - 1);
                    let e = Self::byte_index_at(&self.text, self.cursor_col);
                    self.text.drain(s..e);
                    self.cursor_col -= 1;
                    self.recompute_suggestions(env);
                }
                UrlEditorOutcome::Continue
            }
            KeyCode::Delete => {
                if self.cursor_col < self.char_len() {
                    let s = Self::byte_index_at(&self.text, self.cursor_col);
                    let e = Self::byte_index_at(&self.text, self.cursor_col + 1);
                    self.text.drain(s..e);
                    self.recompute_suggestions(env);
                }
                UrlEditorOutcome::Continue
            }
            KeyCode::Char(c) if !ctrl && !ev.modifiers.contains(KeyModifiers::ALT) => {
                let b = Self::byte_index_at(&self.text, self.cursor_col);
                self.text.insert(b, c);
                self.cursor_col += 1;
                self.recompute_suggestions(env);
                UrlEditorOutcome::Continue
            }
            _ => UrlEditorOutcome::Continue,
        }
    }
}

/// Detect whether pasted/entered URL bar text is a `curl` command (parsed purely as data).
pub fn looks_like_curl_command(raw: &str) -> bool {
    let trimmed = raw.trim_start();
    trimmed.starts_with("curl ")
        || trimmed.starts_with("curl\t")
        || trimmed.starts_with("curl\n")
        || trimmed.starts_with("curl.exe ")
}

/// Supported authentication projections over standard HTTP headers (no proprietary format).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthSchemeKind {
    None,
    Bearer,
    Basic,
    ApiKey,
}

impl AuthSchemeKind {
    pub const ALL: [Self; 4] = [Self::None, Self::Bearer, Self::Basic, Self::ApiKey];

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "No Auth",
            Self::Bearer => "Bearer Token",
            Self::Basic => "Basic Auth",
            Self::ApiKey => "API Key Header",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedAuth {
    pub kind: AuthSchemeKind,
    pub header_name: String,
    pub value: String,
    pub origin: &'static str,
}

/// Inspect effective request + shared headers to project the active authentication scheme.
pub fn detect_request_auth(
    effective_block: &RequestBlock,
    shared_block: Option<&RequestBlock>,
) -> DetectedAuth {
    let check_headers = |headers: &[crate::document::HeaderEntry], origin: &'static str| {
        if let Some(auth) = headers
            .iter()
            .rev()
            .find(|h| h.name.eq_ignore_ascii_case("authorization"))
        {
            let trimmed = auth.value.trim();
            if let Some(tok) = trimmed
                .strip_prefix("Bearer ")
                .or_else(|| trimmed.strip_prefix("bearer "))
            {
                return Some(DetectedAuth {
                    kind: AuthSchemeKind::Bearer,
                    header_name: auth.name.clone(),
                    value: tok.trim().to_string(),
                    origin,
                });
            }
            if let Some(b64) = trimmed
                .strip_prefix("Basic ")
                .or_else(|| trimmed.strip_prefix("basic "))
            {
                return Some(DetectedAuth {
                    kind: AuthSchemeKind::Basic,
                    header_name: auth.name.clone(),
                    value: b64.trim().to_string(),
                    origin,
                });
            }
            return Some(DetectedAuth {
                kind: AuthSchemeKind::ApiKey,
                header_name: auth.name.clone(),
                value: trimmed.to_string(),
                origin,
            });
        }
        if let Some(api_key) = headers.iter().rev().find(|h| {
            let l = h.name.to_ascii_lowercase();
            l == "x-api-key" || l == "api-key" || l == "x-auth-token"
        }) {
            return Some(DetectedAuth {
                kind: AuthSchemeKind::ApiKey,
                header_name: api_key.name.clone(),
                value: api_key.value.clone(),
                origin,
            });
        }
        None
    };

    if let Some(found) = check_headers(&effective_block.headers, "Request") {
        return found;
    }
    if let Some(shared) = shared_block
        && let Some(found) = check_headers(&shared.headers, "Workspace / Shared")
    {
        return found;
    }
    DetectedAuth {
        kind: AuthSchemeKind::None,
        header_name: String::new(),
        value: String::new(),
        origin: "None",
    }
}

/// Format an editable credential value for `Authorization` header storage.
/// Preserves `{{var}}` templates verbatim; encodes `user:pass` to base64 for Basic Auth.
pub fn format_auth_header_value(kind: AuthSchemeKind, raw_value: &str) -> Option<(String, String)> {
    let trimmed = raw_value.trim();
    match kind {
        AuthSchemeKind::None => None,
        AuthSchemeKind::Bearer => Some(("Authorization".to_string(), format!("Bearer {trimmed}"))),
        AuthSchemeKind::Basic => {
            if trimmed.contains("{{") || !trimmed.contains(':') {
                Some(("Authorization".to_string(), format!("Basic {trimmed}")))
            } else {
                let encoded = base64::engine::general_purpose::STANDARD.encode(trimmed.as_bytes());
                Some(("Authorization".to_string(), format!("Basic {encoded}")))
            }
        }
        AuthSchemeKind::ApiKey => Some(("X-API-Key".to_string(), trimmed.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::environments::{ResolvedVarEntry, VarSource};

    #[test]
    fn url_editor_autocompletes_variables_without_revealing_secrets() {
        let mut env = InspectedEnv::default();
        env.variables.insert(
            "BASE_URL".into(),
            ResolvedVarEntry {
                name: "BASE_URL".into(),
                value: "https://staging.example.com".into(),
                source: VarSource::HttpClientJson {
                    path: "http-client.env.json".into(),
                    section: "staging".into(),
                    private: false,
                },
                sensitive: false,
                overridden: Vec::new(),
            },
        );
        env.variables.insert(
            "API_KEY".into(),
            ResolvedVarEntry {
                name: "API_KEY".into(),
                value: "super-secret-value-123".into(),
                source: VarSource::HttpClientJson {
                    path: "http-client.private.env.json".into(),
                    section: "staging".into(),
                    private: true,
                },
                sensitive: true,
                overridden: Vec::new(),
            },
        );

        let mut ed = UrlEditorState::new("{{".into(), &env);
        assert!(ed.has_visible_popup());
        let secret_item = ed.suggestions.iter().find(|s| s.name == "API_KEY").unwrap();
        assert!(!secret_item.preview.contains("super-secret"));
        assert!(secret_item.preview.contains("secret"));

        // Typing 'B' filters to BASE_URL and Tab inserts {{BASE_URL}}
        ed.handle_key(KeyEvent::new(KeyCode::Char('B'), KeyModifiers::NONE), &env);
        assert_eq!(ed.suggestions.len(), 1);
        assert_eq!(ed.suggestions[0].name, "BASE_URL");
        ed.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), &env);
        assert_eq!(ed.text, "{{BASE_URL}}");
    }

    #[test]
    fn url_editor_detects_curl_paste_and_auth_projects_headers() {
        let env = InspectedEnv::default();
        let mut ed = UrlEditorState::new("curl -X POST https://api.example.com/items".into(), &env);
        let outcome = ed.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), &env);
        assert!(matches!(outcome, UrlEditorOutcome::ImportCurl(_)));

        let doc = crate::document::parse_document(
            "GET https://api.example.com/me\nAuthorization: Bearer {{API_TOKEN}}\n",
        );
        let auth = detect_request_auth(&doc.blocks[0], None);
        assert_eq!(auth.kind, AuthSchemeKind::Bearer);
        assert_eq!(auth.value, "{{API_TOKEN}}");
    }
}
