use std::time::Duration;

use bytes::Bytes;
use tokio::sync::watch;

use crate::curl::{CurlResponseStream, CurlTransport};
use crate::grpc::GrpcTransport;
use crate::native::{NativeResponseStream, NativeTransport};
use crate::protocol::Protocol;
use crate::resolver::ResolvedRequest;
use crate::transport::{
    CompletionState, ResponseHead, ResponseTiming, TransportError, TransportErrorKind,
};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
pub struct ExecuteOptions {
    pub timeout: Duration,
    /// When `true` (explicit `--timeout` or per-request timeout), `timeout` bounds the
    /// entire transfer even for established SSE streams. When `false` (default deadline),
    /// an established SSE stream stays open until server close or cancellation.
    pub enforce_timeout_on_sse: bool,
}

impl Default for ExecuteOptions {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            enforce_timeout_on_sse: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CancelHandle {
    tx: watch::Sender<bool>,
}

impl CancelHandle {
    pub fn new() -> (Self, watch::Receiver<bool>) {
        let (tx, rx) = watch::channel(false);
        (Self { tx }, rx)
    }

    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

/// Completed unary response adapter for protocols whose full response body and terminal
/// status/trailers are resolved atomically (e.g., unary gRPC).
#[derive(Debug)]
pub struct UnaryResponseStream {
    head: ResponseHead,
    pending_body: Option<Bytes>,
    body_bytes: u64,
    timing: ResponseTiming,
    state: CompletionState,
}

impl UnaryResponseStream {
    pub fn new(head: ResponseHead, body: Bytes, timing: ResponseTiming) -> Self {
        let pending_body = if body.is_empty() { None } else { Some(body) };
        Self {
            head,
            pending_body,
            body_bytes: 0,
            timing,
            state: CompletionState::Open,
        }
    }

    pub fn head(&self) -> &ResponseHead {
        &self.head
    }

    pub fn body_bytes(&self) -> u64 {
        self.body_bytes
    }

    pub fn state(&self) -> CompletionState {
        self.state
    }

    pub fn timing(&self) -> ResponseTiming {
        self.timing
    }

    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, TransportError> {
        if self.state != CompletionState::Open {
            return Ok(None);
        }
        if let Some(bytes) = self.pending_body.take() {
            self.body_bytes = self.body_bytes.saturating_add(bytes.len() as u64);
            Ok(Some(bytes))
        } else {
            self.state = CompletionState::Closed;
            Ok(None)
        }
    }
}

/// Transport-independent response stream exposing response headers separately from
/// incremental body chunk consumption.
pub enum ResponseStream {
    Native(Box<NativeResponseStream>),
    Curl(Box<CurlResponseStream>),
    Unary(Box<UnaryResponseStream>),
    #[cfg(feature = "grpc")]
    GrpcStream(Box<crate::grpc::call::GrpcServerResponseStream>),
}

impl std::fmt::Debug for ResponseStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kind = match self {
            Self::Native(_) => "Native",
            Self::Curl(_) => "Curl",
            Self::Unary(_) => "Unary",
            #[cfg(feature = "grpc")]
            Self::GrpcStream(_) => "GrpcStream",
        };
        f.debug_struct("ResponseStream")
            .field("kind", &kind)
            .field("protocol", &self.head().protocol)
            .field("status", &self.head().status)
            .field("state", &self.state())
            .field("body_bytes", &self.body_bytes())
            .finish()
    }
}

impl ResponseStream {
    pub fn head(&self) -> &ResponseHead {
        match self {
            Self::Native(s) => s.head(),
            Self::Curl(s) => s.head(),
            Self::Unary(s) => s.head(),
            #[cfg(feature = "grpc")]
            Self::GrpcStream(s) => s.head(),
        }
    }

    pub fn body_bytes(&self) -> u64 {
        match self {
            Self::Native(s) => s.body_bytes(),
            Self::Curl(s) => s.body_bytes(),
            Self::Unary(s) => s.body_bytes(),
            #[cfg(feature = "grpc")]
            Self::GrpcStream(s) => s.body_bytes(),
        }
    }

