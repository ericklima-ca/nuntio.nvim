use serde_json::Value;

use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::app::AppliedFilter;

/// Live status of the inline `jq>` filter bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveJqStatus {
    Idle,
    Running,
    Ok { bytes: usize, truncated: bool },
    Error(String),
}

/// One rich completion item shown in the Neovim-style completion popup below `jq>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JqSuggestion {
    /// Display label in the completion popup (e.g. `slides`, `[].title`, `length`).
    pub label: String,
    /// Full expression produced when accepting this completion item.
    pub insert_expr: String,
    /// Compact JSON value type badge (e.g. `obj(4)`, `arr(2)`, `str`, `num`, `bool`, `null`).
    pub type_badge: String,
    /// Short single-line preview of the underlying value (sanitized).
    pub preview: String,
}

/// Inline, non-blocking live `jq>` filter bar pinned at the top of the Response Body pane
/// with a compact Neovim-style completion dropdown that filters live as you type.
#[derive(Debug, Clone)]
pub struct LiveJqBarState {
    pub execution_id: String,
    pub expression: String,
    pub cursor_col: usize,
    pub status: LiveJqStatus,
    pub previous_applied: Option<AppliedFilter>,
    pub saving_name: Option<String>,
    pub history_cursor: Option<usize>,
    pub suggestions: Vec<JqSuggestion>,
    pub suggestion_idx: usize,
    /// Whether the completion dropdown is currently visible.
    pub popup_open: bool,
    /// True once the user has browsed suggestions with Up/Down/Shift-Tab/Ctrl-n/p so `Enter`
    /// inserts the chosen key instead of immediately closing the bar.
    pub popup_navigated: bool,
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
            popup_open: true,
            popup_navigated: false,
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
        self.popup_open = true;
        self.popup_navigated = false;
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
        self.popup_open = true;
        self.popup_navigated = false;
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
        self.popup_open = true;
        self.popup_navigated = false;
        self.recompute_suggestions();
        true
    }

    pub fn clear_expression(&mut self) {
        self.expression.clear();
        self.cursor_col = 0;
        self.history_cursor = None;
        self.popup_open = true;
        self.popup_navigated = false;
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
        self.popup_open = true;
        self.popup_navigated = false;
        self.recompute_suggestions();
        true
    }

    pub fn set_expression(&mut self, expr: String) {
        self.cursor_col = expr.chars().count();
        self.expression = expr;
        self.popup_navigated = false;
        self.recompute_suggestions();
    }

    pub fn has_visible_popup(&self) -> bool {
        self.saving_name.is_none() && self.popup_open && !self.suggestions.is_empty()
    }

    pub fn move_suggestion(&mut self, delta: isize) -> bool {
        if self.suggestions.is_empty() {
            return false;
        }
        self.popup_open = true;
        self.popup_navigated = true;
        let len = self.suggestions.len();
        if delta > 0 {
            self.suggestion_idx = (self.suggestion_idx + delta as usize) % len;
        } else if delta < 0 {
            let step = delta.unsigned_abs() % len;
            self.suggestion_idx = (self.suggestion_idx + len - step) % len;
        }
        true
    }

    /// Accept the currently selected suggestion in the completion popup.
    pub fn accept_selected_suggestion(&mut self) -> bool {
        let Some(chosen) = self.suggestions.get(self.suggestion_idx).cloned() else {
            return false;
        };
        if chosen.insert_expr == self.expression {
            self.popup_navigated = false;
            return false;
        }
        self.expression = chosen.insert_expr;
        self.cursor_col = self.expression.chars().count();
        self.history_cursor = None;
        self.popup_navigated = false;
        self.recompute_suggestions();
        self.popup_open = !self.suggestions.is_empty();
        true
    }

    pub fn recompute_suggestions(&mut self) {
        self.suggestions = match &self.original_json {
            Some(root) => compute_jq_suggestions(root, &self.expression),
            None => Vec::new(),
        };
        self.suggestion_idx = 0;
    }
}

