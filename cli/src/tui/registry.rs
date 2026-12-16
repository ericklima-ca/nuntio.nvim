//! Unified Contextual Action Registry for Nuntio TUI 2.0.
//!
//! - Single authoritative catalog of actions shared by the searchable Command Palette
//!   (`Nuntio Commands`), searchable Keyboard Shortcuts mode (`?`), keyboard shortcuts,
//!   and mouse controls.
//! - Captures an immutable [`ActionContext`] snapshot on invocation so executing an action
//!   always targets the originating workspace, environment, and request.
//! - Provides explicit `(available, reason)` checks so unavailable contextual actions
//!   remain discoverable (dimmed with a clear warning reason) without executing.
//! - Implements a 4-tier fuzzy scorer (prefix > substring > multi-token AND >
//!   streak-weighted subsequence) with clean flat ranked results while typing.

use crate::tui::action::{Panel, Screen};
use crate::tui::app::TuiApp;
use crate::tui::glyphs::Glyph;
use crate::tui::keybindings::BindableAction;

/// Semantic category for grouping and `Ctrl+G` category filtering in the palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ActionCategory {
    Request,
    Response,
    Workspace,
    Environment,
    Sessions,
    History,
    Application,
}

impl ActionCategory {
    pub const ALL: [Self; 7] = [
        Self::Request,
        Self::Response,
        Self::Workspace,
        Self::Environment,
        Self::Sessions,
        Self::History,
        Self::Application,
    ];

    pub const fn header(self) -> &'static str {
        match self {
            Self::Request => "REQUEST",
            Self::Response => "RESPONSE",
            Self::Workspace => "WORKSPACE",
            Self::Environment => "ENVIRONMENT",
            Self::Sessions => "SESSIONS",
            Self::History => "HISTORY",
            Self::Application => "APPLICATION",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Request => "Request",
            Self::Response => "Response",
            Self::Workspace => "Workspace",
            Self::Environment => "Environment",
            Self::Sessions => "Sessions",
            Self::History => "History",
            Self::Application => "Application",
        }
    }
}

/// Primary UI scope where an action is contextually prioritized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActionScope {
    Global,
    WorkspaceTree,
    RequestComposer,
    ResponseInspector,
    EnvironmentView,
    HistoryView,
}

/// Availability rule evaluated against the captured [`ActionContext`] and [`TuiApp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionAvailability {
    Always,
    HasWorkspace,
    HasSelectedRequest,
    HasResponse,
    HasActiveExecution,
    HasModifiedRequest,
    HasOpenTab,
    HasDrafts,
}

/// Immutable snapshot of application focus & identity captured when the palette opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionContext {
    pub screen: Screen,
    pub focused_panel: Panel,
    pub workspace_id: Option<String>,
    pub environment: String,
    pub request_id: Option<String>,
    pub active_tab_index: Option<usize>,
    pub execution_id: Option<String>,
}

impl ActionContext {
    pub fn capture(app: &TuiApp) -> Self {
        let execution_id = app.current_inspected_live().map(|e| e.snapshot.id.clone());
        let active_tab_index = if app.tab_bar.is_empty() {
            None
        } else {
            Some(app.tab_bar.active_index)
        };
        Self {
            screen: app.screen,
            focused_panel: app.focused_panel,
            workspace_id: app.active_project.as_ref().map(|p| p.id.clone()),
            environment: app.active_env.clone(),
            request_id: app.selected_request_id.clone(),
            active_tab_index,
            execution_id,
        }
    }

    /// Active contextual scope derived from the screen & focused panel at invocation time.
    pub fn active_scope(&self) -> ActionScope {
        match self.screen {
            Screen::Workspace => match self.focused_panel {
                Panel::Workspace => ActionScope::WorkspaceTree,
                Panel::Request => ActionScope::RequestComposer,
                Panel::Response => ActionScope::ResponseInspector,
            },
            Screen::Environments => ActionScope::EnvironmentView,
            Screen::History => ActionScope::HistoryView,
            Screen::ProjectSelector | Screen::Settings => ActionScope::Global,
        }
    }

