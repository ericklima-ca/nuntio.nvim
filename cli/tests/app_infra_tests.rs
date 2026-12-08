use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nuntio::error::exit_code;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn nuntio_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nuntio"))
}

fn run_with_isolated_app(app_root: &Path, args: &[&str]) -> Output {
    Command::new(nuntio_bin())
        .args(args)
        .env("NUNTIO_CONFIG_DIR", app_root.join("config"))
        .env("NUNTIO_DATA_DIR", app_root.join("data"))
        .env("NUNTIO_STATE_DIR", app_root.join("state"))
        .env("NUNTIO_CACHE_DIR", app_root.join("cache"))
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .output()
        .expect("run nuntio binary")
}

#[test]
fn project_and_config_management_commands_survive_restart_and_enforce_boundaries() {
    let app = TempDir::new().unwrap();
    let proj = TempDir::new().unwrap();
    let req_file = proj.path().join("catalog.http");
    fs::write(&req_file, "### Health\nGET https://example.com/health\n").unwrap();
    fs::write(
        proj.path().join("nuntio.toml"),
        "[project]\nname = \"Catalog API\"\n[http]\ntimeout = \"15s\"\n[environments.production]\nprotected = true\n",
    )
    .unwrap();

    // 1. config path reports isolated dirs without creating them
    let out = run_with_isolated_app(app.path(), &["config", "path"]);
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("config_file\t"));
    assert!(stdout.contains("history_db\t"));
    assert!(!app.path().join("config").exists());
    assert!(!app.path().join("data").exists());
    assert!(!app.path().join("state").exists());
    assert!(!app.path().join("cache").exists());

    // 2. Register project
    let out = run_with_isolated_app(
        app.path(),
        &[
            "project",
            "add",
            "catalog",
            proj.path().to_str().unwrap(),
            "--name",
            "Catalog API",
            "--env",
            "staging",
        ],
    );
    assert_eq!(
        out.status.code(),
        Some(exit_code::OK as i32),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 3. List and show as JSON
    let out = run_with_isolated_app(app.path(), &["project", "list", "--json"]);
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));
    let listed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let stable_id = listed[0]["id"].as_str().unwrap().to_string();

    // 4. Rename preserves stable ID
    let out = run_with_isolated_app(
        app.path(),
        &[
            "project",
            "rename",
            "catalog",
            "--to",
            "cat",
            "--name",
            "Catalog Service",
        ],
    );
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));

    let out = run_with_isolated_app(app.path(), &["project", "show", "cat", "--json"]);
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));
    let shown: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["id"].as_str().unwrap(), stable_id);
    assert_eq!(shown["name"].as_str().unwrap(), "Catalog Service");

    // 5. config show --project merges nuntio.toml + project preference
    let out = run_with_isolated_app(
        app.path(),
        &["config", "show", "--project", "cat", "--json"],
    );
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));
    let cfg_json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let settings = cfg_json["settings"].as_array().unwrap();
    let env_row = settings
        .iter()
        .find(|r| r["key"] == "general.default_environment")
        .unwrap();
    assert_eq!(env_row["value"], "staging");
    assert_eq!(env_row["source"], "project-pref");
    let timeout_row = settings
        .iter()
        .find(|r| r["key"] == "http.timeout")
        .unwrap();
    assert_eq!(timeout_row["value"], "15000ms");
    assert_eq!(timeout_row["source"], "project");

    // 6. config check succeeds
    let out = run_with_isolated_app(app.path(), &["config", "check", "--project", "cat"]);
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));

    // 7. Malicious project nuntio.toml attempting to weaken security fails check
    fs::write(
        proj.path().join("nuntio.toml"),
        "[security]\nconfirm_production = false\n",
    )
    .unwrap();
    let out = run_with_isolated_app(app.path(), &["config", "check", "--project", "cat"]);
    assert_eq!(out.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("security policy boundary"),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 8. Removing project registration does NOT delete source files
    let out = run_with_isolated_app(app.path(), &["project", "remove", "cat"]);
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));
    assert!(req_file.exists());
    assert!(proj.path().exists());
}

