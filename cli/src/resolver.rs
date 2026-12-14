use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use http::{HeaderName, HeaderValue, Method, Version};
use url::Url;
use uuid::Uuid;

use crate::assertions::parse_assertion_for_protocol;
use crate::chain::{
    ChainResolveError, ChainStore, parse_export_directives, resolve_chain_expression,
    resolve_rel_path,
};
use crate::curl::validate_curl_flag;
use crate::document::{BodyLine, ParsedDocument, RequestBlock};
use crate::env::ResolvedEnv;
use crate::error::NuntioError;
use crate::grpc::{parse_grpc_target, validate_metadata_entry};
use crate::protocol::{GrpcSchemaConfig, GrpcTarget, Protocol};
use crate::redact::{
    SecretScrubber, is_sensitive_name, is_sensitive_path, looks_like_credential,
    redact_header_value, redact_metadata_value, redact_target, redact_url,
};
use crate::transport::TransportMode;
use crate::vars::{DEFAULT_MAX_DEPTH, VarIssue, interpolate_with_resolver};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurlFlag {
    pub flag: String,
    pub value: Option<String>,
}

/// Protocol-specific request target representation preventing inconsistent HTTP/gRPC states.
#[derive(Clone, PartialEq, Eq)]
pub enum ResolvedTarget {
    Http {
        method: String,
        url: String,
        http_version: Option<Version>,
        curl_flags: Vec<CurlFlag>,
        cookie_jar: Option<PathBuf>,
    },
    Grpc {
        target: GrpcTarget,
        schema: GrpcSchemaConfig,
    },
    /// Non-executable preview-only gRPC target (contains preview placeholders).
    GrpcPreview(String),
}

impl ResolvedTarget {
    pub fn protocol(&self) -> Protocol {
        match self {
            Self::Http { .. } => Protocol::Http,
            Self::Grpc { .. } | Self::GrpcPreview(_) => Protocol::Grpc,
        }
    }
}

impl fmt::Debug for ResolvedTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http {
                method,
                url,
                http_version,
                curl_flags,
                cookie_jar,
            } => f
                .debug_struct("Http")
                .field("method", method)
                .field("url", &redact_url(url))
                .field("http_version", http_version)
                .field("curl_flags_count", &curl_flags.len())
                .field("has_cookie_jar", &cookie_jar.is_some())
                .finish(),
            Self::Grpc { target, schema } => f
                .debug_struct("Grpc")
                .field("target", target)
                .field("proto_files", &schema.proto_files.len())
                .field("import_paths", &schema.import_paths.len())
                .field("protoset_files", &schema.protoset_files.len())
                .finish(),
            Self::GrpcPreview(raw) => f
                .debug_tuple("GrpcPreview")
                .field(&redact_target(raw, None))
                .finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedRequest {
    pub name: Option<String>,
    pub target: ResolvedTarget,
    pub headers: Vec<ResolvedHeader>,
    pub body: Vec<u8>,
    /// Known sensitive values collected during resolution for scrubbing diagnostics and messages.
    pub secret_values: Vec<String>,
}

impl fmt::Debug for ResolvedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let scrubber = self.secret_scrubber();
        let redacted_headers: Vec<(&str, String)> = self
            .headers
            .iter()
            .map(|h| {
                (
                    h.name.as_str(),
                    redact_metadata_value(&h.name, &h.value, Some(&scrubber)),
                )
            })
            .collect();
        f.debug_struct("ResolvedRequest")
            .field("name", &self.name)
            .field("target", &self.target)
            .field("headers", &redacted_headers)
            .field("body_len", &self.body.len())
            .field("secret_count", &self.secret_values.len())
            .finish()
    }
}

