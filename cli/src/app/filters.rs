use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::watch;

use crate::error::NuntioError;

pub const DEFAULT_JQ_MAX_INPUT_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_JQ_MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_JQ_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct JqFilterOptions {
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub timeout: Duration,
}

impl Default for JqFilterOptions {
    fn default() -> Self {
        Self {
            max_input_bytes: DEFAULT_JQ_MAX_INPUT_BYTES,
            max_output_bytes: DEFAULT_JQ_MAX_OUTPUT_BYTES,
            timeout: DEFAULT_JQ_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone)]
pub struct JqFilterOutput {
    pub stdout: String,
    pub truncated: bool,
}

/// Run an external `jq` filter directly via structured argv (NEVER through a shell),
/// enforcing input-size limits, output-size limits, execution timeout, and cancellation.
pub async fn run_jq_filter(
    expression: &str,
    input: &[u8],
    options: JqFilterOptions,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<JqFilterOutput, NuntioError> {
    let trimmed = expression.trim();
    if trimmed.is_empty() {
        return Err(NuntioError::InvalidArgument(
            "filter expression cannot be empty".to_string(),
        ));
    }
    if input.len() > options.max_input_bytes {
        return Err(NuntioError::InvalidArgument(format!(
            "response payload ({} bytes) exceeds jq filter input limit ({} bytes)",
            input.len(),
            options.max_input_bytes
        )));
    }

    let mut cmd = Command::new("jq");
    cmd.args(["-M", "--", trimmed])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            NuntioError::InvalidArgument(
                "`jq` executable not found on PATH; install jq to use interactive JSON filtering"
                    .to_string(),
            )
        } else {
            NuntioError::InvalidArgument(format!("failed to start jq: {err}"))
        }
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let data = input.to_vec();
        tokio::spawn(async move {
            let _ = stdin.write_all(&data).await;
            let _ = stdin.shutdown().await;
        });
    }

    let mut stdout_pipe = child.stdout.take().unwrap();
    let stderr_pipe = child.stderr.take().unwrap();

    let max_out = options.max_output_bytes;
    let read_fut = async {
        let mut out_buf = Vec::new();
        let mut truncated = false;
        let mut tmp = [0u8; 8192];
        loop {
            let n = stdout_pipe.read(&mut tmp).await.map_err(|e| {
                NuntioError::InvalidArgument(format!("failed reading jq stdout: {e}"))
            })?;
            if n == 0 {
                break;
            }
            if out_buf.len() < max_out {
                let take = (max_out - out_buf.len()).min(n);
                out_buf.extend_from_slice(&tmp[..take]);
                if take < n {
                    truncated = true;
                }
            } else {
                truncated = true;
            }
        }

        let mut err_buf = Vec::new();
        let _ = stderr_pipe.take(64 * 1024).read_to_end(&mut err_buf).await;
        let status = child
            .wait()
            .await
            .map_err(|e| NuntioError::InvalidArgument(format!("failed waiting for jq: {e}")))?;

        Ok::<(Vec<u8>, Vec<u8>, bool, std::process::ExitStatus), NuntioError>((
            out_buf, err_buf, truncated, status,
        ))
    };

    let deadline = tokio::time::sleep(options.timeout);
    tokio::pin!(deadline);

    let result = tokio::select! {
        biased;
        _ = async {
            while !*cancel_rx.borrow() {
                if cancel_rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        } => {
            let _ = child.kill().await;
            return Err(NuntioError::Cancelled);
        }
        _ = &mut deadline => {
            let _ = child.kill().await;
            return Err(NuntioError::InvalidArgument(format!(
                "jq filter timed out after {}ms",
                options.timeout.as_millis()
            )));
        }
        res = read_fut => res?,
    };

    let (out_buf, err_buf, truncated, status) = result;
    if !status.success() {
        let err_msg = String::from_utf8_lossy(&err_buf).trim().to_string();
        return Err(NuntioError::InvalidArgument(if err_msg.is_empty() {
            format!("jq exited with status {}", status.code().unwrap_or(-1))
        } else {
            format!("jq filter error: {err_msg}")
        }));
    }

    Ok(JqFilterOutput {
        stdout: String::from_utf8_lossy(&out_buf).into_owned(),
        truncated,
    })
}

/// Copy text to the OS clipboard via structured native utilities (no shell interpolation).
pub fn copy_to_clipboard(text: &str) -> Result<&'static str, NuntioError> {
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(target_os = "windows") {
        &[("clip", &[])]
    } else {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    };

    for (prog, args) in candidates {
        let mut child = match std::process::Command::new(prog)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(_) => continue,
        };
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            let _ = stdin.write_all(text.as_bytes());
        }
        if let Ok(status) = child.wait()
            && status.success()
        {
            return Ok(prog);
        }
    }

    Err(NuntioError::InvalidArgument(
        "no clipboard utility available (tried platform clipboard commands)".to_string(),
    ))
}

/// Explicitly export raw response bytes to a user-chosen file path (preserves original bytes).
pub fn export_bytes_to_file(path: &Path, bytes: &[u8]) -> Result<(), NuntioError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| NuntioError::Io {
            path: parent.to_path_buf(),
            message: format!("failed to create export directory: {e}"),
        })?;
    }
    std::fs::write(path, bytes).map_err(|e| NuntioError::Io {
        path: path.to_path_buf(),
        message: format!("failed to write exported file: {e}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::CancelHandle;

    #[tokio::test]
    async fn jq_filter_validates_empty_and_size_and_runs_if_installed() {
        let (_handle, rx) = CancelHandle::new();
        assert!(
            run_jq_filter("", b"{}", JqFilterOptions::default(), rx.clone())
                .await
                .is_err()
        );
        assert!(
            run_jq_filter(
                ".",
                b"123456",
                JqFilterOptions {
                    max_input_bytes: 3,
                    ..Default::default()
                },
                rx.clone(),
            )
            .await
            .is_err()
        );

        // If `jq` is installed in this environment, verify real filtering and syntax error reporting
        if std::process::Command::new("jq")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
        {
            let out = run_jq_filter(
                ".items | map(.name)",
                br#"{"items":[{"name":"a"},{"name":"b"}]}"#,
                JqFilterOptions::default(),
                rx.clone(),
            )
            .await
            .unwrap();
            assert!(out.stdout.contains("\"a\""));
            assert!(out.stdout.contains("\"b\""));

            let bad = run_jq_filter(".[invalid", b"{}", JqFilterOptions::default(), rx).await;
            assert!(bad.is_err());
        }
    }
}
