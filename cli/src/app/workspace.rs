use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use sha2::{Digest, Sha256};

use crate::app::config::WorkspaceDiscoveryConfig;
use crate::app::paths::canonicalize_best_effort;
use crate::app::projects::is_http_file;
use crate::document::{ParsedDocument, RequestBlock, parse_document};
use crate::error::NuntioError;
use crate::index::RequestIndex;
use crate::transport::TransportMode;

/// Directories always skipped unless explicitly included via `nuntio.toml`.
const DEFAULT_IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "vendor",
    "dist",
    "build",
    ".venv",
    "venv",
    "__pycache__",
];

/// Stable semantic + structural identity of a request declaration inside a workspace.
///
/// Distinguishes:
/// - `stable_id`: durable across harmless edits outside the request (unique name/heading or positional fallback)
/// - `semantic_fingerprint`: changes whenever method, URL template, headers, body, or metadata change
/// - `duplicate_name`: explicitly flags ambiguous duplicate declarations so they never collapse silently
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestIdentity {
    pub project_id: String,
    pub source_rel_path: String,
    pub explicit_name: Option<String>,
    pub heading: Option<String>,
    pub occurrence: usize,
    pub source_line: usize,
    pub stable_id: String,
    pub semantic_fingerprint: String,
    pub duplicate_name: bool,
}

/// Static pre-flight validation state computed during discovery WITHOUT evaluating
/// dynamic variables or making any network calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestValidationState {
    Valid,
    Unsupported {
        line: usize,
        feature: String,
        detail: String,
    },
    Warning {
        message: String,
    },
}

#[derive(Debug, Clone)]
pub struct WorkspaceRequest {
    pub identity: RequestIdentity,
    pub source_path: PathBuf,
    pub block_index: usize,
    pub request_index: usize,
    pub method: String,
    pub url_template: String,
    pub label: String,
    pub block: RequestBlock,
    pub validation: RequestValidationState,
}

