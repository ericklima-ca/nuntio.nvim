use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::app::paths::{AppPaths, write_atomic};
use crate::duration::parse_duration;
use crate::error::NuntioError;
use crate::transport::TransportMode;

/// Parse human-readable byte sizes such as `512B`, `64KB`, `4MB`, `512MB`, `1GB`, `4MiB`.
/// Requires a strictly positive value.
pub fn parse_byte_size(input: &str) -> Result<u64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("byte size cannot be empty".to_string());
    }
    if trimmed.starts_with('-') || trimmed.starts_with('+') {
        return Err(format!(
            "invalid byte size '{input}': expected a positive size such as 4MB or 512MB"
        ));
    }

    let bytes = trimmed.as_bytes();
    let mut num_end = 0;
    while num_end < bytes.len() && bytes[num_end].is_ascii_digit() {
        num_end += 1;
    }
    if num_end == 0 {
        return Err(format!(
            "invalid byte size '{input}': expected a positive integer with unit (B, KB, MB, GB)"
        ));
    }
    let count: u64 = trimmed[..num_end]
        .parse()
        .map_err(|_| format!("invalid byte size '{input}': number is too large"))?;
    let unit = trimmed[num_end..].trim().to_ascii_lowercase();
    let multiplier: u64 = match unit.as_str() {
        "" | "b" => 1,
        "kb" => 1_000,
        "kib" | "k" => 1_024,
        "mb" => 1_000_000,
        "mib" | "m" => 1_024 * 1_024,
        "gb" => 1_000_000_000,
        "gib" | "g" => 1_024 * 1_024 * 1_024,
        _ => {
            return Err(format!(
                "invalid byte size '{input}': unsupported unit '{unit}' (use B, KB, KiB, MB, MiB, GB, GiB)"
            ));
        }
    };

    let total = count
        .checked_mul(multiplier)
        .ok_or_else(|| format!("invalid byte size '{input}': size overflows 64-bit integer"))?;
    if total == 0 {
        return Err(format!(
            "invalid byte size '{input}': size must be greater than zero"
        ));
    }
    Ok(total)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigTransport {
    Native,
    Curl,
}

impl From<ConfigTransport> for TransportMode {
    fn from(value: ConfigTransport) -> Self {
        match value {
            ConfigTransport::Native => TransportMode::Native,
            ConfigTransport::Curl => TransportMode::Curl,
        }
    }
}

