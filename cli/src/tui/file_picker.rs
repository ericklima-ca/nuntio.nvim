use std::fs;
use std::path::{Component, Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ignore::WalkBuilder;

use crate::document::RequestBlock;
use crate::tui::body_editor::BodyEditorState;
use crate::tui::syntax::BodySyntax;

const MAX_RECURSIVE_ENTRIES: usize = 1500;

/// Target describing what happens when the user selects a file in the File Picker overlay.
#[derive(Debug, Clone)]
pub enum FilePickerTarget {
    /// Replace the file path (and MIME type) of an existing simplified multipart field.
    ReplaceMultipartField { field_index: usize },
    /// Append a new file upload field (`name = < ./path; type=mime`) to a multipart body override.
    AddMultipartFileField { field_name: String },
    /// Set the temporary body override to a standalone file include (`< ./path` or `<@ ./path`).
    SetBodyInclude { raw: bool },
    /// Return to the in-TUI Body Editor and insert the selected file reference at the cursor.
    InsertIntoBodyEditor { editor: Box<BodyEditorState> },
}

#[derive(Debug, Clone)]
pub struct FilePickerEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_parent: bool,
    pub size: Option<u64>,
    pub mime: &'static str,
    pub display_rel: String,
}

#[derive(Debug, Clone)]
pub enum FilePickerOutcome {
    Continue,
    Cancelled,
    ReturnToEditor(Box<BodyEditorState>),
    Selected {
        path: PathBuf,
        relative_path: String,
        mime: &'static str,
        target: FilePickerTarget,
    },
}

/// Interactive filesystem browser and fuzzy workspace file picker for uploads and body includes.
#[derive(Debug, Clone)]
pub struct FilePickerState {
    pub base_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub current_dir: PathBuf,
    pub query: String,
    pub recursive: bool,
    pub show_hidden: bool,
    pub entries: Vec<FilePickerEntry>,
    pub selected: usize,
    pub target: FilePickerTarget,
    pub error: Option<String>,
}

impl FilePickerState {
    pub fn new(base_dir: PathBuf, workspace_root: PathBuf, target: FilePickerTarget) -> Self {
        let start_dir = if base_dir.is_dir() {
            base_dir.clone()
        } else if workspace_root.is_dir() {
            workspace_root.clone()
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        };
        let mut picker = Self {
            base_dir: start_dir.clone(),
            workspace_root: if workspace_root.is_dir() {
                workspace_root
            } else {
                start_dir.clone()
            },
            current_dir: start_dir,
            query: String::new(),
            recursive: false,
            show_hidden: false,
            entries: Vec::new(),
            selected: 0,
            target,
            error: None,
        };
        picker.refresh_entries();
        picker
    }

