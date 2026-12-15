use std::collections::HashMap;
use std::error::Error as StdError;
use std::future::poll_fn;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONTENT_TYPE, HeaderName, HeaderValue, TE, USER_AGENT};
use http::{HeaderMap, Method, Request as HttpRequest, Version};
use http_body_util::{BodyExt, Full};
use tokio::sync::watch;
use tokio::time::Instant;
use tonic::body::Body as TonicBody;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};
use tower_service::Service;

use crate::executor::{ExecuteOptions, ResponseStream, UnaryResponseStream};
use crate::grpc::codec::{
    DynamicDecoder, collect_json_any_type_names, collect_missing_any_types_from_message,
    decode_request_json, encode_grpc_frame, encode_response_json,
};
use crate::grpc::metadata::{
    GrpcMetadataEntry, decode_wire_binary_metadata_values, normalize_and_validate_metadata,
};
use crate::grpc::reflection::{ReflectionCache, classify_status_transport_source};
use crate::grpc::schema::LocalSchemaCache;
use crate::protocol::{GrpcCode, GrpcSecurity, GrpcTarget};
use crate::redact::{SecretScrubber, sanitize_grpc_message};
use crate::resolver::{ResolvedRequest, ResolvedTarget};
use crate::transport::{
    CompletionState, ResponseHead, ResponseHeader, ResponseTiming, TransportError,
    TransportErrorKind,
};

const MAX_GRPC_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Native reflected unary gRPC transport backed by Tonic HTTP/2 + Rustls + Prost Reflect.
///
/// Executes unary calls directly over `tonic::transport::Channel` (`tower_service::Service`)
/// so initial metadata and trailers remain strictly separate, underlying HTTP status/version
/// are preserved without fabrication, unary message cardinality is strictly enforced, and
/// transport faults are cleanly distinguished from server-provided gRPC statuses.
#[derive(Debug, Clone)]
pub struct GrpcTransport {
    reflection_cache: ReflectionCache,
    local_schema_cache: LocalSchemaCache,
    channels: Arc<StdMutex<HashMap<(String, GrpcSecurity), Channel>>>,
    /// Additional trusted CA certificates in PEM format (used by deterministic TLS tests;
    /// certificate verification is never disabled).
    extra_ca_certs_pem: Arc<Vec<Vec<u8>>>,
}

impl Default for GrpcTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl GrpcTransport {
    pub fn new() -> Self {
        Self {
            reflection_cache: ReflectionCache::new(),
            local_schema_cache: LocalSchemaCache::new(),
            channels: Arc::new(StdMutex::new(HashMap::new())),
            extra_ca_certs_pem: Arc::new(Vec::new()),
        }
    }

    /// Construct a `GrpcTransport` trusting specific PEM-encoded CA certificate(s)
    /// (for deterministic local TLS tests). Certificate verification remains strictly enabled.
    pub fn with_ca_certificates_pem(certs_pem: Vec<Vec<u8>>) -> Self {
        Self {
            reflection_cache: ReflectionCache::new(),
            local_schema_cache: LocalSchemaCache::new(),
            channels: Arc::new(StdMutex::new(HashMap::new())),
            extra_ca_certs_pem: Arc::new(certs_pem),
        }
    }

    pub(crate) async fn get_or_connect_channel(
        &self,
        target: &GrpcTarget,
        deadline: Instant,
        timeout_total: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
        scrubber: &SecretScrubber,
    ) -> Result<Channel, TransportError> {
        let cache_key = (target.authority.clone(), target.security);
        if let Some(existing) = self
            .channels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&cache_key)
            .cloned()
        {
            return Ok(existing);
        }

