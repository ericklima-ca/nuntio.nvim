//! Modular TUI 2.0 workbench state transitions on `TuiApp`:
//! standalone personal workspaces, open request tabs, inline URL/method/auth/tests
//! authoring, lossless conflict-aware saving, Jump Mode, and workspace/environment cookie isolation.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::app::drafts::{
    clear_workspace_drafts, format_sanitized_draft_snippet, save_workspace_drafts,
};
use crate::app::overrides::{RequestOverride, apply_overrides_to_block};
use crate::app::source_edit::{
    RequestDraftPatch, SaveOutcome, append_request_to_workspace_file, content_sha256,
    save_existing_request_checked,
};
use crate::app::workspace::WorkspaceRequest;
use crate::app::workspaces::{
    DEFAULT_PERSONAL_SLUG, WorkspaceKind, ensure_personal_workspace, list_personal_workspaces,
    personal_slug_from_id, slugify_workspace_name,
};
use crate::cookies::{CookieJar, default_cookie_jar_path, isolated_cookie_jar_path};
use crate::curl_import::parse_curl_command;
use crate::error::NuntioError;
use crate::tui::action::{Effect, InputMode, NavDestination, Overlay, Panel, RequestTab, Screen};
use crate::tui::app::{ActiveProject, TuiApp};
use crate::tui::composer::{
    AuthSchemeKind, COMPOSER_METHODS, DetectedAuth, RequestLifecycleState, UrlEditorOutcome,
    UrlEditorState, detect_request_auth, format_auth_header_value,
};
use crate::tui::jump::{JumpState, JumpStep, JumpTarget};
use crate::tui::layout::WorkspaceLayout;

impl TuiApp {
    /// Current centralized interaction mode (`NORMAL` / `INSERT` / `JUMP`).
    pub fn input_mode(&self) -> InputMode {
        if self.jump_state.is_some() {
            return InputMode::Jump;
        }
        if self.url_editor.is_some()
            || self.active_input.is_some()
            || self.live_jq.is_some()
            || matches!(
                self.overlay,
                Some(
                    Overlay::BodyEditor(_)
                        | Overlay::OverrideEditor { .. }
                        | Overlay::AddProject { .. }
                        | Overlay::NewRequest { .. }
                        | Overlay::SaveRequestAs { .. }
                        | Overlay::CreatePersonalWorkspace { .. }
                        | Overlay::OpenApiImport { .. }
                        | Overlay::PromptVariables { .. }
                        | Overlay::FilterEditor { .. }
                        | Overlay::ExportResponse { .. }
                        | Overlay::FuzzyFinder { .. }
                        | Overlay::CommandPalette { .. }
                )
            )
        {
            return InputMode::Insert;
        }
        InputMode::Normal
    }

    /// Workspace- and environment-isolated cookie jar path (ADR 0010).
    pub fn current_cookie_jar_path(&self) -> PathBuf {
        let ws_id = self
            .active_project
            .as_ref()
            .map(|p| p.id.as_str())
            .unwrap_or("ephemeral");
        isolated_cookie_jar_path(&self.ctx.paths, ws_id, &self.active_env)
    }

    /// Open a managed personal workspace by slug (e.g. `"personal"`), lazily creating its
    /// directory and starter `http-client.env.json` on disk.
    pub fn open_personal_workspace(&mut self, slug: &str) -> Result<(), NuntioError> {
        let info = ensure_personal_workspace(&self.ctx.paths, slug, None)?;
        let project = ActiveProject {
            id: info.id,
            alias: None,
            name: info.name,
            root_path: info.path.clone(),
            target_path: info.path,
            registered: false,
            kind: WorkspaceKind::Personal,
        };
        self.activate_project(project, None)
    }

    /// Create and immediately open a new named personal workspace.
    pub fn create_and_open_personal_workspace(
        &mut self,
        display_name: &str,
    ) -> Result<(), NuntioError> {
        let slug = slugify_workspace_name(display_name)?;
        let info = ensure_personal_workspace(&self.ctx.paths, &slug, Some(display_name.trim()))?;
        let project = ActiveProject {
            id: info.id,
            alias: None,
            name: info.name,
            root_path: info.path.clone(),
            target_path: info.path,
            registered: false,
            kind: WorkspaceKind::Personal,
        };
        self.activate_project(project, None)
    }

    /// Attempt to restore a persisted workspace ID from `session.json` (supports both
    /// registered projects and managed personal workspaces).
    pub(crate) fn try_restore_workspace_by_id(&mut self, last_id: &str) -> bool {
        if let Some(slug) = personal_slug_from_id(last_id) {
            return self.open_personal_workspace(slug).is_ok();
        }
        if let Some((alias, entry)) = self.registry.get_by_id(last_id)
            && entry.status() == crate::app::projects::ProjectStatus::Available
        {
            return self.open_registered_project(&alias).is_ok();
        }
        false
    }

    /// List managed personal workspaces for the Welcome / Workspaces screen.
    pub fn personal_workspaces(&self) -> Vec<crate::app::workspaces::PersonalWorkspaceInfo> {
        list_personal_workspaces(&self.ctx.paths)
    }

