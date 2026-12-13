use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::app::workspace::compute_request_fingerprint;
use crate::document::{ParsedDocument, RequestBlock};
use crate::error::NuntioError;
use crate::index::{NameResolution, RequestIndex};
use crate::jsonpath::extract_value;
use crate::protocol::{Protocol, ResponseStatus};
use crate::redact::is_sensitive_name;
use crate::resolver::merge_variables;
use crate::transport::ResponseHeader;
use crate::vars::parse_request_reference;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCookie {
    pub name: String,
    pub value: String,
    pub attrs: BTreeMap<String, String>,
}

/// Strictly semantic key identifying a single request declaration revision within a document.
/// Changes whenever block index or semantic template fingerprint changes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemanticRequestKey {
    pub source_path: PathBuf,
    pub block_index: usize,
    pub fingerprint: String,
}

impl SemanticRequestKey {
    pub fn from_doc(doc: &ParsedDocument, block_index: usize, source_path: &Path) -> Self {
        let canonical = fs::canonicalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());
        let block = &doc.blocks[block_index];
        let fingerprint = compute_request_fingerprint(block, doc.shared_block());
        Self {
            source_path: canonical,
            block_index,
            fingerprint,
        }
    }
}

/// Completed, eligible in-session execution snapshot stored for request chaining.
/// Cancelled, errored, interrupted, or cross-session SQLite records are never inserted here.
#[derive(Debug, Clone)]
pub struct ChainRecord {
    pub request_method: String,
    pub request_url: String,
    pub request_headers: Vec<(String, String)>,
    pub request_body: Vec<u8>,
    pub status: ResponseStatus,
    pub response_headers: Vec<ResponseHeader>,
    pub response_trailers: Vec<ResponseHeader>,
    pub response_body: Vec<u8>,
    pub response_json: Option<Value>,
    pub cookies: BTreeMap<String, ParsedCookie>,
}

impl ChainRecord {
    pub fn from_completed(
        request_method: String,
        request_url: String,
        request_headers: Vec<(String, String)>,
        request_body: Vec<u8>,
        status: ResponseStatus,
        response_headers: Vec<ResponseHeader>,
        response_body: Vec<u8>,
    ) -> Self {
        Self::from_completed_with_trailers(
            request_method,
            request_url,
            request_headers,
            request_body,
            status,
            response_headers,
            Vec::new(),
            response_body,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_completed_with_trailers(
        request_method: String,
        request_url: String,
        request_headers: Vec<(String, String)>,
        request_body: Vec<u8>,
        status: ResponseStatus,
        response_headers: Vec<ResponseHeader>,
        response_trailers: Vec<ResponseHeader>,
        response_body: Vec<u8>,
    ) -> Self {
        let response_json = std::str::from_utf8(&response_body)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());
        let cookies = parse_set_cookie_headers(&response_headers);
        Self {
            request_method,
            request_url,
            request_headers,
            request_body,
            status,
            response_headers,
            response_trailers,
            response_body,
            response_json,
            cookies,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportedVar {
    pub name: String,
    pub value: String,
    pub producer_name: Option<String>,
    pub kind: &'static str,
    pub path: String,
    pub sensitive: bool,
}

/// In-session store of eligible completed responses and exported variables (`# @env-json-key`, `# @env-header-key`).
#[derive(Debug, Clone, Default)]
pub struct ChainStore {
    records: BTreeMap<SemanticRequestKey, ChainRecord>,
    exported_vars: BTreeMap<String, ExportedVar>,
}

impl ChainStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_eligible(&mut self, key: SemanticRequestKey, record: ChainRecord) {
        self.records.insert(key, record);
    }

    pub fn lookup_eligible(&self, key: &SemanticRequestKey) -> Option<&ChainRecord> {
        self.records.get(key)
    }

    pub fn set_exported(&mut self, var: ExportedVar) {
        self.exported_vars.insert(var.name.clone(), var);
    }

    pub fn exported_vars(&self) -> &BTreeMap<String, ExportedVar> {
        &self.exported_vars
    }

    pub fn exported_var_values(&self) -> BTreeMap<String, Value> {
        self.exported_vars
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.value.clone())))
            .collect()
    }

