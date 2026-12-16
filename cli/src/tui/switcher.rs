//! Moving between workspaces: the selectable list on the Workspaces screen, and what happens to
//! unsaved `[Scratchpad]` drafts when leaving a workspace.
//!
//! Drafts belong to the workspace they were written in. Switching parks them, together with the
//! open tabs, and brings them back on return. Nothing here sends a request or discards a draft.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::drafts::{
    clear_workspace_drafts, draft_block_source, format_draft_snippet, is_blank_draft,
    load_workspace_drafts, merge_drafts, sanitize_draft_snippets, save_workspace_drafts,
};
use crate::app::overrides::apply_overrides_to_block;
use crate::app::paths::canonicalize_best_effort;
use crate::app::projects::{ProjectEntry, unregistered_workspace_id};
use crate::app::workspace::WorkspaceDocument;
use crate::app::workspaces::{
    DEFAULT_PERSONAL_NAME, DEFAULT_PERSONAL_SLUG, PersonalWorkspaceInfo, WorkspaceKind,
    ensure_personal_workspace, personal_workspace_id, workspace_slug_for_name,
};
use crate::document::parse_document;
use crate::error::NuntioError;
use crate::tui::action::{Effect, Overlay, Screen};
use crate::tui::app::{ActiveProject, TuiApp};
use crate::tui::tabs::TabBarState;

/// A workspace the user asked to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceTarget {
    /// Nuntio-managed local workspace, created on first open.
    Local { slug: String, name: String },
    /// Project registered in `projects.toml`.
    Registered { alias: String, name: String },
    /// Directory or `.http` file opened without registering it.
    Path(PathBuf),
}

impl WorkspaceTarget {
    pub fn personal() -> Self {
        Self::Local {
            slug: DEFAULT_PERSONAL_SLUG.to_string(),
            name: DEFAULT_PERSONAL_NAME.to_string(),
        }
    }

    pub fn name(&self) -> String {
        match self {
            Self::Local { name, .. } | Self::Registered { name, .. } => name.clone(),
            Self::Path(path) => path_display_name(path),
        }
    }
}

/// What to do with the drafts of the workspace being left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftChoice {
    Keep,
    Bring,
    NewWorkspace,
    Cancel,
}

impl DraftChoice {
    const ALL: &'static [Self] = &[Self::Keep, Self::Bring, Self::NewWorkspace, Self::Cancel];
    /// Offered when the target is itself a brand-new workspace.
    const TO_NEW_WORKSPACE: &'static [Self] = &[Self::Keep, Self::Bring, Self::Cancel];
}

/// A directory or file opened without registering it, remembered until Nuntio exits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedPath {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
}

/// One selectable entry on the Workspaces screen.
#[derive(Debug, Clone)]
pub enum HubEntry {
    Local(PersonalWorkspaceInfo),
    Opened(OpenedPath),
    Project {
        alias: String,
        entry: Box<ProjectEntry>,
    },
}

impl HubEntry {
    pub fn workspace_id(&self) -> &str {
        match self {
            Self::Local(info) => &info.id,
            Self::Opened(opened) => &opened.id,
            Self::Project { entry, .. } => &entry.id,
        }
    }

    pub(crate) fn target(&self) -> WorkspaceTarget {
        match self {
            Self::Local(info) => WorkspaceTarget::Local {
                slug: info.slug.clone(),
                name: info.name.clone(),
            },
            Self::Opened(opened) => WorkspaceTarget::Path(opened.path.clone()),
            Self::Project { alias, entry } => WorkspaceTarget::Registered {
                alias: alias.clone(),
                name: entry.name.clone(),
            },
        }
    }
}

/// In-memory state of a workspace that is not currently active.
#[derive(Debug, Clone, Default)]
pub(crate) struct ParkedWorkspace {
    /// Drafts as written, with later edits still in `TuiApp::overrides`.
    pub(crate) drafts: Vec<String>,
    /// The same drafts with those edits applied, without blank ones. Edits are looked up by
    /// workspace and title, so only this form can be merged into another workspace.
    composed: Vec<String>,
    pub(crate) tab_bar: TabBarState,
    pub(crate) selected_request_id: Option<String>,
}

