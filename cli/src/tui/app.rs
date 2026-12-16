use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::app::AppContext;
use crate::app::config::{
    CliConfigOverrides, EffectiveConfig, ProjectConfig, RegisteredProjectPrefs,
    SessionConfigOverrides,
};
use crate::app::environments::{
    DiscoveredProfile, GlobalEnvironmentsFile, InspectedEnv, SessionVarOverrides,
    discover_profiles, resolve_env_with_provenance,
};
use crate::app::execution::{
    ExecutionEvent, ExecutionPhase, LiveExecution, append_bounded_body, append_bounded_sse_events,
    prepare_execution_with_context,
};
use crate::app::filters::export_bytes_to_file;
use crate::app::history::{
    ExecutionCompletion, ExecutionDetail, ExecutionRecord, HistoryQuery, HistoryStore,
    PayloadCaptureState, RequestFavorite, SavedFilter,
};
use crate::app::overrides::{
    QueryParamRow, RequestOverride, RequestOverrideStore, apply_overrides_to_block,
    parse_url_query_params,
};
use crate::app::paths::{canonicalize_best_effort, expand_tilde};
use crate::app::projects::{ProjectRegistry, ProjectStatus, unregistered_workspace_id};
use crate::app::sanitize::sanitize_terminal_inline;
use crate::app::session::AppSession;
use crate::app::workspace::{
    WorkspaceDocument, WorkspaceIndex, WorkspaceRequest, compute_workspace_watch_fingerprint,
    discover_workspace,
};
use crate::app::workspaces::{DEFAULT_PERSONAL_SLUG, WorkspaceKind};
use crate::assertions::AssertionSummary;
use crate::chain::{ChainStore, resolve_dependency_order};
use crate::cookies::CookieJar;
use crate::executor::CancelHandle;
use crate::load::{
    LoadOptionsOverride, LoadProgressUpdate, LoadReport, LoadRunState, LoadTarget,
    PreparedLoadTest, format_duration_short, format_load_report, is_load_block,
    parse_load_duration_ms, prepare_load_test,
};
use crate::protocol::{GrpcSchemaConfig, Protocol, ResponseStatus};
use crate::redact::{redact_metadata_value, redact_url};
use crate::resolver::{
    PromptSpec, ResolveContext, collect_prompt_specs, format_as_curl, merge_variables,
    resolve_request_plan,
};
use crate::transport::TransportMode;
use crate::tui::action::{
    Effect, InputPurpose, LoadOptionField, LoadResponseTab, NavDestination, Overlay,
    OverrideEditTarget, Panel, RequestTab, ResponseTab, Screen,
};
use crate::tui::body_editor::{BodyEditorOutcome, BodyEditorState};
use crate::tui::composer::{AuthSchemeKind, COMPOSER_METHODS, UrlEditorState};
use crate::tui::diff::{ResponseDiffSnapshot, compute_response_diff};
use crate::tui::file_picker::{
    FilePickerOutcome, FilePickerState, FilePickerTarget, MultipartFieldKind,
    append_multipart_file_field, detect_standalone_body_include, format_editor_file_insertion,
    is_simplified_multipart_block, parse_simplified_multipart_fields, replace_multipart_field_file,
};
use crate::tui::json_view::{JsonTableView, JsonTreeState};
use crate::tui::jump::JumpState;
use crate::tui::keybindings::{BindableAction, KeyMap, normalize_altgr};
use crate::tui::layout::{
    LayoutMode, LayoutOrientation, WorkbenchLayoutOptions, WorkspaceLayout,
    compute_workbench_layout,
};
use crate::tui::live_jq::{LiveJqBarState, LiveJqStatus, compact_jq_error};
use crate::tui::registry::{
    ActionContext, ActionScope, ActionSpec, PaletteDisplayRow, build_palette_display_rows,
    palette_categories, resolve_palette_actions,
};
use crate::tui::switcher::{
    OpenedPath, ParkedWorkspace, WorkspaceTarget, draft_count_label, path_display_name,
};
use crate::tui::tabs::TabBarState;
use crate::tui::theme::{IconMode, Theme};

/// One flattened row rendered in the Workspace sidebar tree.
#[derive(Debug, Clone)]
pub enum TreeRow {
    Directory {
        rel_path: String,
        expanded: bool,
        doc_count: usize,
    },
    Document {
        /// Nesting level: 1 below a directory row, 0 when directories are not shown.
        depth: usize,
        rel_path: String,
        display_name: String,
        expanded: bool,
        request_count: usize,
        has_error: bool,
    },
    Request {
        depth: usize,
        stable_id: String,
        method: String,
        label: String,
        source_line: usize,
    },
}

impl TreeRow {
    pub fn depth(&self) -> usize {
        match self {
            Self::Directory { .. } => 0,
            Self::Document { depth, .. } | Self::Request { depth, .. } => *depth,
        }
    }
}

/// What the Response panel is currently inspecting (strictly decoupled from request tree selection).
#[derive(Debug, Clone)]
pub enum InspectedResponse {
    Live(String),
    Historical(Box<ExecutionDetail>),
    LoadBenchmark(String),
}

/// Latest load benchmark snapshot & prepared plan stored per request `stable_id`.
#[derive(Debug, Clone)]
pub struct LoadRunRecord {
    pub run_id: u64,
    pub latest: LoadProgressUpdate,
    pub last_prepared: PreparedLoadTest,
}

/// Active jq filter result scoped to a specific execution.
#[derive(Debug, Clone)]
pub struct AppliedFilter {
    pub execution_id: String,
    pub expression: String,
    pub output: String,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct ActiveProject {
    pub id: String,
    pub alias: Option<String>,
    pub name: String,
    pub root_path: PathBuf,
    pub target_path: PathBuf,
    pub registered: bool,
    pub kind: WorkspaceKind,
}

#[derive(Debug, Clone, Default)]
pub struct TuiLaunchOptions {
    pub path: Option<PathBuf>,
    pub project_alias: Option<String>,
    pub workspace_slug: Option<String>,
    pub env: Option<String>,
    pub transport: Option<TransportMode>,
}

/// Non-mutating resolved request preview computed for the `Preview` tab.
#[derive(Debug, Clone)]
pub struct ResolvedPreview {
    pub protocol: Protocol,
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub grpc_schema: Option<GrpcSchemaConfig>,
    pub body_preview: String,
    pub body_bytes: usize,
    pub assertions: Vec<String>,
    pub redirect: Option<String>,
    pub jq_filter: Option<String>,
    pub pending_prereqs: Vec<String>,
    pub prompt_vars: Vec<PromptSpec>,
    pub load_banner: Option<String>,
    pub error: Option<String>,
}

/// One row rendered in the Response Headers / Metadata tab (supporting separated gRPC Initial Metadata & Trailers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataDisplayRow {
    pub is_section_header: bool,
    pub name: String,
    pub value: String,
}

/// Explicitly approved multi-step request chain running sequentially in the TUI.
#[derive(Debug, Clone)]
pub struct ActiveChainRun {
    pub doc_abs_path: PathBuf,
    pub remaining_block_indices: VecDeque<usize>,
    pub target_block_index: usize,
    pub in_flight_exec_id: Option<String>,
    pub prompt_values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingPromptTarget {
    SingleTarget,
    ApprovedChainStep,
}

#[derive(Debug, Clone)]
struct PendingAsyncProject {
    project: ActiveProject,
    prefs: Option<RegisteredProjectPrefs>,
    registered_alias: Option<String>,
    is_refresh: bool,
    bring_drafts: bool,
}

/// How long after the first press of the quit key a second one quits.
const QUIT_CONFIRM_WINDOW: Duration = Duration::from_secs(2);

/// Shown in the status bar between the first and second press of the quit key.
#[derive(Debug, Clone)]
pub struct QuitPrompt {
    pub text: String,
    pub expires_at: Instant,
}

/// Complete TUI application state machine.
/// Rendering functions take `&TuiApp` read-only; mutations go through explicit methods returning `Vec<Effect>`.
pub struct TuiApp {
    pub ctx: AppContext,
    pub registry: ProjectRegistry,
    pub session: AppSession,
    pub global_envs: GlobalEnvironmentsFile,
    pub history: Option<Arc<Mutex<HistoryStore>>>,
    pub history_memory_only_reason: Option<String>,

    pub theme: Theme,
    pub keymap: KeyMap,
    pub startup_warnings: Vec<String>,
    pub cli_overrides: CliConfigOverrides,
    pub session_config_overrides: SessionConfigOverrides,

    pub effective_config: EffectiveConfig,
    pub project_config: Option<ProjectConfig>,
    pub active_project: Option<ActiveProject>,
    pub workspace: Option<WorkspaceIndex>,
    /// When true (enabled by interactive `run_tui`), project opens and `R` refreshes run
    /// asynchronously via `Effect::StartAsyncWorkspaceLoad` with cancellation support.
    pub async_workspace_indexing: bool,
    pub workspace_loading: bool,
    pub workspace_load_id: u64,
    pub workspace_load_cancel: Option<Arc<AtomicBool>>,
    pending_async_project: Option<PendingAsyncProject>,
    /// Drafts, tabs and selection of workspaces visited earlier, keyed by workspace ID.
    pub(crate) parked: BTreeMap<String, ParkedWorkspace>,
    /// Unregistered folders and files opened since launch, listed on the Workspaces screen.
    pub opened_paths: Vec<OpenedPath>,
    /// Whether the next activation moves the active workspace's drafts along.
    pub(crate) bring_drafts: bool,

    // Navigation & screen state
    pub screen: Screen,
    pub focused_panel: Panel,
    pub request_tab: RequestTab,
    pub response_tab: ResponseTab,
    pub overlay: Option<Overlay>,

    // Active inline text input (search bars)
    pub active_input: Option<(InputPurpose, String)>,

    // Workspaces screen state (`project_selected` indexes `hub_entries()`)
    pub project_search: String,
    pub project_selected: usize,

    // Workspace tree state
    pub workspace_search: String,
    pub favorites_only: bool,
    pub collapsed_nodes: BTreeSet<String>,
    pub tree_rows: Vec<TreeRow>,
    pub tree_selected: usize,
    pub selected_request_id: Option<String>,
    pub favorite_request_ids: BTreeSet<String>,
    pub stale_favorites: Vec<RequestFavorite>,

    // Request inspector state
    pub req_row_selected: usize,
    pub req_body_scroll: usize,
    pub req_preview_scroll: usize,
    pub req_source_scroll: usize,
    pub req_reveal_secrets: bool,
    pub overrides: RequestOverrideStore,

    // Environment manager state
    pub active_env: String,
    pub discovered_profiles: Vec<DiscoveredProfile>,
    pub inspected_env: InspectedEnv,
    pub env_profile_selected: usize,
    pub env_var_selected: usize,
    pub env_focus_vars: bool,
    pub env_reveal_secrets: bool,
    pub env_show_os: bool,
    pub session_var_overrides: SessionVarOverrides,

    // Request chaining & prompt state (in-session only, never populated from SQLite history)
    pub chain_store: ChainStore,
    pub active_chain_queue: Option<ActiveChainRun>,
    pub pending_prompt_target: Option<PendingPromptTarget>,

    // Execution & response inspector state
    pub executions: BTreeMap<String, LiveExecution>,
    pub cancel_handles: BTreeMap<String, CancelHandle>,
    pub request_latest_exec: BTreeMap<String, String>,
    pub inspected_response: Option<InspectedResponse>,
    pub response_pretty: bool,
    pub response_wrap: bool,
    pub response_tree_mode: bool,
    pub json_tree: Option<JsonTreeState>,
    pub response_table_mode: bool,
    pub json_table: Option<JsonTableView>,
    pub response_scroll: usize,
    pub response_hscroll: usize,
    pub response_search: String,
    pub response_header_selected: usize,
    pub response_tests_selected: usize,
    pub response_reveal_secrets: bool,
    pub request_history_rows: Vec<ExecutionRecord>,
    pub request_history_selected: usize,
    pub applied_filter: Option<AppliedFilter>,
    pub live_jq: Option<LiveJqBarState>,
    pub jq_request_seq: u64,
    pub filter_history: Vec<String>,
    pub saved_filters: Vec<SavedFilter>,

    // SSE viewer controls (display pause != network cancel!)
    pub sse_follow_tail: bool,
    pub sse_display_paused: bool,
    pub sse_paused_snapshot_len: Option<usize>,
    pub sse_event_selected: usize,
    pub sse_event_search: String,

    // Global history browser state
    pub global_history_rows: Vec<ExecutionRecord>,
    pub global_history_selected: usize,
    pub global_history_search: String,
    pub global_history_page: usize,
    pub global_history_project_only: bool,

    // Settings view scroll
    pub settings_scroll: usize,

    // In-memory scratchpad requests (never written to disk)
    pub scratchpad_snippets: Vec<String>,

    // External edit auto-reload tracking
    pub auto_reload_enabled: bool,
    pub last_workspace_fingerprint: Option<u64>,

    // Layout state (cached for mouse hit-testing, panel zoom, and drag resize)
    pub sidebar_width: u16,
    pub request_ratio_percent: u16,
    pub layout_orientation: LayoutOrientation,
    pub sidebar_visible: bool,
    pub rail_visible: bool,
    pub icon_mode: IconMode,
    pub zoomed_panel: Option<Panel>,
    pub active_drag: Option<MouseDragKind>,
    pub last_layout: Option<WorkspaceLayout>,

    // TUI 2.0 workbench state: open request tabs, inline URL editor, Jump Mode, recent actions
    pub tab_bar: TabBarState,
    pub url_editor: Option<UrlEditorState>,
    pub jump_state: Option<JumpState>,
    pub recent_action_ids: Vec<String>,
    /// Session-cached OpenAPI / Swagger spec (loaded via file path, URL, or auto-discovery).
    pub loaded_openapi_spec: Option<crate::openapi::OpenApiSpec>,
    /// Last user-imported OpenAPI / Swagger file path or sanitized URL (persisted in session.json).
    pub active_openapi_source: Option<String>,

    // Embedded load test state (per-request runs + temporary in-memory overrides)
    pub load_run_id: u64,
    pub active_load_cancel: Option<CancelHandle>,
    pub active_load_request_id: Option<String>,
    pub load_runs: BTreeMap<String, LoadRunRecord>,
    pub load_overrides: BTreeMap<String, LoadOptionsOverride>,
    pub load_response_tab: LoadResponseTab,
    pub load_resp_scroll: usize,

    // Transient status notification
    pub status_message: Option<(String, bool)>,
    /// Pre-send validation/resolution error for a specific request (shown prominently in Response pane).
    pub pre_send_error: Option<(String, String)>,
    pub quit_prompt: Option<QuitPrompt>,
    pub should_quit: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseDragKind {
    SidebarBorder,
    RequestResponseSplit,
}

impl TuiApp {
    /// Construct initial TUI state, optionally opening a target project/path or restoring safe session.
    /// NEVER sends any HTTP request during initialization or session restoration.
    pub fn initialize(
        ctx: AppContext,
        launch: TuiLaunchOptions,
        history: Option<Arc<Mutex<HistoryStore>>>,
        history_memory_only_reason: Option<String>,
    ) -> Result<Self, crate::error::NuntioError> {
        let mut startup_warnings = Vec::new();
        let registry = match ctx.load_registry() {
            Ok(r) => r,
            Err(e) => {
                startup_warnings.push(format!("projects.toml: {e}"));
                ProjectRegistry::default()
            }
        };
        let (session, _) = match AppSession::load(&ctx.paths) {
            Ok(s) => s,
            Err(e) => {
                startup_warnings.push(format!("session.json: {e}"));
                (AppSession::default(), false)
            }
        };
        let global_envs = match GlobalEnvironmentsFile::load(&ctx.paths) {
            Ok(g) => g,
            Err(e) => {
                startup_warnings.push(format!("environments.toml: {e}"));
                GlobalEnvironmentsFile::default()
            }
        };

        let cli_overrides = CliConfigOverrides {
            environment: launch.env.clone(),
            transport: launch.transport,
            timeout: None,
        };
        let (effective_config, _) =
            ctx.resolve_effective_config(None, None, None, Some(&cli_overrides))?;

        let (theme, theme_warns) = Theme::load(&effective_config.theme.value, &ctx.paths);
        startup_warnings.extend(theme_warns);

        let (keymap, km_warns) = KeyMap::load(effective_config.vim_keybindings.value, &ctx.paths);
        startup_warnings.extend(km_warns);

        let active_env = effective_config.environment.value.clone();
        let follow_tail = effective_config.stream_follow_tail.value;

        let configured_icon_mode = IconMode::from(effective_config.icon_mode.value);
        let mut app = Self {
            ctx,
            registry,
            session,
            global_envs,
            history,
            history_memory_only_reason,
            theme,
            keymap,
            startup_warnings,
            cli_overrides,
            session_config_overrides: SessionConfigOverrides::default(),
            effective_config,
            project_config: None,
            active_project: None,
            workspace: None,
            async_workspace_indexing: false,
            workspace_loading: false,
            workspace_load_id: 0,
            workspace_load_cancel: None,
            pending_async_project: None,
            parked: BTreeMap::new(),
            opened_paths: Vec::new(),
            bring_drafts: false,
            screen: Screen::ProjectSelector,
            focused_panel: Panel::Workspace,
            request_tab: RequestTab::Params,
            response_tab: ResponseTab::Body,
            overlay: None,
            active_input: None,
            project_search: String::new(),
            project_selected: 0,
            workspace_search: String::new(),
            favorites_only: false,
            collapsed_nodes: BTreeSet::new(),
            tree_rows: Vec::new(),
            tree_selected: 0,
            selected_request_id: None,
            favorite_request_ids: BTreeSet::new(),
            stale_favorites: Vec::new(),
            req_row_selected: 0,
            req_body_scroll: 0,
            req_preview_scroll: 0,
            req_source_scroll: 0,
            req_reveal_secrets: false,
            overrides: RequestOverrideStore::default(),
            active_env,
            discovered_profiles: Vec::new(),
            inspected_env: InspectedEnv::default(),
            env_profile_selected: 0,
            env_var_selected: 0,
            env_focus_vars: false,
            env_reveal_secrets: false,
            env_show_os: false,
            session_var_overrides: SessionVarOverrides::default(),
            chain_store: ChainStore::new(),
            active_chain_queue: None,
            pending_prompt_target: None,
            executions: BTreeMap::new(),
            cancel_handles: BTreeMap::new(),
            request_latest_exec: BTreeMap::new(),
            inspected_response: None,
            response_pretty: true,
            response_wrap: false,
            response_tree_mode: false,
            json_tree: None,
            response_table_mode: false,
            json_table: None,
            response_scroll: 0,
            response_hscroll: 0,
            response_search: String::new(),
            response_header_selected: 0,
            response_tests_selected: 0,
            response_reveal_secrets: false,
            request_history_rows: Vec::new(),
            request_history_selected: 0,
            applied_filter: None,
            live_jq: None,
            jq_request_seq: 0,
            filter_history: Vec::new(),
            saved_filters: Vec::new(),
            sse_follow_tail: follow_tail,
            sse_display_paused: false,
            sse_paused_snapshot_len: None,
            sse_event_selected: 0,
            sse_event_search: String::new(),
            global_history_rows: Vec::new(),
            global_history_selected: 0,
            global_history_search: String::new(),
            global_history_page: 0,
            global_history_project_only: true,
            settings_scroll: 0,
            scratchpad_snippets: Vec::new(),
            auto_reload_enabled: true,
            last_workspace_fingerprint: None,
            sidebar_width: 30,
            request_ratio_percent: 44,
            layout_orientation: LayoutOrientation::Stacked,
            sidebar_visible: true,
            rail_visible: true,
            icon_mode: configured_icon_mode,
            zoomed_panel: None,
            active_drag: None,
            last_layout: None,
            tab_bar: TabBarState::default(),
            url_editor: None,
            jump_state: None,
            recent_action_ids: Vec::new(),
            loaded_openapi_spec: None,
            active_openapi_source: None,
            load_run_id: 0,
            active_load_cancel: None,
            active_load_request_id: None,
            load_runs: BTreeMap::new(),
            load_overrides: BTreeMap::new(),
            load_response_tab: LoadResponseTab::Summary,
            load_resp_scroll: 0,
            status_message: None,
            pre_send_error: None,
            quit_prompt: None,
            should_quit: false,
        };

        app.reset_hub_selection();

        // Determine startup target: explicit --workspace > --project > path > safe session restore > welcome
        if let Some(ws_slug) = launch.workspace_slug {
            app.open_personal_workspace(&ws_slug)?;
        } else if let Some(alias) = launch.project_alias {
            app.open_registered_project(&alias)?;
        } else if let Some(path) = launch.path {
            app.open_path(&path)?;
        } else if app.effective_config.restore_session.value
            && let Some(last_id) = app.session.last_project_id.clone()
            && !app.try_restore_workspace_by_id(&last_id)
            && let Some((_, entry)) = app.registry.get_by_id(&last_id)
            && entry.status() == ProjectStatus::Available
        {
            app.set_status("Could not restore last workspace", true);
        }

        if let Some(reason) = app.history_memory_only_reason.clone() {
            app.set_status(
                format!("Temporary memory-only history mode: {reason}"),
                true,
            );
        }

        Ok(app)
    }

    pub fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_message = Some((sanitize_terminal_inline(&msg.into()), is_error));
    }

    pub fn active_execution_count(&self) -> usize {
        self.executions
            .values()
            .filter(|e| e.phase.is_active())
            .count()
            + usize::from(self.active_load_cancel.is_some())
    }

    pub fn open_registered_project(
        &mut self,
        alias: &str,
    ) -> Result<(), crate::error::NuntioError> {
        let entry = self
            .registry
            .get(alias)
            .ok_or_else(|| {
                crate::error::NuntioError::InvalidArgument(format!(
                    "project '{alias}' is not registered"
                ))
            })?
            .clone();
        if entry.status() != ProjectStatus::Available {
            return Err(crate::error::NuntioError::Io {
                path: PathBuf::from(&entry.path),
                message: format!("project '{alias}' path is missing or invalid"),
            });
        }

        let target = entry.resolved_path();
        let root = if target.is_file() {
            target
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| target.clone())
        } else {
            target.clone()
        };

        let project = ActiveProject {
            id: entry.id.clone(),
            alias: Some(alias.to_string()),
            name: entry.name.clone(),
            root_path: root,
            target_path: target,
            registered: true,
            kind: WorkspaceKind::Project,
        };

        let prefs = RegisteredProjectPrefs {
            default_environment: entry.default_environment.clone(),
        };
        self.activate_project(project, Some(&prefs))?;
        self.registry.record_opened(
            alias,
            Some(&self.active_env),
            self.selected_request_id.as_deref(),
        );
        let _ = self.registry.save(&self.ctx.paths);
        Ok(())
    }

    pub fn open_path(&mut self, raw_path: &Path) -> Result<(), crate::error::NuntioError> {
        let expanded = expand_tilde(&raw_path.to_string_lossy());
        let canonical = canonicalize_best_effort(&expanded);
        if !canonical.exists() {
            return Err(crate::error::NuntioError::Io {
                path: canonical,
                message: "path does not exist".to_string(),
            });
        }

        // Reuse registered project identity if this canonical path is already registered
        if let Some((alias, _)) = self.registry.find_by_path(&canonical) {
            return self.open_registered_project(&alias);
        }

        let root = if canonical.is_file() {
            canonical
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| canonical.clone())
        } else {
            canonical.clone()
        };
        let id = unregistered_workspace_id(&canonical);
        let name = path_display_name(&canonical);

