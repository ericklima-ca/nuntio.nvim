use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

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
    prepare_execution,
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
    WorkspaceDocument, WorkspaceIndex, WorkspaceRequest, discover_workspace,
};
use crate::executor::CancelHandle;
use crate::redact::redact_header_value;
use crate::transport::TransportMode;
use crate::tui::action::{
    Effect, InputPurpose, Overlay, OverrideEditTarget, Panel, RequestTab, ResponseTab, Screen,
};
use crate::tui::diff::{ResponseDiffSnapshot, compute_response_diff};
use crate::tui::json_view::JsonTreeState;
use crate::tui::keybindings::{BindableAction, KeyMap};
use crate::tui::layout::{LayoutMode, WorkspaceLayout, compute_workspace_layout};
use crate::tui::theme::Theme;

/// One flattened row rendered in the Workspace sidebar tree.
#[derive(Debug, Clone)]
pub enum TreeRow {
    Directory {
        rel_path: String,
        expanded: bool,
        doc_count: usize,
    },
    Document {
        rel_path: String,
        display_name: String,
        expanded: bool,
        request_count: usize,
        has_error: bool,
    },
    Request {
        stable_id: String,
        method: String,
        label: String,
        source_line: usize,
    },
}

/// What the Response panel is currently inspecting (strictly decoupled from request tree selection).
#[derive(Debug, Clone)]
pub enum InspectedResponse {
    Live(String),
    Historical(Box<ExecutionDetail>),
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
}

#[derive(Debug, Clone, Default)]
pub struct TuiLaunchOptions {
    pub path: Option<PathBuf>,
    pub project_alias: Option<String>,
    pub env: Option<String>,
    pub transport: Option<TransportMode>,
}

#[derive(Debug, Clone)]
pub struct PaletteCommand {
    pub name: &'static str,
    pub shortcut: &'static str,
    pub action: BindableAction,
}

