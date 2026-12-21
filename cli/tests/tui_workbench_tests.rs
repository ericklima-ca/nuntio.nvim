use std::collections::VecDeque;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nuntio::app::AppContext;
use nuntio::app::execution::{ExecutionEvent, ExecutionService};
use nuntio::app::history::HistoryStore;
use nuntio::app::paths::AppPaths;
use nuntio::cookies::{CookieJar, default_cookie_jar_path, isolated_cookie_jar_path};
use nuntio::tui::action::{Effect, InputMode, Overlay, Panel, RequestTab, Screen};
use nuntio::tui::app::{TuiApp, TuiLaunchOptions};
use nuntio::tui::composer::RequestLifecycleState;
use nuntio::tui::layout::LayoutOrientation;
use nuntio::tui::render::render_app;
use nuntio::tui::theme::{IconMode, Theme};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn type_str(app: &mut TuiApp, s: &str) {
    for ch in s.chars() {
        let eff = app.handle_key(key(KeyCode::Char(ch)));
        assert!(
            !eff.iter().any(|e| matches!(e, Effect::StartExecution(_))),
            "typing '{ch}' while editing must never execute a request"
        );
    }
}

fn render_to_string(app: &TuiApp, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| render_app(frame, app)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn build_test_app(
    app_dir: &TempDir,
    launch: TuiLaunchOptions,
) -> (TuiApp, Arc<Mutex<HistoryStore>>, AppPaths) {
    let paths = AppPaths::from_root(app_dir.path());
    let ctx = AppContext::load(paths.clone()).unwrap();
    let mut store = HistoryStore::open(&paths).unwrap();
    store.recover_interrupted().unwrap();
    let history = Arc::new(Mutex::new(store));
    let app = TuiApp::initialize(ctx, launch, Some(history.clone()), None).unwrap();
    (app, history, paths)
}

#[test]
fn scratchpad_request_presets_fill_drafts_and_can_opt_in_to_bearer_auth() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            workspace_slug: Some("personal".to_string()),
            ..Default::default()
        },
    );
    app.handle_key(key(KeyCode::Char('N')));
    assert!(render_to_string(&app, 120, 32).contains("Preset: < Blank >"));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Right));
    let chat_screen = render_to_string(&app, 120, 32);
    assert!(chat_screen.contains("Chat Completions"));
    assert!(chat_screen.contains("Bearer auth: Off"));
    app.handle_key(key(KeyCode::Enter));

    assert_eq!(app.request_tab, RequestTab::Body);
    let chat = app.effective_selected_block().unwrap();
    assert_eq!(chat.method, "POST");
    assert_eq!(chat.url, "{{openaiBaseUrl}}/v1/chat/completions");
    assert_eq!(chat.header("content-type"), Some("application/json"));
    assert_eq!(chat.header("authorization"), None);
    let body: serde_json::Value = serde_json::from_str(&chat.body).unwrap();
    assert_eq!(body["model"], "{{openaiModel}}");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "Write your prompt here.");

    app.handle_key(key(KeyCode::Char('N')));
    type_str(&mut app, "local.test/custom/v1/responses");
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Left));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Char(' ')));
    app.handle_key(key(KeyCode::Enter));

    let responses = app.effective_selected_block().unwrap();
    assert_eq!(responses.method, "POST");
    assert_eq!(responses.url, "https://local.test/custom/v1/responses");
    assert_eq!(
        responses.header("authorization"),
        Some("Bearer {{openaiToken}}")
    );
    let body: serde_json::Value = serde_json::from_str(&responses.body).unwrap();
    assert_eq!(body["model"], "{{openaiModel}}");
    assert_eq!(body["input"], "Write your prompt here.");

    app.handle_key(key(KeyCode::Char('N')));
    type_str(&mut app, "local.test/other");
    app.handle_key(key(KeyCode::Enter));
    let blank = app.effective_selected_block().unwrap();
    assert_eq!(blank.method, "GET");
    assert_eq!(blank.url, "https://local.test/other");
    assert!(blank.body.is_empty());
}

#[test]
fn filling_an_existing_body_uses_the_body_editor_apply_and_cancel() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            workspace_slug: Some("personal".to_string()),
            ..Default::default()
        },
    );
    for (url, field) in [
        ("https://local.test/v1/responses/?x=1#fragment", "input"),
        ("https://local.test/chat/completions", "messages"),
    ] {
        app.handle_key(key(KeyCode::Char('N')));
        app.handle_key(ctrl('t'));
        type_str(&mut app, &format!("curl -X POST '{url}' -H 'X-Keep: yes'"));
        app.handle_key(key(KeyCode::Enter));
        app.request_tab = RequestTab::Body;

        assert!(render_to_string(&app, 120, 32).contains("B Fill body from preset"));
        app.handle_key(key(KeyCode::Char('B')));
        let Some(Overlay::BodyEditor(editor)) = &app.overlay else {
            panic!("expected seeded Body Editor");
        };
        let body: serde_json::Value = serde_json::from_str(&editor.text()).unwrap();
        assert!(body.get(field).is_some());
        app.handle_key(key(KeyCode::Esc));
        assert!(app.effective_selected_block().unwrap().body.is_empty());

        app.handle_key(key(KeyCode::Char('B')));
        app.handle_key(ctrl('s'));
        let updated = app.effective_selected_block().unwrap();
        assert_eq!(updated.url, url);
        assert_eq!(updated.header("X-Keep"), Some("yes"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&updated.body).unwrap(),
            body
        );
        app.handle_key(key(KeyCode::Char('B')));
        assert!(app.overlay.is_none(), "a populated body cannot be replaced");
    }

    for source in [
        "GET https://local.test/v1/responses",
        "POST https://local.test/other?x=/v1/responses",
        "POST https://local.test/v1/responses/123",
        "POST https://local.test/v1/responses\n\n< ./payload.json",
    ] {
        app.add_scratchpad_snippet(format!("### Ineligible\n{source}"));
        app.request_tab = RequestTab::Body;
        app.handle_key(key(KeyCode::Char('B')));
        assert!(app.overlay.is_none(), "unexpected preset for {source}");
    }
}

async fn drive_effects(app: &mut TuiApp, service: &ExecutionService, initial_effects: Vec<Effect>) {
    let (tx, mut rx) = mpsc::channel::<ExecutionEvent>(64);
    let mut queue = VecDeque::from(initial_effects);
    while let Some(eff) = queue.pop_front() {
        match eff {
            Effect::StartExecution(prep) => {
                let (live, cancel) = service.spawn(*prep, tx.clone());
                let exec_id = live.snapshot.id.clone();
                app.register_started_execution(live, cancel);
                while let Some(ev) = rx.recv().await {
                    let is_done = matches!(
                        &ev,
                        ExecutionEvent::Finished { execution_id, .. } if execution_id == &exec_id
                    );
                    let follow = app.apply_execution_event(ev);
                    queue.extend(follow);
                    if is_done {
                        break;
                    }
                }
            }
            Effect::SaveSession => {
                app.save_session_now();
            }
            _ => {}
        }
    }
}

