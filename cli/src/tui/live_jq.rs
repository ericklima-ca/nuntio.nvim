use serde_json::Value;

use crate::tui::app::AppliedFilter;

/// Live status of the inline `jq>` filter bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveJqStatus {
    Idle,
    Running,
    Ok { bytes: usize, truncated: bool },
    Error(String),
}

/// Inline, non-blocking live `jq>` filter bar pinned at the top of the Response Body pane.
/// Keeps 100% of the response visible underneath while filtering live as the user types.
#[derive(Debug, Clone)]
pub struct LiveJqBarState {
    pub execution_id: String,
    pub expression: String,
    pub cursor_col: usize,
    pub status: LiveJqStatus,
    pub previous_applied: Option<AppliedFilter>,
    pub saving_name: Option<String>,
    pub history_cursor: Option<usize>,
    pub suggestions: Vec<String>,
    pub suggestion_idx: usize,
    pub seq: u64,
    /// Parsed original response JSON cached once when opening the bar for instant key completion.
    pub original_json: Option<Value>,
}

impl LiveJqBarState {
    pub fn new(
        execution_id: String,
        initial_expr: String,
        previous_applied: Option<AppliedFilter>,
        raw_bytes: &[u8],
        initial_seq: u64,
    ) -> Self {
        let original_json = if raw_bytes.len() <= 4 * 1024 * 1024 {
            std::str::from_utf8(raw_bytes)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok())
        } else {
            None
        };
        let cursor_col = initial_expr.chars().count();
        let mut state = Self {
            execution_id,
            expression: initial_expr,
            cursor_col,
            status: LiveJqStatus::Idle,
            previous_applied,
            saving_name: None,
            history_cursor: None,
            suggestions: Vec::new(),
            suggestion_idx: 0,
            seq: initial_seq,
            original_json,
        };
        state.recompute_suggestions();
        state
    }

    pub fn char_len(&self) -> usize {
        self.expression.chars().count()
    }

    fn byte_index_at(text: &str, char_col: usize) -> usize {
        text.char_indices()
            .nth(char_col)
            .map(|(i, _)| i)
            .unwrap_or(text.len())
    }

    pub fn insert_char(&mut self, c: char) {
        let b = Self::byte_index_at(&self.expression, self.cursor_col);
        self.expression.insert(b, c);
        self.cursor_col += 1;
        self.history_cursor = None;
        self.recompute_suggestions();
    }

    pub fn backspace(&mut self) -> bool {
        if self.cursor_col == 0 {
            return false;
        }
        let start = Self::byte_index_at(&self.expression, self.cursor_col - 1);
        let end = Self::byte_index_at(&self.expression, self.cursor_col);
        self.expression.drain(start..end);
        self.cursor_col -= 1;
        self.history_cursor = None;
        self.recompute_suggestions();
        true
    }

    pub fn delete_char(&mut self) -> bool {
        let len = self.char_len();
        if self.cursor_col >= len {
            return false;
        }
        let start = Self::byte_index_at(&self.expression, self.cursor_col);
        let end = Self::byte_index_at(&self.expression, self.cursor_col + 1);
        self.expression.drain(start..end);
        self.history_cursor = None;
        self.recompute_suggestions();
        true
    }

    pub fn clear_expression(&mut self) {
        self.expression.clear();
        self.cursor_col = 0;
        self.history_cursor = None;
        self.recompute_suggestions();
    }

    pub fn delete_prev_word(&mut self) -> bool {
        if self.cursor_col == 0 {
            return false;
        }
        let chars: Vec<char> = self.expression.chars().collect();
        let mut idx = self.cursor_col;
        while idx > 0 && chars[idx - 1].is_whitespace() {
            idx -= 1;
        }
        while idx > 0
            && !chars[idx - 1].is_whitespace()
            && chars[idx - 1] != '.'
            && chars[idx - 1] != '|'
        {
            idx -= 1;
        }
        if idx == self.cursor_col && idx > 0 {
            idx -= 1;
        }
        let start = Self::byte_index_at(&self.expression, idx);
        let end = Self::byte_index_at(&self.expression, self.cursor_col);
        self.expression.drain(start..end);
        self.cursor_col = idx;
        self.history_cursor = None;
        self.recompute_suggestions();
        true
    }

    pub fn set_expression(&mut self, expr: String) {
        self.cursor_col = expr.chars().count();
        self.expression = expr;
        self.recompute_suggestions();
    }

    pub fn recompute_suggestions(&mut self) {
        self.suggestions = match &self.original_json {
            Some(root) => compute_jq_key_suggestions(root, &self.expression),
            None => Vec::new(),
        };
        if self.suggestions.is_empty() {
            self.suggestion_idx = 0;
        } else {
            self.suggestion_idx %= self.suggestions.len();
        }
    }

    /// Apply the currently highlighted key suggestion into the expression at the trailing segment.
    /// Returns `true` if the expression changed.
    pub fn apply_tab_completion(&mut self, reverse: bool) -> bool {
        if self.suggestions.is_empty() {
            return false;
        }
        let chosen = self.suggestions[self.suggestion_idx].clone();
        if reverse {
            self.suggestion_idx =
                (self.suggestion_idx + self.suggestions.len() - 1) % self.suggestions.len();
        } else {
            self.suggestion_idx = (self.suggestion_idx + 1) % self.suggestions.len();
        }

        let updated = apply_completion_to_expr(&self.expression, &chosen);
        if updated != self.expression {
            self.expression = updated;
            self.cursor_col = self.expression.chars().count();
            self.history_cursor = None;
            // Recompute for next level if the completed token is an object or array
            let next_suggestions = match &self.original_json {
                Some(root) => compute_jq_key_suggestions(root, &self.expression),
                None => Vec::new(),
            };
            if !next_suggestions.is_empty() && next_suggestions != self.suggestions {
                self.suggestions = next_suggestions;
                self.suggestion_idx = 0;
            }
            true
        } else {
            false
        }
    }
}

