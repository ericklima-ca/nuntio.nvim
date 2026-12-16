use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};

use crate::app::paths::{AppPaths, canonicalize_best_effort, ensure_private_dir, write_atomic};
use crate::error::NuntioError;

/// Maximum remote OpenAPI specification size downloaded by the interactive importer (10 MiB).
pub const MAX_REMOTE_SPEC_BYTES: usize = 10 * 1024 * 1024;

/// Returns `true` when `raw` looks like an `http://` or `https://` URL.
pub fn is_http_url(raw: &str) -> bool {
    let t = raw.trim();
    t.len() >= 7
        && (t[..7].eq_ignore_ascii_case("http://")
            || (t.len() >= 8 && t[..8].eq_ignore_ascii_case("https://")))
}

/// Standard OpenAPI / Swagger filenames auto-discovered in a workspace (matches `nuntio.nvim`).
pub const CANDIDATE_FILES: &[&str] = &[
    "openapi.json",
    "openapi.yaml",
    "openapi.yml",
    "swagger.json",
    "swagger.yaml",
    "swagger.yml",
    "docs/openapi.json",
    "docs/openapi.yaml",
    "docs/openapi.yml",
    "api/openapi.json",
    "api/openapi.yaml",
    "api/openapi.yml",
];

const HTTP_METHODS_ORDER: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];