    pub fn clear(&mut self) {
        self.records.clear();
        self.exported_vars.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainResolveError {
    UndefinedRequest(String),
    AmbiguousRequest { name: String, lines: Vec<usize> },
    PrerequisiteNotExecuted(String),
    MissingField { expression: String, detail: String },
}

fn parse_set_cookie_headers(headers: &[ResponseHeader]) -> BTreeMap<String, ParsedCookie> {
    let mut cookies = BTreeMap::new();
    for h in headers {
        if !h.name.eq_ignore_ascii_case("set-cookie") {
            continue;
        }
        let raw = String::from_utf8_lossy(&h.value);
        let mut parts = raw.split(';');
        let Some(first) = parts.next() else {
            continue;
        };
        let Some((name, val)) = first.split_once('=') else {
            continue;
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            continue;
        }
        let mut attrs = BTreeMap::new();
        for attr in parts {
            let trimmed = attr.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((ak, av)) = trimmed.split_once('=') {
                attrs.insert(ak.trim().to_ascii_lowercase(), av.trim().to_string());
            } else {
                attrs.insert(trimmed.to_ascii_lowercase(), "true".to_string());
            }
        }
        cookies.insert(
            name.clone(),
            ParsedCookie {
                name,
                value: val.trim().to_string(),
                attrs,
            },
        );
    }
    cookies
}

fn strip_header_selector(target: &str) -> String {
    let rest = target
        .strip_prefix("headers.")
        .or_else(|| target.strip_prefix("headers"))
        .unwrap_or(target)
        .trim();
    if let Some(inner) = rest
        .strip_prefix("['")
        .and_then(|s| s.strip_suffix("']"))
        .or_else(|| rest.strip_prefix("[\"").and_then(|s| s.strip_suffix("\"]")))
    {
        inner.to_string()
    } else {
        rest.to_string()
    }
}

/// Resolve a request chaining expression like `login.response.body.$.token` or `login.request.url`
/// strictly against an eligible completed in-session response in `chain_store`.
pub fn resolve_chain_expression(
    expr: &str,
    doc: &ParsedDocument,
    source_path: &Path,
    chain_store: &ChainStore,
) -> Result<String, ChainResolveError> {
    let trimmed = expr.trim();
    let Some((req_name, part)) = parse_request_reference(trimmed) else {
        return Err(ChainResolveError::MissingField {
            expression: trimmed.to_string(),
            detail: "not a valid request/response chaining expression".to_string(),
        });
    };

    let prefix = format!("{req_name}.{part}.");
    let target = trimmed.strip_prefix(&prefix).unwrap_or("");

    let index = RequestIndex::build(doc);
    let cand = match index.resolve(&req_name) {
        NameResolution::Resolved(c) => c,
        NameResolution::Undefined => return Err(ChainResolveError::UndefinedRequest(req_name)),
        NameResolution::Ambiguous(mut cands) => {
            cands.sort_by_key(|c| c.line);
            return Err(ChainResolveError::AmbiguousRequest {
                name: req_name,
                lines: cands.into_iter().map(|c| c.line).collect(),
            });
        }
    };

    let key = SemanticRequestKey::from_doc(doc, cand.block_index, source_path);
    let Some(record) = chain_store.lookup_eligible(&key) else {
        return Err(ChainResolveError::PrerequisiteNotExecuted(req_name));
    };

    if part == "request" {
        return match target {
            "url" => Ok(record.request_url.clone()),
            "method" => Ok(record.request_method.clone()),
            "body" => Ok(String::from_utf8_lossy(&record.request_body).into_owned()),
            t if t.starts_with("headers") => {
                let hname = strip_header_selector(t);
                record
                    .request_headers
                    .iter()
                    .rev()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&hname))
                    .map(|(_, v)| v.clone())
                    .ok_or_else(|| ChainResolveError::MissingField {
                        expression: trimmed.to_string(),
                        detail: format!("request header '{hname}' not found on '{req_name}'"),
                    })
            }
            _ => Err(ChainResolveError::MissingField {
                expression: trimmed.to_string(),
                detail: format!("unsupported request property '{target}'"),
            }),
        };
    }

