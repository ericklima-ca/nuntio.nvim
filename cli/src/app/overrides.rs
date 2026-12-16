use std::collections::{BTreeMap, BTreeSet};

use crate::document::{HeaderEntry, RequestBlock};

/// A single structured query parameter preserving raw order, duplicate names, empty values,
/// case sensitivity, and `{{var}}` templates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryParamRow {
    pub key: String,
    pub value: String,
    pub has_equals: bool,
    pub enabled: bool,
    pub modified: bool,
}

/// Split a raw URL template into `(base_without_query_or_fragment, query_rows, fragment)`.
/// Does NOT destroy `{{var}}` placeholders, duplicate keys, empty values, or percent-encoding.
pub fn parse_url_query_params(raw_url: &str) -> (String, Vec<QueryParamRow>, Option<String>) {
    let (without_frag, fragment) = match raw_url.split_once('#') {
        Some((before, frag)) => (before, Some(frag.to_string())),
        None => (raw_url, None),
    };
    let (base, query_str) = match without_frag.split_once('?') {
        Some((b, q)) => (b.to_string(), Some(q)),
        None => (without_frag.to_string(), None),
    };

    let mut params = Vec::new();
    if let Some(qs) = query_str
        && !qs.is_empty()
    {
        for seg in qs.split('&') {
            if let Some((k, v)) = seg.split_once('=') {
                params.push(QueryParamRow {
                    key: k.to_string(),
                    value: v.to_string(),
                    has_equals: true,
                    enabled: true,
                    modified: false,
                });
            } else {
                params.push(QueryParamRow {
                    key: seg.to_string(),
                    value: String::new(),
                    has_equals: false,
                    enabled: true,
                    modified: false,
                });
            }
        }
    }

    (base, params, fragment)
}

