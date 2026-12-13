use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::Rng;
use rand::seq::SliceRandom;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::assertions::{AssertionTarget, run_assertions};
use crate::chain::{ChainRecord, ChainStore, SemanticRequestKey, extract_exported_variables};
use crate::cookies::CookieJar;
use crate::document::{ParsedDocument, RequestBlock};
use crate::env::ResolvedEnv;
use crate::error::NuntioError;
use crate::executor::{CancelHandle, ExecuteOptions, Executor};
use crate::index::{NameResolution, RequestIndex};
use crate::redact::redact_url;
use crate::resolver::{ResolveContext, resolve_request_plan};
use crate::transport::TransportMode;

/// Upper bounds (ms) of latency histogram buckets matching `nuntio.nvim`.
pub const HISTOGRAM_BUCKETS_MS: &[f64] = &[50.0, 100.0, 200.0, 400.0, 800.0, 1600.0, f64::INFINITY];

pub const DEFAULT_LOAD_REQUESTS: usize = 20;
pub const DEFAULT_LOAD_CONCURRENCY: usize = 4;
pub const DEFAULT_LOAD_TIMEOUT_MS: u64 = 30_000;

/// Load test execution parameters merged from `# @load` directives and CLI overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoadOptions {
    pub requests: Option<usize>,
    pub concurrency: usize,
    pub duration_ms: Option<u64>,
    pub timeout_ms: u64,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            requests: Some(DEFAULT_LOAD_REQUESTS),
            concurrency: DEFAULT_LOAD_CONCURRENCY,
            duration_ms: None,
            timeout_ms: DEFAULT_LOAD_TIMEOUT_MS,
        }
    }
}

impl LoadOptions {
    pub fn plan_summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(n) = self.requests {
            parts.push(format!("{n} iterations"));
        }
        if let Some(d) = self.duration_ms {
            parts.push(format!("duration {:.1}s", d as f64 / 1000.0));
        }
        parts.push(format!("concurrency {}", self.concurrency));
        parts.join(" · ")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DataMode {
    Sequential,
    Circular,
    Random,
    Unique,
}

impl DataMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sequential => "sequential",
            Self::Circular => "circular",
            Self::Random => "random",
            Self::Unique => "unique",
        }
    }
}

#[derive(Debug)]
pub struct DataFeeder {
    pub path: PathBuf,
    pub display_name: String,
    pub mode: DataMode,
    rows: Vec<BTreeMap<String, String>>,
    order: Vec<usize>,
    cursor: AtomicUsize,
}

impl DataFeeder {
    pub fn load(path: &Path, mode: DataMode) -> Result<Self, NuntioError> {
        let content = fs::read_to_string(path).map_err(|e| NuntioError::Io {
            path: path.to_path_buf(),
            message: format!("failed to read # @data file: {e}"),
        })?;
        let rows = if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            parse_json_data_rows(&content, path)?
        } else {
            parse_csv_data_rows(&content, path)?
        };
        if rows.is_empty() {
            return Err(NuntioError::InvalidArgument(format!(
                "# @data file '{}' contains no data rows",
                path.display()
            )));
        }

