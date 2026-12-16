use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::app::config::{EffectiveConfig, ProjectConfig};
use crate::app::environments::{GlobalEnvironmentsFile, resolve_env_with_provenance};
use crate::app::filters::{JqFilterOptions, run_jq_filter};
use crate::app::history::{
    ExecutionCompletion, ExecutionFinishInput, ExecutionStartInput, HistoryStore,
    PayloadCaptureInput, utf8_safe_prefix_len,
};
use crate::app::overrides::{RequestOverride, apply_overrides_to_block};
use crate::app::workspace::{WorkspaceDocument, WorkspaceRequest};
use crate::assertions::{AssertionSummary, AssertionTarget, run_assertions_with_scrubber};
use crate::chain::{
    ChainRecord, ChainStore, ExportedVar, SemanticRequestKey, extract_exported_variables,
};
use crate::curl::CurlTransport;
use crate::document::{ParsedDocument, RequestBlock};
use crate::error::NuntioError;
use crate::executor::{CancelHandle, ExecuteOptions, Executor};
use crate::output::apply_redirect;
use crate::protocol::{GrpcCode, Protocol, ResponseStatus};
use crate::redact::redact_metadata_value;
use crate::resolver::{ResolveContext, ResolvedRedirect, ResolvedRequest, resolve_request_plan};
use crate::sse_parser::{SseEvent, SseParser};
use crate::transport::{ResponseHead, ResponseHeader, TransportErrorKind, TransportMode};

/// Explicit execution lifecycle states (Section 29.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionPhase {
    Preparing,
    Connecting,
    Receiving,
    Streaming,
    Completed,
    Cancelled,
    Error(String),
}

impl ExecutionPhase {
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Preparing | Self::Connecting | Self::Receiving | Self::Streaming
        )
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Preparing => "PREPARING",
            Self::Connecting => "CONNECTING",
            Self::Receiving => "RECEIVING",
            Self::Streaming => "STREAMING",
            Self::Completed => "COMPLETED",
            Self::Cancelled => "CANCELLED",
            Self::Error(_) => "ERROR",
        }
    }
}

/// Immutable snapshot captured at execution launch so subsequent UI edits never mutate an in-flight run.
#[derive(Debug, Clone)]
pub struct ExecutionSnapshot {
    pub id: String,
    pub project_id: String,
    pub project_name: Option<String>,
    pub source_path: String,
    pub request_id: String,
    pub request_fingerprint: String,
    pub request_name: Option<String>,
    pub protocol: Protocol,
    pub method: String,
    pub sanitized_url: String,
    pub sanitized_request_headers: Vec<(String, String)>,
    pub environment: String,
    pub transport: TransportMode,
    pub started_at: DateTime<Utc>,
    pub had_overrides: bool,
}

/// Live or completed execution state held in application memory for inspection.
#[derive(Debug, Clone)]
pub struct LiveExecution {
    pub snapshot: ExecutionSnapshot,
    pub phase: ExecutionPhase,
    pub started_instant: Instant,
    /// Actual underlying HTTP status code when available (never synthesized for gRPC).
    pub status: Option<u16>,
    /// Protocol-aware application status (`Http(u16)` or `Grpc(GrpcCode)`).
    pub response_status: Option<ResponseStatus>,
    /// Sanitized server-provided gRPC status message (when present).
    pub grpc_message: Option<String>,
    pub http_version: Option<String>,
    pub headers_ms: Option<u64>,
    pub total_ms: Option<u64>,
    pub is_sse: bool,
    pub response_headers: Vec<ResponseHeader>,
    pub response_trailers: Vec<ResponseHeader>,
    pub received_bytes: u64,
    pub retained_body: Vec<u8>,
    pub body_truncated: bool,
    pub sse_events: VecDeque<SseEvent>,
    pub sse_dropped_events: u64,
    pub error_category: Option<String>,
    pub error_message: Option<String>,
    pub persisted: bool,
    pub persistence_warning: Option<String>,
    pub assertions: Option<AssertionSummary>,
    pub exported_vars: Vec<ExportedVar>,
    pub redirect_written: Option<PathBuf>,
    pub jq_applied: Option<(String, String)>,
    pub post_warnings: Vec<String>,
    /// Strictly true ONLY for completed, non-cancelled, non-errored in-session executions.
    pub eligible_for_dependency: bool,
}

