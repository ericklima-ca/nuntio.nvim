use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::app::config::WorkspaceDiscoveryConfig;
use crate::app::execution::PreparedExecution;
use crate::cookies::CookieJar;
use crate::load::PreparedLoadTest;
use crate::openapi::OpenApiSpec;
use crate::resolver::PromptSpec;
use crate::transport::TransportMode;
use crate::tui::app::ActiveProject;
use crate::tui::body_editor::BodyEditorState;
use crate::tui::composer::AuthSchemeKind;
use crate::tui::diff::ResponseDiff;
use crate::tui::file_picker::FilePickerState;
use crate::tui::switcher::{DraftChoice, WorkspaceTarget};

/// Explicit interaction mode governing keyboard event routing (ADR 0010).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Insert,
    Jump,
}

impl InputMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Insert => "INSERT",
            Self::Jump => "JUMP",
        }
    }
}

/// Functional destinations exposed in the collapsible primary navigation rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDestination {
    Workspaces,
    Environments,
    History,
    Catalog,
    Sessions,
    Settings,
}

impl NavDestination {
    pub const ALL: [Self; 6] = [
        Self::Workspaces,
        Self::Environments,
        Self::History,
        Self::Catalog,
        Self::Sessions,
        Self::Settings,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Workspaces => "Workspaces",
            Self::Environments => "Environments",
            Self::History => "History",
            Self::Catalog => "Catalog",
            Self::Sessions => "Sessions",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    ProjectSelector,
    Workspace,
    Environments,
    History,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Panel {
    Workspace,
    Request,
    Response,
}

impl Panel {
    pub fn next(self) -> Self {
        match self {
            Self::Workspace => Self::Request,
            Self::Request => Self::Response,
            Self::Response => Self::Workspace,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Workspace => Self::Response,
            Self::Request => Self::Workspace,
            Self::Response => Self::Request,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestTab {
    Load,
    Params,
    Auth,
    Headers,
    Body,
    Tests,
    Variables,
    Preview,
    Source,
}

impl RequestTab {
    pub const ALL: [Self; 8] = [
        Self::Params,
        Self::Auth,
        Self::Headers,
        Self::Body,
        Self::Tests,
        Self::Variables,
        Self::Preview,
        Self::Source,
    ];

    pub const LOAD_HTTP: [Self; 9] = [
        Self::Load,
        Self::Params,
        Self::Auth,
        Self::Headers,
        Self::Body,
        Self::Tests,
        Self::Variables,
        Self::Preview,
        Self::Source,
    ];

    pub const LOAD_PLAN: [Self; 3] = [Self::Load, Self::Variables, Self::Source];

    pub const GRPC: [Self; 6] = [
        Self::Headers,
        Self::Body,
        Self::Tests,
        Self::Variables,
        Self::Preview,
        Self::Source,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Load => "Load",
            Self::Params => "Params",
            Self::Auth => "Auth",
            Self::Headers => "Headers",
            Self::Body => "Body",
            Self::Tests => "Tests",
            Self::Variables => "Variables",
            Self::Preview => "Preview",
            Self::Source => "Source",
        }
    }

    pub fn title_for(self, is_grpc: bool) -> &'static str {
        if is_grpc && self == Self::Headers {
            "Metadata"
        } else {
            self.title()
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "load" => Some(Self::Load),
            "params" => Some(Self::Params),
            "auth" => Some(Self::Auth),
            "headers" => Some(Self::Headers),
            "body" => Some(Self::Body),
            "tests" => Some(Self::Tests),
            "variables" => Some(Self::Variables),
            "preview" => Some(Self::Preview),
            "source" => Some(Self::Source),
            _ => None,
        }
    }

    pub fn next_in(self, tabs: &[Self]) -> Self {
        let idx = tabs.iter().position(|t| *t == self).unwrap_or(0);
        tabs[(idx + 1) % tabs.len()]
    }

    pub fn prev_in(self, tabs: &[Self]) -> Self {
        let idx = tabs.iter().position(|t| *t == self).unwrap_or(0);
        tabs[(idx + tabs.len() - 1) % tabs.len()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadResponseTab {
    Summary,
    Scenarios,
    Errors,
}

impl LoadResponseTab {
    pub const BASE: [Self; 2] = [Self::Summary, Self::Errors];
    pub const WITH_SCENARIOS: [Self; 3] = [Self::Summary, Self::Scenarios, Self::Errors];

    pub fn title(self) -> &'static str {
        match self {
            Self::Summary => "Summary",
            Self::Scenarios => "Scenarios",
            Self::Errors => "Errors",
        }
    }

    pub fn next(self, has_scenarios: bool) -> Self {
        let tabs: &[Self] = if has_scenarios {
            &Self::WITH_SCENARIOS
        } else {
            &Self::BASE
        };
        let idx = tabs.iter().position(|t| *t == self).unwrap_or(0);
        tabs[(idx + 1) % tabs.len()]
    }

    pub fn prev(self, has_scenarios: bool) -> Self {
        let tabs: &[Self] = if has_scenarios {
            &Self::WITH_SCENARIOS
        } else {
            &Self::BASE
        };
        let idx = tabs.iter().position(|t| *t == self).unwrap_or(0);
        tabs[(idx + tabs.len() - 1) % tabs.len()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadOptionField {
    Requests,
    Concurrency,
    Duration,
    Timeout,
}

impl LoadOptionField {
    pub const ALL: [Self; 4] = [
        Self::Requests,
        Self::Concurrency,
        Self::Duration,
        Self::Timeout,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Requests => "Iterations",
            Self::Concurrency => "Concurrency",
            Self::Duration => "Duration",
            Self::Timeout => "Timeout",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseTab {
    Body,
    Headers,
    Stats,
    Tests,
    History,
    Events,
}

impl ResponseTab {
    pub const BASE: [Self; 5] = [
        Self::Body,
        Self::Headers,
        Self::Stats,
        Self::Tests,
        Self::History,
    ];
    pub const WITH_SSE: [Self; 6] = [
        Self::Body,
        Self::Headers,
        Self::Stats,
        Self::Tests,
        Self::History,
        Self::Events,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Body => "Body",
            Self::Headers => "Headers",
            Self::Stats => "Stats",
            Self::Tests => "Tests",
            Self::History => "History",
            Self::Events => "Events",
        }
    }

    pub fn title_for(self, is_grpc: bool) -> &'static str {
        if is_grpc && self == Self::Headers {
            "Metadata"
        } else {
            self.title()
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "body" => Some(Self::Body),
            "headers" => Some(Self::Headers),
            "stats" => Some(Self::Stats),
            "tests" => Some(Self::Tests),
            "history" => Some(Self::History),
            "events" => Some(Self::Events),
            _ => None,
        }
    }

    pub fn next(self, has_events: bool) -> Self {
        let tabs: &[Self] = if has_events {
            &Self::WITH_SSE
        } else {
            &Self::BASE
        };
        let idx = tabs.iter().position(|t| *t == self).unwrap_or(0);
        tabs[(idx + 1) % tabs.len()]
    }

    pub fn prev(self, has_events: bool) -> Self {
        let tabs: &[Self] = if has_events {
            &Self::WITH_SSE
        } else {
            &Self::BASE
        };
        let idx = tabs.iter().position(|t| *t == self).unwrap_or(0);
        tabs[(idx + tabs.len() - 1) % tabs.len()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputPurpose {
    ProjectSearch,
    WorkspaceSearch,
    ResponseSearch,
    HistorySearch,
    EventSearch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverrideEditTarget {
    QueryParam { index: Option<usize> },
    Header { original_name: Option<String> },
    Body,
    SessionVar { original_key: Option<String> },
    LoadOption(LoadOptionField),
    Assertion { index: Option<usize> },
    Auth { scheme: AuthSchemeKind },
    RequestName,
}

/// Interactive contextual overlays (confirmations, forms, command palette, fuzzy finder, diff, help).
pub enum Overlay {
    ConfirmExecute {
        reason: String,
        method: String,
        sanitized_url: String,
        environment: String,
        transport: String,
        source: String,
        /// Conservative default: `false` -> Cancel button focused!
        execute_focused: bool,
        prepared: Box<PreparedExecution>,
    },
    ConfirmRemoveProject {
        alias: String,
        name: String,
        path: String,
        confirm_focused: bool,
    },
    ConfirmDeleteWorkspace {
        slug: String,
        name: String,
        /// `None` if its files could not be read.
        saved_requests: Option<usize>,
        draft_count: usize,
        /// Conservative default: `false` -> Cancel focused!
        confirm_focused: bool,
    },
    RenameWorkspace {
        target: WorkspaceTarget,
        name: String,
        error: Option<String>,
    },
    ConfirmQuitActive {
        active_count: usize,
        confirm_focused: bool,
    },
    ConfirmChain {
        prereq_labels: Vec<String>,
        target_label: String,
        /// Conservative default: `false` -> Cancel focused (never silently executes dependencies!)
        execute_focused: bool,
        prereq_block_indices: Vec<usize>,
        target_block_index: usize,
        doc_abs_path: PathBuf,
    },
    PromptVariables {
        specs: Vec<PromptSpec>,
        values: Vec<String>,
        focused: usize,
        error: Option<String>,
    },
    ActiveExecutions {
        selected: usize,
    },
    CookieJar {
        path: PathBuf,
        scope_label: String,
        legacy_jar_exists: bool,
        jar: CookieJar,
        selected: usize,
        reveal_values: bool,
        filter: String,
        filtering: bool,
    },
    ConfirmLoadTest {
        request_id: String,
        title: String,
        plan_summary: String,
        data_summary: Option<String>,
        environment: String,
        /// Conservative default: `false` -> Cancel focused!
        execute_focused: bool,
        prepared: Box<PreparedLoadTest>,
    },
    OpenApiExplorer {
        spec: Box<OpenApiSpec>,
        query: String,
        selected: usize,
        detail_scroll: usize,
    },
    OpenApiImport {
        input: String,
        loading: bool,
        error: Option<String>,
    },
    AddProject {
        alias: String,
        path: String,
        name: String,
        env: String,
        focused_field: usize,
        error: Option<String>,
    },
    FuzzyFinder {
        query: String,
        selected: usize,
    },
    CommandPalette {
        query: String,
        selected: usize,
        category_index: usize,
        shortcuts_only: bool,
        context: crate::tui::registry::ActionContext,
    },
    FilterEditor {
        expression: String,
        save_name: String,
        editing_save_name: bool,
        saved_selected: usize,
        focus_saved_list: bool,
        error: Option<String>,
    },
    OverrideEditor {
        target: OverrideEditTarget,
        key: String,
        value: String,
        editing_value: bool,
    },
    BodyEditor(Box<BodyEditorState>),
    FilePicker(Box<FilePickerState>),
    NewRequest {
        /// `false` = Quick Request (Method + URL + Name), `true` = Paste cURL command
        curl_mode: bool,
        method_idx: usize,
        preset_idx: usize,
        bearer_auth: bool,
        url: String,
        name: String,
        curl_input: String,
        focused_field: usize,
        error: Option<String>,
    },
    ExportResponse {
        path: String,
        error: Option<String>,
    },
    DiffViewer {
        diff: ResponseDiff,
        scroll: usize,
    },
    Help {
        scroll: usize,
    },
    MethodPicker {
        selected: usize,
    },
    SaveRequestAs {
        name: String,
        file_name: String,
        save_to_personal: bool,
        focused_field: usize,
        error: Option<String>,
    },
    SaveConflict {
        file_path: PathBuf,
        request_id: String,
        reason: String,
        disk_excerpt: String,
        local_excerpt: String,
        /// Conservative default `0` = Cancel, `1` = Reload source, `2` = Save as new request.
        selected_choice: usize,
    },
    ConfirmCloseTab {
        tab_index: usize,
        request_title: String,
        /// Conservative default `0` = Cancel, `1` = Save & Close, `2` = Discard & Close.
        selected_choice: usize,
    },
    CreatePersonalWorkspace {
        name: String,
        error: Option<String>,
        /// When set, the new workspace receives the active workspace's drafts and this one is
        /// opened afterwards. Otherwise the new workspace itself is opened.
        then_open: Option<WorkspaceTarget>,
    },
    /// Leaving a workspace that has unsaved drafts. No choice discards anything.
    ConfirmSwitchWorkspace {
        target: WorkspaceTarget,
        draft_count: usize,
        choices: &'static [DraftChoice],
        selected: usize,
    },
}

/// Side-effect commands returned by `TuiApp` state transitions for the runtime loop to execute.
/// Keeps `TuiApp` pure, deterministic, and directly testable without real terminals or networks.
pub enum Effect {
    StartExecution(Box<PreparedExecution>),
    StartLoadTest {
        run_id: u64,
        prepared: Box<PreparedLoadTest>,
        cancel: crate::executor::CancelHandle,
    },
    RunJqFilter {
        seq: u64,
        execution_id: String,
        expression: String,
        input: Vec<u8>,
        debounce_ms: u64,
    },
    OpenExternalEditor {
        file: PathBuf,
        line: Option<usize>,
    },
    EditTempBodyInEditor {
        initial_body: String,
    },
    StartAsyncWorkspaceLoad {
        load_id: u64,
        project: ActiveProject,
        discovery_cfg: Option<WorkspaceDiscoveryConfig>,
        transport: TransportMode,
        cancel: Arc<AtomicBool>,
    },
    CopyToClipboard {
        label: String,
        text: String,
    },
    FetchOpenApiSpec {
        url: String,
    },
    SaveSession,
    Quit {
        cancel_active: bool,
    },
}