impl ResolvedRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn http(
        name: Option<String>,
        method: impl Into<String>,
        url: impl Into<String>,
        http_version: Option<Version>,
        headers: Vec<ResolvedHeader>,
        body: Vec<u8>,
        curl_flags: Vec<CurlFlag>,
        cookie_jar: Option<PathBuf>,
    ) -> Self {
        Self {
            name,
            target: ResolvedTarget::Http {
                method: method.into(),
                url: url.into(),
                http_version,
                curl_flags,
                cookie_jar,
            },
            headers,
            body,
            secret_values: Vec::new(),
        }
    }

    pub fn grpc(
        name: Option<String>,
        target: GrpcTarget,
        metadata: Vec<ResolvedHeader>,
        body: Vec<u8>,
    ) -> Self {
        Self::grpc_with_schema(name, target, GrpcSchemaConfig::default(), metadata, body)
    }

    pub fn grpc_with_schema(
        name: Option<String>,
        target: GrpcTarget,
        schema: GrpcSchemaConfig,
        metadata: Vec<ResolvedHeader>,
        body: Vec<u8>,
    ) -> Self {
        Self {
            name,
            target: ResolvedTarget::Grpc { target, schema },
            headers: metadata,
            body,
            secret_values: Vec::new(),
        }
    }

    pub fn protocol(&self) -> Protocol {
        self.target.protocol()
    }

    pub fn method_label(&self) -> &str {
        match &self.target {
            ResolvedTarget::Http { method, .. } => method.as_str(),
            ResolvedTarget::Grpc { .. } | ResolvedTarget::GrpcPreview(_) => "GRPC",
        }
    }

    pub fn target_display(&self) -> String {
        match &self.target {
            ResolvedTarget::Http { url, .. } => url.clone(),
            ResolvedTarget::Grpc { target, .. } => target.canonical_display(),
            ResolvedTarget::GrpcPreview(raw) => raw.clone(),
        }
    }

    pub fn redacted_target(&self) -> String {
        let scrubber = self.secret_scrubber();
        match &self.target {
            ResolvedTarget::Http { url, .. } => redact_target(url, Some(&scrubber)),
            ResolvedTarget::Grpc { target, .. } => target.canonical_display(),
            ResolvedTarget::GrpcPreview(raw) => redact_target(raw, Some(&scrubber)),
        }
    }

    pub fn http_method(&self) -> Option<&str> {
        match &self.target {
            ResolvedTarget::Http { method, .. } => Some(method.as_str()),
            _ => None,
        }
    }

    pub fn http_url(&self) -> Option<&str> {
        match &self.target {
            ResolvedTarget::Http { url, .. } => Some(url.as_str()),
            _ => None,
        }
    }

    pub fn http_version(&self) -> Option<Version> {
        match &self.target {
            ResolvedTarget::Http { http_version, .. } => *http_version,
            _ => None,
        }
    }

    pub fn curl_flags(&self) -> &[CurlFlag] {
        match &self.target {
            ResolvedTarget::Http { curl_flags, .. } => curl_flags.as_slice(),
            _ => &[],
        }
    }

    pub fn cookie_jar(&self) -> Option<&Path> {
        match &self.target {
            ResolvedTarget::Http { cookie_jar, .. } => cookie_jar.as_deref(),
            _ => None,
        }
    }

    /// Assign a default HTTP cookie jar path when this is an HTTP request without an explicit jar.
    /// No-op for non-HTTP protocols.
    pub fn set_http_cookie_jar_if_unset(&mut self, path: PathBuf) {
        if let ResolvedTarget::Http { cookie_jar, .. } = &mut self.target
            && cookie_jar.is_none()
        {
            *cookie_jar = Some(path);
        }
    }

    pub fn grpc_target(&self) -> Option<&GrpcTarget> {
        match &self.target {
            ResolvedTarget::Grpc { target, .. } => Some(target),
            _ => None,
        }
    }

    pub fn grpc_schema(&self) -> Option<&GrpcSchemaConfig> {
        match &self.target {
            ResolvedTarget::Grpc { schema, .. } => Some(schema),
            _ => None,
        }
    }

    /// Merge CLI or external gRPC schema overrides into a resolved gRPC request.
    /// No-op for non-gRPC requests.
    pub fn merge_grpc_schema(&mut self, overrides: &GrpcSchemaConfig) {
        if let ResolvedTarget::Grpc { schema, .. } = &mut self.target {
            schema.extend_dedup(overrides);
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }

    /// Build a request-scoped `SecretScrubber` from explicitly tracked secret values
    /// and any sensitive request headers/metadata (including binary `-bin` metadata).
    pub fn secret_scrubber(&self) -> SecretScrubber {
        let mut scrubber = SecretScrubber::new();
        for secret in &self.secret_values {
            scrubber.add_secret(secret);
        }
        for h in &self.headers {
            let is_bin = h.name.to_ascii_lowercase().ends_with("-bin");
            if is_sensitive_name(&h.name) || looks_like_credential(&h.value) {
                if is_bin {
                    scrubber.add_binary_secret(&h.value);
                } else {
                    scrubber.add_secret(&h.value);
                }
            } else if is_bin {
                // Also inspect decoded `-bin` text in case it carries credentials.
                let mut temp = SecretScrubber::new();
                temp.add_binary_secret(&h.value);
                if let Ok(decoded) = base64::Engine::decode(
                    &base64::engine::general_purpose::STANDARD,
                    h.value.trim(),
                )
                .or_else(|_| {
                    base64::Engine::decode(
                        &base64::engine::general_purpose::STANDARD_NO_PAD,
                        h.value.trim(),
                    )
                }) && let Ok(text) = std::str::from_utf8(&decoded)
                    && looks_like_credential(text)
                {
                    scrubber.add_binary_secret(&h.value);
                }
            }
        }
        scrubber
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRedirect {
    pub path: PathBuf,
    pub overwrite: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSpec {
    pub var_name: String,
    pub label: String,
    pub is_secret: bool,
    pub line: usize,
}

/// Complete resolved execution plan: wire `ResolvedRequest` plus post-response
/// assertions, optional response file redirect (`>>` / `>>!`), and optional `# @jq`.
#[derive(Debug, Clone)]
pub struct ResolvedExecutionPlan {
    pub request: ResolvedRequest,
    pub assertions: Vec<String>,
    pub redirect: Option<ResolvedRedirect>,
    pub jq_filter: Option<String>,
}

/// Optional contextual inputs for resolving requests with chaining, prompts, or preview mode.
#[derive(Debug, Clone, Default)]
pub struct ResolveContext<'a> {
    pub mode: TransportMode,
    pub chain_store: Option<&'a ChainStore>,
    pub prompt_values: Option<&'a BTreeMap<String, String>>,
    /// When true, dynamic variables (`$uuid`, `$timestamp`, etc.) expand to non-mutating
    /// `<dynamic: ...>` labels and unexecuted chain refs expand to `<chain: ...>` labels.
    pub preview_mode: bool,
}

#[derive(Debug, Clone)]
struct SourcedHeader {
    name: String,
    value: String,
    source_path: PathBuf,
    line: Option<usize>,
}

/// Merge variables in exact plugin precedence:
/// document variables -> `### Shared` variables -> selected block variables.
pub fn merge_variables(
    doc: &ParsedDocument,
    shared_block: Option<&RequestBlock>,
    block: &RequestBlock,
) -> BTreeMap<String, String> {
    let mut merged = BTreeMap::new();
    for v in &doc.doc_variables {
        merged.insert(v.name.clone(), v.value.clone());
    }
    if let Some(shared) = shared_block {
        for v in &shared.variables {
            merged.insert(v.name.clone(), v.value.clone());
        }
    }
    for v in &block.variables {
        merged.insert(v.name.clone(), v.value.clone());
    }
    merged
}

/// Collect interactive `# @prompt` and `# @secret` declarations on shared and selected blocks.
pub fn collect_prompt_specs(doc: &ParsedDocument, block: &RequestBlock) -> Vec<PromptSpec> {
    let mut specs = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    let sources: Vec<&RequestBlock> = doc
        .shared_block()
        .into_iter()
        .chain(std::iter::once(block))
        .collect();

    for src in sources {
        for (meta_key, is_secret) in [("prompt", false), ("secret", true)] {
            if let Some(entries) = src.metadata.get(meta_key) {
                for entry in entries {
                    let trimmed = entry.value.trim();
                    let bytes = trimmed.as_bytes();
                    let mut end = 0;
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric()
                            || bytes[end] == b'_'
                            || bytes[end] == b'-')
                    {
                        end += 1;
                    }
                    if end == 0 {
                        continue;
                    }
                    let var_name = trimmed[..end].to_string();
                    if !seen.insert(var_name.clone()) {
                        continue;
                    }
                    let rest = trimmed[end..].trim();
                    let label = if rest.is_empty() {
                        if is_secret {
                            format!("Enter secret {var_name}")
                        } else {
                            format!("Enter {var_name}")
                        }
                    } else {
                        rest.to_string()
                    };
                    specs.push(PromptSpec {
                        var_name,
                        label,
                        is_secret,
                        line: entry.line,
                    });
                }
            }
        }
    }

    specs
}

fn format_curl_option_name(raw_flag: &str) -> String {
    if raw_flag.len() == 1 {
        format!("-{raw_flag}")
    } else {
        format!("--{raw_flag}")
    }
}

fn check_unsupported_metadata(
    block: &RequestBlock,
    source_path: &Path,
    mode: TransportMode,
    protocol: Protocol,
    is_shared: bool,
) -> Result<(), NuntioError> {
    for (key, entries) in &block.metadata {
        let Some(first) = entries.first() else {
            continue;
        };
        let feature = format!("# @{key}");
        if key == "name" {
            return Err(NuntioError::Resolution {
                path: source_path.to_path_buf(),
                line: Some(first.line),
                field: feature,
                detail: "request name cannot be empty".to_string(),
            });
        }

        // Allow `### Shared` to declare gRPC schema directives in mixed HTTP+gRPC files without
        // breaking HTTP blocks (while still rejecting them when declared directly on HTTP blocks).
        if is_shared
            && protocol == Protocol::Http
            && matches!(key.as_str(), "proto" | "proto-import" | "protoset")
        {
            continue;
        }

        let is_protocol_allowed = match protocol {
            Protocol::Http => matches!(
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
            ),
            Protocol::Grpc => matches!(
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
            ),
        };

        if is_protocol_allowed {
            // Validate non-empty arguments for directives requiring them
            for entry in entries {
                if key == "env-json-key" || key == "env-header-key" {
                    let valid = parse_export_syntax(&entry.value);
                    if !valid {
                        return Err(NuntioError::Resolution {
                            path: source_path.to_path_buf(),
                            line: Some(entry.line),
                            field: feature.clone(),
                            detail: format!("invalid {feature} syntax; expected `<VAR> = <path>`"),
                        });
                    }
                } else if key == "prompt" || key == "secret" {
                    if entry.value.trim().is_empty() {
                        return Err(NuntioError::Resolution {
                            path: source_path.to_path_buf(),
                            line: Some(entry.line),
                            field: feature.clone(),
                            detail: format!("{feature} requires a variable name"),
                        });
                    }
                } else if key == "jq" && entry.value.trim().is_empty() {
                    return Err(NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(entry.line),
                        field: feature.clone(),
                        detail: "# @jq requires a filter expression".to_string(),
                    });
                } else if matches!(key.as_str(), "proto" | "proto-import" | "protoset")
                    && entry.value.trim().is_empty()
                {
                    let expected = match key.as_str() {
                        "proto" => "a path to a .proto file",
                        "proto-import" => "an import directory path",
                        _ => "a path to a binary protoset file",
                    };
                    return Err(NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(entry.line),
                        field: feature.clone(),
                        detail: format!("{feature} requires {expected}"),
                    });
                }
            }
            continue;
        }

        if protocol == Protocol::Http && mode == TransportMode::Curl {
            if key == "cookie-jar" {
                continue;
            }
            if let Some(raw_flag) = key.strip_prefix("curl-") {
                if raw_flag.is_empty() {
                    return Err(NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(first.line),
                        field: feature,
                        detail: "curl flag name cannot be empty".to_string(),
                    });
                }
                if let Err(reason) = validate_curl_flag(raw_flag) {
                    return Err(NuntioError::UnsupportedFeature {
                        path: source_path.to_path_buf(),
                        line: first.line,
                        feature,
                        detail: reason,
                    });
                }
                continue;
            }
        }

        let detail = if protocol == Protocol::Grpc {
            match key.as_str() {
                "cookie-jar" | "no-cookie-jar" => {
                    "cookie directives are HTTP-only and not supported for gRPC requests"
                        .to_string()
                }
                "openapi" => {
                    "# @openapi is HTTP-only and not supported for gRPC requests".to_string()
                }
                "load" | "data" | "scenario" | "steps" | "think" | "load-mix" => {
                    "load-testing directives are not supported for gRPC requests".to_string()
                }
                k if k.starts_with("curl-") => {
                    "curl directives (# @curl-*) are HTTP-only and not supported for gRPC requests"
                        .to_string()
                }
                _ => format!("directive '{feature}' is not supported for gRPC requests"),
            }
        } else {
            match key.as_str() {
                "proto" | "proto-import" | "protoset" => {
                    format!("{feature} is gRPC-only and not supported for HTTP requests")
                }
                "cookie-jar" => {
                    "cookie jar persistence (# @cookie-jar) is not supported by the native transport (use --transport curl)"
                        .to_string()
                }
                "load" | "data" | "scenario" | "steps" | "think" | "load-mix" => {
                    "load-testing directives are not supported for single-request execution"
                        .to_string()
                }
                k if k.starts_with("curl-") => {
                    let raw_flag = &k[5..];
                    let cli_flag = format_curl_option_name(raw_flag);
                    format!(
                        "curl option '{cli_flag}' is incompatible with native transport (use --transport curl)"
                    )
                }
                _ => format!("directive '{feature}' is not supported in this release"),
            }
        };

        return Err(NuntioError::UnsupportedFeature {
            path: source_path.to_path_buf(),
            line: first.line,
            feature,
            detail,
        });
    }
    Ok(())
}

