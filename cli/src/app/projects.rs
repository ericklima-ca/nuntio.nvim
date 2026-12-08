use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::app::paths::{AppPaths, canonicalize_best_effort, expand_tilde, write_atomic};
use crate::error::NuntioError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    Directory,
    File,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    Available,
    Missing,
    InvalidPath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub id: String,
    pub path: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_environment: Option<String>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_opened_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_request_id: Option<String>,
}

impl ProjectEntry {
    pub fn resolved_path(&self) -> PathBuf {
        canonicalize_best_effort(&expand_tilde(&self.path))
    }

    pub fn status(&self) -> ProjectStatus {
        let p = expand_tilde(&self.path);
        if !p.exists() {
            return ProjectStatus::Missing;
        }
        if p.is_dir() || is_http_file(&p) {
            ProjectStatus::Available
        } else {
            ProjectStatus::InvalidPath
        }
    }

    pub fn kind(&self) -> ProjectKind {
        let p = expand_tilde(&self.path);
        if p.is_file() {
            ProjectKind::File
        } else {
            ProjectKind::Directory
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectRegistryFile {
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectEntry>,
}

/// Persistent registered projects registry stored at `~/.config/nuntio/projects.toml`.
///
/// Removing a registration only modifies `projects.toml` and NEVER deletes project
/// directories, source files, or history records.
#[derive(Debug, Clone, Default)]
pub struct ProjectRegistry {
    data: ProjectRegistryFile,
}

pub fn is_http_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("http") || ext.eq_ignore_ascii_case("rest"))
}

pub fn validate_alias(alias: &str) -> Result<(), NuntioError> {
    if alias.is_empty() {
        return Err(NuntioError::InvalidArgument(
            "project alias cannot be empty".to_string(),
        ));
    }
    if !alias
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(NuntioError::InvalidArgument(format!(
            "invalid project alias '{alias}': use only ASCII letters, digits, '-', '_', or '.'"
        )));
    }
    Ok(())
}

/// Derive a deterministic, collision-resistant workspace identifier for an unregistered path.
/// Kept distinct from registered UUID project IDs so unrelated histories never merge accidentally.
pub fn unregistered_workspace_id(root_path: &Path) -> String {
    let canonical = canonicalize_best_effort(root_path);
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("unreg:{hex}")
}

