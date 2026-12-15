use std::fs::{self, OpenOptions};
use std::io::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;

use crate::assertions::AssertionSummary;
use crate::document::ParsedDocument;
use crate::error::NuntioError;
use crate::executor::ResponseStream;
use crate::protocol::{GrpcCode, GrpcTarget, Protocol, ResponseStatus};
use crate::redact::{SecretScrubber, redact_metadata_value};
use crate::resolver::{ResolvedRedirect, ResolvedRequest};
use crate::transport::{
    ResponseHead, ResponseHeader, ResponseTiming, TransportError, TransportErrorKind,
};

pub const JSON_OUTPUT_VERSION: u32 = 1;
pub const JSON_GRPC_OUTPUT_VERSION: u32 = 2;
pub const STREAM_PROTOCOL_VERSION: u32 = 1;
pub const STREAM_PROTOCOL_V2: u32 = 2;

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
        status: stream.head().status,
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

#[derive(Debug, Serialize)]
struct JsonGrpcOutputV2<'a> {
    version: u32,
    protocol: &'static str,
    request: JsonGrpcRequestInfo<'a>,
    response: JsonGrpcResponseInfo,
    timing: ResponseTiming,
    #[serde(skip_serializing_if = "Option::is_none")]
    assertions: Option<&'a AssertionSummary>,
}

#[derive(Debug, Serialize)]
struct JsonGrpcRequestInfo<'a> {
    name: Option<String>,
    method: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<&'a GrpcTarget>,
}

#[derive(Debug, Serialize)]
struct JsonGrpcStatusInfo {
    code: u16,
    name: &'static str,
    message: String,
}

