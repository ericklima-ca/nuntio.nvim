use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::app::paths::{AppPaths, ensure_private_dir, tighten_file_permissions};
use crate::assertions::AssertionSummary;
use crate::error::NuntioError;
use crate::protocol::{GrpcCode, Protocol, ResponseStatus};
use crate::redact::redact_metadata_value;

const CURRENT_SCHEMA_VERSION: i64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadCaptureState {
    Available,
    Truncated,
    NotRetained,
    Pruned,
    Unavailable,
}

impl PayloadCaptureState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Truncated => "truncated",
            Self::NotRetained => "not_retained",
            Self::Pruned => "pruned",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "available" => Self::Available,
            "truncated" => Self::Truncated,
            "not_retained" => Self::NotRetained,
            "pruned" => Self::Pruned,
            _ => Self::Unavailable,
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::Available => "Payload available",
            Self::Truncated => "Payload truncated",
            Self::NotRetained => "Payload not retained",
            Self::Pruned => "Payload removed by retention policy",
            Self::Unavailable => "Payload unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionCompletion {
    Running,
    Closed,
    Cancelled,
    Error,
    Interrupted,
}

impl ExecutionCompletion {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Closed => "closed",
            Self::Cancelled => "cancelled",
            Self::Error => "error",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "closed" => Self::Closed,
            "cancelled" => Self::Cancelled,
            "error" => Self::Error,
            "interrupted" => Self::Interrupted,
            _ => Self::Error,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadDirection {
    Request,
    Response,
}

impl PayloadDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Response => "response",
        }
    }

    fn file_suffix(self) -> &'static str {
        match self {
            Self::Request => "req",
            Self::Response => "resp",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredHeader {
    pub direction: String,
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionRecord {
    pub id: String,
    pub project_id: String,
    pub project_name: Option<String>,
    pub source_path: String,
    pub request_id: String,
    pub request_fingerprint: String,
    pub request_name: Option<String>,
    #[serde(default)]
    pub protocol: Protocol,
    pub method: String,
    pub sanitized_url: String,
    pub environment: String,
    pub transport: String,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grpc_status: Option<u16>,
    pub http_version: Option<String>,
    pub headers_ms: Option<u64>,
    pub total_ms: Option<u64>,
    pub received_bytes: u64,
    pub completion_state: ExecutionCompletion,
    pub error_category: Option<String>,
    pub error_message: Option<String>,
    pub is_sse: bool,
    pub request_body_state: PayloadCaptureState,
    pub response_body_state: PayloadCaptureState,
    pub headers_retained: bool,
    pub annotations: Option<String>,
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assertions: Option<AssertionSummary>,
}

impl ExecutionRecord {
    /// Persisted cross-session history records are NEVER automatically eligible
    /// as strict chaining dependencies (Section 13).
    pub fn eligible_for_dependency(&self) -> bool {
        false
    }

    /// Protocol-aware status string for human-readable history listings and detail views.
    pub fn display_status(&self) -> String {
        match self.protocol {
            Protocol::Http => self
                .status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "-".to_string()),
            Protocol::Grpc => self
                .grpc_status
                .map(|c| {
                    let code = GrpcCode::from_u16(c).unwrap_or(GrpcCode::Unknown);
                    ResponseStatus::Grpc(code).display_name()
                })
                .unwrap_or_else(|| "-".to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExecutionStartInput {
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
    pub environment: String,
    pub transport: String,
    pub started_at: String,
}

#[derive(Debug, Clone)]
pub struct ExecutionFinishInput {
    pub id: String,
    pub completed_at: String,
    pub status: Option<u16>,
    pub grpc_status: Option<u16>,
    pub http_version: Option<String>,
    pub headers_ms: Option<u64>,
    pub total_ms: Option<u64>,
    pub received_bytes: u64,
    pub completion_state: ExecutionCompletion,
    pub error_category: Option<String>,
    pub error_message: Option<String>,
    pub is_sse: bool,
    pub request_headers: Option<Vec<(String, String)>>,
    pub response_headers: Option<Vec<(String, String)>>,
    pub request_body: Option<PayloadCaptureInput>,
    pub response_body: Option<PayloadCaptureInput>,
    pub assertions: Option<AssertionSummary>,
}

#[derive(Debug, Clone)]
pub struct PayloadCaptureInput {
    pub bytes: Vec<u8>,
    pub total_bytes: u64,
    pub truncated: bool,
    pub is_utf8: bool,
}

#[derive(Debug, Clone)]
pub struct ExecutionDetail {
    pub record: ExecutionRecord,
    pub request_headers: Vec<StoredHeader>,
    pub response_headers: Vec<StoredHeader>,
    pub request_payload: Option<Vec<u8>>,
    pub response_payload: Option<Vec<u8>>,
}

#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    pub project_id: Option<String>,
    pub request_id: Option<String>,
    pub environment: Option<String>,
    pub protocol: Option<Protocol>,
    pub method: Option<String>,
    pub status: Option<u16>,
    pub grpc_status: Option<u16>,
    pub completion_state: Option<ExecutionCompletion>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub min_duration_ms: Option<u64>,
    pub max_duration_ms: Option<u64>,
    pub search: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct RetentionPolicy {
    pub retention_days: u32,
    pub max_entries: u64,
    pub max_storage_bytes: u64,
    pub max_payload_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PruneReport {
    pub deleted_executions: usize,
    pub pruned_payloads: usize,
    pub removed_orphan_files: usize,
    pub freed_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestFavorite {
    pub request_id: String,
    pub project_id: String,
    pub source_path: String,
    pub label: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedFilter {
    pub id: String,
    pub name: String,
    pub expression: String,
    pub dialect: String,
    pub scope: String,
    pub project_id: Option<String>,
    pub request_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPreferenceRecord {
    pub last_environment: Option<String>,
    pub last_request_id: Option<String>,
}

/// Shared SQLite operational store for execution history, favorites, saved filters, and preferences.
pub struct HistoryStore {
    conn: Connection,
    db_path: PathBuf,
    responses_dir: PathBuf,
}

impl HistoryStore {
    /// Open or initialize the SQLite history database lazily under `paths.data_dir`.
    pub fn open(paths: &AppPaths) -> Result<Self, NuntioError> {
        ensure_private_dir(&paths.data_dir)?;
        let db_path = paths.history_db();
        let responses_dir = paths.responses_dir();

        let conn = Connection::open(&db_path).map_err(|e| {
            NuntioError::Persistence(format!(
                "failed to open history database '{}': {e}",
                db_path.display()
            ))
        })?;
        tighten_file_permissions(&db_path);

        conn.busy_timeout(Duration::from_secs(5)).map_err(|e| {
            NuntioError::Persistence(format!("failed to configure SQLite busy timeout: {e}"))
        })?;

        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
        )
        .map_err(|e| {
            NuntioError::Persistence(format!("failed to configure SQLite pragmas: {e}"))
        })?;

        let mut store = Self {
            conn,
            db_path,
            responses_dir,
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn responses_dir(&self) -> &Path {
        &self.responses_dir
    }

    fn migrate(&mut self) -> Result<(), NuntioError> {
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at TEXT NOT NULL
                );",
            )
            .map_err(|e| {
                NuntioError::Persistence(format!("failed to create schema_migrations table: {e}"))
            })?;

        let current: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |row| row.get(0),
            )
            .map_err(|e| NuntioError::Persistence(format!("failed to read schema version: {e}")))?;

        if current > CURRENT_SCHEMA_VERSION {
            return Err(NuntioError::Persistence(format!(
                "history database schema version {current} is newer than supported version {CURRENT_SCHEMA_VERSION}"
            )));
        }

        if current < 1 {
            let tx = self.conn.transaction().map_err(|e| {
                NuntioError::Persistence(format!("failed to start migration v1 transaction: {e}"))
            })?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS executions (
                    id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL,
                    project_name TEXT,
                    source_path TEXT NOT NULL,
                    request_id TEXT NOT NULL,
                    request_fingerprint TEXT NOT NULL,
                    request_name TEXT,
                    method TEXT NOT NULL,
                    sanitized_url TEXT NOT NULL,
                    environment TEXT NOT NULL,
                    transport TEXT NOT NULL,
                    started_at TEXT NOT NULL,
                    completed_at TEXT,
                    status INTEGER,
                    http_version TEXT,
                    headers_ms INTEGER,
                    total_ms INTEGER,
                    received_bytes INTEGER NOT NULL DEFAULT 0,
                    completion_state TEXT NOT NULL,
                    error_category TEXT,
                    error_message TEXT,
                    is_sse INTEGER NOT NULL DEFAULT 0,
                    request_body_state TEXT NOT NULL,
                    response_body_state TEXT NOT NULL,
                    headers_retained INTEGER NOT NULL DEFAULT 0,
                    annotations TEXT,
                    tags TEXT NOT NULL DEFAULT '[]'
                );

                CREATE INDEX IF NOT EXISTS idx_executions_project_started
                    ON executions (project_id, started_at DESC);
                CREATE INDEX IF NOT EXISTS idx_executions_request_started
                    ON executions (request_id, started_at DESC);
                CREATE INDEX IF NOT EXISTS idx_executions_env
                    ON executions (environment);
                CREATE INDEX IF NOT EXISTS idx_executions_status
                    ON executions (status);
                CREATE INDEX IF NOT EXISTS idx_executions_completion
                    ON executions (completion_state);

                CREATE TABLE IF NOT EXISTS execution_headers (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    execution_id TEXT NOT NULL REFERENCES executions(id) ON DELETE CASCADE,
                    direction TEXT NOT NULL,
                    ordinal INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    value TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_execution_headers_exec
                    ON execution_headers (execution_id, direction, ordinal);

                CREATE TABLE IF NOT EXISTS execution_payloads (
                    execution_id TEXT NOT NULL REFERENCES executions(id) ON DELETE CASCADE,
                    direction TEXT NOT NULL,
                    file_name TEXT NOT NULL,
                    retained_bytes INTEGER NOT NULL,
                    total_bytes INTEGER NOT NULL,
                    truncated INTEGER NOT NULL DEFAULT 0,
                    content_encoding TEXT NOT NULL,
                    PRIMARY KEY (execution_id, direction)
                );

                CREATE TABLE IF NOT EXISTS request_favorites (
                    request_id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL,
                    source_path TEXT NOT NULL,
                    label TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_favorites_project
                    ON request_favorites (project_id);

                CREATE TABLE IF NOT EXISTS saved_filters (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    expression TEXT NOT NULL,
                    dialect TEXT NOT NULL,
                    scope TEXT NOT NULL,
                    project_id TEXT,
                    request_id TEXT,
                    created_at TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS project_preferences (
                    project_id TEXT PRIMARY KEY,
                    last_environment TEXT,
                    last_request_id TEXT,
                    updated_at TEXT NOT NULL
                );",
            )
            .map_err(|e| NuntioError::Persistence(format!("migration v1 failed: {e}")))?;

            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![1i64, Utc::now().to_rfc3339()],
            )
            .map_err(|e| NuntioError::Persistence(format!("failed to record migration v1: {e}")))?;
            tx.commit().map_err(|e| {
                NuntioError::Persistence(format!("failed to commit migration v1: {e}"))
            })?;
        }

        if current < 2 {
            let tx = self.conn.transaction().map_err(|e| {
                NuntioError::Persistence(format!("failed to start migration v2 transaction: {e}"))
            })?;
            tx.execute_batch(
                "ALTER TABLE executions ADD COLUMN assertions_passed INTEGER;
                 ALTER TABLE executions ADD COLUMN assertions_failed INTEGER;
                 ALTER TABLE executions ADD COLUMN assertions_json TEXT;",
            )
            .map_err(|e| NuntioError::Persistence(format!("migration v2 failed: {e}")))?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![2i64, Utc::now().to_rfc3339()],
            )
            .map_err(|e| NuntioError::Persistence(format!("failed to record migration v2: {e}")))?;
            tx.commit().map_err(|e| {
                NuntioError::Persistence(format!("failed to commit migration v2: {e}"))
            })?;
        }

        if current < 3 {
            let tx = self.conn.transaction().map_err(|e| {
                NuntioError::Persistence(format!("failed to start migration v3 transaction: {e}"))
            })?;
            tx.execute_batch(
                "ALTER TABLE executions ADD COLUMN protocol TEXT NOT NULL DEFAULT 'http';
                 ALTER TABLE executions ADD COLUMN grpc_status INTEGER;
                 CREATE INDEX IF NOT EXISTS idx_executions_protocol
                     ON executions (protocol);
                 CREATE INDEX IF NOT EXISTS idx_executions_grpc_status
                     ON executions (grpc_status);",
            )
            .map_err(|e| NuntioError::Persistence(format!("migration v3 failed: {e}")))?;
            tx.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
                params![3i64, Utc::now().to_rfc3339()],
            )
            .map_err(|e| NuntioError::Persistence(format!("failed to record migration v3: {e}")))?;
            tx.commit().map_err(|e| {
                NuntioError::Persistence(format!("failed to commit migration v3: {e}"))
            })?;
        }

        Ok(())
    }

    pub fn schema_version(&self) -> Result<i64, NuntioError> {
        self.conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |row| row.get(0),
            )
            .map_err(|e| NuntioError::Persistence(format!("failed to read schema version: {e}")))
    }

    /// Mark any unfinished `running` records from an earlier crashed/killed process as `interrupted`.
    /// Prevents interrupted runs from ever looking like completed executions.
    pub fn recover_interrupted(&mut self) -> Result<usize, NuntioError> {
        let now = Utc::now().to_rfc3339();
        let affected = self
            .conn
            .execute(
                "UPDATE executions
                 SET completion_state = 'interrupted',
                     completed_at = COALESCE(completed_at, ?1),
                     error_category = COALESCE(error_category, 'process_interrupted'),
                     error_message = COALESCE(error_message, 'process exited before execution completed')
                 WHERE completion_state = 'running'",
                params![now],
            )
            .map_err(|e| {
                NuntioError::Persistence(format!("failed to recover interrupted executions: {e}"))
            })?;
        Ok(affected)
    }

    /// Insert an initial `running` execution record before starting network I/O.
    pub fn record_start(&mut self, input: &ExecutionStartInput) -> Result<(), NuntioError> {
        self.conn
            .execute(
                "INSERT INTO executions (
                    id, project_id, project_name, source_path, request_id, request_fingerprint,
                    request_name, protocol, method, sanitized_url, environment, transport, started_at,
                    completion_state, request_body_state, response_body_state, headers_retained
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'running', 'not_retained', 'not_retained', 0)",
                params![
                    input.id,
                    input.project_id,
                    input.project_name,
                    input.source_path,
                    input.request_id,
                    input.request_fingerprint,
                    input.request_name,
                    input.protocol.as_str(),
                    input.method,
                    input.sanitized_url,
                    input.environment,
                    input.transport,
                    input.started_at,
                ],
            )
            .map_err(|e| {
                NuntioError::Persistence(format!("failed to insert execution start record: {e}"))
            })?;
        Ok(())
    }

    /// Finalize an execution record, optionally persisting sanitized headers and bounded payload files.
    pub fn record_finish(
        &mut self,
        input: &ExecutionFinishInput,
        max_payload_bytes: u64,
    ) -> Result<(), NuntioError> {
        // Write payload files BEFORE opening the SQLite transaction so transactions stay short
        // and DB never references missing files. If commit fails, clean up the created files.
        let mut created_files: Vec<PathBuf> = Vec::new();

        let req_payload_meta = match &input.request_body {
            Some(cap) => {
                let meta = self.write_payload_file(
                    &input.id,
                    PayloadDirection::Request,
                    cap,
                    max_payload_bytes,
                )?;
                created_files.push(self.responses_dir.join(&meta.file_name));
                Some(meta)
            }
            None => None,
        };

        let resp_payload_meta = match &input.response_body {
            Some(cap) => {
                let meta = self.write_payload_file(
                    &input.id,
                    PayloadDirection::Response,
                    cap,
                    max_payload_bytes,
                )?;
                created_files.push(self.responses_dir.join(&meta.file_name));
                Some(meta)
            }
            None => None,
        };

        let req_body_state = match &req_payload_meta {
            Some(m) if m.truncated => PayloadCaptureState::Truncated,
            Some(_) => PayloadCaptureState::Available,
            None => PayloadCaptureState::NotRetained,
        };
        let resp_body_state = match &resp_payload_meta {
            Some(m) if m.truncated => PayloadCaptureState::Truncated,
            Some(_) => PayloadCaptureState::Available,
            None => PayloadCaptureState::NotRetained,
        };
        let headers_retained = input.request_headers.is_some() || input.response_headers.is_some();

        let assertions_passed = input.assertions.as_ref().map(|a| a.passed as i64);
        let assertions_failed = input.assertions.as_ref().map(|a| a.failed as i64);
        let assertions_json = input
            .assertions
            .as_ref()
            .and_then(|a| serde_json::to_string(a).ok());

        let tx_res = (|| -> Result<(), rusqlite::Error> {
            let tx = self.conn.transaction()?;
            tx.execute(
                "UPDATE executions SET
                    completed_at = ?2,
                    status = ?3,
                    grpc_status = ?4,
                    http_version = ?5,
                    headers_ms = ?6,
                    total_ms = ?7,
                    received_bytes = ?8,
                    completion_state = ?9,
                    error_category = ?10,
                    error_message = ?11,
                    is_sse = ?12,
                    request_body_state = ?13,
                    response_body_state = ?14,
                    headers_retained = ?15,
                    assertions_passed = ?16,
                    assertions_failed = ?17,
                    assertions_json = ?18
                 WHERE id = ?1",
                params![
                    input.id,
                    input.completed_at,
                    input.status.map(i64::from),
                    input.grpc_status.map(i64::from),
                    input.http_version,
                    input.headers_ms.map(|v| v as i64),
                    input.total_ms.map(|v| v as i64),
                    input.received_bytes as i64,
                    input.completion_state.as_str(),
                    input.error_category,
                    input.error_message,
                    if input.is_sse { 1i64 } else { 0i64 },
                    req_body_state.as_str(),
                    resp_body_state.as_str(),
                    if headers_retained { 1i64 } else { 0i64 },
                    assertions_passed,
                    assertions_failed,
                    assertions_json,
                ],
            )?;

            if let Some(req_headers) = &input.request_headers {
                let mut stmt = tx.prepare(
                    "INSERT INTO execution_headers (execution_id, direction, ordinal, name, value)
                     VALUES (?1, 'request', ?2, ?3, ?4)",
                )?;
                for (ord, (name, val)) in req_headers.iter().enumerate() {
                    let sanitized = redact_metadata_value(name, val, None);
                    stmt.execute(params![input.id, ord as i64, name, sanitized])?;
                }
            }

            if let Some(resp_headers) = &input.response_headers {
                let mut stmt = tx.prepare(
                    "INSERT INTO execution_headers (execution_id, direction, ordinal, name, value)
                     VALUES (?1, 'response', ?2, ?3, ?4)",
                )?;
                for (ord, (name, val)) in resp_headers.iter().enumerate() {
                    let sanitized = redact_metadata_value(name, val, None);
                    stmt.execute(params![input.id, ord as i64, name, sanitized])?;
                }
            }

            for (dir, meta_opt) in [
                (PayloadDirection::Request, req_payload_meta.as_ref()),
                (PayloadDirection::Response, resp_payload_meta.as_ref()),
            ] {
                if let Some(meta) = meta_opt {
                    tx.execute(
                        "INSERT OR REPLACE INTO execution_payloads
                         (execution_id, direction, file_name, retained_bytes, total_bytes, truncated, content_encoding)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            input.id,
                            dir.as_str(),
                            meta.file_name,
                            meta.retained_bytes as i64,
                            meta.total_bytes as i64,
                            if meta.truncated { 1i64 } else { 0i64 },
                            meta.content_encoding,
                        ],
                    )?;
                }
            }

            tx.commit()
        })();

        if let Err(err) = tx_res {
            for f in created_files {
                let _ = safe_delete_managed_file(&self.responses_dir, &f);
            }
            return Err(NuntioError::Persistence(format!(
                "failed to commit execution finish record: {err}"
            )));
        }

        Ok(())
    }

    fn write_payload_file(
        &self,
        execution_id: &str,
        direction: PayloadDirection,
        cap: &PayloadCaptureInput,
        max_payload_bytes: u64,
    ) -> Result<PayloadMeta, NuntioError> {
        ensure_private_dir(&self.responses_dir)?;
        let safe_id = sanitize_id_for_filename(execution_id)?;
        let file_name = format!("{safe_id}-{}.bin", direction.file_suffix());
        let file_path = self.responses_dir.join(&file_name);

        let limit = usize::try_from(max_payload_bytes).unwrap_or(usize::MAX);
        let (slice, truncated) = if cap.bytes.len() > limit {
            let cut = if cap.is_utf8 {
                utf8_safe_prefix_len(&cap.bytes, limit)
            } else {
                limit
            };
            (&cap.bytes[..cut], true)
        } else {
            (cap.bytes.as_slice(), cap.truncated)
        };

        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&file_path).map_err(|e| NuntioError::Io {
            path: file_path.clone(),
            message: format!("failed to write payload capture: {e}"),
        })?;
        f.write_all(slice).map_err(|e| NuntioError::Io {
            path: file_path.clone(),
            message: format!("failed to write payload capture bytes: {e}"),
        })?;
        tighten_file_permissions(&file_path);

        Ok(PayloadMeta {
            file_name,
            retained_bytes: slice.len() as u64,
            total_bytes: cap.total_bytes.max(slice.len() as u64),
            truncated,
            content_encoding: if cap.is_utf8 { "utf-8" } else { "binary" }.to_string(),
        })
    }

    /// Query execution history with filters and pagination (never loads entire DB into memory).
    pub fn query_executions(
        &self,
        query: &HistoryQuery,
    ) -> Result<Vec<ExecutionRecord>, NuntioError> {
        let mut sql = String::from(
            "SELECT id, project_id, project_name, source_path, request_id, request_fingerprint,
                    request_name, method, sanitized_url, environment, transport, started_at,
                    completed_at, status, http_version, headers_ms, total_ms, received_bytes,
                    completion_state, error_category, error_message, is_sse,
                    request_body_state, response_body_state, headers_retained, annotations, tags,
                    assertions_json, protocol, grpc_status
             FROM executions WHERE 1 = 1",
        );
        let mut values: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(pid) = &query.project_id {
            sql.push_str(" AND project_id = ?");
            values.push(rusqlite::types::Value::Text(pid.clone()));
        }
        if let Some(rid) = &query.request_id {
            sql.push_str(" AND request_id = ?");
            values.push(rusqlite::types::Value::Text(rid.clone()));
        }
        if let Some(env) = &query.environment {
            sql.push_str(" AND environment = ?");
            values.push(rusqlite::types::Value::Text(env.clone()));
        }
        if let Some(proto) = query.protocol {
            sql.push_str(" AND protocol = ?");
            values.push(rusqlite::types::Value::Text(proto.as_str().to_string()));
        }
        if let Some(method) = &query.method {
            sql.push_str(" AND UPPER(method) = UPPER(?)");
            values.push(rusqlite::types::Value::Text(method.clone()));
        }
        if let Some(status) = query.status {
            // HTTP status filters apply strictly to HTTP rows so they never match gRPC transport statuses.
            sql.push_str(" AND protocol = 'http' AND status = ?");
            values.push(rusqlite::types::Value::Integer(i64::from(status)));
        }
        if let Some(grpc_status) = query.grpc_status {
            sql.push_str(" AND protocol = 'grpc' AND grpc_status = ?");
            values.push(rusqlite::types::Value::Integer(i64::from(grpc_status)));
        }
        if let Some(state) = query.completion_state {
            sql.push_str(" AND completion_state = ?");
            values.push(rusqlite::types::Value::Text(state.as_str().to_string()));
        }
        if let Some(since) = &query.since {
            sql.push_str(" AND started_at >= ?");
            values.push(rusqlite::types::Value::Text(since.clone()));
        }
        if let Some(until) = &query.until {
            sql.push_str(" AND started_at <= ?");
            values.push(rusqlite::types::Value::Text(until.clone()));
        }
        if let Some(min_ms) = query.min_duration_ms {
            sql.push_str(" AND total_ms >= ?");
            values.push(rusqlite::types::Value::Integer(min_ms as i64));
        }
        if let Some(max_ms) = query.max_duration_ms {
            sql.push_str(" AND total_ms <= ?");
            values.push(rusqlite::types::Value::Integer(max_ms as i64));
        }
        if let Some(search) = &query.search
            && !search.trim().is_empty()
        {
            let pattern = format!("%{}%", search.trim());
            sql.push_str(
                " AND (sanitized_url LIKE ? OR COALESCE(request_name, '') LIKE ? OR source_path LIKE ? OR method LIKE ? OR environment LIKE ?)",
            );
            for _ in 0..5 {
                values.push(rusqlite::types::Value::Text(pattern.clone()));
            }
        }

        let limit = if query.limit == 0 { 50 } else { query.limit };
        sql.push_str(" ORDER BY started_at DESC, rowid DESC LIMIT ? OFFSET ?");
        values.push(rusqlite::types::Value::Integer(limit as i64));
        values.push(rusqlite::types::Value::Integer(query.offset as i64));

        let mut stmt = self.conn.prepare(&sql).map_err(|e| {
            NuntioError::Persistence(format!("failed to prepare history query: {e}"))
        })?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), row_to_execution)
            .map_err(|e| {
                NuntioError::Persistence(format!("failed to execute history query: {e}"))
            })?;

        let mut results = Vec::new();
        for row in rows {
            results.push(row.map_err(|e| {
                NuntioError::Persistence(format!("failed to decode history row: {e}"))
            })?);
        }
        Ok(results)
    }

    pub fn count_executions(&self, project_id: Option<&str>) -> Result<u64, NuntioError> {
        let count: i64 = match project_id {
            Some(pid) => self.conn.query_row(
                "SELECT COUNT(*) FROM executions WHERE project_id = ?1",
                params![pid],
                |r| r.get(0),
            ),
            None => self
                .conn
                .query_row("SELECT COUNT(*) FROM executions", [], |r| r.get(0)),
        }
        .map_err(|e| NuntioError::Persistence(format!("failed to count executions: {e}")))?;
        Ok(count.max(0) as u64)
    }

    /// Fetch full details (including retained headers and retained payload bytes if available)
    /// for a single execution ID (supports exact ID or unique prefix).
    pub fn get_execution_detail(
        &self,
        id_or_prefix: &str,
    ) -> Result<Option<ExecutionDetail>, NuntioError> {
        let exact = self
            .conn
            .query_row(
                "SELECT id, project_id, project_name, source_path, request_id, request_fingerprint,
                        request_name, method, sanitized_url, environment, transport, started_at,
                        completed_at, status, http_version, headers_ms, total_ms, received_bytes,
                        completion_state, error_category, error_message, is_sse,
                        request_body_state, response_body_state, headers_retained, annotations, tags,
                        assertions_json, protocol, grpc_status
                 FROM executions WHERE id = ?1",
                params![id_or_prefix],
                row_to_execution,
            )
            .optional()
            .map_err(|e| {
                NuntioError::Persistence(format!("failed to load execution '{id_or_prefix}': {e}"))
            })?;

        let record = match exact {
            Some(rec) => rec,
            None => {
                // Allow unambiguous prefix match for ergonomic `nuntio history show <short-id>`
                let pattern = format!("{id_or_prefix}%");
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT id, project_id, project_name, source_path, request_id, request_fingerprint,
                                request_name, method, sanitized_url, environment, transport, started_at,
                                completed_at, status, http_version, headers_ms, total_ms, received_bytes,
                                completion_state, error_category, error_message, is_sse,
                                request_body_state, response_body_state, headers_retained, annotations, tags,
                                assertions_json, protocol, grpc_status
                         FROM executions WHERE id LIKE ?1 ORDER BY started_at DESC LIMIT 2",
                    )
                    .map_err(|e| NuntioError::Persistence(format!("failed prefix lookup: {e}")))?;
                let mut matches: Vec<ExecutionRecord> = stmt
                    .query_map(params![pattern], row_to_execution)
                    .map_err(|e| NuntioError::Persistence(format!("failed prefix query: {e}")))?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| NuntioError::Persistence(format!("failed decode: {e}")))?;
                if matches.is_empty() {
                    return Ok(None);
                }
                if matches.len() > 1 {
                    return Err(NuntioError::InvalidArgument(format!(
                        "execution ID prefix '{id_or_prefix}' is ambiguous; provide a longer prefix"
                    )));
                }
                matches.pop().unwrap()
            }
        };

        let mut hdr_stmt = self
            .conn
            .prepare(
                "SELECT direction, name, value FROM execution_headers
                 WHERE execution_id = ?1 ORDER BY direction, ordinal",
            )
            .map_err(|e| NuntioError::Persistence(format!("failed to query headers: {e}")))?;
        let mut request_headers = Vec::new();
        let mut response_headers = Vec::new();
        let hdr_rows = hdr_stmt
            .query_map(params![record.id], |row| {
                Ok(StoredHeader {
                    direction: row.get(0)?,
                    name: row.get(1)?,
                    value: row.get(2)?,
                })
            })
            .map_err(|e| NuntioError::Persistence(format!("failed reading headers: {e}")))?;
        for h in hdr_rows {
            let h = h.map_err(|e| NuntioError::Persistence(format!("decode header: {e}")))?;
            if h.direction == "request" {
                request_headers.push(h);
            } else {
                response_headers.push(h);
            }
        }

        let mut record = record;
        let request_payload = self.read_payload(&record.id, PayloadDirection::Request)?;
        if request_payload.is_none()
            && matches!(
                record.request_body_state,
                PayloadCaptureState::Available | PayloadCaptureState::Truncated
            )
        {
            record.request_body_state = PayloadCaptureState::Unavailable;
        }
        let response_payload = self.read_payload(&record.id, PayloadDirection::Response)?;
        if response_payload.is_none()
            && matches!(
                record.response_body_state,
                PayloadCaptureState::Available | PayloadCaptureState::Truncated
            )
        {
            record.response_body_state = PayloadCaptureState::Unavailable;
        }

        Ok(Some(ExecutionDetail {
            record,
            request_headers,
            response_headers,
            request_payload,
            response_payload,
        }))
    }

    fn read_payload(
        &self,
        execution_id: &str,
        direction: PayloadDirection,
    ) -> Result<Option<Vec<u8>>, NuntioError> {
        let file_name: Option<String> = self
            .conn
            .query_row(
                "SELECT file_name FROM execution_payloads WHERE execution_id = ?1 AND direction = ?2",
                params![execution_id, direction.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| NuntioError::Persistence(format!("failed querying payload: {e}")))?;

        let Some(fname) = file_name else {
            return Ok(None);
        };
        if !is_safe_managed_filename(&fname) {
            return Ok(None);
        }
        let path = self.responses_dir.join(&fname);
        if !path.is_file() {
            return Ok(None);
        }
        // Refuse to follow symlinks inside managed responses directory
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.file_type().is_symlink()
        {
            return Ok(None);
        }
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(_) => Ok(None),
        }
    }

    /// Enforce age, max-entries, and max-storage retention policies and remove orphan payload files.
    /// Never deletes any user source files or symlinks outside `responses/`.
    pub fn prune(&mut self, policy: RetentionPolicy) -> Result<PruneReport, NuntioError> {
        let mut report = PruneReport::default();

        // 1. Delete executions older than retention_days
        let cutoff =
            (Utc::now() - ChronoDuration::days(i64::from(policy.retention_days))).to_rfc3339();
        let old_ids = self.collect_ids_matching(
            "SELECT id FROM executions WHERE started_at < ?1",
            params![cutoff],
        )?;
        self.delete_executions_by_ids(&old_ids, &mut report)?;

        // 2. Trim oldest executions exceeding max_entries
        let excess_ids = self.collect_ids_matching(
            "SELECT id FROM executions ORDER BY started_at DESC, rowid DESC LIMIT -1 OFFSET ?1",
            params![policy.max_entries as i64],
        )?;
        self.delete_executions_by_ids(&excess_ids, &mut report)?;

        // 3. Prune oldest payloads if total payload storage exceeds max_storage_bytes
        let mut payload_rows: Vec<(String, String, String, u64)> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT p.execution_id, p.direction, p.file_name, p.retained_bytes
                     FROM execution_payloads p
                     JOIN executions e ON e.id = p.execution_id
                     ORDER BY e.started_at ASC, e.rowid ASC",
                )
                .map_err(|e| NuntioError::Persistence(format!("prune payload query: {e}")))?;
            let mapped = stmt
                .query_map([], |row| {
                    let bytes: i64 = row.get(3)?;
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        bytes.max(0) as u64,
                    ))
                })
                .map_err(|e| NuntioError::Persistence(format!("prune payload map: {e}")))?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| NuntioError::Persistence(format!("prune payload collect: {e}")))?
        };

        let mut total_bytes: u64 = payload_rows.iter().map(|r| r.3).sum();
        if total_bytes > policy.max_storage_bytes {
            let mut to_prune = Vec::new();
            for row in payload_rows.drain(..) {
                if total_bytes <= policy.max_storage_bytes {
                    break;
                }
                total_bytes = total_bytes.saturating_sub(row.3);
                to_prune.push(row);
            }

            let tx = self.conn.transaction().map_err(|e| {
                NuntioError::Persistence(format!("failed starting payload prune tx: {e}"))
            })?;
            for (exec_id, dir, fname, bytes) in &to_prune {
                tx.execute(
                    "DELETE FROM execution_payloads WHERE execution_id = ?1 AND direction = ?2",
                    params![exec_id, dir],
                )
                .map_err(|e| NuntioError::Persistence(format!("delete payload row: {e}")))?;
                let col = if dir == "request" {
                    "request_body_state"
                } else {
                    "response_body_state"
                };
                let sql = format!("UPDATE executions SET {col} = 'pruned' WHERE id = ?1");
                tx.execute(&sql, params![exec_id])
                    .map_err(|e| NuntioError::Persistence(format!("update pruned state: {e}")))?;
                if is_safe_managed_filename(fname) {
                    let path = self.responses_dir.join(fname);
                    if safe_delete_managed_file(&self.responses_dir, &path).unwrap_or(false) {
                        report.freed_bytes += *bytes;
                    }
                }
                report.pruned_payloads += 1;
            }
            tx.commit().map_err(|e| {
                NuntioError::Persistence(format!("failed committing payload prune tx: {e}"))
            })?;
        }

        // 4. Clean up orphaned files inside managed `responses/` directory
        report.removed_orphan_files +=
            self.cleanup_orphaned_payload_files(&mut report.freed_bytes)?;

        Ok(report)
    }

    /// Explicitly clear all history records (or all records for a single project).
    pub fn clear(&mut self, project_id: Option<&str>) -> Result<PruneReport, NuntioError> {
        let mut report = PruneReport::default();
        let ids = match project_id {
            Some(pid) => self.collect_ids_matching(
                "SELECT id FROM executions WHERE project_id = ?1",
                params![pid],
            )?,
            None => self.collect_ids_matching("SELECT id FROM executions", [])?,
        };
        self.delete_executions_by_ids(&ids, &mut report)?;
        if project_id.is_none() {
            report.removed_orphan_files +=
                self.cleanup_orphaned_payload_files(&mut report.freed_bytes)?;
        }
        Ok(report)
    }

    fn collect_ids_matching<P: rusqlite::Params>(
        &self,
        sql: &str,
        params: P,
    ) -> Result<Vec<String>, NuntioError> {
        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|e| NuntioError::Persistence(format!("failed preparing id query: {e}")))?;
        let rows = stmt
            .query_map(params, |row| row.get::<_, String>(0))
            .map_err(|e| NuntioError::Persistence(format!("failed querying ids: {e}")))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| NuntioError::Persistence(format!("failed collecting ids: {e}")))
    }

    fn delete_executions_by_ids(
        &mut self,
        ids: &[String],
        report: &mut PruneReport,
    ) -> Result<(), NuntioError> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut files_to_delete: Vec<(String, u64)> = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT file_name, retained_bytes FROM execution_payloads WHERE execution_id = ?1",
                )
                .map_err(|e| NuntioError::Persistence(format!("query payload files: {e}")))?;
            for id in ids {
                let rows = stmt
                    .query_map(params![id], |row| {
                        let b: i64 = row.get(1)?;
                        Ok((row.get::<_, String>(0)?, b.max(0) as u64))
                    })
                    .map_err(|e| NuntioError::Persistence(format!("map payload files: {e}")))?;
                for r in rows {
                    files_to_delete.push(
                        r.map_err(|e| NuntioError::Persistence(format!("read payload row: {e}")))?,
                    );
                }
            }
        }

        let tx = self.conn.transaction().map_err(|e| {
            NuntioError::Persistence(format!("failed starting delete executions tx: {e}"))
        })?;
        for id in ids {
            tx.execute("DELETE FROM executions WHERE id = ?1", params![id])
                .map_err(|e| NuntioError::Persistence(format!("failed deleting execution: {e}")))?;
            report.deleted_executions += 1;
        }
        tx.commit().map_err(|e| {
            NuntioError::Persistence(format!("failed committing delete executions tx: {e}"))
        })?;

        for (fname, bytes) in files_to_delete {
            if is_safe_managed_filename(&fname) {
                let path = self.responses_dir.join(&fname);
                if safe_delete_managed_file(&self.responses_dir, &path).unwrap_or(false) {
                    report.freed_bytes += bytes;
                }
            }
        }

        Ok(())
    }

    /// Delete any files inside `responses/` matching the app-generated payload pattern
    /// that are no longer referenced in `execution_payloads`. Never deletes symlinks
    /// or unrecognized files.
    pub fn cleanup_orphaned_payload_files(
        &self,
        freed_bytes: &mut u64,
    ) -> Result<usize, NuntioError> {
        if !self.responses_dir.is_dir() {
            return Ok(0);
        }
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT file_name FROM execution_payloads")
                .map_err(|e| NuntioError::Persistence(format!("list payload filenames: {e}")))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| NuntioError::Persistence(format!("map payload filenames: {e}")))?;
            for r in rows {
                referenced.insert(r.map_err(|e| {
                    NuntioError::Persistence(format!("decode payload filename: {e}"))
                })?);
            }
        }

        let mut removed = 0;
        let entries = fs::read_dir(&self.responses_dir).map_err(|e| NuntioError::Io {
            path: self.responses_dir.clone(),
            message: format!("failed to scan responses directory: {e}"),
        })?;

        for entry in entries.flatten() {
            let path = entry.path();
            let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Only ever touch files matching our strict app-generated pattern!
            if !is_safe_managed_filename(fname) || referenced.contains(fname) {
                continue;
            }
            let size = fs::symlink_metadata(&path).map(|m| m.len()).unwrap_or(0);
            if safe_delete_managed_file(&self.responses_dir, &path).unwrap_or(false) {
                *freed_bytes += size;
                removed += 1;
            }
        }

        Ok(removed)
    }

    // --- Favorites ---

    pub fn list_favorites(&self, project_id: &str) -> Result<Vec<RequestFavorite>, NuntioError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT request_id, project_id, source_path, label, created_at
                 FROM request_favorites WHERE project_id = ?1 ORDER BY created_at DESC",
            )
            .map_err(|e| NuntioError::Persistence(format!("list favorites: {e}")))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                Ok(RequestFavorite {
                    request_id: row.get(0)?,
                    project_id: row.get(1)?,
                    source_path: row.get(2)?,
                    label: row.get(3)?,
                    created_at: row.get(4)?,
                })
            })
            .map_err(|e| NuntioError::Persistence(format!("query favorites: {e}")))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| NuntioError::Persistence(format!("decode favorites: {e}")))
    }

    pub fn toggle_favorite(
        &mut self,
        project_id: &str,
        request_id: &str,
        source_path: &str,
        label: &str,
    ) -> Result<bool, NuntioError> {
        let exists: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM request_favorites WHERE request_id = ?1)",
                params![request_id],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
            .map_err(|e| NuntioError::Persistence(format!("check favorite: {e}")))?;

        if exists {
            self.conn
                .execute(
                    "DELETE FROM request_favorites WHERE request_id = ?1",
                    params![request_id],
                )
                .map_err(|e| NuntioError::Persistence(format!("delete favorite: {e}")))?;
            Ok(false)
        } else {
            self.conn
                .execute(
                    "INSERT INTO request_favorites (request_id, project_id, source_path, label, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        request_id,
                        project_id,
                        source_path,
                        label,
                        Utc::now().to_rfc3339()
                    ],
                )
                .map_err(|e| NuntioError::Persistence(format!("insert favorite: {e}")))?;
            Ok(true)
        }
    }

    // --- Saved Response Filters ---

    pub fn list_saved_filters(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<SavedFilter>, NuntioError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, name, expression, dialect, scope, project_id, request_id, created_at
                 FROM saved_filters
                 WHERE scope = 'global' OR (?1 IS NOT NULL AND project_id = ?1)
                 ORDER BY created_at DESC",
            )
            .map_err(|e| NuntioError::Persistence(format!("list saved filters: {e}")))?;
        let rows = stmt
            .query_map(params![project_id], |row| {
                Ok(SavedFilter {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    expression: row.get(2)?,
                    dialect: row.get(3)?,
                    scope: row.get(4)?,
                    project_id: row.get(5)?,
                    request_id: row.get(6)?,
                    created_at: row.get(7)?,
                })
            })
            .map_err(|e| NuntioError::Persistence(format!("query saved filters: {e}")))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| NuntioError::Persistence(format!("decode saved filters: {e}")))
    }

    pub fn save_filter(
        &mut self,
        name: &str,
        expression: &str,
        dialect: &str,
        scope: &str,
        project_id: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<SavedFilter, NuntioError> {
        let filter = SavedFilter {
            id: Uuid::new_v4().to_string(),
            name: name.to_string(),
            expression: expression.to_string(),
            dialect: dialect.to_string(),
            scope: scope.to_string(),
            project_id: project_id.map(str::to_string),
            request_id: request_id.map(str::to_string),
            created_at: Utc::now().to_rfc3339(),
        };
        self.conn
            .execute(
                "INSERT INTO saved_filters (id, name, expression, dialect, scope, project_id, request_id, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    filter.id,
                    filter.name,
                    filter.expression,
                    filter.dialect,
                    filter.scope,
                    filter.project_id,
                    filter.request_id,
                    filter.created_at,
                ],
            )
            .map_err(|e| NuntioError::Persistence(format!("save filter: {e}")))?;
        Ok(filter)
    }

    pub fn delete_saved_filter(&mut self, id: &str) -> Result<bool, NuntioError> {
        let n = self
            .conn
            .execute("DELETE FROM saved_filters WHERE id = ?1", params![id])
            .map_err(|e| NuntioError::Persistence(format!("delete saved filter: {e}")))?;
        Ok(n > 0)
    }

    // --- Project Preferences ---

    pub fn upsert_project_preferences(
        &mut self,
        project_id: &str,
        last_environment: Option<&str>,
        last_request_id: Option<&str>,
    ) -> Result<(), NuntioError> {
        self.conn
            .execute(
                "INSERT INTO project_preferences (project_id, last_environment, last_request_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(project_id) DO UPDATE SET
                    last_environment = COALESCE(?2, last_environment),
                    last_request_id = COALESCE(?3, last_request_id),
                    updated_at = ?4",
                params![
                    project_id,
                    last_environment,
                    last_request_id,
                    Utc::now().to_rfc3339()
                ],
            )
            .map_err(|e| NuntioError::Persistence(format!("save project preferences: {e}")))?;
        Ok(())
    }

    pub fn get_project_preferences(
        &self,
        project_id: &str,
    ) -> Result<Option<ProjectPreferenceRecord>, NuntioError> {
        self.conn
            .query_row(
                "SELECT last_environment, last_request_id FROM project_preferences WHERE project_id = ?1",
                params![project_id],
                |row| {
                    Ok(ProjectPreferenceRecord {
                        last_environment: row.get(0)?,
                        last_request_id: row.get(1)?,
                    })
                },
            )
            .optional()
            .map_err(|e| NuntioError::Persistence(format!("load project preferences: {e}")))
    }
}

