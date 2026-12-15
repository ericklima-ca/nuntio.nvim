//! Reusable deterministic in-process gRPC test server built with `protox`,
//! `prost-reflect`, `tonic`, and `tonic-reflection` (no external `protoc`).

#![allow(dead_code)]

use std::convert::Infallible;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::{BufMut, Bytes, BytesMut};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Request, Response, StatusCode};
use http_body_util::{BodyExt, StreamBody};
use hyper::body::Frame;
use prost::Message as _;
use prost_reflect::{DescriptorPool, DynamicMessage, Value};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::body::Body as TonicBody;
use tonic::server::NamedService;
use tonic::transport::{Identity, Server, ServerTlsConfig};
use tower_service::Service;

pub const ECHO_SERVICE_NAME: &str = "nuntio.test.v1.EchoService";
pub const ADMIN_SERVICE_NAME: &str = "nuntio.test.admin.AdminService";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflectionMode {
    V1AndV1Alpha,
    V1Only,
    V1AlphaOnly,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolAnomaly {
    None,
    ZeroMessagesOnOk,
    TwoMessagesOnUnary,
}

#[derive(Debug, Clone)]
pub struct TestServerConfig {
    pub bind_addr: SocketAddr,
    pub reflection: ReflectionMode,
    pub auth_token: Option<String>,
    pub auth_reflection_only: bool,
    pub reflection_delay: Duration,
    pub use_tls: bool,
    pub anomaly: ProtocolAnomaly,
    pub fixtures_dir: Option<PathBuf>,
}

impl Default for TestServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            reflection: ReflectionMode::V1AndV1Alpha,
            auth_token: None,
            auth_reflection_only: false,
            reflection_delay: Duration::ZERO,
            use_tls: false,
            anomaly: ProtocolAnomaly::None,
            fixtures_dir: None,
        }
    }
}

#[derive(Debug, Default)]
pub struct ServerStats {
    pub reflection_v1_calls: AtomicUsize,
    pub reflection_v1alpha_calls: AtomicUsize,
    pub unary_calls: AtomicUsize,
    pub server_stream_calls: AtomicUsize,
    pub streaming_calls: AtomicUsize,
}

pub struct RunningGrpcServer {
    pub addr: SocketAddr,
    pub stats: Arc<ServerStats>,
    pub ca_cert_pem: Option<Vec<u8>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl RunningGrpcServer {
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.task.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for RunningGrpcServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

pub fn default_fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grpc")
}

/// Compile `echo.proto` and `extra.proto` (plus transitive `common.proto` and WKTs)
/// using pure-Rust `protox` into encoded FileDescriptorSet bytes and a `DescriptorPool`.
pub fn compile_test_descriptors(fixtures_dir: &Path) -> Result<(Vec<u8>, DescriptorPool), String> {
    let echo_proto = fixtures_dir.join("echo.proto");
    let extra_proto = fixtures_dir.join("extra.proto");
    let fds = protox::compile([&echo_proto, &extra_proto], [fixtures_dir])
        .map_err(|e| format!("protox compile failed: {e}"))?;
    let bytes = fds.encode_to_vec();
    let pool = DescriptorPool::decode(bytes.as_slice())
        .map_err(|e| format!("failed to decode compiled DescriptorPool: {e}"))?;
    Ok((bytes, pool))
}

struct TestTlsMaterial {
    ca_pem: Vec<u8>,
    server_cert_pem: Vec<u8>,
    server_key_pem: Vec<u8>,
}

fn generate_test_tls() -> Result<TestTlsMaterial, String> {
    use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, SanType};

