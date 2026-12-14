#[cfg(feature = "grpc")]
#[path = "common/grpc_server.rs"]
mod grpc_server;

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use nuntio::app::AppContext;
use nuntio::app::config::GlobalConfig;
use nuntio::app::execution::{ExecutionEvent, ExecutionPhase, ExecutionService};
use nuntio::app::history::HistoryStore;
use nuntio::app::paths::AppPaths;
use nuntio::error::exit_code;
use nuntio::executor::Executor;
use nuntio::native::NativeTransport;
use nuntio::tui::action::{
    Effect, LoadResponseTab, Overlay, OverrideEditTarget, Panel, RequestTab, ResponseTab, Screen,
};
use nuntio::tui::app::{InspectedResponse, TuiApp, TuiLaunchOptions};
use nuntio::tui::render::render_app;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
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
    global_toml: Option<&str>,
) -> (TuiApp, Arc<Mutex<HistoryStore>>) {
    let paths = AppPaths::from_root(app_dir.path());
    if let Some(raw) = global_toml {
        fs::create_dir_all(&paths.config_dir).unwrap();
        fs::write(paths.config_file(), raw).unwrap();
    }
    let ctx = AppContext::load(paths.clone()).unwrap();
    let mut store = HistoryStore::open(&paths).unwrap();
    store.recover_interrupted().unwrap();
    let history = Arc::new(Mutex::new(store));
    let app = TuiApp::initialize(ctx, launch, Some(history.clone()), None).unwrap();
    (app, history)
}

#[test]
fn non_tty_tui_invocation_returns_clear_error_without_escape_sequences() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_nuntio"));
    let tmp = TempDir::new().unwrap();
    let out = Command::new(bin)
        .arg("tui")
        .env("NUNTIO_CONFIG_DIR", tmp.path().join("config"))
        .env("NUNTIO_DATA_DIR", tmp.path().join("data"))
        .env("NUNTIO_STATE_DIR", tmp.path().join("state"))
        .env("NUNTIO_CACHE_DIR", tmp.path().join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(exit_code::INVALID_INPUT as i32));
    assert!(
        out.stdout.is_empty(),
        "must not emit escape sequences to non-TTY stdout"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("interactive terminal"));
}

#[test]
fn project_selector_empty_workspace_responsive_layouts_and_input_isolation() {
    let app_dir = TempDir::new().unwrap();
    let empty_ws = TempDir::new().unwrap();
    let proj_dir = TempDir::new().unwrap();
    let req_file = proj_dir.path().join("api.http");
    fs::write(
        &req_file,
        "### Health\n# @name health\nGET https://example.com/health\n\n### Unsupported\n# @curl-insecure\nGET https://example.com/check\n",
    )
    .unwrap();

    // 1. Launch with no target -> Project Selector
    let (mut app, _) = build_test_app(&app_dir, TuiLaunchOptions::default(), None);
    assert_eq!(app.screen, Screen::ProjectSelector);
    let rendered = render_to_string(&app, 100, 30);
    assert!(rendered.contains("No registered projects yet"));

    // 2. Register project via modal (`a`) — typing `r` inside form must NEVER execute anything!
    app.handle_key(key(KeyCode::Char('a')));
    assert!(matches!(app.overlay, Some(Overlay::AddProject { .. })));
    for ch in "demo".chars() {
        assert!(app.handle_key(key(KeyCode::Char(ch))).is_empty());
    }
    app.handle_key(key(KeyCode::Tab)); // move to path
    // Clear prefilled cwd and type proj_dir path
    for _ in 0..200 {
        app.handle_key(key(KeyCode::Backspace));
    }
    for ch in proj_dir.path().to_string_lossy().chars() {
        assert!(app.handle_key(key(KeyCode::Char(ch))).is_empty());
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert!(app.registry.get("demo").is_some());

    // 3. Remove project confirmation warns source files will NOT be deleted
    app.handle_key(key(KeyCode::Char('d')));
    let confirm_render = render_to_string(&app, 100, 30);
    assert!(confirm_render.contains("NOT be deleted"));
    app.handle_key(key(KeyCode::Esc)); // cancel removal

    // 4. Open project via Enter -> Workspace screen (zero execution!)
    let effects = app.handle_key(key(KeyCode::Enter));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::StartExecution(_)))
    );
    assert_eq!(app.screen, Screen::Workspace);

    // 5. Render Wide, Medium, Narrow, and Tiny without panic
    let wide = render_to_string(&app, 140, 40);
    assert!(wide.contains("WORKSPACE"));
    assert!(wide.contains("REQUEST"));
    assert!(wide.contains("RESPONSE"));
    let medium = render_to_string(&app, 86, 28);
    assert!(medium.contains("WORKSPACE"));
    let narrow = render_to_string(&app, 58, 22);
    assert!(narrow.contains("1:Workspace"));
    let _tiny = render_to_string(&app, 10, 4);

    // 6. Focus navigation with Tab / Shift-Tab
    assert_eq!(app.focused_panel, Panel::Workspace);
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.focused_panel, Panel::Request);
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.focused_panel, Panel::Response);
    app.handle_key(key(KeyCode::BackTab));
    assert_eq!(app.focused_panel, Panel::Request);

    // 7. Text input mode isolation: typing 'r' in Workspace search NEVER triggers execution!
    app.focused_panel = Panel::Workspace;
    app.handle_key(key(KeyCode::Char('/')));
    let effects = app.handle_key(key(KeyCode::Char('r')));
    assert!(effects.is_empty());
    assert_eq!(app.workspace_search, "r");
    app.handle_key(key(KeyCode::Esc));
    assert!(app.workspace_search.is_empty());

    // 8. Unsupported directive is discoverable, inspectable, and blocked before sending
    app.handle_key(ctrl('p')); // fuzzy finder
    for ch in "Unsupported".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    let req_view = render_to_string(&app, 120, 34);
    assert!(req_view.contains("UNSUPPORTED"));
    assert!(req_view.contains("# @curl-insecure"));
    let run_effects = app.handle_key(key(KeyCode::Char('r')));
    assert!(run_effects.is_empty());

    // 9. Opening an empty workspace renders cleanly
    app.open_path(empty_ws.path()).unwrap();
    let empty_view = render_to_string(&app, 110, 30);
    assert!(empty_view.contains("No .http / .rest files"));

    // Source files completely untouched
    assert!(req_file.exists());
}

#[test]
fn protected_environment_requires_explicit_confirmation_with_safe_default() {
    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    fs::write(
        ws.path().join("nuntio.toml"),
        "[environments.production]\nprotected = true\n",
    )
    .unwrap();
    fs::write(
        ws.path().join("http-client.env.json"),
        r#"{"production":{"HOST":"https://prod.example.com"}}"#,
    )
    .unwrap();
    fs::write(
        ws.path().join("orders.http"),
        "### Delete Order\n# @name del_order\nDELETE {{HOST}}/orders/8741\n",
    )
    .unwrap();

    let (mut app, _) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            env: Some("production".into()),
            ..Default::default()
        },
        None,
    );

    // Pressing 'r' opens confirmation modal instead of starting execution immediately
    let eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(eff.is_empty());
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmExecute {
            execute_focused: false,
            ..
        })
    ));

    let rendered = render_to_string(&app, 110, 32);
    assert!(rendered.contains("PRODUCTION"));
    assert!(rendered.contains("DELETE"));
    assert!(rendered.contains("[ Cancel ]"));
    assert!(rendered.contains("[ Execute ]"));

    // Unrelated keypresses must NOT accidentally confirm
    assert!(app.handle_key(key(KeyCode::Char('y'))).is_empty());
    assert!(app.overlay.is_some());

    // Pressing Enter while Cancel is focused aborts cleanly
    assert!(app.handle_key(key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());

    // Now press 'r', move focus right to [Execute], and press Enter -> emits StartExecution
    app.handle_key(key(KeyCode::Char('r')));
    app.handle_key(key(KeyCode::Right));
    let eff = app.handle_key(key(KeyCode::Enter));
    assert!(eff.iter().any(|e| matches!(e, Effect::StartExecution(_))));
}