    // part == "response"
    if target == "status" {
        return Ok(match record.status {
            ResponseStatus::Http(code) => code.to_string(),
            ResponseStatus::Grpc(code) => code.canonical_name().to_string(),
        });
    }

    if target.starts_with("body") {
        let path_part = target
            .strip_prefix("body.")
            .or_else(|| target.strip_prefix("body"))
            .unwrap_or("")
            .trim();
        if path_part.is_empty() || path_part == "*" {
            return Ok(String::from_utf8_lossy(&record.response_body).into_owned());
        }
        let json_path = if path_part.starts_with('$') {
            path_part.to_string()
        } else {
            format!("$.{path_part}")
        };
        let Some(json) = &record.response_json else {
            return Err(ChainResolveError::MissingField {
                expression: trimmed.to_string(),
                detail: format!("response body of '{req_name}' is not valid JSON"),
            });
        };
        let Some(val) = extract_value(json, &json_path) else {
            return Err(ChainResolveError::MissingField {
                expression: trimmed.to_string(),
                detail: format!("JSONPath '{json_path}' matched nothing on '{req_name}'"),
            });
        };
        return Ok(json_value_to_chain_string(&val));
    }

    if target.starts_with("headers") {
        let hname = strip_header_selector(target);
        match record.status.protocol() {
            Protocol::Http => {
                let values: Vec<String> = record
                    .response_headers
                    .iter()
                    .filter(|h| h.name.eq_ignore_ascii_case(&hname))
                    .map(|h| String::from_utf8_lossy(&h.value).into_owned())
                    .collect();
                if values.is_empty() {
                    return Err(ChainResolveError::MissingField {
                        expression: trimmed.to_string(),
                        detail: format!("response header '{hname}' not found on '{req_name}'"),
                    });
                }
                return Ok(values.join(", "));
            }
            Protocol::Grpc => {
                if let Some(found) = record
                    .response_trailers
                    .iter()
                    .rev()
                    .chain(record.response_headers.iter().rev())
                    .find(|h| h.name.eq_ignore_ascii_case(&hname))
                {
                    return Ok(found.canonical_text());
                }
                return Err(ChainResolveError::MissingField {
                    expression: trimmed.to_string(),
                    detail: format!("response metadata '{hname}' not found on '{req_name}'"),
                });
            }
        }
    }

    if let Some(cookie_rest) = target.strip_prefix("cookies.") {
        let (cookie_name, field) = match cookie_rest.split_once('.') {
            Some((n, f)) => (n, f),
            None => (cookie_rest, "value"),
        };
        let Some(cookie) = record.cookies.get(cookie_name) else {
            return Err(ChainResolveError::MissingField {
                expression: trimmed.to_string(),
                detail: format!("cookie '{cookie_name}' not found on '{req_name}'"),
            });
        };
        if field.is_empty() || field == "value" {
            return Ok(cookie.value.clone());
        }
        return cookie
            .attrs
            .get(&field.to_ascii_lowercase())
            .cloned()
            .ok_or_else(|| ChainResolveError::MissingField {
                expression: trimmed.to_string(),
                detail: format!("cookie attribute '{field}' not found on '{cookie_name}'"),
            });
    }

    Err(ChainResolveError::MissingField {
        expression: trimmed.to_string(),
        detail: format!("unsupported response property '{target}'"),
    })
}