/// Compute rich, live-filtered `jq` completion items for `expr` against `root`.
/// Handles:
/// - Root `.` or empty expression (all top-level keys, or `[].key` for top-level arrays)
/// - Partial key filtering as you type (prefix matches first, then substring matches)
/// - Exact object/array matches automatically offering next-level drill-down keys!
/// - Multi-stage pipes (`a | b | .prefix`) by walking preceding path stages against `root`!
pub fn compute_jq_suggestions(root: &Value, expr: &str) -> Vec<JqSuggestion> {
    let stages: Vec<&str> = expr.split('|').collect();
    let (prefix_pipe, context_val, tail_raw) = if stages.len() > 1 {
        let last_pipe = expr.rfind('|').unwrap();
        let mut ctx = root;
        for &prev in &stages[..stages.len() - 1] {
            if let Some(next) = walk_simple_jq_stage(ctx, prev.trim()) {
                ctx = next;
            }
        }
        (&expr[..=last_pipe], ctx, &expr[last_pipe + 1..])
    } else {
        ("", root, expr)
    };

    let leading_ws_len = tail_raw.len() - tail_raw.trim_start().len();
    let leading_ws = &tail_raw[..leading_ws_len];
    let seg = tail_raw[leading_ws_len..].trim_end();
    let base_prefix = format!("{prefix_pipe}{leading_ws}");

    // 1. Empty or `.`: list all keys / array actions at `context_val`
    if seg.is_empty() || seg == "." {
        return suggestions_for_container(context_val, &format!("{base_prefix}."), "", true);
    }

    let Some(without_dot) = seg.strip_prefix('.') else {
        // Might be typing a partial key without leading dot (e.g. `sl` or `len`)
        return suggestions_for_container(context_val, &format!("{base_prefix}."), seg, true);
    };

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

    // Walk `context_val` along parent segments
    let mut curr = context_val;
    for &part in parent_parts {
        if part.is_empty() {
            continue;
        }
        let Some(next) = step_value(curr, part) else {
            return Vec::new();
        };
        curr = next;
    }

    let parent_expr_with_dot = if parent_parts.is_empty() {
        format!("{base_prefix}.")
    } else {
        format!("{base_prefix}.{}.", parent_parts.join("."))
    };

    // Case A: trailing dot `.slideshow.` or `.slides[].` -> show children of `curr`
    if ends_with_dot {
        return suggestions_for_container(curr, &parent_expr_with_dot, "", false);
    }

    // Case B: partial ends with `]` (e.g. `.slides[]` or `.slides[0]`) -> show children of element!
    if partial.ends_with(']')
        && let Some(elem) = step_value(curr, partial)
    {
        let next_base = format!("{parent_expr_with_dot}{partial}.");
        return suggestions_for_container(elem, &next_base, "", false);
    }

    // Case C: check if `partial` already matches a key in `curr` exactly AND no other siblings share it
    let sibling_matches = suggestions_for_container(curr, &parent_expr_with_dot, partial, false);
    if !partial.is_empty()
        && let Some(exact_val) = step_value(curr, partial)
    {
        let exact_expr = format!("{parent_expr_with_dot}{partial}");
        let mut drill = match exact_val {
            Value::Object(map) if !map.is_empty() => {
                suggestions_for_container(exact_val, &format!("{exact_expr}."), "", false)
            }
            Value::Array(_) => array_drill_suggestions(exact_val, &exact_expr),
            _ => Vec::new(),
        };
        if !drill.is_empty() {
            // If other sibling keys also match `partial` (e.g. `slide` vs `slides`), keep those
            // siblings first and include drill-down options right below!
            let other_siblings: Vec<JqSuggestion> = sibling_matches
                .into_iter()
                .filter(|s| s.insert_expr != exact_expr)
                .collect();
            if other_siblings.is_empty() {
                return drill;
            }
            let mut combined = other_siblings;
            combined.append(&mut drill);
            combined.truncate(24);
            return combined;
        }
    }

    sibling_matches
}

