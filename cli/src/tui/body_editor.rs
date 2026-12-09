use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::syntax::{BodySyntax, detect_body_syntax, tokenize_body_line};
use crate::tui::theme::Theme;

const MAX_UNDO_HISTORY: usize = 100;

/// Outcome of handling a key event inside the in-TUI Body Editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BodyEditorOutcome {
    Continue,
    Apply(String),
    Cancel,
    OpenFilePicker,
}

/// Multi-line, UTF-8 safe, syntax-highlighted in-TUI request body editor.
/// All edits apply exclusively to the temporary in-memory request override.
#[derive(Debug, Clone)]
pub struct BodyEditorState {
    pub lines: Vec<String>,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub scroll_y: usize,
    pub scroll_x: usize,
    pub syntax: BodySyntax,
    pub dirty: bool,
    pub status: Option<(String, bool)>,
    undo_stack: Vec<(Vec<String>, usize, usize)>,
    redo_stack: Vec<(Vec<String>, usize, usize)>,
}

impl BodyEditorState {
    pub fn new(initial: &str, content_type: Option<&str>) -> Self {
        let normalized = initial.replace("\r\n", "\n");
        let lines: Vec<String> = if normalized.is_empty() {
            vec![String::new()]
        } else {
            normalized.split('\n').map(ToString::to_string).collect()
        };
        let syntax = detect_body_syntax(content_type, &normalized);
        Self {
            lines,
            cursor_row: 0,
            cursor_col: 0,
            scroll_y: 0,
            scroll_x: 0,
            syntax,
            dirty: false,
            status: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub fn line_char_len(&self, row: usize) -> usize {
        self.lines.get(row).map(|l| l.chars().count()).unwrap_or(0)
    }

    fn byte_index_at(line: &str, char_col: usize) -> usize {
        line.char_indices()
            .nth(char_col)
            .map(|(idx, _)| idx)
            .unwrap_or(line.len())
    }

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.remove(0);
        }
        self.undo_stack
            .push((self.lines.clone(), self.cursor_row, self.cursor_col));
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) {
        if let Some((prev_lines, r, c)) = self.undo_stack.pop() {
            self.redo_stack
                .push((self.lines.clone(), self.cursor_row, self.cursor_col));
            self.lines = prev_lines;
            self.cursor_row = r.min(self.lines.len().saturating_sub(1));
            self.cursor_col = c.min(self.line_char_len(self.cursor_row));
            self.dirty = true;
            self.status = Some(("Undone".to_string(), false));
        } else {
            self.status = Some(("Nothing to undo".to_string(), false));
        }
    }

    pub fn redo(&mut self) {
        if let Some((next_lines, r, c)) = self.redo_stack.pop() {
            self.undo_stack
                .push((self.lines.clone(), self.cursor_row, self.cursor_col));
            self.lines = next_lines;
            self.cursor_row = r.min(self.lines.len().saturating_sub(1));
            self.cursor_col = c.min(self.line_char_len(self.cursor_row));
            self.dirty = true;
            self.status = Some(("Redone".to_string(), false));
        } else {
            self.status = Some(("Nothing to redo".to_string(), false));
        }
    }

    /// Insert arbitrary text (single or multi-line) at the current cursor position.
    pub fn insert_text(&mut self, snippet: &str) {
        self.push_undo();
        let norm = snippet.replace("\r\n", "\n");
        let parts: Vec<&str> = norm.split('\n').collect();
        let row = self.cursor_row;
        let b_idx = Self::byte_index_at(&self.lines[row], self.cursor_col);
        let tail = self.lines[row][b_idx..].to_string();
        self.lines[row].truncate(b_idx);

        if parts.len() == 1 {
            self.lines[row].push_str(parts[0]);
            self.cursor_col += parts[0].chars().count();
            self.lines[row].push_str(&tail);
        } else {
            self.lines[row].push_str(parts[0]);
            for (offset, part) in parts[1..parts.len() - 1].iter().enumerate() {
                self.lines.insert(row + 1 + offset, (*part).to_string());
            }
            let last_part = *parts.last().unwrap_or(&"");
            let new_row = row + parts.len() - 1;
            self.lines.insert(new_row, format!("{last_part}{tail}"));
            self.cursor_row = new_row;
            self.cursor_col = last_part.chars().count();
        }
        self.dirty = true;
    }

