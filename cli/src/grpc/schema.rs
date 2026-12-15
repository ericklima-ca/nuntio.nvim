use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, SystemTime};

use prost::Message as _;
use prost_reflect::DescriptorPool;
use prost_types::{FileDescriptorProto, FileDescriptorSet};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::grpc::reflection::{ResolvedMethod, STREAMING_UNSUPPORTED_MESSAGE};
use crate::protocol::{GrpcSchemaConfig, GrpcTarget};
use crate::redact::{SecretScrubber, sanitize_grpc_message};
use crate::transport::{TransportError, TransportErrorKind};

const MAX_PROTOSET_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SCHEMA_FILES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SchemaCacheKey {
    proto_files: Vec<PathBuf>,
    import_paths: Vec<PathBuf>,
    protoset_files: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Clone)]
struct CachedLocalSchema {
    pool: DescriptorPool,
    stamps: Vec<FileStamp>,
}

/// Process-local in-memory cache of compiled `.proto` and decoded binary protoset
/// `DescriptorPool`s, automatically invalidated when any referenced file's size or
/// modification time changes.
#[derive(Clone, Default)]
pub struct LocalSchemaCache {
    entries: Arc<StdMutex<HashMap<SchemaCacheKey, CachedLocalSchema>>>,
}

impl std::fmt::Debug for LocalSchemaCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.entries.lock().map(|m| m.len()).unwrap_or(0);
        f.debug_struct("LocalSchemaCache")
            .field("cached_schemas", &count)
            .finish()
    }
}

impl LocalSchemaCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn load_pool(
        &self,
        schema: &GrpcSchemaConfig,
        deadline: Instant,
        timeout_total: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
        scrubber: &SecretScrubber,
    ) -> Result<DescriptorPool, TransportError> {
        if *cancel_rx.borrow() {
            return Err(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            ));
        }

        let cache = self.clone();
        let schema_owned = schema.clone();
        let scrubber_owned = scrubber.clone();
        let join_fut = tokio::task::spawn_blocking(move || {
            cache.load_or_compile_pool(&schema_owned, &scrubber_owned)
        });
        tokio::pin!(join_fut);

        tokio::select! {
            biased;
            _ = wait_cancelled(cancel_rx) => Err(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            )),
            _ = tokio::time::sleep_until(deadline) => Err(TransportError::new(
                TransportErrorKind::Timeout,
                format!(
                    "gRPC local schema compilation timed out after {}ms",
                    timeout_total.as_millis()
                ),
            )),
            res = &mut join_fut => {
                res.map_err(|err| {
                    TransportError::new(
                        TransportErrorKind::Setup,
                        format!("local protobuf schema loader task failed: {err}"),
                    )
                })?
            }
        }
    }

    /// Load (or reuse cached) local protobuf descriptors and resolve the requested unary or server-streaming method.
    ///
    /// Runs filesystem I/O and pure-Rust `protox` compilation on a blocking worker while
    /// honoring the unified execution deadline and cancellation handle.
    pub async fn resolve_unary_method(
        &self,
        schema: &GrpcSchemaConfig,
        target: &GrpcTarget,
        deadline: Instant,
        timeout_total: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
        scrubber: &SecretScrubber,
    ) -> Result<ResolvedMethod, TransportError> {
        let pool = self
            .load_pool(schema, deadline, timeout_total, cancel_rx, scrubber)
            .await?;
        extract_local_method(&pool, target)
    }

    fn load_or_compile_pool(
        &self,
        schema: &GrpcSchemaConfig,
        scrubber: &SecretScrubber,
    ) -> Result<DescriptorPool, TransportError> {
        let canonical = canonicalize_schema_paths(schema)?;
        let cache_key = SchemaCacheKey {
            proto_files: canonical.proto_files.clone(),
            import_paths: canonical.import_paths.clone(),
            protoset_files: canonical.protoset_files.clone(),
        };

        if let Some(existing) = self
            .entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&cache_key)
            .cloned()
            && stamps_match_disk(&existing.stamps)
        {
            return Ok(existing.pool);
        }

        let compiled = build_local_descriptor_pool(&canonical, scrubber)?;
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(cache_key, compiled.clone());
        Ok(compiled.pool)
    }
}

struct CanonicalSchemaPaths {
    proto_files: Vec<PathBuf>,
    import_paths: Vec<PathBuf>,
    protoset_files: Vec<PathBuf>,
}