pub(crate) fn path_display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Workspace")
        .to_string()
}

pub fn draft_count_label(count: usize) -> String {
    if count == 1 {
        "1 draft".to_string()
    } else {
        format!("{count} drafts")
    }
}

impl TuiApp {
    // ---- Workspaces screen -------------------------------------------------------------------

    /// Every workspace listed on the Workspaces screen, in display order.
    /// `project_selected` indexes into this list.
    pub fn hub_entries(&self) -> Vec<HubEntry> {
        let query = self.project_search.trim().to_ascii_lowercase();
        let matches = |haystacks: &[&str]| {
            query.is_empty()
                || haystacks
                    .iter()
                    .any(|h| h.to_ascii_lowercase().contains(&query))
        };

        let mut entries: Vec<HubEntry> = self
            .personal_workspaces()
            .into_iter()
            .filter(|ws| matches(&[&ws.name, &ws.slug]))
            .map(HubEntry::Local)
            .collect();
        entries.extend(
            self.opened_paths
                .iter()
                .filter(|opened| self.registry.find_by_path(&opened.path).is_none())
                .filter(|opened| matches(&[&opened.name, &opened.path.to_string_lossy()]))
                .cloned()
                .map(HubEntry::Opened),
        );
        entries.extend(self.filtered_projects().into_iter().map(|(alias, entry)| {
            HubEntry::Project {
                alias,
                entry: Box::new(entry),
            }
        }));
        entries
    }

    pub fn selected_hub_entry(&self) -> Option<HubEntry> {
        self.hub_entries().into_iter().nth(self.project_selected)
    }

    /// Alias of the highlighted registered project, if the highlight is on one.
    pub(crate) fn selected_project_alias(&self) -> Option<String> {
        match self.selected_hub_entry() {
            Some(HubEntry::Project { alias, .. }) => Some(alias),
            _ => None,
        }
    }

    pub(crate) fn show_workspaces_screen(&mut self) {
        self.screen = Screen::ProjectSelector;
        self.reset_hub_selection();
    }

    /// Highlight the first search match or, without a search, the most recent registered project.
    pub(crate) fn reset_hub_selection(&mut self) {
        self.project_selected = if self.project_search.trim().is_empty() {
            self.hub_entries()
                .iter()
                .position(|e| matches!(e, HubEntry::Project { .. }))
                .unwrap_or(0)
        } else {
            0
        };
    }

    /// Keep the highlight on a workspace whose position in the list may have changed.
    pub(crate) fn highlight_workspace(&mut self, workspace_id: &str) {
        if let Some(idx) = self
            .hub_entries()
            .iter()
            .position(|e| e.workspace_id() == workspace_id)
        {
            self.project_selected = idx;
        }
    }

    pub(crate) fn highlight_project(&mut self, project_alias: &str) {
        if let Some(id) = self.registry.get(project_alias).map(|e| e.id.clone()) {
            self.highlight_workspace(&id);
        }
    }

    pub(crate) fn clamp_hub_selection(&mut self) {
        let last = self.hub_entries().len().saturating_sub(1);
        self.project_selected = self.project_selected.min(last);
    }

    pub(crate) fn open_selected_hub_entry(&mut self) -> Vec<Effect> {
        match self.selected_hub_entry() {
            Some(entry) => self.request_workspace_switch(entry.target()),
            None => Vec::new(),
        }
    }

    /// Unsaved drafts held by any workspace, whether active, parked, or only on disk.
    pub fn draft_count_for(&self, workspace_id: &str) -> usize {
        if self.is_active_workspace(workspace_id) {
            self.composed_draft_count()
        } else {
            self.stored_drafts(workspace_id).len()
        }
    }

