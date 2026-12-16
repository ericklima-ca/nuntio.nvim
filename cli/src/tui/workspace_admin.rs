//! Deleting, renaming and un-listing workspaces from the Workspaces screen.

use std::fs;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::drafts::{clear_workspace_drafts, sanitize_draft_snippets};
use crate::app::workspace::{WorkspaceIndex, discover_workspace};
use crate::app::workspaces::{
    DEFAULT_PERSONAL_SLUG, PersonalWorkspaceInfo, personal_workspace_id, rename_personal_workspace,
    trash_personal_workspace, validate_display_name,
};
use crate::cookies::workspace_cookie_dir;
use crate::error::NuntioError;
use crate::tui::action::{Effect, Overlay, Screen};
use crate::tui::app::TuiApp;
use crate::tui::switcher::{HubEntry, OpenedPath, WorkspaceTarget};

impl TuiApp {
    /// Remove the highlighted workspace. What that means depends on who owns its files: Nuntio's
    /// own workspaces are deleted, everything else is only taken off the list.
    pub(crate) fn request_remove_hub_entry(&mut self) {
        match self.selected_hub_entry() {
            Some(HubEntry::Local(info)) => self.request_delete_workspace(info),
            Some(HubEntry::Opened(opened)) => self.unlist_opened_path(&opened),
            Some(HubEntry::Project { alias, entry }) => {
                self.overlay = Some(Overlay::ConfirmRemoveProject {
                    alias,
                    name: entry.name,
                    path: entry.path,
                    confirm_focused: false,
                });
            }
            None => {}
        }
    }

    fn unlist_opened_path(&mut self, opened: &OpenedPath) {
        if self.is_active_workspace(&opened.id) {
            self.set_status(
                format!(
                    "Open another workspace before taking {} off the list",
                    opened.name
                ),
                true,
            );
            return;
        }
        self.opened_paths.retain(|o| o.id != opened.id);
        self.clamp_hub_selection();
        self.set_status(
            format!("Took {} off the list (nothing deleted)", opened.name),
            false,
        );
    }

    fn request_delete_workspace(&mut self, info: PersonalWorkspaceInfo) {
        if info.slug == DEFAULT_PERSONAL_SLUG {
            self.set_status("Personal is always available and cannot be deleted", false);
            return;
        }
        if self.has_running_requests(&info.id) {
            self.set_status(
                format!("Cancel the running requests in {} first", info.name),
                true,
            );
            return;
        }
        let saved_requests = discover_workspace(
            &info.id,
            &info.path,
            None,
            self.effective_config.transport.value,
        )
        .ok()
        .as_ref()
        .map(WorkspaceIndex::total_requests);
        self.overlay = Some(Overlay::ConfirmDeleteWorkspace {
            saved_requests,
            draft_count: self.draft_count_for(&info.id),
            slug: info.slug,
            name: info.name,
            confirm_focused: false,
        });
    }

    fn has_running_requests(&self, workspace_id: &str) -> bool {
        let load_test = self.active_load_cancel.is_some() && self.is_active_workspace(workspace_id);
        load_test
            || self
                .executions
                .values()
                .any(|e| e.phase.is_active() && e.snapshot.project_id == workspace_id)
    }

    pub(crate) fn handle_confirm_delete_key(
        &mut self,
        ev: KeyEvent,
        slug: String,
        name: String,
        saved_requests: Option<usize>,
        draft_count: usize,
        mut confirm_focused: bool,
    ) -> Vec<Effect> {
        match ev.code {
            KeyCode::Esc | KeyCode::Char('n') => return Vec::new(),
            KeyCode::Enter if confirm_focused => return self.delete_local_workspace(&slug, &name),
            KeyCode::Enter => return Vec::new(),
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Tab
            | KeyCode::BackTab
            | KeyCode::Char('h')
            | KeyCode::Char('l') => confirm_focused = !confirm_focused,
            _ => {}
        }
        self.overlay = Some(Overlay::ConfirmDeleteWorkspace {
            slug,
            name,
            saved_requests,
            draft_count,
            confirm_focused,
        });
        Vec::new()
    }