fn canonicalize_schema_paths(
    schema: &GrpcSchemaConfig,
) -> Result<CanonicalSchemaPaths, TransportError> {
    let mut proto_files = Vec::with_capacity(schema.proto_files.len());
    for path in &schema.proto_files {
        let meta = fs::metadata(path).map_err(|err| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "gRPC .proto file '{}' could not be read: {err}",
                    path.display()
                ),
            )
        })?;
        if !meta.is_file() {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                format!("gRPC .proto path '{}' is not a file", path.display()),
            ));
        }
        let canon = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        if !proto_files.contains(&canon) {
            proto_files.push(canon);
        }
    }

    let mut import_paths = Vec::with_capacity(schema.import_paths.len());
    for dir in &schema.import_paths {
        let meta = fs::metadata(dir).map_err(|err| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "gRPC proto import directory '{}' could not be accessed: {err}",
                    dir.display()
                ),
            )
        })?;
        if !meta.is_dir() {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "gRPC proto import path '{}' is not a directory",
                    dir.display()
                ),
            ));
        }
        let canon = fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
        if !import_paths.contains(&canon) {
            import_paths.push(canon);
        }
    }

    let mut protoset_files = Vec::with_capacity(schema.protoset_files.len());
    for path in &schema.protoset_files {
        let meta = fs::metadata(path).map_err(|err| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "gRPC protoset file '{}' could not be read: {err}",
                    path.display()
                ),
            )
        })?;
        if !meta.is_file() {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                format!("gRPC protoset path '{}' is not a file", path.display()),
            ));
        }
        if meta.len() > MAX_PROTOSET_BYTES {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "gRPC protoset file '{}' exceeds maximum size of {} bytes",
                    path.display(),
                    MAX_PROTOSET_BYTES
                ),
            ));
        }
        let canon = fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        if !protoset_files.contains(&canon) {
            protoset_files.push(canon);
        }
    }

    Ok(CanonicalSchemaPaths {
        proto_files,
        import_paths,
        protoset_files,
    })
}

/// Compute non-overlapping include directories for `protox`.
///
/// Explicit `# @proto-import` / `--proto-import` directories take priority. For any `.proto`
/// file not already contained inside an explicit import root, its parent directory is added as
/// a fallback root (pruning any fallback root that is a strict subdirectory of another root so
/// `protox` never rejects overlapping include roots).
fn compute_protox_includes(proto_files: &[PathBuf], explicit_imports: &[PathBuf]) -> Vec<PathBuf> {
    let mut includes: Vec<PathBuf> = explicit_imports.to_vec();
    let mut fallbacks: Vec<PathBuf> = Vec::new();

    for file in proto_files {
        if includes.iter().any(|inc| file.starts_with(inc)) {
            continue;
        }
        if let Some(parent) = file.parent() {
            let parent_buf = parent.to_path_buf();
            if !fallbacks.contains(&parent_buf) {
                fallbacks.push(parent_buf);
            }
        }
    }

    // Keep only non-overlapping fallback roots (preferring the shallower ancestor directory).
    let mut pruned_fallbacks: Vec<PathBuf> = Vec::new();
    for candidate in &fallbacks {
        let shadowed = fallbacks
            .iter()
            .any(|other| other != candidate && candidate.starts_with(other));
        if !shadowed && !includes.contains(candidate) {
            pruned_fallbacks.push(candidate.clone());
        }
    }
    includes.extend(pruned_fallbacks);
    includes
}

