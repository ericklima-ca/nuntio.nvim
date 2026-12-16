use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app::config::{EffectiveConfig, ProjectConfig};
use crate::app::paths::{AppPaths, canonicalize_best_effort, display_compact_path};
use crate::document::{ParsedDocument, RequestBlock};
use crate::env::{EnvHeader, ResolvedEnv, env_search_dirs, parse_dotenv};
use crate::error::NuntioError;
use crate::redact::{is_sensitive_name, looks_like_credential};

/// Optional global reusable non-secret environment groups in `~/.config/nuntio/environments.toml`.
///
/// Global groups are NEVER auto-injected into unrelated projects — a project must explicitly
/// list them under `[environments.<profile>].global_groups` in `nuntio.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GlobalEnvironmentsFile {
    #[serde(default)]
    pub groups: BTreeMap<String, GlobalEnvironmentGroup>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GlobalEnvironmentGroup {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
}

impl GlobalEnvironmentsFile {
    pub fn load(paths: &AppPaths) -> Result<Self, NuntioError> {
        let path = paths.environments_file();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path).map_err(|e| NuntioError::Io {
            path: path.clone(),
            message: format!("failed to read global environments file: {e}"),
        })?;
        toml::from_str(&raw).map_err(|e| NuntioError::Config {
            path: Some(path),
            message: format!("invalid environments.toml: {e}"),
        })
    }
}

/// Discovered environment profile summary for UI selectors and inspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredProfile {
    pub name: String,
    pub protected: bool,
    pub description: Option<String>,
    pub sources: Vec<PathBuf>,
}

/// Exact origin of a variable definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VarSource {
    Os,
    GlobalGroup {
        group: String,
        path: PathBuf,
    },
    Dotenv {
        path: PathBuf,
        private: bool,
    },
    HttpClientJson {
        path: PathBuf,
        section: String,
        private: bool,
    },
    DocumentVar {
        path: PathBuf,
        line: usize,
    },
    SharedBlockVar {
        path: PathBuf,
        line: usize,
    },
    BlockVar {
        path: PathBuf,
        line: usize,
    },
    SessionExported {
        producer: Option<String>,
        kind: &'static str,
        path: String,
    },
    SessionOverride,
}

impl VarSource {
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::Os => "OS",
            Self::GlobalGroup { .. } => "Global",
            Self::Dotenv { private: true, .. } => "Private (.env)",
            Self::Dotenv { private: false, .. } => "Project (.env)",
            Self::HttpClientJson { private: true, .. } => "Private (JSON)",
            Self::HttpClientJson { private: false, .. } => "Project (JSON)",
            Self::DocumentVar { .. } => "Document",
            Self::SharedBlockVar { .. } => "Shared Block",
            Self::BlockVar { .. } => "Request Block",
            Self::SessionExported { .. } => "Exported",
            Self::SessionOverride => "Session",
        }
    }

    pub fn detail_label(&self) -> String {
        match self {
            Self::Os => "Process environment".to_string(),
            Self::GlobalGroup { group, path } => {
                format!("Global group '{group}' ({})", display_compact_path(path))
            }
            Self::Dotenv { path, private } => {
                let tag = if *private { "private" } else { "project" };
                format!("{} ({tag})", display_compact_path(path))
            }
            Self::HttpClientJson {
                path,
                section,
                private,
            } => {
                let tag = if *private { "private" } else { "project" };
                format!("{} [{section}] ({tag})", display_compact_path(path))
            }
            Self::DocumentVar { path, line } => {
                format!("{}:{line} (document)", display_compact_path(path))
            }
            Self::SharedBlockVar { path, line } => {
                format!("{}:{line} (### Shared)", display_compact_path(path))
            }
            Self::BlockVar { path, line } => {
                format!("{}:{line} (block)", display_compact_path(path))
            }
            Self::SessionExported {
                producer,
                kind,
                path,
            } => format!(
                "Session exported ({kind} {path}) from '{}'",
                producer.as_deref().unwrap_or("request")
            ),
            Self::SessionOverride => "Temporary session override (not saved)".to_string(),
        }
    }

    pub fn is_private(&self) -> bool {
        matches!(
            self,
            Self::Dotenv { private: true, .. } | Self::HttpClientJson { private: true, .. }
        )
    }
}

#[derive(Debug, Clone)]
pub struct VarDefinition {
    pub value: Value,
    pub source: VarSource,
}

