use std::fs;
use std::net::SocketAddr;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nuntio::app::history::{
    ExecutionCompletion, ExecutionFinishInput, ExecutionStartInput, HistoryStore,
};
use nuntio::app::paths::AppPaths;
use nuntio::assertions::{AssertionResult, AssertionSummary};
use nuntio::error::exit_code;
use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;

fn nuntio_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nuntio")
}

async fn run_cli(args: &[&str], app_dir: &TempDir) -> Output {
    Command::new(nuntio_bin())
        .args(args)
        .env("NUNTIO_CONFIG_DIR", app_dir.path().join("config"))
        .env("NUNTIO_DATA_DIR", app_dir.path().join("data"))
        .env("NUNTIO_STATE_DIR", app_dir.path().join("state"))
        .env("NUNTIO_CACHE_DIR", app_dir.path().join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .expect("spawn nuntio")
}

async fn read_full_http_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return (String::from_utf8_lossy(&buf).into_owned(), Vec::new());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            if k.eq_ignore_ascii_case("content-length") {
                v.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = buf[header_end..buf.len().min(header_end + content_len)].to_vec();
    (head, body)
}

async fn spawn_server<F, Fut>(handler: F) -> (SocketAddr, Arc<AtomicUsize>)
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
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let h = handler.clone();
            tokio::spawn(async move {
                h(stream).await;
            });
        }
    });

    (addr, hits)
}

