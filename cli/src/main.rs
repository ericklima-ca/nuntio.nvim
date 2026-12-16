use std::collections::BTreeMap;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use chrono::Utc;
use clap::Parser;
use nuntio::app::AppContext;
use nuntio::app::commands::{run_config_command, run_history_command, run_project_command};
use nuntio::app::config::{CliConfigOverrides, EffectiveConfig, GlobalConfig};
use nuntio::app::filters::{JqFilterOptions, run_jq_filter};
use nuntio::app::history::{
    ExecutionCompletion, ExecutionFinishInput, ExecutionStartInput, HistoryStore,
};
use nuntio::app::paths::AppPaths;
use nuntio::app::projects::unregistered_workspace_id;
use nuntio::app::tty_prompt::{pick_request_interactive_tty, prompt_missing_vars_tty};
use nuntio::app::workspace::compute_request_fingerprint;
use nuntio::assertions::{AssertionSummary, AssertionTarget, run_assertions_with_scrubber};
use nuntio::chain::{
    ChainRecord, ChainStore, SemanticRequestKey, extract_exported_variables,
    resolve_dependency_order,
};
use nuntio::cli::{
    Cli, Command, GrpcCommand, GrpcIntrospectArgs, LoadArgs, LoadOutputFormat, OpenApiCommand,
    OutputFormat, RunArgs, parse_file_location,
};
use nuntio::curl::CurlTransport;
use nuntio::document::parse_document;
use nuntio::env::resolve_env;
use nuntio::error::{NuntioError, exit_code};
use nuntio::executor::{CancelHandle, ExecuteOptions, Executor};
use nuntio::index::{RequestSelector, select_request};
use nuntio::load::{
    LoadOptionsOverride, format_load_report, parse_load_duration_ms, prepare_load_test,
    run_load_test,
};
use nuntio::output::{
    ResponseSummary, apply_redirect, write_body_response, write_cli_jsonl_response_with_capture,
    write_json_from_buffered, write_jsonl_transport_pre_header_failure,
    write_jsonl_v2_transport_pre_header_failure, write_list,
};
use nuntio::protocol::{GrpcSchemaConfig, Protocol};
use nuntio::redact::redact_metadata_value;
use nuntio::resolver::{
    ResolveContext, collect_prompt_specs, merge_variables, resolve_request_plan,
};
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
                workspace_slug: args.workspace,
                env: args.env,
                transport: args.transport.map(Into::into),
            })
            .await
        }
        Command::List(args) => run_list(&args.file),
        Command::Run(args) => run_request(args).await,
        Command::Load(args) => run_load_command(args).await,
        // Machine stdio transport boundary must NEVER initialize app services or write history.
        Command::Transport(_args) => run_transport_stdio().await,
        // Fast compile-time capability discovery without config, history, or network access.
        Command::Capabilities(args) => run_capabilities(args.json),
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
        Command::Openapi(cmd) => run_openapi_command(cmd),
        Command::Grpc(cmd) => run_grpc_command(cmd).await,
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