        let remaining = remaining_budget(deadline, timeout_total, &target.canonical_display())?;
        let origin = target.uri_origin();
        let mut endpoint = Endpoint::from_shared(origin.clone()).map_err(|err| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "invalid gRPC endpoint URI '{}': {}",
                    target.canonical_display(),
                    scrubber.scrub(&err.to_string())
                ),
            )
        })?;

        endpoint = endpoint.connect_timeout(remaining);

        if target.security == GrpcSecurity::Tls {
            let mut tls = if self.extra_ca_certs_pem.is_empty() {
                ClientTlsConfig::new().with_native_roots()
            } else {
                ClientTlsConfig::new()
            };
            for pem in self.extra_ca_certs_pem.iter() {
                tls = tls.ca_certificate(Certificate::from_pem(pem.clone()));
            }
            endpoint = endpoint.tls_config(tls).map_err(|err| {
                TransportError::new(
                    TransportErrorKind::Tls,
                    format!(
                        "failed to configure gRPC TLS for {}: {}",
                        target.canonical_display(),
                        scrubber.scrub(&err.to_string())
                    ),
                )
            })?;
        }

        let connect_fut = endpoint.connect();
        tokio::pin!(connect_fut);

        let channel = tokio::select! {
            biased;
            _ = wait_cancelled(cancel_rx) => {
                return Err(TransportError::new(
                    TransportErrorKind::Cancelled,
                    "request cancelled",
                ));
            }
            _ = tokio::time::sleep_until(deadline) => {
                return Err(TransportError::new(
                    TransportErrorKind::Timeout,
                    format!(
                        "gRPC connection timed out after {}ms for {}",
                        timeout_total.as_millis(),
                        target.canonical_display()
                    ),
                ));
            }
            res = &mut connect_fut => {
                res.map_err(|err| classify_transport_error(&err, target, scrubber))?
            }
        };

        self.channels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(cache_key, channel.clone());

        Ok(channel)
    }

    pub async fn send(
        &self,
        request: &ResolvedRequest,
        options: ExecuteOptions,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<ResponseStream, TransportError> {
        if *cancel_rx.borrow() {
            return Err(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            ));
        }

        let ResolvedTarget::Grpc { target, schema } = &request.target else {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                "gRPC transport requires a resolved gRPC target",
            ));
        };

        let scrubber = request.secret_scrubber();
        let validated_metadata = normalize_and_validate_metadata(
            request
                .headers
                .iter()
                .map(|h| (h.name.as_str(), h.value.as_str())),
        )
        .map_err(|err| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                sanitize_grpc_message(&err.message, Some(&scrubber)),
            )
        })?;

        let started_at = Instant::now();
        let deadline = started_at + options.timeout;
        let use_local_schema = schema.has_local_schema();

        let (channel, input_desc, output_name, output_desc, framed_req, is_server_streaming) =
            if use_local_schema {
                // Local `.proto` / protoset path: compile/decode schema and validate request JSON
                // BEFORE opening any network connection (never falls back to server reflection).
                let resolved_method = self
                    .local_schema_cache
                    .resolve_unary_method(
                        schema,
                        target,
                        deadline,
                        options.timeout,
                        &mut cancel_rx,
                        &scrubber,
                    )
                    .await?;
                let is_server_streaming = resolved_method.method.is_server_streaming();
                let input_desc = resolved_method.method.input();
                let output_desc = resolved_method.method.output();
                let output_name = output_desc.full_name().to_string();

                let dynamic_req = decode_request_json(&request.body, &input_desc, &scrubber)
                    .map_err(|err| {
                        if err.kind == TransportErrorKind::Reflection {
                            TransportError::new(
                                TransportErrorKind::InvalidInput,
                                format!(
                                    "{}; include the missing message's .proto or protoset file",
                                    err.message
                                ),
                            )
                        } else {
                            err
                        }
                    })?;
                let framed_req = encode_grpc_frame(&dynamic_req)?;

                let channel = self
                    .get_or_connect_channel(
                        target,
                        deadline,
                        options.timeout,
                        &mut cancel_rx,
                        &scrubber,
                    )
                    .await?;
                (
                    channel,
                    input_desc,
                    output_name,
                    output_desc,
                    framed_req,
                    is_server_streaming,
                )
            } else {
                // 1. Connect HTTP/2 (+ TLS if grpcs://) channel within the single execution deadline
                let channel = self
                    .get_or_connect_channel(
                        target,
                        deadline,
                        options.timeout,
                        &mut cancel_rx,
                        &scrubber,
                    )
                    .await?;

                // 2. Discover service & method descriptors via reflection (with cache reuse)
                let resolved_method = match self
                    .reflection_cache
                    .resolve_unary_method(
                        channel.clone(),
                        target,
                        &validated_metadata,
                        deadline,
                        options.timeout,
                        &mut cancel_rx,
                        &scrubber,
                    )
                    .await
                {
                    Ok(method) => method,
                    Err(err) => {
                        if should_evict_channel(&err) {
                            self.evict_channel(target);
                        }
                        return Err(err);
                    }
                };
                let is_server_streaming = resolved_method.method.is_server_streaming();

                // 3. Pre-resolve any google.protobuf.Any @type descriptors referenced by the request JSON
                let req_any_types = collect_json_any_type_names(&request.body);
                let active_pool = if req_any_types.is_empty() {
                    resolved_method.pool.clone()
                } else {
                    match self
                        .reflection_cache
                        .ensure_message_symbols(
                            channel.clone(),
                            target,
                            &validated_metadata,
                            &req_any_types,
                            deadline,
                            options.timeout,
                            &mut cancel_rx,
                            &scrubber,
                        )
                        .await
                    {
                        Ok(pool) => pool,
                        Err(err) => {
                            if should_evict_channel(&err) {
                                self.evict_channel(target);
                            }
                            return Err(err);
                        }
                    }
                };

                let input_desc = active_pool
                    .get_message_by_name(resolved_method.method.input().full_name())
                    .unwrap_or_else(|| resolved_method.method.input());
                let output_name = resolved_method.method.output().full_name().to_string();
                let output_desc = active_pool
                    .get_message_by_name(&output_name)
                    .unwrap_or_else(|| resolved_method.method.output());

                // 4. Validate & encode request JSON into protobuf wire frame BEFORE invoking the RPC
                let dynamic_req = decode_request_json(&request.body, &input_desc, &scrubber)?;
                let framed_req = encode_grpc_frame(&dynamic_req)?;
                (
                    channel,
                    input_desc,
                    output_name,
                    output_desc,
                    framed_req,
                    is_server_streaming,
                )
            };
        let _ = input_desc;

        // 5. Execute unary RPC directly over the HTTP/2 channel
        let remaining = remaining_budget(deadline, options.timeout, &target.canonical_display())?;
        let http_req = build_unary_http_request(
            target,
            &validated_metadata,
            remaining,
            framed_req,
            &scrubber,
        )?;

        let mut svc = channel.clone();
        let ready_fut = poll_fn(|cx| svc.poll_ready(cx));
        tokio::pin!(ready_fut);
        tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx) => {
                return Err(TransportError::new(
                    TransportErrorKind::Cancelled,
                    "request cancelled",
                ));
            }
            _ = tokio::time::sleep_until(deadline) => {
                return Err(TransportError::new(
                    TransportErrorKind::Timeout,
                    format!(
                        "gRPC request timed out after {}ms for {}",
                        options.timeout.as_millis(),
                        target.canonical_display()
                    ),
                ));
            }
            res = &mut ready_fut => {
                if let Err(err) = res {
                    self.evict_channel(target);
                    return Err(classify_transport_error(&err, target, &scrubber));
                }
            }
        }

        let call_fut = svc.call(http_req);
        tokio::pin!(call_fut);

        let http_resp = tokio::select! {
            biased;
            _ = wait_cancelled(&mut cancel_rx) => {
                return Err(TransportError::new(
                    TransportErrorKind::Cancelled,
                    "request cancelled",
                ));
            }
            _ = tokio::time::sleep_until(deadline) => {
                return Err(TransportError::new(
                    TransportErrorKind::Timeout,
                    format!(
                        "gRPC request timed out after {}ms for {}",
                        options.timeout.as_millis(),
                        target.canonical_display()
                    ),
                ));
            }
            res = &mut call_fut => {
                match res {
                    Ok(resp) => resp,
                    Err(err) => {
                        self.evict_channel(target);
                        return Err(classify_transport_error(&err, target, &scrubber));
                    }
                }
            }
        };

        let headers_ms = elapsed_ms(started_at);
        let http_status = http_resp.status();
        let actual_http_status = Some(http_status.as_u16());
        let actual_http_version = Some(format_http_version(http_resp.version()));
        let (parts, mut resp_body) = http_resp.into_parts();
        let initial_headers = parts.headers;

        // Validate gRPC-over-HTTP/2 response head strictly before buffering body frames.
        if http_status != http::StatusCode::OK {
            let ct_note = match initial_headers.get(CONTENT_TYPE) {
                Some(v) => match v.to_str() {
                    Ok(s) => {
                        let safe = sanitize_grpc_message(s, Some(&scrubber));
                        if safe.is_empty() {
                            String::new()
                        } else {
                            format!(" (content-type: '{safe}')")
                        }
                    }
                    Err(_) => " (non-ASCII content-type)".to_string(),
                },
                None => String::new(),
            };
            return Err(TransportError::new(
                TransportErrorKind::Protocol,
                format!(
                    "gRPC server returned unexpected HTTP status {} for {}{ct_note}",
                    http_status.as_u16(),
                    target.canonical_display()
                ),
            ));
        }
        validate_grpc_response_content_type(&initial_headers, target, &scrubber)?;
        validate_grpc_response_encoding(&initial_headers, &scrubber)?;

        let is_trailers_only = initial_headers.contains_key("grpc-status");

        // Server-streaming path: return live incremental stream immediately after validating
        // HTTP/2 headers so callers receive each decoded protobuf JSON message as it arrives.
        if is_server_streaming {
            let initial_metadata = if is_trailers_only {
                Vec::new()
            } else {
                extract_metadata_headers(&initial_headers, false)
            };
            let head = ResponseHead::grpc_server_stream_open(
                actual_http_status,
                actual_http_version,
                initial_metadata,
                headers_ms,
            );
            let stream = GrpcServerResponseStream {
                head,
                resp_body: Some(resp_body),
                is_trailers_only,
                initial_headers: if is_trailers_only {
                    Some(initial_headers)
                } else {
                    None
                },
                data_buf: Vec::new(),
                trailer_headers: None,
                output_desc,
                output_name,
                use_local_schema,
                channel,
                reflection_cache: self.reflection_cache.clone(),
                channels: self.channels.clone(),
                target: target.clone(),
                validated_metadata,
                scrubber,
                started_at,
                deadline,
                timeout_total: options.timeout,
                cancel_rx,
                headers_ms,
                total_ms: None,
                body_bytes: 0,
                messages_received: 0,
                state: CompletionState::Open,
            };
            return Ok(ResponseStream::GrpcStream(Box::new(stream)));
        }

        // Consume all DATA and TRAILERS frames within the same deadline & cancellation budget
        let mut data_buf: Vec<u8> = Vec::new();
        let mut trailer_headers: Option<HeaderMap> = None;

        loop {
            let next_frame = resp_body.frame();
            tokio::pin!(next_frame);
            let frame_opt = tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx) => {
                    return Err(TransportError::new(
                        TransportErrorKind::Cancelled,
                        "request cancelled",
                    ));
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return Err(TransportError::new(
                        TransportErrorKind::Timeout,
                        format!(
                            "gRPC response timed out after {}ms for {}",
                            options.timeout.as_millis(),
                            target.canonical_display()
                        ),
                    ));
                }
                res = &mut next_frame => res,
            };

            match frame_opt {
                None => break,
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) => {
                        if data_buf.len().saturating_add(data.len()) > MAX_GRPC_RESPONSE_BYTES {
                            return Err(TransportError::new(
                                TransportErrorKind::Protocol,
                                format!(
                                    "gRPC response exceeded maximum message size ({MAX_GRPC_RESPONSE_BYTES} bytes)"
                                ),
                            ));
                        }
                        data_buf.extend_from_slice(&data);
                    }
                    Err(frame) => {
                        if let Ok(trailers) = frame.into_trailers() {
                            match &mut trailer_headers {
                                Some(existing) => existing.extend(trailers),
                                None => trailer_headers = Some(trailers),
                            }
                        }
                    }
                },
                Some(Err(status_err)) => {
                    if let Some(te) = classify_status_transport_source(&status_err, &scrubber) {
                        if should_evict_channel(&te) {
                            self.evict_channel(target);
                        }
                        return Err(te);
                    }
                    return Err(TransportError::new(
                        TransportErrorKind::IncompleteTransfer,
                        format!(
                            "gRPC response stream interrupted for {}: {}",
                            target.canonical_display(),
                            sanitize_grpc_message(status_err.message(), Some(&scrubber))
                        ),
                    ));
                }
            }
        }

        // 6. Determine terminal status, message, separate initial metadata and trailers
        let (grpc_code, raw_message, initial_metadata, trailers) = if is_trailers_only {
            if !data_buf.is_empty() {
                return Err(TransportError::new(
                    TransportErrorKind::Protocol,
                    "malformed gRPC Trailers-Only response contained unexpected message data",
                ));
            }
            if trailer_headers.is_some() {
                return Err(TransportError::new(
                    TransportErrorKind::Protocol,
                    "malformed gRPC Trailers-Only response contained unexpected trailing headers",
                ));
            }
            let (code, msg) = parse_grpc_status_headers(&initial_headers, &scrubber)?;
            let trailers = extract_metadata_headers(&initial_headers, true);
            (code, msg, Vec::new(), trailers)
        } else {
            let Some(ref tr_map) = trailer_headers else {
                let http_note = actual_http_status
                    .map(|c| format!(" (HTTP {c})"))
                    .unwrap_or_default();
                return Err(TransportError::new(
                    TransportErrorKind::Protocol,
                    format!(
                        "incomplete gRPC response for {}: missing grpc-status trailer{http_note}",
                        target.canonical_display()
                    ),
                ));
            };
            let (code, msg) = parse_grpc_status_headers(tr_map, &scrubber)?;
            let initial_metadata = extract_metadata_headers(&initial_headers, false);
            let trailers = extract_metadata_headers(tr_map, true);
            (code, msg, initial_metadata, trailers)
        };

        let sanitized_message = sanitize_grpc_message(&raw_message, Some(&scrubber));

        // 7. Parse gRPC DATA frames and strictly enforce unary response cardinality
        let messages = parse_grpc_frames(&data_buf)?;

        let json_body: Bytes = match grpc_code {
            GrpcCode::Ok => {
                if messages.is_empty() {
                    return Err(TransportError::new(
                        TransportErrorKind::Protocol,
                        "unary gRPC call completed with OK but returned no response message",
                    ));
                }
                if messages.len() > 1 {
                    return Err(TransportError::new(
                        TransportErrorKind::Protocol,
                        format!(
                            "unary gRPC call returned {} response messages (expected exactly 1)",
                            messages.len()
                        ),
                    ));
                }

                let raw_msg = messages[0];
                let mut decoded = DynamicDecoder::new(output_desc.clone())
                    .decode_bytes(raw_msg)
                    .map_err(|err| {
                        TransportError::new(
                            TransportErrorKind::Protocol,
                            sanitize_grpc_message(&err, Some(&scrubber)),
                        )
                    })?;

                // Resolve embedded google.protobuf.Any descriptors in the response
                let missing_any = collect_missing_any_types_from_message(&decoded);
                if !missing_any.is_empty() {
                    if use_local_schema {
                        let safe_types: Vec<String> = missing_any
                            .iter()
                            .map(|t| sanitize_grpc_message(t, Some(&scrubber)))
                            .collect();
                        return Err(TransportError::new(
                            TransportErrorKind::InvalidInput,
                            format!(
                                "unable to resolve descriptor for google.protobuf.Any type(s) '{}' in configured local protobuf schema; include the missing .proto or protoset file",
                                safe_types.join(", ")
                            ),
                        ));
                    }
                    let updated_pool = self
                        .reflection_cache
                        .ensure_message_symbols(
                            channel.clone(),
                            target,
                            &validated_metadata,
                            &missing_any,
                            deadline,
                            options.timeout,
                            &mut cancel_rx,
                            &scrubber,
                        )
                        .await?;
                    if let Some(updated_out_desc) = updated_pool.get_message_by_name(&output_name) {
                        decoded = DynamicDecoder::new(updated_out_desc)
                            .decode_bytes(raw_msg)
                            .map_err(|err| {
                                TransportError::new(
                                    TransportErrorKind::Protocol,
                                    sanitize_grpc_message(&err, Some(&scrubber)),
                                )
                            })?;
                    }
                }

                let json_bytes = encode_response_json(&decoded, &scrubber)?;
                Bytes::from(json_bytes)
            }
            _ => {
                if messages.len() > 1 {
                    return Err(TransportError::new(
                        TransportErrorKind::Protocol,
                        format!(
                            "unary gRPC call returned {} response messages alongside terminal status {}",
                            messages.len(),
                            grpc_code.canonical_name()
                        ),
                    ));
                }
                // Non-OK terminal status ALWAYS has an empty response body.
                Bytes::new()
            }
        };

        let total_ms = elapsed_ms(started_at).max(headers_ms);
        let head = ResponseHead::grpc(
            grpc_code,
            sanitized_message,
            actual_http_status,
            actual_http_version,
            initial_metadata,
            trailers,
            headers_ms,
        );
        let timing = ResponseTiming {
            headers_ms,
            total_ms,
        };

        Ok(ResponseStream::Unary(Box::new(UnaryResponseStream::new(
            head, json_body, timing,
        ))))
    }

    fn evict_channel(&self, target: &GrpcTarget) {
        let key = (target.authority.clone(), target.security);
        self.channels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
    }
}

/// Live incremental response stream for server-streaming gRPC methods.
///
/// Decodes each 5-byte length-prefixed protobuf message as HTTP/2 `DATA` frames arrive and
/// emits canonical protobuf JSON lines (NDJSON: `<json>\n`), updating `head()` with the
/// authoritative terminal `grpc-status`, sanitized `grpc-message`, trailers, and message count
/// once HTTP/2 `TRAILERS` conclude the RPC.
pub struct GrpcServerResponseStream {
    head: ResponseHead,
    resp_body: Option<TonicBody>,
    is_trailers_only: bool,
    initial_headers: Option<HeaderMap>,
    data_buf: Vec<u8>,
    trailer_headers: Option<HeaderMap>,
    output_desc: prost_reflect::MessageDescriptor,
    output_name: String,
    use_local_schema: bool,
    channel: Channel,
    reflection_cache: ReflectionCache,
    channels: Arc<StdMutex<HashMap<(String, GrpcSecurity), Channel>>>,
    target: GrpcTarget,
    validated_metadata: Vec<GrpcMetadataEntry>,
    scrubber: SecretScrubber,
    started_at: Instant,
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: watch::Receiver<bool>,
    headers_ms: u64,
    total_ms: Option<u64>,
    body_bytes: u64,
    messages_received: u64,
    state: CompletionState,
}

