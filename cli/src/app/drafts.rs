//! Temporary per-workspace Scratchpad draft persistence under `$XDG_STATE_HOME/nuntio/drafts/`.
//!
//! Security & ownership guarantees:
//! - Stored strictly under `state_dir/drafts/<sha256-16hex(workspace_id)>.http` with `0700`/`0600`
//!   permissions via atomic writes — completely separate from authoritative user `.http` files.
//! - Literal credentials in headers, query parameters, or JSON body fields are automatically
//!   stripped/replaced with `{{REDACTED}}` before hitting disk, while `{{VAR}}` template
//!   references and ordinary request definitions are preserved verbatim.
//! - Restored drafts remain visibly marked `[Scratchpad]` / `[Temporary]` and are never executed
//!   automatically on startup.
//! - Configurable via `[tui] restore_drafts = true | false` in `config.toml`.

use std::fs;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::app::overrides::{parse_url_query_params, rebuild_url_with_query_params};
use crate::app::paths::{AppPaths, ensure_private_dir, write_atomic};
use crate::app::source_edit::format_new_http_block;
use crate::document::{RequestBlock, parse_document};
use crate::error::NuntioError;
use crate::redact::{is_sensitive_name, looks_like_credential};

const REDACTED_TEMPLATE: &str = "{{REDACTED}}";

/// Compute the isolated draft state file path for a workspace using a fixed-length SHA-256 slug.
pub fn draft_file_for_workspace(paths: &AppPaths, workspace_id: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(workspace_id.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    paths.drafts_dir().join(format!("{}.http", &hex[..16]))
}

/// Sanitize a single header value for temporary draft persistence:
/// preserves `{{VAR}}` template references and non-sensitive values, while replacing literal
/// secrets with `{{REDACTED}}` (preserving scheme prefixes like `Bearer {{REDACTED}}`).
fn sanitize_header_value_for_draft(name: &str, value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let sensitive_key = is_sensitive_name(name)
        || name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("proxy-authorization")
        || name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("set-cookie");

    if !sensitive_key && !looks_like_credential(trimmed) {
        return value.to_string();
    }

    // Preserve explicit scheme + `{{VAR}}` references (e.g. `Bearer {{API_TOKEN}}`)
    if let Some((scheme, rest)) = trimmed.split_once(' ')
        && (scheme.eq_ignore_ascii_case("bearer")
            || scheme.eq_ignore_ascii_case("basic")
            || scheme.eq_ignore_ascii_case("token"))
    {
        let rest_t = rest.trim();
        if rest_t.starts_with("{{") && rest_t.ends_with("}}") {
            return value.to_string();
        }
        return format!("{scheme} {REDACTED_TEMPLATE}");
    }

    if trimmed.starts_with("{{") && trimmed.ends_with("}}") {
        return value.to_string();
    }

    REDACTED_TEMPLATE.to_string()
}

/// Sanitize sensitive literal query parameter values in a URL while preserving `{{VAR}}` templates.
fn sanitize_url_for_draft(url: &str) -> String {
    let (base, mut params, frag) = parse_url_query_params(url);
    if params.is_empty() {
        return url.to_string();
    }
    let mut changed = false;
    for p in &mut params {
        let val_t = p.value.trim();
        let is_template = val_t.starts_with("{{") && val_t.ends_with("}}");
        if !is_template
            && !val_t.is_empty()
            && (is_sensitive_name(&p.key) || looks_like_credential(val_t))
        {
            p.value = REDACTED_TEMPLATE.to_string();
            changed = true;
        }
    }
    if changed {
        rebuild_url_with_query_params(&base, &params, frag.as_deref())
    } else {
        url.to_string()
    }
}

/// Recursively redact literal sensitive string values inside a JSON request body while preserving
/// non-sensitive fields and `{{VAR}}` template references.
fn scrub_json_value(val: &mut serde_json::Value) -> bool {
    match val {
        serde_json::Value::Object(map) => {
            let mut modified = false;
            for (k, v) in map.iter_mut() {
                if let serde_json::Value::String(s) = v {
                    let t = s.trim();
                    let is_template = t.starts_with("{{") && t.ends_with("}}");
                    if !is_template
                        && !t.is_empty()
                        && (is_sensitive_name(k) || looks_like_credential(t))
                    {
                        *s = REDACTED_TEMPLATE.to_string();
                        modified = true;
                    }
                } else if scrub_json_value(v) {
                    modified = true;
                }
            }
            modified
        }
        serde_json::Value::Array(items) => {
            let mut modified = false;
            for item in items {
                if scrub_json_value(item) {
                    modified = true;
                }
            }
            modified
        }
        _ => false,
    }
}

fn sanitize_body_for_draft(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        if scrub_json_value(&mut parsed) {
            return serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| body.to_string());
        }
        return body.to_string();
    }
    if looks_like_credential(trimmed) {
        return REDACTED_TEMPLATE.to_string();
    }
    body.to_string()
}

