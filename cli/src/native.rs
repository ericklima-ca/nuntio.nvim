use std::error::Error as StdError;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, Version};
use reqwest::{Client, redirect, retry};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::cookies::CookieJar;
use crate::executor::ExecuteOptions;
use crate::redact::redact_url;
use crate::resolver::{ResolvedRequest, ResolvedTarget};
use crate::sse::is_active_sse;
use crate::transport::{
    CompletionState, ResponseHead, ResponseHeader, ResponseTiming, TransportError,
    TransportErrorKind,
};

#[derive(Debug, Clone)]
pub struct NativeTransport {
    client: Client,
}

impl NativeTransport {
    /// Build a reusable Reqwest HTTP client configured with explicit standalone policies:
    /// - HTTP/1.1 and HTTP/2 negotiation
    /// - TLS certificate verification enabled (default)
    /// - Automatic redirects disabled
    /// - Automatic retries disabled
    pub fn new() -> Result<Self, TransportError> {
        Self::build(true)
    }

    /// Build a reusable Reqwest HTTP client with system proxies disabled (useful for
    /// deterministic local test servers).
    pub fn without_proxy() -> Result<Self, TransportError> {
        Self::build(false)
    }

    /// Construct a `NativeTransport` from a pre-configured `reqwest::Client`.
    pub fn from_client(client: Client) -> Self {
        Self { client }
    }

    fn build(use_system_proxy: bool) -> Result<Self, TransportError> {
        let mut builder = Client::builder()
            .redirect(redirect::Policy::none())
            .retry(retry::never());
        if !use_system_proxy {
            builder = builder.no_proxy();
        }
        let client = builder.build().map_err(|e| {
            TransportError::new(
                TransportErrorKind::Setup,
                format!("failed to initialize HTTP client: {e}"),
            )
        })?;
        Ok(Self { client })
    }

    pub async fn send(
        &self,
        request: &ResolvedRequest,
        options: ExecuteOptions,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<NativeResponseStream, TransportError> {
        if *cancel_rx.borrow() {
            return Err(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            ));
        }

        let ResolvedTarget::Http {
            method: method_str,
            url,
            http_version: req_http_version,
            cookie_jar,
            ..
        } = &request.target
        else {
            return Err(TransportError::new(
                TransportErrorKind::UnsupportedFeature,
                "HTTP native transport cannot execute non-HTTP requests",
            ));
        };

        let redacted_url = redact_url(url);

        let method = Method::from_bytes(method_str.as_bytes()).map_err(|e| {
            TransportError::new(
                TransportErrorKind::Transport,
                format!("invalid HTTP method '{method_str}': {e}"),
            )
        })?;

        let mut header_map = HeaderMap::new();
        let mut explicit_cookie_vals: Vec<String> = Vec::new();
        for h in &request.headers {
            if h.name.eq_ignore_ascii_case("cookie") {
                if !h.value.trim().is_empty() {
                    explicit_cookie_vals.push(h.value.clone());
                }
                continue;
            }
            let name = HeaderName::from_bytes(h.name.as_bytes()).map_err(|e| {
                TransportError::new(
                    TransportErrorKind::Transport,
                    format!("invalid header name '{}': {e}", h.name),
                )
            })?;
            let value = HeaderValue::from_bytes(h.value.as_bytes()).map_err(|_| {
                TransportError::new(
                    TransportErrorKind::Transport,
                    format!("invalid header value for '{}'", h.name),
                )
            })?;
            header_map.append(name, value);
        }

        // Inject matching cookies from persistent cookie jar if configured
        let mut combined_cookies: Vec<String> = Vec::new();
        if let Some(jar_path) = cookie_jar
            && let Ok(jar) = CookieJar::load(jar_path)
            && let Some(jar_hdr) = jar.matching_cookie_header(url)
        {
            combined_cookies.push(jar_hdr);
        }
        combined_cookies.extend(explicit_cookie_vals);
        if !combined_cookies.is_empty() {
            let merged = combined_cookies.join("; ");
            let value = HeaderValue::from_bytes(merged.as_bytes()).map_err(|_| {
                TransportError::new(
                    TransportErrorKind::Transport,
                    "invalid Cookie header value".to_string(),
                )
            })?;
            header_map.insert(http::header::COOKIE, value);
        }

        let mut builder = self.client.request(method, url).headers(header_map);

        if let Some(version) = *req_http_version {
            builder = builder.version(version);
        }

        if !request.body.is_empty() {
            builder = builder.body(request.body.clone());
        }

        let started_at = Instant::now();
        let establishment_deadline = started_at + options.timeout;

        let send_fut = builder.send();
        tokio::pin!(send_fut);

        let response = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx) => {
                return Err(TransportError::new(
                    TransportErrorKind::Cancelled,
                    "request cancelled",
                ));
            }
            _ = tokio::time::sleep_until(establishment_deadline) => {
                return Err(TransportError::new(
                    TransportErrorKind::Timeout,
                    format!(
                        "request timed out after {}ms for {redacted_url}",
                        options.timeout.as_millis()
                    ),
                ));
            }
            res = &mut send_fut => {
                res.map_err(|err| classify_reqwest_error(err, &redacted_url, false))?
            }
        };

        let headers_ms = elapsed_ms(started_at);
        let status = response.status().as_u16();
        let http_version = format_http_version(response.version());
        let headers: Vec<ResponseHeader> = response
            .headers()
            .iter()
            .map(|(name, value)| ResponseHeader::text(name.as_str(), value.as_bytes().to_vec()))
            .collect();

        // Persist any `Set-Cookie` headers into the configured cookie jar
        if let Some(jar_path) = cookie_jar
            && headers
                .iter()
                .any(|h| h.name.eq_ignore_ascii_case("set-cookie"))
            && let Ok(mut jar) = CookieJar::load(jar_path)
            && jar.apply_response_headers(url, &headers) > 0
        {
            let _ = jar.save(jar_path);
        }

        let is_sse = is_active_sse(&request.headers, status, &headers);

        // Default deadline applies through SSE stream establishment only; once SSE is
        // established, it stays open until server close or cancellation unless the caller
        // explicitly requested a total timeout.
        let body_deadline = if is_sse && !options.enforce_timeout_on_sse {
            None
        } else {
            Some(establishment_deadline)
        };

        let head = ResponseHead::http(status, http_version, headers, headers_ms, is_sse);

        Ok(NativeResponseStream {
            response,
            head,
            started_at,
            body_deadline,
            timeout: options.timeout,
            cancel_rx,
            redacted_url,
            body_bytes: 0,
            state: CompletionState::Open,
            total_ms: None,
        })
    }
}