async fn spawn_echo_server(
    hits: Arc<AtomicUsize>,
    last_method: Arc<Mutex<String>>,
    last_raw_request: Arc<Mutex<String>>,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let hits = hits.clone();
            let last_method = last_method.clone();
            let last_raw = last_raw_request.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                hits.fetch_add(1, Ordering::SeqCst);
                let first_line = raw.lines().next().unwrap_or("");
                let method = first_line
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_string();
                let path = first_line.split_whitespace().nth(1).unwrap_or("/");
                *last_method.lock().unwrap() = method.clone();
                *last_raw.lock().unwrap() = raw.clone();

                let mut cookie_hdr = String::new();
                for line in raw.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("cookie")
                    {
                        cookie_hdr = v.trim().to_string();
                    }
                }

                let (extra_headers, body) = if path.starts_with("/login") {
                    (
                        "Set-Cookie: session_tok=dev_secret_cookie_99; Path=/\r\n",
                        r#"{"logged_in":true}"#.to_string(),
                    )
                } else if path.starts_with("/whoami") {
                    (
                        "",
                        format!(r#"{{"cookie":"{cookie_hdr}","method":"{method}"}}"#),
                    )
                } else {
                    (
                        "",
                        format!(
                            r#"{{"ok":true,"method":"{method}","path":"{path}","items":["alpha","beta"]}}"#
                        ),
                    )
                };

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

/// Scenario A: First-time standalone user workflow (no project, no manual .http file).
/// Launch -> Welcome screen -> Ctrl+N auto-opens Personal workspace & enters URL INSERT ->
/// type endpoint -> execute -> Ctrl+S SaveRequestAs -> verify real .http file on disk ->
/// restart -> verify Personal workspace, saved request, and open tab restored with ZERO execution.
#[tokio::test]
async fn scenario_a_standalone_personal_workspace_compose_execute_save_and_restore() {
    let app_dir = TempDir::new().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let last_method = Arc::new(Mutex::new(String::new()));
    let last_raw = Arc::new(Mutex::new(String::new()));
    let base_url = spawn_echo_server(hits.clone(), last_method.clone(), last_raw.clone()).await;

    let (mut app, history, paths) = build_test_app(&app_dir, TuiLaunchOptions::default());
    let service = ExecutionService::new(Some(history)).unwrap();

    // 1. Fresh install starts on Welcome / Workspaces screen without requiring any project.
    assert_eq!(app.screen, Screen::ProjectSelector);
    let welcome = render_to_string(&app, 120, 36);
    assert!(welcome.contains("Start building."), "{welcome}");
    assert!(welcome.contains("New request"), "{welcome}");
    assert!(welcome.contains("Import cURL"), "{welcome}");
    assert!(welcome.contains("Personal"), "{welcome}");
    assert!(welcome.contains("Local workspace"), "{welcome}");

    // 2. Press Ctrl+N -> auto-opens Personal workspace, creates blank draft tab, focuses URL bar in INSERT mode.
    let eff = app.handle_key(ctrl('n'));
    drive_effects(&mut app, &service, eff).await;
    assert_eq!(app.screen, Screen::Workspace);
    assert_eq!(app.input_mode(), InputMode::Insert);
    assert!(app.url_editor.is_some());
    assert_eq!(
        app.current_request_lifecycle_state(),
        RequestLifecycleState::Temporary
    );

    // 3. Type full local server URL (even without clearing prefilled `https://`) -> Enter commits draft URL.
    type_str(&mut app, &format!("{base_url}/items?limit=5"));
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.input_mode(), InputMode::Normal);
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // 3b. Switch method to POST -> sidebar, tab, composer, Source tab, and wire request all reflect POST,
    //     and Scratchpad appears as a single collection header row (never duplicated!).
    app.handle_key(key(KeyCode::Char('m')));
    app.handle_key(key(KeyCode::Down)); // GET -> POST
    app.handle_key(key(KeyCode::Enter));
    app.request_tab = RequestTab::Source;
    let post_draft_screen = render_to_string(&app, 130, 38);
    assert_eq!(
        post_draft_screen.matches("Scratchpad").count(),
        2, // once in sidebar tree, once in `[Scratchpad]` breadcrumb — NEVER duplicated in tree!
        "Scratchpad must not render duplicate collection headers:\n{post_draft_screen}"
    );
    assert!(
        post_draft_screen.contains("POST Untitled Request"),
        "{post_draft_screen}"
    );
    assert!(
        !post_draft_screen.contains("GET  Untitled"),
        "sidebar must show updated POST method, not stale GET:\n{post_draft_screen}"
    );
    assert!(
        post_draft_screen.contains(&format!("POST {base_url}/items?limit=5")),
        "Source tab on scratchpad draft must reflect live POST method & URL:\n{post_draft_screen}"
    );

    // 4. Execute (`r`) -> sends POST on the wire and inspects live 200 OK JSON response.
    let eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(eff.iter().any(|e| matches!(e, Effect::StartExecution(_))));
    drive_effects(&mut app, &service, eff).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(*last_method.lock().unwrap(), "POST");

    let after_send = render_to_string(&app, 130, 38);
    assert!(after_send.contains("200"), "{after_send}");
    assert!(after_send.contains("alpha"), "{after_send}");
    assert!(after_send.contains("[Temporary]"), "{after_send}");

    // 5. Explicit Save (`Ctrl+S`) opens SaveRequestAs modal (never executes!).
    let save_eff = app.handle_key(ctrl('s'));
    assert!(save_eff.is_empty());
    assert!(matches!(app.overlay, Some(Overlay::SaveRequestAs { .. })));

    // Clear default name and type "List Items", leave file as "requests.http", press Enter.
    for _ in 0..40 {
        app.handle_key(key(KeyCode::Backspace));
    }
    type_str(&mut app, "List Items");
    let eff = app.handle_key(key(KeyCode::Enter));
    assert!(
        !eff.iter().any(|e| matches!(e, Effect::StartExecution(_))),
        "saving must never execute a request"
    );
    drive_effects(&mut app, &service, eff).await;
    assert!(app.overlay.is_none());
    assert_eq!(
        app.current_request_lifecycle_state(),
        RequestLifecycleState::Saved
    );

    // Verify clean standard .http file persisted inside ~/.local/share/nuntio/workspaces/personal/requests.http
    let saved_file = paths
        .personal_workspace_dir("personal")
        .join("requests.http");
    assert!(saved_file.exists(), "expected {saved_file:?} to exist");
    let on_disk = fs::read_to_string(&saved_file).unwrap();
    assert!(on_disk.contains("### List Items"), "{on_disk}");
    assert!(
        on_disk.contains(&format!("POST {base_url}/items?limit=5")),
        "{on_disk}"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 6. Restart Nuntio (with default launch options) -> restores Personal workspace, saved request & open tab
    //    with ZERO automatic execution!
    let (restarted, _, _) = build_test_app(&app_dir, TuiLaunchOptions::default());
    assert_eq!(restarted.screen, Screen::Workspace);
    assert_eq!(
        restarted.active_project.as_ref().map(|p| p.id.as_str()),
        Some("personal:personal")
    );
    let selected = restarted
        .selected_request()
        .expect("saved request should be restored and selected");
    assert_eq!(selected.1.label, "List Items");
    assert!(!restarted.tab_bar.tabs.is_empty());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "restarting must NEVER automatically replay requests"
    );

    // 7. Explicit `--workspace personal` CLI launch option also opens Personal directly.
    let (via_flag, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            workspace_slug: Some("personal".to_string()),
            ..Default::default()
        },
    );
    assert_eq!(via_flag.screen, Screen::Workspace);
    assert_eq!(
        via_flag.active_project.as_ref().map(|p| p.id.as_str()),
        Some("personal:personal")
    );
}