struct PayloadMeta {
    file_name: String,
    retained_bytes: u64,
    total_bytes: u64,
    truncated: bool,
    content_encoding: String,
}

fn row_to_execution(row: &rusqlite::Row<'_>) -> Result<ExecutionRecord, rusqlite::Error> {
    let status: Option<i64> = row.get(13)?;
    let headers_ms: Option<i64> = row.get(15)?;
    let total_ms: Option<i64> = row.get(16)?;
    let received_bytes: i64 = row.get(17)?;
    let comp_raw: String = row.get(18)?;
    let is_sse: i64 = row.get(21)?;
    let req_state: String = row.get(22)?;
    let resp_state: String = row.get(23)?;
    let headers_retained: i64 = row.get(24)?;
    let tags_json: String = row.get(26)?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let assertions_json: Option<String> = row.get(27)?;
    let assertions: Option<AssertionSummary> = assertions_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok());
    let proto_raw: String = row.get(28)?;
    let protocol = match proto_raw.as_str() {
        "grpc" => Protocol::Grpc,
        _ => Protocol::Http,
    };
    let grpc_status: Option<i64> = row.get(29)?;

    Ok(ExecutionRecord {
        id: row.get(0)?,
        project_id: row.get(1)?,
        project_name: row.get(2)?,
        source_path: row.get(3)?,
        request_id: row.get(4)?,
        request_fingerprint: row.get(5)?,
        request_name: row.get(6)?,
        protocol,
        method: row.get(7)?,
        sanitized_url: row.get(8)?,
        environment: row.get(9)?,
        transport: row.get(10)?,
        started_at: row.get(11)?,
        completed_at: row.get(12)?,
        status: status.and_then(|s| u16::try_from(s).ok()),
        grpc_status: grpc_status.and_then(|s| u16::try_from(s).ok()),
        http_version: row.get(14)?,
        headers_ms: headers_ms.map(|v| v.max(0) as u64),
        total_ms: total_ms.map(|v| v.max(0) as u64),
        received_bytes: received_bytes.max(0) as u64,
        completion_state: ExecutionCompletion::from_db(&comp_raw),
        error_category: row.get(19)?,
        error_message: row.get(20)?,
        is_sse: is_sse != 0,
        request_body_state: PayloadCaptureState::from_db(&req_state),
        response_body_state: PayloadCaptureState::from_db(&resp_state),
        headers_retained: headers_retained != 0,
        annotations: row.get(25)?,
        tags,
        assertions,
    })
}

