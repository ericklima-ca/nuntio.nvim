use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::error::Error as StdError;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use prost::Message as _;
use prost_reflect::{DescriptorPool, MethodDescriptor, ServiceDescriptor};
use prost_types::{FileDescriptorProto, FileDescriptorSet};
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::time::Instant;
use tokio_stream::wrappers::ReceiverStream;
use tonic::metadata::{
    AsciiMetadataKey, AsciiMetadataValue, BinaryMetadataKey, BinaryMetadataValue,
};
use tonic::transport::Channel;
use tonic::{Code, Request, Status};
use tonic_reflection::pb::v1 as refl_v1;
use tonic_reflection::pb::v1alpha as refl_v1alpha;

use crate::grpc::metadata::GrpcMetadataEntry;
use crate::protocol::{GrpcSecurity, GrpcTarget};
use crate::redact::{SecretScrubber, looks_like_credential, sanitize_grpc_message};
use crate::transport::{TransportError, TransportErrorKind};

const MAX_REFLECTION_FILES: usize = 512;

/// Well-known per-request correlation and tracing headers that do not represent authentication
/// or tenant scoping. Excluded from both reflection forwarding and the reflection cache key
/// unless their value looks like a credential or matches a tracked secret.
const EPHEMERAL_TRACING_KEYS: &[&str] = &[
    "x-request-id",
    "request-id",
    "x-correlation-id",
    "correlation-id",
    "x-trace-id",
    "traceparent",
    "tracestate",
    "b3",
    "x-b3-traceid",
    "x-b3-spanid",
    "x-b3-parentspanid",
    "x-b3-sampled",
    "x-b3-flags",
    "x-amzn-trace-id",
    "x-cloud-trace-context",
    "x-ot-span-context",
    "grpc-trace-bin",
];

/// Return the exact metadata subset forwarded on reflection RPCs and hashed into `AuthContextId`.
///
/// Keeping forwarding and cache-keying driven by the same function guarantees that custom
/// authentication or tenant-scoping headers (e.g., `x-tenant-id`, `x-custom-caller`, custom
/// `-bin` identity tokens) can never cause cross-context descriptor reuse.
fn reflection_context_metadata<'a>(
    metadata: &'a [GrpcMetadataEntry],
    scrubber: &SecretScrubber,
) -> Vec<&'a GrpcMetadataEntry> {
    metadata
        .iter()
        .filter(|entry| {
            if !EPHEMERAL_TRACING_KEYS.contains(&entry.key()) {
                return true;
            }
            match entry {
                GrpcMetadataEntry::Ascii { value, .. } => {
                    looks_like_credential(value) || scrubber.contains_secret(value)
                }
                GrpcMetadataEntry::Binary {
                    raw_bytes,
                    canonical_base64,
                    ..
                } => {
                    scrubber.contains_secret(canonical_base64)
                        || std::str::from_utf8(raw_bytes).ok().is_some_and(|s| {
                            looks_like_credential(s) || scrubber.contains_secret(s)
                        })
                }
            }
        })
        .collect()
}

pub const REFLECTION_REQUIRED_MESSAGE: &str = "gRPC server reflection is unavailable; enable reflection on the server or configure a local schema with # @proto or # @protoset.";
pub const STREAMING_UNSUPPORTED_MESSAGE: &str =
    "Client-streaming and bidirectional-streaming gRPC methods are not supported yet.";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct AuthContextId([u8; 32]);

impl fmt::Debug for AuthContextId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AuthContextId(<opaque>)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    authority: String,
    security: GrpcSecurity,
    auth_context: AuthContextId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReflectionVersion {
    V1,
    V1Alpha,
}

#[derive(Default)]
struct CachedPool {
    files_by_name: BTreeMap<String, FileDescriptorProto>,
    pool: DescriptorPool,
    protocol_version: Option<ReflectionVersion>,
}

/// Process-local, in-memory gRPC descriptor cache keyed by normalized authority,
/// transport security, and an opaque keyed hash of authentication-relevant metadata.
///
/// Never stores raw credentials in cache keys and never holds a global lock across
/// network I/O.
#[derive(Clone)]
pub struct ReflectionCache {
    salt: [u8; 32],
    entries: Arc<StdMutex<HashMap<CacheKey, Arc<AsyncMutex<CachedPool>>>>>,
}

impl fmt::Debug for ReflectionCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.entries.lock().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("ReflectionCache")
            .field("cached_contexts", &count)
            .finish()
    }
}

