#[cfg(feature = "grpc")]
#[path = "common/grpc_server.rs"]
mod grpc_server;

#[cfg(feature = "grpc")]
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
#[cfg(feature = "grpc")]
use std::process::Stdio;

use nuntio::error::exit_code;

fn nuntio_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nuntio"))
}

#[cfg(feature = "grpc")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn introspect_cli_and_stdio_cover_v1_v1alpha_auth_local_proto_and_protoset() {
    use grpc_server::{ReflectionMode, TestServerConfig, start_test_server};
    use nuntio::grpc::introspect::{INTROSPECT_SCHEMA_VERSION, IntrospectSchema};

    // 1. Live reflection v1 discovery (both EchoService and AdminService; reflection service filtered out)
    let srv_v1 = start_test_server(TestServerConfig {
        reflection: ReflectionMode::V1Only,
        ..Default::default()
    })
    .await
    .expect("start v1 server");

    let out = Command::new(nuntio_bin())
        .args([
            "grpc",
            "introspect",
            &format!("127.0.0.1:{}", srv_v1.addr.port()),
            "--json",
        ])
        .output()
        .expect("run introspect v1");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let schema: IntrospectSchema = serde_json::from_slice(&out.stdout).expect("valid JSON schema");
    assert_eq!(schema.version, INTROSPECT_SCHEMA_VERSION);
    assert_eq!(schema.source, "reflection");
    let svc_names: Vec<&str> = schema
        .services
        .iter()
        .map(|s| s.full_name.as_str())
        .collect();
    assert!(svc_names.contains(&"nuntio.test.v1.EchoService"));
    assert!(svc_names.contains(&"nuntio.test.admin.AdminService"));
    assert!(
        !svc_names.iter().any(|s| s.starts_with("grpc.reflection.")),
        "internal reflection services must be filtered out: {svc_names:?}"
    );
    let echo_svc = schema
        .services
        .iter()
        .find(|s| s.full_name == "nuntio.test.v1.EchoService")
        .unwrap();
    let say_hello = echo_svc
        .methods
        .iter()
        .find(|m| m.name == "SayHello")
        .unwrap();
    assert!(!say_hello.client_streaming && !say_hello.server_streaming);
    assert_eq!(say_hello.input_type, "nuntio.test.v1.HelloRequest");
    let server_stream = echo_svc
        .methods
        .iter()
        .find(|m| m.name == "ServerStream")
        .unwrap();
    assert!(server_stream.server_streaming);
    assert!(schema.messages.contains_key("nuntio.test.v1.EchoRequest"));
    assert!(
        schema
            .messages
            .contains_key("nuntio.test.common.NestedDetail")
    );
    assert!(schema.enums.contains_key("nuntio.test.common.StatusLevel"));

    // Human-readable text output also succeeds
    let text_out = Command::new(nuntio_bin())
        .args([
            "grpc",
            "introspect",
            &format!("127.0.0.1:{}", srv_v1.addr.port()),
            "--service",
            "nuntio.test.admin.AdminService",
        ])
        .output()
        .expect("run introspect text");
    assert_eq!(text_out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&text_out.stdout);
    assert!(text.contains("nuntio.test.admin.AdminService"), "{text}");
    assert!(!text.contains("EchoService"), "{text}");
    srv_v1.shutdown().await;

    // 2. Reflection v1alpha-only fallback
    let srv_v1alpha = start_test_server(TestServerConfig {
        reflection: ReflectionMode::V1AlphaOnly,
        ..Default::default()
    })
    .await
    .expect("start v1alpha server");
    let out_alpha = Command::new(nuntio_bin())
        .args([
            "grpc",
            "introspect",
            &format!("grpc://127.0.0.1:{}", srv_v1alpha.addr.port()),
            "--json",
        ])
        .output()
        .expect("run introspect v1alpha");
    assert_eq!(
        out_alpha.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out_alpha.stderr)
    );
    let schema_alpha: IntrospectSchema = serde_json::from_slice(&out_alpha.stdout).unwrap();
    assert!(
        schema_alpha
            .services
            .iter()
            .any(|s| s.full_name == "nuntio.test.v1.EchoService")
    );
    srv_v1alpha.shutdown().await;

    // 3. Authenticated reflection over `--stdio` (secret never passed in argv, never leaked on error)
    let sentinel = "nuntio-introspect-sentinel-9876";
    let srv_auth = start_test_server(TestServerConfig {
        auth_token: Some(sentinel.to_string()),
        ..Default::default()
    })
    .await
    .expect("start auth server");

    // Wrong token fails with exit 3 and NEVER echoes the secret
    let mut bad_child = Command::new(nuntio_bin())
        .args(["grpc", "introspect", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let wrong_secret = "wrong-secret-xyz-4444";
    write!(
        bad_child.stdin.take().unwrap(),
        r#"{{"target":"127.0.0.1:{}","metadata":[{{"name":"authorization","value":"Bearer {wrong_secret}"}}],"timeout_ms":3000}}"#,
        srv_auth.addr.port()
    )
    .unwrap();
    let bad_out = bad_child.wait_with_output().unwrap();
    assert_eq!(
        bad_out.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    let bad_err = String::from_utf8_lossy(&bad_out.stderr);
    assert!(!bad_err.contains(wrong_secret), "secret leaked: {bad_err}");

    // Valid token over `--stdio` succeeds
    let mut ok_child = Command::new(nuntio_bin())
        .args(["grpc", "introspect", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    write!(
        ok_child.stdin.take().unwrap(),
        r#"{{"target":"127.0.0.1:{}","metadata":[{{"name":"authorization","value":"Bearer {sentinel}"}}],"timeout_ms":3000}}"#,
        srv_auth.addr.port()
    )
    .unwrap();
    let ok_out = ok_child.wait_with_output().unwrap();
    assert_eq!(
        ok_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ok_out.stderr)
    );
    let ok_schema: IntrospectSchema = serde_json::from_slice(&ok_out.stdout).unwrap();
    assert!(
        ok_schema
            .services
            .iter()
            .any(|s| s.full_name == "nuntio.test.v1.EchoService")
    );
    srv_auth.shutdown().await;

    // 4. Local `.proto` offline introspection (works without ANY server running!)
    let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("grpc");
    let echo_proto = fixture_dir.join("echo.proto");
    let local_out = Command::new(nuntio_bin())
        .args([
            "grpc",
            "introspect",
            "--proto",
            echo_proto.to_str().unwrap(),
            "--proto-import",
            fixture_dir.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        local_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&local_out.stderr)
    );
    let local_schema: IntrospectSchema = serde_json::from_slice(&local_out.stdout).unwrap();
    assert_eq!(local_schema.source, "local");
    assert!(
        local_schema
            .services
            .iter()
            .any(|s| s.full_name == "nuntio.test.v1.EchoService")
    );

    // 5. Local binary protoset via `--stdio` (offline, zero network)
    let tmp = tempfile::TempDir::new().unwrap();
    let protoset_path = tmp.path().join("echo.pb");
    let fds = protox::compile([&echo_proto], [&fixture_dir]).unwrap();
    std::fs::write(&protoset_path, prost::Message::encode_to_vec(&fds)).unwrap();

    let mut pb_child = Command::new(nuntio_bin())
        .args(["grpc", "introspect", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload = serde_json::json!({
        "schema": {
            "protoset_files": [protoset_path.to_str().unwrap()]
        }
    });
    write!(pb_child.stdin.take().unwrap(), "{payload}").unwrap();
    let pb_out = pb_child.wait_with_output().unwrap();
    assert_eq!(
        pb_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&pb_out.stderr)
    );
    let pb_schema: IntrospectSchema = serde_json::from_slice(&pb_out.stdout).unwrap();
    assert_eq!(pb_schema.source, "local");
    assert!(
        pb_schema
            .services
            .iter()
            .any(|s| s.full_name == "nuntio.test.v1.EchoService")
    );
}

#[cfg(not(feature = "grpc"))]
#[test]
fn introspect_returns_exit_code_2_when_grpc_feature_disabled() {
    let out = Command::new(nuntio_bin())
        .args(["grpc", "introspect", "localhost:50051", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(exit_code::INVALID_INPUT as i32));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not compiled"), "{stderr}");
}