        let project = ActiveProject {
            id,
            alias: None,
            name,
            root_path: root,
            target_path: canonical,
            registered: false,
            kind: WorkspaceKind::Project,
        };
        self.activate_project(project, None)
    }

    pub(crate) fn activate_project(
        &mut self,
        project: ActiveProject,
        prefs: Option<&RegisteredProjectPrefs>,
    ) -> Result<(), crate::error::NuntioError> {
        let (effective, proj_cfg) = self.ctx.resolve_effective_config(
            Some(&project.root_path),
            prefs,
            Some(&self.session_config_overrides),
            Some(&self.cli_overrides),
        )?;

        let discovery_cfg = proj_cfg.as_ref().map(|p| &p.workspace);
        let workspace = discover_workspace(
            &project.id,
            &project.target_path,
            discovery_cfg,
            effective.transport.value,
        )?;

        self.cancel_pending_workspace_load();
        self.finish_activate_project_with_workspace(project, effective, proj_cfg, workspace);
        Ok(())
    }

    /// Drop a background scan so its result cannot replace a workspace opened in the meantime.
    fn cancel_pending_workspace_load(&mut self) {
        if let Some(cancel) = self.workspace_load_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.workspace_load_id = self.workspace_load_id.wrapping_add(1);
        self.workspace_loading = false;
        self.pending_async_project = None;
    }

    fn finish_activate_project_with_workspace(
        &mut self,
        mut project: ActiveProject,
        effective: EffectiveConfig,
        proj_cfg: Option<ProjectConfig>,
        workspace: WorkspaceIndex,
    ) {
        if let Some(cfg) = &proj_cfg
            && let Some(cfg_name) = &cfg.project.name
            && !cfg_name.trim().is_empty()
            && !project.registered
        {
            project.name = cfg_name.clone();
        }

        // Settle the workspace being left before touching any of its state
        let switching = self
            .active_project
            .as_ref()
            .filter(|prev| prev.id != project.id)
            .map(|prev| prev.name.clone());
        let brought = if std::mem::take(&mut self.bring_drafts) && switching.is_some() {
            self.take_composed_drafts()
        } else {
            Vec::new()
        };
        let drafts_note = match &switching {
            Some(prev) if !brought.is_empty() => Some(format!(
                "brought {} from {prev}",
                draft_count_label(brought.len())
            )),
            Some(prev) if self.composed_draft_count() > 0 => Some(format!(
                "{} kept in {prev}",
                draft_count_label(self.composed_draft_count())
            )),
            _ => None,
        };
        self.park_active_workspace();

        // Clear project-scoped chaining store on project switch
        self.chain_store.clear();
        self.active_chain_queue = None;

        // Restore safe session preferences for this project (never auto-executing anything!)
        let restore = effective.restore_session.value;
        let saved_proj = if restore {
            self.session.projects.get(&project.id).cloned()
        } else {
            None
        };

        let mut env_name = effective.environment.value.clone();
        if self.cli_overrides.environment.is_none()
            && self.session_config_overrides.environment.is_none()
            && let Some(sp) = &saved_proj
            && let Some(saved_env) = &sp.environment
        {
            env_name = saved_env.clone();
        }

        self.collapsed_nodes.clear();
        self.tab_bar.clear();
        self.url_editor = None;
        self.jump_state = None;
        self.loaded_openapi_spec = None;
        self.active_openapi_source = saved_proj.as_ref().and_then(|sp| sp.openapi_source.clone());
        self.pre_send_error = None;
        if let Some(sp) = &saved_proj {
            self.sidebar_width = sp.layout.sidebar_width.clamp(20, 60);
            self.request_ratio_percent = sp.layout.request_ratio_percent.clamp(25, 70);
            if let Some(orient) = LayoutOrientation::from_name(&sp.layout.orientation) {
                self.layout_orientation = orient;
            }
            self.sidebar_visible = sp.layout.sidebar_visible;
            self.rail_visible = sp.layout.rail_visible;
            if let Some(rt) = sp
                .active_request_tab
                .as_deref()
                .and_then(RequestTab::from_name)
            {
                self.request_tab = rt;
            }
            if let Some(rt) = sp
                .active_response_tab
                .as_deref()
                .and_then(ResponseTab::from_name)
            {
                self.response_tab = rt;
            }
            for node in &sp.collapsed_nodes {
                self.collapsed_nodes.insert(node.clone());
            }
        }

        self.effective_config = effective;
        self.project_config = proj_cfg;
        self.active_env = env_name;
        self.active_project = Some(project.clone());
        if project.kind == WorkspaceKind::Project
            && !project.registered
            && !self.opened_paths.iter().any(|o| o.id == project.id)
        {
            self.opened_paths.push(OpenedPath {
                id: project.id.clone(),
                name: project.name.clone(),
                path: project.target_path.clone(),
            });
        }
        let (parked, first_added) = self.unpark_workspace(&project, brought);
        self.scratchpad_snippets = parked.drafts;
        let mut workspace = workspace;
        workspace.upsert_virtual_scratchpad(
            &self.scratchpad_snippets,
            self.effective_config.transport.value,
        );
        self.last_workspace_fingerprint = Some(compute_workspace_watch_fingerprint(
            &project.root_path,
            &project.target_path,
            self.project_config.as_ref().map(|p| &p.workspace),
        ));
        self.workspace = Some(workspace);
        self.screen = Screen::Workspace;
        self.focused_panel = Panel::Workspace;
        self.workspace_search.clear();
        self.inspected_response = None;
        self.applied_filter = None;
        self.live_jq = None;
        self.json_tree = None;
        self.json_table = None;
        self.response_tree_mode = false;
        self.response_table_mode = false;

        self.reload_favorites();
        self.reload_saved_filters();
        self.rebuild_tree_rows();

        // Restore open tabs (non-sensitive persisted IDs only)
        if parked.tab_bar.is_empty()
            && let Some(sp) = &saved_proj
        {
            for tab_req_id in &sp.open_tabs {
                if self
                    .workspace
                    .as_ref()
                    .and_then(|w| w.find_request(tab_req_id))
                    .is_some()
                {
                    self.tab_bar
                        .open_or_focus(tab_req_id, self.request_tab, self.response_tab);
                }
            }
        }

        // Show a draft that was brought along. Otherwise restore the selected request if it is
        // still present, or select the first one.
        let restored_req = first_added
            .and_then(|idx| self.scratchpad_document()?.requests.get(idx))
            .map(|req| req.identity.stable_id.clone())
            .or(parked.selected_request_id)
            .or_else(|| {
                saved_proj
                    .as_ref()
                    .and_then(|sp| sp.selected_request.clone())
            })
            .filter(|id| {
                self.workspace
                    .as_ref()
                    .and_then(|w| w.find_request(id))
                    .is_some()
            });
        if let Some(req_id) = restored_req {
            self.select_request_by_id(&req_id);
        } else if let Some(first_req_id) = self.first_request_id() {
            self.select_request_by_id(&first_req_id);
        } else {
            self.selected_request_id = None;
        }
        if !parked.tab_bar.is_empty() {
            self.restore_tab_bar(parked.tab_bar);
        }

        self.refresh_environment_inspection();
        self.refresh_request_history();
        self.session.last_project_id = Some(project.id.clone());
        self.sync_session_snapshot();
        self.persist_active_drafts();
        self.set_status(
            match drafts_note {
                Some(note) => format!("Opened {} · {note}", project.name),
                None => format!(
                    "Opened {} ({} request(s), env: {})",
                    project.name,
                    self.workspace
                        .as_ref()
                        .map_or(0, WorkspaceIndex::total_requests),
                    self.active_env
                ),
            },
            false,
        );
    }

    /// Initiate asynchronous background workspace indexing for a registered project,
    /// cancelling any in-flight scan from a previous project switch or refresh.
    pub fn start_async_open_registered_project(
        &mut self,
        alias: &str,
    ) -> Result<Vec<Effect>, crate::error::NuntioError> {
        let entry = self
            .registry
            .get(alias)
            .ok_or_else(|| {
                crate::error::NuntioError::InvalidArgument(format!(
                    "project '{alias}' is not registered"
                ))
            })?
            .clone();
        if entry.status() != ProjectStatus::Available {
            return Err(crate::error::NuntioError::Io {
                path: PathBuf::from(&entry.path),
                message: format!("project '{alias}' path is missing or invalid"),
            });
        }

        let target = entry.resolved_path();
        let root = if target.is_file() {
            target
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| target.clone())
        } else {
            target.clone()
        };

        let project = ActiveProject {
            id: entry.id.clone(),
            alias: Some(alias.to_string()),
            name: entry.name.clone(),
            root_path: root,
            target_path: target,
            registered: true,
            kind: WorkspaceKind::Project,
        };
        let prefs = RegisteredProjectPrefs {
            default_environment: entry.default_environment.clone(),
        };
        let (effective, proj_cfg) = self.ctx.resolve_effective_config(
            Some(&project.root_path),
            Some(&prefs),
            Some(&self.session_config_overrides),
            Some(&self.cli_overrides),
        )?;

        Ok(self.spawn_async_workspace_load(
            project,
            Some(prefs),
            Some(alias.to_string()),
            proj_cfg.as_ref().map(|p| p.workspace.clone()),
            effective.transport.value,
            false,
        ))
    }

    pub fn start_async_workspace_refresh(&mut self) -> Vec<Effect> {
        let Some(proj) = self.active_project.clone() else {
            return Vec::new();
        };
        let discovery_cfg = self.project_config.as_ref().map(|p| p.workspace.clone());
        let transport = self.effective_config.transport.value;
        self.spawn_async_workspace_load(proj, None, None, discovery_cfg, transport, true)
    }

    fn spawn_async_workspace_load(
        &mut self,
        project: ActiveProject,
        prefs: Option<RegisteredProjectPrefs>,
        registered_alias: Option<String>,
        discovery_cfg: Option<crate::app::config::WorkspaceDiscoveryConfig>,
        transport: TransportMode,
        is_refresh: bool,
    ) -> Vec<Effect> {
        if let Some(prev_cancel) = self.workspace_load_cancel.take() {
            prev_cancel.store(true, Ordering::Relaxed);
        }
        self.workspace_load_id = self.workspace_load_id.wrapping_add(1);
        let load_id = self.workspace_load_id;
        let cancel = Arc::new(AtomicBool::new(false));
        self.workspace_load_cancel = Some(cancel.clone());
        self.workspace_loading = true;
        self.pending_async_project = Some(PendingAsyncProject {
            project: project.clone(),
            prefs,
            registered_alias,
            is_refresh,
            bring_drafts: std::mem::take(&mut self.bring_drafts),
        });
        // The current workspace stays active until the scan finishes: until then, drafts and
        // session state on screen still belong to it.
        if !is_refresh {
            self.screen = Screen::Workspace;
        }
        self.set_status(format!("Indexing {}…", project.name), false);
        vec![Effect::StartAsyncWorkspaceLoad {
            load_id,
            project,
            discovery_cfg,
            transport,
            cancel,
        }]
    }

    /// Apply a completed background workspace scan, ignoring stale/cancelled results.
    pub fn apply_async_workspace_result(
        &mut self,
        load_id: u64,
        result: Result<WorkspaceIndex, crate::error::NuntioError>,
    ) -> Vec<Effect> {
        if load_id != self.workspace_load_id {
            return Vec::new();
        }
        self.workspace_loading = false;
        self.workspace_load_cancel = None;
        let pending = self.pending_async_project.take();

        match result {
            Ok(ws) => {
                if let Some(p) = pending {
                    if p.is_refresh {
                        self.apply_refreshed_workspace(ws);
                        Vec::new()
                    } else {
                        match self.ctx.resolve_effective_config(
                            Some(&p.project.root_path),
                            p.prefs.as_ref(),
                            Some(&self.session_config_overrides),
                            Some(&self.cli_overrides),
                        ) {
                            Ok((effective, proj_cfg)) => {
                                self.bring_drafts = p.bring_drafts;
                                self.finish_activate_project_with_workspace(
                                    p.project, effective, proj_cfg, ws,
                                );
                                if let Some(alias) = p.registered_alias {
                                    self.registry.record_opened(
                                        &alias,
                                        Some(&self.active_env),
                                        self.selected_request_id.as_deref(),
                                    );
                                    let _ = self.registry.save(&self.ctx.paths);
                                }
                                vec![Effect::SaveSession]
                            }
                            Err(e) => {
                                self.leave_empty_workspace_screen();
                                self.set_status(format!("Config error: {e}"), true);
                                Vec::new()
                            }
                        }
                    }
                } else {
                    self.apply_refreshed_workspace(ws);
                    Vec::new()
                }
            }
            Err(crate::error::NuntioError::Cancelled) => Vec::new(),
            Err(e) => {
                self.leave_empty_workspace_screen();
                self.set_status(format!("Workspace indexing failed: {e}"), true);
                Vec::new()
            }
        }
    }

    /// Return to the Workspaces screen when opening the very first workspace failed.
    fn leave_empty_workspace_screen(&mut self) {
        if self.active_project.is_none() {
            self.show_workspaces_screen();
        }
    }

    fn apply_refreshed_workspace(&mut self, mut ws: WorkspaceIndex) {
        let prev_selected = self.selected_request_id.clone();
        ws.upsert_virtual_scratchpad(
            &self.scratchpad_snippets,
            self.effective_config.transport.value,
        );
        if let Some(proj) = &self.active_project {
            self.last_workspace_fingerprint = Some(compute_workspace_watch_fingerprint(
                &proj.root_path,
                &proj.target_path,
                self.project_config.as_ref().map(|p| &p.workspace),
            ));
        }
        self.workspace = Some(ws);
        self.tab_bar.retain_existing(|id| {
            self.workspace
                .as_ref()
                .and_then(|w| w.find_request(id))
                .is_some()
        });
        self.reload_favorites();
        self.rebuild_tree_rows();
        if let Some(prev) = prev_selected {
            if self
                .workspace
                .as_ref()
                .and_then(|w| w.find_request(&prev))
                .is_some()
            {
                self.select_request_by_id(&prev);
            } else if let Some(first) = self.first_request_id() {
                self.select_request_by_id(&first);
            }
        } else if let Some(first) = self.first_request_id() {
            self.select_request_by_id(&first);
        }
        self.refresh_environment_inspection();
        let stale_note = if self.selected_override_is_stale() {
            " (temporary override is stale vs edited file — press U to reset)"
        } else {
            ""
        };
        self.set_status(format!("Workspace refreshed{stale_note}"), false);
    }

    pub fn sync_session_snapshot(&mut self) {
        if let Some(proj) = &self.active_project {
            self.session.last_project_id = Some(proj.id.clone());
            let entry = self.session.project_mut(&proj.id);
            entry.environment = Some(self.active_env.clone());
            entry.selected_request = self.selected_request_id.clone();
            entry.active_request_tab = Some(self.request_tab.title().to_ascii_lowercase());
            entry.active_response_tab = Some(self.response_tab.title().to_ascii_lowercase());
            entry.open_tabs = self.tab_bar.persistable_request_ids();
            entry.layout.sidebar_width = self.sidebar_width;
            entry.layout.request_ratio_percent = self.request_ratio_percent;
            entry.layout.orientation = self.layout_orientation.as_str().to_string();
            entry.layout.sidebar_visible = self.sidebar_visible;
            entry.layout.rail_visible = self.rail_visible;
            entry.collapsed_nodes = self.collapsed_nodes.iter().cloned().collect();
            entry.openapi_source = self.active_openapi_source.clone();
        }
    }

    pub fn save_session_now(&mut self) {
        self.sync_session_snapshot();
        self.persist_active_drafts();
        if self.effective_config.restore_session.value {
            let _ = self.session.save(&self.ctx.paths);
        }
        if let Some(proj) = &self.active_project
            && let Some(store_arc) = &self.history
            && let Ok(mut store) = store_arc.lock()
        {
            let _ = store.upsert_project_preferences(
                &proj.id,
                Some(&self.active_env),
                self.selected_request_id.as_deref(),
            );
        }
    }

    pub fn refresh_workspace_from_disk(&mut self) {
        let Some(proj) = self.active_project.clone() else {
            return;
        };
        let discovery_cfg = self.project_config.as_ref().map(|p| &p.workspace);
        match discover_workspace(
            &proj.id,
            &proj.target_path,
            discovery_cfg,
            self.effective_config.transport.value,
        ) {
            Ok(ws) => {
                self.apply_refreshed_workspace(ws);
            }
            Err(e) => {
                self.set_status(format!("Refresh failed: {e}"), true);
            }
        }
    }

    pub fn reload_favorites(&mut self) {
        self.favorite_request_ids.clear();
        self.stale_favorites.clear();
        let Some(proj) = &self.active_project else {
            return;
        };
        let Some(store_arc) = &self.history else {
            return;
        };
        let Ok(store) = store_arc.lock() else {
            return;
        };
        if let Ok(favs) = store.list_favorites(&proj.id) {
            for fav in favs {
                if self
                    .workspace
                    .as_ref()
                    .and_then(|w| w.find_request(&fav.request_id))
                    .is_some()
                {
                    self.favorite_request_ids.insert(fav.request_id);
                } else {
                    self.stale_favorites.push(fav);
                }
            }
        }
    }

    pub fn reload_saved_filters(&mut self) {
        self.saved_filters.clear();
        let proj_id = self.active_project.as_ref().map(|p| p.id.as_str());
        if let Some(store_arc) = &self.history
            && let Ok(store) = store_arc.lock()
            && let Ok(list) = store.list_saved_filters(proj_id)
        {
            self.saved_filters = list;
        }
    }

    pub fn rebuild_tree_rows(&mut self) {
        self.tree_rows.clear();
        let Some(ws) = &self.workspace else {
            return;
        };
        let search = self.workspace_search.trim().to_ascii_lowercase();
        let show_dirs =
            ws.directories.len() > 1 || ws.directories.first().is_some_and(|d| d.rel_path != ".");

        for dir in &ws.directories {
            let dir_key = format!("dir:{}", dir.rel_path);
            let dir_expanded = !search.is_empty() || !self.collapsed_nodes.contains(&dir_key);
            let has_dir_row = show_dirs && dir.rel_path != "[Scratchpad]";
            let doc_depth = usize::from(has_dir_row);

            let mut dir_doc_rows: Vec<TreeRow> = Vec::new();
            for doc in &dir.documents {
                let doc_key = format!("doc:{}", doc.rel_path);
                let doc_expanded = !search.is_empty() || !self.collapsed_nodes.contains(&doc_key);
                let mut matching_reqs: Vec<TreeRow> = Vec::new();
                for req in &doc.requests {
                    if self.favorites_only
                        && !self.favorite_request_ids.contains(&req.identity.stable_id)
                    {
                        continue;
                    }
                    if !search.is_empty() {
                        let hay = format!(
                            "{} {} {} {} {}",
                            req.method,
                            req.label,
                            req.identity.heading.as_deref().unwrap_or(""),
                            req.url_template,
                            doc.rel_path
                        )
                        .to_ascii_lowercase();
                        if !hay.contains(&search) {
                            continue;
                        }
                    }
                    matching_reqs.push(TreeRow::Request {
                        depth: doc_depth + 1,
                        stable_id: req.identity.stable_id.clone(),
                        method: req.method.clone(),
                        label: req.label.clone(),
                        source_line: req.identity.source_line,
                    });
                }

                if (!search.is_empty() || self.favorites_only) && matching_reqs.is_empty() {
                    continue;
                }

                let display_name = Path::new(&doc.rel_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&doc.rel_path)
                    .to_string();

                dir_doc_rows.push(TreeRow::Document {
                    depth: doc_depth,
                    rel_path: doc.rel_path.clone(),
                    display_name,
                    expanded: doc_expanded,
                    request_count: doc.requests.len(),
                    has_error: doc.parse_error.is_some(),
                });
                if doc_expanded {
                    dir_doc_rows.extend(matching_reqs);
                }
            }

            if dir_doc_rows.is_empty() && (!search.is_empty() || self.favorites_only) {
                continue;
            }

            if has_dir_row {
                self.tree_rows.push(TreeRow::Directory {
                    rel_path: dir.rel_path.clone(),
                    expanded: dir_expanded,
                    doc_count: dir.documents.len(),
                });
                if dir_expanded {
                    self.tree_rows.extend(dir_doc_rows);
                }
            } else {
                self.tree_rows.extend(dir_doc_rows);
            }
        }

        if self.tree_selected >= self.tree_rows.len() {
            self.tree_selected = self.tree_rows.len().saturating_sub(1);
        }
    }

    pub(crate) fn first_request_id(&self) -> Option<String> {
        self.tree_rows.iter().find_map(|row| match row {
            TreeRow::Request { stable_id, .. } => Some(stable_id.clone()),
            _ => None,
        })
    }

    pub fn select_request_by_id(&mut self, stable_id: &str) {
        self.sync_active_tab_state();
        self.url_editor = None;
        let prev_was_load = self
            .selected_request()
            .is_some_and(|(_, r)| is_load_block(&r.block));
        self.selected_request_id = Some(stable_id.to_string());
        self.tab_bar
            .open_or_focus(stable_id, self.request_tab, self.response_tab);
        if let Some(pos) = self
            .tree_rows
            .iter()
            .position(|r| matches!(r, TreeRow::Request { stable_id: id, .. } if id == stable_id))
        {
            self.tree_selected = pos;
        }
        self.req_row_selected = 0;
        self.req_body_scroll = 0;
        self.req_preview_scroll = 0;
        self.req_source_scroll = 0;
        self.req_reveal_secrets = false;

        // Normalize RequestTab for the selected block (plan blocks don't have Params/Headers/Body/Preview;
        // gRPC blocks omit Params; regular requests don't show the Load tab unless they carry load directives).
        if let Some((_, req)) = self.selected_request() {
            let tabs = if req.block.is_plan {
                &RequestTab::LOAD_PLAN[..]
            } else if req.block.protocol == Protocol::Grpc {
                &RequestTab::GRPC[..]
            } else if is_load_block(&req.block) {
                &RequestTab::LOAD_HTTP[..]
            } else {
                &RequestTab::ALL[..]
            };
            if !tabs.contains(&self.request_tab) || (!prev_was_load && tabs[0] == RequestTab::Load)
            {
                self.request_tab = tabs[0];
            }
        }

        let curr_is_load = self
            .selected_request()
            .is_some_and(|(_, r)| is_load_block(&r.block));

        // If this request already has a session execution or load run, focus it in the response inspector.
        if let Some(exec_id) = self.request_latest_exec.get(stable_id).cloned() {
            self.inspect_live_execution(&exec_id);
        } else if curr_is_load || self.load_runs.contains_key(stable_id) {
            self.inspected_response = Some(InspectedResponse::LoadBenchmark(stable_id.to_string()));
            self.load_resp_scroll = 0;
            if self.load_response_tab == LoadResponseTab::Scenarios
                && !self.current_load_has_scenarios()
            {
                self.load_response_tab = LoadResponseTab::Summary;
            }
        } else if let Some(InspectedResponse::LoadBenchmark(prev_id)) = &self.inspected_response
            && !self.load_runs.contains_key(prev_id)
        {
            // Leaving an un-run load block for a regular HTTP request restores the standard HTTP panel.
            self.inspected_response = None;
            self.load_resp_scroll = 0;
        }
        self.refresh_environment_inspection();
        self.refresh_request_history();
    }

    pub fn request_tabs_for_selected(&self) -> &'static [RequestTab] {
        match self.selected_request() {
            Some((_, req)) if req.block.is_plan => &RequestTab::LOAD_PLAN,
            Some((_, req)) if req.block.protocol == Protocol::Grpc => &RequestTab::GRPC,
            Some((_, req)) if is_load_block(&req.block) => &RequestTab::LOAD_HTTP,
            _ => &RequestTab::ALL,
        }
    }

    pub fn selected_request_is_grpc(&self) -> bool {
        self.selected_request()
            .is_some_and(|(_, req)| req.block.protocol == Protocol::Grpc)
    }

    pub fn current_inspected_is_grpc(&self) -> bool {
        match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => {
                self.executions.get(id).is_some_and(LiveExecution::is_grpc)
            }
            Some(InspectedResponse::Historical(detail)) => detail.record.protocol == Protocol::Grpc,
            Some(InspectedResponse::LoadBenchmark(_)) => false,
            None => self.selected_request_is_grpc(),
        }
    }

    pub fn effective_request_tab(&self) -> RequestTab {
        let tabs = self.request_tabs_for_selected();
        if tabs.contains(&self.request_tab) {
            self.request_tab
        } else {
            tabs[0]
        }
    }

    pub fn selected_load_override(&self) -> LoadOptionsOverride {
        self.selected_request_id
            .as_deref()
            .and_then(|id| self.load_overrides.get(id))
            .cloned()
            .unwrap_or_default()
    }

    pub fn selected_load_override_count(&self) -> usize {
        self.selected_request_id
            .as_deref()
            .and_then(|id| self.load_overrides.get(id))
            .map_or(0, LoadOptionsOverride::count)
    }

    /// Build a non-mutating preview of the selected block's load test plan (respecting temporary overrides).
    pub fn selected_load_plan_preview(&self) -> Option<Result<PreparedLoadTest, String>> {
        let (doc, req) = self.selected_request()?;
        let target_block = if req.block.is_plan {
            req.block.clone()
        } else {
            apply_overrides_to_block(&req.block, self.selected_override())
        };
        let target_idx = if req.block.is_plan {
            None
        } else {
            Some(req.block_index)
        };
        let mut parsed_doc = doc.parsed.clone();
        if let Some(idx) = target_idx
            && let Some(slot) = parsed_doc.blocks.get_mut(idx)
        {
            *slot = target_block.clone();
        }
        let overrides = self.selected_load_override();
        Some(
            prepare_load_test(
                &doc.abs_path,
                parsed_doc,
                self.inspected_env.to_core_env(),
                &target_block,
                target_idx,
                &overrides,
                self.effective_config.transport.value,
                BTreeMap::new(),
            )
            .map_err(|e| e.to_string()),
        )
    }

    pub fn is_showing_load_response(&self) -> bool {
        matches!(
            self.inspected_response,
            Some(InspectedResponse::LoadBenchmark(_))
        ) || (self.inspected_response.is_none()
            && self
                .selected_request()
                .is_some_and(|(_, r)| is_load_block(&r.block)))
    }

    pub fn current_load_run(&self) -> Option<&LoadRunRecord> {
        match &self.inspected_response {
            Some(InspectedResponse::LoadBenchmark(req_id)) => self.load_runs.get(req_id),
            _ => None,
        }
    }

    pub fn current_load_has_scenarios(&self) -> bool {
        if let Some(rec) = self.current_load_run() {
            rec.latest.report.breakdown.is_some()
                || matches!(rec.last_prepared.target, LoadTarget::ScenarioPlan { .. })
        } else {
            self.selected_request()
                .is_some_and(|(_, r)| r.block.is_plan)
        }
    }

    pub fn selected_request(&self) -> Option<(&WorkspaceDocument, &WorkspaceRequest)> {
        let id = self.selected_request_id.as_deref()?;
        self.workspace.as_ref()?.find_request(id)
    }

    pub fn selected_override(&self) -> Option<&RequestOverride> {
        let proj = self.active_project.as_ref()?;
        let req_id = self.selected_request_id.as_deref()?;
        self.overrides.get(&proj.id, &self.active_env, req_id)
    }

    pub fn selected_override_is_stale(&self) -> bool {
        let Some((_, req)) = self.selected_request() else {
            return false;
        };
        self.selected_override()
            .is_some_and(|ov| ov.is_stale(&req.identity.semantic_fingerprint))
    }

    pub fn effective_selected_block(&self) -> Option<crate::document::RequestBlock> {
        let (_, req) = self.selected_request()?;
        Some(apply_overrides_to_block(
            &req.block,
            self.selected_override(),
        ))
    }

    /// Query params for rendering in the Request Params tab (preserving disabled rows so
    /// `Space` toggles them cleanly in place).
    pub fn display_query_params(&self) -> Vec<QueryParamRow> {
        let Some((_, req)) = self.selected_request() else {
            return Vec::new();
        };
        if let Some(ov) = self.selected_override() {
            if let Some(url) = &ov.url_override {
                return parse_url_query_params(url).1;
            }
            if let Some(params) = &ov.query_params {
                return params.clone();
            }
        }
        parse_url_query_params(&req.block.url).1
    }

    /// Headers for rendering in the Request Headers tab (`(name, value, origin, enabled)`),
    /// keeping disabled headers visible so `Space` toggles them back on cleanly.
    pub fn display_headers(&self) -> Vec<(String, String, &'static str, bool)> {
        let Some((doc, req)) = self.selected_request() else {
            return Vec::new();
        };
        let ov = self.selected_override();
        let disabled = ov.map(|o| &o.disabled_headers);
        let ov_map = ov.map(|o| &o.header_overrides);

        let mut rows: Vec<(String, String, &'static str)> = Vec::new();
        for h in &self.inspected_env.default_headers {
            rows.push((h.name.clone(), h.value.clone(), "env"));
        }
        if let Some(shared) = doc.parsed.shared_block() {
            for h in &shared.headers {
                rows.retain(|(k, _, _)| !k.eq_ignore_ascii_case(&h.name));
                rows.push((h.name.clone(), h.value.clone(), "shared"));
            }
        }
        for h in &req.block.headers {
            let lower = h.name.to_ascii_lowercase();
            let (val, origin) = match ov_map.and_then(|m| m.get(&lower)) {
                Some(Some(new_val)) => (new_val.clone(), "override"),
                Some(None) => continue,
                None => (h.value.clone(), "block"),
            };
            rows.retain(|(k, _, _)| !k.eq_ignore_ascii_case(&h.name));
            rows.push((h.name.clone(), val, origin));
        }
        if let Some(ov) = ov {
            for (name, value) in &ov.added_headers {
                rows.retain(|(k, _, _)| !k.eq_ignore_ascii_case(name));
                rows.push((name.clone(), value.clone(), "override"));
            }
        }

        rows.into_iter()
            .map(|(name, value, origin)| {
                let is_enabled = !disabled.is_some_and(|d| d.contains(&name.to_ascii_lowercase()));
                (name, value, origin, is_enabled)
            })
            .collect()
    }

    /// Build a safe, non-mutating resolved request preview for the Request `Preview` tab.
    /// Dynamic variables expand to `<dynamic: ...>`, unexecuted chains to `<chain: ...>`,
    /// and credentials/sensitive headers are masked unless `req_reveal_secrets` is enabled.
    pub fn resolved_preview_for_selected(&self) -> Option<ResolvedPreview> {
        let (doc, req) = self.selected_request()?;
        if req.block.is_plan {
            return None;
        }
        let eff_block = apply_overrides_to_block(&req.block, self.selected_override());
        let mode = self.effective_config.transport.value;
        let mut core_env = self.inspected_env.to_core_env();
        let prompt_vars = collect_prompt_specs(&doc.parsed, &eff_block);

        // If this HTTP request carries `# @load` / `# @data` directives, preview one sample
        // iteration (using row #1 of `# @data` when present) instead of rejecting it as
        // unsupported for single-request execution.
        let mut load_banner: Option<String> = None;
        let mut load_error: Option<String> = None;
        let mut final_block = eff_block.clone();
        if is_load_block(&eff_block) {
            match self.selected_load_plan_preview() {
                Some(Ok(prep)) => {
                    let mut banner = format!("Load Request · {}", prep.options.plan_summary());
                    if let Some(feeder) = &prep.data_feeder {
                        banner.push_str(&format!(" · Data: {}", feeder.summary()));
                        if let Some(row) = feeder.first_row() {
                            let mut data_obj = serde_json::Map::new();
                            for (k, v) in row {
                                data_obj.insert(k.clone(), serde_json::Value::String(v.clone()));
                                core_env.vars.insert(
                                    format!("data.{k}"),
                                    serde_json::Value::String(v.clone()),
                                );
                            }
                            core_env
                                .vars
                                .insert("data".to_string(), serde_json::Value::Object(data_obj));
                        }
                    }
                    banner.push_str(" · Press r or L to benchmark");
                    load_banner = Some(banner);
                }
                Some(Err(err)) => {
                    load_error = Some(err);
                }
                None => {}
            }
            final_block.metadata.remove("load");
            final_block.metadata.remove("data");
        }

        let mut dep_env_vars = core_env.vars.clone();
        if let Some(proj) = &self.active_project
            && let Some(sv) = self
                .session_var_overrides
                .get_scope(&proj.id, &self.active_env)
        {
            for (k, v) in sv {
                dep_env_vars.insert(k.clone(), serde_json::Value::String(v.clone()));
            }
        }

        let (pending_prereqs, dep_error) = match resolve_dependency_order(
            &doc.parsed,
            req.block_index,
            &doc.abs_path,
            &dep_env_vars,
            &self.chain_store,
        ) {
            Ok(indices) => {
                let labels = indices
                    .into_iter()
                    .map(|idx| {
                        let b = &doc.parsed.blocks[idx];
                        b.name
                            .clone()
                            .unwrap_or_else(|| format!("line {}", b.display_line()))
                    })
                    .collect();
                (labels, None)
            }
            Err(err) => (Vec::new(), Some(err.to_string())),
        };
        let combined_pre_error = load_error.or(dep_error);

        if let Some(proj) = &self.active_project
            && let Some(sv) = self
                .session_var_overrides
                .get_scope(&proj.id, &self.active_env)
        {
            for (k, v) in sv {
                final_block.variables.push(crate::document::VariableEntry {
                    name: k.clone(),
                    value: v.clone(),
                    line: req.block.icon_line,
                });
            }
        }

        let resolve_ctx = ResolveContext {
            mode,
            chain_store: Some(&self.chain_store),
            prompt_values: None,
            preview_mode: true,
        };
        let plan_result = resolve_request_plan(
            &doc.parsed,
            &final_block,
            &core_env,
            &doc.abs_path,
            &resolve_ctx,
        );
        // When Native mode rejects HTTP `# @curl-*` or `HTTP/3`, still resolve the URL/headers in
        // preview-only mode so the user can inspect the interpolated request without seeing a
        // duplicate copy of the top `! UNSUPPORTED` banner. Never fall back to Curl for gRPC.
        let plan_result = match plan_result {
            Err(crate::error::NuntioError::UnsupportedFeature { .. })
                if mode == TransportMode::Native && final_block.protocol == Protocol::Http =>
            {
                let curl_preview_ctx = ResolveContext {
                    mode: TransportMode::Curl,
                    chain_store: Some(&self.chain_store),
                    prompt_values: None,
                    preview_mode: true,
                };
                resolve_request_plan(
                    &doc.parsed,
                    &final_block,
                    &core_env,
                    &doc.abs_path,
                    &curl_preview_ctx,
                )
            }
            other => other,
        };
        match plan_result {
            Ok(plan) => {
                let protocol = plan.request.protocol();
                let grpc_schema = plan.request.grpc_schema().cloned();
                let scrubber = plan.request.secret_scrubber();
                let raw_target = plan.request.target_display();
                let url = if self.req_reveal_secrets {
                    raw_target
                } else {
                    redact_preview_url(&raw_target)
                };
                let headers = plan
                    .request
                    .headers
                    .iter()
                    .map(|h| {
                        let v = if self.req_reveal_secrets {
                            h.value.clone()
                        } else {
                            redact_metadata_value(&h.name, &h.value, Some(&scrubber))
                        };
                        (h.name.clone(), v)
                    })
                    .collect();
                let body_bytes = plan.request.body.len();
                let body_preview = if body_bytes == 0 {
                    String::new()
                } else if let Ok(text) = std::str::from_utf8(&plan.request.body) {
                    if text.len() > 8192 {
                        let mut end = 8192;
                        while end > 0 && !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        format!("{}…\n({body_bytes} bytes total)", &text[..end])
                    } else {
                        text.to_string()
                    }
                } else {
                    format!("<binary payload: {body_bytes} bytes>")
                };
                let redirect = plan.redirect.map(|r| {
                    format!(
                        "{} {}",
                        if r.overwrite { ">>!" } else { ">>" },
                        r.path.display()
                    )
                });
                Some(ResolvedPreview {
                    protocol,
                    method: plan.request.method_label().to_string(),
                    url,
                    headers,
                    grpc_schema,
                    body_preview,
                    body_bytes,
                    assertions: plan.assertions,
                    redirect,
                    jq_filter: plan.jq_filter,
                    pending_prereqs,
                    prompt_vars,
                    load_banner,
                    error: combined_pre_error,
                })
            }
            Err(err) => Some(ResolvedPreview {
                protocol: eff_block.protocol,
                method: eff_block.method,
                url: eff_block.url,
                headers: Vec::new(),
                grpc_schema: None,
                body_preview: String::new(),
                body_bytes: 0,
                assertions: Vec::new(),
                redirect: None,
                jq_filter: None,
                pending_prereqs,
                prompt_vars,
                load_banner,
                error: if matches!(
                    req.validation,
                    crate::app::workspace::RequestValidationState::Unsupported { .. }
                ) && matches!(err, crate::error::NuntioError::UnsupportedFeature { .. })
                {
                    combined_pre_error
                } else {
                    Some(combined_pre_error.unwrap_or_else(|| err.to_string()))
                },
            }),
        }
    }

    /// Session executions ordered with active/streaming runs first, then newest completed runs.
    pub fn ordered_session_executions(&self) -> Vec<&LiveExecution> {
        let mut list: Vec<&LiveExecution> = self.executions.values().collect();
        list.sort_by(|a, b| {
            b.phase
                .is_active()
                .cmp(&a.phase.is_active())
                .then_with(|| b.snapshot.started_at.cmp(&a.snapshot.started_at))
        });
        list
    }

    pub fn current_inspected_assertions(&self) -> Option<&AssertionSummary> {
        match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => {
                self.executions.get(id).and_then(|e| e.assertions.as_ref())
            }
            Some(InspectedResponse::Historical(detail)) => detail.record.assertions.as_ref(),
            Some(InspectedResponse::LoadBenchmark(_)) | None => None,
        }
    }

    /// Store edited temporary request body from external `$EDITOR` into `RequestOverride`
    /// without touching any `.http` source file on disk.
    pub fn apply_temp_body_from_editor(&mut self, new_body: String) {
        let (Some(proj), Some((_, req))) = (self.active_project.clone(), self.selected_request())
        else {
            return;
        };
        let req_id = req.identity.stable_id.clone();
        let fp = req.identity.semantic_fingerprint.clone();
        let ov = self
            .overrides
            .get_or_create_mut(&proj.id, &self.active_env, &req_id, &fp);
        ov.body_override = Some(new_body);
        self.set_status(
            "Updated temporary request body from external editor (source file untouched)",
            false,
        );
    }

    pub fn refresh_environment_inspection(&mut self) {
        let Some(proj) = &self.active_project else {
            return;
        };
        let req_dir = self
            .selected_request()
            .and_then(|(doc, _)| doc.abs_path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| proj.root_path.clone());

        self.discovered_profiles = discover_profiles(
            &proj.root_path,
            Some(&req_dir),
            self.project_config.as_ref(),
            &self.effective_config,
        );
        if let Some(idx) = self
            .discovered_profiles
            .iter()
            .position(|p| p.name == self.active_env)
        {
            self.env_profile_selected = idx;
        }

        let doc_ctx = self
            .selected_request()
            .map(|(doc, req)| (&doc.parsed, Some(&req.block), doc.abs_path.as_path()));
        let session_vars = self
            .session_var_overrides
            .get_scope(&proj.id, &self.active_env);

        match resolve_env_with_provenance(
            &proj.root_path,
            &req_dir,
            &self.active_env,
            self.project_config.as_ref(),
            Some(&self.global_envs),
            Some(&self.ctx.paths.environments_file()),
            doc_ctx,
            session_vars,
            None,
        ) {
            Ok(mut inspected) => {
                inspected.apply_exported_vars(self.chain_store.exported_vars());
                self.inspected_env = inspected;
            }
            Err(e) => {
                let mut inspected = InspectedEnv {
                    profile: self.active_env.clone(),
                    warnings: vec![e.to_string()],
                    ..Default::default()
                };
                inspected.apply_exported_vars(self.chain_store.exported_vars());
                self.inspected_env = inspected;
            }
        }
    }

    pub fn refresh_request_history(&mut self) {
        self.request_history_rows.clear();
        self.request_history_selected = 0;
        let Some(req_id) = &self.selected_request_id else {
            return;
        };
        let Some(store_arc) = &self.history else {
            return;
        };
        if let Ok(store) = store_arc.lock()
            && let Ok(rows) = store.query_executions(&HistoryQuery {
                request_id: Some(req_id.clone()),
                limit: 50,
                ..Default::default()
            })
        {
            self.request_history_rows = rows;
        }
    }

    pub fn refresh_global_history(&mut self) {
        self.global_history_rows.clear();
        let Some(store_arc) = &self.history else {
            return;
        };
        let project_id = if self.global_history_project_only {
            self.active_project.as_ref().map(|p| p.id.clone())
        } else {
            None
        };
        if let Ok(store) = store_arc.lock()
            && let Ok(rows) = store.query_executions(&HistoryQuery {
                project_id,
                search: if self.global_history_search.trim().is_empty() {
                    None
                } else {
                    Some(self.global_history_search.clone())
                },
                limit: 50,
                offset: self.global_history_page * 50,
                ..Default::default()
            })
        {
            self.global_history_rows = rows;
            if self.global_history_selected >= self.global_history_rows.len() {
                self.global_history_selected = self.global_history_rows.len().saturating_sub(1);
            }
        }
    }

    pub fn inspect_live_execution(&mut self, exec_id: &str) {
        self.inspected_response = Some(InspectedResponse::Live(exec_id.to_string()));
        self.response_scroll = 0;
        self.response_hscroll = 0;
        self.response_header_selected = 0;
        self.response_tests_selected = 0;
        self.response_reveal_secrets = false;
        self.sse_display_paused = false;
        self.sse_paused_snapshot_len = None;
        self.sse_event_selected = 0;
        if self
            .applied_filter
            .as_ref()
            .is_some_and(|f| f.execution_id != exec_id)
        {
            self.applied_filter = None;
        }
        if self
            .live_jq
            .as_ref()
            .is_some_and(|jq| jq.execution_id != exec_id)
        {
            self.live_jq = None;
        }
        if let Some(exec) = self.executions.get(exec_id) {
            if exec.is_sse && self.response_tab == ResponseTab::Body {
                self.response_tab = ResponseTab::Events;
            } else if !exec.is_sse && self.response_tab == ResponseTab::Events {
                self.response_tab = ResponseTab::Body;
            }
            if self.applied_filter.is_none()
                && let Some((expr, out)) = &exec.jq_applied
            {
                self.applied_filter = Some(AppliedFilter {
                    execution_id: exec_id.to_string(),
                    expression: expr.clone(),
                    output: out.clone(),
                    truncated: false,
                });
            }
            self.rebuild_json_tree_if_needed();
            self.rebuild_json_table_if_needed();
        }
    }

    pub fn inspect_historical_execution(&mut self, exec_id: &str) {
        let Some(store_arc) = &self.history else {
            self.set_status("History store unavailable", true);
            return;
        };
        let detail = store_arc
            .lock()
            .ok()
            .and_then(|store| store.get_execution_detail(exec_id).ok().flatten());
        match detail {
            Some(d) => {
                self.inspected_response = Some(InspectedResponse::Historical(Box::new(d)));
                self.response_scroll = 0;
                self.response_hscroll = 0;
                self.response_header_selected = 0;
                self.response_tests_selected = 0;
                self.response_reveal_secrets = false;
                self.applied_filter = None;
                self.live_jq = None;
                if self.response_tab == ResponseTab::Events {
                    self.response_tab = ResponseTab::Body;
                }
                self.rebuild_json_tree_if_needed();
                self.rebuild_json_table_if_needed();
                self.set_status(
                    format!(
                        "Inspecting historical execution {} (read-only)",
                        &exec_id[..exec_id.len().min(8)]
                    ),
                    false,
                );
            }
            None => {
                self.set_status("Historical execution not found", true);
            }
        }
    }

    pub fn current_inspected_live(&self) -> Option<&LiveExecution> {
        match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => self.executions.get(id),
            _ => None,
        }
    }

    pub fn current_inspected_bytes(&self) -> Option<&[u8]> {
        match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => {
                self.executions.get(id).map(|e| e.retained_body.as_slice())
            }
            Some(InspectedResponse::Historical(detail)) => detail.response_payload.as_deref(),
            Some(InspectedResponse::LoadBenchmark(_)) | None => None,
        }
    }

    pub fn current_inspected_exec_id(&self) -> Option<&str> {
        match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => Some(id.as_str()),
            Some(InspectedResponse::Historical(detail)) => Some(detail.record.id.as_str()),
            Some(InspectedResponse::LoadBenchmark(_)) | None => None,
        }
    }

    pub fn rebuild_json_tree_if_needed(&mut self) {
        if !self.response_tree_mode {
            return;
        }
        let source_bytes: Option<Vec<u8>> = if let Some(filter) = &self.applied_filter {
            Some(filter.output.as_bytes().to_vec())
        } else {
            self.current_inspected_bytes().map(|b| b.to_vec())
        };
        self.json_tree = source_bytes.as_deref().and_then(JsonTreeState::from_bytes);
    }

    pub fn rebuild_json_table_if_needed(&mut self) {
        if !self.response_table_mode {
            return;
        }
        let source_bytes: Option<Vec<u8>> = if let Some(filter) = &self.applied_filter {
            Some(filter.output.as_bytes().to_vec())
        } else {
            self.current_inspected_bytes().map(|b| b.to_vec())
        };
        self.json_table = source_bytes.as_deref().and_then(JsonTableView::from_bytes);
    }

    pub fn active_pre_send_error(&self) -> Option<&str> {
        let (req_id, msg) = self.pre_send_error.as_ref()?;
        if self.selected_request_id.as_deref() == Some(req_id.as_str()) {
            Some(msg.as_str())
        } else {
            None
        }
    }

    /// Register a newly spawned live execution and focus it in the response inspector.
    pub fn register_started_execution(&mut self, live: LiveExecution, cancel_handle: CancelHandle) {
        self.pre_send_error = None;
        let exec_id = live.snapshot.id.clone();
        let req_id = live.snapshot.request_id.clone();
        if let Some(chain) = &mut self.active_chain_queue
            && chain.in_flight_exec_id.is_none()
        {
            chain.in_flight_exec_id = Some(exec_id.clone());
        }
        self.executions.insert(exec_id.clone(), live);
        self.cancel_handles.insert(exec_id.clone(), cancel_handle);
        self.request_latest_exec.insert(req_id, exec_id.clone());
        self.inspect_live_execution(&exec_id);
        self.set_status("Executing request…", false);
    }

    /// Apply an asynchronous `ExecutionEvent` without overwriting unrelated response views.
    /// Returns follow-up `Effect`s when an explicitly approved request chain advances to its next step.
    pub fn apply_execution_event(&mut self, ev: ExecutionEvent) -> Vec<Effect> {
        let max_capture = usize::try_from(self.effective_config.stream_max_capture_bytes.value)
            .unwrap_or(4 * 1024 * 1024);
        let max_events = self.effective_config.stream_max_events.value;

        match ev {
            ExecutionEvent::Headers { execution_id, head } => {
                let is_inspected = matches!(
                    &self.inspected_response,
                    Some(InspectedResponse::Live(id)) if id == &execution_id
                );
                if let Some(exec) = self.executions.get_mut(&execution_id) {
                    exec.status = head.http_status();
                    exec.response_status = Some(head.status);
                    exec.grpc_message = head.grpc_message().map(str::to_string);
                    exec.http_version = if head.http_version.is_empty() {
                        None
                    } else {
                        Some(head.http_version)
                    };
                    exec.headers_ms = Some(head.headers_ms);
                    exec.response_headers = head.headers;
                    exec.response_trailers = head.trailers;
                    exec.is_sse = head.is_sse;
                    exec.phase = if head.is_sse {
                        ExecutionPhase::Streaming
                    } else {
                        ExecutionPhase::Receiving
                    };
                }
                if is_inspected {
                    if head.is_sse {
                        self.response_tab = ResponseTab::Events;
                        self.set_status("SSE stream connected — waiting for events…", false);
                    } else {
                        match head.status {
                            crate::protocol::ResponseStatus::Http(code) => {
                                self.set_status(format!("HTTP {code} received"), false);
                            }
                            crate::protocol::ResponseStatus::Grpc(code) => {
                                self.set_status(
                                    format!(
                                        "gRPC {} ({}) received",
                                        code.canonical_name(),
                                        code.as_u16()
                                    ),
                                    false,
                                );
                            }
                        }
                    }
                }
                Vec::new()
            }
            ExecutionEvent::DataUpdate {
                execution_id,
                received_bytes,
                chunk,
                new_sse_events,
            } => {
                let is_inspected = matches!(
                    &self.inspected_response,
                    Some(InspectedResponse::Live(id)) if id == &execution_id
                );
                let mut new_event_count = 0usize;
                if let Some(exec) = self.executions.get_mut(&execution_id) {
                    exec.received_bytes = received_bytes;
                    append_bounded_body(exec, &chunk, max_capture);
                    if !new_sse_events.is_empty() {
                        append_bounded_sse_events(exec, new_sse_events, max_events);
                    }
                    new_event_count = exec.sse_events.len();
                }
                if is_inspected
                    && self.sse_follow_tail
                    && !self.sse_display_paused
                    && new_event_count > 0
                {
                    self.sse_event_selected = new_event_count.saturating_sub(1);
                }
                Vec::new()
            }
            ExecutionEvent::Finished {
                execution_id,
                completion,
                total_ms,
                received_bytes,
                trailing_sse_event,
                error_category,
                error_message,
                persisted,
                persistence_warning,
                assertions,
                exported_vars,
                chain_entry,
                redirect_written,
                jq_applied,
                post_warnings,
            } => {
                self.cancel_handles.remove(&execution_id);
                let is_inspected = matches!(
                    &self.inspected_response,
                    Some(InspectedResponse::Live(id)) if id == &execution_id
                );

                let assertions = assertions.map(|b| *b);
                let chain_entry = chain_entry.map(|b| *b);
                let trailing_sse_event = trailing_sse_event.map(|b| *b);

                let status_text;
                let mut is_err;
                let exec_response_status;
                if let Some(exec) = self.executions.get_mut(&execution_id) {
                    exec.total_ms = Some(total_ms);
                    exec.received_bytes = received_bytes;
                    if let Some(tail) = trailing_sse_event {
                        append_bounded_sse_events(exec, vec![tail], max_events);
                    }
                    exec.error_category = error_category.clone();
                    exec.error_message = error_message.clone();
                    exec.persisted = persisted;
                    exec.persistence_warning = persistence_warning.clone();
                    exec.assertions = assertions.clone();
                    exec.exported_vars = exported_vars.clone();
                    exec.redirect_written = redirect_written.clone();
                    exec.jq_applied = jq_applied.clone();
                    exec.post_warnings = post_warnings.clone();
                    exec_response_status = exec.response_status;

                    match completion {
                        ExecutionCompletion::Closed => {
                            exec.phase = ExecutionPhase::Completed;
                            exec.eligible_for_dependency = chain_entry.is_some();
                            let completed_headline = match exec.response_status {
                                Some(ResponseStatus::Grpc(code)) => {
                                    let mut base = format!(
                                        "Completed {} in {total_ms}ms ({received_bytes} B)",
                                        ResponseStatus::Grpc(code).display_name()
                                    );
                                    if let Some(msg) = exec
                                        .grpc_message
                                        .as_deref()
                                        .filter(|m| !m.trim().is_empty())
                                    {
                                        base.push_str(": ");
                                        base.push_str(&sanitize_terminal_inline(msg));
                                    }
                                    base
                                }
                                Some(ResponseStatus::Http(code)) => {
                                    format!(
                                        "Completed HTTP {code} in {total_ms}ms ({received_bytes} B)"
                                    )
                                }
                                None => format!(
                                    "Completed HTTP {} in {total_ms}ms ({received_bytes} B)",
                                    exec.status
                                        .map(|s| s.to_string())
                                        .unwrap_or_else(|| "-".into())
                                ),
                            };
                            let mut parts = vec![completed_headline];
                            is_err = false;
                            if let Some(ref a) = assertions {
                                if a.all_passed() {
                                    parts.push(format!("Tests {}/{} PASS", a.passed, a.total));
                                } else {
                                    parts.push(format!("Tests {}/{} FAIL", a.failed, a.total));
                                    is_err = true;
                                }
                            }
                            if !exported_vars.is_empty() {
                                parts.push(format!("exported {} var(s)", exported_vars.len()));
                            }
                            if let Some(ref p) = redirect_written {
                                parts.push(format!("wrote {}", p.display()));
                            }
                            if !post_warnings.is_empty() {
                                parts.push(post_warnings.join("; "));
                                is_err = true;
                            }
                            status_text = parts.join(" · ");
                        }
                        ExecutionCompletion::Cancelled => {
                            exec.phase = ExecutionPhase::Cancelled;
                            exec.eligible_for_dependency = false;
                            status_text = format!("Execution cancelled after {total_ms}ms");
                            is_err = false;
                        }
                        ExecutionCompletion::Error | ExecutionCompletion::Interrupted => {
                            let msg = error_message
                                .clone()
                                .unwrap_or_else(|| "transport error".to_string());
                            exec.phase = ExecutionPhase::Error(msg.clone());
                            exec.eligible_for_dependency = false;
                            status_text = format!("Execution failed: {msg}");
                            is_err = true;
                        }
                        ExecutionCompletion::Running => {
                            status_text = String::new();
                            is_err = false;
                        }
                    }
                } else {
                    return Vec::new();
                }

                // Strictly populate in-session ChainStore ONLY for completed Closed executions!
                if completion == ExecutionCompletion::Closed {
                    if let Some((key, record)) = chain_entry {
                        self.chain_store.record_eligible(key, record);
                    }
                    if !exported_vars.is_empty() {
                        for exp in exported_vars {
                            self.chain_store.set_exported(exp);
                        }
                        self.refresh_environment_inspection();
                    }
                    if is_inspected && let Some((expr, out)) = jq_applied {
                        self.applied_filter = Some(AppliedFilter {
                            execution_id: execution_id.clone(),
                            expression: expr,
                            output: out,
                            truncated: false,
                        });
                    }
                }

                if is_inspected {
                    self.rebuild_json_tree_if_needed();
                    self.rebuild_json_table_if_needed();
                    if let Some(warn) = persistence_warning {
                        self.set_status(format!("{status_text} [history warn: {warn}]"), true);
                    } else if !status_text.is_empty() {
                        self.set_status(status_text, is_err);
                    }
                }
                self.refresh_request_history();

                // Advance approved multi-step chain if this execution belonged to it
                if self
                    .active_chain_queue
                    .as_ref()
                    .and_then(|c| c.in_flight_exec_id.as_deref())
                    == Some(execution_id.as_str())
                {
                    return self.advance_active_chain(
                        completion,
                        exec_response_status,
                        assertions.as_ref(),
                    );
                }

                Vec::new()
            }
        }
    }

    pub fn apply_jq_result(
        &mut self,
        seq: u64,
        execution_id: String,
        expression: String,
        result: Result<crate::app::filters::JqFilterOutput, crate::error::NuntioError>,
    ) {
        if seq != 0 && seq < self.jq_request_seq {
            return;
        }
        if self.current_inspected_exec_id() != Some(execution_id.as_str()) {
            return;
        }

        match result {
            Ok(out) => {
                let out_bytes = out.stdout.len();
                let out_trunc = out.truncated;
                self.applied_filter = Some(AppliedFilter {
                    execution_id,
                    expression: expression.clone(),
                    output: out.stdout,
                    truncated: out_trunc,
                });
                self.response_scroll = 0;
                self.rebuild_json_tree_if_needed();
                self.rebuild_json_table_if_needed();

                if let Some(jq) = &mut self.live_jq {
                    jq.status = LiveJqStatus::Ok {
                        bytes: out_bytes,
                        truncated: out_trunc,
                    };
                } else {
                    if !self.filter_history.contains(&expression) {
                        self.filter_history.insert(0, expression.clone());
                        self.filter_history.truncate(20);
                    }
                    self.overlay = None;
                    self.set_status(format!("Applied jq filter: {expression}"), false);
                }
            }
            Err(err) => {
                if let Some(jq) = &mut self.live_jq {
                    // Non-destructive: keep displaying the last valid filtered/original response underneath!
                    jq.status = LiveJqStatus::Error(compact_jq_error(&err.to_string()));
                } else if let Some(Overlay::FilterEditor { error, .. }) = &mut self.overlay {
                    *error = Some(err.to_string());
                } else {
                    self.set_status(err.to_string(), true);
                }
            }
        }
    }

    /// Filtered project list for the Project Selector screen.
    pub fn filtered_projects(&self) -> Vec<(String, crate::app::projects::ProjectEntry)> {
        let q = self.project_search.trim().to_ascii_lowercase();
        self.registry
            .list_ordered()
            .into_iter()
            .filter(|(alias, entry)| {
                if q.is_empty() {
                    return true;
                }
                alias.to_ascii_lowercase().contains(&q)
                    || entry.name.to_ascii_lowercase().contains(&q)
                    || entry.path.to_ascii_lowercase().contains(&q)
            })
            .map(|(a, e)| (a, e.clone()))
            .collect()
    }

    /// Fuzzy-filtered requests for `Overlay::FuzzyFinder`.
    pub fn fuzzy_matches(&self, query: &str) -> Vec<&WorkspaceRequest> {
        let Some(ws) = &self.workspace else {
            return Vec::new();
        };
        let q = query.trim().to_ascii_lowercase();
        let mut results: Vec<(&WorkspaceRequest, usize)> = Vec::new();
        for req in ws.all_requests() {
            if q.is_empty() {
                results.push((req, 0));
                continue;
            }
            let hay = format!(
                "{} {} {} {} {}",
                req.method,
                req.label,
                req.identity.heading.as_deref().unwrap_or(""),
                req.url_template,
                req.identity.source_rel_path
            )
            .to_ascii_lowercase();
            if let Some(pos) = hay.find(&q) {
                results.push((req, pos));
            } else if is_subsequence(&q, &hay) {
                results.push((req, 1000));
            }
        }
        results.sort_by_key(|(_, score)| *score);
        results.into_iter().map(|(r, _)| r).collect()
    }

    /// Open the unified searchable Command Palette (`Nuntio Commands` or `Keyboard Shortcuts`),
    /// capturing the originating workspace, environment, request, tab, and execution context.
    pub fn open_command_palette(&mut self) {
        self.open_command_palette_with_mode(false);
    }

    pub fn open_command_palette_with_mode(&mut self, shortcuts_only: bool) {
        let context = ActionContext::capture(self);
        self.overlay = Some(Overlay::CommandPalette {
            query: String::new(),
            selected: 0,
            category_index: 0,
            shortcuts_only,
            context,
        });
    }

    /// Execute an action selected from the unified Command Palette while strictly
    /// preserving its captured originating [`ActionContext`] and validating availability.
    pub fn execute_palette_action(
        &mut self,
        spec: &'static ActionSpec,
        ctx: &ActionContext,
    ) -> Vec<Effect> {
        // Context preservation guard: never act on a different workspace or request than invoked
        if let Some(orig_ws) = &ctx.workspace_id
            && self.active_project.as_ref().map(|p| p.id.as_str()) != Some(orig_ws.as_str())
        {
            self.set_status(
                "Action cancelled: active workspace changed since palette opened",
                true,
            );
            return Vec::new();
        }
        if matches!(
            spec.scope,
            ActionScope::RequestComposer | ActionScope::ResponseInspector
        ) && let Some(orig_req) = &ctx.request_id
            && self.selected_request_id.as_deref() != Some(orig_req.as_str())
        {
            self.select_request_by_id(orig_req);
        }

        // Strict availability verification (never silently substitute another action)
        let (avail, reason) = spec.availability_status(ctx, self);
        if !avail {
            self.set_status(
                format!(
                    "{} unavailable: {}",
                    spec.title,
                    reason.unwrap_or("not applicable in current context")
                ),
                true,
            );
            return Vec::new();
        }

        // Track recently used action IDs for palette ranking
        self.recent_action_ids.retain(|id| id != spec.id);
        self.recent_action_ids.insert(0, spec.id.to_string());
        self.recent_action_ids.truncate(12);

        self.dispatch_action(spec.bindable)
    }

    /// Primary keyboard event entry point. Strictly separates text-input mode and overlays
    /// from normal navigation so typing NEVER triggers global request execution shortcuts!
    pub fn handle_key(&mut self, ev: KeyEvent) -> Vec<Effect> {
        // Windows Console / Windows Terminal (and Kitty keyboard protocol) emit `KeyEventKind::Release`
        // on key-up in addition to `Press`/`Repeat`. Ignore releases so every keypress registers once.
        if ev.kind == KeyEventKind::Release {
            return Vec::new();
        }
        let ev = if cfg!(windows) {
            normalize_altgr(ev)
        } else {
            ev
        };

        // Any key answers the quit prompt: only the quit key itself confirms it
        let quit_confirmed = self
            .quit_prompt
            .take()
            .is_some_and(|prompt| Instant::now() < prompt.expires_at);

        // Ctrl-C always interrupts/closes safely
        if ev.modifiers.contains(KeyModifiers::CONTROL) && ev.code == KeyCode::Char('c') {
            return self.request_quit();
        }

        // 1. Active modal overlay captures all input
        if self.overlay.is_some() {
            return self.handle_overlay_key(ev);
        }

        // 1a. Active Jump Mode captures hint keypresses (never executes requests!)
        if self.jump_state.is_some() {
            return self.handle_jump_key(ev);
        }

        // 1b. Active inline URL bar editor (`INSERT` mode) captures all typing
        if self.url_editor.is_some() {
            return self.handle_url_editor_key(ev);
        }

        // 1c. Active inline live `jq>` bar captures all typing (keeping response visible!)
        if self.live_jq.is_some() {
            return self.handle_live_jq_key(ev);
        }

        // 2. Active inline search input captures all typing
        if self.active_input.is_some() {
            return self.handle_inline_input_key(ev);
        }

        // 3. Context-specific shortcuts not in global keymap (numeric panel switch, sidebar resize, add/delete items)
        if let Some(effects) = self.handle_context_direct_key(ev) {
            return effects;
        }

        // 4. KeyMap dispatch
        if let Some(action) = self.keymap.resolve(ev) {
            // Running requests have their own confirmation, and other screens only close
            if action == BindableAction::Quit
                && !quit_confirmed
                && !self.quit_key_closes_screen()
                && self.active_execution_count() == 0
            {
                self.show_quit_prompt();
                return Vec::new();
            }
            return self.dispatch_action(action);
        }

        Vec::new()
    }

    pub fn handle_mouse(&mut self, ev: MouseEvent) -> Vec<Effect> {
        if !self.effective_config.mouse.value {
            return Vec::new();
        }

        // Overlay-specific mouse ergonomics (click-to-cursor in BodyEditor, click/scroll in FilePicker, scroll Help/Diff)
        if self.overlay.is_some() {
            return self.handle_overlay_mouse(ev);
        }

        let col = ev.column;
        let row = ev.row;

        // Active divider drag-to-resize
        if let Some(drag) = self.active_drag {
            match ev.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    if let Some(layout) = self.last_layout {
                        match drag {
                            MouseDragKind::SidebarBorder => {
                                let sb_x = layout.sidebar.map_or(0, |s| s.x);
                                let max_w = (layout.header.width / 2).max(20);
                                self.sidebar_width = col.saturating_sub(sb_x).clamp(20, max_w);
                            }
                            MouseDragKind::RequestResponseSplit => {
                                if layout.orientation == LayoutOrientation::SideBySide {
                                    let panes_x = layout.request.map_or(0, |r| r.x);
                                    let panes_w =
                                        layout.header.width.saturating_sub(panes_x).max(1);
                                    let rel_x = col.saturating_sub(panes_x);
                                    let pct = ((rel_x as u32 * 100) / panes_w as u32) as u16;
                                    self.request_ratio_percent = pct.clamp(25, 70);
                                } else {
                                    let body_top = layout
                                        .request
                                        .map_or(layout.header.y + layout.header.height, |r| r.y);
                                    let body_h =
                                        layout.status_bar.y.saturating_sub(body_top).max(1);
                                    let rel_y = row.saturating_sub(body_top);
                                    let pct = ((rel_y as u32 * 100) / body_h as u32) as u16;
                                    self.request_ratio_percent = pct.clamp(25, 70);
                                }
                            }
                        }
                    }
                    return Vec::new();
                }
                MouseEventKind::Up(_) => {
                    self.active_drag = None;
                    return vec![Effect::SaveSession];
                }
                _ => {}
            }
        }

        match ev.kind {
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let down = matches!(ev.kind, MouseEventKind::ScrollDown);
                if self.screen == Screen::Workspace
                    && self.zoomed_panel.is_none()
                    && let Some(layout) = self.last_layout
                    && layout.mode != LayoutMode::Narrow
                {
                    let prev_focus = self.focused_panel;
                    if let Some(r) = layout.sidebar
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Workspace;
                        self.handle_move_vertical(down);
                        self.focused_panel = prev_focus;
                        return Vec::new();
                    } else if let Some(r) = layout.request
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Request;
                        self.handle_move_vertical(down);
                        self.focused_panel = prev_focus;
                        return Vec::new();
                    } else if let Some(r) = layout.response
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Response;
                        self.handle_move_vertical(down);
                        self.focused_panel = prev_focus;
                        return Vec::new();
                    }
                }
                self.handle_move_vertical(down);
                Vec::new()
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(layout) = self.last_layout
                    && let Some(effects) = self.handle_chrome_mouse_click(layout, col, row)
                {
                    return effects;
                }
                if self.screen == Screen::Workspace
                    && let Some(layout) = self.last_layout
                {
                    // Narrow-mode panel tab bar clicks
                    if layout.mode == LayoutMode::Narrow
                        && self.zoomed_panel.is_none()
                        && let Some(tabs_rect) = layout.narrow_tabs
                        && point_in_rect(col, row, tabs_rect)
                    {
                        let third = (tabs_rect.width / 3).max(1);
                        let rel_x = col.saturating_sub(tabs_rect.x);
                        self.focused_panel = if rel_x < third {
                            Panel::Workspace
                        } else if rel_x < third * 2 {
                            Panel::Request
                        } else {
                            Panel::Response
                        };
                        return Vec::new();
                    }

                    // Check divider borders first for drag-to-resize (Wide/Medium non-zoomed)
                    if layout.mode != LayoutMode::Narrow && self.zoomed_panel.is_none() {
                        if let Some(div) = layout.sidebar_divider
                            && point_in_rect(col, row, div)
                        {
                            self.active_drag = Some(MouseDragKind::SidebarBorder);
                            return Vec::new();
                        }
                        if let Some(div) = layout.split_divider
                            && point_in_rect(col, row, div)
                        {
                            self.active_drag = Some(MouseDragKind::RequestResponseSplit);
                            return Vec::new();
                        }
                    }

                    // Resolve effective rects respecting zoom / narrow mode
                    let body_rect = ratatui::layout::Rect::new(
                        layout.header.x,
                        layout.header.y + layout.header.height,
                        layout.header.width,
                        layout
                            .status_bar
                            .y
                            .saturating_sub(layout.header.y + layout.header.height),
                    );
                    let sidebar_rect = match self.zoomed_panel {
                        Some(Panel::Workspace) => Some(body_rect),
                        Some(_) => None,
                        None if layout.mode == LayoutMode::Narrow => {
                            if self.focused_panel == Panel::Workspace {
                                layout.sidebar
                            } else {
                                None
                            }
                        }
                        None => layout.sidebar,
                    };
                    let request_rect = match self.zoomed_panel {
                        Some(Panel::Request) => Some(body_rect),
                        Some(_) => None,
                        None if layout.mode == LayoutMode::Narrow => {
                            if self.focused_panel == Panel::Request {
                                layout.request
                            } else {
                                None
                            }
                        }
                        None => layout.request,
                    };
                    let response_rect = match self.zoomed_panel {
                        Some(Panel::Response) => Some(body_rect),
                        Some(_) => None,
                        None if layout.mode == LayoutMode::Narrow => {
                            if self.focused_panel == Panel::Response {
                                layout.response
                            } else {
                                None
                            }
                        }
                        None => layout.response,
                    };

                    if let Some(r) = sidebar_rect
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Workspace;
                        self.handle_sidebar_mouse_click(r, row);
                    } else if let Some(r) = request_rect
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Request;
                        return self.handle_request_mouse_click(r, col, row);
                    } else if let Some(r) = response_rect
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Response;
                        return self.handle_response_mouse_click(r, col, row);
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn handle_overlay_mouse(&mut self, ev: MouseEvent) -> Vec<Effect> {
        let Some(mut overlay) = self.overlay.take() else {
            return Vec::new();
        };
        let area = self.last_layout.map(|l| {
            ratatui::layout::Rect::new(0, 0, l.header.width, l.status_bar.y + l.status_bar.height)
        });

        match (&mut overlay, ev.kind) {
            (Overlay::BodyEditor(editor), MouseEventKind::ScrollDown) => {
                editor.scroll_by(3);
            }
            (Overlay::BodyEditor(editor), MouseEventKind::ScrollUp) => {
                editor.scroll_by(-3);
            }
            (Overlay::BodyEditor(editor), MouseEventKind::Down(MouseButton::Left)) => {
                if let Some(full) = area {
                    let modal = crate::tui::layout::centered_rect(88, 82, full);
                    let inner_x = modal.x + 1;
                    let inner_y = modal.y + 1;
                    let gutter = editor.lines.len().max(1).to_string().len().max(3) + 3;
                    if ev.row >= inner_y
                        && ev.row < modal.y + modal.height.saturating_sub(3)
                        && ev.column >= inner_x
                    {
                        let v_row = (ev.row - inner_y) as usize;
                        let v_col = (ev.column - inner_x).saturating_sub(gutter as u16) as usize;
                        editor.click_at(v_row, v_col);
                    }
                }
            }
            (Overlay::FilePicker(picker), MouseEventKind::ScrollDown) => {
                picker.move_selection(1);
            }
            (Overlay::FilePicker(picker), MouseEventKind::ScrollUp) => {
                picker.move_selection(-1);
            }
            (Overlay::FilePicker(picker), MouseEventKind::Down(MouseButton::Left)) => {
                if let Some(full) = area {
                    let modal = crate::tui::layout::centered_rect(82, 76, full);
                    let list_top = modal.y + 3;
                    let list_bottom = modal.y + modal.height.saturating_sub(3);
                    if ev.row >= list_top && ev.row < list_bottom {
                        let vh = (list_bottom - list_top) as usize;
                        let indices = picker.filtered_indices();
                        if !indices.is_empty() {
                            let sel = picker.selected.min(indices.len() - 1);
                            let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };
                            let clicked = scroll + (ev.row - list_top) as usize;
                            if clicked < indices.len() {
                                picker.selected = clicked;
                            }
                        }
                    }
                }
            }
            (
                Overlay::CommandPalette {
                    query,
                    selected,
                    category_index,
                    shortcuts_only,
                    context,
                },
                MouseEventKind::ScrollDown,
            ) => {
                let cats = palette_categories(self, context, *shortcuts_only);
                let cat_filter = (*category_index)
                    .checked_sub(1)
                    .and_then(|i| cats.get(i).copied());
                let len =
                    resolve_palette_actions(self, context, query, cat_filter, *shortcuts_only)
                        .len();
                if len > 0 {
                    *selected = (*selected + 1) % len;
                }
            }
            (
                Overlay::CommandPalette {
                    query,
                    selected,
                    category_index,
                    shortcuts_only,
                    context,
                },
                MouseEventKind::ScrollUp,
            ) => {
                let cats = palette_categories(self, context, *shortcuts_only);
                let cat_filter = (*category_index)
                    .checked_sub(1)
                    .and_then(|i| cats.get(i).copied());
                let len =
                    resolve_palette_actions(self, context, query, cat_filter, *shortcuts_only)
                        .len();
                if len > 0 {
                    *selected = (*selected + len - 1) % len;
                }
            }
            (
                Overlay::CommandPalette {
                    query,
                    selected,
                    category_index,
                    shortcuts_only,
                    context,
                },
                MouseEventKind::Down(MouseButton::Left),
            ) => {
                if let Some(full) = area {
                    let modal = crate::tui::layout::centered_rect(74, 74, full);
                    let inner_x = modal.x + 1;
                    let inner_y = modal.y + 1;
                    let inner_w = modal.width.saturating_sub(2);
                    let inner_h = modal.height.saturating_sub(2);
                    let cats = palette_categories(self, context, *shortcuts_only);
                    // Row 1 inside modal = rotated Category filter pills (` All  Request  Response ... `)
                    if ev.row == inner_y + 1
                        && ev.column >= inner_x
                        && ev.column < inner_x + inner_w
                    {
                        let total_tabs = cats.len() + 1;
                        let active_tab = (*category_index) % total_tabs;
                        let mut x = inner_x + 1;
                        for offset in 0..total_tabs {
                            let idx = (active_tab + offset) % total_tabs;
                            let label = if idx == 0 {
                                "All"
                            } else {
                                cats[idx - 1].label()
                            };
                            let w = (label.len() + 2) as u16;
                            if ev.column >= x && ev.column < x + w {
                                *category_index = idx;
                                *selected = 0;
                                break;
                            }
                            x += w + 1;
                        }
                    }
                    // List rows start at inner_y + 3 and end 3 rows before inner bottom
                    let list_top = inner_y + 3;
                    let list_bottom = inner_y + inner_h.saturating_sub(3);
                    if ev.row >= list_top && ev.row < list_bottom {
                        let cat_filter = (*category_index)
                            .checked_sub(1)
                            .and_then(|i| cats.get(i).copied());
                        let items = resolve_palette_actions(
                            self,
                            context,
                            query,
                            cat_filter,
                            *shortcuts_only,
                        );
                        if !items.is_empty() {
                            let cur_sel = (*selected).min(items.len() - 1);
                            let (rows, sel_vis) =
                                build_palette_display_rows(&items, query, cat_filter, cur_sel);
                            let vh = (list_bottom - list_top) as usize;
                            let scroll = if vh > 0 && sel_vis >= vh {
                                sel_vis - vh + 1
                            } else {
                                0
                            };
                            let clicked_row = scroll + (ev.row - list_top) as usize;
                            if let Some(PaletteDisplayRow::Action { action_index, item }) =
                                rows.get(clicked_row)
                            {
                                if *action_index == cur_sel && item.available {
                                    let spec = item.spec;
                                    let ctx_clone = context.clone();
                                    return self.execute_palette_action(spec, &ctx_clone);
                                }
                                *selected = *action_index;
                            }
                        }
                    }
                }
            }
            (Overlay::Help { scroll }, MouseEventKind::ScrollDown) => {
                *scroll = scroll.saturating_add(2);
            }
            (Overlay::Help { scroll }, MouseEventKind::ScrollUp) => {
                *scroll = scroll.saturating_sub(2);
            }
            (Overlay::DiffViewer { diff, scroll }, MouseEventKind::ScrollDown) => {
                *scroll = (*scroll + 2).min(diff.lines.len().saturating_sub(1));
            }
            (Overlay::DiffViewer { scroll, .. }, MouseEventKind::ScrollUp) => {
                *scroll = scroll.saturating_sub(2);
            }
            (Overlay::ActiveExecutions { selected }, MouseEventKind::ScrollDown) => {
                let len = self.ordered_session_executions().len();
                if len > 0 {
                    *selected = (*selected + 1).min(len - 1);
                }
            }
            (Overlay::ActiveExecutions { selected }, MouseEventKind::ScrollUp) => {
                *selected = selected.saturating_sub(1);
            }
            _ => {}
        }

        self.overlay = Some(overlay);
        Vec::new()
    }

    fn handle_sidebar_mouse_click(&mut self, rect: ratatui::layout::Rect, row: u16) {
        if self.tree_rows.is_empty() {
            return;
        }
        // TUI 2.0 borderless sidebar: row 0 = title bar, row 1 = search box, row 2..height-1 = tree
        let list_top = rect.y + 2;
        let list_bottom = rect.y + rect.height.saturating_sub(1);
        if row == rect.y + 1 {
            self.active_input =
                Some((InputPurpose::WorkspaceSearch, self.workspace_search.clone()));
            return;
        }
        if row < list_top || row >= list_bottom {
            return;
        }
        let visible_height = (list_bottom - list_top) as usize;
        let scroll_offset = if visible_height > 0 && self.tree_selected >= visible_height {
            self.tree_selected - visible_height + 1
        } else {
            0
        };
        let target_idx = scroll_offset + (row - list_top) as usize;
        if target_idx >= self.tree_rows.len() {
            return;
        }
        let was_selected = self.tree_selected == target_idx;
        self.tree_selected = target_idx;
        if let Some(tree_row) = self.tree_rows.get(target_idx).cloned() {
            match tree_row {
                TreeRow::Request { stable_id, .. } => {
                    // Selecting a request NEVER sends an HTTP request
                    self.select_request_by_id(&stable_id);
                }
                TreeRow::Directory { rel_path, .. } if was_selected => {
                    let key = format!("dir:{rel_path}");
                    if !self.collapsed_nodes.remove(&key) {
                        self.collapsed_nodes.insert(key);
                    }
                    self.rebuild_tree_rows();
                }
                TreeRow::Document { rel_path, .. } if was_selected => {
                    let key = format!("doc:{rel_path}");
                    if !self.collapsed_nodes.remove(&key) {
                        self.collapsed_nodes.insert(key);
                    }
                    self.rebuild_tree_rows();
                }
                _ => {}
            }
        }
    }

    fn handle_request_mouse_click(
        &mut self,
        rect: ratatui::layout::Rect,
        col: u16,
        row: u16,
    ) -> Vec<Effect> {
        // TUI 2.0 Request Composer layout (borderless surface):
        // rect.y + 0: Breadcrumb / Request state + `[ Save ]` button on right
        // rect.y + 1: Interactive Composer Bar (`[ GET ▾ ]  URL...  [ Send ▸ ]`)
        // rect.y + 2: Section Tabs row (`Params  Auth  Headers  Body  Tests  Variables  Preview  Source`)
        // rect.y + 3: Subtle hairline / table header
        // rect.y + 4..: Tab content
        if row == rect.y {
            if col >= rect.x + rect.width.saturating_sub(12) {
                return self.initiate_save_request();
            }
            return Vec::new();
        }
        if row == rect.y + 1 {
            if col < rect.x + 10 {
                self.open_method_picker();
            } else if col >= rect.x + rect.width.saturating_sub(11) {
                return self.initiate_execution();
            } else {
                self.start_inline_url_edit();
            }
            return Vec::new();
        }

        let tabs_y = rect.y + 2;
        let tabs_slice = self.request_tabs_for_selected();
        let req_is_grpc = self.selected_request_is_grpc();
        if row == tabs_y && col >= rect.x && col < rect.x + rect.width {
            let rel_x = col.saturating_sub(rect.x + 1) as usize;
            let mut cursor = 0usize;
            for &tab in tabs_slice {
                let label = self.request_tab_display_label(tab, req_is_grpc);
                let w = label.chars().count();
                if rel_x >= cursor && rel_x < cursor + w + 2 {
                    self.request_tab = tab;
                    self.req_row_selected = 0;
                    return Vec::new();
                }
                cursor += w + 3;
            }
            return Vec::new();
        }

        let content_top = rect.y + 4;
        if row >= content_top && row < rect.y + rect.height {
            let clicked_row = (row - content_top) as usize;
            match self.effective_request_tab() {
                RequestTab::Load => {
                    if clicked_row >= 1 && clicked_row - 1 < LoadOptionField::ALL.len() {
                        self.req_row_selected = clicked_row - 1;
                    }
                }
                RequestTab::Params => {
                    let len = self.display_query_params().len();
                    if clicked_row < len {
                        self.req_row_selected = clicked_row;
                    } else if clicked_row == len {
                        self.open_add_override_modal();
                    }
                }
                RequestTab::Auth => {
                    if clicked_row < AuthSchemeKind::ALL.len() {
                        self.req_row_selected = clicked_row;
                    }
                }
                RequestTab::Headers => {
                    let len = self.display_headers().len();
                    if clicked_row < len {
                        self.req_row_selected = clicked_row;
                    } else if clicked_row == len {
                        self.open_add_override_modal();
                    }
                }
                RequestTab::Tests => {
                    let len = self.display_assertions().len();
                    if clicked_row < len {
                        self.req_row_selected = clicked_row;
                    } else if clicked_row == len {
                        self.open_add_override_modal();
                    }
                }
                RequestTab::Variables => {
                    let len = self.inspected_env.non_os_variables().len();
                    if clicked_row >= 1 {
                        let idx = clicked_row - 1;
                        if idx < len {
                            self.req_row_selected = idx;
                        } else if idx == len {
                            self.open_add_override_modal();
                        }
                    }
                }
                RequestTab::Body => {
                    if clicked_row >= 1
                        && let Some(eff) = self.effective_selected_block()
                        && is_simplified_multipart_block(&eff)
                    {
                        let len = parse_simplified_multipart_fields(&eff.body).len();
                        let idx = clicked_row - 1;
                        if idx < len {
                            self.req_row_selected = idx;
                        }
                    }
                }
                _ => {}
            }
        }
        Vec::new()
    }

    pub fn request_tab_display_label(&self, tab: RequestTab, req_is_grpc: bool) -> String {
        let base = tab.title_for(req_is_grpc);
        match tab {
            RequestTab::Load if self.selected_load_override_count() > 0 => "Load*".to_string(),
            RequestTab::Params => {
                let n = self.display_query_params().len();
                if n > 0 {
                    format!("{base} {n}")
                } else {
                    base.to_string()
                }
            }
            RequestTab::Headers => {
                let n = self.display_headers().len();
                if n > 0 {
                    format!("{base} {n}")
                } else {
                    base.to_string()
                }
            }
            RequestTab::Tests => {
                let n = self.display_assertions().len();
                if n > 0 {
                    format!("{base} {n}")
                } else {
                    base.to_string()
                }
            }
            _ => base.to_string(),
        }
    }

    fn handle_response_mouse_click(
        &mut self,
        rect: ratatui::layout::Rect,
        col: u16,
        row: u16,
    ) -> Vec<Effect> {
        // TUI 2.0 Response Workbench layout (borderless):
        // rect.y + 0: Prominent Response Status Bar (`RESPONSE  [✓ 200 OK]  84ms  1.2KB`)
        // rect.y + 1: Response Tabs row
        // rect.y + 2..: Sub-toolbar & content
        let tabs_y = rect.y + 1;
        if self.is_showing_load_response() {
            let has_scenarios = self.current_load_has_scenarios();
            let tabs_slice: &[LoadResponseTab] = if has_scenarios {
                &LoadResponseTab::WITH_SCENARIOS
            } else {
                &LoadResponseTab::BASE
            };
            if row == tabs_y && col >= rect.x && col < rect.x + rect.width {
                let rel_x = col.saturating_sub(rect.x + 1) as usize;
                let mut cursor = 0usize;
                for &tab in tabs_slice {
                    let label_len = if tab == LoadResponseTab::Errors
                        && let Some(rec) = self.current_load_run()
                        && rec.latest.report.failed > 0
                    {
                        format!("Errors ({})", rec.latest.report.failed).len()
                    } else {
                        tab.title().len()
                    };
                    if rel_x >= cursor && rel_x < cursor + label_len + 2 {
                        self.load_response_tab = tab;
                        self.load_resp_scroll = 0;
                        return Vec::new();
                    }
                    cursor += label_len + 3;
                }
            }
            return Vec::new();
        }
        let has_events = self.current_inspected_live().is_some_and(|e| e.is_sse);
        let resp_is_grpc = self.current_inspected_is_grpc();
        let tabs_slice: &[ResponseTab] = if has_events {
            &ResponseTab::WITH_SSE
        } else {
            &ResponseTab::BASE
        };
        if row == tabs_y && col >= rect.x && col < rect.x + rect.width {
            let rel_x = col.saturating_sub(rect.x + 1) as usize;
            let mut cursor = 0usize;
            for &tab in tabs_slice {
                let label_len = if tab == ResponseTab::Tests
                    && let Some(a) = self.current_inspected_assertions()
                {
                    if a.all_passed() {
                        format!("Tests ({}/{})", a.passed, a.total).len()
                    } else {
                        format!("Tests ({} FAIL)", a.failed).len()
                    }
                } else {
                    tab.title_for(resp_is_grpc).len()
                };
                if rel_x >= cursor && rel_x < cursor + label_len + 2 {
                    self.response_tab = tab;
                    return Vec::new();
                }
                cursor += label_len + 3;
            }
            return Vec::new();
        }

        let content_top = rect.y + 2;
        if row >= content_top && row < rect.y + rect.height {
            let clicked_row = (row - content_top) as usize;
            match self.response_tab {
                ResponseTab::Headers => {
                    self.response_header_selected = clicked_row;
                }
                ResponseTab::Tests => {
                    let len = self
                        .current_inspected_assertions()
                        .map_or(0, |a| a.results.len());
                    if clicked_row >= 2 && clicked_row - 2 < len {
                        self.response_tests_selected = clicked_row - 2;
                    }
                }
                ResponseTab::History if clicked_row < self.request_history_rows.len() => {
                    self.request_history_selected = clicked_row;
                }
                _ => {}
            }
        }
        Vec::new()
    }

    fn handle_inline_input_key(&mut self, ev: KeyEvent) -> Vec<Effect> {
        let Some((purpose, mut text)) = self.active_input.take() else {
            return Vec::new();
        };

        match ev.code {
            KeyCode::Esc => {
                // Cancel input and clear search filter
                self.apply_inline_search(purpose, String::new());
            }
            KeyCode::Enter => {
                self.apply_inline_search(purpose, text.clone());
                if purpose == InputPurpose::WorkspaceSearch
                    && let Some(proj) = self.active_project.clone()
                {
                    self.session.record_safe_search(&proj.id, &text);
                }
            }
            KeyCode::Backspace => {
                text.pop();
                self.apply_inline_search(purpose, text.clone());
                self.active_input = Some((purpose, text));
            }
            KeyCode::Char(c) => {
                text.push(c);
                self.apply_inline_search(purpose, text.clone());
                self.active_input = Some((purpose, text));
            }
            _ => {
                self.active_input = Some((purpose, text));
            }
        }
        Vec::new()
    }

    fn apply_inline_search(&mut self, purpose: InputPurpose, value: String) {
        match purpose {
            InputPurpose::ProjectSearch => {
                self.project_search = value;
                self.reset_hub_selection();
            }
            InputPurpose::WorkspaceSearch => {
                self.workspace_search = value;
                self.rebuild_tree_rows();
                self.tree_selected = 0;
            }
            InputPurpose::ResponseSearch => {
                self.response_search = value;
                self.response_scroll = 0;
            }
            InputPurpose::HistorySearch => {
                self.global_history_search = value;
                self.global_history_page = 0;
                self.refresh_global_history();
            }
            InputPurpose::EventSearch => {
                self.sse_event_search = value;
                self.sse_event_selected = 0;
            }
        }
    }

    fn handle_context_direct_key(&mut self, ev: KeyEvent) -> Option<Vec<Effect>> {
        if ev.modifiers.contains(KeyModifiers::ALT) {
            return match ev.code {
                KeyCode::Char('1') => {
                    Some(self.navigate_to_destination(NavDestination::Workspaces))
                }
                KeyCode::Char('2') => {
                    Some(self.navigate_to_destination(NavDestination::Environments))
                }
                KeyCode::Char('3') => Some(self.navigate_to_destination(NavDestination::History)),
                KeyCode::Char('4') => Some(self.navigate_to_destination(NavDestination::Catalog)),
                KeyCode::Char('5') => Some(self.navigate_to_destination(NavDestination::Sessions)),
                KeyCode::Char('6') => Some(self.navigate_to_destination(NavDestination::Settings)),
                KeyCode::Right => {
                    self.next_request_tab();
                    Some(Vec::new())
                }
                KeyCode::Left => {
                    self.prev_request_tab();
                    Some(Vec::new())
                }
                _ => None,
            };
        }

        if ev.modifiers.contains(KeyModifiers::CONTROL) {
            return match ev.code {
                KeyCode::Char('d') => {
                    for _ in 0..10 {
                        let _ = self.dispatch_action(BindableAction::MoveDown);
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('u') => {
                    for _ in 0..10 {
                        let _ = self.dispatch_action(BindableAction::MoveUp);
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('h') => Some(self.dispatch_action(BindableAction::ToggleSidebar)),
                KeyCode::Enter if self.screen == Screen::Workspace => {
                    Some(self.dispatch_action(BindableAction::ExecuteRequest))
                }
                _ => None,
            };
        }

        match self.screen {
            Screen::ProjectSelector => match ev.code {
                KeyCode::Char('a') => {
                    let cwd = std::env::current_dir()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|_| ".".to_string());
                    self.overlay = Some(Overlay::AddProject {
                        alias: String::new(),
                        path: cwd,
                        name: String::new(),
                        env: self.ctx.global_config.general.default_environment.clone(),
                        focused_field: 0,
                        error: None,
                    });
                    Some(Vec::new())
                }
                KeyCode::Char('P') => {
                    Some(self.request_workspace_switch(WorkspaceTarget::personal()))
                }
                KeyCode::Char('c') => {
                    self.open_import_curl_composer();
                    Some(Vec::new())
                }
                KeyCode::Char('n') => Some(self.open_new_request_tab()),
                KeyCode::Char('d') => {
                    self.request_remove_hub_entry();
                    Some(Vec::new())
                }
                KeyCode::Char('r') => {
                    self.request_rename_hub_entry();
                    Some(Vec::new())
                }
                KeyCode::Char('.') => {
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    Some(self.request_workspace_switch(WorkspaceTarget::Path(cwd)))
                }
                _ => None,
            },
            Screen::Workspace => match ev.code {
                KeyCode::Char('1') => {
                    self.focused_panel = Panel::Workspace;
                    Some(Vec::new())
                }
                KeyCode::Char('2') => {
                    self.focused_panel = Panel::Request;
                    Some(Vec::new())
                }
                KeyCode::Char('3') => {
                    self.focused_panel = Panel::Response;
                    Some(Vec::new())
                }
                KeyCode::Char('[') => {
                    self.sidebar_width = self.sidebar_width.saturating_sub(2).max(20);
                    Some(vec![Effect::SaveSession])
                }
                KeyCode::Char(']') => {
                    self.sidebar_width = (self.sidebar_width + 2).min(56);
                    Some(vec![Effect::SaveSession])
                }
                KeyCode::Char('{') => {
                    self.request_ratio_percent =
                        self.request_ratio_percent.saturating_sub(4).max(25);
                    Some(vec![Effect::SaveSession])
                }
                KeyCode::Char('}') => {
                    self.request_ratio_percent = (self.request_ratio_percent + 4).min(70);
                    Some(vec![Effect::SaveSession])
                }
                KeyCode::Char('d') if self.focused_panel == Panel::Workspace => {
                    if self.delete_selected_scratchpad_request() {
                        Some(Vec::new())
                    } else {
                        None
                    }
                }
                KeyCode::Char('d')
                    if self.focused_panel == Panel::Request
                        && self.effective_request_tab() == RequestTab::Tests =>
                {
                    if self.delete_selected_assertion() {
                        Some(Vec::new())
                    } else {
                        None
                    }
                }
                KeyCode::Char('m') if self.focused_panel == Panel::Request => {
                    self.open_method_picker();
                    Some(Vec::new())
                }
                KeyCode::Char('i')
                    if self.focused_panel == Panel::Request
                        && self.effective_request_tab() != RequestTab::Body =>
                {
                    self.start_inline_url_edit();
                    Some(Vec::new())
                }
                KeyCode::Char('g') => {
                    if self.focused_panel == Panel::Response {
                        self.response_scroll = 0;
                        if let Some(tree) = &mut self.json_tree {
                            tree.selected = 0;
                        }
                        if self.response_tab == ResponseTab::Events {
                            self.sse_event_selected = 0;
                            self.sse_follow_tail = false;
                        }
                    } else if self.focused_panel == Panel::Workspace {
                        self.tree_selected = 0;
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('G') => {
                    if self.focused_panel == Panel::Response {
                        if self.response_tab == ResponseTab::Events {
                            if let Some(live) = self.current_inspected_live()
                                && !live.sse_events.is_empty()
                            {
                                self.sse_event_selected = live.sse_events.len() - 1;
                                self.sse_follow_tail = true;
                            }
                        } else if self.response_tree_mode {
                            if let Some(tree) = &mut self.json_tree {
                                let len = tree.visible_rows().len();
                                if len > 0 {
                                    tree.selected = len - 1;
                                }
                            }
                        } else {
                            self.response_scroll = self.response_scroll.saturating_add(500);
                        }
                    } else if self.focused_panel == Panel::Workspace && !self.tree_rows.is_empty() {
                        self.tree_selected = self.tree_rows.len() - 1;
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('a') if self.focused_panel == Panel::Request => {
                    if self.request_tab == RequestTab::Body {
                        if self
                            .effective_selected_block()
                            .is_some_and(|b| is_simplified_multipart_block(&b))
                        {
                            self.open_upload_file_picker_for_context(true);
                        } else {
                            self.open_in_tui_body_editor();
                        }
                    } else {
                        self.open_add_override_modal();
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('f')
                    if self.focused_panel == Panel::Request
                        && self.request_tab == RequestTab::Body =>
                {
                    self.open_upload_file_picker_for_context(false);
                    Some(Vec::new())
                }
                KeyCode::Char('i')
                    if self.focused_panel == Panel::Request
                        && self.request_tab == RequestTab::Body =>
                {
                    self.open_in_tui_body_editor();
                    Some(Vec::new())
                }
                KeyCode::Char('Y')
                    if self.focused_panel == Panel::Response && self.response_tree_mode =>
                {
                    if let Some(path) = self.json_tree.as_ref().and_then(|t| t.selected_path()) {
                        return Some(vec![Effect::CopyToClipboard {
                            label: "JSONPath".to_string(),
                            text: path,
                        }]);
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('X') if self.focused_panel == Panel::Response => {
                    if self.applied_filter.take().is_some() {
                        self.rebuild_json_tree_if_needed();
                        self.set_status("Cleared active jq filter", false);
                    }
                    Some(Vec::new())
                }
                _ => None,
            },
            Screen::Environments => match ev.code {
                KeyCode::Char('a') => {
                    self.overlay = Some(Overlay::OverrideEditor {
                        target: OverrideEditTarget::SessionVar { original_key: None },
                        key: String::new(),
                        value: String::new(),
                        editing_value: false,
                    });
                    Some(Vec::new())
                }
                KeyCode::Char('d') if self.env_focus_vars => {
                    let var_name = self
                        .visible_env_vars()
                        .get(self.env_var_selected)
                        .map(|v| v.name.clone());
                    let proj_id = self.active_project.as_ref().map(|p| p.id.clone());
                    if let (Some(name), Some(pid)) = (var_name, proj_id)
                        && self
                            .session_var_overrides
                            .remove(&pid, &self.active_env, &name)
                    {
                        self.refresh_environment_inspection();
                        self.set_status("Removed session variable override", false);
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('X') => {
                    if let Some(proj) = &self.active_project {
                        self.session_var_overrides
                            .clear_scope(&proj.id, &self.active_env);
                        self.refresh_environment_inspection();
                        self.set_status("Cleared all temporary session variable overrides", false);
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('o') => {
                    self.env_show_os = !self.env_show_os;
                    self.env_var_selected = 0;
                    Some(Vec::new())
                }
                _ => None,
            },
            Screen::History => match ev.code {
                KeyCode::Char('a') => {
                    self.global_history_project_only = !self.global_history_project_only;
                    self.global_history_page = 0;
                    self.refresh_global_history();
                    Some(Vec::new())
                }
                KeyCode::Char('n') => {
                    if self.global_history_rows.len() == 50 {
                        self.global_history_page += 1;
                        self.refresh_global_history();
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('N') => {
                    if self.global_history_page > 0 {
                        self.global_history_page -= 1;
                        self.refresh_global_history();
                    }
                    Some(Vec::new())
                }
                _ => None,
            },
            Screen::Settings => match ev.code {
                KeyCode::Char('t') => Some(self.toggle_transport_mode()),
                _ => None,
            },
        }
    }

    pub fn visible_env_vars(&self) -> Vec<&crate::app::environments::ResolvedVarEntry> {
        if self.env_show_os {
            self.inspected_env.variables.values().collect()
        } else {
            self.inspected_env.non_os_variables()
        }
    }

    fn open_add_override_modal(&mut self) {
        if self.selected_request().is_none() {
            return;
        }
        match self.effective_request_tab() {
            RequestTab::Load => {
                self.open_edit_selected_request_item();
            }
            RequestTab::Params => {
                self.overlay = Some(Overlay::OverrideEditor {
                    target: OverrideEditTarget::QueryParam { index: None },
                    key: String::new(),
                    value: String::new(),
                    editing_value: false,
                });
            }
            RequestTab::Auth => {
                let scheme = AuthSchemeKind::ALL
                    .get(self.req_row_selected)
                    .copied()
                    .unwrap_or(AuthSchemeKind::Bearer);
                if scheme == AuthSchemeKind::None {
                    self.apply_auth_override(AuthSchemeKind::None, String::new());
                } else {
                    self.overlay = Some(Overlay::OverrideEditor {
                        target: OverrideEditTarget::Auth { scheme },
                        key: scheme.label().to_string(),
                        value: String::new(),
                        editing_value: true,
                    });
                }
            }
            RequestTab::Headers => {
                self.overlay = Some(Overlay::OverrideEditor {
                    target: OverrideEditTarget::Header {
                        original_name: None,
                    },
                    key: String::new(),
                    value: String::new(),
                    editing_value: false,
                });
            }
            RequestTab::Body => {
                self.open_in_tui_body_editor();
            }
            RequestTab::Tests => {
                self.overlay = Some(Overlay::OverrideEditor {
                    target: OverrideEditTarget::Assertion { index: None },
                    key: "assert".to_string(),
                    value: String::new(),
                    editing_value: true,
                });
            }
            RequestTab::Variables => {
                self.overlay = Some(Overlay::OverrideEditor {
                    target: OverrideEditTarget::SessionVar { original_key: None },
                    key: String::new(),
                    value: String::new(),
                    editing_value: false,
                });
            }
            RequestTab::Preview | RequestTab::Source => {}
        }
    }

    pub fn dispatch_action(&mut self, action: BindableAction) -> Vec<Effect> {
        match action {
            BindableAction::Help => {
                self.open_command_palette_with_mode(true);
                Vec::new()
            }
            BindableAction::OpenCommandPalette => {
                self.open_command_palette();
                Vec::new()
            }
            BindableAction::FuzzyFindRequest => {
                if self.workspace.is_some() {
                    self.overlay = Some(Overlay::FuzzyFinder {
                        query: String::new(),
                        selected: 0,
                    });
                } else {
                    self.open_command_palette();
                }
                Vec::new()
            }
            BindableAction::EnterJumpMode => {
                self.enter_jump_mode();
                Vec::new()
            }
            BindableAction::SaveRequest => self.initiate_save_request(),
            BindableAction::NewRequestTab => self.open_new_request_tab(),
            BindableAction::CloseRequestTab => {
                self.request_close_active_tab();
                vec![Effect::SaveSession]
            }
            BindableAction::NextRequestTab => {
                self.next_request_tab();
                Vec::new()
            }
            BindableAction::PrevRequestTab => {
                self.prev_request_tab();
                Vec::new()
            }
            BindableAction::EditUrl => {
                self.start_inline_url_edit();
                Vec::new()
            }
            BindableAction::SelectMethod => {
                self.open_method_picker();
                Vec::new()
            }
            BindableAction::ToggleSidebar => {
                self.sidebar_visible = !self.sidebar_visible;
                if !self.sidebar_visible && self.focused_panel == Panel::Workspace {
                    self.focused_panel = Panel::Request;
                }
                self.set_status(
                    if self.sidebar_visible {
                        "Workspace sidebar visible"
                    } else {
                        "Distraction-free mode (sidebar hidden · Ctrl+B to restore)"
                    },
                    false,
                );
                vec![Effect::SaveSession]
            }
            BindableAction::ToggleLayoutOrientation => {
                self.layout_orientation = self.layout_orientation.toggle();
                self.set_status(
                    format!("Layout orientation: {}", self.layout_orientation.as_str()),
                    false,
                );
                vec![Effect::SaveSession]
            }
            BindableAction::ToggleNavRail => {
                self.rail_visible = !self.rail_visible;
                self.set_status(
                    if self.rail_visible {
                        "Navigation rail visible"
                    } else {
                        "Navigation rail hidden"
                    },
                    false,
                );
                vec![Effect::SaveSession]
            }
            BindableAction::ToggleIconMode => {
                self.icon_mode = self.icon_mode.next();
                self.set_status(
                    format!(
                        "Icon mode: {} (set [tui.icons] mode = \"{}\" in config.toml)",
                        self.icon_mode.label(),
                        self.icon_mode.as_str()
                    ),
                    false,
                );
                Vec::new()
            }
            BindableAction::OpenPersonalWorkspace => {
                self.request_workspace_switch(WorkspaceTarget::personal())
            }
            BindableAction::CreatePersonalWorkspace => {
                self.overlay = Some(Overlay::CreatePersonalWorkspace {
                    name: String::new(),
                    error: None,
                    then_open: None,
                });
                Vec::new()
            }
            BindableAction::CycleTheme => {
                let next_name = Theme::next_builtin_name(&self.theme.name);
                let (new_theme, warns) = Theme::load(next_name, &self.ctx.paths);
                self.theme = new_theme;
                self.session_config_overrides.theme = Some(self.theme.name.clone());
                if warns.is_empty() {
                    self.set_status(format!("Switched theme to '{}'", self.theme.name), false);
                } else {
                    self.set_status(warns.join("; "), true);
                }
                Vec::new()
            }
            BindableAction::ToggleTransport => self.toggle_transport_mode(),
            BindableAction::OpenProjects => {
                self.env_reveal_secrets = false;
                self.show_workspaces_screen();
                Vec::new()
            }
            BindableAction::OpenEnvironments => {
                if self.active_project.is_some() {
                    self.env_reveal_secrets = false;
                    self.refresh_environment_inspection();
                    self.screen = Screen::Environments;
                }
                Vec::new()
            }
            BindableAction::OpenHistory => {
                self.env_reveal_secrets = false;
                self.refresh_global_history();
                self.screen = Screen::History;
                Vec::new()
            }
            BindableAction::OpenSettings => {
                self.env_reveal_secrets = false;
                self.settings_scroll = 0;
                self.screen = Screen::Settings;
                Vec::new()
            }
            BindableAction::Back => {
                if self.zoomed_panel.take().is_some() {
                    self.set_status("Restored split layout", false);
                    return Vec::new();
                }
                if self.screen != Screen::Workspace && self.active_project.is_some() {
                    self.env_reveal_secrets = false;
                    self.screen = Screen::Workspace;
                }
                Vec::new()
            }
            BindableAction::Quit => {
                if self.quit_key_closes_screen() {
                    self.env_reveal_secrets = false;
                    self.screen = Screen::Workspace;
                    return Vec::new();
                }
                self.request_quit()
            }
            BindableAction::RefreshWorkspace => {
                if self.async_workspace_indexing {
                    self.start_async_workspace_refresh()
                } else {
                    self.refresh_workspace_from_disk();
                    Vec::new()
                }
            }
            BindableAction::Search => {
                match self.screen {
                    Screen::ProjectSelector => {
                        self.active_input =
                            Some((InputPurpose::ProjectSearch, self.project_search.clone()));
                    }
                    Screen::Workspace => match self.focused_panel {
                        Panel::Workspace => {
                            self.active_input = Some((
                                InputPurpose::WorkspaceSearch,
                                self.workspace_search.clone(),
                            ));
                        }
                        Panel::Response => {
                            if self.response_tab == ResponseTab::Events {
                                self.active_input = Some((
                                    InputPurpose::EventSearch,
                                    self.sse_event_search.clone(),
                                ));
                            } else {
                                self.active_input = Some((
                                    InputPurpose::ResponseSearch,
                                    self.response_search.clone(),
                                ));
                            }
                        }
                        Panel::Request => {
                            self.active_input = Some((
                                InputPurpose::WorkspaceSearch,
                                self.workspace_search.clone(),
                            ));
                        }
                    },
                    Screen::History => {
                        self.active_input = Some((
                            InputPurpose::HistorySearch,
                            self.global_history_search.clone(),
                        ));
                    }
                    Screen::Environments | Screen::Settings => {}
                }
                Vec::new()
            }
            BindableAction::NextPanel => {
                if self.screen == Screen::Workspace {
                    self.focused_panel = self.focused_panel.next();
                } else if self.screen == Screen::Environments {
                    self.env_focus_vars = !self.env_focus_vars;
                }
                Vec::new()
            }
            BindableAction::PrevPanel => {
                if self.screen == Screen::Workspace {
                    self.focused_panel = self.focused_panel.prev();
                } else if self.screen == Screen::Environments {
                    self.env_focus_vars = !self.env_focus_vars;
                }
                Vec::new()
            }
            BindableAction::MoveDown => {
                self.handle_move_vertical(true);
                Vec::new()
            }
            BindableAction::MoveUp => {
                self.handle_move_vertical(false);
                Vec::new()
            }
            BindableAction::MoveLeft => {
                self.handle_move_horizontal(false);
                Vec::new()
            }
            BindableAction::MoveRight => {
                self.handle_move_horizontal(true);
                Vec::new()
            }
            BindableAction::Activate => self.handle_activate(),
            BindableAction::ExecuteRequest => self.initiate_execution(),
            BindableAction::CancelExecution => {
                self.cancel_selected_execution();
                Vec::new()
            }
            BindableAction::EditSource => {
                if let Some((doc, req)) = self.selected_request() {
                    if doc.rel_path == "[Scratchpad]" {
                        self.set_status(
                            "Scratchpad requests are in-memory only (press Ctrl-e for Body Editor)",
                            false,
                        );
                        return Vec::new();
                    }
                    return vec![Effect::OpenExternalEditor {
                        file: doc.abs_path.clone(),
                        line: Some(req.identity.source_line),
                    }];
                }
                Vec::new()
            }
            BindableAction::OpenFilter => {
                if let (Some(exec_id), Some(raw_bytes)) = (
                    self.current_inspected_exec_id().map(str::to_string),
                    self.current_inspected_bytes().map(|b| b.to_vec()),
                ) {
                    self.reload_saved_filters();
                    let initial = self
                        .applied_filter
                        .as_ref()
                        .map(|f| f.expression.clone())
                        .unwrap_or_else(|| ".".to_string());
                    self.screen = Screen::Workspace;
                    self.focused_panel = Panel::Response;
                    self.response_tab = ResponseTab::Body;
                    self.jq_request_seq = self.jq_request_seq.wrapping_add(1);
                    let seq = self.jq_request_seq;
                    let bar = LiveJqBarState::new(
                        exec_id,
                        initial,
                        self.applied_filter.clone(),
                        &raw_bytes,
                        seq,
                    );
                    self.live_jq = Some(bar);
                    Vec::new()
                } else {
                    self.set_status("No response payload available to filter", true);
                    Vec::new()
                }
            }
            BindableAction::ToggleFavorite => {
                self.handle_toggle_favorite();
                Vec::new()
            }
            BindableAction::TogglePrettyRaw => {
                self.response_pretty = !self.response_pretty;
                self.response_tree_mode = false;
                self.response_table_mode = false;
                self.set_status(
                    if self.response_pretty {
                        "Body view: pretty JSON"
                    } else {
                        "Body view: raw"
                    },
                    false,
                );
                Vec::new()
            }
            BindableAction::ToggleJsonTree => {
                self.response_tree_mode = !self.response_tree_mode;
                if self.response_tree_mode {
                    self.response_table_mode = false;
                    self.rebuild_json_tree_if_needed();
                    if self.json_tree.is_none() {
                        self.response_tree_mode = false;
                        self.set_status("Current response is not valid interactive JSON", true);
                    } else {
                        self.set_status(
                            "JSON Tree view enabled (h/l collapse/expand, y value, Y path)",
                            false,
                        );
                    }
                } else {
                    self.set_status("JSON Tree view closed", false);
                }
                Vec::new()
            }
            BindableAction::ToggleJsonTable => {
                self.response_table_mode = !self.response_table_mode;
                if self.response_table_mode {
                    self.response_tree_mode = false;
                    self.response_scroll = 0;
                    self.rebuild_json_table_if_needed();
                    if self.json_table.is_none() {
                        self.response_table_mode = false;
                        self.set_status("Response is not a JSON array of objects", true);
                    } else {
                        self.set_status("JSON Table view enabled (j/k scroll, b close)", false);
                    }
                } else {
                    self.set_status("JSON Table view closed", false);
                }
                Vec::new()
            }
            BindableAction::ToggleWrap => {
                self.response_wrap = !self.response_wrap;
                self.response_hscroll = 0;
                self.set_status(
                    if self.response_wrap {
                        "Line wrap enabled"
                    } else {
                        "Line wrap disabled"
                    },
                    false,
                );
                Vec::new()
            }
            BindableAction::ToggleFollowTail => {
                if self.screen == Screen::Workspace && self.focused_panel == Panel::Workspace {
                    self.favorites_only = !self.favorites_only;
                    self.rebuild_tree_rows();
                    self.set_status(
                        if self.favorites_only {
                            "Workspace filter: favorites only"
                        } else {
                            "Workspace filter: all requests"
                        },
                        false,
                    );
                } else {
                    self.sse_follow_tail = !self.sse_follow_tail;
                    self.set_status(
                        if self.sse_follow_tail {
                            "SSE follow-tail enabled"
                        } else {
                            "SSE follow-tail paused"
                        },
                        false,
                    );
                }
                Vec::new()
            }
            BindableAction::TogglePauseDisplay => {
                if self.screen == Screen::Workspace
                    && self.focused_panel == Panel::Request
                    && matches!(self.request_tab, RequestTab::Params | RequestTab::Headers)
                {
                    self.toggle_selected_request_item_enabled();
                } else if self.response_tab == ResponseTab::Events {
                    self.sse_display_paused = !self.sse_display_paused;
                    if self.sse_display_paused {
                        let len = self
                            .current_inspected_live()
                            .map(|e| e.sse_events.len())
                            .unwrap_or(0);
                        self.sse_paused_snapshot_len = Some(len);
                        self.set_status(
                            "SSE display paused (network stream remains active; press c to cancel)",
                            false,
                        );
                    } else {
                        self.sse_paused_snapshot_len = None;
                        self.set_status("SSE display resumed", false);
                    }
                }
                Vec::new()
            }
            BindableAction::ToggleRevealSecrets => {
                match self.screen {
                    Screen::Environments => {
                        self.env_reveal_secrets = !self.env_reveal_secrets;
                    }
                    Screen::Workspace => {
                        if self.focused_panel == Panel::Request {
                            self.req_reveal_secrets = !self.req_reveal_secrets;
                        } else if self.focused_panel == Panel::Response {
                            self.response_reveal_secrets = !self.response_reveal_secrets;
                        }
                    }
                    _ => {}
                }
                Vec::new()
            }
            BindableAction::CopyContextual => self.handle_contextual_copy(),
            BindableAction::CopyAsCurl => self.handle_copy_as_curl(),
            BindableAction::EditBody => {
                self.open_in_tui_body_editor();
                Vec::new()
            }
            BindableAction::AttachUploadFile => {
                self.open_upload_file_picker_for_context(false);
                Vec::new()
            }
            BindableAction::NewScratchpadRequest => {
                if self.workspace.is_none()
                    && let Err(e) = self.open_personal_workspace(DEFAULT_PERSONAL_SLUG)
                {
                    self.set_status(
                        format!("Failed to initialize Personal workspace: {e}"),
                        true,
                    );
                    return Vec::new();
                }
                self.overlay = Some(Overlay::NewRequest {
                    curl_mode: false,
                    method_idx: 0,
                    url: "https://".to_string(),
                    name: String::new(),
                    curl_input: String::new(),
                    focused_field: 1,
                    error: None,
                });
                Vec::new()
            }
            BindableAction::ClearDrafts => {
                self.clear_active_drafts();
                vec![Effect::SaveSession]
            }
            BindableAction::ToggleZoomPanel => {
                if self.screen == Screen::Workspace {
                    if self.zoomed_panel.is_some() {
                        self.zoomed_panel = None;
                        self.set_status("Restored split layout", false);
                    } else {
                        self.zoomed_panel = Some(self.focused_panel);
                        self.set_status(
                            format!(
                                "Zoomed {:?} panel (press z or Esc to restore)",
                                self.focused_panel
                            ),
                            false,
                        );
                    }
                }
                Vec::new()
            }
            BindableAction::ToggleAutoReload => {
                self.auto_reload_enabled = !self.auto_reload_enabled;
                self.set_status(
                    if self.auto_reload_enabled {
                        "Auto-reload on external edits enabled"
                    } else {
                        "Auto-reload on external edits paused"
                    },
                    false,
                );
                Vec::new()
            }
            BindableAction::OpenCookieJar => {
                self.open_isolated_cookie_jar();
                Vec::new()
            }
            BindableAction::RunLoadTest => {
                self.open_confirm_load_test();
                Vec::new()
            }
            BindableAction::OpenOpenApiExplorer => self.open_openapi_explorer(),
            BindableAction::ImportOpenApiSpec => {
                self.open_openapi_import_modal(None);
                Vec::new()
            }
            BindableAction::EditBodyExternal => {
                if let Some(eff) = self.effective_selected_block() {
                    return vec![Effect::EditTempBodyInEditor {
                        initial_body: eff.body,
                    }];
                }
                self.set_status("Select a request before editing its temporary body", true);
                Vec::new()
            }
            BindableAction::OpenActiveExecutions => {
                self.overlay = Some(Overlay::ActiveExecutions { selected: 0 });
                Vec::new()
            }
            BindableAction::ExportResponse => {
                if self.is_showing_load_response() && self.current_load_run().is_some() {
                    let default_name = self
                        .selected_request()
                        .and_then(|(_, r)| r.block.name.as_deref().or(Some(r.label.as_str())))
                        .unwrap_or("load_report");
                    let clean: String = default_name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .take(36)
                        .collect();
                    self.overlay = Some(Overlay::ExportResponse {
                        path: format!("{clean}-load.json"),
                        error: None,
                    });
                } else if self.current_inspected_bytes().is_some() {
                    let default_name = self
                        .selected_request()
                        .and_then(|(_, r)| r.block.name.as_deref())
                        .unwrap_or("response");
                    let clean: String = default_name
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                                c
                            } else {
                                '_'
                            }
                        })
                        .collect();
                    self.overlay = Some(Overlay::ExportResponse {
                        path: format!("{clean}.json"),
                        error: None,
                    });
                } else {
                    self.set_status(
                        "No response payload or load report available to export",
                        true,
                    );
                }
                Vec::new()
            }
            BindableAction::CompareHistory => {
                self.open_history_diff();
                Vec::new()
            }
            BindableAction::ResetOverride => {
                self.reset_selected_override();
                Vec::new()
            }
            BindableAction::ResetAllOverrides => {
                if let (Some(proj), Some(req_id)) =
                    (&self.active_project, &self.selected_request_id)
                {
                    let reset_req =
                        self.overrides
                            .reset_request(&proj.id, &self.active_env, req_id);
                    let reset_load = self.load_overrides.remove(req_id).is_some();
                    if reset_req || reset_load {
                        self.set_status("Reset all temporary overrides for this request", false);
                    } else {
                        self.set_status("No temporary overrides active for this request", false);
                    }
                }
                Vec::new()
            }
        }
    }

    /// On secondary screens the quit key returns to the workspace instead of quitting.
    fn quit_key_closes_screen(&self) -> bool {
        self.screen != Screen::Workspace
            && self.screen != Screen::ProjectSelector
            && self.active_project.is_some()
    }

    fn show_quit_prompt(&mut self) {
        let key = self
            .keymap
            .key_for(BindableAction::Quit)
            .unwrap_or_else(|| "q".to_string());
        let warning = match self.edits_lost_on_quit() {
            0 => String::new(),
            1 => "Unsaved edits in 1 request will be lost. ".to_string(),
            n => format!("Unsaved edits in {n} requests will be lost. "),
        };
        self.quit_prompt = Some(QuitPrompt {
            text: format!("{warning}Press {key} again to quit"),
            expires_at: Instant::now() + QUIT_CONFIRM_WINDOW,
        });
    }

    /// Hide the quit prompt once its time is up. Returns whether a redraw is needed.
    pub fn expire_quit_prompt(&mut self) -> bool {
        self.quit_prompt
            .take_if(|prompt| Instant::now() >= prompt.expires_at)
            .is_some()
    }

    /// Requests in any workspace whose edits exist only in memory. Drafts are written to disk on
    /// exit unless `restore_drafts` is off.
    fn edits_lost_on_quit(&self) -> usize {
        let drafts = if self.effective_config.restore_drafts.value {
            0
        } else {
            self.draft_count_in_session()
        };
        self.overrides.edited_saved_requests() + drafts
    }

    fn request_quit(&mut self) -> Vec<Effect> {
        let active = self.active_execution_count();
        if active > 0 {
            self.overlay = Some(Overlay::ConfirmQuitActive {
                active_count: active,
                confirm_focused: false,
            });
            Vec::new()
        } else {
            self.should_quit = true;
            vec![
                Effect::SaveSession,
                Effect::Quit {
                    cancel_active: false,
                },
            ]
        }
    }

    fn handle_move_vertical(&mut self, down: bool) {
        match self.screen {
            Screen::ProjectSelector => {
                let len = self.hub_entries().len();
                if len > 0 {
                    if down {
                        self.project_selected = (self.project_selected + 1).min(len - 1);
                    } else {
                        self.project_selected = self.project_selected.saturating_sub(1);
                    }
                }
            }
            Screen::Workspace => match self.focused_panel {
                Panel::Workspace => {
                    let len = self.tree_rows.len();
                    if len > 0 {
                        if down {
                            self.tree_selected = (self.tree_selected + 1).min(len - 1);
                        } else {
                            self.tree_selected = self.tree_selected.saturating_sub(1);
                        }
                        if let Some(TreeRow::Request { stable_id, .. }) =
                            self.tree_rows.get(self.tree_selected).cloned()
                        {
                            self.select_request_by_id(&stable_id);
                        }
                    }
                }
                Panel::Request => match self.effective_request_tab() {
                    RequestTab::Load => {
                        let max_idx = LoadOptionField::ALL.len().saturating_sub(1);
                        if down {
                            self.req_row_selected = (self.req_row_selected + 1).min(max_idx);
                        } else {
                            self.req_row_selected = self.req_row_selected.saturating_sub(1);
                        }
                    }
                    RequestTab::Auth => {
                        let max_idx = AuthSchemeKind::ALL.len().saturating_sub(1);
                        if down {
                            self.req_row_selected = (self.req_row_selected + 1).min(max_idx);
                        } else {
                            self.req_row_selected = self.req_row_selected.saturating_sub(1);
                        }
                    }
                    RequestTab::Params
                    | RequestTab::Headers
                    | RequestTab::Tests
                    | RequestTab::Variables => {
                        if down {
                            self.req_row_selected = self.req_row_selected.saturating_add(1);
                        } else {
                            self.req_row_selected = self.req_row_selected.saturating_sub(1);
                        }
                    }
                    RequestTab::Body => {
                        let multipart_len = self
                            .effective_selected_block()
                            .filter(is_simplified_multipart_block)
                            .map(|b| parse_simplified_multipart_fields(&b.body).len())
                            .unwrap_or(0);
                        if multipart_len > 0 {
                            if down {
                                self.req_row_selected =
                                    (self.req_row_selected + 1).min(multipart_len - 1);
                            } else {
                                self.req_row_selected = self.req_row_selected.saturating_sub(1);
                            }
                        } else if down {
                            self.req_body_scroll = self.req_body_scroll.saturating_add(1);
                        } else {
                            self.req_body_scroll = self.req_body_scroll.saturating_sub(1);
                        }
                    }
                    RequestTab::Preview => {
                        if down {
                            self.req_preview_scroll = self.req_preview_scroll.saturating_add(1);
                        } else {
                            self.req_preview_scroll = self.req_preview_scroll.saturating_sub(1);
                        }
                    }
                    RequestTab::Source => {
                        if down {
                            self.req_source_scroll = self.req_source_scroll.saturating_add(1);
                        } else {
                            self.req_source_scroll = self.req_source_scroll.saturating_sub(1);
                        }
                    }
                },
                Panel::Response if self.is_showing_load_response() => {
                    if down {
                        self.load_resp_scroll = self.load_resp_scroll.saturating_add(1);
                    } else {
                        self.load_resp_scroll = self.load_resp_scroll.saturating_sub(1);
                    }
                }
                Panel::Response => match self.response_tab {
                    ResponseTab::Body => {
                        if self.response_tree_mode {
                            if let Some(tree) = &mut self.json_tree {
                                if down {
                                    tree.move_down();
                                } else {
                                    tree.move_up();
                                }
                            }
                        } else if down {
                            self.response_scroll = self.response_scroll.saturating_add(1);
                        } else {
                            self.response_scroll = self.response_scroll.saturating_sub(1);
                        }
                    }
                    ResponseTab::Headers => {
                        if down {
                            self.response_header_selected =
                                self.response_header_selected.saturating_add(1);
                        } else {
                            self.response_header_selected =
                                self.response_header_selected.saturating_sub(1);
                        }
                    }
                    ResponseTab::Stats => {
                        if down {
                            self.response_scroll = self.response_scroll.saturating_add(1);
                        } else {
                            self.response_scroll = self.response_scroll.saturating_sub(1);
                        }
                    }
                    ResponseTab::Tests => {
                        let len = self
                            .current_inspected_assertions()
                            .map_or(0, |a| a.results.len());
                        if len > 0 {
                            if down {
                                self.response_tests_selected =
                                    (self.response_tests_selected + 1).min(len - 1);
                            } else {
                                self.response_tests_selected =
                                    self.response_tests_selected.saturating_sub(1);
                            }
                        }
                    }
                    ResponseTab::History => {
                        let len = self.request_history_rows.len();
                        if len > 0 {
                            if down {
                                self.request_history_selected =
                                    (self.request_history_selected + 1).min(len - 1);
                            } else {
                                self.request_history_selected =
                                    self.request_history_selected.saturating_sub(1);
                            }
                        }
                    }
                    ResponseTab::Events => {
                        let count = self.visible_sse_event_count();
                        if count > 0 {
                            if down {
                                self.sse_event_selected =
                                    (self.sse_event_selected + 1).min(count - 1);
                            } else {
                                self.sse_event_selected = self.sse_event_selected.saturating_sub(1);
                                self.sse_follow_tail = false;
                            }
                        }
                    }
                },
            },
            Screen::Environments => {
                if self.env_focus_vars {
                    let len = self.visible_env_vars().len();
                    if len > 0 {
                        if down {
                            self.env_var_selected = (self.env_var_selected + 1).min(len - 1);
                        } else {
                            self.env_var_selected = self.env_var_selected.saturating_sub(1);
                        }
                    }
                } else {
                    let len = self.discovered_profiles.len();
                    if len > 0 {
                        if down {
                            self.env_profile_selected =
                                (self.env_profile_selected + 1).min(len - 1);
                        } else {
                            self.env_profile_selected = self.env_profile_selected.saturating_sub(1);
                        }
                    }
                }
            }
            Screen::History => {
                let len = self.global_history_rows.len();
                if len > 0 {
                    if down {
                        self.global_history_selected =
                            (self.global_history_selected + 1).min(len - 1);
                    } else {
                        self.global_history_selected =
                            self.global_history_selected.saturating_sub(1);
                    }
                }
            }
            Screen::Settings => {
                if down {
                    self.settings_scroll = self.settings_scroll.saturating_add(1);
                } else {
                    self.settings_scroll = self.settings_scroll.saturating_sub(1);
                }
            }
        }
    }

    fn handle_move_horizontal(&mut self, right: bool) {
        match self.screen {
            Screen::Workspace => match self.focused_panel {
                Panel::Workspace => {
                    if let Some(row) = self.tree_rows.get(self.tree_selected).cloned() {
                        match row {
                            TreeRow::Directory { rel_path, .. } => {
                                let key = format!("dir:{rel_path}");
                                if right {
                                    self.collapsed_nodes.remove(&key);
                                } else {
                                    self.collapsed_nodes.insert(key);
                                }
                                self.rebuild_tree_rows();
                            }
                            TreeRow::Document { rel_path, .. } => {
                                let key = format!("doc:{rel_path}");
                                if right {
                                    self.collapsed_nodes.remove(&key);
                                } else {
                                    self.collapsed_nodes.insert(key);
                                }
                                self.rebuild_tree_rows();
                            }
                            TreeRow::Request { .. } if right => {
                                self.focused_panel = Panel::Request;
                            }
                            _ => {}
                        }
                    }
                }
                Panel::Request => {
                    let tabs = self.request_tabs_for_selected();
                    let curr = self.effective_request_tab();
                    self.request_tab = if right {
                        curr.next_in(tabs)
                    } else {
                        curr.prev_in(tabs)
                    };
                    self.req_row_selected = 0;
                }
                Panel::Response => {
                    if self.is_showing_load_response() {
                        let has_scenarios = self.current_load_has_scenarios();
                        self.load_response_tab = if right {
                            self.load_response_tab.next(has_scenarios)
                        } else {
                            self.load_response_tab.prev(has_scenarios)
                        };
                        self.load_resp_scroll = 0;
                    } else if self.response_tab == ResponseTab::Body && self.response_tree_mode {
                        if let Some(tree) = &mut self.json_tree {
                            if right {
                                tree.expand_selected();
                            } else {
                                tree.collapse_selected();
                            }
                        }
                    } else {
                        let has_events = self.current_inspected_live().is_some_and(|e| e.is_sse);
                        self.response_tab = if right {
                            self.response_tab.next(has_events)
                        } else {
                            self.response_tab.prev(has_events)
                        };
                    }
                }
            },
            Screen::Environments => {
                self.env_focus_vars = right;
            }
            _ => {}
        }
    }

    fn handle_activate(&mut self) -> Vec<Effect> {
        match self.screen {
            Screen::ProjectSelector => self.open_selected_hub_entry(),
            Screen::Workspace => match self.focused_panel {
                Panel::Workspace => {
                    if let Some(row) = self.tree_rows.get(self.tree_selected).cloned() {
                        match row {
                            TreeRow::Directory { rel_path, .. } => {
                                let key = format!("dir:{rel_path}");
                                if !self.collapsed_nodes.remove(&key) {
                                    self.collapsed_nodes.insert(key);
                                }
                                self.rebuild_tree_rows();
                            }
                            TreeRow::Document { rel_path, .. } => {
                                let key = format!("doc:{rel_path}");
                                if !self.collapsed_nodes.remove(&key) {
                                    self.collapsed_nodes.insert(key);
                                }
                                self.rebuild_tree_rows();
                            }
                            TreeRow::Request { stable_id, .. } => {
                                // Selecting/inspecting a request NEVER executes it!
                                self.select_request_by_id(&stable_id);
                                self.focused_panel = Panel::Request;
                            }
                        }
                    }
                    Vec::new()
                }
                Panel::Request => {
                    self.open_edit_selected_request_item();
                    Vec::new()
                }
                Panel::Response => {
                    if self.response_tab == ResponseTab::History {
                        if let Some(rec) = self
                            .request_history_rows
                            .get(self.request_history_selected)
                            .cloned()
                        {
                            // Inspecting historical record NEVER re-executes!
                            self.inspect_historical_execution(&rec.id);
                            self.response_tab = ResponseTab::Body;
                        }
                    } else if self.response_tab == ResponseTab::Body
                        && self.response_tree_mode
                        && let Some(tree) = &mut self.json_tree
                    {
                        tree.toggle_selected();
                    }
                    Vec::new()
                }
            },
            Screen::Environments => {
                if self.env_focus_vars {
                    let vars = self.visible_env_vars();
                    if let Some(var) = vars.get(self.env_var_selected) {
                        let initial_val = if var.sensitive && !self.env_reveal_secrets {
                            String::new()
                        } else {
                            var.display_value(true)
                        };
                        self.overlay = Some(Overlay::OverrideEditor {
                            target: OverrideEditTarget::SessionVar {
                                original_key: Some(var.name.clone()),
                            },
                            key: var.name.clone(),
                            value: initial_val,
                            editing_value: true,
                        });
                    }
                } else if let Some(prof) = self.discovered_profiles.get(self.env_profile_selected) {
                    let chosen = prof.name.clone();
                    if self.active_env != chosen {
                        self.chain_store.clear();
                        self.active_chain_queue = None;
                    }
                    self.active_env = chosen.clone();
                    self.session_config_overrides.environment = Some(chosen.clone());
                    self.refresh_environment_inspection();
                    self.set_status(format!("Switched environment to '{chosen}'"), false);
                    return vec![Effect::SaveSession];
                }
                Vec::new()
            }
            Screen::History => {
                if let Some(rec) = self
                    .global_history_rows
                    .get(self.global_history_selected)
                    .cloned()
                {
                    self.inspect_historical_execution(&rec.id);
                    self.screen = Screen::Workspace;
                    self.focused_panel = Panel::Response;
                    self.response_tab = ResponseTab::Body;
                }
                Vec::new()
            }
            Screen::Settings => Vec::new(),
        }
    }

    fn open_edit_selected_request_item(&mut self) {
        let Some(eff_block) = self.effective_selected_block() else {
            return;
        };
        match self.effective_request_tab() {
            RequestTab::Load => {
                let idx = self
                    .req_row_selected
                    .min(LoadOptionField::ALL.len().saturating_sub(1));
                let field = LoadOptionField::ALL[idx];
                let current_val = match self.selected_load_plan_preview() {
                    Some(Ok(prep)) => match field {
                        LoadOptionField::Requests => prep
                            .options
                            .requests
                            .map(|n| n.to_string())
                            .unwrap_or_default(),
                        LoadOptionField::Concurrency => prep.options.concurrency.to_string(),
                        LoadOptionField::Duration => prep
                            .options
                            .duration_ms
                            .map(format_duration_short)
                            .unwrap_or_default(),
                        LoadOptionField::Timeout => format_duration_short(prep.options.timeout_ms),
                    },
                    _ => String::new(),
                };
                self.overlay = Some(Overlay::OverrideEditor {
                    target: OverrideEditTarget::LoadOption(field),
                    key: field.label().to_string(),
                    value: current_val,
                    editing_value: true,
                });
            }
            RequestTab::Params => {
                let params = self.display_query_params();
                if let Some(row) = params.get(self.req_row_selected) {
                    self.overlay = Some(Overlay::OverrideEditor {
                        target: OverrideEditTarget::QueryParam {
                            index: Some(self.req_row_selected),
                        },
                        key: row.key.clone(),
                        value: row.value.clone(),
                        editing_value: true,
                    });
                } else {
                    self.open_add_override_modal();
                }
            }
            RequestTab::Auth => {
                let scheme = AuthSchemeKind::ALL
                    .get(self.req_row_selected)
                    .copied()
                    .unwrap_or(AuthSchemeKind::None);
                if scheme == AuthSchemeKind::None {
                    self.apply_auth_override(AuthSchemeKind::None, String::new());
                } else {
                    let existing = self.detected_auth();
                    let initial_val = if existing.kind == scheme && self.req_reveal_secrets {
                        existing.value
                    } else {
                        String::new()
                    };
                    self.overlay = Some(Overlay::OverrideEditor {
                        target: OverrideEditTarget::Auth { scheme },
                        key: scheme.label().to_string(),
                        value: initial_val,
                        editing_value: true,
                    });
                }
            }
            RequestTab::Tests => {
                let assertions = self.display_assertions();
                if let Some(expr) = assertions.get(self.req_row_selected) {
                    self.overlay = Some(Overlay::OverrideEditor {
                        target: OverrideEditTarget::Assertion {
                            index: Some(self.req_row_selected),
                        },
                        key: "assert".to_string(),
                        value: expr.clone(),
                        editing_value: true,
                    });
                } else {
                    self.open_add_override_modal();
                }
            }
            RequestTab::Headers => {
                let headers = self.display_headers();
                if let Some((name, val, _, _)) = headers.get(self.req_row_selected) {
                    let display_val =
                        if crate::redact::is_sensitive_name(name) && !self.req_reveal_secrets {
                            String::new()
                        } else {
                            val.clone()
                        };
                    self.overlay = Some(Overlay::OverrideEditor {
                        target: OverrideEditTarget::Header {
                            original_name: Some(name.clone()),
                        },
                        key: name.clone(),
                        value: display_val,
                        editing_value: true,
                    });
                } else {
                    self.open_add_override_modal();
                }
            }
            RequestTab::Body => {
                if is_simplified_multipart_block(&eff_block) {
                    let fields = parse_simplified_multipart_fields(&eff_block.body);
                    let idx = self.req_row_selected.min(fields.len().saturating_sub(1));
                    if let Some(row) = fields.get(idx) {
                        match row.kind {
                            MultipartFieldKind::File { .. } => {
                                self.open_file_picker_with_target(
                                    FilePickerTarget::ReplaceMultipartField { field_index: idx },
                                );
                                return;
                            }
                            MultipartFieldKind::Text { .. } => {
                                self.open_in_tui_body_editor_at_line(row.line_index);
                                return;
                            }
                        }
                    }
                }
                if let Some((raw, _)) = detect_standalone_body_include(&eff_block) {
                    self.open_file_picker_with_target(FilePickerTarget::SetBodyInclude { raw });
                    return;
                }
                self.open_in_tui_body_editor();
            }
            RequestTab::Variables => {
                let vars = self.inspected_env.non_os_variables();
                if let Some(var) = vars.get(self.req_row_selected) {
                    let initial_val = if var.sensitive && !self.req_reveal_secrets {
                        String::new()
                    } else {
                        var.display_value(true)
                    };
                    self.overlay = Some(Overlay::OverrideEditor {
                        target: OverrideEditTarget::SessionVar {
                            original_key: Some(var.name.clone()),
                        },
                        key: var.name.clone(),
                        value: initial_val,
                        editing_value: true,
                    });
                } else {
                    self.open_add_override_modal();
                }
            }
            RequestTab::Preview | RequestTab::Source => {}
        }
    }

    fn toggle_selected_request_item_enabled(&mut self) {
        let (Some(proj), Some((_, req))) = (self.active_project.clone(), self.selected_request())
        else {
            return;
        };
        let req_id = req.identity.stable_id.clone();
        let base_url = req.block.url.clone();

        match self.request_tab {
            RequestTab::Params => {
                let mut params = self.display_query_params();
                let idx = self.req_row_selected.min(params.len().saturating_sub(1));
                let Some(row) = params.get_mut(idx) else {
                    return;
                };
                row.enabled = !row.enabled;
                let now_enabled = row.enabled;
                let key_name = row.key.clone();
                let Some(ov) = self.get_or_create_selected_override_mut() else {
                    return;
                };
                if ov.url_override.is_some() {
                    // Preserve explicit base URL override when converting to param toggles
                    let (_, _, _) = parse_url_query_params(&base_url);
                    ov.url_override = None;
                }
                ov.query_params = Some(params);
                self.set_status(
                    format!(
                        "{} query param '{key_name}' (temporary)",
                        if now_enabled { "Enabled" } else { "Disabled" }
                    ),
                    false,
                );
            }
            RequestTab::Headers => {
                let headers = self.display_headers();
                let idx = self.req_row_selected.min(headers.len().saturating_sub(1));
                let Some((name, _, _, _)) = headers.get(idx) else {
                    return;
                };
                let lower = name.to_ascii_lowercase();
                let Some(ov) = self.get_or_create_selected_override_mut() else {
                    return;
                };
                let now_enabled = if ov.disabled_headers.remove(&lower) {
                    true
                } else {
                    ov.disabled_headers.insert(lower);
                    false
                };
                self.overrides
                    .cleanup_empty(&proj.id, &self.active_env, &req_id);
                self.set_status(
                    format!(
                        "{} header '{name}' (temporary)",
                        if now_enabled { "Enabled" } else { "Disabled" }
                    ),
                    false,
                );
            }
            _ => {}
        }
    }

    fn handle_copy_as_curl(&mut self) -> Vec<Effect> {
        let Some((doc, req)) = self.selected_request() else {
            self.set_status("Select a request to copy as cURL", true);
            return Vec::new();
        };
        if req.block.protocol == Protocol::Grpc {
            self.set_status("Copy as curl is not available for gRPC requests.", true);
            return Vec::new();
        }
        let eff_block = apply_overrides_to_block(&req.block, self.selected_override());
        let mut final_block = eff_block;
        if let Some(proj) = &self.active_project
            && let Some(sv) = self
                .session_var_overrides
                .get_scope(&proj.id, &self.active_env)
        {
            for (k, v) in sv {
                final_block.variables.push(crate::document::VariableEntry {
                    name: k.clone(),
                    value: v.clone(),
                    line: req.block.icon_line,
                });
            }
        }
        let core_env = self.inspected_env.to_core_env();
        let mode = self.effective_config.transport.value;

        let strict_ctx = ResolveContext {
            mode,
            chain_store: Some(&self.chain_store),
            prompt_values: None,
            preview_mode: false,
        };
        let plan = match resolve_request_plan(
            &doc.parsed,
            &final_block,
            &core_env,
            &doc.abs_path,
            &strict_ctx,
        ) {
            Ok(p) => p,
            Err(_) => {
                let preview_ctx = ResolveContext {
                    mode,
                    chain_store: Some(&self.chain_store),
                    prompt_values: None,
                    preview_mode: true,
                };
                match resolve_request_plan(
                    &doc.parsed,
                    &final_block,
                    &core_env,
                    &doc.abs_path,
                    &preview_ctx,
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        self.set_status(format!("Cannot build cURL command: {e}"), true);
                        return Vec::new();
                    }
                }
            }
        };

        let redact = !self.req_reveal_secrets;
        let curl_cmd = match format_as_curl(&plan.request, redact) {
            Ok(cmd) => cmd,
            Err(err) => {
                self.set_status(err.to_string(), true);
                return Vec::new();
            }
        };
        vec![Effect::CopyToClipboard {
            label: if redact {
                "cURL command (secrets redacted)".to_string()
            } else {
                "cURL command".to_string()
            },
            text: curl_cmd,
        }]
    }

    fn reset_selected_override(&mut self) {
        let (Some(proj), Some(req_id)) = (
            self.active_project.clone(),
            self.selected_request_id.clone(),
        ) else {
            return;
        };
        let Some((_, req)) = self.selected_request() else {
            return;
        };
        let orig_headers = req.block.headers.clone();
        let display_headers = self.display_headers();

        if self.effective_request_tab() == RequestTab::Load {
            let idx = self
                .req_row_selected
                .min(LoadOptionField::ALL.len().saturating_sub(1));
            let field = LoadOptionField::ALL[idx];
            if let Some(ov) = self.load_overrides.get_mut(&req_id) {
                match field {
                    LoadOptionField::Requests => ov.requests = None,
                    LoadOptionField::Concurrency => ov.concurrency = None,
                    LoadOptionField::Duration => ov.duration_ms = None,
                    LoadOptionField::Timeout => ov.timeout_ms = None,
                }
                if ov.is_empty() {
                    self.load_overrides.remove(&req_id);
                }
                self.set_status(
                    format!("Reset temporary load override for {}", field.label()),
                    false,
                );
            } else {
                self.set_status("No temporary load override active for this field", false);
            }
            return;
        }

        if self.effective_request_tab() == RequestTab::Variables {
            let vars = self.inspected_env.non_os_variables();
            if let Some(var) = vars.get(self.req_row_selected) {
                let name = var.name.clone();
                if self
                    .session_var_overrides
                    .remove(&proj.id, &self.active_env, &name)
                {
                    self.refresh_environment_inspection();
                    self.set_status(format!("Removed session override for '{name}'"), false);
                    return;
                }
            }
            self.set_status(
                "No temporary session override active for selected variable",
                false,
            );
            return;
        }

        let current_tab = self.effective_request_tab();
        let req_row_selected = self.req_row_selected;
        if let Some(ov) = self
            .overrides
            .get_or_create_mut(&proj.id, &self.active_env, &req_id, "")
            .into()
        {
            match current_tab {
                RequestTab::Load => {}
                RequestTab::Params => {
                    ov.query_params = None;
                    ov.url_override = None;
                }
                RequestTab::Headers => {
                    if let Some((name, _, _, _)) = display_headers.get(req_row_selected) {
                        let lower = name.to_ascii_lowercase();
                        ov.header_overrides.remove(&lower);
                        ov.disabled_headers.remove(&lower);
                        ov.added_headers
                            .retain(|(k, _)| !k.eq_ignore_ascii_case(name));
                    } else if let Some(hdr) = orig_headers.get(req_row_selected) {
                        let lower = hdr.name.to_ascii_lowercase();
                        ov.header_overrides.remove(&lower);
                        ov.disabled_headers.remove(&lower);
                    } else {
                        ov.added_headers.pop();
                    }
                }
                RequestTab::Body => {
                    ov.body_override = None;
                }
                RequestTab::Variables => {
                    ov.variable_overrides.clear();
                }
                RequestTab::Auth => {
                    ov.header_overrides.remove("authorization");
                    ov.disabled_headers.remove("authorization");
                    ov.added_headers
                        .retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                    ov.header_overrides.remove("x-api-key");
                    ov.disabled_headers.remove("x-api-key");
                    ov.added_headers
                        .retain(|(k, _)| !k.eq_ignore_ascii_case("x-api-key"));
                }
                RequestTab::Tests => {
                    ov.assertions_override = None;
                }
                RequestTab::Preview | RequestTab::Source => {}
            }
        }
        self.overrides
            .cleanup_empty(&proj.id, &self.active_env, &req_id);
        self.set_status("Reset temporary override for current tab", false);
    }

    fn missing_prompts_for_block(
        &self,
        doc: &WorkspaceDocument,
        block: &crate::document::RequestBlock,
        supplied_prompts: Option<&BTreeMap<String, String>>,
    ) -> Vec<PromptSpec> {
        let specs = collect_prompt_specs(&doc.parsed, block);
        if specs.is_empty() {
            return Vec::new();
        }
        let in_file = merge_variables(&doc.parsed, doc.parsed.shared_block(), block);
        let core_env = self.inspected_env.to_core_env();
        let exported = self.chain_store.exported_vars();
        let session_vars = self.active_project.as_ref().and_then(|p| {
            self.session_var_overrides
                .get_scope(&p.id, &self.active_env)
        });

        specs
            .into_iter()
            .filter(|s| {
                !in_file.contains_key(&s.var_name)
                    && !core_env.vars.contains_key(&s.var_name)
                    && !exported.contains_key(&s.var_name)
                    && !session_vars.is_some_and(|m| m.contains_key(&s.var_name))
                    && !supplied_prompts.is_some_and(|m| m.contains_key(&s.var_name))
            })
            .collect()
    }

    fn initiate_execution(&mut self) -> Vec<Effect> {
        let (Some(proj), Some((doc, req))) = (self.active_project.clone(), self.selected_request())
        else {
            self.set_status("Select a request before executing", true);
            return Vec::new();
        };
        if req.block.protocol == Protocol::Grpc {
            if is_load_block(&req.block) {
                self.set_status("Load testing is not supported for gRPC requests.", true);
                return Vec::new();
            }
            if self.effective_config.transport.value == TransportMode::Curl {
                self.set_status(
                    "gRPC requires native transport. Switch transport to Native (S -> t or :Switch transport).",
                    true,
                );
                return Vec::new();
            }
        }
        if is_load_block(&req.block) {
            self.open_confirm_load_test();
            return Vec::new();
        }

        let doc = doc.clone();
        let req = req.clone();
        let request_override = self.selected_override().cloned();
        let eff_block = apply_overrides_to_block(&req.block, request_override.as_ref());

        // 1. Validate transitive request dependency graph BEFORE any network call!
        let mut dep_env_vars = self.inspected_env.to_core_env().vars;
        if let Some(sv) = self
            .session_var_overrides
            .get_scope(&proj.id, &self.active_env)
        {
            for (k, v) in sv {
                dep_env_vars.insert(k.clone(), serde_json::Value::String(v.clone()));
            }
        }
        match resolve_dependency_order(
            &doc.parsed,
            req.block_index,
            &doc.abs_path,
            &dep_env_vars,
            &self.chain_store,
        ) {
            Ok(prereqs) if !prereqs.is_empty() => {
                if self.effective_config.transport.value == TransportMode::Curl
                    && prereqs
                        .iter()
                        .any(|&idx| doc.parsed.blocks[idx].protocol == Protocol::Grpc)
                {
                    self.set_status(
                        "gRPC prerequisite requires native transport. Switch transport to Native (S -> t or :Switch transport).",
                        true,
                    );
                    return Vec::new();
                }
                // Principle 3.7: NEVER execute dependencies silently in TUI!
                let prereq_labels: Vec<String> = prereqs
                    .iter()
                    .map(|&idx| {
                        let b = &doc.parsed.blocks[idx];
                        let name = b
                            .name
                            .clone()
                            .unwrap_or_else(|| format!("line {}", b.display_line()));
                        format!("{} {} ({})", b.method, name, b.url)
                    })
                    .collect();
                self.overlay = Some(Overlay::ConfirmChain {
                    prereq_labels,
                    target_label: format!("{} {}", eff_block.method, req.label),
                    execute_focused: false, // conservative default: Cancel!
                    prereq_block_indices: prereqs,
                    target_block_index: req.block_index,
                    doc_abs_path: doc.abs_path.clone(),
                });
                return Vec::new();
            }
            Ok(_) => {}
            Err(err) => {
                self.set_status(format!("Cannot execute chain: {err}"), true);
                return Vec::new();
            }
        }

        // 2. Check missing `# @prompt` / `# @secret` variables -> interactive modal
        let missing_prompts = self.missing_prompts_for_block(&doc, &eff_block, None);
        if !missing_prompts.is_empty() {
            let count = missing_prompts.len();
            self.pending_prompt_target = Some(PendingPromptTarget::SingleTarget);
            self.overlay = Some(Overlay::PromptVariables {
                specs: missing_prompts,
                values: vec![String::new(); count],
                focused: 0,
                error: None,
            });
            return Vec::new();
        }

        self.prepare_and_dispatch_selected(None)
    }

    fn prepare_and_dispatch_selected(
        &mut self,
        prompt_values: Option<&BTreeMap<String, String>>,
    ) -> Vec<Effect> {
        let (Some(proj), Some((doc, req))) = (self.active_project.clone(), self.selected_request())
        else {
            return Vec::new();
        };
        let doc = doc.clone();
        let req = req.clone();
        let request_override = self.selected_override().cloned();
        let session_vars = self
            .session_var_overrides
            .get_scope(&proj.id, &self.active_env);

        let mut prepared = match prepare_execution_with_context(
            &proj.id,
            Some(proj.name.clone()),
            &proj.root_path,
            &doc,
            &req,
            &self.active_env,
            self.project_config.as_ref(),
            Some(&self.global_envs),
            Some(&self.ctx.paths.environments_file()),
            session_vars,
            request_override.as_ref(),
            Some(&self.chain_store),
            prompt_values,
            &self.effective_config,
            false,
        ) {
            Ok(p) => {
                self.pre_send_error = None;
                p
            }
            Err(err) => {
                let friendly = format_tui_execution_error(&err, &doc.rel_path);
                self.pre_send_error = Some((req.identity.stable_id.clone(), friendly.clone()));
                self.response_tab = ResponseTab::Body;
                self.set_status(format!("Cannot execute: {friendly}"), true);
                return Vec::new();
            }
        };

        let no_cookie_jar = req.block.metadata.contains_key("no-cookie-jar")
            || doc
                .parsed
                .shared_block()
                .is_some_and(|s| s.metadata.contains_key("no-cookie-jar"));
        if !no_cookie_jar {
            prepared
                .resolved
                .set_http_cookie_jar_if_unset(self.current_cookie_jar_path());
        }

        // Safety confirmation for protected environments or destructive methods (Section 30)
        if let Some(reason) = self
            .effective_config
            .requires_confirmation(&self.active_env, &prepared.snapshot.method)
        {
            self.overlay = Some(Overlay::ConfirmExecute {
                reason,
                method: prepared.snapshot.method.clone(),
                sanitized_url: prepared.snapshot.sanitized_url.clone(),
                environment: self.active_env.clone(),
                transport: match prepared.snapshot.transport {
                    TransportMode::Native => "Native".to_string(),
                    TransportMode::Curl => "Curl".to_string(),
                },
                source: format!(
                    "{}:{}",
                    req.identity.source_rel_path, req.identity.source_line
                ),
                execute_focused: false, // conservative default: Cancel!
                prepared: Box::new(prepared),
            });
            return Vec::new();
        }

        vec![Effect::StartExecution(Box::new(prepared))]
    }

    fn launch_next_approved_chain_step(&mut self) -> Vec<Effect> {
        let Some(chain) = self.active_chain_queue.clone() else {
            return Vec::new();
        };
        let Some(&next_block_idx) = chain.remaining_block_indices.front() else {
            self.active_chain_queue = None;
            return Vec::new();
        };
        let Some(proj) = self.active_project.clone() else {
            self.active_chain_queue = None;
            return Vec::new();
        };
        let Some((doc, req)) =
            self.find_workspace_request_by_block(&chain.doc_abs_path, next_block_idx)
        else {
            self.active_chain_queue = None;
            self.set_status("Chain aborted: request no longer found in workspace", true);
            return Vec::new();
        };
        let is_target = next_block_idx == chain.target_block_index;
        let request_override = if is_target {
            self.overrides
                .get(&proj.id, &self.active_env, &req.identity.stable_id)
                .cloned()
        } else {
            None
        };
        let eff_block = apply_overrides_to_block(&req.block, request_override.as_ref());

        // Check prompts for this step
        let missing = self.missing_prompts_for_block(&doc, &eff_block, Some(&chain.prompt_values));
        if !missing.is_empty() {
            let count = missing.len();
            self.pending_prompt_target = Some(PendingPromptTarget::ApprovedChainStep);
            self.overlay = Some(Overlay::PromptVariables {
                specs: missing,
                values: vec![String::new(); count],
                focused: 0,
                error: None,
            });
            return Vec::new();
        }

        let session_vars = self
            .session_var_overrides
            .get_scope(&proj.id, &self.active_env);
        let mut prepared = match prepare_execution_with_context(
            &proj.id,
            Some(proj.name.clone()),
            &proj.root_path,
            &doc,
            &req,
            &self.active_env,
            self.project_config.as_ref(),
            Some(&self.global_envs),
            Some(&self.ctx.paths.environments_file()),
            session_vars,
            request_override.as_ref(),
            Some(&self.chain_store),
            if chain.prompt_values.is_empty() {
                None
            } else {
                Some(&chain.prompt_values)
            },
            &self.effective_config,
            false,
        ) {
            Ok(p) => p,
            Err(err) => {
                self.active_chain_queue = None;
                self.set_status(format!("Chain step failed to resolve: {err}"), true);
                return Vec::new();
            }
        };

        let no_cookie_jar = req.block.metadata.contains_key("no-cookie-jar")
            || doc
                .parsed
                .shared_block()
                .is_some_and(|s| s.metadata.contains_key("no-cookie-jar"));
        if !no_cookie_jar {
            prepared
                .resolved
                .set_http_cookie_jar_if_unset(self.current_cookie_jar_path());
        }

        if let Some(q) = &mut self.active_chain_queue {
            q.in_flight_exec_id = None;
        }
        vec![Effect::StartExecution(Box::new(prepared))]
    }

    fn advance_active_chain(
        &mut self,
        completion: ExecutionCompletion,
        response_status: Option<ResponseStatus>,
        assertions: Option<&AssertionSummary>,
    ) -> Vec<Effect> {
        let Some(mut chain) = self.active_chain_queue.take() else {
            return Vec::new();
        };
        let finished_idx = chain.remaining_block_indices.pop_front();
        chain.in_flight_exec_id = None;

        if chain.remaining_block_indices.is_empty() {
            // Target finished
            return Vec::new();
        }

        // A prerequisite finished — verify protocol-aware eligibility & success before advancing!
        let prereq_failed = completion != ExecutionCompletion::Closed
            || assertions.is_some_and(|a| !a.all_passed())
            || (assertions.is_none()
                && response_status.is_some_and(ResponseStatus::is_dependency_failure));
        if prereq_failed {
            let step_desc = finished_idx
                .map(|idx| format!("block #{idx}"))
                .unwrap_or_else(|| "prerequisite".to_string());
            let status_hint = response_status
                .map(|s| format!(" ({})", s.display_name()))
                .unwrap_or_default();
            self.set_status(
                format!(
                    "Chain aborted: prerequisite ({step_desc}) failed{status_hint} or was cancelled"
                ),
                true,
            );
            return Vec::new();
        }

        self.active_chain_queue = Some(chain);
        self.launch_next_approved_chain_step()
    }

    fn find_workspace_request_by_block(
        &self,
        doc_abs_path: &Path,
        block_index: usize,
    ) -> Option<(WorkspaceDocument, WorkspaceRequest)> {
        let ws = self.workspace.as_ref()?;
        for dir in &ws.directories {
            for doc in &dir.documents {
                if doc.abs_path == doc_abs_path
                    && let Some(req) = doc.requests.iter().find(|r| r.block_index == block_index)
                {
                    return Some((doc.clone(), req.clone()));
                }
            }
        }
        None
    }

    fn cancel_selected_execution(&mut self) {
        if self.is_showing_load_response()
            && let Some(cancel) = self.active_load_cancel.take()
        {
            cancel.cancel();
            self.set_status("Cancelling load benchmark…", false);
            return;
        }
        let target_id = match &self.inspected_response {
            Some(InspectedResponse::Live(id)) if self.cancel_handles.contains_key(id) => {
                Some(id.clone())
            }
            _ => self
                .selected_request_id
                .as_deref()
                .and_then(|rid| self.request_latest_exec.get(rid))
                .filter(|eid| self.cancel_handles.contains_key(*eid))
                .cloned(),
        };

        if let Some(id) = target_id {
            if let Some(handle) = self.cancel_handles.get(&id) {
                handle.cancel();
                self.set_status("Cancellation requested…", false);
            }
        } else if let Some(cancel) = self.active_load_cancel.take() {
            cancel.cancel();
            self.set_status("Cancelling load benchmark…", false);
        } else {
            self.set_status("No active execution to cancel", false);
        }
    }

    pub fn cancel_all_active(&mut self) {
        for handle in self.cancel_handles.values() {
            handle.cancel();
        }
        if let Some(cancel) = self.active_load_cancel.take() {
            cancel.cancel();
        }
    }

    fn handle_toggle_favorite(&mut self) {
        match self.screen {
            Screen::ProjectSelector => {
                if let Some(alias) = self.selected_project_alias()
                    && let Ok(fav) = self.registry.toggle_favorite(&alias)
                {
                    let _ = self.registry.save(&self.ctx.paths);
                    self.highlight_project(&alias);
                    self.set_status(
                        if fav {
                            format!("Starred project '{alias}'")
                        } else {
                            format!("Unstarred project '{alias}'")
                        },
                        false,
                    );
                }
            }
            Screen::Workspace => {
                let (Some(proj), Some((_, req))) =
                    (self.active_project.clone(), self.selected_request())
                else {
                    return;
                };
                let req_id = req.identity.stable_id.clone();
                let source_path = req.identity.source_rel_path.clone();
                let label = req.label.clone();
                let toggled = self.history.as_ref().and_then(|store_arc| {
                    store_arc.lock().ok().and_then(|mut store| {
                        store
                            .toggle_favorite(&proj.id, &req_id, &source_path, &label)
                            .ok()
                    })
                });
                if let Some(is_fav) = toggled {
                    if is_fav {
                        self.favorite_request_ids.insert(req_id);
                        self.set_status(format!("Added '{label}' to favorites"), false);
                    } else {
                        self.favorite_request_ids.remove(&req_id);
                        self.set_status(format!("Removed '{label}' from favorites"), false);
                    }
                    if self.favorites_only {
                        self.rebuild_tree_rows();
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_contextual_copy(&mut self) -> Vec<Effect> {
        if self.screen == Screen::Workspace && self.focused_panel == Panel::Response {
            if self.is_showing_load_response() {
                if let Some(rec) = self.current_load_run() {
                    return vec![Effect::CopyToClipboard {
                        label: "load benchmark report".to_string(),
                        text: format_load_report(&rec.latest),
                    }];
                }
                return Vec::new();
            }
            match self.response_tab {
                ResponseTab::Body => {
                    if self.response_tree_mode
                        && let Some(val) = self
                            .json_tree
                            .as_ref()
                            .and_then(|t| t.selected_value_string())
                    {
                        return vec![Effect::CopyToClipboard {
                            label: "JSON value".to_string(),
                            text: val,
                        }];
                    }
                    if let Some(filter) = &self.applied_filter {
                        return vec![Effect::CopyToClipboard {
                            label: "filtered output".to_string(),
                            text: filter.output.clone(),
                        }];
                    }
                    if let Some(bytes) = self.current_inspected_bytes() {
                        let text = String::from_utf8_lossy(bytes).into_owned();
                        return vec![Effect::CopyToClipboard {
                            label: "response body".to_string(),
                            text,
                        }];
                    }
                }
                ResponseTab::Headers => {
                    let rows = self.current_response_metadata_rows();
                    if let Some(row) = rows.get(self.response_header_selected)
                        && !row.is_section_header
                    {
                        let kind = if self.current_inspected_is_grpc() {
                            "metadata"
                        } else {
                            "header"
                        };
                        return vec![Effect::CopyToClipboard {
                            label: format!("{kind} '{}'", row.name),
                            text: format!("{}: {}", row.name, row.value),
                        }];
                    }
                }
                ResponseTab::Events => {
                    let evs = self.filtered_sse_events();
                    if let Some(ev) = evs.get(self.sse_event_selected) {
                        return vec![Effect::CopyToClipboard {
                            label: format!("SSE event #{}", ev.sequence),
                            text: ev.data.clone(),
                        }];
                    }
                }
                _ => {}
            }
        } else if let Some((_, req)) = self.selected_request() {
            return vec![Effect::CopyToClipboard {
                label: "request URL template".to_string(),
                text: req.url_template.clone(),
            }];
        }
        Vec::new()
    }

    pub fn current_response_headers_display(&self) -> Vec<(String, String)> {
        match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => self
                .executions
                .get(id)
                .map(|e| {
                    e.response_headers
                        .iter()
                        .chain(e.response_trailers.iter())
                        .map(|h| {
                            let raw = h.canonical_text();
                            let val = if self.response_reveal_secrets {
                                raw
                            } else {
                                redact_metadata_value(&h.name, &raw, None)
                            };
                            (h.name.clone(), val)
                        })
                        .collect()
                })
                .unwrap_or_default(),
            Some(InspectedResponse::Historical(detail)) => detail
                .response_headers
                .iter()
                .map(|h| (h.name.clone(), h.value.clone()))
                .collect(),
            Some(InspectedResponse::LoadBenchmark(_)) | None => Vec::new(),
        }
    }

    /// Structured rows for the Response Headers / Metadata tab, preserving separation between
    /// gRPC Initial Metadata and Trailers on live responses.
    pub fn current_response_metadata_rows(&self) -> Vec<MetadataDisplayRow> {
        if let Some(InspectedResponse::Live(id)) = &self.inspected_response
            && let Some(e) = self.executions.get(id)
            && e.is_grpc()
        {
            if e.response_headers.is_empty() && e.response_trailers.is_empty() {
                return Vec::new();
            }
            let mut rows = Vec::new();
            rows.push(MetadataDisplayRow {
                is_section_header: true,
                name: format!("── Initial Metadata ({}) ──", e.response_headers.len()),
                value: String::new(),
            });
            for h in &e.response_headers {
                let raw = h.canonical_text();
                let value = if self.response_reveal_secrets {
                    raw
                } else {
                    redact_metadata_value(&h.name, &raw, None)
                };
                rows.push(MetadataDisplayRow {
                    is_section_header: false,
                    name: h.name.clone(),
                    value,
                });
            }
            rows.push(MetadataDisplayRow {
                is_section_header: true,
                name: format!("── Trailers ({}) ──", e.response_trailers.len()),
                value: String::new(),
            });
            for h in &e.response_trailers {
                let raw = h.canonical_text();
                let value = if self.response_reveal_secrets {
                    raw
                } else {
                    redact_metadata_value(&h.name, &raw, None)
                };
                rows.push(MetadataDisplayRow {
                    is_section_header: false,
                    name: h.name.clone(),
                    value,
                });
            }
            return rows;
        }

        self.current_response_headers_display()
            .into_iter()
            .map(|(name, value)| MetadataDisplayRow {
                is_section_header: false,
                name,
                value,
            })
            .collect()
    }

    pub fn visible_sse_event_count(&self) -> usize {
        self.filtered_sse_events().len()
    }

    pub fn filtered_sse_events(&self) -> Vec<&crate::sse_parser::SseEvent> {
        let Some(live) = self.current_inspected_live() else {
            return Vec::new();
        };
        let max_len = self
            .sse_paused_snapshot_len
            .unwrap_or(live.sse_events.len())
            .min(live.sse_events.len());
        let needle = self.sse_event_search.trim().to_ascii_lowercase();
        live.sse_events
            .iter()
            .take(max_len)
            .filter(|ev| {
                if needle.is_empty() {
                    return true;
                }
                ev.event_type.to_ascii_lowercase().contains(&needle)
                    || ev.data.to_ascii_lowercase().contains(&needle)
                    || ev
                        .id
                        .as_deref()
                        .is_some_and(|id| id.to_ascii_lowercase().contains(&needle))
            })
            .collect()
    }

    fn open_history_diff(&mut self) {
        let Some(base_rec) = self
            .request_history_rows
            .get(self.request_history_selected)
            .cloned()
        else {
            self.set_status(
                "Select a historical execution in the History tab first to diff",
                true,
            );
            return;
        };
        let Some(store_arc) = &self.history else {
            self.set_status("History store unavailable", true);
            return;
        };
        let base_detail = store_arc
            .lock()
            .ok()
            .and_then(|s| s.get_execution_detail(&base_rec.id).ok().flatten());
        let Some(base_detail) = base_detail else {
            self.set_status("Could not load historical record for comparison", true);
            return;
        };

        let left = ResponseDiffSnapshot {
            label: format!(
                "{} ({})",
                &base_detail.record.id[..base_detail.record.id.len().min(8)],
                base_detail.record.started_at
            ),
            protocol: base_detail.record.protocol,
            status: base_detail.record.status,
            grpc_status: base_detail.record.grpc_status,
            total_ms: base_detail.record.total_ms,
            headers: base_detail
                .response_headers
                .iter()
                .map(|h| (h.name.clone(), h.value.clone()))
                .collect(),
            body: base_detail.response_payload,
        };

        let right = match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => {
                let Some(live) = self.executions.get(id) else {
                    return;
                };
                ResponseDiffSnapshot {
                    label: format!(
                        "live {}",
                        &live.snapshot.id[..live.snapshot.id.len().min(8)]
                    ),
                    protocol: live.protocol(),
                    status: live.status,
                    grpc_status: live.grpc_code().map(|c| c.as_u16()),
                    total_ms: live.total_ms,
                    headers: live
                        .response_headers
                        .iter()
                        .chain(live.response_trailers.iter())
                        .map(|h| (h.name.clone(), h.canonical_text()))
                        .collect(),
                    body: Some(live.retained_body.clone()),
                }
            }
            Some(InspectedResponse::Historical(curr)) => ResponseDiffSnapshot {
                label: format!("hist {}", &curr.record.id[..curr.record.id.len().min(8)]),
                protocol: curr.record.protocol,
                status: curr.record.status,
                grpc_status: curr.record.grpc_status,
                total_ms: curr.record.total_ms,
                headers: curr
                    .response_headers
                    .iter()
                    .map(|h| (h.name.clone(), h.value.clone()))
                    .collect(),
                body: curr.response_payload.clone(),
            },
            Some(InspectedResponse::LoadBenchmark(_)) | None => {
                self.set_status("No active response to compare against", true);
                return;
            }
        };

        let diff = compute_response_diff(&left, &right);
        self.overlay = Some(Overlay::DiffViewer { diff, scroll: 0 });
    }

    fn handle_overlay_key(&mut self, ev: KeyEvent) -> Vec<Effect> {
        let Some(overlay) = self.overlay.take() else {
            return Vec::new();
        };

        match overlay {
            Overlay::ConfirmExecute {
                reason,
                method,
                sanitized_url,
                environment,
                transport,
                source,
                mut execute_focused,
                prepared,
            } => match ev.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.set_status("Execution cancelled before sending", false);
                    Vec::new()
                }
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Char('h')
                | KeyCode::Char('l') => {
                    execute_focused = !execute_focused;
                    self.overlay = Some(Overlay::ConfirmExecute {
                        reason,
                        method,
                        sanitized_url,
                        environment,
                        transport,
                        source,
                        execute_focused,
                        prepared,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    if execute_focused {
                        vec![Effect::StartExecution(prepared)]
                    } else {
                        self.set_status("Execution cancelled before sending", false);
                        Vec::new()
                    }
                }
                _ => {
                    // Ignore unrelated keys to prevent accidental confirmation!
                    self.overlay = Some(Overlay::ConfirmExecute {
                        reason,
                        method,
                        sanitized_url,
                        environment,
                        transport,
                        source,
                        execute_focused,
                        prepared,
                    });
                    Vec::new()
                }
            },
            Overlay::ConfirmRemoveProject {
                alias,
                name,
                path,
                mut confirm_focused,
            } => match ev.code {
                KeyCode::Esc | KeyCode::Char('n') => Vec::new(),
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::Char('h')
                | KeyCode::Char('l') => {
                    confirm_focused = !confirm_focused;
                    self.overlay = Some(Overlay::ConfirmRemoveProject {
                        alias,
                        name,
                        path,
                        confirm_focused,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    if confirm_focused && self.registry.remove(&alias).is_ok() {
                        let _ = self.registry.save(&self.ctx.paths);
                        self.clamp_hub_selection();
                        self.set_status(
                            format!("Removed registration '{alias}' (source files untouched)"),
                            false,
                        );
                    }
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::ConfirmRemoveProject {
                        alias,
                        name,
                        path,
                        confirm_focused,
                    });
                    Vec::new()
                }
            },
            Overlay::ConfirmQuitActive {
                active_count,
                mut confirm_focused,
            } => match ev.code {
                KeyCode::Esc | KeyCode::Char('n') => Vec::new(),
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::Char('h')
                | KeyCode::Char('l') => {
                    confirm_focused = !confirm_focused;
                    self.overlay = Some(Overlay::ConfirmQuitActive {
                        active_count,
                        confirm_focused,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    if confirm_focused {
                        self.cancel_all_active();
                        self.should_quit = true;
                        vec![
                            Effect::SaveSession,
                            Effect::Quit {
                                cancel_active: true,
                            },
                        ]
                    } else {
                        Vec::new()
                    }
                }
                _ => {
                    self.overlay = Some(Overlay::ConfirmQuitActive {
                        active_count,
                        confirm_focused,
                    });
                    Vec::new()
                }
            },
            Overlay::ConfirmChain {
                prereq_labels,
                target_label,
                mut execute_focused,
                prereq_block_indices,
                target_block_index,
                doc_abs_path,
            } => match ev.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.set_status("Chained execution cancelled before sending", false);
                    Vec::new()
                }
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Char('h')
                | KeyCode::Char('l') => {
                    execute_focused = !execute_focused;
                    self.overlay = Some(Overlay::ConfirmChain {
                        prereq_labels,
                        target_label,
                        execute_focused,
                        prereq_block_indices,
                        target_block_index,
                        doc_abs_path,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    if execute_focused {
                        let mut queue: VecDeque<usize> = prereq_block_indices.into_iter().collect();
                        queue.push_back(target_block_index);
                        self.active_chain_queue = Some(ActiveChainRun {
                            doc_abs_path,
                            remaining_block_indices: queue,
                            target_block_index,
                            in_flight_exec_id: None,
                            prompt_values: BTreeMap::new(),
                        });
                        self.launch_next_approved_chain_step()
                    } else {
                        self.set_status("Chained execution cancelled before sending", false);
                        Vec::new()
                    }
                }
                _ => {
                    self.overlay = Some(Overlay::ConfirmChain {
                        prereq_labels,
                        target_label,
                        execute_focused,
                        prereq_block_indices,
                        target_block_index,
                        doc_abs_path,
                    });
                    Vec::new()
                }
            },
            Overlay::PromptVariables {
                specs,
                mut values,
                mut focused,
                mut error,
            } => match ev.code {
                KeyCode::Esc => {
                    self.pending_prompt_target = None;
                    self.active_chain_queue = None;
                    self.set_status("Prompt cancelled before sending", false);
                    Vec::new()
                }
                KeyCode::Tab | KeyCode::Down => {
                    if !specs.is_empty() {
                        focused = (focused + 1) % specs.len();
                    }
                    self.overlay = Some(Overlay::PromptVariables {
                        specs,
                        values,
                        focused,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::BackTab | KeyCode::Up => {
                    if !specs.is_empty() {
                        focused = (focused + specs.len() - 1) % specs.len();
                    }
                    self.overlay = Some(Overlay::PromptVariables {
                        specs,
                        values,
                        focused,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    if focused + 1 < specs.len() && values[focused + 1].is_empty() {
                        focused += 1;
                        self.overlay = Some(Overlay::PromptVariables {
                            specs,
                            values,
                            focused,
                            error: None,
                        });
                        return Vec::new();
                    }
                    if let Some((idx, spec)) = specs
                        .iter()
                        .enumerate()
                        .find(|(i, _)| values.get(*i).is_none_or(|v| v.is_empty()))
                    {
                        error = Some(format!("'{}' cannot be empty", spec.label));
                        focused = idx;
                        self.overlay = Some(Overlay::PromptVariables {
                            specs,
                            values,
                            focused,
                            error,
                        });
                        return Vec::new();
                    }
                    let mut map = BTreeMap::new();
                    for (spec, val) in specs.into_iter().zip(values) {
                        map.insert(spec.var_name, val);
                    }
                    let target = self
                        .pending_prompt_target
                        .take()
                        .unwrap_or(PendingPromptTarget::SingleTarget);
                    match target {
                        PendingPromptTarget::SingleTarget => {
                            self.prepare_and_dispatch_selected(Some(&map))
                        }
                        PendingPromptTarget::ApprovedChainStep => {
                            if let Some(chain) = &mut self.active_chain_queue {
                                chain.prompt_values.extend(map);
                            }
                            self.launch_next_approved_chain_step()
                        }
                    }
                }
                KeyCode::Backspace => {
                    if let Some(v) = values.get_mut(focused) {
                        v.pop();
                    }
                    self.overlay = Some(Overlay::PromptVariables {
                        specs,
                        values,
                        focused,
                        error: None,
                    });
                    Vec::new()
                }
                KeyCode::Char(c) => {
                    if let Some(v) = values.get_mut(focused) {
                        v.push(c);
                    }
                    self.overlay = Some(Overlay::PromptVariables {
                        specs,
                        values,
                        focused,
                        error: None,
                    });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::PromptVariables {
                        specs,
                        values,
                        focused,
                        error,
                    });
                    Vec::new()
                }
            },
            Overlay::ActiveExecutions { mut selected } => {
                let list_ids: Vec<String> = self
                    .ordered_session_executions()
                    .into_iter()
                    .map(|e| e.snapshot.id.clone())
                    .collect();
                match ev.code {
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('A') => Vec::new(),
                    KeyCode::Down | KeyCode::Char('j') => {
                        if !list_ids.is_empty() {
                            selected = (selected + 1).min(list_ids.len() - 1);
                        }
                        self.overlay = Some(Overlay::ActiveExecutions { selected });
                        Vec::new()
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected = selected.saturating_sub(1);
                        self.overlay = Some(Overlay::ActiveExecutions { selected });
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        if let Some(id) = list_ids.get(selected) {
                            self.inspect_live_execution(id);
                            self.focused_panel = Panel::Response;
                        }
                        Vec::new()
                    }
                    KeyCode::Char('c') => {
                        if let Some(id) = list_ids.get(selected)
                            && let Some(handle) = self.cancel_handles.get(id)
                        {
                            handle.cancel();
                            self.set_status("Cancellation requested for selected execution", false);
                        }
                        self.overlay = Some(Overlay::ActiveExecutions { selected });
                        Vec::new()
                    }
                    KeyCode::Char('C') => {
                        self.cancel_all_active();
                        self.set_status("Cancelled all active executions", false);
                        self.overlay = Some(Overlay::ActiveExecutions { selected });
                        Vec::new()
                    }
                    _ => {
                        self.overlay = Some(Overlay::ActiveExecutions { selected });
                        Vec::new()
                    }
                }
            }
            Overlay::CookieJar {
                path,
                scope_label,
                legacy_jar_exists,
                mut jar,
                mut selected,
                mut reveal_values,
                mut filter,
                mut filtering,
            } => {
                if filtering {
                    match ev.code {
                        KeyCode::Esc => {
                            filtering = false;
                            filter.clear();
                            selected = 0;
                        }
                        KeyCode::Enter => {
                            filtering = false;
                        }
                        KeyCode::Backspace => {
                            filter.pop();
                            selected = 0;
                        }
                        KeyCode::Char(c) => {
                            filter.push(c);
                            selected = 0;
                        }
                        _ => {}
                    }
                    self.overlay = Some(Overlay::CookieJar {
                        path,
                        scope_label,
                        legacy_jar_exists,
                        jar,
                        selected,
                        reveal_values,
                        filter,
                        filtering,
                    });
                    return Vec::new();
                }

                let q = filter.trim().to_ascii_lowercase();
                let matching_indices: Vec<usize> = jar
                    .cookies
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| {
                        q.is_empty()
                            || c.domain.to_ascii_lowercase().contains(&q)
                            || c.name.to_ascii_lowercase().contains(&q)
                            || c.path.to_ascii_lowercase().contains(&q)
                    })
                    .map(|(idx, _)| idx)
                    .collect();

                match ev.code {
                    KeyCode::Esc | KeyCode::Char('q') => Vec::new(),
                    KeyCode::Down | KeyCode::Char('j') => {
                        if !matching_indices.is_empty() {
                            selected = (selected + 1).min(matching_indices.len() - 1);
                        }
                        self.overlay = Some(Overlay::CookieJar {
                            path,
                            scope_label,
                            legacy_jar_exists,
                            jar,
                            selected,
                            reveal_values,
                            filter,
                            filtering,
                        });
                        Vec::new()
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        selected = selected.saturating_sub(1);
                        self.overlay = Some(Overlay::CookieJar {
                            path,
                            scope_label,
                            legacy_jar_exists,
                            jar,
                            selected,
                            reveal_values,
                            filter,
                            filtering,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('/') => {
                        filtering = true;
                        self.overlay = Some(Overlay::CookieJar {
                            path,
                            scope_label,
                            legacy_jar_exists,
                            jar,
                            selected,
                            reveal_values,
                            filter,
                            filtering,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('v') => {
                        reveal_values = !reveal_values;
                        self.overlay = Some(Overlay::CookieJar {
                            path,
                            scope_label,
                            legacy_jar_exists,
                            jar,
                            selected,
                            reveal_values,
                            filter,
                            filtering,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('r') => {
                        jar = CookieJar::load(&path).unwrap_or_default();
                        selected = 0;
                        self.set_status("Reloaded isolated cookie jar from disk", false);
                        self.overlay = Some(Overlay::CookieJar {
                            path,
                            scope_label,
                            legacy_jar_exists,
                            jar,
                            selected,
                            reveal_values,
                            filter,
                            filtering,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('d') => {
                        if let Some(&actual_idx) = matching_indices.get(selected)
                            && let Some(removed) = jar.remove_at(actual_idx)
                        {
                            let _ = jar.save(&path);
                            selected = selected.min(matching_indices.len().saturating_sub(2));
                            self.set_status(
                                format!("Deleted cookie '{}' ({})", removed.name, removed.domain),
                                false,
                            );
                        }
                        self.overlay = Some(Overlay::CookieJar {
                            path,
                            scope_label,
                            legacy_jar_exists,
                            jar,
                            selected,
                            reveal_values,
                            filter,
                            filtering,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('D') | KeyCode::Char('x') => {
                        jar.clear();
                        let _ = jar.save(&path);
                        selected = 0;
                        self.set_status("Cleared isolated cookie jar", false);
                        self.overlay = Some(Overlay::CookieJar {
                            path,
                            scope_label,
                            legacy_jar_exists,
                            jar,
                            selected,
                            reveal_values,
                            filter,
                            filtering,
                        });
                        Vec::new()
                    }
                    _ => {
                        self.overlay = Some(Overlay::CookieJar {
                            path,
                            scope_label,
                            legacy_jar_exists,
                            jar,
                            selected,
                            reveal_values,
                            filter,
                            filtering,
                        });
                        Vec::new()
                    }
                }
            }
            Overlay::ConfirmLoadTest {
                request_id,
                title,
                plan_summary,
                data_summary,
                environment,
                mut execute_focused,
                prepared,
            } => match ev.code {
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.set_status("Load test cancelled before starting", false);
                    Vec::new()
                }
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Char('h')
                | KeyCode::Char('l') => {
                    execute_focused = !execute_focused;
                    self.overlay = Some(Overlay::ConfirmLoadTest {
                        request_id,
                        title,
                        plan_summary,
                        data_summary,
                        environment,
                        execute_focused,
                        prepared,
                    });
                    Vec::new()
                }
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y')
                    if execute_focused || ev.code != KeyCode::Enter =>
                {
                    self.start_load_test_run(request_id, *prepared)
                }
                KeyCode::Enter => {
                    self.set_status("Load test cancelled before starting", false);
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::ConfirmLoadTest {
                        request_id,
                        title,
                        plan_summary,
                        data_summary,
                        environment,
                        execute_focused,
                        prepared,
                    });
                    Vec::new()
                }
            },
            Overlay::OpenApiExplorer {
                spec,
                mut query,
                mut selected,
                mut detail_scroll,
            } => {
                let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
                let q_lower = query.trim().to_ascii_lowercase();
                let matching_indices: Vec<usize> = spec
                    .endpoints
                    .iter()
                    .enumerate()
                    .filter(|(_, ep)| {
                        q_lower.is_empty()
                            || ep.method.to_ascii_lowercase().contains(&q_lower)
                            || ep.path.to_ascii_lowercase().contains(&q_lower)
                            || ep.summary.to_ascii_lowercase().contains(&q_lower)
                            || ep
                                .operation_id
                                .as_deref()
                                .is_some_and(|op| op.to_ascii_lowercase().contains(&q_lower))
                            || ep
                                .tags
                                .iter()
                                .any(|t| t.to_ascii_lowercase().contains(&q_lower))
                    })
                    .map(|(i, _)| i)
                    .collect();

                if ctrl && matches!(ev.code, KeyCode::Char('l') | KeyCode::Char('L')) {
                    self.open_openapi_import_modal(None);
                    return Vec::new();
                }

                if ctrl && matches!(ev.code, KeyCode::Char('r') | KeyCode::Char('R')) {
                    let src_str = spec.source_path.to_string_lossy().into_owned();
                    if crate::openapi::is_http_url(&src_str) {
                        self.overlay = Some(Overlay::OpenApiImport {
                            input: src_str.clone(),
                            loading: true,
                            error: None,
                        });
                        return vec![Effect::FetchOpenApiSpec { url: src_str }];
                    }
                    match crate::openapi::load_spec_file(&spec.source_path) {
                        Ok(reloaded) => {
                            let count = reloaded.endpoints.len();
                            let title = reloaded.title.clone();
                            self.loaded_openapi_spec = Some(reloaded.clone());
                            self.overlay = Some(Overlay::OpenApiExplorer {
                                spec: Box::new(reloaded),
                                query,
                                selected: 0,
                                detail_scroll: 0,
                            });
                            self.set_status(
                                format!("Reloaded OpenAPI spec '{title}' ({count} endpoint(s))"),
                                false,
                            );
                        }
                        Err(e) => {
                            self.overlay = Some(Overlay::OpenApiExplorer {
                                spec,
                                query,
                                selected,
                                detail_scroll,
                            });
                            self.set_status(format!("Failed reloading OpenAPI spec: {e}"), true);
                        }
                    }
                    return Vec::new();
                }

                if ctrl && matches!(ev.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    if let Some(&ep_idx) = matching_indices.get(selected)
                        && let Some(ep) = spec.endpoints.get(ep_idx)
                    {
                        let snippet = ep.to_http_snippet(false);
                        let label = format!("{} {} (.http)", ep.method, ep.path);
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec,
                            query,
                            selected,
                            detail_scroll,
                        });
                        return vec![Effect::CopyToClipboard {
                            label,
                            text: snippet,
                        }];
                    }
                    self.overlay = Some(Overlay::OpenApiExplorer {
                        spec,
                        query,
                        selected,
                        detail_scroll,
                    });
                    return Vec::new();
                }

                if ctrl && matches!(ev.code, KeyCode::Char('n') | KeyCode::Char('N')) {
                    if !matching_indices.is_empty() {
                        selected = (selected + 1).min(matching_indices.len() - 1);
                        detail_scroll = 0;
                    }
                    self.overlay = Some(Overlay::OpenApiExplorer {
                        spec,
                        query,
                        selected,
                        detail_scroll,
                    });
                    return Vec::new();
                }
                if ctrl && matches!(ev.code, KeyCode::Char('p') | KeyCode::Char('P')) {
                    selected = selected.saturating_sub(1);
                    detail_scroll = 0;
                    self.overlay = Some(Overlay::OpenApiExplorer {
                        spec,
                        query,
                        selected,
                        detail_scroll,
                    });
                    return Vec::new();
                }

                match ev.code {
                    KeyCode::Esc => Vec::new(),
                    KeyCode::Down => {
                        if !matching_indices.is_empty() {
                            selected = (selected + 1).min(matching_indices.len() - 1);
                            detail_scroll = 0;
                        }
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec,
                            query,
                            selected,
                            detail_scroll,
                        });
                        Vec::new()
                    }
                    KeyCode::Up => {
                        selected = selected.saturating_sub(1);
                        detail_scroll = 0;
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec,
                            query,
                            selected,
                            detail_scroll,
                        });
                        Vec::new()
                    }
                    KeyCode::PageDown => {
                        detail_scroll = detail_scroll.saturating_add(5);
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec,
                            query,
                            selected,
                            detail_scroll,
                        });
                        Vec::new()
                    }
                    KeyCode::PageUp => {
                        detail_scroll = detail_scroll.saturating_sub(5);
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec,
                            query,
                            selected,
                            detail_scroll,
                        });
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        if let Some(&ep_idx) = matching_indices.get(selected)
                            && let Some(ep) = spec.endpoints.get(ep_idx)
                        {
                            if self.workspace.is_none()
                                && let Err(e) = self.open_personal_workspace(DEFAULT_PERSONAL_SLUG)
                            {
                                self.set_status(
                                    format!("Failed to initialize Personal workspace: {e}"),
                                    true,
                                );
                                return Vec::new();
                            }
                            self.screen = Screen::Workspace;
                            self.focused_panel = Panel::Request;
                            let snippet = ep.to_http_snippet(false);
                            self.add_scratchpad_snippet(snippet);
                            self.set_status(
                                format!(
                                    "Generated [Scratchpad] request for {} {} (press r to execute)",
                                    ep.method, ep.path
                                ),
                                false,
                            );
                        }
                        Vec::new()
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        selected = 0;
                        detail_scroll = 0;
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec,
                            query,
                            selected,
                            detail_scroll,
                        });
                        Vec::new()
                    }
                    KeyCode::Char(c) if !ctrl => {
                        query.push(c);
                        selected = 0;
                        detail_scroll = 0;
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec,
                            query,
                            selected,
                            detail_scroll,
                        });
                        Vec::new()
                    }
                    _ => {
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec,
                            query,
                            selected,
                            detail_scroll,
                        });
                        Vec::new()
                    }
                }
            }
            Overlay::OpenApiImport {
                mut input,
                loading,
                mut error,
            } => {
                let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
                let alt = ev.modifiers.contains(KeyModifiers::ALT);
                if ev.code == KeyCode::Esc {
                    return Vec::new();
                }
                if loading {
                    self.overlay = Some(Overlay::OpenApiImport {
                        input,
                        loading: true,
                        error,
                    });
                    return Vec::new();
                }
                if ctrl && matches!(ev.code, KeyCode::Char('u') | KeyCode::Char('U')) {
                    input.clear();
                    self.overlay = Some(Overlay::OpenApiImport {
                        input,
                        loading: false,
                        error: None,
                    });
                    return Vec::new();
                }
                if ctrl && matches!(ev.code, KeyCode::Char('w') | KeyCode::Char('W')) {
                    while input.ends_with(char::is_whitespace) {
                        input.pop();
                    }
                    while let Some(c) = input.chars().last() {
                        if c.is_whitespace() || c == '/' {
                            break;
                        }
                        input.pop();
                    }
                    self.overlay = Some(Overlay::OpenApiImport {
                        input,
                        loading: false,
                        error: None,
                    });
                    return Vec::new();
                }
                match ev.code {
                    KeyCode::Backspace => {
                        input.pop();
                        self.overlay = Some(Overlay::OpenApiImport {
                            input,
                            loading: false,
                            error: None,
                        });
                        Vec::new()
                    }
                    KeyCode::Char(c) if !ctrl && !alt => {
                        input.push(c);
                        self.overlay = Some(Overlay::OpenApiImport {
                            input,
                            loading: false,
                            error: None,
                        });
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        let raw = input.trim();
                        let cleaned = raw
                            .strip_prefix('"')
                            .and_then(|s| s.strip_suffix('"'))
                            .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                            .unwrap_or(raw)
                            .trim();
                        if cleaned.is_empty() {
                            error = Some(
                                "Enter a local file path (e.g. ./openapi.yaml) or http(s):// URL"
                                    .to_string(),
                            );
                            self.overlay = Some(Overlay::OpenApiImport {
                                input,
                                loading: false,
                                error,
                            });
                            return Vec::new();
                        }
                        if crate::openapi::is_http_url(cleaned) {
                            let url = cleaned.to_string();
                            self.overlay = Some(Overlay::OpenApiImport {
                                input: url.clone(),
                                loading: true,
                                error: None,
                            });
                            return vec![Effect::FetchOpenApiSpec { url }];
                        }
                        let candidate = self.resolve_openapi_local_input(cleaned);
                        match crate::openapi::load_spec_file(&candidate) {
                            Ok(spec) => {
                                let count = spec.endpoints.len();
                                let title = spec.title.clone();
                                self.loaded_openapi_spec = Some(spec.clone());
                                self.active_openapi_source =
                                    crate::openapi::sanitize_openapi_source_for_session(
                                        &candidate.display().to_string(),
                                    );
                                self.overlay = Some(Overlay::OpenApiExplorer {
                                    spec: Box::new(spec),
                                    query: String::new(),
                                    selected: 0,
                                    detail_scroll: 0,
                                });
                                self.set_status(
                                    format!("Loaded OpenAPI spec '{title}' ({count} endpoint(s))"),
                                    false,
                                );
                                return vec![Effect::SaveSession];
                            }
                            Err(e) => {
                                self.overlay = Some(Overlay::OpenApiImport {
                                    input,
                                    loading: false,
                                    error: Some(e.to_string()),
                                });
                            }
                        }
                        Vec::new()
                    }
                    _ => {
                        self.overlay = Some(Overlay::OpenApiImport {
                            input,
                            loading: false,
                            error,
                        });
                        Vec::new()
                    }
                }
            }
            Overlay::AddProject {
                mut alias,
                mut path,
                mut name,
                mut env,
                mut focused_field,
                mut error,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Tab | KeyCode::Down => {
                    focused_field = (focused_field + 1) % 4;
                    self.overlay = Some(Overlay::AddProject {
                        alias,
                        path,
                        name,
                        env,
                        focused_field,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::BackTab | KeyCode::Up => {
                    focused_field = (focused_field + 3) % 4;
                    self.overlay = Some(Overlay::AddProject {
                        alias,
                        path,
                        name,
                        env,
                        focused_field,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    let clean_alias = alias.trim().to_string();
                    let clean_path = PathBuf::from(path.trim());
                    let opt_name = if name.trim().is_empty() {
                        None
                    } else {
                        Some(name.trim().to_string())
                    };
                    let opt_env = if env.trim().is_empty() {
                        None
                    } else {
                        Some(env.trim().to_string())
                    };
                    match self
                        .registry
                        .add(&clean_alias, &clean_path, opt_name, opt_env)
                    {
                        Ok(_) => {
                            if let Err(e) = self.registry.save(&self.ctx.paths) {
                                error = Some(e.to_string());
                                self.overlay = Some(Overlay::AddProject {
                                    alias,
                                    path,
                                    name,
                                    env,
                                    focused_field,
                                    error,
                                });
                            } else {
                                self.highlight_project(&clean_alias);
                                self.set_status(
                                    format!("Registered project '{clean_alias}'"),
                                    false,
                                );
                            }
                        }
                        Err(e) => {
                            error = Some(e.to_string());
                            self.overlay = Some(Overlay::AddProject {
                                alias,
                                path,
                                name,
                                env,
                                focused_field,
                                error,
                            });
                        }
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    let target = match focused_field {
                        0 => &mut alias,
                        1 => &mut path,
                        2 => &mut name,
                        _ => &mut env,
                    };
                    target.pop();
                    self.overlay = Some(Overlay::AddProject {
                        alias,
                        path,
                        name,
                        env,
                        focused_field,
                        error: None,
                    });
                    Vec::new()
                }
                KeyCode::Char(c) => {
                    let target = match focused_field {
                        0 => &mut alias,
                        1 => &mut path,
                        2 => &mut name,
                        _ => &mut env,
                    };
                    target.push(c);
                    self.overlay = Some(Overlay::AddProject {
                        alias,
                        path,
                        name,
                        env,
                        focused_field,
                        error: None,
                    });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::AddProject {
                        alias,
                        path,
                        name,
                        env,
                        focused_field,
                        error,
                    });
                    Vec::new()
                }
            },
            Overlay::FuzzyFinder {
                mut query,
                mut selected,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Down => {
                    let len = self.fuzzy_matches(&query).len();
                    if len > 0 {
                        selected = (selected + 1).min(len - 1);
                    }
                    self.overlay = Some(Overlay::FuzzyFinder { query, selected });
                    Vec::new()
                }
                KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                    self.overlay = Some(Overlay::FuzzyFinder { query, selected });
                    Vec::new()
                }
                KeyCode::Enter => {
                    let chosen = self
                        .fuzzy_matches(&query)
                        .get(selected)
                        .map(|r| r.identity.stable_id.clone());
                    if let Some(id) = chosen {
                        self.select_request_by_id(&id);
                        self.focused_panel = Panel::Request;
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    query.pop();
                    selected = 0;
                    self.overlay = Some(Overlay::FuzzyFinder { query, selected });
                    Vec::new()
                }
                KeyCode::Char('>') if query.is_empty() => {
                    self.open_command_palette();
                    Vec::new()
                }
                KeyCode::Char(c) => {
                    query.push(c);
                    selected = 0;
                    self.overlay = Some(Overlay::FuzzyFinder { query, selected });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::FuzzyFinder { query, selected });
                    Vec::new()
                }
            },
            Overlay::CommandPalette {
                mut query,
                mut selected,
                mut category_index,
                shortcuts_only,
                context,
            } => {
                let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
                let alt = ev.modifiers.contains(KeyModifiers::ALT);
                let cats = palette_categories(self, &context, shortcuts_only);
                let cat_filter = category_index
                    .checked_sub(1)
                    .and_then(|i| cats.get(i).copied());
                let current_items =
                    || resolve_palette_actions(self, &context, &query, cat_filter, shortcuts_only);

                match ev.code {
                    KeyCode::Esc => Vec::new(),
                    KeyCode::Down | KeyCode::Tab => {
                        let len = current_items().len();
                        if len > 0 {
                            selected = (selected + 1) % len;
                        }
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('n') | KeyCode::Char('j') if ctrl => {
                        let len = current_items().len();
                        if len > 0 {
                            selected = (selected + 1) % len;
                        }
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    KeyCode::Up | KeyCode::BackTab => {
                        let len = current_items().len();
                        if len > 0 {
                            selected = (selected + len - 1) % len;
                        }
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('p') | KeyCode::Char('k') if ctrl => {
                        let len = current_items().len();
                        if len > 0 {
                            selected = (selected + len - 1) % len;
                        }
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('g') if ctrl => {
                        let total_tabs = cats.len() + 1;
                        if total_tabs > 1 {
                            category_index = (category_index + 1) % total_tabs;
                            selected = 0;
                        }
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('u') if ctrl => {
                        query.clear();
                        selected = 0;
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    KeyCode::Char('w') if ctrl => {
                        while query.ends_with(char::is_whitespace) {
                            query.pop();
                        }
                        while query.chars().last().is_some_and(|c| !c.is_whitespace()) {
                            query.pop();
                        }
                        selected = 0;
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        let items = current_items();
                        if let Some(chosen) = items.get(selected) {
                            if chosen.available {
                                return self.execute_palette_action(chosen.spec, &context);
                            }
                            // Unavailable action: keep palette open & surface explicit reason
                            self.set_status(
                                format!(
                                    "{}: {}",
                                    chosen.spec.title,
                                    chosen
                                        .unavailable_reason
                                        .unwrap_or("unavailable in current context")
                                ),
                                true,
                            );
                            self.overlay = Some(Overlay::CommandPalette {
                                query,
                                selected,
                                category_index,
                                shortcuts_only,
                                context,
                            });
                            return Vec::new();
                        }
                        Vec::new()
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        selected = 0;
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    KeyCode::Char(c) if !ctrl && !alt => {
                        query.push(c);
                        selected = 0;
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                    _ => {
                        self.overlay = Some(Overlay::CommandPalette {
                            query,
                            selected,
                            category_index,
                            shortcuts_only,
                            context,
                        });
                        Vec::new()
                    }
                }
            }
            Overlay::FilterEditor {
                mut expression,
                mut save_name,
                mut editing_save_name,
                mut saved_selected,
                mut focus_saved_list,
                mut error,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Tab => {
                    if !focus_saved_list && !editing_save_name {
                        editing_save_name = true;
                    } else if editing_save_name {
                        editing_save_name = false;
                        focus_saved_list = !self.saved_filters.is_empty();
                    } else {
                        focus_saved_list = false;
                    }
                    self.overlay = Some(Overlay::FilterEditor {
                        expression,
                        save_name,
                        editing_save_name,
                        saved_selected,
                        focus_saved_list,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::Down if focus_saved_list => {
                    let len = self.saved_filters.len();
                    if len > 0 {
                        saved_selected = (saved_selected + 1).min(len - 1);
                    }
                    self.overlay = Some(Overlay::FilterEditor {
                        expression,
                        save_name,
                        editing_save_name,
                        saved_selected,
                        focus_saved_list,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::Up if focus_saved_list => {
                    saved_selected = saved_selected.saturating_sub(1);
                    self.overlay = Some(Overlay::FilterEditor {
                        expression,
                        save_name,
                        editing_save_name,
                        saved_selected,
                        focus_saved_list,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    if focus_saved_list && let Some(sf) = self.saved_filters.get(saved_selected) {
                        expression = sf.expression.clone();
                        focus_saved_list = false;
                    }
                    if !save_name.trim().is_empty() {
                        let proj_id = self.active_project.as_ref().map(|p| p.id.clone());
                        let scope = if proj_id.is_some() {
                            "project"
                        } else {
                            "global"
                        };
                        let saved = self.history.as_ref().is_some_and(|store_arc| {
                            store_arc
                                .lock()
                                .ok()
                                .and_then(|mut store| {
                                    store
                                        .save_filter(
                                            save_name.trim(),
                                            expression.trim(),
                                            "jq",
                                            scope,
                                            proj_id.as_deref(),
                                            self.selected_request_id.as_deref(),
                                        )
                                        .ok()
                                })
                                .is_some()
                        });
                        if saved {
                            self.reload_saved_filters();
                        }
                    }
                    if let (Some(exec_id), Some(bytes)) = (
                        self.current_inspected_exec_id().map(str::to_string),
                        self.current_inspected_bytes().map(|b| b.to_vec()),
                    ) {
                        self.overlay = Some(Overlay::FilterEditor {
                            expression: expression.clone(),
                            save_name,
                            editing_save_name: false,
                            saved_selected,
                            focus_saved_list: false,
                            error: Some("Running jq…".to_string()),
                        });
                        self.jq_request_seq = self.jq_request_seq.wrapping_add(1);
                        return vec![Effect::RunJqFilter {
                            seq: self.jq_request_seq,
                            execution_id: exec_id,
                            expression,
                            input: bytes,
                            debounce_ms: 0,
                        }];
                    }
                    error = Some("No response payload available".to_string());
                    self.overlay = Some(Overlay::FilterEditor {
                        expression,
                        save_name,
                        editing_save_name,
                        saved_selected,
                        focus_saved_list,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::Backspace => {
                    if editing_save_name {
                        save_name.pop();
                    } else if !focus_saved_list {
                        expression.pop();
                    }
                    self.overlay = Some(Overlay::FilterEditor {
                        expression,
                        save_name,
                        editing_save_name,
                        saved_selected,
                        focus_saved_list,
                        error: None,
                    });
                    Vec::new()
                }
                KeyCode::Char(c) if !focus_saved_list => {
                    if editing_save_name {
                        save_name.push(c);
                    } else {
                        expression.push(c);
                    }
                    self.overlay = Some(Overlay::FilterEditor {
                        expression,
                        save_name,
                        editing_save_name,
                        saved_selected,
                        focus_saved_list,
                        error: None,
                    });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::FilterEditor {
                        expression,
                        save_name,
                        editing_save_name,
                        saved_selected,
                        focus_saved_list,
                        error,
                    });
                    Vec::new()
                }
            },
            Overlay::OverrideEditor {
                target,
                mut key,
                mut value,
                mut editing_value,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Tab
                    if !matches!(
                        target,
                        OverrideEditTarget::Body
                            | OverrideEditTarget::LoadOption(_)
                            | OverrideEditTarget::Assertion { .. }
                            | OverrideEditTarget::Auth { .. }
                            | OverrideEditTarget::RequestName
                    ) =>
                {
                    editing_value = !editing_value;
                    self.overlay = Some(Overlay::OverrideEditor {
                        target,
                        key,
                        value,
                        editing_value,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    self.commit_override_edit(target, key, value);
                    Vec::new()
                }
                KeyCode::Backspace => {
                    if editing_value {
                        value.pop();
                    } else {
                        key.pop();
                    }
                    self.overlay = Some(Overlay::OverrideEditor {
                        target,
                        key,
                        value,
                        editing_value,
                    });
                    Vec::new()
                }
                KeyCode::Char(c) => {
                    if editing_value {
                        value.push(c);
                    } else {
                        key.push(c);
                    }
                    self.overlay = Some(Overlay::OverrideEditor {
                        target,
                        key,
                        value,
                        editing_value,
                    });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::OverrideEditor {
                        target,
                        key,
                        value,
                        editing_value,
                    });
                    Vec::new()
                }
            },
            Overlay::BodyEditor(mut editor) => {
                let outcome = editor.handle_key(ev);
                let (vh, vw) = self.body_editor_viewport_dims();
                editor.ensure_cursor_visible(vh, vw);
                match outcome {
                    BodyEditorOutcome::Continue => {
                        self.overlay = Some(Overlay::BodyEditor(editor));
                        Vec::new()
                    }
                    BodyEditorOutcome::Apply(new_body) => {
                        self.commit_override_edit(
                            OverrideEditTarget::Body,
                            "body".to_string(),
                            new_body,
                        );
                        self.set_status("Applied temporary body override (in-memory only)", false);
                        Vec::new()
                    }
                    BodyEditorOutcome::Cancel => {
                        self.set_status("Body edit cancelled", false);
                        Vec::new()
                    }
                    BodyEditorOutcome::OpenFilePicker => {
                        self.open_file_picker_with_target(FilePickerTarget::InsertIntoBodyEditor {
                            editor,
                        });
                        Vec::new()
                    }
                }
            }
            Overlay::FilePicker(mut picker) => match picker.handle_key(ev) {
                FilePickerOutcome::Continue => {
                    self.overlay = Some(Overlay::FilePicker(picker));
                    Vec::new()
                }
                FilePickerOutcome::Cancelled => Vec::new(),
                FilePickerOutcome::ReturnToEditor(editor) => {
                    self.overlay = Some(Overlay::BodyEditor(editor));
                    Vec::new()
                }
                FilePickerOutcome::Selected {
                    relative_path,
                    mime,
                    target,
                    ..
                } => {
                    self.apply_picked_file(relative_path, mime, target);
                    Vec::new()
                }
            },
            Overlay::NewRequest {
                mut curl_mode,
                mut method_idx,
                mut url,
                mut name,
                mut curl_input,
                mut focused_field,
                mut error,
            } => {
                let methods = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
                let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
                if ctrl && matches!(ev.code, KeyCode::Char('t') | KeyCode::Char('T')) {
                    curl_mode = !curl_mode;
                    focused_field = if curl_mode { 0 } else { 1 };
                    error = None;
                    self.overlay = Some(Overlay::NewRequest {
                        curl_mode,
                        method_idx,
                        url,
                        name,
                        curl_input,
                        focused_field,
                        error,
                    });
                    return Vec::new();
                }
                match ev.code {
                    KeyCode::Esc => Vec::new(),
                    KeyCode::Tab | KeyCode::Down => {
                        let max_fields = if curl_mode { 2 } else { 3 };
                        focused_field = (focused_field + 1) % max_fields;
                        self.overlay = Some(Overlay::NewRequest {
                            curl_mode,
                            method_idx,
                            url,
                            name,
                            curl_input,
                            focused_field,
                            error,
                        });
                        Vec::new()
                    }
                    KeyCode::BackTab | KeyCode::Up => {
                        let max_fields = if curl_mode { 2 } else { 3 };
                        focused_field = (focused_field + max_fields - 1) % max_fields;
                        self.overlay = Some(Overlay::NewRequest {
                            curl_mode,
                            method_idx,
                            url,
                            name,
                            curl_input,
                            focused_field,
                            error,
                        });
                        Vec::new()
                    }
                    KeyCode::Left if !curl_mode && focused_field == 0 => {
                        method_idx = (method_idx + methods.len() - 1) % methods.len();
                        self.overlay = Some(Overlay::NewRequest {
                            curl_mode,
                            method_idx,
                            url,
                            name,
                            curl_input,
                            focused_field,
                            error,
                        });
                        Vec::new()
                    }
                    KeyCode::Right if !curl_mode && focused_field == 0 => {
                        method_idx = (method_idx + 1) % methods.len();
                        self.overlay = Some(Overlay::NewRequest {
                            curl_mode,
                            method_idx,
                            url,
                            name,
                            curl_input,
                            focused_field,
                            error,
                        });
                        Vec::new()
                    }
                    KeyCode::Enter => {
                        if curl_mode {
                            match crate::curl_import::parse_curl_command(&curl_input) {
                                Ok(parsed) => {
                                    let title = if name.trim().is_empty() {
                                        format!("Scratchpad {} {}", parsed.method, parsed.url)
                                    } else {
                                        name.trim().to_string()
                                    };
                                    let snippet = parsed.to_http_snippet(Some(&title));
                                    self.add_scratchpad_snippet(snippet);
                                    Vec::new()
                                }
                                Err(e) => {
                                    error = Some(e);
                                    self.overlay = Some(Overlay::NewRequest {
                                        curl_mode,
                                        method_idx,
                                        url,
                                        name,
                                        curl_input,
                                        focused_field,
                                        error,
                                    });
                                    Vec::new()
                                }
                            }
                        } else {
                            let clean_url = url.trim();
                            if clean_url.is_empty()
                                || clean_url == "https://"
                                || clean_url == "http://"
                            {
                                error = Some(
                                    "Enter a request URL (e.g. https://api.example.com/items)"
                                        .to_string(),
                                );
                                self.overlay = Some(Overlay::NewRequest {
                                    curl_mode,
                                    method_idx,
                                    url,
                                    name,
                                    curl_input,
                                    focused_field,
                                    error,
                                });
                                return Vec::new();
                            }
                            let method = methods[method_idx % methods.len()];
                            let title = if name.trim().is_empty() {
                                format!("Scratchpad #{}", self.scratchpad_snippets.len() + 1)
                            } else {
                                name.trim().to_string()
                            };
                            let mut snippet = format!(
                                "### {title}\n{method} {clean_url}\nAccept: application/json"
                            );
                            if matches!(method, "POST" | "PUT" | "PATCH") {
                                snippet.push_str("\nContent-Type: application/json\n\n{\n  \n}");
                            }
                            self.add_scratchpad_snippet(snippet);
                            Vec::new()
                        }
                    }
                    KeyCode::Backspace => {
                        if curl_mode {
                            if focused_field == 0 {
                                curl_input.pop();
                            } else {
                                name.pop();
                            }
                        } else if focused_field == 1 {
                            url.pop();
                        } else if focused_field == 2 {
                            name.pop();
                        }
                        self.overlay = Some(Overlay::NewRequest {
                            curl_mode,
                            method_idx,
                            url,
                            name,
                            curl_input,
                            focused_field,
                            error: None,
                        });
                        Vec::new()
                    }
                    KeyCode::Char(c) if !ctrl => {
                        if curl_mode {
                            if focused_field == 0 {
                                curl_input.push(c);
                            } else {
                                name.push(c);
                            }
                        } else if focused_field == 0 && c == ' ' {
                            method_idx = (method_idx + 1) % methods.len();
                        } else if focused_field == 1 {
                            url.push(c);
                        } else if focused_field == 2 {
                            name.push(c);
                        }
                        self.overlay = Some(Overlay::NewRequest {
                            curl_mode,
                            method_idx,
                            url,
                            name,
                            curl_input,
                            focused_field,
                            error: None,
                        });
                        Vec::new()
                    }
                    _ => {
                        self.overlay = Some(Overlay::NewRequest {
                            curl_mode,
                            method_idx,
                            url,
                            name,
                            curl_input,
                            focused_field,
                            error,
                        });
                        Vec::new()
                    }
                }
            }
            Overlay::ExportResponse {
                mut path,
                mut error,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Enter => {
                    let target = expand_tilde(path.trim());
                    if self.is_showing_load_response()
                        && let Some(json) = self.current_load_report_json()
                    {
                        match export_bytes_to_file(&target, json.as_bytes()) {
                            Ok(()) => {
                                self.set_status(
                                    format!("Exported load report to {}", target.display()),
                                    false,
                                );
                            }
                            Err(e) => {
                                error = Some(e.to_string());
                                self.overlay = Some(Overlay::ExportResponse { path, error });
                            }
                        }
                    } else if let Some(bytes) = self.current_inspected_bytes() {
                        match export_bytes_to_file(&target, bytes) {
                            Ok(()) => {
                                self.set_status(
                                    format!(
                                        "Exported {} bytes to {}",
                                        bytes.len(),
                                        target.display()
                                    ),
                                    false,
                                );
                            }
                            Err(e) => {
                                error = Some(e.to_string());
                                self.overlay = Some(Overlay::ExportResponse { path, error });
                            }
                        }
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    path.pop();
                    self.overlay = Some(Overlay::ExportResponse { path, error: None });
                    Vec::new()
                }
                KeyCode::Char(c) => {
                    path.push(c);
                    self.overlay = Some(Overlay::ExportResponse { path, error: None });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::ExportResponse { path, error });
                    Vec::new()
                }
            },
            Overlay::DiffViewer { diff, mut scroll } => match ev.code {
                KeyCode::Esc | KeyCode::Char('q') => Vec::new(),
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = (scroll + 1).min(diff.lines.len().saturating_sub(1));
                    self.overlay = Some(Overlay::DiffViewer { diff, scroll });
                    Vec::new()
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.overlay = Some(Overlay::DiffViewer { diff, scroll });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::DiffViewer { diff, scroll });
                    Vec::new()
                }
            },
            Overlay::Help { mut scroll } => match ev.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => Vec::new(),
                KeyCode::Down | KeyCode::Char('j') => {
                    scroll = scroll.saturating_add(1);
                    self.overlay = Some(Overlay::Help { scroll });
                    Vec::new()
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    scroll = scroll.saturating_sub(1);
                    self.overlay = Some(Overlay::Help { scroll });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::Help { scroll });
                    Vec::new()
                }
            },
            Overlay::MethodPicker { mut selected } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    selected = (selected + 1) % COMPOSER_METHODS.len();
                    self.overlay = Some(Overlay::MethodPicker { selected });
                    Vec::new()
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                    selected = (selected + COMPOSER_METHODS.len() - 1) % COMPOSER_METHODS.len();
                    self.overlay = Some(Overlay::MethodPicker { selected });
                    Vec::new()
                }
                KeyCode::Enter => {
                    if let Some(&method) = COMPOSER_METHODS.get(selected) {
                        self.set_selected_method(method);
                    }
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::MethodPicker { selected });
                    Vec::new()
                }
            },
            Overlay::SaveRequestAs {
                mut name,
                mut file_name,
                mut save_to_personal,
                mut focused_field,
                mut error,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Tab | KeyCode::Down => {
                    focused_field = (focused_field + 1) % 3;
                    self.overlay = Some(Overlay::SaveRequestAs {
                        name,
                        file_name,
                        save_to_personal,
                        focused_field,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::BackTab | KeyCode::Up => {
                    focused_field = (focused_field + 2) % 3;
                    self.overlay = Some(Overlay::SaveRequestAs {
                        name,
                        file_name,
                        save_to_personal,
                        focused_field,
                        error,
                    });
                    Vec::new()
                }
                KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if focused_field == 2 => {
                    save_to_personal = !save_to_personal;
                    self.overlay = Some(Overlay::SaveRequestAs {
                        name,
                        file_name,
                        save_to_personal,
                        focused_field,
                        error: None,
                    });
                    Vec::new()
                }
                KeyCode::Enter => {
                    match self.save_request_to_collection_file(&name, &file_name, save_to_personal)
                    {
                        Ok(effects) => effects,
                        Err(err) => {
                            error = Some(err);
                            self.overlay = Some(Overlay::SaveRequestAs {
                                name,
                                file_name,
                                save_to_personal,
                                focused_field,
                                error,
                            });
                            Vec::new()
                        }
                    }
                }
                KeyCode::Backspace => {
                    if focused_field == 0 {
                        name.pop();
                    } else if focused_field == 1 {
                        file_name.pop();
                    }
                    self.overlay = Some(Overlay::SaveRequestAs {
                        name,
                        file_name,
                        save_to_personal,
                        focused_field,
                        error: None,
                    });
                    Vec::new()
                }
                KeyCode::Char(c) if !ev.modifiers.contains(KeyModifiers::CONTROL) => {
                    if focused_field == 0 {
                        name.push(c);
                    } else if focused_field == 1 {
                        file_name.push(c);
                    }
                    self.overlay = Some(Overlay::SaveRequestAs {
                        name,
                        file_name,
                        save_to_personal,
                        focused_field,
                        error: None,
                    });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::SaveRequestAs {
                        name,
                        file_name,
                        save_to_personal,
                        focused_field,
                        error,
                    });
                    Vec::new()
                }
            },
            Overlay::SaveConflict {
                file_path,
                request_id,
                reason,
                disk_excerpt,
                local_excerpt,
                mut selected_choice,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Left | KeyCode::BackTab | KeyCode::Char('h') => {
                    selected_choice = (selected_choice + 2) % 3;
                    self.overlay = Some(Overlay::SaveConflict {
                        file_path,
                        request_id,
                        reason,
                        disk_excerpt,
                        local_excerpt,
                        selected_choice,
                    });
                    Vec::new()
                }
                KeyCode::Right | KeyCode::Tab | KeyCode::Char('l') => {
                    selected_choice = (selected_choice + 1) % 3;
                    self.overlay = Some(Overlay::SaveConflict {
                        file_path,
                        request_id,
                        reason,
                        disk_excerpt,
                        local_excerpt,
                        selected_choice,
                    });
                    Vec::new()
                }
                KeyCode::Enter => self.resolve_save_conflict(&request_id, selected_choice),
                _ => {
                    self.overlay = Some(Overlay::SaveConflict {
                        file_path,
                        request_id,
                        reason,
                        disk_excerpt,
                        local_excerpt,
                        selected_choice,
                    });
                    Vec::new()
                }
            },
            Overlay::ConfirmCloseTab {
                tab_index,
                request_title,
                mut selected_choice,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Left | KeyCode::BackTab | KeyCode::Char('h') => {
                    selected_choice = (selected_choice + 2) % 3;
                    self.overlay = Some(Overlay::ConfirmCloseTab {
                        tab_index,
                        request_title,
                        selected_choice,
                    });
                    Vec::new()
                }
                KeyCode::Right | KeyCode::Tab | KeyCode::Char('l') => {
                    selected_choice = (selected_choice + 1) % 3;
                    self.overlay = Some(Overlay::ConfirmCloseTab {
                        tab_index,
                        request_title,
                        selected_choice,
                    });
                    Vec::new()
                }
                KeyCode::Enter => match selected_choice {
                    0 => Vec::new(),
                    1 => {
                        let effects = self.initiate_save_request();
                        if self.overlay.is_none() {
                            self.close_tab_at(tab_index, false);
                        }
                        effects
                    }
                    2 => {
                        self.close_tab_at(tab_index, true);
                        vec![Effect::SaveSession]
                    }
                    _ => Vec::new(),
                },
                _ => {
                    self.overlay = Some(Overlay::ConfirmCloseTab {
                        tab_index,
                        request_title,
                        selected_choice,
                    });
                    Vec::new()
                }
            },
            Overlay::CreatePersonalWorkspace {
                name,
                error,
                then_open,
            } => self.handle_create_workspace_key(ev, name, error, then_open),
            Overlay::ConfirmSwitchWorkspace {
                target,
                draft_count,
                choices,
                selected,
            } => self.handle_confirm_switch_key(ev, target, draft_count, choices, selected),
            Overlay::ConfirmDeleteWorkspace {
                slug,
                name,
                saved_requests,
                draft_count,
                confirm_focused,
            } => self.handle_confirm_delete_key(
                ev,
                slug,
                name,
                saved_requests,
                draft_count,
                confirm_focused,
            ),
            Overlay::RenameWorkspace {
                target,
                name,
                error,
            } => self.handle_rename_workspace_key(ev, target, name, error),
        }
    }

    /// Apply a temporary in-memory load option override (`requests`, `concurrency`,
    /// `duration`, `timeout`) for the selected request. Empty input clears the override.
    fn commit_load_option_edit(&mut self, field: LoadOptionField, value: String) {
        let Some(req_id) = self.selected_request_id.clone() else {
            return;
        };
        let raw = value.trim();
        let mut ov = self
            .load_overrides
            .get(&req_id)
            .cloned()
            .unwrap_or_default();
        if raw.is_empty() {
            match field {
                LoadOptionField::Requests => ov.requests = None,
                LoadOptionField::Concurrency => ov.concurrency = None,
                LoadOptionField::Duration => ov.duration_ms = None,
                LoadOptionField::Timeout => ov.timeout_ms = None,
            }
        } else {
            let parsed: Result<(), String> = match field {
                LoadOptionField::Requests => raw
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .map(|n| ov.requests = Some(n))
                    .ok_or_else(|| format!("Invalid iterations '{raw}' (positive integer)")),
                LoadOptionField::Concurrency => raw
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .map(|n| ov.concurrency = Some(n))
                    .ok_or_else(|| format!("Invalid concurrency '{raw}' (positive integer)")),
                LoadOptionField::Duration => parse_load_duration_ms(raw, 1000.0)
                    .map(|ms| ov.duration_ms = Some(ms))
                    .ok_or_else(|| format!("Invalid duration '{raw}' (e.g. 10s, 1m, 500ms)")),
                LoadOptionField::Timeout => parse_load_duration_ms(raw, 1.0)
                    .map(|ms| ov.timeout_ms = Some(ms))
                    .ok_or_else(|| format!("Invalid timeout '{raw}' (e.g. 5s, 2000ms)")),
            };
            if let Err(msg) = parsed {
                self.set_status(msg, true);
                return;
            }
        }
        if ov.is_empty() {
            self.load_overrides.remove(&req_id);
        } else {
            self.load_overrides.insert(req_id, ov);
        }
        self.set_status(
            format!(
                "Set temporary load override for {} (in-memory only)",
                field.label()
            ),
            false,
        );
    }

    fn commit_override_edit(&mut self, target: OverrideEditTarget, key: String, value: String) {
        let Some(proj) = self.active_project.clone() else {
            return;
        };

        if let OverrideEditTarget::LoadOption(field) = target {
            self.commit_load_option_edit(field, value);
            return;
        }

        if let OverrideEditTarget::SessionVar { original_key } = target {
            let clean_key = key.trim().to_string();
            if !clean_key.is_empty() {
                if let Some(orig) = original_key
                    && orig != clean_key
                {
                    self.session_var_overrides
                        .remove(&proj.id, &self.active_env, &orig);
                }
                self.session_var_overrides.set(
                    &proj.id,
                    &self.active_env,
                    clean_key.clone(),
                    value,
                );
                self.pre_send_error = None;
                self.refresh_environment_inspection();
                self.set_status(
                    format!("Updated session variable '{clean_key}' (in-memory only)"),
                    false,
                );
            }
            return;
        }

        if let OverrideEditTarget::Auth { scheme } = target {
            self.apply_auth_override(scheme, value);
            self.persist_active_drafts_if_scratchpad();
            return;
        }

        let Some((_, req)) = self.selected_request() else {
            return;
        };
        let current_url = self
            .effective_selected_block()
            .map(|b| b.url)
            .unwrap_or_else(|| req.block.url.clone());
        let existing_assertions = self.display_assertions();

        let Some(ov) = self.get_or_create_selected_override_mut() else {
            return;
        };

        match target {
            OverrideEditTarget::QueryParam { index } => {
                let clean_key = key.trim().to_string();
                if clean_key.is_empty() {
                    return;
                }
                let mut params = ov
                    .query_params
                    .clone()
                    .unwrap_or_else(|| parse_url_query_params(&current_url).1);
                if let Some(idx) = index
                    && let Some(row) = params.get_mut(idx)
                {
                    row.key = clean_key;
                    row.value = value;
                    row.has_equals = true;
                    row.modified = true;
                } else {
                    params.push(QueryParamRow {
                        key: clean_key,
                        value,
                        has_equals: true,
                        enabled: true,
                        modified: true,
                    });
                }
                ov.query_params = Some(params);
                self.set_status("Updated query parameter (unsaved — Ctrl+S to save)", false);
            }
            OverrideEditTarget::Header { original_name } => {
                let clean_key = key.trim().to_string();
                if clean_key.is_empty() {
                    return;
                }
                if let Some(orig) = original_name {
                    ov.header_overrides
                        .insert(orig.to_ascii_lowercase(), Some(value));
                } else {
                    ov.added_headers.push((clean_key, value));
                }
                self.set_status("Updated header (unsaved — Ctrl+S to save)", false);
            }
            OverrideEditTarget::Body => {
                ov.body_override = Some(value);
                self.set_status("Updated request body (unsaved — Ctrl+S to save)", false);
            }
            OverrideEditTarget::Assertion { index } => {
                let clean = value.trim().to_string();
                if clean.is_empty() {
                    return;
                }
                let mut list = ov
                    .assertions_override
                    .clone()
                    .unwrap_or(existing_assertions);
                if let Some(idx) = index
                    && let Some(slot) = list.get_mut(idx)
                {
                    *slot = clean;
                } else {
                    list.push(clean);
                }
                ov.assertions_override = Some(list);
                self.set_status("Updated # @assert check (unsaved — Ctrl+S to save)", false);
            }
            OverrideEditTarget::RequestName => {
                let clean = value.trim().to_string();
                if !clean.is_empty() {
                    ov.name_override = Some(clean);
                    self.set_status("Renamed request (unsaved — Ctrl+S to save)", false);
                }
            }
            OverrideEditTarget::SessionVar { .. }
            | OverrideEditTarget::LoadOption(_)
            | OverrideEditTarget::Auth { .. } => {}
        }
        self.pre_send_error = None;
        self.persist_active_drafts_if_scratchpad();
    }

    fn open_in_tui_body_editor(&mut self) {
        self.open_in_tui_body_editor_at_line(0);
    }

    fn open_in_tui_body_editor_at_line(&mut self, line_index: usize) {
        let Some(eff) = self.effective_selected_block() else {
            self.set_status("Select a request before editing its temporary body", true);
            return;
        };
        let initial = if eff.body.trim().is_empty()
            && let Some(bf) = &eff.body_file
        {
            if bf.raw {
                format!("<@ {}", bf.path)
            } else {
                format!("< {}", bf.path)
            }
        } else {
            eff.body.clone()
        };
        let mut editor = BodyEditorState::new(&initial, eff.header("content-type"));
        editor.cursor_row = line_index.min(editor.lines.len().saturating_sub(1));
        editor.cursor_col = editor.line_char_len(editor.cursor_row);
        let (vh, vw) = self.body_editor_viewport_dims();
        editor.ensure_cursor_visible(vh, vw);
        self.overlay = Some(Overlay::BodyEditor(Box::new(editor)));
    }

    fn body_editor_viewport_dims(&self) -> (usize, usize) {
        if let Some(layout) = self.last_layout {
            let total_w = layout.header.width as usize;
            let total_h = (layout.status_bar.y + layout.status_bar.height) as usize;
            let modal_w = (total_w * 88 / 100).saturating_sub(10).max(20);
            let modal_h = (total_h * 82 / 100).saturating_sub(5).max(8);
            (modal_h, modal_w)
        } else {
            (20, 72)
        }
    }

    fn open_upload_file_picker_for_context(&mut self, force_add_multipart: bool) {
        let Some(eff) = self.effective_selected_block() else {
            self.set_status("Select a request before attaching a file", true);
            return;
        };
        if is_simplified_multipart_block(&eff) {
            let fields = parse_simplified_multipart_fields(&eff.body);
            if !force_add_multipart {
                let idx = self.req_row_selected.min(fields.len().saturating_sub(1));
                if let Some(row) = fields.get(idx)
                    && matches!(row.kind, MultipartFieldKind::File { .. })
                {
                    self.open_file_picker_with_target(FilePickerTarget::ReplaceMultipartField {
                        field_index: idx,
                    });
                    return;
                }
            }
            let next_num = fields
                .iter()
                .filter(|f| matches!(f.kind, MultipartFieldKind::File { .. }))
                .count()
                + 1;
            let field_name = if next_num == 1 {
                "file".to_string()
            } else {
                format!("file{next_num}")
            };
            self.open_file_picker_with_target(FilePickerTarget::AddMultipartFileField {
                field_name,
            });
            return;
        }

        let raw = detect_standalone_body_include(&eff)
            .map(|(r, _)| r)
            .unwrap_or(false);
        self.open_file_picker_with_target(FilePickerTarget::SetBodyInclude { raw });
    }

    fn open_file_picker_with_target(&mut self, target: FilePickerTarget) {
        let base_dir = self
            .selected_request()
            .and_then(|(doc, _)| doc.abs_path.parent().map(Path::to_path_buf))
            .or_else(|| self.active_project.as_ref().map(|p| p.root_path.clone()))
            .unwrap_or_else(|| PathBuf::from("."));
        let ws_root = self
            .active_project
            .as_ref()
            .map(|p| p.root_path.clone())
            .unwrap_or_else(|| base_dir.clone());
        let picker = FilePickerState::new(base_dir, ws_root, target);
        self.overlay = Some(Overlay::FilePicker(Box::new(picker)));
    }

    fn apply_picked_file(
        &mut self,
        relative_path: String,
        mime: &'static str,
        target: FilePickerTarget,
    ) {
        match target {
            FilePickerTarget::InsertIntoBodyEditor { mut editor } => {
                let snippet =
                    format_editor_file_insertion(editor.syntax, &relative_path, mime, "file");
                editor.insert_text(&snippet);
                editor.status = Some((format!("Inserted {relative_path} ({mime})"), false));
                let (vh, vw) = self.body_editor_viewport_dims();
                editor.ensure_cursor_visible(vh, vw);
                self.overlay = Some(Overlay::BodyEditor(editor));
            }
            FilePickerTarget::ReplaceMultipartField { field_index } => {
                let Some(eff) = self.effective_selected_block() else {
                    return;
                };
                let updated =
                    replace_multipart_field_file(&eff.body, field_index, &relative_path, mime);
                self.commit_override_edit(OverrideEditTarget::Body, "body".to_string(), updated);
                self.set_status(
                    format!("Attached upload file {relative_path} ({mime}) [temporary]"),
                    false,
                );
            }
            FilePickerTarget::AddMultipartFileField { field_name } => {
                let Some(eff) = self.effective_selected_block() else {
                    return;
                };
                let updated =
                    append_multipart_file_field(&eff.body, &field_name, &relative_path, mime);
                self.commit_override_edit(OverrideEditTarget::Body, "body".to_string(), updated);
                // Ensure Content-Type: multipart/form-data temporary header override if missing
                if !eff
                    .header("content-type")
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("multipart/form-data"))
                    && let (Some(proj), Some((_, req))) =
                        (self.active_project.clone(), self.selected_request())
                {
                    let req_id = req.identity.stable_id.clone();
                    let fp = req.identity.semantic_fingerprint.clone();
                    let ov =
                        self.overrides
                            .get_or_create_mut(&proj.id, &self.active_env, &req_id, &fp);
                    ov.header_overrides.insert(
                        "content-type".to_string(),
                        Some("multipart/form-data".to_string()),
                    );
                }
                self.set_status(
                    format!(
                        "Added multipart file '{field_name}' -> {relative_path} ({mime}) [temporary]"
                    ),
                    false,
                );
            }
            FilePickerTarget::SetBodyInclude { raw } => {
                let use_raw = raw
                    || mime.starts_with("image/")
                    || mime.starts_with("audio/")
                    || mime.starts_with("video/")
                    || matches!(
                        mime,
                        "application/pdf"
                            | "application/octet-stream"
                            | "application/zip"
                            | "application/gzip"
                            | "application/x-tar"
                            | "application/wasm"
                    );
                let body_str = if use_raw {
                    format!("<@ {relative_path}")
                } else {
                    format!("< {relative_path}")
                };
                self.commit_override_edit(OverrideEditTarget::Body, "body".to_string(), body_str);
                self.set_status(
                    format!(
                        "Attached body include {} {relative_path} ({mime}) [temporary]",
                        if use_raw { "<@" } else { "<" }
                    ),
                    false,
                );
            }
        }
    }

    pub fn add_scratchpad_snippet(&mut self, snippet: String) {
        self.scratchpad_snippets.push(snippet);
        let transport = self.effective_config.transport.value;
        if let Some(ws) = &mut self.workspace {
            ws.upsert_virtual_scratchpad(&self.scratchpad_snippets, transport);
            let newest_id = ws
                .directories
                .iter()
                .find(|d| d.rel_path == "[Scratchpad]")
                .and_then(|d| d.documents.first())
                .and_then(|doc| doc.requests.last())
                .map(|r| r.identity.stable_id.clone());
            self.collapsed_nodes.remove("dir:[Scratchpad]");
            self.collapsed_nodes.remove("doc:[Scratchpad]");
            self.rebuild_tree_rows();
            if let Some(id) = newest_id {
                self.select_request_by_id(&id);
                if let Some(idx) = self.tree_rows.iter().position(
                    |row| matches!(row, TreeRow::Request { stable_id, .. } if stable_id == &id),
                ) {
                    self.tree_selected = idx;
                }
            }
            self.focused_panel = Panel::Request;
            self.persist_active_drafts();
            self.set_status(
                "Created temporary [Scratchpad] draft (auto-restored on reopen · Ctrl+S to save)",
                false,
            );
        }
    }

    fn delete_selected_scratchpad_request(&mut self) -> bool {
        let Some(TreeRow::Request { stable_id, .. }) = self.tree_rows.get(self.tree_selected)
        else {
            return false;
        };
        let target_idx = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.directories.iter().find(|d| d.rel_path == "[Scratchpad]"))
            .and_then(|d| d.documents.first())
            .and_then(|doc| {
                doc.requests
                    .iter()
                    .position(|r| r.identity.stable_id == *stable_id)
            });
        let Some(idx) = target_idx else {
            return false;
        };
        if idx < self.scratchpad_snippets.len() {
            self.scratchpad_snippets.remove(idx);
            let transport = self.effective_config.transport.value;
            if let Some(ws) = &mut self.workspace {
                ws.upsert_virtual_scratchpad(&self.scratchpad_snippets, transport);
            }
            self.rebuild_tree_rows();
            if self.tree_selected >= self.tree_rows.len() {
                self.tree_selected = self.tree_rows.len().saturating_sub(1);
            }
            if let Some(first) = self.first_request_id() {
                self.select_request_by_id(&first);
            } else {
                self.selected_request_id = None;
            }
            self.persist_active_drafts();
            self.set_status("Removed temporary scratchpad draft", false);
            return true;
        }
        false
    }

    /// Apply an externally detected filesystem change without ever sending HTTP requests.
    pub fn apply_external_auto_reload(&mut self, new_fingerprint: u64) -> Vec<Effect> {
        if self.last_workspace_fingerprint == Some(new_fingerprint) {
            return Vec::new();
        }
        self.last_workspace_fingerprint = Some(new_fingerprint);
        if self.async_workspace_indexing {
            let effects = self.start_async_workspace_refresh();
            self.set_status(
                "Auto-reloading workspace (external change detected)…",
                false,
            );
            effects
        } else {
            self.refresh_workspace_from_disk();
            self.set_status("Workspace auto-reloaded (external change detected)", false);
            Vec::new()
        }
    }

    fn open_confirm_load_test(&mut self) {
        let Some((doc, req)) = self.selected_request().map(|(d, r)| (d.clone(), r.clone())) else {
            self.set_status(
                "Select a request or load scenario before running a load test",
                true,
            );
            return;
        };
        if req.block.protocol == Protocol::Grpc {
            self.set_status("Load testing is not supported for gRPC requests.", true);
            return;
        }
        let request_dir = doc
            .abs_path
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let session_vars = self.active_project.as_ref().and_then(|p| {
            self.session_var_overrides
                .get_scope(&p.id, &self.active_env)
        });
        let workspace_root = self
            .active_project
            .as_ref()
            .map_or(&request_dir, |p| &p.root_path);
        let inspected = match resolve_env_with_provenance(
            workspace_root,
            &request_dir,
            &self.active_env,
            self.project_config.as_ref(),
            Some(&self.global_envs),
            Some(&self.ctx.paths.environments_file()),
            None,
            session_vars,
            None,
        ) {
            Ok(i) => i,
            Err(e) => {
                self.set_status(format!("Cannot load environment for load test: {e}"), true);
                return;
            }
        };

        let target_block = if req.block.is_plan {
            req.block.clone()
        } else {
            apply_overrides_to_block(&req.block, self.selected_override())
        };
        let target_idx = if req.block.is_plan {
            None
        } else {
            Some(req.block_index)
        };
        let mut parsed_doc = doc.parsed.clone();
        if let Some(idx) = target_idx
            && let Some(slot) = parsed_doc.blocks.get_mut(idx)
        {
            *slot = target_block.clone();
        }

        let prepared = match prepare_load_test(
            &doc.abs_path,
            parsed_doc,
            inspected.to_core_env(),
            &target_block,
            target_idx,
            &self.selected_load_override(),
            self.effective_config.transport.value,
            BTreeMap::new(),
        ) {
            Ok(p) => p,
            Err(e) => {
                self.set_status(format!("Cannot prepare load test: {e}"), true);
                return;
            }
        };

        self.overlay = Some(Overlay::ConfirmLoadTest {
            request_id: req.identity.stable_id.clone(),
            title: prepared.target.title().to_string(),
            plan_summary: prepared.options.plan_summary(),
            data_summary: prepared.data_feeder.as_ref().map(|d| d.summary()),
            environment: self.active_env.clone(),
            execute_focused: false, // conservative default: Cancel!
            prepared: Box::new(prepared),
        });
    }

    fn start_load_test_run(
        &mut self,
        request_id: String,
        prepared: PreparedLoadTest,
    ) -> Vec<Effect> {
        if let Some(prev) = self.active_load_cancel.take() {
            prev.cancel();
        }
        self.load_run_id = self.load_run_id.wrapping_add(1);
        let run_id = self.load_run_id;
        let (cancel, _cancel_rx) = CancelHandle::new();
        self.active_load_cancel = Some(cancel.clone());
        self.active_load_request_id = Some(request_id.clone());
        let initial = LoadProgressUpdate {
            state: LoadRunState::Running,
            title: prepared.target.title().to_string(),
            plan: prepared.options.plan_summary(),
            data_summary: prepared.data_feeder.as_ref().map(|d| d.summary()),
            completed_iterations: 0,
            target_iterations: prepared.options.requests,
            duration_ms: prepared.options.duration_ms,
            report: LoadReport::default(),
        };
        self.load_runs.insert(
            request_id.clone(),
            LoadRunRecord {
                run_id,
                latest: initial,
                last_prepared: prepared.clone(),
            },
        );
        // Embed the live benchmark into the Response panel (no covering modal).
        if self.selected_request_id.as_deref() == Some(request_id.as_str()) {
            self.inspected_response = Some(InspectedResponse::LoadBenchmark(request_id));
            self.load_response_tab = LoadResponseTab::Summary;
            self.load_resp_scroll = 0;
            self.focused_panel = Panel::Response;
        }
        self.set_status("Load benchmark started (c cancel)", false);
        vec![Effect::StartLoadTest {
            run_id,
            prepared: Box::new(prepared),
            cancel,
        }]
    }

    pub fn apply_load_progress(&mut self, run_id: u64, update: LoadProgressUpdate) {
        let Some(req_id) = self
            .load_runs
            .iter()
            .find(|(_, rec)| rec.run_id == run_id)
            .map(|(id, _)| id.clone())
        else {
            return;
        };
        let finished = update.state != LoadRunState::Running;
        if finished && run_id == self.load_run_id {
            self.active_load_cancel = None;
            self.active_load_request_id = None;
            let msg = match update.state {
                LoadRunState::Cancelled => "Load benchmark cancelled".to_string(),
                _ if update.report.failed == 0 => format!(
                    "Load benchmark done · {} OK · {:.1} req/s",
                    update.report.total, update.report.rps
                ),
                _ => format!(
                    "Load benchmark done · {} failed of {}",
                    update.report.failed, update.report.total
                ),
            };
            self.set_status(msg, update.report.failed > 0);
        }
        if let Some(rec) = self.load_runs.get_mut(&req_id) {
            rec.latest = update;
        }
    }

    /// Serialize the currently inspected load benchmark as pretty JSON (for `x` export).
    pub fn current_load_report_json(&self) -> Option<String> {
        self.current_load_run()
            .and_then(|rec| serde_json::to_string_pretty(&rec.latest).ok())
    }

    pub fn is_openapi_loading(&self) -> bool {
        matches!(
            self.overlay,
            Some(Overlay::OpenApiImport { loading: true, .. })
        )
    }

    pub fn open_openapi_import_modal(&mut self, initial: Option<String>) {
        self.overlay = Some(Overlay::OpenApiImport {
            input: initial.unwrap_or_default(),
            loading: false,
            error: None,
        });
    }

    fn resolve_openapi_local_input(&self, cleaned: &str) -> PathBuf {
        let expanded = expand_tilde(cleaned);
        if expanded.is_absolute() {
            return expanded;
        }
        if let Some(proj) = &self.active_project {
            let ws_rel = proj.root_path.join(&expanded);
            if ws_rel.is_file() {
                return ws_rel;
            }
        }
        expanded
    }

    pub fn apply_openapi_fetch_result(
        &mut self,
        url: String,
        result: Result<crate::openapi::OpenApiSpec, String>,
    ) {
        let awaiting = matches!(
            self.overlay,
            Some(Overlay::OpenApiImport { loading: true, .. })
        );
        match result {
            Ok(spec) => {
                let count = spec.endpoints.len();
                let title = spec.title.clone();
                self.loaded_openapi_spec = Some(spec.clone());
                self.active_openapi_source =
                    crate::openapi::sanitize_openapi_source_for_session(&url);
                self.save_session_now();
                if awaiting {
                    self.overlay = Some(Overlay::OpenApiExplorer {
                        spec: Box::new(spec),
                        query: String::new(),
                        selected: 0,
                        detail_scroll: 0,
                    });
                    self.set_status(
                        format!("Loaded OpenAPI spec '{title}' ({count} endpoint(s))"),
                        false,
                    );
                } else {
                    self.set_status(
                        format!(
                            "Fetched OpenAPI spec '{title}' ({count} endpoint(s)) — press O to browse"
                        ),
                        false,
                    );
                }
            }
            Err(err_msg) => {
                if awaiting {
                    self.overlay = Some(Overlay::OpenApiImport {
                        input: url,
                        loading: false,
                        error: Some(err_msg),
                    });
                } else {
                    self.set_status(format!("OpenAPI fetch failed: {err_msg}"), true);
                }
            }
        }
    }

    pub(crate) fn open_openapi_explorer(&mut self) -> Vec<Effect> {
        let doc_directive = self.selected_request().and_then(|(doc, req)| {
            req.block
                .metadata
                .get("openapi")
                .or_else(|| {
                    doc.parsed
                        .shared_block()
                        .and_then(|s| s.metadata.get("openapi"))
                })
                .and_then(|v| v.last())
                .map(|e| {
                    (
                        e.value.clone(),
                        doc.abs_path.parent().map(Path::to_path_buf),
                    )
                })
        });
        let (explicit_path, doc_dir) = match doc_directive {
            Some((p, d)) => (Some(p), d),
            None => (
                self.project_config
                    .as_ref()
                    .and_then(|pc| pc.openapi.spec.clone()),
                None,
            ),
        };

        // Support `[openapi] spec = "https://..."` or `# @openapi https://...` directly
        if let Some(ref raw_explicit) = explicit_path
            && crate::openapi::is_http_url(raw_explicit)
        {
            let trimmed = raw_explicit.trim().to_string();
            if let Some(cached) = self.loaded_openapi_spec.clone()
                && cached.source_path == Path::new(&trimmed)
            {
                self.overlay = Some(Overlay::OpenApiExplorer {
                    spec: Box::new(cached),
                    query: String::new(),
                    selected: 0,
                    detail_scroll: 0,
                });
                return Vec::new();
            }
            if let Some(disk_cached) =
                crate::openapi::load_cached_remote_spec(&self.ctx.paths, &trimmed)
            {
                let count = disk_cached.endpoints.len();
                let title = disk_cached.title.clone();
                self.loaded_openapi_spec = Some(disk_cached.clone());
                self.overlay = Some(Overlay::OpenApiExplorer {
                    spec: Box::new(disk_cached),
                    query: String::new(),
                    selected: 0,
                    detail_scroll: 0,
                });
                self.set_status(
                    format!("Loaded cached OpenAPI spec '{title}' ({count} endpoint(s)) — Ctrl-r refresh"),
                    false,
                );
                return Vec::new();
            }
            self.overlay = Some(Overlay::OpenApiImport {
                input: trimmed.clone(),
                loading: true,
                error: None,
            });
            return vec![Effect::FetchOpenApiSpec { url: trimmed }];
        }

        if let Some(proj) = self.active_project.clone()
            && let Some(spec_path) = crate::openapi::discover_spec_path(
                &proj.root_path,
                explicit_path.as_deref(),
                doc_dir.as_deref(),
            )
        {
            match crate::openapi::load_spec_file(&spec_path) {
                Ok(spec) => {
                    self.loaded_openapi_spec = Some(spec.clone());
                    self.overlay = Some(Overlay::OpenApiExplorer {
                        spec: Box::new(spec),
                        query: String::new(),
                        selected: 0,
                        detail_scroll: 0,
                    });
                }
                Err(e) => {
                    self.overlay = Some(Overlay::OpenApiImport {
                        input: spec_path.display().to_string(),
                        loading: false,
                        error: Some(e.to_string()),
                    });
                }
            }
            return Vec::new();
        }

        // Reuse session-imported spec when reopening `O` / Catalog
        if let Some(cached) = self.loaded_openapi_spec.clone() {
            self.overlay = Some(Overlay::OpenApiExplorer {
                spec: Box::new(cached),
                query: String::new(),
                selected: 0,
                detail_scroll: 0,
            });
            return Vec::new();
        }

        // Restore previously imported OpenAPI spec for this workspace (session.json + disk cache)
        if let Some(saved_src) = self.active_openapi_source.clone() {
            if crate::openapi::is_http_url(&saved_src) {
                if let Some(disk_cached) =
                    crate::openapi::load_cached_remote_spec(&self.ctx.paths, &saved_src)
                {
                    let count = disk_cached.endpoints.len();
                    let title = disk_cached.title.clone();
                    self.loaded_openapi_spec = Some(disk_cached.clone());
                    self.overlay = Some(Overlay::OpenApiExplorer {
                        spec: Box::new(disk_cached),
                        query: String::new(),
                        selected: 0,
                        detail_scroll: 0,
                    });
                    self.set_status(
                        format!(
                            "Restored cached OpenAPI spec '{title}' ({count} endpoint(s)) — Ctrl-r refresh"
                        ),
                        false,
                    );
                    return Vec::new();
                }
                self.overlay = Some(Overlay::OpenApiImport {
                    input: saved_src.clone(),
                    loading: true,
                    error: None,
                });
                return vec![Effect::FetchOpenApiSpec { url: saved_src }];
            }
            let saved_path = PathBuf::from(&saved_src);
            if saved_path.is_file() {
                match crate::openapi::load_spec_file(&saved_path) {
                    Ok(spec) => {
                        let count = spec.endpoints.len();
                        let title = spec.title.clone();
                        self.loaded_openapi_spec = Some(spec.clone());
                        self.overlay = Some(Overlay::OpenApiExplorer {
                            spec: Box::new(spec),
                            query: String::new(),
                            selected: 0,
                            detail_scroll: 0,
                        });
                        self.set_status(
                            format!("Restored OpenAPI spec '{title}' ({count} endpoint(s))"),
                            false,
                        );
                        return Vec::new();
                    }
                    Err(e) => {
                        self.overlay = Some(Overlay::OpenApiImport {
                            input: saved_src,
                            loading: false,
                            error: Some(e.to_string()),
                        });
                        return Vec::new();
                    }
                }
            }
        }

        // Otherwise prompt interactively for a local file path or HTTP(S) URL
        self.open_openapi_import_modal(None);
        Vec::new()
    }

    fn handle_live_jq_key(&mut self, ev: KeyEvent) -> Vec<Effect> {
        let Some(mut jq) = self.live_jq.take() else {
            return Vec::new();
        };
        let ctrl = ev.modifiers.contains(KeyModifiers::CONTROL);
        let alt = ev.modifiers.contains(KeyModifiers::ALT);

        // Sub-mode: inline "Save filter as: ___" prompt
        if let Some(mut name) = jq.saving_name.take() {
            match ev.code {
                KeyCode::Esc => {
                    self.live_jq = Some(jq);
                    return Vec::new();
                }
                KeyCode::Enter => {
                    let clean = name.trim().to_string();
                    let expr = jq.expression.trim().to_string();
                    if !clean.is_empty() && !expr.is_empty() {
                        let proj_id = self.active_project.as_ref().map(|p| p.id.clone());
                        let scope = if proj_id.is_some() {
                            "project"
                        } else {
                            "global"
                        };
                        if let Some(store_arc) = &self.history
                            && let Ok(mut store) = store_arc.lock()
                        {
                            let _ = store.save_filter(
                                &clean,
                                &expr,
                                "jq",
                                scope,
                                proj_id.as_deref(),
                                self.selected_request_id.as_deref(),
                            );
                        }
                        self.reload_saved_filters();
                        self.set_status(format!("Saved jq filter '{clean}'"), false);
                    }
                    self.live_jq = Some(jq);
                    return Vec::new();
                }
                KeyCode::Backspace => {
                    name.pop();
                    jq.saving_name = Some(name);
                    self.live_jq = Some(jq);
                    return Vec::new();
                }
                KeyCode::Char(c) if !ctrl => {
                    name.push(c);
                    jq.saving_name = Some(name);
                    self.live_jq = Some(jq);
                    return Vec::new();
                }
                _ => {
                    jq.saving_name = Some(name);
                    self.live_jq = Some(jq);
                    return Vec::new();
                }
            }
        }

        // Ctrl-s: save current filter expression by name inline
        if ctrl && matches!(ev.code, KeyCode::Char('s') | KeyCode::Char('S')) {
            if !jq.expression.trim().is_empty() {
                jq.saving_name = Some(String::new());
            }
            self.live_jq = Some(jq);
            return Vec::new();
        }
        if ctrl && matches!(ev.code, KeyCode::Char('u') | KeyCode::Char('U')) {
            jq.clear_expression();
            self.live_jq = Some(jq);
            return self.schedule_live_jq_run(0);
        }
        if ctrl && matches!(ev.code, KeyCode::Char('w') | KeyCode::Char('W')) {
            let changed = jq.delete_prev_word();
            self.live_jq = Some(jq);
            return if changed {
                self.schedule_live_jq_run(80)
            } else {
                Vec::new()
            };
        }
        if ctrl && matches!(ev.code, KeyCode::Char('a') | KeyCode::Char('A')) {
            jq.cursor_col = 0;
            self.live_jq = Some(jq);
            return Vec::new();
        }
        if ctrl && matches!(ev.code, KeyCode::Char('n') | KeyCode::Char('N')) {
            jq.move_suggestion(1);
            self.live_jq = Some(jq);
            return Vec::new();
        }
        if ctrl && matches!(ev.code, KeyCode::Char('p') | KeyCode::Char('P')) {
            jq.move_suggestion(-1);
            self.live_jq = Some(jq);
            return Vec::new();
        }
        if ctrl && ev.code == KeyCode::Char(' ') {
            jq.popup_open = !jq.popup_open;
            jq.popup_navigated = false;
            self.live_jq = Some(jq);
            return Vec::new();
        }
        if ctrl && matches!(ev.code, KeyCode::Char('e') | KeyCode::Char('E')) {
            jq.cursor_col = jq.char_len();
            self.live_jq = Some(jq);
            return Vec::new();
        }
        if alt && matches!(ev.code, KeyCode::Up | KeyCode::Down) {
            return self.cycle_live_jq_history(jq, ev.code == KeyCode::Up);
        }

        match ev.code {
            KeyCode::Esc => {
                // Cancel live bar & restore pre-edit filter state
                self.jq_request_seq = self.jq_request_seq.wrapping_add(1);
                self.applied_filter = jq.previous_applied;
                self.rebuild_json_tree_if_needed();
                self.rebuild_json_table_if_needed();
                self.set_status("jq filter edit cancelled", false);
                Vec::new()
            }
            KeyCode::Enter => {
                // If the user browsed suggestions with arrows / Shift-Tab / Ctrl-n/p, Enter
                // accepts the selected key (like Neovim's cmp popup) and stays in the bar!
                if jq.has_visible_popup() && jq.popup_navigated {
                    let changed = jq.accept_selected_suggestion();
                    self.live_jq = Some(jq);
                    return if changed {
                        self.schedule_live_jq_run(30)
                    } else {
                        Vec::new()
                    };
                }

                let expr = jq.expression.trim().to_string();
                if expr.is_empty() || expr == "." {
                    self.applied_filter = None;
                    self.live_jq = None;
                    self.rebuild_json_tree_if_needed();
                    self.rebuild_json_table_if_needed();
                    self.set_status("Cleared jq filter", false);
                    return Vec::new();
                }
                if !self.filter_history.contains(&expr) {
                    self.filter_history.insert(0, expr.clone());
                    self.filter_history.truncate(20);
                }
                if self
                    .applied_filter
                    .as_ref()
                    .is_some_and(|f| f.expression == expr)
                {
                    self.set_status(format!("Kept jq filter: {expr} (f edit · X clear)"), false);
                    return Vec::new();
                }
                self.live_jq = None;
                self.dispatch_immediate_jq(jq.execution_id, expr)
            }
            KeyCode::Tab => {
                let changed = jq.accept_selected_suggestion();
                self.live_jq = Some(jq);
                if changed {
                    self.schedule_live_jq_run(30)
                } else {
                    Vec::new()
                }
            }
            KeyCode::BackTab => {
                jq.move_suggestion(-1);
                self.live_jq = Some(jq);
                Vec::new()
            }
            KeyCode::Down => {
                if jq.has_visible_popup() {
                    jq.move_suggestion(1);
                    self.live_jq = Some(jq);
                    Vec::new()
                } else {
                    self.cycle_live_jq_history(jq, false)
                }
            }
            KeyCode::Up => {
                if jq.has_visible_popup() {
                    jq.move_suggestion(-1);
                    self.live_jq = Some(jq);
                    Vec::new()
                } else {
                    self.cycle_live_jq_history(jq, true)
                }
            }
            KeyCode::PageDown => {
                self.response_scroll = self.response_scroll.saturating_add(8);
                self.live_jq = Some(jq);
                Vec::new()
            }
            KeyCode::PageUp => {
                self.response_scroll = self.response_scroll.saturating_sub(8);
                self.live_jq = Some(jq);
                Vec::new()
            }
            KeyCode::Left => {
                jq.cursor_col = jq.cursor_col.saturating_sub(1);
                self.live_jq = Some(jq);
                Vec::new()
            }
            KeyCode::Right => {
                jq.cursor_col = (jq.cursor_col + 1).min(jq.char_len());
                self.live_jq = Some(jq);
                Vec::new()
            }
            KeyCode::Home => {
                jq.cursor_col = 0;
                self.live_jq = Some(jq);
                Vec::new()
            }
            KeyCode::End => {
                jq.cursor_col = jq.char_len();
                self.live_jq = Some(jq);
                Vec::new()
            }
            KeyCode::Backspace => {
                let changed = jq.backspace();
                self.live_jq = Some(jq);
                if changed {
                    self.schedule_live_jq_run(80)
                } else {
                    Vec::new()
                }
            }
            KeyCode::Delete => {
                let changed = jq.delete_char();
                self.live_jq = Some(jq);
                if changed {
                    self.schedule_live_jq_run(80)
                } else {
                    Vec::new()
                }
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                jq.insert_char(c);
                self.live_jq = Some(jq);
                self.schedule_live_jq_run(80)
            }
            _ => {
                self.live_jq = Some(jq);
                Vec::new()
            }
        }
    }

    fn cycle_live_jq_history(&mut self, mut jq: LiveJqBarState, up: bool) -> Vec<Effect> {
        let mut pool: Vec<String> = self
            .saved_filters
            .iter()
            .map(|f| f.expression.clone())
            .collect();
        for h in &self.filter_history {
            if !pool.contains(h) {
                pool.push(h.clone());
            }
        }
        if !pool.is_empty() {
            let next_idx = match (jq.history_cursor, up) {
                (None, true) => 0,
                (Some(i), true) => (i + 1).min(pool.len() - 1),
                (Some(i), false) => i.saturating_sub(1),
                (None, false) => pool.len() - 1,
            };
            jq.history_cursor = Some(next_idx);
            jq.set_expression(pool[next_idx].clone());
            self.live_jq = Some(jq);
            return self.schedule_live_jq_run(40);
        }
        self.live_jq = Some(jq);
        Vec::new()
    }

    fn schedule_live_jq_run(&mut self, debounce_ms: u64) -> Vec<Effect> {
        let Some(jq) = &mut self.live_jq else {
            return Vec::new();
        };
        let expr = jq.expression.trim().to_string();
        if expr.is_empty() || expr == "." {
            self.jq_request_seq = self.jq_request_seq.wrapping_add(1);
            jq.seq = self.jq_request_seq;
            jq.status = LiveJqStatus::Idle;
            self.applied_filter = None;
            self.response_scroll = 0;
            self.rebuild_json_tree_if_needed();
            self.rebuild_json_table_if_needed();
            return Vec::new();
        }
        let exec_id = jq.execution_id.clone();
        self.jq_request_seq = self.jq_request_seq.wrapping_add(1);
        let seq = self.jq_request_seq;
        jq.seq = seq;
        jq.status = LiveJqStatus::Running;

        let Some(bytes) = self.current_inspected_bytes().map(|b| b.to_vec()) else {
            return Vec::new();
        };
        vec![Effect::RunJqFilter {
            seq,
            execution_id: exec_id,
            expression: expr,
            input: bytes,
            debounce_ms,
        }]
    }

    fn dispatch_immediate_jq(&mut self, exec_id: String, expr: String) -> Vec<Effect> {
        let Some(bytes) = self.current_inspected_bytes().map(|b| b.to_vec()) else {
            return Vec::new();
        };
        self.jq_request_seq = self.jq_request_seq.wrapping_add(1);
        vec![Effect::RunJqFilter {
            seq: self.jq_request_seq,
            execution_id: exec_id,
            expression: expr,
            input: bytes,
            debounce_ms: 0,
        }]
    }

    /// Explicitly switch HTTP transport (`Native <-> Curl`) for this session and immediately
    /// re-validate the active workspace (never happens silently!).
    pub fn toggle_transport_mode(&mut self) -> Vec<Effect> {
        let next = match self.effective_config.transport.value {
            TransportMode::Native => TransportMode::Curl,
            TransportMode::Curl => TransportMode::Native,
        };
        self.session_config_overrides.transport = Some(next);
        // Clear any CLI transport pin so the user's explicit interactive toggle takes effect
        self.cli_overrides.transport = None;
        let project_root = self.active_project.as_ref().map(|p| p.root_path.as_path());
        if let Ok((effective, proj_cfg)) = self.ctx.resolve_effective_config(
            project_root,
            None,
            Some(&self.session_config_overrides),
            Some(&self.cli_overrides),
        ) {
            self.effective_config = effective;
            self.project_config = proj_cfg;
        }
        let label = match next {
            TransportMode::Native => "Native",
            TransportMode::Curl => "Curl",
        };
        let effects = if self.active_project.is_some() {
            if self.async_workspace_indexing {
                self.start_async_workspace_refresh()
            } else {
                self.refresh_workspace_from_disk();
                Vec::new()
            }
        } else {
            Vec::new()
        };
        self.set_status(
            format!("Switched HTTP transport to {label} (workspace re-validated)"),
            false,
        );
        effects
    }

    pub fn compute_layout_for(&self, area: ratatui::layout::Rect) -> WorkspaceLayout {
        compute_workbench_layout(
            area,
            WorkbenchLayoutOptions {
                pref: self.effective_config.layout.value,
                orientation: self.layout_orientation,
                sidebar_visible: self.sidebar_visible,
                rail_visible: self.rail_visible,
                sidebar_width: self.sidebar_width,
                request_ratio_percent: self.request_ratio_percent,
            },
        )
    }

    /// Summary badge text for the currently inspected execution's capture state.
    pub fn inspected_capture_state_label(&self) -> Option<&'static str> {
        match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => self.executions.get(id).map(|e| {
                if e.body_truncated {
                    "Payload truncated"
                } else {
                    "Live capture"
                }
            }),
            Some(InspectedResponse::Historical(detail)) => {
                Some(detail.record.response_body_state.display_label())
            }
            Some(InspectedResponse::LoadBenchmark(_)) | None => None,
        }
    }

    pub fn inspected_payload_missing_reason(&self) -> Option<String> {
        match &self.inspected_response {
            Some(InspectedResponse::Historical(detail)) if detail.response_payload.is_none() => {
                Some(match detail.record.response_body_state {
                    PayloadCaptureState::NotRetained => {
                        "Response body was not retained (history.store_response_body = false by default for privacy)."
                            .to_string()
                    }
                    PayloadCaptureState::Pruned => {
                        "Response payload was removed by the retention policy; execution metadata remains available."
                            .to_string()
                    }
                    _ => "Response payload file is unavailable on disk.".to_string(),
                })
            }
            _ => None,
        }
    }
}

fn redact_preview_url(raw: &str) -> String {
    const PREFIXES: &[&str] = &[
        "<dynamic: ",
        "<chain: ",
        "<prompt: ",
        "<secret: ",
        "<exported: ",
    ];
    let mut masked = String::with_capacity(raw.len());
    let mut saved: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let rest = &raw[i..];
        if PREFIXES.iter().any(|p| rest.starts_with(p))
            && let Some(end) = rest.find('>')
        {
            let orig = &rest[..=end];
            let token = format!("__NUNTIO_PREVIEW_PH_{}__", saved.len());
            masked.push_str(&token);
            saved.push((token, orig.to_string()));
            i += end + 1;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        masked.push(ch);
        i += ch.len_utf8();
    }
    let mut redacted = redact_url(&masked);
    for (token, orig) in saved {
        redacted = redacted.replace(&token, &orig);
    }
    redacted
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut h_chars = haystack.chars();
    for nc in needle.chars() {
        if !h_chars.any(|hc| hc == nc) {
            return false;
        }
    }
    true
}

fn format_tui_execution_error(err: &crate::error::NuntioError, doc_rel_path: &str) -> String {
    match err {
        crate::error::NuntioError::Resolution { field, detail, .. } => {
            format!("invalid {field}: {detail}")
        }
        crate::error::NuntioError::UnsupportedFeature {
            feature, detail, ..
        } => format!("unsupported feature '{feature}': {detail}"),
        crate::error::NuntioError::Selection { message, .. }
        | crate::error::NuntioError::EnvParse { message, .. } => message.clone(),
        crate::error::NuntioError::Io { path, message } => {
            let path_s = path.to_string_lossy();
            if path_s.ends_with("__nuntio_scratchpad__.http") {
                format!("[Scratchpad]: {message}")
            } else {
                format!("{doc_rel_path}: {message}")
            }
        }
        other => {
            let s = other.to_string();
            if let Some(pos) = s.find("__nuntio_scratchpad__.http") {
                let tail = &s[pos + "__nuntio_scratchpad__.http".len()..];
                format!("[Scratchpad]{tail}")
            } else {
                s
            }
        }
    }
}

fn point_in_rect(col: u16, row: u16, rect: ratatui::layout::Rect) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}
