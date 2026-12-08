use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::duration::parse_duration;
use crate::transport::TransportMode;

#[derive(Debug, Parser)]
#[command(
    name = "nuntio",
    version,
    about = "Standalone terminal API client for .http and .rest files"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List executable requests in a file in order
    List(ListArgs),
    /// Execute a request from an .http or .rest file
    Run(RunArgs),
    /// Machine transport entry point reading a resolved request and streaming JSONL
    Transport(TransportArgs),
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Path to an .http or .rest request file
    pub file: PathBuf,
}

#[derive(Debug, Args)]
pub struct TransportArgs {
    /// Read one resolved JSON request from stdin and emit JSONL on stdout
    #[arg(long, required = true)]
    pub stdio: bool,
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

    /// Environment profile to load
    #[arg(long, default_value = "dev")]
    pub env: String,

    /// Output format written to stdout
    #[arg(long, value_enum, default_value_t = OutputFormat::Body)]
    pub output: OutputFormat,

    /// HTTP transport backend
    #[arg(long, value_enum, default_value_t = CliTransport::Native)]
    pub transport: CliTransport,

    /// Total request deadline (default: 60s; e.g. 500ms, 10s, 2m)
    #[arg(long, value_parser = parse_duration)]
    pub timeout: Option<Duration>,

    /// Exit with status 4 on HTTP 4xx or 5xx responses after writing output
    #[arg(long)]
    pub fail_on_http_error: bool,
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