    /// Human-readable active pane label displayed in the palette title (`Nuntio Commands · <Pane>`).
    pub fn pane_label(&self) -> &'static str {
        match self.screen {
            Screen::Workspace => match self.focused_panel {
                Panel::Workspace => "Workspace",
                Panel::Request => "Request",
                Panel::Response => "Response",
            },
            Screen::Environments => "Environments",
            Screen::History => "History",
            Screen::ProjectSelector => "Workspaces",
            Screen::Settings => "Settings",
        }
    }

    /// Preferred category promoted first when browsing all commands with an empty query.
    pub fn preferred_category(&self) -> ActionCategory {
        match self.screen {
            Screen::Workspace => match self.focused_panel {
                Panel::Workspace => ActionCategory::Workspace,
                Panel::Request => ActionCategory::Request,
                Panel::Response => ActionCategory::Response,
            },
            Screen::Environments => ActionCategory::Environment,
            Screen::History => ActionCategory::History,
            Screen::ProjectSelector => ActionCategory::Workspace,
            Screen::Settings => ActionCategory::Application,
        }
    }
}

/// Authoritative action specification in the unified registry.
#[derive(Debug, Clone, Copy)]
pub struct ActionSpec {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub aliases: &'static [&'static str],
    pub glyph: Glyph,
    pub category: ActionCategory,
    pub scope: ActionScope,
    pub availability: ActionAvailability,
    pub bindable: BindableAction,
    pub requires_confirmation: bool,
}

impl ActionSpec {
    /// Strict availability check returning `(is_available, reason_if_unavailable)`.
    pub fn availability_status(
        &self,
        ctx: &ActionContext,
        app: &TuiApp,
    ) -> (bool, Option<&'static str>) {
        match self.availability {
            ActionAvailability::Always => (true, None),
            ActionAvailability::HasWorkspace => {
                if ctx.workspace_id.is_some() && app.workspace.is_some() {
                    (true, None)
                } else {
                    (false, Some("Open a workspace or project first"))
                }
            }
            ActionAvailability::HasSelectedRequest => {
                if ctx.request_id.is_some() && app.selected_request().is_some() {
                    (true, None)
                } else {
                    (false, Some("Select or create a request first"))
                }
            }
            ActionAvailability::HasResponse => {
                if app.inspected_response.is_some() || ctx.execution_id.is_some() {
                    (true, None)
                } else {
                    (false, Some("Execute a request first to inspect a response"))
                }
            }
            ActionAvailability::HasActiveExecution => {
                if app.active_execution_count() > 0 {
                    (true, None)
                } else {
                    (false, Some("No active request execution to cancel"))
                }
            }
            ActionAvailability::HasModifiedRequest => {
                let is_mod = ctx.request_id.as_deref().is_some_and(|id| {
                    matches!(
                        app.request_lifecycle_state_for(id),
                        crate::tui::composer::RequestLifecycleState::Modified
                            | crate::tui::composer::RequestLifecycleState::Temporary
                            | crate::tui::composer::RequestLifecycleState::Conflict
                    )
                });
                if is_mod {
                    (true, None)
                } else {
                    (
                        false,
                        Some("No unsaved modifications on the active request"),
                    )
                }
            }
            ActionAvailability::HasOpenTab => {
                if !app.tab_bar.is_empty() {
                    (true, None)
                } else {
                    (false, Some("No open request tab to close"))
                }
            }
            ActionAvailability::HasDrafts => {
                if !app.scratchpad_snippets.is_empty() {
                    (true, None)
                } else {
                    (false, Some("No temporary drafts in this workspace"))
                }
            }
        }
    }

    pub fn is_available(&self, ctx: &ActionContext, app: &TuiApp) -> bool {
        self.availability_status(ctx, app).0
    }

    pub fn shortcut_label(&self, app: &TuiApp) -> String {
        app.keymap.key_for(self.bindable).unwrap_or_default()
    }
}