/// Scenario B: Git-native lossless source editing + strict independence of Execute vs Save.
#[tokio::test]
async fn scenario_b_git_native_lossless_source_editing_and_save_independence() {
    let app_dir = TempDir::new().unwrap();
    let proj_dir = TempDir::new().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let last_method = Arc::new(Mutex::new(String::new()));
    let last_raw = Arc::new(Mutex::new(String::new()));
    let base_url = spawn_echo_server(hits.clone(), last_method.clone(), last_raw.clone()).await;

    let original_http = format!(
        "@api_version = v2\r\n\r\n\
         ### Shared\r\n\
         X-Shared: keep-inherited\r\n\r\n\
         ### First Request\r\n\
         # Important team comment — MUST survive save\r\n\
         # @name first_req\r\n\
         # @assert status == 200\r\n\
         GET {base_url}/first?page=1\r\n\
         Accept: application/json\r\n\r\n\
         ### Second Request\r\n\
         # Untouched sibling request comment\r\n\
         # @custom-vendor-flag keep-me\r\n\
         DELETE {base_url}/second\r\n\
         X-Keep: yes\r\n"
    );
    let http_path = proj_dir.path().join("service.http");
    fs::write(&http_path, &original_http).unwrap();

    let (mut app, history, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(proj_dir.path().to_path_buf()),
            ..Default::default()
        },
    );
    let service = ExecutionService::new(Some(history)).unwrap();
    assert_eq!(app.screen, Screen::Workspace);
    assert_eq!(
        app.current_request_lifecycle_state(),
        RequestLifecycleState::Saved
    );

    // 1. Visually change method to POST via MethodPicker (`m` -> Down -> Enter).
    app.focused_panel = Panel::Request;
    app.handle_key(key(KeyCode::Char('m')));
    assert!(matches!(app.overlay, Some(Overlay::MethodPicker { .. })));
    app.handle_key(key(KeyCode::Down)); // GET -> POST
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        app.current_request_lifecycle_state(),
        RequestLifecycleState::Modified
    );

    // 2. Visually add a custom header (`X-Client: workbench`) on Headers tab.
    app.request_tab = RequestTab::Headers;
    app.handle_key(key(KeyCode::Char('a')));
    type_str(&mut app, "X-Client");
    app.handle_key(key(KeyCode::Tab));
    type_str(&mut app, "workbench");
    app.handle_key(key(KeyCode::Enter));

    // 3. Visually add a `# @assert` check on Tests tab.
    app.request_tab = RequestTab::Tests;
    app.handle_key(key(KeyCode::Char('a')));
    type_str(&mut app, "body $.ok == true");
    app.handle_key(key(KeyCode::Enter));

    // Disk file MUST still be byte-for-byte identical before Save!
    assert_eq!(fs::read_to_string(&http_path).unwrap(), original_http);

    // 4. Execute modified request (`r`) -> server receives POST + X-Client, disk STILL untouched!
    let eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(
        eff.iter().any(|e| matches!(e, Effect::StartExecution(_))),
        "expected StartExecution on `r`, status={:?} has_overlay={}\n{}",
        app.status_message,
        app.overlay.is_some(),
        render_to_string(&app, 120, 34)
    );
    drive_effects(&mut app, &service, eff).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(*last_method.lock().unwrap(), "POST");
    assert!(
        last_raw
            .lock()
            .unwrap()
            .to_ascii_lowercase()
            .contains("x-client: workbench")
    );
    assert_eq!(
        fs::read_to_string(&http_path).unwrap(),
        original_http,
        "executing a modified request must NEVER implicitly save to disk"
    );

    // 5. Explicit Save (`Ctrl+S`) -> lossless source-range update, zero execution!
    let eff = app.handle_key(ctrl('s'));
    assert!(!eff.iter().any(|e| matches!(e, Effect::StartExecution(_))));
    drive_effects(&mut app, &service, eff).await;
    assert_eq!(
        app.current_request_lifecycle_state(),
        RequestLifecycleState::Saved
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let saved = fs::read_to_string(&http_path).unwrap();
    // CRLF preserved
    assert!(
        saved.contains("\r\n"),
        "CRLF line endings must be preserved"
    );
    // Unrelated doc var, Shared block, comments, unknown directives, and sibling block preserved
    assert!(saved.contains("@api_version = v2\r\n"), "{saved}");
    assert!(
        saved.contains("### Shared\r\nX-Shared: keep-inherited\r\n"),
        "{saved}"
    );
    assert!(
        saved.contains("# Important team comment — MUST survive save\r\n"),
        "{saved}"
    );
    assert!(saved.contains("# @name first_req\r\n"), "{saved}");
    assert!(saved.contains("# @assert status == 200\r\n"), "{saved}");
    assert!(saved.contains("# @assert body $.ok == true\r\n"), "{saved}");
    assert!(
        saved.contains(&format!("POST {base_url}/first?page=1\r\n")),
        "{saved}"
    );
    assert!(saved.contains("X-Client: workbench\r\n"), "{saved}");
    assert!(
        saved.contains(
            "### Second Request\r\n# Untouched sibling request comment\r\n# @custom-vendor-flag keep-me\r\nDELETE "
        ),
        "{saved}"
    );
    // Shared header MUST NOT be duplicated into First Request
    assert_eq!(
        saved.matches("X-Shared: keep-inherited").count(),
        1,
        "inherited ### Shared header must not be duplicated when saving:\n{saved}"
    );
}

/// Scenario E: Cookie jars are strictly isolated by workspace AND environment,
/// and legacy global `nuntio_cookies.jar` is never auto-copied across workspaces.
#[tokio::test]
async fn scenario_e_workspace_and_environment_cookie_isolation() {
    let app_dir = TempDir::new().unwrap();
    let proj_dir = TempDir::new().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let last_method = Arc::new(Mutex::new(String::new()));
    let last_raw = Arc::new(Mutex::new(String::new()));
    let base_url = spawn_echo_server(hits.clone(), last_method.clone(), last_raw.clone()).await;

    fs::write(
        proj_dir.path().join("auth.http"),
        format!("### Login\nGET {base_url}/login\n\n### WhoAmI\nGET {base_url}/whoami\n"),
    )
    .unwrap();
    fs::write(
        proj_dir.path().join("http-client.env.json"),
        r#"{"dev":{"ENV_TAG":"dev"},"staging":{"ENV_TAG":"staging"}}"#,
    )
    .unwrap();

    // Seed a legacy global nuntio_cookies.jar to verify it is NOT automatically merged.
    let paths_pre = AppPaths::from_root(app_dir.path());
    let legacy_path = default_cookie_jar_path(&paths_pre);
    let mut legacy_jar = CookieJar::default();
    legacy_jar.apply_response_headers(
        &base_url,
        &[nuntio::transport::ResponseHeader {
            name: "set-cookie".into(),
            value: "legacy_tok=do_not_copy; Path=/".into(),
            is_binary: false,
        }],
    );
    legacy_jar.save(&legacy_path).unwrap();

    let (mut app, history, paths) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(proj_dir.path().to_path_buf()),
            env: Some("dev".to_string()),
            ..Default::default()
        },
    );
    let service = ExecutionService::new(Some(history)).unwrap();
    let ws_id = app.active_project.as_ref().unwrap().id.clone();

    // 1. In `dev`, call /login to receive session_tok cookie.
    let eff = app.handle_key(key(KeyCode::Char('r')));
    drive_effects(&mut app, &service, eff).await;

    let dev_jar_path = isolated_cookie_jar_path(&paths, &ws_id, "dev");
    let staging_jar_path = isolated_cookie_jar_path(&paths, &ws_id, "staging");
    assert_ne!(dev_jar_path, staging_jar_path);
    assert_ne!(dev_jar_path, legacy_path);
    assert!(
        dev_jar_path.exists(),
        "dev isolated jar should be persisted"
    );

    // 2. Select WhoAmI in `dev` and run -> dev cookie IS sent, legacy cookie is NOT sent!
    app.focused_panel = Panel::Workspace;
    app.handle_key(key(KeyCode::Down));
    let eff = app.handle_key(key(KeyCode::Char('r')));
    drive_effects(&mut app, &service, eff).await;
    let dev_raw = last_raw.lock().unwrap().clone();
    assert!(
        dev_raw.contains("session_tok=dev_secret_cookie_99"),
        "{dev_raw}"
    );
    assert!(
        !dev_raw.contains("legacy_tok=do_not_copy"),
        "legacy global cookie jar must NEVER leak into isolated workspaces:\n{dev_raw}"
    );

    // 3. Switch environment to `staging` and run WhoAmI against the SAME host -> dev cookie MUST NOT be sent!
    app.active_env = "staging".to_string();
    app.refresh_environment_inspection();
    let eff = app.handle_key(key(KeyCode::Char('r')));
    drive_effects(&mut app, &service, eff).await;
    let staging_raw = last_raw.lock().unwrap().clone();
    assert!(
        !staging_raw.contains("session_tok=dev_secret_cookie_99"),
        "dev environment cookie MUST NOT leak into staging:\n{staging_raw}"
    );

    // 4. Switch back to `dev` and open CookieJar overlay (`J`) -> masked by default + legacy notice shown.
    app.active_env = "dev".to_string();
    app.refresh_environment_inspection();
    app.handle_key(key(KeyCode::Char('J')));
    let jar_view = render_to_string(&app, 120, 34);
    assert!(jar_view.contains("COOKIE JAR"), "{jar_view}");
    assert!(jar_view.contains("session_tok"), "{jar_view}");
    assert!(
        !jar_view.contains("dev_secret_cookie_99"),
        "cookie values must be masked by default:\n{jar_view}"
    );
    assert!(
        jar_view.contains("legacy global nuntio_cookies.jar detected"),
        "must visibly inform user about unmigrated legacy jar:\n{jar_view}"
    );
}

