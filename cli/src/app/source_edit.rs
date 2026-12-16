//! Lossless, conflict-aware source-range editor for `.http` / `.rest` documents (ADR 0009).
//!
//! Never reconstructs an entire file from an incomplete AST. Surgical edits stay strictly
//! within the target `RequestBlock`'s line range (`start_line..=end_line`), preserving
//! original line endings (`\r\n` vs `\n`), comments, unknown `# @...` directives, `### Shared`
//! blocks, document `@var = ...` declarations, whitespace, and unrelated requests.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::app::overrides::RequestOverride;
use crate::app::paths::write_atomic_preserving_mode;
use crate::app::workspaces::resolve_safe_collection_path;
use crate::document::{RequestBlock, parse_document};
use crate::error::NuntioError;

/// Compute a deterministic SHA-256 hex digest over exact raw file content.
pub fn content_sha256(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Surgical edits to apply to one existing `RequestBlock` inside a `.http` document.
#[derive(Debug, Clone, Default)]
pub struct RequestDraftPatch {
    pub name: Option<String>,
    pub method: Option<String>,
    pub url: Option<String>,
    /// Case-insensitive (lowercased) header key -> `Some(value)` to update/add, `None` to delete.
    pub header_updates: BTreeMap<String, Option<String>>,
    /// Case-insensitive (lowercased) block header keys explicitly disabled/removed.
    pub disabled_headers: BTreeSet<String>,
    /// Newly added headers preserving exact user-entered casing.
    pub added_headers: Vec<(String, String)>,
    /// Explicit replacement request body (None = preserve original body & `< ./file` includes untouched).
    pub body: Option<String>,
    /// Explicit replacement `# @assert` list (None = preserve original assertion lines untouched).
    pub assertions: Option<Vec<String>>,
}

impl RequestDraftPatch {
    /// Derive a minimal surgical patch from an in-memory `RequestOverride` and original block.
    pub fn from_override(block: &RequestBlock, ov: &RequestOverride) -> Self {
        let effective = crate::app::overrides::apply_overrides_to_block(block, Some(ov));
        let url_changed = effective.url != block.url;
        let method_changed = effective.method != block.method;
        Self {
            name: ov.name_override.clone(),
            method: if method_changed {
                Some(effective.method)
            } else {
                None
            },
            url: if url_changed {
                Some(effective.url)
            } else {
                None
            },
            header_updates: ov.header_overrides.clone(),
            disabled_headers: ov.disabled_headers.clone(),
            added_headers: ov.added_headers.clone(),
            body: ov.body_override.clone(),
            assertions: ov.assertions_override.clone(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.method.is_none()
            && self.url.is_none()
            && self.header_updates.is_empty()
            && self.disabled_headers.is_empty()
            && self.added_headers.is_empty()
            && self.body.is_none()
            && self.assertions.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved {
        file_path: PathBuf,
        new_content_hash: String,
    },
    Conflict {
        file_path: PathBuf,
        reason: String,
        disk_excerpt: String,
        local_excerpt: String,
    },
}

/// Apply a surgical patch to `block_index` inside `raw_content` without disturbing any lines
/// outside that block, preserving line endings, trailing newline, comments, and directives.
pub fn apply_lossless_block_edit(
    raw_content: &str,
    block_index: usize,
    patch: &RequestDraftPatch,
) -> Result<String, NuntioError> {
    let parsed = parse_document(raw_content);
    let block = parsed.blocks.get(block_index).ok_or_else(|| {
        NuntioError::InvalidArgument(format!(
            "target request block #{block_index} no longer exists in document"
        ))
    })?;
    if block.is_shared {
        return Err(NuntioError::InvalidArgument(
            "cannot save request composer edits into a ### Shared block".to_string(),
        ));
    }

    let line_ending = if raw_content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let had_trailing_newline = raw_content.ends_with('\n');
    let normalized = raw_content.replace("\r\n", "\n");
    let mut lines: Vec<String> = normalized.split('\n').map(ToString::to_string).collect();
    if had_trailing_newline && lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }

    let total_lines = lines.len();
    let start_idx = block.start_line.saturating_sub(1).min(total_lines);
    let end_idx = block.end_line.min(total_lines);
    if start_idx >= end_idx {
        return Err(NuntioError::InvalidArgument(
            "target request block line range is empty".to_string(),
        ));
    }

    // Track 1-based original line numbers alongside lines inside the block slice
    let mut block_lines: Vec<(Option<usize>, String)> = (start_idx..end_idx)
        .map(|i| (Some(i + 1), lines[i].clone()))
        .collect();

    // 1. Update heading (`### Name`) if renamed
    if let Some(new_name) = &patch.name {
        let trimmed = new_name.trim();
        if !trimmed.is_empty() {
            if let Some(hl) = block.heading_line {
                if let Some((_, text)) = block_lines.iter_mut().find(|(ln, _)| *ln == Some(hl)) {
                    *text = format!("### {trimmed}");
                }
            } else {
                block_lines.insert(0, (None, format!("### {trimmed}")));
            }
        }
    }

    // 2. Update request line (method / url) and collapse replaced multi-line URL continuations
    if patch.method.is_some() || patch.url.is_some() {
        let new_method = patch.method.as_deref().unwrap_or(&block.method);
        let new_url = patch.url.as_deref().unwrap_or(&block.url);
        let ver_suffix = block
            .http_version
            .as_deref()
            .map(|v| format!(" {v}"))
            .unwrap_or_default();
        let new_req_line = format!("{new_method} {new_url}{ver_suffix}");

        let primary_line = block.url_lines.first().copied().unwrap_or(block.icon_line);
        if let Some((_, text)) = block_lines
            .iter_mut()
            .find(|(ln, _)| *ln == Some(primary_line))
        {
            *text = new_req_line;
        }
        if block.url_lines.len() > 1 {
            let extra_url_lines: BTreeSet<usize> = block.url_lines[1..].iter().copied().collect();
            block_lines.retain(|(ln, _)| !ln.is_some_and(|n| extra_url_lines.contains(&n)));
        }
    }

    // 3. Update assertions (`# @assert ...`) in pre-request metadata section while preserving all other `# @...`
    if let Some(new_assertions) = &patch.assertions {
        let old_assert_lines: BTreeSet<usize> = block
            .metadata
            .get("assert")
            .map(|entries| entries.iter().map(|e| e.line).collect())
            .unwrap_or_default();

        // Remember insertion point: first existing assert line, otherwise directly before request line
        let insert_pos = block_lines
            .iter()
            .position(|(ln, _)| ln.is_some_and(|n| old_assert_lines.contains(&n)))
            .or_else(|| {
                let req_ln = block.url_lines.first().copied().unwrap_or(block.icon_line);
                block_lines.iter().position(|(ln, _)| *ln == Some(req_ln))
            })
            .unwrap_or(0);

        block_lines.retain(|(ln, _)| !ln.is_some_and(|n| old_assert_lines.contains(&n)));
        let bounded_pos = insert_pos.min(block_lines.len());
        for (offset, expr) in new_assertions.iter().enumerate() {
            let trimmed = expr.trim();
            if !trimmed.is_empty() {
                block_lines.insert(bounded_pos + offset, (None, format!("# @assert {trimmed}")));
            }
        }
    }

    // 4. Update headers surgically (never injecting inherited ### Shared headers!)
    if !patch.header_updates.is_empty()
        || !patch.disabled_headers.is_empty()
        || !patch.added_headers.is_empty()
    {
        let mut handled_lower: BTreeSet<String> = BTreeSet::new();
        let mut remove_lines: BTreeSet<usize> = BTreeSet::new();

        for hdr in &block.headers {
            let lower = hdr.name.to_ascii_lowercase();
            if patch.disabled_headers.contains(&lower)
                || matches!(patch.header_updates.get(&lower), Some(None))
            {
                remove_lines.insert(hdr.line);
                handled_lower.insert(lower);
                continue;
            }
            if let Some(Some(new_val)) = patch.header_updates.get(&lower) {
                if let Some((_, text)) =
                    block_lines.iter_mut().find(|(ln, _)| *ln == Some(hdr.line))
                {
                    *text = format!("{}: {new_val}", hdr.name);
                }
                handled_lower.insert(lower);
            } else if let Some((new_name, new_val)) = patch
                .added_headers
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case(&hdr.name))
            {
                if let Some((_, text)) =
                    block_lines.iter_mut().find(|(ln, _)| *ln == Some(hdr.line))
                {
                    *text = format!("{new_name}: {new_val}");
                }
                handled_lower.insert(lower);
            }
        }

        block_lines.retain(|(ln, _)| !ln.is_some_and(|n| remove_lines.contains(&n)));

        // Collect genuinely new headers not already present in the block
        let mut to_insert: Vec<String> = Vec::new();
        for (lower_k, val_opt) in &patch.header_updates {
            if let Some(val) = val_opt
                && !handled_lower.contains(lower_k)
                && !patch.disabled_headers.contains(lower_k)
                && !patch
                    .added_headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case(lower_k))
            {
                to_insert.push(format!("{lower_k}: {val}"));
                handled_lower.insert(lower_k.clone());
            }
        }
        for (name, val) in &patch.added_headers {
            let lower = name.to_ascii_lowercase();
            if !handled_lower.contains(&lower) && !patch.disabled_headers.contains(&lower) {
                to_insert.push(format!("{name}: {val}"));
                handled_lower.insert(lower);
            }
        }

        if !to_insert.is_empty() {
            // Insert directly after the last surviving block header, or right after the request line
            let surviving_hdr_lines: BTreeSet<usize> = block
                .headers
                .iter()
                .map(|h| h.line)
                .filter(|ln| !remove_lines.contains(ln))
                .collect();
            let req_ln = block.url_lines.first().copied().unwrap_or(block.icon_line);
            let anchor_pos = block_lines
                .iter()
                .rposition(|(ln, _)| ln.is_some_and(|n| surviving_hdr_lines.contains(&n)))
                .or_else(|| block_lines.iter().position(|(ln, _)| *ln == Some(req_ln)))
                .unwrap_or(block_lines.len().saturating_sub(1));
            let insert_at = (anchor_pos + 1).min(block_lines.len());
            for (offset, line) in to_insert.into_iter().enumerate() {
                block_lines.insert(insert_at + offset, (None, line));
            }
        }
    }

    // 5. Update body lines surgically if body was explicitly edited
    if let Some(new_body) = &patch.body {
        let mut body_orig_lines: BTreeSet<usize> =
            block.body_lines.iter().map(|bl| bl.line).collect();
        if let Some(bf) = &block.body_file {
            body_orig_lines.insert(bf.line);
        }

        // Preserve any trailing blank lines at the end of the block (separator before next `###`)
        let mut trailing_blanks = 0usize;
        while trailing_blanks < block_lines.len()
            && block_lines[block_lines.len() - 1 - trailing_blanks]
                .1
                .trim()
                .is_empty()
            && !block_lines[block_lines.len() - 1 - trailing_blanks]
                .0
                .is_some_and(|n| body_orig_lines.contains(&n))
        {
            trailing_blanks += 1;
        }

        let first_body_pos = block_lines
            .iter()
            .position(|(ln, _)| ln.is_some_and(|n| body_orig_lines.contains(&n)));

        if let Some(pos) = first_body_pos {
            block_lines.retain(|(ln, _)| !ln.is_some_and(|n| body_orig_lines.contains(&n)));
            let insert_at = pos.min(block_lines.len());
            let trimmed_new = new_body.replace("\r\n", "\n");
            if !trimmed_new.trim().is_empty() {
                for (offset, line) in trimmed_new.split('\n').enumerate() {
                    block_lines.insert(insert_at + offset, (None, line.to_string()));
                }
            }
        } else if !new_body.trim().is_empty() {
            // Insert before redirect line or trailing blank lines
            let redirect_pos = block
                .redirect
                .as_ref()
                .and_then(|r| block_lines.iter().position(|(ln, _)| *ln == Some(r.line)));
            let insert_at =
                redirect_pos.unwrap_or(block_lines.len().saturating_sub(trailing_blanks));
            let needs_blank_sep = insert_at > 0 && !block_lines[insert_at - 1].1.trim().is_empty();
            let mut offset = 0usize;
            if needs_blank_sep {
                block_lines.insert(insert_at, (None, String::new()));
                offset += 1;
            }
            for line in new_body.replace("\r\n", "\n").split('\n') {
                block_lines.insert(insert_at + offset, (None, line.to_string()));
                offset += 1;
            }
        }
    }

    // Splice edited block lines back into the untouched surrounding document
    let replacement: Vec<String> = block_lines.into_iter().map(|(_, s)| s).collect();
    let mut new_lines = Vec::with_capacity(lines.len() + replacement.len());
    new_lines.extend_from_slice(&lines[..start_idx]);
    new_lines.extend(replacement);
    new_lines.extend_from_slice(&lines[end_idx..]);

    let mut out = new_lines.join(line_ending);
    if had_trailing_newline {
        out.push_str(line_ending);
    }

    // Validate the modified document still parses cleanly
    let reparsed = parse_document(&out);
    if reparsed.blocks.len() != parsed.blocks.len() {
        return Err(NuntioError::InvalidArgument(
            "refusing to save: edited block would alter document block boundaries".to_string(),
        ));
    }

    Ok(out)
}

/// Save surgical edits to an existing `.http` file after verifying no external edits occurred.
/// Never silently overwrites external changes.
pub fn save_existing_request_checked(
    file_path: &Path,
    expected_file_hash: &str,
    block_index: usize,
    patch: &RequestDraftPatch,
) -> Result<SaveOutcome, NuntioError> {
    if !file_path.exists() {
        return Err(NuntioError::Io {
            path: file_path.to_path_buf(),
            message: "source .http file no longer exists on disk".to_string(),
        });
    }
    let disk_raw = fs::read_to_string(file_path).map_err(|e| NuntioError::Io {
        path: file_path.to_path_buf(),
        message: format!("failed to read source file before save: {e}"),
    })?;
    let disk_hash = content_sha256(&disk_raw);
    if disk_hash != expected_file_hash {
        let disk_excerpt = excerpt_block(&disk_raw, block_index);
        let local_excerpt = format_patch_summary(patch);
        return Ok(SaveOutcome::Conflict {
            file_path: file_path.to_path_buf(),
            reason: "File was modified externally since this request was loaded.".to_string(),
            disk_excerpt,
            local_excerpt,
        });
    }

    let updated = apply_lossless_block_edit(&disk_raw, block_index, patch)?;
    let new_hash = content_sha256(&updated);
    write_atomic_preserving_mode(file_path, updated.as_bytes())?;
    Ok(SaveOutcome::Saved {
        file_path: file_path.to_path_buf(),
        new_content_hash: new_hash,
    })
}

/// Format a new idiomatic `.http` request block.
pub fn format_new_http_block(
    heading: &str,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &str,
    assertions: &[String],
) -> String {
    let mut out = Vec::new();
    let title = heading.trim();
    if !title.is_empty() {
        out.push(format!("### {title}"));
    } else {
        out.push("### Untitled Request".to_string());
    }
    for expr in assertions {
        let t = expr.trim();
        if !t.is_empty() {
            out.push(format!("# @assert {t}"));
        }
    }
    out.push(format!(
        "{} {}",
        method.trim().to_ascii_uppercase(),
        url.trim()
    ));
    for (k, v) in headers {
        if !k.trim().is_empty() {
            out.push(format!("{}: {}", k.trim(), v.trim()));
        }
    }
    let clean_body = body.replace("\r\n", "\n");
    if !clean_body.trim().is_empty() {
        out.push(String::new());
        out.push(clean_body.trim_end().to_string());
    }
    out.join("\n")
}

/// Safely append a new request block into a workspace-relative `.http` file (creating it if needed).
/// Preserves existing file contents, line endings, and prevents path/symlink escapes.
#[allow(clippy::too_many_arguments)]
pub fn append_request_to_workspace_file(
    workspace_root: &Path,
    rel_file: &str,
    heading: &str,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: &str,
    assertions: &[String],
) -> Result<(String, PathBuf), NuntioError> {
    let (clean_rel, target_path) = resolve_safe_collection_path(workspace_root, rel_file)?;
    let snippet = format_new_http_block(heading, method, url, headers, body, assertions);

    let final_content = if target_path.exists() {
        let existing = fs::read_to_string(&target_path).map_err(|e| NuntioError::Io {
            path: target_path.clone(),
            message: format!("failed to read target collection file: {e}"),
        })?;
        let line_ending = if existing.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let snippet_eol = snippet.replace('\n', line_ending);
        if existing.trim().is_empty() {
            format!("{snippet_eol}{line_ending}")
        } else {
            let trimmed_end = existing.trim_end_matches(['\r', '\n']);
            format!("{trimmed_end}{line_ending}{line_ending}{snippet_eol}{line_ending}")
        }
    } else {
        format!("{snippet}\n")
    };

    write_atomic_preserving_mode(&target_path, final_content.as_bytes())?;
    Ok((clean_rel, target_path))
}

fn excerpt_block(raw: &str, block_index: usize) -> String {
    let parsed = parse_document(raw);
    if let Some(b) = parsed.blocks.get(block_index) {
        let lines: Vec<&str> = raw.lines().collect();
        let s = b.start_line.saturating_sub(1).min(lines.len());
        let e = b.end_line.min(lines.len());
        lines[s..e].join("\n")
    } else {
        "(request block removed or reordered on disk)".to_string()
    }
}

fn format_patch_summary(patch: &RequestDraftPatch) -> String {
    let mut parts = Vec::new();
    if let Some(n) = &patch.name {
        parts.push(format!("### {n}"));
    }
    match (&patch.method, &patch.url) {
        (Some(m), Some(u)) => parts.push(format!("{m} {u}")),
        (Some(m), None) => parts.push(format!("Method: {m}")),
        (None, Some(u)) => parts.push(format!("URL: {u}")),
        (None, None) => {}
    }
    for (k, v) in &patch.header_updates {
        match v {
            Some(val) => parts.push(format!("{k}: {val}")),
            None => parts.push(format!("- {k}")),
        }
    }
    for (k, v) in &patch.added_headers {
        parts.push(format!("+ {k}: {v}"));
    }
    if let Some(body) = &patch.body {
        parts.push(String::new());
        parts.push(body.clone());
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_edit_preserves_comments_directives_shared_blocks_and_crlf() {
        let original = concat!(
            "@host = https://api.example.com\r\n",
            "\r\n",
            "### Shared\r\n",
            "X-Team: core\r\n",
            "\r\n",
            "### List Products\r\n",
            "# Keep this comment!\r\n",
            "# @name list_products\r\n",
            "# @unknown-custom-flag keep-me\r\n",
            "# @assert status == 200\r\n",
            "GET {{host}}/products?limit=10 HTTP/1.1\r\n",
            "Accept: application/json\r\n",
            "X-Debug: false\r\n",
            "\r\n",
            "### Create Product\r\n",
            "POST {{host}}/products\r\n",
            "Content-Type: application/json\r\n",
            "\r\n",
            "{\"name\":\"Widget\"}\r\n",
        );

        let mut patch = RequestDraftPatch {
            url: Some("{{host}}/products?limit=25&category=books".to_string()),
            ..Default::default()
        };
        patch
            .header_updates
            .insert("x-debug".to_string(), Some("true".to_string()));
        patch
            .added_headers
            .push(("X-Trace".to_string(), "abc".to_string()));

        // Block 0 is Shared, Block 1 is List Products
        let updated = apply_lossless_block_edit(original, 1, &patch).unwrap();

        // Preserves CRLF, document vars, shared block, comments, unknown directives, and Create Product
        assert!(updated.contains("\r\n"));
        assert!(updated.contains("@host = https://api.example.com\r\n"));
        assert!(updated.contains("### Shared\r\nX-Team: core\r\n"));
        assert!(updated.contains("# Keep this comment!\r\n"));
        assert!(updated.contains("# @unknown-custom-flag keep-me\r\n"));
        assert!(updated.contains("# @assert status == 200\r\n"));
        assert!(updated.contains("GET {{host}}/products?limit=25&category=books HTTP/1.1\r\n"));
        assert!(updated.contains("X-Debug: true\r\n"));
        assert!(updated.contains("X-Trace: abc\r\n"));
        assert!(updated.contains("### Create Product\r\nPOST {{host}}/products\r\n"));
        // Must NOT inject inherited X-Team into List Products
        assert_eq!(updated.matches("X-Team: core").count(), 1);
    }

    #[test]
    fn detects_external_modification_conflict_and_never_silently_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("api.http");
        let v1 = "### Ping\nGET https://example.com/v1\n";
        fs::write(&file, v1).unwrap();
        let hash_v1 = content_sha256(v1);

        // External edit changes file on disk
        let v2 = "### Ping\nGET https://example.com/v2-external\n";
        fs::write(&file, v2).unwrap();

        let patch = RequestDraftPatch {
            url: Some("https://example.com/local-edit".to_string()),
            ..Default::default()
        };
        let outcome = save_existing_request_checked(&file, &hash_v1, 0, &patch).unwrap();
        assert!(matches!(outcome, SaveOutcome::Conflict { .. }));
        // Disk content strictly untouched!
        assert_eq!(fs::read_to_string(&file).unwrap(), v2);
    }

    #[test]
    fn appends_new_request_to_workspace_file_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let (rel, path) = append_request_to_workspace_file(
            dir.path(),
            "requests",
            "Health Check",
            "get",
            "https://api.example.com/health",
            &[("Accept".into(), "application/json".into())],
            "",
            &["status == 200".into()],
        )
        .unwrap();
        assert_eq!(rel, "requests.http");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("### Health Check"));
        assert!(text.contains("# @assert status == 200"));
        assert!(text.contains("GET https://api.example.com/health"));
        assert!(text.contains("Accept: application/json"));
    }
}