impl GrpcServerResponseStream {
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
        let total = self
            .total_ms
            .unwrap_or_else(|| elapsed_ms(self.started_at).max(self.headers_ms));
        ResponseTiming {
            headers_ms: self.headers_ms,
            total_ms: total,
        }
    }

    fn evict_channel(&self) {
        let key = (self.target.authority.clone(), self.target.security);
        self.channels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&key);
    }

    async fn decode_frame_to_ndjson(&mut self, raw_msg: &[u8]) -> Result<Bytes, TransportError> {
        let mut decoded = DynamicDecoder::new(self.output_desc.clone())
            .decode_bytes(raw_msg)
            .map_err(|err| {
                TransportError::new(
                    TransportErrorKind::Protocol,
                    sanitize_grpc_message(&err, Some(&self.scrubber)),
                )
            })?;

        let missing_any = collect_missing_any_types_from_message(&decoded);
        if !missing_any.is_empty() {
            if self.use_local_schema {
                let safe_types: Vec<String> = missing_any
                    .iter()
                    .map(|t| sanitize_grpc_message(t, Some(&self.scrubber)))
                    .collect();
                return Err(TransportError::new(
                    TransportErrorKind::InvalidInput,
                    format!(
                        "unable to resolve descriptor for google.protobuf.Any type(s) '{}' in configured local protobuf schema; include the missing .proto or protoset file",
                        safe_types.join(", ")
                    ),
                ));
            }
            let updated_pool = self
                .reflection_cache
                .ensure_message_symbols(
                    self.channel.clone(),
                    &self.target,
                    &self.validated_metadata,
                    &missing_any,
                    self.deadline,
                    self.timeout_total,
                    &mut self.cancel_rx,
                    &self.scrubber,
                )
                .await?;
            if let Some(updated_out_desc) = updated_pool.get_message_by_name(&self.output_name) {
                self.output_desc = updated_out_desc.clone();
                decoded = DynamicDecoder::new(updated_out_desc)
                    .decode_bytes(raw_msg)
                    .map_err(|err| {
                        TransportError::new(
                            TransportErrorKind::Protocol,
                            sanitize_grpc_message(&err, Some(&self.scrubber)),
                        )
                    })?;
            }
        }

        let mut json_line = encode_response_json(&decoded, &self.scrubber)?;
        json_line.push(b'\n');
        self.messages_received = self.messages_received.saturating_add(1);
        if let Some(grpc) = self.head.grpc.as_mut() {
            grpc.stream_messages = Some(self.messages_received);
        }
        self.body_bytes = self.body_bytes.saturating_add(json_line.len() as u64);
        Ok(Bytes::from(json_line))
    }

    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, TransportError> {
        if self.state != CompletionState::Open {
            return Ok(None);
        }

        // Handle Trailers-Only responses (immediate non-OK or zero-message OK) cleanly.
        if self.is_trailers_only {
            if let Some(mut body) = self.resp_body.take() {
                while let Some(frame_res) = {
                    let next_frame = body.frame();
                    tokio::pin!(next_frame);
                    tokio::select! {
                        biased;
                        _ = wait_cancelled(&mut self.cancel_rx) => {
                            drop(body);
                            self.state = CompletionState::Cancelled;
                            self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
                            return Err(TransportError::new(TransportErrorKind::Cancelled, "request cancelled"));
                        }
                        _ = tokio::time::sleep_until(self.deadline) => {
                            drop(body);
                            self.state = CompletionState::Error;
                            self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
                            return Err(TransportError::new(
                                TransportErrorKind::Timeout,
                                format!("gRPC stream timed out after {}ms for {}", self.timeout_total.as_millis(), self.target.canonical_display()),
                            ));
                        }
                        res = &mut next_frame => res,
                    }
                } {
                    match frame_res {
                        Ok(frame) => {
                            if let Ok(data) = frame.into_data() {
                                if !data.is_empty() {
                                    self.state = CompletionState::Error;
                                    self.total_ms =
                                        Some(elapsed_ms(self.started_at).max(self.headers_ms));
                                    return Err(TransportError::new(
                                        TransportErrorKind::Protocol,
                                        "malformed gRPC Trailers-Only response contained unexpected message data",
                                    ));
                                }
                            } else {
                                self.state = CompletionState::Error;
                                self.total_ms =
                                    Some(elapsed_ms(self.started_at).max(self.headers_ms));
                                return Err(TransportError::new(
                                    TransportErrorKind::Protocol,
                                    "malformed gRPC Trailers-Only response contained unexpected trailing headers",
                                ));
                            }
                        }
                        Err(status_err) => {
                            self.state = CompletionState::Error;
                            self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
                            if let Some(te) =
                                classify_status_transport_source(&status_err, &self.scrubber)
                            {
                                if should_evict_channel(&te) {
                                    self.evict_channel();
                                }
                                return Err(te);
                            }
                            return Err(TransportError::new(
                                TransportErrorKind::IncompleteTransfer,
                                format!(
                                    "gRPC response stream interrupted for {}: {}",
                                    self.target.canonical_display(),
                                    sanitize_grpc_message(
                                        status_err.message(),
                                        Some(&self.scrubber)
                                    )
                                ),
                            ));
                        }
                    }
                }
            }
            let init_hdrs = self.initial_headers.take().unwrap_or_default();
            let (code, raw_msg) = parse_grpc_status_headers(&init_hdrs, &self.scrubber)?;
            let sanitized_msg = sanitize_grpc_message(&raw_msg, Some(&self.scrubber));
            let trailers = extract_metadata_headers(&init_hdrs, true);
            self.head
                .finalize_grpc_server_stream(code, sanitized_msg, trailers, 0);
            self.state = CompletionState::Closed;
            self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
            return Ok(None);
        }

        // Emit any already-buffered complete gRPC message before polling HTTP/2 again.
        if let Some(raw_msg) = try_pop_grpc_frame(&mut self.data_buf)? {
            return self.decode_frame_to_ndjson(&raw_msg).await.map(Some);
        }

        loop {
            let frame_opt = {
                let Some(body) = self.resp_body.as_mut() else {
                    break;
                };
                let next_frame = body.frame();
                tokio::pin!(next_frame);
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut self.cancel_rx) => {
                        self.resp_body = None;
                        self.state = CompletionState::Cancelled;
                        self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
                        return Err(TransportError::new(
                            TransportErrorKind::Cancelled,
                            "request cancelled",
                        ));
                    }
                    _ = tokio::time::sleep_until(self.deadline) => {
                        self.resp_body = None;
                        self.state = CompletionState::Error;
                        self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
                        return Err(TransportError::new(
                            TransportErrorKind::Timeout,
                            format!(
                                "gRPC stream timed out after {}ms for {}",
                                self.timeout_total.as_millis(),
                                self.target.canonical_display()
                            ),
                        ));
                    }
                    res = &mut next_frame => res,
                }
            };

            match frame_opt {
                None => {
                    self.resp_body = None;
                    break;
                }
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) => {
                        if self.data_buf.len().saturating_add(data.len()) > MAX_GRPC_RESPONSE_BYTES
                        {
                            self.resp_body = None;
                            self.state = CompletionState::Error;
                            self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
                            return Err(TransportError::new(
                                TransportErrorKind::Protocol,
                                format!(
                                    "gRPC stream message exceeded maximum buffered size ({MAX_GRPC_RESPONSE_BYTES} bytes)"
                                ),
                            ));
                        }
                        self.data_buf.extend_from_slice(&data);
                        if let Some(raw_msg) = try_pop_grpc_frame(&mut self.data_buf)? {
                            return self.decode_frame_to_ndjson(&raw_msg).await.map(Some);
                        }
                    }
                    Err(frame) => {
                        if let Ok(trailers) = frame.into_trailers() {
                            match &mut self.trailer_headers {
                                Some(existing) => existing.extend(trailers),
                                None => self.trailer_headers = Some(trailers),
                            }
                        }
                    }
                },
                Some(Err(status_err)) => {
                    self.resp_body = None;
                    self.state = CompletionState::Error;
                    self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
                    if let Some(te) = classify_status_transport_source(&status_err, &self.scrubber)
                    {
                        if should_evict_channel(&te) {
                            self.evict_channel();
                        }
                        return Err(te);
                    }
                    return Err(TransportError::new(
                        TransportErrorKind::IncompleteTransfer,
                        format!(
                            "gRPC response stream interrupted for {}: {}",
                            self.target.canonical_display(),
                            sanitize_grpc_message(status_err.message(), Some(&self.scrubber))
                        ),
                    ));
                }
            }
        }

        // Stream ended cleanly on HTTP/2: verify zero truncated trailing frame bytes and require grpc-status trailer.
        if !self.data_buf.is_empty() {
            self.state = CompletionState::Error;
            self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
            return Err(TransportError::new(
                TransportErrorKind::Protocol,
                "truncated gRPC message frame at end of server stream",
            ));
        }
        let Some(ref tr_map) = self.trailer_headers else {
            self.state = CompletionState::Error;
            self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
            let http_note = self
                .head
                .http_status()
                .map(|c| format!(" (HTTP {c})"))
                .unwrap_or_default();
            return Err(TransportError::new(
                TransportErrorKind::Protocol,
                format!(
                    "incomplete gRPC stream for {}: missing grpc-status trailer{http_note}",
                    self.target.canonical_display()
                ),
            ));
        };
        let (code, raw_msg) = parse_grpc_status_headers(tr_map, &self.scrubber)?;
        let sanitized_msg = sanitize_grpc_message(&raw_msg, Some(&self.scrubber));
        let trailers = extract_metadata_headers(tr_map, true);
        self.head.finalize_grpc_server_stream(
            code,
            sanitized_msg,
            trailers,
            self.messages_received,
        );
        self.state = CompletionState::Closed;
        self.total_ms = Some(elapsed_ms(self.started_at).max(self.headers_ms));
        Ok(None)
    }
}

/// Pop one complete 5-byte length-prefixed gRPC frame from the front of `buf`, if available.
fn try_pop_grpc_frame(buf: &mut Vec<u8>) -> Result<Option<Vec<u8>>, TransportError> {
    if buf.len() < 5 {
        return Ok(None);
    }
    let compressed_flag = buf[0];
    if compressed_flag != 0 {
        return Err(TransportError::new(
            TransportErrorKind::Protocol,
            format!(
                "unsupported gRPC compressed message frame (flag {compressed_flag}); custom compression is not supported"
            ),
        ));
    }
    let msg_len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    if msg_len > MAX_GRPC_RESPONSE_BYTES {
        return Err(TransportError::new(
            TransportErrorKind::Protocol,
            format!(
                "gRPC message frame length ({msg_len} bytes) exceeds maximum allowed ({MAX_GRPC_RESPONSE_BYTES} bytes)"
            ),
        ));
    }
    if buf.len() < 5 + msg_len {
        return Ok(None);
    }
    let payload = buf[5..5 + msg_len].to_vec();
    buf.drain(..5 + msg_len);
    Ok(Some(payload))
}

fn should_evict_channel(err: &TransportError) -> bool {
    matches!(
        err.kind,
        TransportErrorKind::Connection
            | TransportErrorKind::Tls
            | TransportErrorKind::IncompleteTransfer
    )
}

fn is_valid_grpc_content_type(raw: &str) -> bool {
    let media_type = raw.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("application/grpc")
        || media_type.eq_ignore_ascii_case("application/grpc+proto")
}

fn validate_grpc_response_content_type(
    headers: &HeaderMap,
    target: &GrpcTarget,
    scrubber: &SecretScrubber,
) -> Result<(), TransportError> {
    let mut values = headers.get_all(CONTENT_TYPE).iter();
    let Some(first) = values.next() else {
        return Err(TransportError::new(
            TransportErrorKind::Protocol,
            format!(
                "gRPC server response for {} is missing required content-type header",
                target.canonical_display()
            ),
        ));
    };
    if values.next().is_some() {
        return Err(TransportError::new(
            TransportErrorKind::Protocol,
            format!(
                "gRPC server response for {} contained duplicate content-type headers",
                target.canonical_display()
            ),
        ));
    }
    let ct_str = first.to_str().map_err(|_| {
        TransportError::new(
            TransportErrorKind::Protocol,
            format!(
                "gRPC server returned non-ASCII content-type header for {}",
                target.canonical_display()
            ),
        )
    })?;
    if !is_valid_grpc_content_type(ct_str) {
        let safe_ct = sanitize_grpc_message(ct_str, Some(scrubber));
        return Err(TransportError::new(
            TransportErrorKind::Protocol,
            format!(
                "gRPC server returned unexpected content-type '{safe_ct}' for {} (expected application/grpc or application/grpc+proto)",
                target.canonical_display()
            ),
        ));
    }
    Ok(())
}

fn validate_grpc_response_encoding(
    headers: &HeaderMap,
    scrubber: &SecretScrubber,
) -> Result<(), TransportError> {
    let mut values = headers.get_all("grpc-encoding").iter();
    let Some(first) = values.next() else {
        return Ok(());
    };
    if values.next().is_some() {
        return Err(TransportError::new(
            TransportErrorKind::Protocol,
            "gRPC server response contained duplicate grpc-encoding headers",
        ));
    }
    let enc_str = first.to_str().map_err(|_| {
        TransportError::new(
            TransportErrorKind::Protocol,
            "server returned non-ASCII grpc-encoding header",
        )
    })?;
    let trimmed = enc_str.trim();
    if !trimmed.eq_ignore_ascii_case("identity") {
        let safe_enc = sanitize_grpc_message(trimmed, Some(scrubber));
        return Err(TransportError::new(
            TransportErrorKind::Protocol,
            format!("server returned unsupported gRPC compression encoding '{safe_enc}'"),
        ));
    }
    Ok(())
}

