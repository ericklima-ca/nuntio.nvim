use std::collections::BTreeMap;
use std::fs;

use serde::{Deserialize, Serialize};

use crate::app::paths::{AppPaths, write_atomic};
use crate::error::NuntioError;

pub const SESSION_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutSessionState {
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: u16,
    #[serde(default = "default_request_ratio")]
    pub request_ratio_percent: u16,
    #[serde(default = "default_orientation")]
    pub orientation: String,
    #[serde(default = "default_true")]
    pub sidebar_visible: bool,
    #[serde(default = "default_true")]
    pub rail_visible: bool,
}

fn default_sidebar_width() -> u16 {
    30
}

fn default_request_ratio() -> u16 {
    44
}

fn default_orientation() -> String {
    "stacked".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for LayoutSessionState {
    fn default() -> Self {
        Self {
            sidebar_width: default_sidebar_width(),
            request_ratio_percent: default_request_ratio(),
            orientation: default_orientation(),
            sidebar_visible: true,
            rail_visible: true,
        }
    }
}

/// Safe, non-sensitive UI restoration state for a single project/workspace.
///
/// Never persists: active network connections, unresolved execution tasks,
/// revealed credentials, temporary secret overrides, clipboard contents, or payloads.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectSessionState {
    pub environment: Option<String>,
    pub selected_request: Option<String>,
    pub active_request_tab: Option<String>,
    pub active_response_tab: Option<String>,
    pub open_tabs: Vec<String>,
    pub layout: LayoutSessionState,
    pub collapsed_nodes: Vec<String>,
    pub recent_searches: Vec<String>,
    /// Last user-imported OpenAPI / Swagger file path or sanitized URL for this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openapi_source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSession {
    pub version: u32,
    pub last_project_id: Option<String>,
    pub projects: BTreeMap<String, ProjectSessionState>,
}

impl Default for AppSession {
    fn default() -> Self {
        Self {
            version: SESSION_VERSION,
            last_project_id: None,
            projects: BTreeMap::new(),
        }
    }
}

impl AppSession {
    /// Load session state. Missing files return a clean default session.
    /// Corrupted or incompatible files return an error rather than silently overwriting.
    pub fn load(paths: &AppPaths) -> Result<(Self, bool), NuntioError> {
        let path = paths.session_file();
        if !path.exists() {
            return Ok((Self::default(), false));
        }
        let raw = fs::read_to_string(&path).map_err(|e| NuntioError::Io {
            path: path.clone(),
            message: format!("failed to read session file: {e}"),
        })?;
        let parsed: Self = serde_json::from_str(&raw).map_err(|e| NuntioError::Config {
            path: Some(path.clone()),
            message: format!("corrupted session.json (refusing to overwrite): {e}"),
        })?;
        if parsed.version != SESSION_VERSION {
            return Err(NuntioError::Config {
                path: Some(path),
                message: format!(
                    "unsupported session.json version {} (expected {SESSION_VERSION})",
                    parsed.version
                ),
            });
        }
        Ok((parsed, true))
    }

    /// Persist safe session state atomically.
    pub fn save(&self, paths: &AppPaths) -> Result<(), NuntioError> {
        let path = paths.session_file();
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| NuntioError::Config {
            path: Some(path.clone()),
            message: format!("failed to serialize session.json: {e}"),
        })?;
        write_atomic(&path, &bytes)
    }

    pub fn project_mut(&mut self, project_id: &str) -> &mut ProjectSessionState {
        self.projects.entry(project_id.to_string()).or_default()
    }

    pub fn record_safe_search(&mut self, project_id: &str, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() || crate::redact::looks_like_credential(trimmed) {
            return;
        }
        let proj = self.project_mut(project_id);
        proj.recent_searches.retain(|q| q != trimmed);
        proj.recent_searches.insert(0, trimmed.to_string());
        proj.recent_searches.truncate(12);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_safe_session_and_rejects_corrupted_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());

        let (mut session, existed) = AppSession::load(&paths).unwrap();
        assert!(!existed);
        session.last_project_id = Some("proj-1".into());
        session.project_mut("proj-1").environment = Some("staging".into());
        session.project_mut("proj-1").selected_request = Some("req-id-1".into());
        session.record_safe_search("proj-1", "products");
        session.record_safe_search("proj-1", "Bearer secret-jwt-token");
        session.save(&paths).unwrap();

        let (loaded, existed) = AppSession::load(&paths).unwrap();
        assert!(existed);
        assert_eq!(loaded.last_project_id.as_deref(), Some("proj-1"));
        assert_eq!(
            loaded.projects["proj-1"].recent_searches,
            vec!["products".to_string()],
            "credential-like search terms must not be persisted"
        );

        // Corrupted file returns error and is not silently overwritten
        fs::write(paths.session_file(), "{ broken json").unwrap();
        assert!(AppSession::load(&paths).is_err());
        assert_eq!(
            fs::read_to_string(paths.session_file()).unwrap(),
            "{ broken json"
        );
    }
}