fn run_capabilities(as_json: bool) -> Result<(), NuntioError> {
    let caps = nuntio::capabilities::current_capabilities();
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    if as_json {
        let serialized =
            serde_json::to_string(&caps).map_err(|e| NuntioError::Output(e.to_string()))?;
        writeln!(handle, "{serialized}").map_err(|e| NuntioError::Output(e.to_string()))?;
    } else {
        writeln!(handle, "protocols: {}", caps.protocols.join(", "))
            .map_err(|e| NuntioError::Output(e.to_string()))?;
        let versions: Vec<String> = caps
            .stdio_versions
            .iter()
            .map(ToString::to_string)
            .collect();
        writeln!(handle, "stdio_versions: {}", versions.join(", "))
            .map_err(|e| NuntioError::Output(e.to_string()))?;
        writeln!(
            handle,
            "grpc: unary={} server_streaming={} reflection={} streaming={}",
            caps.features.grpc.unary,
            caps.features.grpc.server_streaming,
            caps.features.grpc.reflection,
            caps.features.grpc.streaming
        )
        .map_err(|e| NuntioError::Output(e.to_string()))?;
    }
    handle
        .flush()
        .map_err(|e| NuntioError::Output(e.to_string()))?;
    Ok(())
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

fn parse_cli_vars(raw_vars: &[String]) -> Result<BTreeMap<String, String>, NuntioError> {
    let mut map = BTreeMap::new();
    for entry in raw_vars {
        let Some((key, value)) = entry.split_once('=') else {
            return Err(NuntioError::InvalidArgument(format!(
                "invalid --var '{entry}': expected KEY=VALUE"
            )));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(NuntioError::InvalidArgument(format!(
                "invalid --var '{entry}': variable name cannot be empty"
            )));
        }
        map.insert(key.to_string(), value.to_string());
    }
    Ok(map)
}

fn report_assertion_failures(summary: &AssertionSummary, context: Option<&str>) {
    let mut stderr = io::stderr();
    if let Some(ctx) = context {
        let _ = writeln!(
            stderr,
            "assertions failed for prerequisite '{ctx}' ({}/{} passed):",
            summary.passed, summary.total
        );
    } else {
        let _ = writeln!(
            stderr,
            "assertions failed ({}/{} passed):",
            summary.passed, summary.total
        );
    }
    for res in &summary.results {
        if res.ok {
            let _ = writeln!(stderr, "  [PASS] {}", res.expr);
        } else {
            let detail = res
                .message
                .as_deref()
                .map(|m| format!(" — {m}"))
                .unwrap_or_else(|| {
                    format!(
                        " — expected {}, got {}",
                        res.expected.as_deref().unwrap_or(""),
                        res.actual.as_deref().unwrap_or("<missing>")
                    )
                });
            let _ = writeln!(stderr, "  [FAIL] {}{detail}", res.expr);
        }
    }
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

    let mut cli_vars = parse_cli_vars(&args.vars)?;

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
        (None, None, None, None, None) => {
            if doc.executable_blocks().len() > 1
                && io::stdin().is_terminal()
                && io::stderr().is_terminal()
            {
                let picked = pick_request_interactive_tty(&doc)?;
                RequestSelector::Index(picked)
            } else {
                RequestSelector::Single
            }
        }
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
    let target_block_index = doc
        .blocks
        .iter()
        .position(|b| std::ptr::eq(b, selected))
        .ok_or_else(|| {
            NuntioError::InvalidArgument("selected block not found in document".into())
        })?;
    let env = resolve_env(&request_dir, &env_profile, None)?;

    // Validate the full transitive request dependency graph BEFORE sending any HTTP call.
    let mut chain_store = ChainStore::new();
    let mut dep_env_vars = env.vars.clone();
    for (k, v) in &cli_vars {
        dep_env_vars.insert(k.clone(), serde_json::Value::String(v.clone()));
    }
    let prereq_indices = resolve_dependency_order(
        &doc,
        target_block_index,
        &canonical_file,
        &dep_env_vars,
        &chain_store,
    )?;

    if !prereq_indices.is_empty() && args.no_deps {
        let names = prereq_indices
            .iter()
            .map(|&idx| {
                let b = &doc.blocks[idx];
                b.name
                    .clone()
                    .unwrap_or_else(|| format!("line {}", b.display_line()))
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(NuntioError::InvalidArgument(format!(
            "request depends on unexecuted prerequisite(s): {names} (remove --no-deps to run prerequisites automatically)"
        )));
    }

    let has_cli_grpc_schema = !args.proto_files.is_empty()
        || !args.proto_imports.is_empty()
        || !args.protoset_files.is_empty();
    let cli_grpc_schema = GrpcSchemaConfig {
        proto_files: args.proto_files.clone(),
        import_paths: args.proto_imports.clone(),
        protoset_files: args.protoset_files.clone(),
    };
    let has_any_grpc = prereq_indices
        .iter()
        .chain(std::iter::once(&target_block_index))
        .any(|&idx| doc.blocks[idx].protocol == Protocol::Grpc);

    if has_cli_grpc_schema && !has_any_grpc {
        return Err(NuntioError::InvalidArgument(
            "--proto, --proto-import, and --protoset can only be used with gRPC requests"
                .to_string(),
        ));
    }

    if mode == TransportMode::Curl {
        for &idx in prereq_indices
            .iter()
            .chain(std::iter::once(&target_block_index))
        {
            let blk = &doc.blocks[idx];
            if blk.protocol == Protocol::Grpc {
                return Err(NuntioError::UnsupportedFeature {
                    path: file_path.clone(),
                    line: blk.icon_line,
                    feature: "--transport curl".to_string(),
                    detail: "gRPC requests require the native transport (--transport curl is not supported for gRPC)"
                        .to_string(),
                });
            }
        }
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

    // Execute transitive prerequisites in strict topological order (never writing prereq bodies to stdout).
    for prereq_idx in prereq_indices {
        let prereq_block = &doc.blocks[prereq_idx];
        let prereq_label = prereq_block
            .name
            .clone()
            .unwrap_or_else(|| format!("line {}", prereq_block.display_line()));

        let prereq_in_file = merge_variables(&doc, doc.shared_block(), prereq_block);
        let mut prereq_env = env.vars.clone();
        for (k, v) in chain_store.exported_var_values() {
            prereq_env.insert(k, v);
        }
        let specs = collect_prompt_specs(&doc, prereq_block);
        if let Err(err) =
            prompt_missing_vars_tty(&specs, &prereq_in_file, &prereq_env, &mut cli_vars)
        {
            signal_task.abort();
            return Err(err);
        }

        let ctx = ResolveContext {
            mode,
            chain_store: Some(&chain_store),
            prompt_values: if cli_vars.is_empty() {
                None
            } else {
                Some(&cli_vars)
            },
            preview_mode: false,
        };
        let mut prereq_plan = match resolve_request_plan(&doc, prereq_block, &env, &file_path, &ctx)
        {
            Ok(p) => p,
            Err(err) => {
                signal_task.abort();
                return Err(err);
            }
        };
        if has_cli_grpc_schema {
            prereq_plan.request.merge_grpc_schema(&cli_grpc_schema);
        }
        if let Err(err) = validate_effective_grpc_schema(
            &prereq_plan.request,
            prereq_block,
            &args.proto_imports,
            &file_path,
        ) {
            signal_task.abort();
            return Err(err);
        }

        let mut prereq_stream = match executor
            .execute(&prereq_plan.request, options, cancel_rx.clone())
            .await
        {
            Ok(s) => s,
            Err(err) => {
                signal_task.abort();
                return Err(err.into());
            }
        };

        let mut prereq_body = Vec::new();
        loop {
            match prereq_stream.next_chunk().await {
                Ok(Some(chunk)) => prereq_body.extend_from_slice(&chunk),
                Ok(None) => break,
                Err(err) => {
                    signal_task.abort();
                    return Err(err.into());
                }
            }
        }

        let prereq_head = prereq_stream.head().clone();
        let prereq_timing = prereq_stream.timing();

        if !prereq_plan.assertions.is_empty() {
            let prereq_scrubber = prereq_plan.request.secret_scrubber();
            let target = AssertionTarget {
                status: prereq_head.status,
                duration_ms: prereq_timing.total_ms,
                headers: &prereq_head.headers,
                trailers: &prereq_head.trailers,
                body: &prereq_body,
            };
            let summary = run_assertions_with_scrubber(
                &prereq_plan.assertions,
                &target,
                Some(&prereq_scrubber),
            );
            if !summary.all_passed() {
                signal_task.abort();
                report_assertion_failures(&summary, Some(&prereq_label));
                return Err(NuntioError::AssertionFailed {
                    passed: summary.passed,
                    failed: summary.failed,
                    total: summary.total,
                });
            }
        } else if prereq_head.status.is_dependency_failure() {
            signal_task.abort();
            match prereq_head.status {
                nuntio::protocol::ResponseStatus::Http(code) => {
                    let _ = writeln!(
                        io::stderr(),
                        "prerequisite '{}' failed with HTTP {code}; aborting chain",
                        prereq_label,
                    );
                }
                nuntio::protocol::ResponseStatus::Grpc(code) => {
                    let _ = writeln!(
                        io::stderr(),
                        "prerequisite '{}' failed with gRPC {} ({}); aborting chain",
                        prereq_label,
                        code.canonical_name(),
                        code.as_u16()
                    );
                }
            }
            return Err(NuntioError::status_error(
                prereq_head.status,
                prereq_head.grpc_message().map(str::to_string),
            ));
        }

        if let Some(redir) = &prereq_plan.redirect
            && let Err(err) = apply_redirect(redir, &prereq_body)
        {
            signal_task.abort();
            return Err(err);
        }

        let record = ChainRecord::from_completed_with_trailers(
            prereq_plan.request.method_label().to_string(),
            prereq_plan.request.target_display(),
            prereq_plan
                .request
                .headers
                .iter()
                .map(|h| (h.name.clone(), h.value.clone()))
                .collect(),
            prereq_plan.request.body.clone(),
            prereq_head.status,
            prereq_head.headers,
            prereq_head.trailers,
            prereq_body,
        );
        for exported in extract_exported_variables(&doc, prereq_block, &record) {
            chain_store.set_exported(exported);
        }
        let key = SemanticRequestKey::from_doc(&doc, prereq_idx, &canonical_file);
        chain_store.record_eligible(key, record);
    }

    // Prompt for any missing `# @prompt` / `# @secret` on the target request.
    let target_in_file = merge_variables(&doc, doc.shared_block(), selected);
    let mut target_env = env.vars.clone();
    for (k, v) in chain_store.exported_var_values() {
        target_env.insert(k, v);
    }
    let target_prompts = collect_prompt_specs(&doc, selected);
    if let Err(err) =
        prompt_missing_vars_tty(&target_prompts, &target_in_file, &target_env, &mut cli_vars)
    {
        signal_task.abort();
        return Err(err);
    }

    let resolve_ctx = ResolveContext {
        mode,
        chain_store: Some(&chain_store),
        prompt_values: if cli_vars.is_empty() {
            None
        } else {
            Some(&cli_vars)
        },
        preview_mode: false,
    };
    let mut plan = match resolve_request_plan(&doc, selected, &env, &file_path, &resolve_ctx) {
        Ok(p) => p,
        Err(err) => {
            signal_task.abort();
            return Err(err);
        }
    };
    if has_cli_grpc_schema {
        plan.request.merge_grpc_schema(&cli_grpc_schema);
    }
    if let Err(err) =
        validate_effective_grpc_schema(&plan.request, selected, &args.proto_imports, &file_path)
    {
        signal_task.abort();
        return Err(err);
    }
    let resolved = &plan.request;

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
            protocol: resolved.protocol(),
            method: resolved.method_label().to_string(),
            sanitized_url: resolved.redacted_target(),
            environment: env_profile.clone(),
            transport: match mode {
                TransportMode::Native => "native".to_string(),
                TransportMode::Curl => "curl".to_string(),
            },
            started_at: Utc::now().to_rfc3339(),
        });
    }

    let started = Instant::now();
    let mut stdout = io::stdout();
    let mut stream = match executor.execute(resolved, options, cancel_rx.clone()).await {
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
                        grpc_status: None,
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
                        assertions: None,
                    },
                    effective.max_payload_bytes.value,
                );
            }
            if args.output == OutputFormat::Jsonl {
                if resolved.protocol() == Protocol::Grpc {
                    write_jsonl_v2_transport_pre_header_failure(&mut stdout, &err, Some(total_ms))?;
                } else {
                    write_jsonl_transport_pre_header_failure(&mut stdout, &err, Some(total_ms))?;
                }
            }
            return Err(err.into());
        }
    };

    let req_scrubber = resolved.secret_scrubber();
    let req_headers_opt = if effective.store_headers.value {
        Some(
            resolved
                .headers
                .iter()
                .map(|h| {
                    (
                        h.name.clone(),
                        redact_metadata_value(&h.name, &h.value, Some(&req_scrubber)),
                    )
                })
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };

    let needs_post_processing =
        !plan.assertions.is_empty() || plan.redirect.is_some() || plan.jq_filter.is_some();

    let mut assertions_summary: Option<AssertionSummary> = None;

    let summary_res: Result<ResponseSummary, NuntioError> = match args.output {
        OutputFormat::Body if !needs_post_processing => {
            write_body_response(&mut stream, &mut stdout).await
        }
        OutputFormat::Jsonl => {
            let mut captured = Vec::new();
            let capture_opt = if !plan.assertions.is_empty() || plan.redirect.is_some() {
                Some(&mut captured)
            } else {
                None
            };
            match write_cli_jsonl_response_with_capture(
                &mut stream,
                &mut stdout,
                capture_opt,
                Some(&req_scrubber),
            )
            .await
            {
                Ok(summary) => {
                    let final_head = stream.head();
                    if !plan.assertions.is_empty() {
                        let target = AssertionTarget {
                            status: final_head.status,
                            duration_ms: summary.timing.total_ms,
                            headers: &final_head.headers,
                            trailers: &final_head.trailers,
                            body: &captured,
                        };
                        assertions_summary = Some(run_assertions_with_scrubber(
                            &plan.assertions,
                            &target,
                            Some(&req_scrubber),
                        ));
                    }
                    if let Some(redir) = &plan.redirect {
                        apply_redirect(redir, &captured)?;
                    }
                    Ok(summary)
                }
                Err(err) => Err(err),
            }
        }
        OutputFormat::Body | OutputFormat::Json => {
            let mut raw_body = Vec::new();
            let read_res: Result<(), NuntioError> = loop {
                match stream.next_chunk().await {
                    Ok(Some(chunk)) => raw_body.extend_from_slice(&chunk),
                    Ok(None) => break Ok(()),
                    Err(err) => break Err(err.into()),
                }
            };
            match read_res {
                Err(err) => Err(err),
                Ok(()) => {
                    let final_head = stream.head().clone();
                    let timing = stream.timing();
                    if !plan.assertions.is_empty() {
                        let target = AssertionTarget {
                            status: final_head.status,
                            duration_ms: timing.total_ms,
                            headers: &final_head.headers,
                            trailers: &final_head.trailers,
                            body: &raw_body,
                        };
                        assertions_summary = Some(run_assertions_with_scrubber(
                            &plan.assertions,
                            &target,
                            Some(&req_scrubber),
                        ));
                    }

                    if let Some(redir) = &plan.redirect {
                        apply_redirect(redir, &raw_body)?;
                    }

                    let display_body = if let Some(expr) = &plan.jq_filter {
                        let out =
                            run_jq_filter(expr, &raw_body, JqFilterOptions::default(), cancel_rx)
                                .await?;
                        out.stdout.into_bytes()
                    } else {
                        raw_body
                    };

                    match args.output {
                        OutputFormat::Body => {
                            stdout
                                .write_all(&display_body)
                                .map_err(|e| NuntioError::Output(e.to_string()))?;
                            stdout
                                .flush()
                                .map_err(|e| NuntioError::Output(e.to_string()))?;
                            Ok(ResponseSummary {
                                status: final_head.status,
                                body_bytes: stream.body_bytes(),
                                timing,
                            })
                        }
                        OutputFormat::Json => write_json_from_buffered(
                            resolved,
                            &final_head,
                            timing,
                            display_body,
                            assertions_summary.as_ref(),
                            &mut stdout,
                        ),
                        OutputFormat::Jsonl => unreachable!(),
                    }
                }
            }
        }
    };

    signal_task.abort();

    // Read finalized head AFTER draining the stream so server-streaming gRPC terminal status
    // and trailers are accurately persisted to history and used for exit-code evaluation.
    let head = stream.head().clone();
    let resp_headers_opt = if effective.store_headers.value {
        Some(
            head.all_metadata()
                .map(|h| {
                    (
                        h.name.clone(),
                        redact_metadata_value(&h.name, &h.canonical_text(), Some(&req_scrubber)),
                    )
                })
                .collect::<Vec<_>>(),
        )
    } else {
        None
    };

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
                status: head.http_status(),
                grpc_status: head.grpc_status().map(|c| c.as_u16()),
                http_version: if head.http_version.is_empty() {
                    None
                } else {
                    Some(head.http_version.clone())
                },
                headers_ms: Some(head.headers_ms),
                total_ms: Some(timing.total_ms),
                received_bytes: stream.body_bytes(),
                completion_state: comp,
                error_category: err_cat,
                error_message: err_msg,
                is_sse: head.is_sse,
                request_headers: req_headers_opt,
                response_headers: resp_headers_opt,
                request_body: None,
                response_body: None,
                assertions: assertions_summary.clone(),
            },
            effective.max_payload_bytes.value,
        );
    }

    let summary = summary_res?;

    // For non-OK gRPC responses in `--output body` mode, emit human-readable status and
    // sanitized message to stderr without contaminating machine-readable stdout.
    if args.output == OutputFormat::Body
        && head.protocol == Protocol::Grpc
        && !head.status.is_success()
    {
        match head.grpc_message() {
            Some(msg) if !msg.is_empty() => {
                let _ = writeln!(io::stderr(), "{}: {msg}", head.status.display_name());
            }
            _ => {
                let _ = writeln!(io::stderr(), "{}", head.status.display_name());
            }
        }
    }

    if let Some(ref assert_sum) = assertions_summary
        && !assert_sum.all_passed()
    {
        report_assertion_failures(assert_sum, None);
        return Err(NuntioError::AssertionFailed {
            passed: assert_sum.passed,
            failed: assert_sum.failed,
            total: assert_sum.total,
        });
    }

    if args.fail_on_http_error && summary.status.should_fail_on_status() {
        return Err(NuntioError::status_error(
            summary.status,
            head.grpc_message().map(str::to_string),
        ));
    }

    Ok(())
}

