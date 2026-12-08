pub mod action;
pub mod app;
pub mod diff;
pub mod json_view;
pub mod keybindings;
pub mod layout;
pub mod render;
pub mod terminal;
pub mod theme;
pub mod views;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::Event as CrosstermEvent;
use tokio::sync::mpsc;

use crate::app::AppContext;
use crate::app::editor::run_external_editor;
use crate::app::execution::{ExecutionEvent, ExecutionService};
use crate::app::filters::{JqFilterOptions, JqFilterOutput, copy_to_clipboard, run_jq_filter};
use crate::app::history::HistoryStore;
use crate::error::NuntioError;
use crate::executor::CancelHandle;
use crate::tui::action::Effect;
use crate::tui::app::{TuiApp, TuiLaunchOptions};
use crate::tui::render::render_app;
use crate::tui::terminal::{EventReaderHandle, TerminalGuard};

struct JqTaskResult {
    execution_id: String,
    expression: String,
    result: Result<JqFilterOutput, NuntioError>,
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

    let mouse_enabled = app.effective_config.mouse.value;
    let mut guard = TerminalGuard::enter(mouse_enabled)?;

    // Bounded channels ensure network bursts cannot grow unbounded UI queues
    let (term_tx, mut term_rx) = mpsc::channel::<CrosstermEvent>(128);
    let (exec_tx, mut exec_rx) = mpsc::channel::<ExecutionEvent>(256);
    let (jq_tx, mut jq_rx) = mpsc::channel::<JqTaskResult>(16);

    let mut reader = Some(EventReaderHandle::spawn(term_tx.clone()));
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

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
                    CrosstermEvent::Key(key) => {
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
                app.apply_execution_event(exec_ev);
                // Drain any immediately queued execution events to coalesce redraws cleanly
                while let Ok(more) = exec_rx.try_recv() {
                    app.apply_execution_event(more);
                }
                dirty = true;
            }
            Some(jq_res) = jq_rx.recv() => {
                app.apply_jq_result(jq_res.execution_id, jq_res.expression, jq_res.result);
                dirty = true;
            }
            _ = tick.tick() => {
                // Only redraw on tick when active requests/streams need live elapsed clock updates
                if app.active_execution_count() > 0 {
                    dirty = true;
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
                Effect::RunJqFilter {
                    execution_id,
                    expression,
                    input,
                } => {
                    let tx = jq_tx.clone();
                    tokio::spawn(async move {
                        let (_cancel, rx) = CancelHandle::new();
                        let res =
                            run_jq_filter(&expression, &input, JqFilterOptions::default(), rx)
                                .await;
                        let _ = tx
                            .send(JqTaskResult {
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
                Effect::CopyToClipboard { label, text } => {
                    match copy_to_clipboard(&text) {
                        Ok(tool) => app.set_status(format!("Copied {label} via {tool}"), false),
                        Err(e) => app.set_status(e.to_string(), true),
                    }
                    dirty = true;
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
