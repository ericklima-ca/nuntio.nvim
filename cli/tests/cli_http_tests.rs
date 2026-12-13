use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use nuntio::document::parse_document;
use nuntio::error::exit_code;
use nuntio::executor::{CancelHandle, ExecuteOptions, Executor};
use nuntio::native::NativeTransport;
use nuntio::output::{write_body_response, write_json_response, write_list};
use nuntio::resolver::{ResolvedHeader, ResolvedRequest};
use nuntio::transport::TransportErrorKind;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn nuntio_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nuntio"))
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_http_request(stream: &mut TcpStream) -> io::Result<CapturedRequest> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before headers",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos;
            break;
        }
    }

    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();

    let mut headers = Vec::new();
    let mut content_length: usize = 0;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let name = k.trim().to_string();
            let val = v.trim().to_string();
            if name.eq_ignore_ascii_case("content-length") {
                content_length = val.parse().unwrap_or(0);
            }
            headers.push((name, val));
        }
    }

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);

    Ok(CapturedRequest {
        method,
        target,
        headers,
        body,
    })
}

async fn spawn_raw_server<F, Fut>(handler: F) -> (SocketAddr, Arc<AtomicUsize>)
where
    F: Fn(TcpStream) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let h = handler.clone();
            tokio::spawn(async move {
                h(stream).await;
            });
        }
    });

    (addr, hits)
}

async fn run_cli_cmd(args: &[&str], cwd: Option<&std::path::Path>) -> std::process::Output {
    let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let cwd = cwd.map(|p| p.to_path_buf());
    tokio::task::spawn_blocking(move || {
        let app_tmp = TempDir::new().expect("create isolated app dir");
        let mut cmd = Command::new(nuntio_bin());
        cmd.args(&args)
            .env("NUNTIO_CONFIG_DIR", app_tmp.path().join("config"))
            .env("NUNTIO_DATA_DIR", app_tmp.path().join("data"))
            .env("NUNTIO_STATE_DIR", app_tmp.path().join("state"))
            .env("NUNTIO_CACHE_DIR", app_tmp.path().join("cache"))
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("http_proxy")
            .env_remove("https_proxy")
            .env_remove("all_proxy");
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        cmd.output().expect("failed to execute nuntio binary")
    })
    .await
    .expect("spawn_blocking panicked")
}