fn sanitize_id_for_filename(id: &str) -> Result<String, NuntioError> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(NuntioError::Persistence(format!(
            "unsafe execution id '{id}' for payload filename"
        )));
    }
    Ok(id.to_string())
}

/// Strictly match app-generated `<id>-req.bin` or `<id>-resp.bin` filenames without path separators.
pub fn is_safe_managed_filename(name: &str) -> bool {
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return false;
    }
    let Some(stem) = name
        .strip_suffix("-req.bin")
        .or_else(|| name.strip_suffix("-resp.bin"))
    else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Delete a file strictly inside `managed_dir`, refusing symlinks and path traversal.
fn safe_delete_managed_file(managed_dir: &Path, candidate: &Path) -> Result<bool, std::io::Error> {
    if candidate.parent() != Some(managed_dir) {
        return Ok(false);
    }
    let Some(fname) = candidate.file_name().and_then(|n| n.to_str()) else {
        return Ok(false);
    };
    if !is_safe_managed_filename(fname) {
        return Ok(false);
    }
    let meta = match fs::symlink_metadata(candidate) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Ok(false);
    }
    fs::remove_file(candidate)?;
    Ok(true)
}

/// Truncate a UTF-8 byte slice on a valid character boundary <= `max_bytes`.
pub fn utf8_safe_prefix_len(bytes: &[u8], max_bytes: usize) -> usize {
    if bytes.len() <= max_bytes {
        return bytes.len();
    }
    let mut end = max_bytes;
    while end > 0 && (bytes[end] & 0b1100_0000) == 0b1000_0000 {
        end -= 1;
    }
    end
}