    // Self-signed test CA
    let mut ca_params = CertificateParams::new(Vec::<String>::new())
        .map_err(|e| format!("ca params failed: {e}"))?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "Nuntio Test Root CA");
    let ca_key = KeyPair::generate().map_err(|e| format!("ca keygen failed: {e}"))?;
    let ca_cert = ca_params
        .self_signed(&ca_key)
        .map_err(|e| format!("ca self_signed failed: {e}"))?;
    let ca_issuer = Issuer::new(ca_params, ca_key);

    // Leaf certificate signed by our test CA valid for localhost & 127.0.0.1
    let mut leaf_params = CertificateParams::new(vec!["localhost".to_string()])
        .map_err(|e| format!("leaf params failed: {e}"))?;
    leaf_params
        .subject_alt_names
        .push(SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    let leaf_key = KeyPair::generate().map_err(|e| format!("leaf keygen failed: {e}"))?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_issuer)
        .map_err(|e| format!("leaf signed_by failed: {e}"))?;

    Ok(TestTlsMaterial {
        ca_pem: ca_cert.pem().into_bytes(),
        server_cert_pem: leaf_cert.pem().into_bytes(),
        server_key_pem: leaf_key.serialize_pem().into_bytes(),
    })
}

pub async fn start_test_server(config: TestServerConfig) -> Result<RunningGrpcServer, String> {
    let fixtures_dir = config
        .fixtures_dir
        .clone()
        .unwrap_or_else(default_fixtures_dir);
    let (fds_bytes, pool) = compile_test_descriptors(&fixtures_dir)?;

    let listener = TcpListener::bind(config.bind_addr)
        .await
        .map_err(|e| format!("failed to bind {}: {e}", config.bind_addr))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("failed to inspect local_addr: {e}"))?;
    let incoming = TcpListenerStream::new(listener);

    let stats = Arc::new(ServerStats::default());
    let shared = Arc::new(SharedServiceState {
        pool,
        stats: stats.clone(),
        auth_token: config.auth_token.clone(),
        auth_reflection_only: config.auth_reflection_only,
        anomaly: config.anomaly,
    });

    let mut builder = Server::builder();
    let ca_cert_pem = if config.use_tls {
        let tls_mat = generate_test_tls()?;
        let tls = ServerTlsConfig::new().identity(Identity::from_pem(
            tls_mat.server_cert_pem,
            tls_mat.server_key_pem,
        ));
        builder = builder
            .tls_config(tls)
            .map_err(|e| format!("failed to configure server TLS: {e}"))?;
        Some(tls_mat.ca_pem)
    } else {
        None
    };

    let mut router = builder
        .add_service(DynamicEchoService {
            state: shared.clone(),
        })
        .add_service(DynamicAdminService {
            state: shared.clone(),
        });

    if matches!(
        config.reflection,
        ReflectionMode::V1AndV1Alpha | ReflectionMode::V1Only
    ) {
        let svc = tonic_reflection::server::Builder::configure()
            .register_encoded_file_descriptor_set(&fds_bytes)
            .build_v1()
            .map_err(|e| format!("failed to build v1 reflection service: {e}"))?;
        router = router.add_service(GuardedService {
            inner: svc,
            counter: stats.reflection_v1_calls.clone_arc(&stats),
            auth_token: config.auth_token.clone(),
            delay: config.reflection_delay,
        });
    }

    if matches!(
        config.reflection,
        ReflectionMode::V1AndV1Alpha | ReflectionMode::V1AlphaOnly
    ) {
        let svc = tonic_reflection::server::Builder::configure()
            .register_encoded_file_descriptor_set(&fds_bytes)
            .build_v1alpha()
            .map_err(|e| format!("failed to build v1alpha reflection service: {e}"))?;
        router = router.add_service(GuardedService {
            inner: svc,
            counter: ReflectionCounter::V1Alpha(stats.clone()),
            auth_token: config.auth_token.clone(),
            delay: config.reflection_delay,
        });
    }

    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = router
            .serve_with_incoming_shutdown(incoming, async move {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    Ok(RunningGrpcServer {
        addr,
        stats,
        ca_cert_pem,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    })
}

#[derive(Clone)]
enum ReflectionCounter {
    V1(Arc<ServerStats>),
    V1Alpha(Arc<ServerStats>),
}

trait CounterHelper {
    fn clone_arc(&self, stats: &Arc<ServerStats>) -> ReflectionCounter;
}

impl CounterHelper for AtomicUsize {
    fn clone_arc(&self, stats: &Arc<ServerStats>) -> ReflectionCounter {
        ReflectionCounter::V1(stats.clone())
    }
}

impl ReflectionCounter {
    fn inc(&self) {
        match self {
            Self::V1(s) => {
                s.reflection_v1_calls.fetch_add(1, Ordering::SeqCst);
            }
            Self::V1Alpha(s) => {
                s.reflection_v1alpha_calls.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

/// Wrapper around tonic's reflection service that counts calls, enforces optional auth,
/// and supports artificial delay for reflection cancellation/deadline tests.
#[derive(Clone)]
struct GuardedService<S> {
    inner: S,
    counter: ReflectionCounter,
    auth_token: Option<String>,
    delay: Duration,
}

impl<S: NamedService> NamedService for GuardedService<S> {
    const NAME: &'static str = S::NAME;
}

impl<S> Service<Request<TonicBody>> for GuardedService<S>
where
    S: Service<Request<TonicBody>, Response = Response<TonicBody>, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send + 'static,
{
    type Response = Response<TonicBody>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<TonicBody>) -> Self::Future {
        self.counter.inc();
        let expected_auth = self.auth_token.clone();
        let delay = self.delay;
        let mut inner = self.inner.clone();

        Box::pin(async move {
            if let Some(expected) = expected_auth
                && !check_bearer_auth(req.headers(), &expected)
            {
                return Ok(build_grpc_response(
                    HeaderMap::new(),
                    Vec::new(),
                    16,
                    "reflection requires valid bearer token",
                    HeaderMap::new(),
                ));
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            inner.call(req).await
        })
    }
}

struct SharedServiceState {
    pool: DescriptorPool,
    stats: Arc<ServerStats>,
    auth_token: Option<String>,
    auth_reflection_only: bool,
    anomaly: ProtocolAnomaly,
}

#[derive(Clone)]
struct DynamicEchoService {
    state: Arc<SharedServiceState>,
}

impl NamedService for DynamicEchoService {
    const NAME: &'static str = ECHO_SERVICE_NAME;
}

impl Service<Request<TonicBody>> for DynamicEchoService {
    type Response = Response<TonicBody>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<TonicBody>) -> Self::Future {
        let state = self.state.clone();
        Box::pin(async move { Ok(handle_echo_service(state, req).await) })
    }
}

#[derive(Clone)]
struct DynamicAdminService {
    state: Arc<SharedServiceState>,
}

impl NamedService for DynamicAdminService {
    const NAME: &'static str = ADMIN_SERVICE_NAME;
}

impl Service<Request<TonicBody>> for DynamicAdminService {
    type Response = Response<TonicBody>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<TonicBody>) -> Self::Future {
        let state = self.state.clone();
        Box::pin(async move { Ok(handle_admin_service(state, req).await) })
    }
}

fn check_bearer_auth(headers: &HeaderMap, expected_token: &str) -> bool {
    let want = format!("Bearer {expected_token}");
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == want)
}

fn is_sensitive_header_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "authorization"
        || lower == "cookie"
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("key")
}

async fn read_single_grpc_frame(body: TonicBody) -> Result<Vec<u8>, String> {
    let collected = body
        .collect()
        .await
        .map_err(|e| format!("failed reading request body: {e}"))?
        .to_bytes();
    if collected.len() < 5 {
        return Err("incomplete gRPC request frame".to_string());
    }
    let compressed = collected[0];
    if compressed != 0 {
        return Err("compressed request frames not supported by test server".to_string());
    }
    let len = u32::from_be_bytes([collected[1], collected[2], collected[3], collected[4]]) as usize;
    if collected.len() < 5 + len {
        return Err("truncated gRPC request message".to_string());
    }
    Ok(collected[5..5 + len].to_vec())
}

fn frame_grpc_message(payload: &[u8]) -> Bytes {
    let mut buf = BytesMut::with_capacity(5 + payload.len());
    buf.put_u8(0);
    buf.put_u32(payload.len() as u32);
    buf.put_slice(payload);
    buf.freeze()
}

fn percent_encode_grpc_message(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    for b in msg.bytes() {
        if (0x20..=0x7E).contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn build_grpc_response(
    initial_metadata: HeaderMap,
    messages: Vec<Vec<u8>>,
    grpc_status: u16,
    grpc_message: &str,
    mut trailers: HeaderMap,
) -> Response<TonicBody> {
    trailers.insert(
        HeaderName::from_static("grpc-status"),
        HeaderValue::from_str(&grpc_status.to_string()).unwrap(),
    );
    if !grpc_message.is_empty() {
        let encoded = percent_encode_grpc_message(grpc_message);
        if let Ok(val) = HeaderValue::from_str(&encoded) {
            trailers.insert(HeaderName::from_static("grpc-message"), val);
        }
    }

    let mut frames: Vec<Result<Frame<Bytes>, tonic::Status>> =
        Vec::with_capacity(messages.len() + 1);
    for payload in messages {
        frames.push(Ok(Frame::data(frame_grpc_message(&payload))));
    }
    frames.push(Ok(Frame::trailers(trailers)));

    let body = TonicBody::new(StreamBody::new(tokio_stream::iter(frames)));
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/grpc")
        .body(body)
        .unwrap();
    for (k, v) in &initial_metadata {
        resp.headers_mut().append(k.clone(), v.clone());
    }
    resp
}

fn build_trailers_only_response(
    grpc_status: u16,
    grpc_message: &str,
    extra_headers: HeaderMap,
) -> Response<TonicBody> {
    let body = TonicBody::new(StreamBody::new(tokio_stream::iter(Vec::<
        Result<Frame<Bytes>, tonic::Status>,
    >::new())));
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/grpc")
        .header("grpc-status", grpc_status.to_string())
        .body(body)
        .unwrap();
    if !grpc_message.is_empty() {
        let encoded = percent_encode_grpc_message(grpc_message);
        if let Ok(val) = HeaderValue::from_str(&encoded) {
            resp.headers_mut()
                .insert(HeaderName::from_static("grpc-message"), val);
        }
    }
    for (k, v) in &extra_headers {
        resp.headers_mut().append(k.clone(), v.clone());
    }
    resp
}

fn build_streaming_grpc_response(
    initial_metadata: HeaderMap,
    rx: mpsc::Receiver<Result<Frame<Bytes>, tonic::Status>>,
) -> Response<TonicBody> {
    let body = TonicBody::new(StreamBody::new(ReceiverStream::new(rx)));
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/grpc")
        .body(body)
        .unwrap();
    for (k, v) in &initial_metadata {
        resp.headers_mut().append(k.clone(), v.clone());
    }
    resp
}

fn encode_unary_with_anomaly(anomaly: ProtocolAnomaly, payload: Vec<u8>) -> Vec<Vec<u8>> {
    match anomaly {
        ProtocolAnomaly::None => vec![payload],
        ProtocolAnomaly::ZeroMessagesOnOk => Vec::new(),
        ProtocolAnomaly::TwoMessagesOnUnary => vec![payload.clone(), payload],
    }
}

async fn handle_echo_service(
    state: Arc<SharedServiceState>,
    req: Request<TonicBody>,
) -> Response<TonicBody> {
    let path = req.uri().path().to_string();
    let method = path.rsplit('/').next().unwrap_or("");

    if matches!(method, "ClientStream" | "BidiStream") {
        state.stats.streaming_calls.fetch_add(1, Ordering::SeqCst);
        return build_grpc_response(
            HeaderMap::new(),
            Vec::new(),
            12,
            "streaming method reached server",
            HeaderMap::new(),
        );
    }

    if method == "ServerStream" {
        state
            .stats
            .server_stream_calls
            .fetch_add(1, Ordering::SeqCst);
    } else {
        state.stats.unary_calls.fetch_add(1, Ordering::SeqCst);
    }

    if !state.auth_reflection_only
        && let Some(expected) = &state.auth_token
        && !check_bearer_auth(req.headers(), expected)
    {
        return build_grpc_response(
            HeaderMap::new(),
            Vec::new(),
            16,
            "unauthenticated RPC request",
            HeaderMap::new(),
        );
    }

    let req_headers = req.headers().clone();
    let frame_bytes = match read_single_grpc_frame(req.into_body()).await {
        Ok(b) => b,
        Err(e) => {
            return build_grpc_response(HeaderMap::new(), Vec::new(), 3, &e, HeaderMap::new());
        }
    };

    let svc = state
        .pool
        .get_service_by_name(ECHO_SERVICE_NAME)
        .expect("EchoService descriptor compiled");
    let Some(method_desc) = svc.methods().find(|m| m.name() == method) else {
        return build_grpc_response(
            HeaderMap::new(),
            Vec::new(),
            12,
            &format!("unknown method {method}"),
            HeaderMap::new(),
        );
    };

    let input = match DynamicMessage::decode(method_desc.input(), frame_bytes.as_slice()) {
        Ok(msg) => msg,
        Err(e) => {
            return build_grpc_response(
                HeaderMap::new(),
                Vec::new(),
                3,
                &format!("failed to decode input message: {e}"),
                HeaderMap::new(),
            );
        }
    };

    match method {
        "SayHello" => {
            let name = input
                .get_field_by_name("name")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            let greeting = if name.is_empty() {
                "Hello, world!".to_string()
            } else {
                format!("Hello, {name}!")
            };
            let req_id = req_headers
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            let mut reply = DynamicMessage::new(method_desc.output());
            reply.set_field_by_name("message", Value::String(greeting));
            if !req_id.is_empty() {
                reply.set_field_by_name("request_id", Value::String(req_id.clone()));
            }

            let mut init = HeaderMap::new();
            init.insert("x-greeter-initial", HeaderValue::from_static("hello-init"));
            init.insert("x-shared-meta", HeaderValue::from_static("from-initial"));
            init.append("x-multi-meta", HeaderValue::from_static("first"));
            init.append("x-multi-meta", HeaderValue::from_static("second"));
            init.insert("x-trace-bin", HeaderValue::from_static("AQID"));
            if let Ok(v) = HeaderValue::from_str(&req_id)
                && !req_id.is_empty()
            {
                init.insert("x-request-id", v);
            }

            let mut trailers = HeaderMap::new();
            trailers.insert("x-shared-meta", HeaderValue::from_static("from-trailer"));
            trailers.insert("x-greeter-trailer", HeaderValue::from_static("hello-done"));
            trailers.insert("x-trailer-bin", HeaderValue::from_static("BAUG"));

            build_grpc_response(
                init,
                encode_unary_with_anomaly(state.anomaly, reply.encode_to_vec()),
                0,
                "",
                trailers,
            )
        }
        "Echo" => {
            let mut reply = DynamicMessage::new(method_desc.output());
            for field in method_desc.input().fields() {
                if input.has_field(&field)
                    && let Some(out_field) = method_desc.output().get_field_by_name(field.name())
                {
                    let val = input.get_field(&field).into_owned();
                    reply.set_field(&out_field, val);
                }
            }

            // Special trigger to return an Any with a type descriptor NOT registered in reflection
            let text_val = input
                .get_field_by_name("text")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            if text_val == "__return_unknown_any__" {
                let any_desc = state
                    .pool
                    .get_message_by_name("google.protobuf.Any")
                    .expect("google.protobuf.Any present");
                let mut any_msg = DynamicMessage::new(any_desc);
                any_msg.set_field_by_name(
                    "type_url",
                    Value::String(
                        "type.googleapis.com/nuntio.test.hidden.HiddenPayload".to_string(),
                    ),
                );
                any_msg
                    .set_field_by_name("value", Value::Bytes(Bytes::from_static(b"\x0a\x04test")));
                reply.set_field_by_name("payload", Value::Message(any_msg));
            }

            // Echo safe incoming metadata (preserving repeated entries and canonical base64 on -bin)
            let entry_desc = state
                .pool
                .get_message_by_name("nuntio.test.v1.MetadataEntry")
                .expect("MetadataEntry present");
            let mut echoed = Vec::new();
            for (k, v) in &req_headers {
                let k_str = k.as_str();
                if k_str.starts_with("x-") && !is_sensitive_header_name(k_str) {
                    let val_str = if k_str.ends_with("-bin") {
                        // tonic/HTTP2 delivers -bin header values as base64 text; normalize cleanly
                        let raw = v.to_str().unwrap_or("");
                        if let Ok(decoded) = STANDARD.decode(raw) {
                            STANDARD.encode(decoded)
                        } else {
                            raw.to_string()
                        }
                    } else {
                        v.to_str().unwrap_or("").to_string()
                    };
                    let mut entry = DynamicMessage::new(entry_desc.clone());
                    entry.set_field_by_name("key", Value::String(k_str.to_string()));
                    entry.set_field_by_name("value", Value::String(val_str));
                    echoed.push(Value::Message(entry));
                }
            }
            if !echoed.is_empty() {
                reply.set_field_by_name("echoed_metadata", Value::List(echoed));
            }
            if req_headers.contains_key("authorization") {
                reply.set_field_by_name("auth_subject", Value::String("authenticated".to_string()));
            }

            let mut init = HeaderMap::new();
            init.insert("x-echo-initial", HeaderValue::from_static("ok"));
            init.insert("x-shared-meta", HeaderValue::from_static("initial-val"));
            init.append("x-repeated", HeaderValue::from_static("alpha"));
            init.append("x-repeated", HeaderValue::from_static("beta"));
            init.insert("x-resp-bin", HeaderValue::from_static("AQID"));

            let mut trailers = HeaderMap::new();
            trailers.insert("x-shared-meta", HeaderValue::from_static("trailer-val"));
            trailers.insert("x-echo-trailer", HeaderValue::from_static("complete"));

            build_grpc_response(
                init,
                encode_unary_with_anomaly(state.anomaly, reply.encode_to_vec()),
                0,
                "",
                trailers,
            )
        }
        "EmptyCall" => {
            let reply = DynamicMessage::new(method_desc.output());
            build_grpc_response(
                HeaderMap::new(),
                encode_unary_with_anomaly(state.anomaly, reply.encode_to_vec()),
                0,
                "",
                HeaderMap::new(),
            )
        }
        "Fail" => {
            let code = input
                .get_field_by_name("code")
                .and_then(|v| v.as_u32())
                .unwrap_or(2) as u16;
            let code = if (1..=16).contains(&code) { code } else { 2 };
            let msg = input
                .get_field_by_name("message")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "forced failure".to_string());
            let trailer_key = input
                .get_field_by_name("trailer_key")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            let trailer_val = input
                .get_field_by_name("trailer_value")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();

            let mut init = HeaderMap::new();
            init.insert("x-fail-initial", HeaderValue::from_static("received"));
            let mut trailers = HeaderMap::new();
            trailers.insert("x-fail-trailer", HeaderValue::from_static("errored"));
            if !trailer_key.is_empty()
                && let (Ok(hk), Ok(hv)) = (
                    HeaderName::from_bytes(trailer_key.as_bytes()),
                    HeaderValue::from_str(&trailer_val),
                )
            {
                trailers.insert(hk, hv);
            }
            build_grpc_response(init, Vec::new(), code, &msg, trailers)
        }
        "ServerStream" => {
            let name = input
                .get_field_by_name("name")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            let req_id = req_headers
                .get("x-request-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();

            if name == "__fail_immediate__" {
                let mut hdrs = HeaderMap::new();
                hdrs.insert("x-stream-error", HeaderValue::from_static("forbidden"));
                return build_trailers_only_response(7, "stream forbidden", hdrs);
            }

            let mut init = HeaderMap::new();
            init.insert("x-stream-initial", HeaderValue::from_static("started"));
            init.insert("x-shared-meta", HeaderValue::from_static("from-initial"));
            init.insert("x-stream-bin", HeaderValue::from_static("AQID"));
            if let Ok(v) = HeaderValue::from_str(&req_id)
                && !req_id.is_empty()
            {
                init.insert("x-request-id", v);
            }

            let output_desc = method_desc.output();
            let make_reply = move |index: usize, label: &str, req_id: &str| -> Vec<u8> {
                let mut reply = DynamicMessage::new(output_desc.clone());
                reply.set_field_by_name(
                    "message",
                    Value::String(format!("Hello #{index}, {label}!")),
                );
                let id_val = if req_id.is_empty() {
                    index.to_string()
                } else {
                    format!("{req_id}-{index}")
                };
                reply.set_field_by_name("request_id", Value::String(id_val));
                reply.encode_to_vec()
            };

            match name.as_str() {
                "__empty__" => {
                    let mut trailers = HeaderMap::new();
                    trailers.insert("x-stream-trailer", HeaderValue::from_static("done"));
                    trailers.insert("x-stream-count", HeaderValue::from_static("0"));
                    trailers.insert("x-shared-meta", HeaderValue::from_static("from-trailer"));
                    build_grpc_response(init, Vec::new(), 0, "", trailers)
                }
                "__fail_after_2__" => {
                    let msgs = vec![
                        make_reply(1, "partial", &req_id),
                        make_reply(2, "partial", &req_id),
                    ];
                    let mut trailers = HeaderMap::new();
                    trailers.insert("x-stream-error", HeaderValue::from_static("quota"));
                    trailers.insert("x-shared-meta", HeaderValue::from_static("from-trailer"));
                    build_grpc_response(init, msgs, 8, "stream quota exceeded", trailers)
                }
                "__slow__" => {
                    let (tx, rx) = mpsc::channel(4);
                    let req_id_cloned = req_id.clone();
                    tokio::spawn(async move {
                        for i in 1..=10usize {
                            if i > 1 {
                                tokio::time::sleep(Duration::from_millis(250)).await;
                            }
                            let payload = make_reply(i, "slow", &req_id_cloned);
                            if tx
                                .send(Ok(Frame::data(frame_grpc_message(&payload))))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        let mut trailers = HeaderMap::new();
                        trailers.insert(
                            HeaderName::from_static("grpc-status"),
                            HeaderValue::from_static("0"),
                        );
                        trailers.insert("x-stream-trailer", HeaderValue::from_static("done"));
                        trailers.insert("x-stream-count", HeaderValue::from_static("10"));
                        let _ = tx.send(Ok(Frame::trailers(trailers))).await;
                    });
                    build_streaming_grpc_response(init, rx)
                }
                _ => {
                    let label = if name.is_empty() {
                        "world".to_string()
                    } else {
                        name
                    };
                    let (tx, rx) = mpsc::channel(4);
                    let req_id_cloned = req_id.clone();
                    tokio::spawn(async move {
                        for i in 1..=3usize {
                            let payload = make_reply(i, &label, &req_id_cloned);
                            if tx
                                .send(Ok(Frame::data(frame_grpc_message(&payload))))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        let mut trailers = HeaderMap::new();
                        trailers.insert(
                            HeaderName::from_static("grpc-status"),
                            HeaderValue::from_static("0"),
                        );
                        trailers.insert("x-stream-trailer", HeaderValue::from_static("done"));
                        trailers.insert("x-stream-count", HeaderValue::from_static("3"));
                        trailers.insert("x-shared-meta", HeaderValue::from_static("from-trailer"));
                        trailers.insert("x-trailer-bin", HeaderValue::from_static("BAUG"));
                        let _ = tx.send(Ok(Frame::trailers(trailers))).await;
                    });
                    build_streaming_grpc_response(init, rx)
                }
            }
        }
        "Slow" => {
            let delay_ms = input
                .get_field_by_name("delay_ms")
                .and_then(|v| v.as_u32())
                .unwrap_or(100);
            let label = input
                .get_field_by_name("label")
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            tokio::time::sleep(Duration::from_millis(u64::from(delay_ms))).await;

            let mut reply = DynamicMessage::new(method_desc.output());
            reply.set_field_by_name("label", Value::String(label));
            reply.set_field_by_name("waited_ms", Value::U32(delay_ms));
            build_grpc_response(
                HeaderMap::new(),
                encode_unary_with_anomaly(state.anomaly, reply.encode_to_vec()),
                0,
                "",
                HeaderMap::new(),
            )
        }
        _ => build_grpc_response(
            HeaderMap::new(),
            Vec::new(),
            12,
            &format!("unimplemented method {method}"),
            HeaderMap::new(),
        ),
    }
}

async fn handle_admin_service(
    state: Arc<SharedServiceState>,
    req: Request<TonicBody>,
) -> Response<TonicBody> {
    state.stats.unary_calls.fetch_add(1, Ordering::SeqCst);

    if !state.auth_reflection_only
        && let Some(expected) = &state.auth_token
        && !check_bearer_auth(req.headers(), expected)
    {
        return build_grpc_response(
            HeaderMap::new(),
            Vec::new(),
            16,
            "unauthenticated admin request",
            HeaderMap::new(),
        );
    }

    let path = req.uri().path().to_string();
    let method = path.rsplit('/').next().unwrap_or("");
    let frame_bytes = match read_single_grpc_frame(req.into_body()).await {
        Ok(b) => b,
        Err(e) => {
            return build_grpc_response(HeaderMap::new(), Vec::new(), 3, &e, HeaderMap::new());
        }
    };

    let svc = state
        .pool
        .get_service_by_name(ADMIN_SERVICE_NAME)
        .expect("AdminService descriptor compiled");
    let Some(method_desc) = svc.methods().find(|m| m.name() == method) else {
        return build_grpc_response(
            HeaderMap::new(),
            Vec::new(),
            12,
            &format!("unknown admin method {method}"),
            HeaderMap::new(),
        );
    };

    let input = match DynamicMessage::decode(method_desc.input(), frame_bytes.as_slice()) {
        Ok(m) => m,
        Err(e) => {
            return build_grpc_response(
                HeaderMap::new(),
                Vec::new(),
                3,
                &format!("failed to decode InfoRequest: {e}"),
                HeaderMap::new(),
            );
        }
    };

    let component = input
        .get_field_by_name("component")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "default".to_string());

    let detail_desc = state
        .pool
        .get_message_by_name("nuntio.test.common.NestedDetail")
        .expect("NestedDetail present");
    let mut detail = DynamicMessage::new(detail_desc);
    detail.set_field_by_name("label", Value::String(format!("admin:{component}")));
    detail.set_field_by_name("counter", Value::I64(42));

    let mut reply = DynamicMessage::new(method_desc.output());
    reply.set_field_by_name("component", Value::String(component));
    reply.set_field_by_name("status", Value::EnumNumber(1)); // ACTIVE
    reply.set_field_by_name("detail", Value::Message(detail));

    let mut trailers = HeaderMap::new();
    trailers.insert("x-admin-service", HeaderValue::from_static("ready"));

    build_grpc_response(
        HeaderMap::new(),
        vec![reply.encode_to_vec()],
        0,
        "",
        trailers,
    )
}