    pub fn format_json(&mut self) {
        let raw = self.text();
        match serde_json::from_str::<serde_json::Value>(raw.trim()) {
            Ok(val) => match serde_json::to_string_pretty(&val) {
                Ok(pretty) => {
                    self.push_undo();
                    self.lines = pretty.split('\n').map(ToString::to_string).collect();
                    if self.lines.is_empty() {
                        self.lines.push(String::new());
                    }
                    self.cursor_row = self.cursor_row.min(self.lines.len().saturating_sub(1));
                    self.cursor_col = self.cursor_col.min(self.line_char_len(self.cursor_row));
                    self.syntax = BodySyntax::Json;
                    self.dirty = true;
                    self.status = Some(("Formatted JSON".to_string(), false));
                }
                Err(e) => {
                    self.status = Some((format!("JSON format failed: {e}"), true));
                }
            },
            Err(e) => {
                self.status = Some((
                    format!(
                        "Invalid JSON (line {}, col {}): {}",
                        e.line(),
                        e.column(),
                        e
                    ),
                    true,
                ));
            }
        }
    }

    /// Move cursor via mouse click inside the visible text viewport.
    pub fn click_at(&mut self, viewport_row: usize, viewport_col: usize) {
        let target_row = (self.scroll_y + viewport_row).min(self.lines.len().saturating_sub(1));
        self.cursor_row = target_row;
        let max_col = self.line_char_len(target_row);
        self.cursor_col = (self.scroll_x + viewport_col).min(max_col);
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max_scroll = self.lines.len().saturating_sub(1);
        if delta < 0 {
            self.scroll_y = self.scroll_y.saturating_sub(delta.unsigned_abs());
        } else {
            self.scroll_y = (self.scroll_y + delta as usize).min(max_scroll);
        }
    }