#[derive(Debug, Clone)]
pub struct ResolvedVarEntry {
    pub name: String,
    pub value: Value,
    pub source: VarSource,
    pub overridden: Vec<VarDefinition>,
    pub sensitive: bool,
}

impl ResolvedVarEntry {
    pub fn display_value(&self, reveal: bool) -> String {
        if self.sensitive && !reveal {
            return "••••••••••".to_string();
        }
        value_preview(&self.value)
    }
}

pub fn value_preview(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

/// Complete environment inspection snapshot with full provenance and source files.
#[derive(Debug, Clone, Default)]
pub struct InspectedEnv {
    pub profile: String,
    pub variables: BTreeMap<String, ResolvedVarEntry>,
    pub default_headers: Vec<EnvHeader>,
    pub source_files: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

impl InspectedEnv {
    /// Convert back to core `ResolvedEnv` for execution with `resolve_request_with_mode`.
    /// Note: in-file variables (DocumentVar / SharedBlockVar / BlockVar) are excluded because
    /// `resolve_request_with_mode` applies in-file variables with exact plugin precedence,
    /// whereas `SessionOverride` variables are returned separately so they override both env and in-file vars.
    pub fn to_core_env(&self) -> ResolvedEnv {
        let mut vars = BTreeMap::new();
        for (k, entry) in &self.variables {
            if !matches!(
                entry.source,
                VarSource::DocumentVar { .. }
                    | VarSource::SharedBlockVar { .. }
                    | VarSource::BlockVar { .. }
            ) {
                vars.insert(k.clone(), entry.value.clone());
            }
        }
        ResolvedEnv {
            vars,
            default_headers: self.default_headers.clone(),
        }
    }

    pub fn non_os_variables(&self) -> Vec<&ResolvedVarEntry> {
        self.variables
            .values()
            .filter(|v| !matches!(v.source, VarSource::Os))
            .collect()
    }

    /// Overlay in-session exported variables (`# @env-json-key`, `# @env-header-key`) into
    /// inspected environment provenance while respecting explicit manual `SessionOverride` precedence.
    pub fn apply_exported_vars(&mut self, exported: &BTreeMap<String, crate::chain::ExportedVar>) {
        for (name, exp) in exported {
            let src = VarSource::SessionExported {
                producer: exp.producer_name.clone(),
                kind: exp.kind,
                path: exp.path.clone(),
            };
            let val = Value::String(exp.value.clone());
            let sensitive =
                exp.sensitive || is_sensitive_name(name) || looks_like_credential(&exp.value);
            if let Some(existing) = self.variables.get_mut(name) {
                if matches!(existing.source, VarSource::SessionOverride) {
                    existing.overridden.push(VarDefinition {
                        value: val,
                        source: src,
                    });
                } else {
                    let prev = VarDefinition {
                        value: existing.value.clone(),
                        source: existing.source.clone(),
                    };
                    existing.overridden.push(prev);
                    existing.value = val;
                    existing.source = src;
                    existing.sensitive |= sensitive;
                }
            } else {
                self.variables.insert(
                    name.clone(),
                    ResolvedVarEntry {
                        name: name.clone(),
                        value: val,
                        source: src,
                        overridden: Vec::new(),
                        sensitive,
                    },
                );
            }
        }
    }
}

/// Temporary per-project, per-environment variable overrides (never persisted to disk).
#[derive(Debug, Clone, Default)]
pub struct SessionVarOverrides {
    /// Keyed by `(project_id, environment_name)` -> variable map.
    scoped: BTreeMap<(String, String), BTreeMap<String, String>>,
}

impl SessionVarOverrides {
    pub fn set(&mut self, project_id: &str, env_name: &str, key: String, value: String) {
        self.scoped
            .entry((project_id.to_string(), env_name.to_string()))
            .or_default()
            .insert(key, value);
    }

    pub fn remove(&mut self, project_id: &str, env_name: &str, key: &str) -> bool {
        if let Some(map) = self
            .scoped
            .get_mut(&(project_id.to_string(), env_name.to_string()))
        {
            return map.remove(key).is_some();
        }
        false
    }

    pub fn clear_scope(&mut self, project_id: &str, env_name: &str) {
        self.scoped
            .remove(&(project_id.to_string(), env_name.to_string()));
    }

    /// Forget a project's variables in every environment.
    pub fn clear_project(&mut self, project_id: &str) {
        self.scoped.retain(|(p, _), _| p != project_id);
    }

    pub fn get_scope(&self, project_id: &str, env_name: &str) -> Option<&BTreeMap<String, String>> {
        self.scoped
            .get(&(project_id.to_string(), env_name.to_string()))
    }

    pub fn count_scope(&self, project_id: &str, env_name: &str) -> usize {
        self.get_scope(project_id, env_name)
            .map(BTreeMap::len)
            .unwrap_or(0)
    }
}

/// Discover available environment profiles across `start_dir` (and its ancestors up to `workspace_root`),
/// `nuntio.toml`, and `effective_config`.
pub fn discover_profiles(
    workspace_root: &Path,
    request_dir: Option<&Path>,
    project_cfg: Option<&ProjectConfig>,
    effective_cfg: &EffectiveConfig,
) -> Vec<DiscoveredProfile> {
    let mut profile_sources: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();

    // Always include configured default / active profile
    profile_sources
        .entry(effective_cfg.environment.value.clone())
        .or_default();

    if let Some(proj) = project_cfg {
        for name in proj.environments.keys() {
            let set = profile_sources.entry(name.clone()).or_default();
            if let Some(src) = &proj.source_path {
                set.insert(src.clone());
            }
        }
    }

    let root_canon = canonicalize_best_effort(workspace_root);
    let mut scan_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    scan_dirs.insert(root_canon.clone());
    if let Some(rdir) = request_dir {
        let mut cursor = canonicalize_best_effort(rdir);
        loop {
            scan_dirs.insert(cursor.clone());
            if cursor == root_canon {
                break;
            }
            let Some(parent) = cursor.parent() else {
                break;
            };
            cursor = parent.to_path_buf();
        }
    }

    let json_names = [
        "http-client.env.json",
        "http-client.private.env.json",
        "http-client.env.private.json",
    ];

    for dir in &scan_dirs {
        // Scan JSON environment files for profile keys
        for fname in &json_names {
            let path = dir.join(fname);
            if path.is_file()
                && let Ok(raw) = fs::read_to_string(&path)
                && let Ok(Value::Object(root_obj)) = serde_json::from_str::<Value>(&raw)
            {
                for (k, v) in root_obj {
                    if !k.starts_with('$') && v.is_object() {
                        profile_sources.entry(k).or_default().insert(path.clone());
                    }
                }
            }
        }

        // Scan `.env.<profile>` and `.env.<profile>.local` files in the directory
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if let Some(rest) = fname.strip_prefix(".env.") {
                    let profile = rest.strip_suffix(".local").unwrap_or(rest);
                    if !profile.is_empty()
                        && profile != "local"
                        && profile != "private"
                        && profile != "example"
                        && profile != "sample"
                        && !profile.contains('.')
                    {
                        profile_sources
                            .entry(profile.to_string())
                            .or_default()
                            .insert(path);
                    }
                }
            }
        }
    }

    // Order commonly used profiles intuitively: local -> dev -> staging -> prod/production -> alphabetical
    let rank = |name: &str| -> u8 {
        match name.to_ascii_lowercase().as_str() {
            "local" => 0,
            "dev" | "development" => 1,
            "test" | "qa" => 2,
            "staging" | "stage" => 3,
            "prod" | "production" => 4,
            _ => 5,
        }
    };

    let mut profiles: Vec<DiscoveredProfile> = profile_sources
        .into_iter()
        .map(|(name, sources)| {
            let description = project_cfg
                .and_then(|p| p.environments.get(&name))
                .and_then(|e| e.description.clone());
            DiscoveredProfile {
                protected: effective_cfg.is_environment_protected(&name),
                name,
                description,
                sources: sources.into_iter().collect(),
            }
        })
        .collect();

    profiles.sort_by(|a, b| {
        rank(&a.name)
            .cmp(&rank(&b.name))
            .then_with(|| a.name.cmp(&b.name))
    });
    profiles
}