fn walk_simple_jq_stage<'a>(root: &'a Value, stage: &str) -> Option<&'a Value> {
    let trimmed = stage.trim();
    if trimmed.is_empty() || trimmed == "." {
        return Some(root);
    }
    let rest = trimmed.strip_prefix('.')?;
    let mut curr = root;
    for part in rest.split('.') {
        if part.is_empty() {
            continue;
        }
        curr = step_value(curr, part)?;
    }
    Some(curr)
}

fn step_value<'a>(val: &'a Value, segment: &str) -> Option<&'a Value> {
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

fn suggestions_for_container(
    val: &Value,
    insert_prefix_with_dot: &str,
    filter: &str,
    allow_root_array_prefix: bool,
) -> Vec<JqSuggestion> {
    let f_lower = filter.trim().to_ascii_lowercase();
    let mut prefix_hits: Vec<JqSuggestion> = Vec::new();
    let mut substr_hits: Vec<JqSuggestion> = Vec::new();

    match val {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (k, v) in entries {
                let k_lower = k.to_ascii_lowercase();
                if !f_lower.is_empty() && !k_lower.contains(&f_lower) {
                    continue;
                }
                let formatted = format_jq_key(k);
                let item = JqSuggestion {
                    label: formatted.clone(),
                    insert_expr: format!("{insert_prefix_with_dot}{formatted}"),
                    type_badge: value_type_badge(v),
                    preview: value_preview(v),
                };
                if f_lower.is_empty() || k_lower.starts_with(&f_lower) {
                    prefix_hits.push(item);
                } else {
                    substr_hits.push(item);
                }
            }
        }
        Value::Array(arr) => {
            if allow_root_array_prefix {
                let base_no_dot = insert_prefix_with_dot.trim_end_matches('.');
                let arr_expr = if base_no_dot.is_empty()
                    || base_no_dot.ends_with('|')
                    || base_no_dot.ends_with(' ')
                {
                    format!("{base_no_dot}.")
                } else {
                    base_no_dot.to_string()
                };
                let all = array_drill_suggestions(val, &arr_expr);
                for item in all {
                    let l_lower = item.label.to_ascii_lowercase();
                    if f_lower.is_empty() || l_lower.starts_with(&f_lower) {
                        prefix_hits.push(item);
                    } else if l_lower.contains(&f_lower) {
                        substr_hits.push(item);
                    }
                }
            } else if let Some(Value::Object(map)) = arr.first() {
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                for (k, v) in entries {
                    let k_lower = k.to_ascii_lowercase();
                    if !f_lower.is_empty() && !k_lower.contains(&f_lower) {
                        continue;
                    }
                    let formatted = format_jq_key(k);
                    let item = JqSuggestion {
                        label: formatted.clone(),
                        insert_expr: format!("{insert_prefix_with_dot}{formatted}"),
                        type_badge: value_type_badge(v),
                        preview: value_preview(v),
                    };
                    if f_lower.is_empty() || k_lower.starts_with(&f_lower) {
                        prefix_hits.push(item);
                    } else {
                        substr_hits.push(item);
                    }
                }
            }
        }
        _ => {}
    }

    prefix_hits.extend(substr_hits);
    prefix_hits.truncate(24);
    prefix_hits
}

fn array_drill_suggestions(arr_val: &Value, array_expr: &str) -> Vec<JqSuggestion> {
    let Some(arr) = arr_val.as_array() else {
        return Vec::new();
    };
    let len = arr.len();
    let mut out = vec![
        JqSuggestion {
            label: "[]".to_string(),
            insert_expr: format!("{array_expr}[]"),
            type_badge: "iter".to_string(),
            preview: format!("iterate {len} item(s)"),
        },
        JqSuggestion {
            label: "[0]".to_string(),
            insert_expr: format!("{array_expr}[0]"),
            type_badge: arr
                .first()
                .map(value_type_badge)
                .unwrap_or_else(|| "item".to_string()),
            preview: arr
                .first()
                .map(value_preview)
                .unwrap_or_else(|| "empty array".to_string()),
        },
    ];

    if let Some(Value::Object(map)) = arr.first() {
        let mut entries: Vec<(&String, &Value)> = map.iter().collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        for (k, v) in entries.into_iter().take(18) {
            let fk = format_jq_key(k);
            out.push(JqSuggestion {
                label: format!("[].{fk}"),
                insert_expr: format!("{array_expr}[].{fk}"),
                type_badge: value_type_badge(v),
                preview: value_preview(v),
            });
        }
    }

    out.push(JqSuggestion {
        label: "| length".to_string(),
        insert_expr: format!("{array_expr} | length"),
        type_badge: "fn".to_string(),
        preview: len.to_string(),
    });
    out
}