/// Scenario H: External file edits trigger SaveConflict with safe Cancel default;
/// never silently overwrites; supports Save as Copy and Reload Source.
#[test]
fn scenario_h_external_edit_conflict_detection_and_resolution() {
    let app_dir = TempDir::new().unwrap();
    let proj_dir = TempDir::new().unwrap();
    let http_path = proj_dir.path().join("orders.http");
    fs::write(
        &http_path,
        "### Get Order\nGET https://api.example.com/orders/1\nAccept: application/json\n",
    )
    .unwrap();

    let (mut app, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(proj_dir.path().to_path_buf()),
            ..Default::default()
        },
    );

    // 1. Edit URL locally in TUI (Modified state, records base_file_hash).
    app.handle_key(ctrl('l'));
    app.handle_key(ctrl('u'));
    type_str(&mut app, "https://api.example.com/orders/999");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        app.current_request_lifecycle_state(),
        RequestLifecycleState::Modified
    );

    // 2. External editor / git pull modifies orders.http on disk!
    let external_content = "### Get Order\n# External edit from Neovim\nGET https://api.example.com/orders/2\nAccept: application/json\n";
    fs::write(&http_path, external_content).unwrap();

    // 3. Press Ctrl+S -> MUST open Overlay::SaveConflict with default Cancel (0), disk untouched!
    app.handle_key(ctrl('s'));
    assert!(matches!(
        app.overlay,
        Some(Overlay::SaveConflict {
            selected_choice: 0,
            ..
        })
    ));
    let conflict_screen = render_to_string(&app, 120, 34);
    assert!(
        conflict_screen.contains("EXTERNAL EDIT CONFLICT DETECTED"),
        "{conflict_screen}"
    );
    assert!(
        conflict_screen.contains("Reload Source"),
        "{conflict_screen}"
    );
    assert!(
        conflict_screen.contains("Save as New Request"),
        "{conflict_screen}"
    );
    assert_eq!(fs::read_to_string(&http_path).unwrap(), external_content);

    // 4. Default Enter cancels safely, keeping local edits in memory and disk untouched.
    app.handle_key(key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert_eq!(fs::read_to_string(&http_path).unwrap(), external_content);

    // 5. Press Ctrl+S again -> select choice 2 ("Save as New Request") -> save to copy.http
    app.handle_key(ctrl('s'));
    app.handle_key(key(KeyCode::Right)); // 1: Reload
    app.handle_key(key(KeyCode::Right)); // 2: Save as New Request
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.overlay, Some(Overlay::SaveRequestAs { .. })));
    app.handle_key(key(KeyCode::Tab)); // focus file field
    for _ in 0..40 {
        app.handle_key(key(KeyCode::Backspace));
    }
    type_str(&mut app, "copy.http");
    app.handle_key(key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    // Original file STILL has the external edit intact!
    assert_eq!(fs::read_to_string(&http_path).unwrap(), external_content);
    let copy_on_disk = fs::read_to_string(proj_dir.path().join("copy.http")).unwrap();
    assert!(
        copy_on_disk.contains("https://api.example.com/orders/999"),
        "{copy_on_disk}"
    );

    // 6. Test Reload Source (choice 1) on a fresh conflict:
    let (mut app2, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(http_path.clone()),
            ..Default::default()
        },
    );
    app2.handle_key(ctrl('l'));
    app2.handle_key(ctrl('u'));
    type_str(&mut app2, "https://api.example.com/orders/local-only");
    app2.handle_key(key(KeyCode::Enter));
    let newer_external =
        "### Get Order\n# Second external edit\nGET https://api.example.com/orders/3\n";
    fs::write(&http_path, newer_external).unwrap();

    app2.handle_key(ctrl('s'));
    assert!(matches!(app2.overlay, Some(Overlay::SaveConflict { .. })));
    app2.handle_key(key(KeyCode::Right)); // choice 1: Reload Source
    app2.handle_key(key(KeyCode::Enter));
    assert_eq!(
        app2.current_request_lifecycle_state(),
        RequestLifecycleState::Saved
    );
    let eff = app2.effective_selected_block().unwrap();
    assert_eq!(eff.url, "https://api.example.com/orders/3");
}

/// Scenario I: Inline URL `{{var}}` autocomplete (never revealing secrets), cURL paste-as-data,
/// Jump Mode (`Ctrl+O`), Open Request Tabs (`Ctrl+W` unsaved confirmation), Adaptive Layouts,
/// 6 terminal sizes, all 4 themes, and ASCII fallback icons.
#[test]
fn scenario_i_workbench_layouts_jump_mode_tabs_autocomplete_curl_paste_and_themes() {
    let app_dir = TempDir::new().unwrap();
    let proj_dir = TempDir::new().unwrap();
    fs::write(
        proj_dir.path().join("products.http"),
        "### List Products\nGET {{BASE_URL}}/products?limit=10\nAccept: application/json\n\n\
         ### Create Product\nPOST {{BASE_URL}}/products\nContent-Type: application/json\n\n{\"name\":\"widget\"}\n",
    )
    .unwrap();
    fs::write(
        proj_dir.path().join("http-client.env.json"),
        r#"{"dev":{"BASE_URL":"https://staging.example.com"}}"#,
    )
    .unwrap();
    fs::write(
        proj_dir.path().join("http-client.private.env.json"),
        r#"{"dev":{"API_SECRET":"top_secret_token_xyz"}}"#,
    )
    .unwrap();

    let (mut app, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(proj_dir.path().to_path_buf()),
            env: Some("dev".to_string()),
            ..Default::default()
        },
    );

    // 1. Inline URL variable autocomplete masks secrets and inserts chosen variable cleanly.
    app.handle_key(ctrl('l'));
    app.handle_key(ctrl('u'));
    type_str(&mut app, "{{");
    let ac_render = render_to_string(&app, 120, 36);
    assert!(ac_render.contains("BASE_URL"), "{ac_render}");
    assert!(ac_render.contains("API_SECRET"), "{ac_render}");
    assert!(
        !ac_render.contains("top_secret_token_xyz"),
        "autocomplete popup must NEVER leak secret values:\n{ac_render}"
    );
    // Filter to BASE and accept with Tab
    type_str(&mut app, "BASE");
    app.handle_key(key(KeyCode::Tab));
    type_str(&mut app, "/v2/items");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(
        app.effective_selected_block().unwrap().url,
        "{{BASE_URL}}/v2/items"
    );

    // 2. Pasting a cURL command into the URL bar parses strictly as data (never executes shell)
    //    and warns when literal credentials are present.
    app.handle_key(ctrl('l'));
    app.handle_key(ctrl('u'));
    type_str(
        &mut app,
        "curl -X PUT https://api.example.com/v2/items/42 -H 'Authorization: Bearer literal_tok_99' -d '{\"ok\":1}'",
    );
    let eff = app.handle_key(key(KeyCode::Enter));
    assert!(
        eff.is_empty(),
        "pasting cURL must parse as data and never trigger execution"
    );
    let eff_block = app.effective_selected_block().unwrap();
    assert_eq!(eff_block.method, "PUT");
    assert_eq!(eff_block.url, "https://api.example.com/v2/items/42");
    assert!(eff_block.body.contains("\"ok\":1"));
    assert!(
        app.status_message
            .as_ref()
            .is_some_and(|(m, _)| m.contains("literal credential")),
        "{:?}",
        app.status_message
    );

    // 3. Jump Mode (`Ctrl+O`) renders hints, jumps accurately, and never executes requests.
    app.last_layout = Some(app.compute_layout_for(ratatui::layout::Rect::new(0, 0, 140, 40)));
    app.handle_key(ctrl('o'));
    assert_eq!(app.input_mode(), InputMode::Jump);
    let jump_render = render_to_string(&app, 140, 40);
    assert!(jump_render.contains("JUMP"), "{jump_render}");
    assert!(jump_render.contains(" u "), "{jump_render}");
    let hints: Vec<&str> = app
        .jump_state
        .as_ref()
        .unwrap()
        .hints
        .iter()
        .map(|h| h.code.as_str())
        .collect();
    assert!(hints.contains(&"u") && hints.contains(&"o") && hints.contains(&"w"));
    // Jump to `o` (Response panel)
    let eff = app.handle_key(key(KeyCode::Char('o')));
    assert!(eff.is_empty());
    assert_eq!(app.input_mode(), InputMode::Normal);
    assert_eq!(app.focused_panel, Panel::Response);
    // Jump to `u` (URL bar) enters INSERT mode cleanly
    app.handle_key(ctrl('o'));
    let eff = app.handle_key(key(KeyCode::Char('u')));
    assert!(eff.is_empty());
    assert_eq!(app.input_mode(), InputMode::Insert);
    app.handle_key(key(KeyCode::Esc)); // exit URL edit
    assert_eq!(app.input_mode(), InputMode::Normal);

    // 4. Open Request Tabs + `Ctrl+W` unsaved modification confirmation with Cancel default.
    assert!(!app.tab_bar.is_empty());
    app.handle_key(ctrl('w'));
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmCloseTab {
            selected_choice: 0,
            ..
        })
    ));
    let close_render = render_to_string(&app, 120, 34);
    assert!(close_render.contains("UNSAVED CHANGES"), "{close_render}");
    app.handle_key(key(KeyCode::Enter)); // Cancel (0) keeps tab intact
    assert!(app.overlay.is_none());
    assert!(app.selected_request_id.is_some());

    // 5. Adaptive layouts: Side-by-Side (`\`), Distraction-Free (`Ctrl+B`), Focused/Zoom (`z`),
    //    across all 6 target terminal sizes, all 4 built-in themes, and ASCII icon mode.
    let sizes = [
        (60, 20),
        (80, 24),
        (100, 30),
        (120, 40),
        (160, 50),
        (200, 60),
    ];
    let themes = ["default", "light", "terminal", "high-contrast"];
    let orientations = [LayoutOrientation::Stacked, LayoutOrientation::SideBySide];

    for &orient in &orientations {
        app.layout_orientation = orient;
        for &sidebar in &[true, false] {
            app.sidebar_visible = sidebar;
            for &icon_mode in &[IconMode::Unicode, IconMode::Ascii] {
                app.icon_mode = icon_mode;
                for theme_name in &themes {
                    app.theme = Theme::builtin(theme_name).unwrap();
                    for &(w, h) in &sizes {
                        let out = render_to_string(&app, w, h);
                        assert!(
                            out.contains("NUNTIO"),
                            "missing brand at {w}x{h} {theme_name}"
                        );
                    }
                }
            }
        }
    }

    // Verify `\` toggles orientation and `Ctrl+B` toggles sidebar cleanly
    app.layout_orientation = LayoutOrientation::Stacked;
    app.sidebar_visible = true;
    app.handle_key(key(KeyCode::Char('\\')));
    assert_eq!(app.layout_orientation, LayoutOrientation::SideBySide);
    app.handle_key(ctrl('b'));
    assert!(!app.sidebar_visible);
    app.handle_key(ctrl('b'));
    assert!(app.sidebar_visible);
}

