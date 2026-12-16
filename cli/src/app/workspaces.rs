//! Standalone application-managed personal workspaces (`~/.local/share/nuntio/workspaces/<slug>/`).
//!
//! Personal workspaces store ordinary, portable `.http` files and standard `http-client.env.json`
//! definitions so users can launch `nuntio tui` from anywhere without registering a repository,
//! while keeping full Git, CLI, and Neovim interoperability.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::app::paths::{AppPaths, ensure_private_dir, write_atomic_preserving_mode};
use crate::app::projects::is_http_file;
use crate::error::NuntioError;

pub const DEFAULT_PERSONAL_SLUG: &str = "personal";
pub const DEFAULT_PERSONAL_NAME: &str = "Personal";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceKind {
    /// Application-managed local workspace under `$XDG_DATA_HOME/nuntio/workspaces/<slug>/`.
    Personal,
    /// User-owned project directory or `.http` file.
    Project,
    /// Memory-only disposable exploration context.
    Temporary,
}

impl WorkspaceKind {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Personal => "Local workspace",
            Self::Project => "Project",
            Self::Temporary => "Temporary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalWorkspaceInfo {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub path: PathBuf,
    pub exists_on_disk: bool,
}

pub fn personal_workspace_id(slug: &str) -> String {
    format!("personal:{slug}")
}

pub fn personal_slug_from_id(id: &str) -> Option<&str> {
    id.strip_prefix("personal:")
}

/// Validate a managed workspace slug (strictly lowercase ASCII alphanumeric, `-`, `_`).
pub fn validate_workspace_slug(raw: &str) -> Result<String, NuntioError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 48 {
        return Err(NuntioError::InvalidArgument(
            "workspace name must be between 1 and 48 characters".to_string(),
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(NuntioError::InvalidArgument(format!(
            "invalid workspace slug '{raw}': use only lowercase letters, digits, '-', or '_'"
        )));
    }
    Ok(trimmed)
}

/// Convert an arbitrary display name (e.g. `"Commerce APIs"`) into a safe workspace slug.
pub fn slugify_workspace_name(display_name: &str) -> Result<String, NuntioError> {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in display_name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        return Err(NuntioError::InvalidArgument(
            "workspace name must contain at least one letter or digit".to_string(),
        ));
    }
    slug.truncate(48);
    validate_workspace_slug(&slug)
}

/// Lazily initialize a managed personal workspace directory with standard `.http`-compatible
/// environment defaults (`http-client.env.json`) and optional `nuntio.toml` metadata.
/// Never overwrites existing user files.
pub fn ensure_personal_workspace(
    paths: &AppPaths,
    slug: &str,
    display_name: Option<&str>,
) -> Result<PersonalWorkspaceInfo, NuntioError> {
    let slug = validate_workspace_slug(slug)?;
    let dir = paths.personal_workspace_dir(&slug);
    ensure_private_dir(&dir)?;

    let name = display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| {
            if slug == DEFAULT_PERSONAL_SLUG {
                DEFAULT_PERSONAL_NAME.to_string()
            } else {
                humanize_slug(&slug)
            }
        });

    let env_file = dir.join("http-client.env.json");
    if !env_file.exists() {
        let starter_env = "{\n  \"dev\": {},\n  \"local\": {}\n}\n";
        write_atomic_preserving_mode(&env_file, starter_env.as_bytes())?;
    }

    let cfg_file = dir.join("nuntio.toml");
    if !cfg_file.exists() {
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
        let starter_cfg = format!("[project]\nname = \"{escaped}\"\n");
        write_atomic_preserving_mode(&cfg_file, starter_cfg.as_bytes())?;
    }

    Ok(PersonalWorkspaceInfo {
        id: personal_workspace_id(&slug),
        slug,
        name,
        path: dir,
        exists_on_disk: true,
    })
}

