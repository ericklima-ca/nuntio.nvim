use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use chrono::Utc;
use clap::Parser;
use nuntio::app::AppContext;
use nuntio::app::commands::{run_config_command, run_history_command, run_project_command};
use nuntio::app::config::{CliConfigOverrides, EffectiveConfig, GlobalConfig};
use nuntio::app::history::{
    ExecutionCompletion, ExecutionFinishInput, ExecutionStartInput, HistoryStore,
};
use nuntio::app::paths::AppPaths;
use nuntio::app::projects::unregistered_workspace_id;
use nuntio::app::workspace::compute_request_fingerprint;
use nuntio::cli::{Cli, Command, OutputFormat, RunArgs, parse_file_location};
use nuntio::curl::CurlTransport;
use nuntio::document::parse_document;
use nuntio::env::resolve_env;
use nuntio::error::{NuntioError, exit_code};
use nuntio::executor::{CancelHandle, ExecuteOptions, Executor};
use nuntio::index::{RequestSelector, select_request};
use nuntio::output::{
    write_body_response, write_json_response, write_jsonl_response,
    write_jsonl_transport_pre_header_failure, write_list,
};
use nuntio::redact::redact_url;
use nuntio::resolver::resolve_request_with_mode;
use nuntio::stdio::run_stdio_transport;
use nuntio::transport::TransportMode;
use nuntio::tui::{app::TuiLaunchOptions, run_tui};
use uuid::Uuid;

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
        Command::Tui(args) => {
            run_tui(TuiLaunchOptions {
                path: args.path,
                project_alias: args.project,
                env: args.env,
                transport: args.transport.map(Into::into),
            })
            .await
        }
        Command::List(args) => run_list(&args.file),
        Command::Run(args) => run_request(args).await,
        // Machine stdio transport boundary must NEVER initialize app services or write history.
        Command::Transport(_args) => run_transport_stdio().await,
        Command::Project(cmd) => {
            let mut stdout = io::stdout();
            AppContext::load_default().and_then(|ctx| run_project_command(&ctx, cmd, &mut stdout))
        }
        Command::Config(cmd) => {
            let mut stdout = io::stdout();
            AppContext::load_default().and_then(|ctx| run_config_command(&ctx, cmd, &mut stdout))
        }
        Command::History(cmd) => {
            let mut stdout = io::stdout();
            AppContext::load_default().and_then(|ctx| run_history_command(&ctx, cmd, &mut stdout))
        }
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

fn read_request_file(path: &Path) -> Result<(String, PathBuf, PathBuf), NuntioError> {
    let content = fs::read_to_string(path).map_err(|e| NuntioError::Io {
        path: path.to_path_buf(),
        message: format!("failed to read request file: {e}"),
    })?;
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let parent_dir = canonical
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    Ok((content, parent_dir, canonical))
}