/// Format an effective Scratchpad `RequestBlock` into a sanitized `.http` draft snippet safe for
/// recovery persistence under `state_dir/drafts/`.
pub fn format_sanitized_draft_snippet(block: &RequestBlock, fallback_label: &str) -> String {
    let heading = block
        .name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(fallback_label);
    let url = sanitize_url_for_draft(&block.url);
    let headers: Vec<(String, String)> = block
        .headers
        .iter()
        .map(|h| {
            (
                h.name.clone(),
                sanitize_header_value_for_draft(&h.name, &h.value),
            )
        })
        .collect();
    let body = sanitize_body_for_draft(&block.body);
    let assertions: Vec<String> = block
        .metadata
        .get("assert")
        .map(|list| list.iter().map(|e| e.value.clone()).collect())
        .unwrap_or_default();

    format_new_http_block(heading, &block.method, &url, &headers, &body, &assertions)
        .trim_end()
        .to_string()
}

/// Format an effective Scratchpad `RequestBlock` verbatim, for moving a draft between workspaces
/// in memory. Literal credentials are kept, so this must never be written to disk: use
/// [`format_sanitized_draft_snippet`] for that.
pub fn format_draft_snippet(block: &RequestBlock, fallback_label: &str) -> String {
    let heading = block
        .name
        .as_deref()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(fallback_label);
    let headers: Vec<(String, String)> = block
        .headers
        .iter()
        .map(|h| (h.name.clone(), h.value.clone()))
        .collect();
    let assertions: Vec<String> = block
        .metadata
        .get("assert")
        .map(|list| list.iter().map(|e| e.value.clone()).collect())
        .unwrap_or_default();
    format_new_http_block(
        heading,
        &block.method,
        &block.url,
        &headers,
        &block.body,
        &assertions,
    )
}

/// Sanitize raw draft snippets (see [`format_sanitized_draft_snippet`]) before persisting them.
pub fn sanitize_draft_snippets(snippets: &[String]) -> Vec<String> {
    let parsed = parse_document(&snippets.join("\n\n"));
    parsed
        .blocks
        .iter()
        .filter(|block| !block.is_shared)
        .map(|block| {
            let label = block.heading.as_deref().unwrap_or("Untitled Request");
            format_sanitized_draft_snippet(block, label)
        })
        .collect()
}

/// True for a draft nobody has filled in yet (`Ctrl+N` with nothing typed).
pub fn is_blank_draft(block: &RequestBlock) -> bool {
    matches!(block.url.trim(), "" | "http://" | "https://") && block.body.trim().is_empty()
}

/// Append `incoming` drafts, numbering titles that are already taken: requests are identified by
/// their title, so two drafts with the same one would be mixed up.
pub fn merge_drafts(mut existing: Vec<String>, incoming: Vec<String>) -> Vec<String> {
    fn title(snippet: &str) -> Option<&str> {
        snippet.lines().next()?.strip_prefix("###").map(str::trim)
    }
    for snippet in incoming {
        let unique = match title(&snippet) {
            Some(wanted) if existing.iter().any(|d| title(d) == Some(wanted)) => {
                let body = snippet.split_once('\n').map_or("", |(_, rest)| rest);
                (2..)
                    .map(|n| format!("{wanted} ({n})"))
                    .find(|name| !existing.iter().any(|d| title(d) == Some(name)))
                    .map(|name| format!("### {name}\n{body}"))
                    .unwrap_or_default()
            }
            _ => snippet,
        };
        existing.push(unique);
    }
    existing
}

/// Source text of one request block inside a draft document.
pub fn draft_block_source(raw: &str, block: &RequestBlock) -> String {
    let start = block.start_line.saturating_sub(1);
    let len = block.end_line.saturating_sub(start);
    let lines: Vec<&str> = raw.lines().skip(start).take(len).collect();
    lines.join("\n").trim().to_string()
}

