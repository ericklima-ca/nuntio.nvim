use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::document::split_lines;
use crate::error::NuntioError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvHeader {
    pub name: String,
    pub value: String,
    pub source_file: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedEnv {
    pub vars: BTreeMap<String, Value>,
    pub default_headers: Vec<EnvHeader>,
}

impl ResolvedEnv {
    fn upsert_header(&mut self, name: String, value: String, source_file: PathBuf) {
        if let Some(existing) = self
            .default_headers
            .iter_mut()
            .find(|h| h.name.eq_ignore_ascii_case(&name))
        {
            existing.name = name;
            existing.value = value;
            existing.source_file = source_file;
        } else {
            self.default_headers.push(EnvHeader {
                name,
                value,
                source_file,
            });
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.default_headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
}

/// Parse a `.env` file content matching `lua/nuntio/env.lua`'s `parse_dotenv`.
pub fn parse_dotenv(content: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for raw_line in split_lines(content) {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bytes = line.as_bytes();
        let mut key_end = 0;
        while key_end < bytes.len()
            && (bytes[key_end].is_ascii_alphanumeric()
                || bytes[key_end] == b'_'
                || bytes[key_end] == b'-'
                || bytes[key_end] == b'.')
        {
            key_end += 1;
        }
        if key_end == 0 {
            continue;
        }
        let after_key = line[key_end..].trim_start();
        let Some(after_eq) = after_key.strip_prefix('=') else {
            continue;
        };
        let key = line[..key_end].to_string();
        let mut val = after_eq.trim_start().to_string();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = val[1..val.len() - 1].to_string();
        }
        entries.push((key, val));
    }
    entries
}

fn ancestor_dirs_outermost_first(start_dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = start_dir.ancestors().map(|p| p.to_path_buf()).collect();
    dirs.reverse();
    dirs
}

fn json_header_value_to_string(
    val: &Value,
    header_name: &str,
    path: &Path,
) -> Result<String, NuntioError> {
    match val {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        _ => Err(NuntioError::EnvParse {
            path: path.to_path_buf(),
            line: None,
            message: format!(
                "default header '{header_name}' must be a string, number, or boolean"
            ),
        }),
    }
}

fn apply_json_section(
    section: &serde_json::Map<String, Value>,
    path: &Path,
    env: &mut ResolvedEnv,
) -> Result<(), NuntioError> {
    for (k, v) in section {
        if k == "$default_headers" || k == "$kulalaDefaultHeaders" {
            if let Value::Object(headers) = v {
                for (hk, hv) in headers {
                    let s = json_header_value_to_string(hv, hk, path)?;
                    env.upsert_header(hk.clone(), s, path.to_path_buf());
                }
            }
        } else if !k.starts_with('$') {
            env.vars.insert(k.clone(), v.clone());
        }
    }
    Ok(())
}

/// Resolve environment variables and default headers starting from `start_dir`
/// (the directory containing the `.http` request file).
///
/// Layering order (later wins):
/// 1. OS environment variables.
/// 2. Dotenv files (outermost dir -> `start_dir`):
///    `.env`, `.env.<profile>`, `.env.local`, `.env.<profile>.local`, `.env.private`.
/// 3. JSON environment files (outermost dir -> `start_dir`):
///    `http-client.env.json`, `http-client.private.env.json`, `http-client.env.private.json`,
///    with `$shared` / `$kulalaShared` applied before `<profile>`.
pub fn resolve_env(
    start_dir: &Path,
    profile: &str,
    os_env_override: Option<&BTreeMap<String, String>>,
) -> Result<ResolvedEnv, NuntioError> {
    let mut env = ResolvedEnv::default();

    // 1. OS environment variables
    match os_env_override {
        Some(map) => {
            for (k, v) in map {
                env.vars.insert(k.clone(), Value::String(v.clone()));
            }
        }
        None => {
            for (k, v) in std::env::vars() {
                env.vars.insert(k, Value::String(v));
            }
        }
    }

    let abs_dir = if start_dir.is_absolute() {
        start_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| NuntioError::Io {
                path: start_dir.to_path_buf(),
                message: format!("failed to determine current directory: {e}"),
            })?
            .join(start_dir)
    };
    let canonical_dir = fs::canonicalize(&abs_dir).unwrap_or(abs_dir);
    let dirs = ancestor_dirs_outermost_first(&canonical_dir);

    // 2. Dotenv files
    let dotenv_names = [
        ".env".to_string(),
        format!(".env.{profile}"),
        ".env.local".to_string(),
        format!(".env.{profile}.local"),
        ".env.private".to_string(),
    ];

    for dir in &dirs {
        for fname in &dotenv_names {
            let path = dir.join(fname);
            if path.is_file() {
                let raw = fs::read_to_string(&path).map_err(|e| NuntioError::Io {
                    path: path.clone(),
                    message: format!("failed to read environment file: {e}"),
                })?;
                for (k, v) in parse_dotenv(&raw) {
                    env.vars.insert(k, Value::String(v));
                }
            }
        }
    }

    // 3. JSON environment files
    let json_names = [
        "http-client.env.json",
        "http-client.private.env.json",
        "http-client.env.private.json",
    ];

    for dir in &dirs {
        for fname in &json_names {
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

                // Apply shared section before selected profile
                let shared = root
                    .get("$shared")
                    .or_else(|| root.get("$kulalaShared"))
                    .and_then(|v| v.as_object());
                if let Some(shared_obj) = shared {
                    apply_json_section(shared_obj, &path, &mut env)?;
                }

                // Apply selected profile section
                if let Some(Value::Object(profile_obj)) = root.get(profile) {
                    apply_json_section(profile_obj, &path, &mut env)?;
                }
            }
        }
    }

    Ok(env)
}
