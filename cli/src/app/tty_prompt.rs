use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::document::ParsedDocument;
use crate::error::NuntioError;
use crate::resolver::PromptSpec;

/// Prompt interactively on stderr (keeping stdout clean for piping) for `# @prompt` / `# @secret`
/// variables not already supplied by `--var` or environment.
///
/// For `# @secret`, disables echo via raw mode and prints `*` bullets instead of characters.
/// When stdin/stderr are not interactive TTYs, fails immediately with an actionable message.
pub fn prompt_missing_vars_tty(
    specs: &[PromptSpec],
    existing_in_file: &BTreeMap<String, String>,
    existing_env: &BTreeMap<String, serde_json::Value>,
    cli_vars: &mut BTreeMap<String, String>,
) -> Result<(), NuntioError> {
    let missing: Vec<&PromptSpec> = specs
        .iter()
        .filter(|s| {
            !cli_vars.contains_key(&s.var_name)
                && !existing_in_file.contains_key(&s.var_name)
                && !existing_env.contains_key(&s.var_name)
        })
        .collect();

    if missing.is_empty() {
        return Ok(());
    }

    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        let names = missing
            .iter()
            .map(|s| format!("--var {}=<value>", s.var_name))
            .collect::<Vec<_>>()
            .join(" ");
        return Err(NuntioError::InvalidArgument(format!(
            "request requires interactive prompt variable(s); pass {names} or run in an interactive terminal"
        )));
    }

    let mut stderr = io::stderr();
    for spec in missing {
        write!(stderr, "{}: ", sanitize_terminal_inline(&spec.label))
            .map_err(|e| NuntioError::Output(e.to_string()))?;
        stderr
            .flush()
            .map_err(|e| NuntioError::Output(e.to_string()))?;

        let value = if spec.is_secret {
            read_secret_line(&mut stderr)?
        } else {
            let mut line = String::new();
            io::stdin().read_line(&mut line).map_err(|e| {
                NuntioError::InvalidArgument(format!("failed reading prompt input: {e}"))
            })?;
            line.trim_end_matches(&['\r', '\n'][..]).to_string()
        };

        if value.is_empty() {
            return Err(NuntioError::Cancelled);
        }
        cli_vars.insert(spec.var_name.clone(), value);
    }

    Ok(())
}

fn read_secret_line(stderr: &mut impl Write) -> Result<String, NuntioError> {
    enable_raw_mode().map_err(|e| {
        NuntioError::InvalidArgument(format!("failed enabling raw mode for secret prompt: {e}"))
    })?;
    let mut buf = String::new();
    let res = loop {
        match event::read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    break Err(NuntioError::Cancelled);
                }
                match key.code {
                    KeyCode::Enter => {
                        let _ = write!(stderr, "\r\n");
                        let _ = stderr.flush();
                        break Ok(buf);
                    }
                    KeyCode::Esc => {
                        let _ = write!(stderr, "\r\n");
                        let _ = stderr.flush();
                        break Err(NuntioError::Cancelled);
                    }
                    KeyCode::Backspace => {
                        if buf.pop().is_some() {
                            let _ = write!(stderr, "\x08 \x08");
                            let _ = stderr.flush();
                        }
                    }
                    KeyCode::Char(c) => {
                        buf.push(c);
                        let _ = write!(stderr, "*");
                        let _ = stderr.flush();
                    }
                    _ => {}
                }
            }
            Ok(_) => {}
            Err(e) => {
                break Err(NuntioError::InvalidArgument(format!(
                    "secret prompt read error: {e}"
                )));
            }
        }
    };
    let _ = disable_raw_mode();
    res
}

/// Interactive TTY request picker rendered on stderr (so stdout remains 100% pure for
/// `nuntio run demo.http | jq` or `--output json`).
///
/// Returns the selected 1-based executable request index, or `NuntioError::Cancelled` on Esc/Ctrl-C.
pub fn pick_request_interactive_tty(doc: &ParsedDocument) -> Result<usize, NuntioError> {
    let execs = doc.executable_blocks();
    if execs.is_empty() {
        return Err(NuntioError::InvalidArgument(
            "no executable requests found in file".to_string(),
        ));
    }

    let entries: Vec<(usize, usize, String, String)> = execs
        .iter()
        .enumerate()
        .map(|(idx, (_, block))| {
            let label = match (&block.explicit_name, &block.heading) {
                (Some(n), Some(h)) if n != h => format!("{n} ({h})"),
                (Some(n), _) => n.clone(),
                (None, Some(h)) => h.clone(),
                (None, None) => block.url.clone(),
            };
            (
                idx + 1,
                block.display_line(),
                block.method.clone(),
                sanitize_terminal_inline(&label),
            )
        })
        .collect();

    enable_raw_mode().map_err(|e| {
        NuntioError::Tui(format!(
            "failed entering raw mode for interactive picker: {e}"
        ))
    })?;

    let mut stderr = io::stderr();
    let mut query = String::new();
    let mut selected = 0usize;
    let mut drawn_lines = 0usize;

    let result = loop {
        let filtered: Vec<&(usize, usize, String, String)> = entries
            .iter()
            .filter(|(idx, _, method, label)| {
                if query.trim().is_empty() {
                    return true;
                }
                let q = query.trim().to_ascii_lowercase();
                format!("#{idx} {method} {label}")
                    .to_ascii_lowercase()
                    .contains(&q)
            })
            .collect();

        if selected >= filtered.len() {
            selected = filtered.len().saturating_sub(1);
        }

        // Clear previously drawn lines cleanly
        if drawn_lines > 0 {
            let _ = write!(stderr, "\r\x1b[{drawn_lines}A\x1b[J");
        }

        let max_visible = 12usize;
        let scroll = if selected >= max_visible {
            selected - max_visible + 1
        } else {
            0
        };

        let mut lines_out = 0usize;
        let _ = write!(
            stderr,
            "Select request (type to filter, ↑/↓ move, Enter run, Esc cancel): {}\r\n",
            sanitize_terminal_inline(&query)
        );
        lines_out += 1;

        if filtered.is_empty() {
            let _ = write!(stderr, "  (no matching requests)\r\n");
            lines_out += 1;
        } else {
            for (pos, (req_idx, line, method, label)) in
                filtered.iter().enumerate().skip(scroll).take(max_visible)
            {
                let marker = if pos == selected { ">" } else { " " };
                let _ = write!(
                    stderr,
                    "{marker} #{req_idx:<3} L{line:<4} {method:<7} {label}\r\n"
                );
                lines_out += 1;
            }
        }
        let _ = stderr.flush();
        drawn_lines = lines_out;

        match event::read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
                    break Err(NuntioError::Cancelled);
                }
                match key.code {
                    KeyCode::Esc => break Err(NuntioError::Cancelled),
                    KeyCode::Enter => {
                        if let Some((req_idx, _, _, _)) = filtered.get(selected) {
                            break Ok(*req_idx);
                        }
                    }
                    KeyCode::Down => {
                        if !filtered.is_empty() {
                            selected = (selected + 1).min(filtered.len() - 1);
                        }
                    }
                    KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        selected = 0;
                    }
                    KeyCode::Char(c) => {
                        query.push(c);
                        selected = 0;
                    }
                    _ => {}
                }
            }
            Ok(_) => {}
            Err(e) => break Err(NuntioError::Tui(format!("picker input error: {e}"))),
        }
    };

    if drawn_lines > 0 {
        let _ = write!(stderr, "\r\x1b[{drawn_lines}A\x1b[J");
        let _ = stderr.flush();
    }
    let _ = disable_raw_mode();
    result
}