fn value_type_badge(v: &Value) -> String {
    match v {
        Value::Object(m) => format!("obj({})", m.len()),
        Value::Array(a) => format!("arr({})", a.len()),
        Value::String(_) => "str".to_string(),
        Value::Number(_) => "num".to_string(),
        Value::Bool(_) => "bool".to_string(),
        Value::Null => "null".to_string(),
    }
}

fn value_preview(v: &Value) -> String {
    let raw = match v {
        Value::String(s) => {
            let safe = sanitize_terminal_inline(s);
            let short: String = safe.chars().take(24).collect();
            if safe.chars().count() > 24 {
                format!("\"{short}…\"")
            } else {
                format!("\"{short}\"")
            }
        }
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Object(m) => {
            let keys: Vec<&str> = m.keys().take(3).map(String::as_str).collect();
            let suffix = if m.len() > 3 { ", …" } else { "" };
            format!("{{{}{} }}", keys.join(", "), suffix)
        }
        Value::Array(a) => format!("[{} item(s)]", a.len()),
    };
    sanitize_terminal_inline(&raw)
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
    fn browses_filters_and_drills_nested_object_and_array_keys() {
        let doc = serde_json::json!({
            "meta": {"ok": true},
            "slideshow": {
                "author": "Yours Truly",
                "title": "Sample",
                "slides": [
                    {"title": "Wake up", "type": "all"}
                ]
            }
        });

        let mut bar = LiveJqBarState::new(
            "exec-1".into(),
            ".".into(),
            None,
            doc.to_string().as_bytes(),
            1,
        );
        // Root keys: meta, slideshow
        let labels: Vec<&str> = bar.suggestions.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, vec!["meta", "slideshow"]);

        // Arrow down selects second key (`slideshow`)!
        assert!(bar.move_suggestion(1));
        assert_eq!(bar.suggestion_idx, 1);
        assert!(bar.popup_navigated);

        // Accepting inserts `.slideshow` AND immediately populates its children (`author`, `slides`, `title`)!
        assert!(bar.accept_selected_suggestion());
        assert_eq!(bar.expression, ".slideshow");
        assert!(!bar.popup_navigated);
        let child_labels: Vec<&str> = bar.suggestions.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(child_labels, vec!["author", "slides", "title"]);

        // Typing `.s` filters live to `slides`!
        bar.insert_char('.');
        bar.insert_char('s');
        assert_eq!(bar.suggestions.len(), 1);
        assert_eq!(bar.suggestions[0].label, "slides");
        assert_eq!(bar.suggestions[0].insert_expr, ".slideshow.slides");

        // Accepting `slides` drills into array options (`[]`, `[0]`, `[].title`, `[].type`, `| length`)!
        assert!(bar.accept_selected_suggestion());
        assert_eq!(bar.expression, ".slideshow.slides");
        assert!(bar.suggestions.iter().any(|s| s.label == "[].title"));
    }

    #[test]
    fn suggests_bracket_keys_for_top_level_json_array() {
        let arr = serde_json::json!([
            {"id": 1, "name": "Widget", "price": 9.99}
        ]);
        let keys: Vec<String> = compute_jq_suggestions(&arr, ".")
            .into_iter()
            .map(|s| s.label)
            .collect();
        assert!(keys.contains(&"[].id".to_string()));
        assert!(keys.contains(&"[].name".to_string()));
        assert!(keys.contains(&"[].price".to_string()));
    }
}