    /// Obtain or create a `RequestOverride` for the selected request, recording `base_file_hash`
    /// on first edit so external file modifications are reliably detected before saving.
    pub(crate) fn get_or_create_selected_override_mut(&mut self) -> Option<&mut RequestOverride> {
        let proj_id = self.active_project.as_ref()?.id.clone();
        let env = self.active_env.clone();
        let (req_id, fp, file_hash) = {
            let (doc, req) = self.selected_request()?;
            let hash = if doc.rel_path == "[Scratchpad]" {
                None
            } else {
                Some(content_sha256(&doc.raw_content))
            };
            (
                req.identity.stable_id.clone(),
                req.identity.semantic_fingerprint.clone(),
                hash,
            )
        };
        let ov = self
            .overrides
            .get_or_create_mut(&proj_id, &env, &req_id, &fp);
        if ov.base_file_hash.is_none() {
            ov.base_file_hash = file_hash;
        }
        Some(ov)
    }

    /// Compute explicit lifecycle state for a given `request_id` (`Saved`, `Modified`,
    /// `Temporary`, `Conflict`, or `Missing`).
    pub fn request_lifecycle_state_for(&self, request_id: &str) -> RequestLifecycleState {
        let Some(ws) = &self.workspace else {
            return RequestLifecycleState::Temporary;
        };
        let Some((doc, req)) = ws.find_request(request_id) else {
            return RequestLifecycleState::Missing;
        };
        if doc.rel_path == "[Scratchpad]" {
            return RequestLifecycleState::Temporary;
        }
        if !doc.abs_path.exists() {
            return RequestLifecycleState::Missing;
        }
        let ov_opt = self
            .active_project
            .as_ref()
            .and_then(|p| self.overrides.get(&p.id, &self.active_env, request_id));
        if let Some(ov) = ov_opt
            && !ov.is_empty()
        {
            if ov.is_stale(&req.identity.semantic_fingerprint) {
                return RequestLifecycleState::Conflict;
            }
            if let Some(expected_hash) = &ov.base_file_hash
                && content_sha256(&doc.raw_content) != *expected_hash
            {
                return RequestLifecycleState::Conflict;
            }
            return RequestLifecycleState::Modified;
        }
        RequestLifecycleState::Saved
    }

    pub fn current_request_lifecycle_state(&self) -> RequestLifecycleState {
        match self.selected_request_id.as_deref() {
            Some(id) => self.request_lifecycle_state_for(id),
            None => RequestLifecycleState::Temporary,
        }
    }

    /// Effective `# @assert` expressions for the selected request.
    pub fn display_assertions(&self) -> Vec<String> {
        let Some(eff) = self.effective_selected_block() else {
            return Vec::new();
        };
        eff.metadata
            .get("assert")
            .map(|entries| entries.iter().map(|e| e.value.clone()).collect())
            .unwrap_or_default()
    }

    /// Projected auth scheme over effective + shared headers for the selected request.
    pub fn detected_auth(&self) -> DetectedAuth {
        let Some((doc, _)) = self.selected_request() else {
            return DetectedAuth {
                kind: AuthSchemeKind::None,
                header_name: String::new(),
                value: String::new(),
                origin: "None",
            };
        };
        let Some(eff) = self.effective_selected_block() else {
            return DetectedAuth {
                kind: AuthSchemeKind::None,
                header_name: String::new(),
                value: String::new(),
                origin: "None",
            };
        };
        detect_request_auth(&eff, doc.parsed.shared_block())
    }

    /// Open a new blank request tab in the active workspace (auto-opening the default
    /// Personal workspace if launched from the Welcome screen) and focus the URL bar.
    pub fn open_new_request_tab(&mut self) -> Vec<Effect> {
        if self.workspace.is_none()
            && let Err(e) = self.open_personal_workspace(DEFAULT_PERSONAL_SLUG)
        {
            self.set_status(
                format!("Failed to initialize Personal workspace: {e}"),
                true,
            );
            return Vec::new();
        }
        let n = self.scratchpad_snippets.len() + 1;
        let title = if n == 1 {
            "Untitled Request".to_string()
        } else {
            format!("Untitled Request {n}")
        };
        let snippet = format!("### {title}\nGET https://\nAccept: application/json");
        self.add_scratchpad_snippet(snippet);
        self.screen = Screen::Workspace;
        self.focused_panel = Panel::Request;
        self.start_inline_url_edit();
        self.set_status(
            "New draft tab ready — type URL or paste cURL, Enter confirm, r Send, Ctrl+S Save",
            false,
        );
        vec![Effect::SaveSession]
    }

    /// Open the Import cURL dialog directly (auto-opening Personal workspace if needed).
    pub fn open_import_curl_composer(&mut self) {
        if self.workspace.is_none()
            && let Err(e) = self.open_personal_workspace(DEFAULT_PERSONAL_SLUG)
        {
            self.set_status(format!("Failed to open Personal workspace: {e}"), true);
            return;
        }
        self.screen = Screen::Workspace;
        self.overlay = Some(Overlay::NewRequest {
            curl_mode: true,
            method_idx: 0,
            url: "https://".to_string(),
            name: String::new(),
            curl_input: String::new(),
            focused_field: 0,
            error: None,
        });
    }

    /// Enter Insert mode directly inside the persistent composer URL bar.
    pub fn start_inline_url_edit(&mut self) {
        let Some(eff) = self.effective_selected_block() else {
            let _ = self.open_new_request_tab();
            return;
        };
        if eff.is_plan {
            self.set_status("Load plans do not have a single request URL", false);
            return;
        }
        self.screen = Screen::Workspace;
        self.focused_panel = Panel::Request;
        self.url_editor = Some(UrlEditorState::new(eff.url, &self.inspected_env));
    }