#[derive(Debug, Clone, Serialize)]
pub struct OpenApiParam {
    pub name: String,
    pub location: String,
    pub required: bool,
    pub description: String,
    pub schema_type: String,
    pub example: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenApiRequestBody {
    pub content_type: String,
    pub required: bool,
    pub example_json: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenApiResponseInfo {
    pub status: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenApiEndpoint {
    pub method: String,
    pub path: String,
    pub summary: String,
    pub description: String,
    pub operation_id: Option<String>,
    pub tags: Vec<String>,
    pub deprecated: bool,
    pub parameters: Vec<OpenApiParam>,
    pub request_body: Option<OpenApiRequestBody>,
    pub responses: Vec<OpenApiResponseInfo>,
    pub requires_auth: bool,
    pub base_url: String,
}

impl OpenApiEndpoint {
    /// Generate a ready-to-run `.http` request block for this OpenAPI endpoint.
    pub fn to_http_snippet(&self, prefer_base_var: bool) -> String {
        let mut lines = Vec::new();
        let heading = if !self.summary.is_empty() {
            format!("{} {} - {}", self.method, self.path, self.summary)
        } else if let Some(op) = &self.operation_id {
            format!("{} {} ({op})", self.method, self.path)
        } else {
            format!("{} {}", self.method, self.path)
        };
        lines.push(format!("### {heading}"));
        if let Some(op) = &self.operation_id
            && !op.is_empty()
        {
            let safe_name: String = op
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            lines.push(format!("# @name {safe_name}"));
        }

        // Convert `{id}` path params to `{{id}}` placeholders
        let mut templated_path = self.path.clone();
        for p in self.parameters.iter().filter(|p| p.location == "path") {
            let brace = format!("{{{}}}", p.name);
            let replacement = p
                .example
                .clone()
                .unwrap_or_else(|| format!("{{{{{}}}}}", p.name));
            templated_path = templated_path.replace(&brace, &replacement);
        }

        let query_parts: Vec<String> = self
            .parameters
            .iter()
            .filter(|p| p.location == "query")
            .map(|p| {
                let val = p
                    .example
                    .clone()
                    .unwrap_or_else(|| format!("{{{{{}}}}}", p.name));
                format!("{}={val}", p.name)
            })
            .collect();
        let query_suffix = if query_parts.is_empty() {
            String::new()
        } else {
            format!("?{}", query_parts.join("&"))
        };

        let base = if prefer_base_var || self.base_url.is_empty() {
            "{{baseUrl}}".to_string()
        } else {
            self.base_url.trim_end_matches('/').to_string()
        };
        lines.push(format!(
            "{} {base}{templated_path}{query_suffix}",
            self.method
        ));
        lines.push("Accept: application/json".to_string());

        if self.requires_auth {
            lines.push("Authorization: Bearer {{TOKEN}}".to_string());
        }
        for p in self.parameters.iter().filter(|p| p.location == "header") {
            let val = p
                .example
                .clone()
                .unwrap_or_else(|| format!("{{{{{}}}}}", p.name));
            lines.push(format!("{}: {val}", p.name));
        }

        if let Some(rb) = &self.request_body {
            lines.push(format!("Content-Type: {}", rb.content_type));
            if let Some(body) = &rb.example_json {
                lines.push(String::new());
                lines.push(body.clone());
            }
        }

        lines.join("\n")
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OpenApiSpec {
    pub title: String,
    pub version: String,
    pub spec_version: String,
    pub source_path: PathBuf,
    pub base_url: String,
    pub endpoints: Vec<OpenApiEndpoint>,
}

/// Discover an OpenAPI spec path in `root_dir`, honoring explicit config/directive path first.
pub fn discover_spec_path(
    root_dir: &Path,
    explicit_path: Option<&str>,
    doc_base_dir: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = explicit_path
        && !raw.trim().is_empty()
    {
        let p = Path::new(raw.trim());
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else if let Some(base) = doc_base_dir {
            let doc_rel = base.join(p);
            if doc_rel.is_file() {
                doc_rel
            } else {
                root_dir.join(p)
            }
        } else {
            root_dir.join(p)
        };
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    for rel in CANDIDATE_FILES {
        let candidate = root_dir.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Load and parse an OpenAPI 3.x or Swagger 2.0 JSON/YAML specification file.
pub fn load_spec_file(path: &Path) -> Result<OpenApiSpec, NuntioError> {
    let raw = fs::read_to_string(path).map_err(|e| NuntioError::Io {
        path: path.to_path_buf(),
        message: format!("failed to read OpenAPI spec: {e}"),
    })?;
    parse_spec_str(&raw, path, None)
}

/// Parse an OpenAPI 3.x or Swagger 2.0 JSON/YAML specification from raw text.
///
/// When `source_url` is provided (e.g. from fetching a remote spec), relative server
/// URLs like `servers: [{ url: "/api/v3" }]` or Swagger 2.0 specs omitting `host` are
/// automatically resolved against the spec URL's origin so generated requests can run immediately.
pub fn parse_spec_str(
    raw: &str,
    source_path: &Path,
    source_url: Option<&str>,
) -> Result<OpenApiSpec, NuntioError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(NuntioError::InvalidArgument(format!(
            "OpenAPI spec '{}' is empty",
            source_path.display()
        )));
    }

    let doc: Value = if trimmed.starts_with('{') {
        serde_json::from_str(trimmed).map_err(|e| {
            NuntioError::InvalidArgument(format!(
                "invalid OpenAPI JSON in '{}': {e}",
                source_path.display()
            ))
        })?
    } else {
        parse_yaml_to_json(trimmed).map_err(|e| {
            NuntioError::InvalidArgument(format!(
                "invalid OpenAPI YAML in '{}': {e}",
                source_path.display()
            ))
        })?
    };

    let mut spec = parse_spec_value(&doc, source_path)?;
    if let Some(url_str) = source_url {
        resolve_relative_base_url(&mut spec, &doc, url_str);
    }
    Ok(spec)
}

/// Fetch and parse a remote OpenAPI 3.x or Swagger 2.0 specification from an `http://` or `https://` URL.
pub async fn fetch_remote_spec(raw_url: &str) -> Result<OpenApiSpec, NuntioError> {
    let (spec, _, _) = fetch_remote_spec_with_raw(raw_url).await?;
    Ok(spec)
}

/// Fetch and parse a remote OpenAPI spec, returning `(spec, final_url, raw_body)` so callers can
/// persist the raw spec in `~/.cache/nuntio/openapi/` for instant offline reloads.
pub async fn fetch_remote_spec_with_raw(
    raw_url: &str,
) -> Result<(OpenApiSpec, String, String), NuntioError> {
    let trimmed = raw_url.trim();
    let parsed = url::Url::parse(trimmed).map_err(|e| {
        NuntioError::InvalidArgument(format!("invalid OpenAPI URL '{trimmed}': {e}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(NuntioError::InvalidArgument(format!(
            "OpenAPI URL must use http:// or https:// (got '{}')",
            parsed.scheme()
        )));
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("nuntio/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| NuntioError::Io {
            path: PathBuf::from(trimmed),
            message: format!("failed to initialize HTTP client: {e}"),
        })?;

    let mut response = client
        .get(parsed)
        .header(
            reqwest::header::ACCEPT,
            "application/json, application/yaml, text/yaml, */*",
        )
        .send()
        .await
        .map_err(|e| NuntioError::Io {
            path: PathBuf::from(trimmed),
            message: format!("failed to fetch OpenAPI spec: {e}"),
        })?;

    if !response.status().is_success() {
        return Err(NuntioError::Io {
            path: PathBuf::from(trimmed),
            message: format!("HTTP {} fetching OpenAPI spec", response.status()),
        });
    }

    if let Some(len) = response.content_length()
        && len as usize > MAX_REMOTE_SPEC_BYTES
    {
        return Err(NuntioError::InvalidArgument(format!(
            "remote OpenAPI spec exceeds maximum size of {} MiB",
            MAX_REMOTE_SPEC_BYTES / (1024 * 1024)
        )));
    }

    let final_url = response.url().to_string();
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| NuntioError::Io {
        path: PathBuf::from(trimmed),
        message: format!("failed reading OpenAPI response body: {e}"),
    })? {
        if bytes.len().saturating_add(chunk.len()) > MAX_REMOTE_SPEC_BYTES {
            return Err(NuntioError::InvalidArgument(format!(
                "remote OpenAPI spec exceeds maximum size of {} MiB",
                MAX_REMOTE_SPEC_BYTES / (1024 * 1024)
            )));
        }
        bytes.extend_from_slice(&chunk);
    }

    let raw_text = String::from_utf8(bytes).map_err(|_| {
        NuntioError::InvalidArgument(format!(
            "remote OpenAPI spec at '{trimmed}' is not valid UTF-8 text"
        ))
    })?;

    let spec = parse_spec_str(&raw_text, Path::new(trimmed), Some(&final_url))?;
    Ok((spec, final_url, raw_text))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedRemoteSpec {
    source_url: String,
    final_url: String,
    raw_body: String,
}

/// Returns a safe, credential-free OpenAPI source string suitable for persisting in `session.json`.
///
/// Refuses to persist URLs containing embedded userinfo (`user:pass@host`) or sensitive query
/// parameters (`token`, `api_key`, `secret`, `auth`, `password`, `key`).
pub fn sanitize_openapi_source_for_session(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_http_url(trimmed) {
        let parsed = url::Url::parse(trimmed).ok()?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return None;
        }
        for (k, _) in parsed.query_pairs() {
            let kl = k.to_ascii_lowercase();
            if kl.contains("token")
                || kl.contains("secret")
                || kl.contains("password")
                || kl.contains("apikey")
                || kl.contains("api_key")
                || kl == "key"
                || kl == "auth"
            {
                return None;
            }
        }
        Some(trimmed.to_string())
    } else {
        Some(
            canonicalize_best_effort(Path::new(trimmed))
                .display()
                .to_string(),
        )
    }
}

/// Deterministic cache file path under `~/.cache/nuntio/openapi/` for a remote spec URL.
pub fn openapi_cache_path(paths: &AppPaths, raw_url: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(raw_url.trim().as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    paths.openapi_cache_dir().join(format!("{hex}.json"))
}

/// Persist a fetched remote OpenAPI spec in the regenerable application cache (`~/.cache/nuntio/openapi/`).
/// Skips caching if the URL contains embedded credentials or sensitive query params.
pub fn save_cached_remote_spec(
    paths: &AppPaths,
    source_url: &str,
    final_url: &str,
    raw_body: &str,
) -> Result<(), NuntioError> {
    if sanitize_openapi_source_for_session(source_url).is_none() {
        return Ok(());
    }
    if raw_body.len() > MAX_REMOTE_SPEC_BYTES {
        return Ok(());
    }
    ensure_private_dir(&paths.openapi_cache_dir())?;
    let entry = CachedRemoteSpec {
        source_url: source_url.trim().to_string(),
        final_url: final_url.trim().to_string(),
        raw_body: raw_body.to_string(),
    };
    let bytes = serde_json::to_vec(&entry)
        .map_err(|e| NuntioError::Persistence(format!("failed to encode OpenAPI cache: {e}")))?;
    write_atomic(&openapi_cache_path(paths, source_url), &bytes)
}

/// Load a previously cached remote OpenAPI spec from `~/.cache/nuntio/openapi/` if present & valid.
pub fn load_cached_remote_spec(paths: &AppPaths, source_url: &str) -> Option<OpenApiSpec> {
    let path = openapi_cache_path(paths, source_url);
    let raw = fs::read_to_string(&path).ok()?;
    let cached: CachedRemoteSpec = serde_json::from_str(&raw).ok()?;
    if cached.source_url.trim() != source_url.trim() {
        return None;
    }
    parse_spec_str(
        &cached.raw_body,
        Path::new(&cached.source_url),
        Some(&cached.final_url),
    )
    .ok()
}

fn resolve_relative_base_url(spec: &mut OpenApiSpec, doc: &Value, source_url: &str) {
    let Ok(parsed) = url::Url::parse(source_url) else {
        return;
    };
    let Some(host) = parsed.host_str() else {
        return;
    };
    let origin = match parsed.port() {
        Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
        None => format!("{}://{host}", parsed.scheme()),
    };

    let current = spec.base_url.trim();
    let resolved = if current.is_empty() {
        let swagger_base_path = doc
            .as_object()
            .and_then(|o| o.get("basePath"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if swagger_base_path.is_empty() || swagger_base_path == "/" {
            origin
        } else if swagger_base_path.starts_with('/') {
            format!("{origin}{}", swagger_base_path.trim_end_matches('/'))
        } else {
            format!("{origin}/{}", swagger_base_path.trim_end_matches('/'))
        }
    } else if current.starts_with("{{") || current.contains("://") {
        return;
    } else if current.starts_with("//") {
        format!("{}:{}", parsed.scheme(), current.trim_end_matches('/'))
    } else if current.starts_with('/') {
        let trimmed_path = current.trim_end_matches('/');
        if trimmed_path.is_empty() {
            origin
        } else {
            format!("{origin}{trimmed_path}")
        }
    } else if let Ok(joined) = parsed.join(current) {
        joined.as_str().trim_end_matches('/').to_string()
    } else {
        return;
    };

    spec.base_url = resolved.clone();
    for ep in &mut spec.endpoints {
        ep.base_url = resolved.clone();
    }
}

pub fn parse_spec_value(doc: &Value, source_path: &Path) -> Result<OpenApiSpec, NuntioError> {
    let Some(obj) = doc.as_object() else {
        return Err(NuntioError::InvalidArgument(
            "OpenAPI document root must be an object".to_string(),
        ));
    };

    let spec_version = obj
        .get("openapi")
        .or_else(|| obj.get("swagger"))
        .and_then(Value::as_str)
        .unwrap_or("3.0.0")
        .to_string();

    if !obj.contains_key("openapi") && !obj.contains_key("swagger") && !obj.contains_key("paths") {
        return Err(NuntioError::InvalidArgument(
            "document does not appear to be an OpenAPI or Swagger specification (missing 'openapi'/'swagger'/'paths')"
                .to_string(),
        ));
    }

    let info = obj.get("info").and_then(Value::as_object);
    let title = info
        .and_then(|i| i.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("API Specification")
        .to_string();
    let version = info
        .and_then(|i| i.get("version"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let base_url = extract_base_url(obj);
    let global_auth = obj
        .get("security")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());

    let mut endpoints = Vec::new();
    if let Some(paths) = obj.get("paths").and_then(Value::as_object) {
        let mut sorted_paths: Vec<(&String, &Value)> = paths.iter().collect();
        sorted_paths.sort_by(|a, b| a.0.cmp(b.0));

        for (path_str, path_item) in sorted_paths {
            let Some(item_obj) = path_item.as_object() else {
                continue;
            };
            let shared_params = item_obj
                .get("parameters")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            for &method_upper in HTTP_METHODS_ORDER {
                let method_lower = method_upper.to_ascii_lowercase();
                let Some(op_val) = item_obj.get(&method_lower) else {
                    continue;
                };
                let Some(op_obj) = op_val.as_object() else {
                    continue;
                };

                let summary = op_obj
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let description = op_obj
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let operation_id = op_obj
                    .get("operationId")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let deprecated = op_obj
                    .get("deprecated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tags: Vec<String> = op_obj
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();

                let mut raw_params = shared_params.clone();
                if let Some(op_params) = op_obj.get("parameters").and_then(Value::as_array) {
                    raw_params.extend(op_params.iter().cloned());
                }

                let mut parameters = Vec::new();
                let mut swagger_body_schema: Option<Value> = None;
                let mut swagger_body_required = false;

                for p_val in &raw_params {
                    let resolved = resolve_schema(doc, p_val, 0, &mut BTreeSet::new());
                    let Some(p_obj) = resolved.as_object() else {
                        continue;
                    };
                    let location = p_obj
                        .get("in")
                        .and_then(Value::as_str)
                        .unwrap_or("query")
                        .to_string();
                    if location == "body" {
                        // Swagger 2.0 body parameter
                        swagger_body_required = p_obj
                            .get("required")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if let Some(sc) = p_obj.get("schema") {
                            swagger_body_schema =
                                Some(resolve_schema(doc, sc, 0, &mut BTreeSet::new()));
                        }
                        continue;
                    }
                    let Some(name) = p_obj.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let required = p_obj
                        .get("required")
                        .and_then(Value::as_bool)
                        .unwrap_or(location == "path");
                    let desc = p_obj
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let schema = p_obj
                        .get("schema")
                        .map(|s| resolve_schema(doc, s, 0, &mut BTreeSet::new()))
                        .unwrap_or_else(|| Value::Object(p_obj.clone()));
                    let schema_type = schema
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("string")
                        .to_string();
                    let example = p_obj
                        .get("example")
                        .or_else(|| schema.get("example"))
                        .or_else(|| schema.get("default"))
                        .and_then(value_to_inline_example);
                    parameters.push(OpenApiParam {
                        name: name.to_string(),
                        location,
                        required,
                        description: desc,
                        schema_type,
                        example,
                    });
                }

                // Request body (OpenAPI 3.x `requestBody` or Swagger 2.0 `in: body`)
                let request_body = if let Some(rb_raw) = op_obj.get("requestBody") {
                    let rb = resolve_schema(doc, rb_raw, 0, &mut BTreeSet::new());
                    let required = rb.get("required").and_then(Value::as_bool).unwrap_or(false);
                    rb.get("content")
                        .and_then(Value::as_object)
                        .and_then(|content| {
                            let (ct, media) = content
                                .get("application/json")
                                .map(|m| ("application/json".to_string(), m))
                                .or_else(|| content.iter().next().map(|(k, v)| (k.clone(), v)))?;
                            let example_val = media.get("example").cloned().or_else(|| {
                                media.get("schema").map(|s| {
                                    let r = resolve_schema(doc, s, 0, &mut BTreeSet::new());
                                    generate_schema_example(&r, 0)
                                })
                            });
                            let example_json = example_val.and_then(|v| {
                                if ct.contains("json") {
                                    serde_json::to_string_pretty(&v).ok()
                                } else {
                                    Some(v.to_string())
                                }
                            });
                            Some(OpenApiRequestBody {
                                content_type: ct,
                                required,
                                example_json,
                            })
                        })
                } else {
                    swagger_body_schema.map(|sc| {
                        let ex = generate_schema_example(&sc, 0);
                        OpenApiRequestBody {
                            content_type: "application/json".to_string(),
                            required: swagger_body_required,
                            example_json: serde_json::to_string_pretty(&ex).ok(),
                        }
                    })
                };

                let mut responses = Vec::new();
                if let Some(resps) = op_obj.get("responses").and_then(Value::as_object) {
                    for (code, rval) in resps {
                        let r = resolve_schema(doc, rval, 0, &mut BTreeSet::new());
                        let desc = r
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        responses.push(OpenApiResponseInfo {
                            status: code.clone(),
                            description: desc,
                        });
                    }
                }

                let requires_auth = match op_obj.get("security").and_then(Value::as_array) {
                    Some(arr) => !arr.is_empty(),
                    None => global_auth,
                };

                endpoints.push(OpenApiEndpoint {
                    method: method_upper.to_string(),
                    path: path_str.clone(),
                    summary,
                    description,
                    operation_id,
                    tags,
                    deprecated,
                    parameters,
                    request_body,
                    responses,
                    requires_auth,
                    base_url: base_url.clone(),
                });
            }
        }
    }

    Ok(OpenApiSpec {
        title,
        version,
        spec_version,
        source_path: source_path.to_path_buf(),
        base_url,
        endpoints,
    })
}

fn extract_base_url(obj: &Map<String, Value>) -> String {
    if let Some(servers) = obj.get("servers").and_then(Value::as_array)
        && let Some(url) = servers
            .first()
            .and_then(|s| s.get("url"))
            .and_then(Value::as_str)
        && !url.trim().is_empty()
    {
        return url.trim().to_string();
    }
    if let Some(host) = obj.get("host").and_then(Value::as_str)
        && !host.trim().is_empty()
    {
        let scheme = obj
            .get("schemes")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .unwrap_or("https");
        let base_path = obj.get("basePath").and_then(Value::as_str).unwrap_or("");
        return format!("{scheme}://{host}{base_path}");
    }
    String::new()
}

fn value_to_inline_example(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn resolve_json_pointer<'a>(root: &'a Value, ref_str: &str) -> Option<&'a Value> {
    let pointer = ref_str.strip_prefix("#/")?;
    let mut curr = root;
    for seg in pointer.split('/') {
        let key = seg.replace("~1", "/").replace("~0", "~");
        match curr {
            Value::Object(map) => curr = map.get(&key)?,
            Value::Array(arr) => {
                let idx: usize = key.parse().ok()?;
                curr = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(curr)
}

fn resolve_schema(
    root: &Value,
    schema: &Value,
    depth: usize,
    visited: &mut BTreeSet<String>,
) -> Value {
    if depth > 8 {
        return Value::Object(Map::new());
    }
    let Some(obj) = schema.as_object() else {
        return schema.clone();
    };

    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        if visited.contains(ref_str) {
            return Value::Object(Map::new());
        }
        if let Some(target) = resolve_json_pointer(root, ref_str) {
            visited.insert(ref_str.to_string());
            let mut resolved = resolve_schema(root, target, depth + 1, visited);
            visited.remove(ref_str);
            if let Some(res_obj) = resolved.as_object_mut() {
                if let Some(desc) = obj.get("description")
                    && !res_obj.contains_key("description")
                {
                    res_obj.insert("description".to_string(), desc.clone());
                }
                if let Some(ex) = obj.get("example")
                    && !res_obj.contains_key("example")
                {
                    res_obj.insert("example".to_string(), ex.clone());
                }
            }
            return resolved;
        }
    }

    let mut out = Map::new();
    for (k, v) in obj {
        if matches!(
            k.as_str(),
            "allOf" | "oneOf" | "anyOf" | "properties" | "items"
        ) {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }

    // OpenAPI 3.1 nullable type array: ["string", "null"]
    if let Some(Value::Array(types)) = out.get("type").cloned()
        && let Some(first) = types
            .iter()
            .filter_map(Value::as_str)
            .find(|t| *t != "null")
    {
        out.insert("type".to_string(), Value::String(first.to_string()));
    }

    if let Some(Value::Array(all_of)) = obj.get("allOf") {
        let mut merged_props = Map::new();
        for sub in all_of {
            let rsub = resolve_schema(root, sub, depth + 1, visited);
            if let Some(so) = rsub.as_object() {
                if let Some(t) = so.get("type")
                    && !out.contains_key("type")
                {
                    out.insert("type".to_string(), t.clone());
                }
                if let Some(Value::Object(props)) = so.get("properties") {
                    for (pk, pv) in props {
                        merged_props.insert(pk.clone(), pv.clone());
                    }
                }
            }
        }
        if !merged_props.is_empty() {
            out.insert("properties".to_string(), Value::Object(merged_props));
            out.entry("type".to_string())
                .or_insert_with(|| Value::String("object".to_string()));
        }
    }

    if let Some(Value::Array(variants)) = obj.get("oneOf").or_else(|| obj.get("anyOf"))
        && let Some(first) = variants.first()
    {
        let rfirst = resolve_schema(root, first, depth + 1, visited);
        if let Some(fo) = rfirst.as_object() {
            for (k, v) in fo {
                out.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
    }

    if let Some(Value::Object(props)) = obj.get("properties") {
        let mut resolved_props = match out.remove("properties") {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        for (pk, pv) in props {
            resolved_props.insert(pk.clone(), resolve_schema(root, pv, depth + 1, visited));
        }
        out.insert("properties".to_string(), Value::Object(resolved_props));
        out.entry("type".to_string())
            .or_insert_with(|| Value::String("object".to_string()));
    }

    if let Some(items) = obj.get("items") {
        out.insert(
            "items".to_string(),
            resolve_schema(root, items, depth + 1, visited),
        );
    }

    Value::Object(out)
}

pub fn generate_schema_example(schema: &Value, depth: usize) -> Value {
    if depth > 5 {
        return Value::Object(Map::new());
    }
    let Some(obj) = schema.as_object() else {
        return Value::Null;
    };
    if let Some(ex) = obj.get("example") {
        return ex.clone();
    }
    if let Some(def) = obj.get("default") {
        return def.clone();
    }
    if let Some(Value::Array(enums)) = obj.get("enum")
        && let Some(first) = enums.first()
    {
        return first.clone();
    }

    let ty = obj.get("type").and_then(Value::as_str).unwrap_or_else(|| {
        if obj.contains_key("properties") {
            "object"
        } else if obj.contains_key("items") {
            "array"
        } else {
            "string"
        }
    });

    match ty {
        "object" => {
            let mut map = Map::new();
            if let Some(Value::Object(props)) = obj.get("properties") {
                for (k, v) in props {
                    map.insert(k.clone(), generate_schema_example(v, depth + 1));
                }
            }
            Value::Object(map)
        }
        "array" => {
            let item = obj
                .get("items")
                .map(|i| generate_schema_example(i, depth + 1))
                .unwrap_or_else(|| Value::String("item".to_string()));
            Value::Array(vec![item])
        }
        "integer" => Value::Number(Number::from(0)),
        "number" => Value::Number(Number::from_f64(0.0).unwrap_or_else(|| Number::from(0))),
        "boolean" => Value::Bool(true),
        _ => {
            let fmt = obj.get("format").and_then(Value::as_str).unwrap_or("");
            let s = match fmt {
                "uuid" => "{{$uuid}}",
                "date-time" => "{{$isoTimestamp}}",
                "date" => "{{$date}}",
                "email" => "user@example.com",
                "uri" | "url" => "https://example.com",
                _ => "string",
            };
            Value::String(s.to_string())
        }
    }
}

// ---------------------------------------------------------------------------
// Built-in lightweight YAML -> serde_json::Value parser (zero extra crates!)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct YamlLine {
    indent: usize,
    text: String,
}

pub fn parse_yaml_to_json(input: &str) -> Result<Value, String> {
    let mut lines: Vec<YamlLine> = Vec::new();
    for raw in input.lines() {
        let cleaned = raw.trim_end_matches('\r');
        let stripped = strip_yaml_comment(cleaned);
        let trimmed = stripped.trim();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
            continue;
        }
        let indent = stripped.chars().take_while(|c| *c == ' ').count();
        lines.push(YamlLine {
            indent,
            text: stripped[indent..].trim_end().to_string(),
        });
    }
    if lines.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    let mut pos = 0;
    parse_yaml_block(&lines, &mut pos, lines[0].indent)
}

fn strip_yaml_comment(line: &str) -> String {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_ws = true;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && in_double {
            i += 2;
            prev_ws = false;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            prev_ws = false;
        } else if ch == '"' && !in_single {
            in_double = !in_double;
            prev_ws = false;
        } else if ch == '#' && !in_single && !in_double && prev_ws {
            return chars[..i].iter().collect();
        } else {
            prev_ws = ch.is_whitespace();
        }
        i += 1;
    }
    line.to_string()
}

fn find_mapping_colon(text: &str) -> Option<usize> {
    let mut in_single = false;
    let mut in_double = false;
    let mut depth = 0usize;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && in_double {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double {
            match b {
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth = depth.saturating_sub(1),
                b':' if depth == 0 => {
                    let next_is_ws_or_end =
                        bytes.get(i + 1).is_none_or(|nb| nb.is_ascii_whitespace());
                    if next_is_ws_or_end {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn parse_yaml_block(
    lines: &[YamlLine],
    pos: &mut usize,
    base_indent: usize,
) -> Result<Value, String> {
    if *pos >= lines.len() {
        return Ok(Value::Null);
    }
    let cur = &lines[*pos];
    if cur.text == "-" || cur.text.starts_with("- ") {
        parse_yaml_sequence(lines, pos, base_indent)
    } else if find_mapping_colon(&cur.text).is_some() {
        parse_yaml_mapping(lines, pos, base_indent)
    } else {
        let val = parse_yaml_scalar(&cur.text);
        *pos += 1;
        Ok(val)
    }
}

fn parse_yaml_sequence(
    lines: &[YamlLine],
    pos: &mut usize,
    base_indent: usize,
) -> Result<Value, String> {
    let mut arr = Vec::new();
    while *pos < lines.len() {
        let line = &lines[*pos];
        if line.indent < base_indent {
            break;
        }
        if line.indent != base_indent || !(line.text == "-" || line.text.starts_with("- ")) {
            break;
        }
        let rest = if line.text == "-" {
            ""
        } else {
            line.text[2..].trim()
        };
        *pos += 1;

        if rest.is_empty() {
            if *pos < lines.len() && lines[*pos].indent > base_indent {
                let next_indent = lines[*pos].indent;
                arr.push(parse_yaml_block(lines, pos, next_indent)?);
            } else {
                arr.push(Value::Null);
            }
        } else if let Some(colon) = find_mapping_colon(rest) {
            // Inline mapping started on the `- key: val` line
            let item_indent = base_indent + 2;
            let mut map = Map::new();
            let key = unquote_yaml_key(&rest[..colon]);
            let val_part = rest[colon + 1..].trim();
            let first_val = if val_part.is_empty() {
                if *pos < lines.len() && lines[*pos].indent > item_indent {
                    let ni = lines[*pos].indent;
                    parse_yaml_block(lines, pos, ni)?
                } else {
                    Value::Null
                }
            } else if val_part == "|" || val_part == ">" || val_part == "|-" || val_part == ">-" {
                parse_yaml_block_scalar(lines, pos, item_indent, val_part.starts_with('>'))
            } else {
                parse_yaml_scalar(val_part)
            };
            map.insert(key, first_val);

            // Continue reading sibling keys at `item_indent`
            while *pos < lines.len() && lines[*pos].indent >= item_indent {
                if lines[*pos].indent > item_indent {
                    *pos += 1;
                    continue;
                }
                let sib_text = lines[*pos].text.clone();
                if sib_text == "-" || sib_text.starts_with("- ") {
                    break;
                }
                if let Some(c) = find_mapping_colon(&sib_text) {
                    let k = unquote_yaml_key(&sib_text[..c]);
                    let vp = sib_text[c + 1..].trim().to_string();
                    *pos += 1;
                    let v = parse_yaml_mapping_value(lines, pos, item_indent, &vp)?;
                    map.insert(k, v);
                } else {
                    break;
                }
            }
            arr.push(Value::Object(map));
        } else {
            arr.push(parse_yaml_scalar(rest));
        }
    }
    Ok(Value::Array(arr))
}

fn parse_yaml_mapping(
    lines: &[YamlLine],
    pos: &mut usize,
    base_indent: usize,
) -> Result<Value, String> {
    let mut map = Map::new();
    while *pos < lines.len() {
        let line = &lines[*pos];
        if line.indent < base_indent {
            break;
        }
        if line.indent > base_indent {
            break;
        }
        if line.text == "-" || line.text.starts_with("- ") {
            break;
        }
        let Some(colon) = find_mapping_colon(&line.text) else {
            *pos += 1;
            continue;
        };
        let key = unquote_yaml_key(&line.text[..colon]);
        let val_part = line.text[colon + 1..].trim().to_string();
        *pos += 1;
        let val = parse_yaml_mapping_value(lines, pos, base_indent, &val_part)?;
        map.insert(key, val);
    }
    Ok(Value::Object(map))
}

fn parse_yaml_mapping_value(
    lines: &[YamlLine],
    pos: &mut usize,
    parent_indent: usize,
    val_part: &str,
) -> Result<Value, String> {
    if val_part == "|" || val_part == ">" || val_part == "|-" || val_part == ">-" {
        return Ok(parse_yaml_block_scalar(
            lines,
            pos,
            parent_indent,
            val_part.starts_with('>'),
        ));
    }
    if val_part.is_empty() {
        if *pos < lines.len() {
            let next_indent = lines[*pos].indent;
            let is_seq_at_same = next_indent == parent_indent
                && (lines[*pos].text == "-" || lines[*pos].text.starts_with("- "));
            if next_indent > parent_indent || is_seq_at_same {
                return parse_yaml_block(lines, pos, next_indent);
            }
        }
        return Ok(Value::Null);
    }
    Ok(parse_yaml_scalar(val_part))
}

fn parse_yaml_block_scalar(
    lines: &[YamlLine],
    pos: &mut usize,
    parent_indent: usize,
    folded: bool,
) -> Value {
    let mut chunks = Vec::new();
    while *pos < lines.len() && lines[*pos].indent > parent_indent {
        chunks.push(lines[*pos].text.clone());
        *pos += 1;
    }
    let sep = if folded { " " } else { "\n" };
    Value::String(chunks.join(sep))
}

fn unquote_yaml_key(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

fn parse_yaml_scalar(raw: &str) -> Value {
    let t = raw.trim();
    if t.is_empty() || t == "null" || t == "~" {
        return Value::Null;
    }
    if t == "true" {
        return Value::Bool(true);
    }
    if t == "false" {
        return Value::Bool(false);
    }
    if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')) {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            return v;
        }
        if t.starts_with('[') && t.ends_with(']') {
            let inner = t[1..t.len() - 1].trim();
            if inner.is_empty() {
                return Value::Array(Vec::new());
            }
            let items: Vec<Value> = inner.split(',').map(parse_yaml_scalar).collect();
            return Value::Array(items);
        }
    }
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        if let Ok(s) = serde_json::from_str::<String>(t) {
            return Value::String(s);
        }
        return Value::String(t[1..t.len() - 1].to_string());
    }
    if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        return Value::String(t[1..t.len() - 1].replace("''", "'"));
    }
    if let Ok(i) = t.parse::<i64>() {
        return Value::Number(Number::from(i));
    }
    if let Ok(f) = t.parse::<f64>()
        && f.is_finite()
        && let Some(n) = Number::from_f64(f)
    {
        return Value::Number(n);
    }
    Value::String(t.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_openapi_3_yaml_resolves_refs_and_generates_http_snippet() {
        let yaml = r##"
openapi: 3.0.3
info:
  title: Pet Store
  version: "1.0.0"
servers:
  - url: https://pets.example.com/v1
paths:
  /pets/{id}:
    get:
      operationId: getPet
      summary: Fetch one pet
      tags: [pets]
      parameters:
        - name: id
          in: path
          required: true
          schema:
            type: string
            example: "pet_42"
        - name: expand
          in: query
          schema:
            type: boolean
            default: true
      responses:
        "200":
          description: OK
  /pets:
    post:
      operationId: createPet
      summary: Create a pet
      tags: [pets]
      security:
        - bearerAuth: []
      requestBody:
        required: true
        content:
          application/json:
            schema:
              $ref: "#/components/schemas/NewPet"
      responses:
        "201":
          description: Created
components:
  schemas:
    NewPet:
      type: object
      properties:
        name:
          type: string
          example: "Milo"
        age:
          type: integer
          example: 3
"##;
        let doc = parse_yaml_to_json(yaml).unwrap();
        let spec = parse_spec_value(&doc, Path::new("openapi.yaml")).unwrap();
        assert_eq!(spec.title, "Pet Store");
        assert_eq!(spec.base_url, "https://pets.example.com/v1");
        assert_eq!(spec.endpoints.len(), 2);

        let post = spec.endpoints.iter().find(|e| e.method == "POST").unwrap();
        assert!(post.requires_auth);
        let snippet = post.to_http_snippet(false);
        assert!(snippet.contains("POST https://pets.example.com/v1/pets"));
        assert!(snippet.contains("Authorization: Bearer {{TOKEN}}"));
        assert!(snippet.contains("\"name\": \"Milo\""));
        assert!(snippet.contains("\"age\": 3"));
    }

    #[test]
    fn resolves_relative_openapi_server_and_hostless_swagger_against_source_url() {
        let petstore_like = r#"{
            "openapi": "3.0.2",
            "info": { "title": "Swagger Petstore", "version": "1.0.19" },
            "servers": [{ "url": "/api/v3" }],
            "paths": {
                "/pet/findByStatus": {
                    "get": {
                        "operationId": "findPetsByStatus",
                        "summary": "Finds Pets by status",
                        "responses": { "200": { "description": "OK" } }
                    }
                }
            }
        }"#;
        let spec = parse_spec_str(
            petstore_like,
            Path::new("https://petstore3.swagger.io/api/v3/openapi.json"),
            Some("https://petstore3.swagger.io/api/v3/openapi.json"),
        )
        .unwrap();
        assert_eq!(spec.base_url, "https://petstore3.swagger.io/api/v3");
        let snippet = spec.endpoints[0].to_http_snippet(false);
        assert!(
            snippet.contains("GET https://petstore3.swagger.io/api/v3/pet/findByStatus"),
            "unexpected snippet: {snippet}"
        );

        let swagger_hostless = r#"{
            "swagger": "2.0",
            "info": { "title": "Local Demo", "version": "1.0" },
            "basePath": "/v2",
            "paths": {
                "/health": {
                    "get": { "responses": { "200": { "description": "OK" } } }
                }
            }
        }"#;
        let spec2 = parse_spec_str(
            swagger_hostless,
            Path::new("http://127.0.0.1:8080/spec.json"),
            Some("http://127.0.0.1:8080/spec.json"),
        )
        .unwrap();
        assert_eq!(spec2.base_url, "http://127.0.0.1:8080/v2");
        assert!(
            spec2.endpoints[0]
                .to_http_snippet(false)
                .contains("GET http://127.0.0.1:8080/v2/health")
        );

        assert!(is_http_url("https://httpbin.org/spec.json"));
        assert!(is_http_url("  HTTP://localhost:3000/openapi.yaml "));
        assert!(!is_http_url("./openapi.yaml"));
    }
}
