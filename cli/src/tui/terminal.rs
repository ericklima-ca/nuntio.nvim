use std::io::{self, IsTerminal, Stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event as CrosstermEvent};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;

use crate::error::NuntioError;

/// RAII terminal guard guaranteeing raw mode, alternate screen, mouse capture, and cursor
/// visibility are restored cleanly on normal exit, errors, panics, or external editor handoff.
pub struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    mouse_enabled: bool,
    active: bool,
}

impl TerminalGuard {
    /// Enter TUI terminal mode after verifying stdout and stdin are attached to an interactive TTY.
    pub fn enter(enable_mouse: bool) -> Result<Self, NuntioError> {
        if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
            return Err(NuntioError::Tui(
                "nuntio tui requires an interactive terminal (TTY on stdin and stdout)".to_string(),
            ));
        }

        install_panic_hook(enable_mouse);
        enter_raw_screen(enable_mouse)?;

        let backend = CrosstermBackend::new(io::stdout());
        let mut terminal = Terminal::new(backend).map_err(|e| {
            let _ = leave_raw_screen(enable_mouse);
            NuntioError::Tui(format!("failed to initialize terminal backend: {e}"))
        })?;
        let _ = terminal.clear();

        Ok(Self {
            terminal,
            mouse_enabled: enable_mouse,
            active: true,
        })
    }

    pub fn terminal_mut(&mut self) -> &mut Terminal<CrosstermBackend<Stdout>> {
        &mut self.terminal
    }

    /// Temporarily leave alternate screen and raw mode so an external editor (e.g. nvim)
    /// can own the terminal cleanly, then restore Nuntio's TUI state and force a full redraw.
    pub fn suspend_for<F, R>(&mut self, f: F) -> Result<R, NuntioError>
    where
        F: FnOnce() -> R,
    {
        if self.active {
            leave_raw_screen(self.mouse_enabled)?;
            self.active = false;
        }
        let outcome = f();
        enter_raw_screen(self.mouse_enabled)?;
        self.active = true;
        self.terminal
            .clear()
            .map_err(|e| NuntioError::Tui(format!("failed to clear terminal after editor: {e}")))?;
        Ok(outcome)
    }

    pub fn restore(&mut self) {
        if self.active {
            let _ = leave_raw_screen(self.mouse_enabled);
            let _ = self.terminal.show_cursor();
            self.active = false;
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn enter_raw_screen(enable_mouse: bool) -> Result<(), NuntioError> {
    enable_raw_mode()
        .map_err(|e| NuntioError::Tui(format!("failed to enable terminal raw mode: {e}")))?;
    let mut stdout = io::stdout();
    if let Err(e) = execute!(stdout, EnterAlternateScreen) {
        let _ = disable_raw_mode();
        return Err(NuntioError::Tui(format!(
            "failed to enter alternate screen: {e}"
        )));
    }
    if enable_mouse && let Err(e) = execute!(stdout, EnableMouseCapture) {
        let _ = execute!(stdout, LeaveAlternateScreen);
        let _ = disable_raw_mode();
        return Err(NuntioError::Tui(format!(
            "failed to enable mouse capture: {e}"
        )));
    }
    Ok(())
}

fn leave_raw_screen(mouse_enabled: bool) -> Result<(), NuntioError> {
    let mut stdout = io::stdout();
    if mouse_enabled {
        let _ = execute!(stdout, DisableMouseCapture);
    }
    let _ = execute!(stdout, LeaveAlternateScreen);
    disable_raw_mode()
        .map_err(|e| NuntioError::Tui(format!("failed to disable terminal raw mode: {e}")))?;
    Ok(())
}

fn install_panic_hook(mouse_enabled: bool) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = leave_raw_screen(mouse_enabled);
        prev(info);
    }));
}

/// Dedicated crossterm event polling thread that feeds a bounded Tokio mpsc channel
/// and can be cleanly stopped & restarted when handing the terminal to an external editor.
pub struct EventReaderHandle {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EventReaderHandle {
    pub fn spawn(tx: mpsc::Sender<CrosstermEvent>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let handle = thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match event::poll(Duration::from_millis(25)) {
                    Ok(true) => match event::read() {
                        Ok(ev) => {
                            if tx.blocking_send(ev).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    },
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    pub fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for EventReaderHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
