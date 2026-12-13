use std::fs::{self, OpenOptions};
use std::io::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;

use crate::assertions::AssertionSummary;
use crate::document::ParsedDocument;
use crate::error::NuntioError;
use crate::executor::ResponseStream;
use crate::protocol::ResponseStatus;
use crate::resolver::{ResolvedRedirect, ResolvedRequest};
use crate::transport::{
    ResponseHead, ResponseHeader, ResponseTiming, TransportError, TransportErrorKind,
};

pub const JSON_OUTPUT_VERSION: u32 = 1;
pub const STREAM_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResponseSummary {
    pub status: ResponseStatus,
    pub body_bytes: u64,
    pub timing: ResponseTiming,
}

/// Write executable requests in file order: `<index>\tL<line>\t<method>\t<name_or_heading>`.
pub fn write_list<W: Write>(doc: &ParsedDocument, out: &mut W) -> Result<(), NuntioError> {
    for (idx, (_, block)) in doc.executable_blocks().into_iter().enumerate() {
        let req_index = idx + 1;
        let line = block.display_line();
        let label = match (&block.explicit_name, &block.heading) {
            (Some(name), Some(heading)) if name != heading => format!("{name} ({heading})"),
            (Some(name), _) => name.clone(),
            (None, Some(heading)) => heading.clone(),
            (None, None) => "<unnamed>".to_string(),
        };
        writeln!(out, "{req_index}\tL{line}\t{}\t{label}", block.method)
            .map_err(|e| NuntioError::Output(e.to_string()))?;
    }
    out.flush()
        .map_err(|e| NuntioError::Output(e.to_string()))?;
    Ok(())
}

/// Stream response body bytes incrementally to `out` with no added newline.
/// If a transfer fails after bytes have been written, flushes partial output
/// and returns the transport error.
pub async fn write_body_response<W: Write>(
    stream: &mut ResponseStream,
    out: &mut W,
) -> Result<ResponseSummary, NuntioError> {
    let status = stream.head().status;

    loop {
        match stream.next_chunk().await {
            Ok(Some(chunk)) => {
                if !chunk.is_empty() {
                    out.write_all(&chunk)
                        .map_err(|e| NuntioError::Output(e.to_string()))?;
                    out.flush()
                        .map_err(|e| NuntioError::Output(e.to_string()))?;
                }
            }
            Ok(None) => break,
            Err(err) => {
                let _ = out.flush();
                return Err(err.into());
            }
        }
    }

    out.flush()
        .map_err(|e| NuntioError::Output(e.to_string()))?;

    Ok(ResponseSummary {
        status,
        body_bytes: stream.body_bytes(),
        timing: stream.timing(),
    })
}

#[derive(Debug, Serialize)]
struct JsonOutputV1<'a> {
    version: u32,
    request: JsonRequestInfo,
    response: JsonResponseInfo,
    timing: ResponseTiming,
    #[serde(skip_serializing_if = "Option::is_none")]
    assertions: Option<&'a AssertionSummary>,
}

#[derive(Debug, Serialize)]
struct JsonRequestInfo {
    name: Option<String>,
    method: String,
}

#[derive(Debug, Serialize)]
struct JsonResponseInfo {
    status: u16,
    http_version: String,
    headers: Vec<JsonHeader>,
    body: JsonBody,
    body_bytes: u64,
}

