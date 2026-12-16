use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::duration::parse_duration;
use crate::transport::TransportMode;

#[derive(Debug, Parser)]
#[command(
    name = "nuntio",
    version,
    about = "Standalone terminal API client for .http and .rest files (beta — in development)"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Launch the interactive standalone terminal UI (beta — in development)
    Tui(TuiArgs),
    /// List executable requests in a file in order
    List(ListArgs),
    /// Execute a request from an .http or .rest file
    Run(RunArgs),
    /// Run a load / benchmark test from a `# @load`, `# @scenario`, or `# @load-mix` block
    Load(LoadArgs),
    /// Machine transport entry point reading a resolved request and streaming JSONL
    Transport(TransportArgs),
    /// Report compile-time protocols, stdio versions, and feature capabilities
    Capabilities(CapabilitiesArgs),
    /// Manage registered HTTP projects
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Inspect, validate, or edit Nuntio configuration
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Query and maintain persistent execution history
    #[command(subcommand)]
    History(HistoryCommand),
    /// Browse endpoints or scaffold .http requests from an OpenAPI / Swagger spec
    #[command(subcommand)]
    Openapi(OpenApiCommand),
    /// Inspect gRPC services, methods, and message schemas via reflection or local schemas
    #[command(subcommand)]
    Grpc(GrpcCommand),
}

#[derive(Debug, Args)]
pub struct TuiArgs {
    /// Optional path to a project directory or .http/.rest file
    #[arg(conflicts_with_all = ["project", "workspace"])]
    pub path: Option<PathBuf>,

    /// Open a registered project by alias
    #[arg(long, conflicts_with_all = ["path", "workspace"])]
    pub project: Option<String>,

    /// Open a standalone personal workspace by slug (e.g. `personal`)
    #[arg(long, conflicts_with_all = ["path", "project"])]
    pub workspace: Option<String>,

    /// Override initial environment profile
    #[arg(long)]
    pub env: Option<String>,

    /// Override HTTP transport backend (`native` or `curl`)
    #[arg(long, value_enum)]
    pub transport: Option<CliTransport>,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Path to an .http or .rest request file
    pub file: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum LoadOutputFormat {
    Text,
    Json,
}

#[derive(Debug, Args)]
pub struct LoadArgs {
    /// Path to an .http or .rest file (optionally with `:line` suffix)
    pub file: String,

    /// Optional request/scenario selector (name, heading, 1-based index, or `:line`)
    pub selector: Option<String>,

    /// Environment name from `http-client.env.json`
    #[arg(long)]
    pub env: Option<String>,

    /// Override total requests / iterations to send
    #[arg(short = 'n', long = "requests")]
    pub requests: Option<usize>,

    /// Override concurrent virtual users
    #[arg(short = 'c', long = "concurrency")]
    pub concurrency: Option<usize>,

    /// Override total test duration (e.g. `10s`, `1m`, `500ms`)
    #[arg(short = 'd', long = "duration")]
    pub duration: Option<String>,

    /// Override per-request timeout (e.g. `5s`, `2000ms`)
    #[arg(long)]
    pub timeout: Option<String>,

    /// HTTP transport backend (`native` or `curl`)
    #[arg(long, value_enum)]
    pub transport: Option<CliTransport>,

    /// Output format (`text` or `json`)
    #[arg(long, value_enum, default_value = "text")]
    pub output: LoadOutputFormat,