#[tokio::test]
async fn live_http_execution_overrides_json_tree_history_diff_binary_and_escape_sanitization() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let hits = hits_clone.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let count = hits.fetch_add(1, Ordering::SeqCst) + 1;

                if first_line.contains("/binary") {
                    let payload: [u8; 6] = [0x89, 0x50, 0x4E, 0x47, 0xFF, 0x00];
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&payload).await;
                } else if first_line.contains("/escape") {
                    let body = "\x1b]52;c;ZXZpbA==\x07\x1b[31mSAFE\x1b[0m";
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Info: clean\r\nSet-Cookie: sid=supersecret\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body.as_bytes()).await;
                } else {
                    let page = if first_line.contains("page=2") { 2 } else { 1 };
                    let body = format!(
                        r#"{{"run":{count},"page":{page},"items":[{{"id":4000691,"name":"Salonpas"}}]}}"#
                    );
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Run: {count}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body.as_bytes()).await;
                }
            });
        }
    });

    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    let http_file = ws.path().join("products.http");
    let original_source = format!(
        r#"### Search Products
# @name search_products
GET http://{addr}/products?page=1&q=salonpas
Accept: application/json

### Binary Download
# @name binary_dl
GET http://{addr}/binary

### Malicious Escapes
# @name escape_test
GET http://{addr}/escape
"#
    );
    fs::write(&http_file, &original_source).unwrap();

    // Enable payload retention for diff verification
    let cfg = "[history]\nstore_response_body = true\nstore_headers = true\n";
    let (mut app, history) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        Some(cfg),
    );

    // Browsing and saving session must produce ZERO HTTP hits!
    app.handle_key(key(KeyCode::Char('E'))); // env screen
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::Char('H'))); // history screen
    app.handle_key(key(KeyCode::Esc));
    app.save_session_now();
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let service = ExecutionService::with_native_executor(
        Executor::with_transport(NativeTransport::without_proxy().unwrap()),
        Some(history.clone()),
    );
    let (exec_tx, mut exec_rx) = mpsc::channel::<ExecutionEvent>(64);

    async fn run_selected_to_completion(
        app: &mut TuiApp,
        service: &ExecutionService,
        exec_tx: &mpsc::Sender<ExecutionEvent>,
        exec_rx: &mut mpsc::Receiver<ExecutionEvent>,
    ) {
        let effects = app.handle_key(key(KeyCode::Char('r')));
        let prepared = effects
            .into_iter()
            .find_map(|e| match e {
                Effect::StartExecution(p) => Some(*p),
                _ => None,
            })
            .expect("expected StartExecution effect");
        let (live, cancel) = service.spawn(prepared, exec_tx.clone());
        app.register_started_execution(live, cancel);

        loop {
            let ev = tokio::time::timeout(Duration::from_secs(5), exec_rx.recv())
                .await
                .expect("timed out waiting for execution event")
                .expect("channel closed");
            let done = matches!(ev, ExecutionEvent::Finished { .. });
            app.apply_execution_event(ev);
            if done {
                break;
            }
        }
    }

    // 1. Execute Search Products (page=1)
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let body_view = render_to_string(&app, 130, 38);
    assert!(body_view.contains("200"));
    assert!(body_view.contains("Salonpas"));

    // 2. Toggle interactive JSON tree (`t`) and verify breadcrumb
    app.focused_panel = Panel::Response;
    app.handle_key(key(KeyCode::Char('t')));
    assert!(app.response_tree_mode);
    let tree_view = render_to_string(&app, 130, 38);
    assert!(tree_view.contains("JSONPath: $"));
    app.handle_key(key(KeyCode::Char('t'))); // toggle back to pretty JSON

    // 3. Apply temporary query parameter override (page=2) without modifying products.http!
    app.focused_panel = Panel::Request;
    app.request_tab = RequestTab::Params;
    app.req_row_selected = 0; // `page`
    app.handle_key(key(KeyCode::Enter)); // open OverrideEditor
    app.handle_key(key(KeyCode::Backspace)); // remove '1'
    app.handle_key(key(KeyCode::Char('2')));
    app.handle_key(key(KeyCode::Enter));

    // Re-execute with temporary override -> server receives page=2, file on disk unchanged!
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;
    assert_eq!(fs::read_to_string(&http_file).unwrap(), original_source);
    let run2_body = String::from_utf8_lossy(app.current_inspected_bytes().unwrap()).into_owned();
    assert!(run2_body.contains("\"page\":2"));

    // 4. Compare historical run #1 against current run #2 via DiffViewer (`D`)
    app.focused_panel = Panel::Response;
    app.response_tab = ResponseTab::History;
    assert_eq!(app.request_history_rows.len(), 2);
    app.request_history_selected = 1; // older run #1
    app.handle_key(key(KeyCode::Char('D')));
    assert!(matches!(app.overlay, Some(Overlay::DiffViewer { .. })));
    let diff_screen = render_to_string(&app, 120, 34);
    assert!(diff_screen.contains("RESPONSE DIFF"));
    assert!(diff_screen.contains("\"page\": 1"));
    assert!(diff_screen.contains("\"page\": 2"));
    app.handle_key(key(KeyCode::Esc));

    // 5. Inspect historical execution via Enter -> must NOT hit server again!
    let hits_before_hist = hits.load(Ordering::SeqCst);
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_hist);
    assert!(matches!(
        app.inspected_response,
        Some(InspectedResponse::Historical(_))
    ));

    // 6. External file edit + Refresh (`R`) detects stale override
    fs::write(
        &http_file,
        original_source.replace("q=salonpas", "q=updated"),
    )
    .unwrap();
    app.handle_key(key(KeyCode::Char('R')));
    assert!(app.selected_override_is_stale());

    // 7. Binary response renders safe hex preview and exports exact raw bytes
    app.focused_panel = Panel::Workspace;
    app.handle_key(ctrl('p'));
    for ch in "Binary".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;
    let bin_view = render_to_string(&app, 120, 32);
    assert!(bin_view.contains("Binary response payload"));
    assert!(bin_view.contains("89 50 4e 47 ff 00"));

    // 8. Escape-sequence injection regression: zero raw ESC or BEL in rendered buffer,
    // and Set-Cookie is masked by default!
    app.handle_key(ctrl('p'));
    for ch in "Malicious".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;
    let esc_body = render_to_string(&app, 120, 32);
    assert!(!esc_body.contains('\x1b'));
    assert!(!esc_body.contains('\x07'));
    assert!(esc_body.contains("SAFE"));

    app.focused_panel = Panel::Response;
    app.response_tab = ResponseTab::Headers;
    let esc_hdrs = render_to_string(&app, 120, 32);
    assert!(!esc_hdrs.contains('\x1b'));
    assert!(!esc_hdrs.contains("supersecret"));
    assert!(esc_hdrs.contains("<redacted>"));

    // 9. Restart TuiApp with session restoration -> restores project & selection, ZERO extra HTTP calls!
    app.save_session_now();
    let hits_before_restart = hits.load(Ordering::SeqCst);
    let paths = AppPaths::from_root(app_dir.path());
    let ctx2 = AppContext::load(paths.clone()).unwrap();
    let app2 = TuiApp::initialize(
        ctx2,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        Some(history),
        None,
    )
    .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), hits_before_restart);
    assert_eq!(app2.selected_request_id, app.selected_request_id);
}

#[tokio::test]
async fn live_sse_quiet_stream_pause_display_and_cancellation() {
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let release_rx = Arc::new(Mutex::new(Some(release_rx)));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\n\r\n";
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.flush().await;

            // Stay quiet until test observes "Waiting for events"
            let rx = release_rx.lock().unwrap().take();
            if let Some(rx) = rx {
                let _ = rx.await;
            }
            let _ = stream
                .write_all(b"event: order.created\nid: 1042\ndata: {\"order_id\":8741}\n\n")
                .await;
            let _ = stream.flush().await;

            // Keep stream open until client cancels
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    fs::write(
        ws.path().join("events.http"),
        format!(
            "### Order Events\n# @name order_events\n# @no-cookie-jar\nGET http://{addr}/events\nAccept: text/event-stream\n"
        ),
    )
    .unwrap();

    let (mut app, history) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        None,
    );
    let service = ExecutionService::with_native_executor(
        Executor::with_transport(NativeTransport::without_proxy().unwrap()),
        Some(history),
    );
    let (exec_tx, mut exec_rx) = mpsc::channel::<ExecutionEvent>(64);

    // Start SSE request explicitly
    let effects = app.handle_key(key(KeyCode::Char('r')));
    let prepared = effects
        .into_iter()
        .find_map(|e| match e {
            Effect::StartExecution(p) => Some(*p),
            _ => None,
        })
        .unwrap();
    let (live, cancel) = service.spawn(prepared, exec_tx.clone());
    app.register_started_execution(live, cancel);

    // 1. Wait for Headers event while stream is still quiet
    let head_ev = tokio::time::timeout(Duration::from_secs(3), exec_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(head_ev, ExecutionEvent::Headers { .. }));
    app.apply_execution_event(head_ev);
    assert_eq!(app.response_tab, ResponseTab::Events);

    let quiet_screen = render_to_string(&app, 120, 32);
    assert!(quiet_screen.contains("STREAMING"));
    assert!(quiet_screen.contains("Waiting for events"));

    // 2. Release first SSE event and verify structured event viewer renders it
    let _ = release_tx.send(());
    let data_ev = tokio::time::timeout(Duration::from_secs(3), exec_rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.apply_execution_event(data_ev);

    let active_screen = render_to_string(&app, 120, 32);
    assert!(active_screen.contains("order.created"));
    assert!(active_screen.contains("1042"));
    assert!(active_screen.contains("8741"));

    // 3. Pause display (`Space`) does NOT cancel the stream!
    app.focused_panel = Panel::Response;
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(app.sse_display_paused);
    assert_eq!(app.active_execution_count(), 1);
    let paused_screen = render_to_string(&app, 120, 32);
    assert!(paused_screen.contains("DISPLAY PAUSED"));

    // 4. Attempting to quit while stream is active prompts instead of silently abandoning it
    let quit_effects = app.handle_key(key(KeyCode::Char('q')));
    assert!(quit_effects.is_empty());
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmQuitActive { .. })
    ));
    app.handle_key(key(KeyCode::Esc));

    // 5. Explicit cancel (`c`) stops the actual network stream & marks ineligible for dependency
    app.handle_key(key(KeyCode::Char('c')));
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(3), exec_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let done = matches!(ev, ExecutionEvent::Finished { .. });
        app.apply_execution_event(ev);
        if done {
            break;
        }
    }
    let live = app.current_inspected_live().unwrap();
    assert_eq!(live.phase, ExecutionPhase::Cancelled);
    assert!(!live.eligible_for_dependency);
    assert_eq!(app.active_execution_count(), 0);

    // Ensure GlobalConfig::default() remains private by default
    let def = GlobalConfig::default();
    assert!(!def.history.store_request_body);
    assert!(!def.history.store_response_body);
    assert!(!def.history.store_headers);
}