async fn run_load_command(args: LoadArgs) -> Result<(), NuntioError> {
    let (file_path, file_line) =
        parse_file_location(&args.file).map_err(NuntioError::InvalidArgument)?;
    let content = fs::read_to_string(&file_path).map_err(|e| NuntioError::Io {
        path: file_path.clone(),
        message: format!("failed to read request file: {e}"),
    })?;
    let doc = parse_document(&content);

    let find_block_idx = |target: &nuntio::document::RequestBlock| -> Option<usize> {
        doc.blocks.iter().position(|b| std::ptr::eq(b, target))
    };

    let selector_opt = match (&args.selector, file_line) {
        (Some(sel), _) => Some(sel.as_str()),
        (None, Some(line)) => {
            if let Some(plan) = doc
                .plans
                .iter()
                .find(|p| line >= p.start_line && line <= p.end_line)
                .cloned()
            {
                return execute_cli_load(args, file_path, doc, plan, None).await;
            }
            let sel = RequestSelector::Line(line);
            let block_ref = select_request(&doc, &sel, &file_path)?;
            let idx = find_block_idx(block_ref);
            let block = block_ref.clone();
            return execute_cli_load(args, file_path, doc, block, idx).await;
        }
        (None, None) => None,
    };

    if let Some(sel_str) = selector_opt {
        if let Some(plan) = doc
            .plans
            .iter()
            .find(|p| {
                p.name.as_deref() == Some(sel_str)
                    || p.explicit_name.as_deref() == Some(sel_str)
                    || p.heading.as_deref() == Some(sel_str)
                    || p.metadata
                        .get("scenario")
                        .and_then(|v| v.first())
                        .and_then(|e| e.value.split_whitespace().next())
                        == Some(sel_str)
            })
            .cloned()
        {
            return execute_cli_load(args, file_path, doc, plan, None).await;
        }
        let parsed_sel = if let Some(l) = sel_str.strip_prefix(':') {
            let num: usize = l.parse().map_err(|_| {
                NuntioError::InvalidArgument(format!("invalid line selector '{sel_str}'"))
            })?;
            RequestSelector::Line(num)
        } else {
            RequestSelector::Positional(sel_str.to_string())
        };
        if let RequestSelector::Line(l) = parsed_sel
            && let Some(plan) = doc
                .plans
                .iter()
                .find(|p| l >= p.start_line && l <= p.end_line)
                .cloned()
        {
            return execute_cli_load(args, file_path, doc, plan, None).await;
        }
        let block_ref = select_request(&doc, &parsed_sel, &file_path)?;
        let idx = find_block_idx(block_ref);
        let block = block_ref.clone();
        return execute_cli_load(args, file_path, doc, block, idx).await;
    }

    let load_reqs: Vec<(usize, &nuntio::document::RequestBlock)> = doc
        .executable_blocks()
        .into_iter()
        .filter(|(_, b)| b.metadata.contains_key("load"))
        .collect();
    if load_reqs.len() == 1 && doc.plans.is_empty() {
        let (idx, blk) = (load_reqs[0].0, load_reqs[0].1.clone());
        return execute_cli_load(args, file_path, doc, blk, Some(idx)).await;
    }
    if doc.plans.len() == 1 && load_reqs.is_empty() {
        let plan = doc.plans[0].clone();
        return execute_cli_load(args, file_path, doc, plan, None).await;
    }
    let block_ref = select_request(&doc, &RequestSelector::Single, &file_path)?;
    let idx = find_block_idx(block_ref);
    let block = block_ref.clone();
    execute_cli_load(args, file_path, doc, block, idx).await
}