impl Default for ReflectionCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ReflectionCache {
    pub fn new() -> Self {
        let mut salt = [0u8; 32];
        rand::rng().fill_bytes(&mut salt);
        Self {
            salt,
            entries: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    fn compute_auth_context(
        &self,
        metadata: &[GrpcMetadataEntry],
        scrubber: &SecretScrubber,
    ) -> AuthContextId {
        let context_entries = reflection_context_metadata(metadata, scrubber);
        let mut auth_entries: Vec<(&str, bool, &[u8])> = Vec::with_capacity(context_entries.len());
        for entry in context_entries {
            let bytes = match entry {
                GrpcMetadataEntry::Ascii { value, .. } => value.as_bytes(),
                GrpcMetadataEntry::Binary { raw_bytes, .. } => raw_bytes.as_slice(),
            };
            auth_entries.push((entry.key(), entry.is_binary(), bytes));
        }
        auth_entries.sort_unstable();

        let mut hasher = Sha256::new();
        hasher.update(self.salt);
        hasher.update((auth_entries.len() as u64).to_le_bytes());
        for (k, is_binary, v) in auth_entries {
            hasher.update((k.len() as u64).to_le_bytes());
            hasher.update(k.as_bytes());
            hasher.update([u8::from(is_binary), 0u8]);
            hasher.update((v.len() as u64).to_le_bytes());
            hasher.update(v);
        }
        let digest: [u8; 32] = hasher.finalize().into();
        AuthContextId(digest)
    }

    fn entry_lock(
        &self,
        target: &GrpcTarget,
        metadata: &[GrpcMetadataEntry],
        scrubber: &SecretScrubber,
    ) -> Arc<AsyncMutex<CachedPool>> {
        let key = CacheKey {
            authority: target.authority.clone(),
            security: target.security,
            auth_context: self.compute_auth_context(metadata, scrubber),
        };
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(key)
            .or_insert_with(|| Arc::new(AsyncMutex::new(CachedPool::default())))
            .clone()
    }

    /// Resolve the requested service and unary method descriptor, reusing cached descriptors
    /// when available and incrementally extending the pool via server reflection otherwise.
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_unary_method(
        &self,
        channel: Channel,
        target: &GrpcTarget,
        metadata: &[GrpcMetadataEntry],
        deadline: Instant,
        timeout_total: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
        scrubber: &SecretScrubber,
    ) -> Result<ResolvedMethod, TransportError> {
        let lock = self.entry_lock(target, metadata, scrubber);
        let mut cached = lock.lock().await;

        if let Some(svc) = cached.pool.get_service_by_name(&target.service) {
            return extract_unary_method(&cached.pool, svc, target);
        }

        let (fetched_files, used_version) = fetch_symbol_with_dependencies(
            channel,
            &target.service,
            &cached.files_by_name,
            cached.protocol_version,
            metadata,
            deadline,
            timeout_total,
            cancel_rx,
            scrubber,
        )
        .await?;

        merge_and_rebuild_pool(&mut cached, fetched_files, used_version, scrubber)?;

        let svc = cached
            .pool
            .get_service_by_name(&target.service)
            .ok_or_else(|| {
                TransportError::new(
                    TransportErrorKind::Reflection,
                    format!(
                        "gRPC service '{}' was not present in the reflected descriptors",
                        target.service
                    ),
                )
            })?;

        extract_unary_method(&cached.pool, svc, target)
    }

    /// Ensure all listed protobuf message symbols (e.g., `google.protobuf.Any` payloads)
    /// are present in the cached descriptor pool, fetching any missing ones via reflection.
    #[allow(clippy::too_many_arguments)]
    pub async fn ensure_message_symbols(
        &self,
        channel: Channel,
        target: &GrpcTarget,
        metadata: &[GrpcMetadataEntry],
        symbols: &[String],
        deadline: Instant,
        timeout_total: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
        scrubber: &SecretScrubber,
    ) -> Result<DescriptorPool, TransportError> {
        let lock = self.entry_lock(target, metadata, scrubber);
        let mut cached = lock.lock().await;

        let missing: Vec<String> = symbols
            .iter()
            .filter(|sym| cached.pool.get_message_by_name(sym).is_none())
            .cloned()
            .collect();

        if missing.is_empty() {
            return Ok(cached.pool.clone());
        }

        for sym in missing {
            if cached.pool.get_message_by_name(&sym).is_some() {
                continue;
            }
            let safe_sym = sanitize_grpc_message(&sym, Some(scrubber));
            let (fetched_files, used_version) = fetch_symbol_with_dependencies(
                channel.clone(),
                &sym,
                &cached.files_by_name,
                cached.protocol_version,
                metadata,
                deadline,
                timeout_total,
                cancel_rx,
                scrubber,
            )
            .await
            .map_err(|err| {
                if err.kind == TransportErrorKind::Reflection {
                    TransportError::new(
                        TransportErrorKind::Reflection,
                        format!(
                            "unable to resolve descriptor for google.protobuf.Any type '{safe_sym}': {}",
                            err.message
                        ),
                    )
                } else {
                    err
                }
            })?;
            merge_and_rebuild_pool(&mut cached, fetched_files, used_version, scrubber)?;
        }

        Ok(cached.pool.clone())
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedMethod {
    pub pool: DescriptorPool,
    pub service: ServiceDescriptor,
    pub method: MethodDescriptor,
}

fn extract_unary_method(
    pool: &DescriptorPool,
    service: ServiceDescriptor,
    target: &GrpcTarget,
) -> Result<ResolvedMethod, TransportError> {
    let method = service
        .methods()
        .find(|m| m.name() == target.method)
        .ok_or_else(|| {
            TransportError::new(
                TransportErrorKind::Reflection,
                format!(
                    "gRPC method '{}' not found on service '{}'",
                    target.method, target.service
                ),
            )
        })?;

    if method.is_client_streaming() {
        return Err(TransportError::new(
            TransportErrorKind::UnsupportedFeature,
            STREAMING_UNSUPPORTED_MESSAGE,
        ));
    }

    Ok(ResolvedMethod {
        pool: pool.clone(),
        service,
        method,
    })
}

fn merge_and_rebuild_pool(
    cached: &mut CachedPool,
    new_files: BTreeMap<String, FileDescriptorProto>,
    used_version: ReflectionVersion,
    scrubber: &SecretScrubber,
) -> Result<(), TransportError> {
    let mut candidate_files = cached.files_by_name.clone();
    for (name, proto) in new_files {
        candidate_files.entry(name).or_insert(proto);
    }

    let fds = FileDescriptorSet {
        file: candidate_files.values().cloned().collect(),
    };
    let pool = DescriptorPool::from_file_descriptor_set(fds).map_err(|err| {
        let safe_err = sanitize_grpc_message(&err.to_string(), Some(scrubber));
        TransportError::new(
            TransportErrorKind::Reflection,
            format!("reflected protobuf descriptors are malformed or inconsistent: {safe_err}"),
        )
    })?;

    cached.files_by_name = candidate_files;
    cached.pool = pool;
    cached.protocol_version = Some(used_version);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn fetch_symbol_with_dependencies(
    channel: Channel,
    symbol: &str,
    already_cached: &BTreeMap<String, FileDescriptorProto>,
    preferred_version: Option<ReflectionVersion>,
    metadata: &[GrpcMetadataEntry],
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    scrubber: &SecretScrubber,
) -> Result<(BTreeMap<String, FileDescriptorProto>, ReflectionVersion), TransportError> {
    match preferred_version {
        Some(ReflectionVersion::V1Alpha) => {
            let files = fetch_via_v1alpha(
                channel,
                symbol,
                already_cached,
                metadata,
                deadline,
                timeout_total,
                cancel_rx,
                scrubber,
            )
            .await
            .map_err(|err| match err {
                ReflectionFetchError::Unimplemented => {
                    TransportError::new(TransportErrorKind::Reflection, REFLECTION_REQUIRED_MESSAGE)
                }
                ReflectionFetchError::Fatal(te) => te,
            })?;
            Ok((files, ReflectionVersion::V1Alpha))
        }
        Some(ReflectionVersion::V1) | None => {
            match fetch_via_v1(
                channel.clone(),
                symbol,
                already_cached,
                metadata,
                deadline,
                timeout_total,
                cancel_rx,
                scrubber,
            )
            .await
            {
                Ok(files) => Ok((files, ReflectionVersion::V1)),
                Err(ReflectionFetchError::Unimplemented) => {
                    // Narrow fallback to v1alpha ONLY when v1 is genuinely unimplemented.
                    let files = fetch_via_v1alpha(
                        channel,
                        symbol,
                        already_cached,
                        metadata,
                        deadline,
                        timeout_total,
                        cancel_rx,
                        scrubber,
                    )
                    .await
                    .map_err(|err| match err {
                        ReflectionFetchError::Unimplemented => TransportError::new(
                            TransportErrorKind::Reflection,
                            REFLECTION_REQUIRED_MESSAGE,
                        ),
                        ReflectionFetchError::Fatal(te) => te,
                    })?;
                    Ok((files, ReflectionVersion::V1Alpha))
                }
                Err(ReflectionFetchError::Fatal(te)) => Err(te),
            }
        }
    }
}

enum ReflectionFetchError {
    Unimplemented,
    Fatal(TransportError),
}

fn attach_reflection_metadata<T>(
    req: &mut Request<T>,
    metadata: &[GrpcMetadataEntry],
    scrubber: &SecretScrubber,
    remaining: Duration,
) -> Result<(), TransportError> {
    req.set_timeout(remaining);
    let map = req.metadata_mut();
    for entry in reflection_context_metadata(metadata, scrubber) {
        match entry {
            GrpcMetadataEntry::Ascii { key, value } => {
                let k = AsciiMetadataKey::from_bytes(key.as_bytes()).map_err(|_| {
                    TransportError::new(
                        TransportErrorKind::InvalidInput,
                        format!("invalid ASCII metadata key '{key}'"),
                    )
                })?;
                let v = AsciiMetadataValue::try_from(value.as_str()).map_err(|_| {
                    TransportError::new(
                        TransportErrorKind::InvalidInput,
                        format!("invalid ASCII metadata value for '{key}'"),
                    )
                })?;
                map.append(k, v);
            }
            GrpcMetadataEntry::Binary { key, raw_bytes, .. } => {
                let k = BinaryMetadataKey::from_bytes(key.as_bytes()).map_err(|_| {
                    TransportError::new(
                        TransportErrorKind::InvalidInput,
                        format!("invalid binary metadata key '{key}'"),
                    )
                })?;
                let v = BinaryMetadataValue::from_bytes(raw_bytes);
                map.append_bin(k, v);
            }
        }
    }
    Ok(())
}

fn remaining_or_timeout(
    deadline: Instant,
    timeout_total: Duration,
) -> Result<Duration, TransportError> {
    match deadline.checked_duration_since(Instant::now()) {
        Some(rem) if !rem.is_zero() => Ok(rem),
        _ => Err(TransportError::new(
            TransportErrorKind::Timeout,
            format!(
                "gRPC reflection timed out after {}ms",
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

fn classify_reflection_status(
    status: Status,
    symbol: &str,
    scrubber: &SecretScrubber,
) -> ReflectionFetchError {
    if let Some(te) = classify_status_transport_source(&status, scrubber) {
        return ReflectionFetchError::Fatal(te);
    }
    let safe_symbol = sanitize_grpc_message(symbol, Some(scrubber));
    match status.code() {
        Code::Unimplemented => ReflectionFetchError::Unimplemented,
        Code::NotFound => ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Reflection,
            format!("symbol '{safe_symbol}' not found via gRPC server reflection"),
        )),
        Code::Unauthenticated | Code::PermissionDenied => {
            let sanitized = sanitize_grpc_message(status.message(), Some(scrubber));
            let detail = if sanitized.is_empty() {
                format!(
                    "gRPC server reflection rejected credentials ({})",
                    tonic_code_name(status.code())
                )
            } else {
                format!(
                    "gRPC server reflection rejected credentials ({}): {sanitized}",
                    tonic_code_name(status.code())
                )
            };
            ReflectionFetchError::Fatal(TransportError::new(TransportErrorKind::Reflection, detail))
        }
        code => {
            let sanitized = sanitize_grpc_message(status.message(), Some(scrubber));
            let detail = if sanitized.is_empty() {
                format!("gRPC server reflection failed ({})", tonic_code_name(code))
            } else {
                format!(
                    "gRPC server reflection failed ({}): {sanitized}",
                    tonic_code_name(code)
                )
            };
            ReflectionFetchError::Fatal(TransportError::new(TransportErrorKind::Reflection, detail))
        }
    }
}

fn tonic_code_name(code: Code) -> &'static str {
    crate::protocol::GrpcCode::from_i32(code as i32)
        .map(crate::protocol::GrpcCode::canonical_name)
        .unwrap_or("UNKNOWN")
}

/// Inspect a `tonic::Status`'s underlying error source chain for genuine transport/TLS/HTTP2
/// failures so transport faults are not misclassified as application-level reflection statuses.
pub(crate) fn classify_status_transport_source(
    status: &Status,
    scrubber: &SecretScrubber,
) -> Option<TransportError> {
    let mut cur: Option<&(dyn StdError + 'static)> = status.source();
    while let Some(err) = cur {
        let raw_text = err.to_string();
        let lower = raw_text.to_ascii_lowercase();
        let safe_text = sanitize_grpc_message(&raw_text, Some(scrubber));
        if lower.contains("certificate")
            || lower.contains("tls")
            || lower.contains("handshake")
            || lower.contains("invalid dns name")
            || lower.contains("unknown issuer")
        {
            return Some(TransportError::new(
                TransportErrorKind::Tls,
                format!("gRPC TLS error: {safe_text}"),
            ));
        }
        if err.is::<std::io::Error>()
            || lower.contains("connection refused")
            || lower.contains("dns error")
            || lower.contains("tcp connect error")
        {
            return Some(TransportError::new(
                TransportErrorKind::Connection,
                format!("gRPC connection error: {safe_text}"),
            ));
        }
        if lower.contains("h2 protocol error") || lower.contains("protocol error") {
            return Some(TransportError::new(
                TransportErrorKind::Protocol,
                format!("gRPC HTTP/2 protocol error: {safe_text}"),
            ));
        }
        if lower.contains("broken pipe")
            || lower.contains("connection reset")
            || lower.contains("unexpected eof")
            || lower.contains("incomplete")
        {
            return Some(TransportError::new(
                TransportErrorKind::IncompleteTransfer,
                format!("gRPC transfer interrupted: {safe_text}"),
            ));
        }
        cur = err.source();
    }
    None
}

fn decode_descriptor_batch(
    raw_protos: &[Vec<u8>],
    already_cached: &BTreeMap<String, FileDescriptorProto>,
    collected: &mut BTreeMap<String, FileDescriptorProto>,
    pending_deps: &mut VecDeque<String>,
    queued_deps: &mut BTreeSet<String>,
    scrubber: &SecretScrubber,
) -> Result<(), TransportError> {
    for raw in raw_protos {
        let proto = FileDescriptorProto::decode(raw.as_slice()).map_err(|err| {
            let safe_err = sanitize_grpc_message(&err.to_string(), Some(scrubber));
            TransportError::new(
                TransportErrorKind::Reflection,
                format!("failed to decode reflected FileDescriptorProto: {safe_err}"),
            )
        })?;
        let name = proto.name().to_string();
        if name.is_empty() {
            return Err(TransportError::new(
                TransportErrorKind::Reflection,
                "reflected FileDescriptorProto is missing a file name",
            ));
        }
        for dep in &proto.dependency {
            if !already_cached.contains_key(dep)
                && !collected.contains_key(dep)
                && queued_deps.insert(dep.clone())
            {
                pending_deps.push_back(dep.clone());
            }
        }
        collected.entry(name).or_insert(proto);
        if already_cached.len() + collected.len() > MAX_REFLECTION_FILES {
            return Err(TransportError::new(
                TransportErrorKind::Reflection,
                format!(
                    "reflected descriptor graph exceeded limit of {MAX_REFLECTION_FILES} files"
                ),
            ));
        }
    }
    Ok(())
}

fn try_builtin_wkt_file(filename: &str) -> Option<FileDescriptorProto> {
    if !filename.starts_with("google/protobuf/") {
        return None;
    }
    DescriptorPool::global()
        .get_file_by_name(filename)
        .map(|f| f.file_descriptor_proto().clone())
}

#[allow(clippy::too_many_arguments)]
async fn fetch_via_v1(
    channel: Channel,
    symbol: &str,
    already_cached: &BTreeMap<String, FileDescriptorProto>,
    metadata: &[GrpcMetadataEntry],
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    scrubber: &SecretScrubber,
) -> Result<BTreeMap<String, FileDescriptorProto>, ReflectionFetchError> {
    if *cancel_rx.borrow() {
        return Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Cancelled,
            "request cancelled",
        )));
    }
    let remaining =
        remaining_or_timeout(deadline, timeout_total).map_err(ReflectionFetchError::Fatal)?;

    let (tx, rx) = mpsc::channel::<refl_v1::ServerReflectionRequest>(8);
    let mut req = Request::new(ReceiverStream::new(rx));
    attach_reflection_metadata(&mut req, metadata, scrubber, remaining)
        .map_err(ReflectionFetchError::Fatal)?;

    // Send initial file_containing_symbol request before awaiting the response stream
    // so servers that wait for the first message before emitting headers never deadlock.
    tx.send(refl_v1::ServerReflectionRequest {
        host: String::new(),
        message_request: Some(
            refl_v1::server_reflection_request::MessageRequest::FileContainingSymbol(
                symbol.to_string(),
            ),
        ),
    })
    .await
    .map_err(|_| {
        ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Reflection,
            "reflection request channel closed unexpectedly",
        ))
    })?;

    let mut client = refl_v1::server_reflection_client::ServerReflectionClient::new(channel);
    let open_fut = client.server_reflection_info(req);
    tokio::pin!(open_fut);

    let mut stream = tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => {
            return Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            )));
        }
        _ = tokio::time::sleep_until(deadline) => {
            return Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Timeout,
                format!("gRPC reflection timed out after {}ms", timeout_total.as_millis()),
            )));
        }
        res = &mut open_fut => {
            res.map_err(|st| classify_reflection_status(st, symbol, scrubber))?.into_inner()
        }
    };

    let mut collected: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut pending_deps: VecDeque<String> = VecDeque::new();
    let mut queued_deps: BTreeSet<String> = BTreeSet::new();

    // Read response for initial symbol lookup
    let first_msg = next_reflection_msg_v1(
        &mut stream,
        deadline,
        timeout_total,
        cancel_rx,
        symbol,
        scrubber,
    )
    .await?;
    handle_v1_response(
        first_msg,
        symbol,
        false,
        already_cached,
        &mut collected,
        &mut pending_deps,
        &mut queued_deps,
        scrubber,
    )?;

    // Recursively fetch missing transitive dependencies on the SAME reflection stream
    while let Some(dep_name) = pending_deps.pop_front() {
        if already_cached.contains_key(&dep_name) || collected.contains_key(&dep_name) {
            continue;
        }
        tx.send(refl_v1::ServerReflectionRequest {
            host: String::new(),
            message_request: Some(
                refl_v1::server_reflection_request::MessageRequest::FileByFilename(
                    dep_name.clone(),
                ),
            ),
        })
        .await
        .map_err(|_| {
            ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Reflection,
                "reflection request stream closed while fetching dependencies",
            ))
        })?;

        let dep_msg = next_reflection_msg_v1(
            &mut stream,
            deadline,
            timeout_total,
            cancel_rx,
            &dep_name,
            scrubber,
        )
        .await?;

        handle_v1_response(
            dep_msg,
            &dep_name,
            true,
            already_cached,
            &mut collected,
            &mut pending_deps,
            &mut queued_deps,
            scrubber,
        )?;
    }

    drop(tx);
    Ok(collected)
}