impl LiveExecution {
    pub fn elapsed_ms(&self) -> u64 {
        self.total_ms.unwrap_or_else(|| {
            self.started_instant
                .elapsed()
                .as_millis()
                .min(u64::MAX as u128) as u64
        })
    }

    pub fn protocol(&self) -> Protocol {
        self.snapshot.protocol
    }

    pub fn is_grpc(&self) -> bool {
        self.snapshot.protocol == Protocol::Grpc
    }

    pub fn grpc_code(&self) -> Option<GrpcCode> {
        match self.response_status {
            Some(ResponseStatus::Grpc(code)) => Some(code),
            _ => None,
        }
    }

    /// Protocol-aware status string for response titles and stats (e.g. `200`, `gRPC OK (0)`).
    pub fn display_status(&self) -> Option<String> {
        match self.response_status {
            Some(ResponseStatus::Http(code)) => Some(code.to_string()),
            Some(status @ ResponseStatus::Grpc(_)) => Some(status.display_name()),
            None => self.status.map(|s| s.to_string()),
        }
    }

    /// Compact fixed-width status badge for execution lists.
    pub fn compact_status_badge(&self) -> String {
        if self.phase.is_active() {
            return format!("{:<9}", self.phase.label());
        }
        match self.response_status {
            Some(ResponseStatus::Http(code)) => format!("{code:<9}"),
            Some(ResponseStatus::Grpc(GrpcCode::Ok)) => "gRPC OK  ".to_string(),
            Some(ResponseStatus::Grpc(code)) => format!("gRPC {:<4}", code.as_u16()),
            None => match self.status {
                Some(code) => format!("{code:<9}"),
                None => format!("{:<9}", self.phase.label()),
            },
        }
    }

    pub fn is_success_status(&self) -> bool {
        match self.response_status {
            Some(s) => s.is_success(),
            None => self.status.is_some_and(|s| s < 400),
        }
    }
}

/// Events published asynchronously from background execution tasks to the UI event loop.
#[derive(Debug, Clone)]
pub enum ExecutionEvent {
    Headers {
        execution_id: String,
        head: ResponseHead,
    },
    DataUpdate {
        execution_id: String,
        received_bytes: u64,
        chunk: Vec<u8>,
        new_sse_events: Vec<SseEvent>,
    },
    Finished {
        execution_id: String,
        completion: ExecutionCompletion,
        total_ms: u64,
        received_bytes: u64,
        trailing_sse_event: Option<Box<SseEvent>>,
        error_category: Option<String>,
        error_message: Option<String>,
        persisted: bool,
        persistence_warning: Option<String>,
        assertions: Option<Box<AssertionSummary>>,
        exported_vars: Vec<ExportedVar>,
        chain_entry: Option<Box<(SemanticRequestKey, ChainRecord)>>,
        redirect_written: Option<PathBuf>,
        jq_applied: Option<(String, String)>,
        post_warnings: Vec<String>,
    },
}

/// Prepared immutable request ready for explicit dispatch (after validation & confirmation).
pub struct PreparedExecution {
    pub snapshot: ExecutionSnapshot,
    pub resolved: ResolvedRequest,
    pub assertions: Vec<String>,
    pub redirect: Option<ResolvedRedirect>,
    pub jq_filter: Option<String>,
    pub semantic_key: Option<SemanticRequestKey>,
    pub parsed_doc: Option<ParsedDocument>,
    pub raw_block: Option<RequestBlock>,
    pub options: ExecuteOptions,
    pub max_capture_bytes: usize,
    pub max_sse_events: usize,
    pub persist_history: bool,
    pub store_headers: bool,
    pub store_request_body: bool,
    pub store_response_body: bool,
    pub max_payload_bytes: u64,
}

