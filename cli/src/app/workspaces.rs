//! Standalone application-managed personal workspaces (`~/.local/share/nuntio/workspaces/<slug>/`).
//!
//! Personal workspaces store ordinary, portable `.http` files and standard `http-client.env.json`
//! definitions so users can launch `nuntio tui` from anywhere without registering a repository,
//! while keeping full Git, CLI, and Neovim interoperability.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::app::paths::{AppPaths, ensure_private_dir, write_atomic, write_atomic_preserving_mode};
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

/// The folder for a workspace name typed by the user: the local workspace that has this name, or
/// else one that is not in use. A renamed workspace keeps its folder, so its old name is free to
/// use again even though the folder that name would normally get is taken.
pub fn workspace_slug_for_name(paths: &AppPaths, name: &str) -> Result<String, NuntioError> {
    let base = slugify_workspace_name(name)?;
    let existing = list_personal_workspaces(paths);
    let same_name = existing
        .iter()
        .find(|ws| ws.name.to_lowercase() == name.trim().to_lowercase())
        .or_else(|| {
            existing
                .iter()
                .find(|ws| slugify_workspace_name(&ws.name).is_ok_and(|slug| slug == base))
        });
    if let Some(ws) = same_name {
        return Ok(ws.slug.clone());
    }

    let mut slug = base.clone();
    let mut n = 2;
    while existing.iter().any(|ws| ws.slug == slug) {
        let suffix = format!("-{n}");
        let keep = base.len().min(48 - suffix.len());
        slug = format!("{}{suffix}", &base[..keep]);
        n += 1;
    }
    Ok(slug)
}

/// Change the display name of a local workspace, stored in its `nuntio.toml`.
///
/// Its folder keeps its name: the folder is the workspace's identity, which drafts, cookies,
/// history and `--workspace` refer to. Returns the name as saved.
pub fn rename_personal_workspace(
    paths: &AppPaths,
    slug: &str,
    new_name: &str,
) -> Result<String, NuntioError> {
    let name = validate_display_name(new_name)?;
    if list_personal_workspaces(paths)
        .iter()
        .any(|ws| ws.slug != slug && ws.name.to_lowercase() == name.to_lowercase())
    {
        return Err(NuntioError::InvalidArgument(format!(
            "another local workspace is already called '{name}'"
        )));
    }
    let workspace = ensure_personal_workspace(paths, slug, None)?;
    let cfg_path = workspace.path.join("nuntio.toml");
    let raw = fs::read_to_string(&cfg_path).map_err(|e| NuntioError::Io {
        path: cfg_path.clone(),
        message: format!("failed to read workspace settings: {e}"),
    })?;
    let updated = with_project_name(&raw, &name).ok_or_else(|| NuntioError::Config {
        path: Some(cfg_path.clone()),
        message: "could not change the name automatically; edit `name` under [project]".into(),
    })?;
    write_atomic_preserving_mode(&cfg_path, updated.as_bytes())?;
    Ok(name)
}

/// Check a workspace name typed by the user, returning it trimmed.
pub fn validate_display_name(raw: &str) -> Result<String, NuntioError> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(NuntioError::InvalidArgument(
            "workspace name must be between 1 and 64 characters".to_string(),
        ));
    }
    Ok(name.to_string())
}