    /// Unsaved drafts held in memory, across every workspace visited since launch.
    pub(crate) fn draft_count_in_session(&self) -> usize {
        let parked: usize = self.parked.values().map(|p| p.composed.len()).sum();
        self.composed_draft_count() + parked
    }

    // ---- Switching ---------------------------------------------------------------------------

    pub fn is_active_workspace(&self, workspace_id: &str) -> bool {
        self.active_project
            .as_ref()
            .is_some_and(|p| p.id == workspace_id)
    }

    /// Open `target`, first asking what to do with unsaved drafts in the workspace being left.
    pub fn request_workspace_switch(&mut self, target: WorkspaceTarget) -> Vec<Effect> {
        let target = self.resolve_registered_path(target);
        let draft_count = self.composed_draft_count();
        if draft_count == 0 || self.is_active_workspace(&self.target_workspace_id(&target)) {
            return self.switch_workspace(target, false);
        }
        let is_new = matches!(
            &target,
            WorkspaceTarget::Local { slug, .. }
                if slug != DEFAULT_PERSONAL_SLUG
                    && !self.ctx.paths.personal_workspace_dir(slug).is_dir()
        );
        self.overlay = Some(Overlay::ConfirmSwitchWorkspace {
            target,
            draft_count,
            choices: if is_new {
                DraftChoice::TO_NEW_WORKSPACE
            } else {
                DraftChoice::ALL
            },
            selected: 0,
        });
        Vec::new()
    }

    fn switch_workspace(&mut self, target: WorkspaceTarget, bring_drafts: bool) -> Vec<Effect> {
        self.bring_drafts = bring_drafts;
        let opened = match &target {
            WorkspaceTarget::Local { slug, name } => self.open_local_workspace(slug, Some(name)),
            WorkspaceTarget::Registered { alias, .. } if self.async_workspace_indexing => {
                match self.start_async_open_registered_project(alias) {
                    Ok(effects) => return effects,
                    Err(e) => Err(e),
                }
            }
            WorkspaceTarget::Registered { alias, .. } => self.open_registered_project(alias),
            WorkspaceTarget::Path(path) => self.open_path(path),
        };
        match opened {
            Ok(()) => vec![Effect::SaveSession],
            Err(e) => {
                self.bring_drafts = false;
                self.set_status(format!("Failed to open {}: {e}", target.name()), true);
                Vec::new()
            }
        }
    }

