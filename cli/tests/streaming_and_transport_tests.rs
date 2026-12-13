use std::fs;
use std::io::{self, BufRead, BufReader, Write as IoWrite};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http_body_util::Full;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use nuntio::curl::CurlTransport;
use nuntio::error::exit_code;
use nuntio::executor::{CancelHandle, ExecuteOptions, Executor};
use nuntio::native::NativeTransport;
use nuntio::output::{write_json_response, write_jsonl_response};
use nuntio::resolver::{ResolvedHeader, ResolvedRequest};
use nuntio::transport::TransportErrorKind;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn nuntio_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nuntio"))
}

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

async fn run_cli(args: &[&str], stdin_bytes: Option<&[u8]>) -> std::process::Output {
    let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let stdin_data = stdin_bytes.map(|b| b.to_vec());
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
            .env_remove("all_proxy")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if stdin_data.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        let mut child = cmd.spawn().expect("failed to spawn nuntio");
        if let Some(data) = stdin_data {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(&data).unwrap();
            drop(stdin);
        }
        child.wait_with_output().expect("failed waiting on nuntio")
    })
    .await
    .unwrap()
}

fn write_http_chunk(buf: &mut Vec<u8>, data: &[u8]) {
    buf.extend_from_slice(format!("{:x}\r\n", data.len()).as_bytes());
    buf.extend_from_slice(data);
    buf.extend_from_slice(b"\r\n");
}