fn json_value_to_chain_string(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct ExportSpec {
    pub var_name: String,
    pub path: String,
    pub is_json: bool,
    pub line: usize,
}

/// Parse `# @env-json-key <VAR> [=] <JSONPATH>` and `# @env-header-key <VAR> [=] <HEADER>` directives.
pub fn parse_export_directives(block: &RequestBlock) -> Vec<ExportSpec> {
    let mut specs = Vec::new();
    for (meta_key, is_json) in [("env-json-key", true), ("env-header-key", false)] {
        if let Some(entries) = block.metadata.get(meta_key) {
            for entry in entries {
                if let Some((var_name, path)) = parse_export_entry(&entry.value) {
                    specs.push(ExportSpec {
                        var_name,
                        path,
                        is_json,
                        line: entry.line,
                    });
                }
            }
        }
    }
    specs
}

fn parse_export_entry(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let mut end = 0;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
    {
        end += 1;
    }
    if end == 0 {
        return None;
    }
    let var_name = trimmed[..end].to_string();
    let mut rest = trimmed[end..].trim();
    if let Some(after_eq) = rest.strip_prefix('=') {
        rest = after_eq.trim();
    }
    if rest.is_empty() {
        return None;
    }
    Some((var_name, rest.to_string()))
}

/// Extract `# @env-json-key` and `# @env-header-key` values from a completed response.
pub fn extract_exported_variables(
    doc: &ParsedDocument,
    block: &RequestBlock,
    record: &ChainRecord,
) -> Vec<ExportedVar> {
    let mut specs = Vec::new();
    if let Some(shared) = doc.shared_block() {
        specs.extend(parse_export_directives(shared));
    }
    specs.extend(parse_export_directives(block));

    let mut extracted = Vec::new();
    for spec in specs {
        if spec.is_json {
            let path = if spec.path.starts_with('$') {
                spec.path.clone()
            } else {
                format!("$.{}", spec.path)
            };
            if let Some(json) = &record.response_json
                && let Some(val) = extract_value(json, &path)
            {
                let str_val = json_value_to_chain_string(&val);
                let sensitive = is_sensitive_name(&spec.var_name);
                extracted.push(ExportedVar {
                    name: spec.var_name,
                    value: str_val,
                    producer_name: block.name.clone(),
                    kind: "json",
                    path,
                    sensitive,
                });
            }
        } else {
            let val_opt = match record.status.protocol() {
                Protocol::Http => {
                    let vals: Vec<String> = record
                        .response_headers
                        .iter()
                        .filter(|h| h.name.eq_ignore_ascii_case(&spec.path))
                        .map(|h| String::from_utf8_lossy(&h.value).into_owned())
                        .collect();
                    if vals.is_empty() {
                        None
                    } else {
                        Some(vals.join(", "))
                    }
                }
                Protocol::Grpc => record
                    .response_trailers
                    .iter()
                    .rev()
                    .chain(record.response_headers.iter().rev())
                    .find(|h| h.name.eq_ignore_ascii_case(&spec.path))
                    .map(ResponseHeader::canonical_text),
            };
            if let Some(val) = val_opt {
                let sensitive = is_sensitive_name(&spec.var_name) || is_sensitive_name(&spec.path);
                extracted.push(ExportedVar {
                    name: spec.var_name,
                    value: val,
                    producer_name: block.name.clone(),
                    kind: "header",
                    path: spec.path,
                    sensitive,
                });
            }
        }
    }
    extracted
}

fn collect_block_texts(block: &RequestBlock, base_dir: &Path) -> Vec<String> {
    let mut texts = vec![block.url.clone(), block.body.clone()];
    for h in &block.headers {
        texts.push(h.name.clone());
        texts.push(h.value.clone());
    }
    for v in &block.variables {
        texts.push(v.value.clone());
    }
    for entries in block.metadata.values() {
        for e in entries {
            texts.push(e.value.clone());
        }
    }
    if let Some(bf) = &block.body_file
        && !bf.raw
    {
        let p = resolve_rel_path(base_dir, &bf.path);
        if let Ok(content) = fs::read_to_string(p) {
            texts.push(content);
        }
    }
    for bl in &block.body_lines {
        let trimmed = bl.text.trim();
        if let Some(rest) = trimmed.strip_prefix('<')
            && !rest.starts_with('@')
            && rest.starts_with(|c: char| c.is_ascii_whitespace())
        {
            let target = rest.trim();
            if !target.is_empty() {
                let p = resolve_rel_path(base_dir, target);
                if let Ok(content) = fs::read_to_string(p) {
                    texts.push(content);
                }
            }
        }
    }
    texts
}

pub fn resolve_rel_path(base_dir: &Path, raw_path: &str) -> PathBuf {
    let p = PathBuf::from(raw_path.trim());
    if p.is_absolute() { p } else { base_dir.join(p) }
}

fn extract_placeholders(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = 0;
    while let Some(rel_start) = text[cursor..].find("{{") {
        let after = cursor + rel_start + 2;
        let Some(rel_end) = text[after..].find("}}") else {
            break;
        };
        let expr = text[after..after + rel_end].trim();
        if !expr.is_empty() {
            out.push(expr.to_string());
        }
        cursor = after + rel_end + 2;
    }
    out
}

/// Build map of exported variable name -> list of producing block indices in `doc`.
fn build_export_producer_map(doc: &ParsedDocument) -> BTreeMap<String, Vec<usize>> {
    let mut map: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, block) in doc.blocks.iter().enumerate() {
        if !block.is_executable() {
            continue;
        }
        for spec in parse_export_directives(block) {
            map.entry(spec.var_name).or_default().push(idx);
        }
    }
    map
}