fn run_openapi_command(cmd: OpenApiCommand) -> Result<(), NuntioError> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match cmd {
        OpenApiCommand::List { spec, json } => {
            let spec_path = match spec {
                Some(p) => p,
                None => nuntio::openapi::discover_spec_path(&cwd, None, None).ok_or_else(|| {
                    NuntioError::InvalidArgument(
                        "no OpenAPI/Swagger spec found in current directory (pass an explicit path)"
                            .to_string(),
                    )
                })?,
            };
            let parsed = nuntio::openapi::load_spec_file(&spec_path)?;
            if json {
                let out = serde_json::to_string_pretty(&parsed).map_err(|e| {
                    NuntioError::InvalidArgument(format!("failed serializing OpenAPI spec: {e}"))
                })?;
                println!("{out}");
            } else {
                println!(
                    "{} {} ({}) — {} endpoint(s)",
                    parsed.title,
                    parsed.version,
                    parsed.source_path.display(),
                    parsed.endpoints.len()
                );
                for ep in &parsed.endpoints {
                    let dep = if ep.deprecated { " [deprecated]" } else { "" };
                    let sum = if ep.summary.is_empty() {
                        String::new()
                    } else {
                        format!("  — {}", ep.summary)
                    };
                    println!("  {:<7} {}{dep}{sum}", ep.method, ep.path);
                }
            }
            Ok(())
        }
        OpenApiCommand::Generate {
            spec,
            filter,
            base_var,
        } => {
            let spec_path = match spec {
                Some(p) => p,
                None => nuntio::openapi::discover_spec_path(&cwd, None, None).ok_or_else(|| {
                    NuntioError::InvalidArgument(
                        "no OpenAPI/Swagger spec found in current directory (pass an explicit path)"
                            .to_string(),
                    )
                })?,
            };
            let parsed = nuntio::openapi::load_spec_file(&spec_path)?;
            let q = filter.as_deref().unwrap_or("").trim().to_ascii_lowercase();
            let snippets: Vec<String> = parsed
                .endpoints
                .iter()
                .filter(|ep| {
                    q.is_empty()
                        || ep.method.to_ascii_lowercase().contains(&q)
                        || ep.path.to_ascii_lowercase().contains(&q)
                        || ep.summary.to_ascii_lowercase().contains(&q)
                        || ep
                            .operation_id
                            .as_deref()
                            .is_some_and(|op| op.to_ascii_lowercase().contains(&q))
                        || ep.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q))
                })
                .map(|ep| ep.to_http_snippet(base_var))
                .collect();
            if snippets.is_empty() {
                return Err(NuntioError::InvalidArgument(
                    "no OpenAPI endpoints matched the given filter".to_string(),
                ));
            }
            println!("{}", snippets.join("\n\n"));
            Ok(())
        }
    }
}

