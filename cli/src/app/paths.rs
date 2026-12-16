use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::error::NuntioError;

/// Platform-appropriate, lazily created application directories.
///
/// Resolution order on Unix (Linux and macOS):
/// 1. Explicit `NUNTIO_<KIND>_DIR` override (for tests, dev, and isolated runs)
/// 2. XDG base directory (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`)
/// 3. Unix defaults under `$HOME`: `~/.config/nuntio`, `~/.local/share/nuntio`,
///    `~/.local/state/nuntio`, `~/.cache/nuntio`
///
/// On Windows:
/// 1. Explicit `NUNTIO_<KIND>_DIR` override
/// 2. `APPDATA\nuntio` (config) and `LOCALAPPDATA\nuntio\{data,state,cache}`
/// 3. Fallback under `USERPROFILE`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl AppPaths {
    /// Resolve directories from the current process environment.
    pub fn resolve() -> Result<Self, NuntioError> {
        let env: BTreeMap<String, String> = std::env::vars().collect();
        Self::resolve_from_env(&env, cfg!(windows))
    }

    /// Construct isolated paths rooted under a single base directory (ideal for tests).
    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            state_dir: root.join("state"),
            cache_dir: root.join("cache"),
        }
    }

    /// Deterministic directory resolution from an explicit environment map.
    pub fn resolve_from_env(
        env: &BTreeMap<String, String>,
        is_windows: bool,
    ) -> Result<Self, NuntioError> {
        let get = |key: &str| -> Option<PathBuf> {
            env.get(key)
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };

        if is_windows {
            let user_profile = get("USERPROFILE").or_else(|| get("HOME")).or_else(|| {
                let drive = env.get("HOMEDRIVE")?;
                let path = env.get("HOMEPATH")?;
                Some(PathBuf::from(format!("{drive}{path}")))
            });
            let roaming = get("APPDATA").or_else(|| {
                user_profile
                    .as_ref()
                    .map(|h| h.join("AppData").join("Roaming"))
            });
            let local = get("LOCALAPPDATA").or_else(|| {
                user_profile
                    .as_ref()
                    .map(|h| h.join("AppData").join("Local"))
            });

            let config_dir = get("NUNTIO_CONFIG_DIR")
                .or_else(|| get("XDG_CONFIG_HOME").map(|p| p.join("nuntio")))
                .or_else(|| roaming.as_ref().map(|p| p.join("nuntio")))
                .ok_or_else(|| {
                    NuntioError::InvalidArgument(
                        "could not determine Nuntio config directory (set APPDATA or NUNTIO_CONFIG_DIR)"
                            .to_string(),
                    )
                })?;

            let data_dir = get("NUNTIO_DATA_DIR")
                .or_else(|| get("XDG_DATA_HOME").map(|p| p.join("nuntio")))
                .or_else(|| local.as_ref().map(|p| p.join("nuntio").join("data")))
                .ok_or_else(|| {
                    NuntioError::InvalidArgument(
                        "could not determine Nuntio data directory (set LOCALAPPDATA or NUNTIO_DATA_DIR)"
                            .to_string(),
                    )
                })?;

            let state_dir = get("NUNTIO_STATE_DIR")
                .or_else(|| get("XDG_STATE_HOME").map(|p| p.join("nuntio")))
                .or_else(|| local.as_ref().map(|p| p.join("nuntio").join("state")))
                .ok_or_else(|| {
                    NuntioError::InvalidArgument(
                        "could not determine Nuntio state directory (set LOCALAPPDATA or NUNTIO_STATE_DIR)"
                            .to_string(),
                    )
                })?;

            let cache_dir = get("NUNTIO_CACHE_DIR")
                .or_else(|| get("XDG_CACHE_HOME").map(|p| p.join("nuntio")))
                .or_else(|| local.as_ref().map(|p| p.join("nuntio").join("cache")))
                .ok_or_else(|| {
                    NuntioError::InvalidArgument(
                        "could not determine Nuntio cache directory (set LOCALAPPDATA or NUNTIO_CACHE_DIR)"
                            .to_string(),
                    )
                })?;

            return Ok(Self {
                config_dir,
                data_dir,
                state_dir,
                cache_dir,
            });
        }

        let home = get("HOME");

        let config_dir = get("NUNTIO_CONFIG_DIR")
            .or_else(|| get("XDG_CONFIG_HOME").map(|p| p.join("nuntio")))
            .or_else(|| home.as_ref().map(|h| h.join(".config").join("nuntio")))
            .ok_or_else(|| {
                NuntioError::InvalidArgument(
                    "could not determine Nuntio config directory (set HOME, XDG_CONFIG_HOME, or NUNTIO_CONFIG_DIR)"
                        .to_string(),
                )
            })?;

        let data_dir = get("NUNTIO_DATA_DIR")
            .or_else(|| get("XDG_DATA_HOME").map(|p| p.join("nuntio")))
            .or_else(|| {
                home.as_ref()
                    .map(|h| h.join(".local").join("share").join("nuntio"))
            })
            .ok_or_else(|| {
                NuntioError::InvalidArgument(
                    "could not determine Nuntio data directory (set HOME, XDG_DATA_HOME, or NUNTIO_DATA_DIR)"
                        .to_string(),
                )
            })?;

        let state_dir = get("NUNTIO_STATE_DIR")
            .or_else(|| get("XDG_STATE_HOME").map(|p| p.join("nuntio")))
            .or_else(|| {
                home.as_ref()
                    .map(|h| h.join(".local").join("state").join("nuntio"))
            })
            .ok_or_else(|| {
                NuntioError::InvalidArgument(
                    "could not determine Nuntio state directory (set HOME, XDG_STATE_HOME, or NUNTIO_STATE_DIR)"
                        .to_string(),
                )
            })?;

        let cache_dir = get("NUNTIO_CACHE_DIR")
            .or_else(|| get("XDG_CACHE_HOME").map(|p| p.join("nuntio")))
            .or_else(|| home.as_ref().map(|h| h.join(".cache").join("nuntio")))
            .ok_or_else(|| {
                NuntioError::InvalidArgument(
                    "could not determine Nuntio cache directory (set HOME, XDG_CACHE_HOME, or NUNTIO_CACHE_DIR)"
                        .to_string(),
                )
            })?;

        Ok(Self {
            config_dir,
            data_dir,
            state_dir,
            cache_dir,
        })
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn projects_file(&self) -> PathBuf {
        self.config_dir.join("projects.toml")
    }

    pub fn environments_file(&self) -> PathBuf {
        self.config_dir.join("environments.toml")
    }

    pub fn keybindings_file(&self) -> PathBuf {
        self.config_dir.join("keybindings.toml")
    }

    pub fn themes_dir(&self) -> PathBuf {
        self.config_dir.join("themes")
    }

    pub fn history_db(&self) -> PathBuf {
        self.data_dir.join("history.db")
    }

    pub fn responses_dir(&self) -> PathBuf {
        self.data_dir.join("responses")
    }

    pub fn workspaces_dir(&self) -> PathBuf {
        self.data_dir.join("workspaces")
    }

    pub fn personal_workspace_dir(&self, slug: &str) -> PathBuf {
        self.workspaces_dir().join(slug)
    }

    /// Deleted local workspaces, kept until the user empties it.
    pub fn trash_dir(&self) -> PathBuf {
        self.data_dir.join("trash")
    }

    pub fn cookies_dir(&self) -> PathBuf {
        self.data_dir.join("cookies")
    }

    pub fn session_file(&self) -> PathBuf {
        self.state_dir.join("session.json")
    }

    pub fn drafts_dir(&self) -> PathBuf {
        self.state_dir.join("drafts")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    pub fn openapi_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("openapi")
    }
}