fn run_list(file: &Path) -> Result<(), NuntioError> {
    let (content, _, _) = read_request_file(file)?;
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

fn find_nearest_project_root(start_dir: &Path) -> Option<PathBuf> {
    for dir in start_dir.ancestors() {
        if dir.join("nuntio.toml").is_file() {
            return Some(dir.to_path_buf());
        }
    }
    None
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

    let (content, request_dir, canonical_file) = read_request_file(&file_path)?;
    let doc = parse_document(&content);

    // Lazily load optional global + project configuration without creating any directories.
    let app_paths = AppPaths::resolve().ok();
    let (global_cfg, global_present) = match &app_paths {
        Some(paths) => GlobalConfig::load(paths)?,
        None => (GlobalConfig::default(), false),
    };
    let project_root = find_nearest_project_root(&request_dir);
    let project_cfg = match &project_root {
        Some(root) => nuntio::app::config::ProjectConfig::load_from_root(root)?,
        None => None,
    };

    let cli_overrides = CliConfigOverrides {
        environment: args.env.clone(),
        transport: args.transport.map(Into::into),
        timeout: args.timeout,
    };
    let effective = EffectiveConfig::resolve(
        &global_cfg,
        global_present,
        project_cfg.as_ref(),
        None,
        None,
        Some(&cli_overrides),
    )?;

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

    let mode: TransportMode = effective.transport.value;
    let env_profile = effective.environment.value.clone();
    let selected = select_request(&doc, &selector, &file_path)?;
    let env = resolve_env(&request_dir, &env_profile, None)?;
    let resolved = resolve_request_with_mode(&doc, selected, &env, &file_path, mode)?;

    // Optional lazy metadata-only history recording (never creates config/state/cache dirs;
    // never fails execution if history DB is unavailable or read-only).
    let exec_id = Uuid::new_v4().to_string();
    let mut history_store = if !args.no_history && effective.history_enabled.value {
        app_paths
            .as_ref()
            .and_then(|paths| HistoryStore::open(paths).ok())
    } else {
        None
    };

    if let Some(store) = &mut history_store {
        let ws_root = project_root.as_deref().unwrap_or(&request_dir);
        let project_id = unregistered_workspace_id(ws_root);
        let rel_source = canonical_file
            .strip_prefix(ws_root)
            .unwrap_or(&file_path)
            .to_string_lossy()
            .into_owned();
        let fingerprint = compute_request_fingerprint(selected, doc.shared_block());
        let request_id = format!(
            "{project_id}::{rel_source}::{}",
            selected
                .explicit_name
                .as_deref()
                .or(selected.heading.as_deref())
                .unwrap_or("request")
        );
        let _ = store.record_start(&ExecutionStartInput {
            id: exec_id.clone(),
            project_id,
            project_name: project_cfg.as_ref().and_then(|p| p.project.name.clone()),
            source_path: rel_source,
            request_id,
            request_fingerprint: fingerprint,
            request_name: selected.name.clone(),
            method: resolved.method.clone(),
            sanitized_url: redact_url(&resolved.url),
            environment: env_profile.clone(),
            transport: match mode {
                TransportMode::Native => "native".to_string(),
                TransportMode::Curl => "curl".to_string(),
            },
            started_at: Utc::now().to_rfc3339(),
        });
    }

    let (cancel_handle, cancel_rx) = CancelHandle::new();
    let signal_task = spawn_cancel_listener(cancel_handle);

    let executor = match mode {
        TransportMode::Native => Executor::new()?,
        TransportMode::Curl => Executor::with_curl(CurlTransport::default()),
    };

    let options = ExecuteOptions {
        timeout: effective.timeout.value,
        enforce_timeout_on_sse: args.timeout.is_some(),
    };

    let started = Instant::now();
    let mut stdout = io::stdout();
    let mut stream = match executor.execute(&resolved, options, cancel_rx).await {
        Ok(stream) => stream,
        Err(err) => {
            signal_task.abort();
            let total_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            if let Some(store) = &mut history_store {
                let comp = if err.kind == nuntio::transport::TransportErrorKind::Cancelled {
                    ExecutionCompletion::Cancelled
                } else {
                    ExecutionCompletion::Error
                };
                let _ = store.record_finish(
                    &ExecutionFinishInput {
                        id: exec_id,
                        completed_at: Utc::now().to_rfc3339(),
                        status: None,
                        http_version: None,
                        headers_ms: None,
                        total_ms: Some(total_ms),
                        received_bytes: 0,
                        completion_state: comp,
                        error_category: Some(err.kind.code().to_string()),
                        error_message: Some(err.message.clone()),
                        is_sse: false,
                        request_headers: None,
                        response_headers: None,
                        request_body: None,
                        response_body: None,
                    },
                    effective.max_payload_bytes.value,
                );
            }
            if args.output == OutputFormat::Jsonl {
                write_jsonl_transport_pre_header_failure(&mut stdout, &err, Some(total_ms))?;
            }
            return Err(err.into());
        }
    };

    let head_status = stream.head().status;
    let head_version = stream.head().http_version.clone();
    let head_ms = stream.head().headers_ms;
    let head_is_sse = stream.head().is_sse;
    let resp_headers_opt = if effective.store_headers.value {
        Some(
            stream
                .head()
                .headers
                .iter()
                .map(|h| {
                    (
                        h.name.clone(),
                        String::from_utf8_lossy(&h.value).into_owned(),
                    )
                })
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };
    let req_headers_opt = if effective.store_headers.value {
        Some(
            resolved
                .headers
                .iter()
                .map(|h| (h.name.clone(), h.value.clone()))
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };

    let summary_res = match args.output {
        OutputFormat::Body => write_body_response(&mut stream, &mut stdout).await,
        OutputFormat::Json => write_json_response(&resolved, &mut stream, &mut stdout).await,
        OutputFormat::Jsonl => write_jsonl_response(&mut stream, &mut stdout).await,
    };

    signal_task.abort();

    if let Some(store) = &mut history_store {
        let timing = stream.timing();
        let (comp, err_cat, err_msg) = match &summary_res {
            Ok(_) => (ExecutionCompletion::Closed, None, None),
            Err(NuntioError::Cancelled) => (
                ExecutionCompletion::Cancelled,
                Some("cancelled".to_string()),
                Some("request cancelled".to_string()),
            ),
            Err(NuntioError::Transport(te)) => (
                ExecutionCompletion::Error,
                Some(te.kind.code().to_string()),
                Some(te.message.clone()),
            ),
            Err(other) => (
                ExecutionCompletion::Error,
                Some("output_error".to_string()),
                Some(other.to_string()),
            ),
        };
        let _ = store.record_finish(
            &ExecutionFinishInput {
                id: exec_id,
                completed_at: Utc::now().to_rfc3339(),
                status: Some(head_status),
                http_version: Some(head_version),
                headers_ms: Some(head_ms),
                total_ms: Some(timing.total_ms),
                received_bytes: stream.body_bytes(),
                completion_state: comp,
                error_category: err_cat,
                error_message: err_msg,
                is_sse: head_is_sse,
                request_headers: req_headers_opt,
                response_headers: resp_headers_opt,
                request_body: None,
                response_body: None,
            },
            effective.max_payload_bytes.value,
        );
    }

    let summary = summary_res?;

    if args.fail_on_http_error && (400..=599).contains(&summary.status) {
        return Err(NuntioError::HttpStatus(summary.status));
    }

    Ok(())
}