    /// Move a local workspace and its drafts to the trash, and forget everything else stored
    /// about it so that a later workspace with the same name starts clean.
    fn delete_local_workspace(&mut self, slug: &str, name: &str) -> Vec<Effect> {
        let id = personal_workspace_id(slug);
        let selected = self.project_selected;
        if self.is_active_workspace(&id) {
            // Leaving it parks its drafts, so nothing is lost if moving the folder fails
            if let Err(e) = self.open_local_workspace(DEFAULT_PERSONAL_SLUG, None) {
                self.set_status(format!("Could not leave {name}: {e}"), true);
                return Vec::new();
            }
            self.screen = Screen::ProjectSelector;
        }

        let drafts = if self.effective_config.restore_drafts.value {
            sanitize_draft_snippets(&self.stored_drafts(&id))
        } else {
            Vec::new() // drafts must never reach the disk
        };
        match trash_personal_workspace(&self.ctx.paths, slug, &drafts) {
            Ok(_) => {
                self.forget_workspace(&id);
                self.set_status(format!("Moved {name} to the trash"), false);
            }
            Err(e) => self.set_status(format!("Could not delete {name}: {e}"), true),
        }
        self.project_selected = selected;
        self.clamp_hub_selection();
        vec![Effect::SaveSession]
    }

    fn forget_workspace(&mut self, id: &str) {
        self.parked.remove(id);
        self.overrides.forget_project(id);
        self.session_var_overrides.clear_project(id);
        self.session.projects.remove(id);
        if self.session.last_project_id.as_deref() == Some(id) {
            self.session.last_project_id = None;
        }
        let _ = clear_workspace_drafts(&self.ctx.paths, id);
        let _ = fs::remove_dir_all(workspace_cookie_dir(&self.ctx.paths, id));
    }

    // ---- Renaming ----------------------------------------------------------------------------

    pub(crate) fn request_rename_hub_entry(&mut self) {
        match self.selected_hub_entry() {
            Some(HubEntry::Opened(_)) => {
                self.set_status("Register this folder (a) to give it a name", false);
            }
            Some(entry) => {
                let target = entry.target();
                self.overlay = Some(Overlay::RenameWorkspace {
                    name: target.name(),
                    target,
                    error: None,
                });
            }
            None => {}
        }
    }

    pub(crate) fn handle_rename_workspace_key(
        &mut self,
        ev: KeyEvent,
        target: WorkspaceTarget,
        mut name: String,
        mut error: Option<String>,
    ) -> Vec<Effect> {
        match ev.code {
            KeyCode::Esc => return Vec::new(),
            KeyCode::Enter => match self.rename_workspace(&target, &name) {
                Ok(()) => return Vec::new(),
                Err(e) => error = Some(e.to_string()),
            },
            KeyCode::Backspace => {
                name.pop();
                error = None;
            }
            KeyCode::Char('u') if ev.modifiers.contains(KeyModifiers::CONTROL) => {
                name.clear();
                error = None;
            }
            KeyCode::Char(c) if !ev.modifiers.contains(KeyModifiers::CONTROL) => {
                name.push(c);
                error = None;
            }
            _ => {}
        }
        self.overlay = Some(Overlay::RenameWorkspace {
            target,
            name,
            error,
        });
        Vec::new()
    }

    fn rename_workspace(
        &mut self,
        target: &WorkspaceTarget,
        new_name: &str,
    ) -> Result<(), NuntioError> {
        let name = match target {
            WorkspaceTarget::Local { slug, .. } => {
                rename_personal_workspace(&self.ctx.paths, slug, new_name)?
            }
            WorkspaceTarget::Registered { alias, .. } => {
                let name = validate_display_name(new_name)?;
                self.registry.rename(alias, None, Some(name.clone()))?;
                self.registry.save(&self.ctx.paths)?;
                name
            }
            WorkspaceTarget::Path(_) => return Ok(()),
        };

        let id = self.target_workspace_id(target);
        if let Some(active) = self.active_project.as_mut().filter(|p| p.id == id) {
            // A name in the project's own `nuntio.toml` wins over the registered one
            let own_name = self
                .project_config
                .as_ref()
                .and_then(|cfg| cfg.project.name.as_ref());
            if !active.registered || own_name.is_none() {
                active.name = name.clone();
            }
        }
        self.highlight_workspace(&id);
        self.set_status(format!("Renamed to {name}"), false);
        Ok(())
    }
}