#[tokio::test]
async fn visual_captures_welcome_workbench_side_by_side_and_jump_mode() {
    let dump = std::env::var("NUNTIO_DUMP_CAPTURES").is_ok();

    // 1. Welcome screen capture
    let welcome_dir = TempDir::new().unwrap();
    let (welcome_app, _, _) = build_test_app(&welcome_dir, TuiLaunchOptions::default());
    let welcome_out = render_to_string(&welcome_app, 112, 26);
    assert!(welcome_out.contains("Start building."));
    assert!(welcome_out.contains("Personal"));

    // 2. Populated Workbench (Stacked, Side-by-Side, Jump Mode)
    let app_dir = TempDir::new().unwrap();
    let proj_dir = TempDir::new().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let last_method = Arc::new(Mutex::new(String::new()));
    let last_raw = Arc::new(Mutex::new(String::new()));
    let base_url = spawn_echo_server(hits, last_method, last_raw).await;

    fs::write(
        proj_dir.path().join("products.http"),
        format!(
            "### List Products\n# @assert status == 200\n# @assert body $.ok == true\nGET {base_url}/products?limit=10&category=books\nAccept: application/json\n\n\
             ### Create Product\nPOST {base_url}/products\nContent-Type: application/json\n\n{{\"name\":\"Desk Lamp\"}}\n"
        ),
    )
    .unwrap();
    fs::write(
        proj_dir.path().join("auth.http"),
        format!("### Login\nPOST {base_url}/login\nContent-Type: application/json\n\n{{\"email\":\"dev@example.com\"}}\n"),
    )
    .unwrap();

    let (mut app, history, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(proj_dir.path().to_path_buf()),
            ..Default::default()
        },
    );
    let service = ExecutionService::new(Some(history)).unwrap();
    // Open Login first (tab 1), then switch to List Products (tab 2) and execute it
    app.handle_key(ctrl('p'));
    type_str(&mut app, "List Products");
    app.handle_key(key(KeyCode::Enter));
    let eff = app.handle_key(key(KeyCode::Char('r')));
    drive_effects(&mut app, &service, eff).await;

    let stacked_out = render_to_string(&app, 116, 30);
    assert!(stacked_out.contains("RESPONSE"));
    assert!(stacked_out.contains("200"));
    assert!(stacked_out.contains("PASS 2/2"));

    app.layout_orientation = LayoutOrientation::SideBySide;
    let side_by_side_out = render_to_string(&app, 128, 26);
    assert!(side_by_side_out.contains("REQUEST"));
    assert!(side_by_side_out.contains("RESPONSE"));

    app.layout_orientation = LayoutOrientation::Stacked;
    app.last_layout = Some(app.compute_layout_for(ratatui::layout::Rect::new(0, 0, 116, 28)));
    app.handle_key(ctrl('o'));
    let jump_out = render_to_string(&app, 116, 28);
    assert!(jump_out.contains("JUMP"));

    if dump {
        println!("=== CAPTURE: WELCOME (112x26) ===\n{welcome_out}");
        println!("=== CAPTURE: WORKBENCH STACKED (116x30) ===\n{stacked_out}");
        println!("=== CAPTURE: WORKBENCH SIDE-BY-SIDE (128x26) ===\n{side_by_side_out}");
        println!("=== CAPTURE: JUMP MODE (116x28) ===\n{jump_out}");
    }
}