/// Persist sanitized scratchpad drafts for `workspace_id`.
/// If `snippets` is empty, removes any stale draft file cleanly.
pub fn save_workspace_drafts(
    paths: &AppPaths,
    workspace_id: &str,
    snippets: &[String],
) -> Result<(), NuntioError> {
    let file = draft_file_for_workspace(paths, workspace_id);
    let non_empty: Vec<&str> = snippets
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.is_empty() {
        if file.exists() {
            let _ = fs::remove_file(&file);
        }
        return Ok(());
    }
    ensure_private_dir(&paths.drafts_dir())?;
    let mut content = non_empty.join("\n\n");
    content.push('\n');
    write_atomic(&file, content.as_bytes())
}

/// Load persisted temporary scratchpad drafts for `workspace_id`, splitting the file back into
/// individual per-request snippets. Returns empty `Vec` if missing or unreadable.
pub fn load_workspace_drafts(paths: &AppPaths, workspace_id: &str) -> Vec<String> {
    let file = draft_file_for_workspace(paths, workspace_id);
    let Ok(raw) = fs::read_to_string(&file) else {
        return Vec::new();
    };
    parse_document(&raw)
        .blocks
        .iter()
        .filter(|block| !block.is_shared)
        .map(|block| draft_block_source(&raw, block))
        .filter(|snippet| !snippet.is_empty())
        .collect()
}

/// Delete any persisted drafts for `workspace_id`.
pub fn clear_workspace_drafts(paths: &AppPaths, workspace_id: &str) -> Result<(), NuntioError> {
    let file = draft_file_for_workspace(paths, workspace_id);
    if file.exists() {
        fs::remove_file(&file).map_err(|e| NuntioError::Io {
            path: file,
            message: format!("failed to clear workspace drafts: {e}"),
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merging_drafts_numbers_titles_that_are_already_taken() {
        let draft = |title: &str, url: &str| format!("### {title}\nGET {url}");
        let merged = merge_drafts(
            vec![draft("Untitled Request", "https://a.test")],
            vec![
                draft("Untitled Request", "https://b.test"),
                draft("Login", "https://c.test"),
                draft("Untitled Request", "https://d.test"),
            ],
        );
        assert_eq!(
            merged,
            [
                draft("Untitled Request", "https://a.test"),
                draft("Untitled Request (2)", "https://b.test"),
                draft("Login", "https://c.test"),
                draft("Untitled Request (3)", "https://d.test"),
            ]
        );
    }

    #[test]
    fn round_trips_drafts_and_redacts_literal_credentials_while_preserving_templates() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(tmp.path());

        let raw = concat!(
            "### Test Auth\n",
            "POST https://api.example.com/items?limit=10&api_key=sk_live_secret123&env={{ENV}}\n",
            "Accept: application/json\n",
            "Authorization: Bearer super_secret_token_999\n",
            "X-Template-Auth: Bearer {{API_TOKEN}}\n",
            "\n",
            "{\"user\":\"alice\",\"password\":\"my_literal_password\",\"token\":\"{{SESSION_TOK}}\"}\n",
        );
        let parsed = parse_document(raw);
        let block = &parsed.blocks[0];

        let snippet = format_sanitized_draft_snippet(block, "Untitled");
        assert!(snippet.contains("POST https://api.example.com/items"));
        assert!(snippet.contains("limit=10"));
        assert!(snippet.contains("env={{ENV}}"));
        assert!(snippet.contains("Accept: application/json"));
        assert!(snippet.contains("Authorization: Bearer {{REDACTED}}"));
        assert!(snippet.contains("X-Template-Auth: Bearer {{API_TOKEN}}"));
        assert!(snippet.contains("\"user\": \"alice\""));
        assert!(snippet.contains("\"password\": \"{{REDACTED}}\""));
        assert!(snippet.contains("\"token\": \"{{SESSION_TOK}}\""));
        assert!(!snippet.contains("sk_live_secret123"));
        assert!(!snippet.contains("super_secret_token_999"));
        assert!(!snippet.contains("my_literal_password"));

        save_workspace_drafts(&paths, "personal:personal", &[snippet]).unwrap();
        let loaded = load_workspace_drafts(&paths, "personal:personal");
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].contains("### Test Auth"));
        assert!(loaded[0].contains("POST https://api.example.com/items"));

        clear_workspace_drafts(&paths, "personal:personal").unwrap();
        assert!(load_workspace_drafts(&paths, "personal:personal").is_empty());
    }
}