fn parse_export_syntax(raw: &str) -> bool {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let mut end = 0;
    while end < bytes.len()
        && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-')
    {
        end += 1;
    }
    if end == 0 {
        return false;
    }
    let mut rest = trimmed[end..].trim();
    if let Some(after) = rest.strip_prefix('=') {
        rest = after.trim();
    }
    !rest.is_empty()
}

fn parse_http_version(
    version: Option<&str>,
    source_path: &Path,
    line: usize,
    mode: TransportMode,
) -> Result<Option<Version>, NuntioError> {
    let Some(ver) = version else {
        return Ok(None);
    };
    match ver {
        "HTTP/1.0" => Ok(Some(Version::HTTP_10)),
        "HTTP/1.1" => Ok(Some(Version::HTTP_11)),
        "HTTP/2" | "HTTP/2.0" => Ok(Some(Version::HTTP_2)),
        "HTTP/3" if mode == TransportMode::Curl => Ok(Some(Version::HTTP_3)),
        other => Err(NuntioError::UnsupportedFeature {
            path: source_path.to_path_buf(),
            line,
            feature: other.to_string(),
            detail: "only HTTP/1.1 and HTTP/2 are supported in native mode".to_string(),
        }),
    }
}

fn var_issue_to_error(
    issue: VarIssue,
    source_path: &Path,
    line: Option<usize>,
    field: &str,
) -> NuntioError {
    match issue {
        VarIssue::UnsupportedRequestReference {
            expression,
            request_name,
        } => NuntioError::Resolution {
            path: source_path.to_path_buf(),
            line,
            field: field.to_string(),
            detail: format!(
                "request chaining reference '{{{{{expression}}}}}' requires '{request_name}' to execute first"
            ),
        },
        VarIssue::ChainError { expression, error } => {
            let detail = match error {
                ChainResolveError::UndefinedRequest(name) => {
                    format!("undefined request reference '{name}' in '{{{{{expression}}}}}'")
                }
                ChainResolveError::AmbiguousRequest { name, lines } => {
                    let locs = lines
                        .iter()
                        .map(usize::to_string)
                        .collect::<Vec<_>>()
                        .join(" and ");
                    format!(
                        "ambiguous request reference '{name}' in '{{{{{expression}}}}}': declared at lines {locs}"
                    )
                }
                ChainResolveError::PrerequisiteNotExecuted(name) => format!(
                    "prerequisite request '{name}' referenced by '{{{{{expression}}}}}' has not been executed yet"
                ),
                ChainResolveError::MissingField { detail, .. } => detail,
            };
            NuntioError::Resolution {
                path: source_path.to_path_buf(),
                line,
                field: field.to_string(),
                detail,
            }
        }
        VarIssue::UnsupportedDynamic { expression, reason } => NuntioError::UnsupportedFeature {
            path: source_path.to_path_buf(),
            line: line.unwrap_or(1),
            feature: format!("{{{{{expression}}}}}"),
            detail: format!("{reason} (in {field})"),
        },
        VarIssue::Unresolved { name } => NuntioError::Resolution {
            path: source_path.to_path_buf(),
            line,
            field: field.to_string(),
            detail: if name.is_empty() {
                "empty variable placeholder '{{}}'".to_string()
            } else {
                format!("unresolved variable '{name}'")
            },
        },
        VarIssue::NonScalar { name } => NuntioError::Resolution {
            path: source_path.to_path_buf(),
            line,
            field: field.to_string(),
            detail: format!(
                "variable '{name}' is an object or array and cannot be interpolated directly"
            ),
        },
        VarIssue::RecursionLimit { expression } => NuntioError::Resolution {
            path: source_path.to_path_buf(),
            line,
            field: field.to_string(),
            detail: format!(
                "variable '{expression}' exceeded maximum recursive expansion depth ({DEFAULT_MAX_DEPTH})"
            ),
        },
    }
}

fn locate_placeholder_line(body_lines: &[BodyLine], needle_expr: &str) -> Option<usize> {
    if needle_expr.is_empty() {
        return body_lines
            .iter()
            .find(|bl| bl.text.contains("{{"))
            .map(|bl| bl.line);
    }
    for bl in body_lines {
        let mut cursor = 0;
        while let Some(rel_start) = bl.text[cursor..].find("{{") {
            let abs_start = cursor + rel_start + 2;
            let Some(rel_end) = bl.text[abs_start..].find("}}") else {
                break;
            };
            if bl.text[abs_start..abs_start + rel_end].trim() == needle_expr {
                return Some(bl.line);
            }
            cursor = abs_start + rel_end + 2;
        }
    }
    body_lines.first().map(|bl| bl.line)
}

fn issue_expr(issue: &VarIssue) -> &str {
    match issue {
        VarIssue::UnsupportedRequestReference { expression, .. }
        | VarIssue::ChainError { expression, .. }
        | VarIssue::UnsupportedDynamic { expression, .. }
        | VarIssue::RecursionLimit { expression } => expression,
        VarIssue::Unresolved { name } | VarIssue::NonScalar { name } => name,
    }
}

fn merge_sourced_header(target: &mut Vec<SourcedHeader>, incoming: SourcedHeader) {
    if let Some(existing) = target
        .iter_mut()
        .find(|h| h.name.eq_ignore_ascii_case(&incoming.name))
    {
        *existing = incoming;
    } else {
        target.push(incoming);
    }
}

fn safe_header_label(name: &str) -> String {
    format!("header '{name}'")
}

fn mime_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "json" => Some("application/json"),
        "xml" => Some("application/xml"),
        "html" | "htm" => Some("text/html"),
        "txt" => Some("text/plain"),
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "pdf" => Some("application/pdf"),
        "zip" => Some("application/zip"),
        "csv" => Some("text/csv"),
        _ => None,
    }
}

/// Encode simplified `multipart/form-data` lines (`key = value` or `file = < ./path; type=mime`)
/// into standard RFC 7578 multipart bytes and return `(boundary, body_bytes)`.
fn encode_simplified_multipart(
    interpolated_body: &str,
    base_dir: &Path,
    source_path: &Path,
    fallback_line: usize,
    preview_mode: bool,
) -> Result<(String, Vec<u8>), NuntioError> {
    let boundary = if preview_mode {
        "----NuntioFormBoundaryPreview".to_string()
    } else {
        format!("----NuntioFormBoundary{}", Uuid::new_v4().simple())
    };
    let mut out: Vec<u8> = Vec::new();
    let mut part_count = 0usize;

    for raw_line in interpolated_body.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let bytes = line.as_bytes();
        let mut key_end = 0;
        while key_end < bytes.len()
            && (bytes[key_end].is_ascii_alphanumeric()
                || matches!(bytes[key_end], b'_' | b'-' | b'[' | b']' | b'.'))
        {
            key_end += 1;
        }
        if key_end == 0 {
            return Err(NuntioError::Resolution {
                path: source_path.to_path_buf(),
                line: Some(fallback_line),
                field: "multipart/form-data".to_string(),
                detail: format!("invalid multipart field line '{line}'; expected `name = value`"),
            });
        }
        let field_name = &line[..key_end];
        let after_key = line[key_end..].trim_start();
        let Some(val_raw) = after_key
            .strip_prefix('=')
            .or_else(|| after_key.strip_prefix(':'))
        else {
            return Err(NuntioError::Resolution {
                path: source_path.to_path_buf(),
                line: Some(fallback_line),
                field: "multipart/form-data".to_string(),
                detail: format!("invalid multipart field line '{line}'; expected `=` or `:`"),
            });
        };
        let val = val_raw.trim();

        out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        part_count += 1;

        if let Some(after_sigil) = val.strip_prefix('<').or_else(|| val.strip_prefix('@')) {
            let mut file_spec = after_sigil.trim();
            let mut mime_type: Option<String> = None;
            let mut explicit_filename: Option<String> = None;

            // Parse optional `; type=...` / `; filename=...` parameters
            if let Some((path_part, params_part)) = file_spec.split_once(';') {
                file_spec = path_part.trim();
                for param in params_part.split(';') {
                    if let Some((pk, pv)) = param.split_once('=') {
                        let pk = pk.trim().to_ascii_lowercase();
                        let pv = pv.trim().trim_matches('"').to_string();
                        if pk == "type" && !pv.is_empty() {
                            mime_type = Some(pv);
                        } else if pk == "filename" && !pv.is_empty() {
                            explicit_filename = Some(pv);
                        }
                    }
                }
            }

            let resolved_file = resolve_rel_path(base_dir, file_spec);
            let file_bytes = fs::read(&resolved_file).map_err(|e| NuntioError::Io {
                path: resolved_file.clone(),
                message: format!("failed to read multipart upload file: {e}"),
            })?;
            let filename = explicit_filename.unwrap_or_else(|| {
                resolved_file
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("upload.bin")
                    .to_string()
            });
            let safe_field = field_name.replace('"', "_");
            let safe_file = filename.replace('"', "_");
            let ct = mime_type
                .or_else(|| mime_from_extension(&resolved_file).map(str::to_string))
                .unwrap_or_else(|| "application/octet-stream".to_string());

            out.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{safe_field}\"; filename=\"{safe_file}\"\r\nContent-Type: {ct}\r\n\r\n"
                )
                .as_bytes(),
            );
            if preview_mode {
                out.extend_from_slice(
                    format!(
                        "<file: {} ({} bytes)>",
                        resolved_file.display(),
                        file_bytes.len()
                    )
                    .as_bytes(),
                );
            } else {
                out.extend_from_slice(&file_bytes);
            }
            out.extend_from_slice(b"\r\n");
        } else {
            let safe_field = field_name.replace('"', "_");
            out.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{safe_field}\"\r\n\r\n").as_bytes(),
            );
            out.extend_from_slice(val.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
    }

    if part_count == 0 {
        return Err(NuntioError::Resolution {
            path: source_path.to_path_buf(),
            line: Some(fallback_line),
            field: "multipart/form-data".to_string(),
            detail: "multipart body contains no form fields".to_string(),
        });
    }

    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    Ok((boundary, out))
}