    pub fn title(&self) -> &'static str {
        match &self.target {
            FilePickerTarget::ReplaceMultipartField { .. } => "Select Upload File (Replace Field)",
            FilePickerTarget::AddMultipartFileField { .. } => {
                "Select Upload File (Add Multipart Field)"
            }
            FilePickerTarget::SetBodyInclude { raw: true } => "Select Raw Binary Body File (<@)",
            FilePickerTarget::SetBodyInclude { raw: false } => "Select Body Include File (<)",
            FilePickerTarget::InsertIntoBodyEditor { .. } => "Insert File Path into Body Editor",
        }
    }

    pub fn refresh_entries(&mut self) {
        self.error = None;
        self.entries.clear();
        if self.recursive {
            self.load_recursive_entries();
        } else {
            self.load_directory_entries();
        }
        let filtered_len = self.filtered_indices().len();
        if filtered_len == 0 {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(filtered_len - 1);
        }
    }

    fn load_directory_entries(&mut self) {
        if let Some(parent) = self.current_dir.parent() {
            self.entries.push(FilePickerEntry {
                name: "..".to_string(),
                path: parent.to_path_buf(),
                is_dir: true,
                is_parent: true,
                size: None,
                mime: "",
                display_rel: "..".to_string(),
            });
        }

        let read_dir = match fs::read_dir(&self.current_dir) {
            Ok(rd) => rd,
            Err(e) => {
                self.error = Some(format!("Cannot read directory: {e}"));
                return;
            }
        };

        let mut dirs = Vec::new();
        let mut files = Vec::new();

        for item in read_dir.flatten() {
            let name = item.file_name().to_string_lossy().to_string();
            if !self.show_hidden && name.starts_with('.') {
                continue;
            }
            let path = item.path();
            let meta = fs::metadata(&path).ok();
            let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
            let size = meta.as_ref().filter(|m| m.is_file()).map(|m| m.len());
            let mime = if is_dir { "" } else { guess_mime_type(&path) };
            let entry = FilePickerEntry {
                display_rel: name.clone(),
                name,
                path,
                is_dir,
                is_parent: false,
                size,
                mime,
            };
            if is_dir {
                dirs.push(entry);
            } else {
                files.push(entry);
            }
        }

        dirs.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });
        files.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });
        self.entries.extend(dirs);
        self.entries.extend(files);
    }

    fn load_recursive_entries(&mut self) {
        let mut walker = WalkBuilder::new(&self.workspace_root);
        walker
            .hidden(!self.show_hidden)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .max_depth(Some(8));

        let mut files = Vec::new();
        for dent in walker.build().flatten() {
            if files.len() >= MAX_RECURSIVE_ENTRIES {
                break;
            }
            let path = dent.path();
            if !path.is_file() {
                continue;
            }
            let rel = path
                .strip_prefix(&self.workspace_root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| rel.clone());
            let size = dent.metadata().ok().map(|m| m.len());
            let mime = guess_mime_type(path);
            files.push(FilePickerEntry {
                name,
                path: path.to_path_buf(),
                is_dir: false,
                is_parent: false,
                size,
                mime,
                display_rel: rel,
            });
        }
        files.sort_by(|a, b| {
            a.display_rel
                .to_ascii_lowercase()
                .cmp(&b.display_rel.to_ascii_lowercase())
        });
        self.entries = files;
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return (0..self.entries.len()).collect();
        }
        let terms: Vec<&str> = q.split_whitespace().collect();
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                if e.is_parent {
                    return false;
                }
                let hay = format!("{} {}", e.display_rel, e.mime).to_ascii_lowercase();
                terms.iter().all(|t| hay.contains(t))
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn selected_entry(&self) -> Option<&FilePickerEntry> {
        let indices = self.filtered_indices();
        indices
            .get(self.selected)
            .and_then(|&idx| self.entries.get(idx))
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> FilePickerOutcome {
        let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        let alt = ev.modifiers.contains(KeyModifiers::ALT);

        if ctrl && matches!(ev.code, KeyCode::Char('h') | KeyCode::Char('H')) {
            self.show_hidden = !self.show_hidden;
            self.refresh_entries();
            return FilePickerOutcome::Continue;
        }
        if ctrl && matches!(ev.code, KeyCode::Char('n') | KeyCode::Char('N')) {
            self.move_selection(1);
            return FilePickerOutcome::Continue;
        }
        if ctrl && matches!(ev.code, KeyCode::Char('p') | KeyCode::Char('P')) {
            self.move_selection(-1);
            return FilePickerOutcome::Continue;
        }
        if alt && ev.code == KeyCode::Up && !self.recursive {
            self.go_parent();
            return FilePickerOutcome::Continue;
        }

        match ev.code {
            KeyCode::Esc => match &self.target {
                FilePickerTarget::InsertIntoBodyEditor { editor } => {
                    FilePickerOutcome::ReturnToEditor(editor.clone())
                }
                _ => FilePickerOutcome::Cancelled,
            },
            KeyCode::Tab => {
                self.recursive = !self.recursive;
                self.selected = 0;
                self.refresh_entries();
                FilePickerOutcome::Continue
            }
            KeyCode::Up => {
                self.move_selection(-1);
                FilePickerOutcome::Continue
            }
            KeyCode::Down => {
                self.move_selection(1);
                FilePickerOutcome::Continue
            }
            KeyCode::PageUp => {
                self.move_selection(-10);
                FilePickerOutcome::Continue
            }
            KeyCode::PageDown => {
                self.move_selection(10);
                FilePickerOutcome::Continue
            }
            KeyCode::Enter => self.activate_selected(),
            KeyCode::Left if self.query.is_empty() && !self.recursive => {
                self.go_parent();
                FilePickerOutcome::Continue
            }
            KeyCode::Backspace => {
                if !self.query.is_empty() {
                    self.query.pop();
                    self.selected = 0;
                } else if !self.recursive {
                    self.go_parent();
                }
                FilePickerOutcome::Continue
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.query.push(c);
                self.selected = 0;
                FilePickerOutcome::Continue
            }
            _ => FilePickerOutcome::Continue,
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        if delta < 0 {
            self.selected = self.selected.saturating_sub(delta.unsigned_abs());
        } else {
            self.selected = (self.selected + delta as usize).min(len - 1);
        }
    }

    fn go_parent(&mut self) {
        if let Some(parent) = self.current_dir.parent().map(Path::to_path_buf) {
            self.current_dir = parent;
            self.query.clear();
            self.selected = 0;
            self.refresh_entries();
        }
    }

    pub fn activate_selected(&mut self) -> FilePickerOutcome {
        let Some(entry) = self.selected_entry().cloned() else {
            return FilePickerOutcome::Continue;
        };
        if entry.is_dir {
            self.current_dir = entry.path;
            self.query.clear();
            self.selected = 0;
            self.refresh_entries();
            return FilePickerOutcome::Continue;
        }
        let rel = format_relative_upload_path(&self.base_dir, &entry.path);
        FilePickerOutcome::Selected {
            path: entry.path,
            relative_path: rel,
            mime: entry.mime,
            target: self.target.clone(),
        }
    }
}

/// Format `chosen` relative to `base_dir` using POSIX `/` separators (e.g. `./payload.json`
/// or `../fixtures/logo.png`).
pub fn format_relative_upload_path(base_dir: &Path, chosen: &Path) -> String {
    let base_abs = fs::canonicalize(base_dir).unwrap_or_else(|_| base_dir.to_path_buf());
    let target_abs = fs::canonicalize(chosen).unwrap_or_else(|_| chosen.to_path_buf());

    let base_comps: Vec<Component<'_>> = base_abs.components().collect();
    let target_comps: Vec<Component<'_>> = target_abs.components().collect();

    let mut common = 0usize;
    while common < base_comps.len()
        && common < target_comps.len()
        && base_comps[common] == target_comps[common]
    {
        common += 1;
    }

    if common == 0 {
        return target_abs.to_string_lossy().replace('\\', "/");
    }

    let mut parts: Vec<String> = Vec::new();
    for _ in common..base_comps.len() {
        parts.push("..".to_string());
    }
    for comp in &target_comps[common..] {
        if let Component::Normal(os) = comp {
            parts.push(os.to_string_lossy().to_string());
        }
    }

    if parts.is_empty() {
        return "./".to_string();
    }
    let joined = parts.join("/");
    if joined.starts_with("../") || joined.starts_with('/') {
        joined
    } else {
        format!("./{joined}")
    }
}

/// Detect MIME type from file extension for ergonomic multipart uploads.
pub fn guess_mime_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("json") | Some("jsonl") => "application/json",
        Some("xml") => "application/xml",
        Some("html") | Some("htm") => "text/html",
        Some("txt") | Some("log") => "text/plain",
        Some("md") | Some("markdown") => "text/markdown",
        Some("csv") => "text/csv",
        Some("tsv") => "text/tab-separated-values",
        Some("yaml") | Some("yml") => "application/yaml",
        Some("toml") => "application/toml",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("zip") => "application/zip",
        Some("gz") | Some("gzip") => "application/gzip",
        Some("tar") => "application/x-tar",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// Format snippet to insert into the inline Body Editor based on its active syntax.
pub fn format_editor_file_insertion(
    syntax: BodySyntax,
    rel_path: &str,
    mime: &str,
    field_name_hint: &str,
) -> String {
    match syntax {
        BodySyntax::Multipart => format!("{field_name_hint} = < {rel_path}; type={mime}"),
        _ => {
            if mime.starts_with("image/")
                || mime == "application/pdf"
                || mime == "application/octet-stream"
                || mime == "application/zip"
                || mime == "application/gzip"
            {
                format!("<@ {rel_path}")
            } else {
                format!("< {rel_path}")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Structured Multipart & Body Include Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultipartFieldKind {
    Text {
        value: String,
    },
    File {
        raw: bool,
        path: String,
        mime: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartFieldRow {
    pub line_index: usize,
    pub name: String,
    pub kind: MultipartFieldKind,
}

/// Check if an effective request block uses simplified `multipart/form-data` syntax
/// (i.e., `Content-Type: multipart/form-data` without raw `--boundary` lines).
pub fn is_simplified_multipart_block(block: &RequestBlock) -> bool {
    let Some(ct) = block.header("content-type") else {
        return false;
    };
    let ct_lower = ct.to_ascii_lowercase();
    if !ct_lower.contains("multipart/form-data") {
        return false;
    }
    if ct_lower.contains("boundary=") {
        return false;
    }
    !block.body.trim_start().starts_with("--")
}

/// Parse simplified multipart body lines (`name = value` or `name = < ./path; type=mime`).
pub fn parse_simplified_multipart_fields(body: &str) -> Vec<MultipartFieldRow> {
    let mut rows = Vec::new();
    for (idx, raw_line) in body.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }
        let sep = trimmed.find('=').or_else(|| trimmed.find(':'));
        let Some(pos) = sep else {
            continue;
        };
        let name = trimmed[..pos].trim().to_string();
        if name.is_empty() {
            continue;
        }
        let val = trimmed[pos + 1..].trim();
        let kind = if let Some(after) = val.strip_prefix("<@") {
            let (path, mime) = split_file_path_and_mime(after);
            MultipartFieldKind::File {
                raw: true,
                path,
                mime,
            }
        } else if let Some(after) = val.strip_prefix('<') {
            let (path, mime) = split_file_path_and_mime(after);
            MultipartFieldKind::File {
                raw: false,
                path,
                mime,
            }
        } else {
            MultipartFieldKind::Text {
                value: val.to_string(),
            }
        };
        rows.push(MultipartFieldRow {
            line_index: idx,
            name,
            kind,
        });
    }
    rows
}

fn split_file_path_and_mime(raw: &str) -> (String, Option<String>) {
    if let Some((path_part, meta)) = raw.split_once(';') {
        let path = path_part.trim().to_string();
        let mut mime = None;
        for part in meta.split(';') {
            let t = part.trim();
            if let Some(m) = t.strip_prefix("type=").or_else(|| t.strip_prefix("Type=")) {
                let v = m.trim();
                if !v.is_empty() {
                    mime = Some(v.to_string());
                }
            }
        }
        (path, mime)
    } else {
        (raw.trim().to_string(), None)
    }
}

/// Replace the `field_index`-th parsed simplified multipart row with a file upload pointing to
/// `rel_path` and `mime`.
pub fn replace_multipart_field_file(
    body: &str,
    field_index: usize,
    rel_path: &str,
    mime: &str,
) -> String {
    let fields = parse_simplified_multipart_fields(body);
    let Some(target) = fields.get(field_index) else {
        return append_multipart_file_field(body, "file", rel_path, mime);
    };
    let mut lines: Vec<String> = body.lines().map(ToString::to_string).collect();
    if target.line_index < lines.len() {
        lines[target.line_index] = format!("{} = < {rel_path}; type={mime}", target.name);
    }
    lines.join("\n")
}

/// Append a new simplified multipart file field to `body`.
pub fn append_multipart_file_field(
    body: &str,
    field_name: &str,
    rel_path: &str,
    mime: &str,
) -> String {
    let trimmed = body.trim_end();
    let entry = format!("{field_name} = < {rel_path}; type={mime}");
    if trimmed.is_empty() {
        entry
    } else {
        format!("{trimmed}\n{entry}")
    }
}

/// Detect whether an effective block uses a standalone `< ./path` or `<@ ./path` body include.
pub fn detect_standalone_body_include(block: &RequestBlock) -> Option<(bool, String)> {
    let trimmed = block.body.trim();
    if !trimmed.is_empty() && !trimmed.contains('\n') {
        if let Some(rest) = trimmed.strip_prefix("<@") {
            let path = rest.trim();
            if !path.is_empty() {
                return Some((true, path.to_string()));
            }
        } else if let Some(rest) = trimmed.strip_prefix('<') {
            let path = rest.trim();
            if !path.is_empty() && !path.starts_with('<') && !trimmed.ends_with('>') {
                return Some((false, path.to_string()));
            }
        }
    }
    if block.body.trim().is_empty()
        && let Some(bf) = &block.body_file
    {
        return Some((bf.raw, bf.path.clone()));
    }
    None
}

/// Inspect a referenced relative/absolute file path against `base_dir` to show existence & size.
pub fn resolve_upload_file_info(base_dir: &Path, raw_path: &str) -> (PathBuf, Option<u64>) {
    let p = Path::new(raw_path.trim());
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    };
    let size = fs::metadata(&resolved)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len());
    (resolved, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_replaces_simplified_multipart_fields() {
        let body = "title = Demo Upload\nfile = < ./payload.json; type=application/json\n";
        let fields = parse_simplified_multipart_fields(body);
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].name, "title");
        assert_eq!(
            fields[0].kind,
            MultipartFieldKind::Text {
                value: "Demo Upload".into()
            }
        );
        assert_eq!(fields[1].name, "file");
        assert_eq!(
            fields[1].kind,
            MultipartFieldKind::File {
                raw: false,
                path: "./payload.json".into(),
                mime: Some("application/json".into()),
            }
        );

        let updated = replace_multipart_field_file(body, 1, "./avatar.png", "image/png");
        assert!(updated.contains("file = < ./avatar.png; type=image/png"));
        assert!(updated.contains("title = Demo Upload"));
    }

    #[test]
    fn computes_relative_paths_and_detects_mime_types() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("api");
        let assets = tmp.path().join("assets");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&assets).unwrap();
        let img = assets.join("photo.png");
        fs::write(&img, b"fake").unwrap();

        let rel = format_relative_upload_path(&sub, &img);
        assert_eq!(rel, "../assets/photo.png");
        assert_eq!(guess_mime_type(&img), "image/png");
    }

    #[test]
    fn file_picker_browses_filters_and_selects_files() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("payload.json"), br#"{"ok":true}"#).unwrap();
        fs::write(tmp.path().join("notes.txt"), b"hello").unwrap();

        let mut picker = FilePickerState::new(
            tmp.path().to_path_buf(),
            tmp.path().to_path_buf(),
            FilePickerTarget::SetBodyInclude { raw: false },
        );
        // Filter to json
        for ch in "payload".chars() {
            picker.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
        let outcome = picker.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        match outcome {
            FilePickerOutcome::Selected {
                relative_path,
                mime,
                ..
            } => {
                assert_eq!(relative_path, "./payload.json");
                assert_eq!(mime, "application/json");
            }
            other => panic!("expected Selected, got {other:?}"),
        }
    }
}