fn build_unary_http_request(
    target: &GrpcTarget,
    metadata: &[GrpcMetadataEntry],
    remaining: Duration,
    framed_body: Vec<u8>,
    scrubber: &SecretScrubber,
) -> Result<HttpRequest<TonicBody>, TransportError> {
    let full_uri = format!("{}{}", target.uri_origin(), target.rpc_path());
    let mut builder = HttpRequest::builder()
        .method(Method::POST)
        .uri(&full_uri)
        .version(Version::HTTP_2)
        .header(CONTENT_TYPE, HeaderValue::from_static("application/grpc"))
        .header(TE, HeaderValue::from_static("trailers"))
        .header(
            USER_AGENT,
            HeaderValue::from_static(concat!("nuntio/", env!("CARGO_PKG_VERSION"))),
        );

    let timeout_hdr = format_grpc_timeout(remaining);
    builder = builder.header(
        HeaderName::from_static("grpc-timeout"),
        HeaderValue::from_str(&timeout_hdr).map_err(|_| {
            TransportError::new(TransportErrorKind::Setup, "invalid grpc-timeout header")
        })?,
    );

    let body = TonicBody::new(Full::new(Bytes::from(framed_body)));
    let mut req = builder.body(body).map_err(|err| {
        TransportError::new(
            TransportErrorKind::InvalidInput,
            format!(
                "failed to construct gRPC HTTP/2 request: {}",
                sanitize_grpc_message(&err.to_string(), Some(scrubber))
            ),
        )
    })?;

    let headers = req.headers_mut();
    for entry in metadata {
        let name = HeaderName::from_bytes(entry.key().as_bytes()).map_err(|_| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!("invalid gRPC metadata key '{}'", entry.key()),
            )
        })?;
        let val_str = match entry {
            GrpcMetadataEntry::Ascii { value, .. } => value.as_str(),
            GrpcMetadataEntry::Binary {
                canonical_base64, ..
            } => canonical_base64.as_str(),
        };
        let value = HeaderValue::from_str(val_str).map_err(|_| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!("invalid gRPC metadata value for '{}'", entry.key()),
            )
        })?;
        headers.append(name, value);
    }

    Ok(req)
}

/// Format a `Duration` as a gRPC `grpc-timeout` header value (max 8 digits per spec),
/// rounding up slightly so the remote timeout never prematurely undercuts our local deadline.
fn format_grpc_timeout(dur: Duration) -> String {
    const MAX_8_DIGITS: u128 = 99_999_999;
    let micros = dur.as_micros().max(1);
    if micros <= MAX_8_DIGITS {
        return format!("{micros}u");
    }
    let millis = dur.as_millis().saturating_add(1);
    if millis <= MAX_8_DIGITS {
        return format!("{millis}m");
    }
    let secs = dur.as_secs().saturating_add(1) as u128;
    if secs <= MAX_8_DIGITS {
        return format!("{secs}S");
    }
    let mins = (secs / 60).saturating_add(1);
    if mins <= MAX_8_DIGITS {
        return format!("{mins}M");
    }
    let hours = (mins / 60).saturating_add(1).min(MAX_8_DIGITS);
    format!("{hours}H")
}

fn parse_grpc_status_headers(
    headers: &HeaderMap,
    scrubber: &SecretScrubber,
) -> Result<(GrpcCode, String), TransportError> {
    let mut status_vals = headers.get_all("grpc-status").iter();
    let raw_status = status_vals.next().ok_or_else(|| {
        TransportError::new(
            TransportErrorKind::Protocol,
            "missing grpc-status header in gRPC trailers",
        )
    })?;
    if status_vals.next().is_some() {
        return Err(TransportError::new(
            TransportErrorKind::Protocol,
            "malformed gRPC response contained duplicate grpc-status headers",
        ));
    }
    let status_str = raw_status.to_str().map_err(|_| {
        TransportError::new(
            TransportErrorKind::Protocol,
            "non-ASCII grpc-status trailer value",
        )
    })?;
    let trimmed = status_str.trim();
    let numeric = if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        trimmed.parse::<u16>().ok()
    } else {
        None
    }
    .ok_or_else(|| {
        let safe_status = sanitize_grpc_message(status_str, Some(scrubber));
        TransportError::new(
            TransportErrorKind::Protocol,
            format!("invalid numeric grpc-status trailer '{safe_status}'"),
        )
    })?;
    let code = GrpcCode::from_u16(numeric).ok_or_else(|| {
        TransportError::new(
            TransportErrorKind::Protocol,
            format!("unknown gRPC status code {numeric} in grpc-status trailer"),
        )
    })?;

    let mut decoded_msgs: Vec<String> = Vec::new();
    for val in headers.get_all("grpc-message") {
        let decoded = percent_decode_grpc_message(val.as_bytes());
        if !decoded.is_empty() {
            decoded_msgs.push(decoded);
        }
    }
    let message = decoded_msgs.join("; ");

    Ok((code, message))
}