/// Set `[project] name` in the text of a `nuntio.toml`, leaving comments, formatting and other
/// settings as they are. Returns `None` if that cannot be done reliably.
fn with_project_name(raw: &str, name: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Config {
        project: Option<Project>,
    }
    #[derive(Deserialize)]
    struct Project {
        name: Option<toml::Spanned<String>>,
    }

    let value = toml::Value::String(name.to_string());
    let mut updated = raw.to_string();
    match toml::from_str::<Config>(raw).ok()?.project {
        Some(Project { name: Some(old) }) => {
            updated.replace_range(old.span(), &value.to_string());
        }
        Some(Project { name: None }) => {
            let header = raw.find("[project]")? + "[project]".len();
            updated.insert_str(header, &format!("\nname = {value}"));
        }
        None => {
            if !updated.is_empty() && !updated.ends_with('\n') {
                updated.push('\n');
            }
            updated.push_str(&format!("[project]\nname = {value}\n"));
        }
    }

    // Only accept the edit if it changed the name and nothing else
    let mut expected: toml::Table = toml::from_str(raw).ok()?;
    expected
        .entry("project")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()?
        .insert("name".to_string(), value);
    (toml::from_str::<toml::Table>(&updated).ok()? == expected).then_some(updated)
}

/// Move a local workspace to the trash, saving `drafts` next to its files so they can be recovered
/// too. Returns its new location. Refuses `Personal`, which is recreated whenever it is needed.
pub fn trash_personal_workspace(
    paths: &AppPaths,
    slug: &str,
    drafts: &[String],
) -> Result<PathBuf, NuntioError> {
    let slug = validate_workspace_slug(slug)?;
    if slug == DEFAULT_PERSONAL_SLUG {
        return Err(NuntioError::InvalidArgument(
            "the Personal workspace cannot be deleted".to_string(),
        ));
    }
    let dir = paths.personal_workspace_dir(&slug);
    // `symlink_metadata` does not follow links, so only a real folder is ever moved
    if !fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir()) {
        return Err(NuntioError::InvalidArgument(format!(
            "local workspace '{slug}' does not exist"
        )));
    }

    let trash = paths.trash_dir();
    ensure_private_dir(&trash)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let target = first_free_path(&trash, &format!("{slug}-{stamp}"), "");

    let drafts_file = if drafts.is_empty() {
        None
    } else {
        let file = first_free_path(&dir, "unsaved-drafts", ".http");
        write_atomic(&file, format!("{}\n", drafts.join("\n\n")).as_bytes())?;
        Some(file)
    };
    if let Err(e) = fs::rename(&dir, &target) {
        if let Some(file) = drafts_file {
            let _ = fs::remove_file(file);
        }
        return Err(NuntioError::Io {
            path: dir,
            message: format!("failed to move the workspace to the trash: {e}"),
        });
    }
    Ok(target)
}