#[derive(Debug, Serialize)]
struct JsonHeader {
    name: String,
    value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct JsonBody {
    encoding: &'static str,
    data: String,
}

fn encode_header(h: &ResponseHeader) -> JsonHeader {
    match std::str::from_utf8(&h.value) {
        Ok(text) => JsonHeader {
            name: h.name.clone(),
            value: text.to_string(),
            encoding: None,
        },
        Err(_) => JsonHeader {
            name: h.name.clone(),
            value: STANDARD.encode(&h.value),
            encoding: Some("base64"),
        },
    }
}

/// Apply `>>` (append) or `>>!` (overwrite) response file export preserving exact raw bytes.
pub fn apply_redirect(redirect: &ResolvedRedirect, body: &[u8]) -> Result<(), NuntioError> {
    if let Some(parent) = redirect.path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| NuntioError::Io {
            path: parent.to_path_buf(),
            message: format!("failed to create response export directory: {e}"),
        })?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create(true);
    if redirect.overwrite {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    let mut file = opts.open(&redirect.path).map_err(|e| NuntioError::Io {
        path: redirect.path.clone(),
        message: format!("failed to open response redirect target: {e}"),
    })?;
    file.write_all(body).map_err(|e| NuntioError::Io {
        path: redirect.path.clone(),
        message: format!("failed to write response redirect target: {e}"),
    })?;
    Ok(())
}

/// Emit one versioned JSON object to `out` from an already-buffered response payload,
/// optionally attaching evaluated `# @assert` results.
pub fn write_json_from_buffered<W: Write>(
    request: &ResolvedRequest,
    head: &ResponseHead,
    timing: ResponseTiming,
    raw_body: Vec<u8>,
    assertions: Option<&AssertionSummary>,
    out: &mut W,
) -> Result<ResponseSummary, NuntioError> {
    let body_bytes = raw_body.len() as u64;

    let body = match String::from_utf8(raw_body) {
        Ok(text) => JsonBody {
            encoding: "utf8",
            data: text,
        },
        Err(err) => JsonBody {
            encoding: "base64",
            data: STANDARD.encode(err.into_bytes()),
        },
    };

    let headers: Vec<JsonHeader> = head.headers.iter().map(encode_header).collect();

    let doc = JsonOutputV1 {
        version: JSON_OUTPUT_VERSION,
        request: JsonRequestInfo {
            name: request.name.clone(),
            method: request.method_label().to_string(),
        },
        response: JsonResponseInfo {
            status: head.status.numeric_code(),
            http_version: head.http_version.clone(),
            headers,
            body,
            body_bytes,
        },
        timing,
        assertions,
    };

    let serialized = serde_json::to_string(&doc).map_err(|e| NuntioError::Output(e.to_string()))?;
    writeln!(out, "{serialized}").map_err(|e| NuntioError::Output(e.to_string()))?;
    out.flush()
        .map_err(|e| NuntioError::Output(e.to_string()))?;

    Ok(ResponseSummary {
        status: head.status,
        body_bytes,
        timing,
    })
}

/// Buffer the complete HTTP response, then emit one versioned JSON object to `out`.
/// If the transfer fails or is cancelled, leaves `out` empty.
pub async fn write_json_response<W: Write>(
    request: &ResolvedRequest,
    stream: &mut ResponseStream,
    out: &mut W,
) -> Result<ResponseSummary, NuntioError> {
    let mut raw_body = Vec::new();
    while let Some(chunk) = stream.next_chunk().await? {
        raw_body.extend_from_slice(&chunk);
    }

    let head = stream.head().clone();
    let timing = stream.timing();
    write_json_from_buffered(request, &head, timing, raw_body, None, out)
}

#[derive(Debug, Serialize)]
struct JsonlHeadersRecord {
    version: u32,
    #[serde(rename = "type")]
    record_type: &'static str,
    status: u16,
    http_version: String,
    headers: Vec<JsonHeader>,
}

#[derive(Debug, Serialize)]
struct JsonlChunkRecord {
    version: u32,
    #[serde(rename = "type")]
    record_type: &'static str,
    encoding: &'static str,
    data: String,
}

#[derive(Debug, Serialize)]
struct JsonlEndTiming {
    #[serde(skip_serializing_if = "Option::is_none")]
    headers_ms: Option<u64>,
    total_ms: u64,
}

#[derive(Debug, Serialize)]
struct JsonlEndRecord<'a> {
    version: u32,
    #[serde(rename = "type")]
    record_type: &'static str,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
    body_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    timing: Option<JsonlEndTiming>,
}

fn write_jsonl_line<W: Write, T: Serialize>(out: &mut W, record: &T) -> Result<(), NuntioError> {
    let serialized =
        serde_json::to_string(record).map_err(|e| NuntioError::Output(e.to_string()))?;
    writeln!(out, "{serialized}").map_err(|e| NuntioError::Output(e.to_string()))?;
    out.flush()
        .map_err(|e| NuntioError::Output(e.to_string()))?;
    Ok(())
}

/// Emit a terminal `end` record for a failure occurring before headers were received.
pub fn write_jsonl_pre_header_error<W: Write>(
    out: &mut W,
    code: &str,
    message: &str,
    total_ms: Option<u64>,
) -> Result<(), NuntioError> {
    let record = JsonlEndRecord {
        version: STREAM_PROTOCOL_VERSION,
        record_type: "end",
        state: "error",
        code: Some(code),
        message: Some(message),
        body_bytes: 0,
        timing: total_ms.map(|t| JsonlEndTiming {
            headers_ms: None,
            total_ms: t,
        }),
    };
    write_jsonl_line(out, &record)
}