async fn next_reflection_msg_v1(
    stream: &mut tonic::codec::Streaming<refl_v1::ServerReflectionResponse>,
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    symbol: &str,
    scrubber: &SecretScrubber,
) -> Result<refl_v1::ServerReflectionResponse, ReflectionFetchError> {
    let msg_fut = stream.message();
    tokio::pin!(msg_fut);
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Cancelled,
            "request cancelled",
        ))),
        _ = tokio::time::sleep_until(deadline) => Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Timeout,
            format!("gRPC reflection timed out after {}ms", timeout_total.as_millis()),
        ))),
        res = &mut msg_fut => match res {
            Ok(Some(msg)) => Ok(msg),
            Ok(None) => {
                let safe_symbol = sanitize_grpc_message(symbol, Some(scrubber));
                Err(ReflectionFetchError::Fatal(TransportError::new(
                    TransportErrorKind::Reflection,
                    format!("gRPC server reflection stream closed before resolving '{safe_symbol}'"),
                )))
            }
            Err(st) => Err(classify_reflection_status(st, symbol, scrubber)),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_v1_response(
    resp: refl_v1::ServerReflectionResponse,
    target_name: &str,
    is_dependency: bool,
    already_cached: &BTreeMap<String, FileDescriptorProto>,
    collected: &mut BTreeMap<String, FileDescriptorProto>,
    pending_deps: &mut VecDeque<String>,
    queued_deps: &mut BTreeSet<String>,
    scrubber: &SecretScrubber,
) -> Result<(), ReflectionFetchError> {
    let safe_target = sanitize_grpc_message(target_name, Some(scrubber));
    match resp.message_response {
        Some(refl_v1::server_reflection_response::MessageResponse::FileDescriptorResponse(fd)) => {
            decode_descriptor_batch(
                &fd.file_descriptor_proto,
                already_cached,
                collected,
                pending_deps,
                queued_deps,
                scrubber,
            )
            .map_err(ReflectionFetchError::Fatal)?;
            Ok(())
        }
        Some(refl_v1::server_reflection_response::MessageResponse::ErrorResponse(err)) => {
            if err.error_code == Code::Unimplemented as i32 && !is_dependency {
                return Err(ReflectionFetchError::Unimplemented);
            }
            if is_dependency
                && err.error_code == Code::NotFound as i32
                && let Some(wkt) = try_builtin_wkt_file(target_name)
            {
                for dep in &wkt.dependency {
                    if !already_cached.contains_key(dep)
                        && !collected.contains_key(dep)
                        && queued_deps.insert(dep.clone())
                    {
                        pending_deps.push_back(dep.clone());
                    }
                }
                collected.entry(target_name.to_string()).or_insert(wkt);
                return Ok(());
            }
            let sanitized = sanitize_grpc_message(&err.error_message, Some(scrubber));
            let detail = if err.error_code == Code::NotFound as i32 {
                if is_dependency {
                    format!("missing protobuf dependency '{safe_target}' during server reflection")
                } else {
                    format!("symbol '{safe_target}' not found via gRPC server reflection")
                }
            } else if sanitized.is_empty() {
                format!(
                    "gRPC server reflection returned error code {} for '{safe_target}'",
                    err.error_code
                )
            } else {
                format!(
                    "gRPC server reflection error for '{safe_target}' (code {}): {sanitized}",
                    err.error_code
                )
            };
            Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Reflection,
                detail,
            )))
        }
        _ => Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Reflection,
            format!("unexpected response payload from gRPC server reflection for '{safe_target}'"),
        ))),
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_via_v1alpha(
    channel: Channel,
    symbol: &str,
    already_cached: &BTreeMap<String, FileDescriptorProto>,
    metadata: &[GrpcMetadataEntry],
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    scrubber: &SecretScrubber,
) -> Result<BTreeMap<String, FileDescriptorProto>, ReflectionFetchError> {
    if *cancel_rx.borrow() {
        return Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Cancelled,
            "request cancelled",
        )));
    }
    let remaining =
        remaining_or_timeout(deadline, timeout_total).map_err(ReflectionFetchError::Fatal)?;

    let (tx, rx) = mpsc::channel::<refl_v1alpha::ServerReflectionRequest>(8);
    let mut req = Request::new(ReceiverStream::new(rx));
    attach_reflection_metadata(&mut req, metadata, scrubber, remaining)
        .map_err(ReflectionFetchError::Fatal)?;

    tx.send(refl_v1alpha::ServerReflectionRequest {
        host: String::new(),
        message_request: Some(
            refl_v1alpha::server_reflection_request::MessageRequest::FileContainingSymbol(
                symbol.to_string(),
            ),
        ),
    })
    .await
    .map_err(|_| {
        ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Reflection,
            "reflection v1alpha request channel closed unexpectedly",
        ))
    })?;

    let mut client = refl_v1alpha::server_reflection_client::ServerReflectionClient::new(channel);
    let open_fut = client.server_reflection_info(req);
    tokio::pin!(open_fut);

    let mut stream = tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => {
            return Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            )));
        }
        _ = tokio::time::sleep_until(deadline) => {
            return Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Timeout,
                format!("gRPC reflection timed out after {}ms", timeout_total.as_millis()),
            )));
        }
        res = &mut open_fut => {
            res.map_err(|st| classify_reflection_status(st, symbol, scrubber))?.into_inner()
        }
    };

    let mut collected: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut pending_deps: VecDeque<String> = VecDeque::new();
    let mut queued_deps: BTreeSet<String> = BTreeSet::new();

    let first_msg = next_reflection_msg_v1alpha(
        &mut stream,
        deadline,
        timeout_total,
        cancel_rx,
        symbol,
        scrubber,
    )
    .await?;
    handle_v1alpha_response(
        first_msg,
        symbol,
        false,
        already_cached,
        &mut collected,
        &mut pending_deps,
        &mut queued_deps,
        scrubber,
    )?;

    while let Some(dep_name) = pending_deps.pop_front() {
        if already_cached.contains_key(&dep_name) || collected.contains_key(&dep_name) {
            continue;
        }
        tx.send(refl_v1alpha::ServerReflectionRequest {
            host: String::new(),
            message_request: Some(
                refl_v1alpha::server_reflection_request::MessageRequest::FileByFilename(
                    dep_name.clone(),
                ),
            ),
        })
        .await
        .map_err(|_| {
            ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Reflection,
                "reflection v1alpha stream closed while fetching dependencies",
            ))
        })?;

        let dep_msg = next_reflection_msg_v1alpha(
            &mut stream,
            deadline,
            timeout_total,
            cancel_rx,
            &dep_name,
            scrubber,
        )
        .await?;

        handle_v1alpha_response(
            dep_msg,
            &dep_name,
            true,
            already_cached,
            &mut collected,
            &mut pending_deps,
            &mut queued_deps,
            scrubber,
        )?;
    }

    drop(tx);
    Ok(collected)
}