/// Reassemble a URL template from base + query rows + optional fragment, preserving exact order,
/// duplicates, empty values, and `{{var}}` templates.
pub fn rebuild_url_with_query_params(
    base: &str,
    params: &[QueryParamRow],
    fragment: Option<&str>,
) -> String {
    let mut out = String::from(base);
    let enabled: Vec<&QueryParamRow> = params.iter().filter(|p| p.enabled).collect();
    if !enabled.is_empty() {
        out.push('?');
        for (idx, p) in enabled.iter().enumerate() {
            if idx > 0 {
                out.push('&');
            }
            out.push_str(&p.key);
            if p.has_equals || !p.value.is_empty() {
                out.push('=');
                out.push_str(&p.value);
            }
        }
    }
    if let Some(frag) = fragment {
        out.push('#');
        out.push_str(frag);
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderOverrideRow {
    pub name: String,
    pub value: String,
    pub enabled: bool,
    pub modified: bool,
}

/// Temporary, in-memory request overrides scoped to `(project_id, environment, request_id)`.
///
/// Never modifies `.http` source files on disk unless the user triggers an explicit Save.
/// Records `base_fingerprint` and optional `base_file_hash` so external edits to the source
/// file are detected as stale / conflicting before applying or saving.
#[derive(Debug, Clone)]
pub struct RequestOverride {
    pub base_fingerprint: String,
    pub base_file_hash: Option<String>,
    pub name_override: Option<String>,
    pub method_override: Option<String>,
    pub url_override: Option<String>,
    pub query_params: Option<Vec<QueryParamRow>>,
    pub header_overrides: BTreeMap<String, Option<String>>,
    pub disabled_headers: BTreeSet<String>,
    pub added_headers: Vec<(String, String)>,
    pub body_override: Option<String>,
    pub assertions_override: Option<Vec<String>>,
    pub variable_overrides: BTreeMap<String, String>,
}

impl RequestOverride {
    pub fn new(base_fingerprint: String) -> Self {
        Self {
            base_fingerprint,
            base_file_hash: None,
            name_override: None,
            method_override: None,
            url_override: None,
            query_params: None,
            header_overrides: BTreeMap::new(),
            disabled_headers: BTreeSet::new(),
            added_headers: Vec::new(),
            body_override: None,
            assertions_override: None,
            variable_overrides: BTreeMap::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.name_override.is_none()
            && self.method_override.is_none()
            && self.url_override.is_none()
            && self.query_params.is_none()
            && self.header_overrides.is_empty()
            && self.disabled_headers.is_empty()
            && self.added_headers.is_empty()
            && self.body_override.is_none()
            && self.assertions_override.is_none()
            && self.variable_overrides.is_empty()
    }

    pub fn is_stale(&self, current_fingerprint: &str) -> bool {
        self.base_fingerprint != current_fingerprint
    }

    pub fn override_count(&self) -> usize {
        let mut n = 0;
        if self.name_override.is_some() {
            n += 1;
        }
        if self.method_override.is_some() {
            n += 1;
        }
        if self.url_override.is_some() {
            n += 1;
        }
        if let Some(qp) = &self.query_params {
            n += qp
                .iter()
                .filter(|p| p.modified || !p.enabled)
                .count()
                .max(1);
        }
        n += self.header_overrides.len();
        n += self.disabled_headers.len();
        n += self.added_headers.len();
        if self.body_override.is_some() {
            n += 1;
        }
        if self.assertions_override.is_some() {
            n += 1;
        }
        n += self.variable_overrides.len();
        n
    }
}

/// Store of temporary overrides keyed by `(project_id, environment, request_id)`.
#[derive(Debug, Clone, Default)]
pub struct RequestOverrideStore {
    entries: BTreeMap<(String, String, String), RequestOverride>,
}

/// Environment under which edits to `[Scratchpad]` drafts are stored.
const ALL_ENVIRONMENTS: &str = "";

/// Edits are kept per environment, except for drafts: a draft has no saved source to fall back to,
/// so hiding its edits after an environment change would leave a blank request.
fn override_key(project_id: &str, env: &str, request_id: &str) -> (String, String, String) {
    let is_draft = request_id.starts_with(&format!("{project_id}::[Scratchpad]::"));
    let env = if is_draft { ALL_ENVIRONMENTS } else { env };
    (
        project_id.to_string(),
        env.to_string(),
        request_id.to_string(),
    )
}

impl RequestOverrideStore {
    pub fn get(&self, project_id: &str, env: &str, request_id: &str) -> Option<&RequestOverride> {
        self.entries.get(&override_key(project_id, env, request_id))
    }

    pub fn get_or_create_mut(
        &mut self,
        project_id: &str,
        env: &str,
        request_id: &str,
        fingerprint: &str,
    ) -> &mut RequestOverride {
        self.entries
            .entry(override_key(project_id, env, request_id))
            .or_insert_with(|| RequestOverride::new(fingerprint.to_string()))
    }

    pub fn reset_request(&mut self, project_id: &str, env: &str, request_id: &str) -> bool {
        self.entries
            .remove(&override_key(project_id, env, request_id))
            .is_some()
    }

    /// Number of saved requests with edits, in any project. Edits made to one request in several
    /// environments count once. Drafts are not included.
    pub fn edited_saved_requests(&self) -> usize {
        self.entries
            .iter()
            .filter(|((_, env, _), ov)| env != ALL_ENVIRONMENTS && !ov.is_empty())
            .map(|((project_id, _, request_id), _)| (project_id, request_id))
            .collect::<BTreeSet<_>>()
            .len()
    }

    /// Forget the overrides of every request in one document, in all environments.
    pub fn forget_document(&mut self, project_id: &str, rel_path: &str) {
        let prefix = format!("{project_id}::{rel_path}::");
        self.entries
            .retain(|(p, _, r), _| !(p == project_id && r.starts_with(&prefix)));
    }

    /// Forget the overrides of every request in a project, in all environments.
    pub fn forget_project(&mut self, project_id: &str) {
        self.entries.retain(|(p, _, _), _| p != project_id);
    }

    pub fn cleanup_empty(&mut self, project_id: &str, env: &str, request_id: &str) {
        let key = override_key(project_id, env, request_id);
        if self
            .entries
            .get(&key)
            .is_some_and(RequestOverride::is_empty)
        {
            self.entries.remove(&key);
        }
    }

    pub fn clear_scope(&mut self, project_id: &str, env: &str) {
        self.entries
            .retain(|(p, e, _), _| !(p == project_id && (e == env || e == ALL_ENVIRONMENTS)));
    }
}

/// Produce an effective cloned `RequestBlock` with temporary overrides applied.
/// Original source `RequestBlock` and `.http` file remain untouched.
pub fn apply_overrides_to_block(
    block: &RequestBlock,
    overrides: Option<&RequestOverride>,
) -> RequestBlock {
    let mut effective = block.clone();
    let Some(ov) = overrides else {
        return effective;
    };

    if let Some(name) = &ov.name_override {
        effective.name = Some(name.clone());
        effective.heading = Some(name.clone());
    }
    if let Some(method) = &ov.method_override {
        effective.method = method.clone();
        if method.eq_ignore_ascii_case("GRPC") {
            effective.protocol = crate::protocol::Protocol::Grpc;
        } else {
            effective.protocol = crate::protocol::Protocol::Http;
        }
    }

    if let Some(url) = &ov.url_override {
        effective.url = url.clone();
    } else if let Some(params) = &ov.query_params {
        let (base, _, frag) = parse_url_query_params(&effective.url);
        effective.url = rebuild_url_with_query_params(&base, params, frag.as_deref());
    }

    // Apply header overrides (case-insensitive match by lowercased key)
    if !ov.header_overrides.is_empty() {
        effective.headers.retain(|h| {
            let key = h.name.to_ascii_lowercase();
            !matches!(ov.header_overrides.get(&key), Some(None))
        });
        for (lower_key, val_opt) in &ov.header_overrides {
            if let Some(new_val) = val_opt {
                if let Some(existing) = effective
                    .headers
                    .iter_mut()
                    .find(|h| h.name.eq_ignore_ascii_case(lower_key))
                {
                    existing.value = new_val.clone();
                } else {
                    effective.headers.push(HeaderEntry {
                        name: lower_key.clone(),
                        value: new_val.clone(),
                        line: block.icon_line,
                    });
                }
            }
        }
    }

    for (name, value) in &ov.added_headers {
        if let Some(existing) = effective
            .headers
            .iter_mut()
            .find(|h| h.name.eq_ignore_ascii_case(name))
        {
            existing.name = name.clone();
            existing.value = value.clone();
        } else {
            effective.headers.push(HeaderEntry {
                name: name.clone(),
                value: value.clone(),
                line: block.icon_line,
            });
        }
    }

    if !ov.disabled_headers.is_empty() {
        effective
            .headers
            .retain(|h| !ov.disabled_headers.contains(&h.name.to_ascii_lowercase()));
    }

    if let Some(body) = &ov.body_override {
        effective.body = body.clone();
        effective.body_lines = body
            .lines()
            .enumerate()
            .map(|(i, l)| crate::document::BodyLine {
                line: block.icon_line + i + 1,
                text: l.to_string(),
            })
            .collect();
        let trimmed = body.trim();
        if !trimmed.is_empty() && !trimmed.contains('\n') {
            if let Some(rest) = trimmed.strip_prefix("<@")
                && !rest.trim().is_empty()
            {
                effective.body_file = Some(crate::document::BodyFileSpec {
                    raw: true,
                    path: rest.trim().to_string(),
                    line: block.icon_line,
                });
            } else if let Some(rest) = trimmed.strip_prefix('<')
                && !rest.trim().is_empty()
                && !rest.starts_with('<')
                && !trimmed.ends_with('>')
            {
                effective.body_file = Some(crate::document::BodyFileSpec {
                    raw: false,
                    path: rest.trim().to_string(),
                    line: block.icon_line,
                });
            } else {
                effective.body_file = None;
            }
        } else {
            effective.body_file = None;
        }
    }

    if let Some(assertions) = &ov.assertions_override {
        let entries: Vec<crate::document::MetadataEntry> = assertions
            .iter()
            .filter(|a| !a.trim().is_empty())
            .map(|a| crate::document::MetadataEntry {
                value: a.trim().to_string(),
                line: block.icon_line,
            })
            .collect();
        if entries.is_empty() {
            effective.metadata.remove("assert");
        } else {
            effective.metadata.insert("assert".to_string(), entries);
        }
    }

    for (k, v) in &ov.variable_overrides {
        effective.variables.push(crate::document::VariableEntry {
            name: k.clone(),
            value: v.clone(),
            line: block.icon_line,
        });
    }

    effective
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::parse_document;

    #[test]
    fn preserves_duplicate_empty_encoded_and_templated_query_params() {
        let raw =
            "https://api.example.com/search?tag=rust&tag=tui&empty=&flag&q={{term}}&name=a%20b#top";
        let (base, mut params, frag) = parse_url_query_params(raw);
        assert_eq!(base, "https://api.example.com/search");
        assert_eq!(frag.as_deref(), Some("top"));
        assert_eq!(params.len(), 6);
        assert_eq!(params[0].key, "tag");
        assert_eq!(params[1].key, "tag");
        assert_eq!(params[2].key, "empty");
        assert!(params[2].has_equals);
        assert_eq!(params[3].key, "flag");
        assert!(!params[3].has_equals);
        assert_eq!(params[4].value, "{{term}}");

        // Round-trip identical without unintended re-encoding
        assert_eq!(
            rebuild_url_with_query_params(&base, &params, frag.as_deref()),
            raw
        );

        // Modify second `tag` param and disable `flag`
        params[1].value = "cli".into();
        params[1].modified = true;
        params[3].enabled = false;
        assert_eq!(
            rebuild_url_with_query_params(&base, &params, frag.as_deref()),
            "https://api.example.com/search?tag=rust&tag=cli&empty=&q={{term}}&name=a%20b#top"
        );
    }

    #[test]
    fn applies_temporary_overrides_and_detects_staleness() {
        let doc = parse_document(
            "GET https://api.example.com/items?page=1\nAccept: application/json\nX-Debug: false\n",
        );
        let block = &doc.blocks[0];

        let mut ov = RequestOverride::new("fp-v1".into());
        let (_, mut qp, _) = parse_url_query_params(&block.url);
        qp[0].value = "2".into();
        qp[0].modified = true;
        ov.query_params = Some(qp);
        ov.header_overrides
            .insert("x-debug".into(), Some("true".into()));
        ov.added_headers.push(("X-Custom".into(), "42".into()));

        assert!(!ov.is_stale("fp-v1"));
        assert!(ov.is_stale("fp-v2"));

        let eff = apply_overrides_to_block(block, Some(&ov));
        assert_eq!(eff.url, "https://api.example.com/items?page=2");
        assert_eq!(eff.header("X-Debug"), Some("true"));
        assert_eq!(eff.header("X-Custom"), Some("42"));
        // Original block untouched
        assert_eq!(block.url, "https://api.example.com/items?page=1");
    }
}