    /// Open (creating it if needed) a Nuntio-managed local workspace.
    pub(crate) fn open_local_workspace(
        &mut self,
        slug: &str,
        display_name: Option<&str>,
    ) -> Result<(), NuntioError> {
        let info = ensure_personal_workspace(&self.ctx.paths, slug, display_name)?;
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

    /// A path that has been registered is opened as that project, like `open_path` does.
    fn resolve_registered_path(&self, target: WorkspaceTarget) -> WorkspaceTarget {
        if let WorkspaceTarget::Path(path) = &target
            && let Some((alias, entry)) =
                self.registry.find_by_path(&canonicalize_best_effort(path))
        {
            return WorkspaceTarget::Registered {
                alias,
                name: entry.name.clone(),
            };
        }
        target
    }

    pub(crate) fn target_workspace_id(&self, target: &WorkspaceTarget) -> String {
        match target {
            WorkspaceTarget::Local { slug, .. } => personal_workspace_id(slug),
            WorkspaceTarget::Registered { alias, .. } => self
                .registry
                .get(alias)
                .map(|entry| entry.id.clone())
                .unwrap_or_default(),
            WorkspaceTarget::Path(path) => unregistered_workspace_id(path),
        }
    }

    // ---- Drafts ------------------------------------------------------------------------------

    pub(crate) fn scratchpad_document(&self) -> Option<&WorkspaceDocument> {
        self.workspace
            .as_ref()?
            .directories
            .iter()
            .find(|d| d.rel_path == "[Scratchpad]")?
            .documents
            .first()
    }

    /// Drafts of the active workspace with their in-memory edits applied, skipping blank ones
    /// (`Ctrl+N` with nothing typed). Contains literal credentials: never write this to disk.
    fn composed_drafts(&self) -> Vec<String> {
        let (Some(doc), Some(project)) = (self.scratchpad_document(), &self.active_project) else {
            return Vec::new();
        };
        doc.requests
            .iter()
            .filter_map(|req| {
                let edits = self
                    .overrides
                    .get(&project.id, &self.active_env, &req.identity.stable_id)
                    .filter(|ov| !ov.is_empty());
                let effective = apply_overrides_to_block(&req.block, edits);
                if is_blank_draft(&effective) {
                    None
                } else if edits.is_some() {
                    Some(format_draft_snippet(&effective, &req.label))
                } else {
                    Some(draft_block_source(&doc.raw_content, &req.block))
                }
            })
            .collect()
    }

    pub fn composed_draft_count(&self) -> usize {
        self.composed_drafts().len()
    }

    fn drafts_from_disk(&self, workspace_id: &str) -> Vec<String> {
        if self.effective_config.restore_drafts.value {
            load_workspace_drafts(&self.ctx.paths, workspace_id)
        } else {
            Vec::new()
        }
    }

    /// Composed drafts of a workspace that is not active.
    pub(crate) fn stored_drafts(&self, workspace_id: &str) -> Vec<String> {
        if let Some(parked) = self.parked.get(workspace_id) {
            return parked.composed.clone();
        }
        self.drafts_from_disk(workspace_id)
            .into_iter()
            .filter(|snippet| !parse_document(snippet).blocks.iter().all(is_blank_draft))
            .collect()
    }

    /// Remember the active workspace's drafts, tabs and selection so returning restores them.
    pub(crate) fn park_active_workspace(&mut self) {
        let Some(id) = self.active_project.as_ref().map(|p| p.id.clone()) else {
            return;
        };
        self.sync_active_tab_state();
        self.sync_session_snapshot();
        self.persist_active_drafts();
        self.parked.insert(
            id,
            ParkedWorkspace {
                drafts: self.scratchpad_snippets.clone(),
                composed: self.composed_drafts(),
                tab_bar: self.tab_bar.clone(),
                selected_request_id: self.selected_request_id.clone(),
            },
        );
    }

    /// Take back what [`Self::park_active_workspace`] stored, or the drafts on disk, and add
    /// `incoming` drafts. Also returns the position of the first added draft.
    pub(crate) fn unpark_workspace(
        &mut self,
        project: &ActiveProject,
        mut incoming: Vec<String>,
    ) -> (ParkedWorkspace, Option<usize>) {
        if project.registered {
            // Registering a folder gives it a new identity. Drafts written before that follow it.
            let previous_id = unregistered_workspace_id(&project.target_path);
            let previous = self.stored_drafts(&previous_id);
            if !previous.is_empty() {
                self.parked.remove(&previous_id);
                let _ = clear_workspace_drafts(&self.ctx.paths, &previous_id);
                incoming.splice(0..0, previous);
            }
        }

        let composed = self.stored_drafts(&project.id);
        let mut parked = self
            .parked
            .remove(&project.id)
            .unwrap_or_else(|| ParkedWorkspace {
                drafts: self.drafts_from_disk(&project.id),
                ..Default::default()
            });
        if incoming.is_empty() {
            return (parked, None);
        }
        let first_added = composed.len();
        parked.drafts = merge_drafts(composed, incoming);
        self.overrides.forget_document(&project.id, "[Scratchpad]");
        (parked, Some(first_added))
    }

    /// Remove the active workspace's drafts so they can be added to another one.
    pub(crate) fn take_composed_drafts(&mut self) -> Vec<String> {
        let drafts = self.composed_drafts();
        self.remove_active_drafts();
        drafts
    }

    /// Move the active workspace's drafts into a local workspace, creating it if needed.
    fn move_drafts_to_local_workspace(&mut self, display_name: &str) -> Result<(), NuntioError> {
        let slug = workspace_slug_for_name(&self.ctx.paths, display_name)?;
        let id = personal_workspace_id(&slug);
        if self.is_active_workspace(&id) {
            return Err(NuntioError::InvalidArgument(
                "the drafts are already in that workspace; choose another name".to_string(),
            ));
        }
        ensure_personal_workspace(&self.ctx.paths, &slug, Some(display_name))?;
        let drafts = merge_drafts(self.stored_drafts(&id), self.composed_drafts());
        if self.effective_config.restore_drafts.value {
            save_workspace_drafts(&self.ctx.paths, &id, &sanitize_draft_snippets(&drafts))?;
        }
        self.overrides.forget_document(&id, "[Scratchpad]");
        let parked = self.parked.entry(id).or_default();
        parked.composed = drafts.clone();
        parked.drafts = drafts;
        self.remove_active_drafts();
        Ok(())
    }

    // ---- Overlays ----------------------------------------------------------------------------

    pub(crate) fn handle_confirm_switch_key(
        &mut self,
        ev: KeyEvent,
        target: WorkspaceTarget,
        draft_count: usize,
        choices: &'static [DraftChoice],
        selected: usize,
    ) -> Vec<Effect> {
        let selected = match ev.code {
            KeyCode::Esc => return self.cancel_workspace_switch(),
            KeyCode::Enter => {
                return match choices.get(selected) {
                    Some(DraftChoice::Keep) => self.switch_workspace(target, false),
                    Some(DraftChoice::Bring) => self.switch_workspace(target, true),
                    Some(DraftChoice::NewWorkspace) => {
                        self.overlay = Some(Overlay::CreatePersonalWorkspace {
                            name: String::new(),
                            error: None,
                            then_open: Some(target),
                        });
                        Vec::new()
                    }
                    Some(DraftChoice::Cancel) | None => self.cancel_workspace_switch(),
                };
            }
            KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') => (selected + 1) % choices.len(),
            KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') => {
                (selected + choices.len() - 1) % choices.len()
            }
            _ => selected,
        };
        self.overlay = Some(Overlay::ConfirmSwitchWorkspace {
            target,
            draft_count,
            choices,
            selected,
        });
        Vec::new()
    }