/// Validates P0 Unified Contextual Action Registry, context-preserving `Nuntio Actions`
/// command palette, registry-driven contextual Help, centralized semantic glyphs across
/// all 4 `[tui.icons]` modes (`nerd` / `unicode` / `ascii` / `none`), and right-aligned
/// receding metadata in the workspace tree.
#[tokio::test]
async fn unified_action_registry_contextual_palette_help_and_icon_modes() {
    let dump = std::env::var("NUNTIO_DUMP_CAPTURES").is_ok();
    let app_dir = TempDir::new().unwrap();
    let proj_dir = TempDir::new().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let last_method = Arc::new(Mutex::new(String::new()));
    let last_raw = Arc::new(Mutex::new(String::new()));
    let base_url = spawn_echo_server(hits, last_method, last_raw).await;

    // Configure `[tui.icons] mode = "nerd"` in config.toml
    let paths_pre = AppPaths::from_root(app_dir.path());
    fs::create_dir_all(&paths_pre.config_dir).unwrap();
    fs::write(paths_pre.config_file(), "[tui.icons]\nmode = \"nerd\"\n").unwrap();

    fs::write(
        proj_dir.path().join("http-client.private.env.json"),
        r#"{"dev":{"TOKEN":"tok_demo_secret"}}"#,
    )
    .unwrap();
    fs::write(
        proj_dir.path().join("api.http"),
        format!(
            "### First Endpoint\nGET {base_url}/first\nAuthorization: Bearer {{{{TOKEN}}}}\n\n\
             ### Second Endpoint\nPOST {base_url}/second\nAccept: application/json\n"
        ),
    )
    .unwrap();

    let (mut app, history, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(proj_dir.path().to_path_buf()),
            ..Default::default()
        },
    );
    let service = ExecutionService::new(Some(history)).unwrap();

    // 1. `[tui.icons] mode = "nerd"` loaded from config.toml and reflected in Settings provenance
    assert_eq!(app.icon_mode, IconMode::Nerd);
    assert!(
        app.effective_config
            .summary_rows()
            .iter()
            .any(|(k, v, _)| k == "tui.icons.mode" && v == "nerd")
    );

    // Render cleanly in all 4 icon modes: Nerd, Ascii, None, Unicode
    for expected in [
        IconMode::Nerd,
        IconMode::Ascii,
        IconMode::None,
        IconMode::Unicode,
    ] {
        assert_eq!(app.icon_mode, expected);
        let out = render_to_string(&app, 120, 32);
        assert!(
            out.contains("NUNTIO"),
            "failed render for mode {expected:?}"
        );
        app.icon_mode = app.icon_mode.next();
    }
    app.icon_mode = IconMode::Unicode;

    // 2. Execute First Endpoint -> workspace tree shows right-aligned `✓ 200` status metadata
    let eff = app.handle_key(key(KeyCode::Char('r')));
    drive_effects(&mut app, &service, eff).await;
    let tree_after_run = render_to_string(&app, 124, 32);
    assert!(
        tree_after_run.contains("✓ 200"),
        "workspace tree should show receding right-aligned status:\n{tree_after_run}"
    );

    // 3. Open `Nuntio Commands` palette (`:`) while focused on Request panel:
    //    - Shows contextual title (`Nuntio Commands · Request`), category filter bar (`All`, `Request`, ...),
    //      and promotes `REQUEST` first when browsing with empty query.
    app.focused_panel = Panel::Request;
    app.handle_key(key(KeyCode::Char(':')));
    assert!(matches!(app.overlay, Some(Overlay::CommandPalette { .. })));
    let req_palette = render_to_string(&app, 118, 32);
    assert!(
        req_palette.contains("Nuntio Commands · Request"),
        "{req_palette}"
    );
    assert!(req_palette.contains("All"), "{req_palette}");
    assert!(req_palette.contains("REQUEST"), "{req_palette}");
    assert!(req_palette.contains("Send request"), "{req_palette}");
    assert!(req_palette.contains("Save request"), "{req_palette}");
    assert!(req_palette.contains("Ctrl-g Category"), "{req_palette}");
    if dump {
        println!("=== CAPTURE: NUNTIO COMMANDS PALETTE - BROWSE (118x32) ===\n{req_palette}");
    }

    // 3b. Typing switches to clean flat ranked search (no section headers during typing),
    //     supports multi-token AND search, ranks available above disabled, and shows disabled reasons.
    type_str(&mut app, "cancel active");
    // Available match ("Open active requests drawer") ranks at index 0; Tab selects dimmed disabled match at index 1.
    app.handle_key(key(KeyCode::Tab));
    let unavail_palette = render_to_string(&app, 118, 32);
    assert!(
        unavail_palette.contains("Cancel active execution"),
        "{unavail_palette}"
    );
    assert!(
        unavail_palette.contains("No active request execution to cancel"),
        "disabled contextual action must explain why it is unavailable:\n{unavail_palette}"
    );
    assert!(unavail_palette.contains("matches"), "{unavail_palette}");
    // Pressing Enter on an unavailable command keeps palette open and never executes!
    let noop_eff = app.handle_key(key(KeyCode::Enter));
    assert!(noop_eff.is_empty());
    assert!(
        matches!(app.overlay, Some(Overlay::CommandPalette { .. })),
        "Enter on unavailable command must keep palette open"
    );
    if dump {
        println!(
            "=== CAPTURE: NUNTIO COMMANDS PALETTE - SEARCH & DISABLED REASON (118x32) ===\n{unavail_palette}"
        );
    }

    // 3c. Ctrl+G cycles category tabs and Ctrl+U clears the search query cleanly.
    app.handle_key(ctrl('u'));
    app.handle_key(ctrl('g')); // All -> Request
    if let Some(Overlay::CommandPalette {
        query,
        category_index,
        ..
    }) = &app.overlay
    {
        assert!(query.is_empty());
        assert_eq!(*category_index, 1);
    } else {
        panic!("expected CommandPalette to remain open");
    }
    app.handle_key(key(KeyCode::Tab)); // wrap-around navigation works
    app.handle_key(key(KeyCode::BackTab));
    // Reset category filter back to All (cycle or reopen cleanly for context-preservation check)
    app.handle_key(key(KeyCode::Esc));

    // 4. Context preservation: capture Request A in palette, drift selection to Request B,
    //    then search & execute `Copy as cURL` -> MUST target Request A (`/first`), NOT `/second`!
    app.focused_panel = Panel::Request;
    app.handle_key(key(KeyCode::Char(':')));
    let first_id = app.selected_request_id.clone().unwrap();
    let second_id = app
        .workspace
        .as_ref()
        .unwrap()
        .all_requests()
        .into_iter()
        .find(|r| r.label == "Second Endpoint")
        .map(|r| r.identity.stable_id.clone())
        .unwrap();
    assert_ne!(first_id, second_id);

    // Simulate selection drift while palette is open
    app.select_request_by_id(&second_id);
    assert_eq!(app.selected_request_id.as_deref(), Some(second_id.as_str()));

    type_str(&mut app, "copy curl");
    let copy_eff = app.handle_key(key(KeyCode::Enter));
    let copied = copy_eff
        .into_iter()
        .find_map(|e| match e {
            Effect::CopyToClipboard { text, .. } => Some(text),
            _ => None,
        })
        .expect("expected CopyToClipboard from palette action");
    assert!(
        copied.contains("/first"),
        "palette action must preserve originating request context (/first), got: {copied}"
    );
    assert!(
        !copied.contains("/second"),
        "palette action must NOT target drifted request (/second), got: {copied}"
    );

    // 5. Open palette while focused on Response panel -> prioritizes RESPONSE category first
    app.focused_panel = Panel::Response;
    app.handle_key(key(KeyCode::Char(':')));
    let resp_palette = render_to_string(&app, 118, 32);
    assert!(
        resp_palette.contains("Nuntio Commands · Response"),
        "{resp_palette}"
    );
    assert!(
        resp_palette.contains("Filter response with jq"),
        "{resp_palette}"
    );
    app.handle_key(key(KeyCode::Esc));

    // 6. `?` opens the same searchable palette in Keyboard Shortcuts mode
    app.handle_key(key(KeyCode::Char('?')));
    let help_out = render_to_string(&app, 118, 32);
    assert!(
        help_out.contains("Keyboard Shortcuts · Response"),
        "{help_out}"
    );
    assert!(help_out.contains("shortcuts"), "{help_out}");
    assert!(help_out.contains("Filter response with jq"), "{help_out}");
    // Searchable directly inside `?`!
    type_str(&mut app, "save");
    let help_filtered = render_to_string(&app, 118, 32);
    assert!(help_filtered.contains("Save request"), "{help_filtered}");
    app.handle_key(key(KeyCode::Esc));
}