#[tokio::test]
async fn assertions_pass_fail_shared_json_output_and_sqlite_v1_to_v2_migration() {
    let (addr, hits) = spawn_server(|mut stream| async move {
        let (head, _) = read_full_http_request(&mut stream).await;
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        if path == "/ok" {
            let body = r#"{"ok":true,"user":{"name":"Erick","roles":["admin","dev"]}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-App: nuntio-core\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        } else {
            let body = r#"{"ok":false,"error":"denied"}"#;
            let resp = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    })
    .await;

    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    let file = ws.path().join("assertions.http");
    fs::write(
        &file,
        format!(
            "\
### Shared
# @assert duration < 10000

### Passing Test
# @name passing
# @assert status == 200
# @assert header X-App == \"nuntio-core\"
# @assert body $.ok == true
# @assert body $.user.name matches \"^Er\"
# @assert body $.user.roles contains \"admin\"
GET http://{addr}/ok

### Failing Test
# @name failing
# @assert status == 200
# @assert body $.ok == true
GET http://{addr}/denied

### Invalid Syntax
# @name invalid_assert
# @assert bogus_subject == 1
GET http://{addr}/ok
"
        ),
    )
    .unwrap();

    // 1. Invalid assertion syntax fails BEFORE sending any HTTP call (exit 2, 0 hits!)
    let bad = run_cli(&["run", file.to_str().unwrap(), "invalid_assert"], &app_dir).await;
    assert_eq!(bad.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 2. Passing test -> exit 0 + JSON output includes `"assertions"` summary
    let pass = run_cli(
        &["run", file.to_str().unwrap(), "passing", "--output", "json"],
        &app_dir,
    )
    .await;
    assert_eq!(
        pass.status.code(),
        Some(exit_code::OK as i32),
        "stderr: {}",
        String::from_utf8_lossy(&pass.stderr)
    );
    let pass_json: Value = serde_json::from_slice(&pass.stdout).unwrap();
    assert_eq!(pass_json["assertions"]["passed"], 6);
    assert_eq!(pass_json["assertions"]["failed"], 0);
    assert_eq!(pass_json["assertions"]["total"], 6);

    // 3. Failing test -> exit 6 (ASSERTION_FAILED), stdout still contains valid JSON with assertion failures
    let fail = run_cli(
        &["run", file.to_str().unwrap(), "failing", "--output", "json"],
        &app_dir,
    )
    .await;
    assert_eq!(fail.status.code(), Some(exit_code::ASSERTION_FAILED as i32));
    let fail_json: Value = serde_json::from_slice(&fail.stdout).unwrap();
    assert_eq!(fail_json["response"]["status"], 403);
    assert_eq!(fail_json["assertions"]["passed"], 1); // Shared duration < 10000 passed
    assert_eq!(fail_json["assertions"]["failed"], 2);
    let stderr_text = String::from_utf8_lossy(&fail.stderr);
    assert!(
        stderr_text.contains("[FAIL] status == 200"),
        "stderr: {stderr_text}"
    );

    // 4. SQLite v1 -> v2 schema migration preserves existing rows and persists assertion summaries
    let mig_dir = TempDir::new().unwrap();
    let paths = AppPaths {
        config_dir: mig_dir.path().join("config"),
        data_dir: mig_dir.path().join("data"),
        state_dir: mig_dir.path().join("state"),
        cache_dir: mig_dir.path().join("cache"),
    };
    fs::create_dir_all(&paths.data_dir).unwrap();
    {
        let conn = Connection::open(paths.history_db()).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
             CREATE TABLE executions (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                project_name TEXT,
                source_path TEXT NOT NULL,
                request_id TEXT NOT NULL,
                request_fingerprint TEXT NOT NULL,
                request_name TEXT,
                method TEXT NOT NULL,
                sanitized_url TEXT NOT NULL,
                environment TEXT NOT NULL,
                transport TEXT NOT NULL,
                started_at TEXT NOT NULL,
                completed_at TEXT,
                status INTEGER,
                http_version TEXT,
                headers_ms INTEGER,
                total_ms INTEGER,
                received_bytes INTEGER NOT NULL DEFAULT 0,
                completion_state TEXT NOT NULL,
                error_category TEXT,
                error_message TEXT,
                is_sse INTEGER NOT NULL DEFAULT 0,
                request_body_state TEXT NOT NULL DEFAULT 'not_retained',
                response_body_state TEXT NOT NULL DEFAULT 'not_retained',
                headers_retained INTEGER NOT NULL DEFAULT 0,
                annotations TEXT,
                tags TEXT NOT NULL DEFAULT '[]'
             );
             CREATE TABLE execution_headers (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                execution_id TEXT NOT NULL REFERENCES executions(id) ON DELETE CASCADE,
                direction TEXT NOT NULL,
                ordinal INTEGER NOT NULL,
                name TEXT NOT NULL,
                value TEXT NOT NULL
             );
             CREATE TABLE execution_payloads (
                execution_id TEXT NOT NULL REFERENCES executions(id) ON DELETE CASCADE,
                direction TEXT NOT NULL,
                file_name TEXT NOT NULL,
                retained_bytes INTEGER NOT NULL,
                total_bytes INTEGER NOT NULL,
                truncated INTEGER NOT NULL DEFAULT 0,
                content_encoding TEXT NOT NULL,
                PRIMARY KEY (execution_id, direction)
             );
             INSERT INTO schema_migrations (version, applied_at) VALUES (1, '2026-01-01T00:00:00Z');
             INSERT INTO executions (id, project_id, source_path, request_id, request_fingerprint, method, sanitized_url, environment, transport, started_at, completion_state)
             VALUES ('legacy-v1-row', 'p1', 'a.http', 'r1', 'fp1', 'GET', 'https://example.com', 'dev', 'native', '2026-01-01T00:00:00Z', 'closed');",
        )
        .unwrap();
    }
    let mut store = HistoryStore::open(&paths).unwrap();
    let legacy = store
        .get_execution_detail("legacy-v1-row")
        .unwrap()
        .unwrap();
    assert_eq!(legacy.record.id, "legacy-v1-row");
    assert!(legacy.record.assertions.is_none());

    store
        .record_start(&ExecutionStartInput {
            id: "v2-assert-row".into(),
            project_id: "p1".into(),
            project_name: None,
            source_path: "a.http".into(),
            request_id: "r1".into(),
            request_fingerprint: "fp1".into(),
            request_name: Some("test".into()),
            protocol: nuntio::protocol::Protocol::Http,
            method: "GET".into(),
            sanitized_url: "https://example.com".into(),
            environment: "dev".into(),
            transport: "native".into(),
            started_at: "2026-01-02T00:00:00Z".into(),
        })
        .unwrap();
    let summary = AssertionSummary {
        passed: 1,
        failed: 1,
        total: 2,
        results: vec![
            AssertionResult {
                expr: "status == 200".into(),
                ok: true,
                actual: Some("200".into()),
                expected: Some("200".into()),
                message: None,
            },
            AssertionResult {
                expr: "body $.ok == true".into(),
                ok: false,
                actual: Some("false".into()),
                expected: Some("true".into()),
                message: Some("mismatch".into()),
            },
        ],
    };
    store
        .record_finish(
            &ExecutionFinishInput {
                id: "v2-assert-row".into(),
                completed_at: "2026-01-02T00:00:01Z".into(),
                status: Some(200),
                grpc_status: None,
                http_version: Some("HTTP/1.1".into()),
                headers_ms: Some(4),
                total_ms: Some(9),
                received_bytes: 16,
                completion_state: ExecutionCompletion::Closed,
                error_category: None,
                error_message: None,
                is_sse: false,
                request_headers: None,
                response_headers: None,
                request_body: None,
                response_body: None,
                assertions: Some(summary),
            },
            1024,
        )
        .unwrap();
    let v2 = store
        .get_execution_detail("v2-assert-row")
        .unwrap()
        .unwrap();
    let loaded = v2.record.assertions.unwrap();
    assert_eq!(loaded.passed, 1);
    assert_eq!(loaded.failed, 1);
    assert_eq!(loaded.results.len(), 2);
}

#[tokio::test]
async fn request_chaining_exports_no_deps_and_pre_send_graph_validation() {
    let target_hits = Arc::new(AtomicUsize::new(0));
    let target_hits_srv = target_hits.clone();

    let (addr, total_hits) = spawn_server(move |mut stream| {
        let target_hits_srv = target_hits_srv.clone();
        async move {
            let (head, _) = read_full_http_request(&mut stream).await;
            let path = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            match path {
                "/login" => {
                    let body = r#"{"token":"tok_abc_999","user":{"id":42}}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Trace-Id: tr-777\r\nSet-Cookie: sid=cookie_xyz; Path=/; HttpOnly\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "/fail-login" => {
                    let body = r#"{"error":"bad creds"}"#;
                    let resp = format!(
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                p if p.starts_with("/users/") => {
                    target_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let auth = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("authorization")
                                .then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();
                    let trace = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("x-trace-copy")
                                .then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();
                    let sid = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("x-sid")
                                .then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();
                    let body = serde_json::json!({
                        "path": p,
                        "auth": auth,
                        "trace": trace,
                        "sid": sid,
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                _ => {
                    let _ = stream
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                }
            }
        }
    })
    .await;

    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    let chain_file = ws.path().join("chain.http");
    fs::write(
        &chain_file,
        format!(
            "\
### Login
# @name login
# @env-json-key AUTH_TOKEN = $.token
# @env-header-key TRACE_HDR = X-Trace-Id
POST http://{addr}/login

### Profile
# @name profile
# @assert status == 200
# @assert body $.path == \"/users/42\"
GET http://{addr}/users/{{{{login.response.body.$.user.id}}}}
Authorization: Bearer {{{{AUTH_TOKEN}}}}
X-Trace-Copy: {{{{TRACE_HDR}}}}
X-Sid: {{{{login.response.cookies.sid}}}}

### Cycle A
# @name cyc_a
GET http://{addr}/a?x={{{{cyc_b.response.body.$.x}}}}

### Cycle B
# @name cyc_b
GET http://{addr}/b?x={{{{cyc_a.response.body.$.x}}}}

### Undefined Ref
# @name bad_ref
GET http://{addr}/u?t={{{{ghost.response.body.$.token}}}}

### Failing Prereq
# @name fail_login
POST http://{addr}/fail-login

### Depends On Failing
# @name after_fail
GET http://{addr}/users/{{{{fail_login.response.body.$.id}}}}
"
        ),
    )
    .unwrap();

    // 1. Cycle and undefined references reject BEFORE sending (0 hits!)
    let cyc = run_cli(&["run", chain_file.to_str().unwrap(), "cyc_a"], &app_dir).await;
    assert_eq!(cyc.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert!(String::from_utf8_lossy(&cyc.stderr).contains("circular"));
    let undef = run_cli(&["run", chain_file.to_str().unwrap(), "bad_ref"], &app_dir).await;
    assert_eq!(undef.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert!(String::from_utf8_lossy(&undef.stderr).contains("ghost"));
    assert_eq!(total_hits.load(Ordering::SeqCst), 0);

    // 2. `--no-deps` refuses to execute prerequisites automatically (0 hits!)
    let nodeps = run_cli(
        &["run", chain_file.to_str().unwrap(), "profile", "--no-deps"],
        &app_dir,
    )
    .await;
    assert_eq!(nodeps.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert!(String::from_utf8_lossy(&nodeps.stderr).contains("--no-deps"));
    assert_eq!(total_hits.load(Ordering::SeqCst), 0);

    // 3. Auto-executes `login` -> `profile` and outputs ONLY `profile` JSON to stdout!
    let ok = run_cli(
        &[
            "run",
            chain_file.to_str().unwrap(),
            "profile",
            "--output",
            "json",
        ],
        &app_dir,
    )
    .await;
    assert_eq!(
        ok.status.code(),
        Some(exit_code::OK as i32),
        "stderr: {}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let parsed: Value = serde_json::from_slice(&ok.stdout).unwrap();
    let body_inner: Value =
        serde_json::from_str(parsed["response"]["body"]["data"].as_str().unwrap()).unwrap();
    assert_eq!(body_inner["path"], "/users/42");
    assert_eq!(body_inner["auth"], "Bearer tok_abc_999");
    assert_eq!(body_inner["trace"], "tr-777");
    assert_eq!(body_inner["sid"], "cookie_xyz");
    assert_eq!(target_hits.load(Ordering::SeqCst), 1);

    // 4. Prerequisite HTTP 500 aborts chain BEFORE invoking target!
    let aborted = run_cli(
        &["run", chain_file.to_str().unwrap(), "after_fail"],
        &app_dir,
    )
    .await;
    assert_eq!(
        aborted.status.code(),
        Some(exit_code::HTTP_STATUS_ERROR as i32)
    );
    assert_eq!(target_hits.load(Ordering::SeqCst), 1); // unchanged!
}

#[tokio::test]
async fn file_includes_redirects_multipart_prompts_and_non_tty_multi_request_safety() {
    let (addr, hits) = spawn_server(|mut stream| async move {
        let (head, body) = read_full_http_request(&mut stream).await;
        let path = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        let ct = head
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("content-type")
                    .then(|| v.trim().to_string())
            })
            .unwrap_or_default();

        if path == "/echo-raw" {
            let resp_head = format!(
                "HTTP/1.1 200 OK\r\nX-Req-CT: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp_head.as_bytes()).await;
            let _ = stream.write_all(&body).await;
        } else if path == "/download" {
            let payload: &[u8] = b"\x89PNG\r\n\x1a\nBIN";
            let resp_head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(resp_head.as_bytes()).await;
            let _ = stream.write_all(payload).await;
        } else {
            let auth = head
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("authorization")
                        .then(|| v.trim().to_string())
                })
                .unwrap_or_default();
            let resp_body = serde_json::json!({
                "path": path,
                "ct": ct,
                "auth": auth,
                "body_str": String::from_utf8_lossy(&body),
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    })
    .await;

    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();

    fs::write(
        ws.path().join("template.json"),
        r#"{"item":"{{item_name}}"}"#,
    )
    .unwrap();
    let raw_bin: &[u8] = &[0x00, 0xff, 0x10, 0xab, b'{', b'{', b'x', b'}', b'}'];
    fs::write(ws.path().join("raw.bin"), raw_bin).unwrap();
    fs::write(ws.path().join("upload.bin"), b"FILE_BYTES_123").unwrap();

    let file = ws.path().join("io.http");
    fs::write(
        &file,
        format!(
            "\
@item_name = widget

### Text Include
# @name text_inc
POST http://{addr}/echo-raw

< ./template.json

### Raw Include
# @name raw_inc
POST http://{addr}/echo-raw

<@ ./raw.bin

### Missing Include
# @name missing_inc
POST http://{addr}/echo-raw

< ./does-not-exist.json

### Redirect Overwrite
# @name redir_over
GET http://{addr}/download
>>! ./exported.bin

### Redirect Append
# @name redir_append
GET http://{addr}/download
>> ./exported.bin

### Multipart Simplified
# @name multipart_req
POST http://{addr}/multipart
Content-Type: multipart/form-data

title = Report {{{{item_name}}}}
attachment = < ./upload.bin; type=application/octet-stream; filename=report.bin

### Prompted Request
# @name prompted
# @prompt user Username
# @secret api_key API Key
GET http://{addr}/whoami?u={{{{user}}}}
Authorization: Bearer {{{{api_key}}}}
"
        ),
    )
    .unwrap();

    // 1. Multi-request file without selector on non-TTY returns exit 2 immediately (never hangs)
    let multi = run_cli(&["run", file.to_str().unwrap()], &app_dir).await;
    assert_eq!(multi.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 2. Missing body include file fails pre-send (exit 2, 0 hits!)
    let miss = run_cli(&["run", file.to_str().unwrap(), "missing_inc"], &app_dir).await;
    assert_eq!(miss.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 3. Text include `<` interpolates variables and infers application/json
    let text_out = run_cli(
        &[
            "run",
            file.to_str().unwrap(),
            "text_inc",
            "--output",
            "json",
        ],
        &app_dir,
    )
    .await;
    assert_eq!(text_out.status.code(), Some(exit_code::OK as i32));
    let text_json: Value = serde_json::from_slice(&text_out.stdout).unwrap();
    assert_eq!(
        text_json["response"]["body"]["data"],
        r#"{"item":"widget"}"#
    );
    let headers = text_json["response"]["headers"].as_array().unwrap();
    assert!(headers.iter().any(|h| {
        h["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case("x-req-ct"))
            && h["value"].as_str() == Some("application/json")
    }));

    // 4. Raw include `<@` sends exact uninterpolated binary bytes
    let raw_out = run_cli(&["run", file.to_str().unwrap(), "raw_inc"], &app_dir).await;
    assert_eq!(raw_out.status.code(), Some(exit_code::OK as i32));
    assert_eq!(raw_out.stdout, raw_bin);

    // 5. `>>!` overwrites and `>>` appends exact raw bytes
    let exp_path = ws.path().join("exported.bin");
    fs::write(&exp_path, b"OLD_DATA").unwrap();
    let r1 = run_cli(&["run", file.to_str().unwrap(), "redir_over"], &app_dir).await;
    assert_eq!(r1.status.code(), Some(exit_code::OK as i32));
    assert_eq!(fs::read(&exp_path).unwrap(), b"\x89PNG\r\n\x1a\nBIN");

    let r2 = run_cli(&["run", file.to_str().unwrap(), "redir_append"], &app_dir).await;
    assert_eq!(r2.status.code(), Some(exit_code::OK as i32));
    assert_eq!(
        fs::read(&exp_path).unwrap(),
        b"\x89PNG\r\n\x1a\nBIN\x89PNG\r\n\x1a\nBIN"
    );

    // 6. Simplified multipart/form-data encodes RFC 7578 parts with boundary
    let mp_out = run_cli(&["run", file.to_str().unwrap(), "multipart_req"], &app_dir).await;
    assert_eq!(
        mp_out.status.code(),
        Some(exit_code::OK as i32),
        "stderr: {}",
        String::from_utf8_lossy(&mp_out.stderr)
    );
    let mp_json: Value = serde_json::from_slice(&mp_out.stdout).unwrap();
    assert!(
        mp_json["ct"]
            .as_str()
            .unwrap()
            .starts_with("multipart/form-data; boundary=----NuntioFormBoundary")
    );
    let mp_body = mp_json["body_str"].as_str().unwrap();
    assert!(mp_body.contains("name=\"title\"\r\n\r\nReport widget\r\n"));
    assert!(mp_body.contains("name=\"attachment\"; filename=\"report.bin\""));
    assert!(mp_body.contains("FILE_BYTES_123"));

    // 7. `# @prompt` + `# @secret`: fails on non-TTY without `--var`, succeeds with `--var`
    let before_prompt_hits = hits.load(Ordering::SeqCst);
    let no_var = run_cli(&["run", file.to_str().unwrap(), "prompted"], &app_dir).await;
    assert_eq!(no_var.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert_eq!(hits.load(Ordering::SeqCst), before_prompt_hits);

    let with_var = run_cli(
        &[
            "run",
            file.to_str().unwrap(),
            "prompted",
            "--var",
            "user=alice",
            "--var",
            "api_key=super_secret_999",
        ],
        &app_dir,
    )
    .await;
    assert_eq!(with_var.status.code(), Some(exit_code::OK as i32));
    assert!(
        !String::from_utf8_lossy(&with_var.stderr).contains("super_secret_999"),
        "secret must never leak to stderr"
    );
    let p_json: Value = serde_json::from_slice(&with_var.stdout).unwrap();
    assert_eq!(p_json["path"], "/whoami?u=alice");
    assert_eq!(p_json["auth"], "Bearer super_secret_999");

    // 8. `# @jq` directive filters stdout response body when `jq` is installed
    if std::process::Command::new("jq")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        let jq_file = ws.path().join("jq_test.http");
        fs::write(
            &jq_file,
            format!(
                "# @jq .path\n# @assert status == 200\n# @assert body $.path == \"/jq-check\"\nGET http://{addr}/jq-check\n"
            ),
        )
        .unwrap();
        let jq_out = run_cli(&["run", jq_file.to_str().unwrap()], &app_dir).await;
        assert_eq!(
            jq_out.status.code(),
            Some(exit_code::OK as i32),
            "stderr: {}",
            String::from_utf8_lossy(&jq_out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&jq_out.stdout).trim(),
            "\"/jq-check\""
        );
    }

    // 9. Verify real repo `examples/demo.http` parity: #1..#18 are Valid in native mode;
    // #19 (`# @curl-*`) is Valid in curl mode and Unsupported in native mode; #20 (`# @load`) stays Unsupported.
    let repo_examples = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("examples")
        .join("demo.http");
    let ws_native = nuntio::app::workspace::discover_workspace(
        "demo",
        &repo_examples,
        None,
        nuntio::transport::TransportMode::Native,
    )
    .unwrap();
    let reqs_native = ws_native.all_requests();
    assert!(reqs_native.len() >= 20);
    for (i, req) in reqs_native.iter().take(18).enumerate() {
        assert!(
            matches!(
                req.validation,
                nuntio::app::workspace::RequestValidationState::Valid
            ),
            "demo.http request #{} ('{}') should be Valid in native mode, got {:?}",
            i + 1,
            req.label,
            req.validation
        );
    }
    assert!(matches!(
        reqs_native[18].validation,
        nuntio::app::workspace::RequestValidationState::Unsupported { .. }
    ));
    // #20 (`# @load` + `# @data`) and #23 (`# @scenario` plan) are now Valid in standalone mode!
    assert!(matches!(
        reqs_native[19].validation,
        nuntio::app::workspace::RequestValidationState::Valid
    ));
    assert!(reqs_native.iter().any(|r| r.block.is_plan
        && matches!(
            r.validation,
            nuntio::app::workspace::RequestValidationState::Valid
        )));

    let ws_curl = nuntio::app::workspace::discover_workspace(
        "demo",
        &repo_examples,
        None,
        nuntio::transport::TransportMode::Curl,
    )
    .unwrap();
    assert!(matches!(
        ws_curl.all_requests()[18].validation,
        nuntio::app::workspace::RequestValidationState::Valid
    ));
}

#[tokio::test]
async fn cli_native_cookie_jar_load_scenarios_and_openapi_commands() {
    let (addr, _hits) = spawn_server(|mut stream| async move {
        let (head, _) = read_full_http_request(&mut stream).await;
        let first = head.lines().next().unwrap_or("");
        let lower = head.to_ascii_lowercase();
        let resp = if first.starts_with("GET /login") {
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: sess=tok_abc; Path=/\r\nContent-Length: 22\r\nConnection: close\r\n\r\n{\"user\":\"u_42\",\"ok\":1}".to_string()
        } else if first.starts_with("GET /profile") {
            let ok = lower.contains("cookie: sess=tok_abc");
            let body = format!("{{\"cookie_ok\":{ok},\"path\":\"{first}\"}}");
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        } else {
            let body = format!("{{\"ok\":true,\"line\":\"{first}\"}}");
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        };
        let _ = stream.write_all(resp.as_bytes()).await;
    })
    .await;

    let ws = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let http_path = ws.path().join("parity.http");
    fs::write(ws.path().join("data.csv"), "sku\nSKU1\nSKU2\n").unwrap();
    fs::write(
        ws.path().join("openapi.yaml"),
        format!(
            "openapi: 3.0.3\ninfo:\n  title: Parity Spec\n  version: \"1.0\"\nservers:\n  - url: http://{addr}\npaths:\n  /health:\n    get:\n      summary: Health check\n      responses:\n        \"200\":\n          description: OK\n"
        ),
    )
    .unwrap();
    fs::write(
        &http_path,
        format!(
            r#"### Login Cookie
# @name login_step
# @cookie-jar ./test.jar
GET http://{addr}/login

### Check Cookie
# @name profile_step
# @cookie-jar ./test.jar
# @assert status == 200
# @assert body $.cookie_ok == true
GET http://{addr}/profile/{{{{login_step.response.body.$.user}}}}

### No Cookie Jar
# @name no_cookie
# @no-cookie-jar
# @assert body $.cookie_ok == false
GET http://{addr}/profile/guest

### Bench Item
# @name bench_item
# @load requests=6 concurrency=2
# @data ./data.csv mode=circular
# @assert status == 200
GET http://{addr}/items/{{{{data.sku}}}}

### Scenario Plan
# @scenario auth_flow weight=1
# @steps login_step -> profile_step
# @load iterations=4 concurrency=2
"#
        ),
    )
    .unwrap();

    // 1. Native `# @cookie-jar` persists cookie across two `nuntio run` invocations
    let out1 = run_cli(&["run", http_path.to_str().unwrap(), "login_step"], &home).await;
    assert!(
        out1.status.success(),
        "login failed: {}",
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(ws.path().join("test.jar").exists());

    let out2 = run_cli(&["run", http_path.to_str().unwrap(), "no_cookie"], &home).await;
    assert!(
        out2.status.success(),
        "no_cookie failed: {}",
        String::from_utf8_lossy(&out2.stderr)
    );

    // 2. `nuntio load` single request with `# @data` + `# @assert` + `--output json`
    let load_out = run_cli(
        &[
            "load",
            http_path.to_str().unwrap(),
            "bench_item",
            "--output",
            "json",
        ],
        &home,
    )
    .await;
    assert!(
        load_out.status.success(),
        "load failed: {}",
        String::from_utf8_lossy(&load_out.stderr)
    );
    let load_json: Value = serde_json::from_slice(&load_out.stdout).unwrap();
    assert_eq!(load_json["report"]["total"], 6);
    assert_eq!(load_json["report"]["succeeded"], 6);

    // 3. `nuntio load` scenario (`login_step -> profile_step`) with per-VU chaining & cookies
    let scen_out = run_cli(
        &[
            "load",
            http_path.to_str().unwrap(),
            "auth_flow",
            "--output",
            "json",
        ],
        &home,
    )
    .await;
    assert!(
        scen_out.status.success(),
        "scenario load failed: {}",
        String::from_utf8_lossy(&scen_out.stderr)
    );
    let scen_json: Value = serde_json::from_slice(&scen_out.stdout).unwrap();
    assert_eq!(scen_json["report"]["total"], 8); // 4 iterations * 2 steps
    assert_eq!(scen_json["report"]["succeeded"], 8);
    assert_eq!(
        scen_json["report"]["breakdown"]["scenarios"][0]["name"],
        "auth_flow"
    );

    // 4. `nuntio openapi list` and `nuntio openapi generate`
    let oa_list = run_cli(
        &[
            "openapi",
            "list",
            ws.path().join("openapi.yaml").to_str().unwrap(),
        ],
        &home,
    )
    .await;
    assert!(oa_list.status.success());
    let oa_list_txt = String::from_utf8_lossy(&oa_list.stdout);
    assert!(oa_list_txt.contains("Parity Spec"));
    assert!(oa_list_txt.contains("/health"));

    let oa_gen = run_cli(
        &[
            "openapi",
            "generate",
            ws.path().join("openapi.yaml").to_str().unwrap(),
            "--base-var",
        ],
        &home,
    )
    .await;
    assert!(oa_gen.status.success());
    let oa_gen_txt = String::from_utf8_lossy(&oa_gen.stdout);
    assert!(oa_gen_txt.contains("GET {{baseUrl}}/health"));
}