/// Single source of truth for all user-facing Nuntio workbench actions.
pub const ACTION_REGISTRY: &[ActionSpec] = &[
    // ── REQUEST ────────────────────────────────────────────────────────────
    ActionSpec {
        id: "request.send",
        title: "Send request",
        description: "Execute the active request explicitly",
        aliases: &["run", "execute", "fire", "send"],
        glyph: Glyph::Send,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::ExecuteRequest,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.save",
        title: "Save request",
        description: "Save draft edits losslessly back to its .http source file",
        aliases: &["persist", "write", "commit", "http"],
        glyph: Glyph::Save,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::SaveRequest,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.new",
        title: "New request",
        description: "Open a blank request draft tab and focus the URL bar",
        aliases: &["create", "tab", "blank", "scratchpad"],
        glyph: Glyph::NewRequest,
        category: ActionCategory::Request,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::Always,
        bindable: BindableAction::NewRequestTab,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.import_curl",
        title: "Import cURL",
        description: "Paste a cURL command (parsed safely as data) into a draft",
        aliases: &["curl", "paste", "scratchpad", "import"],
        glyph: Glyph::ImportCurl,
        category: ActionCategory::Request,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::Always,
        bindable: BindableAction::NewScratchpadRequest,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.edit_url",
        title: "Edit request URL",
        description: "Focus the inline composer URL field with {{var}} completion",
        aliases: &["url", "endpoint", "address", "uri"],
        glyph: Glyph::Edit,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::EditUrl,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.select_method",
        title: "Change HTTP / gRPC method",
        description: "Choose GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS, or GRPC",
        aliases: &["method", "verb", "get", "post", "put", "delete", "grpc"],
        glyph: Glyph::Method,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::SelectMethod,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.open_source",
        title: "Open HTTP source",
        description: "Open the authoritative .http file at this request in $EDITOR",
        aliases: &["source", "editor", "file", "nvim", "vim", "edit"],
        glyph: Glyph::Source,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::EditSource,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.copy_curl",
        title: "Copy as cURL",
        description: "Copy the effective request as a masked cURL command",
        aliases: &["curl", "export", "clipboard", "share"],
        glyph: Glyph::Copy,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::CopyAsCurl,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.edit_body",
        title: "Edit request body",
        description: "Open the syntax-highlighted in-TUI request body editor",
        aliases: &["body", "json", "payload", "editor"],
        glyph: Glyph::Edit,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::EditBody,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.edit_body_external",
        title: "Edit request body in $EDITOR",
        description: "Edit the temporary request body payload in your external editor",
        aliases: &["body", "external", "editor", "vim"],
        glyph: Glyph::Source,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::EditBodyExternal,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.attach_file",
        title: "Attach upload file",
        description: "Pick a file for multipart upload or file-backed request body",
        aliases: &["file", "upload", "multipart", "attach"],
        glyph: Glyph::Attach,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::AttachUploadFile,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.cancel",
        title: "Cancel active execution",
        description: "Abort the currently running HTTP, gRPC, SSE, or load execution",
        aliases: &["stop", "abort", "kill", "stream"],
        glyph: Glyph::Cancel,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasActiveExecution,
        bindable: BindableAction::CancelExecution,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.toggle_favorite",
        title: "Toggle favorite",
        description: "Star or unstar the selected request or workspace",
        aliases: &["star", "pin", "bookmark", "favorite"],
        glyph: Glyph::Favorite,
        category: ActionCategory::Request,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::ToggleFavorite,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.close_tab",
        title: "Close active request tab",
        description: "Close the current tab (prompts if unsaved changes exist)",
        aliases: &["tab", "close", "dismiss"],
        glyph: Glyph::Close,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasOpenTab,
        bindable: BindableAction::CloseRequestTab,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.reset_overrides",
        title: "Reset all temporary overrides",
        description: "Discard unsaved in-memory edits for the active request",
        aliases: &["discard", "revert", "undo", "reset", "clean"],
        glyph: Glyph::Reset,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasModifiedRequest,
        bindable: BindableAction::ResetAllOverrides,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "request.run_load_test",
        title: "Run load benchmark",
        description: "Configure and run a # @load or # @scenario benchmark",
        aliases: &["load", "benchmark", "perf", "stress", "scenario"],
        glyph: Glyph::LoadTest,
        category: ActionCategory::Request,
        scope: ActionScope::RequestComposer,
        availability: ActionAvailability::HasSelectedRequest,
        bindable: BindableAction::RunLoadTest,
        requires_confirmation: true,
    },
    // ── RESPONSE ───────────────────────────────────────────────────────────
    ActionSpec {
        id: "response.filter_jq",
        title: "Filter response with jq",
        description: "Open live jq / JSONPath filtering on the active response",
        aliases: &["jq", "filter", "query", "jsonpath"],
        glyph: Glyph::Filter,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::OpenFilter,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "response.compare",
        title: "Compare with previous response",
        description: "Diff the current response against an earlier execution in history",
        aliases: &["diff", "compare", "regression", "history"],
        glyph: Glyph::Compare,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::CompareHistory,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "response.copy",
        title: "Copy response or value",
        description: "Copy the focused response body, JSON node, or header value",
        aliases: &["yank", "clipboard", "copy"],
        glyph: Glyph::Copy,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::CopyContextual,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "response.export",
        title: "Export response body",
        description: "Write the raw response payload safely to a file on disk",
        aliases: &["export", "download", "save", "file"],
        glyph: Glyph::Export,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::ExportResponse,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "response.toggle_pretty",
        title: "Toggle pretty / raw JSON",
        description: "Switch between formatted pretty JSON and raw wire text",
        aliases: &["pretty", "raw", "format", "json"],
        glyph: Glyph::Source,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::TogglePrettyRaw,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "response.toggle_tree",
        title: "Toggle JSON tree view",
        description: "Explore structured JSON interactively with collapsible nodes",
        aliases: &["tree", "json", "fold", "explore"],
        glyph: Glyph::FolderOpen,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::ToggleJsonTree,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "response.toggle_table",
        title: "Toggle JSON table view",
        description: "Render JSON object arrays as a tabular grid",
        aliases: &["table", "grid", "columns", "json"],
        glyph: Glyph::ApiCatalog,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::ToggleJsonTable,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "response.toggle_wrap",
        title: "Toggle line wrap",
        description: "Wrap or scroll long lines horizontally in the response viewer",
        aliases: &["wrap", "lines", "scroll"],
        glyph: Glyph::LayoutStacked,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::ToggleWrap,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "response.toggle_follow_tail",
        title: "Toggle SSE follow-tail",
        description: "Auto-scroll incoming Server-Sent Events as they arrive",
        aliases: &["sse", "stream", "tail", "follow"],
        glyph: Glyph::Streaming,
        category: ActionCategory::Response,
        scope: ActionScope::ResponseInspector,
        availability: ActionAvailability::HasResponse,
        bindable: BindableAction::ToggleFollowTail,
        requires_confirmation: false,
    },
    // ── WORKSPACE ──────────────────────────────────────────────────────────
    ActionSpec {
        id: "workspace.find_request",
        title: "Find request in workspace",
        description: "Fuzzy-search requests across all collections in this workspace",
        aliases: &["fuzzy", "search", "find", "goto", "jump"],
        glyph: Glyph::Search,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::HasWorkspace,
        bindable: BindableAction::FuzzyFindRequest,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "workspace.switch",
        title: "Switch workspace",
        description: "Open Welcome & Workspaces switcher (Personal & Git projects)",
        aliases: &["projects", "welcome", "switch", "open"],
        glyph: Glyph::Workspaces,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::Always,
        bindable: BindableAction::OpenProjects,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "workspace.open_personal",
        title: "Open Personal workspace",
        description: "Switch immediately to the Nuntio-managed Personal workspace",
        aliases: &["personal", "local", "standalone"],
        glyph: Glyph::FolderOpen,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::Always,
        bindable: BindableAction::OpenPersonalWorkspace,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "workspace.create_personal",
        title: "Create Personal workspace",
        description: "Create a new Nuntio-managed local workspace with .http files",
        aliases: &["new", "personal", "create", "workspace"],
        glyph: Glyph::Plus,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::Always,
        bindable: BindableAction::CreatePersonalWorkspace,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "workspace.openapi",
        title: "Browse OpenAPI catalog",
        description: "Explore OpenAPI / Swagger endpoints and generate HTTP drafts",
        aliases: &["openapi", "swagger", "catalog", "spec", "schema"],
        glyph: Glyph::ApiCatalog,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::Always,
        bindable: BindableAction::OpenOpenApiExplorer,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "workspace.import_openapi",
        title: "Import OpenAPI spec (file or URL)",
        description: "Load an OpenAPI 3.x or Swagger 2.0 spec from a local path or http(s) URL",
        aliases: &[
            "openapi", "swagger", "import", "url", "spec", "schema", "catalog",
        ],
        glyph: Glyph::ApiCatalog,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::Always,
        bindable: BindableAction::ImportOpenApiSpec,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "workspace.clear_drafts",
        title: "Clear temporary drafts",
        description: "Remove all unsaved Scratchpad drafts for the active workspace",
        aliases: &["drafts", "scratchpad", "clear", "discard", "temp"],
        glyph: Glyph::Delete,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::HasDrafts,
        bindable: BindableAction::ClearDrafts,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "workspace.refresh",
        title: "Reload workspace from disk",
        description: "Re-scan .http files and environment definitions from disk",
        aliases: &["refresh", "reload", "rescan", "sync"],
        glyph: Glyph::Refresh,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::HasWorkspace,
        bindable: BindableAction::RefreshWorkspace,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "workspace.toggle_auto_reload",
        title: "Toggle auto-reload on file changes",
        description: "Automatically refresh workspace tree when external edits occur",
        aliases: &["watch", "auto", "reload", "external"],
        glyph: Glyph::Refresh,
        category: ActionCategory::Workspace,
        scope: ActionScope::WorkspaceTree,
        availability: ActionAvailability::HasWorkspace,
        bindable: BindableAction::ToggleAutoReload,
        requires_confirmation: false,
    },
    // ── ENVIRONMENT ────────────────────────────────────────────────────────
    ActionSpec {
        id: "environment.manage",
        title: "Switch / inspect environment",
        description: "Switch active profile and inspect variable provenance & shadowing",
        aliases: &["env", "variables", "profiles", "provenance", "dotenv"],
        glyph: Glyph::Environments,
        category: ActionCategory::Environment,
        scope: ActionScope::EnvironmentView,
        availability: ActionAvailability::Always,
        bindable: BindableAction::OpenEnvironments,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "environment.reveal_secrets",
        title: "Temporarily reveal / mask secrets",
        description: "Toggle masked display of sensitive values in the current view",
        aliases: &["secret", "mask", "reveal", "token", "password"],
        glyph: Glyph::Protected,
        category: ActionCategory::Environment,
        scope: ActionScope::EnvironmentView,
        availability: ActionAvailability::Always,
        bindable: BindableAction::ToggleRevealSecrets,
        requires_confirmation: false,
    },
    // ── SESSIONS ───────────────────────────────────────────────────────────
    ActionSpec {
        id: "sessions.cookies",
        title: "Manage cookies & sessions",
        description: "Inspect or clear workspace/environment-isolated cookie jars",
        aliases: &["cookie", "jar", "session", "auth"],
        glyph: Glyph::Sessions,
        category: ActionCategory::Sessions,
        scope: ActionScope::Global,
        availability: ActionAvailability::Always,
        bindable: BindableAction::OpenCookieJar,
        requires_confirmation: false,
    },
    // ── HISTORY ────────────────────────────────────────────────────────────
    ActionSpec {
        id: "history.browse",
        title: "Browse execution history",
        description: "Search, filter, inspect, and replay past SQLite executions",
        aliases: &["history", "executions", "log", "replay"],
        glyph: Glyph::History,
        category: ActionCategory::History,
        scope: ActionScope::HistoryView,
        availability: ActionAvailability::Always,
        bindable: BindableAction::OpenHistory,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "history.active_executions",
        title: "Open active requests drawer",
        description: "Inspect or cancel in-flight requests and live SSE/gRPC streams",
        aliases: &["active", "running", "streams", "inflight"],
        glyph: Glyph::Streaming,
        category: ActionCategory::History,
        scope: ActionScope::HistoryView,
        availability: ActionAvailability::Always,
        bindable: BindableAction::OpenActiveExecutions,
        requires_confirmation: false,
    },
    // ── APPLICATION ────────────────────────────────────────────────────────
    ActionSpec {
        id: "application.jump_mode",
        title: "Jump mode",
        description: "Display keyboard hints over visible regions for 1-key focus",
        aliases: &["jump", "easymotion", "vimium", "focus", "hints"],
        glyph: Glyph::Jump,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::HasWorkspace,
        bindable: BindableAction::EnterJumpMode,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.toggle_sidebar",
        title: "Toggle workspace sidebar",
        description: "Enter or exit distraction-free mode by hiding the workspace tree",
        aliases: &["sidebar", "distraction", "hide", "tree", "layout"],
        glyph: Glyph::Sidebar,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::HasWorkspace,
        bindable: BindableAction::ToggleSidebar,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.toggle_layout",
        title: "Switch Stacked / Side-by-Side layout",
        description: "Toggle between vertical stacked and wide side-by-side panes",
        aliases: &["layout", "orientation", "stacked", "side", "split"],
        glyph: Glyph::LayoutSideBySide,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::HasWorkspace,
        bindable: BindableAction::ToggleLayoutOrientation,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.toggle_nav_rail",
        title: "Toggle navigation rail",
        description: "Collapse or expand the left primary navigation rail",
        aliases: &["rail", "nav", "chrome", "collapse"],
        glyph: Glyph::Workspaces,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::Always,
        bindable: BindableAction::ToggleNavRail,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.toggle_zoom",
        title: "Maximize focused panel",
        description: "Expand the active panel to focus mode and restore with z",
        aliases: &["zoom", "maximize", "focus", "fullscreen"],
        glyph: Glyph::Zoom,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::HasWorkspace,
        bindable: BindableAction::ToggleZoomPanel,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.cycle_icon_mode",
        title: "Cycle icon mode (Nerd / Unicode / ASCII / None)",
        description: "Switch centralized glyph rendering mode live",
        aliases: &["icons", "glyphs", "nerd", "unicode", "ascii", "none"],
        glyph: Glyph::Actions,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::Always,
        bindable: BindableAction::ToggleIconMode,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.cycle_theme",
        title: "Cycle color theme",
        description: "Switch between Default Dark, Light, Terminal ANSI, and High Contrast",
        aliases: &["theme", "colors", "dark", "light", "contrast"],
        glyph: Glyph::Theme,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::Always,
        bindable: BindableAction::CycleTheme,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.toggle_transport",
        title: "Switch HTTP transport (Native <-> Curl)",
        description: "Toggle execution transport between native Rust HTTP and curl",
        aliases: &["transport", "native", "curl", "http"],
        glyph: Glyph::Transport,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::Always,
        bindable: BindableAction::ToggleTransport,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.settings",
        title: "Open settings & configuration",
        description: "Inspect configuration provenance, security policies, and storage paths",
        aliases: &["settings", "config", "preferences", "paths", "storage"],
        glyph: Glyph::Settings,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::Always,
        bindable: BindableAction::OpenSettings,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.help",
        title: "Keyboard shortcuts",
        description: "Search commands with an active keyboard shortcut",
        aliases: &["help", "shortcuts", "keys", "cheatsheet"],
        glyph: Glyph::Help,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::Always,
        bindable: BindableAction::Help,
        requires_confirmation: false,
    },
    ActionSpec {
        id: "application.quit",
        title: "Quit Nuntio",
        description: "Persist session state safely and exit the application",
        aliases: &["quit", "exit", "close"],
        glyph: Glyph::Quit,
        category: ActionCategory::Application,
        scope: ActionScope::Global,
        availability: ActionAvailability::Always,
        bindable: BindableAction::Quit,
        requires_confirmation: false,
    },
];