        let mut order: Vec<usize> = (0..rows.len()).collect();
        if mode == DataMode::Unique {
            let mut rng = rand::rng();
            order.shuffle(&mut rng);
        }

        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());

        Ok(Self {
            path: path.to_path_buf(),
            display_name,
            mode,
            rows,
            order,
            cursor: AtomicUsize::new(0),
        })
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn first_row(&self) -> Option<&BTreeMap<String, String>> {
        self.rows.first()
    }

    pub fn columns(&self) -> Vec<String> {
        self.rows
            .first()
            .map(|r| r.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn summary(&self) -> String {
        format!(
            "{} ({}, {} rows)",
            self.display_name,
            self.mode.as_str(),
            self.rows.len()
        )
    }

    pub fn next_row(&self) -> Option<&BTreeMap<String, String>> {
        if self.rows.is_empty() {
            return None;
        }
        match self.mode {
            DataMode::Random => {
                let mut rng = rand::rng();
                let idx = rng.random_range(0..self.rows.len());
                self.rows.get(idx)
            }
            DataMode::Circular => {
                let idx = self.cursor.fetch_add(1, Ordering::Relaxed) % self.rows.len();
                self.rows.get(idx)
            }
            DataMode::Sequential => {
                let idx = self.cursor.fetch_add(1, Ordering::Relaxed);
                self.rows.get(idx)
            }
            DataMode::Unique => {
                let pos = self.cursor.fetch_add(1, Ordering::Relaxed);
                self.order.get(pos).and_then(|&idx| self.rows.get(idx))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThinkRange {
    pub min_ms: u64,
    pub max_ms: u64,
}

#[derive(Debug, Clone)]
pub struct LoadScenario {
    pub name: String,
    pub weight: usize,
    pub step_names: Vec<String>,
    pub step_block_indices: Vec<usize>,
    pub think: Option<ThinkRange>,
}

#[derive(Debug, Clone)]
pub enum LoadTarget {
    SingleRequest {
        block_index: usize,
        title: String,
    },
    ScenarioPlan {
        title: String,
        scenarios: Vec<LoadScenario>,
        total_weight: usize,
    },
}

impl LoadTarget {
    pub fn title(&self) -> &str {
        match self {
            Self::SingleRequest { title, .. } => title,
            Self::ScenarioPlan { title, .. } => title,
        }
    }
}

/// Complete, pre-validated load test execution plan.
#[derive(Debug, Clone)]
pub struct PreparedLoadTest {
    pub source_path: PathBuf,
    pub document: ParsedDocument,
    pub env: ResolvedEnv,
    pub target: LoadTarget,
    pub options: LoadOptions,
    pub data_feeder: Option<Arc<DataFeeder>>,
    pub transport_mode: TransportMode,
    pub prompt_values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LatencyDistribution {
    pub min: f64,
    pub p50: f64,
    pub p90: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
    pub mean: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistogramBucket {
    /// Upper bound in milliseconds (`None` represents `+Inf`).
    pub le_ms: Option<f64>,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioSummary {
    pub name: String,
    pub weight: usize,
    pub iterations: usize,
    pub ok: usize,
    pub duration: Option<LatencyDistribution>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StepSummary {
    pub name: String,
    pub report: LoadReport,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoadBreakdown {
    pub scenarios: Vec<ScenarioSummary>,
    pub steps: Vec<StepSummary>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LoadReport {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub assert_failed: usize,
    pub success_rate: f64,
    pub elapsed_ms: f64,
    pub rps: f64,
    pub statuses: BTreeMap<String, usize>,
    pub errors: BTreeMap<String, usize>,
    pub assert_errors: BTreeMap<String, usize>,
    pub latency: Option<LatencyDistribution>,
    pub ttfb: Option<LatencyDistribution>,
    pub histogram: Vec<HistogramBucket>,
    pub breakdown: Option<LoadBreakdown>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LoadRunState {
    Running,
    Done,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct LoadProgressUpdate {
    pub state: LoadRunState,
    pub title: String,
    pub plan: String,
    pub data_summary: Option<String>,
    pub completed_iterations: usize,
    pub target_iterations: Option<usize>,
    pub duration_ms: Option<u64>,
    pub report: LoadReport,
}

#[derive(Debug, Clone)]
struct LoadSample {
    ok: bool,
    status: Option<u16>,
    error: Option<String>,
    total_ms: f64,
    ttfb_ms: Option<f64>,
    assert_failed: bool,
    failed_asserts: Vec<String>,
    step_name: Option<String>,
}

#[derive(Debug, Clone)]
struct ScenarioIterRecord {
    scenario_name: String,
    ok: bool,
    duration_ms: f64,
}

#[derive(Default)]
struct Collector {
    samples: Vec<LoadSample>,
    scenario_iters: Vec<ScenarioIterRecord>,
}

// ---------------------------------------------------------------------------
// Parsing helpers
// ---------------------------------------------------------------------------

/// Parse a duration string like `30s`, `2m`, `500ms`, or a bare number (`bare_unit_ms`).
pub fn parse_load_duration_ms(raw: &str, bare_unit_ms: f64) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let split_idx = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num: f64 = s[..split_idx].parse().ok()?;
    if num <= 0.0 || !num.is_finite() {
        return None;
    }
    let unit = s[split_idx..].trim().to_ascii_lowercase();
    let factor = match unit.as_str() {
        "" => bare_unit_ms,
        "ms" => 1.0,
        "s" => 1000.0,
        "m" => 60_000.0,
        _ => return None,
    };
    let ms = (num * factor).floor() as u64;
    if ms == 0 { None } else { Some(ms) }
}

/// Parse `# @think` syntax (`500ms`, `1s`, `200..800ms`, `1s..2s`).
pub fn parse_think_range(raw: &str) -> Result<ThinkRange, String> {
    let trimmed = raw.trim();
    let (lo_str, hi_str) = if let Some((lo, hi)) = trimmed.split_once("..") {
        let hi_t = hi.trim();
        let lo_t = lo.trim();
        let unit: String = hi_t
            .chars()
            .skip_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let lo_has_unit = lo_t.chars().any(|c| c.is_ascii_alphabetic());
        if !lo_has_unit && !unit.is_empty() {
            (format!("{lo_t}{unit}"), hi_t.to_string())
        } else {
            (lo_t.to_string(), hi_t.to_string())
        }
    } else {
        (trimmed.to_string(), trimmed.to_string())
    };

    let min_ms = parse_load_duration_ms(&lo_str, 1.0)
        .ok_or_else(|| format!("invalid # @think value '{trimmed}' (e.g. 500ms, 200..800ms)"))?;
    let max_ms = parse_load_duration_ms(&hi_str, 1.0)
        .ok_or_else(|| format!("invalid # @think value '{trimmed}'"))?;
    if min_ms > max_ms {
        return Err(format!("# @think range is reversed: '{trimmed}'"));
    }
    Ok(ThinkRange { min_ms, max_ms })
}

/// Parse `key=value` tokens from `# @load` or CLI overrides.
pub fn parse_load_tokens(tokens: &[&str], out: &mut LoadOptionsOverride) -> Result<(), String> {
    for &tok in tokens {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Support bare positive integer as shorthand for requests=N (`# @load 50`)
        if let Ok(n) = trimmed.parse::<usize>()
            && n > 0
        {
            out.requests = Some(n);
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            return Err(format!(
                "unknown # @load option '{trimmed}' (expected requests=/iterations=, concurrency=, duration=, timeout=)"
            ));
        };
        match k {
            "n" | "requests" | "i" | "iterations" => {
                let n: usize = v
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("invalid value for {k}: '{v}'"))?;
                out.requests = Some(n);
            }
            "c" | "concurrency" => {
                let c: usize = v
                    .parse()
                    .ok()
                    .filter(|&c| c > 0)
                    .ok_or_else(|| format!("invalid value for concurrency: '{v}'"))?;
                out.concurrency = Some(c);
            }
            "d" | "duration" => {
                let ms = parse_load_duration_ms(v, 1000.0)
                    .ok_or_else(|| format!("invalid duration: '{v}'"))?;
                out.duration_ms = Some(ms);
            }
            "timeout" => {
                let ms = parse_load_duration_ms(v, 1.0)
                    .ok_or_else(|| format!("invalid timeout: '{v}'"))?;
                out.timeout_ms = Some(ms);
            }
            _ => {
                return Err(format!(
                    "unknown # @load option '{trimmed}' (expected requests=/iterations=, concurrency=, duration=, timeout=)"
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadOptionsOverride {
    pub requests: Option<usize>,
    pub concurrency: Option<usize>,
    pub duration_ms: Option<u64>,
    pub timeout_ms: Option<u64>,
}

impl LoadOptionsOverride {
    pub fn is_empty(&self) -> bool {
        self.requests.is_none()
            && self.concurrency.is_none()
            && self.duration_ms.is_none()
            && self.timeout_ms.is_none()
    }

    pub fn count(&self) -> usize {
        usize::from(self.requests.is_some())
            + usize::from(self.concurrency.is_some())
            + usize::from(self.duration_ms.is_some())
            + usize::from(self.timeout_ms.is_some())
    }
}

/// Returns true if a parsed block is configured as a load test or load plan
/// (`# @load`, `# @data`, `# @scenario`, `# @steps`, `# @load-mix`).
pub fn is_load_block(block: &RequestBlock) -> bool {
    block.is_plan
        || block.metadata.contains_key("load")
        || block.metadata.contains_key("data")
        || block.metadata.contains_key("scenario")
        || block.metadata.contains_key("load-mix")
}

/// Best-effort parse of the `# @load` directive values declared on a block (ignoring invalid
/// tokens), used by UIs to show where each effective load option comes from.
pub fn directive_load_overrides(block: &RequestBlock) -> LoadOptionsOverride {
    let mut out = LoadOptionsOverride::default();
    if let Some(entries) = block.metadata.get("load") {
        for entry in entries {
            for tok in entry.value.split_whitespace() {
                let _ = parse_load_tokens(&[tok], &mut out);
            }
        }
    }
    out
}

/// Format milliseconds into a compact human-readable duration (`500ms`, `10s`, `1.5s`, `2m`).
pub fn format_duration_short(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms.is_multiple_of(60_000) {
        format!("{}m", ms / 60_000)
    } else if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

/// Collect and merge `# @load` directives from a block with explicit CLI/UI overrides.
pub fn collect_load_options(
    block: &RequestBlock,
    overrides: &LoadOptionsOverride,
) -> Result<LoadOptions, String> {
    let mut merged = LoadOptionsOverride::default();
    if let Some(entries) = block.metadata.get("load") {
        for entry in entries {
            let tokens: Vec<&str> = entry.value.split_whitespace().collect();
            parse_load_tokens(&tokens, &mut merged)?;
        }
    }
    if let Some(r) = overrides.requests {
        merged.requests = Some(r);
    }
    if let Some(c) = overrides.concurrency {
        merged.concurrency = Some(c);
    }
    if let Some(d) = overrides.duration_ms {
        merged.duration_ms = Some(d);
    }
    if let Some(t) = overrides.timeout_ms {
        merged.timeout_ms = Some(t);
    }

    let requests = if merged.requests.is_none() && merged.duration_ms.is_none() {
        Some(DEFAULT_LOAD_REQUESTS)
    } else {
        merged.requests
    };
    let mut concurrency = merged
        .concurrency
        .unwrap_or(DEFAULT_LOAD_CONCURRENCY)
        .max(1);
    if let Some(req_n) = requests
        && concurrency > req_n
    {
        concurrency = req_n.max(1);
    }
    let timeout_ms = merged.timeout_ms.unwrap_or(DEFAULT_LOAD_TIMEOUT_MS);

    Ok(LoadOptions {
        requests,
        concurrency,
        duration_ms: merged.duration_ms,
        timeout_ms,
    })
}

/// Parse `# @data <path> [mode=circular|sequential|random|unique]`.
pub fn parse_data_directive(raw: &str) -> Result<(String, DataMode), String> {
    let mut parts = raw.split_whitespace();
    let Some(path) = parts.next() else {
        return Err("missing # @data file path".to_string());
    };
    let mut mode = DataMode::Circular;
    for tok in parts {
        let Some((k, v)) = tok.split_once('=') else {
            return Err(format!(
                "unknown # @data option '{tok}' (expected mode=...)"
            ));
        };
        if k != "mode" {
            return Err(format!(
                "unknown # @data option '{tok}' (expected mode=...)"
            ));
        }
        mode = match v.to_ascii_lowercase().as_str() {
            "sequential" => DataMode::Sequential,
            "circular" => DataMode::Circular,
            "random" => DataMode::Random,
            "unique" => DataMode::Unique,
            _ => {
                return Err(format!(
                    "unknown # @data mode '{v}' (expected sequential, circular, random, unique)"
                ));
            }
        };
    }
    Ok((path.to_string(), mode))
}

/// Parse scenario header `# @scenario <name> [weight=N]`.
fn parse_scenario_header(raw: &str) -> Result<(String, usize), String> {
    let mut parts = raw.split_whitespace();
    let Some(name) = parts.next() else {
        return Err("missing scenario name (e.g. # @scenario checkout weight=30)".to_string());
    };
    let mut weight = 1usize;
    for tok in parts {
        if let Some(w_str) = tok.strip_prefix("weight=") {
            let w: usize = w_str
                .parse()
                .ok()
                .filter(|&n| n >= 1)
                .ok_or_else(|| format!("invalid scenario weight '{tok}'"))?;
            weight = w;
        } else {
            return Err(format!(
                "invalid scenario option '{tok}' (expected weight=<positive integer>)"
            ));
        }
    }
    Ok((name.to_string(), weight))
}

fn split_step_names(raw: &str) -> Vec<String> {
    raw.replace("->", " ")
        .replace(',', " ")
        .split_whitespace()
        .map(ToString::to_string)
        .collect()
}

fn build_single_scenario(
    plan: &RequestBlock,
    req_index: &RequestIndex,
) -> Result<LoadScenario, String> {
    let header_raw = plan
        .metadata
        .get("scenario")
        .and_then(|v| v.first())
        .map(|e| e.value.as_str())
        .unwrap_or("");
    let (name, weight) = parse_scenario_header(header_raw)?;

    let steps_raw = plan
        .metadata
        .get("steps")
        .and_then(|v| v.first())
        .map(|e| e.value.as_str())
        .unwrap_or("");
    let step_names = split_step_names(steps_raw);
    if step_names.is_empty() {
        return Err(format!(
            "scenario '{name}' has no steps (add `# @steps step1 -> step2`)"
        ));
    }

    let mut step_block_indices = Vec::with_capacity(step_names.len());
    for sname in &step_names {
        match req_index.resolve(sname) {
            NameResolution::Resolved(decl) => step_block_indices.push(decl.block_index),
            NameResolution::Undefined => {
                return Err(format!(
                    "scenario '{name}': unknown request '{sname}' (name it with `# @name {sname}`)"
                ));
            }
            NameResolution::Ambiguous(cands) => {
                let lines = cands
                    .iter()
                    .map(|c| c.line.to_string())
                    .collect::<Vec<_>>()
                    .join(" and ");
                return Err(format!(
                    "scenario '{name}': ambiguous request '{sname}' declared at lines {lines}"
                ));
            }
        }
    }

    let think = if let Some(entry) = plan.metadata.get("think").and_then(|v| v.first()) {
        Some(parse_think_range(&entry.value)?)
    } else {
        None
    };

    Ok(LoadScenario {
        name,
        weight,
        step_names,
        step_block_indices,
        think,
    })
}

/// Build a `PreparedLoadTest` from either an executable request block (`block_index` in `doc.blocks`)
/// or a scenario/mix plan block (`plan_index` in `doc.plans`).
#[allow(clippy::too_many_arguments)]
pub fn prepare_load_test(
    source_path: &Path,
    document: ParsedDocument,
    env: ResolvedEnv,
    target_block: &RequestBlock,
    target_block_index: Option<usize>,
    overrides: &LoadOptionsOverride,
    transport_mode: TransportMode,
    prompt_values: BTreeMap<String, String>,
) -> Result<PreparedLoadTest, NuntioError> {
    let options =
        collect_load_options(target_block, overrides).map_err(NuntioError::InvalidArgument)?;

    let base_dir = source_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    // Optional `# @data` feeder
    let data_feeder = if let Some(entry) = target_block.metadata.get("data").and_then(|v| v.last())
    {
        let (rel_path, mode) =
            parse_data_directive(&entry.value).map_err(NuntioError::InvalidArgument)?;
        let full_path = if Path::new(&rel_path).is_absolute() {
            PathBuf::from(rel_path)
        } else {
            base_dir.join(rel_path)
        };
        Some(Arc::new(DataFeeder::load(&full_path, mode)?))
    } else {
        None
    };

    let target = if target_block.is_plan {
        let req_index = RequestIndex::build(&document);
        let mut scenarios = Vec::new();
        if target_block.metadata.contains_key("scenario") {
            let sc = build_single_scenario(target_block, &req_index)
                .map_err(NuntioError::InvalidArgument)?;
            scenarios.push(sc);
        } else if let Some(mix_entry) = target_block
            .metadata
            .get("load-mix")
            .and_then(|v| v.first())
        {
            let wanted = split_step_names(&mix_entry.value);
            if wanted.is_empty() {
                return Err(NuntioError::InvalidArgument(
                    "# @load-mix needs scenario names (e.g. # @load-mix browse checkout)"
                        .to_string(),
                ));
            }
            let mut available: BTreeMap<String, &RequestBlock> = BTreeMap::new();
            for p in &document.plans {
                if let Some(se) = p.metadata.get("scenario").and_then(|v| v.first())
                    && let Ok((sname, _)) = parse_scenario_header(&se.value)
                {
                    available.insert(sname, p);
                }
            }
            for wname in wanted {
                let Some(sc_block) = available.get(&wname) else {
                    return Err(NuntioError::InvalidArgument(format!(
                        "# @load-mix: unknown scenario '{wname}'"
                    )));
                };
                let sc = build_single_scenario(sc_block, &req_index)
                    .map_err(NuntioError::InvalidArgument)?;
                scenarios.push(sc);
            }
        } else {
            return Err(NuntioError::InvalidArgument(
                "plan block has neither # @scenario nor # @load-mix".to_string(),
            ));
        }

        // Preflight check: reject any scenario step targeting a GRPC request before starting load execution.
        for sc in &scenarios {
            for &step_idx in &sc.step_block_indices {
                if let Some(step_block) = document.blocks.get(step_idx)
                    && step_block.protocol == crate::protocol::Protocol::Grpc
                {
                    return Err(NuntioError::UnsupportedFeature {
                        path: source_path.to_path_buf(),
                        line: step_block.icon_line,
                        feature: "nuntio load".to_string(),
                        detail: format!(
                            "gRPC load testing is not supported yet (scenario '{}' references GRPC request at line {})",
                            sc.name, step_block.icon_line
                        ),
                    });
                }
            }
        }

        let total_weight: usize = scenarios.iter().map(|s| s.weight).sum();
        let title = target_block
            .name
            .clone()
            .or_else(|| scenarios.first().map(|s| format!("scenario: {}", s.name)))
            .unwrap_or_else(|| "Load Scenario".to_string());
        LoadTarget::ScenarioPlan {
            title,
            scenarios,
            total_weight: total_weight.max(1),
        }
    } else {
        if target_block.protocol == crate::protocol::Protocol::Grpc {
            return Err(NuntioError::UnsupportedFeature {
                path: source_path.to_path_buf(),
                line: target_block.icon_line,
                feature: "nuntio load".to_string(),
                detail: "gRPC load testing is not supported yet.".to_string(),
            });
        }
        let idx = target_block_index.ok_or_else(|| {
            NuntioError::InvalidArgument("missing target request block index".to_string())
        })?;
        let title = target_block.name.clone().unwrap_or_else(|| {
            format!("{} {}", target_block.method, redact_url(&target_block.url))
        });
        LoadTarget::SingleRequest {
            block_index: idx,
            title,
        }
    };

    Ok(PreparedLoadTest {
        source_path: source_path.to_path_buf(),
        document,
        env,
        target,
        options,
        data_feeder,
        transport_mode,
        prompt_values,
    })
}

// ---------------------------------------------------------------------------
// High-concurrency async load test execution engine
// ---------------------------------------------------------------------------

/// Execute a prepared load test concurrently across Tokio virtual user workers,
/// emitting throttled `LoadProgressUpdate` snapshots and supporting instant cancellation.
pub async fn run_load_test(
    prepared: PreparedLoadTest,
    executor: Arc<Executor>,
    cancel_handle: CancelHandle,
    progress_tx: Option<mpsc::Sender<LoadProgressUpdate>>,
) -> LoadProgressUpdate {
    let started_at = Instant::now();
    let collector = Arc::new(Mutex::new(Collector::default()));
    let next_iter = Arc::new(AtomicUsize::new(0));
    let completed_iters = Arc::new(AtomicUsize::new(0));
    let deadline = prepared
        .options
        .duration_ms
        .map(|ms| started_at + Duration::from_millis(ms));

    let title = prepared.target.title().to_string();
    let plan_str = prepared.options.plan_summary();
    let data_summary = prepared.data_feeder.as_ref().map(|d| d.summary());
    let target_iterations = prepared.options.requests;
    let duration_ms = prepared.options.duration_ms;

    // Emit initial Running snapshot
    if let Some(tx) = &progress_tx {
        let _ = tx.try_send(LoadProgressUpdate {
            state: LoadRunState::Running,
            title: title.clone(),
            plan: plan_str.clone(),
            data_summary: data_summary.clone(),
            completed_iterations: 0,
            target_iterations,
            duration_ms,
            report: LoadReport::default(),
        });
    }

    let prepared_arc = Arc::new(prepared);
    let mut handles = Vec::with_capacity(prepared_arc.options.concurrency);
    let cancel_rx = cancel_handle.subscribe();

    // Background periodic progress reporter (every 150ms)
    let reporter_handle = progress_tx.clone().map(|tx| {
        let col = collector.clone();
        let comp = completed_iters.clone();
        let prep = prepared_arc.clone();
        let t = title.clone();
        let p = plan_str.clone();
        let d = data_summary.clone();
        let mut stop_rx = cancel_handle.subscribe();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(150));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        let elapsed = started_at.elapsed().as_secs_f64() * 1000.0;
                        let snap = {
                            let guard = col.lock().unwrap();
                            summarize_collector(&guard, elapsed, &prep.target)
                        };
                        let done_n = comp.load(Ordering::Relaxed);
                        if tx.try_send(LoadProgressUpdate {
                            state: LoadRunState::Running,
                            title: t.clone(),
                            plan: p.clone(),
                            data_summary: d.clone(),
                            completed_iterations: done_n,
                            target_iterations,
                            duration_ms,
                            report: snap,
                        }).is_err() && tx.is_closed() {
                            break;
                        }
                    }
                    _ = stop_rx.changed() => break,
                }
            }
        })
    });

    for vu_zero in 0..prepared_arc.options.concurrency {
        let vu_id = vu_zero + 1;
        let prep = prepared_arc.clone();
        let exec = executor.clone();
        let col = collector.clone();
        let iter_counter = next_iter.clone();
        let comp_counter = completed_iters.clone();
        let vu_cancel = cancel_handle.clone();

        handles.push(tokio::spawn(async move {
            let vu_rx = vu_cancel.subscribe();
            loop {
                if *vu_rx.borrow() {
                    break;
                }
                if let Some(dl) = deadline
                    && Instant::now() >= dl
                {
                    break;
                }
                let iter_num = iter_counter.fetch_add(1, Ordering::Relaxed) + 1;
                if let Some(max_reqs) = prep.options.requests
                    && iter_num > max_reqs
                {
                    break;
                }

                // Fetch optional data row (stop if finite feeder exhausted)
                let data_row = if let Some(feeder) = &prep.data_feeder {
                    match feeder.next_row() {
                        Some(row) => Some(row.clone()),
                        None => break,
                    }
                } else {
                    None
                };

                let iter_env = build_iteration_env(&prep.env, vu_id, iter_num, data_row.as_ref());

                match &prep.target {
                    LoadTarget::SingleRequest { block_index, .. } => {
                        let sample = execute_load_step(
                            &prep,
                            *block_index,
                            None,
                            &iter_env,
                            None,
                            None,
                            &exec,
                            &vu_cancel,
                        )
                        .await;
                        col.lock().unwrap().samples.push(sample);
                    }
                    LoadTarget::ScenarioPlan {
                        scenarios,
                        total_weight,
                        ..
                    } => {
                        let scenario = pick_weighted_scenario(scenarios, *total_weight);
                        let sc_start = Instant::now();
                        let mut vu_chain = ChainStore::new();
                        let mut vu_cookies = CookieJar::new();
                        let mut sc_ok = true;
                        let mut sc_env = iter_env;

                        for (step_idx, (&blk_idx, step_name)) in scenario
                            .step_block_indices
                            .iter()
                            .zip(scenario.step_names.iter())
                            .enumerate()
                        {
                            if *vu_rx.borrow() {
                                sc_ok = false;
                                break;
                            }
                            if step_idx > 0
                                && let Some(think) = scenario.think
                            {
                                let pause_ms = if think.min_ms == think.max_ms {
                                    think.min_ms
                                } else {
                                    rand::rng().random_range(think.min_ms..=think.max_ms)
                                };
                                let mut rx = vu_cancel.subscribe();
                                tokio::select! {
                                    _ = tokio::time::sleep(Duration::from_millis(pause_ms)) => {}
                                    _ = rx.changed() => {
                                        sc_ok = false;
                                        break;
                                    }
                                }
                            }

                            let sample = execute_load_step(
                                &prep,
                                blk_idx,
                                Some(step_name.clone()),
                                &sc_env,
                                Some(&mut vu_chain),
                                Some(&mut vu_cookies),
                                &exec,
                                &vu_cancel,
                            )
                            .await;
                            if !sample.ok {
                                sc_ok = false;
                            }
                            // Apply any exported vars from this step into sc_env for subsequent steps
                            for (k, v) in vu_chain.exported_vars() {
                                sc_env
                                    .vars
                                    .insert(k.clone(), Value::String(v.value.clone()));
                            }
                            col.lock().unwrap().samples.push(sample);
                            if !sc_ok {
                                break;
                            }
                        }

                        col.lock().unwrap().scenario_iters.push(ScenarioIterRecord {
                            scenario_name: scenario.name.clone(),
                            ok: sc_ok,
                            duration_ms: sc_start.elapsed().as_secs_f64() * 1000.0,
                        });
                    }
                }

                comp_counter.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }

    for h in handles {
        let _ = h.await;
    }

    if let Some(rh) = reporter_handle {
        rh.abort();
    }

    let was_cancelled = *cancel_rx.borrow();
    let _ = cancel_rx.has_changed();
    let elapsed_ms = started_at.elapsed().as_secs_f64() * 1000.0;
    let final_report = {
        let guard = collector.lock().unwrap();
        summarize_collector(&guard, elapsed_ms, &prepared_arc.target)
    };
    let final_update = LoadProgressUpdate {
        state: if was_cancelled {
            LoadRunState::Cancelled
        } else {
            LoadRunState::Done
        },
        title,
        plan: plan_str,
        data_summary,
        completed_iterations: completed_iters.load(Ordering::Relaxed),
        target_iterations,
        duration_ms,
        report: final_report,
    };

    if let Some(tx) = progress_tx {
        let _ = tx.send(final_update.clone()).await;
    }

    final_update
}

fn build_iteration_env(
    base: &ResolvedEnv,
    vu_id: usize,
    iter_num: usize,
    data_row: Option<&BTreeMap<String, String>>,
) -> ResolvedEnv {
    let mut env = base.clone();
    env.vars
        .insert("$vu".to_string(), Value::String(vu_id.to_string()));
    env.vars.insert(
        "$iteration".to_string(),
        Value::String(iter_num.to_string()),
    );
    if let Some(row) = data_row {
        let mut data_obj = serde_json::Map::new();
        for (k, v) in row {
            data_obj.insert(k.clone(), Value::String(v.clone()));
            env.vars
                .insert(format!("data.{k}"), Value::String(v.clone()));
        }
        env.vars.insert("data".to_string(), Value::Object(data_obj));
    }
    env
}

fn pick_weighted_scenario(scenarios: &[LoadScenario], total_weight: usize) -> &LoadScenario {
    if scenarios.len() == 1 {
        return &scenarios[0];
    }
    let mut roll = rand::rng().random_range(0..total_weight);
    for sc in scenarios {
        if roll < sc.weight {
            return sc;
        }
        roll -= sc.weight;
    }
    &scenarios[0]
}

#[allow(clippy::too_many_arguments)]
async fn execute_load_step(
    prep: &PreparedLoadTest,
    block_index: usize,
    step_name: Option<String>,
    env: &ResolvedEnv,
    chain_store: Option<&mut ChainStore>,
    vu_cookies: Option<&mut CookieJar>,
    executor: &Executor,
    cancel: &CancelHandle,
) -> LoadSample {
    let Some(block) = prep.document.blocks.get(block_index) else {
        return LoadSample {
            ok: false,
            status: None,
            error: Some("request block missing".to_string()),
            total_ms: 0.0,
            ttfb_ms: None,
            assert_failed: false,
            failed_asserts: Vec::new(),
            step_name,
        };
    };

    // Strip load directives before resolving single step via shared core resolver
    let mut step_block = block.clone();
    step_block.metadata.remove("load");
    step_block.metadata.remove("data");

    let ctx = ResolveContext {
        mode: prep.transport_mode,
        chain_store: chain_store.as_deref(),
        prompt_values: if prep.prompt_values.is_empty() {
            None
        } else {
            Some(&prep.prompt_values)
        },
        preview_mode: false,
    };

    let mut plan =
        match resolve_request_plan(&prep.document, &step_block, env, &prep.source_path, &ctx) {
            Ok(p) => p,
            Err(err) => {
                return LoadSample {
                    ok: false,
                    status: None,
                    error: Some(err.to_string()),
                    total_ms: 0.0,
                    ttfb_ms: None,
                    assert_failed: false,
                    failed_asserts: Vec::new(),
                    step_name,
                };
            }
        };

    // Inject in-memory VU cookies for scenarios (never mutates global disk cookie jar)
    let no_jar = step_block.metadata.contains_key("no-cookie-jar");
    if !no_jar
        && let Some(jar) = vu_cookies.as_deref()
        && let Some(url) = plan.request.http_url()
        && let Some(cookie_hdr) = jar.matching_cookie_header(url)
    {
        plan.request.headers.push(crate::resolver::ResolvedHeader {
            name: "Cookie".to_string(),
            value: cookie_hdr,
        });
    }

    let wall_start = Instant::now();
    let opts = ExecuteOptions {
        timeout: Duration::from_millis(prep.options.timeout_ms),
        enforce_timeout_on_sse: true,
    };

    let stream = match executor
        .execute(&plan.request, opts, cancel.subscribe())
        .await
    {
        Ok(s) => s,
        Err(err) => {
            return LoadSample {
                ok: false,
                status: None,
                error: Some(err.message),
                total_ms: wall_start.elapsed().as_secs_f64() * 1000.0,
                ttfb_ms: None,
                assert_failed: false,
                failed_asserts: Vec::new(),
                step_name,
            };
        }
    };

    let head = stream.head().clone();
    let mut body_bytes = Vec::new();
    let mut stream = stream;
    loop {
        match stream.next_chunk().await {
            Ok(Some(chunk)) => {
                // Cap per-sample buffer at 2MB for assertion/chain safety during load tests
                if body_bytes.len() < 2 * 1024 * 1024 {
                    body_bytes.extend_from_slice(&chunk);
                }
            }
            Ok(None) => break,
            Err(err) => {
                return LoadSample {
                    ok: false,
                    status: head.http_status(),
                    error: Some(err.message),
                    total_ms: wall_start.elapsed().as_secs_f64() * 1000.0,
                    ttfb_ms: Some(head.headers_ms as f64),
                    assert_failed: false,
                    failed_asserts: Vec::new(),
                    step_name,
                };
            }
        }
    }

    let timing = stream.timing();
    let total_ms = timing.total_ms.max(1) as f64;
    let ttfb_ms = Some(head.headers_ms as f64);

    if !no_jar
        && let Some(jar) = vu_cookies
        && let Some(url) = plan.request.http_url()
    {
        jar.apply_response_headers(url, &head.headers);
    }

    // Record into per-VU chain store for multi-step scenarios
    if let Some(store) = chain_store {
        let key = SemanticRequestKey::from_doc(&prep.document, block_index, &prep.source_path);
        let req_headers: Vec<(String, String)> = plan
            .request
            .headers
            .iter()
            .map(|h| (h.name.clone(), h.value.clone()))
            .collect();
        let record = ChainRecord::from_completed_with_trailers(
            plan.request.method_label().to_string(),
            plan.request.target_display(),
            req_headers,
            plan.request.body.clone(),
            head.status,
            head.headers.clone(),
            head.trailers.clone(),
            body_bytes.clone(),
        );
        let exports = extract_exported_variables(&prep.document, &step_block, &record);
        store.record_eligible(key, record);
        for var in exports {
            store.set_exported(var);
        }
    }

    let mut assert_failed = false;
    let mut failed_asserts = Vec::new();
    let ok = if !plan.assertions.is_empty() {
        let target = AssertionTarget {
            status: head.status,
            headers: &head.headers,
            trailers: &head.trailers,
            body: &body_bytes,
            duration_ms: timing.total_ms,
        };
        let summary = run_assertions(&plan.assertions, &target);
        if !summary.all_passed() {
            assert_failed = true;
            for r in summary.results {
                if !r.ok {
                    failed_asserts.push(r.expr);
                }
            }
            false
        } else {
            true
        }
    } else {
        head.http_status().is_some_and(|c| (200..400).contains(&c))
    };

    LoadSample {
        ok,
        status: head.http_status(),
        error: None,
        total_ms,
        ttfb_ms,
        assert_failed,
        failed_asserts,
        step_name,
    }
}

// ---------------------------------------------------------------------------
// Statistical aggregation & text report formatting
// ---------------------------------------------------------------------------

fn compute_distribution(values: &[f64]) -> Option<LatencyDistribution> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let pct = |p: f64| -> f64 {
        let rank = ((p / 100.0) * (n as f64)).ceil() as usize;
        let idx = rank.clamp(1, n) - 1;
        sorted[idx]
    };
    let sum: f64 = sorted.iter().sum();
    Some(LatencyDistribution {
        min: sorted[0],
        p50: pct(50.0),
        p90: pct(90.0),
        p95: pct(95.0),
        p99: pct(99.0),
        max: sorted[n - 1],
        mean: sum / (n as f64),
    })
}

fn summarize_samples(samples: &[LoadSample], elapsed_ms: f64) -> LoadReport {
    let total = samples.len();
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut assert_failed = 0usize;
    let mut statuses: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut assert_errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut latencies = Vec::new();
    let mut ttfbs = Vec::new();
    let mut histogram: Vec<HistogramBucket> = HISTOGRAM_BUCKETS_MS
        .iter()
        .map(|&le| HistogramBucket {
            le_ms: if le.is_finite() { Some(le) } else { None },
            count: 0,
        })
        .collect();

    for s in samples {
        if s.ok {
            succeeded += 1;
        } else {
            failed += 1;
        }
        if s.assert_failed {
            assert_failed += 1;
            for expr in &s.failed_asserts {
                *assert_errors.entry(expr.clone()).or_default() += 1;
            }
        }
        let status_key = s
            .status
            .map(|c| c.to_string())
            .unwrap_or_else(|| "error".to_string());
        *statuses.entry(status_key).or_default() += 1;
        if let Some(err) = &s.error {
            *errors.entry(err.clone()).or_default() += 1;
        }
        if s.status.is_some() {
            latencies.push(s.total_ms);
            if let Some(t) = s.ttfb_ms {
                ttfbs.push(t);
            }
            for bucket in &mut histogram {
                if bucket.le_ms.is_none_or(|le| s.total_ms < le) {
                    bucket.count += 1;
                    break;
                }
            }
        }
    }

    let success_rate = if total > 0 {
        (succeeded as f64 / total as f64) * 100.0
    } else {
        0.0
    };
    let rps = if elapsed_ms > 0.0 {
        total as f64 / (elapsed_ms / 1000.0)
    } else {
        0.0
    };

    LoadReport {
        total,
        succeeded,
        failed,
        assert_failed,
        success_rate,
        elapsed_ms,
        rps,
        statuses,
        errors,
        assert_errors,
        latency: compute_distribution(&latencies),
        ttfb: compute_distribution(&ttfbs),
        histogram,
        breakdown: None,
    }
}

fn summarize_collector(col: &Collector, elapsed_ms: f64, target: &LoadTarget) -> LoadReport {
    let mut report = summarize_samples(&col.samples, elapsed_ms);
    if let LoadTarget::ScenarioPlan { scenarios, .. } = target {
        let mut sc_summaries = Vec::new();
        let mut seen_steps: Vec<String> = Vec::new();
        for sc in scenarios {
            let matching: Vec<&ScenarioIterRecord> = col
                .scenario_iters
                .iter()
                .filter(|r| r.scenario_name == sc.name)
                .collect();
            let ok = matching.iter().filter(|r| r.ok).count();
            let durs: Vec<f64> = matching.iter().map(|r| r.duration_ms).collect();
            sc_summaries.push(ScenarioSummary {
                name: sc.name.clone(),
                weight: sc.weight,
                iterations: matching.len(),
                ok,
                duration: compute_distribution(&durs),
            });
            for sname in &sc.step_names {
                if !seen_steps.contains(sname) {
                    seen_steps.push(sname.clone());
                }
            }
        }

        let mut step_summaries = Vec::new();
        for sname in seen_steps {
            let step_samples: Vec<LoadSample> = col
                .samples
                .iter()
                .filter(|s| s.step_name.as_deref() == Some(sname.as_str()))
                .cloned()
                .collect();
            step_summaries.push(StepSummary {
                name: sname,
                report: summarize_samples(&step_samples, elapsed_ms),
            });
        }

        report.breakdown = Some(LoadBreakdown {
            scenarios: sc_summaries,
            steps: step_summaries,
        });
    }
    report
}

/// Format a human-readable CLI/TUI load report matching `nuntio.nvim`'s report structure.
pub fn format_load_report(update: &LoadProgressUpdate) -> String {
    let r = &update.report;
    let mut lines = Vec::new();
    lines.push(format!("Load test · {}", update.title));
    lines.push("═".repeat(78));

    let state_text = match update.state {
        LoadRunState::Running => {
            let prog = match update.target_iterations {
                Some(t) => format!("{}/{t}", update.completed_iterations),
                None => format!("{} iters", update.completed_iterations),
            };
            format!("… running {prog} · {:.2}s elapsed", r.elapsed_ms / 1000.0)
        }
        LoadRunState::Cancelled => format!("✘ cancelled after {:.2}s", r.elapsed_ms / 1000.0),
        LoadRunState::Done => {
            let icon = if r.failed == 0 { "✔" } else { "✘" };
            format!("{icon} done in {:.2}s", r.elapsed_ms / 1000.0)
        }
    };
    lines.push(format!("  {state_text}   ·   {}", update.plan));
    if let Some(ds) = &update.data_summary {
        lines.push(format!("  data: {ds}"));
    }
    lines.push(String::new());

    if r.total == 0 {
        lines.push("  Waiting for the first responses...".to_string());
        return lines.join("\n");
    }

    lines.push(format!("  Throughput   {:.1} req/s", r.rps));
    lines.push(format!(
        "  Success      {} / {}  ({:.1}%)",
        r.succeeded, r.total, r.success_rate
    ));
    let status_parts: Vec<String> = r
        .statuses
        .iter()
        .map(|(k, v)| format!("{k} ×{v}"))
        .collect();
    lines.push(format!("  Status       {}", status_parts.join("   ")));
    lines.push(String::new());

    if let Some(bd) = &r.breakdown {
        lines
            .push("  Scenario           weight   iters      ok%   iter p50   iter p95".to_string());
        for sc in &bd.scenarios {
            let ok_pct = if sc.iterations > 0 {
                (sc.ok as f64 / sc.iterations as f64) * 100.0
            } else {
                0.0
            };
            let p50 = sc
                .duration
                .as_ref()
                .map(|d| format!("{:.2}s", d.p50 / 1000.0))
                .unwrap_or_else(|| "-".to_string());
            let p95 = sc
                .duration
                .as_ref()
                .map(|d| format!("{:.2}s", d.p95 / 1000.0))
                .unwrap_or_else(|| "-".to_string());
            lines.push(format!(
                "  {:<18} {:>6} {:>7} {:>7.1}% {:>10} {:>10}",
                sc.name, sc.weight, sc.iterations, ok_pct, p50, p95
            ));
        }
        lines.push(String::new());
        lines.push(
            "  Step                 reqs      ok%     p50     p95     p99      rps".to_string(),
        );
        for st in &bd.steps {
            let sr = &st.report;
            let p50 = sr
                .latency
                .as_ref()
                .map(|l| format!("{:.0}", l.p50))
                .unwrap_or_else(|| "-".into());
            let p95 = sr
                .latency
                .as_ref()
                .map(|l| format!("{:.0}", l.p95))
                .unwrap_or_else(|| "-".into());
            let p99 = sr
                .latency
                .as_ref()
                .map(|l| format!("{:.0}", l.p99))
                .unwrap_or_else(|| "-".into());
            lines.push(format!(
                "  {:<18} {:>6} {:>7.1}% {:>7} {:>7} {:>7} {:>8.1}",
                st.name, sr.total, sr.success_rate, p50, p95, p99, sr.rps
            ));
        }
        lines.push(String::new());
    }

    if let Some(lat) = &r.latency {
        lines.push("  Latency (ms)     min     p50     p90     p95     p99     max".to_string());
        lines.push(format!(
            "  {:<12} {:>7.0} {:>7.0} {:>7.0} {:>7.0} {:>7.0} {:>7.0}",
            "total", lat.min, lat.p50, lat.p90, lat.p95, lat.p99, lat.max
        ));
        if let Some(ttfb) = &r.ttfb {
            lines.push(format!(
                "  {:<12} {:>7.0} {:>7.0} {:>7.0} {:>7.0} {:>7.0} {:>7.0}",
                "ttfb", ttfb.min, ttfb.p50, ttfb.p90, ttfb.p95, ttfb.p99, ttfb.max
            ));
        }
        lines.push(String::new());

        lines.push("  Histogram (total ms)".to_string());
        let max_count = r
            .histogram
            .iter()
            .map(|b| b.count)
            .max()
            .unwrap_or(0)
            .max(1);
        let mut prev_bound = 0.0;
        for b in &r.histogram {
            let label = match b.le_ms {
                Some(le) => format!("{prev_bound:>4.0}-{le:<4.0}ms"),
                None => format!(">{prev_bound:<4.0}ms   "),
            };
            let bar_len = (b.count * 28) / max_count;
            let bar = "█".repeat(bar_len);
            lines.push(format!("  {label:<12} {:<28} {:>5}", bar, b.count));
            if let Some(le) = b.le_ms {
                prev_bound = le;
            }
        }
    }

    if !r.assert_errors.is_empty() {
        lines.push(String::new());
        lines.push("  Failed Assertions".to_string());
        for (expr, count) in &r.assert_errors {
            lines.push(format!("  ×{count:<5} {expr}"));
        }
    }

    if !r.errors.is_empty() {
        lines.push(String::new());
        lines.push("  Transport Errors".to_string());
        for (err, count) in &r.errors {
            lines.push(format!("  ×{count:<5} {err}"));
        }
    }

    lines.join("\n")
}

// ---------------------------------------------------------------------------
// CSV & JSON data parsers (matching `lua/nuntio/load/data.lua`)
// ---------------------------------------------------------------------------

fn split_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut i = 0;

    while i <= n {
        if i == n {
            fields.push(String::new());
            break;
        }
        if chars[i] == '"' {
            let mut buf = String::new();
            i += 1;
            while i < n {
                if chars[i] == '"' {
                    if i + 1 < n && chars[i + 1] == '"' {
                        buf.push('"');
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    buf.push(chars[i]);
                    i += 1;
                }
            }
            fields.push(buf);
            while i < n && chars[i] != ',' {
                i += 1;
            }
            if i < n && chars[i] == ',' {
                i += 1;
            } else {
                break;
            }
        } else {
            let start = i;
            while i < n && chars[i] != ',' {
                i += 1;
            }
            let val: String = chars[start..i].iter().collect();
            fields.push(val);
            if i < n && chars[i] == ',' {
                i += 1;
            } else {
                break;
            }
        }
    }
    fields
}

fn parse_csv_data_rows(
    content: &str,
    path: &Path,
) -> Result<Vec<BTreeMap<String, String>>, NuntioError> {
    let lines: Vec<&str> = content
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return Err(NuntioError::InvalidArgument(format!(
            "CSV data file '{}' is empty",
            path.display()
        )));
    }
    let headers: Vec<String> = split_csv_line(lines[0])
        .into_iter()
        .map(|h| h.trim().to_string())
        .collect();
    let mut rows = Vec::new();
    for line in &lines[1..] {
        let fields = split_csv_line(line);
        let mut row = BTreeMap::new();
        for (idx, col) in headers.iter().enumerate() {
            row.insert(col.clone(), fields.get(idx).cloned().unwrap_or_default());
        }
        rows.push(row);
    }
    Ok(rows)
}

fn parse_json_data_rows(
    content: &str,
    path: &Path,
) -> Result<Vec<BTreeMap<String, String>>, NuntioError> {
    let val: Value = serde_json::from_str(content).map_err(|e| {
        NuntioError::InvalidArgument(format!("invalid JSON data file '{}': {e}", path.display()))
    })?;
    let Some(arr) = val.as_array() else {
        return Err(NuntioError::InvalidArgument(format!(
            "JSON data file '{}' must contain an array of objects",
            path.display()
        )));
    };
    let mut rows = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            return Err(NuntioError::InvalidArgument(format!(
                "JSON data row {} in '{}' is not an object",
                idx + 1,
                path.display()
            )));
        };
        let mut map = BTreeMap::new();
        for (k, v) in obj {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            };
            map.insert(k.clone(), s);
        }
        rows.push(map);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_load_options_think_range_and_csv_feeder() {
        let mut ov = LoadOptionsOverride::default();
        parse_load_tokens(&["requests=50", "c=8", "d=15s", "timeout=2s"], &mut ov).unwrap();
        assert_eq!(ov.requests, Some(50));
        assert_eq!(ov.concurrency, Some(8));
        assert_eq!(ov.duration_ms, Some(15_000));
        assert_eq!(ov.timeout_ms, Some(2_000));

        let think = parse_think_range("200..800ms").unwrap();
        assert_eq!(think.min_ms, 200);
        assert_eq!(think.max_ms, 800);

        let dir = tempfile::tempdir().unwrap();
        let csv_path = dir.path().join("items.csv");
        fs::write(&csv_path, "sku,store\nA-1,\"NYC, US\"\nB-2,LA\n").unwrap();
        let feeder = DataFeeder::load(&csv_path, DataMode::Sequential).unwrap();
        assert_eq!(feeder.len(), 2);
        let r1 = feeder.next_row().unwrap();
        assert_eq!(r1.get("sku").map(String::as_str), Some("A-1"));
        assert_eq!(r1.get("store").map(String::as_str), Some("NYC, US"));
        let r2 = feeder.next_row().unwrap();
        assert_eq!(r2.get("sku").map(String::as_str), Some("B-2"));
        assert!(feeder.next_row().is_none());
    }

    #[test]
    fn summarizes_percentiles_and_histogram() {
        let samples = vec![
            LoadSample {
                ok: true,
                status: Some(200),
                error: None,
                total_ms: 25.0,
                ttfb_ms: Some(10.0),
                assert_failed: false,
                failed_asserts: Vec::new(),
                step_name: None,
            },
            LoadSample {
                ok: true,
                status: Some(200),
                error: None,
                total_ms: 75.0,
                ttfb_ms: Some(30.0),
                assert_failed: false,
                failed_asserts: Vec::new(),
                step_name: None,
            },
            LoadSample {
                ok: false,
                status: Some(500),
                error: None,
                total_ms: 250.0,
                ttfb_ms: Some(200.0),
                assert_failed: true,
                failed_asserts: vec!["status == 200".into()],
                step_name: None,
            },
        ];
        let report = summarize_samples(&samples, 1000.0);
        assert_eq!(report.total, 3);
        assert_eq!(report.succeeded, 2);
        assert_eq!(report.failed, 1);
        assert_eq!(report.assert_failed, 1);
        assert_eq!(report.latency.as_ref().unwrap().p50, 75.0);
        assert_eq!(report.histogram[0].count, 1); // <50ms
        assert_eq!(report.histogram[1].count, 1); // 50-100ms
        assert_eq!(report.histogram[3].count, 1); // 200-400ms
    }
}
