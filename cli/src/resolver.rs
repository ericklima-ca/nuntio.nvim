use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use http::{HeaderName, HeaderValue, Method, Version};
use url::Url;

use crate::curl::validate_curl_flag;
use crate::document::{BodyLine, ParsedDocument, RequestBlock};
use crate::env::ResolvedEnv;
use crate::error::NuntioError;
use crate::redact::redact_url;
use crate::transport::TransportMode;
use crate::vars::{DEFAULT_MAX_DEPTH, VarIssue, interpolate_strict};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRequest {
    pub name: Option<String>,
    pub method: String,
    pub url: String,
    pub http_version: Option<Version>,
    pub headers: Vec<ResolvedHeader>,
    pub body: Vec<u8>,
    pub curl_flags: Vec<CurlFlag>,
    pub cookie_jar: Option<PathBuf>,
}

impl ResolvedRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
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

        // `# @no-cookie-jar` is already satisfied because standalone transports do not
        // persist cookies by default.
        if key == "no-cookie-jar" {
            continue;
        }

        if mode == TransportMode::Curl {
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

        let detail = match key.as_str() {
            "assert" => "assertions (# @assert) are not yet supported in this release".to_string(),
            "prompt" | "secret" => {
                "interactive prompts (# @prompt / # @secret) are not yet supported in this release"
                    .to_string()
            }
            "env-json-key" | "env-header-key" => {
                "response variable exports are not yet supported in this release".to_string()
            }
            "jq" => "jq response filtering (# @jq) is not yet supported in this release".to_string(),
            "cookie-jar" => {
                "cookie jar persistence (# @cookie-jar) is not supported by the native transport (use --transport curl)"
                    .to_string()
            }
            "load" | "data" | "scenario" | "steps" | "think" | "load-mix" => {
                "load-testing directives are not supported by `nuntio run`".to_string()
            }
            k if k.starts_with("curl-") => {
                let raw_flag = &k[5..];
                let cli_flag = format_curl_option_name(raw_flag);
                format!(
                    "curl option '{cli_flag}' is incompatible with native transport (use --transport curl)"
                )
            }
            _ => format!("directive '{feature}' is not supported in this release"),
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

fn check_embedded_body_file_includes(
    body_lines: &[BodyLine],
    source_path: &Path,
) -> Result<(), NuntioError> {
    for bl in body_lines {
        let trimmed = bl.text.trim();
        if let Some(rest) = trimmed.strip_prefix('<') {
            let after = rest.strip_prefix('@').unwrap_or(rest);
            if after.starts_with(|c: char| c.is_ascii_whitespace()) {
                let target = after.trim();
                if !target.is_empty() && !target.starts_with("{%") {
                    let feature = if rest.starts_with('@') { "<@" } else { "<" };
                    return Err(NuntioError::UnsupportedFeature {
                        path: source_path.to_path_buf(),
                        line: bl.line,
                        feature: feature.to_string(),
                        detail: "file body includes are not yet supported in this release"
                            .to_string(),
                    });
                }
            }
        }
    }
    Ok(())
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
        } => NuntioError::UnsupportedFeature {
            path: source_path.to_path_buf(),
            line: line.unwrap_or(1),
            feature: format!("{{{{{expression}}}}}"),
            detail: format!(
                "request chaining reference to '{request_name}' in {field} is not yet supported in this release"
            ),
        },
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

/// Resolve and validate a selected request block for the default `native` transport.
pub fn resolve_request(
    doc: &ParsedDocument,
    block: &RequestBlock,
    env: &ResolvedEnv,
    source_path: &Path,
) -> Result<ResolvedRequest, NuntioError> {
    resolve_request_with_mode(doc, block, env, source_path, TransportMode::Native)
}

/// Completely resolve and validate a selected request block before opening any
/// network connection, enforcing transport-specific directive compatibility.
pub fn resolve_request_with_mode(
    doc: &ParsedDocument,
    block: &RequestBlock,
    env: &ResolvedEnv,
    source_path: &Path,
    mode: TransportMode,
) -> Result<ResolvedRequest, NuntioError> {
    let shared_block = doc.shared_block();

    // 1. Pre-flight check for unsupported features on shared block and selected block
    if let Some(shared) = shared_block {
        check_unsupported_metadata(shared, source_path, mode)?;
        if let Some(redir) = &shared.redirect {
            return Err(NuntioError::UnsupportedFeature {
                path: source_path.to_path_buf(),
                line: redir.line,
                feature: if redir.overwrite { ">>!" } else { ">>" }.to_string(),
                detail: "response file exports are not yet supported in this release".to_string(),
            });
        }
        if let Some(bf) = &shared.body_file {
            return Err(NuntioError::UnsupportedFeature {
                path: source_path.to_path_buf(),
                line: bf.line,
                feature: if bf.raw { "<@" } else { "<" }.to_string(),
                detail: "file body includes are not yet supported in this release".to_string(),
            });
        }
    }

    check_unsupported_metadata(block, source_path, mode)?;

    if let Some(redir) = &block.redirect {
        return Err(NuntioError::UnsupportedFeature {
            path: source_path.to_path_buf(),
            line: redir.line,
            feature: if redir.overwrite { ">>!" } else { ">>" }.to_string(),
            detail: "response file exports are not yet supported in this release".to_string(),
        });
    }

    if let Some(bf) = &block.body_file {
        return Err(NuntioError::UnsupportedFeature {
            path: source_path.to_path_buf(),
            line: bf.line,
            feature: if bf.raw { "<@" } else { "<" }.to_string(),
            detail: "file body includes are not yet supported in this release".to_string(),
        });
    }

    check_embedded_body_file_includes(&block.body_lines, source_path)?;

    let http_version = parse_http_version(
        block.http_version.as_deref(),
        source_path,
        block.icon_line,
        mode,
    )?;

    // Validate HTTP method
    let method_upper = block.method.to_ascii_uppercase();
    if Method::from_bytes(method_upper.as_bytes()).is_err() {
        return Err(NuntioError::Resolution {
            path: source_path.to_path_buf(),
            line: Some(block.icon_line),
            field: "method".to_string(),
            detail: format!("invalid HTTP method '{method_upper}'"),
        });
    }

    // 2. Merge in-file variables: document -> shared -> selected block
    let in_file_vars = merge_variables(doc, shared_block, block);

    // 3. Interpolate and validate URL
    let mut resolved_url =
        interpolate_strict(&block.url, &in_file_vars, &env.vars, DEFAULT_MAX_DEPTH)
            .map_err(|issue| var_issue_to_error(issue, source_path, Some(block.icon_line), "url"))?;
    resolved_url = resolved_url.replace(' ', "%20");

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

    // 4. Merge headers case-insensitively: env default_headers -> shared -> block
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

    // Interpolate and validate header names and values
    let mut resolved_headers: Vec<SourcedHeader> = Vec::new();
    for h in raw_headers {
        let interp_name = interpolate_strict(&h.name, &in_file_vars, &env.vars, DEFAULT_MAX_DEPTH)
            .map_err(|issue| {
                var_issue_to_error(issue, &h.source_path, h.line, "header name")
            })?;
        let header_field = safe_header_label(&interp_name);
        let interp_value =
            interpolate_strict(&h.value, &in_file_vars, &env.vars, DEFAULT_MAX_DEPTH).map_err(
                |issue| var_issue_to_error(issue, &h.source_path, h.line, &header_field),
            )?;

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
                detail: "header value contains invalid HTTP header bytes or control characters"
                    .to_string(),
            });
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

    // 5. Reject simplified multipart/form-data before sending
    let content_type_val = resolved_headers
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case("content-type"))
        .map(|h| h.value.as_str());
    if let Some(ct) = content_type_val {
        let ct_lower = ct.to_ascii_lowercase();
        let trimmed_raw_body = block.body.trim();
        let is_multipart = ct_lower.contains("multipart/form-data");
        let is_raw_multipart =
            is_multipart && (trimmed_raw_body.starts_with("--") || ct_lower.contains("boundary="));
        if is_multipart && !is_raw_multipart && !trimmed_raw_body.is_empty() {
            let line = block
                .body_lines
                .first()
                .map(|bl| bl.line)
                .unwrap_or(block.icon_line);
            return Err(NuntioError::UnsupportedFeature {
                path: source_path.to_path_buf(),
                line,
                feature: "multipart/form-data".to_string(),
                detail: "simplified multipart form-data syntax is not yet supported in this release"
                    .to_string(),
            });
        }
    }

    // 6. Interpolate inline body
    let resolved_body =
        interpolate_strict(&block.body, &in_file_vars, &env.vars, DEFAULT_MAX_DEPTH).map_err(
            |issue| {
                let expr = issue_expr(&issue);
                let line = locate_placeholder_line(&block.body_lines, expr)
                    .or(Some(block.icon_line));
                var_issue_to_error(issue, source_path, line, "body")
            },
        )?;

    // 7. Auto-infer Content-Type if unspecified and body is non-empty
    let mut final_headers: Vec<ResolvedHeader> = resolved_headers
        .into_iter()
        .map(|h| ResolvedHeader {
            name: h.name,
            value: h.value,
        })
        .collect();

    let has_content_type = final_headers
        .iter()
        .any(|h| h.name.eq_ignore_ascii_case("content-type"));

    if !has_content_type && !resolved_body.is_empty() {
        let trimmed_body = resolved_body.trim();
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

    // 8. Collect curl flags & cookie-jar when running with `--transport curl`
    let mut curl_flags = Vec::new();
    let mut cookie_jar = None;
    if mode == TransportMode::Curl {
        let sources: Vec<&RequestBlock> = shared_block
            .into_iter()
            .chain(std::iter::once(block))
            .collect();
        let req_dir = source_path.parent().unwrap_or_else(|| Path::new("."));
        let disabled_cookie_jar = block.metadata.contains_key("no-cookie-jar");

        for src in sources {
            for (key, entries) in &src.metadata {
                if let Some(raw_flag) = key.strip_prefix("curl-") {
                    let cli_flag = format_curl_option_name(raw_flag);
                    for entry in entries {
                        let val = if entry.value.is_empty() {
                            None
                        } else {
                            let interp = interpolate_strict(
                                &entry.value,
                                &in_file_vars,
                                &env.vars,
                                DEFAULT_MAX_DEPTH,
                            )
                            .map_err(|issue| {
                                var_issue_to_error(
                                    issue,
                                    source_path,
                                    Some(entry.line),
                                    &format!("# @{key}"),
                                )
                            })?;
                            Some(interp)
                        };
                        curl_flags.push(CurlFlag {
                            flag: cli_flag.clone(),
                            value: val,
                        });
                    }
                } else if key == "cookie-jar" && !disabled_cookie_jar
                    && let Some(entry) = entries.last()
                    && !entry.value.is_empty()
                {
                    let interp = interpolate_strict(
                        &entry.value,
                        &in_file_vars,
                        &env.vars,
                        DEFAULT_MAX_DEPTH,
                    )
                    .map_err(|issue| {
                        var_issue_to_error(
                            issue,
                            source_path,
                            Some(entry.line),
                            "# @cookie-jar",
                        )
                    })?;
                    let jar_path = PathBuf::from(&interp);
                    cookie_jar = Some(if jar_path.is_absolute() {
                        jar_path
                    } else {
                        req_dir.join(jar_path)
                    });
                }
            }
        }
    }

    Ok(ResolvedRequest {
        name: block.name.clone(),
        method: method_upper,
        url: resolved_url,
        http_version,
        headers: final_headers,
        body: resolved_body.into_bytes(),
        curl_flags,
        cookie_jar,
    })
}