    pub fn state(&self) -> CompletionState {
        match self {
            Self::Native(s) => s.state(),
            Self::Curl(s) => s.state(),
            Self::Unary(s) => s.state(),
            #[cfg(feature = "grpc")]
            Self::GrpcStream(s) => s.state(),
        }
    }

    pub fn timing(&self) -> ResponseTiming {
        match self {
            Self::Native(s) => s.timing(),
            Self::Curl(s) => s.timing(),
            Self::Unary(s) => s.timing(),
            #[cfg(feature = "grpc")]
            Self::GrpcStream(s) => s.timing(),
        }
    }

    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, TransportError> {
        match self {
            Self::Native(s) => s.next_chunk().await,
            Self::Curl(s) => s.next_chunk().await,
            Self::Unary(s) => s.next_chunk().await,
            #[cfg(feature = "grpc")]
            Self::GrpcStream(s) => s.next_chunk().await,
        }
    }
}

#[derive(Debug, Clone)]
enum TransportBackend {
    Native {
        http: NativeTransport,
        grpc: GrpcTransport,
    },
    Curl(CurlTransport),
}

/// Reusable request executor decoupled from CLI output and terminal rendering.
/// Exposes response headers separately from body consumption so finite HTTP,
/// SSE streams, unary gRPC, the Neovim stdio bridge, and the TUI share one execution path.
#[derive(Debug, Clone)]
pub struct Executor {
    backend: TransportBackend,
}

impl Executor {
    pub fn new() -> Result<Self, TransportError> {
        Ok(Self {
            backend: TransportBackend::Native {
                http: NativeTransport::new()?,
                grpc: GrpcTransport::new(),
            },
        })
    }

    pub fn with_transport(transport: NativeTransport) -> Self {
        Self {
            backend: TransportBackend::Native {
                http: transport,
                grpc: GrpcTransport::new(),
            },
        }
    }

    pub fn with_native_and_grpc(http: NativeTransport, grpc: GrpcTransport) -> Self {
        Self {
            backend: TransportBackend::Native { http, grpc },
        }
    }

    pub fn with_curl(transport: CurlTransport) -> Self {
        Self {
            backend: TransportBackend::Curl(transport),
        }
    }

    pub async fn execute(
        &self,
        request: &ResolvedRequest,
        options: ExecuteOptions,
        cancel_rx: watch::Receiver<bool>,
    ) -> Result<ResponseStream, TransportError> {
        match (&self.backend, request.protocol()) {
            (TransportBackend::Native { http, .. }, Protocol::Http) => http
                .send(request, options, cancel_rx)
                .await
                .map(|s| ResponseStream::Native(Box::new(s))),
            (TransportBackend::Native { grpc, .. }, Protocol::Grpc) => {
                grpc.send(request, options, cancel_rx).await
            }
            (TransportBackend::Curl(curl), Protocol::Http) => curl
                .send(request, options, cancel_rx)
                .await
                .map(|s| ResponseStream::Curl(Box::new(s))),
            (TransportBackend::Curl(_), Protocol::Grpc) => Err(TransportError::new(
                TransportErrorKind::UnsupportedFeature,
                "gRPC requests are not supported with --transport curl; use native transport",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::GrpcCode;

    #[tokio::test]
    async fn unary_response_stream_emits_body_once_and_closes() {
        let head = ResponseHead::grpc(
            GrpcCode::Ok,
            String::new(),
            Some(200),
            Some("HTTP/2".to_string()),
            Vec::new(),
            Vec::new(),
            5,
        );
        let timing = ResponseTiming {
            headers_ms: 5,
            total_ms: 9,
        };
        let mut stream = ResponseStream::Unary(Box::new(UnaryResponseStream::new(
            head,
            Bytes::from_static(br#"{"message":"hi"}"#),
            timing,
        )));

        let first = stream.next_chunk().await.unwrap().unwrap();
        assert_eq!(&first[..], br#"{"message":"hi"}"#);
        assert_eq!(stream.body_bytes(), 16);
        assert!(stream.next_chunk().await.unwrap().is_none());
        assert_eq!(stream.state(), CompletionState::Closed);
        assert_eq!(stream.timing(), timing);
    }
}
