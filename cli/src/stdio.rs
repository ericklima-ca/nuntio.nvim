use std::io::{Read, Write};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http::{HeaderName, HeaderValue, Method, Version};
use serde::Deserialize;
use tokio::sync::watch;
use url::Url;

use crate::error::NuntioError;
use crate::executor::{DEFAULT_TIMEOUT, ExecuteOptions, Executor};
use crate::output::{
    STREAM_PROTOCOL_VERSION, write_jsonl_pre_header_error, write_jsonl_response,
    write_jsonl_transport_pre_header_failure,
};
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
    pub code: &'static str,
    pub message: String,
}

impl StdioParseError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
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
        StdioParseError::new("invalid_request", format!("invalid JSON on stdin: {e}"))
    })?;

    let version_val = raw_value.get("version").ok_or_else(|| {
        StdioParseError::new(
            "unsupported_protocol_version",
            "missing required 'version' field in transport request",
        )
    })?;
    let version = version_val.as_u64().ok_or_else(|| {
        StdioParseError::new(
            "unsupported_protocol_version",
            "transport request 'version' must be an integer",
        )
    })?;
    if version != u64::from(STREAM_PROTOCOL_VERSION) {
        return Err(StdioParseError::new(
            "unsupported_protocol_version",
            format!(
                "unsupported transport protocol version {version} (supported version: {STREAM_PROTOCOL_VERSION})"
            ),
        ));
    }

    let req: StdioRequest = serde_json::from_value(raw_value).map_err(|e| {
        StdioParseError::new("invalid_request", format!("invalid transport request: {e}"))
    })?;

    if let Some(opts) = &req.options {
        if opts.follow_redirects == Some(true) {
            return Err(StdioParseError::new(
                "unsupported_option",
                "transport option 'follow_redirects=true' is not supported in native mode",
            ));
        }
        if opts.insecure == Some(true) {
            return Err(StdioParseError::new(
                "unsupported_option",
                "transport option 'insecure=true' is not supported in native mode",
            ));
        }
    }

    let method = req.method.to_ascii_uppercase();
    if Method::from_bytes(method.as_bytes()).is_err() {
        return Err(StdioParseError::new(
            "invalid_request",
            format!("invalid HTTP method '{method}'"),
        ));
    }

    let parsed_url = Url::parse(&req.url).map_err(|e| {
        StdioParseError::new(
            "invalid_request",
            format!("invalid URL '{}': {e}", redact_url(&req.url)),
        )
    })?;
    match parsed_url.scheme() {
        "http" | "https" if parsed_url.host_str().is_some() => {}
        scheme => {
            return Err(StdioParseError::new(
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
            return Err(StdioParseError::new(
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
                StdioParseError::new(
                    "invalid_request",
                    format!("invalid base64 header value for '{}': {e}", h.name),
                )
            })?,
            Some(other) => {
                return Err(StdioParseError::new(
                    "invalid_request",
                    format!("unsupported header encoding '{other}' for '{}'", h.name),
                ));
            }
        };
        if HeaderName::from_bytes(h.name.as_bytes()).is_err() {
            return Err(StdioParseError::new(
                "invalid_request",
                format!("invalid HTTP header name '{}'", h.name),
            ));
        }
        if HeaderValue::from_bytes(&value_bytes).is_err() {
            return Err(StdioParseError::new(
                "invalid_request",
                format!("invalid HTTP header value for '{}'", h.name),
            ));
        }
        let value_str = String::from_utf8(value_bytes).map_err(|_| {
            StdioParseError::new(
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
                StdioParseError::new(
                    "invalid_request",
                    format!("invalid base64 request body: {e}"),
                )
            })?,
            other => {
                return Err(StdioParseError::new(
                    "invalid_request",
                    format!("unsupported body encoding '{other}' (expected 'utf8' or 'base64')"),
                ));
            }
        },
    };

    let timeout = match req.timeout_ms {
        None => DEFAULT_TIMEOUT,
        Some(0) => {
            return Err(StdioParseError::new(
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

    let resolved = ResolvedRequest {
        name: None,
        method,
        url: req.url,
        http_version,
        headers,
        body,
        curl_flags: Vec::new(),
        cookie_jar: None,
    };

    Ok((resolved, options))
}

/// Execute one already-resolved request read from `stdin` and stream the version 1
/// JSON Lines protocol to `stdout`.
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
            let _ = write_jsonl_pre_header_error(out, err.code, &err.message, None);
            return Err(NuntioError::InvalidArgument(err.message));
        }
    };

    let started = Instant::now();
    let mut stream = match executor.execute(&resolved, options, cancel_rx).await {
        Ok(stream) => stream,
        Err(err) => {
            let total_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            write_jsonl_transport_pre_header_failure(out, &err, Some(total_ms))?;
            return Err(err.into());
        }
    };

    write_jsonl_response(&mut stream, out).await?;
    Ok(())
}