/// Create a directory tree with restrictive permissions (0o700 on Unix).
pub fn ensure_private_dir(dir: &Path) -> Result<(), NuntioError> {
    if !dir.exists() {
        fs::create_dir_all(dir).map_err(|e| NuntioError::Io {
            path: dir.to_path_buf(),
            message: format!("failed to create directory: {e}"),
        })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Restrict file permissions to owner read/write (0o600 on Unix).
pub fn tighten_file_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Atomically write `bytes` to `path` via a sibling temporary file and rename.
/// Never truncates the destination file in-place on interrupted writes.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), NuntioError> {
    let parent = path.parent().ok_or_else(|| NuntioError::Io {
        path: path.to_path_buf(),
        message: "cannot determine parent directory for atomic write".to_string(),
    })?;
    ensure_private_dir(parent)?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("nuntio");
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file: File = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(NuntioError::Io {
            path: path.to_path_buf(),
            message: format!("failed to write temporary file: {err}"),
        });
    }

    tighten_file_permissions(&tmp_path);

    if let Err(err) = fs::rename(&tmp_path, path) {
        // On Windows, `rename` may fail if the target already exists; fall back safely
        // only when the target exists.
        #[cfg(windows)]
        {
            if path.exists() {
                let _ = fs::remove_file(path);
                if fs::rename(&tmp_path, path).is_ok() {
                    return Ok(());
                }
            }
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(NuntioError::Io {
            path: path.to_path_buf(),
            message: format!("failed to commit atomic write: {err}"),
        });
    }

    Ok(())
}

/// Atomically write `bytes` to a user-owned or workspace `.http` file while preserving
/// existing file permissions when the destination already exists (preventing unintended
/// Git filemode diffs or breaking team readability on user-owned repositories).
pub fn write_atomic_preserving_mode(path: &Path, bytes: &[u8]) -> Result<(), NuntioError> {
    let existing_perms = fs::metadata(path).ok().map(|m| m.permissions());
    let parent = path.parent().ok_or_else(|| NuntioError::Io {
        path: path.to_path_buf(),
        message: "cannot determine parent directory for atomic write".to_string(),
    })?;
    if !parent.exists() {
        fs::create_dir_all(parent).map_err(|e| NuntioError::Io {
            path: parent.to_path_buf(),
            message: format!("failed to create directory: {e}"),
        })?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("nuntio");
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        let mut file: File = opts.open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(NuntioError::Io {
            path: path.to_path_buf(),
            message: format!("failed to write temporary file: {err}"),
        });
    }

    if let Some(perms) = existing_perms {
        let _ = fs::set_permissions(&tmp_path, perms);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        #[cfg(windows)]
        {
            if path.exists() {
                let _ = fs::remove_file(path);
                if fs::rename(&tmp_path, path).is_ok() {
                    return Ok(());
                }
            }
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(NuntioError::Io {
            path: path.to_path_buf(),
            message: format!("failed to commit atomic write: {err}"),
        });
    }

    Ok(())
}

/// Expand leading `~` or `~/` against `$HOME` (or `USERPROFILE` on Windows).
pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\") {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        if let Some(home) = home {
            let mut base = PathBuf::from(home);
            if raw.len() > 2 {
                base.push(&raw[2..]);
            }
            return base;
        }
    }
    PathBuf::from(raw)
}