#[tokio::test]
async fn sse_jsonl_reports_quiet_headers_first_preserves_split_utf8_and_closes_cleanly() {
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let release_cell = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));

    let (addr, _hits) = spawn_raw_server(move |mut stream| {
        let release_cell = release_cell.clone();
        async move {
            let _ = read_http_request(&mut stream).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: Text/Event-Stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .await;
            let _ = stream.flush().await;

            // Wait until the client has observed the `headers` record before sending any data.
            if let Some(rx) = release_cell.lock().await.take() {
                let _ = rx.await;
            }

            // Split a 4-byte UTF-8 emoji (`🚀` = F0 9F 9A 80) across two chunks and include comments & multiline data.
            let mut c1 = Vec::new();
            let mut p1 = b": keepalive\nevent: update\ndata: hi ".to_vec();
            p1.extend_from_slice(&[0xF0, 0x9F]);
            write_http_chunk(&mut c1, &p1);
            let _ = stream.write_all(&c1).await;
            let _ = stream.flush().await;

            tokio::time::sleep(Duration::from_millis(25)).await;

            let mut c2 = Vec::new();
            let mut p2 = vec![0x9A, 0x80];
            p2.extend_from_slice(b"\ndata: line2\n\n");
            write_http_chunk(&mut c2, &p2);
            c2.extend_from_slice(b"0\r\n\r\n");
            let _ = stream.write_all(&c2).await;
            let _ = stream.flush().await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();
    let sse_file = tmp.path().join("sse.http");
    fs::write(
        &sse_file,
        format!("# @no-cookie-jar\nGET http://{addr}/events\nAccept: application/json, text/event-stream\n"),
    )
    .unwrap();

    let mut child = Command::new(nuntio_bin())
        .args(["run", sse_file.to_str().unwrap(), "--output", "jsonl"])
        .env("NUNTIO_CONFIG_DIR", tmp.path().join("_app_cfg"))
        .env("NUNTIO_DATA_DIR", tmp.path().join("_app_data"))
        .env("NUNTIO_STATE_DIR", tmp.path().join("_app_state"))
        .env("NUNTIO_CACHE_DIR", tmp.path().join("_app_cache"))
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    // 1. Read the first JSONL line BEFORE releasing any SSE body bytes from the server.
    let (first_line, mut reader) = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::spawn_blocking(move || {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            (line, reader)
        }),
    )
    .await
    .expect("timed out waiting for immediate headers record")
    .unwrap();

    let hdr_json: serde_json::Value = serde_json::from_str(&first_line).unwrap();
    assert_eq!(hdr_json["version"], 1);
    assert_eq!(hdr_json["type"], "headers");
    assert_eq!(hdr_json["status"], 200);
    assert_eq!(hdr_json["http_version"], "HTTP/1.1");

    // 2. Now release the SSE chunks and read remaining lines until EOF.
    let _ = release_tx.send(());
    let rest_lines = tokio::task::spawn_blocking(move || {
        let mut lines = Vec::new();
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 0 {
            lines.push(std::mem::take(&mut line));
        }
        lines
    })
    .await
    .unwrap();

    let status = tokio::task::spawn_blocking(move || child.wait().unwrap())
        .await
        .unwrap();
    assert_eq!(status.code(), Some(exit_code::OK as i32));

    let mut assembled = Vec::new();
    let mut saw_end = None;
    for l in &rest_lines {
        let rec: serde_json::Value = serde_json::from_str(l).unwrap();
        assert_eq!(rec["version"], 1);
        match rec["type"].as_str().unwrap() {
            "chunk" => {
                assert_eq!(rec["encoding"], "base64");
                let bytes = STANDARD.decode(rec["data"].as_str().unwrap()).unwrap();
                assembled.extend_from_slice(&bytes);
            }
            "end" => saw_end = Some(rec),
            other => panic!("unexpected record type: {other}"),
        }
    }

    let expected_wire = ": keepalive\nevent: update\ndata: hi 🚀\ndata: line2\n\n";
    assert_eq!(String::from_utf8(assembled).unwrap(), expected_wire);

    let end = saw_end.expect("missing end record");
    assert_eq!(end["state"], "closed");
    assert_eq!(end["body_bytes"], expected_wire.len() as u64);
    assert!(
        end["timing"]["headers_ms"].as_u64().unwrap()
            <= end["timing"]["total_ms"].as_u64().unwrap()
    );
}

#[tokio::test]
async fn sse_deadline_stays_open_by_default_but_honors_explicit_timeout_and_finite_json_rules() {
    let (addr, _hits) = spawn_raw_server(|mut stream| async move {
        let req = read_http_request(&mut stream).await.unwrap();
        if req.target == "/sse-late" {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .await;
            let _ = stream.flush().await;
            // Wait longer than the 150ms establishment deadline before sending data.
            tokio::time::sleep(Duration::from_millis(280)).await;
            let mut chunk = Vec::new();
            write_http_chunk(&mut chunk, b"data: late\n\n");
            chunk.extend_from_slice(b"0\r\n\r\n");
            let _ = stream.write_all(&chunk).await;
        } else if req.target == "/sse-stall-head" {
            tokio::time::sleep(Duration::from_secs(2)).await;
        } else if req.target == "/json-slow" {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{\"a\":",
                )
                .await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        } else {
            let body = br#"{"kind":"finite"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.write_all(body).await;
        }
    })
    .await;

    let executor = Executor::with_transport(NativeTransport::without_proxy().unwrap());
    let sse_headers = vec![ResolvedHeader {
        name: "Accept".into(),
        value: "text/event-stream".into(),
    }];

    // 1. Default deadline (`enforce_timeout_on_sse = false`) allows established SSE past 150ms.
    let late_req = ResolvedRequest::http(
        None,
        "GET",
        format!("http://{addr}/sse-late"),
        None,
        sse_headers.clone(),
        Vec::new(),
        Vec::new(),
        None,
    );
    let (_c, rx) = CancelHandle::new();
    let mut stream = executor
        .execute(
            &late_req,
            ExecuteOptions {
                timeout: Duration::from_millis(150),
                enforce_timeout_on_sse: false,
            },
            rx,
        )
        .await
        .unwrap();
    assert!(stream.head().is_sse);
    let mut out = Vec::new();
    let summary = write_jsonl_response(&mut stream, &mut out).await.unwrap();
    assert_eq!(summary.body_bytes, b"data: late\n\n".len() as u64);

    // 2. Default deadline STILL times out if SSE headers never arrive.
    let stall_req = ResolvedRequest::http(
        None,
        "GET",
        format!("http://{addr}/sse-stall-head"),
        None,
        sse_headers.clone(),
        Vec::new(),
        Vec::new(),
        None,
    );
    let (_c, rx) = CancelHandle::new();
    let err = executor
        .execute(
            &stall_req,
            ExecuteOptions {
                timeout: Duration::from_millis(120),
                enforce_timeout_on_sse: false,
            },
            rx,
        )
        .await
        .err()
        .expect("expected pre-establishment timeout");
    assert_eq!(err.kind, TransportErrorKind::Timeout);

    // 3. Explicit `--timeout` bounds the ENTIRE SSE transfer (including after headers).
    let tmp = TempDir::new().unwrap();
    let explicit_file = tmp.path().join("explicit_sse.http");
    fs::write(
        &explicit_file,
        format!("GET http://{addr}/sse-late\nAccept: text/event-stream\n"),
    )
    .unwrap();
    let explicit_out = run_cli(
        &[
            "run",
            explicit_file.to_str().unwrap(),
            "--timeout",
            "120ms",
            "--output",
            "jsonl",
        ],
        None,
    )
    .await;
    assert_eq!(
        explicit_out.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    let lines: Vec<serde_json::Value> = String::from_utf8(explicit_out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.first().unwrap()["type"], "headers");
    let last = lines.last().unwrap();
    assert_eq!(last["type"], "end");
    assert_eq!(last["state"], "error");
    assert_eq!(last["code"], "timeout");

    // 4. Ordinary JSON reply to an `Accept: text/event-stream` request follows finite rules.
    let json_slow_req = ResolvedRequest::http(
        None,
        "GET",
        format!("http://{addr}/json-slow"),
        None,
        sse_headers.clone(),
        Vec::new(),
        Vec::new(),
        None,
    );
    let (_c, rx) = CancelHandle::new();
    let mut slow_stream = executor
        .execute(
            &json_slow_req,
            ExecuteOptions {
                timeout: Duration::from_millis(150),
                enforce_timeout_on_sse: false,
            },
            rx,
        )
        .await
        .unwrap();
    assert!(!slow_stream.head().is_sse);
    let mut sink = Vec::new();
    let json_err = write_jsonl_response(&mut slow_stream, &mut sink)
        .await
        .unwrap_err();
    assert_eq!(json_err.exit_code(), exit_code::TRANSPORT_FAILURE);

    let json_ok_req = ResolvedRequest::http(
        None,
        "GET",
        format!("http://{addr}/json-ok"),
        None,
        sse_headers,
        Vec::new(),
        Vec::new(),
        None,
    );
    let (_c, rx) = CancelHandle::new();
    let mut ok_stream = executor
        .execute(&json_ok_req, ExecuteOptions::default(), rx)
        .await
        .unwrap();
    assert!(!ok_stream.head().is_sse);
    let mut json_buf = Vec::new();
    write_json_response(&json_ok_req, &mut ok_stream, &mut json_buf)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&json_buf).unwrap();
    assert_eq!(parsed["response"]["body"]["data"], r#"{"kind":"finite"}"#);
}

#[tokio::test]
async fn jsonl_interruption_pre_header_error_and_cancellation() {
    let (addr, _hits) = spawn_raw_server(|mut stream| async move {
        let req = read_http_request(&mut stream).await.unwrap();
        if req.target == "/drop" {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .await;
            let mut c = Vec::new();
            write_http_chunk(&mut c, b"data: partial\n\n");
            let _ = stream.write_all(&c).await;
            let _ = stream.shutdown().await; // Drop without `0\r\n\r\n`!
        } else {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .await;
            let mut c = Vec::new();
            write_http_chunk(&mut c, b"data: alive\n\n");
            let _ = stream.write_all(&c).await;
            let _ = stream.flush().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();

    // 1. Mid-stream interruption preserves partial chunk & emits end(state=error, code=connection_closed).
    let drop_file = tmp.path().join("drop.http");
    fs::write(
        &drop_file,
        format!("GET http://{addr}/drop\nAccept: text/event-stream\n"),
    )
    .unwrap();
    let drop_out = run_cli(
        &["run", drop_file.to_str().unwrap(), "--output", "jsonl"],
        None,
    )
    .await;
    assert_eq!(
        drop_out.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    let drop_lines: Vec<serde_json::Value> = String::from_utf8(drop_out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(drop_lines[0]["type"], "headers");
    let mut partial = Vec::new();
    for rec in &drop_lines {
        if rec["type"] == "chunk" {
            partial.extend_from_slice(&STANDARD.decode(rec["data"].as_str().unwrap()).unwrap());
        }
    }
    assert_eq!(partial, b"data: partial\n\n");
    let end = drop_lines.last().unwrap();
    assert_eq!(end["type"], "end");
    assert_eq!(end["state"], "error");
    assert_eq!(end["code"], "connection_closed");
    assert_eq!(end["body_bytes"], 15);

    // 2. Failure before headers emits ONLY one `end` record with error code and message.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let dead_file = tmp.path().join("dead.http");
    fs::write(&dead_file, format!("GET http://{dead_addr}/nope\n")).unwrap();
    let dead_out = run_cli(
        &["run", dead_file.to_str().unwrap(), "--output", "jsonl"],
        None,
    )
    .await;
    assert_eq!(
        dead_out.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    let dead_lines: Vec<serde_json::Value> = String::from_utf8(dead_out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        dead_lines.len(),
        1,
        "only end record expected: {dead_lines:?}"
    );
    assert_eq!(dead_lines[0]["type"], "end");
    assert_eq!(dead_lines[0]["state"], "error");
    assert_eq!(dead_lines[0]["code"], "connection_failed");
    assert_eq!(dead_lines[0]["body_bytes"], 0);

    // 3. SIGTERM cancellation during open SSE retains partial chunk & emits end(state=cancelled), exit 130.
    #[cfg(unix)]
    {
        let live_file = tmp.path().join("live.http");
        fs::write(
            &live_file,
            format!("GET http://{addr}/live\nAccept: text/event-stream\n"),
        )
        .unwrap();
        let mut child = Command::new(nuntio_bin())
            .args(["run", live_file.to_str().unwrap(), "--output", "jsonl"])
            .env("NUNTIO_CONFIG_DIR", tmp.path().join("_app_cfg"))
            .env("NUNTIO_DATA_DIR", tmp.path().join("_app_data"))
            .env("NUNTIO_STATE_DIR", tmp.path().join("_app_state"))
            .env("NUNTIO_CACHE_DIR", tmp.path().join("_app_cache"))
            .env_remove("HTTP_PROXY")
            .env_remove("HTTPS_PROXY")
            .env_remove("ALL_PROXY")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        // Wait until headers + first chunk arrive.
        let (first_two, mut reader) = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::task::spawn_blocking(move || {
                let mut l1 = String::new();
                let mut l2 = String::new();
                reader.read_line(&mut l1).unwrap();
                reader.read_line(&mut l2).unwrap();
                (vec![l1, l2], reader)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&first_two[0]).unwrap()["type"],
            "headers"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&first_two[1]).unwrap()["type"],
            "chunk"
        );

        assert!(
            Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status()
                .unwrap()
                .success()
        );

        let tail = tokio::task::spawn_blocking(move || {
            let mut rest = Vec::new();
            let mut l = String::new();
            while reader.read_line(&mut l).unwrap() > 0 {
                rest.push(std::mem::take(&mut l));
            }
            rest
        })
        .await
        .unwrap();
        let status = tokio::task::spawn_blocking(move || child.wait().unwrap())
            .await
            .unwrap();
        assert_eq!(status.code(), Some(exit_code::CANCELLED as i32));
        let end: serde_json::Value = serde_json::from_str(tail.last().unwrap()).unwrap();
        assert_eq!(end["type"], "end");
        assert_eq!(end["state"], "cancelled");
        assert_eq!(end["body_bytes"], 13);
    }
}

#[tokio::test]
async fn transport_stdio_handles_binary_body_and_protocol_validation() {
    let captured = Arc::new(tokio::sync::Mutex::new(None::<CapturedRequest>));
    let cap_srv = captured.clone();

    let (addr, hits) = spawn_raw_server(move |mut stream| {
        let cap_srv = cap_srv.clone();
        async move {
            let req = read_http_request(&mut stream).await.unwrap();
            *cap_srv.lock().await = Some(req);
            let _ = stream
                .write_all(
                    b"HTTP/1.1 201 Created\r\nX-Reply: ok\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone",
                )
                .await;
        }
    })
    .await;

    let raw_body: Vec<u8> = vec![0x01, 0x02, 0xFF, 0xFE, b'Z'];
    let payload = serde_json::json!({
        "version": 1,
        "method": "POST",
        "url": format!("http://{addr}/upload"),
        "headers": [
            { "name": "Content-Type", "value": "application/octet-stream" },
            { "name": "X-Custom", "value": "stdio-test" }
        ],
        "body": {
            "encoding": "base64",
            "data": STANDARD.encode(&raw_body)
        },
        "timeout_ms": 5000,
        "explicit_timeout": false
    });

    let out = run_cli(
        &["transport", "--stdio"],
        Some(payload.to_string().as_bytes()),
    )
    .await;
    assert_eq!(
        out.status.code(),
        Some(exit_code::OK as i32),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let req = captured.lock().await.take().unwrap();
    assert_eq!(req.method, "POST");
    assert_eq!(req.target, "/upload");
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-custom") && v == "stdio-test")
    );
    assert!(
        req.headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v == "application/octet-stream")
    );
    assert_eq!(req.body, raw_body);

    let lines: Vec<serde_json::Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["type"], "headers");
    assert_eq!(lines[0]["status"], 201);
    assert_eq!(lines[1]["type"], "chunk");
    assert_eq!(
        STANDARD.decode(lines[1]["data"].as_str().unwrap()).unwrap(),
        b"done"
    );
    assert_eq!(lines[2]["type"], "end");
    assert_eq!(lines[2]["state"], "closed");
    assert_eq!(lines[2]["body_bytes"], 4);

    // Unsupported protocol version -> setup error exit 2, 0 new hits
    let bad_ver = serde_json::json!({
        "version": 99,
        "method": "GET",
        "url": format!("http://{addr}/never")
    });
    let ver_out = run_cli(
        &["transport", "--stdio"],
        Some(bad_ver.to_string().as_bytes()),
    )
    .await;
    assert_eq!(ver_out.status.code(), Some(exit_code::INVALID_INPUT as i32));
    let ver_end: serde_json::Value = serde_json::from_slice(&ver_out.stdout).unwrap();
    assert_eq!(ver_end["type"], "end");
    assert_eq!(ver_end["state"], "error");
    assert_eq!(ver_end["code"], "unsupported_protocol_version");

    // Unsupported option -> exit 2, 0 new hits
    let bad_opt = serde_json::json!({
        "version": 1,
        "method": "GET",
        "url": format!("http://{addr}/never"),
        "options": { "insecure": true }
    });
    let opt_out = run_cli(
        &["transport", "--stdio"],
        Some(bad_opt.to_string().as_bytes()),
    )
    .await;
    assert_eq!(opt_out.status.code(), Some(exit_code::INVALID_INPUT as i32));
    let opt_end: serde_json::Value = serde_json::from_slice(&opt_out.stdout).unwrap();
    assert_eq!(opt_end["code"], "unsupported_option");

    // Invalid JSON -> exit 2, 0 new hits
    let invalid_out = run_cli(&["transport", "--stdio"], Some(b"{not-json")).await;
    assert_eq!(
        invalid_out.status.code(),
        Some(exit_code::INVALID_INPUT as i32)
    );
    let invalid_end: serde_json::Value = serde_json::from_slice(&invalid_out.stdout).unwrap();
    assert_eq!(invalid_end["code"], "invalid_request");

    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn curl_transport_compatibility_reserved_flags_and_missing_executable() {
    let (addr, hits) = spawn_raw_server(|mut stream| async move {
        let req = read_http_request(&mut stream).await.unwrap();
        if req.target == "/start" {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        } else if req.target == "/sse" {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .await;
            let mut c = Vec::new();
            write_http_chunk(&mut c, b"data: via-curl\n\n");
            c.extend_from_slice(b"0\r\n\r\n");
            let _ = stream.write_all(&c).await;
        } else {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nSet-Cookie: c1=a\r\nSet-Cookie: c2=b\r\nContent-Length: 7\r\nConnection: close\r\n\r\narrived",
                )
                .await;
        }
    })
    .await;

    let tmp = TempDir::new().unwrap();

    // 1. `# @curl-location` fails BEFORE sending in native mode (0 hits) and cites `--location`.
    let loc_file = tmp.path().join("loc.http");
    fs::write(
        &loc_file,
        format!("# @curl-location\nGET http://{addr}/start\n"),
    )
    .unwrap();
    let native_err = run_cli(&["run", loc_file.to_str().unwrap()], None).await;
    assert_eq!(
        native_err.status.code(),
        Some(exit_code::INVALID_INPUT as i32)
    );
    assert!(
        String::from_utf8_lossy(&native_err.stderr).contains("--location"),
        "stderr: {}",
        String::from_utf8_lossy(&native_err.stderr)
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 2. Reserved output-channel curl flags fail BEFORE sending even with `--transport curl`.
    let reserved_file = tmp.path().join("reserved.http");
    fs::write(
        &reserved_file,
        format!("# @curl-output /tmp/hijack.txt\nGET http://{addr}/final\n"),
    )
    .unwrap();
    let reserved_err = run_cli(
        &[
            "run",
            reserved_file.to_str().unwrap(),
            "--transport",
            "curl",
        ],
        None,
    )
    .await;
    assert_eq!(
        reserved_err.status.code(),
        Some(exit_code::INVALID_INPUT as i32)
    );
    assert!(String::from_utf8_lossy(&reserved_err.stderr).contains("reserved"));
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 3. With `--transport curl`, `# @curl-location` follows the 302 redirect and preserves duplicate headers in JSON!
    let curl_json = run_cli(
        &[
            "run",
            loc_file.to_str().unwrap(),
            "--transport",
            "curl",
            "--output",
            "json",
        ],
        None,
    )
    .await;
    assert_eq!(
        curl_json.status.code(),
        Some(exit_code::OK as i32),
        "stderr: {}",
        String::from_utf8_lossy(&curl_json.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&curl_json.stdout).unwrap();
    assert_eq!(parsed["response"]["status"], 200);
    assert_eq!(parsed["response"]["body"]["data"], "arrived");
    let cookies: Vec<&str> = parsed["response"]["headers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| h["name"] == "set-cookie")
        .map(|h| h["value"].as_str().unwrap())
        .collect();
    assert_eq!(cookies, vec!["c1=a", "c2=b"]);

    // 4. SSE works through `--transport curl --output jsonl` too.
    let sse_file = tmp.path().join("curl_sse.http");
    fs::write(
        &sse_file,
        format!("GET http://{addr}/sse\nAccept: text/event-stream\n"),
    )
    .unwrap();
    let curl_sse = run_cli(
        &[
            "run",
            sse_file.to_str().unwrap(),
            "--transport",
            "curl",
            "--output",
            "jsonl",
        ],
        None,
    )
    .await;
    assert_eq!(curl_sse.status.code(), Some(exit_code::OK as i32));
    let sse_lines: Vec<serde_json::Value> = String::from_utf8(curl_sse.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(sse_lines[0]["type"], "headers");
    assert_eq!(sse_lines.last().unwrap()["state"], "closed");
    assert_eq!(sse_lines.last().unwrap()["body_bytes"], 16);

    // 5. Missing curl executable is treated as a setup error (exit code 2).
    let missing_exec = Executor::with_curl(CurlTransport::new("nuntio-nonexistent-curl-bin-999"));
    let req = ResolvedRequest::http(
        None,
        "GET",
        format!("http://{addr}/final"),
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
    );
    let (_c, rx) = CancelHandle::new();
    let err = missing_exec
        .execute(&req, ExecuteOptions::default(), rx)
        .await
        .err()
        .expect("expected missing executable setup error");
    assert_eq!(err.kind, TransportErrorKind::Setup);
    assert_eq!(
        nuntio::error::NuntioError::from(err).exit_code(),
        exit_code::INVALID_INPUT
    );
}

#[tokio::test]
async fn tls_verifies_certificates_and_negotiates_http2_over_alpn() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    let cert_der = certified.cert.der().clone();
    let cert_pem = certified.cert.pem();
    let key_der =
        rustls_pki_types::PrivateKeyDer::try_from(certified.signing_key.serialize_der()).unwrap();

    let mut server_cfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .unwrap();
    server_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_cfg));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(tcp).await {
                    let io = TokioIo::new(tls);
                    let service = service_fn(|_req| async {
                        Ok::<_, std::convert::Infallible>(
                            hyper::Response::builder()
                                .status(200)
                                .header("content-type", "application/json")
                                .body(Full::new(bytes::Bytes::from_static(br#"{"proto":"h2"}"#)))
                                .unwrap(),
                        )
                    });
                    let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                        .serve_connection(io, service)
                        .await;
                }
            });
        }
    });

    // 1. Default standalone CLI rejects the self-signed certificate with `tls_error` and exit code 3.
    let tmp = TempDir::new().unwrap();
    let https_file = tmp.path().join("https.http");
    fs::write(&https_file, format!("GET https://{addr}/h2\n")).unwrap();
    let rejected = run_cli(
        &["run", https_file.to_str().unwrap(), "--output", "jsonl"],
        None,
    )
    .await;
    assert_eq!(
        rejected.status.code(),
        Some(exit_code::TRANSPORT_FAILURE as i32)
    );
    let end: serde_json::Value = serde_json::from_slice(&rejected.stdout).unwrap();
    assert_eq!(end["type"], "end");
    assert_eq!(end["state"], "error");
    assert_eq!(end["code"], "tls_error");

    // 2. When trusting the local test CA, NativeTransport negotiates HTTP/2 via ALPN cleanly.
    let cert = reqwest::Certificate::from_pem(cert_pem.as_bytes()).unwrap();
    let client = reqwest::Client::builder()
        .add_root_certificate(cert)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    let executor = Executor::with_transport(NativeTransport::from_client(client));
    let req = ResolvedRequest::http(
        Some("h2_check".into()),
        "GET",
        format!("https://{addr}/h2"),
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        None,
    );
    let (_c, rx) = CancelHandle::new();
    let mut stream = executor
        .execute(&req, ExecuteOptions::default(), rx)
        .await
        .unwrap();
    let mut out = Vec::new();
    write_json_response(&req, &mut stream, &mut out)
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(parsed["response"]["status"], 200);
    assert_eq!(parsed["response"]["http_version"], "HTTP/2");
    assert_eq!(parsed["response"]["body"]["data"], r#"{"proto":"h2"}"#);
}