#[tokio::test]
async fn list_and_selection_rules_and_zero_outbound_on_errors() {
    let (addr, hits) = spawn_raw_server(|mut stream| async move {
        let _ = read_http_request(&mut stream).await;
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let http_path = tmp.path().join("collection.http");
    fs::write(
        &http_path,
        format!(
            "\
### Shared
User-Agent: nuntio-test

### Get Users
# @name get_users
GET http://{addr}/users

### Duplicate
GET http://{addr}/dup1

### Duplicate
GET http://{addr}/dup2

###
DELETE http://{addr}/unnamed
"
        ),
    )
    .unwrap();

    // 1. `nuntio list` lists 1-based index, line, method, and label in order, excluding Shared.
    let list_out = run_cli_cmd(&["list", http_path.to_str().unwrap()], None).await;
    assert!(
        list_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&list_out.stderr)
    );
    let list_stdout = String::from_utf8(list_out.stdout).unwrap();
    let list_lines: Vec<&str> = list_stdout.lines().collect();
    assert_eq!(list_lines.len(), 4, "list output:\n{list_stdout}");
    assert!(!list_stdout.contains("Shared"));
    assert_eq!(list_lines[0], "1\tL4\tGET\tget_users (Get Users)");
    assert_eq!(list_lines[1], "2\tL8\tGET\tDuplicate");
    assert_eq!(list_lines[2], "3\tL11\tGET\tDuplicate");
    assert_eq!(list_lines[3], "4\tL15\tDELETE\t<unnamed>");

    // 2. Multiple requests without selector -> exit 2, 0 outbound hits
    let no_sel = run_cli_cmd(&["run", http_path.to_str().unwrap()], None).await;
    assert_eq!(no_sel.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 3. Ambiguous --name -> exit 2 with candidate indices and lines, 0 outbound hits
    let ambig = run_cli_cmd(
        &["run", http_path.to_str().unwrap(), "--name", "Duplicate"],
        None,
    )
    .await;
    assert_eq!(ambig.status.code(), Some(exit_code::INVALID_INPUT as i32));
    let ambig_stderr = String::from_utf8_lossy(&ambig.stderr);
    assert!(
        ambig_stderr.contains("#2")
            && ambig_stderr.contains("#3")
            && ambig_stderr.contains("8")
            && ambig_stderr.contains("11"),
        "stderr: {ambig_stderr}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 4. Conflicting selectors (--name + --line, <file>:<line> + --index, out-of-range --index) -> exit 2, 0 outbound hits
    for bad in [
        vec![
            "run".to_string(),
            http_path.to_str().unwrap().to_string(),
            "--name".to_string(),
            "get_users".to_string(),
            "--line".to_string(),
            "4".to_string(),
        ],
        vec![
            "run".to_string(),
            format!("{}:15", http_path.to_str().unwrap()),
            "--index".to_string(),
            "4".to_string(),
        ],
        vec![
            "run".to_string(),
            format!("{}:15", http_path.to_str().unwrap()),
            "get_users".to_string(),
        ],
        vec![
            "run".to_string(),
            http_path.to_str().unwrap().to_string(),
            "--index".to_string(),
            "0".to_string(),
        ],
        vec![
            "run".to_string(),
            http_path.to_str().unwrap().to_string(),
            "--index".to_string(),
            "99".to_string(),
        ],
        vec![
            "run".to_string(),
            http_path.to_str().unwrap().to_string(),
            "#0".to_string(),
        ],
    ] {
        let refs: Vec<&str> = bad.iter().map(String::as_str).collect();
        let res = run_cli_cmd(&refs, None).await;
        assert_eq!(
            res.status.code(),
            Some(exit_code::INVALID_INPUT as i32),
            "expected exit 2 for {bad:?}"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 5. Selecting unnamed request with --index, positional `4`, positional `#4`, `<file>:<line>`, and `--line` all succeed!
    let by_index = run_cli_cmd(&["run", http_path.to_str().unwrap(), "--index", "4"], None).await;
    assert_eq!(by_index.status.code(), Some(exit_code::OK as i32));
    assert_eq!(by_index.stdout, b"ok");

    let by_pos_num = run_cli_cmd(&["run", http_path.to_str().unwrap(), "4"], None).await;
    assert_eq!(by_pos_num.status.code(), Some(exit_code::OK as i32));
    assert_eq!(by_pos_num.stdout, b"ok");

    let by_pos_hash = run_cli_cmd(&["run", http_path.to_str().unwrap(), "#4"], None).await;
    assert_eq!(by_pos_hash.status.code(), Some(exit_code::OK as i32));
    assert_eq!(by_pos_hash.stdout, b"ok");

    let file_line_arg = format!("{}:15", http_path.to_str().unwrap());
    let by_file_line = run_cli_cmd(&["run", &file_line_arg], None).await;
    assert_eq!(by_file_line.status.code(), Some(exit_code::OK as i32));
    assert_eq!(by_file_line.stdout, b"ok");

    let by_pos_name = run_cli_cmd(&["run", http_path.to_str().unwrap(), "get_users"], None).await;
    assert_eq!(by_pos_name.status.code(), Some(exit_code::OK as i32));
    assert_eq!(by_pos_name.stdout, b"ok");

    let unnamed = run_cli_cmd(&["run", http_path.to_str().unwrap(), "--line", "15"], None).await;
    assert_eq!(unnamed.status.code(), Some(exit_code::OK as i32));
    assert_eq!(unnamed.stdout, b"ok");
    assert_eq!(hits.load(Ordering::SeqCst), 6);
}

#[tokio::test]
async fn end_to_end_json_output_duplicate_headers_env_and_cwd_independence() {
    let captured = Arc::new(tokio::sync::Mutex::new(None::<CapturedRequest>));
    let captured_srv = captured.clone();

    let (addr, _hits) = spawn_raw_server(move |mut stream| {
        let captured_srv = captured_srv.clone();
        async move {
            let req = read_http_request(&mut stream).await.unwrap();
            *captured_srv.lock().await = Some(req);
            let body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\n\
                 Content-Type: application/json\r\n\
                 Set-Cookie: a=1; Path=/\r\n\
                 Set-Cookie: b=2; HttpOnly\r\n\
                 Content-Length: {}\r\n\
                 Connection: close\r\n\r\n\
                 {body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let req_dir = tmp.path().join("project").join("api");
    let other_cwd = tmp.path().join("elsewhere");
    fs::create_dir_all(&req_dir).unwrap();
    fs::create_dir_all(&other_cwd).unwrap();

    fs::write(
        req_dir.join("http-client.env.json"),
        format!(
            r#"{{
  "$shared": {{
    "BASE": "http://{addr}",
    "$default_headers": {{
      "X-Env-Header": "from-env",
      "X-Override": "env"
    }}
  }},
  "staging": {{
    "ITEM": "widget 1"
  }}
}}"#
        ),
    )
    .unwrap();

    let req_file = req_dir.join("single.http");
    fs::write(
        &req_file,
        "\
### Shared
X-Shared-Header: from-shared
x-override: shared

### Create Widget
# @name create_widget
POST {{BASE}}/widgets?q={{ITEM}}
X-Override: block

{\"name\":\"{{ITEM}}\"}
",
    )
    .unwrap();

    // Run from a completely different working directory (`other_cwd`) without --name (single block).
    let out = run_cli_cmd(
        &[
            "run",
            req_file.to_str().unwrap(),
            "--env",
            "staging",
            "--output",
            "json",
        ],
        Some(&other_cwd),
    )
    .await;
    assert_eq!(
        out.status.code(),
        Some(exit_code::OK as i32),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify server received exact method, path, merged headers, inferred Content-Type, and body.
    let req = captured.lock().await.clone().unwrap();
    assert_eq!(req.method, "POST");
    assert_eq!(req.target, "/widgets?q=widget%201");
    let hdr_map: BTreeMap<String, String> = req
        .headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    assert_eq!(
        hdr_map.get("x-env-header").map(String::as_str),
        Some("from-env")
    );
    assert_eq!(
        hdr_map.get("x-shared-header").map(String::as_str),
        Some("from-shared")
    );
    assert_eq!(hdr_map.get("x-override").map(String::as_str), Some("block"));
    assert_eq!(
        hdr_map.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(req.body, br#"{"name":"widget 1"}"#);

    // Verify versioned JSON output contract.
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["request"]["name"], "create_widget");
    assert_eq!(json["request"]["method"], "POST");
    assert_eq!(json["response"]["status"], 200);
    assert_eq!(json["response"]["http_version"], "HTTP/1.1");
    assert_eq!(json["response"]["body"]["encoding"], "utf8");
    assert_eq!(json["response"]["body"]["data"], r#"{"ok":true}"#);
    assert_eq!(json["response"]["body_bytes"], 11);
    assert!(
        json["timing"]["headers_ms"].as_u64().unwrap()
            <= json["timing"]["total_ms"].as_u64().unwrap()
    );

    let headers = json["response"]["headers"].as_array().unwrap();
    let set_cookies: Vec<&str> = headers
        .iter()
        .filter(|h| h["name"] == "set-cookie")
        .map(|h| h["value"].as_str().unwrap())
        .collect();
    assert_eq!(set_cookies, vec!["a=1; Path=/", "b=2; HttpOnly"]);
    // UTF-8 headers omit "encoding" field
    for h in headers {
        assert!(h.get("encoding").is_none());
    }
}

#[tokio::test]
async fn binary_body_and_non_utf8_header_in_raw_and_json_modes() {
    let binary_payload: Vec<u8> = vec![0x00, 0xFF, 0xFE, 0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A];
    let payload_srv = binary_payload.clone();

    let (addr, _hits) = spawn_raw_server(move |mut stream| {
        let payload = payload_srv.clone();
        async move {
            let _ = read_http_request(&mut stream).await;
            let mut raw_resp = Vec::new();
            raw_resp.extend_from_slice(b"HTTP/1.1 200 OK\r\n");
            raw_resp.extend_from_slice(b"Content-Type: application/octet-stream\r\n");
            raw_resp.extend_from_slice(b"X-Binary-Header: ");
            raw_resp.extend_from_slice(&[0xFF, 0xFE, 0x41]);
            raw_resp.extend_from_slice(b"\r\n");
            raw_resp.extend_from_slice(format!("Content-Length: {}\r\n", payload.len()).as_bytes());
            raw_resp.extend_from_slice(b"Connection: close\r\n\r\n");
            raw_resp.extend_from_slice(&payload);
            let _ = stream.write_all(&raw_resp).await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let req_file = tmp.path().join("bin.http");
    fs::write(&req_file, format!("GET http://{addr}/bin\n")).unwrap();

    // Raw body output preserves binary bytes verbatim with NO trailing newline.
    let body_out = run_cli_cmd(&["run", req_file.to_str().unwrap()], None).await;
    assert_eq!(body_out.status.code(), Some(exit_code::OK as i32));
    assert_eq!(body_out.stdout, binary_payload);

    // JSON output base64-encodes binary body & non-UTF-8 header, measuring body_bytes before encoding.
    let json_out = run_cli_cmd(
        &["run", req_file.to_str().unwrap(), "--output", "json"],
        None,
    )
    .await;
    assert_eq!(json_out.status.code(), Some(exit_code::OK as i32));
    let json: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(json["request"]["name"], serde_json::Value::Null);
    assert_eq!(json["response"]["body_bytes"], binary_payload.len() as u64);
    assert_eq!(json["response"]["body"]["encoding"], "base64");
    let decoded = STANDARD
        .decode(json["response"]["body"]["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, binary_payload);

    let bin_hdr = json["response"]["headers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "x-binary-header")
        .expect("missing x-binary-header");
    assert_eq!(bin_hdr["encoding"], "base64");
    assert_eq!(
        STANDARD.decode(bin_hdr["value"].as_str().unwrap()).unwrap(),
        vec![0xFF, 0xFE, 0x41]
    );
}

#[tokio::test]
async fn disables_automatic_redirects_and_applies_http_error_gate() {
    let (addr, hits) = spawn_raw_server(|mut stream| async move {
        let req = read_http_request(&mut stream).await.unwrap();
        if req.target == "/redirect" {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /target\r\nContent-Length: 5\r\nConnection: close\r\n\r\nmoved",
                )
                .await;
        } else {
            let body = r#"{"error":"boom"}"#;
            let resp = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let redir_file = tmp.path().join("redir.http");
    fs::write(&redir_file, format!("GET http://{addr}/redirect\n")).unwrap();

    let redir_out = run_cli_cmd(
        &["run", redir_file.to_str().unwrap(), "--output", "json"],
        None,
    )
    .await;
    assert_eq!(redir_out.status.code(), Some(exit_code::OK as i32));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "redirect must not be followed"
    );
    let redir_json: serde_json::Value = serde_json::from_slice(&redir_out.stdout).unwrap();
    assert_eq!(redir_json["response"]["status"], 302);
    assert!(
        redir_json["response"]["headers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["name"] == "location" && h["value"] == "/target")
    );

    // 500 without --fail-on-http-error exits 0
    let err_file = tmp.path().join("err.http");
    fs::write(&err_file, format!("GET http://{addr}/fail\n")).unwrap();
    let ok_on_500 = run_cli_cmd(&["run", err_file.to_str().unwrap()], None).await;
    assert_eq!(ok_on_500.status.code(), Some(exit_code::OK as i32));
    assert_eq!(ok_on_500.stdout, br#"{"error":"boom"}"#);

    // 500 with --fail-on-http-error writes response AND exits 4
    let fail_on_500 = run_cli_cmd(
        &[
            "run",
            err_file.to_str().unwrap(),
            "--output",
            "json",
            "--fail-on-http-error",
        ],
        None,
    )
    .await;
    assert_eq!(
        fail_on_500.status.code(),
        Some(exit_code::HTTP_STATUS_ERROR as i32)
    );
    let fail_json: serde_json::Value = serde_json::from_slice(&fail_on_500.stdout).unwrap();
    assert_eq!(fail_json["response"]["status"], 500);
    assert_eq!(fail_json["response"]["body"]["data"], r#"{"error":"boom"}"#);
}

#[tokio::test]
async fn timeout_and_interrupted_transfer_and_no_retries() {
    // 1. Slow server for timeout test (also tests credential redaction in timeout diagnostic)
    let (slow_addr, slow_hits) = spawn_raw_server(|mut stream| async move {
        let _ = read_http_request(&mut stream).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let slow_file = tmp.path().join("slow.http");
    fs::write(
        &slow_file,
        format!("GET http://user:topsecret@{slow_addr}/slow?api_key=my_secret_key\n"),
    )
    .unwrap();

    let slow_out = run_cli_cmd(
        &[
            "run",
            slow_file.to_str().unwrap(),
            "--timeout",
            "150ms",
            "--output",
            "json",
        ],
        None,
    )
    .await;
    assert_eq!(
        slow_out.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    assert!(
        slow_out.stdout.is_empty(),
        "JSON stdout must be empty on timeout"
    );
    let stderr = String::from_utf8_lossy(&slow_out.stderr);
    assert!(stderr.contains("timed out"), "stderr: {stderr}");
    assert!(
        !stderr.contains("topsecret"),
        "leaked password in stderr: {stderr}"
    );
    assert!(
        !stderr.contains("my_secret_key"),
        "leaked api_key in stderr: {stderr}"
    );
    assert!(
        stderr.contains("<redacted>"),
        "expected redacted URL in stderr: {stderr}"
    );
    assert_eq!(slow_hits.load(Ordering::SeqCst), 1, "must not retry");

    // 2. Interrupted transfer (Content-Length: 1000, sends only 7 bytes, then drops socket)
    let (trunc_addr, trunc_hits) = spawn_raw_server(|mut stream| async move {
        let _ = read_http_request(&mut stream).await;
        let _ = stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\npartial",
            )
            .await;
        let _ = stream.shutdown().await;
    })
    .await;

    let trunc_file = tmp.path().join("trunc.http");
    fs::write(&trunc_file, format!("GET http://{trunc_addr}/trunc\n")).unwrap();

    // Raw body mode: writes partial bytes, exits 3, reports error on stderr
    let trunc_body = run_cli_cmd(&["run", trunc_file.to_str().unwrap()], None).await;
    assert_eq!(
        trunc_body.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    assert_eq!(trunc_body.stdout, b"partial");
    assert!(!trunc_body.stderr.is_empty());

    // JSON mode: leaves stdout completely empty on failed transfer, exits 3
    let trunc_json = run_cli_cmd(
        &["run", trunc_file.to_str().unwrap(), "--output", "json"],
        None,
    )
    .await;
    assert_eq!(
        trunc_json.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    assert!(
        trunc_json.stdout.is_empty(),
        "JSON stdout must be empty on interrupted transfer, got: {:?}",
        String::from_utf8_lossy(&trunc_json.stdout)
    );
    assert!(!trunc_json.stderr.is_empty());
    assert_eq!(
        trunc_hits.load(Ordering::SeqCst),
        2,
        "one hit per invocation, zero retries"
    );
}

#[tokio::test]
async fn executor_reuses_client_and_supports_cancellation_and_output_error() {
    let (addr, _hits) = spawn_raw_server(|mut stream| async move {
        let req = read_http_request(&mut stream).await.unwrap();
        if req.target == "/slow" {
            tokio::time::sleep(Duration::from_secs(5)).await;
        } else {
            let body = b"hello";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\nhello",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    })
    .await;

    let executor = Executor::with_transport(NativeTransport::without_proxy().unwrap());
    let fast_req = ResolvedRequest::http(
        Some("fast".into()),
        "GET",
        format!("http://{addr}/fast"),
        None,
        vec![ResolvedHeader {
            name: "Accept".into(),
            value: "text/plain".into(),
        }],
        Vec::new(),
        Vec::new(),
        None,
    );

    // Reuse executor across multiple requests
    for _ in 0..2 {
        let (_cancel, rx) = CancelHandle::new();
        let mut stream = executor
            .execute(&fast_req, ExecuteOptions::default(), rx)
            .await
            .unwrap();
        assert_eq!(
            stream.head().status,
            nuntio::protocol::ResponseStatus::Http(200)
        );
        let mut out = Vec::new();
        let summary = write_body_response(&mut stream, &mut out).await.unwrap();
        assert_eq!(out, b"hello");
        assert_eq!(summary.body_bytes, 5);
    }

    // Cancellation maps to Cancelled -> exit code 130
    let slow_req = ResolvedRequest::http(
        Some("fast".into()),
        "GET",
        format!("http://{addr}/slow"),
        None,
        fast_req.headers.clone(),
        Vec::new(),
        Vec::new(),
        None,
    );
    let (cancel, rx) = CancelHandle::new();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
    });
    let err = executor
        .execute(&slow_req, ExecuteOptions::default(), rx)
        .await
        .err()
        .expect("expected cancellation");
    assert_eq!(err.kind, TransportErrorKind::Cancelled);
    assert_eq!(
        nuntio::error::NuntioError::from(err).exit_code(),
        exit_code::CANCELLED
    );

    // Output writer failure maps to exit code 5
    struct FailingWriter;
    impl io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
        }
    }

    let doc = parse_document("GET https://example.com\n");
    let list_err = write_list(&doc, &mut FailingWriter).unwrap_err();
    assert_eq!(list_err.exit_code(), exit_code::OUTPUT_FAILED);

    let (_cancel, rx) = CancelHandle::new();
    let mut stream = executor
        .execute(&fast_req, ExecuteOptions::default(), rx)
        .await
        .unwrap();
    let json_err = write_json_response(&fast_req, &mut stream, &mut FailingWriter)
        .await
        .unwrap_err();
    assert_eq!(json_err.exit_code(), exit_code::OUTPUT_FAILED);
}

#[tokio::test]
async fn mid_body_timeout_and_incremental_streaming() {
    let (addr, _hits) = spawn_raw_server(|mut stream| async move {
        let req = read_http_request(&mut stream).await.unwrap();
        if req.target == "/stall-body" {
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\npart1")
                .await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        } else {
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n")
                .await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _ = stream.write_all(b"6\r\n world\r\n0\r\n\r\n").await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let stall_file = tmp.path().join("stall.http");
    fs::write(&stall_file, format!("GET http://{addr}/stall-body\n")).unwrap();

    // Mid-body timeout in JSON mode leaves stdout completely empty and exits 3
    let json_out = run_cli_cmd(
        &[
            "run",
            stall_file.to_str().unwrap(),
            "--timeout",
            "150ms",
            "--output",
            "json",
        ],
        None,
    )
    .await;
    assert_eq!(
        json_out.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    assert!(json_out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&json_out.stderr).contains("timed out"));

    // Mid-body timeout in raw body mode delivers initial bytes then exits 3
    let body_out = run_cli_cmd(
        &["run", stall_file.to_str().unwrap(), "--timeout", "150ms"],
        None,
    )
    .await;
    assert_eq!(
        body_out.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    assert_eq!(body_out.stdout, b"part1");
    assert!(String::from_utf8_lossy(&body_out.stderr).contains("timed out"));

    // Chunked transfer completes cleanly without extra newline
    let chunked_file = tmp.path().join("chunked.http");
    fs::write(&chunked_file, format!("GET http://{addr}/chunked\n")).unwrap();
    let ok = run_cli_cmd(&["run", chunked_file.to_str().unwrap()], None).await;
    assert_eq!(ok.status.code(), Some(exit_code::OK as i32));
    assert_eq!(ok.stdout, b"hello world");
}

#[tokio::test]
async fn invalid_env_json_and_shared_assert_fail_before_sending() {
    let (addr, hits) = spawn_raw_server(|mut stream| async move {
        let _ = read_http_request(&mut stream).await;
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
            .await;
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let dir_bad_env = tmp.path().join("bad_env");
    fs::create_dir_all(&dir_bad_env).unwrap();
    fs::write(dir_bad_env.join("http-client.env.json"), "{ invalid json").unwrap();
    let req1 = dir_bad_env.join("req.http");
    fs::write(&req1, format!("GET http://{addr}/test\n")).unwrap();

    let out1 = run_cli_cmd(&["run", req1.to_str().unwrap()], None).await;
    assert_eq!(out1.status.code(), Some(exit_code::INVALID_INPUT as i32));
    let err1 = String::from_utf8_lossy(&out1.stderr);
    assert!(err1.contains("http-client.env.json"), "stderr: {err1}");

    let dir_shared_invalid = tmp.path().join("shared_invalid");
    fs::create_dir_all(&dir_shared_invalid).unwrap();
    let req2 = dir_shared_invalid.join("req.http");
    fs::write(
        &req2,
        format!("### Shared\n# @assert invalid_target == 200\n\n### Req\nGET http://{addr}/test\n"),
    )
    .unwrap();

    let out2 = run_cli_cmd(&["run", req2.to_str().unwrap()], None).await;
    assert_eq!(out2.status.code(), Some(exit_code::INVALID_INPUT as i32));
    let err2 = String::from_utf8_lossy(&out2.stderr);
    assert!(err2.contains("# @assert"), "stderr: {err2}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Valid ### Shared assertion now executes and succeeds cleanly
    let req3 = dir_shared_invalid.join("valid_shared.http");
    fs::write(
        &req3,
        format!("### Shared\n# @assert status == 200\n\n### Req\nGET http://{addr}/test\n"),
    )
    .unwrap();
    let out3 = run_cli_cmd(&["run", req3.to_str().unwrap()], None).await;
    assert_eq!(out3.status.code(), Some(exit_code::OK as i32));
    assert_eq!(out3.stdout, b"ok");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn sigint_cancels_cli_with_exit_code_130() {
    let (connected_tx, connected_rx) = tokio::sync::oneshot::channel::<()>();
    let tx_cell = Arc::new(tokio::sync::Mutex::new(Some(connected_tx)));

    let (addr, _hits) = spawn_raw_server(move |mut stream| {
        let tx_cell = tx_cell.clone();
        async move {
            let _ = read_http_request(&mut stream).await;
            if let Some(tx) = tx_cell.lock().await.take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let req_file = tmp.path().join("cancel.http");
    fs::write(&req_file, format!("GET http://{addr}/hang\n")).unwrap();

    let child = Command::new(nuntio_bin())
        .args(["run", req_file.to_str().unwrap(), "--output", "json"])
        .env("NUNTIO_CONFIG_DIR", tmp.path().join("_app_cfg"))
        .env("NUNTIO_DATA_DIR", tmp.path().join("_app_data"))
        .env("NUNTIO_STATE_DIR", tmp.path().join("_app_state"))
        .env("NUNTIO_CACHE_DIR", tmp.path().join("_app_cache"))
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let pid = child.id();
    // Wait until server actually receives the request so tokio::signal::ctrl_c() is armed.
    tokio::time::timeout(Duration::from_secs(3), connected_rx)
        .await
        .expect("timed out waiting for request connection")
        .unwrap();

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
    assert!(String::from_utf8_lossy(&output.stderr).contains("cancelled"));
}

#[tokio::test]
async fn tls_handshake_failure_returns_transport_exit_code_and_redacts_url() {
    let (addr, hits) = spawn_raw_server(|mut stream| async move {
        // Respond with plain HTTP bytes to a TLS ClientHello, forcing a TLS handshake error.
        let mut buf = [0u8; 256];
        let _ = stream.read(&mut buf).await;
        let _ = stream
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n")
            .await;
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let tls_file = tmp.path().join("tls.http");
    fs::write(
        &tls_file,
        format!("GET https://alice:secretpw@{addr}/secure?token=tok_secret\n"),
    )
    .unwrap();

    let out = run_cli_cmd(
        &["run", tls_file.to_str().unwrap(), "--output", "json"],
        None,
    )
    .await;
    assert_eq!(out.status.code(), Some(exit_code::TRANSPORT_FAILURE as i32));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("secretpw"), "leaked password: {stderr}");
    assert!(!stderr.contains("tok_secret"), "leaked token: {stderr}");
    assert!(
        stderr.contains("<redacted>"),
        "expected redaction: {stderr}"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "must not retry TLS failures"
    );
}

#[tokio::test]
async fn cli_argument_validation_default_env_heading_alias_and_empty_responses() {
    let captured_path = Arc::new(tokio::sync::Mutex::new(String::new()));
    let captured_srv = captured_path.clone();

    let (addr, hits) = spawn_raw_server(move |mut stream| {
        let captured_srv = captured_srv.clone();
        async move {
            let req = read_http_request(&mut stream).await.unwrap();
            *captured_srv.lock().await = req.target.clone();
            if req.target == "/empty" {
                let _ = stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
            } else if req.target == "/not-found" {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 7\r\nConnection: close\r\n\r\nmissing",
                    )
                    .await;
            } else if req.target == "/redir" {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            } else {
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();

    // Nonexistent file -> exit 2
    let missing = tmp.path().join("does-not-exist.http");
    assert_eq!(
        run_cli_cmd(&["list", missing.to_str().unwrap()], None)
            .await
            .status
            .code(),
        Some(exit_code::INVALID_INPUT as i32)
    );
    assert_eq!(
        run_cli_cmd(&["run", missing.to_str().unwrap()], None)
            .await
            .status
            .code(),
        Some(exit_code::INVALID_INPUT as i32)
    );

    // Empty and Shared-only files -> list exits 0 with empty stdout, run exits 2
    let shared_only = tmp.path().join("shared_only.http");
    fs::write(&shared_only, "### Shared\nUser-Agent: test\n").unwrap();
    let list_shared = run_cli_cmd(&["list", shared_only.to_str().unwrap()], None).await;
    assert_eq!(list_shared.status.code(), Some(exit_code::OK as i32));
    assert!(list_shared.stdout.is_empty());
    assert_eq!(
        run_cli_cmd(&["run", shared_only.to_str().unwrap()], None)
            .await
            .status
            .code(),
        Some(exit_code::INVALID_INPUT as i32)
    );

    // Default `--env` is `dev` when omitted
    fs::write(
        tmp.path().join("http-client.env.json"),
        format!(r#"{{ "dev": {{ "BASE": "http://{addr}", "PROFILE": "dev_default" }} }}"#),
    )
    .unwrap();
    let req_file = tmp.path().join("cases.http");
    fs::write(
        &req_file,
        "\
@preamble = 1

### Shared
User-Agent: nuntio

### Unique Heading
GET {{BASE}}/profile/{{PROFILE}}

### Empty Reply
# @name empty_reply
DELETE {{BASE}}/empty

### Not Found
# @name not_found
GET {{BASE}}/not-found

### Redirect
# @name redir_req
GET {{BASE}}/redir
",
    )
    .unwrap();

    // Invalid CLI flags (--timeout, --line 0, out-of-range --line, preamble --line, Shared --line, wrong case --name) -> exit 2, 0 hits
    for bad_args in [
        vec![
            "run",
            req_file.to_str().unwrap(),
            "--name",
            "empty_reply",
            "--timeout",
            "0s",
        ],
        vec![
            "run",
            req_file.to_str().unwrap(),
            "--name",
            "empty_reply",
            "--timeout",
            "10",
        ],
        vec![
            "run",
            req_file.to_str().unwrap(),
            "--name",
            "empty_reply",
            "--timeout",
            "bogus",
        ],
        vec!["run", req_file.to_str().unwrap(), "--line", "0"],
        vec!["run", req_file.to_str().unwrap(), "--line", "999"],
        vec!["run", req_file.to_str().unwrap(), "--line", "1"],
        vec!["run", req_file.to_str().unwrap(), "--line", "3"],
        vec!["run", req_file.to_str().unwrap(), "--name", "EMPTY_REPLY"],
        vec!["run", req_file.to_str().unwrap(), "--name", "Shared"],
    ] {
        let out = run_cli_cmd(&bad_args, None).await;
        assert_eq!(
            out.status.code(),
            Some(exit_code::INVALID_INPUT as i32),
            "expected exit 2 for args {bad_args:?}, stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Unique heading alias works & uses default `--env dev`
    let heading_out = run_cli_cmd(
        &[
            "run",
            req_file.to_str().unwrap(),
            "--name",
            "Unique Heading",
        ],
        None,
    )
    .await;
    assert_eq!(heading_out.status.code(), Some(exit_code::OK as i32));
    assert_eq!(heading_out.stdout, b"ok");
    assert_eq!(captured_path.lock().await.as_str(), "/profile/dev_default");

    // 204 No Content in JSON mode: body_bytes == 0, encoding == utf8, data == ""
    let empty_out = run_cli_cmd(
        &[
            "run",
            req_file.to_str().unwrap(),
            "--name",
            "empty_reply",
            "--output",
            "json",
        ],
        None,
    )
    .await;
    assert_eq!(empty_out.status.code(), Some(exit_code::OK as i32));
    let empty_json: serde_json::Value = serde_json::from_slice(&empty_out.stdout).unwrap();
    assert_eq!(empty_json["response"]["status"], 204);
    assert_eq!(empty_json["response"]["body_bytes"], 0);
    assert_eq!(empty_json["response"]["body"]["encoding"], "utf8");
    assert_eq!(empty_json["response"]["body"]["data"], "");

    // 404 with --fail-on-http-error writes body AND exits 4
    let not_found_out = run_cli_cmd(
        &[
            "run",
            req_file.to_str().unwrap(),
            "--name",
            "not_found",
            "--fail-on-http-error",
        ],
        None,
    )
    .await;
    assert_eq!(
        not_found_out.status.code(),
        Some(exit_code::HTTP_STATUS_ERROR as i32)
    );
    assert_eq!(not_found_out.stdout, b"missing");

    // 302 with --fail-on-http-error still exits 0 (only 4xx/5xx fail)
    let redir_out = run_cli_cmd(
        &[
            "run",
            req_file.to_str().unwrap(),
            "--name",
            "redir_req",
            "--fail-on-http-error",
        ],
        None,
    )
    .await;
    assert_eq!(redir_out.status.code(), Some(exit_code::OK as i32));
}

#[tokio::test]
async fn executor_reuses_keep_alive_tcp_connection() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted_connections = Arc::new(AtomicUsize::new(0));
    let served_requests = Arc::new(AtomicUsize::new(0));
    let acc_srv = accepted_connections.clone();
    let req_srv = served_requests.clone();

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            acc_srv.fetch_add(1, Ordering::SeqCst);
            let req_srv = req_srv.clone();
            tokio::spawn(async move {
                while read_http_request(&mut stream).await.is_ok() {
                    req_srv.fetch_add(1, Ordering::SeqCst);
                    if stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });

    let executor = Executor::with_transport(NativeTransport::without_proxy().unwrap());
    let req = ResolvedRequest::http(
        Some("pooled".into()),
        "GET",
        format!("http://{addr}/pooled"),
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
    );

    for _ in 0..3 {
        let (_cancel, rx) = CancelHandle::new();
        let mut stream = executor
            .execute(&req, ExecuteOptions::default(), rx)
            .await
            .unwrap();
        let mut buf = Vec::new();
        write_body_response(&mut stream, &mut buf).await.unwrap();
        assert_eq!(buf, b"ok");
    }

    assert_eq!(served_requests.load(Ordering::SeqCst), 3);
    assert_eq!(
        accepted_connections.load(Ordering::SeqCst),
        1,
        "expected all 3 requests to reuse 1 keep-alive TCP connection"
    );
}

#[tokio::test]
async fn body_output_streams_incrementally_before_transfer_completes() {
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let release_cell = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));

    let (addr, _hits) = spawn_raw_server(move |mut stream| {
        let release_cell = release_cell.clone();
        async move {
            let _ = read_http_request(&mut stream).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n6\r\nfirst!\r\n",
                )
                .await;
            let _ = stream.flush().await;
            if let Some(rx) = release_cell.lock().await.take() {
                let _ = rx.await;
            }
            let _ = stream.write_all(b"7\r\nsecond!\r\n0\r\n\r\n").await;
            let _ = stream.flush().await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let req_file = tmp.path().join("stream.http");
    fs::write(&req_file, format!("GET http://{addr}/stream\n")).unwrap();

    let mut child = Command::new(nuntio_bin())
        .args(["run", req_file.to_str().unwrap()])
        .env("NUNTIO_CONFIG_DIR", tmp.path().join("_app_cfg"))
        .env("NUNTIO_DATA_DIR", tmp.path().join("_app_data"))
        .env("NUNTIO_STATE_DIR", tmp.path().join("_app_state"))
        .env("NUNTIO_CACHE_DIR", tmp.path().join("_app_cache"))
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdout = child.stdout.take().unwrap();
    // Read the first 6 bytes BEFORE releasing the second chunk from the server.
    let first_chunk = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut buf = [0u8; 6];
            stdout.read_exact(&mut buf).unwrap();
            (buf, stdout)
        }),
    )
    .await
    .expect("timed out waiting for incremental first chunk")
    .unwrap();
    assert_eq!(&first_chunk.0, b"first!");

    // Now let the server send the second chunk and finish.
    let _ = release_tx.send(());
    let mut stdout = first_chunk.1;
    let rest = tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).unwrap();
        buf
    })
    .await
    .unwrap();
    assert_eq!(rest, b"second!");

    let status = tokio::task::spawn_blocking(move || child.wait().unwrap())
        .await
        .unwrap();
    assert_eq!(status.code(), Some(exit_code::OK as i32));
}

#[cfg(unix)]
#[tokio::test]
async fn broken_stdout_pipe_returns_exit_code_5() {
    let (addr, _hits) = spawn_raw_server(|mut stream| async move {
        let _ = read_http_request(&mut stream).await;
        let big = vec![b'x'; 256 * 1024];
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            big.len()
        );
        let _ = stream.write_all(header.as_bytes()).await;
        let _ = stream.write_all(&big).await;
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let req_file = tmp.path().join("big.http");
    fs::write(&req_file, format!("GET http://{addr}/big\n")).unwrap();

    let mut child = Command::new(nuntio_bin())
        .args(["run", req_file.to_str().unwrap()])
        .env("NUNTIO_CONFIG_DIR", tmp.path().join("_app_cfg"))
        .env("NUNTIO_DATA_DIR", tmp.path().join("_app_data"))
        .env("NUNTIO_STATE_DIR", tmp.path().join("_app_state"))
        .env("NUNTIO_CACHE_DIR", tmp.path().join("_app_cache"))
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    // Immediately drop the read end of stdout so writes fail with EPIPE.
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
}