pub fn format_relative_timestamp(iso: &str) -> String {
    let Ok(dt) = DateTime::parse_from_rfc3339(iso) else {
        return iso.to_string();
    };
    let elapsed = Utc::now().signed_duration_since(dt.with_timezone(&Utc));
    if elapsed.num_seconds() < 5 {
        "just now".to_string()
    } else if elapsed.num_seconds() < 60 {
        format!("{}s ago", elapsed.num_seconds())
    } else if elapsed.num_minutes() < 60 {
        format!("{}m ago", elapsed.num_minutes())
    } else if elapsed.num_hours() < 24 {
        format!("{}h ago", elapsed.num_hours())
    } else {
        format!("{}d ago", elapsed.num_days())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_start(id: &str, started_at: &str) -> ExecutionStartInput {
        ExecutionStartInput {
            id: id.to_string(),
            project_id: "proj-1".to_string(),
            project_name: Some("Catalog".to_string()),
            source_path: "api/users.http".to_string(),
            request_id: "proj-1::api/users.http::name::list".to_string(),
            request_fingerprint: "fp-1".to_string(),
            request_name: Some("list".to_string()),
            protocol: Protocol::Http,
            method: "GET".to_string(),
            sanitized_url: "https://api.example.com/users?api_key=<redacted>".to_string(),
            environment: "dev".to_string(),
            transport: "native".to_string(),
            started_at: started_at.to_string(),
        }
    }

    #[test]
    fn initializes_migrations_recovers_interrupted_and_sanitizes_headers() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        let mut store = HistoryStore::open(&paths).unwrap();
        assert_eq!(store.schema_version().unwrap(), CURRENT_SCHEMA_VERSION);

        // Simulate a crashed process that left a running record
        store
            .record_start(&sample_start("exec-crash", "2026-01-01T00:00:00Z"))
            .unwrap();
        let recovered = store.recover_interrupted().unwrap();
        assert_eq!(recovered, 1);
        let detail = store.get_execution_detail("exec-crash").unwrap().unwrap();
        assert_eq!(
            detail.record.completion_state,
            ExecutionCompletion::Interrupted
        );
        assert!(!detail.record.eligible_for_dependency());

        // Record a completed execution with opted-in headers & response body
        store
            .record_start(&sample_start("exec-ok", "2026-01-02T00:00:00Z"))
            .unwrap();
        store
            .record_finish(
                &ExecutionFinishInput {
                    id: "exec-ok".to_string(),
                    completed_at: "2026-01-02T00:00:01Z".to_string(),
                    status: Some(200),
                    grpc_status: None,
                    http_version: Some("HTTP/2".to_string()),
                    headers_ms: Some(15),
                    total_ms: Some(42),
                    received_bytes: 12,
                    completion_state: ExecutionCompletion::Closed,
                    error_category: None,
                    error_message: None,
                    is_sse: false,
                    request_headers: Some(vec![
                        ("Authorization".into(), "Bearer super-secret-jwt".into()),
                        ("Accept".into(), "application/json".into()),
                    ]),
                    response_headers: Some(vec![
                        ("Set-Cookie".into(), "sid=secret123; HttpOnly".into()),
                        ("Content-Type".into(), "application/json".into()),
                    ]),
                    request_body: None,
                    response_body: Some(PayloadCaptureInput {
                        bytes: br#"{"ok":true}"#.to_vec(),
                        total_bytes: 11,
                        truncated: false,
                        is_utf8: true,
                    }),
                    assertions: None,
                },
                1024,
            )
            .unwrap();

        let ok_detail = store.get_execution_detail("exec-ok").unwrap().unwrap();
        assert_eq!(ok_detail.record.status, Some(200));
        assert_eq!(
            ok_detail.record.request_body_state,
            PayloadCaptureState::NotRetained
        );
        assert_eq!(
            ok_detail.record.response_body_state,
            PayloadCaptureState::Available
        );
        assert_eq!(
            ok_detail.request_headers[0].value, "<redacted>",
            "Authorization header must be redacted on write"
        );
        assert_eq!(
            ok_detail.response_headers[0].value, "<redacted>",
            "Set-Cookie header must be redacted on write"
        );
        assert_eq!(ok_detail.response_payload.unwrap(), br#"{"ok":true}"#);
    }

    #[test]
    fn retention_prunes_by_age_entries_storage_and_protects_symlinks_and_user_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        let mut store = HistoryStore::open(&paths).unwrap();

        let now = Utc::now();
        let old_ts = (now - ChronoDuration::days(120)).to_rfc3339();
        let recent1 = (now - ChronoDuration::minutes(2)).to_rfc3339();
        let recent2 = (now - ChronoDuration::minutes(1)).to_rfc3339();

        for (id, ts, body_len) in [
            ("exec-old", old_ts.as_str(), 100usize),
            ("exec-1", recent1.as_str(), 500usize),
            ("exec-2", recent2.as_str(), 500usize),
        ] {
            store.record_start(&sample_start(id, ts)).unwrap();
            store
                .record_finish(
                    &ExecutionFinishInput {
                        id: id.to_string(),
                        completed_at: ts.to_string(),
                        status: Some(200),
                        grpc_status: None,
                        http_version: Some("HTTP/1.1".into()),
                        headers_ms: Some(10),
                        total_ms: Some(20),
                        received_bytes: body_len as u64,
                        completion_state: ExecutionCompletion::Closed,
                        error_category: None,
                        error_message: None,
                        is_sse: false,
                        request_headers: None,
                        response_headers: None,
                        request_body: None,
                        response_body: Some(PayloadCaptureInput {
                            bytes: vec![b'x'; body_len],
                            total_bytes: body_len as u64,
                            truncated: false,
                            is_utf8: true,
                        }),
                        assertions: None,
                    },
                    1024,
                )
                .unwrap();
        }

        // Plant an orphan managed file, a user file, and a symlink inside responses/
        fs::write(store.responses_dir().join("orphan-resp.bin"), b"stale").unwrap();
        let user_file = dir.path().join("important.http");
        fs::write(&user_file, "GET https://example.com\n").unwrap();
        fs::write(store.responses_dir().join("not-managed.txt"), b"keep").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&user_file, store.responses_dir().join("evil-resp.bin"))
                .unwrap();
        }

        let report = store
            .prune(RetentionPolicy {
                retention_days: 90,
                max_entries: 100,
                max_storage_bytes: 600, // forces exec-1 payload prune while keeping exec-2
                max_payload_bytes: 1024,
            })
            .unwrap();

        assert_eq!(report.deleted_executions, 1); // exec-old
        assert_eq!(report.pruned_payloads, 1); // exec-1 payload
        assert_eq!(report.removed_orphan_files, 1); // orphan-resp.bin

        // exec-1 metadata remains, marked as pruned
        let e1 = store.get_execution_detail("exec-1").unwrap().unwrap();
        assert_eq!(e1.record.response_body_state, PayloadCaptureState::Pruned);
        assert!(e1.response_payload.is_none());

        // User file & unrecognized file untouched!
        assert!(user_file.exists());
        assert!(store.responses_dir().join("not-managed.txt").exists());
    }

    #[test]
    fn concurrent_readers_and_writers_succeed_with_wal() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        let mut s1 = HistoryStore::open(&paths).unwrap();
        let mut s2 = HistoryStore::open(&paths).unwrap();

        s1.record_start(&sample_start("c1", "2026-01-01T00:00:00Z"))
            .unwrap();
        s2.record_start(&sample_start("c2", "2026-01-01T00:00:01Z"))
            .unwrap();

        assert_eq!(s1.count_executions(None).unwrap(), 2);
        assert_eq!(s2.count_executions(None).unwrap(), 2);
    }

    #[test]
    fn migrates_v2_to_v3_and_isolates_grpc_status_from_http_status_filters() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        ensure_private_dir(&paths.data_dir).unwrap();

        // Seed a realistic v2 SQLite DB (before protocol / grpc_status columns existed)
        {
            let conn = Connection::open(paths.history_db()).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);
                 INSERT INTO schema_migrations (version, applied_at) VALUES (1, '2026-01-01T00:00:00Z');
                 INSERT INTO schema_migrations (version, applied_at) VALUES (2, '2026-01-01T00:00:00Z');
                 CREATE TABLE executions (
                    id TEXT PRIMARY KEY,
                    project_id TEXT NOT NULL,
                    project_name TEXT,
                    source_path TEXT NOT NULL,
                    request_id TEXT NOT NULL,
                    request_fingerprint TEXT NOT NULL,
                    request_name TEXT,
                    method TEXT NOT NULL,
                    sanitized_url TEXT NOT NULL,
                    environment TEXT NOT NULL,
                    transport TEXT NOT NULL,
                    started_at TEXT NOT NULL,
                    completed_at TEXT,
                    status INTEGER,
                    http_version TEXT,
                    headers_ms INTEGER,
                    total_ms INTEGER,
                    received_bytes INTEGER NOT NULL DEFAULT 0,
                    completion_state TEXT NOT NULL,
                    error_category TEXT,
                    error_message TEXT,
                    is_sse INTEGER NOT NULL DEFAULT 0,
                    request_body_state TEXT NOT NULL,
                    response_body_state TEXT NOT NULL,
                    headers_retained INTEGER NOT NULL DEFAULT 0,
                    annotations TEXT,
                    tags TEXT NOT NULL DEFAULT '[]',
                    assertions_passed INTEGER,
                    assertions_failed INTEGER,
                    assertions_json TEXT
                 );
                 CREATE TABLE execution_headers (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    execution_id TEXT NOT NULL REFERENCES executions(id) ON DELETE CASCADE,
                    direction TEXT NOT NULL,
                    ordinal INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    value TEXT NOT NULL
                 );
                 CREATE TABLE execution_payloads (
                    execution_id TEXT NOT NULL REFERENCES executions(id) ON DELETE CASCADE,
                    direction TEXT NOT NULL,
                    file_name TEXT NOT NULL,
                    retained_bytes INTEGER NOT NULL,
                    total_bytes INTEGER NOT NULL,
                    truncated INTEGER NOT NULL DEFAULT 0,
                    content_encoding TEXT NOT NULL,
                    PRIMARY KEY (execution_id, direction)
                 );
                 INSERT INTO executions (
                    id, project_id, source_path, request_id, request_fingerprint, method,
                    sanitized_url, environment, transport, started_at, completed_at, status,
                    http_version, completion_state, request_body_state, response_body_state
                 ) VALUES (
                    'legacy-http-200', 'p1', 'api.http', 'r1', 'fp1', 'GET',
                    'https://example.com/v1', 'dev', 'native', '2026-01-01T00:00:00Z',
                    '2026-01-01T00:00:01Z', 200, 'HTTP/1.1', 'closed', 'not_retained', 'not_retained'
                 );",
            )
            .unwrap();
        }

        let mut store = HistoryStore::open(&paths).unwrap();
        assert_eq!(store.schema_version().unwrap(), 3);

        // Migrated HTTP row preserves protocol='http', status=200, grpc_status=None
        let legacy = store
            .get_execution_detail("legacy-http-200")
            .unwrap()
            .unwrap();
        assert_eq!(legacy.record.protocol, Protocol::Http);
        assert_eq!(legacy.record.status, Some(200));
        assert_eq!(legacy.record.grpc_status, None);
        assert_eq!(legacy.record.display_status(), "200");

        // Record a gRPC NOT_FOUND (5) execution with underlying HTTP/2 200 transport status
        store
            .record_start(&ExecutionStartInput {
                id: "grpc-not-found".into(),
                project_id: "p1".into(),
                project_name: None,
                source_path: "grpc.http".into(),
                request_id: "r2".into(),
                request_fingerprint: "fp2".into(),
                request_name: Some("missing".into()),
                protocol: Protocol::Grpc,
                method: "GRPC".into(),
                sanitized_url: "grpc://localhost:50051/pkg.Svc/Fail".into(),
                environment: "dev".into(),
                transport: "native".into(),
                started_at: "2026-01-02T00:00:00Z".into(),
            })
            .unwrap();
        store
            .record_finish(
                &ExecutionFinishInput {
                    id: "grpc-not-found".into(),
                    completed_at: "2026-01-02T00:00:01Z".into(),
                    status: Some(200),
                    grpc_status: Some(5),
                    http_version: Some("HTTP/2".into()),
                    headers_ms: Some(3),
                    total_ms: Some(5),
                    received_bytes: 0,
                    completion_state: ExecutionCompletion::Closed,
                    error_category: None,
                    error_message: None,
                    is_sse: false,
                    request_headers: None,
                    response_headers: None,
                    request_body: None,
                    response_body: None,
                    assertions: None,
                },
                1024,
            )
            .unwrap();

        let grpc_detail = store
            .get_execution_detail("grpc-not-found")
            .unwrap()
            .unwrap();
        assert_eq!(grpc_detail.record.protocol, Protocol::Grpc);
        assert_eq!(grpc_detail.record.status, Some(200));
        assert_eq!(grpc_detail.record.grpc_status, Some(5));
        assert_eq!(grpc_detail.record.display_status(), "gRPC NOT_FOUND (5)");
        assert!(grpc_detail.record.error_message.is_none());

        // HTTP status filter `--status 200` MUST NOT match the gRPC row (even though HTTP transport status was 200)
        let http_200_rows = store
            .query_executions(&HistoryQuery {
                status: Some(200),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(http_200_rows.len(), 1);
        assert_eq!(http_200_rows[0].id, "legacy-http-200");

        // HTTP status filter `--status 5` MUST NOT match the gRPC NOT_FOUND (5) row
        let http_5_rows = store
            .query_executions(&HistoryQuery {
                status: Some(5),
                ..Default::default()
            })
            .unwrap();
        assert!(http_5_rows.is_empty());

        // Explicit gRPC status filter matches the gRPC row
        let grpc_5_rows = store
            .query_executions(&HistoryQuery {
                grpc_status: Some(5),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(grpc_5_rows.len(), 1);
        assert_eq!(grpc_5_rows[0].id, "grpc-not-found");
    }
}
