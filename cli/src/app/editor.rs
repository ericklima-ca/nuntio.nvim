use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::NuntioError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorCommand {
    pub program: String,
    pub args: Vec<String>,
}

/// Split an editor command string into `(program, args)` without shell interpolation.
/// Handles simple single/double quotes and backslash escapes cleanly.
pub fn split_command_argv(raw: &str) -> Result<(String, Vec<String>), NuntioError> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut token_started = false;

    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            token_started = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escaped = true,
                _ => current.push(ch),
            }
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                token_started = true;
            }
            '"' => {
                in_double = true;
                token_started = true;
            }
            '\\' => {
                escaped = true;
                token_started = true;
            }
            c if c.is_whitespace() => {
                if token_started {
                    parts.push(std::mem::take(&mut current));
                    token_started = false;
                }
            }
            _ => {
                current.push(ch);
                token_started = true;
            }
        }
    }

    if in_single || in_double {
        return Err(NuntioError::InvalidArgument(format!(
            "unterminated quote in editor command '{raw}'"
        )));
    }
    if escaped {
        current.push('\\');
    }
    if token_started {
        parts.push(current);
    }

    let mut iter = parts.into_iter();
    let Some(program) = iter.next() else {
        return Err(NuntioError::InvalidArgument(
            "editor command cannot be empty".to_string(),
        ));
    };
    Ok((program, iter.collect()))
}

/// Resolve the external editor command using strict precedence:
/// Explicit Nuntio global config > VISUAL > EDITOR > platform fallback.
///
/// Project configuration is NEVER consulted for editor commands (untrusted input boundary).
pub fn resolve_editor_command(
    config_editor: Option<&str>,
    env: &BTreeMap<String, String>,
    file: &Path,
    line: Option<usize>,
    is_windows: bool,
) -> Result<EditorCommand, NuntioError> {
    let raw = config_editor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            env.get("VISUAL")
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            env.get("EDITOR")
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or(if is_windows { "notepad" } else { "vi" });

    let (program, mut args) = split_command_argv(raw)?;
    let bin_name = Path::new(&program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&program)
        .to_ascii_lowercase();

    let file_str = file.to_string_lossy().into_owned();

    if let Some(lnum) = line.filter(|&l| l > 0) {
        match bin_name.as_str() {
            "nvim" | "vim" | "vi" | "view" | "vimdiff" | "nano" | "emacs" | "emacsclient"
            | "kak" | "less" => {
                args.push(format!("+{lnum}"));
                args.push(file_str);
            }
            "hx" | "helix" => {
                args.push(format!("{file_str}:{lnum}"));
            }
            "code" | "code-insiders" | "codium" | "cursor" => {
                args.push("--goto".to_string());
                args.push(format!("{file_str}:{lnum}"));
            }
            "subl" | "sublime_text" | "zed" => {
                args.push(format!("{file_str}:{lnum}"));
            }
            _ => {
                args.push(file_str);
            }
        }
    } else {
        args.push(file_str);
    }

    Ok(EditorCommand { program, args })
}

/// Launch the resolved editor synchronously using structured argv (no shell).
pub fn run_external_editor(
    config_editor: Option<&str>,
    file: &Path,
    line: Option<usize>,
) -> Result<(), NuntioError> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let cmd = resolve_editor_command(config_editor, &env, file, line, cfg!(windows))?;
    let status = Command::new(&cmd.program)
        .args(&cmd.args)
        .status()
        .map_err(|e| NuntioError::Io {
            path: PathBuf::from(&cmd.program),
            message: format!("failed to launch external editor '{}': {e}", cmd.program),
        })?;

    if !status.success() {
        return Err(NuntioError::InvalidArgument(format!(
            "external editor '{}' exited with status {}",
            cmd.program,
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string())
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_editor_precedence_and_line_flags_without_shell() {
        let mut env = BTreeMap::new();
        env.insert("EDITOR".into(), "nano".into());
        env.insert("VISUAL".into(), "nvim -u NONE".into());

        // Global config overrides VISUAL and EDITOR
        let cmd = resolve_editor_command(
            Some("nvim"),
            &env,
            Path::new("/tmp/my requests/api.http"),
            Some(42),
            false,
        )
        .unwrap();
        assert_eq!(cmd.program, "nvim");
        assert_eq!(cmd.args, vec!["+42", "/tmp/my requests/api.http"]);

        // VISUAL overrides EDITOR and preserves extra flags
        let cmd2 = resolve_editor_command(
            None,
            &env,
            Path::new("/tmp/req;rm -rf.http"),
            Some(7),
            false,
        )
        .unwrap();
        assert_eq!(cmd2.program, "nvim");
        assert_eq!(cmd2.args, vec!["-u", "NONE", "+7", "/tmp/req;rm -rf.http"]);

        // VS Code uses --goto
        let cmd3 = resolve_editor_command(
            Some("code --wait"),
            &env,
            Path::new("/tmp/a.http"),
            Some(12),
            false,
        )
        .unwrap();
        assert_eq!(cmd3.program, "code");
        assert_eq!(cmd3.args, vec!["--wait", "--goto", "/tmp/a.http:12"]);

        // Fallback when VISUAL and EDITOR are unset
        let empty = BTreeMap::new();
        let unix_fb =
            resolve_editor_command(None, &empty, Path::new("a.http"), None, false).unwrap();
        assert_eq!(unix_fb.program, "vi");
        let win_fb = resolve_editor_command(None, &empty, Path::new("a.http"), None, true).unwrap();
        assert_eq!(win_fb.program, "notepad");
    }
}