async fn execute_cli_load(
    args: LoadArgs,
    file_path: PathBuf,
    doc: nuntio::document::ParsedDocument,
    target_block: nuntio::document::RequestBlock,
    target_block_index: Option<usize>,
) -> Result<(), NuntioError> {
    let base_dir = file_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let env_name = args.env.as_deref().unwrap_or("dev");
    let resolved_env = resolve_env(&base_dir, env_name, None)?;

    let mut prompt_values = BTreeMap::new();
    for raw_kv in &args.vars {
        let Some((k, v)) = raw_kv.split_once('=') else {
            return Err(NuntioError::InvalidArgument(format!(
                "invalid --var '{raw_kv}'; expected KEY=VALUE"
            )));
        };
        prompt_values.insert(k.trim().to_string(), v.to_string());
    }

    let duration_ms =
        match &args.duration {
            Some(raw) => Some(parse_load_duration_ms(raw, 1000.0).ok_or_else(|| {
                NuntioError::InvalidArgument(format!("invalid --duration '{raw}'"))
            })?),
            None => None,
        };
    let timeout_ms =
        match &args.timeout {
            Some(raw) => Some(parse_load_duration_ms(raw, 1.0).ok_or_else(|| {
                NuntioError::InvalidArgument(format!("invalid --timeout '{raw}'"))
            })?),
            None => None,
        };
    let overrides = LoadOptionsOverride {
        requests: args.requests,
        concurrency: args.concurrency,
        duration_ms,
        timeout_ms,
    };

    let transport_mode: TransportMode = args
        .transport
        .map(Into::into)
        .unwrap_or(TransportMode::Native);

    let prepared = prepare_load_test(
        &file_path,
        doc,
        resolved_env,
        &target_block,
        target_block_index,
        &overrides,
        transport_mode,
        prompt_values,
    )?;

    let executor = std::sync::Arc::new(match transport_mode {
        TransportMode::Native => Executor::new()?,
        TransportMode::Curl => Executor::with_curl(CurlTransport::default()),
    });
    let (cancel, _cancel_rx) = CancelHandle::new();
    let cancel_for_signal = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel_for_signal.cancel();
        }
    });

    let (tx, mut rx) = tokio::sync::mpsc::channel::<nuntio::load::LoadProgressUpdate>(16);
    let show_stderr_progress = args.output == LoadOutputFormat::Text && io::stderr().is_terminal();
    let progress_task = tokio::spawn(async move {
        while let Some(upd) = rx.recv().await {
            if show_stderr_progress && upd.state == nuntio::load::LoadRunState::Running {
                let prog = match upd.target_iterations {
                    Some(t) => format!("{}/{t}", upd.completed_iterations),
                    None => format!("{} iters", upd.completed_iterations),
                };
                let _ = write!(
                    io::stderr(),
                    "\r  … running {prog} · {:.1} req/s · {:.1}% ok",
                    upd.report.rps,
                    upd.report.success_rate
                );
                let _ = io::stderr().flush();
            }
        }
        if show_stderr_progress {
            let _ = writeln!(io::stderr());
        }
    });

    let final_update = run_load_test(prepared, executor, cancel, Some(tx)).await;
    let _ = progress_task.await;

    match args.output {
        LoadOutputFormat::Json => {
            let json = serde_json::to_string_pretty(&final_update).map_err(|e| {
                NuntioError::InvalidArgument(format!("failed serializing load report: {e}"))
            })?;
            println!("{json}");
        }
        LoadOutputFormat::Text => {
            println!("{}", format_load_report(&final_update));
        }
    }

    if final_update.state == nuntio::load::LoadRunState::Cancelled {
        return Err(NuntioError::Cancelled);
    }
    if final_update.report.assert_failed > 0 {
        return Err(NuntioError::AssertionFailed {
            passed: final_update.report.succeeded,
            failed: final_update.report.assert_failed,
            total: final_update.report.total,
        });
    }
    if final_update.report.failed > 0 {
        return Err(NuntioError::http_status(500));
    }
    Ok(())
}