    /// Route keyboard events while editing the inline composer URL bar (`INSERT` mode).
    pub fn handle_url_editor_key(&mut self, ev: KeyEvent) -> Vec<Effect> {
        let Some(mut editor) = self.url_editor.take() else {
            return Vec::new();
        };
        let outcome = editor.handle_key(ev, &self.inspected_env);
        match outcome {
            UrlEditorOutcome::Continue => {
                self.url_editor = Some(editor);
                Vec::new()
            }
            UrlEditorOutcome::Cancel => {
                self.set_status("Cancelled URL edit", false);
                Vec::new()
            }
            UrlEditorOutcome::CommitUrl(new_url) => {
                if !new_url.is_empty() {
                    if let Some(ov) = self.get_or_create_selected_override_mut() {
                        ov.url_override = Some(new_url.clone());
                        ov.query_params = None;
                    }
                    self.persist_active_drafts_if_scratchpad();
                    self.set_status(
                        "Updated request URL (unsaved — press Ctrl+S to save)",
                        false,
                    );
                }
                Vec::new()
            }
            UrlEditorOutcome::ImportCurl(raw_curl) => {
                self.apply_pasted_curl_to_selected(&raw_curl);
                Vec::new()
            }
        }
    }

    /// Parse a pasted cURL command strictly as data (never invoking a shell) and populate the
    /// active request draft's method, URL, headers, and body.
    pub fn apply_pasted_curl_to_selected(&mut self, raw_curl: &str) {
        match parse_curl_command(raw_curl) {
            Ok(parsed) => {
                let has_creds = parsed.headers.iter().any(|(k, _)| {
                    k.eq_ignore_ascii_case("authorization")
                        || k.eq_ignore_ascii_case("cookie")
                        || crate::redact::is_sensitive_name(k)
                });
                if let Some(ov) = self.get_or_create_selected_override_mut() {
                    ov.method_override = Some(parsed.method.clone());
                    ov.url_override = Some(parsed.url.clone());
                    ov.query_params = None;
                    for (k, v) in &parsed.headers {
                        ov.added_headers.push((k.clone(), v.clone()));
                    }
                    if !parsed.body.is_empty() {
                        ov.body_override = Some(parsed.body.clone());
                    }
                }
                let mut msg = format!(
                    "Imported cURL ({} {}) into draft",
                    parsed.method,
                    crate::redact::redact_url(&parsed.url)
                );
                if has_creds {
                    msg.push_str(" — literal credential detected; consider using {{VAR}}");
                }
                if !parsed.warnings.is_empty() {
                    msg.push_str(&format!(" ({} warning(s))", parsed.warnings.len()));
                }
                self.persist_active_drafts_if_scratchpad();
                self.set_status(msg, false);
            }
            Err(err) => {
                self.set_status(format!("Invalid cURL paste: {err}"), true);
            }
        }
    }

    pub fn open_method_picker(&mut self) {
        if self.screen != Screen::Workspace {
            return;
        }
        let Some(eff) = self.effective_selected_block() else {
            return;
        };
        if eff.is_plan {
            return;
        }
        let selected = COMPOSER_METHODS
            .iter()
            .position(|m| m.eq_ignore_ascii_case(&eff.method))
            .unwrap_or(0);
        self.overlay = Some(Overlay::MethodPicker { selected });
    }

    pub fn set_selected_method(&mut self, method: &str) {
        let clean = method.trim().to_ascii_uppercase();
        if clean.is_empty() {
            return;
        }
        if let Some(ov) = self.get_or_create_selected_override_mut() {
            ov.method_override = Some(clean.clone());
        }
        self.persist_active_drafts_if_scratchpad();
        self.set_status(
            format!("Changed method to {clean} (unsaved — press Ctrl+S to save)"),
            false,
        );
    }

    /// Delete the selected `# @assert` row on the `Tests` tab (draft state until saved).
    pub fn delete_selected_assertion(&mut self) -> bool {
        if self.effective_request_tab() != RequestTab::Tests {
            return false;
        }
        let mut list = self.display_assertions();
        if list.is_empty() {
            return false;
        }
        let idx = self.req_row_selected.min(list.len() - 1);
        let removed = list.remove(idx);
        if let Some(ov) = self.get_or_create_selected_override_mut() {
            ov.assertions_override = Some(list);
        }
        self.req_row_selected = self.req_row_selected.saturating_sub(1);
        self.set_status(format!("Removed assertion '{removed}' (unsaved)"), false);
        true
    }

