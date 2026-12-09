use std::collections::BTreeSet;

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::app::sanitize::{sanitize_terminal_inline, sanitize_terminal_text};
use crate::tui::theme::Theme;

/// Maximum JSON size automatically pretty-printed / tree-parsed on the UI thread
/// so gigantic responses never stall keyboard responsiveness.
pub const MAX_INTERACTIVE_JSON_BYTES: usize = 2 * 1024 * 1024;

/// Format and syntax-highlight a JSON document into Ratatui lines (with terminal escape sanitization).
pub fn highlight_json_lines(
    raw_bytes: &[u8],
    pretty: bool,
    theme: &Theme,
    search: Option<&str>,
) -> Option<Vec<Line<'static>>> {
    if raw_bytes.is_empty() || raw_bytes.len() > MAX_INTERACTIVE_JSON_BYTES {
        return None;
    }
    let text = std::str::from_utf8(raw_bytes).ok()?;
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    let parsed: Value = serde_json::from_str(trimmed).ok()?;
    let formatted = if pretty {
        serde_json::to_string_pretty(&parsed).ok()?
    } else {
        serde_json::to_string(&parsed).ok()?
    };
    let safe = sanitize_terminal_text(&formatted);
    Some(
        safe.lines()
            .map(|line| highlight_single_json_line(line, theme, search))
            .collect(),
    )
}

fn highlight_single_json_line(line: &str, theme: &Theme, search: Option<&str>) -> Line<'static> {
    let highlight_needle = search
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let mut spans: Vec<Span<'static>> = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let ch = line[i..].chars().next().unwrap();
        if ch == '"' {
            // Scan JSON string literal
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < bytes.len() {
                let c = line[i..].chars().next().unwrap();
                i += c.len_utf8();
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    break;
                }
            }
            let token = &line[start..i];
            let is_key = line[i..].trim_start().starts_with(':');
            let base_style = if is_key {
                Style::default().fg(theme.syntax_key)
            } else {
                Style::default().fg(theme.syntax_string)
            };
            push_search_aware_span(
                &mut spans,
                token,
                base_style,
                highlight_needle.as_deref(),
                theme,
            );
        } else if ch == '-' || ch.is_ascii_digit() {
            let start = i;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E') {
                    i += 1;
                } else {
                    break;
                }
            }
            let token = &line[start..i];
            push_search_aware_span(
                &mut spans,
                token,
                Style::default().fg(theme.syntax_number),
                highlight_needle.as_deref(),
                theme,
            );
        } else if line[i..].starts_with("true") {
            push_search_aware_span(
                &mut spans,
                "true",
                Style::default().fg(theme.syntax_boolean),
                highlight_needle.as_deref(),
                theme,
            );
            i += 4;
        } else if line[i..].starts_with("false") {
            push_search_aware_span(
                &mut spans,
                "false",
                Style::default().fg(theme.syntax_boolean),
                highlight_needle.as_deref(),
                theme,
            );
            i += 5;
        } else if line[i..].starts_with("null") {
            push_search_aware_span(
                &mut spans,
                "null",
                Style::default().fg(theme.syntax_null),
                highlight_needle.as_deref(),
                theme,
            );
            i += 4;
        } else {
            let start = i;
            i += ch.len_utf8();
            spans.push(Span::styled(
                line[start..i].to_string(),
                Style::default().fg(theme.muted),
            ));
        }
    }

    Line::from(spans)
}

fn push_search_aware_span(
    spans: &mut Vec<Span<'static>>,
    token: &str,
    base: Style,
    needle_lower: Option<&str>,
    theme: &Theme,
) {
    let Some(needle) = needle_lower else {
        spans.push(Span::styled(token.to_string(), base));
        return;
    };
    let lower = token.to_ascii_lowercase();
    if !lower.contains(needle) {
        spans.push(Span::styled(token.to_string(), base));
        return;
    }
    spans.push(Span::styled(
        token.to_string(),
        Style::default()
            .bg(theme.warning)
            .fg(theme.selection_foreground)
            .add_modifier(Modifier::BOLD),
    ));
}

/// One lazily materialized visible row in the interactive JSON tree inspector.
#[derive(Debug, Clone)]
pub struct JsonTreeRow {
    pub path: String,
    pub depth: usize,
    pub key_label: String,
    pub value_preview: String,
    pub type_label: String,
    pub is_container: bool,
    pub is_expanded: bool,
}

/// Lazy JSON tree state — only walks currently expanded nodes so huge arrays/objects stay snappy.
#[derive(Debug, Clone)]
pub struct JsonTreeState {
    root: Value,
    expanded: BTreeSet<String>,
    pub selected: usize,
    pub scroll: usize,
    /// Maximum visible rows collected per render pass to prevent pathological expansion stalls.
    max_visible_rows: usize,
}