fn validate_effective_grpc_schema(
    request: &nuntio::resolver::ResolvedRequest,
    block: &nuntio::document::RequestBlock,
    cli_proto_imports: &[PathBuf],
    source_path: &Path,
) -> Result<(), NuntioError> {
    let Some(schema) = request.grpc_schema() else {
        return Ok(());
    };
    if !schema.proto_files.is_empty() {
        return Ok(());
    }
    if let Some(first) = block
        .metadata
        .get("proto-import")
        .and_then(|entries| entries.first())
    {
        return Err(NuntioError::Resolution {
            path: source_path.to_path_buf(),
            line: Some(first.line),
            field: "# @proto-import".to_string(),
            detail: "# @proto-import requires at least one .proto file (# @proto or --proto)"
                .to_string(),
        });
    }
    if !cli_proto_imports.is_empty() {
        return Err(NuntioError::InvalidArgument(
            "--proto-import requires at least one .proto file (# @proto or --proto)".to_string(),
        ));
    }
    Ok(())
}

async fn run_grpc_command(cmd: GrpcCommand) -> Result<(), NuntioError> {
    match cmd {
        GrpcCommand::Introspect(args) => run_grpc_introspect(args).await,
    }
}

#[cfg(not(feature = "grpc"))]
async fn run_grpc_introspect(_args: GrpcIntrospectArgs) -> Result<(), NuntioError> {
    Err(NuntioError::Transport(
        nuntio::transport::TransportError::new(
            nuntio::transport::TransportErrorKind::FeatureUnavailable,
            nuntio::grpc::GRPC_FEATURE_DISABLED_MESSAGE,
        ),
    ))
}