    /// Apply Auth tab scheme edit cleanly into standard HTTP headers (no proprietary format).
    pub fn apply_auth_override(&mut self, scheme: AuthSchemeKind, raw_value: String) {
        let Some(ov) = self.get_or_create_selected_override_mut() else {
            return;
        };
        match format_auth_header_value(scheme, &raw_value) {
            None => {
                ov.header_overrides.insert("authorization".into(), None);
                ov.header_overrides.insert("x-api-key".into(), None);
                ov.disabled_headers.insert("authorization".into());
                ov.disabled_headers.insert("x-api-key".into());
                self.pre_send_error = None;
                self.set_status("Cleared request authentication (unsaved)", false);
            }
            Some((hdr_name, hdr_val)) => {
                let lower = hdr_name.to_ascii_lowercase();
                if lower == "authorization" {
                    ov.header_overrides.insert("x-api-key".into(), None);
                    ov.disabled_headers.insert("x-api-key".into());
                } else if lower == "x-api-key" {
                    ov.header_overrides.insert("authorization".into(), None);
                    ov.disabled_headers.insert("authorization".into());
                }
                ov.disabled_headers.remove(&lower);
                ov.header_overrides.insert(lower, Some(hdr_val));
                self.pre_send_error = None;
                self.set_status(
                    format!("Updated {} header ({}) [unsaved]", hdr_name, scheme.label()),
                    false,
                );
            }
        }
        self.persist_active_drafts_if_scratchpad();
    }

    /// Explicit Save (`Ctrl+S`): never executes any request!
    /// - Temporary (`[Scratchpad]`) requests open `SaveRequestAs`.
    /// - File-backed `Modified` requests perform a lossless, conflict-checked source-range save.
    pub fn initiate_save_request(&mut self) -> Vec<Effect> {
        let Some((doc, req)) = self.selected_request().map(|(d, r)| (d.clone(), r.clone())) else {
            self.set_status("No request selected to save", true);
            return Vec::new();
        };

        // 1. Temporary / Scratchpad request -> prompt for name + target .http collection file
        if doc.rel_path == "[Scratchpad]" {
            let eff = self
                .effective_selected_block()
                .unwrap_or_else(|| req.block.clone());
            let default_name = eff
                .name
                .clone()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| req.label.clone());
            let save_to_personal = self
                .active_project
                .as_ref()
                .is_none_or(|p| p.kind != WorkspaceKind::Project);
            self.overlay = Some(Overlay::SaveRequestAs {
                name: default_name,
                file_name: "requests.http".to_string(),
                save_to_personal,
                focused_field: 0,
                error: None,
            });
            return Vec::new();
        }

        // 2. File-backed request with local edits -> lossless, conflict-checked save
        let Some(proj) = self.active_project.clone() else {
            return Vec::new();
        };
        let Some(ov) = self
            .overrides
            .get(&proj.id, &self.active_env, &req.identity.stable_id)
            .cloned()
        else {
            self.set_status("Request is already saved (no unsaved changes)", false);
            return Vec::new();
        };
        if ov.is_empty() {
            self.set_status("Request is already saved (no unsaved changes)", false);
            return Vec::new();
        }

        let patch = RequestDraftPatch::from_override(&req.block, &ov);
        if patch.is_empty() {
            self.set_status("No persistable request changes to save", false);
            return Vec::new();
        }

        let expected_hash = ov
            .base_file_hash
            .clone()
            .unwrap_or_else(|| content_sha256(&doc.raw_content));