/// RFC 3986 percent-decoding for `grpc-message` (preserves `+` literally per gRPC HTTP/2 spec).
fn percent_decode_grpc_message(input: &[u8]) -> String {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%'
            && i + 2 < input.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(input[i + 1]), hex_nibble(input[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(input[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn extract_metadata_headers(headers: &HeaderMap, is_trailers: bool) -> Vec<ResponseHeader> {
    let mut out = Vec::new();
    for (name, value) in headers {
        let lower = name.as_str();
        if is_trailers
            && matches!(
                lower,
                "grpc-status"
                    | "grpc-message"
                    | "grpc-encoding"
                    | "grpc-accept-encoding"
                    | "content-type"
                    | "content-length"
                    | "date"
            )
        {
            continue;
        }
        if !is_trailers && matches!(lower, "grpc-status" | "grpc-message") {
            continue;
        }

        if lower.ends_with("-bin") {
            if let Some(decoded_entries) = decode_wire_binary_metadata_values(value.as_bytes()) {
                for decoded in decoded_entries {
                    out.push(ResponseHeader::binary(lower, decoded));
                }
            } else {
                // Fall back to raw bytes if server emitted malformed wire base64.
                out.push(ResponseHeader::text(lower, value.as_bytes().to_vec()));
            }
        } else {
            out.push(ResponseHeader::text(lower, value.as_bytes().to_vec()));
        }
    }
    out
}

/// Parse zero or more Length-Prefixed-Message gRPC DATA frames from `buf`.
fn parse_grpc_frames(buf: &[u8]) -> Result<Vec<&[u8]>, TransportError> {
    let mut messages = Vec::new();
    let mut offset = 0usize;
    while offset < buf.len() {
        if buf.len() - offset < 5 {
            return Err(TransportError::new(
                TransportErrorKind::Protocol,
                "truncated gRPC message frame header in response",
            ));
        }
        let compressed = buf[offset];
        if compressed != 0 {
            return Err(TransportError::new(
                TransportErrorKind::Protocol,
                "compressed gRPC response message is not supported",
            ));
        }
        let len = u32::from_be_bytes([
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
            buf[offset + 4],
        ]) as usize;
        offset += 5;
        if buf.len() - offset < len {
            return Err(TransportError::new(
                TransportErrorKind::Protocol,
                "truncated gRPC message frame payload in response",
            ));
        }
        messages.push(&buf[offset..offset + len]);
        offset += len;
    }
    Ok(messages)
}

fn classify_transport_error(
    err: &tonic::transport::Error,
    target: &GrpcTarget,
    scrubber: &SecretScrubber,
) -> TransportError {
    let mut chain_text = String::new();
    let mut has_io = false;
    let mut cur: Option<&(dyn StdError + 'static)> = Some(err);
    while let Some(e) = cur {
        if e.is::<std::io::Error>() {
            has_io = true;
        }
        if !chain_text.is_empty() {
            chain_text.push_str(": ");
        }
        chain_text.push_str(&e.to_string());
        cur = e.source();
    }

    let lower = chain_text.to_ascii_lowercase();
    let scrubbed = sanitize_grpc_message(&chain_text, Some(scrubber));
    let display_target = target.canonical_display();

    if lower.contains("certificate")
        || lower.contains("tls")
        || lower.contains("handshake")
        || lower.contains("invalid dns name")
        || lower.contains("unknown issuer")
        || lower.contains("alert")
        || lower.contains("alpn")
    {
        return TransportError::new(
            TransportErrorKind::Tls,
            format!("gRPC TLS failure for {display_target}: {scrubbed}"),
        );
    }

    if lower.contains("h2 protocol error") || lower.contains("http2") {
        return TransportError::new(
            TransportErrorKind::Protocol,
            format!("gRPC HTTP/2 protocol error for {display_target}: {scrubbed}"),
        );
    }

    if has_io
        || lower.contains("connect")
        || lower.contains("dns")
        || lower.contains("refused")
        || lower.contains("unreachable")
        || lower.contains("reset")
    {
        return TransportError::new(
            TransportErrorKind::Connection,
            format!("gRPC connection failed for {display_target}: {scrubbed}"),
        );
    }

    TransportError::new(
        TransportErrorKind::Transport,
        format!("gRPC transport error for {display_target}: {scrubbed}"),
    )
}

fn remaining_budget(
    deadline: Instant,
    timeout_total: Duration,
    display_target: &str,
) -> Result<Duration, TransportError> {
    match deadline.checked_duration_since(Instant::now()) {
        Some(rem) if !rem.is_zero() => Ok(rem),
        _ => Err(TransportError::new(
            TransportErrorKind::Timeout,
            format!(
                "gRPC request timed out after {}ms for {display_target}",
                timeout_total.as_millis()
            ),
        )),
    }
}

async fn wait_cancelled(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    loop {
        if cancel_rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *cancel_rx.borrow() {
            return;
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn format_http_version(version: Version) -> String {
    match version {
        Version::HTTP_09 => "HTTP/0.9".to_string(),
        Version::HTTP_10 => "HTTP/1.0".to_string(),
        Version::HTTP_11 => "HTTP/1.1".to_string(),
        Version::HTTP_2 => "HTTP/2".to_string(),
        Version::HTTP_3 => "HTTP/3".to_string(),
        _ => format!("{version:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_grpc_message_preserves_plus_and_decodes_utf8() {
        assert_eq!(
            percent_decode_grpc_message(b"a + b = 100%25 %E2%9C%93"),
            "a + b = 100% ✓"
        );
    }

    #[test]
    fn parse_grpc_frames_handles_empty_single_multiple_and_truncated() {
        // 0 messages
        assert_eq!(parse_grpc_frames(&[]).unwrap().len(), 0);
        // 1 empty protobuf message (5-byte frame with len 0)
        let single_empty = [0u8, 0, 0, 0, 0];
        let parsed = parse_grpc_frames(&single_empty).unwrap();
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].is_empty());
        // 2 messages
        let two = [0u8, 0, 0, 0, 1, 0x2a, 0u8, 0, 0, 0, 2, 0x01, 0x02];
        let parsed2 = parse_grpc_frames(&two).unwrap();
        assert_eq!(parsed2.len(), 2);
        assert_eq!(parsed2[0], &[0x2a]);
        assert_eq!(parsed2[1], &[0x01, 0x02]);
        // Truncated header
        assert!(parse_grpc_frames(&[0u8, 0, 1]).is_err());
        // Truncated payload
        assert!(parse_grpc_frames(&[0u8, 0, 0, 0, 5, 1, 2]).is_err());
        // Compressed flag rejected
        assert!(parse_grpc_frames(&[1u8, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn format_grpc_timeout_respects_eight_digit_spec_limit() {
        assert_eq!(format_grpc_timeout(Duration::from_millis(250)), "250000u");
        assert_eq!(format_grpc_timeout(Duration::from_secs(30)), "30000000u");
        assert_eq!(format_grpc_timeout(Duration::from_secs(200)), "200001m");
    }

    /// Minimal pure-Rust reflected gRPC test server for unit-testing `GrpcTransport`
    /// (plaintext, TLS, v1 / v1alpha / disabled reflection, streaming rejection, trailers,
    /// unary cardinality violations, explicit server statuses, and reflection caching).
    mod engine_tests {
        use super::*;
        use std::convert::Infallible;
        use std::net::SocketAddr;
        use std::pin::Pin;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::task::{Context, Poll};

        use base64::Engine;
        use base64::engine::general_purpose::STANDARD;
        use http::{HeaderMap, HeaderValue, Response as HttpResponse};
        use http_body_util::StreamBody;
        use hyper::body::Frame;
        use prost_reflect::{DescriptorPool, DynamicMessage, Value};
        use tokio::net::TcpListener;
        use tokio_stream::wrappers::TcpListenerStream;
        use tonic::server::NamedService;
        use tonic::transport::{Identity, Server, ServerTlsConfig};

        use crate::executor::CancelHandle;
        use crate::grpc::reflection::{REFLECTION_REQUIRED_MESSAGE, STREAMING_UNSUPPORTED_MESSAGE};
        use crate::resolver::ResolvedHeader;

        #[derive(Clone, Copy)]
        enum ReflMode {
            V1Only,
            V1AlphaOnly,
            Disabled,
        }

        fn compile_test_fds() -> (prost_types::FileDescriptorSet, DescriptorPool) {
            let tmp = tempfile::TempDir::new().unwrap();
            std::fs::write(
                tmp.path().join("common.proto"),
                r#"
syntax = "proto3";
package test.common;
message Meta {
  string tag = 1;
}
"#,
            )
            .unwrap();
            let svc_path = tmp.path().join("demo.proto");
            std::fs::write(
                &svc_path,
                r#"
syntax = "proto3";
package test.demo;
import "common.proto";

message HelloReq {
  string name = 1;
  test.common.Meta meta = 2;
}
message HelloResp {
  string message = 1;
  string echoed_tags = 2;
}
message EmptyMsg {}
message FailReq {
  int32 code = 1;
  string detail = 2;
}
service Greeter {
  rpc SayHello (HelloReq) returns (HelloResp);
  rpc EmptyCall (EmptyMsg) returns (EmptyMsg);
  rpc Fail (FailReq) returns (HelloResp);
  rpc Slow (HelloReq) returns (HelloResp);
  rpc MissingBodyOk (EmptyMsg) returns (EmptyMsg);
  rpc MultiBodyOk (EmptyMsg) returns (EmptyMsg);
  rpc ServerStream (HelloReq) returns (stream HelloResp);
  rpc ClientStream (stream HelloReq) returns (HelloResp);
  rpc BidiStream (stream HelloReq) returns (stream HelloResp);
}
service Secondary {
  rpc Ping (EmptyMsg) returns (HelloResp);
}
"#,
            )
            .unwrap();
            let fds = protox::compile([&svc_path], [tmp.path()]).unwrap();
            let pool = DescriptorPool::from_file_descriptor_set(fds.clone()).unwrap();
            (fds, pool)
        }

        #[derive(Clone)]
        struct DynamicDemoService {
            pool: DescriptorPool,
            service_name: &'static str,
        }

        impl NamedService for DynamicDemoService {
            const NAME: &'static str = "test.demo.Greeter";
        }

        #[derive(Clone)]
        struct SecondaryService {
            pool: DescriptorPool,
        }

        impl NamedService for SecondaryService {
            const NAME: &'static str = "test.demo.Secondary";
        }

        fn build_grpc_ok_response(
            initial: Vec<(&'static str, HeaderValue)>,
            trailers: Vec<(&'static str, HeaderValue)>,
            frames: Vec<Vec<u8>>,
        ) -> HttpResponse<TonicBody> {
            let mut body_frames: Vec<Result<Frame<Bytes>, tonic::Status>> = frames
                .into_iter()
                .map(|f| Ok(Frame::data(Bytes::from(f))))
                .collect();
            let mut tr = HeaderMap::new();
            tr.insert("grpc-status", HeaderValue::from_static("0"));
            for (k, v) in trailers {
                tr.append(HeaderName::from_static(k), v);
            }
            body_frames.push(Ok(Frame::trailers(tr)));
            let stream = tokio_stream::iter(body_frames);
            let body = TonicBody::new(StreamBody::new(stream));
            let mut builder = HttpResponse::builder()
                .status(200)
                .header("content-type", "application/grpc");
            for (k, v) in initial {
                builder = builder.header(k, v);
            }
            builder.body(body).unwrap()
        }

        fn build_grpc_err_response(
            code: i32,
            msg: &str,
            initial: Vec<(&'static str, HeaderValue)>,
            trailers: Vec<(&'static str, HeaderValue)>,
        ) -> HttpResponse<TonicBody> {
            let mut tr = HeaderMap::new();
            tr.insert(
                "grpc-status",
                HeaderValue::from_str(&code.to_string()).unwrap(),
            );
            if !msg.is_empty() {
                tr.insert("grpc-message", HeaderValue::from_str(msg).unwrap());
            }
            for (k, v) in trailers {
                tr.append(HeaderName::from_static(k), v);
            }
            let stream = tokio_stream::iter(vec![Ok::<_, tonic::Status>(Frame::trailers(tr))]);
            let body = TonicBody::new(StreamBody::new(stream));
            let mut builder = HttpResponse::builder()
                .status(200)
                .header("content-type", "application/grpc");
            for (k, v) in initial {
                builder = builder.header(k, v);
            }
            builder.body(body).unwrap()
        }

        async fn handle_demo_call(
            pool: DescriptorPool,
            req: HttpRequest<TonicBody>,
        ) -> Result<HttpResponse<TonicBody>, Infallible> {
            let path = req.uri().path().to_string();
            let tags: Vec<String> = req
                .headers()
                .get_all("x-tag")
                .iter()
                .filter_map(|v| v.to_str().ok().map(str::to_string))
                .collect();
            let bin_echo = req.headers().get("x-bin-bin").cloned();

            let collected = req.into_body().collect().await.unwrap().to_bytes();
            let payload = if collected.len() >= 5 {
                &collected[5..]
            } else {
                &[]
            };

            match path.as_str() {
                "/test.demo.Greeter/SayHello" => {
                    let in_desc = pool.get_message_by_name("test.demo.HelloReq").unwrap();
                    let in_msg = DynamicMessage::decode(in_desc, payload).unwrap();
                    let name = match in_msg.get_field_by_name("name").map(|v| v.into_owned()) {
                        Some(Value::String(s)) => s,
                        _ => String::new(),
                    };
                    let out_desc = pool.get_message_by_name("test.demo.HelloResp").unwrap();
                    let mut out_msg = DynamicMessage::new(out_desc);
                    out_msg.set_field_by_name("message", Value::String(format!("Hello, {name}")));
                    out_msg.set_field_by_name("echoed_tags", Value::String(tags.join(",")));
                    let frame = encode_grpc_frame(&out_msg).unwrap();
                    let mut initial = vec![
                        ("x-stage", HeaderValue::from_static("initial")),
                        ("x-dup", HeaderValue::from_static("one")),
                        ("x-dup", HeaderValue::from_static("two")),
                    ];
                    if let Some(b) = bin_echo {
                        initial.push(("x-bin-echo-bin", b));
                    }
                    let trailers = vec![
                        ("x-stage", HeaderValue::from_static("trailer")),
                        (
                            "x-trailer-bin",
                            HeaderValue::from_str(&STANDARD.encode(b"tr-bytes")).unwrap(),
                        ),
                    ];
                    Ok(build_grpc_ok_response(initial, trailers, vec![frame]))
                }
                "/test.demo.Greeter/EmptyCall" => {
                    let frame = vec![0u8, 0, 0, 0, 0]; // valid 0-byte protobuf message
                    Ok(build_grpc_ok_response(vec![], vec![], vec![frame]))
                }
                "/test.demo.Greeter/Fail" => {
                    let in_desc = pool.get_message_by_name("test.demo.FailReq").unwrap();
                    let in_msg = DynamicMessage::decode(in_desc, payload).unwrap();
                    let code = match in_msg.get_field_by_name("code").map(|v| v.into_owned()) {
                        Some(Value::I32(c)) => c,
                        _ => 2,
                    };
                    let detail = match in_msg.get_field_by_name("detail").map(|v| v.into_owned()) {
                        Some(Value::String(s)) => s,
                        _ => String::new(),
                    };
                    Ok(build_grpc_err_response(
                        code,
                        &detail,
                        vec![("x-init", HeaderValue::from_static("present"))],
                        vec![("x-reason", HeaderValue::from_static("forced"))],
                    ))
                }
                "/test.demo.Greeter/Slow" => {
                    tokio::time::sleep(Duration::from_millis(400)).await;
                    let out_desc = pool.get_message_by_name("test.demo.HelloResp").unwrap();
                    let mut out_msg = DynamicMessage::new(out_desc);
                    out_msg.set_field_by_name("message", Value::String("late".into()));
                    let frame = encode_grpc_frame(&out_msg).unwrap();
                    Ok(build_grpc_ok_response(vec![], vec![], vec![frame]))
                }
                "/test.demo.Greeter/MissingBodyOk" => {
                    Ok(build_grpc_ok_response(vec![], vec![], vec![]))
                }
                "/test.demo.Greeter/MultiBodyOk" => {
                    let frame = vec![0u8, 0, 0, 0, 0];
                    Ok(build_grpc_ok_response(
                        vec![],
                        vec![],
                        vec![frame.clone(), frame],
                    ))
                }
                "/test.demo.Secondary/Ping" => {
                    let out_desc = pool.get_message_by_name("test.demo.HelloResp").unwrap();
                    let mut out_msg = DynamicMessage::new(out_desc);
                    out_msg.set_field_by_name("message", Value::String("pong".into()));
                    let frame = encode_grpc_frame(&out_msg).unwrap();
                    Ok(build_grpc_ok_response(vec![], vec![], vec![frame]))
                }
                _ => Ok(build_grpc_err_response(12, "unimplemented", vec![], vec![])),
            }
        }

        impl Service<HttpRequest<TonicBody>> for DynamicDemoService {
            type Response = HttpResponse<TonicBody>;
            type Error = Infallible;
            type Future = Pin<
                Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
            >;

            fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }

            fn call(&mut self, req: HttpRequest<TonicBody>) -> Self::Future {
                let _ = self.service_name;
                Box::pin(handle_demo_call(self.pool.clone(), req))
            }
        }

        impl Service<HttpRequest<TonicBody>> for SecondaryService {
            type Response = HttpResponse<TonicBody>;
            type Error = Infallible;
            type Future = Pin<
                Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
            >;

            fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }

            fn call(&mut self, req: HttpRequest<TonicBody>) -> Self::Future {
                Box::pin(handle_demo_call(self.pool.clone(), req))
            }
        }

        /// Wrapper service that counts reflection calls and optionally enforces auth.
        #[derive(Clone)]
        struct CountingAuthService<S> {
            inner: S,
            hits: Arc<AtomicUsize>,
            required_auth: Option<String>,
        }

        impl<S: NamedService> NamedService for CountingAuthService<S> {
            const NAME: &'static str = S::NAME;
        }

        impl<S> Service<HttpRequest<TonicBody>> for CountingAuthService<S>
        where
            S: Service<
                    HttpRequest<TonicBody>,
                    Response = HttpResponse<TonicBody>,
                    Error = Infallible,
                > + Clone
                + Send
                + 'static,
            S::Future: Send + 'static,
        {
            type Response = HttpResponse<TonicBody>;
            type Error = Infallible;
            type Future = Pin<
                Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
            >;

            fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                self.inner.poll_ready(cx)
            }

            fn call(&mut self, req: HttpRequest<TonicBody>) -> Self::Future {
                self.hits.fetch_add(1, Ordering::SeqCst);
                if let Some(expected) = &self.required_auth {
                    let got = req
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok());
                    if got != Some(expected.as_str()) {
                        return Box::pin(async {
                            Ok(build_grpc_err_response(
                                16,
                                "missing or invalid token",
                                vec![],
                                vec![],
                            ))
                        });
                    }
                }
                let mut inner = self.inner.clone();
                Box::pin(async move { inner.call(req).await })
            }
        }

        async fn spawn_demo_server(
            refl_mode: ReflMode,
            required_auth: Option<&str>,
            tls_pem: Option<(String, String)>,
        ) -> (SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
            let (fds, pool) = compile_test_fds();
            let hits = Arc::new(AtomicUsize::new(0));
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let incoming = TcpListenerStream::new(listener);

            let mut server = Server::builder();
            if let Some((cert, key)) = tls_pem {
                server = server
                    .tls_config(ServerTlsConfig::new().identity(Identity::from_pem(cert, key)))
                    .unwrap();
            }

            let greeter = DynamicDemoService {
                pool: pool.clone(),
                service_name: "test.demo.Greeter",
            };
            let secondary = SecondaryService { pool };
            let auth_owned = required_auth.map(str::to_string);
            let hits_clone = hits.clone();

            let handle = tokio::spawn(async move {
                let mut router = server.add_service(greeter).add_service(secondary);
                match refl_mode {
                    ReflMode::V1Only => {
                        let refl = tonic_reflection::server::Builder::configure()
                            .register_file_descriptor_set(fds)
                            .build_v1()
                            .unwrap();
                        router = router.add_service(CountingAuthService {
                            inner: refl,
                            hits: hits_clone,
                            required_auth: auth_owned,
                        });
                    }
                    ReflMode::V1AlphaOnly => {
                        let refl = tonic_reflection::server::Builder::configure()
                            .register_file_descriptor_set(fds)
                            .build_v1alpha()
                            .unwrap();
                        router = router.add_service(CountingAuthService {
                            inner: refl,
                            hits: hits_clone,
                            required_auth: auth_owned,
                        });
                    }
                    ReflMode::Disabled => {}
                }
                let _ = router.serve_with_incoming(incoming).await;
            });

            (addr, hits, handle)
        }

        fn make_req(
            addr: SocketAddr,
            security: GrpcSecurity,
            service: &str,
            method: &str,
            headers: Vec<ResolvedHeader>,
            body: &[u8],
        ) -> ResolvedRequest {
            ResolvedRequest::grpc(
                Some(method.into()),
                GrpcTarget {
                    authority: addr.to_string(),
                    security,
                    service: service.into(),
                    method: method.into(),
                },
                headers,
                body.to_vec(),
            )
        }

        #[tokio::test]
        async fn unary_plaintext_trailers_caching_streaming_cardinality_and_status_semantics() {
            let (addr, refl_hits, handle) = spawn_demo_server(ReflMode::V1Only, None, None).await;
            let transport = GrpcTransport::new();

            // 1. Successful unary call with repeated + binary metadata & separate initial/trailer metadata
            let req = make_req(
                addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "SayHello",
                vec![
                    ResolvedHeader {
                        name: "x-tag".into(),
                        value: "a".into(),
                    },
                    ResolvedHeader {
                        name: "x-tag".into(),
                        value: "b".into(),
                    },
                    ResolvedHeader {
                        name: "x-bin-bin".into(),
                        value: "AQID".into(),
                    },
                ],
                br#"{"name":"Ada","meta":{"tag":"t1"}}"#,
            );
            let (_c, rx) = CancelHandle::new();
            let mut stream = transport
                .send(&req, ExecuteOptions::default(), rx)
                .await
                .unwrap();
            let head = stream.head().clone();
            let body = stream.next_chunk().await.unwrap().unwrap();
            assert!(stream.next_chunk().await.unwrap().is_none());

            assert_eq!(head.grpc_status(), Some(GrpcCode::Ok));
            assert_eq!(head.http_status(), Some(200));
            assert_eq!(head.http_version, "HTTP/2");
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["message"], "Hello, Ada");
            assert_eq!(json["echoedTags"], "a,b");

            // Initial metadata and trailers MUST remain distinct!
            assert!(
                head.headers
                    .iter()
                    .any(|h| h.name == "x-stage" && h.canonical_text() == "initial")
            );
            assert!(
                head.trailers
                    .iter()
                    .any(|h| h.name == "x-stage" && h.canonical_text() == "trailer")
            );
            // Repeated initial metadata preserved
            let dups: Vec<String> = head
                .headers
                .iter()
                .filter(|h| h.name == "x-dup")
                .map(ResponseHeader::canonical_text)
                .collect();
            assert_eq!(dups, vec!["one", "two"]);
            // Binary metadata decoded and canonically base64 encoded
            assert_eq!(
                head.metadata_last_value("x-bin-echo-bin").as_deref(),
                Some("AQID")
            );
            assert_eq!(
                head.metadata_last_value("x-trailer-bin").as_deref(),
                Some(STANDARD.encode(b"tr-bytes").as_str())
            );
            // Trailer takes precedence over initial metadata under last-value-wins
            assert_eq!(
                head.metadata_last_value("x-stage").as_deref(),
                Some("trailer")
            );
            assert_eq!(refl_hits.load(Ordering::SeqCst), 1);

            // 2. Second call with identical custom metadata (differing only in ephemeral tracing
            //    headers) MUST reuse the reflection cache (zero additional reflection calls!)
            let empty_same_ctx = make_req(
                addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "EmptyCall",
                vec![
                    ResolvedHeader {
                        name: "x-tag".into(),
                        value: "a".into(),
                    },
                    ResolvedHeader {
                        name: "x-tag".into(),
                        value: "b".into(),
                    },
                    ResolvedHeader {
                        name: "x-bin-bin".into(),
                        value: "AQID".into(),
                    },
                    ResolvedHeader {
                        name: "x-request-id".into(),
                        value: "ephemeral-req-2".into(),
                    },
                    ResolvedHeader {
                        name: "traceparent".into(),
                        value: "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".into(),
                    },
                ],
                b"{}",
            );
            let (_c, rx) = CancelHandle::new();
            let mut empty_stream = transport
                .send(&empty_same_ctx, ExecuteOptions::default(), rx)
                .await
                .unwrap();
            let empty_body = empty_stream.next_chunk().await.unwrap().unwrap();
            assert_eq!(&empty_body[..], b"{}");
            assert_eq!(refl_hits.load(Ordering::SeqCst), 1);

            // 3. Call with a DIFFERENT non-ephemeral metadata context (no custom headers) MUST
            //    NOT reuse the previous metadata context's reflection cache!
            let empty_diff_ctx = make_req(
                addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "EmptyCall",
                vec![],
                b"{}",
            );
            let (_c, rx) = CancelHandle::new();
            let mut empty_stream2 = transport
                .send(&empty_diff_ctx, ExecuteOptions::default(), rx)
                .await
                .unwrap();
            let empty_body2 = empty_stream2.next_chunk().await.unwrap().unwrap();
            assert_eq!(&empty_body2[..], b"{}");
            assert_eq!(refl_hits.load(Ordering::SeqCst), 2);

            // 4. Call to a second service in the same empty metadata context reuses that cache!
            let sec_req = make_req(
                addr,
                GrpcSecurity::Plaintext,
                "test.demo.Secondary",
                "Ping",
                vec![],
                b"{}",
            );
            let (_c, rx) = CancelHandle::new();
            let mut sec_stream = transport
                .send(&sec_req, ExecuteOptions::default(), rx)
                .await
                .unwrap();
            let sec_body = sec_stream.next_chunk().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&sec_body).unwrap()["message"],
                "pong"
            );
            // Secondary was in the same demo.proto file so still 2 reflection calls total!
            assert_eq!(refl_hits.load(Ordering::SeqCst), 2);

            // 4. Client-streaming and bidirectional-streaming modes are rejected BEFORE invoking the RPC (exit code 2)
            for method in ["ClientStream", "BidiStream"] {
                let sreq = make_req(
                    addr,
                    GrpcSecurity::Plaintext,
                    "test.demo.Greeter",
                    method,
                    vec![],
                    b"{}",
                );
                let (_c, rx) = CancelHandle::new();
                let err = transport
                    .send(&sreq, ExecuteOptions::default(), rx)
                    .await
                    .unwrap_err();
                assert_eq!(err.kind, TransportErrorKind::UnsupportedFeature);
                assert_eq!(err.message, STREAMING_UNSUPPORTED_MESSAGE);
            }

            // 5. Unary cardinality violations: 0 messages on OK & >1 messages on OK
            let zero_req = make_req(
                addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "MissingBodyOk",
                vec![],
                b"{}",
            );
            let (_c, rx) = CancelHandle::new();
            let zero_err = transport
                .send(&zero_req, ExecuteOptions::default(), rx)
                .await
                .unwrap_err();
            assert_eq!(zero_err.kind, TransportErrorKind::Protocol);

            let multi_req = make_req(
                addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "MultiBodyOk",
                vec![],
                b"{}",
            );
            let (_c, rx) = CancelHandle::new();
            let multi_err = transport
                .send(&multi_req, ExecuteOptions::default(), rx)
                .await
                .unwrap_err();
            assert_eq!(multi_err.kind, TransportErrorKind::Protocol);

            // 6. Explicit server non-OK statuses (NOT_FOUND, UNAVAILABLE, CANCELLED, DEADLINE_EXCEEDED)
            //    are completed responses with empty body — NOT transport errors!
            for (code_num, expected_code) in [
                (5, GrpcCode::NotFound),
                (14, GrpcCode::Unavailable),
                (1, GrpcCode::Cancelled),
                (4, GrpcCode::DeadlineExceeded),
            ] {
                let fail_req = make_req(
                    addr,
                    GrpcSecurity::Plaintext,
                    "test.demo.Greeter",
                    "Fail",
                    vec![],
                    format!(r#"{{"code":{code_num},"detail":"forced status"}}"#).as_bytes(),
                );
                let (_c, rx) = CancelHandle::new();
                let mut fstream = transport
                    .send(&fail_req, ExecuteOptions::default(), rx)
                    .await
                    .unwrap();
                assert_eq!(fstream.head().grpc_status(), Some(expected_code));
                assert_eq!(fstream.head().grpc_message(), Some("forced status"));
                assert!(fstream.next_chunk().await.unwrap().is_none());
                assert_eq!(
                    fstream.head().metadata_last_value("x-reason").as_deref(),
                    Some("forced")
                );
            }

            // 7. Local deadline expiration on Slow -> Timeout (NOT completed DEADLINE_EXCEEDED)
            let slow_req = make_req(
                addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "Slow",
                vec![],
                br#"{"name":"slow"}"#,
            );
            let (_c, rx) = CancelHandle::new();
            let timeout_err = transport
                .send(
                    &slow_req,
                    ExecuteOptions {
                        timeout: Duration::from_millis(80),
                        enforce_timeout_on_sse: true,
                    },
                    rx,
                )
                .await
                .unwrap_err();
            assert_eq!(timeout_err.kind, TransportErrorKind::Timeout);

            // 8. Local cancellation on Slow -> Cancelled (exit code 130)
            let (cancel, rx) = CancelHandle::new();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                cancel.cancel();
            });
            let cancel_err = transport
                .send(&slow_req, ExecuteOptions::default(), rx)
                .await
                .unwrap_err();
            assert_eq!(cancel_err.kind, TransportErrorKind::Cancelled);

            handle.abort();
        }

        #[tokio::test]
        async fn reflection_v1alpha_fallback_disabled_auth_isolation_and_tls() {
            // 1. v1alpha fallback when v1 is unimplemented
            let (alpha_addr, alpha_hits, h1) =
                spawn_demo_server(ReflMode::V1AlphaOnly, None, None).await;
            let transport = GrpcTransport::new();
            let req = make_req(
                alpha_addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "SayHello",
                vec![],
                br#"{"name":"Alpha"}"#,
            );
            let (_c, rx) = CancelHandle::new();
            let mut stream = transport
                .send(&req, ExecuteOptions::default(), rx)
                .await
                .unwrap();
            let body = stream.next_chunk().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap()["message"],
                "Hello, Alpha"
            );
            assert_eq!(alpha_hits.load(Ordering::SeqCst), 1);
            h1.abort();

            // 2. Reflection disabled -> clear required message
            let (norefl_addr, _, h2) = spawn_demo_server(ReflMode::Disabled, None, None).await;
            let req2 = make_req(
                norefl_addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "SayHello",
                vec![],
                br#"{"name":"X"}"#,
            );
            let (_c, rx) = CancelHandle::new();
            let err2 = transport
                .send(&req2, ExecuteOptions::default(), rx)
                .await
                .unwrap_err();
            assert_eq!(err2.kind, TransportErrorKind::Reflection);
            assert_eq!(err2.message, REFLECTION_REQUIRED_MESSAGE);
            h2.abort();

            // 3. Authenticated reflection: fails without auth (no inappropriate v1alpha retry),
            //    succeeds with valid auth, and isolates cache between auth contexts.
            let (auth_addr, auth_hits, h3) =
                spawn_demo_server(ReflMode::V1Only, Some("Bearer sentinel-auth-42"), None).await;
            let unauth_req = make_req(
                auth_addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "SayHello",
                vec![ResolvedHeader {
                    name: "authorization".into(),
                    value: "Bearer sentinel-wrong-99".into(),
                }],
                br#"{"name":"No"}"#,
            );
            let (_c, rx) = CancelHandle::new();
            let auth_err = transport
                .send(&unauth_req, ExecuteOptions::default(), rx)
                .await
                .unwrap_err();
            assert_eq!(auth_err.kind, TransportErrorKind::Reflection);
            assert!(!auth_err.message.contains("sentinel-wrong-99"));
            // Exactly 1 v1 attempt (did NOT retry v1alpha on Unauthenticated!)
            assert_eq!(auth_hits.load(Ordering::SeqCst), 1);

            let authed_req = make_req(
                auth_addr,
                GrpcSecurity::Plaintext,
                "test.demo.Greeter",
                "SayHello",
                vec![ResolvedHeader {
                    name: "authorization".into(),
                    value: "Bearer sentinel-auth-42".into(),
                }],
                br#"{"name":"Authed"}"#,
            );
            let (_c, rx) = CancelHandle::new();
            let mut ok_stream = transport
                .send(&authed_req, ExecuteOptions::default(), rx)
                .await
                .unwrap();
            let ok_body = ok_stream.next_chunk().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&ok_body).unwrap()["message"],
                "Hello, Authed"
            );
            assert_eq!(auth_hits.load(Ordering::SeqCst), 2);
            h3.abort();

            // 4. TLS: untrusted self-signed rejected with Tls error; trusted CA succeeds
            let certified =
                rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
            let cert_pem = certified.cert.pem();
            let key_pem = certified.signing_key.serialize_pem();
            let (tls_addr, _, h4) =
                spawn_demo_server(ReflMode::V1Only, None, Some((cert_pem.clone(), key_pem))).await;

            let tls_req = make_req(
                tls_addr,
                GrpcSecurity::Tls,
                "test.demo.Greeter",
                "SayHello",
                vec![],
                br#"{"name":"TLS"}"#,
            );
            let (_c, rx) = CancelHandle::new();
            let untrusted_err = transport
                .send(&tls_req, ExecuteOptions::default(), rx)
                .await
                .unwrap_err();
            assert_eq!(untrusted_err.kind, TransportErrorKind::Tls);

            let trusted_transport =
                GrpcTransport::with_ca_certificates_pem(vec![cert_pem.into_bytes()]);
            let (_c, rx) = CancelHandle::new();
            let mut tls_stream = trusted_transport
                .send(&tls_req, ExecuteOptions::default(), rx)
                .await
                .unwrap();
            let tls_body = tls_stream.next_chunk().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&tls_body).unwrap()["message"],
                "Hello, TLS"
            );
            h4.abort();
        }

        #[tokio::test]
        async fn hardened_wire_response_validation_coalesced_binary_metadata_and_redaction() {
            const SENTINEL: &str = "sentinel-wire-secret-7319";

            let tmp = tempfile::TempDir::new().unwrap();
            let proto_path = tmp.path().join("wire.proto");
            std::fs::write(
                &proto_path,
                r#"
syntax = "proto3";
package test.wire;

message Req {}
message Resp {
  string ok = 1;
}

service WireService {
  rpc Http502NoStatus (Req) returns (Resp);
  rpc Http503WithOkStatus (Req) returns (Resp);
  rpc MissingContentType (Req) returns (Resp);
  rpc HtmlContentType (Req) returns (Resp);
  rpc GrpcJsonContentType (Req) returns (Resp);
  rpc GrpcWebContentType (Req) returns (Resp);
  rpc GrpcProtoParamContentType (Req) returns (Resp);
  rpc DuplicateContentType (Req) returns (Resp);
  rpc DuplicateGrpcStatus (Req) returns (Resp);
  rpc TrailersOnlyValidNotFound (Req) returns (Resp);
  rpc TrailersOnlyOkNoMessage (Req) returns (Resp);
  rpc TrailersOnlyWithExtraTrailers (Req) returns (Resp);
  rpc MalformedStatusWithSecret (Req) returns (Resp);
  rpc SignedStatusPlusZero (Req) returns (Resp);
  rpc UnsupportedEncodingWithSecret (Req) returns (Resp);
  rpc DuplicateEncoding (Req) returns (Resp);
  rpc NonAsciiEncoding (Req) returns (Resp);
  rpc BadContentTypeWithSecret (Req) returns (Resp);
  rpc CoalescedBinaryMetadata (Req) returns (Resp);
}
"#,
            )
            .unwrap();
            let fds = protox::compile([&proto_path], [tmp.path()]).unwrap();
            let pool = DescriptorPool::from_file_descriptor_set(fds.clone()).unwrap();

            #[derive(Clone)]
            struct WireTestService {
                pool: DescriptorPool,
            }
            impl NamedService for WireTestService {
                const NAME: &'static str = "test.wire.WireService";
            }
            impl Service<HttpRequest<TonicBody>> for WireTestService {
                type Response = HttpResponse<TonicBody>;
                type Error = Infallible;
                type Future = Pin<
                    Box<
                        dyn std::future::Future<Output = Result<Self::Response, Self::Error>>
                            + Send,
                    >,
                >;

                fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                    Poll::Ready(Ok(()))
                }

                fn call(&mut self, req: HttpRequest<TonicBody>) -> Self::Future {
                    let pool = self.pool.clone();
                    Box::pin(async move {
                        let path = req.uri().path().to_string();
                        let _ = req.into_body().collect().await;
                        let out_desc = pool.get_message_by_name("test.wire.Resp").unwrap();
                        let mut out_msg = DynamicMessage::new(out_desc);
                        out_msg.set_field_by_name("ok", Value::String("yes".into()));
                        let ok_frame = encode_grpc_frame(&out_msg).unwrap();

                        let resp = match path.as_str() {
                            "/test.wire.WireService/Http502NoStatus" => HttpResponse::builder()
                                .status(502)
                                .header("content-type", "text/plain")
                                .body(TonicBody::new(Full::new(Bytes::from_static(
                                    b"bad gateway",
                                ))))
                                .unwrap(),
                            "/test.wire.WireService/Http503WithOkStatus" => HttpResponse::builder()
                                .status(503)
                                .header("content-type", "application/grpc")
                                .header("grpc-status", "0")
                                .body(TonicBody::new(Full::new(Bytes::new())))
                                .unwrap(),
                            "/test.wire.WireService/MissingContentType" => {
                                let mut tr = HeaderMap::new();
                                tr.insert("grpc-status", HeaderValue::from_static("0"));
                                let body =
                                    TonicBody::new(StreamBody::new(tokio_stream::iter(vec![
                                        Ok::<_, tonic::Status>(Frame::data(Bytes::from(ok_frame))),
                                        Ok(Frame::trailers(tr)),
                                    ])));
                                HttpResponse::builder().status(200).body(body).unwrap()
                            }
                            "/test.wire.WireService/HtmlContentType" => HttpResponse::builder()
                                .status(200)
                                .header("content-type", "text/html; charset=utf-8")
                                .body(TonicBody::new(Full::new(Bytes::from_static(b"<html>"))))
                                .unwrap(),
                            "/test.wire.WireService/GrpcJsonContentType" => {
                                let mut tr = HeaderMap::new();
                                tr.insert("grpc-status", HeaderValue::from_static("0"));
                                let body =
                                    TonicBody::new(StreamBody::new(tokio_stream::iter(vec![
                                        Ok::<_, tonic::Status>(Frame::data(Bytes::from(ok_frame))),
                                        Ok(Frame::trailers(tr)),
                                    ])));
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc+json")
                                    .body(body)
                                    .unwrap()
                            }
                            "/test.wire.WireService/GrpcWebContentType" => HttpResponse::builder()
                                .status(200)
                                .header("content-type", "application/grpc-web+proto")
                                .header("grpc-status", "0")
                                .body(TonicBody::new(Full::new(Bytes::new())))
                                .unwrap(),
                            "/test.wire.WireService/GrpcProtoParamContentType" => {
                                let mut tr = HeaderMap::new();
                                tr.insert("grpc-status", HeaderValue::from_static("0"));
                                let body =
                                    TonicBody::new(StreamBody::new(tokio_stream::iter(vec![
                                        Ok::<_, tonic::Status>(Frame::data(Bytes::from(ok_frame))),
                                        Ok(Frame::trailers(tr)),
                                    ])));
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc+proto; charset=utf-8")
                                    .body(body)
                                    .unwrap()
                            }
                            "/test.wire.WireService/DuplicateContentType" => {
                                let mut r = HttpResponse::builder()
                                    .status(200)
                                    .body(TonicBody::new(Full::new(Bytes::new())))
                                    .unwrap();
                                r.headers_mut().append(
                                    CONTENT_TYPE,
                                    HeaderValue::from_static("application/grpc"),
                                );
                                r.headers_mut()
                                    .append(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
                                r
                            }
                            "/test.wire.WireService/DuplicateGrpcStatus" => {
                                let mut tr = HeaderMap::new();
                                tr.append("grpc-status", HeaderValue::from_static("0"));
                                tr.append("grpc-status", HeaderValue::from_static("13"));
                                let body =
                                    TonicBody::new(StreamBody::new(tokio_stream::iter(vec![
                                        Ok::<_, tonic::Status>(Frame::data(Bytes::from(ok_frame))),
                                        Ok(Frame::trailers(tr)),
                                    ])));
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .body(body)
                                    .unwrap()
                            }
                            "/test.wire.WireService/TrailersOnlyValidNotFound" => {
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .header("grpc-status", "5")
                                    .header("grpc-message", "missing%20entity")
                                    .header("x-tr-only", "yes")
                                    .body(TonicBody::new(Full::new(Bytes::new())))
                                    .unwrap()
                            }
                            "/test.wire.WireService/TrailersOnlyOkNoMessage" => {
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .header("grpc-status", "0")
                                    .body(TonicBody::new(Full::new(Bytes::new())))
                                    .unwrap()
                            }
                            "/test.wire.WireService/TrailersOnlyWithExtraTrailers" => {
                                let mut tr = HeaderMap::new();
                                tr.insert("grpc-status", HeaderValue::from_static("13"));
                                let body =
                                    TonicBody::new(StreamBody::new(tokio_stream::iter(vec![
                                        Ok::<_, tonic::Status>(Frame::trailers(tr)),
                                    ])));
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .header("grpc-status", "5")
                                    .body(body)
                                    .unwrap()
                            }
                            "/test.wire.WireService/MalformedStatusWithSecret" => {
                                let mut tr = HeaderMap::new();
                                let bad_val = format!("bad-\x1b[31m{SENTINEL}\x1b]0;pwn\x07");
                                tr.insert(
                                    "grpc-status",
                                    HeaderValue::from_bytes(bad_val.as_bytes()).unwrap(),
                                );
                                let body =
                                    TonicBody::new(StreamBody::new(tokio_stream::iter(vec![
                                        Ok::<_, tonic::Status>(Frame::trailers(tr)),
                                    ])));
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .body(body)
                                    .unwrap()
                            }
                            "/test.wire.WireService/SignedStatusPlusZero" => {
                                let mut tr = HeaderMap::new();
                                tr.insert("grpc-status", HeaderValue::from_static("+0"));
                                let body =
                                    TonicBody::new(StreamBody::new(tokio_stream::iter(vec![
                                        Ok::<_, tonic::Status>(Frame::data(Bytes::from(ok_frame))),
                                        Ok(Frame::trailers(tr)),
                                    ])));
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .body(body)
                                    .unwrap()
                            }
                            "/test.wire.WireService/UnsupportedEncodingWithSecret" => {
                                let bad_enc = format!("gzip-\x1b[31m{SENTINEL}");
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .header(
                                        "grpc-encoding",
                                        HeaderValue::from_bytes(bad_enc.as_bytes()).unwrap(),
                                    )
                                    .body(TonicBody::new(Full::new(Bytes::new())))
                                    .unwrap()
                            }
                            "/test.wire.WireService/DuplicateEncoding" => {
                                let mut r = HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .body(TonicBody::new(Full::new(Bytes::new())))
                                    .unwrap();
                                r.headers_mut().append(
                                    HeaderName::from_static("grpc-encoding"),
                                    HeaderValue::from_static("identity"),
                                );
                                r.headers_mut().append(
                                    HeaderName::from_static("grpc-encoding"),
                                    HeaderValue::from_static("gzip"),
                                );
                                r
                            }
                            "/test.wire.WireService/NonAsciiEncoding" => HttpResponse::builder()
                                .status(200)
                                .header("content-type", "application/grpc")
                                .header(
                                    "grpc-encoding",
                                    HeaderValue::from_bytes(&[0x80, 0xff]).unwrap(),
                                )
                                .body(TonicBody::new(Full::new(Bytes::new())))
                                .unwrap(),
                            "/test.wire.WireService/BadContentTypeWithSecret" => {
                                let bad_ct = format!("text/plain; leak=\x1b[31m{SENTINEL}");
                                HttpResponse::builder()
                                    .status(200)
                                    .header(
                                        CONTENT_TYPE,
                                        HeaderValue::from_bytes(bad_ct.as_bytes()).unwrap(),
                                    )
                                    .body(TonicBody::new(Full::new(Bytes::new())))
                                    .unwrap()
                            }
                            "/test.wire.WireService/CoalescedBinaryMetadata" => {
                                let mut tr = HeaderMap::new();
                                tr.insert("grpc-status", HeaderValue::from_static("0"));
                                tr.insert(
                                    "x-trail-bin",
                                    HeaderValue::from_static("aGVsbG8=,d29ybGQ"),
                                );
                                let body =
                                    TonicBody::new(StreamBody::new(tokio_stream::iter(vec![
                                        Ok::<_, tonic::Status>(Frame::data(Bytes::from(ok_frame))),
                                        Ok(Frame::trailers(tr)),
                                    ])));
                                HttpResponse::builder()
                                    .status(200)
                                    .header("content-type", "application/grpc")
                                    .header("x-init-bin", "AQID, BAUG")
                                    .body(body)
                                    .unwrap()
                            }
                            _ => unreachable!(),
                        };
                        Ok(resp)
                    })
                }
            }

            // Custom-header-authenticated reflection wrapper (non-heuristic `x-tenant-id`)
            #[derive(Clone)]
            struct CustomHeaderRefl<S> {
                inner: S,
                hits: Arc<AtomicUsize>,
                required_tenant: String,
            }
            impl<S: NamedService> NamedService for CustomHeaderRefl<S> {
                const NAME: &'static str = S::NAME;
            }
            impl<S> Service<HttpRequest<TonicBody>> for CustomHeaderRefl<S>
            where
                S: Service<
                        HttpRequest<TonicBody>,
                        Response = HttpResponse<TonicBody>,
                        Error = Infallible,
                    > + Clone
                    + Send
                    + 'static,
                S::Future: Send + 'static,
            {
                type Response = HttpResponse<TonicBody>;
                type Error = Infallible;
                type Future = Pin<
                    Box<
                        dyn std::future::Future<Output = Result<Self::Response, Self::Error>>
                            + Send,
                    >,
                >;

                fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                    self.inner.poll_ready(cx)
                }

                fn call(&mut self, req: HttpRequest<TonicBody>) -> Self::Future {
                    self.hits.fetch_add(1, Ordering::SeqCst);
                    let got = req
                        .headers()
                        .get("x-tenant-id")
                        .and_then(|v| v.to_str().ok());
                    if got != Some(self.required_tenant.as_str()) {
                        return Box::pin(async {
                            Ok(build_grpc_err_response(
                                7,
                                "tenant denied for reflection",
                                vec![],
                                vec![],
                            ))
                        });
                    }
                    let mut inner = self.inner.clone();
                    Box::pin(async move { inner.call(req).await })
                }
            }

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let incoming = TcpListenerStream::new(listener);
            let refl_hits = Arc::new(AtomicUsize::new(0));
            let refl_svc = tonic_reflection::server::Builder::configure()
                .register_file_descriptor_set(fds)
                .build_v1()
                .unwrap();
            let server_handle = tokio::spawn({
                let hits = refl_hits.clone();
                async move {
                    let _ = Server::builder()
                        .add_service(WireTestService { pool })
                        .add_service(CustomHeaderRefl {
                            inner: refl_svc,
                            hits,
                            required_tenant: "tenant-alpha".into(),
                        })
                        .serve_with_incoming(incoming)
                        .await;
                }
            });

            let transport = GrpcTransport::new();
            let make_wire_req = |method: &str, tenant: Option<&str>, req_id: Option<&str>| {
                let mut hdrs = Vec::new();
                if let Some(t) = tenant {
                    hdrs.push(ResolvedHeader {
                        name: "x-tenant-id".into(),
                        value: t.into(),
                    });
                }
                if let Some(id) = req_id {
                    hdrs.push(ResolvedHeader {
                        name: "x-request-id".into(),
                        value: id.into(),
                    });
                }
                let mut req = make_req(
                    addr,
                    GrpcSecurity::Plaintext,
                    "test.wire.WireService",
                    method,
                    hdrs,
                    b"{}",
                );
                req.secret_values.push(SENTINEL.into());
                req
            };

            // 1. Valid content-type with +proto and parameter succeeds (populates tenant-alpha cache)
            let (_c, rx) = CancelHandle::new();
            let mut s_ok = transport
                .send(
                    &make_wire_req(
                        "GrpcProtoParamContentType",
                        Some("tenant-alpha"),
                        Some("r1"),
                    ),
                    ExecuteOptions::default(),
                    rx,
                )
                .await
                .unwrap();
            let b_ok = s_ok.next_chunk().await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&b_ok).unwrap()["ok"],
                "yes"
            );
            assert_eq!(refl_hits.load(Ordering::SeqCst), 1);

            // 2. Different custom non-heuristic header `x-tenant-id: tenant-beta` MUST NOT reuse
            //    `tenant-alpha`'s cached descriptors — hits reflection and is rejected!
            let (_c, rx) = CancelHandle::new();
            let denied = transport
                .send(
                    &make_wire_req("GrpcProtoParamContentType", Some("tenant-beta"), Some("r2")),
                    ExecuteOptions::default(),
                    rx,
                )
                .await
                .unwrap_err();
            assert_eq!(denied.kind, TransportErrorKind::Reflection);
            assert!(denied.message.contains("PERMISSION_DENIED"));
            assert_eq!(refl_hits.load(Ordering::SeqCst), 2);

            // 3. Same `x-tenant-id: tenant-alpha` with a different `x-request-id` DOES reuse cache!
            let (_c, rx) = CancelHandle::new();
            let mut s_bin = transport
                .send(
                    &make_wire_req("CoalescedBinaryMetadata", Some("tenant-alpha"), Some("r3")),
                    ExecuteOptions::default(),
                    rx,
                )
                .await
                .unwrap();
            let _ = s_bin.next_chunk().await.unwrap().unwrap();
            assert_eq!(refl_hits.load(Ordering::SeqCst), 2);

            // Verify comma-separated proxy-coalesced `-bin` initial metadata & trailers split cleanly
            let init_bins: Vec<String> = s_bin
                .head()
                .headers
                .iter()
                .filter(|h| h.name == "x-init-bin")
                .map(ResponseHeader::canonical_text)
                .collect();
            assert_eq!(init_bins, vec!["AQID", "BAUG"]);
            assert_eq!(
                s_bin.head().metadata_last_value("x-init-bin").as_deref(),
                Some("BAUG")
            );
            let trail_bins: Vec<String> = s_bin
                .head()
                .trailers
                .iter()
                .filter(|h| h.name == "x-trail-bin")
                .map(ResponseHeader::canonical_text)
                .collect();
            assert_eq!(trail_bins, vec!["aGVsbG8=", "d29ybGQ="]);
            assert_eq!(
                s_bin.head().metadata_last_value("x-trail-bin").as_deref(),
                Some("d29ybGQ=")
            );

            // 4. Valid Trailers-Only non-OK response completes cleanly
            let (_c, rx) = CancelHandle::new();
            let mut s_tr = transport
                .send(
                    &make_wire_req("TrailersOnlyValidNotFound", Some("tenant-alpha"), None),
                    ExecuteOptions::default(),
                    rx,
                )
                .await
                .unwrap();
            assert_eq!(s_tr.head().grpc_status(), Some(GrpcCode::NotFound));
            assert_eq!(s_tr.head().grpc_message(), Some("missing entity"));
            assert!(s_tr.head().headers.is_empty());
            assert_eq!(
                s_tr.head().metadata_last_value("x-tr-only").as_deref(),
                Some("yes")
            );
            assert!(s_tr.next_chunk().await.unwrap().is_none());

            // 5. All malformed HTTP status / content-type / grpc-status / encoding combinations
            //    MUST be rejected as TransportErrorKind::Protocol!
            for (method, expected_substr) in [
                ("Http502NoStatus", "HTTP status 502"),
                ("Http503WithOkStatus", "HTTP status 503"),
                ("MissingContentType", "missing required content-type"),
                ("HtmlContentType", "unexpected content-type"),
                ("GrpcJsonContentType", "unexpected content-type"),
                ("GrpcWebContentType", "unexpected content-type"),
                ("DuplicateContentType", "duplicate content-type"),
                ("DuplicateGrpcStatus", "duplicate grpc-status"),
                ("TrailersOnlyOkNoMessage", "no response message"),
                (
                    "TrailersOnlyWithExtraTrailers",
                    "unexpected trailing headers",
                ),
                ("SignedStatusPlusZero", "invalid numeric grpc-status"),
                ("DuplicateEncoding", "duplicate grpc-encoding"),
                ("NonAsciiEncoding", "non-ASCII grpc-encoding"),
            ] {
                let (_c, rx) = CancelHandle::new();
                let err = transport
                    .send(
                        &make_wire_req(method, Some("tenant-alpha"), None),
                        ExecuteOptions::default(),
                        rx,
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    err.kind,
                    TransportErrorKind::Protocol,
                    "method {method} got {:?}",
                    err
                );
                assert!(
                    err.message.contains(expected_substr),
                    "method {method}: expected '{expected_substr}' in '{}'",
                    err.message
                );
            }

            // 6. Malformed server-header diagnostics MUST scrub secrets and strip ANSI/OSC escapes
            for method in [
                "MalformedStatusWithSecret",
                "UnsupportedEncodingWithSecret",
                "BadContentTypeWithSecret",
            ] {
                let (_c, rx) = CancelHandle::new();
                let err = transport
                    .send(
                        &make_wire_req(method, Some("tenant-alpha"), None),
                        ExecuteOptions::default(),
                        rx,
                    )
                    .await
                    .unwrap_err();
                assert_eq!(err.kind, TransportErrorKind::Protocol, "method {method}");
                assert!(
                    !err.message.contains(SENTINEL),
                    "secret leaked for {method}: {}",
                    err.message
                );
                assert!(
                    !err.message.contains('\x1b') && !err.message.contains('\x07'),
                    "control sequence leaked for {method}: {:?}",
                    err.message
                );
                assert!(
                    !err.message.contains("pwn"),
                    "OSC payload leaked for {method}: {}",
                    err.message
                );
            }

            server_handle.abort();
        }
    }
}