pub const PALETTE_COMMANDS: &[PaletteCommand] = &[
    PaletteCommand {
        name: "Execute selected request",
        shortcut: "r",
        action: BindableAction::ExecuteRequest,
    },
    PaletteCommand {
        name: "Cancel active execution",
        shortcut: "c",
        action: BindableAction::CancelExecution,
    },
    PaletteCommand {
        name: "Open environment manager",
        shortcut: "E",
        action: BindableAction::OpenEnvironments,
    },
    PaletteCommand {
        name: "Open project selector",
        shortcut: "p",
        action: BindableAction::OpenProjects,
    },
    PaletteCommand {
        name: "Open execution history",
        shortcut: "H",
        action: BindableAction::OpenHistory,
    },
    PaletteCommand {
        name: "Open settings & config provenance",
        shortcut: "S",
        action: BindableAction::OpenSettings,
    },
    PaletteCommand {
        name: "Fuzzy-find request in workspace",
        shortcut: "Ctrl-P",
        action: BindableAction::FuzzyFindRequest,
    },
    PaletteCommand {
        name: "Filter response with jq",
        shortcut: "f",
        action: BindableAction::OpenFilter,
    },
    PaletteCommand {
        name: "Edit request source in external editor",
        shortcut: "e",
        action: BindableAction::EditSource,
    },
    PaletteCommand {
        name: "Refresh workspace from disk",
        shortcut: "R",
        action: BindableAction::RefreshWorkspace,
    },
    PaletteCommand {
        name: "Toggle favorite on selected item",
        shortcut: "*",
        action: BindableAction::ToggleFavorite,
    },
    PaletteCommand {
        name: "Toggle pretty JSON / raw body",
        shortcut: "P",
        action: BindableAction::TogglePrettyRaw,
    },
    PaletteCommand {
        name: "Toggle interactive JSON tree",
        shortcut: "t",
        action: BindableAction::ToggleJsonTree,
    },
    PaletteCommand {
        name: "Toggle line wrap",
        shortcut: "w",
        action: BindableAction::ToggleWrap,
    },
    PaletteCommand {
        name: "Toggle SSE follow-tail",
        shortcut: "F",
        action: BindableAction::ToggleFollowTail,
    },
    PaletteCommand {
        name: "Pause / resume SSE display",
        shortcut: "Space",
        action: BindableAction::TogglePauseDisplay,
    },
    PaletteCommand {
        name: "Compare response with history",
        shortcut: "D",
        action: BindableAction::CompareHistory,
    },
    PaletteCommand {
        name: "Copy contextual value / body",
        shortcut: "y",
        action: BindableAction::CopyContextual,
    },
    PaletteCommand {
        name: "Export raw response body",
        shortcut: "x",
        action: BindableAction::ExportResponse,
    },
    PaletteCommand {
        name: "Reset all temporary overrides",
        shortcut: "U",
        action: BindableAction::ResetAllOverrides,
    },
    PaletteCommand {
        name: "Cycle color theme",
        shortcut: "T",
        action: BindableAction::CycleTheme,
    },
    PaletteCommand {
        name: "Show contextual help",
        shortcut: "?",
        action: BindableAction::Help,
    },
    PaletteCommand {
        name: "Quit Nuntio",
        shortcut: "q",
        action: BindableAction::Quit,
    },
];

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

    // Navigation & screen state
    pub screen: Screen,
    pub focused_panel: Panel,
    pub request_tab: RequestTab,
    pub response_tab: ResponseTab,
    pub overlay: Option<Overlay>,

    // Active inline text input (search bars)
    pub active_input: Option<(InputPurpose, String)>,

    // Project selector state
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

    // Execution & response inspector state
    pub executions: BTreeMap<String, LiveExecution>,
    pub cancel_handles: BTreeMap<String, CancelHandle>,
    pub request_latest_exec: BTreeMap<String, String>,
    pub inspected_response: Option<InspectedResponse>,
    pub response_pretty: bool,
    pub response_wrap: bool,
    pub response_tree_mode: bool,
    pub json_tree: Option<JsonTreeState>,
    pub response_scroll: usize,
    pub response_hscroll: usize,
    pub response_search: String,
    pub response_header_selected: usize,
    pub response_reveal_secrets: bool,
    pub request_history_rows: Vec<ExecutionRecord>,
    pub request_history_selected: usize,
    pub applied_filter: Option<AppliedFilter>,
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

    // Layout state (cached for mouse hit-testing)
    pub sidebar_width: u16,
    pub request_ratio_percent: u16,
    pub last_layout: Option<WorkspaceLayout>,

    // Transient status notification
    pub status_message: Option<(String, bool)>,
    pub should_quit: bool,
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
            executions: BTreeMap::new(),
            cancel_handles: BTreeMap::new(),
            request_latest_exec: BTreeMap::new(),
            inspected_response: None,
            response_pretty: true,
            response_wrap: false,
            response_tree_mode: false,
            json_tree: None,
            response_scroll: 0,
            response_hscroll: 0,
            response_search: String::new(),
            response_header_selected: 0,
            response_reveal_secrets: false,
            request_history_rows: Vec::new(),
            request_history_selected: 0,
            applied_filter: None,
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
            sidebar_width: 30,
            request_ratio_percent: 44,
            last_layout: None,
            status_message: None,
            should_quit: false,
        };

        // Determine startup target: explicit --project > explicit path > safe session restore > selector
        if let Some(alias) = launch.project_alias {
            app.open_registered_project(&alias)?;
        } else if let Some(path) = launch.path {
            app.open_path(&path)?;
        } else if app.effective_config.restore_session.value
            && let Some(last_id) = app.session.last_project_id.clone()
            && let Some((alias, entry)) = app.registry.get_by_id(&last_id)
            && entry.status() == ProjectStatus::Available
            && let Err(e) = app.open_registered_project(&alias)
        {
            app.set_status(format!("Could not restore last project: {e}"), true);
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
        let name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Workspace")
            .to_string();

        let project = ActiveProject {
            id,
            alias: None,
            name,
            root_path: root,
            target_path: canonical,
            registered: false,
        };
        self.activate_project(project, None)
    }

    fn activate_project(
        &mut self,
        mut project: ActiveProject,
        prefs: Option<&RegisteredProjectPrefs>,
    ) -> Result<(), crate::error::NuntioError> {
        let (effective, proj_cfg) = self.ctx.resolve_effective_config(
            Some(&project.root_path),
            prefs,
            Some(&self.session_config_overrides),
            Some(&self.cli_overrides),
        )?;

        if let Some(cfg) = &proj_cfg
            && let Some(cfg_name) = &cfg.project.name
            && !cfg_name.trim().is_empty()
            && !project.registered
        {
            project.name = cfg_name.clone();
        }

        let discovery_cfg = proj_cfg.as_ref().map(|p| &p.workspace);
        let workspace = discover_workspace(
            &project.id,
            &project.target_path,
            discovery_cfg,
            effective.transport.value,
        )?;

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
        if let Some(sp) = &saved_proj {
            self.sidebar_width = sp.layout.sidebar_width.clamp(20, 60);
            self.request_ratio_percent = sp.layout.request_ratio_percent.clamp(25, 70);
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
        self.workspace = Some(workspace);
        self.screen = Screen::Workspace;
        self.focused_panel = Panel::Workspace;
        self.workspace_search.clear();
        self.inspected_response = None;
        self.applied_filter = None;
        self.json_tree = None;

        self.reload_favorites();
        self.reload_saved_filters();
        self.rebuild_tree_rows();

        // Restore selected request if still present, otherwise select first request
        let restored_req = saved_proj
            .as_ref()
            .and_then(|sp| sp.selected_request.clone())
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

        self.refresh_environment_inspection();
        self.refresh_request_history();
        self.session.last_project_id = Some(project.id.clone());
        self.sync_session_snapshot();
        self.set_status(
            format!(
                "Opened {} ({} request(s), env: {})",
                project.name,
                self.workspace
                    .as_ref()
                    .map_or(0, WorkspaceIndex::total_requests),
                self.active_env
            ),
            false,
        );
        Ok(())
    }

    pub fn sync_session_snapshot(&mut self) {
        if let Some(proj) = &self.active_project {
            self.session.last_project_id = Some(proj.id.clone());
            let entry = self.session.project_mut(&proj.id);
            entry.environment = Some(self.active_env.clone());
            entry.selected_request = self.selected_request_id.clone();
            entry.active_request_tab = Some(self.request_tab.title().to_ascii_lowercase());
            entry.active_response_tab = Some(self.response_tab.title().to_ascii_lowercase());
            entry.layout.sidebar_width = self.sidebar_width;
            entry.layout.request_ratio_percent = self.request_ratio_percent;
            entry.collapsed_nodes = self.collapsed_nodes.iter().cloned().collect();
        }
    }

    pub fn save_session_now(&mut self) {
        self.sync_session_snapshot();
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
                let prev_selected = self.selected_request_id.clone();
                self.workspace = Some(ws);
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
                }
                self.refresh_environment_inspection();
                let stale_note = if self.selected_override_is_stale() {
                    " (temporary override is stale vs edited file — press U to reset)"
                } else {
                    ""
                };
                self.set_status(format!("Workspace refreshed{stale_note}"), false);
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

            if show_dirs {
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

    fn first_request_id(&self) -> Option<String> {
        self.tree_rows.iter().find_map(|row| match row {
            TreeRow::Request { stable_id, .. } => Some(stable_id.clone()),
            _ => None,
        })
    }

    pub fn select_request_by_id(&mut self, stable_id: &str) {
        self.selected_request_id = Some(stable_id.to_string());
        if let Some(pos) = self
            .tree_rows
            .iter()
            .position(|r| matches!(r, TreeRow::Request { stable_id: id, .. } if id == stable_id))
        {
            self.tree_selected = pos;
        }
        self.req_row_selected = 0;
        self.req_body_scroll = 0;
        self.req_source_scroll = 0;
        self.req_reveal_secrets = false;

        // If this request already has a session execution, focus it in the response inspector
        // unless the user is explicitly looking at a historical diff/record.
        if let Some(exec_id) = self.request_latest_exec.get(stable_id).cloned() {
            self.inspect_live_execution(&exec_id);
        }
        self.refresh_environment_inspection();
        self.refresh_request_history();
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
            &req_dir,
            &self.active_env,
            self.project_config.as_ref(),
            Some(&self.global_envs),
            Some(&self.ctx.paths.environments_file()),
            doc_ctx,
            session_vars,
            None,
        ) {
            Ok(inspected) => {
                self.inspected_env = inspected;
            }
            Err(e) => {
                self.inspected_env = InspectedEnv {
                    profile: self.active_env.clone(),
                    warnings: vec![e.to_string()],
                    ..Default::default()
                };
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
        if let Some(exec) = self.executions.get(exec_id) {
            if exec.is_sse && self.response_tab == ResponseTab::Body {
                self.response_tab = ResponseTab::Events;
            } else if !exec.is_sse && self.response_tab == ResponseTab::Events {
                self.response_tab = ResponseTab::Body;
            }
            self.rebuild_json_tree_if_needed();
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
                self.response_reveal_secrets = false;
                self.applied_filter = None;
                if self.response_tab == ResponseTab::Events {
                    self.response_tab = ResponseTab::Body;
                }
                self.rebuild_json_tree_if_needed();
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
            None => None,
        }
    }

    pub fn current_inspected_exec_id(&self) -> Option<&str> {
        match &self.inspected_response {
            Some(InspectedResponse::Live(id)) => Some(id.as_str()),
            Some(InspectedResponse::Historical(detail)) => Some(detail.record.id.as_str()),
            None => None,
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

    /// Register a newly spawned live execution and focus it in the response inspector.
    pub fn register_started_execution(&mut self, live: LiveExecution, cancel_handle: CancelHandle) {
        let exec_id = live.snapshot.id.clone();
        let req_id = live.snapshot.request_id.clone();
        self.executions.insert(exec_id.clone(), live);
        self.cancel_handles.insert(exec_id.clone(), cancel_handle);
        self.request_latest_exec.insert(req_id, exec_id.clone());
        self.inspect_live_execution(&exec_id);
        self.set_status("Executing request…", false);
    }

    /// Apply an asynchronous `ExecutionEvent` without overwriting unrelated response views.
    pub fn apply_execution_event(&mut self, ev: ExecutionEvent) {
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
                    exec.status = Some(head.status);
                    exec.http_version = Some(head.http_version);
                    exec.headers_ms = Some(head.headers_ms);
                    exec.response_headers = head.headers;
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
                        self.set_status(format!("HTTP {} received", head.status), false);
                    }
                }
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
            } => {
                self.cancel_handles.remove(&execution_id);
                let is_inspected = matches!(
                    &self.inspected_response,
                    Some(InspectedResponse::Live(id)) if id == &execution_id
                );

                let status_text;
                let is_err;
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

                    match completion {
                        ExecutionCompletion::Closed => {
                            exec.phase = ExecutionPhase::Completed;
                            exec.eligible_for_dependency = true;
                            status_text = format!(
                                "Completed HTTP {} in {total_ms}ms ({received_bytes} B)",
                                exec.status
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| "-".into())
                            );
                            is_err = false;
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
                    return;
                }

                if is_inspected {
                    self.rebuild_json_tree_if_needed();
                    if let Some(warn) = persistence_warning {
                        self.set_status(format!("{status_text} [history warn: {warn}]"), true);
                    } else if !status_text.is_empty() {
                        self.set_status(status_text, is_err);
                    }
                }
                self.refresh_request_history();
            }
        }
    }

    pub fn apply_jq_result(
        &mut self,
        execution_id: String,
        expression: String,
        result: Result<crate::app::filters::JqFilterOutput, crate::error::NuntioError>,
    ) {
        match result {
            Ok(out) => {
                if !self.filter_history.contains(&expression) {
                    self.filter_history.insert(0, expression.clone());
                    self.filter_history.truncate(20);
                }
                self.applied_filter = Some(AppliedFilter {
                    execution_id,
                    expression: expression.clone(),
                    output: out.stdout,
                    truncated: out.truncated,
                });
                self.response_scroll = 0;
                self.overlay = None;
                self.rebuild_json_tree_if_needed();
                self.set_status(format!("Applied jq filter: {expression}"), false);
            }
            Err(err) => {
                if let Some(Overlay::FilterEditor { error, .. }) = &mut self.overlay {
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

    pub fn filtered_palette_commands(&self, query: &str) -> Vec<&'static PaletteCommand> {
        let q = query.trim().to_ascii_lowercase();
        PALETTE_COMMANDS
            .iter()
            .filter(|c| q.is_empty() || c.name.to_ascii_lowercase().contains(&q))
            .collect()
    }

    /// Primary keyboard event entry point. Strictly separates text-input mode and overlays
    /// from normal navigation so typing NEVER triggers global request execution shortcuts!
    pub fn handle_key(&mut self, ev: KeyEvent) -> Vec<Effect> {
        // Ctrl-C always interrupts/closes safely
        if ev.modifiers.contains(KeyModifiers::CONTROL) && ev.code == KeyCode::Char('c') {
            return self.request_quit();
        }

        // 1. Active modal overlay captures all input
        if self.overlay.is_some() {
            return self.handle_overlay_key(ev);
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
            return self.dispatch_action(action);
        }

        Vec::new()
    }

    pub fn handle_mouse(&mut self, ev: MouseEvent) -> Vec<Effect> {
        if !self.effective_config.mouse.value || self.overlay.is_some() {
            return Vec::new();
        }
        match ev.kind {
            MouseEventKind::ScrollDown => self.dispatch_action(BindableAction::MoveDown),
            MouseEventKind::ScrollUp => self.dispatch_action(BindableAction::MoveUp),
            MouseEventKind::Down(MouseButton::Left) => {
                if self.screen == Screen::Workspace
                    && let Some(layout) = self.last_layout
                    && layout.mode != LayoutMode::Narrow
                {
                    let col = ev.column;
                    let row = ev.row;
                    if let Some(r) = layout.sidebar
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Workspace;
                    } else if let Some(r) = layout.request
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Request;
                    } else if let Some(r) = layout.response
                        && point_in_rect(col, row, r)
                    {
                        self.focused_panel = Panel::Response;
                    }
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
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
                self.project_selected = 0;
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
                KeyCode::Char('d') => {
                    let list = self.filtered_projects();
                    if let Some((alias, entry)) = list.get(self.project_selected) {
                        self.overlay = Some(Overlay::ConfirmRemoveProject {
                            alias: alias.clone(),
                            name: entry.name.clone(),
                            path: entry.path.clone(),
                            confirm_focused: false,
                        });
                    }
                    Some(Vec::new())
                }
                KeyCode::Char('.') => {
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    if let Err(e) = self.open_path(&cwd) {
                        self.set_status(format!("Failed to open current directory: {e}"), true);
                    }
                    Some(vec![Effect::SaveSession])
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
                    self.open_add_override_modal();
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
            Screen::Settings => None,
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
        match self.request_tab {
            RequestTab::Params => {
                self.overlay = Some(Overlay::OverrideEditor {
                    target: OverrideEditTarget::QueryParam { index: None },
                    key: String::new(),
                    value: String::new(),
                    editing_value: false,
                });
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
                let current_body = self
                    .effective_selected_block()
                    .map(|b| b.body)
                    .unwrap_or_default();
                self.overlay = Some(Overlay::OverrideEditor {
                    target: OverrideEditTarget::Body,
                    key: "body".to_string(),
                    value: current_body,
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
            RequestTab::Source => {}
        }
    }

    pub fn dispatch_action(&mut self, action: BindableAction) -> Vec<Effect> {
        match action {
            BindableAction::Help => {
                self.overlay = Some(Overlay::Help { scroll: 0 });
                Vec::new()
            }
            BindableAction::OpenCommandPalette => {
                self.overlay = Some(Overlay::CommandPalette {
                    query: String::new(),
                    selected: 0,
                });
                Vec::new()
            }
            BindableAction::FuzzyFindRequest => {
                if self.workspace.is_some() {
                    self.overlay = Some(Overlay::FuzzyFinder {
                        query: String::new(),
                        selected: 0,
                    });
                }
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
            BindableAction::OpenProjects => {
                self.env_reveal_secrets = false;
                self.screen = Screen::ProjectSelector;
                self.project_selected = 0;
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
                if self.screen != Screen::Workspace && self.active_project.is_some() {
                    self.env_reveal_secrets = false;
                    self.screen = Screen::Workspace;
                }
                Vec::new()
            }
            BindableAction::Quit => {
                if self.screen != Screen::Workspace
                    && self.screen != Screen::ProjectSelector
                    && self.active_project.is_some()
                {
                    self.env_reveal_secrets = false;
                    self.screen = Screen::Workspace;
                    return Vec::new();
                }
                self.request_quit()
            }
            BindableAction::RefreshWorkspace => {
                self.refresh_workspace_from_disk();
                Vec::new()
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
                    return vec![Effect::OpenExternalEditor {
                        file: doc.abs_path.clone(),
                        line: Some(req.identity.source_line),
                    }];
                }
                Vec::new()
            }
            BindableAction::OpenFilter => {
                if self.current_inspected_bytes().is_some() {
                    self.reload_saved_filters();
                    let initial = self
                        .applied_filter
                        .as_ref()
                        .map(|f| f.expression.clone())
                        .unwrap_or_else(|| ".".to_string());
                    self.overlay = Some(Overlay::FilterEditor {
                        expression: initial,
                        save_name: String::new(),
                        editing_save_name: false,
                        saved_selected: 0,
                        focus_saved_list: false,
                        error: None,
                    });
                } else {
                    self.set_status("No response payload available to filter", true);
                }
                Vec::new()
            }
            BindableAction::ToggleFavorite => {
                self.handle_toggle_favorite();
                Vec::new()
            }
            BindableAction::TogglePrettyRaw => {
                self.response_pretty = !self.response_pretty;
                self.response_tree_mode = false;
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
                if self.response_tab == ResponseTab::Events {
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
            BindableAction::ExportResponse => {
                if self.current_inspected_bytes().is_some() {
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
                    self.set_status("No response payload available to export", true);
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
                    if self
                        .overrides
                        .reset_request(&proj.id, &self.active_env, req_id)
                    {
                        self.set_status("Reset all temporary overrides for this request", false);
                    } else {
                        self.set_status("No temporary overrides active for this request", false);
                    }
                }
                Vec::new()
            }
        }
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
                let len = self.filtered_projects().len();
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
                Panel::Request => match self.request_tab {
                    RequestTab::Params | RequestTab::Headers | RequestTab::Variables => {
                        if down {
                            self.req_row_selected = self.req_row_selected.saturating_add(1);
                        } else {
                            self.req_row_selected = self.req_row_selected.saturating_sub(1);
                        }
                    }
                    RequestTab::Body => {
                        if down {
                            self.req_body_scroll = self.req_body_scroll.saturating_add(1);
                        } else {
                            self.req_body_scroll = self.req_body_scroll.saturating_sub(1);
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
                    self.request_tab = if right {
                        self.request_tab.next()
                    } else {
                        self.request_tab.prev()
                    };
                    self.req_row_selected = 0;
                }
                Panel::Response => {
                    if self.response_tab == ResponseTab::Body && self.response_tree_mode {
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
            Screen::ProjectSelector => {
                let list = self.filtered_projects();
                if let Some((alias, _)) = list.get(self.project_selected) {
                    if let Err(e) = self.open_registered_project(alias) {
                        self.set_status(e.to_string(), true);
                    } else {
                        return vec![Effect::SaveSession];
                    }
                }
                Vec::new()
            }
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
        match self.request_tab {
            RequestTab::Params => {
                let (_, params, _) = parse_url_query_params(&eff_block.url);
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
            RequestTab::Headers => {
                if let Some(hdr) = eff_block.headers.get(self.req_row_selected) {
                    let val = if crate::redact::is_sensitive_name(&hdr.name)
                        && !self.req_reveal_secrets
                    {
                        String::new()
                    } else {
                        hdr.value.clone()
                    };
                    self.overlay = Some(Overlay::OverrideEditor {
                        target: OverrideEditTarget::Header {
                            original_name: Some(hdr.name.clone()),
                        },
                        key: hdr.name.clone(),
                        value: val,
                        editing_value: true,
                    });
                } else {
                    self.open_add_override_modal();
                }
            }
            RequestTab::Body => {
                self.overlay = Some(Overlay::OverrideEditor {
                    target: OverrideEditTarget::Body,
                    key: "body".to_string(),
                    value: eff_block.body,
                    editing_value: true,
                });
            }
            RequestTab::Variables => {
                self.open_add_override_modal();
            }
            RequestTab::Source => {}
        }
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

        if let Some(ov) = self
            .overrides
            .get_or_create_mut(&proj.id, &self.active_env, &req_id, "")
            .into()
        {
            match self.request_tab {
                RequestTab::Params => {
                    ov.query_params = None;
                    ov.url_override = None;
                }
                RequestTab::Headers => {
                    if let Some(hdr) = orig_headers.get(self.req_row_selected) {
                        ov.header_overrides.remove(&hdr.name.to_ascii_lowercase());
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
                RequestTab::Source => {}
            }
        }
        self.overrides
            .cleanup_empty(&proj.id, &self.active_env, &req_id);
        self.set_status("Reset temporary override for current tab", false);
    }

    fn initiate_execution(&mut self) -> Vec<Effect> {
        let (Some(proj), Some((doc, req))) = (self.active_project.clone(), self.selected_request())
        else {
            self.set_status("Select a request before executing", true);
            return Vec::new();
        };

        let doc = doc.clone();
        let req = req.clone();
        let request_override = self.selected_override().cloned();
        let session_vars = self
            .session_var_overrides
            .get_scope(&proj.id, &self.active_env);

        let prepared = match prepare_execution(
            &proj.id,
            Some(proj.name.clone()),
            &doc,
            &req,
            &self.active_env,
            self.project_config.as_ref(),
            Some(&self.global_envs),
            Some(&self.ctx.paths.environments_file()),
            session_vars,
            request_override.as_ref(),
            &self.effective_config,
            false,
        ) {
            Ok(p) => p,
            Err(err) => {
                self.set_status(format!("Cannot execute: {err}"), true);
                return Vec::new();
            }
        };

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

    fn cancel_selected_execution(&mut self) {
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
        } else {
            self.set_status("No active execution to cancel", false);
        }
    }

    pub fn cancel_all_active(&mut self) {
        for handle in self.cancel_handles.values() {
            handle.cancel();
        }
    }

    fn handle_toggle_favorite(&mut self) {
        match self.screen {
            Screen::ProjectSelector => {
                let list = self.filtered_projects();
                if let Some((alias, _)) = list.get(self.project_selected)
                    && let Ok(fav) = self.registry.toggle_favorite(alias)
                {
                    let _ = self.registry.save(&self.ctx.paths);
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
                    let hdrs = self.current_response_headers_display();
                    if let Some((name, val)) = hdrs.get(self.response_header_selected) {
                        return vec![Effect::CopyToClipboard {
                            label: format!("header '{name}'"),
                            text: format!("{name}: {val}"),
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
                        .map(|h| {
                            let raw = String::from_utf8_lossy(&h.value).into_owned();
                            let val = if self.response_reveal_secrets {
                                raw
                            } else {
                                redact_header_value(&h.name, &raw)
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
            None => Vec::new(),
        }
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
            status: base_detail.record.status,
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
                    status: live.status,
                    total_ms: live.total_ms,
                    headers: live
                        .response_headers
                        .iter()
                        .map(|h| {
                            (
                                h.name.clone(),
                                String::from_utf8_lossy(&h.value).into_owned(),
                            )
                        })
                        .collect(),
                    body: Some(live.retained_body.clone()),
                }
            }
            Some(InspectedResponse::Historical(curr)) => ResponseDiffSnapshot {
                label: format!("hist {}", &curr.record.id[..curr.record.id.len().min(8)]),
                status: curr.record.status,
                total_ms: curr.record.total_ms,
                headers: curr
                    .response_headers
                    .iter()
                    .map(|h| (h.name.clone(), h.value.clone()))
                    .collect(),
                body: curr.response_payload.clone(),
            },
            None => {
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
                        self.project_selected = self.project_selected.saturating_sub(1);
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
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Down => {
                    let len = self.filtered_palette_commands(&query).len();
                    if len > 0 {
                        selected = (selected + 1).min(len - 1);
                    }
                    self.overlay = Some(Overlay::CommandPalette { query, selected });
                    Vec::new()
                }
                KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                    self.overlay = Some(Overlay::CommandPalette { query, selected });
                    Vec::new()
                }
                KeyCode::Enter => {
                    let chosen = self
                        .filtered_palette_commands(&query)
                        .get(selected)
                        .map(|c| c.action);
                    if let Some(act) = chosen {
                        return self.dispatch_action(act);
                    }
                    Vec::new()
                }
                KeyCode::Backspace => {
                    query.pop();
                    selected = 0;
                    self.overlay = Some(Overlay::CommandPalette { query, selected });
                    Vec::new()
                }
                KeyCode::Char(c) => {
                    query.push(c);
                    selected = 0;
                    self.overlay = Some(Overlay::CommandPalette { query, selected });
                    Vec::new()
                }
                _ => {
                    self.overlay = Some(Overlay::CommandPalette { query, selected });
                    Vec::new()
                }
            },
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
                        return vec![Effect::RunJqFilter {
                            execution_id: exec_id,
                            expression,
                            input: bytes,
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
                KeyCode::Tab if target != OverrideEditTarget::Body => {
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
            Overlay::ExportResponse {
                mut path,
                mut error,
            } => match ev.code {
                KeyCode::Esc => Vec::new(),
                KeyCode::Enter => {
                    let target = expand_tilde(path.trim());
                    if let Some(bytes) = self.current_inspected_bytes() {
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
        }
    }

    fn commit_override_edit(&mut self, target: OverrideEditTarget, key: String, value: String) {
        let Some(proj) = self.active_project.clone() else {
            return;
        };

        if let OverrideEditTarget::SessionVar { .. } = target {
            let clean_key = key.trim().to_string();
            if !clean_key.is_empty() {
                self.session_var_overrides.set(
                    &proj.id,
                    &self.active_env,
                    clean_key.clone(),
                    value,
                );
                self.refresh_environment_inspection();
                self.set_status(
                    format!("Set temporary session variable '{clean_key}' (not persisted)"),
                    false,
                );
            }
            return;
        }

        let Some((_, req)) = self.selected_request() else {
            return;
        };
        let req_id = req.identity.stable_id.clone();
        let fp = req.identity.semantic_fingerprint.clone();
        let current_url = self
            .effective_selected_block()
            .map(|b| b.url)
            .unwrap_or_else(|| req.block.url.clone());

        let ov = self
            .overrides
            .get_or_create_mut(&proj.id, &self.active_env, &req_id, &fp);

        match target {
            OverrideEditTarget::QueryParam { index } => {
                let clean_key = key.trim().to_string();
                if clean_key.is_empty() {
                    return;
                }
                let (_, mut params, _) = parse_url_query_params(&current_url);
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
                self.set_status("Updated temporary query parameter override", false);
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
                self.set_status("Updated temporary header override", false);
            }
            OverrideEditTarget::Body => {
                ov.body_override = Some(value);
                self.set_status("Updated temporary body override", false);
            }
            OverrideEditTarget::SessionVar { .. } => {}
        }
    }

    pub fn compute_layout_for(&self, area: ratatui::layout::Rect) -> WorkspaceLayout {
        compute_workspace_layout(
            area,
            self.effective_config.layout.value,
            self.sidebar_width,
            self.request_ratio_percent,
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
            None => None,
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

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut h_chars = haystack.chars();
    for nc in needle.chars() {
        if !h_chars.any(|hc| hc == nc) {
            return false;
        }
    }
    true
}

fn point_in_rect(col: u16, row: u16, rect: ratatui::layout::Rect) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}
