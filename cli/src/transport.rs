use std::fmt;

use serde::Serialize;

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseHead {
    pub status: u16,
    pub http_version: String,
    pub headers: Vec<ResponseHeader>,
    pub headers_ms: u64,
    pub is_sse: bool,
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