    fn cancel_workspace_switch(&mut self) -> Vec<Effect> {
        self.set_status("Stayed in the current workspace", false);
        Vec::new()
    }

    pub(crate) fn handle_create_workspace_key(
        &mut self,
        ev: KeyEvent,
        mut name: String,
        mut error: Option<String>,
        then_open: Option<WorkspaceTarget>,
    ) -> Vec<Effect> {
        match ev.code {
            // Backing out of naming a workspace returns to the choice that led here
            KeyCode::Esc => {
                return match then_open {
                    Some(target) => self.request_workspace_switch(target),
                    None => Vec::new(),
                };
            }
            KeyCode::Enter => {
                let display_name = name.trim().to_string();
                let outcome = match then_open.clone() {
                    Some(target) => self
                        .move_drafts_to_local_workspace(&display_name)
                        .map(|()| target),
                    None => workspace_slug_for_name(&self.ctx.paths, &display_name).map(|slug| {
                        WorkspaceTarget::Local {
                            slug,
                            name: display_name,
                        }
                    }),
                };
                match outcome {
                    Ok(target) => return self.request_workspace_switch(target),
                    Err(e) => error = Some(e.to_string()),
                }
            }
            KeyCode::Backspace => {
                name.pop();
                error = None;
            }
            KeyCode::Char(c) if !ev.modifiers.contains(KeyModifiers::CONTROL) => {
                name.push(c);
                error = None;
            }
            _ => {}
        }
        self.overlay = Some(Overlay::CreatePersonalWorkspace {
            name,
            error,
            then_open,
        });
        Vec::new()
    }
}