/// A single resolved entry ready for palette rendering or execution.
#[derive(Debug, Clone)]
pub struct ResolvedPaletteItem {
    pub spec: &'static ActionSpec,
    pub section: &'static str,
    pub shortcut: String,
    pub available: bool,
    pub unavailable_reason: Option<&'static str>,
}

/// Look up an action specification by stable dot-namespaced identifier.
pub fn find_action_by_id(id: &str) -> Option<&'static ActionSpec> {
    ACTION_REGISTRY.iter().find(|spec| spec.id == id)
}

/// Four-tier fuzzy scorer:
/// 1. Exact prefix match (`1000 - len`)
/// 2. Contiguous substring match (`600 - pos*2 - len`)
/// 3. Multi-token AND match across whitespace-separated words (`500 - sum(pos)`)
/// 4. Ordered character subsequence with consecutive streak bonus
pub fn fuzzy_score(query: &str, text: &str) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(1);
    }
    let t = text.to_ascii_lowercase();

    if t.starts_with(&q) {
        return Some(1000 - t.len() as i32);
    }
    if let Some(pos) = t.find(&q) {
        return Some(600 - (pos as i32) * 2 - t.len() as i32);
    }
    if q.contains(' ') {
        let mut score = 500i32;
        let mut matched_any = false;
        for tok in q.split_whitespace() {
            matched_any = true;
            let pos = t.find(tok)?;
            score -= pos as i32;
        }
        if matched_any {
            return Some(score);
        }
    }

    let q_bytes = q.as_bytes();
    let t_bytes = t.as_bytes();
    let mut qi = 0usize;
    let mut score = 200i32;
    let mut streak = 0i32;
    for &b in t_bytes {
        if qi < q_bytes.len() && b == q_bytes[qi] {
            qi += 1;
            streak += 1;
            score += streak * 4;
            if qi == q_bytes.len() {
                return Some(score - (t_bytes.len().saturating_sub(q_bytes.len())) as i32);
            }
        } else {
            streak = 0;
        }
    }
    None
}