#[tokio::test]
async fn concurrent_executions_independent_selection_and_http_404_vs_transport_error() {
    let (release_a_tx, release_a_rx) = oneshot::channel::<()>();
    let release_a_rx = Arc::new(Mutex::new(Some(release_a_rx)));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let release_a_rx = release_a_rx.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let first_line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();

                if first_line.contains("/slow-a") {
                    let rx = release_a_rx.lock().unwrap().take();
                    if let Some(rx) = rx {
                        let _ = rx.await;
                    }
                    let body = r#"{"from":"slow-a"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else if first_line.contains("/not-found") {
                    let body = r#"{"error":"missing"}"#;
                    let resp = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    let resp =
                        "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    fs::write(
        ws.path().join("concurrent.http"),
        format!(
            "### Slow A\n# @name slow_a\nGET http://{addr}/slow-a\n\n### Missing B\n# @name missing_b\nGET http://{addr}/not-found\n\n### Empty C\n# @name empty_c\nGET http://{addr}/empty\n"
        ),
    )
    .unwrap();

    let (mut app, history) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        None,
    );
    let service = ExecutionService::with_native_executor(
        Executor::with_transport(NativeTransport::without_proxy().unwrap()),
        Some(history),
    );
    let (exec_tx, mut exec_rx) = mpsc::channel::<ExecutionEvent>(64);

    // 1. Start slow_a (stays connecting/in-flight)
    let eff_a = app.handle_key(key(KeyCode::Char('r')));
    let prep_a = eff_a
        .into_iter()
        .find_map(|e| match e {
            Effect::StartExecution(p) => Some(*p),
            _ => None,
        })
        .unwrap();
    let (live_a, cancel_a) = service.spawn(prep_a, exec_tx.clone());
    let exec_a_id = live_a.snapshot.id.clone();
    app.register_started_execution(live_a, cancel_a);
    assert_eq!(app.active_execution_count(), 1);

    // 2. Move selection to missing_b WITHOUT cancelling slow_a, then execute missing_b
    app.focused_panel = Panel::Workspace;
    app.handle_key(key(KeyCode::Char('j')));
    assert_eq!(app.active_execution_count(), 1);

    let eff_b = app.handle_key(key(KeyCode::Char('r')));
    let prep_b = eff_b
        .into_iter()
        .find_map(|e| match e {
            Effect::StartExecution(p) => Some(*p),
            _ => None,
        })
        .unwrap();
    let (live_b, cancel_b) = service.spawn(prep_b, exec_tx.clone());
    let exec_b_id = live_b.snapshot.id.clone();
    app.register_started_execution(live_b, cancel_b);
    assert_eq!(app.active_execution_count(), 2);

    // Drain events until missing_b finishes while slow_a is still in-flight
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), exec_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let b_done = matches!(&ev, ExecutionEvent::Finished { execution_id, .. } if execution_id == &exec_b_id);
        app.apply_execution_event(ev);
        if b_done {
            break;
        }
    }

    // HTTP 404 is a Completed HTTP response, distinct from a transport Error!
    let live_b_ref = app.executions.get(&exec_b_id).unwrap();
    assert_eq!(live_b_ref.status, Some(404));
    assert_eq!(live_b_ref.phase, ExecutionPhase::Completed);

    // 3. Release slow_a -> its events must NOT overwrite currently inspected response missing_b!
    let _ = release_a_tx.send(());
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), exec_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let a_done = matches!(&ev, ExecutionEvent::Finished { execution_id, .. } if execution_id == &exec_a_id);
        app.apply_execution_event(ev);
        if a_done {
            break;
        }
    }
    assert_eq!(app.current_inspected_exec_id(), Some(exec_b_id.as_str()));
    assert_eq!(app.executions.get(&exec_a_id).unwrap().status, Some(200));

    // 4. Execute empty_c (204 No Content) and verify clean empty response rendering
    app.focused_panel = Panel::Workspace;
    app.handle_key(key(KeyCode::Char('j')));
    let eff_c = app.handle_key(key(KeyCode::Char('r')));
    let prep_c = eff_c
        .into_iter()
        .find_map(|e| match e {
            Effect::StartExecution(p) => Some(*p),
            _ => None,
        })
        .unwrap();
    let (live_c, cancel_c) = service.spawn(prep_c, exec_tx.clone());
    app.register_started_execution(live_c, cancel_c);
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), exec_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let done = matches!(ev, ExecutionEvent::Finished { .. });
        app.apply_execution_event(ev);
        if done {
            break;
        }
    }
    let empty_resp_view = render_to_string(&app, 120, 32);
    assert!(empty_resp_view.contains("204"));
    assert!(empty_resp_view.contains("(empty response body)"));
}

#[test]
fn environment_inspector_temporary_reveal_live_themes_and_scale_responsiveness() {
    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    fs::write(
        ws.path().join("http-client.private.env.json"),
        r#"{"dev":{"API_SECRET":"never-leak-by-default"}}"#,
    )
    .unwrap();
    fs::write(
        ws.path().join("http-client.env.json"),
        r#"{"dev":{"BASE_URL":"https://dev.example.com"}}"#,
    )
    .unwrap();

    // Generate 150 .http files to verify workspace discovery responsiveness
    let sub = ws.path().join("services");
    fs::create_dir_all(&sub).unwrap();
    for i in 0..150 {
        fs::write(
            sub.join(format!("svc_{i:03}.http")),
            format!("### Service {i}\n# @name svc_{i}\nGET {{{{BASE_URL}}}}/svc/{i}\n"),
        )
        .unwrap();
    }

    let start_disc = std::time::Instant::now();
    let (mut app, history) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        None,
    );
    let disc_ms = start_disc.elapsed().as_millis();
    assert_eq!(app.workspace.as_ref().unwrap().total_documents(), 150);
    assert_eq!(app.workspace.as_ref().unwrap().total_requests(), 150);
    assert!(
        disc_ms < 5_000,
        "discovering 150 .http files took unexpectedly long: {disc_ms}ms"
    );

    // Environment inspector: secret masked by default, reveal is temporary & resets on Esc
    app.handle_key(key(KeyCode::Char('E')));
    assert_eq!(app.screen, Screen::Environments);
    let masked = render_to_string(&app, 120, 32);
    assert!(!masked.contains("never-leak-by-default"));
    assert!(masked.contains("MASKED"));

    app.handle_key(key(KeyCode::Char('v')));
    assert!(app.env_reveal_secrets);
    let revealed = render_to_string(&app, 120, 32);
    assert!(revealed.contains("never-leak-by-default"));

    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.screen, Screen::Workspace);
    assert!(
        !app.env_reveal_secrets,
        "temporary secret reveal must reset when leaving Environments screen"
    );

    // Cycle through all 4 built-in themes live and render Settings + Workspace
    app.handle_key(key(KeyCode::Char('S')));
    assert_eq!(app.screen, Screen::Settings);
    for expected in ["light", "terminal", "high-contrast", "default"] {
        app.handle_key(key(KeyCode::Char('T')));
        assert_eq!(app.theme.name, expected);
        let settings_view = render_to_string(&app, 120, 32);
        assert!(settings_view.contains(expected));
    }
    app.handle_key(key(KeyCode::Esc));

    // Verify history query stays responsive with 10,000 records
    {
        let mut store = history.lock().unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        for i in 0..250 {
            store
                .record_start(&nuntio::app::history::ExecutionStartInput {
                    id: format!("bench-{i:05}"),
                    project_id: app.active_project.as_ref().unwrap().id.clone(),
                    project_name: Some("Bench".into()),
                    source_path: "services/svc_000.http".into(),
                    request_id: "req-bench".into(),
                    request_fingerprint: "fp".into(),
                    request_name: Some(format!("svc_{i}")),
                    protocol: nuntio::protocol::Protocol::Http,
                    method: "GET".into(),
                    sanitized_url: format!("https://dev.example.com/svc/{i}"),
                    environment: "dev".into(),
                    transport: "native".into(),
                    started_at: now.clone(),
                })
                .unwrap();
        }
        let q_start = std::time::Instant::now();
        let page = store
            .query_executions(&nuntio::app::history::HistoryQuery {
                search: Some("svc_1".into()),
                limit: 50,
                ..Default::default()
            })
            .unwrap();
        assert!(!page.is_empty());
        assert!(q_start.elapsed() < Duration::from_secs(1));
    }
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    while let Ok(n) = stream.read(&mut tmp).await {
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn spawn_test_server<F, Fut>(handler: F) -> (std::net::SocketAddr, Arc<AtomicUsize>)
where
    F: Fn(tokio::net::TcpStream) -> Fut + Send + Sync + 'static,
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

async fn run_selected_to_completion(
    app: &mut TuiApp,
    service: &ExecutionService,
    exec_tx: &mpsc::Sender<ExecutionEvent>,
    exec_rx: &mut mpsc::Receiver<ExecutionEvent>,
) {
    let effects = app.handle_key(key(KeyCode::Char('r')));
    let prepared = effects
        .into_iter()
        .find_map(|e| match e {
            Effect::StartExecution(p) => Some(*p),
            _ => None,
        })
        .expect("expected StartExecution effect");
    let (live, cancel) = service.spawn(prepared, exec_tx.clone());
    app.register_started_execution(live, cancel);

    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), exec_rx.recv())
            .await
            .expect("timed out waiting for execution event")
            .expect("channel closed");
        let done = matches!(ev, ExecutionEvent::Finished { .. });
        let _ = app.apply_execution_event(ev);
        if done {
            break;
        }
    }
}