async fn next_reflection_msg_v1alpha(
    stream: &mut tonic::codec::Streaming<refl_v1alpha::ServerReflectionResponse>,
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    symbol: &str,
    scrubber: &SecretScrubber,
) -> Result<refl_v1alpha::ServerReflectionResponse, ReflectionFetchError> {
    let msg_fut = stream.message();
    tokio::pin!(msg_fut);
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Cancelled,
            "request cancelled",
        ))),
        _ = tokio::time::sleep_until(deadline) => Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Timeout,
            format!("gRPC reflection timed out after {}ms", timeout_total.as_millis()),
        ))),
        res = &mut msg_fut => match res {
            Ok(Some(msg)) => Ok(msg),
            Ok(None) => {
                let safe_symbol = sanitize_grpc_message(symbol, Some(scrubber));
                Err(ReflectionFetchError::Fatal(TransportError::new(
                    TransportErrorKind::Reflection,
                    format!("gRPC server reflection stream closed before resolving '{safe_symbol}'"),
                )))
            }
            Err(st) => Err(classify_reflection_status(st, symbol, scrubber)),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_v1alpha_response(
    resp: refl_v1alpha::ServerReflectionResponse,
    target_name: &str,
    is_dependency: bool,
    already_cached: &BTreeMap<String, FileDescriptorProto>,
    collected: &mut BTreeMap<String, FileDescriptorProto>,
    pending_deps: &mut VecDeque<String>,
    queued_deps: &mut BTreeSet<String>,
    scrubber: &SecretScrubber,
) -> Result<(), ReflectionFetchError> {
    let safe_target = sanitize_grpc_message(target_name, Some(scrubber));
    match resp.message_response {
        Some(
            refl_v1alpha::server_reflection_response::MessageResponse::FileDescriptorResponse(fd),
        ) => {
            decode_descriptor_batch(
                &fd.file_descriptor_proto,
                already_cached,
                collected,
                pending_deps,
                queued_deps,
                scrubber,
            )
            .map_err(ReflectionFetchError::Fatal)?;
            Ok(())
        }
        Some(refl_v1alpha::server_reflection_response::MessageResponse::ErrorResponse(err)) => {
            if err.error_code == Code::Unimplemented as i32 && !is_dependency {
                return Err(ReflectionFetchError::Unimplemented);
            }
            if is_dependency
                && err.error_code == Code::NotFound as i32
                && let Some(wkt) = try_builtin_wkt_file(target_name)
            {
                for dep in &wkt.dependency {
                    if !already_cached.contains_key(dep)
                        && !collected.contains_key(dep)
                        && queued_deps.insert(dep.clone())
                    {
                        pending_deps.push_back(dep.clone());
                    }
                }
                collected.entry(target_name.to_string()).or_insert(wkt);
                return Ok(());
            }
            let sanitized = sanitize_grpc_message(&err.error_message, Some(scrubber));
            let detail = if err.error_code == Code::NotFound as i32 {
                if is_dependency {
                    format!("missing protobuf dependency '{safe_target}' during server reflection")
                } else {
                    format!("symbol '{safe_target}' not found via gRPC server reflection")
                }
            } else if sanitized.is_empty() {
                format!(
                    "gRPC server reflection returned error code {} for '{safe_target}'",
                    err.error_code
                )
            } else {
                format!(
                    "gRPC server reflection error for '{safe_target}' (code {}): {sanitized}",
                    err.error_code
                )
            };
            Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Reflection,
                detail,
            )))
        }
        _ => Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Reflection,
            format!("unexpected response payload from gRPC server reflection for '{safe_target}'"),
        ))),
    }
}