#[derive(Debug, Serialize)]
struct JsonGrpcResponseInfo {
    status: JsonGrpcStatusInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_version: Option<String>,
    initial_metadata: Vec<JsonHeader>,
    trailers: Vec<JsonHeader>,
    body: JsonBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    messages: Option<Vec<serde_json::Value>>,
    body_bytes: u64,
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

fn encode_grpc_metadata_header(
    h: &ResponseHeader,
    redact: bool,
    scrubber: Option<&SecretScrubber>,
) -> JsonHeader {
    let canonical = h.canonical_text();
    if redact {
        let safe = redact_metadata_value(&h.name, &canonical, scrubber);
        let encoding = if h.is_binary && safe != "<redacted>" {
            Some("base64")
        } else {
            None
        };
        JsonHeader {
            name: h.name.clone(),
            value: safe,
            encoding,
        }
    } else {
        JsonHeader {
            name: h.name.clone(),
            value: canonical,
            encoding: if h.is_binary { Some("base64") } else { None },
        }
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

    if head.protocol == Protocol::Grpc {
        let scrubber = request.secret_scrubber();
        let grpc_code = head.grpc_status().unwrap_or(GrpcCode::Unknown);
        let grpc_msg = head.grpc_message().unwrap_or_default().to_string();
        let initial_metadata: Vec<JsonHeader> = head
            .headers
            .iter()
            .map(|h| encode_grpc_metadata_header(h, true, Some(&scrubber)))
            .collect();
        let trailers: Vec<JsonHeader> = head
            .trailers
            .iter()
            .map(|h| encode_grpc_metadata_header(h, true, Some(&scrubber)))
            .collect();

        let (streaming, messages) = if head.is_grpc_server_stream() {
            let parsed_msgs: Vec<serde_json::Value> = if body.encoding == "utf8" {
                body.data
                    .lines()
                    .filter_map(|line| {
                        let t = line.trim();
                        if t.is_empty() {
                            None
                        } else {
                            serde_json::from_str::<serde_json::Value>(t).ok()
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            (Some(true), Some(parsed_msgs))
        } else {
            (None, None)
        };

        let doc = JsonGrpcOutputV2 {
            version: JSON_GRPC_OUTPUT_VERSION,
            protocol: "grpc",
            request: JsonGrpcRequestInfo {
                name: request.name.clone(),
                method: "GRPC",
                target: request.grpc_target(),
            },
            response: JsonGrpcResponseInfo {
                status: JsonGrpcStatusInfo {
                    code: grpc_code.as_u16(),
                    name: grpc_code.canonical_name(),
                    message: grpc_msg,
                },
                streaming,
                http_status: head.http_status(),
                http_version: head.grpc.as_ref().and_then(|g| g.http_version.clone()),
                initial_metadata,
                trailers,
                body,
                messages,
                body_bytes,
            },
            timing,
            assertions,
        };

        let serialized =
            serde_json::to_string(&doc).map_err(|e| NuntioError::Output(e.to_string()))?;
        writeln!(out, "{serialized}").map_err(|e| NuntioError::Output(e.to_string()))?;
        out.flush()
            .map_err(|e| NuntioError::Output(e.to_string()))?;

        return Ok(ResponseSummary {
            status: head.status,
            body_bytes,
            timing,
        });
    }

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

#[derive(Debug, Serialize)]
struct JsonlV2HeadersRecord {
    version: u32,
    protocol: &'static str,
    #[serde(rename = "type")]
    record_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_version: Option<String>,
    initial_metadata: Vec<JsonHeader>,
}

#[derive(Debug, Serialize)]
struct JsonlV2ChunkRecord {
    version: u32,
    protocol: &'static str,
    #[serde(rename = "type")]
    record_type: &'static str,
    encoding: &'static str,
    data: String,
}

#[derive(Debug, Serialize)]
struct JsonlV2EndRecord<'a> {
    version: u32,
    protocol: &'static str,
    #[serde(rename = "type")]
    record_type: &'static str,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    grpc_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grpc_status_name: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    grpc_message: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trailers: Option<Vec<JsonHeader>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    messages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<&'a str>,
    body_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    timing: Option<JsonlEndTiming>,
}

/// Emit a v2 gRPC terminal `end` record for an error occurring before initial metadata arrived.
pub fn write_jsonl_v2_pre_header_error<W: Write>(
    out: &mut W,
    code: &str,
    message: &str,
    total_ms: Option<u64>,
) -> Result<(), NuntioError> {
    let record = JsonlV2EndRecord {
        version: STREAM_PROTOCOL_V2,
        protocol: "grpc",
        record_type: "end",
        state: "error",
        grpc_status: None,
        grpc_status_name: None,
        grpc_message: None,
        trailers: None,
        messages: None,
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

/// Emit a v2 gRPC terminal `end` record for local cancellation occurring before headers arrived.
pub fn write_jsonl_v2_pre_header_cancelled<W: Write>(
    out: &mut W,
    total_ms: Option<u64>,
) -> Result<(), NuntioError> {
    let record = JsonlV2EndRecord {
        version: STREAM_PROTOCOL_V2,
        protocol: "grpc",
        record_type: "end",
        state: "cancelled",
        grpc_status: None,
        grpc_status_name: None,
        grpc_message: None,
        trailers: None,
        messages: None,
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

/// Emit a v2 gRPC terminal `end` record for a pre-header `TransportError`.
pub fn write_jsonl_v2_transport_pre_header_failure<W: Write>(
    out: &mut W,
    err: &TransportError,
    total_ms: Option<u64>,
) -> Result<(), NuntioError> {
    if err.kind == TransportErrorKind::Cancelled {
        write_jsonl_v2_pre_header_cancelled(out, total_ms)
    } else {
        write_jsonl_v2_pre_header_error(out, err.kind.code(), &err.message, total_ms)
    }
}

/// Stream a response using JSON Lines (v1 for HTTP, v2 for gRPC) without metadata redaction
/// (for the private stdio execution channel).
pub async fn write_jsonl_response<W: Write>(
    stream: &mut ResponseStream,
    out: &mut W,
) -> Result<ResponseSummary, NuntioError> {
    write_jsonl_response_internal(stream, out, None, false, None).await
}

/// Same as `write_jsonl_response`, optionally accumulating raw response bytes into `capture`
/// so post-response assertions or redirects can evaluate after the stream closes.
pub async fn write_jsonl_response_with_capture<W: Write>(
    stream: &mut ResponseStream,
    out: &mut W,
    capture: Option<&mut Vec<u8>>,
) -> Result<ResponseSummary, NuntioError> {
    write_jsonl_response_internal(stream, out, capture, false, None).await
}

/// Public CLI `--output jsonl` writer: preserves HTTP v1 byte-for-byte, and for gRPC v2
/// redacts sensitive response metadata/trailers while keeping canonical JSON response bytes intact.
pub async fn write_cli_jsonl_response_with_capture<W: Write>(
    stream: &mut ResponseStream,
    out: &mut W,
    capture: Option<&mut Vec<u8>>,
    scrubber: Option<&SecretScrubber>,
) -> Result<ResponseSummary, NuntioError> {
    write_jsonl_response_internal(stream, out, capture, true, scrubber).await
}

async fn write_jsonl_response_internal<W: Write>(
    stream: &mut ResponseStream,
    out: &mut W,
    mut capture: Option<&mut Vec<u8>>,
    redact_grpc_metadata: bool,
    scrubber: Option<&SecretScrubber>,
) -> Result<ResponseSummary, NuntioError> {
    let head = stream.head().clone();
    if head.protocol == Protocol::Grpc {
        let initial_metadata: Vec<JsonHeader> = head
            .headers
            .iter()
            .map(|h| encode_grpc_metadata_header(h, redact_grpc_metadata, scrubber))
            .collect();
        let headers_record = JsonlV2HeadersRecord {
            version: STREAM_PROTOCOL_V2,
            protocol: "grpc",
            record_type: "headers",
            streaming: if head.is_grpc_server_stream() {
                Some(true)
            } else {
                None
            },
            http_status: head.http_status(),
            http_version: head.grpc.as_ref().and_then(|g| g.http_version.clone()),
            initial_metadata,
        };
        write_jsonl_line(out, &headers_record)?;

        loop {
            match stream.next_chunk().await {
                Ok(Some(chunk)) => {
                    if !chunk.is_empty() {
                        if let Some(buf) = capture.as_deref_mut() {
                            buf.extend_from_slice(&chunk);
                        }
                        let chunk_record = JsonlV2ChunkRecord {
                            version: STREAM_PROTOCOL_V2,
                            protocol: "grpc",
                            record_type: "chunk",
                            encoding: "base64",
                            data: STANDARD.encode(&chunk),
                        };
                        write_jsonl_line(out, &chunk_record)?;
                    }
                }
                Ok(None) => {
                    // Read the finalized head AFTER draining so server-streaming terminal status,
                    // sanitized message, trailers, and decoded message count are authoritative.
                    let final_head = stream.head();
                    let timing = stream.timing();
                    let grpc_code = final_head.grpc_status().unwrap_or(GrpcCode::Unknown);
                    let grpc_message = final_head.grpc_message().unwrap_or_default();
                    let trailers: Vec<JsonHeader> = final_head
                        .trailers
                        .iter()
                        .map(|h| encode_grpc_metadata_header(h, redact_grpc_metadata, scrubber))
                        .collect();
                    let end_record = JsonlV2EndRecord {
                        version: STREAM_PROTOCOL_V2,
                        protocol: "grpc",
                        record_type: "end",
                        state: "closed",
                        grpc_status: Some(grpc_code.as_u16()),
                        grpc_status_name: Some(grpc_code.canonical_name()),
                        grpc_message: Some(grpc_message),
                        trailers: Some(trailers),
                        messages: final_head.grpc_stream_messages(),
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
                        status: final_head.status,
                        body_bytes: stream.body_bytes(),
                        timing,
                    });
                }
                Err(err) => {
                    let timing = stream.timing();
                    let is_cancelled = err.kind == TransportErrorKind::Cancelled;
                    let end_record = JsonlV2EndRecord {
                        version: STREAM_PROTOCOL_V2,
                        protocol: "grpc",
                        record_type: "end",
                        state: if is_cancelled { "cancelled" } else { "error" },
                        grpc_status: None,
                        grpc_status_name: None,
                        grpc_message: None,
                        trailers: None,
                        messages: stream.head().grpc_stream_messages(),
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