/// Canonicalize a path as far as possible, resolving symlinks on the nearest existing ancestor
/// when the leaf does not yet exist.
pub fn canonicalize_best_effort(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let Ok(canon) = fs::canonicalize(&abs) {
        return canon;
    }
    let mut suffix = Vec::new();
    let mut cursor = abs.as_path();
    while let Some(parent) = cursor.parent() {
        if let Some(name) = cursor.file_name() {
            suffix.push(name.to_os_string());
        }
        if parent.exists()
            && let Ok(mut canon) = fs::canonicalize(parent)
        {
            for part in suffix.into_iter().rev() {
                canon.push(part);
            }
            return canon;
        }
        cursor = parent;
    }
    abs
}

/// Format a path with a leading `~` when inside the user's home directory.
pub fn display_compact_path(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        let home_path = PathBuf::from(home);
        if let Ok(rel) = path.strip_prefix(&home_path) {
            if rel.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!("~/{}", rel.display());
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_xdg_and_unix_defaults() {
        let mut env = BTreeMap::new();
        env.insert("HOME".into(), "/home/alice".into());

        let defaults = AppPaths::resolve_from_env(&env, false).unwrap();
        assert_eq!(
            defaults.config_dir,
            PathBuf::from("/home/alice/.config/nuntio")
        );
        assert_eq!(
            defaults.data_dir,
            PathBuf::from("/home/alice/.local/share/nuntio")
        );
        assert_eq!(
            defaults.state_dir,
            PathBuf::from("/home/alice/.local/state/nuntio")
        );
        assert_eq!(
            defaults.cache_dir,
            PathBuf::from("/home/alice/.cache/nuntio")
        );

        env.insert("XDG_CONFIG_HOME".into(), "/custom/cfg".into());
        env.insert("XDG_DATA_HOME".into(), "/custom/data".into());
        env.insert("XDG_STATE_HOME".into(), "/custom/state".into());
        env.insert("XDG_CACHE_HOME".into(), "/custom/cache".into());

        let xdg = AppPaths::resolve_from_env(&env, false).unwrap();
        assert_eq!(xdg.config_dir, PathBuf::from("/custom/cfg/nuntio"));
        assert_eq!(xdg.data_dir, PathBuf::from("/custom/data/nuntio"));
        assert_eq!(xdg.state_dir, PathBuf::from("/custom/state/nuntio"));
        assert_eq!(xdg.cache_dir, PathBuf::from("/custom/cache/nuntio"));

        env.insert("NUNTIO_CONFIG_DIR".into(), "/override/cfg".into());
        let overridden = AppPaths::resolve_from_env(&env, false).unwrap();
        assert_eq!(overridden.config_dir, PathBuf::from("/override/cfg"));
    }

    #[test]
    fn resolves_windows_directories() {
        let mut env = BTreeMap::new();
        env.insert("APPDATA".into(), r"C:\Users\Alice\AppData\Roaming".into());
        env.insert(
            "LOCALAPPDATA".into(),
            r"C:\Users\Alice\AppData\Local".into(),
        );

        let win = AppPaths::resolve_from_env(&env, true).unwrap();
        assert!(win.config_dir.to_string_lossy().contains("Roaming"));
        assert!(win.data_dir.to_string_lossy().contains("Local"));
        assert!(win.state_dir.to_string_lossy().contains("state"));
        assert!(win.cache_dir.to_string_lossy().contains("cache"));
    }

    #[test]
    fn atomic_write_creates_and_replaces_file_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested").join("config.toml");
        write_atomic(&target, b"first = true\n").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "first = true\n");

        write_atomic(&target, b"second = true\n").unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "second = true\n");

        // No leftover temp files
        let entries: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["config.toml".to_string()]);
    }
}
