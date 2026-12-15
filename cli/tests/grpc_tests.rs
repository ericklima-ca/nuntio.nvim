//! Comprehensive integration test suite for first-class unary gRPC support.
//!
//! Covers parsing/resolution, server reflection (v1, v1alpha fallback, auth, caching,
//! transitive deps, cancellation/deadlines), canonical protobuf JSON mapping, RPC execution
//! (plaintext, TLS, anomalies, metadata & trailers), assertions, cross-protocol chaining,
//! CLI exit codes (0, 2, 3, 4, 5, 6, 130), stdio v1/v2 compatibility, capabilities, history,
//! privacy/redaction, and feature-disabled (`--no-default-features`) behavior.

#[cfg(feature = "grpc")]
#[path = "common/grpc_server.rs"]
mod grpc_server;

use std::fs;
use std::io::Write;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

use nuntio::error::exit_code;

fn nuntio_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nuntio")
}

async fn run_cli(args: &[&str], app_dir: &TempDir, stdin_bytes: Option<&[u8]>) -> Output {
    let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let base = app_dir.path().to_path_buf();
    let stdin_data = stdin_bytes.map(|b| b.to_vec());

    tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(nuntio_bin());
        cmd.args(&args)
            .env("NUNTIO_CONFIG_DIR", base.join("_cfg"))
            .env("NUNTIO_DATA_DIR", base.join("_data"))
            .env("NUNTIO_STATE_DIR", base.join("_state"))
            .env("NUNTIO_CACHE_DIR", base.join("_cache"))
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if stdin_data.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }

        let mut child = cmd.spawn().expect("spawn nuntio binary");
        if let Some(bytes) = stdin_data
            && let Some(mut stdin) = child.stdin.take()
        {
            let _ = stdin.write_all(&bytes);
        }
        child.wait_with_output().expect("wait nuntio binary")
    })
    .await
    .expect("join blocking CLI task")
}

// ============================================================================
// Feature-disabled (`--no-default-features`) integration tests
// ============================================================================