/// Extract the trailing pipe segment of a jq expression and suggest matching JSON keys
/// directly from the parsed response payload (zero subprocess latency!).
pub fn compute_jq_key_suggestions(root: &Value, expr: &str) -> Vec<String> {
    let segment = expr.rsplit('|').next().unwrap_or(expr).trim();

    // Empty or root `.` -> suggest top-level keys (or `[].key` for array of objects)
    if segment.is_empty() || segment == "." {
        return keys_for_value(root, "", true);
    }

    let Some(without_dot) = segment.strip_prefix('.') else {
        return Vec::new();
    };

    // Split path tokens like `slideshow.slides[].ti` into parent path + partial prefix
    let ends_with_dot = without_dot.ends_with('.');
    let raw_parts: Vec<&str> = without_dot.split('.').collect();
    let (parent_parts, partial) = if ends_with_dot {
        (&raw_parts[..raw_parts.len().saturating_sub(1)], "")
    } else if raw_parts.len() == 1 {
        (&[][..], raw_parts[0])
    } else {
        (
            &raw_parts[..raw_parts.len() - 1],
            raw_parts[raw_parts.len() - 1],
        )
    };

    // Walk `root` along parent_parts
    let mut curr = root;
    for &part in parent_parts {
        if part.is_empty() {
            continue;
        }
        let Some(next) = step_value(curr, part) else {
            return Vec::new();
        };
        curr = next;
    }

    // If `partial` itself ends with `[]` or `[N]`, step into it and suggest child keys
    if partial.ends_with(']')
        && let Some(next) = step_value(curr, partial)
    {
        return keys_for_value(next, "", false)
            .into_iter()
            .map(|k| format!("{partial}.{k}"))
            .collect();
    }

    // If `partial` exactly matches an object/array key and user hasn't typed `.` yet,
    // still return siblings matching `partial` (or if exact match is an array, offer `key[]`)
    let mut keys = keys_for_value(curr, partial, false);
    if !ends_with_dot
        && !partial.is_empty()
        && let Some(exact) = step_value(curr, partial)
    {
        match exact {
            Value::Array(_) => {
                let bracketed = format!("{partial}[]");
                if !keys.contains(&bracketed) {
                    keys.insert(0, bracketed);
                }
            }
            Value::Object(m) if !m.is_empty() => {
                let with_dot = format!("{partial}.");
                if !keys.contains(&with_dot) {
                    keys.insert(0, with_dot);
                }
            }
            _ => {}
        }
    }
    keys
}

fn step_value<'a>(val: &'a Value, segment: &str) -> Option<&'a Value> {
    // Handle `[]`, `[0]`, `slides[]`, `slides[0]`, or `"quoted"`
    let mut curr = val;
    let mut rest = segment;

    if !rest.starts_with('[') {
        let key_end = rest.find('[').unwrap_or(rest.len());
        let raw_key = &rest[..key_end];
        let key = raw_key
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(raw_key);
        if !key.is_empty() {
            curr = match curr {
                Value::Object(map) => map.get(key)?,
                Value::Array(arr) => arr.first()?.as_object()?.get(key)?,
                _ => return None,
            };
        }
        rest = &rest[key_end..];
    }

    while rest.starts_with('[') {
        let close = rest.find(']')?;
        let idx_str = rest[1..close].trim();
        let idx = if idx_str.is_empty() {
            0
        } else {
            idx_str.parse::<usize>().ok()?
        };
        curr = curr.as_array()?.get(idx)?;
        rest = &rest[close + 1..];
    }
    Some(curr)
}