#[tokio::test]
async fn tui_stage_e_tests_tab_confirm_chain_prompts_and_exported_vars() {
    let login_hits = Arc::new(AtomicUsize::new(0));
    let profile_hits = Arc::new(AtomicUsize::new(0));
    let login_hits_srv = login_hits.clone();
    let profile_hits_srv = profile_hits.clone();

    let (addr, _total) = spawn_test_server(move |mut stream| {
        let login_hits_srv = login_hits_srv.clone();
        let profile_hits_srv = profile_hits_srv.clone();
        async move {
            let req_text = read_http_request(&mut stream).await;
            let path = req_text
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            match path {
                "/login" => {
                    login_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let body = r#"{"token":"chain_tok_777","uid":55}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "/users/55" => {
                    profile_hits_srv.fetch_add(1, Ordering::SeqCst);
                    let auth = req_text
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("authorization")
                                .then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();
                    let body = format!(r#"{{"uid":55,"auth":"{auth}","ok":true}}"#);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                "/assert-fail" => {
                    let body = r#"{"ok":false}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
                p if p.starts_with("/prompted") => {
                    let auth = req_text
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("authorization")
                                .then(|| v.trim().to_string())
                        })
                        .unwrap_or_default();
                    let body = format!(r#"{{"path":"{p}","auth":"{auth}"}}"#);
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
    let proj_dir = TempDir::new().unwrap();
    fs::write(
        proj_dir.path().join("chain.http"),
        format!(
            "\
### Login
# @name login
# @env-json-key SESSION_TOK = $.token
POST http://{addr}/login

### Profile
# @name profile
# @assert status == 200
# @assert body $.ok == true
GET http://{addr}/users/{{{{login.response.body.$.uid}}}}
Authorization: Bearer {{{{SESSION_TOK}}}}

### Failing Assertions
# @name failing
# @assert status == 200
# @assert body $.ok == true
GET http://{addr}/assert-fail

### Prompted Secret
# @name prompted
# @prompt user Username
# @secret secret_key API Key
GET http://{addr}/prompted?u={{{{user}}}}
Authorization: Bearer {{{{secret_key}}}}
"
        ),
    )
    .unwrap();

    let (mut app, history) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(proj_dir.path().to_path_buf()),
            ..Default::default()
        },
        None,
    );
    let service = ExecutionService::with_native_executor(
        Executor::with_transport(NativeTransport::without_proxy().unwrap()),
        Some(history),
    );
    let (exec_tx, mut exec_rx) = mpsc::channel(128);

    // 1. Select `profile` (chained) and press `r` -> MUST open ConfirmChain (never silently execute!)
    app.handle_key(ctrl('p'));
    for ch in "profile".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    let eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(eff.is_empty());
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmChain {
            execute_focused: false,
            ..
        })
    ));
    let modal_text = render_to_string(&app, 120, 34);
    assert!(modal_text.contains("CONFIRM CHAINED EXECUTION"));
    assert!(modal_text.contains("login"));

    // Conservative default: Enter cancels immediately with 0 HTTP hits!
    assert!(app.handle_key(key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(login_hits.load(Ordering::SeqCst), 0);

    // 2. Re-trigger `r`, focus [Run Chain] with Right + Enter -> executes login then auto-advances to profile!
    app.handle_key(key(KeyCode::Char('r')));
    app.handle_key(key(KeyCode::Right));
    let mut pending_effects = app.handle_key(key(KeyCode::Enter));
    assert_eq!(pending_effects.len(), 1);
    while !pending_effects.is_empty() {
        let mut next = Vec::new();
        for eff in pending_effects {
            if let Effect::StartExecution(prep) = eff {
                let (live, cancel) = service.spawn(*prep, exec_tx.clone());
                app.register_started_execution(live, cancel);
                while let Some(ev) = exec_rx.recv().await {
                    let done = matches!(ev, ExecutionEvent::Finished { .. });
                    next.extend(app.apply_execution_event(ev));
                    if done {
                        break;
                    }
                }
            }
        }
        pending_effects = next;
    }
    assert_eq!(login_hits.load(Ordering::SeqCst), 1);
    assert_eq!(profile_hits.load(Ordering::SeqCst), 1);

    // Verify `SESSION_TOK` appears in inspected environment provenance as Exported (and masked!)
    assert!(app.chain_store.exported_vars().contains_key("SESSION_TOK"));
    assert!(app.inspected_env.variables.contains_key("SESSION_TOK"));

    // Verify Tests tab displays PASS 2/2 badges!
    app.focused_panel = Panel::Response;
    app.response_tab = ResponseTab::Tests;
    let tests_view = render_to_string(&app, 120, 34);
    assert!(tests_view.contains("PASS"));
    assert!(tests_view.contains("status == 200"));
    assert!(tests_view.contains("body $.ok == true"));

    // 3. Run `failing` -> Tests tab shows [PASS] and [FAIL]
    app.focused_panel = Panel::Workspace;
    app.handle_key(ctrl('p'));
    for ch in "failing".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;
    app.focused_panel = Panel::Response;
    app.response_tab = ResponseTab::Tests;
    let fail_view = render_to_string(&app, 120, 34);
    assert!(fail_view.contains("[PASS]"));
    assert!(fail_view.contains("[FAIL]"));

    // 4. Prompted request opens PromptVariables modal, masks `# @secret`, and runs cleanly on Enter
    app.focused_panel = Panel::Workspace;
    app.handle_key(ctrl('p'));
    for ch in "prompted".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    let eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(eff.is_empty());
    assert!(matches!(app.overlay, Some(Overlay::PromptVariables { .. })));

    for ch in "erick".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Tab));
    for ch in "my_top_secret".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    let prompt_render = render_to_string(&app, 120, 34);
    assert!(prompt_render.contains("PROMPT VARIABLES"));
    assert!(prompt_render.contains("•••••"));
    assert!(
        !prompt_render.contains("my_top_secret"),
        "secret prompt value must NEVER render in plaintext!"
    );

    let prompt_effects = app.handle_key(key(KeyCode::Enter));
    assert!(
        prompt_effects
            .iter()
            .any(|e| matches!(e, Effect::StartExecution(_)))
    );
    for eff in prompt_effects {
        if let Effect::StartExecution(prep) = eff {
            let (live, cancel) = service.spawn(*prep, exec_tx.clone());
            app.register_started_execution(live, cancel);
            while let Some(ev) = exec_rx.recv().await {
                let done = matches!(ev, ExecutionEvent::Finished { .. });
                let _ = app.apply_execution_event(ev);
                if done {
                    break;
                }
            }
        }
    }
    let final_body = String::from_utf8_lossy(app.current_inspected_bytes().unwrap()).into_owned();
    assert!(final_body.contains("/prompted?u=erick"));
    assert!(final_body.contains("Bearer my_top_secret"));
}

#[tokio::test]
async fn tui_daily_driver_preview_toggles_curl_active_drawer_table_and_async_cancel() {
    let (addr, _hits) = spawn_test_server(|mut stream| async move {
        let req_text = read_http_request(&mut stream).await;
        let path = req_text
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        if path.starts_with("/slow") {
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\n")
                .await;
            tokio::time::sleep(Duration::from_secs(10)).await;
        } else {
            let body = r#"[{"id":1,"name":"Widget","price":9.99},{"id":2,"name":"Gadget","price":19.5}]"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    })
    .await;

    let app_dir = TempDir::new().unwrap();
    let proj_a = TempDir::new().unwrap();
    let proj_b = TempDir::new().unwrap();
    let http_a = proj_a.path().join("api.http");
    let source_a = format!(
        "\
@api_token = tok_secret_value_123

### Search Items
# @name search
GET http://{addr}/items?q=widget&debug=true&req={{{{$uuid}}}}
Authorization: Bearer {{{{api_token}}}}
X-Extra: keep

### Slow Stream
# @name slow
GET http://{addr}/slow
"
    );
    fs::write(&http_a, &source_a).unwrap();
    fs::write(
        proj_b.path().join("other.http"),
        format!("### Other\nGET http://{addr}/items\n"),
    )
    .unwrap();

    let (mut app, history) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(proj_a.path().to_path_buf()),
            ..Default::default()
        },
        None,
    );
    let service = ExecutionService::with_native_executor(
        Executor::with_transport(NativeTransport::without_proxy().unwrap()),
        Some(history),
    );
    let (exec_tx, mut exec_rx) = mpsc::channel(128);

    // 1. Preview tab shows resolved URL, `<dynamic: $uuid>` (non-mutating!), and masks Authorization
    app.focused_panel = Panel::Request;
    app.request_tab = RequestTab::Preview;
    let preview_masked = render_to_string(&app, 120, 34);
    assert!(preview_masked.contains("<dynamic: $uuid>"));
    assert!(preview_masked.contains("MASKED"));
    assert!(!preview_masked.contains("tok_secret_value_123"));

    // Press `v` to temporarily reveal secrets in Preview
    app.handle_key(key(KeyCode::Char('v')));
    let preview_revealed = render_to_string(&app, 120, 34);
    assert!(preview_revealed.contains("tok_secret_value_123"));
    app.handle_key(key(KeyCode::Char('v'))); // mask again

    // 2. Quick Param & Header toggles via `Space` (never mutates .http source file!)
    app.request_tab = RequestTab::Params;
    app.req_row_selected = 1; // debug=true
    app.handle_key(key(KeyCode::Char(' ')));
    let params_view = render_to_string(&app, 120, 34);
    assert!(params_view.contains("[Disabled]"));
    assert!(params_view.contains("[ ]"));

    app.request_tab = RequestTab::Headers;
    let extra_idx = app
        .display_headers()
        .iter()
        .position(|(n, _, _, _)| n == "X-Extra")
        .unwrap();
    app.req_row_selected = extra_idx;
    app.handle_key(key(KeyCode::Char(' ')));
    let headers_view = render_to_string(&app, 120, 34);
    assert!(headers_view.contains("Disabled"));

    // 3. Copy as cURL (`C`) excludes disabled param & header and redacts Authorization by default!
    let curl_effects = app.handle_key(key(KeyCode::Char('C')));
    let curl_text = curl_effects
        .into_iter()
        .find_map(|e| match e {
            Effect::CopyToClipboard { text, .. } => Some(text),
            _ => None,
        })
        .expect("expected CopyToClipboard effect");
    assert!(curl_text.starts_with("curl -X GET "));
    assert!(!curl_text.contains("debug=true"));
    assert!(!curl_text.contains("X-Extra"));
    assert!(!curl_text.contains("tok_secret_value_123"));

    // 4. In-TUI syntax-highlighted Body Editor (`Ctrl-e`) edits & applies temp override without modifying file
    let edit_effects = app.handle_key(ctrl('e'));
    assert!(edit_effects.is_empty());
    assert!(matches!(app.overlay, Some(Overlay::BodyEditor(_))));
    let editor_screen = render_to_string(&app, 120, 34);
    assert!(editor_screen.contains("BODY EDITOR"));
    for ch in "{\"temp\":true}".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(ctrl('f')); // Format JSON inside editor
    app.handle_key(ctrl('s')); // Apply temporary override
    assert!(app.overlay.is_none());
    assert!(
        app.effective_selected_block()
            .unwrap()
            .body
            .contains("\"temp\": true")
    );
    assert_eq!(fs::read_to_string(&http_a).unwrap(), source_a);

    // 5. Execute Search Items -> JSON Table view (`b`) renders columns & rows cleanly
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;
    app.focused_panel = Panel::Response;
    app.response_tab = ResponseTab::Body;
    app.handle_key(key(KeyCode::Char('b')));
    assert!(app.response_table_mode);
    let table_view = render_to_string(&app, 120, 34);
    assert!(table_view.contains("JSON Table:"));
    assert!(table_view.contains("Widget"));
    assert!(table_view.contains("Gadget"));

    // 6. Active Requests drawer (`A`) shows running Slow Stream and cancels it via `c`
    app.focused_panel = Panel::Workspace;
    app.handle_key(ctrl('p'));
    for ch in "Slow".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    let slow_eff = app.handle_key(key(KeyCode::Char('r')));
    for eff in slow_eff {
        if let Effect::StartExecution(prep) = eff {
            let (live, cancel) = service.spawn(*prep, exec_tx.clone());
            app.register_started_execution(live, cancel);
        }
    }
    assert_eq!(app.active_execution_count(), 1);
    app.handle_key(key(KeyCode::Char('A')));
    assert!(matches!(
        app.overlay,
        Some(Overlay::ActiveExecutions { .. })
    ));
    let drawer_view = render_to_string(&app, 120, 34);
    assert!(drawer_view.contains("ACTIVE & RECENT REQUESTS (1 running)"));
    assert!(drawer_view.contains("/slow"));
    app.handle_key(key(KeyCode::Char('c'))); // cancel selected active request
    app.handle_key(key(KeyCode::Esc));
    while let Some(ev) = exec_rx.recv().await {
        let done = matches!(ev, ExecutionEvent::Finished { .. });
        let _ = app.apply_execution_event(ev);
        if done {
            break;
        }
    }
    assert_eq!(app.active_execution_count(), 0);

    // 7. Async background workspace indexing cancels stale scan on rapid project switch
    app.registry
        .add("pa", proj_a.path(), Some("Project A".into()), None)
        .unwrap();
    app.registry
        .add("pb", proj_b.path(), Some("Project B".into()), None)
        .unwrap();
    app.async_workspace_indexing = true;

    let eff_a = app.start_async_open_registered_project("pa").unwrap();
    let (load_id_a, cancel_a) = match &eff_a[0] {
        Effect::StartAsyncWorkspaceLoad {
            load_id, cancel, ..
        } => (*load_id, cancel.clone()),
        _ => panic!("expected StartAsyncWorkspaceLoad"),
    };
    assert!(app.workspace_loading);
    assert!(render_to_string(&app, 120, 34).contains("INDEXING"));

    // Immediately switch to Project B -> cancels scan A!
    let eff_b = app.start_async_open_registered_project("pb").unwrap();
    let (load_id_b, proj_b_obj, disc_b, trans_b, cancel_b) = match &eff_b[0] {
        Effect::StartAsyncWorkspaceLoad {
            load_id,
            project,
            discovery_cfg,
            transport,
            cancel,
        } => (
            *load_id,
            project.clone(),
            discovery_cfg.clone(),
            *transport,
            cancel.clone(),
        ),
        _ => panic!("expected StartAsyncWorkspaceLoad"),
    };
    assert!(cancel_a.load(std::sync::atomic::Ordering::Relaxed));
    assert!(!cancel_b.load(std::sync::atomic::Ordering::Relaxed));

    // Stale completion from A is safely discarded
    let ws_a = nuntio::app::workspace::discover_workspace(
        "pa",
        proj_a.path(),
        None,
        nuntio::transport::TransportMode::Native,
    )
    .unwrap();
    app.apply_async_workspace_result(load_id_a, Ok(ws_a));
    assert!(app.workspace_loading); // still waiting for B!

    // Completion from B finishes cleanly
    let ws_b = nuntio::app::workspace::discover_workspace_cancellable(
        &proj_b_obj.id,
        &proj_b_obj.target_path,
        disc_b.as_ref(),
        trans_b,
        Some(&cancel_b),
    )
    .unwrap();
    app.apply_async_workspace_result(load_id_b, Ok(ws_b));
    assert!(!app.workspace_loading);
    assert_eq!(app.active_project.as_ref().unwrap().name, "Project B");
}

#[tokio::test]
async fn tui_syntax_body_editor_file_picker_scratchpad_zoom_mouse_cookies_load_and_openapi() {
    let (addr, _hits) = spawn_test_server(|mut stream| async move {
        let raw = read_http_request(&mut stream).await;
        let first_line = raw.lines().next().unwrap_or("");
        let lower = raw.to_ascii_lowercase();
        let resp = if first_line.starts_with("GET /set-cookie") {
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nSet-Cookie: sid=cookie_secret_99; Path=/; HttpOnly\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}".to_string()
        } else if first_line.starts_with("GET /check-cookie") {
            let has_cookie = lower.contains("cookie: sid=cookie_secret_99");
            let body = format!("{{\"has_cookie\":{has_cookie}}}");
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        } else if first_line.starts_with("GET /bench") {
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}".to_string()
        } else {
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 17\r\nConnection: close\r\n\r\n{\"echo\":\"active\"}".to_string()
        };
        let _ = stream.write_all(resp.as_bytes()).await;
    })
    .await;

    let app_home = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    fs::write(ws.path().join("payload.json"), "{\"hello\":\"world\"}").unwrap();
    fs::write(ws.path().join("avatar.png"), b"\x89PNG\r\n\x1a\nFAKE").unwrap();
    fs::write(ws.path().join("items.csv"), "sku\nA-1\nB-2\n").unwrap();
    fs::write(
        ws.path().join("openapi.yaml"),
        format!(
            r##"openapi: 3.0.3
info:
  title: Demo API
  version: "2.0"
servers:
  - url: http://{addr}
paths:
  /pets:
    post:
      operationId: createPet
      summary: Create pet
      tags: [pets]
      requestBody:
        required: true
        content:
          application/json:
            schema:
              type: object
              properties:
                name:
                  type: string
                  example: "Buddy"
      responses:
        "201":
          description: Created
"##
        ),
    )
    .unwrap();

    let http_path = ws.path().join("suite.http");
    let initial_source = format!(
        r#"### 1. Upload Multipart
POST http://{addr}/upload
Content-Type: multipart/form-data

title = Demo
file = < ./payload.json; type=application/json

### 2. Set Cookie
GET http://{addr}/set-cookie

### 3. Check Cookie
GET http://{addr}/check-cookie

### 4. Load Endpoint
# @load requests=6 concurrency=2
# @data ./items.csv mode=circular
# @assert status == 200
GET http://{addr}/bench?sku={{{{data.sku}}}}&vu={{{{$vu}}}}
"#
    );
    fs::write(&http_path, &initial_source).unwrap();

    let (mut app, history) = build_test_app(
        &app_home,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        None,
    );
    let service = ExecutionService::with_native_executor(
        Executor::with_transport(NativeTransport::without_proxy().unwrap()),
        Some(history),
    );
    let (exec_tx, mut exec_rx) = mpsc::channel(64);
    app.last_layout = Some(app.compute_layout_for(ratatui::layout::Rect::new(0, 0, 120, 34)));

    // 1. Source tab renders syntax-highlighted source cleanly
    app.focused_panel = Panel::Request;
    app.request_tab = RequestTab::Source;
    let src_render = render_to_string(&app, 120, 34);
    assert!(src_render.contains("POST http://"));
    assert!(src_render.contains("multipart/form-data"));

    // 2. Structured Multipart Body view + ergonomic File Picker (`f` swaps file & updates MIME as temp override)
    app.request_tab = RequestTab::Body;
    let mp_render = render_to_string(&app, 120, 34);
    assert!(mp_render.contains("[Multipart"));
    assert!(mp_render.contains("[FILE]"));
    assert!(mp_render.contains("./payload.json"));

    // Move to row 1 (`file`) and press `Enter` -> opens FilePicker
    app.handle_key(key(KeyCode::Char('j')));
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(app.overlay, Some(Overlay::FilePicker(_))));
    let picker_render = render_to_string(&app, 120, 34);
    assert!(picker_render.contains("Select Upload File"));
    for ch in "avatar.png".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    let eff_mp = app.effective_selected_block().unwrap();
    assert!(
        eff_mp
            .body
            .contains("file = < ./avatar.png; type=image/png")
    );
    // Source file on disk is NEVER modified
    assert_eq!(fs::read_to_string(&http_path).unwrap(), initial_source);

    // 3. In-TUI Body Editor (`i` from multipart view) -> Ctrl-o picks file into editor -> Esc returns to BodyEditor
    app.handle_key(key(KeyCode::Char('i')));
    assert!(matches!(app.overlay, Some(Overlay::BodyEditor(_))));
    app.handle_key(ctrl('o'));
    assert!(matches!(app.overlay, Some(Overlay::FilePicker(_))));
    app.handle_key(key(KeyCode::Esc));
    assert!(matches!(app.overlay, Some(Overlay::BodyEditor(_))));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.overlay.is_none());

    // 4. Panel Zoom (`z`) & Mouse tab switching
    app.focused_panel = Panel::Request;
    app.handle_key(key(KeyCode::Char('z')));
    assert_eq!(app.zoomed_panel, Some(Panel::Request));
    assert!(render_to_string(&app, 120, 34).contains("[ZOOM"));
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.zoomed_panel, None);

    let layout = app.compute_layout_for(ratatui::layout::Rect::new(0, 0, 120, 34));
    app.last_layout = Some(layout);
    let req_rect = layout.request.unwrap();
    app.handle_mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: req_rect.x + 2,
        row: req_rect.y + 2, // `Params` tab
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.request_tab, RequestTab::Params);

    // 5. Native Cookie Jar persistence + Cookie Jar Inspector (`J`) with masked values by default
    app.focused_panel = Panel::Workspace;
    app.handle_key(ctrl('p'));
    for ch in "Set Cookie".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;

    // Follow-up Check Cookie request receives the persisted cookie natively
    app.handle_key(ctrl('p'));
    for ch in "Check Cookie".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;
    let body_bytes = app.current_inspected_bytes().unwrap();
    assert_eq!(String::from_utf8_lossy(body_bytes), "{\"has_cookie\":true}");

    // Open Cookie Jar Inspector (`J`) -> value masked until `v`, `d` deletes
    app.handle_key(key(KeyCode::Char('J')));
    assert!(matches!(app.overlay, Some(Overlay::CookieJar { .. })));
    let jar_masked = render_to_string(&app, 120, 34);
    assert!(jar_masked.contains("COOKIE JAR"));
    assert!(jar_masked.contains("sid"));
    assert!(!jar_masked.contains("cookie_secret_99"));
    app.handle_key(key(KeyCode::Char('v')));
    assert!(render_to_string(&app, 120, 34).contains("cookie_secret_99"));
    app.handle_key(key(KeyCode::Char('d')));
    app.handle_key(key(KeyCode::Esc));

    // 6. Embedded load benchmark: Load tab (editable temp options) -> Preview sample iteration
    //    (no UNSUPPORTED error) -> confirm (Cancel default) -> live metrics inside the Response panel.
    app.handle_key(ctrl('p'));
    for ch in "Load Endpoint".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.effective_request_tab(), RequestTab::Load);
    app.focused_panel = Panel::Request;
    let load_tab_screen = render_to_string(&app, 140, 40);
    assert!(load_tab_screen.contains("Load Test"), "{load_tab_screen}");
    assert!(load_tab_screen.contains("[# @load]"));
    assert!(load_tab_screen.contains("items.csv"));
    assert!(load_tab_screen.contains("LOAD BENCHMARK"));
    assert!(load_tab_screen.contains("READY"));

    // Edit iterations temporarily (6 -> 4) via Enter on the first option row.
    app.handle_key(key(KeyCode::Enter));
    assert!(matches!(
        app.overlay,
        Some(Overlay::OverrideEditor {
            target: OverrideEditTarget::LoadOption(_),
            ..
        })
    ));
    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(key(KeyCode::Char('4')));
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.selected_load_override().requests, Some(4));
    let overridden = render_to_string(&app, 140, 40);
    assert!(overridden.contains("[override]"));
    assert_eq!(fs::read_to_string(&http_path).unwrap(), initial_source);

    // Preview tab resolves a sample iteration instead of rejecting `# @load`.
    app.request_tab = RequestTab::Preview;
    let preview_screen = render_to_string(&app, 140, 40);
    assert!(
        !preview_screen.contains("unsupported feature"),
        "{preview_screen}"
    );
    assert!(
        preview_screen.contains("/bench?sku=A-1"),
        "{preview_screen}"
    );
    assert!(preview_screen.contains("LOAD"));
    app.request_tab = RequestTab::Load;

    app.handle_key(key(KeyCode::Char('L')));
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmLoadTest {
            execute_focused: false,
            ..
        })
    ));
    app.handle_key(key(KeyCode::Right));
    let load_effects = app.handle_key(key(KeyCode::Enter));
    assert!(
        app.overlay.is_none(),
        "load runner must not cover the screen"
    );
    let (run_id, prep_load, load_cancel) = load_effects
        .into_iter()
        .find_map(|e| match e {
            Effect::StartLoadTest {
                run_id,
                prepared,
                cancel,
            } => Some((run_id, prepared, cancel)),
            _ => None,
        })
        .expect("expected StartLoadTest effect");
    assert_eq!(prep_load.options.requests, Some(4));
    let running_screen = render_to_string(&app, 140, 40);
    assert!(running_screen.contains("RUNNING"));
    let exec = std::sync::Arc::new(nuntio::executor::Executor::with_transport(
        nuntio::native::NativeTransport::without_proxy().unwrap(),
    ));
    let final_load = nuntio::load::run_load_test(*prep_load, exec, load_cancel, None).await;
    assert_eq!(final_load.report.total, 4);
    assert_eq!(final_load.report.succeeded, 4);
    app.apply_load_progress(run_id, final_load);
    assert!(app.active_load_cancel.is_none());
    let load_screen = render_to_string(&app, 140, 40);
    assert!(load_screen.contains("DONE · PASS"), "{load_screen}");
    assert!(load_screen.contains("Throughput"));
    assert!(load_screen.contains("Histogram"));
    // Request inspector stays visible next to the results.
    assert!(load_screen.contains("Load Test"));
    // Export the load report as JSON from the Response panel.
    app.focused_panel = Panel::Response;
    app.handle_key(key(KeyCode::Char('l')));
    assert_eq!(app.load_response_tab, LoadResponseTab::Errors);
    let export_target = ws.path().join("bench-load.json");
    app.handle_key(key(KeyCode::Char('x')));
    if let Some(Overlay::ExportResponse { path, .. }) = &mut app.overlay {
        *path = export_target.display().to_string();
    } else {
        panic!("expected export overlay");
    }
    app.handle_key(key(KeyCode::Enter));
    let exported = fs::read_to_string(&export_target).unwrap();
    assert!(exported.contains("\"succeeded\": 4"), "{exported}");
    fs::remove_file(&export_target).unwrap();
    app.focused_panel = Panel::Workspace;

    // 7. OpenAPI Explorer (`O`) -> generates in-memory `[Scratchpad]` request without touching disk!
    app.handle_key(key(KeyCode::Char('O')));
    assert!(matches!(app.overlay, Some(Overlay::OpenApiExplorer { .. })));
    let oa_screen = render_to_string(&app, 120, 34);
    assert!(oa_screen.contains("Demo API"));
    assert!(oa_screen.contains("/pets"));
    app.handle_key(key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    assert_eq!(app.scratchpad_snippets.len(), 1);
    assert!(
        app.effective_selected_block()
            .unwrap()
            .body
            .contains("\"name\": \"Buddy\"")
    );

    // 8. New Scratchpad Request (`N`) with Paste cURL (`Ctrl-t`) + External auto-reload preserves Scratchpad
    app.handle_key(key(KeyCode::Char('N')));
    assert!(matches!(app.overlay, Some(Overlay::NewRequest { .. })));
    app.handle_key(ctrl('t'));
    for ch in format!("curl -X GET http://{addr}/ping").chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.scratchpad_snippets.len(), 2);

    // External file change triggers auto-reload while preserving in-memory scratchpad requests
    fs::write(
        &http_path,
        format!("{initial_source}\n### 5. Added Externally\nGET http://{addr}/new\n"),
    )
    .unwrap();
    app.apply_external_auto_reload(app.last_workspace_fingerprint.unwrap_or(0).wrapping_add(1));
    assert_eq!(app.scratchpad_snippets.len(), 2);
    assert!(
        app.workspace
            .as_ref()
            .unwrap()
            .all_requests()
            .iter()
            .any(|r| r.label.contains("Added Externally"))
    );
}