/// Internal server reflection services excluded from default `list_services` discovery
/// unless explicitly targeted.
fn is_internal_reflection_service(name: &str) -> bool {
    matches!(
        name,
        "grpc.reflection.v1.ServerReflection" | "grpc.reflection.v1alpha.ServerReflection"
    )
}

/// Discover services and build a `DescriptorPool` via gRPC server reflection (`v1` with
/// narrow `Unimplemented`-only fallback to `v1alpha`).
///
/// When `service_filter` is `None`, queries `list_services` first and then fetches file
/// descriptors + transitive dependencies for every non-reflection service on the same stream.
/// When `service_filter` is `Some(svc)`, fetches descriptors for that service directly.
#[allow(clippy::too_many_arguments)]
pub async fn introspect_via_reflection(
    channel: Channel,
    service_filter: Option<&str>,
    metadata: &[GrpcMetadataEntry],
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    scrubber: &SecretScrubber,
) -> Result<(DescriptorPool, Vec<String>), TransportError> {
    let (files, services) = match introspect_via_v1(
        channel.clone(),
        service_filter,
        metadata,
        deadline,
        timeout_total,
        cancel_rx,
        scrubber,
    )
    .await
    {
        Ok(res) => res,
        Err(ReflectionFetchError::Unimplemented) => introspect_via_v1alpha(
            channel,
            service_filter,
            metadata,
            deadline,
            timeout_total,
            cancel_rx,
            scrubber,
        )
        .await
        .map_err(|err| match err {
            ReflectionFetchError::Unimplemented => {
                TransportError::new(TransportErrorKind::Reflection, REFLECTION_REQUIRED_MESSAGE)
            }
            ReflectionFetchError::Fatal(te) => te,
        })?,
        Err(ReflectionFetchError::Fatal(te)) => return Err(te),
    };

    let fds = FileDescriptorSet {
        file: files.into_values().collect(),
    };
    let mut pool = DescriptorPool::new();
    pool.add_file_descriptor_set(fds).map_err(|err| {
        let safe_err = sanitize_grpc_message(&err.to_string(), Some(scrubber));
        TransportError::new(
            TransportErrorKind::Reflection,
            format!("failed to build protobuf descriptor pool from reflection: {safe_err}"),
        )
    })?;
    Ok((pool, services))
}