#[cfg(feature = "grpc")]
async fn run_grpc_introspect(args: GrpcIntrospectArgs) -> Result<(), NuntioError> {
    use std::io::Read;
    use std::time::Duration;

    use nuntio::grpc::GrpcTransport;
    use nuntio::grpc::introspect::{IntrospectParams, format_introspect_text, introspect_grpc};

    let default_timeout = args.timeout.unwrap_or_else(|| Duration::from_secs(5));
    let params = if args.stdio {
        let mut raw = String::new();
        io::stdin()
            .read_to_string(&mut raw)
            .map_err(|e| NuntioError::InvalidArgument(format!("failed reading stdin: {e}")))?;
        IntrospectParams::from_stdio_json(&raw, default_timeout)?
    } else {
        let mut metadata = Vec::with_capacity(args.metadata.len());
        for entry in &args.metadata {
            let Some((k, v)) = entry.split_once(':') else {
                return Err(NuntioError::InvalidArgument(format!(
                    "invalid --metadata value '{entry}': expected 'key: value'"
                )));
            };
            metadata.push((k.trim().to_string(), v.trim().to_string()));
        }
        IntrospectParams {
            target: args.target,
            metadata,
            schema: GrpcSchemaConfig {
                proto_files: args.proto_files,
                import_paths: args.proto_imports,
                protoset_files: args.protoset_files,
            },
            service: args.service,
            timeout: default_timeout,
        }
    };

    let (cancel_handle, cancel_rx) = CancelHandle::new();
    let cancel_task = spawn_cancel_listener(cancel_handle);

    let transport = GrpcTransport::new();
    let res = introspect_grpc(&transport, &params, cancel_rx).await;
    cancel_task.abort();

    let schema = res?;
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    if args.stdio || args.json {
        serde_json::to_writer(&mut handle, &schema)
            .map_err(|e| NuntioError::Output(e.to_string()))?;
        writeln!(handle).map_err(|e| NuntioError::Output(e.to_string()))?;
    } else {
        write!(handle, "{}", format_introspect_text(&schema))
            .map_err(|e| NuntioError::Output(e.to_string()))?;
    }
    handle
        .flush()
        .map_err(|e| NuntioError::Output(e.to_string()))?;
    Ok(())
}