/// `<dir>/<stem><ext>`, or the first of `<stem>-2<ext>`, `<stem>-3<ext>`… that does not exist.
fn first_free_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let mut candidate = dir.join(format!("{stem}{ext}"));
    let mut n = 2;
    while fs::symlink_metadata(&candidate).is_ok() {
        candidate = dir.join(format!("{stem}-{n}{ext}"));
        n += 1;
    }
    candidate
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
    fn renaming_changes_only_the_name_in_nuntio_toml() {
        let cases = [
            (
                "# mine\n[project]\nname = \"old\" # shown in the list\n\n[environments.prod]\nprotected = true\n",
                "# mine\n[project]\nname = \"New\" # shown in the list\n\n[environments.prod]\nprotected = true\n",
            ),
            (
                "[project]\ndescription = \"d\"\n",
                "[project]\nname = \"New\"\ndescription = \"d\"\n",
            ),
            (
                "[http]\ntimeout = \"5s\"",
                "[http]\ntimeout = \"5s\"\n[project]\nname = \"New\"\n",
            ),
            ("", "[project]\nname = \"New\"\n"),
            ("project.name = 'old'\r\n", "project.name = \"New\"\r\n"),
        ];
        for (before, after) in cases {
            assert_eq!(with_project_name(before, "New").as_deref(), Some(after));
        }
        // Quotes and backslashes are escaped, and a file that cannot be parsed is left alone
        let tricky = r#"a "b" \ c"#;
        let updated = with_project_name("[project]\nname = \"old\"\n", tricky).unwrap();
        let parsed: toml::Table = toml::from_str(&updated).unwrap();
        assert_eq!(parsed["project"]["name"].as_str(), Some(tricky));
        assert_eq!(with_project_name("[project\nname = 1", "New"), None);
    }

    #[test]
    fn renaming_keeps_the_folder_and_rejects_bad_or_taken_names() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        ensure_personal_workspace(&paths, "tesst", Some("tesst")).unwrap();
        ensure_personal_workspace(&paths, "shop", Some("Shop")).unwrap();

        assert_eq!(
            rename_personal_workspace(&paths, "tesst", "  Test  ").unwrap(),
            "Test"
        );
        let listed = list_personal_workspaces(&paths);
        let renamed = listed.iter().find(|ws| ws.name == "Test").unwrap();
        assert_eq!(renamed.slug, "tesst");
        assert_eq!(renamed.id, "personal:tesst");

        for bad in ["", "   ", "a\nb", "shop", "PERSONAL"] {
            assert!(
                rename_personal_workspace(&paths, "tesst", bad).is_err(),
                "{bad:?}"
            );
        }
        // Changing only the case of its own name is fine
        rename_personal_workspace(&paths, "tesst", "TEST").unwrap();
    }

    #[test]
    fn a_name_finds_the_workspace_showing_it_not_the_folder_it_once_had() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        let slug_for = |name: &str| workspace_slug_for_name(&paths, name).unwrap();
        let long = "a".repeat(48);
        for slug in ["tesst", long.as_str()] {
            ensure_personal_workspace(&paths, slug, None).unwrap();
            assert_eq!(slug_for(slug), slug);
        }
        rename_personal_workspace(&paths, "tesst", "Quick tests").unwrap();
        rename_personal_workspace(&paths, &long, "Short").unwrap();

        assert_eq!(slug_for("quick TESTS"), "tesst");
        assert_eq!(slug_for("quick-tests"), "tesst");
        assert_eq!(slug_for("tesst"), "tesst-2");
        assert_eq!(slug_for(&long), format!("{}-2", "a".repeat(46)));
        assert_eq!(slug_for("Personal"), "personal");
        assert_eq!(slug_for("Brand new"), "brand-new");
    }

    #[test]
    fn deleting_moves_the_whole_workspace_to_the_trash() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        for _ in 0..2 {
            let ws = ensure_personal_workspace(&paths, "tesst", None).unwrap();
            fs::write(ws.path.join("api.http"), "GET https://example.com\n").unwrap();
            fs::write(ws.path.join("unsaved-drafts.http"), "# mine\n").unwrap();
            let draft = "### Draft\nGET https://example.com/draft".to_string();

            let trashed = trash_personal_workspace(&paths, "tesst", &[draft]).unwrap();

            assert!(!ws.path.exists());
            assert!(trashed.starts_with(paths.trash_dir()));
            let read = |file: &str| fs::read_to_string(trashed.join(file)).unwrap();
            assert_eq!(read("api.http"), "GET https://example.com\n");
            assert_eq!(read("unsaved-drafts.http"), "# mine\n", "not overwritten");
            assert!(read("unsaved-drafts-2.http").contains("example.com/draft"));
        }
        // Deleting the same name twice, even within a second, keeps both
        assert_eq!(fs::read_dir(paths.trash_dir()).unwrap().count(), 2);
    }

    #[test]
    fn only_real_local_workspaces_can_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        ensure_personal_workspace(&paths, "personal", None).unwrap();
        for slug in ["personal", "missing", "../personal", "..", ""] {
            assert!(
                trash_personal_workspace(&paths, slug, &[]).is_err(),
                "{slug:?}"
            );
        }
        assert!(paths.personal_workspace_dir("personal").is_dir());

        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            let link = paths.personal_workspace_dir("linked");
            std::os::unix::fs::symlink(outside.path(), &link).unwrap();
            assert!(trash_personal_workspace(&paths, "linked", &[]).is_err());
            assert!(outside.path().is_dir());
        }
    }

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
