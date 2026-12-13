use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use bytes::Bytes;
use http::Version;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use uuid::Uuid;

use crate::executor::ExecuteOptions;
use crate::native::{elapsed_ms, sleep_until_opt, wait_cancelled};
use crate::redact::redact_url;
use crate::resolver::{ResolvedRequest, ResolvedTarget};
use crate::sse::is_active_sse;
use crate::transport::{
    CompletionState, ResponseHead, ResponseHeader, ResponseTiming, TransportError,
    TransportErrorKind,
};

const RESERVED_SHORT_FLAGS: &[&str] = &["o", "O", "D", "w", "i", "I", "K", "Z", "N", "v"];

const RESERVED_LONG_FLAGS: &[&str] = &[
    "output",
    "output-dir",
    "remote-name",
    "remote-name-all",
    "remote-header-name",
    "dump-header",
    "write-out",
    "include",
    "head",
    "config",
    "parallel",
    "parallel-immediate",
    "parallel-max",
    "no-buffer",
    "verbose",
    "stderr",
    "trace",
    "trace-ascii",
    "trace-config",
    "trace-ids",
    "trace-time",
    "next",
    "raw",
];

/// Validate a `# @curl-<raw_flag>` name against flags reserved for controlling
/// the transport's output channels and single-request framing.
pub fn validate_curl_flag(raw_flag: &str) -> Result<(), String> {
    if raw_flag.len() == 1 {
        if RESERVED_SHORT_FLAGS.contains(&raw_flag) {
            return Err(format!(
                "curl option '-{raw_flag}' is reserved because it controls transport output channels"
            ));
        }
        return Ok(());
    }

    let lower = raw_flag.to_ascii_lowercase();
    if RESERVED_LONG_FLAGS.contains(&lower.as_str()) {
        return Err(format!(
            "curl option '--{raw_flag}' is reserved because it controls transport output channels"
        ));
    }
    Ok(())
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
pub struct CurlTransport {
    curl_path: OsString,
}

impl Default for CurlTransport {
    fn default() -> Self {
        Self::new("curl")
    }
}

impl CurlTransport {
    pub fn new(curl_path: impl Into<OsString>) -> Self {
        Self {
            curl_path: curl_path.into(),
        }
    }

    /// Build the exact argument vector passed to `curl` (never invoked via a shell).
    pub fn build_argv(
        request: &ResolvedRequest,
        headers_file: &std::path::Path,
        body_file: Option<&std::path::Path>,
    ) -> Vec<OsString> {
        let ResolvedTarget::Http {
            method,
            url,
            http_version,
            curl_flags,
            cookie_jar,
        } = &request.target
        else {
            return Vec::new();
        };
        let mut args: Vec<OsString> = vec![
            OsString::from("-s"),
            OsString::from("-S"),
            OsString::from("--no-buffer"),
            OsString::from("-D"),
            headers_file.as_os_str().to_os_string(),
            OsString::from("-o"),
            OsString::from("-"),
            OsString::from("-X"),
            OsString::from(method),
        ];

        if let Some(ver) = *http_version {
            match ver {
                Version::HTTP_10 => args.push(OsString::from("--http1.0")),
                Version::HTTP_11 => args.push(OsString::from("--http1.1")),
                Version::HTTP_2 => args.push(OsString::from("--http2")),
                Version::HTTP_3 => args.push(OsString::from("--http3")),
                _ => {}
            }
        }

        for h in &request.headers {
            args.push(OsString::from("-H"));
            if h.value.is_empty() {
                args.push(OsString::from(format!("{};", h.name)));
            } else {
                args.push(OsString::from(format!("{}: {}", h.name, h.value)));
            }
        }

        if let Some(jar) = cookie_jar {
            args.push(OsString::from("-b"));
            args.push(jar.as_os_str().to_os_string());
            args.push(OsString::from("-c"));
            args.push(jar.as_os_str().to_os_string());
        }

        for cf in curl_flags {
            args.push(OsString::from(&cf.flag));
            if let Some(val) = &cf.value {
                args.push(OsString::from(val));
            }
        }

        if let Some(bf) = body_file {
            args.push(OsString::from("--data-binary"));
            let mut at_path = OsString::from("@");
            at_path.push(bf.as_os_str());
            args.push(at_path);
        }

        args.push(OsString::from("--"));
        args.push(OsString::from(url));
        args
    }

    pub async fn send(
        &self,
        request: &ResolvedRequest,
        options: ExecuteOptions,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<CurlResponseStream, TransportError> {
        if *cancel_rx.borrow() {
            return Err(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            ));
        }

        let ResolvedTarget::Http {
            url, curl_flags, ..
        } = &request.target
        else {
            return Err(TransportError::new(
                TransportErrorKind::UnsupportedFeature,
                "gRPC requests are not supported with --transport curl; use native transport",
            ));
        };

        let redacted_url = redact_url(url);
        let temp_dir = std::env::temp_dir().join(format!("nuntio-curl-{}", Uuid::new_v4()));
        fs::create_dir_all(&temp_dir).map_err(|e| {
            TransportError::new(
                TransportErrorKind::Setup,
                format!("failed to create curl temp directory: {e}"),
            )
        })?;
        let guard = TempDirGuard(temp_dir.clone());

        let headers_file = temp_dir.join("headers.txt");
        let body_file = if !request.body.is_empty() {
            let p = temp_dir.join("body.bin");
            fs::write(&p, &request.body).map_err(|e| {
                TransportError::new(
                    TransportErrorKind::Setup,
                    format!("failed to write request body temp file: {e}"),
                )
            })?;
            Some(p)
        } else {
            None
        };

        let argv = Self::build_argv(request, &headers_file, body_file.as_deref());
        let follow_redirects = curl_flags
            .iter()
            .any(|cf| cf.flag == "-L" || cf.flag == "--location");

        let started_at = Instant::now();
        let establishment_deadline = started_at + options.timeout;

        let mut cmd = Command::new(&self.curl_path);
        cmd.args(&argv)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                TransportError::new(
                    TransportErrorKind::Setup,
                    format!(
                        "curl executable '{}' not found on PATH",
                        self.curl_path.to_string_lossy()
                    ),
                )
            } else {
                TransportError::new(
                    TransportErrorKind::Setup,
                    format!(
                        "failed to start curl executable '{}': {e}",
                        self.curl_path.to_string_lossy()
                    ),
                )
            }
        })?;

        let mut stdout = child.stdout.take().ok_or_else(|| {
            TransportError::new(TransportErrorKind::Setup, "failed to capture curl stdout")
        })?;
        let stderr = child.stderr.take();
        let stderr_task: JoinHandle<String> = tokio::spawn(async move {
            let mut buf = Vec::new();
            if let Some(mut se) = stderr {
                let mut chunk = [0u8; 4096];
                while let Ok(n) = se.read(&mut chunk).await {
                    if n == 0 {
                        break;
                    }
                    let remaining = 65_536usize.saturating_sub(buf.len());
                    if remaining > 0 {
                        buf.extend_from_slice(&chunk[..n.min(remaining)]);
                    }
                }
            }
            String::from_utf8_lossy(&buf).trim().to_string()
        });

        let mut pending_chunks: VecDeque<Bytes> = VecDeque::new();
        let mut stdout_eof = false;
        let mut read_buf = vec![0u8; 16_384];
        let mut poll = tokio::time::interval(Duration::from_millis(15));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let parsed_head = loop {
            if let Some(parsed) = read_headers_file(&headers_file)
                && parsed.complete
                && parsed.status >= 200
            {
                let is_redirect_hop = follow_redirects
                    && (300..400).contains(&parsed.status)
                    && parsed
                        .headers
                        .iter()
                        .any(|h| h.name.eq_ignore_ascii_case("location"));
                if !is_redirect_hop || !pending_chunks.is_empty() || stdout_eof {
                    break parsed;
                }
            }

            if stdout_eof {
                let status = wait_child_with_deadline(
                    &mut child,
                    establishment_deadline,
                    &mut cancel_rx,
                    options.timeout,
                    &redacted_url,
                )
                .await?;

                if let Some(parsed) = read_headers_file(&headers_file)
                    && parsed.status > 0
                {
                    if status.success() {
                        break parsed;
                    }
                    let stderr_msg = stderr_task.await.unwrap_or_default();
                    return Err(classify_curl_exit(
                        status.code(),
                        &stderr_msg,
                        &redacted_url,
                        false,
                    ));
                }

                let stderr_msg = stderr_task.await.unwrap_or_default();
                return Err(classify_curl_exit(
                    status.code(),
                    &stderr_msg,
                    &redacted_url,
                    false,
                ));
            }

            tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx) => {
                    let _ = child.kill().await;
                    return Err(TransportError::new(
                        TransportErrorKind::Cancelled,
                        "request cancelled",
                    ));
                }
                _ = tokio::time::sleep_until(establishment_deadline) => {
                    let _ = child.kill().await;
                    return Err(TransportError::new(
                        TransportErrorKind::Timeout,
                        format!(
                            "request timed out after {}ms for {redacted_url}",
                            options.timeout.as_millis()
                        ),
                    ));
                }
                read_res = stdout.read(&mut read_buf) => {
                    match read_res {
                        Ok(0) => {
                            stdout_eof = true;
                        }
                        Ok(n) => {
                            pending_chunks.push_back(Bytes::copy_from_slice(&read_buf[..n]));
                        }
                        Err(e) => {
                            let _ = child.kill().await;
                            return Err(TransportError::new(
                                TransportErrorKind::Transport,
                                format!("failed reading curl output for {redacted_url}: {e}"),
                            ));
                        }
                    }
                }
                _ = poll.tick() => {}
            }
        };

        let headers_ms = elapsed_ms(started_at);
        let is_sse = is_active_sse(&request.headers, parsed_head.status, &parsed_head.headers);
        let body_deadline = if is_sse && !options.enforce_timeout_on_sse {
            None
        } else {
            Some(establishment_deadline)
        };

        let head = ResponseHead::http(
            parsed_head.status,
            parsed_head.http_version,
            parsed_head.headers,
            headers_ms,
            is_sse,
        );

        Ok(CurlResponseStream {
            child,
            stdout,
            stderr_task: Some(stderr_task),
            _temp_guard: guard,
            head,
            pending_chunks,
            stdout_eof,
            started_at,
            body_deadline,
            timeout: options.timeout,
            cancel_rx,
            redacted_url,
            body_bytes: 0,
            state: CompletionState::Open,
            total_ms: None,
        })
    }
}