#[allow(clippy::too_many_arguments)]
async fn introspect_via_v1(
    channel: Channel,
    service_filter: Option<&str>,
    metadata: &[GrpcMetadataEntry],
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    scrubber: &SecretScrubber,
) -> Result<(BTreeMap<String, FileDescriptorProto>, Vec<String>), ReflectionFetchError> {
    if *cancel_rx.borrow() {
        return Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Cancelled,
            "request cancelled",
        )));
    }
    let remaining =
        remaining_or_timeout(deadline, timeout_total).map_err(ReflectionFetchError::Fatal)?;

    let (tx, rx) = mpsc::channel::<refl_v1::ServerReflectionRequest>(8);
    let mut req = Request::new(ReceiverStream::new(rx));
    attach_reflection_metadata(&mut req, metadata, scrubber, remaining)
        .map_err(ReflectionFetchError::Fatal)?;

    let initial_req = match service_filter {
        Some(svc) => refl_v1::ServerReflectionRequest {
            host: String::new(),
            message_request: Some(
                refl_v1::server_reflection_request::MessageRequest::FileContainingSymbol(
                    svc.to_string(),
                ),
            ),
        },
        None => refl_v1::ServerReflectionRequest {
            host: String::new(),
            message_request: Some(
                refl_v1::server_reflection_request::MessageRequest::ListServices(String::new()),
            ),
        },
    };
    tx.send(initial_req).await.map_err(|_| {
        ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Reflection,
            "reflection request channel closed unexpectedly",
        ))
    })?;

    let mut client = refl_v1::server_reflection_client::ServerReflectionClient::new(channel);
    let open_fut = client.server_reflection_info(req);
    tokio::pin!(open_fut);

    let mut stream = tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => {
            return Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            )));
        }
        _ = tokio::time::sleep_until(deadline) => {
            return Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Timeout,
                format!("gRPC reflection timed out after {}ms", timeout_total.as_millis()),
            )));
        }
        res = &mut open_fut => {
            res.map_err(|st| classify_reflection_status(st, service_filter.unwrap_or("list_services"), scrubber))?.into_inner()
        }
    };

    let empty_cache: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut collected: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut pending_deps: VecDeque<String> = VecDeque::new();
    let mut queued_deps: BTreeSet<String> = BTreeSet::new();

    let services: Vec<String> = if let Some(svc) = service_filter {
        let first_msg = next_reflection_msg_v1(
            &mut stream,
            deadline,
            timeout_total,
            cancel_rx,
            svc,
            scrubber,
        )
        .await?;
        handle_v1_response(
            first_msg,
            svc,
            false,
            &empty_cache,
            &mut collected,
            &mut pending_deps,
            &mut queued_deps,
            scrubber,
        )?;
        vec![svc.to_string()]
    } else {
        let list_msg = next_reflection_msg_v1(
            &mut stream,
            deadline,
            timeout_total,
            cancel_rx,
            "list_services",
            scrubber,
        )
        .await?;
        let discovered: Vec<String> = match list_msg.message_response {
            Some(refl_v1::server_reflection_response::MessageResponse::ListServicesResponse(
                resp,
            )) => resp
                .service
                .into_iter()
                .map(|s| s.name)
                .filter(|n| !n.is_empty() && !is_internal_reflection_service(n))
                .collect(),
            Some(refl_v1::server_reflection_response::MessageResponse::ErrorResponse(err)) => {
                if err.error_code == Code::Unimplemented as i32 {
                    return Err(ReflectionFetchError::Unimplemented);
                }
                let safe = sanitize_grpc_message(&err.error_message, Some(scrubber));
                return Err(ReflectionFetchError::Fatal(TransportError::new(
                    TransportErrorKind::Reflection,
                    format!(
                        "gRPC reflection list_services failed (code {}): {safe}",
                        err.error_code
                    ),
                )));
            }
            _ => {
                return Err(ReflectionFetchError::Fatal(TransportError::new(
                    TransportErrorKind::Reflection,
                    "unexpected response payload from gRPC reflection list_services",
                )));
            }
        };

        for svc in &discovered {
            tx.send(refl_v1::ServerReflectionRequest {
                host: String::new(),
                message_request: Some(
                    refl_v1::server_reflection_request::MessageRequest::FileContainingSymbol(
                        svc.clone(),
                    ),
                ),
            })
            .await
            .map_err(|_| {
                ReflectionFetchError::Fatal(TransportError::new(
                    TransportErrorKind::Reflection,
                    "reflection stream closed while fetching service descriptors",
                ))
            })?;
            let svc_msg = next_reflection_msg_v1(
                &mut stream,
                deadline,
                timeout_total,
                cancel_rx,
                svc,
                scrubber,
            )
            .await?;
            handle_v1_response(
                svc_msg,
                svc,
                false,
                &empty_cache,
                &mut collected,
                &mut pending_deps,
                &mut queued_deps,
                scrubber,
            )?;
        }
        discovered
    };

    while let Some(dep_name) = pending_deps.pop_front() {
        if collected.contains_key(&dep_name) {
            continue;
        }
        tx.send(refl_v1::ServerReflectionRequest {
            host: String::new(),
            message_request: Some(
                refl_v1::server_reflection_request::MessageRequest::FileByFilename(
                    dep_name.clone(),
                ),
            ),
        })
        .await
        .map_err(|_| {
            ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Reflection,
                "reflection stream closed while fetching dependencies",
            ))
        })?;
        let dep_msg = next_reflection_msg_v1(
            &mut stream,
            deadline,
            timeout_total,
            cancel_rx,
            &dep_name,
            scrubber,
        )
        .await?;
        handle_v1_response(
            dep_msg,
            &dep_name,
            true,
            &empty_cache,
            &mut collected,
            &mut pending_deps,
            &mut queued_deps,
            scrubber,
        )?;
    }

    drop(tx);
    Ok((collected, services))
}