#[allow(clippy::too_many_arguments)]
pub fn prepare_execution(
    project_id: &str,
    project_name: Option<String>,
    workspace_root: &std::path::Path,
    doc: &WorkspaceDocument,
    req: &WorkspaceRequest,
    env_name: &str,
    project_cfg: Option<&ProjectConfig>,
    global_envs: Option<&GlobalEnvironmentsFile>,
    global_envs_path: Option<&std::path::Path>,
    session_var_overrides: Option<&BTreeMap<String, String>>,
    request_override: Option<&RequestOverride>,
    effective_cfg: &EffectiveConfig,
    explicit_timeout: bool,
) -> Result<PreparedExecution, NuntioError> {
    prepare_execution_with_context(
        project_id,
        project_name,
        workspace_root,
        doc,
        req,
        env_name,
        project_cfg,
        global_envs,
        global_envs_path,
        session_var_overrides,
        request_override,
        None,
        None,
        effective_cfg,
        explicit_timeout,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn prepare_execution_with_context(
    project_id: &str,
    project_name: Option<String>,
    workspace_root: &std::path::Path,
    doc: &WorkspaceDocument,
    req: &WorkspaceRequest,
    env_name: &str,
    project_cfg: Option<&ProjectConfig>,
    global_envs: Option<&GlobalEnvironmentsFile>,
    global_envs_path: Option<&std::path::Path>,
    session_var_overrides: Option<&BTreeMap<String, String>>,
    request_override: Option<&RequestOverride>,
    chain_store: Option<&ChainStore>,
    prompt_values: Option<&BTreeMap<String, String>>,
    effective_cfg: &EffectiveConfig,
    explicit_timeout: bool,
) -> Result<PreparedExecution, NuntioError> {
    let effective_block = apply_overrides_to_block(&req.block, request_override);
    let request_dir = doc
        .abs_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    // Combine session variable overrides with any request-level variable overrides
    let mut combined_session_vars = session_var_overrides.cloned().unwrap_or_default();
    if let Some(ov) = request_override {
        for (k, v) in &ov.variable_overrides {
            combined_session_vars.insert(k.clone(), v.clone());
        }
    }

    let inspected = resolve_env_with_provenance(
        workspace_root,
        &request_dir,
        env_name,
        project_cfg,
        global_envs,
        global_envs_path,
        None,
        if combined_session_vars.is_empty() {
            None
        } else {
            Some(&combined_session_vars)
        },
        None,
    )?;
    let core_env = inspected.to_core_env();

    // Ensure session overrides beat in-file `@var` definitions too by injecting into block vars
    let mut final_block = effective_block;
    for (k, v) in &combined_session_vars {
        final_block.variables.push(crate::document::VariableEntry {
            name: k.clone(),
            value: v.clone(),
            line: req.block.icon_line,
        });
    }

    let mode = effective_cfg.transport.value;
    let resolve_ctx = ResolveContext {
        mode,
        chain_store,
        prompt_values,
        preview_mode: false,
    };
    let plan = resolve_request_plan(
        &doc.parsed,
        &final_block,
        &core_env,
        &doc.abs_path,
        &resolve_ctx,
    )?;

    if plan.request.protocol() == Protocol::Grpc
        && final_block
            .metadata
            .get("proto-import")
            .is_some_and(|v| !v.is_empty())
        && plan
            .request
            .grpc_schema()
            .is_none_or(|s| s.proto_files.is_empty())
    {
        return Err(NuntioError::Resolution {
            path: doc.abs_path.clone(),
            line: Some(req.block.icon_line),
            field: "# @proto-import".to_string(),
            detail: "# @proto-import requires at least one .proto file (# @proto)".to_string(),
        });
    }

    let scrubber = plan.request.secret_scrubber();
    let sanitized_request_headers = plan
        .request
        .headers
        .iter()
        .map(|h| {
            (
                h.name.clone(),
                redact_metadata_value(&h.name, &h.value, Some(&scrubber)),
            )
        })
        .collect();

    let snapshot = ExecutionSnapshot {
        id: Uuid::new_v4().to_string(),
        project_id: project_id.to_string(),
        project_name,
        source_path: req.identity.source_rel_path.clone(),
        request_id: req.identity.stable_id.clone(),
        request_fingerprint: req.identity.semantic_fingerprint.clone(),
        request_name: final_block.name.clone().or_else(|| Some(req.label.clone())),
        protocol: plan.request.protocol(),
        method: plan.request.method_label().to_string(),
        sanitized_url: plan.request.redacted_target(),
        sanitized_request_headers,
        environment: env_name.to_string(),
        transport: mode,
        started_at: Utc::now(),
        had_overrides: request_override.is_some_and(|o| !o.is_empty()),
    };

    let semantic_key = if request_override.is_none_or(RequestOverride::is_empty) {
        Some(SemanticRequestKey::from_doc(
            &doc.parsed,
            req.block_index,
            &doc.abs_path,
        ))
    } else {
        None
    };

    Ok(PreparedExecution {
        snapshot,
        resolved: plan.request,
        assertions: plan.assertions,
        redirect: plan.redirect,
        jq_filter: plan.jq_filter,
        semantic_key,
        parsed_doc: Some(doc.parsed.clone()),
        raw_block: Some(req.block.clone()),
        options: ExecuteOptions {
            timeout: effective_cfg.timeout.value,
            enforce_timeout_on_sse: explicit_timeout,
        },
        max_capture_bytes: usize::try_from(effective_cfg.stream_max_capture_bytes.value)
            .unwrap_or(4 * 1024 * 1024),
        max_sse_events: effective_cfg.stream_max_events.value,
        persist_history: effective_cfg.history_enabled.value,
        store_headers: effective_cfg.store_headers.value,
        store_request_body: effective_cfg.store_request_body.value,
        store_response_body: effective_cfg.store_response_body.value,
        max_payload_bytes: effective_cfg.max_payload_bytes.value,
    })
}

/// Shared execution runner managing reusable executors and per-execution cancellation handles.
pub struct ExecutionService {
    native_executor: Executor,
    curl_executor: Executor,
    history: Option<Arc<Mutex<HistoryStore>>>,
}

impl ExecutionService {
    pub fn new(history: Option<Arc<Mutex<HistoryStore>>>) -> Result<Self, NuntioError> {
        Ok(Self {
            native_executor: Executor::new()?,
            curl_executor: Executor::with_curl(CurlTransport::default()),
            history,
        })
    }

    pub fn with_native_executor(
        native_executor: Executor,
        history: Option<Arc<Mutex<HistoryStore>>>,
    ) -> Self {
        Self {
            native_executor,
            curl_executor: Executor::with_curl(CurlTransport::default()),
            history,
        }
    }

    /// Spawn an explicit asynchronous execution task returning its initial `LiveExecution`
    /// state and dedicated `CancelHandle`. Streams updates on `event_tx` with coalescing.
    pub fn spawn(
        &self,
        prepared: PreparedExecution,
        event_tx: mpsc::Sender<ExecutionEvent>,
    ) -> (LiveExecution, CancelHandle) {
        let (cancel_handle, cancel_rx) = CancelHandle::new();
        let exec_id = prepared.snapshot.id.clone();

        let live = LiveExecution {
            snapshot: prepared.snapshot.clone(),
            phase: ExecutionPhase::Connecting,
            started_instant: Instant::now(),
            status: None,
            response_status: None,
            grpc_message: None,
            http_version: None,
            headers_ms: None,
            total_ms: None,
            is_sse: false,
            response_headers: Vec::new(),
            response_trailers: Vec::new(),
            received_bytes: 0,
            retained_body: Vec::new(),
            body_truncated: false,
            sse_events: VecDeque::new(),
            sse_dropped_events: 0,
            error_category: None,
            error_message: None,
            persisted: false,
            persistence_warning: None,
            assertions: None,
            exported_vars: Vec::new(),
            redirect_written: None,
            jq_applied: None,
            post_warnings: Vec::new(),
            eligible_for_dependency: false,
        };

        let executor = match prepared.snapshot.transport {
            TransportMode::Native => self.native_executor.clone(),
            TransportMode::Curl => self.curl_executor.clone(),
        };
        let history = self.history.clone();

        tokio::spawn(async move {
            let started_instant = Instant::now();
            let mut persistence_warning: Option<String> = None;
            let mut started_persisted = false;

            if prepared.persist_history
                && let Some(store_arc) = &history
            {
                let start_input = ExecutionStartInput {
                    id: prepared.snapshot.id.clone(),
                    project_id: prepared.snapshot.project_id.clone(),
                    project_name: prepared.snapshot.project_name.clone(),
                    source_path: prepared.snapshot.source_path.clone(),
                    request_id: prepared.snapshot.request_id.clone(),
                    request_fingerprint: prepared.snapshot.request_fingerprint.clone(),
                    request_name: prepared.snapshot.request_name.clone(),
                    protocol: prepared.resolved.protocol(),
                    method: prepared.snapshot.method.clone(),
                    sanitized_url: prepared.snapshot.sanitized_url.clone(),
                    environment: prepared.snapshot.environment.clone(),
                    transport: match prepared.snapshot.transport {
                        TransportMode::Native => "native".to_string(),
                        TransportMode::Curl => "curl".to_string(),
                    },
                    started_at: prepared.snapshot.started_at.to_rfc3339(),
                };
                match store_arc.lock() {
                    Ok(mut store) => match store.record_start(&start_input) {
                        Ok(()) => started_persisted = true,
                        Err(e) => {
                            persistence_warning = Some(format!("history unavailable: {e}"));
                        }
                    },
                    Err(_) => {
                        persistence_warning = Some("history store lock poisoned".to_string());
                    }
                }
            }

            let mut stream = match executor
                .execute(&prepared.resolved, prepared.options, cancel_rx.clone())
                .await
            {
                Ok(s) => s,
                Err(err) => {
                    let total_ms =
                        started_instant.elapsed().as_millis().min(u64::MAX as u128) as u64;
                    let completion = if err.kind == TransportErrorKind::Cancelled {
                        ExecutionCompletion::Cancelled
                    } else {
                        ExecutionCompletion::Error
                    };
                    let mut persisted = false;
                    if started_persisted
                        && let Some(store_arc) = &history
                        && let Ok(mut store) = store_arc.lock()
                    {
                        let finish = ExecutionFinishInput {
                            id: exec_id.clone(),
                            completed_at: Utc::now().to_rfc3339(),
                            status: None,
                            grpc_status: None,
                            http_version: None,
                            headers_ms: None,
                            total_ms: Some(total_ms),
                            received_bytes: 0,
                            completion_state: completion,
                            error_category: Some(err.kind.code().to_string()),
                            error_message: Some(err.message.clone()),
                            is_sse: false,
                            request_headers: if prepared.store_headers {
                                Some(
                                    prepared
                                        .resolved
                                        .headers
                                        .iter()
                                        .map(|h| (h.name.clone(), h.value.clone()))
                                        .collect(),
                                )
                            } else {
                                None
                            },
                            response_headers: None,
                            request_body: None,
                            response_body: None,
                            assertions: None,
                        };
                        match store.record_finish(&finish, prepared.max_payload_bytes) {
                            Ok(()) => persisted = true,
                            Err(e) => persistence_warning = Some(e.to_string()),
                        }
                    }

                    let _ = event_tx
                        .send(ExecutionEvent::Finished {
                            execution_id: exec_id,
                            completion,
                            total_ms,
                            received_bytes: 0,
                            trailing_sse_event: None,
                            error_category: Some(err.kind.code().to_string()),
                            error_message: Some(err.message),
                            persisted,
                            persistence_warning,
                            assertions: None,
                            exported_vars: Vec::new(),
                            chain_entry: None,
                            redirect_written: None,
                            jq_applied: None,
                            post_warnings: Vec::new(),
                        })
                        .await;
                    return;
                }
            };

            let head = stream.head().clone();
            let _ = event_tx
                .send(ExecutionEvent::Headers {
                    execution_id: exec_id.clone(),
                    head: head.clone(),
                })
                .await;

            let mut sse_parser = if head.is_sse {
                Some(SseParser::new())
            } else {
                None
            };
            let need_full_body = !head.is_sse
                && (!prepared.assertions.is_empty()
                    || prepared.redirect.is_some()
                    || prepared.jq_filter.is_some()
                    || prepared.semantic_key.is_some());
            let mut full_body: Vec<u8> = Vec::new();
            let full_body_limit = prepared.max_capture_bytes.max(8 * 1024 * 1024);

            let mut captured_for_db: Vec<u8> = Vec::new();
            let mut captured_truncated = false;
            let db_limit = usize::try_from(prepared.max_payload_bytes).unwrap_or(1024 * 1024);

            // Coalesce rapid chunks so high-frequency bursts never overwhelm the TUI channel
            let mut pending_chunk: Vec<u8> = Vec::new();
            let mut pending_sse: Vec<SseEvent> = Vec::new();
            let mut last_flush = Instant::now();
            let coalesce_window = Duration::from_millis(24);

            let (completion, error_category, error_message) = loop {
                match stream.next_chunk().await {
                    Ok(Some(chunk)) => {
                        if chunk.is_empty() {
                            continue;
                        }
                        if need_full_body && full_body.len() < full_body_limit {
                            let take = (full_body_limit - full_body.len()).min(chunk.len());
                            full_body.extend_from_slice(&chunk[..take]);
                        }
                        if prepared.store_response_body {
                            if captured_for_db.len() < db_limit {
                                let take = (db_limit - captured_for_db.len()).min(chunk.len());
                                captured_for_db.extend_from_slice(&chunk[..take]);
                                if take < chunk.len() {
                                    captured_truncated = true;
                                }
                            } else {
                                captured_truncated = true;
                            }
                        }

                        if let Some(parser) = &mut sse_parser {
                            let elapsed_ms =
                                started_instant.elapsed().as_millis().min(u64::MAX as u128) as u64;
                            pending_sse.extend(parser.push_chunk(&chunk, elapsed_ms));
                        }
                        pending_chunk.extend_from_slice(&chunk);

                        if last_flush.elapsed() >= coalesce_window
                            || pending_chunk.len() >= 16 * 1024
                            || !pending_sse.is_empty()
                        {
                            let _ = event_tx
                                .send(ExecutionEvent::DataUpdate {
                                    execution_id: exec_id.clone(),
                                    received_bytes: stream.body_bytes(),
                                    chunk: std::mem::take(&mut pending_chunk),
                                    new_sse_events: std::mem::take(&mut pending_sse),
                                })
                                .await;
                            last_flush = Instant::now();
                        }
                    }
                    Ok(None) => {
                        break (ExecutionCompletion::Closed, None, None);
                    }
                    Err(err) => {
                        let comp = if err.kind == TransportErrorKind::Cancelled {
                            ExecutionCompletion::Cancelled
                        } else {
                            ExecutionCompletion::Error
                        };
                        break (comp, Some(err.kind.code().to_string()), Some(err.message));
                    }
                }
            };

            if !pending_chunk.is_empty() || !pending_sse.is_empty() {
                let _ = event_tx
                    .send(ExecutionEvent::DataUpdate {
                        execution_id: exec_id.clone(),
                        received_bytes: stream.body_bytes(),
                        chunk: pending_chunk,
                        new_sse_events: pending_sse,
                    })
                    .await;
            }

            // Refresh `head` AFTER draining the stream so server-streaming gRPC terminal status
            // and trailers are authoritative for assertions, chaining, and history persistence.
            let head = stream.head().clone();
            let timing = stream.timing();
            let received_bytes = stream.body_bytes();
            let trailing_sse_event = sse_parser.as_mut().and_then(|p| p.finish(timing.total_ms));

            // Post-response processors on clean Closed completion (assertions -> exports -> redirect -> # @jq)
            let mut assertions_summary: Option<AssertionSummary> = None;
            let mut exported_vars: Vec<ExportedVar> = Vec::new();
            let mut chain_entry: Option<(SemanticRequestKey, ChainRecord)> = None;
            let mut redirect_written: Option<PathBuf> = None;
            let mut jq_applied: Option<(String, String)> = None;
            let mut post_warnings: Vec<String> = Vec::new();

            if completion == ExecutionCompletion::Closed && !head.is_sse {
                if !prepared.assertions.is_empty() {
                    let scrubber = prepared.resolved.secret_scrubber();
                    let target = AssertionTarget {
                        status: head.status,
                        duration_ms: timing.total_ms,
                        headers: &head.headers,
                        trailers: &head.trailers,
                        body: &full_body,
                    };
                    assertions_summary = Some(run_assertions_with_scrubber(
                        &prepared.assertions,
                        &target,
                        Some(&scrubber),
                    ));
                }

                let record = ChainRecord::from_completed_with_trailers(
                    prepared.resolved.method_label().to_string(),
                    prepared.resolved.target_display(),
                    prepared
                        .resolved
                        .headers
                        .iter()
                        .map(|h| (h.name.clone(), h.value.clone()))
                        .collect(),
                    prepared.resolved.body.clone(),
                    head.status,
                    head.headers.clone(),
                    head.trailers.clone(),
                    full_body.clone(),
                );

                if let (Some(doc), Some(blk)) = (&prepared.parsed_doc, &prepared.raw_block) {
                    exported_vars = extract_exported_variables(doc, blk, &record);
                }

                if let Some(key) = prepared.semantic_key {
                    chain_entry = Some((key, record));
                }

                if let Some(redir) = &prepared.redirect {
                    match apply_redirect(redir, &full_body) {
                        Ok(()) => redirect_written = Some(redir.path.clone()),
                        Err(err) => post_warnings.push(format!("redirect failed: {err}")),
                    }
                }

                if let Some(expr) = &prepared.jq_filter {
                    let (_c, rx) = CancelHandle::new();
                    match run_jq_filter(expr, &full_body, JqFilterOptions::default(), rx).await {
                        Ok(out) => jq_applied = Some((expr.clone(), out.stdout)),
                        Err(err) => post_warnings.push(format!("# @jq failed: {err}")),
                    }
                }
            }

            let mut persisted = false;
            if started_persisted
                && let Some(store_arc) = &history
                && let Ok(mut store) = store_arc.lock()
            {
                let req_body_input =
                    if prepared.store_request_body && !prepared.resolved.body.is_empty() {
                        let is_utf8 = std::str::from_utf8(&prepared.resolved.body).is_ok();
                        Some(PayloadCaptureInput {
                            total_bytes: prepared.resolved.body.len() as u64,
                            bytes: prepared.resolved.body.clone(),
                            truncated: false,
                            is_utf8,
                        })
                    } else {
                        None
                    };
                let resp_body_input = if prepared.store_response_body {
                    let is_utf8 = std::str::from_utf8(&captured_for_db).is_ok();
                    Some(PayloadCaptureInput {
                        bytes: captured_for_db,
                        total_bytes: received_bytes,
                        truncated: captured_truncated,
                        is_utf8,
                    })
                } else {
                    None
                };

                let scrubber = prepared.resolved.secret_scrubber();
                let finish = ExecutionFinishInput {
                    id: exec_id.clone(),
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
                    received_bytes,
                    completion_state: completion,
                    error_category: error_category.clone(),
                    error_message: error_message.clone(),
                    is_sse: head.is_sse,
                    request_headers: if prepared.store_headers {
                        Some(
                            prepared
                                .resolved
                                .headers
                                .iter()
                                .map(|h| {
                                    (
                                        h.name.clone(),
                                        crate::redact::redact_metadata_value(
                                            &h.name,
                                            &h.value,
                                            Some(&scrubber),
                                        ),
                                    )
                                })
                                .collect(),
                        )
                    } else {
                        None
                    },
                    response_headers: if prepared.store_headers {
                        Some(
                            head.all_metadata()
                                .map(|h| {
                                    (
                                        h.name.clone(),
                                        crate::redact::redact_metadata_value(
                                            &h.name,
                                            &h.canonical_text(),
                                            Some(&scrubber),
                                        ),
                                    )
                                })
                                .collect(),
                        )
                    } else {
                        None
                    },
                    request_body: req_body_input,
                    response_body: resp_body_input,
                    assertions: assertions_summary.clone(),
                };
                match store.record_finish(&finish, prepared.max_payload_bytes) {
                    Ok(()) => persisted = true,
                    Err(e) => persistence_warning = Some(e.to_string()),
                }
            }

            let _ = event_tx
                .send(ExecutionEvent::Finished {
                    execution_id: exec_id,
                    completion,
                    total_ms: timing.total_ms,
                    received_bytes,
                    trailing_sse_event: trailing_sse_event.map(Box::new),
                    error_category,
                    error_message,
                    persisted,
                    persistence_warning,
                    assertions: assertions_summary.map(Box::new),
                    exported_vars,
                    chain_entry: chain_entry.map(Box::new),
                    redirect_written,
                    jq_applied,
                    post_warnings,
                })
                .await;
        });

        (live, cancel_handle)
    }
}

/// Apply a bounded chunk append to a `LiveExecution`, keeping UTF-8 boundaries intact
/// when truncating text payloads.
pub fn append_bounded_body(exec: &mut LiveExecution, chunk: &[u8], max_capture_bytes: usize) {
    if chunk.is_empty() || exec.body_truncated {
        if !chunk.is_empty() {
            exec.body_truncated = true;
        }
        return;
    }
    let remaining = max_capture_bytes.saturating_sub(exec.retained_body.len());
    if chunk.len() <= remaining {
        exec.retained_body.extend_from_slice(chunk);
    } else {
        if remaining > 0 {
            let cut = if std::str::from_utf8(&exec.retained_body).is_ok() {
                utf8_safe_prefix_len(chunk, remaining)
            } else {
                remaining
            };
            exec.retained_body.extend_from_slice(&chunk[..cut]);
        }
        exec.body_truncated = true;
    }
}

/// Append parsed SSE events into a bounded ring buffer.
pub fn append_bounded_sse_events(
    exec: &mut LiveExecution,
    events: Vec<SseEvent>,
    max_events: usize,
) {
    let cap = max_events.max(1);
    for ev in events {
        if exec.sse_events.len() >= cap {
            exec.sse_events.pop_front();
            exec.sse_dropped_events += 1;
        }
        exec.sse_events.push_back(ev);
    }
}
