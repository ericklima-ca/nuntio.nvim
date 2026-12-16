pub mod commands;
pub mod config;
pub mod drafts;
pub mod editor;
pub mod environments;
pub mod execution;
pub mod filters;
pub mod history;
pub mod overrides;
pub mod paths;
pub mod projects;
pub mod sanitize;
pub mod session;
pub mod source_edit;
pub mod tty_prompt;
pub mod workspace;
pub mod workspaces;

use std::path::Path;

use crate::app::config::{
    CliConfigOverrides, EffectiveConfig, GlobalConfig, ProjectConfig, RegisteredProjectPrefs,
    SessionConfigOverrides,
};
use crate::app::paths::AppPaths;
use crate::app::projects::ProjectRegistry;
use crate::error::NuntioError;

/// Shared application services facade consumed by both CLI management commands and the TUI.
/// Contains zero dependency on Ratatui or Crossterm.
pub struct AppContext {
    pub paths: AppPaths,
    pub global_config: GlobalConfig,
    pub global_config_present: bool,
}

impl AppContext {
    pub fn load(paths: AppPaths) -> Result<Self, NuntioError> {
        let (global_config, global_config_present) = GlobalConfig::load(&paths)?;
        Ok(Self {
            paths,
            global_config,
            global_config_present,
        })
    }

    pub fn load_default() -> Result<Self, NuntioError> {
        let paths = AppPaths::resolve()?;
        Self::load(paths)
    }

    pub fn load_registry(&self) -> Result<ProjectRegistry, NuntioError> {
        ProjectRegistry::load(&self.paths)
    }

    pub fn open_history(&self) -> Result<history::HistoryStore, NuntioError> {
        history::HistoryStore::open(&self.paths)
    }

    pub fn resolve_effective_config(
        &self,
        project_root: Option<&Path>,
        project_prefs: Option<&RegisteredProjectPrefs>,
        session_overrides: Option<&SessionConfigOverrides>,
        cli_overrides: Option<&CliConfigOverrides>,
    ) -> Result<(EffectiveConfig, Option<ProjectConfig>), NuntioError> {
        let project_cfg = match project_root {
            Some(root) => ProjectConfig::load_from_root(root)?,
            None => None,
        };
        let eff = EffectiveConfig::resolve(
            &self.global_config,
            self.global_config_present,
            project_cfg.as_ref(),
            project_prefs,
            session_overrides,
            cli_overrides,
        )?;
        Ok((eff, project_cfg))
    }
}