fn keys_for_value(val: &Value, partial: &str, is_root: bool) -> Vec<String> {
    let partial_lower = partial.to_ascii_lowercase();
    match val {
        Value::Object(map) => {
            let mut keys: Vec<String> = map
                .keys()
                .filter(|k| {
                    partial_lower.is_empty() || k.to_ascii_lowercase().starts_with(&partial_lower)
                })
                .map(|k| format_jq_key(k))
                .collect();
            keys.sort();
            keys.truncate(12);
            keys
        }
        Value::Array(arr) => {
            if let Some(Value::Object(map)) = arr.first() {
                let mut keys: Vec<String> = map
                    .keys()
                    .filter(|k| {
                        partial_lower.is_empty()
                            || k.to_ascii_lowercase().starts_with(&partial_lower)
                    })
                    .map(|k| {
                        let fk = format_jq_key(k);
                        if is_root { format!("[].{fk}") } else { fk }
                    })
                    .collect();
                keys.sort();
                keys.truncate(12);
                keys
            } else if is_root {
                vec!["[]".to_string(), "[0]".to_string(), "length".to_string()]
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    }
}

fn format_jq_key(key: &str) -> String {
    let is_ident = !key.is_empty()
        && key.chars().enumerate().all(|(i, c)| {
            if i == 0 {
                c.is_ascii_alphabetic() || c == '_'
            } else {
                c.is_ascii_alphanumeric() || c == '_'
            }
        });
    if is_ident {
        key.to_string()
    } else {
        format!("\"{}\"", key.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn apply_completion_to_expr(expr: &str, suggestion: &str) -> String {
    let (prefix_pipe, tail) = match expr.rfind('|') {
        Some(idx) => (&expr[..=idx], &expr[idx + 1..]),
        None => ("", expr),
    };
    let leading_ws_len = tail.len() - tail.trim_start().len();
    let leading_ws = &tail[..leading_ws_len];
    let seg = tail[leading_ws_len..].trim_end();

    if seg.is_empty() || seg == "." {
        if suggestion.starts_with('[') || suggestion == "length" {
            return if suggestion == "length" {
                format!("{prefix_pipe}{leading_ws}length")
            } else {
                format!("{prefix_pipe}{leading_ws}.{suggestion}")
            };
        }
        return format!("{prefix_pipe}{leading_ws}.{suggestion}");
    }

    if let Some(last_dot) = seg.rfind('.') {
        let base = &seg[..=last_dot];
        format!("{prefix_pipe}{leading_ws}{base}{suggestion}")
    } else {
        format!("{prefix_pipe}{leading_ws}.{suggestion}")
    }
}

/// Extract a concise single-line jq error message suitable for the inline status badge.
pub fn compact_jq_error(raw: &str) -> String {
    raw.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("invalid jq expression")
        .trim()
        .strip_prefix("jq: ")
        .unwrap_or(raw.lines().next().unwrap_or("invalid jq expression").trim())
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_nested_object_and_array_keys_and_completes_on_tab() {
        let doc = serde_json::json!({
            "slideshow": {
                "author": "Yours Truly",
                "title": "Sample",
                "slides": [
                    {"title": "Wake up", "type": "all"}
                ]
            },
            "meta": {"ok": true}
        });

        let root_keys = compute_jq_key_suggestions(&doc, ".");
        assert_eq!(root_keys, vec!["meta", "slideshow"]);

        let nested = compute_jq_key_suggestions(&doc, ".slideshow.s");
        assert_eq!(nested, vec!["slides"]);

        let array_elem = compute_jq_key_suggestions(&doc, ".slideshow.slides[].");
        assert_eq!(array_elem, vec!["title", "type"]);

        let mut bar = LiveJqBarState::new(
            "exec-1".into(),
            ".sl".into(),
            None,
            doc.to_string().as_bytes(),
            1,
        );
        assert_eq!(bar.suggestions, vec!["slideshow"]);
        assert!(bar.apply_tab_completion(false));
        assert_eq!(bar.expression, ".slideshow");
    }

    #[test]
    fn suggests_bracket_keys_for_top_level_json_array() {
        let arr = serde_json::json!([
            {"id": 1, "name": "Widget", "price": 9.99}
        ]);
        let keys = compute_jq_key_suggestions(&arr, ".");
        assert_eq!(keys, vec!["[].id", "[].name", "[].price"]);
    }
}