fn score_action(
    spec: &ActionSpec,
    shortcut: &str,
    query: &str,
    recent_rank: Option<usize>,
) -> Option<i32> {
    if query.trim().is_empty() {
        return Some(1);
    }
    // Highest score across title, aliases, category+title, or full haystack
    let mut best = fuzzy_score(query, spec.title).map(|s| s + 120);
    for alias in spec.aliases {
        if let Some(s) = fuzzy_score(query, alias) {
            let boosted = s + 60;
            best = Some(best.map_or(boosted, |cur| cur.max(boosted)));
        }
    }
    let haystack = format!(
        "{} {} {} {} {} {}",
        spec.category.label(),
        spec.title,
        spec.aliases.join(" "),
        spec.description,
        shortcut,
        spec.id
    );
    if let Some(s) = fuzzy_score(query, &haystack) {
        best = Some(best.map_or(s, |cur| cur.max(s)));
    }
    best.map(|s| s + recent_rank.map(|r| (14 - r as i32).max(1)).unwrap_or(0))
}

fn include_in_palette(
    spec: &ActionSpec,
    available: bool,
    shortcut: &str,
    active_scope: ActionScope,
    shortcuts_only: bool,
    has_query: bool,
) -> bool {
    if shortcuts_only {
        return !shortcut.is_empty() && spec.id != "application.help";
    }
    available || spec.scope == active_scope || has_query
}