    /// Keep cursor visible inside a viewport of `(height, width)` cells.
    pub fn ensure_cursor_visible(&mut self, view_height: usize, view_width: usize) {
        let h = view_height.max(1);
        let w = view_width.max(4);
        if self.cursor_row < self.scroll_y {
            self.scroll_y = self.cursor_row;
        } else if self.cursor_row >= self.scroll_y + h {
            self.scroll_y = self.cursor_row + 1 - h;
        }
        if self.cursor_col < self.scroll_x {
            self.scroll_x = self.cursor_col;
        } else if self.cursor_col >= self.scroll_x + w {
            self.scroll_x = self.cursor_col + 1 - w;
        }
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> BodyEditorOutcome {
        self.status = None;
        let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        let alt = ev.modifiers.contains(KeyModifiers::ALT);

        // Save / Apply temporary override
        if ctrl && matches!(ev.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            return BodyEditorOutcome::Apply(self.text());
        }
        // Open File Picker to insert a file upload / include at cursor
        if ctrl && matches!(ev.code, KeyCode::Char('o') | KeyCode::Char('O')) {
            return BodyEditorOutcome::OpenFilePicker;
        }
        // Format JSON
        if (ctrl || alt) && matches!(ev.code, KeyCode::Char('f') | KeyCode::Char('F')) {
            self.format_json();
            return BodyEditorOutcome::Continue;
        }
        // Cycle syntax highlighter
        if ev.code == KeyCode::F(2)
            || (alt && matches!(ev.code, KeyCode::Char('s') | KeyCode::Char('S')))
        {
            self.syntax = self.syntax.next();
            self.status = Some((format!("Syntax: {}", self.syntax.label()), false));
            return BodyEditorOutcome::Continue;
        }
        // Undo / Redo
        if ctrl && matches!(ev.code, KeyCode::Char('z') | KeyCode::Char('Z')) {
            self.undo();
            return BodyEditorOutcome::Continue;
        }
        if ctrl && matches!(ev.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
            self.redo();
            return BodyEditorOutcome::Continue;
        }
        // Emacs/line navigation & editing shortcuts
        if ctrl && matches!(ev.code, KeyCode::Char('a') | KeyCode::Char('A')) {
            self.cursor_col = 0;
            return BodyEditorOutcome::Continue;
        }
        if ctrl && matches!(ev.code, KeyCode::Char('e') | KeyCode::Char('E')) {
            self.cursor_col = self.line_char_len(self.cursor_row);
            return BodyEditorOutcome::Continue;
        }
        if ctrl && matches!(ev.code, KeyCode::Char('k') | KeyCode::Char('K')) {
            self.kill_to_eol();
            return BodyEditorOutcome::Continue;
        }
        if ctrl && matches!(ev.code, KeyCode::Char('u') | KeyCode::Char('U')) {
            self.kill_to_bol();
            return BodyEditorOutcome::Continue;
        }
        if ctrl && matches!(ev.code, KeyCode::Char('w') | KeyCode::Char('W')) {
            self.delete_prev_word();
            return BodyEditorOutcome::Continue;
        }
        if ctrl && matches!(ev.code, KeyCode::Char('d') | KeyCode::Char('D')) {
            self.duplicate_line();
            return BodyEditorOutcome::Continue;
        }
        if alt && matches!(ev.code, KeyCode::Char('b') | KeyCode::Char('B')) {
            self.move_word_left();
            return BodyEditorOutcome::Continue;
        }
        if alt && matches!(ev.code, KeyCode::Char('f') | KeyCode::Char('F')) {
            self.move_word_right();
            return BodyEditorOutcome::Continue;
        }

        match ev.code {
            KeyCode::Esc => BodyEditorOutcome::Cancel,
            KeyCode::Up => {
                if self.cursor_row > 0 {
                    self.cursor_row -= 1;
                    self.cursor_col = self.cursor_col.min(self.line_char_len(self.cursor_row));
                }
                BodyEditorOutcome::Continue
            }
            KeyCode::Down => {
                if self.cursor_row + 1 < self.lines.len() {
                    self.cursor_row += 1;
                    self.cursor_col = self.cursor_col.min(self.line_char_len(self.cursor_row));
                }
                BodyEditorOutcome::Continue
            }
            KeyCode::Left if ctrl => {
                self.move_word_left();
                BodyEditorOutcome::Continue
            }
            KeyCode::Right if ctrl => {
                self.move_word_right();
                BodyEditorOutcome::Continue
            }
            KeyCode::Left => {
                if self.cursor_col > 0 {
                    self.cursor_col -= 1;
                } else if self.cursor_row > 0 {
                    self.cursor_row -= 1;
                    self.cursor_col = self.line_char_len(self.cursor_row);
                }
                BodyEditorOutcome::Continue
            }
            KeyCode::Right => {
                let len = self.line_char_len(self.cursor_row);
                if self.cursor_col < len {
                    self.cursor_col += 1;
                } else if self.cursor_row + 1 < self.lines.len() {
                    self.cursor_row += 1;
                    self.cursor_col = 0;
                }
                BodyEditorOutcome::Continue
            }
            KeyCode::Home => {
                self.cursor_col = 0;
                BodyEditorOutcome::Continue
            }
            KeyCode::End => {
                self.cursor_col = self.line_char_len(self.cursor_row);
                BodyEditorOutcome::Continue
            }
            KeyCode::PageUp => {
                self.cursor_row = self.cursor_row.saturating_sub(12);
                self.cursor_col = self.cursor_col.min(self.line_char_len(self.cursor_row));
                BodyEditorOutcome::Continue
            }
            KeyCode::PageDown => {
                self.cursor_row = (self.cursor_row + 12).min(self.lines.len().saturating_sub(1));
                self.cursor_col = self.cursor_col.min(self.line_char_len(self.cursor_row));
                BodyEditorOutcome::Continue
            }
            KeyCode::Enter => {
                self.insert_newline_smart();
                BodyEditorOutcome::Continue
            }
            KeyCode::Tab => {
                self.push_undo();
                let b_idx = Self::byte_index_at(&self.lines[self.cursor_row], self.cursor_col);
                self.lines[self.cursor_row].insert_str(b_idx, "  ");
                self.cursor_col += 2;
                self.dirty = true;
                BodyEditorOutcome::Continue
            }
            KeyCode::BackTab => {
                let line = &self.lines[self.cursor_row];
                let remove_n = line.chars().take(2).take_while(|c| *c == ' ').count();
                if remove_n > 0 {
                    self.push_undo();
                    self.lines[self.cursor_row].drain(..remove_n);
                    self.cursor_col = self.cursor_col.saturating_sub(remove_n);
                    self.dirty = true;
                }
                BodyEditorOutcome::Continue
            }
            KeyCode::Backspace => {
                self.backspace();
                BodyEditorOutcome::Continue
            }
            KeyCode::Delete => {
                self.delete_char();
                BodyEditorOutcome::Continue
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.push_undo();
                let b_idx = Self::byte_index_at(&self.lines[self.cursor_row], self.cursor_col);
                self.lines[self.cursor_row].insert(b_idx, c);
                self.cursor_col += 1;
                self.dirty = true;
                BodyEditorOutcome::Continue
            }
            _ => BodyEditorOutcome::Continue,
        }
    }

    fn insert_newline_smart(&mut self) {
        self.push_undo();
        let row = self.cursor_row;
        let b_idx = Self::byte_index_at(&self.lines[row], self.cursor_col);
        let before = self.lines[row][..b_idx].to_string();
        let after = self.lines[row][b_idx..].to_string();

        let base_indent: String = before
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let before_trimmed = before.trim_end();
        let after_trimmed = after.trim_start();
        let opens_block = before_trimmed.ends_with('{') || before_trimmed.ends_with('[');
        let closes_immediately = (before_trimmed.ends_with('{') && after_trimmed.starts_with('}'))
            || (before_trimmed.ends_with('[') && after_trimmed.starts_with(']'));

        self.lines[row] = before;
        if closes_immediately {
            let inner_indent = format!("{base_indent}  ");
            self.lines.insert(row + 1, inner_indent.clone());
            self.lines
                .insert(row + 2, format!("{base_indent}{after_trimmed}"));
            self.cursor_row = row + 1;
            self.cursor_col = inner_indent.chars().count();
        } else if opens_block {
            let inner_indent = format!("{base_indent}  ");
            self.lines
                .insert(row + 1, format!("{inner_indent}{after_trimmed}"));
            self.cursor_row = row + 1;
            self.cursor_col = inner_indent.chars().count();
        } else {
            self.lines.insert(row + 1, format!("{base_indent}{after}"));
            self.cursor_row = row + 1;
            self.cursor_col = base_indent.chars().count();
        }
        self.dirty = true;
    }

    fn backspace(&mut self) {
        if self.cursor_col > 0 {
            self.push_undo();
            let row = self.cursor_row;
            let start = Self::byte_index_at(&self.lines[row], self.cursor_col - 1);
            let end = Self::byte_index_at(&self.lines[row], self.cursor_col);
            self.lines[row].drain(start..end);
            self.cursor_col -= 1;
            self.dirty = true;
        } else if self.cursor_row > 0 {
            self.push_undo();
            let removed = self.lines.remove(self.cursor_row);
            self.cursor_row -= 1;
            let prev_len = self.line_char_len(self.cursor_row);
            self.lines[self.cursor_row].push_str(&removed);
            self.cursor_col = prev_len;
            self.dirty = true;
        }
    }

    fn delete_char(&mut self) {
        let len = self.line_char_len(self.cursor_row);
        if self.cursor_col < len {
            self.push_undo();
            let row = self.cursor_row;
            let start = Self::byte_index_at(&self.lines[row], self.cursor_col);
            let end = Self::byte_index_at(&self.lines[row], self.cursor_col + 1);
            self.lines[row].drain(start..end);
            self.dirty = true;
        } else if self.cursor_row + 1 < self.lines.len() {
            self.push_undo();
            let next = self.lines.remove(self.cursor_row + 1);
            self.lines[self.cursor_row].push_str(&next);
            self.dirty = true;
        }
    }

    fn kill_to_eol(&mut self) {
        let len = self.line_char_len(self.cursor_row);
        if self.cursor_col < len {
            self.push_undo();
            let b_idx = Self::byte_index_at(&self.lines[self.cursor_row], self.cursor_col);
            self.lines[self.cursor_row].truncate(b_idx);
            self.dirty = true;
        } else if self.cursor_row + 1 < self.lines.len() {
            self.delete_char();
        }
    }

    fn kill_to_bol(&mut self) {
        if self.cursor_col > 0 {
            self.push_undo();
            let b_idx = Self::byte_index_at(&self.lines[self.cursor_row], self.cursor_col);
            self.lines[self.cursor_row].drain(..b_idx);
            self.cursor_col = 0;
            self.dirty = true;
        }
    }

    fn delete_prev_word(&mut self) {
        if self.cursor_col == 0 {
            self.backspace();
            return;
        }
        let chars: Vec<char> = self.lines[self.cursor_row].chars().collect();
        let mut idx = self.cursor_col;
        while idx > 0 && chars[idx - 1].is_whitespace() {
            idx -= 1;
        }
        while idx > 0 && !chars[idx - 1].is_whitespace() {
            idx -= 1;
        }
        if idx < self.cursor_col {
            self.push_undo();
            let start = Self::byte_index_at(&self.lines[self.cursor_row], idx);
            let end = Self::byte_index_at(&self.lines[self.cursor_row], self.cursor_col);
            self.lines[self.cursor_row].drain(start..end);
            self.cursor_col = idx;
            self.dirty = true;
        }
    }

    fn duplicate_line(&mut self) {
        self.push_undo();
        let copy = self.lines[self.cursor_row].clone();
        self.lines.insert(self.cursor_row + 1, copy);
        self.cursor_row += 1;
        self.dirty = true;
    }

    fn move_word_left(&mut self) {
        if self.cursor_col == 0 {
            if self.cursor_row > 0 {
                self.cursor_row -= 1;
                self.cursor_col = self.line_char_len(self.cursor_row);
            }
            return;
        }
        let chars: Vec<char> = self.lines[self.cursor_row].chars().collect();
        let mut idx = self.cursor_col;
        while idx > 0 && !chars[idx - 1].is_alphanumeric() && chars[idx - 1] != '_' {
            idx -= 1;
        }
        while idx > 0 && (chars[idx - 1].is_alphanumeric() || chars[idx - 1] == '_') {
            idx -= 1;
        }
        self.cursor_col = idx;
    }

    fn move_word_right(&mut self) {
        let chars: Vec<char> = self.lines[self.cursor_row].chars().collect();
        let len = chars.len();
        if self.cursor_col >= len {
            if self.cursor_row + 1 < self.lines.len() {
                self.cursor_row += 1;
                self.cursor_col = 0;
            }
            return;
        }
        let mut idx = self.cursor_col;
        while idx < len && (chars[idx].is_alphanumeric() || chars[idx] == '_') {
            idx += 1;
        }
        while idx < len && !chars[idx].is_alphanumeric() && chars[idx] != '_' {
            idx += 1;
        }
        self.cursor_col = idx;
    }

    /// Render the visible window of lines with line numbers, live syntax highlighting, and
    /// a visible cursor cell.
    pub fn render_lines(
        &self,
        view_height: usize,
        view_width: usize,
        theme: &Theme,
    ) -> Vec<Line<'static>> {
        let gutter_width = self.lines.len().max(1).to_string().len().max(3);
        let text_width = view_width.saturating_sub(gutter_width + 3).max(4);
        let mut out = Vec::with_capacity(view_height);

        let end_row = (self.scroll_y + view_height).min(self.lines.len());
        for row in self.scroll_y..end_row {
            let is_cursor_row = row == self.cursor_row;
            let gutter_style = if is_cursor_row {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.muted)
            };
            let mut spans = vec![Span::styled(
                format!("{:>width$} | ", row + 1, width = gutter_width),
                gutter_style,
            )];

            let safe_line = sanitize_terminal_inline(&self.lines[row]);
            let token_spans = tokenize_body_line(&safe_line, self.syntax, theme);
            let cursor_col = if is_cursor_row {
                Some(self.cursor_col)
            } else {
                None
            };
            let styled_slice =
                slice_spans_with_cursor(&token_spans, self.scroll_x, text_width, cursor_col, theme);
            spans.extend(styled_slice);
            out.push(Line::from(spans));
        }

