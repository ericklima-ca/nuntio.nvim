# ADR 0004: TUI Event Model and Terminal Lifecycle

## Status
Accepted

## Context
Terminal UIs that perform blocking I/O inside rendering hooks, share stdin carelessly with external editors, fail to restore raw mode on panic, or emit unsanitized remote bytes directly to the terminal can corrupt user shells or expose terminal-injection vulnerabilities (such as OSC 52 clipboard hijacking or title/CSI spoofing).

## Decision
1. **Unidirectional State Machine & Pure Rendering**:
   - `TuiApp` owns all UI state and processes keyboard/mouse events via `handle_key` / `handle_mouse` returning typed `Vec<Effect>` commands (`StartExecution`, `RunJqFilter`, `OpenExternalEditor`, `CopyToClipboard`, `SaveSession`, `Quit`).
   - `render_app(frame, &TuiApp)` is strictly read-only over `&TuiApp` and never initiates network I/O, SQLite writes, or filesystem scans.
   - Enables deterministic testing with `ratatui::backend::TestBackend` without spawning pseudo-terminals.
2. **Bounded Channels & Coalesced Redraws**:
   - A dedicated crossterm reader thread (`EventReaderHandle`) polls terminal events into a bounded `tokio::sync::mpsc::channel(128)`.
   - Background executions stream `ExecutionEvent`s into a bounded `mpsc::channel(256)` with a 24ms coalescing window and drain-loop batching in the UI loop.
   - 250ms timer ticks only trigger redraws when an active execution is running.
3. **RAII Terminal Restoration & External Editor Handoff**:
   - `TerminalGuard` verifies stdin/stdout are interactive TTYs before entering raw mode / alternate screen (returning exit code `2` with zero escape sequences when non-TTY).
   - Installs a panic hook and implements `Drop` to always leave alternate screen, disable mouse capture, restore raw mode, and show the cursor.
   - `OpenExternalEditor` cleanly stops and joins the crossterm reader thread, leaves alternate screen/raw mode, launches the editor via structured argv (no shell interpolation), restores TUI mode, restarts the reader thread, and refreshes modified workspace files.
4. **Terminal Injection Neutralization**:
   - All untrusted text rendered to the screen passes through `app::sanitize::sanitize_terminal_text` / `sanitize_terminal_inline`, stripping CSI, OSC, DCS/APC/PM/SOS, C0/C1 control chars, and Unicode bidi overrides, while retaining untouched raw bytes for explicit file export and `jq` filtering.

## Consequences
- Keyboard navigation remains responsive during active HTTP transfers and SSE streams.
- Users can edit `.http` files in Neovim/Vim (`+line`) seamlessly without terminal corruption or stdin races.