impl JsonTreeState {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_INTERACTIVE_JSON_BYTES {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let parsed: Value = serde_json::from_str(text.trim()).ok()?;
        let mut expanded = BTreeSet::new();
        expanded.insert("$".to_string());
        Some(Self {
            root: parsed,
            expanded,
            selected: 0,
            scroll: 0,
            max_visible_rows: 5_000,
        })
    }

    pub fn visible_rows(&self) -> Vec<JsonTreeRow> {
        let mut rows = Vec::new();
        self.collect_rows("$", "root", &self.root, 0, &mut rows);
        rows
    }

    fn collect_rows(
        &self,
        path: &str,
        key_label: &str,
        value: &Value,
        depth: usize,
        out: &mut Vec<JsonTreeRow>,
    ) {
        if out.len() >= self.max_visible_rows {
            return;
        }
        let is_container = matches!(value, Value::Object(_) | Value::Array(_));
        let is_expanded = is_container && self.expanded.contains(path);

        let (type_label, value_preview) = match value {
            Value::Object(map) => (format!("object{{{}}}", map.len()), String::new()),
            Value::Array(arr) => (format!("array[{}]", arr.len()), String::new()),
            Value::String(s) => {
                let safe = sanitize_terminal_text(s).replace('\n', "\\n");
                let clipped = if safe.chars().count() > 80 {
                    format!("\"{}…\"", safe.chars().take(80).collect::<String>())
                } else {
                    format!("\"{safe}\"")
                };
                ("string".to_string(), clipped)
            }
            Value::Number(n) => ("number".to_string(), n.to_string()),
            Value::Bool(b) => ("bool".to_string(), b.to_string()),
            Value::Null => ("null".to_string(), "null".to_string()),
        };

        out.push(JsonTreeRow {
            path: path.to_string(),
            depth,
            key_label: sanitize_terminal_text(key_label),
            value_preview,
            type_label,
            is_container,
            is_expanded,
        });

        if !is_expanded {
            return;
        }

        match value {
            Value::Object(map) => {
                for (k, v) in map {
                    let child_path = format_child_key_path(path, k);
                    self.collect_rows(&child_path, k, v, depth + 1, out);
                }
            }
            Value::Array(arr) => {
                for (idx, v) in arr.iter().enumerate() {
                    let child_path = format!("{path}[{idx}]");
                    let label = format!("[{idx}]");
                    self.collect_rows(&child_path, &label, v, depth + 1, out);
                }
            }
            _ => {}
        }
    }

    pub fn move_down(&mut self) {
        let len = self.visible_rows().len();
        if len > 0 && self.selected + 1 < len {
            self.selected += 1;
        }
    }

    pub fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        }
    }

    pub fn toggle_selected(&mut self) {
        let rows = self.visible_rows();
        let Some(row) = rows.get(self.selected) else {
            return;
        };
        if !row.is_container {
            return;
        }
        if self.expanded.contains(&row.path) {
            self.expanded.remove(&row.path);
        } else {
            self.expanded.insert(row.path.clone());
        }
    }

    pub fn expand_selected(&mut self) {
        let rows = self.visible_rows();
        if let Some(row) = rows.get(self.selected)
            && row.is_container
        {
            self.expanded.insert(row.path.clone());
        }
    }

    pub fn collapse_selected(&mut self) {
        let rows = self.visible_rows();
        if let Some(row) = rows.get(self.selected) {
            if row.is_container && self.expanded.contains(&row.path) {
                self.expanded.remove(&row.path);
            } else if let Some(parent_path) = parent_json_path(&row.path)
                && let Some(parent_idx) = rows.iter().position(|r| r.path == parent_path)
            {
                self.selected = parent_idx;
            }
        }
    }

    pub fn selected_path(&self) -> Option<String> {
        self.visible_rows()
            .get(self.selected)
            .map(|r| r.path.clone())
    }

    pub fn selected_value_string(&self) -> Option<String> {
        let path = self.selected_path()?;
        let val = lookup_json_path(&self.root, &path)?;
        match val {
            Value::String(s) => Some(s.clone()),
            other => serde_json::to_string_pretty(other).ok(),
        }
    }
}

fn format_child_key_path(parent: &str, key: &str) -> String {
    let simple = !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if simple {
        format!("{parent}.{key}")
    } else {
        let escaped = key.replace('\\', "\\\\").replace('"', "\\\"");
        format!("{parent}[\"{escaped}\"]")
    }
}