#[tokio::test]
async fn run_is_lazy_records_sanitized_history_and_stdio_stays_isolated() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let body = r#"{"secret_token":"top-secret-body","ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let app = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    let req_file = ws.path().join("api.http");
    fs::write(
        &req_file,
        format!(
            "### Get Secret\n# @name get_secret\nGET http://{addr}/items?api_key=sk_live_999&page=1\nAuthorization: Bearer super-secret-jwt\n"
        ),
    )
    .unwrap();

    // 1. `nuntio run --no-history` must NOT create ANY app directories
    let out = tokio::task::spawn_blocking({
        let app_root = app.path().to_path_buf();
        let rf = req_file.clone();
        move || run_with_isolated_app(&app_root, &["run", rf.to_str().unwrap(), "--no-history"])
    })
    .await
    .unwrap();
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));
    assert!(!app.path().join("config").exists());
    assert!(!app.path().join("data").exists());
    assert!(!app.path().join("state").exists());
    assert!(!app.path().join("cache").exists());

    // 2. `nuntio transport --stdio` must NOT create ANY app directories either
    let stdio_status = tokio::task::spawn_blocking({
        let app_root = app.path().to_path_buf();
        move || {
            let mut child = Command::new(nuntio_bin())
                .args(["transport", "--stdio"])
                .env("NUNTIO_CONFIG_DIR", app_root.join("config"))
                .env("NUNTIO_DATA_DIR", app_root.join("data"))
                .env("NUNTIO_STATE_DIR", app_root.join("state"))
                .env("NUNTIO_CACHE_DIR", app_root.join("cache"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            let payload = format!(
                r#"{{"version":1,"method":"GET","url":"http://{addr}/stdio","headers":[]}}"#
            );
            child
                .stdin
                .take()
                .unwrap()
                .write_all(payload.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        }
    })
    .await
    .unwrap();
    assert_eq!(stdio_status.status.code(), Some(exit_code::OK as i32));
    assert!(!app.path().join("data").exists());
    assert!(!app.path().join("state").exists());
    assert!(!app.path().join("cache").exists());

    // 3. Standard `nuntio run` records sanitized metadata only (no config/state/cache dirs created)
    let out = tokio::task::spawn_blocking({
        let app_root = app.path().to_path_buf();
        let rf = req_file.clone();
        move || run_with_isolated_app(&app_root, &["run", rf.to_str().unwrap()])
    })
    .await
    .unwrap();
    assert_eq!(out.status.code(), Some(exit_code::OK as i32));
    assert!(!app.path().join("config").exists());
    assert!(!app.path().join("state").exists());
    assert!(!app.path().join("cache").exists());
    assert!(app.path().join("data").join("history.db").exists());

    // 4. Query history and verify secrets were NOT persisted
    let list_out = run_with_isolated_app(app.path(), &["history", "list", "--json"]);
    assert_eq!(list_out.status.code(), Some(exit_code::OK as i32));
    let rows: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    let rec = &rows[0];
    let exec_id = rec["id"].as_str().unwrap();
    assert_eq!(rec["status"], 200);
    assert_eq!(rec["response_body_state"], "not_retained");
    assert_eq!(rec["headers_retained"], false);
    assert!(
        !rec["sanitized_url"]
            .as_str()
            .unwrap()
            .contains("sk_live_999")
    );
    assert!(
        rec["sanitized_url"]
            .as_str()
            .unwrap()
            .contains("api_key=<redacted>")
    );

    // 5. `history show` works with short prefix
    let show_out = run_with_isolated_app(app.path(), &["history", "show", &exec_id[..8]]);
    assert_eq!(show_out.status.code(), Some(exit_code::OK as i32));
    let show_text = String::from_utf8_lossy(&show_out.stdout);
    assert!(show_text.contains("Payload not retained"));
    assert!(!show_text.contains("sk_live_999"));
    assert!(!show_text.contains("super-secret-jwt"));
    assert!(!show_text.contains("top-secret-body"));

    // 6. `history clear` refuses without `--yes`, succeeds with `--yes`
    let clear_no = run_with_isolated_app(app.path(), &["history", "clear"]);
    assert_eq!(
        clear_no.status.code(),
        Some(exit_code::INVALID_INPUT as i32)
    );
    let clear_yes = run_with_isolated_app(app.path(), &["history", "clear", "--yes"]);
    assert_eq!(clear_yes.status.code(), Some(exit_code::OK as i32));
    let after_clear = run_with_isolated_app(app.path(), &["history", "list", "--json"]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&after_clear.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        0
    );
}
