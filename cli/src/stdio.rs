//! Machine-readable JSONL stdio transport protocol (v1 HTTP, v2 unary gRPC).
//!
//! # Protocol v1 (HTTP — frozen backward-compatible contract)
//! Request on `stdin` (single JSON object):
//! - `version`: `1`
//! - `method`: HTTP method string
//! - `url`: `http://` or `https://` URL
//! - `http_version`: optional `"HTTP/1.0" | "HTTP/1.1" | "HTTP/2" | "HTTP/2.0"`
//! - `headers`: `[{ "name": string, "value": string, "encoding"?: "utf8" | "base64" }]`
//! - `body`: optional `{ "encoding": "utf8" | "base64", "data": string }`
//! - `timeout_ms`: optional positive integer milliseconds
//! - `explicit_timeout`: optional bool (whether deadline bounds established SSE streams)
//! - `options`: optional `{ "follow_redirects"?: bool, "insecure"?: bool }`
//!
//! Responses on `stdout` (JSONL):
//! 1. `{"version":1,"type":"headers","status":200,"http_version":"HTTP/1.1","headers":[...]}`
//! 2. `{"version":1,"type":"chunk","encoding":"base64","data":"..."}` (0 or more)
//! 3. `{"version":1,"type":"end","state":"closed"|"cancelled"|"error","code"?:...,"message"?:...,"body_bytes":N,"timing":{...}}`
//!
//! # Protocol v2 (Unary & Server-Streaming gRPC)
//! Request on `stdin` (single JSON object):
//! - `version`: `2`
//! - `protocol`: `"grpc"` (required; HTTP requests submitted as v2 are rejected)
//! - `target`: `{ "authority": string, "security": "plaintext" | "tls", "service": string, "method": string }`
//! - `metadata`: optional `[{ "name": string, "value": string, "encoding"?: "utf8" | "base64" }]`
//! - `body`: optional `{ "encoding": "utf8" | "base64", "data": string }` (absent/empty => `{}`)
//! - `timeout_ms`: optional positive integer milliseconds
//! - `schema`: optional `{ "proto_files"?: string[], "import_paths"?: string[], "protoset_files"?: string[] }`
//!   (when `proto_files` or `protoset_files` is non-empty, resolves descriptors locally without server reflection)
//!
//! Responses on `stdout` (JSONL):
//! 1. `{"version":2,"protocol":"grpc","type":"headers","streaming"?:true,"http_status"?:200,"http_version"?:"HTTP/2","initial_metadata":[...]}`
//!    (`streaming: true` is emitted only for server-streaming RPCs; omitted for unary RPCs.
//!    Does not publish speculative terminal gRPC status or trailers.)
//! 2. `{"version":2,"protocol":"grpc","type":"chunk","encoding":"base64","data":"..."}`
//!    (Unary: canonical protobuf JSON bytes on `OK`; omitted when body is empty or status is non-OK.
//!    Server-streaming: emitted incrementally per decoded protobuf message as `<json>\n` NDJSON.)
//! 3. Terminal `end` record:
//!    - Completed RPC (both OK and non-OK server-provided gRPC status):
//!      `{"version":2,"protocol":"grpc","type":"end","state":"closed","grpc_status":0,"grpc_status_name":"OK","grpc_message":"...","trailers":[...],"messages"?:N,"body_bytes":N,"timing":{"headers_ms":...,"total_ms":...}}`
//!      (`messages` is emitted only for server-streaming RPCs; omitted for unary RPCs.)
//!    - Local cancellation:
//!      `{"version":2,"protocol":"grpc","type":"end","state":"cancelled","body_bytes":0,"timing":{...}}`
//!    - Error (validation, feature unavailable, reflection, TLS, connection, timeout, protocol):
//!      `{"version":2,"protocol":"grpc","type":"end","state":"error","code":"...","message":"...","body_bytes":0,"timing":{...}}`

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http::{HeaderName, HeaderValue, Method, Version};
use serde::Deserialize;
use tokio::sync::watch;
use url::Url;