/// Ordered category tabs available in the palette (`Ctrl+G`), with the originating
/// pane's preferred category promoted first.
pub fn palette_categories(
    app: &TuiApp,
    ctx: &ActionContext,
    shortcuts_only: bool,
) -> Vec<ActionCategory> {
    let active_scope = ctx.active_scope();
    let preferred = ctx.preferred_category();
    let mut present = Vec::new();
    for spec in ACTION_REGISTRY {
        let (avail, _) = spec.availability_status(ctx, app);
        let shortcut = spec.shortcut_label(app);
        if !include_in_palette(spec, avail, &shortcut, active_scope, shortcuts_only, false) {
            continue;
        }
        if !present.contains(&spec.category) {
            present.push(spec.category);
        }
    }
    if let Some(pos) = present.iter().position(|c| *c == preferred) {
        let pref = present.remove(pos);
        present.insert(0, pref);
    }
    present
}

/// Resolve palette entries for `Nuntio Commands` / `Keyboard Shortcuts`:
/// - Empty query + `All` category: grouped by category with `preferred_category` first,
///   available commands before dimmed unavailable ones.
/// - Non-empty query (typing): flat relevance-ranked fuzzy results (no section clutter,
///   no inline suggestion popups), with available matches ranked above unavailable matches.
pub fn resolve_palette_actions(
    app: &TuiApp,
    ctx: &ActionContext,
    query: &str,
    category_filter: Option<ActionCategory>,
    shortcuts_only: bool,
) -> Vec<ResolvedPaletteItem> {
    let q = query.trim();
    let has_query = !q.is_empty();
    let active_scope = ctx.active_scope();
    let preferred = ctx.preferred_category();

    struct Candidate {
        item: ResolvedPaletteItem,
        score: i32,
        cat_order: usize,
        idx: usize,
    }

    let mut cat_rank_list = vec![preferred];
    for cat in ActionCategory::ALL {
        if cat != preferred {
            cat_rank_list.push(cat);
        }
    }

    let mut candidates = Vec::new();
    for (idx, spec) in ACTION_REGISTRY.iter().enumerate() {
        if let Some(filter_cat) = category_filter
            && spec.category != filter_cat
        {
            continue;
        }
        let (available, unavailable_reason) = spec.availability_status(ctx, app);
        let shortcut = spec.shortcut_label(app);
        if !include_in_palette(
            spec,
            available,
            &shortcut,
            active_scope,
            shortcuts_only,
            has_query,
        ) {
            continue;
        }
        let recent_rank = app
            .recent_action_ids
            .iter()
            .position(|recent| recent == spec.id);
        let Some(score) = score_action(spec, &shortcut, q, recent_rank) else {
            continue;
        };
        let cat_order = cat_rank_list
            .iter()
            .position(|c| *c == spec.category)
            .unwrap_or(99);
        candidates.push(Candidate {
            item: ResolvedPaletteItem {
                spec,
                section: spec.category.header(),
                shortcut,
                available,
                unavailable_reason,
            },
            score,
            cat_order,
            idx,
        });
    }

    if has_query {
        // Flat relevance-ranked list while typing (available first, then fuzzy score)
        candidates.sort_by(|a, b| {
            b.item
                .available
                .cmp(&a.item.available)
                .then_with(|| b.score.cmp(&a.score))
                .then_with(|| a.idx.cmp(&b.idx))
        });
    } else {
        // Browsing: grouped by category (preferred category first), available first inside each group
        candidates.sort_by(|a, b| {
            a.cat_order
                .cmp(&b.cat_order)
                .then_with(|| b.item.available.cmp(&a.item.available))
                .then_with(|| a.idx.cmp(&b.idx))
        });
    }

    candidates.into_iter().map(|c| c.item).collect()
}