impl From<TransportMode> for ConfigTransport {
    fn from(value: TransportMode) -> Self {
        match value {
            TransportMode::Native => ConfigTransport::Native,
            TransportMode::Curl => ConfigTransport::Curl,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutPreference {
    Adaptive,
    Wide,
    Medium,
    Narrow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeneralConfig {
    pub default_environment: String,
    pub editor: Option<String>,
    pub transport: ConfigTransport,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            default_environment: "dev".to_string(),
            editor: None,
            transport: ConfigTransport::Native,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpConfig {
    pub timeout: String,
    pub follow_redirects: bool,
    pub verify_tls: bool,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            timeout: "60s".to_string(),
            follow_redirects: false,
            verify_tls: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IconModePreference {
    Nerd,
    #[default]
    Unicode,
    Ascii,
    None,
}

impl IconModePreference {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nerd => "nerd",
            Self::Unicode => "unicode",
            Self::Ascii => "ascii",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TuiIconsConfig {
    pub mode: IconModePreference,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TuiConfig {
    pub theme: String,
    pub layout: LayoutPreference,
    pub mouse: bool,
    pub restore_session: bool,
    pub restore_drafts: bool,
    pub vim_keybindings: bool,
    pub icons: TuiIconsConfig,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            theme: "default".to_string(),
            layout: LayoutPreference::Adaptive,
            mouse: true,
            restore_session: true,
            restore_drafts: true,
            vim_keybindings: true,
            icons: TuiIconsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HistoryConfig {
    pub enabled: bool,
    pub retention_days: u32,
    pub max_entries: u64,
    pub max_storage: String,
    pub max_payload_size: String,
    pub store_request_body: bool,
    pub store_response_body: bool,
    pub store_headers: bool,
    pub redact_sensitive: bool,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            retention_days: 90,
            max_entries: 10_000,
            max_storage: "512MB".to_string(),
            max_payload_size: "1MB".to_string(),
            store_request_body: false,
            store_response_body: false,
            store_headers: false,
            redact_sensitive: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamingConfig {
    pub max_capture_size: String,
    pub follow_tail: bool,
    pub max_events: usize,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            max_capture_size: "4MB".to_string(),
            follow_tail: true,
            max_events: 2_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SecurityConfig {
    pub confirm_production: bool,
    pub confirm_destructive_requests: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            confirm_production: true,
            confirm_destructive_requests: true,
        }
    }
}

/// Optional user-global configuration loaded from `~/.config/nuntio/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GlobalConfig {
    pub general: GeneralConfig,
    pub http: HttpConfig,
    pub tui: TuiConfig,
    pub history: HistoryConfig,
    pub streaming: StreamingConfig,
    pub security: SecurityConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigDiagnosticLevel {
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDiagnostic {
    pub level: ConfigDiagnosticLevel,
    pub field: String,
    pub message: String,
    pub source_path: Option<PathBuf>,
}

impl GlobalConfig {
    /// Load global config from `paths.config_file()`. Missing files return built-in defaults.
    /// Corrupted files return an error and are never overwritten.
    pub fn load(paths: &AppPaths) -> Result<(Self, bool), NuntioError> {
        let path = paths.config_file();
        if !path.exists() {
            return Ok((Self::default(), false));
        }
        let raw = fs::read_to_string(&path).map_err(|e| NuntioError::Io {
            path: path.clone(),
            message: format!("failed to read global configuration: {e}"),
        })?;
        let parsed = Self::parse_str(&raw, &path)?;
        Ok((parsed, true))
    }

    pub fn parse_str(raw: &str, path: &Path) -> Result<Self, NuntioError> {
        let cfg: Self = toml::from_str(raw).map_err(|e| NuntioError::Config {
            path: Some(path.to_path_buf()),
            message: format!("invalid global configuration TOML: {e}"),
        })?;
        let diags = cfg.validate(Some(path));
        if let Some(first_err) = diags
            .iter()
            .find(|d| d.level == ConfigDiagnosticLevel::Error)
        {
            return Err(NuntioError::Config {
                path: Some(path.to_path_buf()),
                message: format!("{}: {}", first_err.field, first_err.message),
            });
        }
        Ok(cfg)
    }

    /// Validate all typed values, ranges, and security invariants.
    pub fn validate(&self, source_path: Option<&Path>) -> Vec<ConfigDiagnostic> {
        let mut diags = Vec::new();
        let src = source_path.map(Path::to_path_buf);

        if self.general.default_environment.trim().is_empty() {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "general.default_environment".to_string(),
                message: "default_environment cannot be empty".to_string(),
                source_path: src.clone(),
            });
        }

        if let Some(editor) = &self.general.editor
            && editor.trim().is_empty()
        {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "general.editor".to_string(),
                message: "editor cannot be an empty string (omit the field to use VISUAL/EDITOR)"
                    .to_string(),
                source_path: src.clone(),
            });
        }

        if let Err(err) = parse_duration(&self.http.timeout) {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "http.timeout".to_string(),
                message: err,
                source_path: src.clone(),
            });
        }

        if self.http.follow_redirects {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "http.follow_redirects".to_string(),
                message: "automatic redirect following is disabled in standalone transports; set follow_redirects = false"
                    .to_string(),
                source_path: src.clone(),
            });
        }

        if !self.http.verify_tls {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "http.verify_tls".to_string(),
                message: "disabling TLS certificate verification globally is not allowed; verify_tls must remain true"
                    .to_string(),
                source_path: src.clone(),
            });
        }

        if self.tui.theme.trim().is_empty() {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "tui.theme".to_string(),
                message: "theme name cannot be empty".to_string(),
                source_path: src.clone(),
            });
        }

        if self.history.retention_days == 0 || self.history.retention_days > 3650 {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "history.retention_days".to_string(),
                message: "retention_days must be between 1 and 3650".to_string(),
                source_path: src.clone(),
            });
        }

        if self.history.max_entries == 0 || self.history.max_entries > 1_000_000 {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "history.max_entries".to_string(),
                message: "max_entries must be between 1 and 1000000".to_string(),
                source_path: src.clone(),
            });
        }

        if let Err(err) = parse_byte_size(&self.history.max_storage) {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "history.max_storage".to_string(),
                message: err,
                source_path: src.clone(),
            });
        }

        if let Err(err) = parse_byte_size(&self.history.max_payload_size) {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "history.max_payload_size".to_string(),
                message: err,
                source_path: src.clone(),
            });
        }

        if let Err(err) = parse_byte_size(&self.streaming.max_capture_size) {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "streaming.max_capture_size".to_string(),
                message: err,
                source_path: src.clone(),
            });
        }

        if self.streaming.max_events == 0 || self.streaming.max_events > 100_000 {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Error,
                field: "streaming.max_events".to_string(),
                message: "max_events must be between 1 and 100000".to_string(),
                source_path: src.clone(),
            });
        }

        if !self.history.redact_sensitive
            && (self.history.store_headers
                || self.history.store_request_body
                || self.history.store_response_body)
        {
            diags.push(ConfigDiagnostic {
                level: ConfigDiagnosticLevel::Warning,
                field: "history.redact_sensitive".to_string(),
                message: "redact_sensitive is disabled while payload or header persistence is enabled; headers are still sanitized when persisted"
                    .to_string(),
                source_path: src,
            });
        }

        diags
    }

    /// Serialize safely as TOML and write atomically.
    pub fn save(&self, paths: &AppPaths) -> Result<PathBuf, NuntioError> {
        let path = paths.config_file();
        let diags = self.validate(Some(&path));
        if let Some(err) = diags
            .iter()
            .find(|d| d.level == ConfigDiagnosticLevel::Error)
        {
            return Err(NuntioError::Config {
                path: Some(path),
                message: format!("{}: {}", err.field, err.message),
            });
        }
        let body = toml::to_string_pretty(self).map_err(|e| NuntioError::Config {
            path: Some(path.clone()),
            message: format!("failed to serialize global config: {e}"),
        })?;
        write_atomic(&path, body.as_bytes())?;
        Ok(path)
    }

    pub fn example_toml() -> String {
        toml::to_string_pretty(&Self::default()).unwrap_or_default()
    }
}