fn parent_json_path(path: &str) -> Option<String> {
    if path == "$" {
        return None;
    }
    if let Some(pos) = path.rfind('[')
        && path.ends_with(']')
    {
        return Some(path[..pos].to_string());
    }
    path.rfind('.').map(|pos| path[..pos].to_string())
}

fn lookup_json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    if path == "$" {
        return Some(root);
    }
    let mut curr = root;
    let rest = path.strip_prefix('$')?;
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b'.' && bytes[i] != b'[' {
                    i += 1;
                }
                let key = &rest[start..i];
                curr = curr.as_object()?.get(key)?;
            }
            b'[' => {
                i += 1;
                if i < bytes.len() && bytes[i] == b'"' {
                    i += 1;
                    let mut key = String::new();
                    let mut esc = false;
                    while i < bytes.len() {
                        let ch = rest[i..].chars().next()?;
                        i += ch.len_utf8();
                        if esc {
                            key.push(ch);
                            esc = false;
                        } else if ch == '\\' {
                            esc = true;
                        } else if ch == '"' {
                            break;
                        } else {
                            key.push(ch);
                        }
                    }
                    if i < bytes.len() && bytes[i] == b']' {
                        i += 1;
                    }
                    curr = curr.as_object()?.get(&key)?;
                } else {
                    let start = i;
                    while i < bytes.len() && bytes[i] != b']' {
                        i += 1;
                    }
                    let idx: usize = rest[start..i].parse().ok()?;
                    if i < bytes.len() && bytes[i] == b']' {
                        i += 1;
                    }
                    curr = curr.as_array()?.get(idx)?;
                }
            }
            _ => return None,
        }
    }
    Some(curr)
}

/// Compact tabular projection for JSON arrays of objects (either root array or a
/// single array-of-objects wrapper field such as `{"items": [...]}`).
#[derive(Debug, Clone)]
pub struct JsonTableView {
    pub source_path: String,
    pub columns: Vec<String>,
    pub col_widths: Vec<usize>,
    pub rows: Vec<Vec<String>>,
    pub total_rows: usize,
    pub truncated_rows: bool,
    pub truncated_cols: bool,
}

impl JsonTableView {
    pub const MAX_COLS: usize = 16;
    pub const MAX_ROWS: usize = 500;
    pub const MAX_CELL_CHARS: usize = 36;

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_INTERACTIVE_JSON_BYTES {
            return None;
        }
        let text = std::str::from_utf8(bytes).ok()?;
        let parsed: Value = serde_json::from_str(text.trim()).ok()?;
        Self::from_value(&parsed)
    }

    pub fn from_value(root: &Value) -> Option<Self> {
        let (source_path, arr) = match root {
            Value::Array(items) if is_non_empty_object_array(items) => {
                ("$".to_string(), items.as_slice())
            }
            Value::Object(map) => {
                // Prefer well-known collection keys, otherwise a unique array-of-objects field
                let preferred = ["items", "data", "results", "rows", "records", "entries"];
                let mut found: Option<(String, &[Value])> = None;
                for key in preferred {
                    if let Some(Value::Array(items)) = map.get(key)
                        && is_non_empty_object_array(items)
                    {
                        found = Some((format!("$.{key}"), items.as_slice()));
                        break;
                    }
                }
                if found.is_none() {
                    let candidates: Vec<(&String, &[Value])> = map
                        .iter()
                        .filter_map(|(k, v)| match v {
                            Value::Array(items) if is_non_empty_object_array(items) => {
                                Some((k, items.as_slice()))
                            }
                            _ => None,
                        })
                        .collect();
                    if candidates.len() == 1 {
                        found = Some((format!("$.{}", candidates[0].0), candidates[0].1));
                    }
                }
                found?
            }
            _ => return None,
        };

        let mut all_cols: Vec<String> = Vec::new();
        let mut seen_cols: BTreeSet<String> = BTreeSet::new();
        let mut truncated_cols = false;

        for item in arr.iter().take(Self::MAX_ROWS) {
            if let Some(obj) = item.as_object() {
                for key in obj.keys() {
                    if seen_cols.insert(key.clone()) {
                        if all_cols.len() < Self::MAX_COLS {
                            all_cols.push(key.clone());
                        } else {
                            truncated_cols = true;
                        }
                    }
                }
            }
        }

        if all_cols.is_empty() {
            return None;
        }

        let mut col_widths: Vec<usize> = all_cols
            .iter()
            .map(|c| {
                sanitize_terminal_inline(c)
                    .chars()
                    .count()
                    .clamp(3, Self::MAX_CELL_CHARS)
            })
            .collect();

        let total_rows = arr.len();
        let truncated_rows = total_rows > Self::MAX_ROWS;
        let mut rows: Vec<Vec<String>> = Vec::with_capacity(total_rows.min(Self::MAX_ROWS));

        for item in arr.iter().take(Self::MAX_ROWS) {
            let obj = item.as_object();
            let mut row = Vec::with_capacity(all_cols.len());
            for (ci, col) in all_cols.iter().enumerate() {
                let raw_cell = obj
                    .and_then(|m| m.get(col))
                    .map(format_table_cell)
                    .unwrap_or_else(|| "-".to_string());
                let safe = sanitize_terminal_inline(&raw_cell);
                let clipped = clip_chars(&safe, Self::MAX_CELL_CHARS);
                col_widths[ci] = col_widths[ci].max(clipped.chars().count());
                row.push(clipped);
            }
            rows.push(row);
        }

        Some(Self {
            source_path,
            columns: all_cols
                .into_iter()
                .map(|c| clip_chars(&sanitize_terminal_inline(&c), Self::MAX_CELL_CHARS))
                .collect(),
            col_widths,
            rows,
            total_rows,
            truncated_rows,
            truncated_cols,
        })
    }
}