/// Resolve and validate a selected request block for the default `native` transport.
pub fn resolve_request(
    doc: &ParsedDocument,
    block: &RequestBlock,
    env: &ResolvedEnv,
    source_path: &Path,
) -> Result<ResolvedRequest, NuntioError> {
    resolve_request_with_mode(doc, block, env, source_path, TransportMode::Native)
}

/// Resolve and validate a selected request block for a specific transport mode.
pub fn resolve_request_with_mode(
    doc: &ParsedDocument,
    block: &RequestBlock,
    env: &ResolvedEnv,
    source_path: &Path,
    mode: TransportMode,
) -> Result<ResolvedRequest, NuntioError> {
    let ctx = ResolveContext {
        mode,
        ..Default::default()
    };
    resolve_request_plan(doc, block, env, source_path, &ctx).map(|plan| plan.request)
}

/// Completely resolve and validate a selected request block into a full `ResolvedExecutionPlan`
/// (wire request + pre-validated assertions + optional redirect + optional jq filter)
/// BEFORE opening any network connection.
pub fn resolve_request_plan(
    doc: &ParsedDocument,
    block: &RequestBlock,
    env: &ResolvedEnv,
    source_path: &Path,
    ctx: &ResolveContext<'_>,
) -> Result<ResolvedExecutionPlan, NuntioError> {
    let shared_block = doc.shared_block();
    let mode = ctx.mode;
    let protocol = block.protocol;
    let base_dir = source_path.parent().unwrap_or_else(|| Path::new("."));

    // 0. Transport preflight for gRPC requests
    if protocol == Protocol::Grpc && mode == TransportMode::Curl && !ctx.preview_mode {
        return Err(NuntioError::UnsupportedFeature {
            path: source_path.to_path_buf(),
            line: block.icon_line,
            feature: "--transport curl".to_string(),
            detail: "gRPC requests require the native transport (--transport curl is not supported for gRPC)"
                .to_string(),
        });
    }

    // 1. Pre-flight check for unsupported metadata on shared block and selected block
    if let Some(shared) = shared_block {
        check_unsupported_metadata(shared, source_path, mode, protocol, true)?;
    }
    check_unsupported_metadata(block, source_path, mode, protocol, false)?;

    let (http_version, method_upper) = match protocol {
        Protocol::Http => {
            let ver = parse_http_version(
                block.http_version.as_deref(),
                source_path,
                block.icon_line,
                mode,
            )?;
            let method_upper = block.method.to_ascii_uppercase();
            if Method::from_bytes(method_upper.as_bytes()).is_err() {
                return Err(NuntioError::Resolution {
                    path: source_path.to_path_buf(),
                    line: Some(block.icon_line),
                    field: "method".to_string(),
                    detail: format!("invalid HTTP method '{method_upper}'"),
                });
            }
            (ver, method_upper)
        }
        Protocol::Grpc => {
            if let Some(ver) = &block.http_version {
                return Err(NuntioError::Resolution {
                    path: source_path.to_path_buf(),
                    line: Some(block.icon_line),
                    field: "request line".to_string(),
                    detail: format!(
                        "HTTP version suffix '{ver}' is not allowed on GRPC request lines"
                    ),
                });
            }
            (None, "GRPC".to_string())
        }
    };

    // 2. Merge variables: document -> shared -> selected block, plus prompt answers & exported chain vars
    let mut in_file_vars = merge_variables(doc, shared_block, block);
    let mut effective_env_vars = env.vars.clone();
    if let Some(store) = ctx.chain_store {
        for (k, v) in store.exported_var_values() {
            effective_env_vars.insert(k, v);
        }
    }
    if let Some(prompts) = ctx.prompt_values {
        for (k, v) in prompts {
            in_file_vars.insert(k.clone(), v.clone());
        }
    }

    // Collect known sensitive variable values for request-scoped secret scrubbing.
    let prompt_specs = collect_prompt_specs(doc, block);
    let mut tracked_secrets: Vec<String> = Vec::new();
    let mut record_secret = |val: &str| {
        let trimmed = val.trim();
        if trimmed.len() >= 3 && !tracked_secrets.iter().any(|s| s == trimmed) {
            tracked_secrets.push(trimmed.to_string());
        }
    };
    for spec in &prompt_specs {
        if spec.is_secret {
            if let Some(v) = in_file_vars.get(&spec.var_name) {
                record_secret(v);
            } else if let Some(serde_json::Value::String(s)) =
                effective_env_vars.get(&spec.var_name)
            {
                record_secret(s);
            }
        }
    }
    for (k, v) in &in_file_vars {
        if is_sensitive_name(k) || looks_like_credential(v) {
            record_secret(v);
        }
    }
    for (k, v) in &effective_env_vars {
        if let serde_json::Value::String(s) = v
            && (is_sensitive_name(k) || looks_like_credential(s))
        {
            record_secret(s);
        }
    }

    // Check required `# @prompt` / `# @secret` values are present when not in preview mode.
    // In preview mode, inject non-mutating placeholder values for missing prompts and unexecuted
    // `# @env-json-key` / `# @env-header-key` exports so the Request Preview tab stays readable.
    if ctx.preview_mode {
        for spec in prompt_specs {
            if !in_file_vars.contains_key(&spec.var_name)
                && !effective_env_vars.contains_key(&spec.var_name)
            {
                let placeholder = if spec.is_secret {
                    format!("<secret: {}>", spec.var_name)
                } else {
                    format!("<prompt: {}>", spec.var_name)
                };
                in_file_vars.insert(spec.var_name, placeholder);
            }
        }
        for other in &doc.blocks {
            if !other.is_executable() {
                continue;
            }
            for exp in parse_export_directives(other) {
                if !in_file_vars.contains_key(&exp.var_name)
                    && !effective_env_vars.contains_key(&exp.var_name)
                {
                    in_file_vars.insert(
                        exp.var_name.clone(),
                        format!("<exported: {}>", exp.var_name),
                    );
                }
            }
        }
    } else {
        for spec in prompt_specs {
            let supplied = in_file_vars.contains_key(&spec.var_name)
                || effective_env_vars.contains_key(&spec.var_name);
            if !supplied {
                return Err(NuntioError::Resolution {
                    path: source_path.to_path_buf(),
                    line: Some(spec.line),
                    field: if spec.is_secret {
                        "# @secret".to_string()
                    } else {
                        "# @prompt".to_string()
                    },
                    detail: format!(
                        "missing value for prompted variable '{}' (pass `--var {}=<value>` or run interactively)",
                        spec.var_name, spec.var_name
                    ),
                });
            }
        }
    }

    // Build optional chaining closure (tracking any chained values from sensitive paths)
    let chained_secrets: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let chain_fn = |expr: &str| -> Result<String, ChainResolveError> {
        let Some(store) = ctx.chain_store else {
            let req_name = crate::vars::parse_request_reference(expr)
                .map(|(n, _)| n)
                .unwrap_or_else(|| expr.to_string());
            return Err(ChainResolveError::PrerequisiteNotExecuted(req_name));
        };
        let resolved = resolve_chain_expression(expr, doc, source_path, store)?;
        if is_sensitive_path(expr) || looks_like_credential(&resolved) {
            chained_secrets.borrow_mut().push(resolved.clone());
        }
        Ok(resolved)
    };
    type ChainResolverFn<'a> = &'a dyn Fn(&str) -> Result<String, ChainResolveError>;
    let chain_opt: Option<ChainResolverFn<'_>> = if ctx.chain_store.is_some() || ctx.preview_mode {
        Some(&chain_fn)
    } else {
        None
    };

    let interp = |text: &str| -> Result<String, VarIssue> {
        interpolate_with_resolver(
            text,
            &in_file_vars,
            &effective_env_vars,
            chain_opt,
            ctx.preview_mode,
            DEFAULT_MAX_DEPTH,
        )
    };

    // 3. Interpolate and validate target (protocol-aware)
    let mut resolved_http_url: Option<String> = None;
    let mut resolved_grpc_target: Option<ResolvedTarget> = None;

    match protocol {
        Protocol::Http => {
            let mut resolved_url = interp(&block.url).map_err(|issue| {
                var_issue_to_error(issue, source_path, Some(block.icon_line), "url")
            })?;
            if !ctx.preview_mode {
                resolved_url = resolved_url.replace(' ', "%20");
            }

            if !ctx.preview_mode {
                let parsed_url = Url::parse(&resolved_url).map_err(|e| {
                    let detail = if block.url.contains("{{") {
                        format!("could not parse resolved URL: {e}")
                    } else {
                        format!("could not parse URL '{}': {e}", redact_url(&resolved_url))
                    };
                    NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(block.icon_line),
                        field: "url".to_string(),
                        detail,
                    }
                })?;

                match parsed_url.scheme() {
                    "http" | "https" => {}
                    scheme => {
                        return Err(NuntioError::Resolution {
                            path: source_path.to_path_buf(),
                            line: Some(block.icon_line),
                            field: "url".to_string(),
                            detail: format!(
                                "unsupported URL scheme '{scheme}' in '{}' (expected http or https)",
                                redact_url(&resolved_url)
                            ),
                        });
                    }
                }
                if parsed_url.host_str().is_none() {
                    return Err(NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(block.icon_line),
                        field: "url".to_string(),
                        detail: format!("URL '{}' is missing a host", redact_url(&resolved_url)),
                    });
                }
            }
            resolved_http_url = Some(resolved_url);
        }
        Protocol::Grpc => {
            let resolved_raw_target = interp(&block.url).map_err(|issue| {
                var_issue_to_error(issue, source_path, Some(block.icon_line), "gRPC target")
            })?;
            let mut scrubber = SecretScrubber::from_secrets(&tracked_secrets);
            for s in chained_secrets.borrow().iter() {
                scrubber.add_secret(s);
            }
            if ctx.preview_mode {
                resolved_grpc_target = Some(match parse_grpc_target(&resolved_raw_target) {
                    Ok(t) => ResolvedTarget::Grpc {
                        target: t,
                        schema: GrpcSchemaConfig::default(),
                    },
                    Err(_) => ResolvedTarget::GrpcPreview(resolved_raw_target),
                });
            } else {
                let target = parse_grpc_target(&resolved_raw_target).map_err(|e| {
                    NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(block.icon_line),
                        field: "gRPC target".to_string(),
                        detail: scrubber.scrub(&e.message),
                    }
                })?;
                resolved_grpc_target = Some(ResolvedTarget::Grpc {
                    target,
                    schema: GrpcSchemaConfig::default(),
                });
            }
        }
    }

    // 4. Merge headers / gRPC metadata
    let mut final_headers: Vec<ResolvedHeader> = match protocol {
        Protocol::Http => {
            let mut raw_headers: Vec<SourcedHeader> = Vec::new();
            for eh in &env.default_headers {
                merge_sourced_header(
                    &mut raw_headers,
                    SourcedHeader {
                        name: eh.name.clone(),
                        value: eh.value.clone(),
                        source_path: eh.source_file.clone(),
                        line: None,
                    },
                );
            }
            if let Some(shared) = shared_block {
                for sh in &shared.headers {
                    merge_sourced_header(
                        &mut raw_headers,
                        SourcedHeader {
                            name: sh.name.clone(),
                            value: sh.value.clone(),
                            source_path: source_path.to_path_buf(),
                            line: Some(sh.line),
                        },
                    );
                }
            }
            for bh in &block.headers {
                merge_sourced_header(
                    &mut raw_headers,
                    SourcedHeader {
                        name: bh.name.clone(),
                        value: bh.value.clone(),
                        source_path: source_path.to_path_buf(),
                        line: Some(bh.line),
                    },
                );
            }

            let mut resolved_headers: Vec<SourcedHeader> = Vec::new();
            for h in raw_headers {
                let interp_name = interp(&h.name).map_err(|issue| {
                    var_issue_to_error(issue, &h.source_path, h.line, "header name")
                })?;
                let header_field = safe_header_label(&interp_name);
                let interp_value = interp(&h.value).map_err(|issue| {
                    var_issue_to_error(issue, &h.source_path, h.line, &header_field)
                })?;

                if !ctx.preview_mode {
                    if HeaderName::from_bytes(interp_name.as_bytes()).is_err() {
                        let detail = if h.name.contains("{{") {
                            format!(
                                "resolved header name from template '{}' is not a valid HTTP header name",
                                h.name
                            )
                        } else {
                            format!("invalid HTTP header name '{interp_name}'")
                        };
                        return Err(NuntioError::Resolution {
                            path: h.source_path,
                            line: h.line,
                            field: "header name".to_string(),
                            detail,
                        });
                    }
                    if HeaderValue::from_bytes(interp_value.as_bytes()).is_err() {
                        return Err(NuntioError::Resolution {
                            path: h.source_path,
                            line: h.line,
                            field: header_field,
                            detail:
                                "header value contains invalid HTTP header bytes or control characters"
                                    .to_string(),
                        });
                    }
                }

                merge_sourced_header(
                    &mut resolved_headers,
                    SourcedHeader {
                        name: interp_name,
                        value: interp_value,
                        source_path: h.source_path,
                        line: h.line,
                    },
                );
            }

            resolved_headers
                .into_iter()
                .map(|h| ResolvedHeader {
                    name: h.name,
                    value: h.value,
                })
                .collect()
        }
        Protocol::Grpc => {
            // Preserve repeated metadata entries within each tier; higher tier overrides
            // matching keys (case-insensitively) from lower tiers: env -> shared -> block.
            let mut tiers: Vec<Vec<SourcedHeader>> = Vec::with_capacity(3);
            tiers.push(
                env.default_headers
                    .iter()
                    .map(|eh| SourcedHeader {
                        name: eh.name.clone(),
                        value: eh.value.clone(),
                        source_path: eh.source_file.clone(),
                        line: None,
                    })
                    .collect(),
            );
            if let Some(shared) = shared_block {
                let src_headers = if !shared.raw_headers.is_empty() {
                    &shared.raw_headers
                } else {
                    &shared.headers
                };
                tiers.push(
                    src_headers
                        .iter()
                        .map(|sh| SourcedHeader {
                            name: sh.name.clone(),
                            value: sh.value.clone(),
                            source_path: source_path.to_path_buf(),
                            line: Some(sh.line),
                        })
                        .collect(),
                );
            }
            tiers.push(
                block
                    .headers
                    .iter()
                    .map(|bh| SourcedHeader {
                        name: bh.name.clone(),
                        value: bh.value.clone(),
                        source_path: source_path.to_path_buf(),
                        line: Some(bh.line),
                    })
                    .collect(),
            );

            let mut merged_metadata: Vec<SourcedHeader> = Vec::new();
            for tier in tiers {
                let mut tier_resolved: Vec<SourcedHeader> = Vec::with_capacity(tier.len());
                let mut tier_keys: BTreeSet<String> = BTreeSet::new();
                for h in tier {
                    let interp_name = interp(&h.name).map_err(|issue| {
                        var_issue_to_error(issue, &h.source_path, h.line, "metadata key")
                    })?;
                    let meta_field = format!("metadata '{}'", interp_name.trim());
                    let interp_value = interp(&h.value).map_err(|issue| {
                        var_issue_to_error(issue, &h.source_path, h.line, &meta_field)
                    })?;
                    tier_keys.insert(interp_name.trim().to_ascii_lowercase());
                    tier_resolved.push(SourcedHeader {
                        name: interp_name,
                        value: interp_value,
                        source_path: h.source_path,
                        line: h.line,
                    });
                }
                if !tier_keys.is_empty() {
                    merged_metadata.retain(|existing| {
                        !tier_keys.contains(&existing.name.trim().to_ascii_lowercase())
                    });
                    merged_metadata.extend(tier_resolved);
                }
            }

            let mut validated: Vec<ResolvedHeader> = Vec::with_capacity(merged_metadata.len());
            for h in merged_metadata {
                if ctx.preview_mode {
                    validated.push(ResolvedHeader {
                        name: h.name.trim().to_ascii_lowercase(),
                        value: h.value,
                    });
                } else {
                    let entry = validate_metadata_entry(&h.name, &h.value).map_err(|err| {
                        NuntioError::Resolution {
                            path: h.source_path,
                            line: h.line,
                            field: "gRPC metadata".to_string(),
                            detail: err.message,
                        }
                    })?;
                    validated.push(ResolvedHeader {
                        name: entry.key().to_string(),
                        value: entry.canonical_text().to_string(),
                    });
                }
            }
            validated
        }
    };

    // 5. Resolve body: standalone `<` / `<@` file, simplified multipart (HTTP), embedded `<` / `<@`, or inline text
    let content_type_val = if protocol == Protocol::Http {
        final_headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case("content-type"))
            .map(|h| h.value.clone())
    } else {
        None
    };

    let mut body_bytes: Vec<u8>;
    let mut inferred_file_mime: Option<&'static str> = None;

    if let Some(bf) = &block.body_file {
        let interp_path = interp(&bf.path).map_err(|issue| {
            var_issue_to_error(issue, source_path, Some(bf.line), "body file path")
        })?;
        let full_path = resolve_rel_path(base_dir, &interp_path);
        let raw_bytes = fs::read(&full_path).map_err(|e| NuntioError::Io {
            path: full_path.clone(),
            message: format!("failed to read included body file: {e}"),
        })?;
        inferred_file_mime = mime_from_extension(&full_path);

        if bf.raw {
            body_bytes = raw_bytes;
        } else {
            let text = String::from_utf8(raw_bytes).map_err(|_| NuntioError::Resolution {
                path: full_path.clone(),
                line: None,
                field: "body file".to_string(),
                detail:
                    "included text body file is not valid UTF-8 (use `<@` for raw binary files)"
                        .to_string(),
            })?;
            let interpolated = interp(&text)
                .map_err(|issue| var_issue_to_error(issue, &full_path, None, "body file"))?;
            body_bytes = interpolated.into_bytes();
        }
    } else {
        let is_multipart = protocol == Protocol::Http
            && content_type_val
                .as_deref()
                .is_some_and(|ct| ct.to_ascii_lowercase().contains("multipart/form-data"));
        let trimmed_raw_body = block.body.trim();
        let is_raw_multipart = is_multipart
            && (trimmed_raw_body.starts_with("--")
                || content_type_val
                    .as_deref()
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("boundary=")));

        if is_multipart && !is_raw_multipart && !trimmed_raw_body.is_empty() {
            // Interpolate template variables inside simplified multipart lines first, then encode RFC 7578
            let interp_body = interp(&block.body).map_err(|issue| {
                let expr = issue_expr(&issue);
                let line =
                    locate_placeholder_line(&block.body_lines, expr).or(Some(block.icon_line));
                var_issue_to_error(issue, source_path, line, "multipart body")
            })?;
            let fallback_line = block
                .body_lines
                .first()
                .map(|bl| bl.line)
                .unwrap_or(block.icon_line);
            let (boundary, encoded) = encode_simplified_multipart(
                &interp_body,
                base_dir,
                source_path,
                fallback_line,
                ctx.preview_mode,
            )?;
            body_bytes = encoded;
            // Replace Content-Type with boundary-qualified multipart/form-data
            if let Some(ct_hdr) = final_headers
                .iter_mut()
                .find(|h| h.name.eq_ignore_ascii_case("content-type"))
            {
                ct_hdr.value = format!("multipart/form-data; boundary={boundary}");
            }
        } else {
            // Check for embedded `< ./file` or `<@ ./file` lines inside body (e.g. raw RFC 7578 multipart)
            let mut assembled: Vec<u8> = Vec::new();
            let raw_lines: Vec<&str> = if block.body.is_empty() {
                Vec::new()
            } else {
                block.body.split('\n').collect()
            };
            let line_sep: &[u8] = if is_raw_multipart { b"\r\n" } else { b"\n" };

            for (idx, raw_line) in raw_lines.iter().enumerate() {
                if idx > 0 {
                    assembled.extend_from_slice(line_sep);
                }
                let trimmed = raw_line.trim();
                let line_num = block
                    .body_lines
                    .get(idx)
                    .map(|bl| bl.line)
                    .unwrap_or(block.icon_line);

                if let Some(rest) = trimmed.strip_prefix('<') {
                    let (raw_inc, after) = match rest.strip_prefix('@') {
                        Some(r) => (true, r),
                        None => (false, rest),
                    };
                    if after.starts_with(|c: char| c.is_ascii_whitespace()) {
                        let target = after.trim();
                        if !target.is_empty() && !target.starts_with("{%") {
                            let interp_target = interp(target).map_err(|issue| {
                                var_issue_to_error(
                                    issue,
                                    source_path,
                                    Some(line_num),
                                    "body include",
                                )
                            })?;
                            let full_path = resolve_rel_path(base_dir, &interp_target);
                            let inc_bytes = fs::read(&full_path).map_err(|e| NuntioError::Io {
                                path: full_path.clone(),
                                message: format!("failed to read embedded body file: {e}"),
                            })?;
                            if raw_inc {
                                assembled.extend_from_slice(&inc_bytes);
                            } else {
                                let text = String::from_utf8(inc_bytes).map_err(|_| {
                                    NuntioError::Resolution {
                                        path: full_path.clone(),
                                        line: None,
                                        field: "body include".to_string(),
                                        detail: "embedded body file is not valid UTF-8 (use `<@` for raw binary)".to_string(),
                                    }
                                })?;
                                let interpolated = interp(&text).map_err(|issue| {
                                    var_issue_to_error(issue, &full_path, None, "body include")
                                })?;
                                assembled.extend_from_slice(interpolated.as_bytes());
                            }
                            continue;
                        }
                    }
                }

                let interp_line = interp(raw_line).map_err(|issue| {
                    var_issue_to_error(issue, source_path, Some(line_num), "body")
                })?;
                assembled.extend_from_slice(interp_line.as_bytes());
            }

            body_bytes = assembled;
        }
    }

    // 6. Protocol-specific body validation / Content-Type inference
    match protocol {
        Protocol::Http => {
            let has_content_type = final_headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("content-type"));

            if !has_content_type && !body_bytes.is_empty() {
                if let Some(mime) = inferred_file_mime {
                    final_headers.push(ResolvedHeader {
                        name: "Content-Type".to_string(),
                        value: mime.to_string(),
                    });
                } else if let Ok(body_str) = std::str::from_utf8(&body_bytes) {
                    let trimmed_body = body_str.trim();
                    if (trimmed_body.starts_with('{') && trimmed_body.ends_with('}'))
                        || (trimmed_body.starts_with('[') && trimmed_body.ends_with(']'))
                    {
                        final_headers.push(ResolvedHeader {
                            name: "Content-Type".to_string(),
                            value: "application/json".to_string(),
                        });
                    } else if trimmed_body.contains('=') && !trimmed_body.contains('\n') {
                        final_headers.push(ResolvedHeader {
                            name: "Content-Type".to_string(),
                            value: "application/x-www-form-urlencoded".to_string(),
                        });
                    }
                }
            }
        }
        Protocol::Grpc => {
            let body_line = block
                .body_file
                .as_ref()
                .map(|bf| bf.line)
                .or_else(|| block.body_lines.first().map(|bl| bl.line))
                .or(Some(block.icon_line));
            let text = std::str::from_utf8(&body_bytes).map_err(|_| NuntioError::Resolution {
                path: source_path.to_path_buf(),
                line: body_line,
                field: "gRPC request body".to_string(),
                detail: "gRPC request body must be valid UTF-8 JSON".to_string(),
            })?;
            if text.trim().is_empty() {
                body_bytes = b"{}".to_vec();
            } else if !ctx.preview_mode {
                let mut scrubber = SecretScrubber::from_secrets(&tracked_secrets);
                for s in chained_secrets.borrow().iter() {
                    scrubber.add_secret(s);
                }
                if let Err(err) = serde_json::from_str::<serde_json::Value>(text.trim()) {
                    return Err(NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: body_line,
                        field: "gRPC request body".to_string(),
                        detail: format!(
                            "malformed JSON in gRPC request body: {}",
                            scrubber.scrub(&err.to_string())
                        ),
                    });
                }
            }
        }
    }

    // 7. Collect & pre-validate `# @assert` expressions (### Shared first, then block)
    let mut assertions = Vec::new();
    let assert_sources: Vec<&RequestBlock> = shared_block
        .into_iter()
        .chain(std::iter::once(block))
        .collect();
    for src in &assert_sources {
        if let Some(entries) = src.metadata.get("assert") {
            for entry in entries {
                let interpolated = interp(&entry.value).map_err(|issue| {
                    var_issue_to_error(issue, source_path, Some(entry.line), "# @assert")
                })?;
                if !ctx.preview_mode
                    && let Err(err) = parse_assertion_for_protocol(&interpolated, protocol)
                {
                    return Err(NuntioError::Resolution {
                        path: source_path.to_path_buf(),
                        line: Some(entry.line),
                        field: "# @assert".to_string(),
                        detail: err,
                    });
                }
                assertions.push(interpolated);
            }
        }
    }

    // 8. Resolve optional response redirect (`>>` / `>>!`) and `# @jq`
    let redirect = match block
        .redirect
        .as_ref()
        .or_else(|| shared_block.and_then(|s| s.redirect.as_ref()))
    {
        Some(redir) => {
            let interp_file = interp(&redir.file).map_err(|issue| {
                var_issue_to_error(issue, source_path, Some(redir.line), "response redirect")
            })?;
            Some(ResolvedRedirect {
                path: resolve_rel_path(base_dir, &interp_file),
                overwrite: redir.overwrite,
            })
        }
        None => None,
    };

    let jq_filter = block
        .metadata
        .get("jq")
        .and_then(|v| v.first())
        .or_else(|| shared_block.and_then(|s| s.metadata.get("jq").and_then(|v| v.first())))
        .map(|entry| entry.value.trim().to_string())
        .filter(|s| !s.is_empty());

    // 9. Collect HTTP-only cookie-jar (native & curl) and curl flags (`--transport curl`)
    let mut curl_flags = Vec::new();
    let mut cookie_jar = None;
    if protocol == Protocol::Http {
        let disabled_cookie_jar = block.metadata.contains_key("no-cookie-jar")
            || doc
                .shared_block()
                .is_some_and(|s| s.metadata.contains_key("no-cookie-jar"));

        for src in &assert_sources {
            for (key, entries) in &src.metadata {
                if key == "cookie-jar"
                    && !disabled_cookie_jar
                    && let Some(entry) = entries.last()
                    && !entry.value.is_empty()
                {
                    let interp_val = interp(&entry.value).map_err(|issue| {
                        var_issue_to_error(issue, source_path, Some(entry.line), "# @cookie-jar")
                    })?;
                    cookie_jar = Some(resolve_rel_path(base_dir, &interp_val));
                } else if mode == TransportMode::Curl
                    && let Some(raw_flag) = key.strip_prefix("curl-")
                {
                    let cli_flag = format_curl_option_name(raw_flag);
                    for entry in entries {
                        let val = if entry.value.is_empty() {
                            None
                        } else {
                            let interp_val = interp(&entry.value).map_err(|issue| {
                                var_issue_to_error(
                                    issue,
                                    source_path,
                                    Some(entry.line),
                                    &format!("# @{key}"),
                                )
                            })?;
                            Some(interp_val)
                        };
                        curl_flags.push(CurlFlag {
                            flag: cli_flag.clone(),
                            value: val,
                        });
                    }
                }
            }
        }
    }

    // 9b. Collect gRPC-only local schema directives (`# @proto`, `# @proto-import`, `# @protoset`)
    let mut grpc_schema = GrpcSchemaConfig::default();
    if protocol == Protocol::Grpc {
        for src in &assert_sources {
            for (meta_key, dest) in [
                ("proto", &mut grpc_schema.proto_files),
                ("proto-import", &mut grpc_schema.import_paths),
                ("protoset", &mut grpc_schema.protoset_files),
            ] {
                if let Some(entries) = src.metadata.get(meta_key) {
                    for entry in entries {
                        let interp_val = interp(&entry.value).map_err(|issue| {
                            var_issue_to_error(
                                issue,
                                source_path,
                                Some(entry.line),
                                &format!("# @{meta_key}"),
                            )
                        })?;
                        let trimmed = interp_val.trim();
                        if trimmed.is_empty() {
                            return Err(NuntioError::Resolution {
                                path: source_path.to_path_buf(),
                                line: Some(entry.line),
                                field: format!("# @{meta_key}"),
                                detail: format!(
                                    "# @{meta_key} resolved to an empty path after interpolation"
                                ),
                            });
                        }
                        let resolved_path = resolve_rel_path(base_dir, trimmed);
                        if !dest.contains(&resolved_path) {
                            dest.push(resolved_path);
                        }
                    }
                }
            }
        }
    }

    for s in chained_secrets.into_inner() {
        let trimmed = s.trim();
        if trimmed.len() >= 3 && !tracked_secrets.iter().any(|x| x == trimmed) {
            tracked_secrets.push(trimmed.to_string());
        }
    }

    let mut request = match protocol {
        Protocol::Http => ResolvedRequest::http(
            block.name.clone(),
            method_upper,
            resolved_http_url.expect("HTTP URL resolved"),
            http_version,
            final_headers,
            body_bytes,
            curl_flags,
            cookie_jar,
        ),
        Protocol::Grpc => {
            let target = match resolved_grpc_target.expect("gRPC target resolved") {
                ResolvedTarget::Grpc { target, .. } => ResolvedTarget::Grpc {
                    target,
                    schema: grpc_schema,
                },
                other => other,
            };
            ResolvedRequest {
                name: block.name.clone(),
                target,
                headers: final_headers,
                body: body_bytes,
                secret_values: Vec::new(),
            }
        }
    };
    request.secret_values = tracked_secrets;

    Ok(ResolvedExecutionPlan {
        request,
        assertions,
        redirect,
        jq_filter,
    })
}