        match save_existing_request_checked(&doc.abs_path, &expected_hash, req.block_index, &patch)
        {
            Ok(SaveOutcome::Saved { .. }) => {
                self.overrides
                    .reset_request(&proj.id, &self.active_env, &req.identity.stable_id);
                self.refresh_workspace_from_disk();
                self.set_status(format!("Saved request changes to {}", doc.rel_path), false);
                vec![Effect::SaveSession]
            }
            Ok(SaveOutcome::Conflict {
                file_path,
                reason,
                disk_excerpt,
                local_excerpt,
            }) => {
                self.overlay = Some(Overlay::SaveConflict {
                    file_path,
                    request_id: req.identity.stable_id.clone(),
                    reason,
                    disk_excerpt,
                    local_excerpt,
                    selected_choice: 0, // Safe default: Cancel
                });
                Vec::new()
            }
            Err(err) => {
                self.set_status(format!("Save failed: {err}"), true);
                Vec::new()
            }
        }
    }

    /// Persist a temporary scratchpad request (or Save-As copy) into a `.http` file inside
    /// either the active workspace or the default Personal workspace.
    pub fn save_request_to_collection_file(
        &mut self,
        name: &str,
        file_name: &str,
        save_to_personal: bool,
    ) -> Result<Vec<Effect>, String> {
        let Some((doc, req)) = self.selected_request().map(|(d, r)| (d.clone(), r.clone())) else {
            return Err("No request selected".to_string());
        };
        let eff = self
            .effective_selected_block()
            .unwrap_or_else(|| req.block.clone());
        let url = eff.url.trim();
        if url.is_empty() || url == "https://" || url == "http://" {
            return Err("Enter a valid request URL before saving".to_string());
        }

        let target_root = if save_to_personal {
            let info = ensure_personal_workspace(&self.ctx.paths, DEFAULT_PERSONAL_SLUG, None)
                .map_err(|e| e.to_string())?;
            info.path
        } else {
            self.active_project
                .as_ref()
                .map(|p| p.root_path.clone())
                .ok_or_else(|| "No active workspace".to_string())?
        };

        let headers: Vec<(String, String)> = eff
            .headers
            .iter()
            .map(|h| (h.name.clone(), h.value.clone()))
            .collect();
        let assertions: Vec<String> = eff
            .metadata
            .get("assert")
            .map(|list| list.iter().map(|e| e.value.clone()).collect())
            .unwrap_or_default();

        let (clean_rel, saved_path) = append_request_to_workspace_file(
            &target_root,
            file_name,
            name,
            &eff.method,
            url,
            &headers,
            &eff.body,
            &assertions,
        )
        .map_err(|e| e.to_string())?;

        let old_id = req.identity.stable_id.clone();
        let was_scratchpad = doc.rel_path == "[Scratchpad]";

        // Remove promoted scratchpad snippet & any temporary overrides on the old draft
        if was_scratchpad {
            let scratch_idx = self
                .workspace
                .as_ref()
                .and_then(|ws| ws.directories.iter().find(|d| d.rel_path == "[Scratchpad]"))
                .and_then(|d| d.documents.first())
                .and_then(|d| {
                    d.requests
                        .iter()
                        .position(|r| r.identity.stable_id == old_id)
                });
            if let Some(idx) = scratch_idx
                && idx < self.scratchpad_snippets.len()
            {
                self.scratchpad_snippets.remove(idx);
            }
        }
        if let Some(proj) = &self.active_project {
            self.overrides
                .reset_request(&proj.id, &self.active_env, &old_id);
        }

        // If saving into Personal while another workspace was active, stay or switch cleanly
        if save_to_personal
            && self
                .active_project
                .as_ref()
                .is_none_or(|p| p.root_path != target_root)
        {
            let _ = self.open_personal_workspace(DEFAULT_PERSONAL_SLUG);
        } else {
            self.refresh_workspace_from_disk();
        }

        // Focus the newly saved request in the workspace tree & promote its open tab
        let new_id = self
            .workspace
            .as_ref()
            .and_then(|ws| {
                ws.find_document_by_path(&saved_path).or_else(|| {
                    ws.directories
                        .iter()
                        .flat_map(|d| d.documents.iter())
                        .find(|d| d.rel_path == clean_rel)
                })
            })
            .and_then(|d| d.requests.last())
            .map(|r| r.identity.stable_id.clone());
        if let Some(saved_id) = new_id {
            self.tab_bar.replace_request_id(&old_id, &saved_id);
            self.select_request_by_id(&saved_id);
        }

        self.persist_active_drafts();
        self.set_status(format!("Saved '{}' to {clean_rel}", name.trim()), false);
        Ok(vec![Effect::SaveSession])
    }

    /// Resolve an external modification conflict explicitly (never silent overwrite).
    pub fn resolve_save_conflict(&mut self, request_id: &str, choice: usize) -> Vec<Effect> {
        match choice {
            // 0 = Cancel
            0 => {
                self.set_status("Save cancelled; local edits kept in memory", false);
                Vec::new()
            }
            // 1 = Reload source from disk (discards local edits explicitly)
            1 => {
                if let Some(proj) = &self.active_project {
                    self.overrides
                        .reset_request(&proj.id, &self.active_env, request_id);
                }
                self.refresh_workspace_from_disk();
                self.set_status("Reloaded request from disk (discarded local draft)", false);
                Vec::new()
            }
            // 2 = Save as new request (preserves external edits untouched)
            2 => {
                let default_name = self
                    .selected_request()
                    .map(|(_, r)| format!("{} (Copy)", r.label))
                    .unwrap_or_else(|| "Saved Copy".to_string());
                let default_file = self
                    .selected_request()
                    .map(|(d, _)| d.rel_path.clone())
                    .filter(|p| p != "[Scratchpad]")
                    .unwrap_or_else(|| "requests.http".to_string());
                let save_to_personal = self
                    .active_project
                    .as_ref()
                    .is_none_or(|p| p.kind != WorkspaceKind::Project);
                self.overlay = Some(Overlay::SaveRequestAs {
                    name: default_name,
                    file_name: default_file,
                    save_to_personal,
                    focused_field: 0,
                    error: None,
                });
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Sync current panel state into the active open request tab before switching away.
    pub fn sync_active_tab_state(&mut self) {
        if let Some(tab) = self.tab_bar.active_mut() {
            tab.request_tab = self.request_tab;
            tab.response_tab = self.response_tab;
            tab.inspected_response = self.inspected_response.clone();
            tab.response_scroll = self.response_scroll;
        }
    }

    /// Switch to an open tab by index without executing any request.
    pub fn switch_to_tab(&mut self, idx: usize) {
        if idx >= self.tab_bar.len() {
            return;
        }
        self.sync_active_tab_state();
        self.tab_bar.active_index = idx;
        if let Some(tab) = self.tab_bar.active().cloned() {
            self.select_request_by_id(&tab.request_id);
            self.request_tab = tab.request_tab;
            self.response_tab = tab.response_tab;
            if tab.inspected_response.is_some() {
                self.inspected_response = tab.inspected_response;
                self.response_scroll = tab.response_scroll;
            }
        }
    }

    pub fn next_request_tab(&mut self) {
        if self.tab_bar.len() > 1 {
            let next = (self.tab_bar.active_index + 1) % self.tab_bar.len();
            self.switch_to_tab(next);
        }
    }

    pub fn prev_request_tab(&mut self) {
        if self.tab_bar.len() > 1 {
            let prev = (self.tab_bar.active_index + self.tab_bar.len() - 1) % self.tab_bar.len();
            self.switch_to_tab(prev);
        }
    }

    /// Request closing the active tab, prompting with `[Cancel | Save & Close | Discard & Close]`
    /// if the tab has unsaved modifications.
    pub fn request_close_active_tab(&mut self) {
        let Some(tab) = self.tab_bar.active().cloned() else {
            return;
        };
        let state = self.request_lifecycle_state_for(&tab.request_id);
        if matches!(
            state,
            RequestLifecycleState::Modified | RequestLifecycleState::Conflict
        ) {
            let title = self
                .workspace
                .as_ref()
                .and_then(|w| w.find_request(&tab.request_id))
                .map(|(_, r)| r.label.clone())
                .unwrap_or_else(|| "Request".to_string());
            self.overlay = Some(Overlay::ConfirmCloseTab {
                tab_index: self.tab_bar.active_index,
                request_title: title,
                selected_choice: 0, // Safe default: Cancel
            });
            return;
        }
        self.close_tab_at(self.tab_bar.active_index, false);
    }

    pub fn close_tab_at(&mut self, index: usize, discard_overrides: bool) {
        if let Some(tab) = self.tab_bar.tabs.get(index).cloned()
            && discard_overrides
            && let Some(proj) = &self.active_project
        {
            self.overrides
                .reset_request(&proj.id, &self.active_env, &tab.request_id);
        }
        if let Some(next_id) = self.tab_bar.close_at(index) {
            self.select_request_by_id(&next_id);
        } else {
            self.selected_request_id = None;
            self.inspected_response = None;
        }
    }

    /// Enter terminal-native Jump Mode (`Ctrl+O`), computing prefix-free hints from the current layout.
    pub fn enter_jump_mode(&mut self) {
        if self.screen != Screen::Workspace {
            self.set_status("Jump Mode is available in the Workspace screen", false);
            return;
        }
        let area = self
            .last_layout
            .map(|l| Rect::new(0, 0, l.header.width, l.status_bar.y + l.status_bar.height))
            .unwrap_or_else(|| Rect::new(0, 0, 120, 36));
        let layout = self.compute_layout_for(area);
        let tabs = self.request_tabs_for_selected();
        let req_is_grpc = self.selected_request_is_grpc();
        let has_events = self.current_inspected_live().is_some_and(|e| e.is_sse);
        let is_load = self.is_showing_load_response();
        self.jump_state = Some(JumpState::build(
            layout,
            self.focused_panel,
            self.zoomed_panel,
            tabs,
            req_is_grpc,
            has_events,
            is_load,
        ));
    }

    /// Process a keypress while Jump Mode is active. Jumping focuses targets and NEVER executes requests.
    pub fn handle_jump_key(&mut self, ev: KeyEvent) -> Vec<Effect> {
        let Some(mut state) = self.jump_state.take() else {
            return Vec::new();
        };
        match ev.code {
            KeyCode::Esc => {
                self.focused_panel = state.previous_panel;
                self.set_status("Cancelled Jump Mode", false);
                Vec::new()
            }
            KeyCode::Char(c) if !ev.modifiers.contains(KeyModifiers::CONTROL) => {
                match state.push_char(c) {
                    JumpStep::Pending => {
                        self.jump_state = Some(state);
                        Vec::new()
                    }
                    JumpStep::Cancelled => {
                        self.focused_panel = state.previous_panel;
                        Vec::new()
                    }
                    JumpStep::Matched(target) => self.apply_jump_target(target),
                }
            }
            _ => {
                self.focused_panel = state.previous_panel;
                Vec::new()
            }
        }
    }

    fn apply_jump_target(&mut self, target: JumpTarget) -> Vec<Effect> {
        match target {
            JumpTarget::WorkspaceTree => {
                self.sidebar_visible = true;
                self.focused_panel = Panel::Workspace;
                Vec::new()
            }
            JumpTarget::WorkspaceSearch => {
                self.sidebar_visible = true;
                self.focused_panel = Panel::Workspace;
                self.active_input = Some((
                    crate::tui::action::InputPurpose::WorkspaceSearch,
                    self.workspace_search.clone(),
                ));
                Vec::new()
            }
            JumpTarget::UrlBar => {
                self.start_inline_url_edit();
                Vec::new()
            }
            JumpTarget::MethodSelector => {
                self.focused_panel = Panel::Request;
                self.open_method_picker();
                Vec::new()
            }
            JumpTarget::RequestTab(tab) => {
                self.focused_panel = Panel::Request;
                self.request_tab = tab;
                self.req_row_selected = 0;
                Vec::new()
            }
            JumpTarget::ResponsePanel => {
                self.focused_panel = Panel::Response;
                Vec::new()
            }
            JumpTarget::ResponseTab(tab) => {
                self.focused_panel = Panel::Response;
                self.response_tab = tab;
                Vec::new()
            }
            JumpTarget::EnvironmentSwitcher => {
                if self.active_project.is_some() {
                    self.env_reveal_secrets = false;
                    self.refresh_environment_inspection();
                    self.screen = Screen::Environments;
                }
                Vec::new()
            }
            JumpTarget::NewRequestTab => self.open_new_request_tab(),
        }
    }

    /// Navigate to a primary navigation rail destination (every destination is functional).
    pub fn navigate_to_destination(&mut self, dest: NavDestination) -> Vec<Effect> {
        self.env_reveal_secrets = false;
        match dest {
            NavDestination::Workspaces => {
                if self.screen == Screen::Workspace || self.active_project.is_none() {
                    self.screen = Screen::ProjectSelector;
                    self.project_selected = 0;
                } else {
                    self.screen = Screen::Workspace;
                }
                Vec::new()
            }
            NavDestination::Environments => {
                if self.active_project.is_none() {
                    let _ = self.open_personal_workspace(DEFAULT_PERSONAL_SLUG);
                }
                self.refresh_environment_inspection();
                self.screen = Screen::Environments;
                Vec::new()
            }
            NavDestination::History => {
                self.refresh_global_history();
                self.screen = Screen::History;
                Vec::new()
            }
            NavDestination::Catalog => self.open_openapi_explorer(),
            NavDestination::Sessions => {
                self.open_isolated_cookie_jar();
                Vec::new()
            }
            NavDestination::Settings => {
                self.settings_scroll = 0;
                self.screen = Screen::Settings;
                Vec::new()
            }
        }
    }

    pub fn open_isolated_cookie_jar(&mut self) {
        let jar_path = self.current_cookie_jar_path();
        let jar = CookieJar::load(&jar_path).unwrap_or_default();
        let ws_name = self
            .active_project
            .as_ref()
            .map(|p| p.name.as_str())
            .unwrap_or("No Workspace");
        let scope_label = format!("{ws_name} · {}", self.active_env);
        let legacy_jar_exists = default_cookie_jar_path(&self.ctx.paths).exists();
        self.overlay = Some(Overlay::CookieJar {
            path: jar_path,
            scope_label,
            legacy_jar_exists,
            jar,
            selected: 0,
            reveal_values: false,
            filter: String::new(),
            filtering: false,
        });
    }

    /// Handle mouse clicks on the Global Header, Navigation Rail, or Open Request Tabs strip.
    pub(crate) fn handle_chrome_mouse_click(
        &mut self,
        layout: WorkspaceLayout,
        col: u16,
        row: u16,
    ) -> Option<Vec<Effect>> {
        // 1. Global header bar clicks
        if row == layout.header.y {
            let right_edge = layout.header.x + layout.header.width;
            if col >= layout.header.x + 16 && col < layout.header.x + 44 {
                // Workspace switcher
                self.screen = Screen::ProjectSelector;
                return Some(Vec::new());
            }
            if col >= right_edge.saturating_sub(24) && col < right_edge.saturating_sub(8) {
                // Environment badge click
                return Some(self.navigate_to_destination(NavDestination::Environments));
            }
            if col >= right_edge.saturating_sub(8) {
                return Some(self.toggle_transport_mode());
            }
            if col >= layout.header.x + 44 && col < right_edge.saturating_sub(24) {
                // Commands search cue click opens the searchable Command Palette
                self.open_command_palette();
                return Some(Vec::new());
            }
            return Some(Vec::new());
        }

        // 2. Navigation rail clicks
        if let Some(rail) = layout.nav_rail
            && col >= rail.x
            && col < rail.x + rail.width
            && row >= rail.y
            && row < rail.y + rail.height
        {
            let rel_y = row.saturating_sub(rail.y);
            // Each rail item occupies 2 rows starting at rail.y + 1
            if rel_y >= 1 {
                let idx = ((rel_y - 1) / 2) as usize;
                if let Some(&dest) = NavDestination::ALL.get(idx) {
                    return Some(self.navigate_to_destination(dest));
                }
            }
            return Some(Vec::new());
        }

        // 3. Open Request Tabs bar clicks
        if self.screen == Screen::Workspace
            && let Some(tabs_r) = layout.request_tabs
            && row == tabs_r.y
            && col >= tabs_r.x
            && col < tabs_r.x + tabs_r.width
        {
            return Some(self.handle_request_tabs_mouse_click(tabs_r, col));
        }

        None
    }

    fn handle_request_tabs_mouse_click(&mut self, rect: Rect, col: u16) -> Vec<Effect> {
        let mut cursor_x = rect.x;
        let tabs_snapshot = self.tab_bar.tabs.clone();
        for (idx, tab) in tabs_snapshot.iter().enumerate() {
            let (method, label) = self.tab_display_meta(&tab.request_id);
            let modified = matches!(
                self.request_lifecycle_state_for(&tab.request_id),
                RequestLifecycleState::Modified | RequestLifecycleState::Conflict
            );
            let tab_str_len = 1
                + method.len()
                + 1
                + label.chars().count().min(18)
                + if modified { 2 } else { 0 }
                + 3; // " × "
            let end_x = cursor_x.saturating_add(tab_str_len as u16);
            if col >= cursor_x && col < end_x {
                // Clicking near right end of tab (`×`) closes it
                if col + 2 >= end_x {
                    self.tab_bar.active_index = idx;
                    self.request_close_active_tab();
                } else {
                    self.switch_to_tab(idx);
                }
                return vec![Effect::SaveSession];
            }
            cursor_x = end_x.saturating_add(1);
        }

        // Clicking `+` button opens a new blank request tab
        if col >= cursor_x && col <= cursor_x.saturating_add(3) {
            return self.open_new_request_tab();
        }
        Vec::new()
    }

    /// Collect sanitized `.http` snippets for every active `[Scratchpad]` draft, incorporating
    /// any live in-memory overrides (`method`, `url`, `headers`, `body`, `assertions`, `name`)
    /// while stripping literal credentials before disk persistence.
    pub fn collect_live_scratchpad_snippets(&self) -> Vec<String> {
        let Some(ws) = &self.workspace else {
            return self.scratchpad_snippets.clone();
        };
        let Some(scratch_doc) = ws
            .directories
            .iter()
            .find(|d| d.rel_path == "[Scratchpad]")
            .and_then(|d| d.documents.first())
        else {
            return Vec::new();
        };
        let proj_id = self.active_project.as_ref().map(|p| p.id.as_str());
        scratch_doc
            .requests
            .iter()
            .map(|req| {
                let ov = proj_id.and_then(|pid| {
                    self.overrides
                        .get(pid, &self.active_env, &req.identity.stable_id)
                });
                let eff = apply_overrides_to_block(&req.block, ov);
                format_sanitized_draft_snippet(&eff, &req.label)
            })
            .collect()
    }

    /// Persist sanitized temporary Scratchpad drafts for the active workspace under
    /// `~/.local/state/nuntio/drafts/<ws-hash>.http` when `tui.restore_drafts` is enabled.
    pub fn persist_active_drafts(&self) {
        if !self.effective_config.restore_drafts.value {
            return;
        }
        let Some(proj) = &self.active_project else {
            return;
        };
        let snippets = self.collect_live_scratchpad_snippets();
        let _ = save_workspace_drafts(&self.ctx.paths, &proj.id, &snippets);
    }

    /// Persist active drafts immediately only when the selected request is a `[Scratchpad]` draft.
    pub fn persist_active_drafts_if_scratchpad(&self) {
        if self
            .selected_request()
            .is_some_and(|(doc, _)| doc.rel_path == "[Scratchpad]")
        {
            self.persist_active_drafts();
        }
    }

    /// Remove all temporary Scratchpad drafts for the active workspace (both in memory and on disk).
    pub fn clear_active_drafts(&mut self) {
        let scratch_ids: Vec<String> = self
            .workspace
            .as_ref()
            .and_then(|ws| ws.directories.iter().find(|d| d.rel_path == "[Scratchpad]"))
            .and_then(|d| d.documents.first())
            .map(|doc| {
                doc.requests
                    .iter()
                    .map(|r| r.identity.stable_id.clone())
                    .collect()
            })
            .unwrap_or_default();

        self.scratchpad_snippets.clear();
        if let Some(proj) = &self.active_project {
            for id in &scratch_ids {
                self.overrides.reset_request(&proj.id, &self.active_env, id);
            }
            let _ = clear_workspace_drafts(&self.ctx.paths, &proj.id);
        }
        let transport = self.effective_config.transport.value;
        if let Some(ws) = &mut self.workspace {
            ws.upsert_virtual_scratchpad(&[], transport);
        }
        self.tab_bar
            .tabs
            .retain(|t| !scratch_ids.iter().any(|id| id == &t.request_id));
        if self.tab_bar.active_index >= self.tab_bar.tabs.len() {
            self.tab_bar.active_index = self.tab_bar.tabs.len().saturating_sub(1);
        }
        self.rebuild_tree_rows();
        if self
            .selected_request_id
            .as_ref()
            .is_some_and(|id| scratch_ids.contains(id))
        {
            if let Some(first) = self.first_request_id() {
                self.select_request_by_id(&first);
            } else {
                self.selected_request_id = None;
                self.inspected_response = None;
            }
        }
        self.set_status("Cleared all temporary scratchpad drafts", false);
    }

    pub fn tab_display_meta(&self, request_id: &str) -> (String, String) {
        if let Some(ws) = &self.workspace
            && let Some((_, req)) = ws.find_request(request_id)
        {
            let eff = self
                .active_project
                .as_ref()
                .and_then(|p| self.overrides.get(&p.id, &self.active_env, request_id))
                .map(|ov| crate::app::overrides::apply_overrides_to_block(&req.block, Some(ov)));
            let method = eff
                .as_ref()
                .map(|b| b.method.clone())
                .unwrap_or_else(|| req.method.clone());
            let raw_label = eff
                .as_ref()
                .and_then(|b| b.name.clone())
                .unwrap_or_else(|| req.label.clone());
            // Avoid redundant `GET GET /path` when the request title already begins with its method
            let label = strip_leading_method_prefix(&raw_label, &method);
            return (method, label);
        }
        ("GET".to_string(), "Untitled".to_string())
    }

    /// Collect quick summary counts for sidebar footer (`2 collections · 7 req.`).
    pub fn workspace_collection_stats(&self) -> (usize, usize) {
        let Some(ws) = &self.workspace else {
            return (0, 0);
        };
        let docs = ws
            .directories
            .iter()
            .flat_map(|d| d.documents.iter())
            .filter(|doc| doc.rel_path != "[Scratchpad]")
            .count();
        let reqs: usize = ws.total_requests();
        (docs, reqs)
    }

    /// Find matching request in workspace for display in unified Quick Open.
    pub fn request_for_id(&self, stable_id: &str) -> Option<&WorkspaceRequest> {
        self.workspace
            .as_ref()
            .and_then(|w| w.find_request(stable_id))
            .map(|(_, r)| r)
    }
}

fn strip_leading_method_prefix(label: &str, method: &str) -> String {
    let trimmed = label.trim();
    if trimmed.len() > method.len()
        && trimmed[..method.len()].eq_ignore_ascii_case(method)
        && trimmed[method.len()..].starts_with(' ')
    {
        let rest = trimmed[method.len() + 1..].trim_start();
        if !rest.is_empty() {
            return rest.to_string();
        }
    }
    label.to_string()
}