#[derive(Debug, Clone)]
pub struct WorkspaceDocument {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub parsed: ParsedDocument,
    pub raw_content: String,
    pub requests: Vec<WorkspaceRequest>,
    pub parse_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceDirectory {
    pub rel_path: String,
    pub documents: Vec<WorkspaceDocument>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceIndex {
    pub project_id: String,
    pub root_path: PathBuf,
    pub single_file: Option<PathBuf>,
    pub directories: Vec<WorkspaceDirectory>,
    pub warnings: Vec<String>,
}

impl WorkspaceIndex {
    pub fn total_documents(&self) -> usize {
        self.directories.iter().map(|d| d.documents.len()).sum()
    }

    pub fn total_requests(&self) -> usize {
        self.directories
            .iter()
            .flat_map(|d| d.documents.iter())
            .map(|doc| doc.requests.len())
            .sum()
    }

    pub fn all_requests(&self) -> Vec<&WorkspaceRequest> {
        self.directories
            .iter()
            .flat_map(|d| d.documents.iter())
            .flat_map(|doc| doc.requests.iter())
            .collect()
    }

    pub fn find_request(&self, stable_id: &str) -> Option<(&WorkspaceDocument, &WorkspaceRequest)> {
        for dir in &self.directories {
            for doc in &dir.documents {
                for req in &doc.requests {
                    if req.identity.stable_id == stable_id {
                        return Some((doc, req));
                    }
                }
            }
        }
        None
    }

    pub fn find_document_by_path(&self, path: &Path) -> Option<&WorkspaceDocument> {
        let canon = canonicalize_best_effort(path);
        for dir in &self.directories {
            for doc in &dir.documents {
                if doc.abs_path == canon || doc.abs_path == path {
                    return Some(doc);
                }
            }
        }
        None
    }

    /// Incrementally refresh a single document file on disk (e.g. after returning from an external editor).
    pub fn refresh_file(
        &mut self,
        file_path: &Path,
        transport_mode: TransportMode,
    ) -> Result<bool, NuntioError> {
        let canon = canonicalize_best_effort(file_path);
        for dir in &mut self.directories {
            for doc in &mut dir.documents {
                if doc.abs_path == canon {
                    let refreshed = parse_workspace_document(
                        &self.project_id,
                        &self.root_path,
                        &canon,
                        transport_mode,
                    );
                    *doc = refreshed;
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Synchronize an in-memory `[Scratchpad]` virtual document into the workspace index
    /// without touching any `.http` files on disk.
    pub fn upsert_virtual_scratchpad(&mut self, snippets: &[String], mode: TransportMode) {
        for dir in &mut self.directories {
            dir.documents.retain(|d| d.rel_path != "[Scratchpad]");
        }
        self.directories
            .retain(|d| !d.documents.is_empty() || d.rel_path != "[Scratchpad]");

        if snippets.is_empty() {
            return;
        }

        let raw_content = snippets.join("\n\n");
        let virtual_path = self.root_path.join("__nuntio_scratchpad__.http");
        let doc = parse_workspace_document_from_content(
            &self.project_id,
            "[Scratchpad]".to_string(),
            &virtual_path,
            raw_content,
            mode,
        );
        self.directories.insert(
            0,
            WorkspaceDirectory {
                rel_path: "[Scratchpad]".to_string(),
                documents: vec![doc],
            },
        );
    }
}

/// Fast, zero-dependency metadata fingerprint over `.http`/`.rest`/env/config files in a workspace.
/// Used for debounced external-edit auto-reload without OS watcher descriptor limits.
pub fn compute_workspace_watch_fingerprint(
    root: &Path,
    target: &Path,
    cfg: Option<&WorkspaceDiscoveryConfig>,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();

    let mut hash_file = |path: &Path| {
        if let Ok(meta) = fs::metadata(path) {
            path.hash(&mut hasher);
            meta.len().hash(&mut hasher);
            if let Ok(mtime) = meta.modified()
                && let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH)
            {
                dur.as_secs().hash(&mut hasher);
                dur.subsec_nanos().hash(&mut hasher);
            }
        }
    };

    if target.is_file() {
        hash_file(target);
        if let Some(parent) = target.parent() {
            for name in [
                "http-client.env.json",
                "http-client.private.env.json",
                ".env",
                "nuntio.toml",
            ] {
                hash_file(&parent.join(name));
            }
        }
        return hasher.finish();
    }

    let _ = cfg;
    let mut walker = WalkBuilder::new(root);
    walker
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .max_depth(Some(8));

    let mut paths: Vec<PathBuf> = Vec::new();
    for dent in walker.build().flatten() {
        let p = dent.path();
        if dent.file_type().is_some_and(|ft| ft.is_dir()) {
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let relevant = is_http_file(p)
            || name == "http-client.env.json"
            || name == "http-client.private.env.json"
            || name == "nuntio.toml"
            || name == ".env"
            || name.starts_with(".env.");
        if relevant {
            paths.push(p.to_path_buf());
            if paths.len() >= 2000 {
                break;
            }
        }
    }
    paths.sort();
    for p in paths {
        hash_file(&p);
    }
    hasher.finish()
}

/// Compute a deterministic SHA-256 semantic fingerprint of a request declaration's template.
pub fn compute_request_fingerprint(
    block: &RequestBlock,
    shared_block: Option<&RequestBlock>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(block.method.to_ascii_uppercase().as_bytes());
    hasher.update(b"\0");
    hasher.update(block.url.trim().as_bytes());
    hasher.update(b"\0");
    if let Some(ver) = &block.http_version {
        hasher.update(ver.as_bytes());
    }
    hasher.update(b"\0");
    if let Some(shared) = shared_block {
        for h in &shared.headers {
            hasher.update(b"S:");
            hasher.update(h.name.to_ascii_lowercase().as_bytes());
            hasher.update(b"=");
            hasher.update(h.value.as_bytes());
            hasher.update(b"\0");
        }
    }
    for h in &block.headers {
        hasher.update(b"H:");
        hasher.update(h.name.to_ascii_lowercase().as_bytes());
        hasher.update(b"=");
        hasher.update(h.value.as_bytes());
        hasher.update(b"\0");
    }
    hasher.update(b"B:");
    hasher.update(block.body.as_bytes());
    hasher.update(b"\0");
    for (k, entries) in &block.metadata {
        hasher.update(b"M:");
        hasher.update(k.as_bytes());
        for e in entries {
            hasher.update(b"=");
            hasher.update(e.value.as_bytes());
        }
        hasher.update(b"\0");
    }
    let digest = hasher.finalize();
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn short_hash(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

fn posix_rel_path(root: &Path, file: &Path) -> String {
    let rel = file.strip_prefix(root).unwrap_or(file);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Static validation of unsupported directives/features without resolving env vars or dynamic vars.
pub fn static_validate_request(
    doc: &ParsedDocument,
    block: &RequestBlock,
    mode: TransportMode,
) -> RequestValidationState {
    let shared = doc.shared_block();
    let is_grpc = block.protocol == crate::protocol::Protocol::Grpc;

    if is_grpc && mode == TransportMode::Curl {
        return RequestValidationState::Unsupported {
            line: block.icon_line,
            feature: "GRPC".to_string(),
            detail: "gRPC requires native transport (unsupported with --transport curl)"
                .to_string(),
        };
    }

    if is_grpc
        && let Some(ver) = &block.http_version
        && !ver.is_empty()
    {
        return RequestValidationState::Unsupported {
            line: block.icon_line,
            feature: ver.clone(),
            detail: "HTTP version suffix is not allowed on GRPC request lines".to_string(),
        };
    }

    let check_block = |b: &RequestBlock, is_shared_src: bool| -> Option<RequestValidationState> {
        for (key, entries) in &b.metadata {
            let Some(first) = entries.first() else {
                continue;
            };
            if is_grpc {
                if matches!(
                    key.as_str(),
                    "assert"
                        | "prompt"
                        | "secret"
                        | "env-json-key"
                        | "env-header-key"
                        | "jq"
                        | "proto"
                        | "proto-import"
                        | "protoset"
                ) {
                    if key == "assert" {
                        for entry in entries {
                            if !entry.value.contains("{{")
                                && let Err(err) = crate::assertions::parse_assertion(&entry.value)
                            {
                                return Some(RequestValidationState::Warning {
                                    message: format!(
                                        "line {}: invalid # @assert: {err}",
                                        entry.line
                                    ),
                                });
                            }
                        }
                    }
                    continue;
                }
                let feature = format!("# @{key}");
                let detail = match key.as_str() {
                    "load" | "data" | "scenario" | "steps" | "think" | "load-mix" => {
                        "load-testing directives are not supported for gRPC requests".to_string()
                    }
                    "cookie-jar" | "no-cookie-jar" => {
                        format!("{feature} is an HTTP cookie directive and is unsupported for gRPC")
                    }
                    k if k.starts_with("curl-") => {
                        format!("{feature} is a curl directive and is unsupported for gRPC")
                    }
                    _ => format!("directive '{feature}' is not supported for gRPC requests"),
                };
                return Some(RequestValidationState::Unsupported {
                    line: first.line,
                    feature,
                    detail,
                });
            }

            if matches!(key.as_str(), "proto" | "proto-import" | "protoset") {
                if is_shared_src {
                    // Shared gRPC schema directives are safely ignored by HTTP blocks in mixed documents.
                    continue;
                }
                let feature = format!("# @{key}");
                return Some(RequestValidationState::Unsupported {
                    line: first.line,
                    feature: feature.clone(),
                    detail: format!("{feature} is gRPC-only and not supported for HTTP requests"),
                });
            }

            if matches!(
                key.as_str(),
                "no-cookie-jar"
                    | "cookie-jar"
                    | "assert"
                    | "prompt"
                    | "secret"
                    | "env-json-key"
                    | "env-header-key"
                    | "jq"
                    | "openapi"
                    | "load"
                    | "data"
                    | "scenario"
                    | "steps"
                    | "think"
                    | "load-mix"
            ) {
                if key == "assert" {
                    for entry in entries {
                        if !entry.value.contains("{{")
                            && let Err(err) = crate::assertions::parse_assertion(&entry.value)
                        {
                            return Some(RequestValidationState::Warning {
                                message: format!("line {}: invalid # @assert: {err}", entry.line),
                            });
                        }
                    }
                }
                continue;
            }
            if mode == TransportMode::Curl && (key == "cookie-jar" || key.starts_with("curl-")) {
                continue;
            }
            let feature = format!("# @{key}");
            let detail = match key.as_str() {
                "cookie-jar" => {
                    "# @cookie-jar requires --transport curl (unsupported in native transport)"
                        .to_string()
                }
                k if k.starts_with("curl-") => {
                    format!("{feature} requires --transport curl (unsupported in native transport)")
                }
                "load" | "data" | "scenario" | "steps" | "think" | "load-mix" => {
                    "load-testing directives are not supported for single-request execution"
                        .to_string()
                }
                _ => format!("directive '{feature}' is not supported in this release"),
            };
            return Some(RequestValidationState::Unsupported {
                line: first.line,
                feature,
                detail,
            });
        }
        None
    };

    if let Some(s) = shared
        && let Some(err) = check_block(s, true)
    {
        return err;
    }
    if let Some(err) = check_block(block, false) {
        return err;
    }

    // Check HTTP/3 in native mode
    if let Some(ver) = &block.http_version
        && ver == "HTTP/3"
        && mode == TransportMode::Native
    {
        return RequestValidationState::Unsupported {
            line: block.icon_line,
            feature: "HTTP/3".to_string(),
            detail: "HTTP/3 requires --transport curl (native supports HTTP/1.1 and HTTP/2)"
                .to_string(),
        };
    }

    // Statically warn on undefined or ambiguous request chaining references in the document
    let req_index = RequestIndex::build(doc);
    let check_chain_refs = |text: &str, line: usize| -> Option<RequestValidationState> {
        let mut cursor = 0;
        while let Some(rel_start) = text[cursor..].find("{{") {
            let after = cursor + rel_start + 2;
            let Some(rel_end) = text[after..].find("}}") else {
                break;
            };
            let expr = text[after..after + rel_end].trim();
            if let Some((req_name, _)) = crate::vars::parse_request_reference(expr) {
                match req_index.resolve(&req_name) {
                    crate::index::NameResolution::Resolved(_) => {}
                    crate::index::NameResolution::Undefined => {
                        return Some(RequestValidationState::Warning {
                            message: format!(
                                "line {line}: undefined chained request reference '{req_name}'"
                            ),
                        });
                    }
                    crate::index::NameResolution::Ambiguous(_) => {
                        return Some(RequestValidationState::Warning {
                            message: format!(
                                "line {line}: ambiguous chained request reference '{req_name}'"
                            ),
                        });
                    }
                }
            }
            cursor = after + rel_end + 2;
        }
        None
    };

    if let Some(err) = check_chain_refs(&block.url, block.icon_line) {
        return err;
    }
    for h in &block.headers {
        if let Some(err) = check_chain_refs(&h.name, h.line) {
            return err;
        }
        if let Some(err) = check_chain_refs(&h.value, h.line) {
            return err;
        }
    }
    for bl in &block.body_lines {
        if let Some(err) = check_chain_refs(&bl.text, bl.line) {
            return err;
        }
    }

    RequestValidationState::Valid
}

fn parse_workspace_document(
    project_id: &str,
    root: &Path,
    file_path: &Path,
    transport_mode: TransportMode,
) -> WorkspaceDocument {
    let rel_path = posix_rel_path(root, file_path);
    let raw_content = match fs::read_to_string(file_path) {
        Ok(content) => content,
        Err(err) => {
            return WorkspaceDocument {
                rel_path,
                abs_path: file_path.to_path_buf(),
                parsed: ParsedDocument {
                    blocks: Vec::new(),
                    doc_variables: Vec::new(),
                    plans: Vec::new(),
                    total_lines: 0,
                },
                raw_content: String::new(),
                requests: Vec::new(),
                parse_error: Some(format!("failed to read file: {err}")),
            };
        }
    };

    parse_workspace_document_from_content(
        project_id,
        rel_path,
        file_path,
        raw_content,
        transport_mode,
    )
}

fn parse_workspace_document_from_content(
    project_id: &str,
    rel_path: String,
    file_path: &Path,
    raw_content: String,
    transport_mode: TransportMode,
) -> WorkspaceDocument {
    let parsed = parse_document(&raw_content);
    let req_index = RequestIndex::build(&parsed);
    let duplicate_names: BTreeSet<String> = req_index
        .duplicates()
        .into_iter()
        .map(|(n, _)| n.to_string())
        .collect();
    let shared_block = parsed.shared_block();

    // Count heading occurrences to avoid collapsing duplicate headings
    let mut heading_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, block) in parsed.executable_blocks() {
        if let Some(h) = &block.heading {
            *heading_counts.entry(h.as_str()).or_default() += 1;
        }
    }

    let mut requests = Vec::new();
    for (occ_zero, (block_index, block)) in parsed.executable_blocks().into_iter().enumerate() {
        let occurrence = occ_zero + 1;
        let is_dup_explicit = block
            .explicit_name
            .as_ref()
            .is_some_and(|n| duplicate_names.contains(n));
        let is_dup_heading = block
            .heading
            .as_ref()
            .is_some_and(|h| heading_counts.get(h.as_str()).copied().unwrap_or(0) > 1);
        let duplicate_name = is_dup_explicit || is_dup_heading;

        let stable_id = if let Some(explicit) = &block.explicit_name
            && !explicit.is_empty()
            && !is_dup_explicit
        {
            format!("{project_id}::{rel_path}::name::{explicit}")
        } else if let Some(heading) = &block.heading
            && !heading.is_empty()
            && !is_dup_heading
        {
            format!("{project_id}::{rel_path}::heading::{heading}")
        } else {
            format!(
                "{project_id}::{rel_path}::pos::{occurrence}::{}::{}",
                block.method.to_ascii_uppercase(),
                short_hash(&block.url)
            )
        };

        let fingerprint = compute_request_fingerprint(block, shared_block);
        let label = block
            .name
            .clone()
            .or_else(|| block.heading.clone())
            .unwrap_or_else(|| block.url.clone());

        let mut validation = static_validate_request(&parsed, block, transport_mode);
        if matches!(validation, RequestValidationState::Valid) && duplicate_name {
            validation = RequestValidationState::Warning {
                message: format!(
                    "duplicate request name '{}' in {rel_path}; disambiguate or rename",
                    block.name.as_deref().unwrap_or("")
                ),
            };
        }

        requests.push(WorkspaceRequest {
            identity: RequestIdentity {
                project_id: project_id.to_string(),
                source_rel_path: rel_path.clone(),
                explicit_name: block.explicit_name.clone(),
                heading: block.heading.clone(),
                occurrence,
                source_line: block.display_line(),
                stable_id,
                semantic_fingerprint: fingerprint,
                duplicate_name,
            },
            source_path: file_path.to_path_buf(),
            block_index,
            request_index: occurrence,
            method: block.method.to_ascii_uppercase(),
            url_template: block.url.clone(),
            label,
            block: block.clone(),
            validation,
        });
    }

    // Also surface `# @scenario` / `# @load-mix` plan blocks in the workspace tree
    for (plan_idx, plan) in parsed.plans.iter().enumerate() {
        let plan_label = plan
            .name
            .clone()
            .or_else(|| {
                plan.metadata
                    .get("scenario")
                    .and_then(|v| v.first())
                    .map(|e| format!("scenario: {}", e.value.trim()))
            })
            .or_else(|| {
                plan.metadata
                    .get("load-mix")
                    .and_then(|v| v.first())
                    .map(|e| format!("mix: {}", e.value.trim()))
            })
            .unwrap_or_else(|| format!("Load Plan #{}", plan_idx + 1));
        let stable_id = format!(
            "{project_id}::{rel_path}::plan::{}::{}",
            plan_idx + 1,
            short_hash(&plan_label)
        );
        let summary = plan
            .metadata
            .get("steps")
            .and_then(|v| v.first())
            .map(|e| e.value.clone())
            .or_else(|| {
                plan.metadata
                    .get("load-mix")
                    .and_then(|v| v.first())
                    .map(|e| e.value.clone())
            })
            .unwrap_or_default();
        let validation = static_validate_request(&parsed, plan, transport_mode);
        let req_index_num = requests.len() + 1;
        requests.push(WorkspaceRequest {
            identity: RequestIdentity {
                project_id: project_id.to_string(),
                source_rel_path: rel_path.clone(),
                explicit_name: plan.explicit_name.clone(),
                heading: plan.heading.clone(),
                occurrence: plan_idx + 1,
                source_line: plan.display_line(),
                stable_id,
                semantic_fingerprint: compute_request_fingerprint(plan, shared_block),
                duplicate_name: false,
            },
            source_path: file_path.to_path_buf(),
            block_index: plan_idx,
            request_index: req_index_num,
            method: "LOAD".to_string(),
            url_template: summary,
            label: plan_label,
            block: plan.clone(),
            validation,
        });
    }

    WorkspaceDocument {
        rel_path,
        abs_path: file_path.to_path_buf(),
        parsed,
        raw_content,
        requests,
        parse_error: None,
    }
}

fn build_glob_set(patterns: &[String]) -> Result<Option<GlobSet>, NuntioError> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pat in patterns {
        let glob = Glob::new(pat).map_err(|e| NuntioError::Config {
            path: None,
            message: format!("invalid workspace glob '{pat}': {e}"),
        })?;
        builder.add(glob);
    }
    let set = builder.build().map_err(|e| NuntioError::Config {
        path: None,
        message: format!("failed to build workspace glob matcher: {e}"),
    })?;
    Ok(Some(set))
}

/// Discover `.http` and `.rest` documents in a directory or single file.
///
/// Safety guarantees:
/// - Respects `.gitignore` rules by default
/// - Never follows symlinks (prevents symlink loops and escaping the workspace root)
/// - Verifies every discovered file canonicalizes inside `root_path`
/// - Handles unreadable subdirectories gracefully via `warnings` instead of crashing
/// - Never evaluates dynamic variables or executes HTTP requests
pub fn discover_workspace(
    project_id: &str,
    target_path: &Path,
    discovery_cfg: Option<&WorkspaceDiscoveryConfig>,
    transport_mode: TransportMode,
) -> Result<WorkspaceIndex, NuntioError> {
    discover_workspace_cancellable(project_id, target_path, discovery_cfg, transport_mode, None)
}

/// Cancellable workspace discovery for responsive async background indexing in the TUI.
pub fn discover_workspace_cancellable(
    project_id: &str,
    target_path: &Path,
    discovery_cfg: Option<&WorkspaceDiscoveryConfig>,
    transport_mode: TransportMode,
    cancel: Option<&AtomicBool>,
) -> Result<WorkspaceIndex, NuntioError> {
    let canonical_target = canonicalize_best_effort(target_path);
    if !canonical_target.exists() {
        return Err(NuntioError::Io {
            path: canonical_target,
            message: "workspace path does not exist".to_string(),
        });
    }

    if canonical_target.is_file() {
        if !is_http_file(&canonical_target) {
            return Err(NuntioError::InvalidArgument(format!(
                "'{}' is not an .http or .rest file",
                canonical_target.display()
            )));
        }
        let parent = canonical_target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let doc = parse_workspace_document(project_id, &parent, &canonical_target, transport_mode);
        return Ok(WorkspaceIndex {
            project_id: project_id.to_string(),
            root_path: parent,
            single_file: Some(canonical_target),
            directories: vec![WorkspaceDirectory {
                rel_path: ".".to_string(),
                documents: vec![doc],
            }],
            warnings: Vec::new(),
        });
    }

    let include_set = match discovery_cfg {
        Some(cfg) => build_glob_set(&cfg.include)?,
        None => None,
    };
    let exclude_set = match discovery_cfg {
        Some(cfg) => build_glob_set(&cfg.exclude)?,
        None => None,
    };

    let mut walker = WalkBuilder::new(&canonical_target);
    walker
        .follow_links(false) // prevents symlink loops & workspace escape
        .hidden(false) // allow files inside dot-directories like .http if explicitly named, while filtering .git below
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .sort_by_file_path(|a, b| a.cmp(b));

    let root_for_filter = canonical_target.clone();
    walker.filter_entry(move |entry| {
        if entry.path() == root_for_filter {
            return true;
        }
        if entry.file_type().is_some_and(|ft| ft.is_dir())
            && let Some(name) = entry.file_name().to_str()
            && DEFAULT_IGNORED_DIRS.contains(&name)
        {
            return false;
        }
        true
    });

    let mut warnings = Vec::new();
    let mut grouped: BTreeMap<String, Vec<WorkspaceDocument>> = BTreeMap::new();

    for result in walker.build() {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return Err(NuntioError::Cancelled);
        }
        let entry = match result {
            Ok(e) => e,
            Err(err) => {
                warnings.push(format!("skipped unreadable entry: {err}"));
                continue;
            }
        };

        let path = entry.path();
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        if !is_http_file(path) {
            continue;
        }

        // Prevent accidental traversal outside workspace root
        let canon_file = canonicalize_best_effort(path);
        if !canon_file.starts_with(&canonical_target) {
            warnings.push(format!(
                "skipped file outside workspace boundary: {}",
                path.display()
            ));
            continue;
        }

        let rel = posix_rel_path(&canonical_target, &canon_file);
        if let Some(inc) = &include_set
            && !inc.is_match(&rel)
        {
            continue;
        }
        if let Some(exc) = &exclude_set
            && exc.is_match(&rel)
        {
            continue;
        }

        let dir_rel = match rel.rsplit_once('/') {
            Some((parent_rel, _)) if !parent_rel.is_empty() => parent_rel.to_string(),
            _ => ".".to_string(),
        };

        let doc =
            parse_workspace_document(project_id, &canonical_target, &canon_file, transport_mode);
        grouped.entry(dir_rel).or_default().push(doc);
    }

    let directories = grouped
        .into_iter()
        .map(|(rel_path, mut documents)| {
            documents.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
            WorkspaceDirectory {
                rel_path,
                documents,
            }
        })
        .collect();

    Ok(WorkspaceIndex {
        project_id: project_id.to_string(),
        root_path: canonical_target,
        single_file: None,
        directories,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovers_http_files_respecting_gitignore_excludes_and_identities() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        // Initialize minimal .git directory so ignore crate treats .gitignore as active
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".gitignore"), "ignored/\n").unwrap();

        fs::create_dir_all(root.join("api")).unwrap();
        fs::create_dir_all(root.join("ignored")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();

        fs::write(
            root.join("api/users.http"),
            r#"
### List Users
# @name list_users
GET https://api.example.com/users

### Duplicate Name A
# @name dup_req
POST https://api.example.com/a

### Duplicate Name B
# @name dup_req
POST https://api.example.com/b

### With Assert
# @assert status == 200
GET https://api.example.com/health

### With Load Directive
# @load requests=100 concurrency=10
GET https://api.example.com/load

### With Curl-Only Directive
# @curl-insecure
GET https://api.example.com/insecure
"#,
        )
        .unwrap();
        fs::write(
            root.join("ignored/secret.http"),
            "GET https://example.com\n",
        )
        .unwrap();
        fs::write(
            root.join("node_modules/pkg/skip.http"),
            "GET https://example.com\n",
        )
        .unwrap();

        let index = discover_workspace("proj-1", root, None, TransportMode::Native).unwrap();
        assert_eq!(index.total_documents(), 1);
        assert_eq!(index.total_requests(), 6);

        let reqs = index.all_requests();
        assert_eq!(
            reqs[0].identity.stable_id,
            "proj-1::api/users.http::name::list_users"
        );
        assert!(!reqs[0].identity.duplicate_name);
        assert_eq!(reqs[0].validation, RequestValidationState::Valid);

        // Duplicate names must NOT share the same stable_id!
        assert!(reqs[1].identity.duplicate_name);
        assert!(reqs[2].identity.duplicate_name);
        assert_ne!(reqs[1].identity.stable_id, reqs[2].identity.stable_id);

        // # @assert and # @load are now supported in the standalone engine
        assert_eq!(reqs[3].validation, RequestValidationState::Valid);
        assert_eq!(reqs[4].validation, RequestValidationState::Valid);

        // Curl-only directive is flagged statically in native mode without executing anything
        assert!(matches!(
            reqs[5].validation,
            RequestValidationState::Unsupported { ref feature, .. } if feature == "# @curl-insecure"
        ));
    }

    #[test]
    fn enforces_include_exclude_globs_and_symlink_safety() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("api")).unwrap();
        fs::create_dir_all(dir.path().join("internal")).unwrap();
        fs::write(dir.path().join("api/ok.rest"), "GET https://example.com\n").unwrap();
        fs::write(
            dir.path().join("internal/skip.http"),
            "GET https://example.com\n",
        )
        .unwrap();
        fs::write(
            outside.path().join("escape.http"),
            "GET https://example.com\n",
        )
        .unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                outside.path().join("escape.http"),
                dir.path().join("api/escape.http"),
            )
            .unwrap();
            // Symlink loop
            std::os::unix::fs::symlink(dir.path(), dir.path().join("api/loop")).unwrap();
        }

        let cfg = WorkspaceDiscoveryConfig {
            include: vec!["api/**".into()],
            exclude: vec!["internal/**".into()],
        };
        let index = discover_workspace("p", dir.path(), Some(&cfg), TransportMode::Native).unwrap();
        assert_eq!(index.total_documents(), 1);
        assert_eq!(index.directories[0].documents[0].rel_path, "api/ok.rest");
    }
}