impl ProjectRegistry {
    pub fn load(paths: &AppPaths) -> Result<Self, NuntioError> {
        let path = paths.projects_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path).map_err(|e| NuntioError::Io {
            path: path.clone(),
            message: format!("failed to read project registry: {e}"),
        })?;
        let data: ProjectRegistryFile = toml::from_str(&raw).map_err(|e| NuntioError::Config {
            path: Some(path),
            message: format!("corrupted projects.toml (refusing to overwrite): {e}"),
        })?;
        Ok(Self { data })
    }

    pub fn save(&self, paths: &AppPaths) -> Result<PathBuf, NuntioError> {
        let path = paths.projects_file();
        let body = toml::to_string_pretty(&self.data).map_err(|e| NuntioError::Config {
            path: Some(path.clone()),
            message: format!("failed to serialize projects.toml: {e}"),
        })?;
        write_atomic(&path, body.as_bytes())?;
        Ok(path)
    }

    pub fn entries(&self) -> &BTreeMap<String, ProjectEntry> {
        &self.data.projects
    }

    /// Return projects ordered by favorite first, then most recently opened, then alias.
    pub fn list_ordered(&self) -> Vec<(String, &ProjectEntry)> {
        let mut items: Vec<(String, &ProjectEntry)> = self
            .data
            .projects
            .iter()
            .map(|(k, v)| (k.clone(), v))
            .collect();
        items.sort_by(|(a_alias, a), (b_alias, b)| {
            b.favorite
                .cmp(&a.favorite)
                .then_with(|| b.last_opened_at.cmp(&a.last_opened_at))
                .then_with(|| a_alias.cmp(b_alias))
        });
        items
    }

    pub fn get(&self, alias: &str) -> Option<&ProjectEntry> {
        self.data.projects.get(alias)
    }

    pub fn get_by_id(&self, id: &str) -> Option<(String, &ProjectEntry)> {
        self.data
            .projects
            .iter()
            .find(|(_, entry)| entry.id == id)
            .map(|(alias, entry)| (alias.clone(), entry))
    }

    /// Find an already-registered project matching the canonicalized path.
    pub fn find_by_path(&self, target_path: &Path) -> Option<(String, &ProjectEntry)> {
        let canonical = canonicalize_best_effort(target_path);
        self.data
            .projects
            .iter()
            .find(|(_, entry)| entry.resolved_path() == canonical)
            .map(|(alias, entry)| (alias.clone(), entry))
    }

    /// Register a directory or `.http`/`.rest` file under `alias`.
    /// Prevents duplicate aliases and duplicate canonical paths.
    pub fn add(
        &mut self,
        alias: &str,
        raw_path: &Path,
        display_name: Option<String>,
        default_environment: Option<String>,
    ) -> Result<&ProjectEntry, NuntioError> {
        validate_alias(alias)?;
        if self.data.projects.contains_key(alias) {
            return Err(NuntioError::InvalidArgument(format!(
                "project alias '{alias}' is already registered"
            )));
        }

        let expanded = expand_tilde(&raw_path.to_string_lossy());
        if !expanded.exists() {
            return Err(NuntioError::Io {
                path: expanded,
                message: "project path does not exist".to_string(),
            });
        }
        if !expanded.is_dir() && !is_http_file(&expanded) {
            return Err(NuntioError::InvalidArgument(format!(
                "'{}' is neither a directory nor an .http/.rest file",
                expanded.display()
            )));
        }

        let canonical = canonicalize_best_effort(&expanded);
        if let Some((existing_alias, _)) = self.find_by_path(&canonical) {
            return Err(NuntioError::InvalidArgument(format!(
                "path '{}' is already registered under alias '{existing_alias}'",
                canonical.display()
            )));
        }

        let inferred_name = display_name
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| {
                canonical
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(alias)
                    .to_string()
            });

        let entry = ProjectEntry {
            id: Uuid::new_v4().to_string(),
            path: canonical.to_string_lossy().into_owned(),
            name: inferred_name,
            default_environment: default_environment.filter(|e| !e.trim().is_empty()),
            favorite: false,
            last_opened_at: None,
            last_environment: None,
            last_request_id: None,
        };

        self.data.projects.insert(alias.to_string(), entry);
        Ok(self.data.projects.get(alias).unwrap())
    }

    /// Rename a project's alias and/or display name while keeping its stable `id`.
    pub fn rename(
        &mut self,
        old_alias: &str,
        new_alias: Option<&str>,
        new_name: Option<String>,
    ) -> Result<String, NuntioError> {
        let Some(mut entry) = self.data.projects.remove(old_alias) else {
            return Err(NuntioError::InvalidArgument(format!(
                "project '{old_alias}' is not registered"
            )));
        };

        let target_alias = if let Some(na) = new_alias {
            if let Err(err) = validate_alias(na) {
                self.data.projects.insert(old_alias.to_string(), entry);
                return Err(err);
            }
            if na != old_alias && self.data.projects.contains_key(na) {
                self.data.projects.insert(old_alias.to_string(), entry);
                return Err(NuntioError::InvalidArgument(format!(
                    "project alias '{na}' is already registered"
                )));
            }
            na.to_string()
        } else {
            old_alias.to_string()
        };

        if let Some(name) = new_name
            && !name.trim().is_empty()
        {
            entry.name = name;
        }

        self.data.projects.insert(target_alias.clone(), entry);
        Ok(target_alias)
    }

    /// Update a registered project's path (e.g. after moving a repository) while keeping its `id`.
    pub fn update_path(&mut self, alias: &str, new_raw_path: &Path) -> Result<(), NuntioError> {
        if !self.data.projects.contains_key(alias) {
            return Err(NuntioError::InvalidArgument(format!(
                "project '{alias}' is not registered"
            )));
        }
        let expanded = expand_tilde(&new_raw_path.to_string_lossy());
        if !expanded.exists() {
            return Err(NuntioError::Io {
                path: expanded,
                message: "new project path does not exist".to_string(),
            });
        }
        if !expanded.is_dir() && !is_http_file(&expanded) {
            return Err(NuntioError::InvalidArgument(format!(
                "'{}' is neither a directory nor an .http/.rest file",
                expanded.display()
            )));
        }
        let canonical = canonicalize_best_effort(&expanded);
        if let Some((other_alias, _)) = self.find_by_path(&canonical)
            && other_alias != alias
        {
            return Err(NuntioError::InvalidArgument(format!(
                "path '{}' is already registered under alias '{other_alias}'",
                canonical.display()
            )));
        }
        if let Some(entry) = self.data.projects.get_mut(alias) {
            entry.path = canonical.to_string_lossy().into_owned();
        }
        Ok(())
    }

    /// Unregister a project from `projects.toml`. Never touches filesystem source files or SQLite history.
    pub fn remove(&mut self, alias: &str) -> Result<ProjectEntry, NuntioError> {
        self.data.projects.remove(alias).ok_or_else(|| {
            NuntioError::InvalidArgument(format!("project '{alias}' is not registered"))
        })
    }

    pub fn toggle_favorite(&mut self, alias: &str) -> Result<bool, NuntioError> {
        let entry = self.data.projects.get_mut(alias).ok_or_else(|| {
            NuntioError::InvalidArgument(format!("project '{alias}' is not registered"))
        })?;
        entry.favorite = !entry.favorite;
        Ok(entry.favorite)
    }

    pub fn record_opened(
        &mut self,
        alias: &str,
        environment: Option<&str>,
        request_id: Option<&str>,
    ) {
        if let Some(entry) = self.data.projects.get_mut(alias) {
            entry.last_opened_at = Some(Utc::now().to_rfc3339());
            if let Some(env) = environment {
                entry.last_environment = Some(env.to_string());
            }
            if let Some(req) = request_id {
                entry.last_request_id = Some(req.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_deduplicates_renames_and_removes_without_deleting_files() {
        let app_dir = tempfile::tempdir().unwrap();
        let proj_dir = tempfile::tempdir().unwrap();
        let req_file = proj_dir.path().join("api.http");
        fs::write(&req_file, "GET https://example.com\n").unwrap();

        let paths = AppPaths::from_root(app_dir.path());
        let mut reg = ProjectRegistry::load(&paths).unwrap();

        let entry = reg
            .add(
                "catalog",
                proj_dir.path(),
                Some("Catalog API".into()),
                Some("dev".into()),
            )
            .unwrap()
            .clone();
        assert_eq!(entry.name, "Catalog API");
        assert_eq!(entry.status(), ProjectStatus::Available);

        // Duplicate canonical path is rejected
        assert!(reg.add("catalog2", proj_dir.path(), None, None).is_err());

        // Symlink to same directory is also deduplicated
        #[cfg(unix)]
        {
            let link_parent = tempfile::tempdir().unwrap();
            let link_path = link_parent.path().join("catalog-link");
            std::os::unix::fs::symlink(proj_dir.path(), &link_path).unwrap();
            assert!(reg.add("via-link", &link_path, None, None).is_err());
        }

        // Rename preserves stable UUID
        let new_alias = reg
            .rename("catalog", Some("catalog-v2"), Some("Catalog V2".into()))
            .unwrap();
        assert_eq!(new_alias, "catalog-v2");
        assert_eq!(reg.get("catalog-v2").unwrap().id, entry.id);

        // Save and reload survives restart
        reg.save(&paths).unwrap();
        let mut reloaded = ProjectRegistry::load(&paths).unwrap();
        assert_eq!(reloaded.get("catalog-v2").unwrap().id, entry.id);

        // Removing project registration does NOT delete source files
        reloaded.remove("catalog-v2").unwrap();
        reloaded.save(&paths).unwrap();
        assert!(proj_dir.path().exists());
        assert!(req_file.exists());
    }

    #[test]
    fn detects_missing_relocated_project() {
        let app_dir = tempfile::tempdir().unwrap();
        let temp_proj = tempfile::tempdir().unwrap();
        let proj_path = temp_proj.path().to_path_buf();

        let paths = AppPaths::from_root(app_dir.path());
        let mut reg = ProjectRegistry::default();
        reg.add("gone", &proj_path, None, None).unwrap();
        reg.save(&paths).unwrap();

        drop(temp_proj); // delete directory on disk

        let loaded = ProjectRegistry::load(&paths).unwrap();
        assert_eq!(loaded.get("gone").unwrap().status(), ProjectStatus::Missing);
    }
}