#[cfg(not(feature = "grpc"))]
#[tokio::test]
async fn feature_disabled_capabilities_and_cli_exit_code_2() {
    let tmp = TempDir::new().unwrap();

    // 1. Capabilities must report HTTP-only accurately
    let cap_out = run_cli(&["capabilities", "--json"], &tmp, None).await;
    assert_eq!(cap_out.status.code(), Some(exit_code::OK as i32));
    let caps: serde_json::Value = serde_json::from_slice(&cap_out.stdout).unwrap();
    assert_eq!(caps["protocols"], serde_json::json!(["http"]));
    assert_eq!(caps["stdio_versions"], serde_json::json!([1]));
    assert_eq!(caps["features"]["grpc"]["unary"], false);
    assert_eq!(caps["features"]["grpc"]["reflection"], false);
    assert_eq!(caps["features"]["grpc"]["proto_files"], false);
    assert_eq!(caps["features"]["grpc"]["protoset"], false);
    assert_eq!(caps["features"]["grpc"]["streaming"], false);

    // 2. GRPC syntax remains recognized by `nuntio list`
    let doc = tmp.path().join("grpc.http");
    fs::write(
        &doc,
        "### Hello\n# @name hello\nGRPC localhost:50051/nuntio.test.v1.EchoService/SayHello\n\n{}\n",
    )
    .unwrap();
    let list_out = run_cli(&["list", doc.to_str().unwrap()], &tmp, None).await;
    assert_eq!(list_out.status.code(), Some(exit_code::OK as i32));
    assert!(String::from_utf8_lossy(&list_out.stdout).contains("GRPC"));

    // 3. Executing a GRPC block exits with code 2 and clear feature-unavailable message
    let run_out = run_cli(&["run", doc.to_str().unwrap(), "hello"], &tmp, None).await;
    assert_eq!(
        run_out.status.code(),
        Some(exit_code::INVALID_INPUT as i32),
        "stderr: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let stderr = String::from_utf8_lossy(&run_out.stderr).to_lowercase();
    assert!(stderr.contains("grpc"), "unexpected stderr: {stderr}");

    // 4. Stdio v2 request returns v2 feature_unavailable error envelope
    let v2_req = serde_json::json!({
        "version": 2,
        "protocol": "grpc",
        "target": {
            "authority": "localhost:50051",
            "security": "plaintext",
            "service": "nuntio.test.v1.EchoService",
            "method": "SayHello"
        },
        "metadata": [],
        "body": { "encoding": "base64", "data": "e30=" },
        "timeout_ms": 5000
    });
    let stdio_out = run_cli(
        &["transport", "--stdio"],
        &tmp,
        Some(v2_req.to_string().as_bytes()),
    )
    .await;
    assert_eq!(
        stdio_out.status.code(),
        Some(exit_code::INVALID_INPUT as i32)
    );
    let line = String::from_utf8_lossy(&stdio_out.stdout);
    let rec: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(rec["version"], 2);
    assert_eq!(rec["protocol"], "grpc");
    assert_eq!(rec["type"], "end");
    assert_eq!(rec["state"], "error");
    assert_eq!(rec["code"], "feature_unavailable");
}

// ============================================================================
// Full gRPC-enabled integration tests
// ============================================================================

#[cfg(feature = "grpc")]
mod enabled {
    use super::*;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use grpc_server::{
        ADMIN_SERVICE_NAME, ECHO_SERVICE_NAME, ProtocolAnomaly, ReflectionMode, TestServerConfig,
        start_test_server,
    };
    use nuntio::app::history::{HistoryQuery, HistoryStore};
    use nuntio::app::paths::AppPaths;
    use nuntio::document::parse_document;
    use nuntio::env::ResolvedEnv;
    use nuntio::executor::{CancelHandle, ExecuteOptions, Executor};
    use nuntio::grpc::{GrpcTransport, parse_grpc_target};
    use nuntio::native::NativeTransport;
    use nuntio::protocol::{GrpcCode, GrpcSchemaConfig, Protocol, ResponseStatus};
    use nuntio::resolver::{ResolvedHeader, ResolvedRequest, resolve_request};
    use nuntio::transport::TransportErrorKind;
    use prost::Message as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn collect_stream_body(
        stream: &mut nuntio::executor::ResponseStream,
    ) -> Result<Vec<u8>, nuntio::transport::TransportError> {
        let mut out = Vec::new();
        while let Some(chunk) = stream.next_chunk().await? {
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    fn grpc_request(
        addr: SocketAddr,
        service: &str,
        method: &str,
        body: &str,
        metadata: Vec<(&str, &str)>,
        tls: bool,
    ) -> ResolvedRequest {
        let scheme = if tls { "grpcs" } else { "grpc" };
        let host = if tls {
            format!("localhost:{}", addr.port())
        } else {
            addr.to_string()
        };
        let target = parse_grpc_target(&format!("{scheme}://{host}/{service}/{method}")).unwrap();
        let headers = metadata
            .into_iter()
            .map(|(k, v)| ResolvedHeader {
                name: k.to_string(),
                value: v.to_string(),
            })
            .collect();
        ResolvedRequest::grpc(None, target, headers, body.as_bytes().to_vec())
    }

    async fn spawn_http_server(
        handler: impl Fn(String) -> (u16, Vec<(&'static str, String)>, String) + Send + Sync + 'static,
    ) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let handler = handler.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let (status, headers, body) = handler(req);
                    let mut resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (k, v) in headers {
                        resp.push_str(&format!("{k}: {v}\r\n"));
                    }
                    resp.push_str("\r\n");
                    resp.push_str(&body);
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        addr
    }

    // ------------------------------------------------------------------------
    // 21.1 Parsing, resolution, body files, shared defaults, env precedence
    // ------------------------------------------------------------------------

    #[test]
    fn parsing_and_resolution_covers_targets_body_files_shared_defaults_and_errors() {
        let tmp = TempDir::new().unwrap();
        fs::write(
            tmp.path().join("payload.json"),
            r#"{"name":"{{user_name}}"}"#,
        )
        .unwrap();

        let doc = parse_document(
            r#"
@grpc_host = localhost:50051
@user_name = Ada

### Shared
x-shared: from-shared
x-tag: shared-val

### Call with body file
# @name hello_file
GRPC {{grpc_host}}/nuntio.test.v1.EchoService/SayHello
x-tag: one
X-Tag: two
x-bin-bin: AQID

< ./payload.json
"#,
        );
        assert_eq!(doc.blocks.len(), 2);
        assert_eq!(doc.blocks[1].protocol, Protocol::Grpc);

        let source_path = tmp.path().join("test.http");
        let env = ResolvedEnv::default();
        let resolved = resolve_request(&doc, &doc.blocks[1], &env, &source_path)
            .expect("resolve gRPC with body file");
        assert_eq!(resolved.protocol(), Protocol::Grpc);
        assert_eq!(resolved.body, br#"{"name":"Ada"}"#);
        let target = resolved.grpc_target().unwrap();
        assert_eq!(target.authority, "localhost:50051");
        assert_eq!(target.service, "nuntio.test.v1.EchoService");
        assert_eq!(target.method, "SayHello");
        // Block tier overrides shared `x-tag` while preserving both block `x-tag` values
        let tags: Vec<&str> = resolved
            .headers
            .iter()
            .filter(|h| h.name == "x-tag")
            .map(|h| h.value.as_str())
            .collect();
        assert_eq!(tags, vec!["one", "two"]);

        // Error includes line info on malformed target
        let bad_doc = parse_document("### Bad\nGRPC http://localhost:50051/pkg.Svc/Call\n\n{}\n");
        let err = resolve_request(&bad_doc, &bad_doc.blocks[0], &env, &source_path).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("line 2") || msg.contains("unsupported scheme"),
            "got: {msg}"
        );
    }

    // ------------------------------------------------------------------------
    // 21.2 Reflection: v1, v1alpha, missing, auth, no auth fallback, cache,
    //      incremental discovery, auth isolation, cancel & deadline
    // ------------------------------------------------------------------------

    #[tokio::test]
    async fn reflection_v1_cache_reuse_and_incremental_multi_service_discovery() {
        let srv = start_test_server(TestServerConfig {
            reflection: ReflectionMode::V1AndV1Alpha,
            ..Default::default()
        })
        .await
        .unwrap();

        let executor = Executor::new().unwrap();
        let (_cancel, rx) = CancelHandle::new();

        // Request A -> EchoService (populates cache via reflection v1)
        let req_a = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"Ada"}"#,
            vec![],
            false,
        );
        let mut s_a = executor
            .execute(&req_a, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let body_a = collect_stream_body(&mut s_a).await.unwrap();
        let json_a: serde_json::Value = serde_json::from_slice(&body_a).unwrap();
        assert_eq!(json_a["message"], "Hello, Ada!");
        assert_eq!(srv.stats.reflection_v1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(srv.stats.reflection_v1alpha_calls.load(Ordering::SeqCst), 0);

        // Request B -> AdminService on same authority (incrementally extends cache!)
        let req_b = grpc_request(
            srv.addr,
            ADMIN_SERVICE_NAME,
            "GetInfo",
            r#"{"component":"scheduler"}"#,
            vec![],
            false,
        );
        let mut s_b = executor
            .execute(&req_b, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let body_b = collect_stream_body(&mut s_b).await.unwrap();
        let json_b: serde_json::Value = serde_json::from_slice(&body_b).unwrap();
        assert_eq!(json_b["component"], "scheduler");
        assert_eq!(json_b["status"], "ACTIVE");
        assert_eq!(json_b["detail"]["label"], "admin:scheduler");
        assert_eq!(json_b["detail"]["counter"], "42");
        let after_b_hits = srv.stats.reflection_v1_calls.load(Ordering::SeqCst);
        assert_eq!(after_b_hits, 2);

        // Request C -> EchoService again (MUST reuse cache: zero new reflection calls!)
        let req_c = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"Grace"}"#,
            vec![],
            false,
        );
        let mut s_c = executor
            .execute(&req_c, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let body_c = collect_stream_body(&mut s_c).await.unwrap();
        let json_c: serde_json::Value = serde_json::from_slice(&body_c).unwrap();
        assert_eq!(json_c["message"], "Hello, Grace!");
        assert_eq!(
            srv.stats.reflection_v1_calls.load(Ordering::SeqCst),
            after_b_hits,
            "cached EchoService descriptor must be reused without extra reflection"
        );

        // Request D -> AdminService again (also cached!)
        let req_d = grpc_request(
            srv.addr,
            ADMIN_SERVICE_NAME,
            "GetInfo",
            r#"{"component":"cache"}"#,
            vec![],
            false,
        );
        let mut s_d = executor
            .execute(&req_d, ExecuteOptions::default(), rx)
            .await
            .unwrap();
        let _ = collect_stream_body(&mut s_d).await.unwrap();
        assert_eq!(
            srv.stats.reflection_v1_calls.load(Ordering::SeqCst),
            after_b_hits,
            "incrementally cached AdminService descriptor must be reused"
        );

        srv.shutdown().await;
    }

    #[tokio::test]
    async fn reflection_v1alpha_fallback_and_missing_reflection_error() {
        // 1. v1alpha-only server: falls back from v1 to v1alpha
        let srv_alpha = start_test_server(TestServerConfig {
            reflection: ReflectionMode::V1AlphaOnly,
            ..Default::default()
        })
        .await
        .unwrap();

        let executor = Executor::new().unwrap();
        let (_cancel, rx) = CancelHandle::new();
        let req = grpc_request(
            srv_alpha.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"Alpha"}"#,
            vec![],
            false,
        );
        let mut stream = executor
            .execute(&req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let body = collect_stream_body(&mut stream).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["message"], "Hello, Alpha!");
        assert_eq!(
            srv_alpha
                .stats
                .reflection_v1alpha_calls
                .load(Ordering::SeqCst),
            1
        );
        srv_alpha.shutdown().await;

        // 2. Reflection disabled: returns exact documented error
        let srv_none = start_test_server(TestServerConfig {
            reflection: ReflectionMode::Disabled,
            ..Default::default()
        })
        .await
        .unwrap();
        let req_none = grpc_request(
            srv_none.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"None"}"#,
            vec![],
            false,
        );
        let err = match executor
            .execute(&req_none, ExecuteOptions::default(), rx)
            .await
        {
            Ok(_) => panic!("expected missing reflection error"),
            Err(e) => e,
        };
        assert_eq!(err.kind, TransportErrorKind::Reflection);
        assert!(
            err.message
                .contains("gRPC server reflection is unavailable")
                && err.message.contains("# @proto")
                && err.message.contains("# @protoset"),
            "unexpected error: {}",
            err.message
        );
        srv_none.shutdown().await;
    }

    #[tokio::test]
    async fn authenticated_reflection_isolation_and_no_fallback_on_auth_failure() {
        let srv = start_test_server(TestServerConfig {
            reflection: ReflectionMode::V1AndV1Alpha,
            auth_token: Some("valid-refl-token-99".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

        let executor = Executor::new().unwrap();
        let (_cancel, rx) = CancelHandle::new();

        // 1. Missing/bad auth fails on v1 and MUST NOT fall back to v1alpha
        let bad_req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"Bad"}"#,
            vec![("authorization", "Bearer wrong-token-123")],
            false,
        );
        let err = match executor
            .execute(&bad_req, ExecuteOptions::default(), rx.clone())
            .await
        {
            Ok(_) => panic!("expected auth failure"),
            Err(e) => e,
        };
        assert_eq!(err.kind, TransportErrorKind::Reflection);
        assert_eq!(srv.stats.reflection_v1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            srv.stats.reflection_v1alpha_calls.load(Ordering::SeqCst),
            0,
            "must NOT fall back to v1alpha after UNAUTHENTICATED"
        );
        assert!(
            !err.message.contains("wrong-token-123"),
            "token must never leak in reflection error"
        );

        // 2. Valid auth succeeds and caches under that auth context
        let good_req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"Authed"}"#,
            vec![("authorization", "Bearer valid-refl-token-99")],
            false,
        );
        let mut s1 = executor
            .execute(&good_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let b1 = collect_stream_body(&mut s1).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&b1).unwrap()["message"],
            "Hello, Authed!"
        );
        assert_eq!(srv.stats.reflection_v1_calls.load(Ordering::SeqCst), 2);

        // 3. Same auth context hits cache (still 2 reflection calls)
        let mut s2 = executor
            .execute(&good_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let _ = collect_stream_body(&mut s2).await.unwrap();
        assert_eq!(srv.stats.reflection_v1_calls.load(Ordering::SeqCst), 2);

        // 4. Different auth context MUST NOT reuse cached descriptors from valid token!
        let other_req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"Other"}"#,
            vec![("authorization", "Bearer different-token-00")],
            false,
        );
        assert!(
            executor
                .execute(&other_req, ExecuteOptions::default(), rx)
                .await
                .is_err(),
            "different auth context must not bypass auth via another context's cache"
        );
        assert_eq!(srv.stats.reflection_v1_calls.load(Ordering::SeqCst), 3);

        srv.shutdown().await;
    }

    #[tokio::test]
    async fn reflection_respects_local_deadline_and_cancellation() {
        let srv = start_test_server(TestServerConfig {
            reflection: ReflectionMode::V1Only,
            reflection_delay: Duration::from_secs(2),
            ..Default::default()
        })
        .await
        .unwrap();

        let executor = Executor::new().unwrap();

        // 1. Deadline expiration during reflection
        let (_c1, rx1) = CancelHandle::new();
        let req = grpc_request(srv.addr, ECHO_SERVICE_NAME, "SayHello", "{}", vec![], false);
        let err = match executor
            .execute(
                &req,
                ExecuteOptions {
                    timeout: Duration::from_millis(120),
                    enforce_timeout_on_sse: false,
                },
                rx1,
            )
            .await
        {
            Ok(_) => panic!("expected reflection timeout"),
            Err(e) => e,
        };
        assert_eq!(err.kind, TransportErrorKind::Timeout);

        // 2. Cancellation during reflection
        let (c2, rx2) = CancelHandle::new();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            c2.cancel();
        });
        let err_cancel = match executor.execute(&req, ExecuteOptions::default(), rx2).await {
            Ok(_) => panic!("expected reflection cancel"),
            Err(e) => e,
        };
        assert_eq!(err_cancel.kind, TransportErrorKind::Cancelled);

        srv.shutdown().await;
    }

    // ------------------------------------------------------------------------
    // 21.3 Canonical protobuf JSON mapping (all types, WKTs, Any, errors)
    // ------------------------------------------------------------------------

    #[tokio::test]
    async fn protobuf_canonical_json_mapping_covers_all_types_wkts_any_and_validation() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let executor = Executor::new().unwrap();
        let (_cancel, rx) = CancelHandle::new();

        // 1. Empty message (absent/empty body -> {})
        let empty_req = grpc_request(srv.addr, ECHO_SERVICE_NAME, "EmptyCall", "", vec![], false);
        let mut s_empty = executor
            .execute(&empty_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let b_empty = collect_stream_body(&mut s_empty).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&b_empty).unwrap(),
            serde_json::json!({})
        );

        // 2. All canonical protobuf types + WKTs + Any with available descriptor
        let full_body = serde_json::json!({
            "text": "hello-proto",
            "bigSigned": "-9007199254740993",
            "bigUnsigned": "18446744073709551615",
            "level": "ACTIVE",
            "rawBytes": "AQIDBA==",
            "detail": { "label": "nested", "counter": "1234567890123" },
            "tags": ["alpha", "beta"],
            "scores": { "alice": 10, "bob": 20 },
            "choiceText": "picked-text",
            "createdAt": "2026-01-15T12:30:00Z",
            "ttl": "45.5s",
            "payload": {
                "@type": "type.googleapis.com/nuntio.test.common.ExtraPayload",
                "tag": "embedded-any",
                "priority": 7
            }
        })
        .to_string();

        let echo_req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "Echo",
            &full_body,
            vec![
                ("x-req-tag", "one"),
                ("x-req-tag", "two"),
                ("x-req-bin", "aGVsbG8="),
            ],
            false,
        );
        let mut s_echo = executor
            .execute(&echo_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let b_echo = collect_stream_body(&mut s_echo).await.unwrap();
        let out: serde_json::Value = serde_json::from_slice(&b_echo).unwrap();

        assert_eq!(out["text"], "hello-proto");
        assert_eq!(out["bigSigned"], "-9007199254740993");
        assert_eq!(out["bigUnsigned"], "18446744073709551615");
        assert_eq!(out["level"], "ACTIVE");
        assert_eq!(out["rawBytes"], "AQIDBA==");
        assert_eq!(out["detail"]["label"], "nested");
        assert_eq!(out["detail"]["counter"], "1234567890123");
        assert_eq!(out["tags"], serde_json::json!(["alpha", "beta"]));
        assert_eq!(out["scores"]["alice"], 10);
        assert_eq!(out["scores"]["bob"], 20);
        assert_eq!(out["choiceText"], "picked-text");
        assert_eq!(out["createdAt"], "2026-01-15T12:30:00Z");
        assert_eq!(out["ttl"], "45.500s");
        assert_eq!(
            out["payload"]["@type"],
            "type.googleapis.com/nuntio.test.common.ExtraPayload"
        );
        assert_eq!(out["payload"]["tag"], "embedded-any");
        assert_eq!(out["payload"]["priority"], 7);

        // Verify repeated & binary request metadata arrived on the wire
        let echoed_meta = out["echoedMetadata"].as_array().unwrap();
        let req_tags: Vec<&str> = echoed_meta
            .iter()
            .filter(|e| e["key"] == "x-req-tag")
            .filter_map(|e| e["value"].as_str())
            .collect();
        assert_eq!(req_tags, vec!["one", "two"]);
        assert!(
            echoed_meta
                .iter()
                .any(|e| e["key"] == "x-req-bin" && e["value"] == "aGVsbG8=")
        );

        // Verify separate initial metadata vs trailers + trailer precedence + binary response metadata
        let head = s_echo.head();
        assert_eq!(head.status, ResponseStatus::Grpc(GrpcCode::Ok));
        assert!(
            head.headers
                .iter()
                .any(|h| h.name == "x-shared-meta" && h.canonical_text() == "initial-val")
        );
        assert!(
            head.trailers
                .iter()
                .any(|h| h.name == "x-shared-meta" && h.canonical_text() == "trailer-val")
        );
        assert_eq!(
            head.metadata_last_value("x-shared-meta").as_deref(),
            Some("trailer-val")
        );
        let repeated: Vec<String> = head
            .headers
            .iter()
            .filter(|h| h.name == "x-repeated")
            .map(|h| h.canonical_text())
            .collect();
        assert_eq!(repeated, vec!["alpha", "beta"]);
        assert_eq!(
            head.metadata_last_value("x-resp-bin").as_deref(),
            Some("AQID")
        );

        // 3. Unknown field MUST be rejected (not silently discarded)
        let unknown_field_req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"Ada","unknownField":123}"#,
            vec![],
            false,
        );
        let err_unknown = match executor
            .execute(&unknown_field_req, ExecuteOptions::default(), rx.clone())
            .await
        {
            Ok(_) => panic!("unknown field must fail"),
            Err(e) => e,
        };
        assert_eq!(err_unknown.kind, TransportErrorKind::InvalidInput);

        // 4. Invalid JSON and invalid field type rejected
        let bad_type_req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name": 12345}"#,
            vec![],
            false,
        );
        let err_type = match executor
            .execute(&bad_type_req, ExecuteOptions::default(), rx.clone())
            .await
        {
            Ok(_) => panic!("invalid field type must fail"),
            Err(e) => e,
        };
        assert_eq!(err_type.kind, TransportErrorKind::InvalidInput);

        // 5. Request `Any` with missing type descriptor fails clearly
        let bad_any_req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "Echo",
            r#"{"payload":{"@type":"type.googleapis.com/nuntio.test.hidden.HiddenPayload","secretNote":"x"}}"#,
            vec![],
            false,
        );
        let err_any_req = match executor
            .execute(&bad_any_req, ExecuteOptions::default(), rx.clone())
            .await
        {
            Ok(_) => panic!("missing Any descriptor in request must fail"),
            Err(e) => e,
        };
        assert!(
            matches!(
                err_any_req.kind,
                TransportErrorKind::InvalidInput | TransportErrorKind::Reflection
            ),
            "unexpected error: {err_any_req:?}"
        );

        // 6. Response `Any` with missing type descriptor fails with clear descriptor-resolution error
        let missing_resp_any = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "Echo",
            r#"{"text":"__return_unknown_any__"}"#,
            vec![],
            false,
        );
        let err_any_resp = match executor
            .execute(&missing_resp_any, ExecuteOptions::default(), rx)
            .await
        {
            Ok(_) => panic!("missing Any descriptor in response must fail"),
            Err(e) => e,
        };
        assert!(
            err_any_resp.message.contains("HiddenPayload")
                || err_any_resp.message.contains("google.protobuf.Any"),
            "unexpected error: {}",
            err_any_resp.message
        );

        srv.shutdown().await;
    }

    // ------------------------------------------------------------------------
    // 21.4 RPC execution: TLS, untrusted TLS, status classification, streaming
    //      rejection, unary cardinality anomalies, deadlines & cancellation
    // ------------------------------------------------------------------------

    #[tokio::test]
    async fn tls_trusted_succeeds_and_untrusted_fails_without_downgrade() {
        let srv = start_test_server(TestServerConfig {
            use_tls: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let ca_pem = srv.ca_cert_pem.clone().expect("TLS test server CA PEM");

        // 1. Trusted CA succeeds over grpcs://
        let trusted_transport = GrpcTransport::with_ca_certificates_pem(vec![ca_pem]);
        let executor_trusted =
            Executor::with_native_and_grpc(NativeTransport::new().unwrap(), trusted_transport);
        let (_c, rx) = CancelHandle::new();
        let req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            r#"{"name":"TLS"}"#,
            vec![],
            true,
        );
        let mut stream = executor_trusted
            .execute(&req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let body = collect_stream_body(&mut stream).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["message"], "Hello, TLS!");

        // 2. Default production trust store MUST reject untrusted self-signed test cert!
        let executor_default = Executor::new().unwrap();
        let err = match executor_default
            .execute(&req, ExecuteOptions::default(), rx)
            .await
        {
            Ok(_) => panic!("untrusted TLS certificate must be rejected"),
            Err(e) => e,
        };
        assert_eq!(
            err.kind,
            TransportErrorKind::Tls,
            "expected TLS error, got {err:?}"
        );

        srv.shutdown().await;
    }

    #[tokio::test]
    async fn rpc_error_classification_streaming_rejection_and_unary_cardinality() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let executor = Executor::new().unwrap();
        let (_c, rx) = CancelHandle::new();

        // 1. Explicit server DEADLINE_EXCEEDED (4), CANCELLED (1), UNAVAILABLE (14) are COMPLETED responses!
        for (code, expected) in [
            (1u16, GrpcCode::Cancelled),
            (4u16, GrpcCode::DeadlineExceeded),
            (5u16, GrpcCode::NotFound),
            (14u16, GrpcCode::Unavailable),
        ] {
            let req = grpc_request(
                srv.addr,
                ECHO_SERVICE_NAME,
                "Fail",
                &format!(r#"{{"code":{code},"message":"server returned {code}"}}"#),
                vec![],
                false,
            );
            let mut stream = executor
                .execute(&req, ExecuteOptions::default(), rx.clone())
                .await
                .unwrap_or_else(|e| {
                    panic!("server status {code} must be completed response, got {e:?}")
                });
            let body = collect_stream_body(&mut stream).await.unwrap();
            assert_eq!(stream.head().status, ResponseStatus::Grpc(expected));
            assert!(body.is_empty(), "non-OK response body must be empty");
        }

        // 2. Local deadline expiration on Slow -> TransportErrorKind::Timeout
        let slow_req = grpc_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "Slow",
            r#"{"delayMs":1500,"label":"too-slow"}"#,
            vec![],
            false,
        );
        let timeout_err = match executor
            .execute(
                &slow_req,
                ExecuteOptions {
                    timeout: Duration::from_millis(150),
                    enforce_timeout_on_sse: false,
                },
                rx.clone(),
            )
            .await
        {
            Ok(_) => panic!("expected local deadline timeout"),
            Err(e) => e,
        };
        assert_eq!(timeout_err.kind, TransportErrorKind::Timeout);

        // 3. Local cancellation during Slow -> TransportErrorKind::Cancelled
        let (cancel_handle, cancel_rx) = CancelHandle::new();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel_handle.cancel();
        });
        let cancel_err = match executor
            .execute(&slow_req, ExecuteOptions::default(), cancel_rx)
            .await
        {
            Ok(_) => panic!("expected local cancel"),
            Err(e) => e,
        };
        assert_eq!(cancel_err.kind, TransportErrorKind::Cancelled);

        // 4. Client-streaming and bidirectional-streaming methods rejected BEFORE invoking the application RPC
        for method in ["ClientStream", "BidiStream"] {
            let req = grpc_request(srv.addr, ECHO_SERVICE_NAME, method, "{}", vec![], false);
            let err = match executor
                .execute(&req, ExecuteOptions::default(), rx.clone())
                .await
            {
                Ok(_) => panic!("streaming method {method} must be rejected"),
                Err(e) => e,
            };
            assert_eq!(err.kind, TransportErrorKind::UnsupportedFeature);
            assert!(
                err.message.contains(
                    "Client-streaming and bidirectional-streaming gRPC methods are not supported yet."
                ),
                "got: {}",
                err.message
            );
        }
        assert_eq!(
            srv.stats.streaming_calls.load(Ordering::SeqCst),
            0,
            "streaming methods must be rejected before invoking the RPC"
        );
        srv.shutdown().await;

        // 5. Missing response message on OK unary call -> Protocol error
        let srv_zero = start_test_server(TestServerConfig {
            anomaly: ProtocolAnomaly::ZeroMessagesOnOk,
            ..Default::default()
        })
        .await
        .unwrap();
        let req_zero = grpc_request(
            srv_zero.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            "{}",
            vec![],
            false,
        );
        let err_zero = match executor
            .execute(&req_zero, ExecuteOptions::default(), rx.clone())
            .await
        {
            Ok(_) => panic!("0 messages on OK unary must fail"),
            Err(e) => e,
        };
        assert_eq!(err_zero.kind, TransportErrorKind::Protocol);
        srv_zero.shutdown().await;

        // 6. Multiple response messages on unary call -> Protocol error
        let srv_two = start_test_server(TestServerConfig {
            anomaly: ProtocolAnomaly::TwoMessagesOnUnary,
            ..Default::default()
        })
        .await
        .unwrap();
        let req_two = grpc_request(
            srv_two.addr,
            ECHO_SERVICE_NAME,
            "SayHello",
            "{}",
            vec![],
            false,
        );
        let err_two = match executor
            .execute(&req_two, ExecuteOptions::default(), rx)
            .await
        {
            Ok(_) => panic!("2 messages on unary must fail"),
            Err(e) => e,
        };
        assert_eq!(err_two.kind, TransportErrorKind::Protocol);
        srv_two.shutdown().await;
    }

    // ------------------------------------------------------------------------
    // 21.5 & 21.6 CLI end-to-end: exit codes (0,2,3,4,5,6,130), selectors,
    //             list, output formats, chaining, curl/load rejection, history,
    //             capabilities
    // ------------------------------------------------------------------------

    #[tokio::test]
    async fn cli_end_to_end_exit_codes_outputs_selectors_and_chaining() {
        let grpc_srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let http_addr = spawn_http_server(|req| {
            if req.starts_with("POST /login") {
                (
                    200,
                    vec![("Content-Type", "application/json".to_string())],
                    r#"{"token":"chained-http-tok","user":"Ada"}"#.to_string(),
                )
            } else {
                // Echo request path and X-From-Grpc header back as JSON
                let first_line = req.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                let header_val = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("x-from-grpc:"))
                    .and_then(|l| l.split_once(':'))
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default();
                let body = serde_json::json!({
                    "path": path,
                    "x_from_grpc": header_val
                })
                .to_string();
                (
                    200,
                    vec![("Content-Type", "application/json".to_string())],
                    body,
                )
            }
        })
        .await;

        let tmp = TempDir::new().unwrap();
        let doc_path = tmp.path().join("suite.http");
        let doc_content = format!(
            r#"@http_host = http://{http_addr}
@grpc_host = {grpc_addr}

### 1. HTTP Login
# @name login
POST {{{{http_host}}}}/login
Content-Type: application/json

{{"user":"Ada"}}

### 2. HTTP -> gRPC SayHello
# @name hello
# @assert status == OK
# @assert status == 0
# @assert header x-shared-meta == from-trailer
# @assert header x-trace-bin == AQID
# @assert body $.message == "Hello, Ada!"
# @assert duration < 5000
GRPC {{{{grpc_host}}}}/nuntio.test.v1.EchoService/SayHello
authorization: Bearer {{{{login.response.body.$.token}}}}
x-request-id: req-chain-1

{{
  "name": "{{{{login.response.body.$.user}}}}"
}}

### 3. gRPC -> HTTP
# @name http_after_grpc
# @assert status == 200
# @assert body $.x_from_grpc == "from-trailer"
GET {{{{http_host}}}}/greet/{{{{hello.response.body.$.requestId}}}}
X-From-Grpc: {{{{hello.response.headers.x-shared-meta}}}}

### 4. gRPC -> gRPC
# @name grpc_after_grpc
# @assert status == OK
# @assert body $.text == "Hello, Ada!"
GRPC {{{{grpc_host}}}}/nuntio.test.v1.EchoService/Echo

{{
  "text": "{{{{hello.response.body.$.message}}}}"
}}

### 5. Expected Non-OK
# @name expected_not_found
# @assert status == NOT_FOUND
# @assert status == 5
# @assert status >= 5
# @assert body $.message !exists
GRPC {{{{grpc_host}}}}/nuntio.test.v1.EchoService/Fail

{{
  "code": 5,
  "message": "entity 42 missing"
}}

### 6. Failing Assertion
# @name bad_assert
# @assert status == OK
GRPC {{{{grpc_host}}}}/nuntio.test.v1.EchoService/Fail

{{
  "code": 5,
  "message": "not ok"
}}

### 7. Non-OK Prereq Without Assert
# @name unasserted_fail
GRPC {{{{grpc_host}}}}/nuntio.test.v1.EchoService/Fail

{{
  "code": 7,
  "message": "denied"
}}

### 8. Depends on Unasserted Failing gRPC
# @name depends_on_fail
GRPC {{{{grpc_host}}}}/nuntio.test.v1.EchoService/SayHello

{{
  "name": "{{{{unasserted_fail.response.status}}}}"
}}

### 9. Depends on Expected Non-OK With Passing Assert
# @name depends_on_expected_fail
# @assert status == OK
# @assert body $.message == "Hello, NOT_FOUND!"
GRPC {{{{grpc_host}}}}/nuntio.test.v1.EchoService/SayHello

{{
  "name": "{{{{expected_not_found.response.status}}}}"
}}

### 10. Unsupported Client-Streaming Method
# @name stream_rpc
GRPC {{{{grpc_host}}}}/nuntio.test.v1.EchoService/ClientStream

{{}}
"#,
            grpc_addr = grpc_srv.addr
        );
        fs::write(&doc_path, &doc_content).unwrap();
        let doc = doc_path.to_str().unwrap();

        // 1. Capabilities command
        let caps_out = run_cli(&["capabilities", "--json"], &tmp, None).await;
        assert_eq!(caps_out.status.code(), Some(exit_code::OK as i32));
        let caps: serde_json::Value = serde_json::from_slice(&caps_out.stdout).unwrap();
        assert_eq!(caps["protocols"], serde_json::json!(["http", "grpc"]));
        assert_eq!(caps["stdio_versions"], serde_json::json!([1, 2]));
        assert_eq!(caps["features"]["grpc"]["unary"], true);
        assert_eq!(caps["features"]["grpc"]["server_streaming"], true);
        assert_eq!(caps["features"]["grpc"]["reflection"], true);
        assert_eq!(caps["features"]["grpc"]["streaming"], false);

        // 2. `nuntio list` shows GRPC label
        let list_out = run_cli(&["list", doc], &tmp, None).await;
        assert_eq!(list_out.status.code(), Some(exit_code::OK as i32));
        let list_stdout = String::from_utf8_lossy(&list_out.stdout);
        assert!(list_stdout.contains("GRPC"), "list output: {list_stdout}");

        // 3. HTTP -> gRPC (--name selector + --line + file:line + --output body -> exit 0)
        let out_hello = run_cli(&["run", doc, "--name", "hello"], &tmp, None).await;
        assert_eq!(
            out_hello.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&out_hello.stderr)
        );
        let hello_json: serde_json::Value = serde_json::from_slice(&out_hello.stdout).unwrap();
        assert_eq!(hello_json["message"], "Hello, Ada!");

        let hello_line = doc_content
            .lines()
            .position(|l| l.starts_with("GRPC {{grpc_host}}/nuntio.test.v1.EchoService/SayHello"))
            .unwrap()
            + 1;
        let out_by_line = run_cli(
            &[
                "run",
                doc,
                "--line",
                &hello_line.to_string(),
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(out_by_line.status.code(), Some(exit_code::OK as i32));
        let file_colon_line = format!("{doc}:{hello_line}");
        let out_file_line = run_cli(&["run", &file_colon_line, "--no-history"], &tmp, None).await;
        assert_eq!(out_file_line.status.code(), Some(exit_code::OK as i32));

        // 4. gRPC -> HTTP chaining (--output json)
        let out_g2h = run_cli(
            &["run", doc, "http_after_grpc", "--output", "json"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_g2h.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&out_g2h.stderr)
        );
        let g2h_doc: serde_json::Value = serde_json::from_slice(&out_g2h.stdout).unwrap();
        let g2h_body: serde_json::Value =
            serde_json::from_str(g2h_doc["response"]["body"]["data"].as_str().unwrap()).unwrap();
        assert_eq!(g2h_body["path"], "/greet/req-chain-1");
        assert_eq!(g2h_body["x_from_grpc"], "from-trailer");

        // 5. gRPC -> gRPC chaining + `--output json` schema v2
        let out_g2g = run_cli(
            &["run", doc, "--index", "4", "--output", "json"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_g2g.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&out_g2g.stderr)
        );
        let g2g_doc: serde_json::Value = serde_json::from_slice(&out_g2g.stdout).unwrap();
        assert_eq!(g2g_doc["version"], 2);
        assert_eq!(g2g_doc["protocol"], "grpc");
        assert_eq!(g2g_doc["response"]["status"]["code"], 0);
        assert_eq!(g2g_doc["response"]["status"]["name"], "OK");
        let g2g_body: serde_json::Value =
            serde_json::from_str(g2g_doc["response"]["body"]["data"].as_str().unwrap()).unwrap();
        assert_eq!(g2g_body["text"], "Hello, Ada!");

        // 6. `--output jsonl` emits v2 records (headers, chunk, end)
        let out_jsonl = run_cli(&["run", doc, "hello", "--output", "jsonl"], &tmp, None).await;
        assert_eq!(out_jsonl.status.code(), Some(exit_code::OK as i32));
        let lines: Vec<serde_json::Value> = String::from_utf8_lossy(&out_jsonl.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0]["version"], 2);
        assert_eq!(lines[0]["protocol"], "grpc");
        assert_eq!(lines[0]["type"], "headers");
        assert_eq!(lines[1]["type"], "chunk");
        assert_eq!(lines[2]["type"], "end");
        assert_eq!(lines[2]["state"], "closed");
        assert_eq!(lines[2]["grpc_status"], 0);
        assert_eq!(lines[2]["grpc_status_name"], "OK");

        // 7. Completed non-OK without `--fail-on-http-error` -> exit 0, empty stdout body, status on stderr
        let out_nf = run_cli(&["run", doc, "expected_not_found"], &tmp, None).await;
        assert_eq!(out_nf.status.code(), Some(exit_code::OK as i32));
        assert!(out_nf.stdout.is_empty());
        let nf_stderr = String::from_utf8_lossy(&out_nf.stderr);
        assert!(nf_stderr.contains("NOT_FOUND"), "stderr: {nf_stderr}");

        // 8. Completed non-OK WITH `--fail-on-http-error` -> exit 4
        let out_nf_fail = run_cli(
            &["run", doc, "expected_not_found", "--fail-on-http-error"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_nf_fail.status.code(),
            Some(exit_code::STATUS_ERROR as i32)
        );

        // 9. Assertion failure -> exit 6
        let out_assert_fail = run_cli(&["run", doc, "bad_assert"], &tmp, None).await;
        assert_eq!(
            out_assert_fail.status.code(),
            Some(exit_code::ASSERTION_FAILED as i32)
        );

        // 10. Non-OK prerequisite without assertions aborts chain
        let out_prereq_fail = run_cli(&["run", doc, "depends_on_fail"], &tmp, None).await;
        assert_ne!(out_prereq_fail.status.code(), Some(exit_code::OK as i32));

        // 11. Non-OK prerequisite WITH passing assertion succeeds chain!
        let out_prereq_ok = run_cli(&["run", doc, "depends_on_expected_fail"], &tmp, None).await;
        assert_eq!(
            out_prereq_ok.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&out_prereq_ok.stderr)
        );

        // 12. `--no-deps` refuses unresolved chain dependency (exit 2)
        let out_nodeps = run_cli(&["run", doc, "hello", "--no-deps"], &tmp, None).await;
        assert_eq!(
            out_nodeps.status.code(),
            Some(exit_code::INVALID_INPUT as i32)
        );

        // 13. Unsupported client-streaming RPC rejected with exit 2
        let out_stream = run_cli(&["run", doc, "stream_rpc"], &tmp, None).await;
        assert_eq!(
            out_stream.status.code(),
            Some(exit_code::INVALID_INPUT as i32)
        );
        assert!(String::from_utf8_lossy(&out_stream.stderr).contains(
            "Client-streaming and bidirectional-streaming gRPC methods are not supported yet."
        ));

        // 14. `--transport curl` rejected on gRPC target AND on HTTP target with gRPC prerequisite (exit 2)
        let out_curl_direct = run_cli(
            &["run", doc, "expected_not_found", "--transport", "curl"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_curl_direct.status.code(),
            Some(exit_code::INVALID_INPUT as i32)
        );
        let out_curl_prereq = run_cli(
            &["run", doc, "http_after_grpc", "--transport", "curl"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_curl_prereq.status.code(),
            Some(exit_code::INVALID_INPUT as i32)
        );

        // 15. `nuntio load` rejects direct gRPC, scenario with gRPC, and load-mix with gRPC (exit 2)
        let load_doc = tmp.path().join("load_grpc.http");
        fs::write(
            &load_doc,
            format!(
                r#"### Direct
# @name g1
GRPC {addr}/nuntio.test.v1.EchoService/SayHello

{{}}

### Scenario
# @scenario sc1
# @steps g1

### Mix
# @load-mix sc1
"#,
                addr = grpc_srv.addr
            ),
        )
        .unwrap();
        let load_path = load_doc.to_str().unwrap();
        for target in ["g1", "sc1", "Mix"] {
            let l_out = run_cli(&["load", load_path, target], &tmp, None).await;
            assert_eq!(
                l_out.status.code(),
                Some(exit_code::INVALID_INPUT as i32),
                "load target {target} stderr: {}",
                String::from_utf8_lossy(&l_out.stderr)
            );
        }

        // 16. History records protocol='grpc' and grpc_status separately; HTTP --status 5 does NOT match gRPC NOT_FOUND(5)!
        let paths = AppPaths {
            config_dir: tmp.path().join("_cfg"),
            data_dir: tmp.path().join("_data"),
            state_dir: tmp.path().join("_state"),
            cache_dir: tmp.path().join("_cache"),
        };
        let store = HistoryStore::open(&paths).unwrap();
        let all_rows = store
            .query_executions(&HistoryQuery {
                limit: 50,
                ..Default::default()
            })
            .unwrap();
        assert!(
            all_rows
                .iter()
                .any(|r| r.protocol == Protocol::Grpc && r.grpc_status == Some(0))
        );
        assert!(all_rows.iter().any(|r| r.protocol == Protocol::Grpc
            && r.grpc_status == Some(5)
            && r.status != Some(5)));
        let status_5_rows = store
            .query_executions(&HistoryQuery {
                status: Some(5),
                limit: 50,
                ..Default::default()
            })
            .unwrap();
        assert!(
            status_5_rows.is_empty(),
            "HTTP --status 5 filter must not match gRPC NOT_FOUND (5)"
        );

        // 17. `--no-history` does not insert new row
        let before_count = all_rows.len();
        let out_no_hist = run_cli(
            &["run", doc, "expected_not_found", "--no-history"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(out_no_hist.status.code(), Some(exit_code::OK as i32));
        let after_count = store
            .query_executions(&HistoryQuery {
                limit: 50,
                ..Default::default()
            })
            .unwrap()
            .len();
        assert_eq!(after_count, before_count);

        // 18. Unreachable endpoint -> exit 3 (TRANSPORT_FAILURE)
        let bad_ep = tmp.path().join("unreachable.http");
        fs::write(
            &bad_ep,
            "GRPC 127.0.0.1:1/nuntio.test.v1.EchoService/SayHello\n\n{}\n",
        )
        .unwrap();
        let out_unreach = run_cli(
            &["run", bad_ep.to_str().unwrap(), "--timeout", "1000ms"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_unreach.status.code(),
            Some(exit_code::TRANSPORT_FAILURE as i32)
        );

        grpc_srv.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_grpc_broken_stdout_pipe_returns_exit_code_5() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let tmp = TempDir::new().unwrap();
        let doc = tmp.path().join("big_grpc.http");
        let big_text = "x".repeat(256 * 1024);
        fs::write(
            &doc,
            format!(
                "GRPC {}/nuntio.test.v1.EchoService/Echo\n\n{{\"text\":\"{big_text}\"}}\n",
                srv.addr
            ),
        )
        .unwrap();

        let mut child = Command::new(nuntio_bin())
            .args(["run", doc.to_str().unwrap(), "--no-history"])
            .env("NUNTIO_CONFIG_DIR", tmp.path().join("_cfg"))
            .env("NUNTIO_DATA_DIR", tmp.path().join("_data"))
            .env("NUNTIO_STATE_DIR", tmp.path().join("_state"))
            .env("NUNTIO_CACHE_DIR", tmp.path().join("_cache"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        // Drop stdout reader immediately so writing the large response hits EPIPE -> exit 5
        drop(child.stdout.take());

        let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
            .await
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit_code::OUTPUT_FAILED as i32),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        srv.shutdown().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_grpc_sigint_cancels_with_exit_code_130() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let tmp = TempDir::new().unwrap();
        let doc = tmp.path().join("slow_grpc.http");
        fs::write(
            &doc,
            format!(
                "GRPC {}/nuntio.test.v1.EchoService/Slow\n\n{{\"delayMs\":5000,\"label\":\"cancel-me\"}}\n",
                srv.addr
            ),
        )
        .unwrap();

        let child = Command::new(nuntio_bin())
            .args([
                "run",
                doc.to_str().unwrap(),
                "--output",
                "json",
                "--no-history",
            ])
            .env("NUNTIO_CONFIG_DIR", tmp.path().join("_cfg"))
            .env("NUNTIO_DATA_DIR", tmp.path().join("_data"))
            .env("NUNTIO_STATE_DIR", tmp.path().join("_state"))
            .env("NUNTIO_CACHE_DIR", tmp.path().join("_cache"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();

        // Wait deterministically until the server actually receives the unary Slow RPC
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while srv.stats.unary_calls.load(Ordering::SeqCst) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for Slow RPC to reach server"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        let kill_status = Command::new("kill")
            .args(["-INT", &pid.to_string()])
            .status()
            .unwrap();
        assert!(kill_status.success());

        let output = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
            .await
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(exit_code::CANCELLED as i32),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        srv.shutdown().await;
    }

    // ------------------------------------------------------------------------
    // 21.7 Stdio v1/v2 compatibility via real binary
    // ------------------------------------------------------------------------

    #[tokio::test]
    async fn stdio_transport_v2_ok_non_ok_and_errors() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let tmp = TempDir::new().unwrap();

        // 1. Successful v2 request
        let ok_req = serde_json::json!({
            "version": 2,
            "protocol": "grpc",
            "target": {
                "authority": srv.addr.to_string(),
                "security": "plaintext",
                "service": ECHO_SERVICE_NAME,
                "method": "SayHello"
            },
            "metadata": [
                { "name": "x-request-id", "value": "stdio-1" }
            ],
            "body": { "encoding": "base64", "data": STANDARD.encode(r#"{"name":"Stdio"}"#) },
            "timeout_ms": 5000
        });
        let out_ok = run_cli(
            &["transport", "--stdio"],
            &tmp,
            Some(ok_req.to_string().as_bytes()),
        )
        .await;
        assert_eq!(out_ok.status.code(), Some(exit_code::OK as i32));
        let recs: Vec<serde_json::Value> = String::from_utf8_lossy(&out_ok.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[0]["version"], 2);
        assert_eq!(recs[0]["protocol"], "grpc");
        assert_eq!(recs[0]["type"], "headers");
        assert_eq!(recs[1]["type"], "chunk");
        let chunk_bytes = STANDARD.decode(recs[1]["data"].as_str().unwrap()).unwrap();
        let body_json: serde_json::Value = serde_json::from_slice(&chunk_bytes).unwrap();
        assert_eq!(body_json["message"], "Hello, Stdio!");
        assert_eq!(recs[2]["type"], "end");
        assert_eq!(recs[2]["state"], "closed");
        assert_eq!(recs[2]["grpc_status"], 0);
        assert_eq!(recs[2]["grpc_status_name"], "OK");
        assert!(
            recs[2]["trailers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["name"] == "x-shared-meta" && t["value"] == "from-trailer")
        );

        // 2. Non-OK completed v2 response
        let fail_req = serde_json::json!({
            "version": 2,
            "protocol": "grpc",
            "target": {
                "authority": srv.addr.to_string(),
                "security": "plaintext",
                "service": ECHO_SERVICE_NAME,
                "method": "Fail"
            },
            "metadata": [],
            "body": { "encoding": "base64", "data": STANDARD.encode(r#"{"code":5,"message":"missing item"}"#) },
            "timeout_ms": 5000
        });
        let out_fail = run_cli(
            &["transport", "--stdio"],
            &tmp,
            Some(fail_req.to_string().as_bytes()),
        )
        .await;
        assert_eq!(out_fail.status.code(), Some(exit_code::OK as i32));
        let fail_recs: Vec<serde_json::Value> = String::from_utf8_lossy(&out_fail.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(fail_recs.len(), 2); // headers + end (no chunk for empty non-OK body)
        assert_eq!(fail_recs[1]["state"], "closed");
        assert_eq!(fail_recs[1]["grpc_status"], 5);
        assert_eq!(fail_recs[1]["grpc_status_name"], "NOT_FOUND");
        assert_eq!(fail_recs[1]["grpc_message"], "missing item");

        // 3. Invalid v2 protocol mismatch (HTTP sent as v2) emits v2 error record
        let bad_proto = serde_json::json!({
            "version": 2,
            "protocol": "http",
            "method": "GET",
            "url": "http://127.0.0.1:1"
        });
        let out_bad = run_cli(
            &["transport", "--stdio"],
            &tmp,
            Some(bad_proto.to_string().as_bytes()),
        )
        .await;
        assert_eq!(out_bad.status.code(), Some(exit_code::INVALID_INPUT as i32));
        let bad_rec: serde_json::Value =
            serde_json::from_str(String::from_utf8_lossy(&out_bad.stdout).trim()).unwrap();
        assert_eq!(bad_rec["version"], 2);
        assert_eq!(bad_rec["protocol"], "grpc");
        assert_eq!(bad_rec["state"], "error");
        assert_eq!(bad_rec["code"], "invalid_request");

        srv.shutdown().await;
    }

    // ------------------------------------------------------------------------
    // 21.8 Privacy: non-JWT sentinel secrets never leaked in diagnostics,
    //      assertions, structured metadata, or history; raw body output documented
    // ------------------------------------------------------------------------

    #[tokio::test]
    async fn privacy_redacts_non_jwt_sentinels_across_outputs_assertions_and_history() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let tmp = TempDir::new().unwrap();
        let sentinel = "nuntio_nonjwt_sentinel_918273645";
        let sentinel_b64 = STANDARD.encode(sentinel);

        // Enable header/body history retention in config to verify sensitive metadata STILL stays redacted!
        let cfg_dir = tmp.path().join("_cfg");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(
            cfg_dir.join("config.toml"),
            "[history]\nstore_headers = true\nstore_request_body = false\nstore_response_body = false\n",
        )
        .unwrap();

        let doc_path = tmp.path().join("privacy.http");
        fs::write(
            &doc_path,
            format!(
                r#"@api_secret = {sentinel}

### Fail with secret echoed in server message and failing assertion
# @name secret_fail
# @assert status == OK
# @assert header x-fail-trailer == "wrong-{sentinel}"
GRPC {addr}/nuntio.test.v1.EchoService/Fail
authorization: Token {{{{api_secret}}}}
x-secret-bin: {sentinel_b64}

{{
  "code": 7,
  "message": "denied for {sentinel}",
  "trailerKey": "x-api-token",
  "trailerValue": "{sentinel}"
}}

### Explicit raw application body output carries response data as documented
# @name raw_body_ok
GRPC {addr}/nuntio.test.v1.EchoService/Echo

{{
  "text": "app-response-data-{sentinel}"
}}
"#,
                addr = srv.addr
            ),
        )
        .unwrap();
        let doc = doc_path.to_str().unwrap();

        // 1. JSON output + stderr on failing assertion + server message containing sentinel
        let out_json = run_cli(&["run", doc, "secret_fail", "--output", "json"], &tmp, None).await;
        assert_eq!(
            out_json.status.code(),
            Some(exit_code::ASSERTION_FAILED as i32)
        );
        let stdout_str = String::from_utf8_lossy(&out_json.stdout);
        let stderr_str = String::from_utf8_lossy(&out_json.stderr);
        assert!(
            !stdout_str.contains(sentinel) && !stdout_str.contains(&sentinel_b64),
            "sentinel leaked in JSON stdout: {stdout_str}"
        );
        assert!(
            !stderr_str.contains(sentinel) && !stderr_str.contains(&sentinel_b64),
            "sentinel leaked in stderr: {stderr_str}"
        );

        // 2. Check persisted SQLite history database does NOT contain sentinel anywhere!
        let db_path = tmp.path().join("_data").join("history.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let mut stmt = conn
            .prepare("SELECT error_message, sanitized_url, assertions_json FROM executions")
            .unwrap();
        let rows: Vec<String> = stmt
            .query_map([], |r| {
                let a: Option<String> = r.get(0)?;
                let b: String = r.get(1)?;
                let c: Option<String> = r.get(2)?;
                Ok(format!(
                    "{} {} {}",
                    a.unwrap_or_default(),
                    b,
                    c.unwrap_or_default()
                ))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert!(!rows.is_empty());
        for row_dump in &rows {
            assert!(
                !row_dump.contains(sentinel) && !row_dump.contains(&sentinel_b64),
                "sentinel leaked in executions table: {row_dump}"
            );
        }
        let mut hstmt = conn
            .prepare("SELECT name, value FROM execution_headers")
            .unwrap();
        let hrows: Vec<String> = hstmt
            .query_map([], |r| {
                let n: String = r.get(0)?;
                let v: String = r.get(1)?;
                Ok(format!("{n}: {v}"))
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        for hdump in &hrows {
            assert!(
                !hdump.contains(sentinel) && !hdump.contains(&sentinel_b64),
                "sentinel leaked in execution_headers table: {hdump}"
            );
        }

        // 3. Explicit raw `--output body` preserves canonical application JSON body without mutating it
        let out_raw = run_cli(&["run", doc, "raw_body_ok", "--output", "body"], &tmp, None).await;
        assert_eq!(out_raw.status.code(), Some(exit_code::OK as i32));
        let raw_json: serde_json::Value = serde_json::from_slice(&out_raw.stdout).unwrap();
        assert_eq!(raw_json["text"], format!("app-response-data-{sentinel}"));

        srv.shutdown().await;
    }

    // ------------------------------------------------------------------------
    // Local `.proto` and binary protoset support (reflection-disabled server)
    // ------------------------------------------------------------------------

    #[tokio::test]
    async fn local_proto_and_protoset_execute_against_reflection_disabled_server_cli_and_stdio() {
        let srv = start_test_server(TestServerConfig {
            reflection: ReflectionMode::Disabled,
            ..Default::default()
        })
        .await
        .unwrap();

        let tmp = TempDir::new().unwrap();
        let fixture_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("grpc");
        let echo_proto = fixture_dir.join("echo.proto");
        let admin_proto = fixture_dir.join("extra.proto");

        // Compile fixture protos to a precompiled binary protoset (.pb) in pure Rust
        let fds = protox::compile([&echo_proto, &admin_proto], [&fixture_dir]).unwrap();
        let protoset_path = tmp.path().join("services.pb");
        fs::write(&protoset_path, fds.encode_to_vec()).unwrap();

        // 0. Capabilities advertise proto_files and protoset
        let cap_out = run_cli(&["capabilities", "--json"], &tmp, None).await;
        assert_eq!(cap_out.status.code(), Some(exit_code::OK as i32));
        let caps: serde_json::Value = serde_json::from_slice(&cap_out.stdout).unwrap();
        assert_eq!(caps["features"]["grpc"]["proto_files"], true);
        assert_eq!(caps["features"]["grpc"]["protoset"], true);

        // 1. Direct Executor execution with local `.proto` + import dir (zero reflection!)
        let executor = Executor::new().unwrap();
        let (_cancel, rx) = CancelHandle::new();
        let proto_req = ResolvedRequest::grpc_with_schema(
            Some("hello_proto".into()),
            parse_grpc_target(&format!("{}/{}/SayHello", srv.addr, ECHO_SERVICE_NAME)).unwrap(),
            GrpcSchemaConfig {
                proto_files: vec![echo_proto.clone()],
                import_paths: vec![fixture_dir.clone()],
                protoset_files: vec![],
            },
            vec![],
            br#"{"name":"ProtoAda"}"#.to_vec(),
        );
        let mut s_proto = executor
            .execute(&proto_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let body_proto = collect_stream_body(&mut s_proto).await.unwrap();
        let json_proto: serde_json::Value = serde_json::from_slice(&body_proto).unwrap();
        assert_eq!(json_proto["message"], "Hello, ProtoAda!");
        assert_eq!(srv.stats.reflection_v1_calls.load(Ordering::SeqCst), 0);
        assert_eq!(srv.stats.reflection_v1alpha_calls.load(Ordering::SeqCst), 0);

        // 2. Direct Executor execution with binary `.protoset` (including nested AdminService!)
        let pset_req = ResolvedRequest::grpc_with_schema(
            Some("admin_pset".into()),
            parse_grpc_target(&format!("{}/{}/GetInfo", srv.addr, ADMIN_SERVICE_NAME)).unwrap(),
            GrpcSchemaConfig {
                proto_files: vec![],
                import_paths: vec![],
                protoset_files: vec![protoset_path.clone()],
            },
            vec![],
            br#"{"component":"protoset-core"}"#.to_vec(),
        );
        let mut s_pset = executor
            .execute(&pset_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let body_pset = collect_stream_body(&mut s_pset).await.unwrap();
        let json_pset: serde_json::Value = serde_json::from_slice(&body_pset).unwrap();
        assert_eq!(json_pset["component"], "protoset-core");
        assert_eq!(json_pset["detail"]["label"], "admin:protoset-core");

        // 3. CLI `nuntio run` with `# @proto` / `# @proto-import` (including ### Shared + chaining)
        //    and `# @protoset` against the reflection-disabled server
        let http_doc = tmp.path().join("local_schemas.http");
        let echo_proto_str = echo_proto.to_string_lossy().replace('\\', "/");
        let admin_proto_str = admin_proto.to_string_lossy().replace('\\', "/");
        let fixture_dir_str = fixture_dir.to_string_lossy().replace('\\', "/");
        let protoset_str = protoset_path.to_string_lossy().replace('\\', "/");
        fs::write(
            &http_doc,
            format!(
                r#"@grpc_host = {addr}

### Shared
# @proto {echo_proto_str}
# @proto-import {fixture_dir_str}

### 1. Hello via shared @proto
# @name hello_local
# @assert status == OK
# @assert body $.message == "Hello, Local!"
GRPC {{{{grpc_host}}}}/{ECHO_SERVICE_NAME}/SayHello

{{"name": "Local"}}

### 2. Chained Admin via block @proto + shared @proto-import
# @name admin_chained
# @proto {admin_proto_str}
# @assert status == OK
# @assert body $.detail.label == "admin:Hello, Local!"
GRPC {{{{grpc_host}}}}/{ADMIN_SERVICE_NAME}/GetInfo

{{"component": "{{{{hello_local.response.body.$.message}}}}"}}

### 3. Client-streaming rejected offline via local @proto
# @name stream_local
GRPC 127.0.0.1:1/{ECHO_SERVICE_NAME}/ClientStream

{{}}
"#,
                addr = srv.addr,
            ),
        )
        .unwrap();

        let doc_str = http_doc.to_str().unwrap();
        let out_chain = run_cli(
            &["run", doc_str, "admin_chained", "--no-history"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_chain.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&out_chain.stderr)
        );
        let out_json: serde_json::Value = serde_json::from_slice(&out_chain.stdout).unwrap();
        assert_eq!(out_json["detail"]["label"], "admin:Hello, Local!");

        // Client-streaming method is rejected offline BEFORE attempting to connect to 127.0.0.1:1 -> exit code 2!
        let out_stream = run_cli(
            &["run", doc_str, "stream_local", "--no-history"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_stream.status.code(),
            Some(exit_code::INVALID_INPUT as i32)
        );
        assert!(String::from_utf8_lossy(&out_stream.stderr).contains(
            "Client-streaming and bidirectional-streaming gRPC methods are not supported yet."
        ));

        // 4. Plain .http file (no directives) executed with CLI `--proto` / `--proto-import` and `--protoset`
        let plain_doc = tmp.path().join("plain_grpc.http");
        fs::write(
            &plain_doc,
            format!(
                r#"### Plain Hello
# @name plain_hello
# @assert status == OK
GRPC {addr}/{ECHO_SERVICE_NAME}/SayHello

{{"name": "CliFlag"}}

### Plain HTTP
# @name plain_http
GET http://127.0.0.1:1/unused
"#,
                addr = srv.addr,
            ),
        )
        .unwrap();
        let plain_str = plain_doc.to_str().unwrap();

        // Fails without reflection or local schema -> exit code 3 (reflection failure)
        let out_no_schema = run_cli(
            &["run", plain_str, "plain_hello", "--no-history"],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_no_schema.status.code(),
            Some(exit_code::TRANSPORT_FAILURE as i32)
        );

        // Succeeds with CLI `--proto` + `--proto-import`
        let out_cli_proto = run_cli(
            &[
                "run",
                plain_str,
                "plain_hello",
                "--proto",
                echo_proto.to_str().unwrap(),
                "--proto-import",
                fixture_dir.to_str().unwrap(),
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_cli_proto.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&out_cli_proto.stderr)
        );
        let j1: serde_json::Value = serde_json::from_slice(&out_cli_proto.stdout).unwrap();
        assert_eq!(j1["message"], "Hello, CliFlag!");

        // Succeeds with CLI `--protoset`
        let out_cli_pset = run_cli(
            &[
                "run",
                plain_str,
                "plain_hello",
                "--protoset",
                protoset_path.to_str().unwrap(),
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(out_cli_pset.status.code(), Some(exit_code::OK as i32));
        let j2: serde_json::Value = serde_json::from_slice(&out_cli_pset.stdout).unwrap();
        assert_eq!(j2["message"], "Hello, CliFlag!");

        // CLI `--proto` on an HTTP-only request fails with exit code 2
        let out_http_flag = run_cli(
            &[
                "run",
                plain_str,
                "plain_http",
                "--proto",
                echo_proto.to_str().unwrap(),
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_http_flag.status.code(),
            Some(exit_code::INVALID_INPUT as i32)
        );

        // CLI `--proto-import` without `--proto` or `# @proto` fails with exit code 2
        let out_orphan_import = run_cli(
            &[
                "run",
                plain_str,
                "plain_hello",
                "--proto-import",
                fixture_dir.to_str().unwrap(),
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_orphan_import.status.code(),
            Some(exit_code::INVALID_INPUT as i32)
        );

        // 5. Stdio v2 with `schema` (both `.proto` and `.protoset`) works against reflection-disabled server
        let stdio_proto_req = serde_json::json!({
            "version": 2,
            "protocol": "grpc",
            "target": {
                "authority": srv.addr.to_string(),
                "security": "plaintext",
                "service": ECHO_SERVICE_NAME,
                "method": "SayHello"
            },
            "metadata": [],
            "body": { "encoding": "base64", "data": STANDARD.encode(r#"{"name":"StdioProto"}"#) },
            "timeout_ms": 5000,
            "schema": {
                "proto_files": [echo_proto_str],
                "import_paths": [fixture_dir_str],
                "protoset_files": []
            }
        });
        let stdio_out = run_cli(
            &["transport", "--stdio"],
            &tmp,
            Some(stdio_proto_req.to_string().as_bytes()),
        )
        .await;
        assert_eq!(
            stdio_out.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&stdio_out.stderr)
        );
        let recs: Vec<serde_json::Value> = String::from_utf8_lossy(&stdio_out.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(recs.len(), 3);
        assert_eq!(recs[2]["grpc_status"], 0);
        let chunk_bytes = STANDARD.decode(recs[1]["data"].as_str().unwrap()).unwrap();
        let chunk_json: serde_json::Value = serde_json::from_slice(&chunk_bytes).unwrap();
        assert_eq!(chunk_json["message"], "Hello, StdioProto!");

        let stdio_pset_req = serde_json::json!({
            "version": 2,
            "protocol": "grpc",
            "target": {
                "authority": srv.addr.to_string(),
                "security": "plaintext",
                "service": ADMIN_SERVICE_NAME,
                "method": "GetInfo"
            },
            "body": { "encoding": "base64", "data": STANDARD.encode(r#"{"component":"stdio-pb"}"#) },
            "schema": {
                "protoset_files": [protoset_str]
            }
        });
        let stdio_pset_out = run_cli(
            &["transport", "--stdio"],
            &tmp,
            Some(stdio_pset_req.to_string().as_bytes()),
        )
        .await;
        assert_eq!(stdio_pset_out.status.code(), Some(exit_code::OK as i32));
        let pset_recs: Vec<serde_json::Value> = String::from_utf8_lossy(&stdio_pset_out.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(pset_recs[2]["grpc_status"], 0);
        let pset_chunk = STANDARD
            .decode(pset_recs[1]["data"].as_str().unwrap())
            .unwrap();
        let pset_json: serde_json::Value = serde_json::from_slice(&pset_chunk).unwrap();
        assert_eq!(pset_json["detail"]["label"], "admin:stdio-pb");

        // 6. Missing .proto file, missing service in local schema, and missing Any type fail with exit 2
        let missing_proto = tmp.path().join("missing.proto");
        let out_missing = run_cli(
            &[
                "run",
                plain_str,
                "plain_hello",
                "--proto",
                missing_proto.to_str().unwrap(),
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            out_missing.status.code(),
            Some(exit_code::INVALID_INPUT as i32)
        );

        let missing_svc_req = ResolvedRequest::grpc_with_schema(
            Some("wrong_svc".into()),
            parse_grpc_target(&format!("{}/unknown.Svc/Call", srv.addr)).unwrap(),
            GrpcSchemaConfig {
                proto_files: vec![echo_proto.clone()],
                import_paths: vec![fixture_dir.clone()],
                protoset_files: vec![],
            },
            vec![],
            b"{}".to_vec(),
        );
        let svc_err = executor
            .execute(&missing_svc_req, ExecuteOptions::default(), rx.clone())
            .await
            .err()
            .unwrap();
        assert_eq!(svc_err.kind, TransportErrorKind::InvalidInput);
        assert!(svc_err.message.contains("local protobuf schema"));

        // Response containing an `Any` type absent from local schema fails cleanly without calling reflection
        let any_missing_req = ResolvedRequest::grpc_with_schema(
            Some("any_missing".into()),
            parse_grpc_target(&format!("{}/{}/Echo", srv.addr, ECHO_SERVICE_NAME)).unwrap(),
            GrpcSchemaConfig {
                proto_files: vec![echo_proto.clone()],
                import_paths: vec![fixture_dir.clone()],
                protoset_files: vec![],
            },
            vec![],
            br#"{"text":"__return_unknown_any__"}"#.to_vec(),
        );
        let any_err = executor
            .execute(&any_missing_req, ExecuteOptions::default(), rx.clone())
            .await
            .err()
            .unwrap();
        assert_eq!(any_err.kind, TransportErrorKind::InvalidInput);
        assert!(any_err.message.contains("local protobuf schema"));
        assert_eq!(srv.stats.reflection_v1_calls.load(Ordering::SeqCst), 0);

        // Including the extra `.proto` defining `HiddenPayload` resolves the embedded `Any` locally!
        let unregistered_proto = fixture_dir.join("unregistered.proto");
        let any_present_req = ResolvedRequest::grpc_with_schema(
            Some("any_present".into()),
            parse_grpc_target(&format!("{}/{}/Echo", srv.addr, ECHO_SERVICE_NAME)).unwrap(),
            GrpcSchemaConfig {
                proto_files: vec![echo_proto, unregistered_proto],
                import_paths: vec![fixture_dir],
                protoset_files: vec![],
            },
            vec![],
            br#"{"text":"__return_unknown_any__"}"#.to_vec(),
        );
        let mut s_any = executor
            .execute(&any_present_req, ExecuteOptions::default(), rx)
            .await
            .unwrap();
        let any_body = collect_stream_body(&mut s_any).await.unwrap();
        let any_json: serde_json::Value = serde_json::from_slice(&any_body).unwrap();
        assert_eq!(
            any_json["payload"]["@type"],
            "type.googleapis.com/nuntio.test.hidden.HiddenPayload"
        );
        assert_eq!(any_json["payload"]["secretNote"], "test");
        assert_eq!(srv.stats.reflection_v1_calls.load(Ordering::SeqCst), 0);

        srv.shutdown().await;
    }
}