/// Validates temporary Scratchpad draft persistence under `~/.local/state/nuntio/drafts/`:
/// creating an unsaved request and quitting (`q`) restores the draft on reopen (still marked
/// `[Temporary]`, never auto-executed), strips literal credentials while keeping `{{VAR}}`
/// templates, supports clearing via Command Palette, and honors `[tui] restore_drafts = false`.
#[test]
fn unsaved_scratchpad_drafts_restore_on_reopen_with_secret_redaction_and_clear() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, _, paths) = build_test_app(&app_dir, TuiLaunchOptions::default());

    // 1. Create a new blank request tab (`Ctrl+N`), set URL, switch method to POST, add headers
    let eff = app.handle_key(ctrl('n'));
    for e in eff {
        if matches!(e, Effect::SaveSession) {
            app.save_session_now();
        }
    }
    type_str(
        &mut app,
        "https://httpbin.org/post?foo=bar&token=sk_literal_secret_42",
    );
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Char('m')));
    app.handle_key(key(KeyCode::Down)); // GET -> POST
    app.handle_key(key(KeyCode::Enter));

    // Add both a literal Authorization secret and a safe `{{API_TOKEN}}` template header
    app.focused_panel = Panel::Request;
    app.request_tab = RequestTab::Headers;
    app.handle_key(key(KeyCode::Char('a')));
    type_str(&mut app, "Authorization");
    app.handle_key(key(KeyCode::Tab));
    type_str(&mut app, "Bearer literal_bearer_999");
    app.handle_key(key(KeyCode::Enter));

    app.handle_key(key(KeyCode::Char('a')));
    type_str(&mut app, "X-Template-Auth");
    app.handle_key(key(KeyCode::Tab));
    type_str(&mut app, "Bearer {{API_TOKEN}}");
    app.handle_key(key(KeyCode::Enter));

    // 2. Quit WITHOUT saving (`Ctrl+S` never pressed!)
    assert!(app.handle_key(key(KeyCode::Char('q'))).is_empty());
    let quit_eff = app.handle_key(key(KeyCode::Char('q')));
    assert!(quit_eff.iter().any(|e| matches!(e, Effect::SaveSession)));
    app.save_session_now();

    // Verify isolated draft state file exists under state_dir/drafts/ with literal secrets stripped
    let draft_file = nuntio::app::drafts::draft_file_for_workspace(&paths, "personal:personal");
    assert!(draft_file.exists(), "expected draft file at {draft_file:?}");
    let raw_draft = fs::read_to_string(&draft_file).unwrap();
    assert!(
        raw_draft.contains("POST https://httpbin.org/post"),
        "{raw_draft}"
    );
    assert!(raw_draft.contains("foo=bar"), "{raw_draft}");
    assert!(
        raw_draft.contains("Authorization: Bearer {{REDACTED}}"),
        "{raw_draft}"
    );
    assert!(
        raw_draft.contains("X-Template-Auth: Bearer {{API_TOKEN}}"),
        "{raw_draft}"
    );
    assert!(
        !raw_draft.contains("sk_literal_secret_42"),
        "literal query secret must not persist to draft file:\n{raw_draft}"
    );
    assert!(
        !raw_draft.contains("literal_bearer_999"),
        "literal bearer secret must not persist to draft file:\n{raw_draft}"
    );

    // 3. Reopen TUI with default launch options -> restores Personal workspace & Scratchpad draft!
    let (mut reopened, _, _) = build_test_app(&app_dir, TuiLaunchOptions::default());
    assert_eq!(reopened.screen, Screen::Workspace);
    assert_eq!(
        reopened.active_project.as_ref().map(|p| p.id.as_str()),
        Some("personal:personal")
    );
    assert_eq!(reopened.scratchpad_snippets.len(), 1);
    assert_eq!(
        reopened.current_request_lifecycle_state(),
        RequestLifecycleState::Temporary
    );
    let eff_block = reopened
        .effective_selected_block()
        .expect("restored draft should be selected");
    assert_eq!(eff_block.method, "POST");
    assert!(eff_block.url.contains("https://httpbin.org/post?foo=bar"));
    assert!(!reopened.tab_bar.is_empty());

    // 4. Clear temporary drafts via Command Palette (`:`) removes both memory & disk draft file
    reopened.handle_key(key(KeyCode::Char(':')));
    type_str(&mut reopened, "clear temporary drafts");
    reopened.handle_key(key(KeyCode::Enter));
    assert!(reopened.scratchpad_snippets.is_empty());
    assert!(
        !draft_file.exists(),
        "clearing drafts must remove the state draft file cleanly"
    );

    // 5. Respect `[tui] restore_drafts = false` in config.toml
    nuntio::app::drafts::save_workspace_drafts(
        &paths,
        "personal:personal",
        &["### Should Not Restore\nGET https://example.com\n".to_string()],
    )
    .unwrap();
    fs::create_dir_all(&paths.config_dir).unwrap();
    fs::write(paths.config_file(), "[tui]\nrestore_drafts = false\n").unwrap();
    let (no_restore, _, _) = build_test_app(&app_dir, TuiLaunchOptions::default());
    assert!(no_restore.scratchpad_snippets.is_empty());
}

/// Interactive OpenAPI import modal: pressing `O` without a local openapi file opens the
/// interactive file/URL importer (no dead-end error), supports local files, caches loaded specs,
/// supports `Ctrl+L` inside OpenApiExplorer to switch specs, fetches remote HTTP(S) specs
/// asynchronously, resolves relative `servers[0].url` against the fetched origin, and generates
/// executable Scratchpad requests.
#[tokio::test]
async fn interactive_openapi_import_supports_local_files_remote_urls_and_relative_servers() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let app_dir = TempDir::new().unwrap();
    let local_dir = TempDir::new().unwrap();
    let local_spec_path = local_dir.path().join("local-demo.json");
    fs::write(
        &local_spec_path,
        r#"{
            "openapi": "3.0.1",
            "info": { "title": "Local Demo API", "version": "1.0" },
            "servers": [{ "url": "https://local.example.com" }],
            "paths": {
                "/ping": {
                    "get": {
                        "summary": "Ping service",
                        "responses": { "200": { "description": "OK" } }
                    }
                }
            }
        }"#,
    )
    .unwrap();

    // Local HTTP server serving a Petstore3-style OpenAPI 3.0 spec with a relative server URL
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut req_buf = [0u8; 2048];
            let _ = sock.read(&mut req_buf).await;
            let body = r#"{
                "openapi": "3.0.2",
                "info": { "title": "Petstore Remote", "version": "3.0" },
                "servers": [{ "url": "/api/v3" }],
                "paths": {
                    "/pets": {
                        "get": {
                            "operationId": "listPets",
                            "summary": "List all pets",
                            "responses": { "200": { "description": "OK" } }
                        }
                    }
                }
            }"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    // Launch Personal workspace (contains NO openapi.json/yaml)
    let (mut app, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            workspace_slug: Some("personal".to_string()),
            ..Default::default()
        },
    );

    // 1. Pressing `O` opens Overlay::OpenApiImport instead of showing a dead-end red status error
    let eff = app.handle_key(key(KeyCode::Char('O')));
    assert!(eff.is_empty());
    assert!(matches!(
        app.overlay,
        Some(Overlay::OpenApiImport { loading: false, .. })
    ));
    let modal_render = render_to_string(&app, 120, 34);
    assert!(
        modal_render.contains("IMPORT OPENAPI / SWAGGER SPEC"),
        "{modal_render}"
    );
    assert!(
        modal_render.contains("https://httpbin.org/spec.json"),
        "{modal_render}"
    );

    // 2. Typing a local file path loads Overlay::OpenApiExplorer and caches it for the session
    type_str(&mut app, &local_spec_path.display().to_string());
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.overlay, Some(Overlay::OpenApiExplorer { .. })));
    // Closing and pressing `O` again reopens the cached explorer immediately
    app.handle_key(key(KeyCode::Esc));
    assert!(app.overlay.is_none());
    app.handle_key(key(KeyCode::Char('O')));
    assert!(matches!(app.overlay, Some(Overlay::OpenApiExplorer { .. })));

    // 3. Pressing `Ctrl+L` inside OpenApiExplorer opens OpenApiImport to load a remote HTTP URL
    app.handle_key(ctrl('l'));
    assert!(matches!(
        app.overlay,
        Some(Overlay::OpenApiImport { loading: false, .. })
    ));
    let remote_url = format!("http://{addr}/api/v3/openapi.json");
    type_str(&mut app, &remote_url);
    let effects = app.handle_key(key(KeyCode::Enter));
    assert!(app.is_openapi_loading());

    let fetch_url = effects
        .into_iter()
        .find_map(|e| match e {
            Effect::FetchOpenApiSpec { url } => Some(url),
            _ => None,
        })
        .expect("expected Effect::FetchOpenApiSpec for http:// URL");
    assert_eq!(fetch_url, remote_url);

    // 4. Execute async fetch, persist to ~/.cache/nuntio/openapi/, and deliver result back into TuiApp
    let (fetched_spec, final_url, raw_body) =
        nuntio::openapi::fetch_remote_spec_with_raw(&fetch_url)
            .await
            .unwrap();
    nuntio::openapi::save_cached_remote_spec(&app.ctx.paths, &fetch_url, &final_url, &raw_body)
        .unwrap();
    app.apply_openapi_fetch_result(fetch_url.clone(), Ok(fetched_spec));
    assert!(matches!(app.overlay, Some(Overlay::OpenApiExplorer { .. })));
    let explorer_view = render_to_string(&app, 120, 34);
    assert!(explorer_view.contains("Petstore Remote"), "{explorer_view}");
    assert!(
        explorer_view.contains("Ctrl-r Refresh") && explorer_view.contains("Ctrl-l Load"),
        "{explorer_view}"
    );

    // 5. Pressing Enter generates a Scratchpad request with the resolved absolute URL!
    app.handle_key(key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    let eff_block = app
        .effective_selected_block()
        .expect("generated OpenAPI request should be selected");
    assert_eq!(eff_block.method, "GET");
    assert_eq!(eff_block.url, format!("http://{addr}/api/v3/pets"));

    // 6. Command Palette (`:`) exposes "Import OpenAPI spec (file or URL)"
    app.handle_key(key(KeyCode::Char(':')));
    type_str(&mut app, "import openapi");
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(
        app.overlay,
        Some(Overlay::OpenApiImport { loading: false, .. })
    ));
    app.handle_key(key(KeyCode::Esc));

    // 7. Reopening Nuntio from scratch restores the saved OpenAPI catalog offline from cache on `O`
    // (the local test server already exited after serving 1 request!)
    let (mut reopened, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            workspace_slug: Some("personal".to_string()),
            ..Default::default()
        },
    );
    let restore_eff = reopened.handle_key(key(KeyCode::Char('O')));
    assert!(
        restore_eff.is_empty(),
        "cached OpenAPI spec must reopen instantly offline without network I/O"
    );
    assert!(matches!(
        reopened.overlay,
        Some(Overlay::OpenApiExplorer { .. })
    ));
    let reopened_view = render_to_string(&reopened, 120, 34);
    assert!(
        reopened_view.contains("Petstore Remote"),
        "reopened explorer must show persisted remote spec:\n{reopened_view}"
    );

    // 8. Pressing `Ctrl+R` inside OpenApiExplorer requests a live remote refresh
    let refresh_eff = reopened.handle_key(ctrl('r'));
    assert!(
        refresh_eff
            .iter()
            .any(|e| matches!(e, Effect::FetchOpenApiSpec { url } if url == &remote_url)),
        "Ctrl+R inside OpenApiExplorer must trigger Effect::FetchOpenApiSpec"
    );

    // 9. Credential-bearing URLs must never be persisted or cached
    assert!(
        nuntio::openapi::sanitize_openapi_source_for_session(
            "https://user:pass@api.example.com/openapi.json"
        )
        .is_none()
    );
    assert!(
        nuntio::openapi::sanitize_openapi_source_for_session(
            "https://api.example.com/openapi.json?api_key=secret123"
        )
        .is_none()
    );
}