fn upsert_var(
    map: &mut BTreeMap<String, ResolvedVarEntry>,
    name: String,
    value: Value,
    source: VarSource,
) {
    let preview = value_preview(&value);
    let sensitive =
        source.is_private() || is_sensitive_name(&name) || looks_like_credential(&preview);

    if let Some(existing) = map.get_mut(&name) {
        let prev = VarDefinition {
            value: existing.value.clone(),
            source: existing.source.clone(),
        };
        existing.overridden.push(prev);
        existing.value = value;
        existing.source = source;
        existing.sensitive = existing.sensitive || sensitive;
    } else {
        map.insert(
            name.clone(),
            ResolvedVarEntry {
                name,
                value,
                source,
                overridden: Vec::new(),
                sensitive,
            },
        );
    }
}

fn upsert_header(headers: &mut Vec<EnvHeader>, name: String, value: String, source_file: PathBuf) {
    if let Some(existing) = headers
        .iter_mut()
        .find(|h| h.name.eq_ignore_ascii_case(&name))
    {
        existing.name = name;
        existing.value = value;
        existing.source_file = source_file;
    } else {
        headers.push(EnvHeader {
            name,
            value,
            source_file,
        });
    }
}

/// Resolve environment variables with full layer-by-layer provenance, optional explicit
/// global environment groups, optional document/block variables, and scoped session overrides.
/// Environment files are searched from `workspace_root` down to `start_dir`, never above.
#[allow(clippy::too_many_arguments)]
pub fn resolve_env_with_provenance(
    workspace_root: &Path,
    start_dir: &Path,
    profile: &str,
    project_cfg: Option<&ProjectConfig>,
    global_envs: Option<&GlobalEnvironmentsFile>,
    global_envs_path: Option<&Path>,
    doc_context: Option<(&ParsedDocument, Option<&RequestBlock>, &Path)>,
    session_overrides: Option<&BTreeMap<String, String>>,
    os_env_override: Option<&BTreeMap<String, String>>,
) -> Result<InspectedEnv, NuntioError> {
    let mut out = InspectedEnv {
        profile: profile.to_string(),
        ..Default::default()
    };

    // 1. OS environment variables
    match os_env_override {
        Some(map) => {
            for (k, v) in map {
                upsert_var(
                    &mut out.variables,
                    k.clone(),
                    Value::String(v.clone()),
                    VarSource::Os,
                );
            }
        }
        None => {
            for (k, v) in std::env::vars() {
                upsert_var(&mut out.variables, k, Value::String(v), VarSource::Os);
            }
        }
    }

    // 2. Explicit global environment groups (ONLY when explicitly imported by project nuntio.toml)
    if let (Some(proj), Some(global)) = (project_cfg, global_envs)
        && let Some(env_cfg) = proj.environments.get(profile)
    {
        let src_path = global_envs_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("environments.toml"));
        for group_name in &env_cfg.global_groups {
            if let Some(group) = global.groups.get(group_name) {
                for (k, v) in &group.variables {
                    upsert_var(
                        &mut out.variables,
                        k.clone(),
                        Value::String(v.clone()),
                        VarSource::GlobalGroup {
                            group: group_name.clone(),
                            path: src_path.clone(),
                        },
                    );
                }
            } else {
                out.warnings.push(format!(
                    "global environment group '{group_name}' referenced by [{profile}] was not found in environments.toml"
                ));
            }
        }
    }

    let dirs = env_search_dirs(
        &canonicalize_best_effort(workspace_root),
        &canonicalize_best_effort(start_dir),
    );

    // 3. Dotenv files (outermost -> closest)
    let dotenv_specs = [
        (".env".to_string(), false),
        (format!(".env.{profile}"), false),
        (".env.local".to_string(), true),
        (format!(".env.{profile}.local"), true),
        (".env.private".to_string(), true),
    ];

    for dir in &dirs {
        for (fname, is_private) in &dotenv_specs {
            let path = dir.join(fname);
            if path.is_file() {
                let raw = fs::read_to_string(&path).map_err(|e| NuntioError::Io {
                    path: path.clone(),
                    message: format!("failed to read environment file: {e}"),
                })?;
                out.source_files.push(path.clone());
                for (k, v) in parse_dotenv(&raw) {
                    upsert_var(
                        &mut out.variables,
                        k,
                        Value::String(v),
                        VarSource::Dotenv {
                            path: path.clone(),
                            private: *is_private,
                        },
                    );
                }
            }
        }
    }

    // 4. JSON environment files (outermost -> closest)
    let json_specs = [
        ("http-client.env.json", false),
        ("http-client.private.env.json", true),
        ("http-client.env.private.json", true),
    ];

    for dir in &dirs {
        for (fname, is_private) in &json_specs {
            let path = dir.join(fname);
            if path.is_file() {
                let raw = fs::read_to_string(&path).map_err(|e| NuntioError::Io {
                    path: path.clone(),
                    message: format!("failed to read JSON environment file: {e}"),
                })?;
                let parsed: Value =
                    serde_json::from_str(&raw).map_err(|e| NuntioError::EnvParse {
                        path: path.clone(),
                        line: Some(e.line()),
                        message: format!("invalid JSON: {e}"),
                    })?;
                let Value::Object(root) = parsed else {
                    return Err(NuntioError::EnvParse {
                        path: path.clone(),
                        line: Some(1),
                        message: "expected top-level JSON object".to_string(),
                    });
                };
                out.source_files.push(path.clone());

                let shared_key = if root.contains_key("$shared") {
                    Some("$shared")
                } else if root.contains_key("$kulalaShared") {
                    Some("$kulalaShared")
                } else {
                    None
                };
                if let Some(sk) = shared_key
                    && let Some(Value::Object(shared_obj)) = root.get(sk)
                {
                    apply_json_section_traced(
                        shared_obj,
                        &path,
                        sk,
                        *is_private,
                        &mut out.variables,
                        &mut out.default_headers,
                    )?;
                }
                if let Some(Value::Object(profile_obj)) = root.get(profile) {
                    apply_json_section_traced(
                        profile_obj,
                        &path,
                        profile,
                        *is_private,
                        &mut out.variables,
                        &mut out.default_headers,
                    )?;
                }
            }
        }
    }

    // 5. In-file variables (document -> ### Shared -> selected block)
    if let Some((doc, selected_block, doc_path)) = doc_context {
        for v in &doc.doc_variables {
            upsert_var(
                &mut out.variables,
                v.name.clone(),
                Value::String(v.value.clone()),
                VarSource::DocumentVar {
                    path: doc_path.to_path_buf(),
                    line: v.line,
                },
            );
        }
        if let Some(shared) = doc.shared_block() {
            for v in &shared.variables {
                upsert_var(
                    &mut out.variables,
                    v.name.clone(),
                    Value::String(v.value.clone()),
                    VarSource::SharedBlockVar {
                        path: doc_path.to_path_buf(),
                        line: v.line,
                    },
                );
            }
        }
        if let Some(block) = selected_block {
            for v in &block.variables {
                upsert_var(
                    &mut out.variables,
                    v.name.clone(),
                    Value::String(v.value.clone()),
                    VarSource::BlockVar {
                        path: doc_path.to_path_buf(),
                        line: v.line,
                    },
                );
            }
        }
    }

    // 6. Temporary session overrides (highest precedence for interactive experimentation)
    if let Some(overrides) = session_overrides {
        for (k, v) in overrides {
            upsert_var(
                &mut out.variables,
                k.clone(),
                Value::String(v.clone()),
                VarSource::SessionOverride,
            );
        }
    }

    Ok(out)
}