/// Format a resolved HTTP request as a POSIX-quoted `curl` command for clipboard copy.
/// Masks sensitive URL credentials and header values when `redact_secrets` is true.
/// Rejects gRPC requests cleanly.
pub fn format_as_curl(req: &ResolvedRequest, redact_secrets: bool) -> Result<String, NuntioError> {
    let ResolvedTarget::Http { method, url, .. } = &req.target else {
        return Err(NuntioError::InvalidArgument(
            "Copy as curl is not available for gRPC requests.".to_string(),
        ));
    };
    let mut parts = vec!["curl".to_string(), "-X".to_string(), method.clone()];
    let display_url = if redact_secrets {
        redact_url(url)
    } else {
        url.clone()
    };
    parts.push(shell_quote(&display_url));

    for h in &req.headers {
        let val = if redact_secrets {
            redact_header_value(&h.name, &h.value)
        } else {
            h.value.clone()
        };
        parts.push("-H".to_string());
        parts.push(shell_quote(&format!("{}: {val}", h.name)));
    }

    if !req.body.is_empty() {
        if let Ok(text) = std::str::from_utf8(&req.body) {
            parts.push("--data-raw".to_string());
            parts.push(shell_quote(text));
        } else {
            parts.push(format!("# <binary body: {} bytes omitted>", req.body.len()));
        }
    }

    Ok(parts.join(" "))
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'/' | b':' | b'?' | b'=' | b'&' | b'%'
                )
        })
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::GrpcSecurity;

    #[test]
    fn resolved_request_debug_redacts_secrets_and_format_as_curl_rejects_grpc() {
        let mut http_req = ResolvedRequest::http(
            Some("secret_http".into()),
            "POST",
            "https://alice:sentinel-pass-1@api.example.com/v1?api_key=sentinel-key-2",
            None,
            vec![ResolvedHeader {
                name: "Authorization".into(),
                value: "Bearer sentinel-tok-3".into(),
            }],
            b"{\"password\":\"sentinel-body-4\"}".to_vec(),
            Vec::new(),
            None,
        );
        http_req.secret_values.push("sentinel-var-5".into());

        let dbg = format!("{http_req:?}");
        for s in [
            "sentinel-pass-1",
            "sentinel-key-2",
            "sentinel-tok-3",
            "sentinel-body-4",
            "sentinel-var-5",
        ] {
            assert!(!dbg.contains(s), "Debug leaked secret {s}: {dbg}");
        }

        let curl_cmd = format_as_curl(&http_req, true).unwrap();
        assert!(curl_cmd.starts_with("curl -X POST "));
        assert!(!curl_cmd.contains("sentinel-pass-1"));
        assert!(!curl_cmd.contains("sentinel-tok-3"));

        let grpc_req = ResolvedRequest::grpc(
            Some("hello".into()),
            GrpcTarget {
                authority: "localhost:50051".into(),
                security: GrpcSecurity::Plaintext,
                service: "helloworld.Greeter".into(),
                method: "SayHello".into(),
            },
            vec![ResolvedHeader {
                name: "authorization".into(),
                value: "Bearer sentinel-grpc-6".into(),
            }],
            br#"{"name":"Ada"}"#.to_vec(),
        );
        let grpc_dbg = format!("{grpc_req:?}");
        assert!(!grpc_dbg.contains("sentinel-grpc-6"));
        let curl_err = format_as_curl(&grpc_req, true).unwrap_err();
        assert_eq!(
            curl_err.to_string(),
            "Copy as curl is not available for gRPC requests."
        );
    }

    #[test]
    fn resolves_grpc_targets_repeated_metadata_binary_metadata_and_empty_body() {
        let doc = crate::document::parse_document(
            "\
@grpc_host = grpcs://api.Example.com
@grpc_svc = helloworld.Greeter
@token = sentinel-bearer-42

### Shared
x-shared: from-shared
x-tag: shared-a
x-tag: shared-b

### Say hello
# @name hello
# @assert status == OK
# @assert status >= 0
GRPC {{grpc_host}}/{{grpc_svc}}/SayHello
Authorization: Bearer {{token}}
x-tag: block-one
X-Tag: block-two
X-Trace-Bin: aGVsbG8

",
        );
        let env = ResolvedEnv::default();
        let path = PathBuf::from("grpc.http");
        let block = &doc.blocks[1];
        assert_eq!(block.protocol, Protocol::Grpc);

        let plan =
            resolve_request_plan(&doc, block, &env, &path, &ResolveContext::default()).unwrap();
        let req = &plan.request;
        assert_eq!(req.protocol(), Protocol::Grpc);
        assert_eq!(
            req.grpc_target(),
            Some(&GrpcTarget {
                authority: "api.example.com:443".into(),
                security: GrpcSecurity::Tls,
                service: "helloworld.Greeter".into(),
                method: "SayHello".into(),
            })
        );
        // Empty body defaults to {}
        assert_eq!(req.body, b"{}");
        // Shared repeated keys preserved when not overridden; block repeated keys override shared tier cleanly
        assert_eq!(
            req.headers,
            vec![
                ResolvedHeader {
                    name: "x-shared".into(),
                    value: "from-shared".into(),
                },
                ResolvedHeader {
                    name: "authorization".into(),
                    value: "Bearer sentinel-bearer-42".into(),
                },
                ResolvedHeader {
                    name: "x-tag".into(),
                    value: "block-one".into(),
                },
                ResolvedHeader {
                    name: "x-tag".into(),
                    value: "block-two".into(),
                },
                ResolvedHeader {
                    name: "x-trace-bin".into(),
                    value: "aGVsbG8=".into(),
                },
            ]
        );
        // Sensitive variable tracked for request-scoped scrubbing
        assert!(req.secret_scrubber().contains_secret("sentinel-bearer-42"));
    }

    #[test]
    fn rejects_invalid_grpc_directives_http_version_reserved_metadata_and_symbolic_ordering() {
        let env = ResolvedEnv::default();
        let path = PathBuf::from("bad_grpc.http");

        // Inherited HTTP-only directive from ### Shared must fail for GRPC
        let shared_cookie = crate::document::parse_document(
            "### Shared\n# @cookie-jar ./c.jar\n\n### Call\nGRPC localhost:50051/pkg.Svc/Call\n",
        );
        let err =
            resolve_request(&shared_cookie, &shared_cookie.blocks[1], &env, &path).unwrap_err();
        assert_eq!(err.exit_code(), crate::error::exit_code::INVALID_INPUT);
        assert!(err.to_string().contains("cookie-jar"));

        // HTTP version suffix rejected on GRPC line
        let http_ver =
            crate::document::parse_document("GRPC localhost:50051/pkg.Svc/Call HTTP/2\n");
        let err = resolve_request(&http_ver, &http_ver.blocks[0], &env, &path).unwrap_err();
        assert!(err.to_string().contains("HTTP version suffix"));

        // Reserved metadata key rejected (including HTTP/2 pseudo-header)
        let reserved = crate::document::parse_document(
            "GRPC localhost:50051/pkg.Svc/Call\n:authority: evil.example\n",
        );
        let err = resolve_request(&reserved, &reserved.blocks[0], &env, &path).unwrap_err();
        assert!(err.to_string().contains("pseudo-header"));

        let ct = crate::document::parse_document(
            "GRPC localhost:50051/pkg.Svc/Call\ncontent-type: application/grpc\n",
        );
        let err = resolve_request(&ct, &ct.blocks[0], &env, &path).unwrap_err();
        assert!(err.to_string().contains("reserved"));

        // Symbolic ordering status assertion rejected
        let sym_ord = crate::document::parse_document(
            "# @assert status >= OK\nGRPC localhost:50051/pkg.Svc/Call\n",
        );
        let err = resolve_request(&sym_ord, &sym_ord.blocks[0], &env, &path).unwrap_err();
        assert!(err.to_string().contains("symbolic name"));

        // Curl transport rejected for GRPC
        let valid = crate::document::parse_document("GRPC localhost:50051/pkg.Svc/Call\n");
        let err =
            resolve_request_with_mode(&valid, &valid.blocks[0], &env, &path, TransportMode::Curl)
                .unwrap_err();
        assert_eq!(err.exit_code(), crate::error::exit_code::INVALID_INPUT);
        assert!(err.to_string().contains("curl"));

        // HTTP block cannot use grpc:// scheme
        let http_grpc_scheme =
            crate::document::parse_document("GET grpc://localhost:50051/pkg.Svc/Call\n");
        let err = resolve_request(&http_grpc_scheme, &http_grpc_scheme.blocks[0], &env, &path)
            .unwrap_err();
        assert!(err.to_string().contains("unsupported URL scheme"));

        // Direct # @proto / # @proto-import / # @protoset on an HTTP block must fail clearly
        for dir in [
            "# @proto ./a.proto",
            "# @proto-import ./p",
            "# @protoset ./a.pb",
        ] {
            let doc =
                crate::document::parse_document(&format!("{dir}\nGET https://example.com/ok\n"));
            let err = resolve_request(&doc, &doc.blocks[0], &env, &path).unwrap_err();
            assert_eq!(err.exit_code(), crate::error::exit_code::INVALID_INPUT);
            assert!(err.to_string().contains("gRPC-only"));
        }

        // Empty # @proto / # @proto-import / # @protoset on GRPC must fail with source line
        for dir in ["# @proto", "# @proto-import", "# @protoset"] {
            let doc = crate::document::parse_document(&format!(
                "### Bad\n{dir}\nGRPC localhost:50051/pkg.Svc/Call\n"
            ));
            let err = resolve_request(&doc, &doc.blocks[0], &env, &path).unwrap_err();
            assert_eq!(err.exit_code(), crate::error::exit_code::INVALID_INPUT);
            assert!(err.to_string().contains(":2:"));
        }
    }

    #[test]
    fn resolves_local_proto_and_protoset_directives_with_shared_inheritance_and_mixed_http() {
        let env = ResolvedEnv::default();
        let path = PathBuf::from("/workspace/requests/api.http");
        let doc = crate::document::parse_document(
            "\
@proto_dir = ../protos

### Shared
# @proto {{proto_dir}}/common.proto
# @proto-import {{proto_dir}}

### Login HTTP
# @name login
POST https://example.com/login

{}

### SayHello gRPC
# @name hello
# @proto ./local/echo.proto
# @protoset ./local/extra.pb
GRPC localhost:50051/pkg.Svc/SayHello

{}
",
        );

        // HTTP block in mixed document ignores shared # @proto / # @proto-import cleanly
        let http_req = resolve_request(&doc, &doc.blocks[1], &env, &path).unwrap();
        assert_eq!(http_req.protocol(), Protocol::Http);
        assert!(http_req.grpc_schema().is_none());

        // GRPC block inherits shared + block schema paths resolved relative to the .http directory
        let grpc_req = resolve_request(&doc, &doc.blocks[2], &env, &path).unwrap();
        assert_eq!(grpc_req.protocol(), Protocol::Grpc);
        let schema = grpc_req.grpc_schema().unwrap();
        assert!(schema.has_local_schema());
        assert_eq!(
            schema.proto_files,
            vec![
                PathBuf::from("/workspace/requests/../protos/common.proto"),
                PathBuf::from("/workspace/requests/./local/echo.proto"),
            ]
        );
        assert_eq!(
            schema.import_paths,
            vec![PathBuf::from("/workspace/requests/../protos")]
        );
        assert_eq!(
            schema.protoset_files,
            vec![PathBuf::from("/workspace/requests/./local/extra.pb")]
        );
    }
}
