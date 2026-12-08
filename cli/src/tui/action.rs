use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::app::config::WorkspaceDiscoveryConfig;
use crate::app::execution::PreparedExecution;
use crate::cookies::CookieJar;
use crate::load::{LoadProgressUpdate, PreparedLoadTest};
use crate::openapi::OpenApiSpec;
use crate::resolver::PromptSpec;
use crate::transport::TransportMode;
use crate::tui::app::ActiveProject;
use crate::tui::body_editor::BodyEditorState;
use crate::tui::diff::ResponseDiff;
use crate::tui::file_picker::FilePickerState;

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
    Params,
    Headers,
    Body,
    Variables,
    Preview,
    Source,
}

impl RequestTab {
    pub const ALL: [Self; 6] = [
        Self::Params,
        Self::Headers,
        Self::Body,
        Self::Variables,
        Self::Preview,
        Self::Source,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Params => "Params",
            Self::Headers => "Headers",
            Self::Body => "Body",
            Self::Variables => "Variables",
            Self::Preview => "Preview",
            Self::Source => "Source",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "params" => Some(Self::Params),
            "headers" => Some(Self::Headers),
            "body" => Some(Self::Body),
            "variables" => Some(Self::Variables),
            "preview" => Some(Self::Preview),
            "source" => Some(Self::Source),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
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
        jar: CookieJar,
        selected: usize,
        reveal_values: bool,
        filter: String,
        filtering: bool,
    },
    ConfirmLoadTest {
        title: String,
        plan_summary: String,
        data_summary: Option<String>,
        environment: String,
        /// Conservative default: `false` -> Cancel focused!
        execute_focused: bool,
        prepared: Box<PreparedLoadTest>,
    },
    LoadRunner {
        run_id: u64,
        latest: Box<LoadProgressUpdate>,
        scroll: usize,
        last_prepared: Box<PreparedLoadTest>,
    },
    OpenApiExplorer {
        spec: Box<OpenApiSpec>,
        query: String,
        selected: usize,
        detail_scroll: usize,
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
    SaveSession,
    Quit {
        cancel_active: bool,
    },
}