fn apply_json_section_traced(
    section: &serde_json::Map<String, Value>,
    path: &Path,
    section_name: &str,
    is_private: bool,
    vars: &mut BTreeMap<String, ResolvedVarEntry>,
    default_headers: &mut Vec<EnvHeader>,
) -> Result<(), NuntioError> {
    for (k, v) in section {
        if k == "$default_headers" || k == "$kulalaDefaultHeaders" {
            if let Value::Object(headers) = v {
                for (hk, hv) in headers {
                    let s = match hv {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        _ => {
                            return Err(NuntioError::EnvParse {
                                path: path.to_path_buf(),
                                line: None,
                                message: format!(
                                    "default header '{hk}' must be a string, number, or boolean"
                                ),
                            });
                        }
                    };
                    upsert_header(default_headers, hk.clone(), s, path.to_path_buf());
                }
            }
        } else if !k.starts_with('$') {
            upsert_var(
                vars,
                k.clone(),
                v.clone(),
                VarSource::HttpClientJson {
                    path: path.to_path_buf(),
                    section: section_name.to_string(),
                    private: is_private,
                },
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::GlobalConfig;

    #[test]
    fn env_files_above_the_workspace_are_ignored() {
        let outside = tempfile::tempdir().unwrap();
        let workspace = outside.path().join("workspace");
        let requests = workspace.join("api");
        fs::create_dir_all(&requests).unwrap();
        // The opened folder is the limit, even inside a larger repository
        fs::create_dir(outside.path().join(".git")).unwrap();
        fs::write(outside.path().join(".env"), "ABOVE=leaked\n").unwrap();
        fs::write(
            outside.path().join("http-client.env.json"),
            r#"{"$shared":{"$default_headers":{"X-Above":"leaked"}}}"#,
        )
        .unwrap();
        fs::write(workspace.join(".env"), "WORKSPACE=yes\nCLOSEST=workspace\n").unwrap();
        fs::write(requests.join(".env"), "CLOSEST=requests\n").unwrap();

        let env = resolve_env_with_provenance(
            &workspace,
            &requests,
            "dev",
            None,
            None,
            None,
            None,
            None,
            Some(&BTreeMap::new()),
        )
        .unwrap();

        let names: Vec<&str> = env.variables.keys().map(String::as_str).collect();
        assert_eq!(names, ["CLOSEST", "WORKSPACE"]);
        assert_eq!(env.variables["CLOSEST"].display_value(false), "requests");
        assert!(env.default_headers.is_empty());
    }

    #[test]
    fn tracks_provenance_shadowing_private_masking_and_global_group_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        fs::write(
            root.join(".env"),
            "BASE_URL=http://dotenv.local\nPAGE_SIZE=10\n",
        )
        .unwrap();
        fs::write(
            root.join("http-client.env.json"),
            r#"{"$shared":{"BASE_URL":"https://shared.example.com"},"dev":{"BASE_URL":"https://dev.example.com"}}"#,
        )
        .unwrap();
        fs::write(
            root.join("http-client.private.env.json"),
            r#"{"dev":{"API_TOKEN":"super-secret-token"}}"#,
        )
        .unwrap();

        let mut global_envs = GlobalEnvironmentsFile::default();
        global_envs.groups.insert(
            "corp_shared".into(),
            GlobalEnvironmentGroup {
                description: Some("Shared endpoints".into()),
                variables: BTreeMap::from([("CORP_REGION".into(), "us-east-1".into())]),
            },
        );

        let empty_os = BTreeMap::new();
        let mut session = BTreeMap::new();
        session.insert("PAGE_SIZE".into(), "20".into());

        // Without project opt-in, global group is NOT injected!
        let without_opt_in = resolve_env_with_provenance(
            root,
            root,
            "dev",
            None,
            Some(&global_envs),
            None,
            None,
            Some(&session),
            Some(&empty_os),
        )
        .unwrap();
        assert!(!without_opt_in.variables.contains_key("CORP_REGION"));
        assert_eq!(
            without_opt_in.variables["BASE_URL"].display_value(false),
            "https://dev.example.com"
        );
        // BASE_URL overrode .env and $shared
        assert_eq!(without_opt_in.variables["BASE_URL"].overridden.len(), 2);
        // API_TOKEN is masked by default
        assert!(without_opt_in.variables["API_TOKEN"].sensitive);
        assert_eq!(
            without_opt_in.variables["API_TOKEN"].display_value(false),
            "••••••••••"
        );
        assert_eq!(
            without_opt_in.variables["API_TOKEN"].display_value(true),
            "super-secret-token"
        );
        // Session override wins
        assert_eq!(
            without_opt_in.variables["PAGE_SIZE"].source,
            VarSource::SessionOverride
        );

        // With explicit project opt-in, global group IS imported
        let proj = ProjectConfig::parse_str(
            "[environments.dev]\nglobal_groups = [\"corp_shared\"]\n",
            Path::new("nuntio.toml"),
        )
        .unwrap();
        let with_opt_in = resolve_env_with_provenance(
            root,
            root,
            "dev",
            Some(&proj),
            Some(&global_envs),
            None,
            None,
            None,
            Some(&empty_os),
        )
        .unwrap();
        assert_eq!(
            with_opt_in.variables["CORP_REGION"].display_value(false),
            "us-east-1"
        );

        // Profile discovery finds dev & respects protected status
        let eff = EffectiveConfig::resolve(
            &GlobalConfig::default(),
            false,
            Some(&proj),
            None,
            None,
            None,
        )
        .unwrap();
        let profiles = discover_profiles(root, Some(root), Some(&proj), &eff);
        assert!(profiles.iter().any(|p| p.name == "dev" && !p.protected));
    }
}