/// Portable project-local configuration loaded from `<project-root>/nuntio.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectMetaConfig {
    pub name: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceDiscoveryConfig {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectHttpConfig {
    pub timeout: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectEnvironmentConfig {
    pub protected: Option<bool>,
    pub description: Option<String>,
    /// Explicit global environment group names imported from `~/.config/nuntio/environments.toml`.
    pub global_groups: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectOpenApiConfig {
    pub spec: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub project: ProjectMetaConfig,
    pub workspace: WorkspaceDiscoveryConfig,
    pub http: ProjectHttpConfig,
    pub environments: BTreeMap<String, ProjectEnvironmentConfig>,
    pub openapi: ProjectOpenApiConfig,
    #[serde(skip)]
    pub source_path: Option<PathBuf>,
    #[serde(skip)]
    pub diagnostics: Vec<ConfigDiagnostic>,
}

const FORBIDDEN_PROJECT_SECTIONS: &[&str] = &["security", "history", "general", "tui"];
const FORBIDDEN_PROJECT_HTTP_KEYS: &[&str] = &["verify_tls", "follow_redirects"];

impl ProjectConfig {
    pub fn load_from_root(root: &Path) -> Result<Option<Self>, NuntioError> {
        let path = root.join("nuntio.toml");
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path).map_err(|e| NuntioError::Io {
            path: path.clone(),
            message: format!("failed to read project configuration: {e}"),
        })?;
        let parsed = Self::parse_str(&raw, &path)?;
        Ok(Some(parsed))
    }

    pub fn parse_str(raw: &str, path: &Path) -> Result<Self, NuntioError> {
        let table: toml::Table = toml::from_str(raw).map_err(|e| NuntioError::Config {
            path: Some(path.to_path_buf()),
            message: format!("invalid project nuntio.toml: {e}"),
        })?;

        let mut diagnostics = Vec::new();

        // Enforce security policy boundary: untrusted project files must NEVER weaken
        // global security, privacy, TLS verification, or configure arbitrary commands.
        for forbidden in FORBIDDEN_PROJECT_SECTIONS {
            if table.contains_key(*forbidden) {
                return Err(NuntioError::Config {
                    path: Some(path.to_path_buf()),
                    message: format!(
                        "section '[{forbidden}]' is not permitted in project nuntio.toml (security policy boundary)"
                    ),
                });
            }
        }

        if let Some(toml::Value::Table(http_tbl)) = table.get("http") {
            for forbidden_key in FORBIDDEN_PROJECT_HTTP_KEYS {
                if http_tbl.contains_key(*forbidden_key) {
                    return Err(NuntioError::Config {
                        path: Some(path.to_path_buf()),
                        message: format!(
                            "'http.{forbidden_key}' cannot be set in project nuntio.toml (security policy boundary)"
                        ),
                    });
                }
            }
            for key in http_tbl.keys() {
                if key != "timeout" {
                    diagnostics.push(ConfigDiagnostic {
                        level: ConfigDiagnosticLevel::Warning,
                        field: format!("http.{key}"),
                        message: format!("unknown project http setting '{key}' is ignored"),
                        source_path: Some(path.to_path_buf()),
                    });
                }
            }
        }

        for top_key in table.keys() {
            match top_key.as_str() {
                "project" | "workspace" | "http" | "environments" | "openapi" => {}
                other => {
                    diagnostics.push(ConfigDiagnostic {
                        level: ConfigDiagnosticLevel::Warning,
                        field: other.to_string(),
                        message: format!(
                            "unrecognized section '[{other}]' in nuntio.toml is ignored"
                        ),
                        source_path: Some(path.to_path_buf()),
                    });
                }
            }
        }

        let mut cfg: Self = toml::from_str(raw).map_err(|e| NuntioError::Config {
            path: Some(path.to_path_buf()),
            message: format!("invalid project nuntio.toml structure: {e}"),
        })?;

        if let Some(timeout) = &cfg.http.timeout
            && let Err(err) = parse_duration(timeout)
        {
            return Err(NuntioError::Config {
                path: Some(path.to_path_buf()),
                message: format!("http.timeout: {err}"),
            });
        }

        // Validate glob patterns in include / exclude
        for (field, patterns) in [
            ("workspace.include", &cfg.workspace.include),
            ("workspace.exclude", &cfg.workspace.exclude),
        ] {
            for pat in patterns {
                if let Err(e) = globset::Glob::new(pat) {
                    return Err(NuntioError::Config {
                        path: Some(path.to_path_buf()),
                        message: format!("{field}: invalid glob pattern '{pat}': {e}"),
                    });
                }
            }
        }

        cfg.source_path = Some(path.to_path_buf());
        cfg.diagnostics = diagnostics;
        Ok(cfg)
    }
}

/// Precedence provenance for an effective application setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigSource {
    BuiltIn,
    Global,
    Project,
    ProjectPreference,
    Session,
    Cli,
}

impl ConfigSource {
    pub fn label(&self) -> &'static str {
        match self {
            Self::BuiltIn => "default",
            Self::Global => "global",
            Self::Project => "project",
            Self::ProjectPreference => "project-pref",
            Self::Session => "session",
            Self::Cli => "cli",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourcedValue<T> {
    pub value: T,
    pub source: ConfigSource,
}

impl<T> SourcedValue<T> {
    pub fn new(value: T, source: ConfigSource) -> Self {
        Self { value, source }
    }
}

/// Local per-registered-project preferences (from `projects.toml`).
#[derive(Debug, Clone, Default)]
pub struct RegisteredProjectPrefs {
    pub default_environment: Option<String>,
}

/// Temporary in-memory session overrides.
#[derive(Debug, Clone, Default)]
pub struct SessionConfigOverrides {
    pub environment: Option<String>,
    pub transport: Option<TransportMode>,
    pub timeout: Option<Duration>,
    pub theme: Option<String>,
}

/// Explicit CLI overrides (highest precedence).
#[derive(Debug, Clone, Default)]
pub struct CliConfigOverrides {
    pub environment: Option<String>,
    pub transport: Option<TransportMode>,
    pub timeout: Option<Duration>,
}

/// Resolved effective application configuration with per-field provenance.
#[derive(Debug, Clone)]
pub struct EffectiveConfig {
    pub environment: SourcedValue<String>,
    pub transport: SourcedValue<TransportMode>,
    pub timeout: SourcedValue<Duration>,
    pub editor: SourcedValue<Option<String>>,
    pub theme: SourcedValue<String>,
    pub icon_mode: SourcedValue<IconModePreference>,
    pub layout: SourcedValue<LayoutPreference>,
    pub mouse: SourcedValue<bool>,
    pub restore_session: SourcedValue<bool>,
    pub restore_drafts: SourcedValue<bool>,
    pub vim_keybindings: SourcedValue<bool>,
    pub history_enabled: SourcedValue<bool>,
    pub retention_days: SourcedValue<u32>,
    pub max_entries: SourcedValue<u64>,
    pub max_storage_bytes: SourcedValue<u64>,
    pub max_payload_bytes: SourcedValue<u64>,
    pub store_request_body: SourcedValue<bool>,
    pub store_response_body: SourcedValue<bool>,
    pub store_headers: SourcedValue<bool>,
    pub redact_sensitive: SourcedValue<bool>,
    pub stream_max_capture_bytes: SourcedValue<u64>,
    pub stream_follow_tail: SourcedValue<bool>,
    pub stream_max_events: SourcedValue<usize>,
    pub confirm_production: SourcedValue<bool>,
    pub confirm_destructive_requests: SourcedValue<bool>,
    pub verify_tls: SourcedValue<bool>,
    pub follow_redirects: SourcedValue<bool>,
    pub protected_environments: BTreeMap<String, bool>,
    pub diagnostics: Vec<ConfigDiagnostic>,
}

impl EffectiveConfig {
    /// Merge layers according to Section 9 precedence:
    /// Explicit CLI > Temporary session > Registered project prefs > Project config > Global config > Built-in defaults.
    ///
    /// Security and privacy policies are enforced as a global policy boundary.
    pub fn resolve(
        global: &GlobalConfig,
        global_file_present: bool,
        project: Option<&ProjectConfig>,
        project_prefs: Option<&RegisteredProjectPrefs>,
        session: Option<&SessionConfigOverrides>,
        cli: Option<&CliConfigOverrides>,
    ) -> Result<Self, NuntioError> {
        let defaults = GlobalConfig::default();
        let src_if_global = |changed: bool| {
            if global_file_present && changed {
                ConfigSource::Global
            } else {
                ConfigSource::BuiltIn
            }
        };

        // Environment: CLI > Session > RegisteredProjectPrefs > Global > BuiltIn
        let mut environment = SourcedValue::new(
            global.general.default_environment.clone(),
            src_if_global(
                global.general.default_environment != defaults.general.default_environment,
            ),
        );
        if let Some(prefs) = project_prefs
            && let Some(env_name) = &prefs.default_environment
            && !env_name.trim().is_empty()
        {
            environment = SourcedValue::new(env_name.clone(), ConfigSource::ProjectPreference);
        }
        if let Some(sess) = session
            && let Some(env_name) = &sess.environment
            && !env_name.trim().is_empty()
        {
            environment = SourcedValue::new(env_name.clone(), ConfigSource::Session);
        }
        if let Some(cli) = cli
            && let Some(env_name) = &cli.environment
            && !env_name.trim().is_empty()
        {
            environment = SourcedValue::new(env_name.clone(), ConfigSource::Cli);
        }

        // Transport: CLI > Session > Global > BuiltIn
        let mut transport = SourcedValue::new(
            global.general.transport.into(),
            src_if_global(global.general.transport != defaults.general.transport),
        );
        if let Some(sess) = session
            && let Some(t) = sess.transport
        {
            transport = SourcedValue::new(t, ConfigSource::Session);
        }
        if let Some(cli) = cli
            && let Some(t) = cli.transport
        {
            transport = SourcedValue::new(t, ConfigSource::Cli);
        }

        // Timeout: CLI > Session > Project > Global > BuiltIn
        let global_timeout =
            parse_duration(&global.http.timeout).map_err(|e| NuntioError::Config {
                path: None,
                message: format!("http.timeout: {e}"),
            })?;
        let mut timeout = SourcedValue::new(
            global_timeout,
            src_if_global(global.http.timeout != defaults.http.timeout),
        );
        if let Some(proj) = project
            && let Some(raw_timeout) = &proj.http.timeout
        {
            let dur = parse_duration(raw_timeout).map_err(|e| NuntioError::Config {
                path: proj.source_path.clone(),
                message: format!("http.timeout: {e}"),
            })?;
            timeout = SourcedValue::new(dur, ConfigSource::Project);
        }
        if let Some(sess) = session
            && let Some(dur) = sess.timeout
        {
            timeout = SourcedValue::new(dur, ConfigSource::Session);
        }
        if let Some(cli) = cli
            && let Some(dur) = cli.timeout
        {
            timeout = SourcedValue::new(dur, ConfigSource::Cli);
        }

        // Editor: Global > BuiltIn (NEVER from untrusted project config)
        let editor = SourcedValue::new(
            global.general.editor.clone(),
            src_if_global(global.general.editor != defaults.general.editor),
        );

        // Theme: Session > Global > BuiltIn
        let mut theme = SourcedValue::new(
            global.tui.theme.clone(),
            src_if_global(global.tui.theme != defaults.tui.theme),
        );
        if let Some(sess) = session
            && let Some(t) = &sess.theme
        {
            theme = SourcedValue::new(t.clone(), ConfigSource::Session);
        }

        let max_storage_bytes =
            parse_byte_size(&global.history.max_storage).map_err(|e| NuntioError::Config {
                path: None,
                message: format!("history.max_storage: {e}"),
            })?;
        let max_payload_bytes =
            parse_byte_size(&global.history.max_payload_size).map_err(|e| NuntioError::Config {
                path: None,
                message: format!("history.max_payload_size: {e}"),
            })?;
        let stream_max_capture_bytes = parse_byte_size(&global.streaming.max_capture_size)
            .map_err(|e| NuntioError::Config {
                path: None,
                message: format!("streaming.max_capture_size: {e}"),
            })?;

        let mut protected_environments = BTreeMap::new();
        if let Some(proj) = project {
            for (name, env_cfg) in &proj.environments {
                if let Some(prot) = env_cfg.protected {
                    protected_environments.insert(name.to_ascii_lowercase(), prot);
                }
            }
        }

        // Global confirm_production boundary: project cannot unprotect prod/production
        if global.security.confirm_production {
            protected_environments.insert("prod".to_string(), true);
            protected_environments.insert("production".to_string(), true);
        }

        let mut diagnostics = global.validate(None);
        if let Some(proj) = project {
            diagnostics.extend(proj.diagnostics.clone());
        }

        Ok(Self {
            environment,
            transport,
            timeout,
            editor,
            theme,
            icon_mode: SourcedValue::new(
                global.tui.icons.mode,
                src_if_global(global.tui.icons.mode != defaults.tui.icons.mode),
            ),
            layout: SourcedValue::new(
                global.tui.layout,
                src_if_global(global.tui.layout != defaults.tui.layout),
            ),
            mouse: SourcedValue::new(
                global.tui.mouse,
                src_if_global(global.tui.mouse != defaults.tui.mouse),
            ),
            restore_session: SourcedValue::new(
                global.tui.restore_session,
                src_if_global(global.tui.restore_session != defaults.tui.restore_session),
            ),
            restore_drafts: SourcedValue::new(
                global.tui.restore_drafts,
                src_if_global(global.tui.restore_drafts != defaults.tui.restore_drafts),
            ),
            vim_keybindings: SourcedValue::new(
                global.tui.vim_keybindings,
                src_if_global(global.tui.vim_keybindings != defaults.tui.vim_keybindings),
            ),
            history_enabled: SourcedValue::new(
                global.history.enabled,
                src_if_global(global.history.enabled != defaults.history.enabled),
            ),
            retention_days: SourcedValue::new(
                global.history.retention_days,
                src_if_global(global.history.retention_days != defaults.history.retention_days),
            ),
            max_entries: SourcedValue::new(
                global.history.max_entries,
                src_if_global(global.history.max_entries != defaults.history.max_entries),
            ),
            max_storage_bytes: SourcedValue::new(
                max_storage_bytes,
                src_if_global(global.history.max_storage != defaults.history.max_storage),
            ),
            max_payload_bytes: SourcedValue::new(
                max_payload_bytes,
                src_if_global(global.history.max_payload_size != defaults.history.max_payload_size),
            ),
            store_request_body: SourcedValue::new(
                global.history.store_request_body,
                src_if_global(
                    global.history.store_request_body != defaults.history.store_request_body,
                ),
            ),
            store_response_body: SourcedValue::new(
                global.history.store_response_body,
                src_if_global(
                    global.history.store_response_body != defaults.history.store_response_body,
                ),
            ),
            store_headers: SourcedValue::new(
                global.history.store_headers,
                src_if_global(global.history.store_headers != defaults.history.store_headers),
            ),
            redact_sensitive: SourcedValue::new(
                global.history.redact_sensitive,
                src_if_global(global.history.redact_sensitive != defaults.history.redact_sensitive),
            ),
            stream_max_capture_bytes: SourcedValue::new(
                stream_max_capture_bytes,
                src_if_global(
                    global.streaming.max_capture_size != defaults.streaming.max_capture_size,
                ),
            ),
            stream_follow_tail: SourcedValue::new(
                global.streaming.follow_tail,
                src_if_global(global.streaming.follow_tail != defaults.streaming.follow_tail),
            ),
            stream_max_events: SourcedValue::new(
                global.streaming.max_events,
                src_if_global(global.streaming.max_events != defaults.streaming.max_events),
            ),
            confirm_production: SourcedValue::new(
                global.security.confirm_production,
                src_if_global(
                    global.security.confirm_production != defaults.security.confirm_production,
                ),
            ),
            confirm_destructive_requests: SourcedValue::new(
                global.security.confirm_destructive_requests,
                src_if_global(
                    global.security.confirm_destructive_requests
                        != defaults.security.confirm_destructive_requests,
                ),
            ),
            verify_tls: SourcedValue::new(true, ConfigSource::BuiltIn),
            follow_redirects: SourcedValue::new(false, ConfigSource::BuiltIn),
            protected_environments,
            diagnostics,
        })
    }

    pub fn is_environment_protected(&self, env_name: &str) -> bool {
        let lower = env_name.to_ascii_lowercase();
        if self
            .protected_environments
            .get(&lower)
            .copied()
            .unwrap_or(false)
        {
            return true;
        }
        self.confirm_production.value
            && (lower == "prod"
                || lower == "production"
                || lower.starts_with("prod-")
                || lower.ends_with("-prod")
                || lower.ends_with(".prod"))
    }

    /// Whether executing `method` in `env_name` requires explicit interactive confirmation.
    pub fn requires_confirmation(&self, env_name: &str, method: &str) -> Option<String> {
        if self.is_environment_protected(env_name) {
            return Some(format!("environment '{env_name}' is protected"));
        }
        if self.confirm_destructive_requests.value
            && matches!(method.to_ascii_uppercase().as_str(), "DELETE")
        {
            return Some(format!(
                "method '{}' may modify or delete remote state",
                method.to_ascii_uppercase()
            ));
        }
        None
    }

    /// Human-readable table rows `(key, value, source)` for `nuntio config show` and TUI Settings.
    pub fn summary_rows(&self) -> Vec<(String, String, ConfigSource)> {
        vec![
            (
                "general.default_environment".into(),
                self.environment.value.clone(),
                self.environment.source.clone(),
            ),
            (
                "general.transport".into(),
                match self.transport.value {
                    TransportMode::Native => "native".into(),
                    TransportMode::Curl => "curl".into(),
                },
                self.transport.source.clone(),
            ),
            (
                "general.editor".into(),
                self.editor
                    .value
                    .clone()
                    .unwrap_or_else(|| "<auto: VISUAL/EDITOR>".into()),
                self.editor.source.clone(),
            ),
            (
                "http.timeout".into(),
                format!("{}ms", self.timeout.value.as_millis()),
                self.timeout.source.clone(),
            ),
            (
                "http.follow_redirects".into(),
                self.follow_redirects.value.to_string(),
                self.follow_redirects.source.clone(),
            ),
            (
                "http.verify_tls".into(),
                self.verify_tls.value.to_string(),
                self.verify_tls.source.clone(),
            ),
            (
                "tui.theme".into(),
                self.theme.value.clone(),
                self.theme.source.clone(),
            ),
            (
                "tui.icons.mode".into(),
                self.icon_mode.value.as_str().to_string(),
                self.icon_mode.source.clone(),
            ),
            (
                "tui.layout".into(),
                format!("{:?}", self.layout.value).to_ascii_lowercase(),
                self.layout.source.clone(),
            ),
            (
                "tui.mouse".into(),
                self.mouse.value.to_string(),
                self.mouse.source.clone(),
            ),
            (
                "tui.restore_session".into(),
                self.restore_session.value.to_string(),
                self.restore_session.source.clone(),
            ),
            (
                "tui.restore_drafts".into(),
                self.restore_drafts.value.to_string(),
                self.restore_drafts.source.clone(),
            ),
            (
                "tui.vim_keybindings".into(),
                self.vim_keybindings.value.to_string(),
                self.vim_keybindings.source.clone(),
            ),
            (
                "history.enabled".into(),
                self.history_enabled.value.to_string(),
                self.history_enabled.source.clone(),
            ),
            (
                "history.retention_days".into(),
                self.retention_days.value.to_string(),
                self.retention_days.source.clone(),
            ),
            (
                "history.max_entries".into(),
                self.max_entries.value.to_string(),
                self.max_entries.source.clone(),
            ),
            (
                "history.max_storage_bytes".into(),
                self.max_storage_bytes.value.to_string(),
                self.max_storage_bytes.source.clone(),
            ),
            (
                "history.max_payload_bytes".into(),
                self.max_payload_bytes.value.to_string(),
                self.max_payload_bytes.source.clone(),
            ),
            (
                "history.store_request_body".into(),
                self.store_request_body.value.to_string(),
                self.store_request_body.source.clone(),
            ),
            (
                "history.store_response_body".into(),
                self.store_response_body.value.to_string(),
                self.store_response_body.source.clone(),
            ),
            (
                "history.store_headers".into(),
                self.store_headers.value.to_string(),
                self.store_headers.source.clone(),
            ),
            (
                "history.redact_sensitive".into(),
                self.redact_sensitive.value.to_string(),
                self.redact_sensitive.source.clone(),
            ),
            (
                "streaming.max_capture_bytes".into(),
                self.stream_max_capture_bytes.value.to_string(),
                self.stream_max_capture_bytes.source.clone(),
            ),
            (
                "streaming.follow_tail".into(),
                self.stream_follow_tail.value.to_string(),
                self.stream_follow_tail.source.clone(),
            ),
            (
                "security.confirm_production".into(),
                self.confirm_production.value.to_string(),
                self.confirm_production.source.clone(),
            ),
            (
                "security.confirm_destructive_requests".into(),
                self.confirm_destructive_requests.value.to_string(),
                self.confirm_destructive_requests.source.clone(),
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_byte_sizes() {
        assert_eq!(parse_byte_size("512B").unwrap(), 512);
        assert_eq!(parse_byte_size("4MB").unwrap(), 4_000_000);
        assert_eq!(parse_byte_size("4MiB").unwrap(), 4 * 1024 * 1024);
        assert_eq!(parse_byte_size("1GB").unwrap(), 1_000_000_000);
        assert!(parse_byte_size("0MB").is_err());
        assert!(parse_byte_size("-10MB").is_err());
        assert!(parse_byte_size("abc").is_err());
    }

    #[test]
    fn global_config_loads_defaults_and_rejects_security_weakening() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::from_root(dir.path());
        let (cfg, present) = GlobalConfig::load(&paths).unwrap();
        assert!(!present);
        assert_eq!(cfg.general.default_environment, "dev");
        assert!(cfg.http.verify_tls);
        assert!(!cfg.http.follow_redirects);
        assert!(!cfg.history.store_request_body);
        assert!(!cfg.history.store_response_body);
        assert!(!cfg.history.store_headers);

        // Partial config works
        let partial = GlobalConfig::parse_str(
            "[general]\ndefault_environment = \"staging\"\n[http]\ntimeout = \"15s\"\n",
            Path::new("config.toml"),
        )
        .unwrap();
        assert_eq!(partial.general.default_environment, "staging");
        assert_eq!(partial.http.timeout, "15s");
        assert!(partial.history.enabled);

        // Disabling TLS verification globally is rejected
        assert!(
            GlobalConfig::parse_str("[http]\nverify_tls = false\n", Path::new("config.toml"))
                .is_err()
        );
        // Unsupported redirect option is rejected rather than silently ignored
        assert!(
            GlobalConfig::parse_str(
                "[http]\nfollow_redirects = true\n",
                Path::new("config.toml")
            )
            .is_err()
        );
    }

    #[test]
    fn project_config_enforces_security_boundary_and_precedence() {
        // Untrusted project config cannot set security, history, editor, or verify_tls
        for bad in [
            "[security]\nconfirm_production = false\n",
            "[history]\nstore_response_body = true\n",
            "[general]\neditor = \"sh -c evil\"\n",
            "[http]\nverify_tls = false\n",
        ] {
            assert!(
                ProjectConfig::parse_str(bad, Path::new("nuntio.toml")).is_err(),
                "expected project config to reject: {bad}"
            );
        }

        // Project config trying to unprotect production cannot override global confirm_production
        let proj = ProjectConfig::parse_str(
            r#"
[project]
name = "Catalog API"

[http]
timeout = "25s"

[environments.production]
protected = false

[environments.staging]
protected = true

[openapi]
spec = "./docs/openapi.json"
"#,
            Path::new("nuntio.toml"),
        )
        .unwrap();
        assert_eq!(proj.openapi.spec.as_deref(), Some("./docs/openapi.json"));
        assert!(!proj.diagnostics.iter().any(|d| d.field == "openapi"));

        let global = GlobalConfig::default();
        let prefs = RegisteredProjectPrefs {
            default_environment: Some("staging".to_string()),
        };
        let session = SessionConfigOverrides {
            environment: Some("qa".to_string()),
            ..Default::default()
        };
        let cli = CliConfigOverrides {
            timeout: Some(Duration::from_secs(5)),
            ..Default::default()
        };

        let eff = EffectiveConfig::resolve(
            &global,
            false,
            Some(&proj),
            Some(&prefs),
            Some(&session),
            Some(&cli),
        )
        .unwrap();

        // Precedence checks
        assert_eq!(eff.environment.value, "qa");
        assert_eq!(eff.environment.source, ConfigSource::Session);
        assert_eq!(eff.timeout.value, Duration::from_secs(5));
        assert_eq!(eff.timeout.source, ConfigSource::Cli);

        // Security boundary: production stays protected despite project config!
        assert!(eff.is_environment_protected("production"));
        assert!(eff.is_environment_protected("staging"));
        assert!(!eff.is_environment_protected("dev"));
    }
}
