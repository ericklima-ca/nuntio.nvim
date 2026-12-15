//! Comprehensive integration tests for first-class server-streaming gRPC support.

#[cfg(feature = "grpc")]
#[path = "common/grpc_server.rs"]
mod grpc_server;

#[cfg(feature = "grpc")]
mod enabled {
    use std::fs;
    use std::net::SocketAddr;
    use std::path::PathBuf;
    use std::process::Stdio;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::process::Command;

    use crate::grpc_server::{
        ECHO_SERVICE_NAME, ReflectionMode, TestServerConfig, start_test_server,
    };
    use nuntio::app::history::{HistoryQuery, HistoryStore};
    use nuntio::app::paths::AppPaths;
    use nuntio::error::exit_code;
    use nuntio::executor::{CancelHandle, ExecuteOptions, Executor};
    use nuntio::grpc::{GrpcTransport, parse_grpc_target};
    use nuntio::native::NativeTransport;
    use nuntio::protocol::{GrpcCode, GrpcSchemaConfig, Protocol, ResponseStatus};
    use nuntio::resolver::{ResolvedHeader, ResolvedRequest};
    use nuntio::transport::{CompletionState, TransportErrorKind};

    fn nuntio_bin() -> &'static str {
        env!("CARGO_BIN_EXE_nuntio")
    }

    fn grpc_stream_request(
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

    async fn run_cli(
        args: &[&str],
        tmp: &tempfile::TempDir,
        extra_env: Option<(&str, &str)>,
    ) -> std::process::Output {
        let cfg_home = tmp.path().join("_cfg");
        let data_home = tmp.path().join("_data");
        let state_home = tmp.path().join("_state");
        let cache_home = tmp.path().join("_cache");
        fs::create_dir_all(&cfg_home).unwrap();
        fs::create_dir_all(&data_home).unwrap();
        fs::create_dir_all(&state_home).unwrap();
        fs::create_dir_all(&cache_home).unwrap();

        let mut cmd = Command::new(nuntio_bin());
        cmd.args(args)
            .env("NUNTIO_CONFIG_DIR", &cfg_home)
            .env("NUNTIO_DATA_DIR", &data_home)
            .env("NUNTIO_STATE_DIR", &state_home)
            .env("NUNTIO_CACHE_DIR", &cache_home)
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY");
        if let Some((k, v)) = extra_env {
            cmd.env(k, v);
        }
        cmd.output().await.expect("failed to execute nuntio binary")
    }

    #[tokio::test]
    async fn server_stream_live_delivery_empty_partial_error_trailers_only_and_cancel() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let executor = Executor::new().unwrap();
        let (_cancel, rx) = CancelHandle::new();

        // 1. Normal 3-message server stream
        let req = grpc_stream_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "ServerStream",
            r#"{"name": "Ada"}"#,
            vec![("x-request-id", "req-stream")],
            false,
        );
        let mut stream = executor
            .execute(&req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        assert!(stream.head().is_grpc_server_stream());
        assert!(
            stream
                .head()
                .headers
                .iter()
                .any(|h| h.name == "x-stream-initial" && h.value == b"started")
        );
        assert!(
            stream
                .head()
                .headers
                .iter()
                .any(|h| h.name == "x-stream-bin" && h.is_binary && h.value == [1, 2, 3])
        );

        let mut messages = Vec::new();
        while let Some(chunk) = stream.next_chunk().await.unwrap() {
            let line = String::from_utf8(chunk.to_vec()).unwrap();
            assert!(line.ends_with('\n'), "expected NDJSON line: {line:?}");
            let val: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            messages.push(val);
        }
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["message"], "Hello #1, Ada!");
        assert_eq!(messages[0]["requestId"], "req-stream-1");
        assert_eq!(messages[1]["message"], "Hello #2, Ada!");
        assert_eq!(messages[2]["message"], "Hello #3, Ada!");
        assert_eq!(stream.state(), CompletionState::Closed);
        assert_eq!(stream.head().status, ResponseStatus::Grpc(GrpcCode::Ok));
        assert_eq!(stream.head().grpc_stream_messages(), Some(3));
        assert!(
            stream
                .head()
                .trailers
                .iter()
                .any(|h| h.name == "x-stream-trailer" && h.value == b"done")
        );
        assert!(
            stream
                .head()
                .trailers
                .iter()
                .any(|h| h.name == "x-shared-meta" && h.value == b"from-trailer")
        );
        assert!(
            stream
                .head()
                .trailers
                .iter()
                .any(|h| h.name == "x-trailer-bin" && h.is_binary && h.value == [4, 5, 6])
        );

        // 2. Live incremental delivery BEFORE stream closes + mid-stream cancellation
        let slow_req = grpc_stream_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "ServerStream",
            r#"{"name": "__slow__"}"#,
            vec![],
            false,
        );
        let (slow_cancel, slow_rx) = CancelHandle::new();
        let started = Instant::now();
        let mut slow_stream = executor
            .execute(&slow_req, ExecuteOptions::default(), slow_rx)
            .await
            .unwrap();
        let first_chunk = slow_stream.next_chunk().await.unwrap().unwrap();
        let elapsed_first = started.elapsed();
        assert!(
            elapsed_first < Duration::from_millis(900),
            "first message must arrive incrementally before 2.25s full stream duration (took {:?})",
            elapsed_first
        );
        let first_val: serde_json::Value =
            serde_json::from_slice(first_chunk.as_ref()).expect("valid JSON");
        assert_eq!(first_val["message"], "Hello #1, slow!");

        // Cancel mid-stream: must terminate promptly without waiting for remaining messages
        let cancel_started = Instant::now();
        slow_cancel.cancel();
        let cancel_err = slow_stream.next_chunk().await.unwrap_err();
        assert_eq!(cancel_err.kind, TransportErrorKind::Cancelled);
        assert_eq!(slow_stream.state(), CompletionState::Cancelled);
        assert!(
            cancel_started.elapsed() < Duration::from_millis(500),
            "mid-stream cancel must return promptly"
        );

        // 3. Zero-message OK stream (`__empty__`)
        let empty_req = grpc_stream_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "ServerStream",
            r#"{"name": "__empty__"}"#,
            vec![],
            false,
        );
        let mut empty_stream = executor
            .execute(&empty_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        assert!(empty_stream.next_chunk().await.unwrap().is_none());
        assert_eq!(empty_stream.state(), CompletionState::Closed);
        assert_eq!(
            empty_stream.head().status,
            ResponseStatus::Grpc(GrpcCode::Ok)
        );
        assert_eq!(empty_stream.head().grpc_stream_messages(), Some(0));
        assert!(
            empty_stream
                .head()
                .trailers
                .iter()
                .any(|h| h.name == "x-stream-count" && h.value == b"0")
        );

        // 4. Partial messages + non-OK terminal status (`__fail_after_2__`)
        let partial_req = grpc_stream_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "ServerStream",
            r#"{"name": "__fail_after_2__"}"#,
            vec![],
            false,
        );
        let mut partial_stream = executor
            .execute(&partial_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let mut partial_msgs = Vec::new();
        while let Some(chunk) = partial_stream.next_chunk().await.unwrap() {
            let v: serde_json::Value = serde_json::from_slice(&chunk).unwrap();
            partial_msgs.push(v);
        }
        assert_eq!(partial_msgs.len(), 2);
        assert_eq!(partial_msgs[0]["message"], "Hello #1, partial!");
        assert_eq!(partial_msgs[1]["message"], "Hello #2, partial!");
        assert_eq!(partial_stream.state(), CompletionState::Closed);
        assert_eq!(
            partial_stream.head().status,
            ResponseStatus::Grpc(GrpcCode::ResourceExhausted)
        );
        assert_eq!(
            partial_stream.head().grpc_message(),
            Some("stream quota exceeded")
        );
        assert_eq!(partial_stream.head().grpc_stream_messages(), Some(2));
        assert!(
            partial_stream
                .head()
                .trailers
                .iter()
                .any(|h| h.name == "x-stream-error" && h.value == b"quota")
        );

        // 5. Trailers-Only immediate error (`__fail_immediate__`)
        let imm_req = grpc_stream_request(
            srv.addr,
            ECHO_SERVICE_NAME,
            "ServerStream",
            r#"{"name": "__fail_immediate__"}"#,
            vec![],
            false,
        );
        let mut imm_stream = executor
            .execute(&imm_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        assert!(imm_stream.next_chunk().await.unwrap().is_none());
        assert_eq!(imm_stream.state(), CompletionState::Closed);
        assert_eq!(
            imm_stream.head().status,
            ResponseStatus::Grpc(GrpcCode::PermissionDenied)
        );
        assert_eq!(imm_stream.head().grpc_message(), Some("stream forbidden"));
        assert_eq!(imm_stream.head().grpc_stream_messages(), Some(0));
        assert!(
            imm_stream
                .head()
                .trailers
                .iter()
                .any(|h| h.name == "x-stream-error" && h.value == b"forbidden")
        );

        // 6. Mid-stream deadline expiration
        let mut timed_stream = executor
            .execute(
                &slow_req,
                ExecuteOptions {
                    timeout: Duration::from_millis(350),
                    ..ExecuteOptions::default()
                },
                rx.clone(),
            )
            .await
            .unwrap();
        let first = timed_stream.next_chunk().await.unwrap().unwrap();
        assert!(!first.is_empty());
        let mut timed_out = false;
        loop {
            match timed_stream.next_chunk().await {
                Ok(Some(_)) => continue,
                Ok(None) => break,
                Err(e) => {
                    assert_eq!(e.kind, TransportErrorKind::Timeout);
                    timed_out = true;
                    break;
                }
            }
        }
        assert!(timed_out, "expected mid-stream deadline timeout");

        // 7. ClientStream & BidiStream still rejected pre-RPC
        for method in ["ClientStream", "BidiStream"] {
            let unsupported =
                grpc_stream_request(srv.addr, ECHO_SERVICE_NAME, method, "{}", vec![], false);
            let err = executor
                .execute(&unsupported, ExecuteOptions::default(), rx.clone())
                .await
                .unwrap_err();
            assert_eq!(err.kind, TransportErrorKind::UnsupportedFeature);
            assert!(err.message.contains("Client-streaming"));
        }
        assert_eq!(srv.stats.streaming_calls.load(Ordering::SeqCst), 0);
        assert!(srv.stats.server_stream_calls.load(Ordering::SeqCst) >= 5);

        srv.shutdown().await;
    }

    #[tokio::test]
    async fn server_stream_tls_v1alpha_and_offline_local_proto() {
        // 1. Trusted TLS server stream
        let tls_srv = start_test_server(TestServerConfig {
            use_tls: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let ca_pem = tls_srv.ca_cert_pem.clone().unwrap();
        let trusted_transport = GrpcTransport::with_ca_certificates_pem(vec![ca_pem]);
        let executor =
            Executor::with_native_and_grpc(NativeTransport::new().unwrap(), trusted_transport);
        let (_c, rx) = CancelHandle::new();

        let tls_req = grpc_stream_request(
            tls_srv.addr,
            ECHO_SERVICE_NAME,
            "ServerStream",
            r#"{"name": "TLS"}"#,
            vec![],
            true,
        );
        let mut tls_stream = executor
            .execute(&tls_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let mut count = 0;
        while let Some(chunk) = tls_stream.next_chunk().await.unwrap() {
            let v: serde_json::Value = serde_json::from_slice(&chunk).unwrap();
            count += 1;
            assert_eq!(v["message"], format!("Hello #{count}, TLS!"));
        }
        assert_eq!(count, 3);
        assert_eq!(tls_stream.head().status, ResponseStatus::Grpc(GrpcCode::Ok));
        tls_srv.shutdown().await;

        // 2. Reflection v1alpha-only fallback
        let v1a_srv = start_test_server(TestServerConfig {
            reflection: ReflectionMode::V1AlphaOnly,
            ..Default::default()
        })
        .await
        .unwrap();
        let plain_exec = Executor::new().unwrap();
        let v1a_req = grpc_stream_request(
            v1a_srv.addr,
            ECHO_SERVICE_NAME,
            "ServerStream",
            r#"{"name": "V1Alpha"}"#,
            vec![],
            false,
        );
        let mut v1a_stream = plain_exec
            .execute(&v1a_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let mut v1a_count = 0;
        while v1a_stream.next_chunk().await.unwrap().is_some() {
            v1a_count += 1;
        }
        assert_eq!(v1a_count, 3);
        assert!(
            v1a_srv
                .stats
                .reflection_v1alpha_calls
                .load(Ordering::SeqCst)
                > 0
        );
        v1a_srv.shutdown().await;

        // 3. Offline local .proto against reflection-disabled server
        let no_refl_srv = start_test_server(TestServerConfig {
            reflection: ReflectionMode::Disabled,
            ..Default::default()
        })
        .await
        .unwrap();
        let fixtures_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/grpc");
        let local_req = ResolvedRequest::grpc_with_schema(
            Some("offline_stream".into()),
            parse_grpc_target(&format!(
                "{}/{}/ServerStream",
                no_refl_srv.addr, ECHO_SERVICE_NAME
            ))
            .unwrap(),
            GrpcSchemaConfig {
                proto_files: vec![fixtures_dir.join("echo.proto")],
                import_paths: vec![fixtures_dir],
                protoset_files: vec![],
            },
            vec![],
            br#"{"name": "Offline"}"#.to_vec(),
        );
        let mut local_stream = plain_exec
            .execute(&local_req, ExecuteOptions::default(), rx.clone())
            .await
            .unwrap();
        let mut local_msgs = Vec::new();
        while let Some(chunk) = local_stream.next_chunk().await.unwrap() {
            local_msgs.push(serde_json::from_slice::<serde_json::Value>(&chunk).unwrap());
        }
        assert_eq!(local_msgs.len(), 3);
        assert_eq!(local_msgs[2]["message"], "Hello #3, Offline!");
        assert_eq!(
            no_refl_srv.stats.reflection_v1_calls.load(Ordering::SeqCst),
            0
        );
        no_refl_srv.shutdown().await;
    }

    #[tokio::test]
    async fn server_stream_cli_outputs_assertions_chaining_history_and_exit_codes() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let doc_path = tmp.path().join("stream.http");
        fs::write(
            &doc_path,
            format!(
                r#"@grpc_host = {addr}

### 1. Stream greetings
# @name stream_hello
# @assert status == OK
# @assert header x-stream-initial == started
# @assert header x-stream-trailer == done
# @assert header x-shared-meta == from-trailer
# @assert body $[0].message == "Hello #1, Ada!"
# @assert body $[2].message == "Hello #3, Ada!"
GRPC {{{{grpc_host}}}}/{ECHO_SERVICE_NAME}/ServerStream

{{"name": "Ada"}}

### 2. Chained unary from server stream
# @name after_stream
# @assert status == OK
# @assert body $.message == "Hello, Hello #2, Ada!!"
GRPC {{{{grpc_host}}}}/{ECHO_SERVICE_NAME}/SayHello
x-from-stream: {{{{stream_hello.response.headers.x-stream-trailer}}}}

{{"name": "{{{{stream_hello.response.body.$[1].message}}}}"}}

### 3. Partial stream error
# @name partial_err
# @assert status == RESOURCE_EXHAUSTED
# @assert header x-stream-error == quota
# @assert body $[0].message == "Hello #1, partial!"
# @assert body $[1].message == "Hello #2, partial!"
GRPC {{{{grpc_host}}}}/{ECHO_SERVICE_NAME}/ServerStream

{{"name": "__fail_after_2__"}}

### 4. Slow stream for timeout
# @name slow_stream
GRPC {{{{grpc_host}}}}/{ECHO_SERVICE_NAME}/ServerStream

{{"name": "__slow__"}}
"#,
                addr = srv.addr
            ),
        )
        .unwrap();
        let doc = doc_path.to_str().unwrap();

        // 1. Capabilities JSON reports server_streaming: true, streaming: false
        let caps_out = run_cli(&["capabilities", "--json"], &tmp, None).await;
        assert_eq!(caps_out.status.code(), Some(exit_code::OK as i32));
        let caps: serde_json::Value = serde_json::from_slice(&caps_out.stdout).unwrap();
        assert_eq!(caps["features"]["grpc"]["server_streaming"], true);
        assert_eq!(caps["features"]["grpc"]["streaming"], false);

        // 2. `--output body` returns NDJSON (3 lines) and records history
        let body_out = run_cli(&["run", doc, "stream_hello"], &tmp, None).await;
        assert_eq!(
            body_out.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&body_out.stderr)
        );
        let ndjson_lines: Vec<serde_json::Value> = String::from_utf8_lossy(&body_out.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ndjson_lines.len(), 3);
        assert_eq!(ndjson_lines[0]["message"], "Hello #1, Ada!");
        assert_eq!(ndjson_lines[2]["message"], "Hello #3, Ada!");

        // Verify SQLite history recorded protocol=grpc, grpc_status=0
        let paths = AppPaths {
            config_dir: tmp.path().join("_cfg"),
            data_dir: tmp.path().join("_data"),
            state_dir: tmp.path().join("_state"),
            cache_dir: tmp.path().join("_cache"),
        };
        let store = HistoryStore::open(&paths).unwrap();
        let entries = store
            .query_executions(&HistoryQuery {
                limit: 50,
                ..Default::default()
            })
            .unwrap();
        assert!(
            entries
                .iter()
                .any(|e| e.protocol == Protocol::Grpc && e.grpc_status == Some(0)),
            "expected gRPC history entry, found: {entries:?}"
        );

        // 3. `--output json` emits schema v2 with `streaming: true` and `messages` array
        let json_out = run_cli(
            &[
                "run",
                doc,
                "stream_hello",
                "--output",
                "json",
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(json_out.status.code(), Some(exit_code::OK as i32));
        let json_val: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
        assert_eq!(json_val["version"], 2);
        assert_eq!(json_val["protocol"], "grpc");
        assert_eq!(json_val["response"]["streaming"], true);
        assert_eq!(json_val["response"]["status"]["code"], 0);
        assert_eq!(json_val["response"]["status"]["name"], "OK");
        let msgs = json_val["response"]["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["message"], "Hello #2, Ada!");

        // 4. `--output jsonl` emits v2 headers (streaming: true), 3 chunk records, and end (messages: 3)
        let jsonl_out = run_cli(
            &[
                "run",
                doc,
                "stream_hello",
                "--output",
                "jsonl",
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(jsonl_out.status.code(), Some(exit_code::OK as i32));
        let recs: Vec<serde_json::Value> = String::from_utf8_lossy(&jsonl_out.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(recs.len(), 5, "expected headers + 3 chunks + end: {recs:?}");
        assert_eq!(recs[0]["type"], "headers");
        assert_eq!(recs[0]["streaming"], true);
        for (i, rec) in recs[1..=3].iter().enumerate() {
            assert_eq!(rec["type"], "chunk");
            let raw = STANDARD.decode(rec["data"].as_str().unwrap()).unwrap();
            let msg: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(msg["message"], format!("Hello #{}, Ada!", i + 1));
        }
        assert_eq!(recs[4]["type"], "end");
        assert_eq!(recs[4]["state"], "closed");
        assert_eq!(recs[4]["grpc_status"], 0);
        assert_eq!(recs[4]["messages"], 3);

        // 5. Chaining from server-streaming gRPC -> unary gRPC
        let chain_out = run_cli(&["run", doc, "after_stream", "--no-history"], &tmp, None).await;
        assert_eq!(
            chain_out.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&chain_out.stderr)
        );
        let chain_json: serde_json::Value = serde_json::from_slice(&chain_out.stdout).unwrap();
        assert_eq!(chain_json["message"], "Hello, Hello #2, Ada!!");

        // 6. Partial stream error: exit 0 normally, exit 4 with --fail-on-http-error
        let partial_ok = run_cli(&["run", doc, "partial_err", "--no-history"], &tmp, None).await;
        assert_eq!(partial_ok.status.code(), Some(exit_code::OK as i32));
        let partial_lines: Vec<serde_json::Value> = String::from_utf8_lossy(&partial_ok.stdout)
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(partial_lines.len(), 2);
        assert!(
            String::from_utf8_lossy(&partial_ok.stderr).contains("RESOURCE_EXHAUSTED"),
            "stderr: {}",
            String::from_utf8_lossy(&partial_ok.stderr)
        );

        let partial_fail = run_cli(
            &[
                "run",
                doc,
                "partial_err",
                "--fail-on-http-error",
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            partial_fail.status.code(),
            Some(exit_code::STATUS_ERROR as i32)
        );

        // 7. Mid-stream timeout via CLI -> exit code 3
        let timeout_out = run_cli(
            &[
                "run",
                doc,
                "slow_stream",
                "--timeout",
                "350ms",
                "--no-history",
            ],
            &tmp,
            None,
        )
        .await;
        assert_eq!(
            timeout_out.status.code(),
            Some(exit_code::TRANSPORT_FAILURE as i32)
        );

        srv.shutdown().await;
    }

    #[tokio::test]
    async fn server_stream_stdio_v2_streams_live_records() {
        let srv = start_test_server(TestServerConfig::default())
            .await
            .unwrap();

        let payload = serde_json::json!({
            "version": 2,
            "protocol": "grpc",
            "target": {
                "authority": srv.addr.to_string(),
                "security": "plaintext",
                "service": ECHO_SERVICE_NAME,
                "method": "ServerStream"
            },
            "metadata": [],
            "body": {
                "encoding": "base64",
                "data": STANDARD.encode(r#"{"name":"__slow__"}"#)
            },
            "timeout_ms": 10000
        });

        let mut child = Command::new(nuntio_bin())
            .args(["transport", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();

        {
            let mut stdin = child.stdin.take().unwrap();
            stdin
                .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
                .await
                .unwrap();
            stdin.write_all(b"\n").await.unwrap();
            stdin.shutdown().await.unwrap();
        }

        let stdout = child.stdout.take().unwrap();
        let mut lines = BufReader::new(stdout).lines();

        let started = Instant::now();
        let hdr_line = lines.next_line().await.unwrap().expect("headers line");
        let hdr: serde_json::Value = serde_json::from_str(&hdr_line).unwrap();
        assert_eq!(hdr["version"], 2);
        assert_eq!(hdr["protocol"], "grpc");
        assert_eq!(hdr["type"], "headers");
        assert_eq!(hdr["streaming"], true);
        let after_hdr = Instant::now();

        let chunk_line = lines.next_line().await.unwrap().expect("first chunk line");
        let chunk_elapsed = started.elapsed();
        let since_hdr = after_hdr.elapsed();
        assert!(
            chunk_elapsed < Duration::from_millis(1800) && since_hdr < Duration::from_millis(500),
            "first stdio chunk must arrive live before 2.25s stream completes (total={chunk_elapsed:?}, since_hdr={since_hdr:?})"
        );
        let chunk: serde_json::Value = serde_json::from_str(&chunk_line).unwrap();
        assert_eq!(chunk["type"], "chunk");
        let decoded = STANDARD.decode(chunk["data"].as_str().unwrap()).unwrap();
        let msg: serde_json::Value = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(msg["message"], "Hello #1, slow!");

        let chunk2_line = lines.next_line().await.unwrap().expect("second chunk line");
        let chunk2: serde_json::Value = serde_json::from_str(&chunk2_line).unwrap();
        assert_eq!(chunk2["type"], "chunk");
        let decoded2 = STANDARD.decode(chunk2["data"].as_str().unwrap()).unwrap();
        let msg2: serde_json::Value = serde_json::from_slice(&decoded2).unwrap();
        assert_eq!(msg2["message"], "Hello #2, slow!");
        assert!(
            started.elapsed() < Duration::from_millis(2000),
            "second stdio chunk must also arrive live before 2.25s stream completes (took {:?})",
            started.elapsed()
        );

        // Terminate the slow stream early so the test stays fast
        let _ = child.kill().await;
        let _ = child.wait().await;
        srv.shutdown().await;
    }
}

#[cfg(not(feature = "grpc"))]
mod disabled {
    use std::process::Command;

    #[test]
    fn capabilities_reports_server_streaming_disabled_without_grpc_feature() {
        let out = Command::new(env!("CARGO_BIN_EXE_nuntio"))
            .args(["capabilities", "--json"])
            .output()
            .expect("run capabilities");
        assert!(out.status.success());
        let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(val["features"]["grpc"]["unary"], false);
        assert_eq!(val["features"]["grpc"]["server_streaming"], false);
        assert_eq!(val["features"]["grpc"]["streaming"], false);
    }
}