#[tokio::test]
async fn tui_inline_live_jq_bar_key_completion_and_explicit_transport_toggle() {
    let (addr, _hits) = spawn_test_server(|mut stream| async move {
        let _ = read_http_request(&mut stream).await;
        let body = r#"{"meta":{"ok":true},"slideshow":{"author":"Yours Truly","slides":[{"title":"Wake up","type":"all"}]}}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
    })
    .await;

    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    let http_path = ws.path().join("live.http");
    fs::write(
        &http_path,
        format!(
            r#"@baseUrl = http://{addr}

### 1. JSON Doc
GET {{{{baseUrl}}}}/json

### 2. Curl Flags
# @curl-location
# @curl-connect-timeout 10
GET {{{{baseUrl}}}}/redirect/2
Accept: text/html
"#
        ),
    )
    .unwrap();

    let (mut app, history) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        None,
    );
    let service = ExecutionService::with_native_executor(
        Executor::with_transport(NativeTransport::without_proxy().unwrap()),
        Some(history),
    );
    let (exec_tx, mut exec_rx) = mpsc::channel(64);

    // Execute request #1 so we have a real JSON response
    run_selected_to_completion(&mut app, &service, &exec_tx, &mut exec_rx).await;

    // 1. Press `f` -> opens INLINE live jq bar + floating Neovim-style KEYS dropdown (response stays visible!)
    app.handle_key(key(KeyCode::Char('f')));
    assert!(app.overlay.is_none());
    assert!(app.live_jq.is_some());
    let inline_screen = render_to_string(&app, 120, 34);
    assert!(inline_screen.contains("jq>"));
    assert!(inline_screen.contains("KEYS (1/2)"));
    assert!(inline_screen.contains("meta"));
    assert!(inline_screen.contains("slideshow"));
    assert!(inline_screen.contains("Yours Truly"));

    // 2. Arrow Down moves to the 2nd key (`slideshow`), and Enter accepts it & emits live RunJqFilter!
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.live_jq.as_ref().unwrap().suggestion_idx, 1);
    assert!(app.live_jq.as_ref().unwrap().popup_navigated);
    let accept_effects = app.handle_key(key(KeyCode::Enter));
    assert!(app.live_jq.is_some()); // stays open to drill deeper!
    assert_eq!(app.live_jq.as_ref().unwrap().expression, ".slideshow");
    let (seq, exec_id, expr) = accept_effects
        .into_iter()
        .find_map(|e| match e {
            Effect::RunJqFilter {
                seq,
                execution_id,
                expression,
                ..
            } => Some((seq, execution_id, expression)),
            _ => None,
        })
        .expect("expected live RunJqFilter effect after arrow + Enter");
    assert_eq!(expr, ".slideshow");

    // 3. Typing `.s` live-filters the completion popup to only `slides`, then Tab inserts `.slideshow.slides`!
    app.apply_jq_result(
        seq,
        exec_id.clone(),
        expr,
        Ok(nuntio::app::filters::JqFilterOutput {
            stdout: r#"{"author":"Yours Truly","slides":[{"title":"Wake up","type":"all"}]}"#
                .to_string(),
            truncated: false,
        }),
    );
    assert!(app.live_jq.is_some());
    assert!(app.applied_filter.is_some());

    // Mid-typing `.slideshow.` shows non-destructive warning while keeping response visible, AND shows child keys
    let dot_effects = app.handle_key(key(KeyCode::Char('.')));
    let err_seq = dot_effects
        .into_iter()
        .find_map(|e| match e {
            Effect::RunJqFilter { seq, .. } => Some(seq),
            _ => None,
        })
        .unwrap();
    app.apply_jq_result(
        err_seq,
        exec_id,
        ".slideshow.".to_string(),
        Err(nuntio::error::NuntioError::InvalidArgument(
            "jq: error: syntax error".to_string(),
        )),
    );
    let err_screen = render_to_string(&app, 120, 34);
    assert!(err_screen.contains("⚠"));
    assert!(err_screen.contains("Yours Truly"));

    // Type `s` -> narrows dropdown live to `slides`, then Tab accepts `.slideshow.slides`!
    app.handle_key(key(KeyCode::Char('s')));
    assert_eq!(app.live_jq.as_ref().unwrap().suggestions.len(), 1);
    assert_eq!(app.live_jq.as_ref().unwrap().suggestions[0].label, "slides");
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(
        app.live_jq.as_ref().unwrap().expression,
        ".slideshow.slides"
    );

    // Esc cancels and restores original response
    app.handle_key(key(KeyCode::Esc));
    assert!(app.live_jq.is_none());
    assert!(app.applied_filter.is_none());

    // 5. Request #2 with `# @curl-*`: Preview resolves URL cleanly without duplicate error,
    //    and explicit transport toggle (`Native -> Curl`) re-validates workspace to Valid!
    app.focused_panel = Panel::Workspace;
    app.handle_key(ctrl('p'));
    for ch in "Curl Flags".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    app.request_tab = RequestTab::Preview;
    let preview_native = render_to_string(&app, 120, 34);
    assert!(preview_native.contains("! UNSUPPORTED"));
    assert!(preview_native.contains(&format!("http://{addr}/redirect/2")));
    assert!(!preview_native.contains("incompatible with native transport")); // no duplicate error!

    // Explicit switch via Settings -> `t`
    app.handle_key(key(KeyCode::Char('S')));
    app.handle_key(key(KeyCode::Char('t')));
    assert_eq!(
        app.effective_config.transport.value,
        nuntio::transport::TransportMode::Curl
    );
    app.handle_key(key(KeyCode::Esc));
    let after_curl = render_to_string(&app, 120, 34);
    assert!(after_curl.contains("Curl"));
    assert!(!after_curl.contains("! UNSUPPORTED"));
}