fn build_local_descriptor_pool(
    canonical: &CanonicalSchemaPaths,
    scrubber: &SecretScrubber,
) -> Result<CachedLocalSchema, TransportError> {
    let mut files_by_name: BTreeMap<String, FileDescriptorProto> = BTreeMap::new();
    let mut stamp_paths: BTreeSet<PathBuf> = BTreeSet::new();

    // 1. Compile local `.proto` files in pure Rust via `protox` (no external `protoc` required)
    if !canonical.proto_files.is_empty() {
        let includes = compute_protox_includes(&canonical.proto_files, &canonical.import_paths);
        let fds = protox::compile(&canonical.proto_files, &includes).map_err(|err| {
            let safe_err = sanitize_grpc_message(&err.to_string(), Some(scrubber));
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!("failed to compile gRPC .proto schema: {safe_err}"),
            )
        })?;

        for p in &canonical.proto_files {
            stamp_paths.insert(p.clone());
        }

        for file_proto in fds.file {
            let name = file_proto.name().to_string();
            if name.is_empty() {
                return Err(TransportError::new(
                    TransportErrorKind::InvalidInput,
                    "compiled .proto FileDescriptorProto is missing a file name",
                ));
            }
            // Track transitive on-disk imported `.proto` files for cache invalidation.
            for inc in &includes {
                let candidate = inc.join(&name);
                if candidate.is_file() {
                    let canon = fs::canonicalize(&candidate).unwrap_or(candidate);
                    stamp_paths.insert(canon);
                    break;
                }
            }
            merge_file_descriptor(&mut files_by_name, name, file_proto)?;
        }
    }

    // 2. Decode binary protoset (`FileDescriptorSet`) files
    for protoset_path in &canonical.protoset_files {
        let raw = fs::read(protoset_path).map_err(|err| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "failed to read gRPC protoset '{}': {err}",
                    protoset_path.display()
                ),
            )
        })?;
        if raw.len() as u64 > MAX_PROTOSET_BYTES {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "gRPC protoset file '{}' exceeds maximum size of {} bytes",
                    protoset_path.display(),
                    MAX_PROTOSET_BYTES
                ),
            ));
        }
        let fds = FileDescriptorSet::decode(raw.as_slice()).map_err(|err| {
            let safe_err = sanitize_grpc_message(&err.to_string(), Some(scrubber));
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "failed to decode gRPC protoset '{}' as FileDescriptorSet: {safe_err}",
                    protoset_path.display()
                ),
            )
        })?;
        if fds.file.is_empty() {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "gRPC protoset '{}' contains no protobuf file descriptors",
                    protoset_path.display()
                ),
            ));
        }
        stamp_paths.insert(protoset_path.clone());
        for file_proto in fds.file {
            let name = file_proto.name().to_string();
            if name.is_empty() {
                return Err(TransportError::new(
                    TransportErrorKind::InvalidInput,
                    format!(
                        "gRPC protoset '{}' contains a FileDescriptorProto without a file name",
                        protoset_path.display()
                    ),
                ));
            }
            merge_file_descriptor(&mut files_by_name, name, file_proto)?;
        }
    }

    // 3. Fill any missing well-known `google/protobuf/*.proto` dependencies (e.g., protosets
    //    compiled without `--include_imports` for standard Google types)
    fill_builtin_wkt_dependencies(&mut files_by_name)?;

    let fds = FileDescriptorSet {
        file: files_by_name.into_values().collect(),
    };
    let pool = DescriptorPool::from_file_descriptor_set(fds).map_err(|err| {
        let safe_err = sanitize_grpc_message(&err.to_string(), Some(scrubber));
        TransportError::new(
            TransportErrorKind::InvalidInput,
            format!("local protobuf schema descriptors are malformed or incomplete: {safe_err}"),
        )
    })?;

    let mut stamps = Vec::with_capacity(stamp_paths.len());
    for path in stamp_paths {
        if let Some(stamp) = stat_file(&path) {
            stamps.push(stamp);
        }
    }

    Ok(CachedLocalSchema { pool, stamps })
}

fn merge_file_descriptor(
    files_by_name: &mut BTreeMap<String, FileDescriptorProto>,
    name: String,
    proto: FileDescriptorProto,
) -> Result<(), TransportError> {
    if let Some(existing) = files_by_name.get(&name) {
        if existing != &proto {
            return Err(TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "conflicting protobuf descriptor definitions for file '{name}' across local schema inputs"
                ),
            ));
        }
        return Ok(());
    }
    if files_by_name.len() >= MAX_SCHEMA_FILES {
        return Err(TransportError::new(
            TransportErrorKind::InvalidInput,
            format!("local protobuf schema exceeded limit of {MAX_SCHEMA_FILES} files"),
        ));
    }
    files_by_name.insert(name, proto);
    Ok(())
}

fn fill_builtin_wkt_dependencies(
    files_by_name: &mut BTreeMap<String, FileDescriptorProto>,
) -> Result<(), TransportError> {
    let mut pending: VecDeque<String> = VecDeque::new();
    let mut queued: BTreeSet<String> = BTreeSet::new();
    for proto in files_by_name.values() {
        for dep in &proto.dependency {
            if !files_by_name.contains_key(dep) && queued.insert(dep.clone()) {
                pending.push_back(dep.clone());
            }
        }
    }

    while let Some(dep) = pending.pop_front() {
        if files_by_name.contains_key(&dep) || !dep.starts_with("google/protobuf/") {
            continue;
        }
        if let Some(file_desc) = DescriptorPool::global().get_file_by_name(&dep) {
            let wkt_proto = file_desc.file_descriptor_proto().clone();
            for sub_dep in &wkt_proto.dependency {
                if !files_by_name.contains_key(sub_dep) && queued.insert(sub_dep.clone()) {
                    pending.push_back(sub_dep.clone());
                }
            }
            merge_file_descriptor(files_by_name, dep, wkt_proto)?;
        }
    }
    Ok(())
}

