pub mod action;
pub mod app;
pub mod body_editor;
pub mod components;
pub mod composer;
pub mod diff;
pub mod file_picker;
pub mod glyphs;
pub mod json_view;
pub mod jump;
pub mod keybindings;
pub mod layout;
pub mod live_jq;
pub mod registry;
pub mod render;
mod request_presets;
pub mod switcher;
pub mod syntax;
pub mod tabs;
pub mod terminal;
pub mod theme;
pub mod views;
pub mod workbench;
pub mod workspace_admin;

use std::fs;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{Event as CrosstermEvent, KeyEventKind};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::app::AppContext;
use crate::app::editor::run_external_editor;
use crate::app::execution::{ExecutionEvent, ExecutionService};
use crate::app::filters::{JqFilterOptions, JqFilterOutput, copy_to_clipboard, run_jq_filter};
use crate::app::history::HistoryStore;
use crate::app::workspace::{
    WorkspaceIndex, compute_workspace_watch_fingerprint, discover_workspace_cancellable,
};
use crate::error::NuntioError;
use crate::executor::{CancelHandle, Executor};
use crate::load::{LoadProgressUpdate, run_load_test};
use crate::tui::action::Effect;
use crate::tui::app::{TuiApp, TuiLaunchOptions};
use crate::tui::render::render_app;
use crate::tui::terminal::{EventReaderHandle, TerminalGuard};

struct JqTaskResult {
    seq: u64,
    execution_id: String,
    expression: String,
    result: Result<JqFilterOutput, NuntioError>,
}

struct WorkspaceLoadResult {
    load_id: u64,
    result: Result<WorkspaceIndex, NuntioError>,
}