pub struct CurlResponseStream {
    child: Child,
    stdout: ChildStdout,
    stderr_task: Option<JoinHandle<String>>,
    _temp_guard: TempDirGuard,
    head: ResponseHead,
    pending_chunks: VecDeque<Bytes>,
    stdout_eof: bool,
    started_at: Instant,
    body_deadline: Option<Instant>,
    timeout: Duration,
    cancel_rx: watch::Receiver<bool>,
    redacted_url: String,
    body_bytes: u64,
    state: CompletionState,
    total_ms: Option<u64>,
}

impl CurlResponseStream {
    pub fn head(&self) -> &ResponseHead {
        &self.head
    }

    pub fn body_bytes(&self) -> u64 {
        self.body_bytes
    }

    pub fn state(&self) -> CompletionState {
        self.state
    }

    pub fn timing(&self) -> ResponseTiming {
        let total_ms = self
            .total_ms
            .unwrap_or_else(|| elapsed_ms(self.started_at))
            .max(self.head.headers_ms);
        ResponseTiming {
            headers_ms: self.head.headers_ms,
            total_ms,
        }
    }

    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, TransportError> {
        if self.state != CompletionState::Open {
            return Ok(None);
        }

        if *self.cancel_rx.borrow() {
            let _ = self.child.kill().await;
            self.state = CompletionState::Cancelled;
            self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
            return Err(TransportError::new(
                TransportErrorKind::Cancelled,
                "request cancelled",
            ));
        }

        if let Some(chunk) = self.pending_chunks.pop_front() {
            self.body_bytes = self.body_bytes.saturating_add(chunk.len() as u64);
            return Ok(Some(chunk));
        }

        if !self.stdout_eof {
            let mut buf = vec![0u8; 16_384];
            let read_res = tokio::select! {
                biased;
                _ = wait_cancelled(&mut self.cancel_rx) => {
                    let _ = self.child.kill().await;
                    self.state = CompletionState::Cancelled;
                    self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                    return Err(TransportError::new(
                        TransportErrorKind::Cancelled,
                        "request cancelled",
                    ));
                }
                _ = sleep_until_opt(self.body_deadline) => {
                    let _ = self.child.kill().await;
                    self.state = CompletionState::Error;
                    self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                    return Err(TransportError::new(
                        TransportErrorKind::Timeout,
                        format!(
                            "response body transfer timed out after {}ms for {}",
                            self.timeout.as_millis(),
                            self.redacted_url
                        ),
                    ));
                }
                res = self.stdout.read(&mut buf) => res,
            };

            match read_res {
                Ok(0) => {
                    self.stdout_eof = true;
                }
                Ok(n) => {
                    buf.truncate(n);
                    self.body_bytes = self.body_bytes.saturating_add(n as u64);
                    return Ok(Some(Bytes::from(buf)));
                }
                Err(e) => {
                    let _ = self.child.kill().await;
                    self.state = CompletionState::Error;
                    self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                    return Err(TransportError::new(
                        TransportErrorKind::IncompleteTransfer,
                        format!(
                            "failed reading response body for {}: {e}",
                            self.redacted_url
                        ),
                    ));
                }
            }
        }

        // Stdout reached EOF: wait for curl exit status to detect partial/failed transfers.
        let status = tokio::select! {
            biased;
            _ = wait_cancelled(&mut self.cancel_rx) => {
                let _ = self.child.kill().await;
                self.state = CompletionState::Cancelled;
                self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                return Err(TransportError::new(
                    TransportErrorKind::Cancelled,
                    "request cancelled",
                ));
            }
            _ = sleep_until_opt(self.body_deadline) => {
                let _ = self.child.kill().await;
                self.state = CompletionState::Error;
                self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                return Err(TransportError::new(
                    TransportErrorKind::Timeout,
                    format!(
                        "response transfer timed out after {}ms for {}",
                        self.timeout.as_millis(),
                        self.redacted_url
                    ),
                ));
            }
            res = self.child.wait() => res.map_err(|e| {
                self.state = CompletionState::Error;
                self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
                TransportError::new(
                    TransportErrorKind::IncompleteTransfer,
                    format!("failed waiting for curl process: {e}"),
                )
            })?,
        };

        self.total_ms = Some(elapsed_ms(self.started_at).max(self.head.headers_ms));
        if status.success() {
            self.state = CompletionState::Closed;
            Ok(None)
        } else {
            self.state = CompletionState::Error;
            let stderr_msg = match self.stderr_task.take() {
                Some(handle) => handle.await.unwrap_or_default(),
                None => String::new(),
            };
            Err(classify_curl_exit(
                status.code(),
                &stderr_msg,
                &self.redacted_url,
                true,
            ))
        }
    }
}