fn extract_local_method(
    pool: &DescriptorPool,
    target: &GrpcTarget,
) -> Result<ResolvedMethod, TransportError> {
    let service = pool.get_service_by_name(&target.service).ok_or_else(|| {
        TransportError::new(
            TransportErrorKind::InvalidInput,
            format!(
                "gRPC service '{}' was not found in the configured local protobuf schema",
                target.service
            ),
        )
    })?;

    let method = service
        .methods()
        .find(|m| m.name() == target.method)
        .ok_or_else(|| {
            TransportError::new(
                TransportErrorKind::InvalidInput,
                format!(
                    "gRPC method '{}' not found on service '{}' in the configured local protobuf schema",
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

fn stat_file(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    Some(FileStamp {
        path: path.to_path_buf(),
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

fn stamps_match_disk(stamps: &[FileStamp]) -> bool {
    stamps
        .iter()
        .all(|stamp| stat_file(&stamp.path).as_ref() == Some(stamp))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::GrpcSecurity;

    fn sample_target(service: &str, method: &str) -> GrpcTarget {
        GrpcTarget {
            authority: "127.0.0.1:50051".into(),
            security: GrpcSecurity::Plaintext,
            service: service.into(),
            method: method.into(),
        }
    }

    #[test]
    fn compiles_nested_proto_with_explicit_import_root_without_overlap_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let proto_root = tmp.path().join("proto");
        let common_dir = proto_root.join("common");
        let v1_dir = proto_root.join("v1");
        fs::create_dir_all(&common_dir).unwrap();
        fs::create_dir_all(&v1_dir).unwrap();

        fs::write(
            common_dir.join("types.proto"),
            r#"
syntax = "proto3";
package acme.common;
message Tag {
  string label = 1;
}
"#,
        )
        .unwrap();
        let svc_proto = v1_dir.join("greeter.proto");
        fs::write(
            &svc_proto,
            r#"
syntax = "proto3";
package acme.v1;
import "common/types.proto";
import "google/protobuf/timestamp.proto";

message HelloReq {
  string name = 1;
  acme.common.Tag tag = 2;
  google.protobuf.Timestamp sent_at = 3;
}
message HelloResp {
  string greeting = 1;
}
service Greeter {
  rpc SayHello (HelloReq) returns (HelloResp);
  rpc StreamReplies (HelloReq) returns (stream HelloResp);
  rpc Upload (stream HelloReq) returns (HelloResp);
}
"#,
        )
        .unwrap();

        let schema = GrpcSchemaConfig {
            proto_files: vec![svc_proto],
            import_paths: vec![proto_root],
            protoset_files: vec![],
        };
        let cache = LocalSchemaCache::new();
        let scrubber = SecretScrubber::new();
        let pool = cache.load_or_compile_pool(&schema, &scrubber).unwrap();
        let resolved =
            extract_local_method(&pool, &sample_target("acme.v1.Greeter", "SayHello")).unwrap();
        assert_eq!(resolved.method.name(), "SayHello");
        assert_eq!(resolved.method.input().full_name(), "acme.v1.HelloReq");

        // Server-streaming method is supported
        let stream_resolved =
            extract_local_method(&pool, &sample_target("acme.v1.Greeter", "StreamReplies"))
                .unwrap();
        assert_eq!(stream_resolved.method.name(), "StreamReplies");
        assert!(stream_resolved.method.is_server_streaming());
        assert!(!stream_resolved.method.is_client_streaming());

        // Client-streaming method rejected cleanly
        let stream_err =
            extract_local_method(&pool, &sample_target("acme.v1.Greeter", "Upload")).unwrap_err();
        assert_eq!(stream_err.kind, TransportErrorKind::UnsupportedFeature);
        assert_eq!(stream_err.message, STREAMING_UNSUPPORTED_MESSAGE);

        // Missing service / method rejected as InvalidInput
        let missing_svc =
            extract_local_method(&pool, &sample_target("acme.v1.Unknown", "SayHello")).unwrap_err();
        assert_eq!(missing_svc.kind, TransportErrorKind::InvalidInput);
        let missing_method =
            extract_local_method(&pool, &sample_target("acme.v1.Greeter", "Nope")).unwrap_err();
        assert_eq!(missing_method.kind, TransportErrorKind::InvalidInput);
    }

    #[test]
    fn loads_binary_protoset_fills_wkt_dependencies_and_rejects_corrupted_or_empty_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let proto_path = tmp.path().join("svc.proto");
        fs::write(
            &proto_path,
            r#"
syntax = "proto3";
package test.pset;
import "google/protobuf/duration.proto";
message PingReq {
  google.protobuf.Duration delay = 1;
}
message PingResp {
  string ok = 1;
}
service Pinger {
  rpc Ping (PingReq) returns (PingResp);
}
"#,
        )
        .unwrap();
        // Compile to FileDescriptorSet, then intentionally strip google/protobuf/duration.proto
        // to simulate a `protoc -o` protoset built without `--include_imports` for WKTs.
        let mut fds = protox::compile([&proto_path], [tmp.path()]).unwrap();
        fds.file
            .retain(|f| !f.name().starts_with("google/protobuf/"));
        let protoset_path = tmp.path().join("svc.pb");
        fs::write(&protoset_path, fds.encode_to_vec()).unwrap();

        let cache = LocalSchemaCache::new();
        let scrubber = SecretScrubber::new();
        let schema = GrpcSchemaConfig {
            proto_files: vec![],
            import_paths: vec![],
            protoset_files: vec![protoset_path],
        };
        let pool = cache.load_or_compile_pool(&schema, &scrubber).unwrap();
        let resolved =
            extract_local_method(&pool, &sample_target("test.pset.Pinger", "Ping")).unwrap();
        assert_eq!(resolved.method.input().full_name(), "test.pset.PingReq");

        // Empty protoset rejected
        let empty_pb = tmp.path().join("empty.pb");
        fs::write(&empty_pb, b"").unwrap();
        let empty_err = cache
            .load_or_compile_pool(
                &GrpcSchemaConfig {
                    protoset_files: vec![empty_pb],
                    ..Default::default()
                },
                &scrubber,
            )
            .unwrap_err();
        assert_eq!(empty_err.kind, TransportErrorKind::InvalidInput);
        assert!(empty_err.message.contains("no protobuf file descriptors"));

        // Corrupt protoset rejected
        let corrupt_pb = tmp.path().join("corrupt.pb");
        fs::write(&corrupt_pb, b"\xff\xff\xff\xff\xff").unwrap();
        let corrupt_err = cache
            .load_or_compile_pool(
                &GrpcSchemaConfig {
                    protoset_files: vec![corrupt_pb],
                    ..Default::default()
                },
                &scrubber,
            )
            .unwrap_err();
        assert_eq!(corrupt_err.kind, TransportErrorKind::InvalidInput);
        assert!(corrupt_err.message.contains("FileDescriptorSet"));
    }

    #[test]
    fn cache_invalidates_when_proto_or_imported_proto_changes_on_disk() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dep_path = tmp.path().join("dep.proto");
        let main_path = tmp.path().join("main.proto");
        fs::write(
            &dep_path,
            "syntax = \"proto3\";\npackage reload;\nmessage Extra { string v1 = 1; }\n",
        )
        .unwrap();
        fs::write(
            &main_path,
            "syntax = \"proto3\";\npackage reload;\nimport \"dep.proto\";\nservice Svc { rpc Call(Extra) returns (Extra); }\n",
        )
        .unwrap();

        let schema = GrpcSchemaConfig {
            proto_files: vec![main_path],
            import_paths: vec![],
            protoset_files: vec![],
        };
        let cache = LocalSchemaCache::new();
        let scrubber = SecretScrubber::new();

        let pool1 = cache.load_or_compile_pool(&schema, &scrubber).unwrap();
        assert!(
            pool1
                .get_message_by_name("reload.Extra")
                .unwrap()
                .get_field_by_name("v1")
                .is_some()
        );
        assert!(
            pool1
                .get_message_by_name("reload.Extra")
                .unwrap()
                .get_field_by_name("v2")
                .is_none()
        );

        // Modify the IMPORTED dependency file (changing byte length guarantees stamp delta even on 1s mtime filesystems)
        fs::write(
            &dep_path,
            "syntax = \"proto3\";\npackage reload;\nmessage Extra { string v1 = 1; string v2 = 2; }\n",
        )
        .unwrap();

        let pool2 = cache.load_or_compile_pool(&schema, &scrubber).unwrap();
        assert!(
            pool2
                .get_message_by_name("reload.Extra")
                .unwrap()
                .get_field_by_name("v2")
                .is_some()
        );
    }
}