/// Unresolved template variables (such as OpenAPI `Authorization: {{Authorization}}`) display a
/// clean, non-truncated diagnostic in both the Response pane and status bar without leaking
/// internal `__nuntio_scratchpad__.http` paths; long titles clip before `[Temporary]` so badges
/// never collide with `Save ^S`; sidebar/tabs deduplicate leading `GET GET` prefixes.
#[test]
fn pre_send_resolution_error_is_clearly_surfaced_and_headers_never_collide() {
    let app_dir = TempDir::new().unwrap();
    let (mut app, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            workspace_slug: Some("personal".to_string()),
            ..Default::default()
        },
    );

    app.add_scratchpad_snippet(
        "### GET /bearer - Prompts the user for authorization using bearer authentication.\n\
         GET https://httpbin.org/bearer\n\
         Accept: application/json\n\
         Authorization: {{Authorization}}"
            .to_string(),
    );

    // Attempt to send -> fails pre-send with unresolved variable `{{Authorization}}`
    let eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(eff.is_empty());

    let view = render_to_string(&app, 120, 34);
    assert!(
        !view.contains("__nuntio_scratchpad__"),
        "internal scratchpad path must never leak to UI:\n{view}"
    );
    assert!(
        view.contains("PRE-SEND ERROR"),
        "response header must visibly flag pre-send errors:\n{view}"
    );
    assert!(
        view.contains("Authorization"),
        "response pane must clearly show the failing header/variable:\n{view}"
    );
    assert!(
        view.contains("[Temporary]") && view.contains("Save ^S"),
        "long request title must clip before [Temporary] so badge never clips into Save ^S:\n{view}"
    );
    assert!(
        !view.contains("GET GET /bearer"),
        "method badge must not duplicate leading GET in tab or sidebar:\n{view}"
    );

    // Switching Auth to Bearer Token replaces `Authorization: {{Authorization}}` & clears the error
    app.apply_auth_override(
        nuntio::tui::composer::AuthSchemeKind::Bearer,
        "my-real-token".to_string(),
    );
    assert!(app.active_pre_send_error().is_none());

    // Editing a variable in the Request Variables tab pre-populates its name, updates value,
    // and supports `u` reset cleanly
    app.focused_panel = Panel::Request;
    app.request_tab = RequestTab::Variables;
    app.handle_key(key(KeyCode::Char('a')));
    type_str(&mut app, "BASE_TOKEN");
    app.handle_key(key(KeyCode::Tab));
    type_str(&mut app, "initial_val");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.inspected_env.non_os_variables().len(), 1);

    // Press Enter on the selected variable -> pre-fills key `BASE_TOKEN` and focuses value field!
    app.req_row_selected = 0;
    app.handle_key(key(KeyCode::Enter));
    match &app.overlay {
        Some(Overlay::OverrideEditor {
            key, editing_value, ..
        }) => {
            assert_eq!(key, "BASE_TOKEN");
            assert!(*editing_value);
        }
        _ => panic!("expected pre-filled OverrideEditor when pressing Enter on a variable"),
    }
    type_str(&mut app, "updated_val");
    app.handle_key(key(KeyCode::Enter));
    let vars = app.inspected_env.non_os_variables();
    assert_eq!(vars[0].display_value(true), "updated_val");

    // Pressing `u` removes the selected temporary session variable override
    app.handle_key(key(KeyCode::Char('u')));
    assert!(app.inspected_env.non_os_variables().is_empty());
}

/// On Windows (and Kitty keyboard protocol), crossterm emits both `KeyEventKind::Press` and
/// `KeyEventKind::Release` for every keystroke. Release events MUST be ignored so typing and
/// shortcuts never register twice, while `KeyEventKind::Repeat` still functions normally.
#[test]
fn windows_key_release_events_are_ignored_to_prevent_double_typing() {
    use crossterm::event::{KeyEventKind, KeyEventState};

    let app_dir = TempDir::new().unwrap();
    let (mut app, _, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            workspace_slug: Some("personal".to_string()),
            ..Default::default()
        },
    );

    let send_press_and_release = |app: &mut TuiApp, code: KeyCode, mods: KeyModifiers| {
        let press = KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };
        let release = KeyEvent {
            code,
            modifiers: mods,
            kind: KeyEventKind::Release,
            state: KeyEventState::NONE,
        };
        app.handle_key(press);
        app.handle_key(release);
    };

    // 1. Open blank request tab (Ctrl+N with Press+Release must create only 1 draft, not 2!)
    send_press_and_release(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    assert_eq!(app.scratchpad_snippets.len(), 1);
    assert!(app.url_editor.is_some());

    // 2. Type "api.test" with Press+Release per char -> must NOT double to "aappii..tteesstt"
    for ch in "api.test".chars() {
        send_press_and_release(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    assert_eq!(app.url_editor.as_ref().unwrap().text, "https://api.test");

    // 3. KeyEventKind::Repeat (holding a key down) still registers normally
    app.handle_key(KeyEvent {
        code: KeyCode::Char('!'),
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Repeat,
        state: KeyEventState::NONE,
    });
    assert_eq!(app.url_editor.as_ref().unwrap().text, "https://api.test!");

    // 4. Commit URL (Enter Press+Release) and open Command Palette (`:` Press+Release)
    send_press_and_release(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.url_editor.is_none());
    send_press_and_release(&mut app, KeyCode::Char(':'), KeyModifiers::NONE);
    for ch in "save".chars() {
        send_press_and_release(&mut app, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    match &app.overlay {
        Some(Overlay::CommandPalette { query, .. }) => assert_eq!(query, "save"),
        _ => panic!("expected CommandPalette overlay with single-typed query 'save'"),
    }
}