/// A flattened display row inside the rich command palette (either a section header or a selectable command).
#[derive(Debug, Clone)]
pub enum PaletteDisplayRow {
    Header(&'static str),
    Action {
        action_index: usize,
        item: ResolvedPaletteItem,
    },
}

/// Flatten resolved palette items into display rows:
/// - In browse mode (`query.trim().is_empty()` and `category_filter.is_none()`), emit uppercase
///   category section headers cleanly.
/// - While typing (`!query.trim().is_empty()`) or when filtered to one category, emit a crisp
///   flat list with zero section header clutter.
pub fn build_palette_display_rows(
    items: &[ResolvedPaletteItem],
    query: &str,
    category_filter: Option<ActionCategory>,
    selected_action_idx: usize,
) -> (Vec<PaletteDisplayRow>, usize) {
    let show_headers = query.trim().is_empty() && category_filter.is_none();
    let mut rows = Vec::with_capacity(items.len() + 8);
    let mut current_section: Option<&'static str> = None;
    let mut selected_visual_row = 0usize;

    for (i, item) in items.iter().enumerate() {
        if show_headers && current_section != Some(item.section) {
            rows.push(PaletteDisplayRow::Header(item.section));
            current_section = Some(item.section);
        }
        if i == selected_action_idx {
            selected_visual_row = rows.len();
        }
        rows.push(PaletteDisplayRow::Action {
            action_index: i,
            item: item.clone(),
        });
    }

    (rows, selected_visual_row)
}

/// Group all registered actions by category for fallback reference views.
pub fn help_sections(app: &TuiApp) -> Vec<(&'static str, Vec<(&'static ActionSpec, String)>)> {
    let mut out = Vec::new();
    for cat in ActionCategory::ALL {
        let mut rows = Vec::new();
        for spec in ACTION_REGISTRY.iter().filter(|s| s.category == cat) {
            rows.push((spec, spec.shortcut_label(app)));
        }
        if !rows.is_empty() {
            out.push((cat.header(), rows));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn action_ids_are_unique_and_non_empty() {
        let mut ids = HashSet::new();
        for spec in ACTION_REGISTRY {
            assert!(!spec.id.is_empty());
            assert!(!spec.title.is_empty());
            assert!(
                ids.insert(spec.id),
                "duplicate action id in unified registry: {}",
                spec.id
            );
        }
        assert!(ACTION_REGISTRY.len() >= 35);
    }

    #[test]
    fn four_tier_fuzzy_scorer_ranks_prefix_substring_multitoken_and_subsequence() {
        let prefix = fuzzy_score("save", "Save request").unwrap();
        let substr = fuzzy_score("save", "Auto-save settings").unwrap();
        let multi = fuzzy_score("save http", "Save request to .http file").unwrap();
        let subseq = fuzzy_score("sreq", "Send request").unwrap();
        assert!(prefix > substr);
        assert!(multi > 0);
        assert!(subseq > 0);
        assert!(fuzzy_score("save zzz", "Save request").is_none());
    }
}