/// Validate the complete transitive dependency graph for `target_block_index` and return
/// the topological order of prerequisite `block_index`es that do NOT yet have an eligible
/// response in `chain_store`.
///
/// Rejects undefined references, ambiguous names/headings, and cycles BEFORE sending any HTTP call.
pub fn resolve_dependency_order(
    doc: &ParsedDocument,
    target_block_index: usize,
    source_path: &Path,
    env_vars: &BTreeMap<String, Value>,
    chain_store: &ChainStore,
) -> Result<Vec<usize>, NuntioError> {
    let base_dir = source_path.parent().unwrap_or_else(|| Path::new("."));
    let index = RequestIndex::build(doc);
    let shared_block = doc.shared_block();
    let producer_map = build_export_producer_map(doc);

    let mut order: Vec<usize> = Vec::new();
    let mut in_order: BTreeSet<usize> = BTreeSet::new();
    let mut visiting: BTreeSet<usize> = BTreeSet::new();
    let mut visited: BTreeSet<usize> = BTreeSet::new();

    #[allow(clippy::too_many_arguments)]
    fn dfs(
        block_idx: usize,
        target_block_index: usize,
        doc: &ParsedDocument,
        shared_block: Option<&RequestBlock>,
        source_path: &Path,
        base_dir: &Path,
        index: &RequestIndex,
        producer_map: &BTreeMap<String, Vec<usize>>,
        env_vars: &BTreeMap<String, Value>,
        chain_store: &ChainStore,
        visiting: &mut BTreeSet<usize>,
        visited: &mut BTreeSet<usize>,
        in_order: &mut BTreeSet<usize>,
        order: &mut Vec<usize>,
    ) -> Result<(), NuntioError> {
        if visiting.contains(&block_idx) {
            let block = &doc.blocks[block_idx];
            let label = block
                .name
                .clone()
                .unwrap_or_else(|| format!("line {}", block.display_line()));
            return Err(NuntioError::Resolution {
                path: source_path.to_path_buf(),
                line: Some(block.display_line()),
                field: "request chain".to_string(),
                detail: format!("circular dependency detected involving '{label}'"),
            });
        }
        if visited.contains(&block_idx) {
            return Ok(());
        }
        visiting.insert(block_idx);

        let block = &doc.blocks[block_idx];
        let in_file_vars = merge_variables(doc, shared_block, block);

        let mut texts = collect_block_texts(block, base_dir);
        if let Some(shared) = shared_block
            && !std::ptr::eq(shared, block)
        {
            texts.extend(collect_block_texts(shared, base_dir));
        }

        // Recursively collect direct request refs and exported-var producers (including through indirect vars)
        let mut direct_ref_names: Vec<String> = Vec::new();
        let mut direct_ref_seen: BTreeSet<String> = BTreeSet::new();
        let mut exported_dep_blocks: Vec<usize> = Vec::new();

        fn scan_text(
            text: &str,
            in_file_vars: &BTreeMap<String, String>,
            env_vars: &BTreeMap<String, Value>,
            chain_store: &ChainStore,
            producer_map: &BTreeMap<String, Vec<usize>>,
            current_block_idx: usize,
            resolving: &mut BTreeSet<String>,
            depth: usize,
            direct_ref_names: &mut Vec<String>,
            direct_ref_seen: &mut BTreeSet<String>,
            exported_dep_blocks: &mut Vec<usize>,
        ) {
            if depth > 12 {
                return;
            }
            for expr in extract_placeholders(text) {
                if let Some((req_name, _)) = parse_request_reference(&expr) {
                    if direct_ref_seen.insert(req_name.clone()) {
                        direct_ref_names.push(req_name);
                    }
                    continue;
                }
                if expr.starts_with('$') {
                    continue;
                }
                // Check if plain variable resolves to another template string
                if !resolving.contains(&expr) {
                    if let Some(val) = in_file_vars.get(&expr) {
                        resolving.insert(expr.clone());
                        scan_text(
                            val,
                            in_file_vars,
                            env_vars,
                            chain_store,
                            producer_map,
                            current_block_idx,
                            resolving,
                            depth + 1,
                            direct_ref_names,
                            direct_ref_seen,
                            exported_dep_blocks,
                        );
                        resolving.remove(&expr);
                        continue;
                    }
                    if let Some(Value::String(s)) = env_vars.get(&expr) {
                        resolving.insert(expr.clone());
                        scan_text(
                            s,
                            in_file_vars,
                            env_vars,
                            chain_store,
                            producer_map,
                            current_block_idx,
                            resolving,
                            depth + 1,
                            direct_ref_names,
                            direct_ref_seen,
                            exported_dep_blocks,
                        );
                        resolving.remove(&expr);
                        continue;
                    }
                    if !env_vars.contains_key(&expr)
                        && !chain_store.exported_vars().contains_key(&expr)
                        && let Some(producers) = producer_map.get(&expr)
                        && producers.len() == 1
                        && producers[0] != current_block_idx
                        && !exported_dep_blocks.contains(&producers[0])
                    {
                        exported_dep_blocks.push(producers[0]);
                    }
                }
            }
        }

        let mut resolving = BTreeSet::new();
        for t in &texts {
            scan_text(
                t,
                &in_file_vars,
                env_vars,
                chain_store,
                producer_map,
                block_idx,
                &mut resolving,
                0,
                &mut direct_ref_names,
                &mut direct_ref_seen,
                &mut exported_dep_blocks,
            );
        }

        // Visit explicit request reference dependencies
        for req_name in direct_ref_names {
            let dep_idx = match index.resolve(&req_name) {
                NameResolution::Resolved(cand) => cand.block_index,
                NameResolution::Undefined => {
                    return Err(NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(block.display_line()),
                        field: "request chain".to_string(),
                        detail: format!(
                            "undefined request reference '{req_name}': no matching request declaration exists in this document"
                        ),
                    });
                }
                NameResolution::Ambiguous(mut cands) => {
                    cands.sort_by_key(|c| c.line);
                    let lines = cands
                        .iter()
                        .map(|c| c.line.to_string())
                        .collect::<Vec<_>>()
                        .join(" and ");
                    return Err(NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(block.display_line()),
                        field: "request chain".to_string(),
                        detail: format!(
                            "ambiguous request reference '{req_name}': declared at lines {lines}"
                        ),
                    });
                }
            };

            dfs(
                dep_idx,
                target_block_index,
                doc,
                shared_block,
                source_path,
                base_dir,
                index,
                producer_map,
                env_vars,
                chain_store,
                visiting,
                visited,
                in_order,
                order,
            )?;

            let key = SemanticRequestKey::from_doc(doc, dep_idx, source_path);
            if dep_idx != target_block_index
                && chain_store.lookup_eligible(&key).is_none()
                && in_order.insert(dep_idx)
            {
                order.push(dep_idx);
            }
        }

        // Visit exported-variable producer dependencies (# @env-json-key / # @env-header-key)
        for prod_idx in exported_dep_blocks {
            dfs(
                prod_idx,
                target_block_index,
                doc,
                shared_block,
                source_path,
                base_dir,
                index,
                producer_map,
                env_vars,
                chain_store,
                visiting,
                visited,
                in_order,
                order,
            )?;

            let key = SemanticRequestKey::from_doc(doc, prod_idx, source_path);
            if prod_idx != target_block_index
                && chain_store.lookup_eligible(&key).is_none()
                && in_order.insert(prod_idx)
            {
                order.push(prod_idx);
            }
        }

        visiting.remove(&block_idx);
        visited.insert(block_idx);
        Ok(())
    }

    dfs(
        target_block_index,
        target_block_index,
        doc,
        shared_block,
        source_path,
        base_dir,
        &index,
        &producer_map,
        env_vars,
        chain_store,
        &mut visiting,
        &mut visited,
        &mut in_order,
        &mut order,
    )?;

    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::parse_document;

    #[test]
    fn resolves_dependency_order_and_rejects_cycles_and_ambiguity() {
        let content = r#"
### Step 1
# @name auth
POST https://example.com/login

### Step 2
# @name token_exchange
POST https://example.com/exchange
Authorization: Bearer {{auth.response.body.$.token}}

### Step 3
# @name profile
GET https://example.com/profile
Authorization: Bearer {{token_exchange.response.body.$.access}}
"#;
        let doc = parse_document(content);
        let store = ChainStore::new();
        let path = PathBuf::from("chain.http");
        let order = resolve_dependency_order(&doc, 2, &path, &BTreeMap::new(), &store).unwrap();
        assert_eq!(order, vec![0, 1]);

        // Cycle detection
        let cycle_doc = parse_document(
            "### A\n# @name a\nGET https://example.com/{{b.response.body.$.x}}\n\n### B\n# @name b\nGET https://example.com/{{a.response.body.$.y}}\n",
        );
        let err =
            resolve_dependency_order(&cycle_doc, 0, &path, &BTreeMap::new(), &store).unwrap_err();
        assert!(err.to_string().contains("circular dependency"));

        // Ambiguous reference detection
        let ambig_doc = parse_document(
            "### One\n# @name dup\nGET https://example.com/1\n\n### Two\n# @name dup\nGET https://example.com/2\n\n### Target\nGET https://example.com/{{dup.response.body.$.id}}\n",
        );
        let err2 =
            resolve_dependency_order(&ambig_doc, 2, &path, &BTreeMap::new(), &store).unwrap_err();
        assert!(err2.to_string().contains("ambiguous request reference"));
    }

    #[test]
    fn extracts_chain_values_cookies_and_exported_vars() {
        let doc = parse_document(
            "### Login\n# @name login\n# @env-json-key session_tok = $.data.token\n# @env-header-key srv = Server\nPOST https://example.com/login\n",
        );
        let path = PathBuf::from("auth.http");
        let key = SemanticRequestKey::from_doc(&doc, 0, &path);
        let record = ChainRecord::from_completed(
            "POST".into(),
            "https://example.com/login".into(),
            vec![("X-Req".into(), "42".into())],
            b"{}".to_vec(),
            ResponseStatus::Http(200),
            vec![
                ResponseHeader::text("Server", b"nginx/1.25".to_vec()),
                ResponseHeader::text("Set-Cookie", b"sid=abc123; Path=/; HttpOnly".to_vec()),
            ],
            br#"{"data":{"token":"tok_99"}}"#.to_vec(),
        );

        let mut store = ChainStore::new();
        store.record_eligible(key, record.clone());

        assert_eq!(
            resolve_chain_expression("login.response.body.$.data.token", &doc, &path, &store)
                .unwrap(),
            "tok_99"
        );
        assert_eq!(
            resolve_chain_expression("login.response.headers.server", &doc, &path, &store).unwrap(),
            "nginx/1.25"
        );
        assert_eq!(
            resolve_chain_expression("login.response.cookies.sid.value", &doc, &path, &store)
                .unwrap(),
            "abc123"
        );
        assert_eq!(
            resolve_chain_expression("login.request.headers.X-Req", &doc, &path, &store).unwrap(),
            "42"
        );

        let exported = extract_exported_variables(&doc, &doc.blocks[0], &record);
        assert_eq!(exported.len(), 2);
        assert_eq!(exported[0].name, "session_tok");
        assert_eq!(exported[0].value, "tok_99");
        assert!(exported[0].sensitive);
        assert_eq!(exported[1].name, "srv");
        assert_eq!(exported[1].value, "nginx/1.25");
    }
}