#[allow(clippy::too_many_arguments)]
async fn introspect_via_v1alpha(
    channel: Channel,
    service_filter: Option<&str>,
    metadata: &[GrpcMetadataEntry],
    deadline: Instant,
    timeout_total: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
    scrubber: &SecretScrubber,
) -> Result<(BTreeMap<String, FileDescriptorProto>, Vec<String>), ReflectionFetchError> {
    if *cancel_rx.borrow() {
        return Err(ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Cancelled,
            "request cancelled",
        )));
    }
    let remaining =
        remaining_or_timeout(deadline, timeout_total).map_err(ReflectionFetchError::Fatal)?;

    let (tx, rx) = mpsc::channel::<refl_v1alpha::ServerReflectionRequest>(8);
    let mut req = Request::new(ReceiverStream::new(rx));
    attach_reflection_metadata(&mut req, metadata, scrubber, remaining)
        .map_err(ReflectionFetchError::Fatal)?;

    let initial_req = match service_filter {
        Some(svc) => refl_v1alpha::ServerReflectionRequest {
            host: String::new(),
            message_request: Some(
                refl_v1alpha::server_reflection_request::MessageRequest::FileContainingSymbol(
                    svc.to_string(),
                ),
            ),
        },
        None => refl_v1alpha::ServerReflectionRequest {
            host: String::new(),
            message_request: Some(
                refl_v1alpha::server_reflection_request::MessageRequest::ListServices(String::new()),
            ),
        },
    };
    tx.send(initial_req).await.map_err(|_| {
        ReflectionFetchError::Fatal(TransportError::new(
            TransportErrorKind::Reflection,
            "reflection v1alpha request channel closed unexpectedly",
        ))
    })?;

    let mut client = refl_v1alpha::server_reflection_client::ServerReflectionClient::new(channel);
    let open_fut = client.server_reflection_info(req);
    tokio::pin!(open_fut);

    let mut stream = tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => {
            return Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            )));
        }
        _ = tokio::time::sleep_until(deadline) => {
            return Err(ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Timeout,
                format!("gRPC reflection timed out after {}ms", timeout_total.as_millis()),
            )));
        }
        res = &mut open_fut => {
            res.map_err(|st| classify_reflection_status(st, service_filter.unwrap_or("list_services"), scrubber))?.into_inner()
        }
    };

    let empty_cache: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut collected: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut pending_deps: VecDeque<String> = VecDeque::new();
    let mut queued_deps: BTreeSet<String> = BTreeSet::new();

    let services: Vec<String> = if let Some(svc) = service_filter {
        let first_msg = next_reflection_msg_v1alpha(
            &mut stream,
            deadline,
            timeout_total,
            cancel_rx,
            svc,
            scrubber,
        )
        .await?;
        handle_v1alpha_response(
            first_msg,
            svc,
            false,
            &empty_cache,
            &mut collected,
            &mut pending_deps,
            &mut queued_deps,
            scrubber,
        )?;
        vec![svc.to_string()]
    } else {
        let list_msg = next_reflection_msg_v1alpha(
            &mut stream,
            deadline,
            timeout_total,
            cancel_rx,
            "list_services",
            scrubber,
        )
        .await?;
        let discovered: Vec<String> = match list_msg.message_response {
            Some(
                refl_v1alpha::server_reflection_response::MessageResponse::ListServicesResponse(
                    resp,
                ),
            ) => resp
                .service
                .into_iter()
                .map(|s| s.name)
                .filter(|n| !n.is_empty() && !is_internal_reflection_service(n))
                .collect(),
            Some(refl_v1alpha::server_reflection_response::MessageResponse::ErrorResponse(err)) => {
                if err.error_code == Code::Unimplemented as i32 {
                    return Err(ReflectionFetchError::Unimplemented);
                }
                let safe = sanitize_grpc_message(&err.error_message, Some(scrubber));
                return Err(ReflectionFetchError::Fatal(TransportError::new(
                    TransportErrorKind::Reflection,
                    format!(
                        "gRPC reflection v1alpha list_services failed (code {}): {safe}",
                        err.error_code
                    ),
                )));
            }
            _ => {
                return Err(ReflectionFetchError::Fatal(TransportError::new(
                    TransportErrorKind::Reflection,
                    "unexpected response payload from gRPC reflection v1alpha list_services",
                )));
            }
        };

        for svc in &discovered {
            tx.send(refl_v1alpha::ServerReflectionRequest {
                host: String::new(),
                message_request: Some(
                    refl_v1alpha::server_reflection_request::MessageRequest::FileContainingSymbol(
                        svc.clone(),
                    ),
                ),
            })
            .await
            .map_err(|_| {
                ReflectionFetchError::Fatal(TransportError::new(
                    TransportErrorKind::Reflection,
                    "reflection v1alpha stream closed while fetching service descriptors",
                ))
            })?;
            let svc_msg = next_reflection_msg_v1alpha(
                &mut stream,
                deadline,
                timeout_total,
                cancel_rx,
                svc,
                scrubber,
            )
            .await?;
            handle_v1alpha_response(
                svc_msg,
                svc,
                false,
                &empty_cache,
                &mut collected,
                &mut pending_deps,
                &mut queued_deps,
                scrubber,
            )?;
        }
        discovered
    };

    while let Some(dep_name) = pending_deps.pop_front() {
        if collected.contains_key(&dep_name) {
            continue;
        }
        tx.send(refl_v1alpha::ServerReflectionRequest {
            host: String::new(),
            message_request: Some(
                refl_v1alpha::server_reflection_request::MessageRequest::FileByFilename(
                    dep_name.clone(),
                ),
            ),
        })
        .await
        .map_err(|_| {
            ReflectionFetchError::Fatal(TransportError::new(
                TransportErrorKind::Reflection,
                "reflection v1alpha stream closed while fetching dependencies",
            ))
        })?;
        let dep_msg = next_reflection_msg_v1alpha(
            &mut stream,
            deadline,
            timeout_total,
            cancel_rx,
            &dep_name,
            scrubber,
        )
        .await?;
        handle_v1alpha_response(
            dep_msg,
            &dep_name,
            true,
            &empty_cache,
            &mut collected,
            &mut pending_deps,
            &mut queued_deps,
            scrubber,
        )?;
    }

    drop(tx);
    Ok((collected, services))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_context_id_is_opaque_isolates_custom_headers_and_ignores_ephemeral_tracing() {
        let cache = ReflectionCache::new();
        let scrubber = SecretScrubber::new();

        let meta_a1 = vec![
            GrpcMetadataEntry::Ascii {
                key: "authorization".into(),
                value: "Bearer sentinel-alpha-111".into(),
            },
            GrpcMetadataEntry::Ascii {
                key: "x-request-id".into(),
                value: "req-1".into(),
            },
            GrpcMetadataEntry::Ascii {
                key: "traceparent".into(),
                value: "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".into(),
            },
        ];
        let meta_a2 = vec![
            GrpcMetadataEntry::Ascii {
                key: "authorization".into(),
                value: "Bearer sentinel-alpha-111".into(),
            },
            GrpcMetadataEntry::Ascii {
                key: "x-request-id".into(),
                value: "req-2".into(),
            },
        ];
        let meta_b = vec![GrpcMetadataEntry::Ascii {
            key: "authorization".into(),
            value: "Bearer sentinel-beta-222".into(),
        }];

        let id_a1 = cache.compute_auth_context(&meta_a1, &scrubber);
        let id_a2 = cache.compute_auth_context(&meta_a2, &scrubber);
        let id_b = cache.compute_auth_context(&meta_b, &scrubber);

        assert_eq!(id_a1, id_a2);
        assert_ne!(id_a1, id_b);

        // Non-heuristic custom authentication / tenant headers MUST isolate cache contexts!
        let tenant_a = vec![GrpcMetadataEntry::Ascii {
            key: "x-tenant-id".into(),
            value: "acme-alpha".into(),
        }];
        let tenant_b = vec![GrpcMetadataEntry::Ascii {
            key: "x-tenant-id".into(),
            value: "acme-beta".into(),
        }];
        let empty: Vec<GrpcMetadataEntry> = Vec::new();
        assert_ne!(
            cache.compute_auth_context(&tenant_a, &scrubber),
            cache.compute_auth_context(&tenant_b, &scrubber)
        );
        assert_ne!(
            cache.compute_auth_context(&tenant_a, &scrubber),
            cache.compute_auth_context(&empty, &scrubber)
        );

        // Custom binary identity headers MUST also isolate cache contexts!
        let bin_a = vec![GrpcMetadataEntry::Binary {
            key: "x-caller-badge-bin".into(),
            raw_bytes: b"caller-a".to_vec(),
            canonical_base64: "Y2FsbGVyLWE=".into(),
        }];
        let bin_b = vec![GrpcMetadataEntry::Binary {
            key: "x-caller-badge-bin".into(),
            raw_bytes: b"caller-b".to_vec(),
            canonical_base64: "Y2FsbGVyLWI=".into(),
        }];
        assert_ne!(
            cache.compute_auth_context(&bin_a, &scrubber),
            cache.compute_auth_context(&bin_b, &scrubber)
        );

        // Ephemeral tracing key carrying a tracked secret MUST NOT be ignored!
        let secret_scrubber = SecretScrubber::from_secrets(["my-weird-secret-99"]);
        let secret_in_req_id = vec![GrpcMetadataEntry::Ascii {
            key: "x-request-id".into(),
            value: "my-weird-secret-99".into(),
        }];
        assert_ne!(
            cache.compute_auth_context(&secret_in_req_id, &secret_scrubber),
            cache.compute_auth_context(&empty, &secret_scrubber)
        );

        // Forwarded reflection metadata matches the cache-context subset exactly
        let forwarded = reflection_context_metadata(&meta_a1, &scrubber);
        assert_eq!(forwarded.len(), 1);
        assert_eq!(forwarded[0].key(), "authorization");

        let dbg = format!("{id_a1:?}");
        assert!(!dbg.contains("sentinel-alpha-111"));
        assert_eq!(dbg, "AuthContextId(<opaque>)");
    }
}