pub struct NativeResponseStream {
    response: reqwest::Response,
    head: ResponseHead,
    started_at: Instant,
    body_deadline: Option<Instant>,
    timeout: Duration,
    cancel_rx: watch::Receiver<bool>,
    redacted_url: String,
    body_bytes: u64,
    state: CompletionState,
    total_ms: Option<u64>,
}

impl NativeResponseStream {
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
        let total_ms = self
            .total_ms
            .unwrap_or_else(|| elapsed_ms(self.started_at))
            .max(self.head.headers_ms);
        ResponseTiming {
            headers_ms: self.head.headers_ms,
            total_ms,
        }
    }

    /// Consume the next response body chunk while enforcing the active deadline
    /// (total deadline for finite responses or explicit SSE timeout; unbounded
    /// for established SSE streams under default timeout) and cancellation token.
    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, TransportError> {
        if self.state != CompletionState::Open {
            return Ok(None);
        }

        if *self.cancel_rx.borrow() {
            self.state = CompletionState::Cancelled;
            self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
            return Err(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            ));
        }

        let chunk_result = tokio::select! {
            biased;
            _ = wait_cancelled(&mut self.cancel_rx) => {
                self.state = CompletionState::Cancelled;
                self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                return Err(TransportError::new(
                    TransportErrorKind::Cancelled,
                    "request cancelled",
                ));
            }
            _ = sleep_until_opt(self.body_deadline) => {
                self.state = CompletionState::Error;
                self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                return Err(TransportError::new(
                    TransportErrorKind::Timeout,
                    format!(
                        "response body transfer timed out after {}ms for {}",
                        self.timeout.as_millis(),
                        self.redacted_url
                    ),
                ));
            }
            res = self.response.chunk() => res,
        };

        match chunk_result {
            Ok(Some(bytes)) => {
                self.body_bytes = self.body_bytes.saturating_add(bytes.len() as u64);
                Ok(Some(bytes))
            }
            Ok(None) => {
                self.state = CompletionState::Closed;
                self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                Ok(None)
            }
            Err(err) => {
                self.state = CompletionState::Error;
                self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                Err(classify_reqwest_error(err, &self.redacted_url, true))
            }
        }
    }
}

pub(crate) async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

pub(crate) async fn sleep_until_opt(deadline: Option<Instant>) {
    match deadline {
        Some(instant) => tokio::time::sleep_until(instant).await,
        None => std::future::pending::<()>().await,
    }
}

pub(crate) fn elapsed_ms(started_at: Instant) -> u64 {
    started_at.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn format_http_version(version: Version) -> String {
    match version {
        Version::HTTP_09 => "HTTP/0.9".to_string(),
        Version::HTTP_10 => "HTTP/1.0".to_string(),
        Version::HTTP_11 => "HTTP/1.1".to_string(),
        Version::HTTP_2 => "HTTP/2".to_string(),
        Version::HTTP_3 => "HTTP/3".to_string(),
        other => format!("{other:?}"),
    }
}

fn classify_reqwest_error(
    err: reqwest::Error,
    redacted_url: &str,
    reading_body: bool,
) -> TransportError {
    let is_timeout = err.is_timeout();
    let is_connect = err.is_connect();
    let is_body = err.is_body();
    let sanitized = err.without_url();

    let mut cause_chain = Vec::new();
    let mut is_tls = false;
    let mut current: Option<&(dyn StdError + 'static)> = Some(&sanitized);
    while let Some(source) = current {
        let msg = source.to_string();
        let lower = msg.to_ascii_lowercase();
        if lower.contains("tls")
            || lower.contains("ssl")
            || lower.contains("certificate")
            || lower.contains("cert ")
            || lower.contains("handshake")
            || lower.contains("unknown issuer")
        {
            is_tls = true;
        }
        if cause_chain.last().map(String::as_str) != Some(msg.as_str()) {
            cause_chain.push(msg);
        }
        current = source.source();
    }

    let detail = if cause_chain.len() > 1 {
        cause_chain.join(": ")
    } else {
        sanitized.to_string()
    };

    let (kind, prefix) = if is_timeout {
        (TransportErrorKind::Timeout, "request timed out")
    } else if is_tls {
        (TransportErrorKind::Tls, "TLS error")
    } else if reading_body || is_body {
        (
            TransportErrorKind::IncompleteTransfer,
            "incomplete response transfer",
        )
    } else if is_connect {
        (TransportErrorKind::Connection, "connection failed")
    } else {
        (TransportErrorKind::Transport, "HTTP transport error")
    };

    TransportError::new(kind, format!("{prefix} for {redacted_url}: {detail}"))
}
