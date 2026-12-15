use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;

use crate::protocol::{GrpcCode, Protocol, ResponseStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransportMode {
    #[default]
    Native,
    Curl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHeader {
    pub name: String,
    pub value: Vec<u8>,
    /// True for gRPC binary metadata (`-bin`), where `value` stores raw decoded bytes
    /// and canonical display/assertion text is standard base64.
    pub is_binary: bool,
}

impl ResponseHeader {
    pub fn text(name: impl Into<String>, value: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            is_binary: false,
        }
    }

    pub fn binary(name: impl Into<String>, raw_bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            value: raw_bytes.into(),
            is_binary: true,
        }
    }

    /// Canonical string representation of the header/metadata value.
    /// Binary metadata (`is_binary == true`) is always encoded as canonical standard base64.
    pub fn canonical_text(&self) -> String {
        if self.is_binary {
            STANDARD.encode(&self.value)
        } else {
            String::from_utf8_lossy(&self.value).into_owned()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcResponseMeta {
    pub code: GrpcCode,
    /// Sanitized gRPC status message (control chars stripped, known secrets scrubbed).
    pub message: String,
    /// Actual underlying HTTP transport status code, if available (never fabricated).
    pub http_status: Option<u16>,
    /// Actual underlying HTTP protocol version, if available (never fabricated).
    pub http_version: Option<String>,
    /// True when this response originates from a server-streaming gRPC method.
    pub is_server_stream: bool,
    /// Number of decoded protobuf messages emitted on a server-streaming gRPC response.
    pub stream_messages: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHead {
    pub protocol: Protocol,
    pub status: ResponseStatus,
    pub http_version: String,
    pub headers: Vec<ResponseHeader>,
    pub trailers: Vec<ResponseHeader>,
    pub headers_ms: u64,
    pub is_sse: bool,
    pub grpc: Option<GrpcResponseMeta>,
}

impl ResponseHead {
    pub fn http(
        status: u16,
        http_version: String,
        headers: Vec<ResponseHeader>,
        headers_ms: u64,
        is_sse: bool,
    ) -> Self {
        Self {
            protocol: Protocol::Http,
            status: ResponseStatus::Http(status),
            http_version,
            headers,
            trailers: Vec::new(),
            headers_ms,
            is_sse,
            grpc: None,
        }
    }

    pub fn grpc(
        code: GrpcCode,
        sanitized_message: String,
        http_status: Option<u16>,
        http_version: Option<String>,
        initial_metadata: Vec<ResponseHeader>,
        trailers: Vec<ResponseHeader>,
        headers_ms: u64,
    ) -> Self {
        Self {
            protocol: Protocol::Grpc,
            status: ResponseStatus::Grpc(code),
            http_version: http_version.clone().unwrap_or_default(),
            headers: initial_metadata,
            trailers,
            headers_ms,
            is_sse: false,
            grpc: Some(GrpcResponseMeta {
                code,
                message: sanitized_message,
                http_status,
                http_version,
                is_server_stream: false,
                stream_messages: None,
            }),
        }
    }

    /// Initial response head for an open server-streaming gRPC call before terminal trailers arrive.
    pub fn grpc_server_stream_open(
        http_status: Option<u16>,
        http_version: Option<String>,
        initial_metadata: Vec<ResponseHeader>,
        headers_ms: u64,
    ) -> Self {
        Self {
            protocol: Protocol::Grpc,
            status: ResponseStatus::Grpc(GrpcCode::Ok),
            http_version: http_version.clone().unwrap_or_default(),
            headers: initial_metadata,
            trailers: Vec::new(),
            headers_ms,
            is_sse: false,
            grpc: Some(GrpcResponseMeta {
                code: GrpcCode::Ok,
                message: String::new(),
                http_status,
                http_version,
                is_server_stream: true,
                stream_messages: Some(0),
            }),
        }
    }

    /// Update a server-streaming gRPC response head with its authoritative terminal status,
    /// sanitized message, trailers, and decoded message count once the stream finishes.
    pub fn finalize_grpc_server_stream(
        &mut self,
        code: GrpcCode,
        sanitized_message: String,
        trailers: Vec<ResponseHeader>,
        messages: u64,
    ) {
        self.status = ResponseStatus::Grpc(code);
        self.trailers = trailers;
        if let Some(meta) = &mut self.grpc {
            meta.code = code;
            meta.message = sanitized_message;
            meta.is_server_stream = true;
            meta.stream_messages = Some(messages);
        }
    }

    pub fn is_grpc_server_stream(&self) -> bool {
        self.grpc.as_ref().is_some_and(|g| g.is_server_stream)
    }

    pub fn grpc_stream_messages(&self) -> Option<u64> {
        self.grpc.as_ref().and_then(|g| g.stream_messages)
    }

    /// Underlying HTTP status code if this is an HTTP response or a gRPC response that
    /// observed an actual HTTP status on the wire.
    pub fn http_status(&self) -> Option<u16> {
        match self.status {
            ResponseStatus::Http(code) => Some(code),
            ResponseStatus::Grpc(_) => self.grpc.as_ref().and_then(|g| g.http_status),
        }
    }

    pub fn grpc_status(&self) -> Option<GrpcCode> {
        self.status.grpc_code()
    }

    pub fn grpc_message(&self) -> Option<&str> {
        self.grpc.as_ref().map(|g| g.message.as_str())
    }

    /// Iterate initial metadata/headers followed by trailers in wire order.
    pub fn all_metadata(&self) -> impl Iterator<Item = &ResponseHeader> {
        self.headers.iter().chain(self.trailers.iter())
    }

    /// Case-insensitive last-value-wins lookup across initial metadata followed by trailers.
    pub fn metadata_last_value(&self, name: &str) -> Option<String> {
        self.trailers
            .iter()
            .rev()
            .chain(self.headers.iter().rev())
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(ResponseHeader::canonical_text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ResponseTiming {
    pub headers_ms: u64,
    pub total_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionState {
    Open,
    Closed,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportErrorKind {
    Timeout,
    Tls,
    Connection,
    IncompleteTransfer,
    Cancelled,
    Setup,
    InvalidInput,
    UnsupportedFeature,
    FeatureUnavailable,
    Reflection,
    Protocol,
    Transport,
}

impl TransportErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Tls => "tls_error",
            Self::Connection => "connection_failed",
            Self::IncompleteTransfer => "connection_closed",
            Self::Cancelled => "cancelled",
            Self::Setup => "setup_error",
            Self::InvalidInput => "invalid_request",
            Self::UnsupportedFeature => "unsupported_feature",
            Self::FeatureUnavailable => "feature_unavailable",
            Self::Reflection => "reflection_error",
            Self::Protocol => "protocol_error",
            Self::Transport => "transport_error",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransportError {
    pub kind: TransportErrorKind,
    pub message: String,
}

impl TransportError {
    pub fn new(kind: TransportErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for TransportError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_head_preserves_http_and_grpc_semantics_separately() {
        let http_head = ResponseHead::http(
            201,
            "HTTP/1.1".to_string(),
            vec![ResponseHeader::text("content-type", b"application/json")],
            12,
            false,
        );
        assert_eq!(http_head.protocol, Protocol::Http);
        assert_eq!(http_head.http_status(), Some(201));
        assert_eq!(http_head.grpc_status(), None);
        assert!(http_head.status.is_success());
        assert!(!http_head.status.should_fail_on_status());

        let grpc_head = ResponseHead::grpc(
            GrpcCode::NotFound,
            "item missing".to_string(),
            Some(200),
            Some("HTTP/2".to_string()),
            vec![
                ResponseHeader::text("x-trace", b"initial"),
                ResponseHeader::binary("x-bin-bin", b"\x01\x02\x03"),
            ],
            vec![ResponseHeader::text("x-trace", b"trailer")],
            8,
        );
        assert_eq!(grpc_head.protocol, Protocol::Grpc);
        assert_eq!(grpc_head.grpc_status(), Some(GrpcCode::NotFound));
        assert_eq!(grpc_head.http_status(), Some(200));
        assert_eq!(grpc_head.grpc_message(), Some("item missing"));
        assert!(!grpc_head.status.is_success());
        assert!(grpc_head.status.is_dependency_failure());
        assert!(grpc_head.status.should_fail_on_status());
        // Trailer overrides initial metadata under last-value-wins
        assert_eq!(
            grpc_head.metadata_last_value("X-Trace").as_deref(),
            Some("trailer")
        );
        // Binary metadata uses canonical standard base64
        assert_eq!(
            grpc_head.metadata_last_value("x-bin-bin").as_deref(),
            Some("AQID")
        );
    }
}