/// Launch the interactive standalone Nuntio TUI.
pub async fn run_tui(launch: TuiLaunchOptions) -> Result<(), NuntioError> {
    let ctx = AppContext::load_default()?;

    // Open shared SQLite history store with startup interrupted-execution recovery.
    // If persistent history fails (e.g. read-only filesystem), degrade safely to explicit memory-only mode.
    let (history, memory_only_reason) = if ctx.global_config.history.enabled {
        match HistoryStore::open(&ctx.paths) {
            Ok(mut store) => {
                let _ = store.recover_interrupted();
                (Some(Arc::new(Mutex::new(store))), None)
            }
            Err(e) => (None, Some(e.to_string())),
        }
    } else {
        (None, None)
    };

    let execution_service = ExecutionService::new(history.clone())?;
    let mut app = TuiApp::initialize(ctx, launch, history, memory_only_reason)?;
    app.async_workspace_indexing = true;

    let mouse_enabled = app.effective_config.mouse.value;
    let mut guard = TerminalGuard::enter(mouse_enabled)?;

    // Bounded channels ensure network bursts cannot grow unbounded UI queues
    let (term_tx, mut term_rx) = mpsc::channel::<CrosstermEvent>(128);
    let (exec_tx, mut exec_rx) = mpsc::channel::<ExecutionEvent>(256);
    let (jq_tx, mut jq_rx) = mpsc::channel::<JqTaskResult>(16);
    let (ws_tx, mut ws_rx) = mpsc::channel::<WorkspaceLoadResult>(8);
    let (watch_tx, mut watch_rx) = mpsc::channel::<(String, u64)>(4);
    let (load_tx, mut load_rx) = mpsc::channel::<(u64, LoadProgressUpdate)>(32);
    let (openapi_tx, mut openapi_rx) =
        mpsc::channel::<(String, Result<crate::openapi::OpenApiSpec, String>)>(4);

    let mut reader = Some(EventReaderHandle::spawn(term_tx.clone()));
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut watch_tick_counter: u8 = 0;
    let mut watch_in_flight = false;
    let mut active_jq_cancel: Option<CancelHandle> = None;

    let mut dirty = true;

    loop {
        if dirty {
            let area = guard
                .terminal_mut()
                .size()
                .map(|s| ratatui::layout::Rect::new(0, 0, s.width, s.height))
                .unwrap_or_default();
            app.last_layout = Some(app.compute_layout_for(area));
            guard
                .terminal_mut()
                .draw(|frame| render_app(frame, &app))
                .map_err(|e| NuntioError::Tui(format!("terminal draw failed: {e}")))?;
            dirty = false;
        }

        if app.should_quit {
            break;
        }

        let mut effects: Vec<Effect> = Vec::new();

        tokio::select! {
            Some(ev) = term_rx.recv() => {
                match ev {
                    CrosstermEvent::Key(key) if key.kind != KeyEventKind::Release => {
                        effects.extend(app.handle_key(key));
                        dirty = true;
                    }
                    CrosstermEvent::Mouse(mouse) => {
                        effects.extend(app.handle_mouse(mouse));
                        dirty = true;
                    }
                    CrosstermEvent::Resize(_, _) => {
                        dirty = true;
                    }
                    _ => {}
                }
            }
            Some(exec_ev) = exec_rx.recv() => {
                effects.extend(app.apply_execution_event(exec_ev));
                // Drain any immediately queued execution events to coalesce redraws cleanly
                while let Ok(more) = exec_rx.try_recv() {
                    effects.extend(app.apply_execution_event(more));
                }
                dirty = true;
            }
            Some(ws_res) = ws_rx.recv() => {
                effects.extend(app.apply_async_workspace_result(ws_res.load_id, ws_res.result));
                dirty = true;
            }
            Some(jq_res) = jq_rx.recv() => {
                app.apply_jq_result(
                    jq_res.seq,
                    jq_res.execution_id,
                    jq_res.expression,
                    jq_res.result,
                );
                dirty = true;
            }
            Some((proj_id, fp)) = watch_rx.recv() => {
                watch_in_flight = false;
                if app.auto_reload_enabled
                    && !app.workspace_loading
                    && app.active_project.as_ref().is_some_and(|p| p.id == proj_id)
                    && app.last_workspace_fingerprint != Some(fp)
                {
                    effects.extend(app.apply_external_auto_reload(fp));
                    dirty = true;
                }
            }
            Some((run_id, load_upd)) = load_rx.recv() => {
                app.apply_load_progress(run_id, load_upd);
                dirty = true;
            }
            Some((url, spec_res)) = openapi_rx.recv() => {
                app.apply_openapi_fetch_result(url, spec_res);
                dirty = true;
            }
            _ = tick.tick() => {
                if app.expire_quit_prompt() {
                    dirty = true;
                }
                // Only redraw on tick when active requests/streams or workspace indexing need live UI updates
                if app.active_execution_count() > 0 || app.workspace_loading || app.is_openapi_loading() {
                    dirty = true;
                }
                watch_tick_counter = watch_tick_counter.wrapping_add(1);
                if watch_tick_counter.is_multiple_of(4)
                    && app.auto_reload_enabled
                    && !app.workspace_loading
                    && !watch_in_flight
                    && app.overlay.is_none()
                    && let Some(proj) = app.active_project.clone()
                {
                    watch_in_flight = true;
                    let cfg = app.project_config.as_ref().map(|p| p.workspace.clone());
                    let tx = watch_tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let fp = compute_workspace_watch_fingerprint(
                            &proj.root_path,
                            &proj.target_path,
                            cfg.as_ref(),
                        );
                        let _ = tx.blocking_send((proj.id, fp));
                    });
                }
            }
        }

        for effect in effects {
            match effect {
                Effect::StartExecution(prepared) => {
                    let (live, cancel_handle) = execution_service.spawn(*prepared, exec_tx.clone());
                    app.register_started_execution(live, cancel_handle);
                    dirty = true;
                }
                Effect::StartLoadTest {
                    run_id,
                    prepared,
                    cancel,
                } => {
                    let tx = load_tx.clone();
                    tokio::spawn(async move {
                        let exec = match prepared.transport_mode {
                            crate::transport::TransportMode::Native => match Executor::new() {
                                Ok(e) => e,
                                Err(_) => return,
                            },
                            crate::transport::TransportMode::Curl => {
                                Executor::with_curl(crate::curl::CurlTransport::default())
                            }
                        };
                        let (inner_tx, mut inner_rx) = mpsc::channel::<LoadProgressUpdate>(16);
                        let forward_tx = tx.clone();
                        let fwd = tokio::spawn(async move {
                            while let Some(u) = inner_rx.recv().await {
                                if forward_tx.send((run_id, u)).await.is_err() {
                                    break;
                                }
                            }
                        });
                        let _ =
                            run_load_test(*prepared, Arc::new(exec), cancel, Some(inner_tx)).await;
                        let _ = fwd.await;
                    });
                }
                Effect::RunJqFilter {
                    seq,
                    execution_id,
                    expression,
                    input,
                    debounce_ms,
                } => {
                    // Cancel any previously debouncing or running jq process immediately
                    if let Some(prev) = active_jq_cancel.take() {
                        prev.cancel();
                    }
                    let (cancel_handle, mut cancel_rx) = CancelHandle::new();
                    active_jq_cancel = Some(cancel_handle);
                    let tx = jq_tx.clone();
                    tokio::spawn(async move {
                        if debounce_ms > 0 {
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(debounce_ms)) => {}
                                _ = cancel_rx.changed() => return,
                            }
                        }
                        if *cancel_rx.borrow() {
                            return;
                        }
                        let res = run_jq_filter(
                            &expression,
                            &input,
                            JqFilterOptions::default(),
                            cancel_rx,
                        )
                        .await;
                        if matches!(res, Err(NuntioError::Cancelled)) {
                            return;
                        }
                        let _ = tx
                            .send(JqTaskResult {
                                seq,
                                execution_id,
                                expression,
                                result: res,
                            })
                            .await;
                    });
                }
                Effect::OpenExternalEditor { file, line } => {
                    // Cleanly stop crossterm reader thread, leave raw/alt screen, launch editor,
                    // restore TUI, restart reader thread, and refresh modified files!
                    if let Some(r) = reader.take() {
                        r.stop();
                    }
                    let cfg_editor = app.effective_config.editor.value.clone();
                    let edit_res = guard
                        .suspend_for(|| run_external_editor(cfg_editor.as_deref(), &file, line))?;
                    reader = Some(EventReaderHandle::spawn(term_tx.clone()));
                    match edit_res {
                        Ok(()) => {
                            app.refresh_workspace_from_disk();
                        }
                        Err(e) => {
                            app.set_status(format!("Editor error: {e}"), true);
                        }
                    }
                    dirty = true;
                }
                Effect::EditTempBodyInEditor { initial_body } => {
                    let temp_path = std::env::temp_dir()
                        .join(format!("nuntio-temp-body-{}.txt", Uuid::new_v4()));
                    if let Err(e) = fs::write(&temp_path, &initial_body) {
                        app.set_status(format!("Failed creating temp body file: {e}"), true);
                        dirty = true;
                        continue;
                    }
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600));
                    }
                    if let Some(r) = reader.take() {
                        r.stop();
                    }
                    let cfg_editor = app.effective_config.editor.value.clone();
                    let edit_res = guard.suspend_for(|| {
                        run_external_editor(cfg_editor.as_deref(), &temp_path, None)
                    })?;
                    reader = Some(EventReaderHandle::spawn(term_tx.clone()));
                    match edit_res {
                        Ok(()) => match fs::read_to_string(&temp_path) {
                            Ok(updated) => app.apply_temp_body_from_editor(updated),
                            Err(e) => {
                                app.set_status(
                                    format!("Failed reading edited temp body: {e}"),
                                    true,
                                );
                            }
                        },
                        Err(e) => {
                            app.set_status(format!("Editor error: {e}"), true);
                        }
                    }
                    let _ = fs::remove_file(&temp_path);
                    dirty = true;
                }
                Effect::StartAsyncWorkspaceLoad {
                    load_id,
                    project,
                    discovery_cfg,
                    transport,
                    cancel,
                } => {
                    let tx = ws_tx.clone();
                    tokio::task::spawn_blocking(move || {
                        let res = discover_workspace_cancellable(
                            &project.id,
                            &project.target_path,
                            discovery_cfg.as_ref(),
                            transport,
                            Some(&cancel),
                        );
                        let _ = tx.blocking_send(WorkspaceLoadResult {
                            load_id,
                            result: res,
                        });
                    });
                }
                Effect::CopyToClipboard { label, text } => {
                    match copy_to_clipboard(&text) {
                        Ok(tool) => app.set_status(format!("Copied {label} via {tool}"), false),
                        Err(e) => app.set_status(e.to_string(), true),
                    }
                    dirty = true;
                }
                Effect::FetchOpenApiSpec { url } => {
                    let tx = openapi_tx.clone();
                    let cache_paths = app.ctx.paths.clone();
                    tokio::spawn(async move {
                        let res = match crate::openapi::fetch_remote_spec_with_raw(&url).await {
                            Ok((spec, final_url, raw_body)) => {
                                let _ = crate::openapi::save_cached_remote_spec(
                                    &cache_paths,
                                    &url,
                                    &final_url,
                                    &raw_body,
                                );
                                Ok(spec)
                            }
                            Err(e) => Err(e.to_string()),
                        };
                        let _ = tx.send((url, res)).await;
                    });
                }
                Effect::SaveSession => {
                    app.save_session_now();
                }
                Effect::Quit { cancel_active } => {
                    if cancel_active {
                        app.cancel_all_active();
                    }
                    app.save_session_now();
                    app.should_quit = true;
                }
            }
        }
    }

    if let Some(r) = reader.take() {
        r.stop();
    }
    guard.restore();
    Ok(())
}