/// List all managed personal workspaces, always including the default `Personal` workspace
/// even before its directory has been created on disk.
pub fn list_personal_workspaces(paths: &AppPaths) -> Vec<PersonalWorkspaceInfo> {
    let mut results = Vec::new();
    let default_dir = paths.personal_workspace_dir(DEFAULT_PERSONAL_SLUG);
    let default_name = read_workspace_display_name(&default_dir)
        .unwrap_or_else(|| DEFAULT_PERSONAL_NAME.to_string());
    results.push(PersonalWorkspaceInfo {
        id: personal_workspace_id(DEFAULT_PERSONAL_SLUG),
        slug: DEFAULT_PERSONAL_SLUG.to_string(),
        name: default_name,
        path: default_dir.clone(),
        exists_on_disk: default_dir.is_dir(),
    });

    let ws_root = paths.workspaces_dir();
    if let Ok(entries) = fs::read_dir(&ws_root) {
        let mut extras = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if fs::symlink_metadata(&path)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(true)
            {
                continue;
            }
            let Some(slug_raw) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if slug_raw == DEFAULT_PERSONAL_SLUG {
                continue;
            }
            if let Ok(slug) = validate_workspace_slug(slug_raw) {
                let name =
                    read_workspace_display_name(&path).unwrap_or_else(|| humanize_slug(&slug));
                extras.push(PersonalWorkspaceInfo {
                    id: personal_workspace_id(&slug),
                    slug,
                    name,
                    path,
                    exists_on_disk: true,
                });
            }
        }
        extras.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        });
        results.extend(extras);
    }

    results
}

fn read_workspace_display_name(dir: &Path) -> Option<String> {
    let cfg_path = dir.join("nuntio.toml");
    let raw = fs::read_to_string(&cfg_path).ok()?;
    let val: toml::Value = toml::from_str(&raw).ok()?;
    val.get("project")?
        .get("name")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn humanize_slug(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Validate and normalize a workspace-relative collection filename (e.g. `requests.http`
/// or `api/products.http`), strictly rejecting path traversal, absolute paths, and symlink escapes.
pub fn resolve_safe_collection_path(
    workspace_root: &Path,
    raw_rel: &str,
) -> Result<(String, PathBuf), NuntioError> {
    let trimmed = raw_rel.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return Err(NuntioError::InvalidArgument(
            "collection filename cannot be empty".to_string(),
        ));
    }
    let normalized = if trimmed.ends_with(".http") || trimmed.ends_with(".rest") {
        trimmed
    } else {
        format!("{trimmed}.http")
    };

    let rel_path = Path::new(&normalized);
    if rel_path.is_absolute() {
        return Err(NuntioError::InvalidArgument(
            "collection file path must be relative to the workspace".to_string(),
        ));
    }

    let mut clean_parts: Vec<String> = Vec::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s.starts_with('.') {
                    return Err(NuntioError::InvalidArgument(format!(
                        "invalid collection path segment '{s}'"
                    )));
                }
                clean_parts.push(s.into_owned());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(NuntioError::InvalidArgument(
                    "collection path cannot traverse outside the workspace".to_string(),
                ));
            }
        }
    }

    if clean_parts.is_empty() {
        return Err(NuntioError::InvalidArgument(
            "collection filename cannot be empty".to_string(),
        ));
    }

    let clean_rel = clean_parts.join("/");
    let target = workspace_root.join(&clean_rel);
    if !is_http_file(&target) {
        return Err(NuntioError::InvalidArgument(
            "collection file must end with .http or .rest".to_string(),
        ));
    }

    // Verify no ancestor or target inside workspace_root is a symlink escaping the root
    let mut probe = workspace_root.to_path_buf();
    for part in &clean_parts {
        probe.push(part);
        if let Ok(meta) = fs::symlink_metadata(&probe)
            && meta.file_type().is_symlink()
        {
            return Err(NuntioError::InvalidArgument(
                "refusing to write through a symbolic link inside workspace".to_string(),
            ));
        }
    }

    Ok((clean_rel, target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initializes_personal_workspace_lazily_and_rejects_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());

        let listed = list_personal_workspaces(&paths);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "personal:personal");
        assert!(!listed[0].exists_on_disk);

        let ws = ensure_personal_workspace(&paths, "personal", None).unwrap();
        assert!(ws.path.is_dir());
        assert!(ws.path.join("http-client.env.json").is_file());
        assert!(ws.path.join("nuntio.toml").is_file());

        let (rel, abs) = resolve_safe_collection_path(&ws.path, "products").unwrap();
        assert_eq!(rel, "products.http");
        assert_eq!(abs, ws.path.join("products.http"));

        assert!(resolve_safe_collection_path(&ws.path, "../escape.http").is_err());
        assert!(resolve_safe_collection_path(&ws.path, "/etc/passwd.http").is_err());
        assert!(resolve_safe_collection_path(&ws.path, ".hidden.http").is_err());
    }
}