/// Emit a terminal `end` record for cancellation occurring before headers were received.
pub fn write_jsonl_pre_header_cancelled<W: Write>(
    out: &mut W,
    total_ms: Option<u64>,
) -> Result<(), NuntioError> {
    let record = JsonlEndRecord {
        version: STREAM_PROTOCOL_VERSION,
        record_type: "end",
        state: "cancelled",
        code: None,
        message: None,
        body_bytes: 0,
        timing: total_ms.map(|t| JsonlEndTiming {
            headers_ms: None,
            total_ms: t,
        }),
    };
    write_jsonl_line(out, &record)
}

/// Emit a terminal `end` record for a `TransportError` occurring before headers arrived.
pub fn write_jsonl_transport_pre_header_failure<W: Write>(
    out: &mut W,
    err: &TransportError,
    total_ms: Option<u64>,
) -> Result<(), NuntioError> {
    if err.kind == TransportErrorKind::Cancelled {
        write_jsonl_pre_header_cancelled(out, total_ms)
    } else {
        write_jsonl_pre_header_error(out, err.kind.code(), &err.message, total_ms)
    }
}

/// Stream a response using the version 1 JSON Lines protocol:
/// 1. `headers` record immediately upon response head arrival (even before body bytes arrive)
/// 2. Zero or more base64 `chunk` records as raw bytes arrive
/// 3. One terminal `end` record (`closed`, `cancelled`, or `error`)
pub async fn write_jsonl_response<W: Write>(
    stream: &mut ResponseStream,
    out: &mut W,
) -> Result<ResponseSummary, NuntioError> {
    write_jsonl_response_with_capture(stream, out, None).await
}

/// Same as `write_jsonl_response`, optionally accumulating raw response bytes into `capture`
/// so post-response assertions or redirects can still evaluate after the stream closes.
pub async fn write_jsonl_response_with_capture<W: Write>(
    stream: &mut ResponseStream,
    out: &mut W,
    mut capture: Option<&mut Vec<u8>>,
) -> Result<ResponseSummary, NuntioError> {
    let head = stream.head().clone();
    let headers_record = JsonlHeadersRecord {
        version: STREAM_PROTOCOL_VERSION,
        record_type: "headers",
        status: head.status.numeric_code(),
        http_version: head.http_version.clone(),
        headers: head.headers.iter().map(encode_header).collect(),
    };
    write_jsonl_line(out, &headers_record)?;

    loop {
        match stream.next_chunk().await {
            Ok(Some(chunk)) => {
                if !chunk.is_empty() {
                    if let Some(buf) = capture.as_deref_mut() {
                        buf.extend_from_slice(&chunk);
                    }
                    let chunk_record = JsonlChunkRecord {
                        version: STREAM_PROTOCOL_VERSION,
                        record_type: "chunk",
                        encoding: "base64",
                        data: STANDARD.encode(&chunk),
                    };
                    write_jsonl_line(out, &chunk_record)?;
                }
            }
            Ok(None) => {
                let timing = stream.timing();
                let end_record = JsonlEndRecord {
                    version: STREAM_PROTOCOL_VERSION,
                    record_type: "end",
                    state: "closed",
                    code: None,
                    message: None,
                    body_bytes: stream.body_bytes(),
                    timing: Some(JsonlEndTiming {
                        headers_ms: Some(timing.headers_ms),
                        total_ms: timing.total_ms,
                    }),
                };
                write_jsonl_line(out, &end_record)?;
                return Ok(ResponseSummary {
                    status: head.status,
                    body_bytes: stream.body_bytes(),
                    timing,
                });
            }
            Err(err) => {
                let timing = stream.timing();
                let is_cancelled = err.kind == TransportErrorKind::Cancelled;
                let end_record = JsonlEndRecord {
                    version: STREAM_PROTOCOL_VERSION,
                    record_type: "end",
                    state: if is_cancelled { "cancelled" } else { "error" },
                    code: if is_cancelled {
                        None
                    } else {
                        Some(err.kind.code())
                    },
                    message: if is_cancelled {
                        None
                    } else {
                        Some(err.message.as_str())
                    },
                    body_bytes: stream.body_bytes(),
                    timing: Some(JsonlEndTiming {
                        headers_ms: Some(timing.headers_ms),
                        total_ms: timing.total_ms,
                    }),
                };
                write_jsonl_line(out, &end_record)?;
                return Err(err.into());
            }
        }
    }
}