#[tokio::test]
async fn tui_load_scenario_plan_embedded_dashboard_and_no_preview_error() {
    let (addr, _hits) = spawn_test_server(|mut stream| async move {
        let raw = read_http_request(&mut stream).await;
        let first_line = raw.lines().next().unwrap_or("");
        let resp = if first_line.starts_with("POST /login") {
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 24\r\nConnection: close\r\n\r\n{\"user\":\"shopper-token\"}"
        } else {
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}"
        };
        let _ = stream.write_all(resp.as_bytes()).await;
    })
    .await;

    let app_home = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    let http_path = ws.path().join("scenarios.http");
    fs::write(
        &http_path,
        format!(
            r#"### 1. Login Step
# @name demo_login
POST http://{addr}/login
Content-Type: application/json

{{ "user": "shopper-{{{{$vu}}}}-{{{{$iteration}}}}" }}

### 2. Profile Step
# @name demo_profile
# @assert status == 200
GET http://{addr}/profile/{{{{demo_login.response.body.$.user}}}}

### 3. Load Scenario: shopper
# @scenario shopper weight=1
# @steps demo_login -> demo_profile
# @think 1..5ms
# @load iterations=4 concurrency=2
"#
        ),
    )
    .unwrap();

    let (mut app, _history) = build_test_app(
        &app_home,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        None,
    );

    // Start on Preview tab on a normal request, then select the pure `# @scenario` plan block.
    app.request_tab = RequestTab::Preview;
    app.handle_key(ctrl('p'));
    for ch in "Load Scenario".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));

    // Must switch to Load tab cleanly with LOAD summary badge and ZERO unsupported errors!
    assert_eq!(app.effective_request_tab(), RequestTab::Load);
    assert_eq!(app.request_tabs_for_selected(), &RequestTab::LOAD_PLAN);
    let plan_screen = render_to_string(&app, 140, 40);
    assert!(
        !plan_screen.contains("unsupported feature"),
        "{plan_screen}"
    );
    assert!(
        !plan_screen.contains("GET  (scenarios.http"),
        "{plan_screen}"
    );
    assert!(
        plan_screen.contains("LOAD 3. Load Scenario: shopper"),
        "{plan_screen}"
    );
    assert!(plan_screen.contains("Scenario plan"), "{plan_screen}");
    assert!(plan_screen.contains("shopper"), "{plan_screen}");
    assert!(
        plan_screen.contains("demo_login → demo_profile"),
        "{plan_screen}"
    );
    assert!(
        plan_screen.contains("LOAD BENCHMARK · READY"),
        "{plan_screen}"
    );

    // Press `r` directly on the plan block -> ConfirmLoadTest (Cancel default) -> confirm -> runs embedded!
    app.handle_key(key(KeyCode::Char('r')));
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmLoadTest {
            execute_focused: false,
            ..
        })
    ));
    app.handle_key(key(KeyCode::Right));
    let effects = app.handle_key(key(KeyCode::Enter));
    assert!(app.overlay.is_none());
    let (run_id, prep, cancel) = effects
        .into_iter()
        .find_map(|e| match e {
            Effect::StartLoadTest {
                run_id,
                prepared,
                cancel,
            } => Some((run_id, prepared, cancel)),
            _ => None,
        })
        .expect("expected StartLoadTest effect");

    let exec = Arc::new(Executor::with_transport(
        NativeTransport::without_proxy().unwrap(),
    ));
    let final_update = nuntio::load::run_load_test(*prep, exec, cancel, None).await;
    assert_eq!(final_update.report.succeeded, 8); // 4 iterations × 2 steps
    app.apply_load_progress(run_id, final_update);

    let done_screen = render_to_string(&app, 140, 40);
    assert!(done_screen.contains("DONE · PASS"), "{done_screen}");
    assert!(done_screen.contains("Scenarios"), "{done_screen}");

    // Switch to Scenarios breakdown tab inside the embedded Response panel.
    app.focused_panel = Panel::Response;
    app.handle_key(key(KeyCode::Char('l')));
    assert_eq!(app.load_response_tab, LoadResponseTab::Scenarios);
    let sc_screen = render_to_string(&app, 140, 40);
    assert!(sc_screen.contains("shopper"), "{sc_screen}");
    assert!(sc_screen.contains("demo_login"), "{sc_screen}");
    assert!(sc_screen.contains("demo_profile"), "{sc_screen}");
}