async fn wait_child_with_deadline(
    child: &mut Child,
    deadline: Instant,
    cancel_rx: &mut watch::Receiver<bool>,
    timeout: Duration,
    redacted_url: &str,
) -> Result<std::process::ExitStatus, TransportError> {
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel_rx) => {
            let _ = child.kill().await;
            Err(TransportError::new(TransportErrorKind::Cancelled, "request cancelled"))
        }
        _ = tokio::time::sleep_until(deadline) => {
            let _ = child.kill().await;
            Err(TransportError::new(
                TransportErrorKind::Timeout,
                format!("request timed out after {}ms for {redacted_url}", timeout.as_millis()),
            ))
        }
        res = child.wait() => res.map_err(|e| {
            TransportError::new(
                TransportErrorKind::Transport,
                format!("failed waiting for curl process: {e}"),
            )
        }),
    }
}

fn classify_curl_exit(
    code: Option<i32>,
    stderr: &str,
    redacted_url: &str,
    reading_body: bool,
) -> TransportError {
    let kind = match code {
        Some(28) => TransportErrorKind::Timeout,
        Some(35 | 51 | 58 | 59 | 60 | 66 | 77 | 80 | 83 | 90 | 91) => TransportErrorKind::Tls,
        Some(6 | 7 | 52) => TransportErrorKind::Connection,
        Some(18 | 56 | 92) => TransportErrorKind::IncompleteTransfer,
        _ if reading_body => TransportErrorKind::IncompleteTransfer,
        _ => TransportErrorKind::Transport,
    };

    let prefix = match kind {
        TransportErrorKind::Timeout => "request timed out",
        TransportErrorKind::Tls => "TLS error",
        TransportErrorKind::Connection => "connection failed",
        TransportErrorKind::IncompleteTransfer => "incomplete response transfer",
        _ => "curl transport error",
    };

    let sanitized_stderr = sanitize_curl_stderr(stderr);
    let detail = if !sanitized_stderr.is_empty() {
        sanitized_stderr
    } else if let Some(c) = code {
        format!("curl exited with status {c}")
    } else {
        "curl process terminated unexpectedly".to_string()
    };

    TransportError::new(kind, format!("{prefix} for {redacted_url}: {detail}"))
}