    /// Supply variable overrides (`KEY=VALUE`, repeatable)
    #[arg(long = "var", value_name = "KEY=VALUE")]
    pub vars: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum OpenApiCommand {
    /// List endpoints discovered in an OpenAPI 3.x or Swagger 2.0 spec
    List {
        /// Optional path to openapi.json / openapi.yaml (auto-discovers in CWD if omitted)
        spec: Option<PathBuf>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Generate .http request snippet(s) from matching OpenAPI endpoints
    Generate {
        /// Optional path to openapi.json / openapi.yaml (auto-discovers in CWD if omitted)
        spec: Option<PathBuf>,
        /// Optional substring filter on method, path, tag, or operationId
        #[arg(long)]
        filter: Option<String>,
        /// Use `{{baseUrl}}` placeholder instead of the spec's server URL
        #[arg(long)]
        base_var: bool,
    },
}

#[derive(Debug, Args)]
pub struct TransportArgs {
    /// Read one resolved JSON request from stdin and emit JSONL on stdout
    #[arg(long, required = true)]
    pub stdio: bool,
}

#[derive(Debug, Args)]
pub struct CapabilitiesArgs {
    /// Emit machine-readable JSON on stdout
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    /// List all registered projects
    List {
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Register a project directory or .http/.rest file
    Add(ProjectAddArgs),
    /// Show details of a registered project
    Show {
        /// Registered project alias
        alias: String,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Rename a project's alias or display name while preserving its stable ID
    Rename(ProjectRenameArgs),
    /// Update a registered project's path while preserving its stable ID
    SetPath {
        /// Registered project alias
        alias: String,
        /// New directory or .http/.rest file path
        path: PathBuf,
    },
    /// Remove a project registration (never deletes source files on disk)
    Remove {
        /// Registered project alias
        alias: String,
    },
}

#[derive(Debug, Args)]
pub struct ProjectAddArgs {
    /// Short project alias (e.g. `catalog`)
    pub alias: String,
    /// Directory or .http/.rest file path
    pub path: PathBuf,
    /// Optional human-readable display name
    #[arg(long)]
    pub name: Option<String>,
    /// Optional default environment profile for this project
    #[arg(long)]
    pub env: Option<String>,
}

#[derive(Debug, Args)]
pub struct ProjectRenameArgs {
    /// Existing project alias
    pub alias: String,
    /// New project alias
    #[arg(long)]
    pub to: Option<String>,
    /// New display name
    #[arg(long)]
    pub name: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Show effective configuration values with provenance
    Show {
        /// Optional registered project alias or path to include `nuntio.toml`
        #[arg(long)]
        project: Option<String>,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Print resolved platform configuration, data, state, and cache paths
    Path,
    /// Open global config.toml in the configured external editor
    Edit,
    /// Validate global configuration, project registry, and optional project config
    Check {
        /// Optional registered project alias or path to validate `nuntio.toml`
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum HistoryCommand {
    /// List recorded executions with optional filters
    List(HistoryListArgs),
    /// Show detailed metadata and sanitized headers for an execution ID or unique prefix
    Show {
        /// Execution ID or unique prefix
        id: String,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Apply retention limits and clean up orphaned managed payload files
    Prune(HistoryPruneArgs),
    /// Clear recorded execution history (requires --yes)
    Clear {
        /// Optional registered project alias or project ID to clear only one project
        #[arg(long)]
        project: Option<String>,
        /// Confirm destructive history removal
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub struct HistoryListArgs {
    /// Filter by registered project alias or project ID
    #[arg(long)]
    pub project: Option<String>,
    /// Filter by environment profile
    #[arg(long)]
    pub env: Option<String>,
    /// Filter by HTTP method (e.g. GET, POST)
    #[arg(long)]
    pub method: Option<String>,
    /// Filter by exact HTTP status code
    #[arg(long)]
    pub status: Option<u16>,
    /// Filter by completion state (`closed`, `cancelled`, `error`, `interrupted`)
    #[arg(long)]
    pub state: Option<String>,
    /// Search sanitized URL, request name, source path, method, or environment
    #[arg(long)]
    pub search: Option<String>,
    /// Maximum number of rows to return
    #[arg(long, default_value_t = 50)]
    pub limit: usize,
    /// Pagination offset
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct HistoryPruneArgs {
    /// Override retention age in days
    #[arg(long)]
    pub days: Option<u32>,
    /// Override maximum retained execution count
    #[arg(long)]
    pub max_entries: Option<u64>,
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// Write raw response body bytes to stdout with no added newline
    Body,
    /// Write a versioned JSON response object to stdout
    Json,
    /// Stream versioned JSON Lines (`headers`, base64 `chunk`, `end`) to stdout
    Jsonl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliTransport {
    /// Native Reqwest HTTP client (default)
    Native,
    /// External curl compatibility backend for `# @curl-*` flags
    Curl,
}

impl From<CliTransport> for TransportMode {
    fn from(value: CliTransport) -> Self {
        match value {
            CliTransport::Native => TransportMode::Native,
            CliTransport::Curl => TransportMode::Curl,
        }
    }
}

fn parse_line_number(input: &str) -> Result<usize, String> {
    let n: usize = input
        .parse()
        .map_err(|_| format!("invalid line number '{input}': expected a positive integer"))?;
    if n == 0 {
        return Err("line number must be >= 1 (one-based)".to_string());
    }
    Ok(n)
}

fn parse_request_index(input: &str) -> Result<usize, String> {
    let stripped = input.strip_prefix('#').unwrap_or(input);
    let n: usize = stripped
        .parse()
        .map_err(|_| format!("invalid request index '{input}': expected a positive integer"))?;
    if n == 0 {
        return Err("request index must be >= 1 (one-based)".to_string());
    }
    Ok(n)
}

/// Split an optional `<file>:<line>` target (e.g. `requests.http:64` or `C:\api\req.http:64`).
/// If the raw path already exists literally on disk, it is returned untouched.
pub fn parse_file_location(raw: &str) -> Result<(PathBuf, Option<usize>), String> {
    if Path::new(raw).exists() {
        return Ok((PathBuf::from(raw), None));
    }
    if let Some((prefix, suffix)) = raw.rsplit_once(':')
        && !prefix.is_empty()
        && !suffix.is_empty()
        && suffix.bytes().all(|b| b.is_ascii_digit())
    {
        let line: usize = suffix.parse().map_err(|_| {
            format!("invalid line number '{suffix}' in '{raw}': expected a positive integer")
        })?;
        if line == 0 {
            return Err(format!(
                "invalid line number '0' in '{raw}': line number must be >= 1 (one-based)"
            ));
        }
        return Ok((PathBuf::from(prefix), Some(line)));
    }
    Ok((PathBuf::from(raw), None))
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Path to an .http or .rest request file (optionally `<file>:<line>`)
    pub file: String,

    /// Optional request name, heading alias, or 1-based index (e.g. `create_session`, `4`, `#4`)
    #[arg(conflicts_with_all = ["name", "index", "line"])]
    pub target: Option<String>,

    /// Select an exact, case-sensitive `# @name` or unique heading alias
    #[arg(long, conflicts_with_all = ["target", "index", "line"])]
    pub name: Option<String>,

    /// Select the Nth executable request in the file (1-based; shown in `nuntio list`)
    #[arg(long, conflicts_with_all = ["target", "name", "line"], value_parser = parse_request_index)]
    pub index: Option<usize>,

    /// Select the request block at a one-based line number (equivalent to `<file>:<line>`)
    #[arg(long, conflicts_with_all = ["target", "name", "index"], value_parser = parse_line_number)]
    pub line: Option<usize>,

    /// Environment profile to load (default: from config or `dev`)
    #[arg(long)]
    pub env: Option<String>,

    /// Output format written to stdout
    #[arg(long, value_enum, default_value_t = OutputFormat::Body)]
    pub output: OutputFormat,

    /// HTTP transport backend (default: from config or `native`)
    #[arg(long, value_enum)]
    pub transport: Option<CliTransport>,

    /// Total request deadline (default: 60s; e.g. 500ms, 10s, 2m)
    #[arg(long, value_parser = parse_duration)]
    pub timeout: Option<Duration>,

    /// Exit with status 4 on HTTP 4xx or 5xx responses after writing output
    #[arg(long)]
    pub fail_on_http_error: bool,

    /// Supply a variable or `# @prompt` / `# @secret` value (`KEY=VALUE`, repeatable)
    #[arg(long = "var", value_name = "KEY=VALUE")]
    pub vars: Vec<String>,

    /// Do not automatically execute chained prerequisite requests
    #[arg(long)]
    pub no_deps: bool,

    /// Do not record this execution in persistent history
    #[arg(long)]
    pub no_history: bool,

    /// Local `.proto` file for gRPC requests (repeatable; disables server reflection)
    #[arg(long = "proto", value_name = "FILE")]
    pub proto_files: Vec<PathBuf>,

    /// Import search directory for local `.proto` files (repeatable)
    #[arg(long = "proto-import", value_name = "DIR")]
    pub proto_imports: Vec<PathBuf>,

    /// Precompiled binary protobuf protoset (`FileDescriptorSet`) file for gRPC requests (repeatable)
    #[arg(long = "protoset", value_name = "FILE")]
    pub protoset_files: Vec<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum GrpcCommand {
    /// Introspect gRPC services, methods, and message schemas via server reflection or local .proto/protoset files
    Introspect(GrpcIntrospectArgs),
}

#[derive(Debug, Args)]
pub struct GrpcIntrospectArgs {
    /// Optional gRPC endpoint (e.g. `localhost:50051`, `grpcs://api.example.com`)
    pub target: Option<String>,

    /// Read a JSON introspection request from stdin (keeps auth metadata out of argv) and emit JSON on stdout
    #[arg(long)]
    pub stdio: bool,

    /// Emit machine-readable JSON on stdout
    #[arg(long)]
    pub json: bool,

    /// Restrict introspection to a single fully-qualified service name (e.g. `helloworld.Greeter`)
    #[arg(long)]
    pub service: Option<String>,

    /// Local `.proto` file to introspect offline (repeatable; disables server reflection)
    #[arg(long = "proto", value_name = "FILE")]
    pub proto_files: Vec<PathBuf>,

    /// Import search directory for local `.proto` files (repeatable)
    #[arg(long = "proto-import", value_name = "DIR")]
    pub proto_imports: Vec<PathBuf>,

    /// Precompiled binary protobuf protoset (`FileDescriptorSet`) file to introspect offline (repeatable)
    #[arg(long = "protoset", value_name = "FILE")]
    pub protoset_files: Vec<PathBuf>,

    /// Metadata header (`key: value`, repeatable) forwarded to authenticated reflection
    #[arg(short = 'H', long = "metadata", value_name = "KEY:VALUE")]
    pub metadata: Vec<String>,

    /// Introspection timeout (e.g. `5s`, `3000ms`; default `5s`)
    #[arg(long, value_parser = parse_duration)]
    pub timeout: Option<Duration>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_file_location_unix_and_windows_paths() {
        assert_eq!(
            parse_file_location("examples/demo.http:64").unwrap(),
            (PathBuf::from("examples/demo.http"), Some(64))
        );
        assert_eq!(
            parse_file_location(r"C:\projects\api\requests.http:12").unwrap(),
            (PathBuf::from(r"C:\projects\api\requests.http"), Some(12))
        );
        assert_eq!(
            parse_file_location(r"C:\projects\api\requests.http").unwrap(),
            (PathBuf::from(r"C:\projects\api\requests.http"), None)
        );
        assert_eq!(
            parse_file_location("requests.http").unwrap(),
            (PathBuf::from("requests.http"), None)
        );
        assert!(parse_file_location("requests.http:0").is_err());
    }

    #[test]
    fn parses_request_index_with_optional_hash_prefix() {
        assert_eq!(parse_request_index("4").unwrap(), 4);
        assert_eq!(parse_request_index("#4").unwrap(), 4);
        assert!(parse_request_index("0").is_err());
        assert!(parse_request_index("#0").is_err());
        assert!(parse_request_index("abc").is_err());
    }
}