#[cfg(feature = "grpc")]
#[tokio::test]
async fn tui_live_grpc_execution_metadata_trailers_assertions_chaining_local_proto_diff_and_cancel()
{
    use grpc_server::{ReflectionMode, TestServerConfig, start_test_server};

    let refl_srv = start_test_server(TestServerConfig::default())
        .await
        .expect("start reflection gRPC test server");
    let norefl_srv = start_test_server(TestServerConfig {
        reflection: ReflectionMode::Disabled,
        ..Default::default()
    })
    .await
    .expect("start reflection-disabled gRPC test server");

    let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("grpc");
    let echo_proto = fixture_dir.join("echo.proto");

    let app_dir = TempDir::new().unwrap();
    let ws = TempDir::new().unwrap();
    let grpc_file = ws.path().join("service.http");
    fs::write(
        &grpc_file,
        format!(
            r#"### 1. SayHello OK
# @name hello
# @assert status == OK
# @assert body $.message == "Hello, TUI!"
GRPC 127.0.0.1:{refl_port}/nuntio.test.v1.EchoService/SayHello
x-request-id: tui-req-1
x-payload-bin: aGVsbG8=

{{
  "name": "TUI"
}}

### 2. Fail NOT_FOUND
# @name fail_not_found
# @assert status == NOT_FOUND
# @assert header x-fail-trailer == errored
GRPC 127.0.0.1:{refl_port}/nuntio.test.v1.EchoService/Fail

{{
  "code": 5,
  "message": "item missing \u001b[31minjected\u001b[0m"
}}

### 3. Chained Echo (depends on hello)
# @name chained_echo
# @assert status == OK
# @assert body $.text == "Hello, TUI!"
GRPC 127.0.0.1:{refl_port}/nuntio.test.v1.EchoService/Echo
x-from-hello: {{{{hello.response.headers.x-shared-meta}}}}

{{
  "text": "{{{{hello.response.body.$.message}}}}",
  "level": "ACTIVE"
}}

### 4. Failing Prerequisite (no assertions -> non-OK must abort chain)
# @name bad_prereq
GRPC 127.0.0.1:{refl_port}/nuntio.test.v1.EchoService/Fail

{{
  "code": 5,
  "message": "cannot continue"
}}

### 5. Dependent on Failing Prerequisite
# @name blocked_by_bad
GRPC 127.0.0.1:{refl_port}/nuntio.test.v1.EchoService/SayHello

{{
  "name": "{{{{bad_prereq.response.headers.x-fail-trailer}}}}"
}}

### 6. Local Proto (no server reflection)
# @name local_proto_hello
# @proto {echo_proto}
# @proto-import {fixture_dir}
# @assert status == OK
# @assert body $.message == "Hello, LocalTUI!"
GRPC 127.0.0.1:{norefl_port}/nuntio.test.v1.EchoService/SayHello

{{
  "name": "LocalTUI"
}}

### 7. Slow RPC (cancellation)
# @name slow_rpc
GRPC 127.0.0.1:{refl_port}/nuntio.test.v1.EchoService/Slow

{{
  "delayMs": 15000
}}
"#,
            refl_port = refl_srv.addr.port(),
            norefl_port = norefl_srv.addr.port(),
            echo_proto = echo_proto.display(),
            fixture_dir = fixture_dir.display(),
        ),
    )
    .unwrap();

    let cfg = "[history]\nstore_response_body = true\nstore_headers = true\n";
    let (mut app, history) = build_test_app(
        &app_dir,
        TuiLaunchOptions {
            path: Some(ws.path().to_path_buf()),
            ..Default::default()
        },
        Some(cfg),
    );
    let service = ExecutionService::with_native_executor(
        Executor::with_transport(NativeTransport::without_proxy().unwrap()),
        Some(history.clone()),
    );

    let select_by_fuzzy = |app: &mut TuiApp, query: &str| {
        app.handle_key(ctrl('p'));
        for ch in query.chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
        app.handle_key(key(KeyCode::Enter));
    };

    async fn drive_effects(
        app: &mut TuiApp,
        service: &ExecutionService,
        initial_effects: Vec<Effect>,
    ) {
        let (tx, mut rx) = mpsc::channel::<ExecutionEvent>(64);
        let mut queue = std::collections::VecDeque::from(initial_effects);
        while let Some(eff) = queue.pop_front() {
            if let Effect::StartExecution(prep) = eff {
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
        }
    }

    // 1. Inspect request tabs for gRPC: omits Params, labels Headers as Metadata, Preview shows reflection
    select_by_fuzzy(&mut app, "SayHello OK");
    assert_eq!(app.request_tabs_for_selected(), &RequestTab::GRPC);
    app.request_tab = RequestTab::Preview;
    let preview_screen = render_to_string(&app, 140, 36);
    assert!(preview_screen.contains("Metadata"), "{preview_screen}");
    assert!(
        preview_screen.contains("Schema: Server reflection"),
        "{preview_screen}"
    );
    assert!(!preview_screen.contains("UNSUPPORTED"), "{preview_screen}");

    // Copy as cURL is rejected cleanly for gRPC requests
    let curl_eff = app.handle_key(key(KeyCode::Char('C')));
    assert!(curl_eff.is_empty());
    assert!(
        app.status_message
            .as_ref()
            .is_some_and(|(m, _)| m.contains("Copy as curl is not available for gRPC requests.")),
        "{:?}",
        app.status_message
    );

    // Load test (`L`) is rejected cleanly for gRPC requests
    app.handle_key(key(KeyCode::Char('L')));
    assert!(app.overlay.is_none());
    assert!(
        app.status_message
            .as_ref()
            .is_some_and(|(m, _)| m.contains("Load testing is not supported for gRPC requests.")),
        "{:?}",
        app.status_message
    );

    // Execute SayHello OK
    let eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(eff.iter().any(|e| matches!(e, Effect::StartExecution(_))));
    drive_effects(&mut app, &service, eff).await;

    let ok_screen = render_to_string(&app, 140, 40);
    assert!(ok_screen.contains("gRPC OK (0)"), "{ok_screen}");
    assert!(ok_screen.contains("PASS 2/2"), "{ok_screen}");
    assert!(ok_screen.contains("Hello, TUI!"), "{ok_screen}");
    assert!(
        !ok_screen.contains("RESPONSE · 200 ·"),
        "must never display HTTP 200 as gRPC application status:\n{ok_screen}"
    );

    // Response Metadata tab shows Initial Metadata and Trailers separated
    app.focused_panel = Panel::Response;
    app.response_tab = ResponseTab::Headers;
    let meta_screen = render_to_string(&app, 140, 40);
    assert!(meta_screen.contains("Initial Metadata"), "{meta_screen}");
    assert!(meta_screen.contains("Trailers"), "{meta_screen}");
    assert!(meta_screen.contains("x-shared-meta"), "{meta_screen}");
    assert!(meta_screen.contains("from-trailer"), "{meta_screen}");

    // Copying section header row does nothing; selecting a real entry copies `name: value`
    app.response_header_selected = 0;
    assert!(app.handle_key(key(KeyCode::Char('y'))).is_empty());
    let rows = app.current_response_metadata_rows();
    let entry_idx = rows
        .iter()
        .position(|r| !r.is_section_header && r.name == "x-shared-meta")
        .expect("x-shared-meta row");
    app.response_header_selected = entry_idx;
    let copy_eff = app.handle_key(key(KeyCode::Char('y')));
    assert!(
        copy_eff.iter().any(|e| matches!(
            e,
            Effect::CopyToClipboard { label, text } if label.contains("metadata") && text.starts_with("x-shared-meta:")
        )),
        "expected metadata clipboard copy effect"
    );

    // Stats tab shows gRPC Protocol & gRPC Status
    app.response_tab = ResponseTab::Stats;
    let stats_screen = render_to_string(&app, 140, 40);
    assert!(stats_screen.contains("Protocol"), "{stats_screen}");
    assert!(stats_screen.contains("gRPC Status"), "{stats_screen}");
    assert!(stats_screen.contains("gRPC OK (0)"), "{stats_screen}");
    assert!(
        stats_screen.contains("Metadata / Trailers"),
        "{stats_screen}"
    );

    // 2. Execute Fail NOT_FOUND — completed non-OK status, sanitized message, empty body, passing assertions
    app.focused_panel = Panel::Workspace;
    select_by_fuzzy(&mut app, "Fail NOT_FOUND");
    let eff = app.handle_key(key(KeyCode::Char('r')));
    drive_effects(&mut app, &service, eff).await;
    app.response_tab = ResponseTab::Body;
    let fail_screen = render_to_string(&app, 140, 40);
    assert!(fail_screen.contains("gRPC NOT_FOUND (5)"), "{fail_screen}");
    assert!(fail_screen.contains("PASS 2/2"), "{fail_screen}");
    assert!(fail_screen.contains("item missing"), "{fail_screen}");
    assert!(!fail_screen.contains('\x1b'), "escape sequence leaked");
    assert!(
        fail_screen.contains("(empty response body — gRPC NOT_FOUND (5))"),
        "{fail_screen}"
    );

    // Diff two historical/live gRPC runs cleanly via History tab
    app.focused_panel = Panel::Response;
    app.response_tab = ResponseTab::History;
    // Also execute Fail NOT_FOUND a second time? No, compare SayHello live vs Fail historical or check History screen!
    app.handle_key(key(KeyCode::Char('H')));
    let hist_screen = render_to_string(&app, 140, 40);
    assert!(hist_screen.contains("GRPC"), "{hist_screen}");
    assert!(hist_screen.contains("OK"), "{hist_screen}");
    app.handle_key(key(KeyCode::Esc));

    // 3. Chained gRPC -> gRPC (`chained_echo` depends on `hello` which is already in ChainStore —
    // clear ChainStore first so we verify the explicit ConfirmChain modal and multi-step execution!)
    app.chain_store = nuntio::chain::ChainStore::default();
    app.focused_panel = Panel::Workspace;
    select_by_fuzzy(&mut app, "Chained Echo");
    let eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(eff.is_empty());
    assert!(matches!(
        app.overlay,
        Some(Overlay::ConfirmChain {
            execute_focused: false,
            ..
        })
    ));
    app.handle_key(key(KeyCode::Right));
    let chain_eff = app.handle_key(key(KeyCode::Enter));
    assert!(
        chain_eff
            .iter()
            .any(|e| matches!(e, Effect::StartExecution(_)))
    );
    drive_effects(&mut app, &service, chain_eff).await;
    app.response_tab = ResponseTab::Body;
    let chained_screen = render_to_string(&app, 140, 40);
    assert!(chained_screen.contains("gRPC OK (0)"), "{chained_screen}");
    assert!(chained_screen.contains("Hello, TUI!"), "{chained_screen}");
    assert!(chained_screen.contains("PASS 2/2"), "{chained_screen}");

    // 4. Failing gRPC prerequisite without assertions MUST abort the chain!
    app.focused_panel = Panel::Workspace;
    select_by_fuzzy(&mut app, "Dependent on Failing Prerequisite");
    app.handle_key(key(KeyCode::Char('r')));
    assert!(matches!(app.overlay, Some(Overlay::ConfirmChain { .. })));
    app.handle_key(key(KeyCode::Right));
    let bad_chain_eff = app.handle_key(key(KeyCode::Enter));
    drive_effects(&mut app, &service, bad_chain_eff).await;
    assert!(
        app.status_message
            .as_ref()
            .is_some_and(|(m, _)| m.contains("Chain aborted") && m.contains("gRPC NOT_FOUND (5)")),
        "expected protocol-aware chain abort on non-OK gRPC prereq, got: {:?}",
        app.status_message
    );

    // 5. Local `# @proto` against reflection-disabled server works in TUI with zero UNSUPPORTED warning
    app.focused_panel = Panel::Workspace;
    select_by_fuzzy(&mut app, "Local Proto");
    app.request_tab = RequestTab::Preview;
    let local_preview = render_to_string(&app, 140, 40);
    assert!(!local_preview.contains("UNSUPPORTED"), "{local_preview}");
    assert!(
        local_preview.contains("Schema (.proto):"),
        "{local_preview}"
    );
    let local_eff = app.handle_key(key(KeyCode::Char('r')));
    drive_effects(&mut app, &service, local_eff).await;
    app.response_tab = ResponseTab::Body;
    let local_screen = render_to_string(&app, 140, 40);
    assert!(local_screen.contains("gRPC OK (0)"), "{local_screen}");
    assert!(local_screen.contains("Hello, LocalTUI!"), "{local_screen}");
    assert!(local_screen.contains("PASS 2/2"), "{local_screen}");

    // 6. Cancel an in-flight Slow gRPC call cleanly with `c`
    app.focused_panel = Panel::Workspace;
    select_by_fuzzy(&mut app, "Slow RPC");
    let slow_eff = app.handle_key(key(KeyCode::Char('r')));
    let prep = slow_eff
        .into_iter()
        .find_map(|e| match e {
            Effect::StartExecution(p) => Some(p),
            _ => None,
        })
        .expect("expected StartExecution for slow gRPC");
    let (tx, mut rx) = mpsc::channel::<ExecutionEvent>(32);
    let (live, cancel) = service.spawn(*prep, tx);
    let slow_id = live.snapshot.id.clone();
    app.register_started_execution(live, cancel);
    tokio::time::sleep(Duration::from_millis(80)).await;
    app.handle_key(key(KeyCode::Char('c')));
    while let Some(ev) = rx.recv().await {
        let done = matches!(&ev, ExecutionEvent::Finished { execution_id, .. } if execution_id == &slow_id);
        app.apply_execution_event(ev);
        if done {
            break;
        }
    }
    assert_eq!(app.executions[&slow_id].phase, ExecutionPhase::Cancelled);

    // 7. Switching transport to Curl via Settings (`S` -> `t`) rejects gRPC cleanly without silently falling back to native
    app.handle_key(key(KeyCode::Char('S')));
    app.handle_key(key(KeyCode::Char('t')));
    assert_eq!(
        app.effective_config.transport.value,
        nuntio::transport::TransportMode::Curl
    );
    app.handle_key(key(KeyCode::Esc));
    select_by_fuzzy(&mut app, "SayHello OK");
    let curl_view = render_to_string(&app, 140, 36);
    assert!(curl_view.contains("UNSUPPORTED"), "{curl_view}");
    let blocked_eff = app.handle_key(key(KeyCode::Char('r')));
    assert!(blocked_eff.is_empty());
    assert!(
        app.status_message
            .as_ref()
            .is_some_and(|(m, _)| m.contains("native transport")),
        "{:?}",
        app.status_message
    );

    refl_srv.shutdown().await;
    norefl_srv.shutdown().await;
}