fn sanitize_curl_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|line| {
            // Redact any http(s):// URL embedded in curl's stderr output.
            let mut out = String::with_capacity(line.len());
            let mut rest = line;
            while let Some(idx) = rest.find("http://").or_else(|| rest.find("https://")) {
                out.push_str(&rest[..idx]);
                let after = &rest[idx..];
                let end = after
                    .find(|c: char| c.is_ascii_whitespace() || c == '\'' || c == '"' || c == ')')
                    .unwrap_or(after.len());
                out.push_str(&redact_url(&after[..end]));
                rest = &after[end..];
            }
            out.push_str(rest);
            out
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(Debug)]
struct ParsedHeadersDump {
    status: u16,
    http_version: String,
    headers: Vec<ResponseHeader>,
    complete: bool,
}

fn read_headers_file(path: &std::path::Path) -> Option<ParsedHeadersDump> {
    let raw = fs::read(path).ok()?;
    parse_raw_headers_bytes(&raw)
}

/// Parse raw HTTP header dump bytes (possibly containing interim 1xx responses,
/// redirect chains, and trailing headers) into the final `HTTP/...` header block,
/// preserving duplicate header names and raw non-UTF-8 header values.
fn parse_raw_headers_bytes(raw: &[u8]) -> Option<ParsedHeadersDump> {
    if raw.is_empty() {
        return None;
    }

    let mut blocks: Vec<(Vec<&[u8]>, bool)> = Vec::new();
    let mut current: Vec<&[u8]> = Vec::new();

    for line_with_cr in raw.split(|&b| b == b'\n') {
        let line = line_with_cr.strip_suffix(b"\r").unwrap_or(line_with_cr);
        if line.is_empty() {
            if !current.is_empty() {
                blocks.push((std::mem::take(&mut current), true));
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        blocks.push((current, false));
    }

    // Select the last block starting with `HTTP/` (ignores trailers after body).
    let (block_lines, complete) = blocks
        .into_iter()
        .rev()
        .find(|(lines, _)| lines.first().is_some_and(|l| l.starts_with(b"HTTP/")))?;

    let status_line = std::str::from_utf8(block_lines[0]).ok()?.trim();
    let mut parts = status_line.split_whitespace();
    let proto_raw = parts.next()?;
    let code_str = parts.next()?;
    let status: u16 = code_str.parse().ok()?;
    let http_version = match proto_raw {
        "HTTP/2.0" => "HTTP/2".to_string(),
        other => other.to_string(),
    };

    let mut headers = Vec::new();
    for line in &block_lines[1..] {
        if let Some(colon) = line.iter().position(|&b| b == b':')
            && let Ok(name_raw) = std::str::from_utf8(&line[..colon])
        {
            let name = name_raw.trim().to_ascii_lowercase();
            if !name.is_empty() {
                let mut val = &line[colon + 1..];
                while let Some(&first) = val.first() {
                    if first == b' ' || first == b'\t' {
                        val = &val[1..];
                    } else {
                        break;
                    }
                }
                while let Some(&last) = val.last() {
                    if last == b' ' || last == b'\t' {
                        val = &val[..val.len() - 1];
                    } else {
                        break;
                    }
                }
                headers.push(ResponseHeader::text(name, val.to_vec()));
            }
        }
    }

    Some(ParsedHeadersDump {
        status,
        http_version,
        headers,
        complete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserves_output_channel_curl_flags_and_allows_safe_ones() {
        assert!(validate_curl_flag("location").is_ok());
        assert!(validate_curl_flag("L").is_ok());
        assert!(validate_curl_flag("insecure").is_ok());
        assert!(validate_curl_flag("connect-timeout").is_ok());
        assert!(validate_curl_flag("compressed").is_ok());

        for reserved in [
            "o",
            "O",
            "D",
            "w",
            "i",
            "I",
            "K",
            "Z",
            "N",
            "v",
            "output",
            "dump-header",
            "write-out",
            "include",
            "head",
            "config",
            "stderr",
            "trace",
            "next",
        ] {
            assert!(
                validate_curl_flag(reserved).is_err(),
                "expected '{reserved}' to be reserved"
            );
        }
    }

    #[test]
    fn parses_redirect_chain_duplicate_headers_and_non_utf8_bytes() {
        let mut raw = Vec::new();
        raw.extend_from_slice(
            b"HTTP/1.1 302 Found\r\nLocation: /final\r\n\r\nHTTP/2 200\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\nX-Bin: ",
        );
        raw.extend_from_slice(&[0xFF, 0xFE]);
        raw.extend_from_slice(b"\r\n\r\nX-Trailer: ignore\r\n");

        let parsed = parse_raw_headers_bytes(&raw).unwrap();
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.http_version, "HTTP/2");
        assert!(parsed.complete);
        assert_eq!(parsed.headers.len(), 3);
        assert_eq!(parsed.headers[0].name, "set-cookie");
        assert_eq!(parsed.headers[0].value, b"a=1");
        assert_eq!(parsed.headers[1].name, "set-cookie");
        assert_eq!(parsed.headers[1].value, b"b=2");
        assert_eq!(parsed.headers[2].name, "x-bin");
        assert_eq!(parsed.headers[2].value, vec![0xFF, 0xFE]);
    }
}