use crate::error::NuntioError;
use crate::executor::{DEFAULT_TIMEOUT, ExecuteOptions, Executor};
use crate::grpc::{parse_grpc_target, validate_metadata_entry};
use crate::output::{
    STREAM_PROTOCOL_V2, STREAM_PROTOCOL_VERSION, write_jsonl_pre_header_error,
    write_jsonl_response, write_jsonl_transport_pre_header_failure,
    write_jsonl_v2_pre_header_error, write_jsonl_v2_transport_pre_header_failure,
};
use crate::protocol::{GrpcSchemaConfig, Protocol};
use crate::redact::redact_url;
use crate::resolver::{ResolvedHeader, ResolvedRequest};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioRequest {
    pub version: u32,
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub http_version: Option<String>,
    #[serde(default)]
    pub headers: Vec<StdioHeader>,
    #[serde(default)]
    pub body: Option<StdioBody>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub explicit_timeout: Option<bool>,
    #[serde(default)]
    pub options: Option<StdioTransportOptions>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioGrpcRequestV2 {
    pub version: u32,
    pub protocol: String,
    pub target: StdioGrpcTarget,
    #[serde(default)]
    pub metadata: Vec<StdioHeader>,
    #[serde(default)]
    pub body: Option<StdioBody>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub schema: Option<StdioGrpcSchema>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioGrpcSchema {
    #[serde(default)]
    pub proto_files: Vec<String>,
    #[serde(default)]
    pub import_paths: Vec<String>,
    #[serde(default)]
    pub protoset_files: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioGrpcTarget {
    pub authority: String,
    pub security: String,
    pub service: String,
    pub method: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioHeader {
    pub name: String,
    pub value: String,
    #[serde(default)]
    pub encoding: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioBody {
    pub encoding: String,
    pub data: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioTransportOptions {
    #[serde(default)]
    pub follow_redirects: Option<bool>,
    #[serde(default)]
    pub insecure: Option<bool>,
}

#[derive(Debug)]
pub struct StdioParseError {
    pub response_version: u32,
    pub code: &'static str,
    pub message: String,
}

impl StdioParseError {
    fn v1(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            response_version: STREAM_PROTOCOL_VERSION,
            code,
            message: message.into(),
        }
    }

    fn v2(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            response_version: STREAM_PROTOCOL_V2,
            code,
            message: message.into(),
        }
    }
}

pub fn parse_stdio_request(
    raw: &str,
) -> Result<(ResolvedRequest, ExecuteOptions), StdioParseError> {
    // Check protocol version first so an unsupported version always reports
    // `unsupported_protocol_version` even if newer versions add new fields.
    let raw_value: serde_json::Value = serde_json::from_str(raw).map_err(|e| {
        StdioParseError::v1("invalid_request", format!("invalid JSON on stdin: {e}"))
    })?;

    let version_val = raw_value.get("version").ok_or_else(|| {
        StdioParseError::v1(
            "unsupported_protocol_version",
            "missing required 'version' field in transport request",
        )
    })?;
    let version = version_val.as_u64().ok_or_else(|| {
        StdioParseError::v1(
            "unsupported_protocol_version",
            "transport request 'version' must be an integer",
        )
    })?;

    if version == u64::from(STREAM_PROTOCOL_VERSION) {
        return parse_v1_http_request(raw_value);
    }
    if version == u64::from(STREAM_PROTOCOL_V2) {
        return parse_v2_grpc_request(raw_value);
    }

    Err(StdioParseError::v1(
        "unsupported_protocol_version",
        format!(
            "unsupported transport protocol version {version} (supported versions: {STREAM_PROTOCOL_VERSION}, {STREAM_PROTOCOL_V2})"
        ),
    ))
}

fn parse_v1_http_request(
    raw_value: serde_json::Value,
) -> Result<(ResolvedRequest, ExecuteOptions), StdioParseError> {
    let req: StdioRequest = serde_json::from_value(raw_value).map_err(|e| {
        StdioParseError::v1("invalid_request", format!("invalid transport request: {e}"))
    })?;

    if let Some(opts) = &req.options {
        if opts.follow_redirects == Some(true) {
            return Err(StdioParseError::v1(
                "unsupported_option",
                "transport option 'follow_redirects=true' is not supported in native mode",
            ));
        }
        if opts.insecure == Some(true) {
            return Err(StdioParseError::v1(
                "unsupported_option",
                "transport option 'insecure=true' is not supported in native mode",
            ));
        }
    }

    let method = req.method.to_ascii_uppercase();
    if Method::from_bytes(method.as_bytes()).is_err() {
        return Err(StdioParseError::v1(
            "invalid_request",
            format!("invalid HTTP method '{method}'"),
        ));
    }

    let parsed_url = Url::parse(&req.url).map_err(|e| {
        StdioParseError::v1(
            "invalid_request",
            format!("invalid URL '{}': {e}", redact_url(&req.url)),
        )
    })?;
    match parsed_url.scheme() {
        "http" | "https" if parsed_url.host_str().is_some() => {}
        scheme => {
            return Err(StdioParseError::v1(
                "invalid_request",
                format!("unsupported URL scheme '{scheme}' (expected http or https)"),
            ));
        }
    }

    let http_version = match req.http_version.as_deref() {
        None | Some("") => None,
        Some("HTTP/1.0") => Some(Version::HTTP_10),
        Some("HTTP/1.1") => Some(Version::HTTP_11),
        Some("HTTP/2" | "HTTP/2.0") => Some(Version::HTTP_2),
        Some(other) => {
            return Err(StdioParseError::v1(
                "unsupported_option",
                format!("HTTP version '{other}' is not supported by native transport"),
            ));
        }
    };

    let mut headers = Vec::with_capacity(req.headers.len());
    for h in req.headers {
        let value_bytes = match h.encoding.as_deref() {
            None | Some("utf8") => h.value.into_bytes(),
            Some("base64") => STANDARD.decode(&h.value).map_err(|e| {
                StdioParseError::v1(
                    "invalid_request",
                    format!("invalid base64 header value for '{}': {e}", h.name),
                )
            })?,
            Some(other) => {
                return Err(StdioParseError::v1(
                    "invalid_request",
                    format!("unsupported header encoding '{other}' for '{}'", h.name),
                ));
            }
        };
        if HeaderName::from_bytes(h.name.as_bytes()).is_err() {
            return Err(StdioParseError::v1(
                "invalid_request",
                format!("invalid HTTP header name '{}'", h.name),
            ));
        }
        if HeaderValue::from_bytes(&value_bytes).is_err() {
            return Err(StdioParseError::v1(
                "invalid_request",
                format!("invalid HTTP header value for '{}'", h.name),
            ));
        }
        let value_str = String::from_utf8(value_bytes).map_err(|_| {
            StdioParseError::v1(
                "invalid_request",
                format!("header '{}' contains non-UTF-8 bytes", h.name),
            )
        })?;
        headers.push(ResolvedHeader {
            name: h.name,
            value: value_str,
        });
    }

    let body = match req.body {
        None => Vec::new(),
        Some(b) => match b.encoding.as_str() {
            "utf8" => b.data.into_bytes(),
            "base64" => STANDARD.decode(&b.data).map_err(|e| {
                StdioParseError::v1(
                    "invalid_request",
                    format!("invalid base64 request body: {e}"),
                )
            })?,
            other => {
                return Err(StdioParseError::v1(
                    "invalid_request",
                    format!("unsupported body encoding '{other}' (expected 'utf8' or 'base64')"),
                ));
            }
        },
    };

    let timeout = match req.timeout_ms {
        None => DEFAULT_TIMEOUT,
        Some(0) => {
            return Err(StdioParseError::v1(
                "invalid_request",
                "timeout_ms must be greater than zero",
            ));
        }
        Some(ms) => Duration::from_millis(ms),
    };

    let options = ExecuteOptions {
        timeout,
        enforce_timeout_on_sse: req.explicit_timeout.unwrap_or(false),
    };

    let resolved = ResolvedRequest::http(
        None,
        method,
        req.url,
        http_version,
        headers,
        body,
        Vec::new(),
        None,
    );

    Ok((resolved, options))
}

fn parse_v2_grpc_request(
    raw_value: serde_json::Value,
) -> Result<(ResolvedRequest, ExecuteOptions), StdioParseError> {
    // Reject protocol mismatches clearly before strict field deserialization so
    // HTTP requests mistakenly sent with version=2 produce a clear protocol error.
    if let Some(proto_val) = raw_value.get("protocol")
        && proto_val.as_str() != Some("grpc")
    {
        let got = proto_val
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| proto_val.to_string());
        return Err(StdioParseError::v2(
            "invalid_request",
            format!(
                "stdio transport protocol v2 only accepts protocol 'grpc' (got '{got}'; use version 1 for HTTP)"
            ),
        ));
    }

    let req: StdioGrpcRequestV2 = serde_json::from_value(raw_value).map_err(|e| {
        StdioParseError::v2("invalid_request", format!("invalid v2 gRPC request: {e}"))
    })?;

    if req.protocol != "grpc" {
        return Err(StdioParseError::v2(
            "invalid_request",
            format!(
                "stdio transport protocol v2 only accepts protocol 'grpc' (got '{}')",
                req.protocol
            ),
        ));
    }

    let scheme = match req.target.security.as_str() {
        "plaintext" => "grpc",
        "tls" => "grpcs",
        other => {
            return Err(StdioParseError::v2(
                "invalid_request",
                format!("invalid gRPC target security '{other}' (expected 'plaintext' or 'tls')"),
            ));
        }
    };

    if req.target.authority.contains('/')
        || req.target.service.contains('/')
        || req.target.method.contains('/')
    {
        return Err(StdioParseError::v2(
            "invalid_request",
            "gRPC target authority, service, and method must not contain '/'",
        ));
    }

    let reconstructed = format!(
        "{scheme}://{}/{}/{}",
        req.target.authority, req.target.service, req.target.method
    );
    let target = parse_grpc_target(&reconstructed)
        .map_err(|e| StdioParseError::v2("invalid_request", e.message))?;

    let mut metadata = Vec::with_capacity(req.metadata.len());
    for m in req.metadata {
        let is_bin_key = m.name.trim().to_ascii_lowercase().ends_with("-bin");
        let raw_value = match m.encoding.as_deref() {
            None | Some("utf8") => m.value,
            Some("base64") => {
                if is_bin_key {
                    // For `-bin` metadata, canonical value is standard base64 text.
                    m.value
                } else {
                    let decoded = STANDARD.decode(&m.value).map_err(|_| {
                        StdioParseError::v2(
                            "invalid_request",
                            format!("invalid base64 metadata value for '{}'", m.name),
                        )
                    })?;
                    String::from_utf8(decoded).map_err(|_| {
                        StdioParseError::v2(
                            "invalid_request",
                            format!("ASCII metadata '{}' contains non-UTF-8 bytes", m.name),
                        )
                    })?
                }
            }
            Some(other) => {
                return Err(StdioParseError::v2(
                    "invalid_request",
                    format!("unsupported metadata encoding '{other}' for '{}'", m.name),
                ));
            }
        };

        let validated = validate_metadata_entry(&m.name, &raw_value)
            .map_err(|e| StdioParseError::v2("invalid_request", e.message))?;
        metadata.push(ResolvedHeader {
            name: validated.key().to_string(),
            value: validated.canonical_text().to_string(),
        });
    }

    let mut body = match req.body {
        None => b"{}".to_vec(),
        Some(b) => match b.encoding.as_str() {
            "utf8" => b.data.into_bytes(),
            "base64" => STANDARD.decode(&b.data).map_err(|_| {
                StdioParseError::v2("invalid_request", "invalid base64 gRPC request body")
            })?,
            other => {
                return Err(StdioParseError::v2(
                    "invalid_request",
                    format!("unsupported body encoding '{other}' (expected 'utf8' or 'base64')"),
                ));
            }
        },
    };

    let body_text = std::str::from_utf8(&body).map_err(|_| {
        StdioParseError::v2(
            "invalid_request",
            "gRPC request body must be valid UTF-8 JSON",
        )
    })?;
    if body_text.trim().is_empty() {
        body = b"{}".to_vec();
    } else if let Err(err) = serde_json::from_str::<serde_json::Value>(body_text.trim()) {
        return Err(StdioParseError::v2(
            "invalid_request",
            format!("malformed JSON in gRPC request body: {err}"),
        ));
    }

    let timeout = match req.timeout_ms {
        None => DEFAULT_TIMEOUT,
        Some(0) => {
            return Err(StdioParseError::v2(
                "invalid_request",
                "timeout_ms must be greater than zero",
            ));
        }
        Some(ms) => Duration::from_millis(ms),
    };

    let options = ExecuteOptions {
        timeout,
        enforce_timeout_on_sse: true,
    };

    let mut schema = GrpcSchemaConfig::default();
    if let Some(raw_schema) = req.schema {
        for p in raw_schema.proto_files {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                return Err(StdioParseError::v2(
                    "invalid_request",
                    "schema.proto_files entries cannot be empty",
                ));
            }
            schema.proto_files.push(PathBuf::from(trimmed));
        }
        for p in raw_schema.import_paths {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                return Err(StdioParseError::v2(
                    "invalid_request",
                    "schema.import_paths entries cannot be empty",
                ));
            }
            schema.import_paths.push(PathBuf::from(trimmed));
        }
        for p in raw_schema.protoset_files {
            let trimmed = p.trim();
            if trimmed.is_empty() {
                return Err(StdioParseError::v2(
                    "invalid_request",
                    "schema.protoset_files entries cannot be empty",
                ));
            }
            schema.protoset_files.push(PathBuf::from(trimmed));
        }
        if schema.proto_files.is_empty() && !schema.import_paths.is_empty() {
            return Err(StdioParseError::v2(
                "invalid_request",
                "schema.import_paths requires at least one entry in schema.proto_files",
            ));
        }
    }

    let resolved = ResolvedRequest::grpc_with_schema(None, target, schema, metadata, body);
    Ok((resolved, options))
}

/// Execute one already-resolved request read from `stdin` and stream JSON Lines
/// (v1 for HTTP, v2 for unary gRPC) to `stdout`.
pub async fn run_stdio_transport<R: Read, W: Write>(
    mut input: R,
    out: &mut W,
    executor: &Executor,
    cancel_rx: watch::Receiver<bool>,
) -> Result<(), NuntioError> {
    let mut raw = String::new();
    input
        .read_to_string(&mut raw)
        .map_err(|e| NuntioError::InvalidArgument(format!("failed reading stdin: {e}")))?;

    let (resolved, options) = match parse_stdio_request(&raw) {
        Ok(parsed) => parsed,
        Err(err) => {
            if err.response_version == STREAM_PROTOCOL_V2 {
                let _ = write_jsonl_v2_pre_header_error(out, err.code, &err.message, None);
            } else {
                let _ = write_jsonl_pre_header_error(out, err.code, &err.message, None);
            }
            return Err(NuntioError::InvalidArgument(err.message));
        }
    };

    let started = Instant::now();
    let mut stream = match executor.execute(&resolved, options, cancel_rx).await {
        Ok(stream) => stream,
        Err(err) => {
            let total_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            if resolved.protocol() == Protocol::Grpc {
                write_jsonl_v2_transport_pre_header_failure(out, &err, Some(total_ms))?;
            } else {
                write_jsonl_transport_pre_header_failure(out, &err, Some(total_ms))?;
            }
            return Err(err.into());
        }
    };

    write_jsonl_response(&mut stream, out).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::{ResponseStream, UnaryResponseStream};
    use crate::protocol::{GrpcCode, GrpcSecurity};
    use crate::transport::{ResponseHead, ResponseHeader, ResponseTiming};

    #[test]
    fn http_v1_golden_request_and_response_serialization_unchanged() {
        let v1_req = r#"{"version":1,"method":"POST","url":"https://example.com/items","headers":[{"name":"Accept","value":"application/json"}],"body":{"encoding":"utf8","data":"{\"a\":1}"},"timeout_ms":5000}"#;
        let (resolved, opts) = parse_stdio_request(v1_req).unwrap();
        assert_eq!(resolved.protocol(), Protocol::Http);
        assert_eq!(resolved.http_method(), Some("POST"));
        assert_eq!(resolved.http_url(), Some("https://example.com/items"));
        assert_eq!(resolved.body, br#"{"a":1}"#);
        assert_eq!(opts.timeout, Duration::from_millis(5000));

        // Verify exact golden v1 pre-header error JSON byte-for-byte
        let mut buf = Vec::new();
        write_jsonl_pre_header_error(
            &mut buf,
            "unsupported_protocol_version",
            "unsupported version",
            None,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "{\"version\":1,\"type\":\"end\",\"state\":\"error\",\"code\":\"unsupported_protocol_version\",\"message\":\"unsupported version\",\"body_bytes\":0}\n"
        );
    }

    #[tokio::test]
    async fn http_v1_and_grpc_v2_jsonl_golden_records() {
        // Golden HTTP v1 records (no unsolicited fields)
        let http_head = ResponseHead::http(
            200,
            "HTTP/1.1".into(),
            vec![ResponseHeader::text("content-type", b"text/plain")],
            4,
            false,
        );
        let mut http_stream = ResponseStream::Unary(Box::new(UnaryResponseStream::new(
            http_head,
            bytes::Bytes::from_static(b"hi"),
            ResponseTiming {
                headers_ms: 4,
                total_ms: 7,
            },
        )));
        let mut http_out = Vec::new();
        write_jsonl_response(&mut http_stream, &mut http_out)
            .await
            .unwrap();
        let http_text = String::from_utf8(http_out).unwrap();
        let http_lines: Vec<&str> = http_text.lines().collect();
        assert_eq!(
            http_lines[0],
            r#"{"version":1,"type":"headers","status":200,"http_version":"HTTP/1.1","headers":[{"name":"content-type","value":"text/plain"}]}"#
        );
        assert_eq!(
            http_lines[1],
            r#"{"version":1,"type":"chunk","encoding":"base64","data":"aGk="}"#
        );
        assert_eq!(
            http_lines[2],
            r#"{"version":1,"type":"end","state":"closed","body_bytes":2,"timing":{"headers_ms":4,"total_ms":7}}"#
        );

        // Golden gRPC v2 records (headers carries NO speculative grpc_status/trailers; end carries both!)
        let grpc_head = ResponseHead::grpc(
            GrpcCode::NotFound,
            "missing item".into(),
            Some(200),
            Some("HTTP/2".into()),
            vec![ResponseHeader::text("x-init", b"1")],
            vec![
                ResponseHeader::text("x-tr", b"2"),
                ResponseHeader::binary("x-bin-bin", b"\x01\x02\x03"),
            ],
            3,
        );
        let mut grpc_stream = ResponseStream::Unary(Box::new(UnaryResponseStream::new(
            grpc_head,
            bytes::Bytes::new(),
            ResponseTiming {
                headers_ms: 3,
                total_ms: 5,
            },
        )));
        let mut grpc_out = Vec::new();
        write_jsonl_response(&mut grpc_stream, &mut grpc_out)
            .await
            .unwrap();
        let grpc_lines: Vec<serde_json::Value> = String::from_utf8(grpc_out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(grpc_lines.len(), 2);
        assert_eq!(grpc_lines[0]["version"], 2);
        assert_eq!(grpc_lines[0]["protocol"], "grpc");
        assert_eq!(grpc_lines[0]["type"], "headers");
        assert!(grpc_lines[0].get("grpc_status").is_none());
        assert!(grpc_lines[0].get("trailers").is_none());
        assert_eq!(grpc_lines[0]["initial_metadata"][0]["name"], "x-init");

        assert_eq!(grpc_lines[1]["version"], 2);
        assert_eq!(grpc_lines[1]["protocol"], "grpc");
        assert_eq!(grpc_lines[1]["type"], "end");
        assert_eq!(grpc_lines[1]["state"], "closed");
        assert_eq!(grpc_lines[1]["grpc_status"], 5);
        assert_eq!(grpc_lines[1]["grpc_status_name"], "NOT_FOUND");
        assert_eq!(grpc_lines[1]["grpc_message"], "missing item");
        assert_eq!(grpc_lines[1]["trailers"][0]["name"], "x-tr");
        assert_eq!(grpc_lines[1]["trailers"][1]["name"], "x-bin-bin");
        assert_eq!(grpc_lines[1]["trailers"][1]["value"], "AQID");
        assert_eq!(grpc_lines[1]["trailers"][1]["encoding"], "base64");
    }

    #[test]
    fn parses_v2_grpc_request_and_rejects_protocol_mismatches_with_v2_errors() {
        let valid_v2 = r#"{
            "version": 2,
            "protocol": "grpc",
            "target": {
                "authority": "localhost:50051",
                "security": "plaintext",
                "service": "helloworld.Greeter",
                "method": "SayHello"
            },
            "metadata": [
                {"name": "authorization", "value": "Bearer tok"},
                {"name": "x-bin-bin", "value": "AQID", "encoding": "base64"}
            ],
            "body": {"encoding": "base64", "data": "eyJuYW1lIjoiQWRhIn0="},
            "timeout_ms": 30000
        }"#;
        let (resolved, opts) = parse_stdio_request(valid_v2).unwrap();
        assert_eq!(resolved.protocol(), Protocol::Grpc);
        let tgt = resolved.grpc_target().unwrap();
        assert_eq!(tgt.authority, "localhost:50051");
        assert_eq!(tgt.security, GrpcSecurity::Plaintext);
        assert_eq!(tgt.service, "helloworld.Greeter");
        assert_eq!(tgt.method, "SayHello");
        assert_eq!(resolved.body, br#"{"name":"Ada"}"#);
        assert_eq!(opts.timeout, Duration::from_millis(30000));

        // HTTP request submitted as v2 must be rejected with v2 error record version!
        let http_in_v2 =
            r#"{"version":2,"protocol":"http","method":"GET","url":"https://example.com"}"#;
        let err = parse_stdio_request(http_in_v2).unwrap_err();
        assert_eq!(err.response_version, 2);
        assert_eq!(err.code, "invalid_request");

        // Unknown version 99 -> v1 unsupported_protocol_version
        let unknown_v = r#"{"version":99}"#;
        let err99 = parse_stdio_request(unknown_v).unwrap_err();
        assert_eq!(err99.response_version, 1);
        assert_eq!(err99.code, "unsupported_protocol_version");

        // Invalid metadata in v2 -> v2 error without echoing value
        let bad_meta = r#"{
            "version": 2,
            "protocol": "grpc",
            "target": {"authority": "localhost:50051", "security": "plaintext", "service": "pkg.Svc", "method": "Call"},
            "metadata": [{"name": "x-sec-bin", "value": "!!!sentinel-bad!!!"}]
        }"#;
        let meta_err = parse_stdio_request(bad_meta).unwrap_err();
        assert_eq!(meta_err.response_version, 2);
        assert!(!meta_err.message.contains("sentinel-bad"));

        // v2 request with optional local `schema` parses cleanly
        let with_schema = r#"{
            "version": 2,
            "protocol": "grpc",
            "target": {"authority": "localhost:50051", "security": "plaintext", "service": "pkg.Svc", "method": "Call"},
            "schema": {
                "proto_files": ["/tmp/echo.proto"],
                "import_paths": ["/tmp/proto"],
                "protoset_files": ["/tmp/extra.pb"]
            }
        }"#;
        let (schema_req, _) = parse_stdio_request(with_schema).unwrap();
        let sc = schema_req.grpc_schema().unwrap();
        assert_eq!(sc.proto_files, vec![PathBuf::from("/tmp/echo.proto")]);
        assert_eq!(sc.import_paths, vec![PathBuf::from("/tmp/proto")]);
        assert_eq!(sc.protoset_files, vec![PathBuf::from("/tmp/extra.pb")]);

        // `schema.import_paths` without `schema.proto_files` rejected with v2 error
        let bad_imports = r#"{
            "version": 2,
            "protocol": "grpc",
            "target": {"authority": "localhost:50051", "security": "plaintext", "service": "pkg.Svc", "method": "Call"},
            "schema": { "import_paths": ["/tmp/proto"] }
        }"#;
        let imp_err = parse_stdio_request(bad_imports).unwrap_err();
        assert_eq!(imp_err.response_version, 2);
        assert_eq!(imp_err.code, "invalid_request");
        assert!(imp_err.message.contains("proto_files"));
    }
}