        out
    }
}

/// Flatten styled spans to a horizontal viewport `[scroll_x .. scroll_x + width]` and highlight
/// `cursor_col` (even when cursor sits past the end of the line).
fn slice_spans_with_cursor(
    spans: &[Span<'static>],
    scroll_x: usize,
    width: usize,
    cursor_col: Option<usize>,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut chars_styled: Vec<(char, Style)> = Vec::new();
    for sp in spans {
        for ch in sp.content.chars() {
            chars_styled.push((ch, sp.style));
        }
    }

    let cursor_style = Style::default()
        .bg(theme.accent)
        .fg(theme.selection_foreground)
        .add_modifier(Modifier::BOLD);

    let total = chars_styled.len();
    let end_col = scroll_x + width;

    // Ensure a space cell exists at cursor_col if cursor is at EOL
    if let Some(cc) = cursor_col
        && cc >= scroll_x
        && cc < end_col
        && cc >= total
    {
        while chars_styled.len() <= cc {
            chars_styled.push((' ', Style::default().fg(theme.foreground)));
        }
    }

    let visible_end = chars_styled.len().min(end_col);
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut run_text = String::new();
    let mut run_style: Option<Style> = None;

    for (col, &(ch, mut style)) in chars_styled
        .iter()
        .enumerate()
        .take(visible_end)
        .skip(scroll_x)
    {
        if cursor_col == Some(col) {
            style = cursor_style;
        }
        if run_style == Some(style) {
            run_text.push(ch);
        } else {
            if let Some(prev) = run_style.take() {
                out.push(Span::styled(std::mem::take(&mut run_text), prev));
            }
            run_text.push(ch);
            run_style = Some(style);
        }
    }
    if let Some(prev) = run_style {
        out.push(Span::styled(run_text, prev));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn supports_multiline_editing_auto_indent_undo_redo_and_json_format() {
        let mut ed = BodyEditorState::new("{\"a\":1,\"b\":[true,null]}", Some("application/json"));
        assert_eq!(ed.syntax, BodySyntax::Json);

        // Format JSON
        ed.handle_key(ctrl('f'));
        assert!(ed.lines.len() > 3);
        assert!(ed.text().contains("\"a\": 1"));

        // Undo restores compact JSON
        ed.handle_key(ctrl('z'));
        assert_eq!(ed.lines.len(), 1);

        // Redo restores formatted JSON
        ed.handle_key(ctrl('y'));
        assert!(ed.lines.len() > 3);

        // Smart newline between {}
        let mut ed2 = BodyEditorState::new("{}", Some("application/json"));
        ed2.cursor_col = 1;
        ed2.handle_key(key(KeyCode::Enter));
        assert_eq!(ed2.lines, vec!["{", "  ", "}"]);
        assert_eq!(ed2.cursor_row, 1);
        assert_eq!(ed2.cursor_col, 2);

        // Apply via Ctrl-s
        assert_eq!(
            ed2.handle_key(ctrl('s')),
            BodyEditorOutcome::Apply("{\n  \n}".to_string())
        );
    }

    #[test]
    fn renders_highlighted_lines_with_visible_cursor() {
        let theme = Theme::default_dark();
        let mut ed = BodyEditorState::new("{\"ok\": true}", Some("application/json"));
        ed.cursor_col = 2;
        let rendered = ed.render_lines(5, 40, &theme);
        assert_eq!(rendered.len(), 1);
        assert!(
            rendered[0]
                .spans
                .iter()
                .any(|s| s.style.bg == Some(theme.accent))
        );
    }
}