fn is_non_empty_object_array(items: &[Value]) -> bool {
    !items.is_empty() && items.iter().all(Value::is_object)
}

fn format_table_cell(val: &Value) -> String {
    match val {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(arr) => format!("[{} items]", arr.len()),
        Value::Object(map) => format!("{{{} keys}}", map.len()),
    }
}

fn clip_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else if max_chars <= 1 {
        "…".to_string()
    } else {
        format!("{}…", s.chars().take(max_chars - 1).collect::<String>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazily_expands_json_tree_and_extracts_jsonpath_and_values() {
        let raw = br#"{"total":206,"items":[{"id":4000691,"name":"Salonpas","price":12.9}]}"#;
        let mut tree = JsonTreeState::from_bytes(raw).unwrap();

        // Initially root is expanded -> root, items, total (3 rows; array items stay collapsed!)
        let initial = tree.visible_rows();
        assert_eq!(initial.len(), 3);
        let items_idx = initial.iter().position(|r| r.path == "$.items").unwrap();
        assert!(!initial[items_idx].is_expanded);

        // Expand `items` and `[0]`
        tree.selected = items_idx;
        tree.expand_selected();
        let after_items = tree.visible_rows();
        assert_eq!(after_items.len(), 4);
        let elem0_idx = after_items
            .iter()
            .position(|r| r.path == "$.items[0]")
            .unwrap();

        tree.selected = elem0_idx;
        tree.expand_selected();
        let after_obj = tree.visible_rows();
        assert!(after_obj.iter().any(|r| r.path == "$.items[0].name"));

        let name_idx = after_obj
            .iter()
            .position(|r| r.path == "$.items[0].name")
            .unwrap();
        tree.selected = name_idx;
        assert_eq!(tree.selected_path().as_deref(), Some("$.items[0].name"));
        assert_eq!(tree.selected_value_string().as_deref(), Some("Salonpas"));
    }

    #[test]
    fn highlights_pretty_json_and_neutralizes_escape_sequences() {
        let theme = Theme::default_dark();
        let raw = b"{\"msg\":\"hello \\u001b[31mred\"}";
        let lines = highlight_json_lines(raw, true, &theme, None).unwrap();
        let joined: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("\"msg\""));
        assert!(!joined.contains('\x1b'));
    }

    #[test]
    fn builds_json_table_for_direct_and_wrapped_object_arrays() {
        let direct = br#"[{"id":1,"name":"Alpha\u001b[31m","active":true},{"id":2,"name":"Beta","extra":9}]"#;
        let table = JsonTableView::from_bytes(direct).unwrap();
        assert_eq!(table.source_path, "$");
        assert_eq!(table.total_rows, 2);
        assert!(table.columns.contains(&"id".to_string()));
        assert!(table.columns.contains(&"name".to_string()));
        assert!(table.columns.contains(&"extra".to_string()));
        assert!(!table.rows[0].iter().any(|c| c.contains('\x1b')));

        let wrapped = br#"{"total":2,"items":[{"sku":"A1","price":10},{"sku":"B2","price":20}]}"#;
        let wtable = JsonTableView::from_bytes(wrapped).unwrap();
        assert_eq!(wtable.source_path, "$.items");
        assert_eq!(wtable.rows.len(), 2);

        // Plain object without array-of-objects returns None
        assert!(JsonTableView::from_bytes(br#"{"ok":true,"count":3}"#).is_none());
    }
}
