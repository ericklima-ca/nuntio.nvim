use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::Parser;
use nuntio::cli::{Cli, CliTransport, Command, OutputFormat, RunArgs, parse_file_location};
use nuntio::curl::CurlTransport;
use nuntio::document::parse_document;
use nuntio::env::resolve_env;
use nuntio::error::{NuntioError, exit_code};
use nuntio::executor::{CancelHandle, DEFAULT_TIMEOUT, ExecuteOptions, Executor};
use nuntio::index::{RequestSelector, select_request};
use nuntio::output::{
    write_body_response, write_json_response, write_jsonl_response,
    write_jsonl_transport_pre_header_failure, write_list,
};
use nuntio::resolver::resolve_request_with_mode;
use nuntio::stdio::run_stdio_transport;
use nuntio::transport::TransportMode;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let is_help_or_version = matches!(
                err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            );
            let _ = err.print();
            return if is_help_or_version {
                ExitCode::from(exit_code::OK)
            } else {
                ExitCode::from(exit_code::INVALID_INPUT)
            };
        }
    };

    let result = match cli.command {
        Command::List(args) => run_list(&args.file),
        Command::Run(args) => run_request(args).await,
        Command::Transport(_args) => run_transport_stdio().await,
    };

    match result {
        Ok(()) => ExitCode::from(exit_code::OK),
        Err(err) => {
            let code = err.exit_code();
            let _ = writeln!(io::stderr(), "error: {err}");
            ExitCode::from(code)
        }
    }
}

fn spawn_cancel_listener(cancel_handle: CancelHandle) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    cancel_handle.cancel();
                }
                _ = async {
                    if let Some(ref mut s) = sigterm {
                        s.recv().await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                } => {
                    cancel_handle.cancel();
                }
            }
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel_handle.cancel();
            }
        }
    })
}

fn read_request_file(path: &Path) -> Result<(String, PathBuf), NuntioError> {
    let content = fs::read_to_string(path).map_err(|e| NuntioError::Io {
        path: path.to_path_buf(),
        message: format!("failed to read request file: {e}"),
    })?;
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let parent_dir = canonical
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok((content, parent_dir))
}

fn run_list(file: &Path) -> Result<(), NuntioError> {
    let (content, _) = read_request_file(file)?;
    let doc = parse_document(&content);
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    write_list(&doc, &mut handle)
}

async fn run_transport_stdio() -> Result<(), NuntioError> {
    let (cancel_handle, cancel_rx) = CancelHandle::new();
    let signal_task = spawn_cancel_listener(cancel_handle);

    let executor = Executor::new()?;
    let mut raw = String::new();
    {
        use std::io::Read;
        io::stdin()
            .lock()
            .read_to_string(&mut raw)
            .map_err(|e| NuntioError::InvalidArgument(format!("failed reading stdin: {e}")))?;
    }
    let mut stdout = io::stdout();
    let res = run_stdio_transport(raw.as_bytes(), &mut stdout, &executor, cancel_rx).await;

    signal_task.abort();
    res
}

async fn run_request(args: RunArgs) -> Result<(), NuntioError> {
    let (file_path, file_line) =
        parse_file_location(&args.file).map_err(NuntioError::InvalidArgument)?;

    if file_line.is_some()
        && (args.target.is_some()
            || args.name.is_some()
            || args.index.is_some()
            || args.line.is_some())
    {
        return Err(NuntioError::InvalidArgument(
            "`<file>:<line>` cannot be combined with --name, --index, --line, or a positional target"
                .to_string(),
        ));
    }

    let (content, request_dir) = read_request_file(&file_path)?;
    let doc = parse_document(&content);

    let selector = match (file_line, args.target, args.name, args.index, args.line) {
        (Some(line), None, None, None, None) => RequestSelector::Line(line),
        (None, Some(target), None, None, None) => RequestSelector::Positional(target),
        (None, None, Some(name), None, None) => RequestSelector::Name(name),
        (None, None, None, Some(index), None) => RequestSelector::Index(index),
        (None, None, None, None, Some(line)) => RequestSelector::Line(line),
        (None, None, None, None, None) => RequestSelector::Single,
        _ => {
            return Err(NuntioError::InvalidArgument(
                "specify at most one request selector (positional target, --name, --index, --line, or <file>:<line>)"
                    .to_string(),
            ));
        }
    };

    let mode: TransportMode = args.transport.into();
    let selected = select_request(&doc, &selector, &file_path)?;
    let env = resolve_env(&request_dir, &args.env, None)?;
    let resolved = resolve_request_with_mode(&doc, selected, &env, &file_path, mode)?;

    let (cancel_handle, cancel_rx) = CancelHandle::new();
    let signal_task = spawn_cancel_listener(cancel_handle);

    let executor = match args.transport {
        CliTransport::Native => Executor::new()?,
        CliTransport::Curl => Executor::with_curl(CurlTransport::default()),
    };

    let options = match args.timeout {
        Some(timeout) => ExecuteOptions {
            timeout,
            enforce_timeout_on_sse: true,
        },
        None => ExecuteOptions {
            timeout: DEFAULT_TIMEOUT,
            enforce_timeout_on_sse: false,
        },
    };

    let started = Instant::now();
    let mut stdout = io::stdout();
    let mut stream = match executor.execute(&resolved, options, cancel_rx).await {
        Ok(stream) => stream,
        Err(err) => {
            signal_task.abort();
            if args.output == OutputFormat::Jsonl {
                let total_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                write_jsonl_transport_pre_header_failure(&mut stdout, &err, Some(total_ms))?;
            }
            return Err(err.into());
        }
    };

    let summary = match args.output {
        OutputFormat::Body => write_body_response(&mut stream, &mut stdout).await,
        OutputFormat::Json => write_json_response(&resolved, &mut stream, &mut stdout).await,
        OutputFormat::Jsonl => write_jsonl_response(&mut stream, &mut stdout).await,
    };

    signal_task.abort();
    let summary = summary?;

    if args.fail_on_http_error && (400..=599).contains(&summary.status) {
        return Err(NuntioError::HttpStatus(summary.status));
    }

    Ok(())
}
