use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Explicit protocol discriminator for requests and responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Http,
    Grpc,
}

impl Protocol {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Grpc => "grpc",
        }
    }

    pub const fn is_http(self) -> bool {
        matches!(self, Self::Http)
    }

    pub const fn is_grpc(self) -> bool {
        matches!(self, Self::Grpc)
    }
}

impl fmt::Display for Protocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Transport security mode for a resolved gRPC target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GrpcSecurity {
    Plaintext,
    Tls,
}

impl GrpcSecurity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plaintext => "plaintext",
            Self::Tls => "tls",
        }
    }

    pub const fn scheme(self) -> &'static str {
        match self {
            Self::Plaintext => "grpc",
            Self::Tls => "grpcs",
        }
    }

    pub const fn http_scheme(self) -> &'static str {
        match self {
            Self::Plaintext => "http",
            Self::Tls => "https",
        }
    }

    pub const fn default_port(self) -> u16 {
        match self {
            Self::Plaintext => 80,
            Self::Tls => 443,
        }
    }
}

impl fmt::Display for GrpcSecurity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validated, normalized unary gRPC invocation target.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct GrpcTarget {
    /// Normalized `<host>:<port>` (or `[<ipv6>]:<port>`).
    pub authority: String,
    pub security: GrpcSecurity,
    /// Protobuf service name (e.g. `helloworld.Greeter` or unqualified `Greeter`).
    pub service: String,
    /// Protobuf RPC method name (e.g. `SayHello`).
    pub method: String,
}

impl GrpcTarget {
    /// Canonical scheme-qualified display target (safe for diagnostics and history).
    pub fn canonical_display(&self) -> String {
        format!(
            "{}://{}/{}/{}",
            self.security.scheme(),
            self.authority,
            self.service,
            self.method
        )
    }

    /// HTTP/2 origin URI for establishing a gRPC channel (`http://...` or `https://...`).
    pub fn uri_origin(&self) -> String {
        format!("{}://{}", self.security.http_scheme(), self.authority)
    }

    /// Canonical HTTP/2 `:path` for this RPC (`/<service>/<method>`).
    pub fn rpc_path(&self) -> String {
        format!("/{}/{}", self.service, self.method)
    }
}

impl fmt::Display for GrpcTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.canonical_display())
    }
}

/// Optional local protobuf schema configuration for a unary gRPC request.
///
/// When non-empty (`proto_files` or `protoset_files`), Nuntio resolves service, method, and
/// message descriptors exclusively from these local files instead of invoking server reflection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct GrpcSchemaConfig {
    /// Local `.proto` source files compiled in pure Rust via `protox`.
    pub proto_files: Vec<PathBuf>,
    /// Import search directories used when compiling `.proto` source files.
    pub import_paths: Vec<PathBuf>,
    /// Precompiled binary protobuf `FileDescriptorSet` (protoset) files.
    pub protoset_files: Vec<PathBuf>,
}

impl GrpcSchemaConfig {
    pub fn is_empty(&self) -> bool {
        self.proto_files.is_empty() && self.protoset_files.is_empty()
    }

    pub fn has_local_schema(&self) -> bool {
        !self.is_empty()
    }

    /// Append schema paths from another source (e.g. CLI flags), deduplicating while preserving order.
    pub fn extend_dedup(&mut self, other: &GrpcSchemaConfig) {
        for p in &other.proto_files {
            if !self.proto_files.contains(p) {
                self.proto_files.push(p.clone());
            }
        }
        for p in &other.import_paths {
            if !self.import_paths.contains(p) {
                self.import_paths.push(p.clone());
            }
        }
        for p in &other.protoset_files {
            if !self.protoset_files.contains(p) {
                self.protoset_files.push(p.clone());
            }
        }
    }
}

/// Canonical gRPC status codes (0..=16), independent of optional `tonic` dependencies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum GrpcCode {
    Ok = 0,
    Cancelled = 1,
    Unknown = 2,
    InvalidArgument = 3,
    DeadlineExceeded = 4,
    NotFound = 5,
    AlreadyExists = 6,
    PermissionDenied = 7,
    ResourceExhausted = 8,
    FailedPrecondition = 9,
    Aborted = 10,
    OutOfRange = 11,
    Unimplemented = 12,
    Internal = 13,
    Unavailable = 14,
    DataLoss = 15,
    Unauthenticated = 16,
}

impl GrpcCode {
    pub const ALL: [GrpcCode; 17] = [
        Self::Ok,
        Self::Cancelled,
        Self::Unknown,
        Self::InvalidArgument,
        Self::DeadlineExceeded,
        Self::NotFound,
        Self::AlreadyExists,
        Self::PermissionDenied,
        Self::ResourceExhausted,
        Self::FailedPrecondition,
        Self::Aborted,
        Self::OutOfRange,
        Self::Unimplemented,
        Self::Internal,
        Self::Unavailable,
        Self::DataLoss,
        Self::Unauthenticated,
    ];

    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    pub const fn from_u16(code: u16) -> Option<Self> {
        match code {
            0 => Some(Self::Ok),
            1 => Some(Self::Cancelled),
            2 => Some(Self::Unknown),
            3 => Some(Self::InvalidArgument),
            4 => Some(Self::DeadlineExceeded),
            5 => Some(Self::NotFound),
            6 => Some(Self::AlreadyExists),
            7 => Some(Self::PermissionDenied),
            8 => Some(Self::ResourceExhausted),
            9 => Some(Self::FailedPrecondition),
            10 => Some(Self::Aborted),
            11 => Some(Self::OutOfRange),
            12 => Some(Self::Unimplemented),
            13 => Some(Self::Internal),
            14 => Some(Self::Unavailable),
            15 => Some(Self::DataLoss),
            16 => Some(Self::Unauthenticated),
            _ => None,
        }
    }

    pub const fn from_i32(code: i32) -> Option<Self> {
        if code < 0 || code > 16 {
            None
        } else {
            Self::from_u16(code as u16)
        }
    }

    /// Parse a canonical uppercase gRPC status name (e.g. `OK`, `NOT_FOUND`).
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "OK" => Some(Self::Ok),
            "CANCELLED" => Some(Self::Cancelled),
            "UNKNOWN" => Some(Self::Unknown),
            "INVALID_ARGUMENT" => Some(Self::InvalidArgument),
            "DEADLINE_EXCEEDED" => Some(Self::DeadlineExceeded),
            "NOT_FOUND" => Some(Self::NotFound),
            "ALREADY_EXISTS" => Some(Self::AlreadyExists),
            "PERMISSION_DENIED" => Some(Self::PermissionDenied),
            "RESOURCE_EXHAUSTED" => Some(Self::ResourceExhausted),
            "FAILED_PRECONDITION" => Some(Self::FailedPrecondition),
            "ABORTED" => Some(Self::Aborted),
            "OUT_OF_RANGE" => Some(Self::OutOfRange),
            "UNIMPLEMENTED" => Some(Self::Unimplemented),
            "INTERNAL" => Some(Self::Internal),
            "UNAVAILABLE" => Some(Self::Unavailable),
            "DATA_LOSS" => Some(Self::DataLoss),
            "UNAUTHENTICATED" => Some(Self::Unauthenticated),
            _ => None,
        }
    }

    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Cancelled => "CANCELLED",
            Self::Unknown => "UNKNOWN",
            Self::InvalidArgument => "INVALID_ARGUMENT",
            Self::DeadlineExceeded => "DEADLINE_EXCEEDED",
            Self::NotFound => "NOT_FOUND",
            Self::AlreadyExists => "ALREADY_EXISTS",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::ResourceExhausted => "RESOURCE_EXHAUSTED",
            Self::FailedPrecondition => "FAILED_PRECONDITION",
            Self::Aborted => "ABORTED",
            Self::OutOfRange => "OUT_OF_RANGE",
            Self::Unimplemented => "UNIMPLEMENTED",
            Self::Internal => "INTERNAL",
            Self::Unavailable => "UNAVAILABLE",
            Self::DataLoss => "DATA_LOSS",
            Self::Unauthenticated => "UNAUTHENTICATED",
        }
    }
}

impl fmt::Display for GrpcCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.canonical_name(), self.as_u8())
    }
}

/// Protocol-aware application response status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResponseStatus {
    Http(u16),
    Grpc(GrpcCode),
}

impl ResponseStatus {
    pub const fn protocol(self) -> Protocol {
        match self {
            Self::Http(_) => Protocol::Http,
            Self::Grpc(_) => Protocol::Grpc,
        }
    }

    pub const fn numeric_code(self) -> u16 {
        match self {
            Self::Http(code) => code,
            Self::Grpc(code) => code.as_u16(),
        }
    }

    pub const fn http_code(self) -> Option<u16> {
        match self {
            Self::Http(code) => Some(code),
            Self::Grpc(_) => None,
        }
    }

    pub const fn grpc_code(self) -> Option<GrpcCode> {
        match self {
            Self::Http(_) => None,
            Self::Grpc(code) => Some(code),
        }
    }

    pub const fn canonical_name(self) -> Option<&'static str> {
        match self {
            Self::Http(_) => None,
            Self::Grpc(code) => Some(code.canonical_name()),
        }
    }

    pub fn display_name(self) -> String {
        match self {
            Self::Http(code) => code.to_string(),
            Self::Grpc(code) => format!("gRPC {} ({})", code.canonical_name(), code.as_u16()),
        }
    }

    /// Protocol-level success: HTTP 2xx or gRPC OK.
    pub const fn is_success(self) -> bool {
        match self {
            Self::Http(code) => code >= 200 && code < 300,
            Self::Grpc(code) => matches!(code, GrpcCode::Ok),
        }
    }

    /// Whether a completed prerequisite without explicit assertions fails dependency chaining.
    /// HTTP preserves its existing 400..=599 policy; gRPC requires status OK.
    pub const fn is_dependency_failure(self) -> bool {
        match self {
            Self::Http(code) => code >= 400 && code <= 599,
            Self::Grpc(code) => !matches!(code, GrpcCode::Ok),
        }
    }

    /// Whether `--fail-on-http-error` triggers status error exit code 4.
    /// HTTP preserves its existing 400..=599 policy; gRPC fails on any non-OK status.
    pub const fn should_fail_on_status(self) -> bool {
        match self {
            Self::Http(code) => code >= 400 && code <= 599,
            Self::Grpc(code) => !matches!(code, GrpcCode::Ok),
        }
    }
}

impl fmt::Display for ResponseStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grpc_code_round_trips_all_canonical_codes() {
        for (idx, code) in GrpcCode::ALL.iter().enumerate() {
            assert_eq!(code.as_u16(), idx as u16);
            assert_eq!(GrpcCode::from_u16(idx as u16), Some(*code));
            assert_eq!(GrpcCode::from_i32(idx as i32), Some(*code));
            assert_eq!(GrpcCode::from_name(code.canonical_name()), Some(*code));
        }
        assert_eq!(GrpcCode::from_i32(-1), None);
        assert_eq!(GrpcCode::from_u16(17), None);
        assert_eq!(GrpcCode::from_name("ok"), None);
        assert_eq!(GrpcCode::from_name("NOT_A_CODE"), None);
    }

    #[test]
    fn response_status_preserves_http_and_grpc_semantics_separately() {
        // HTTP semantics: 2xx success, 3xx non-error, 4xx/5xx error
        assert!(ResponseStatus::Http(200).is_success());
        assert!(!ResponseStatus::Http(200).is_dependency_failure());
        assert!(!ResponseStatus::Http(200).should_fail_on_status());

        assert!(!ResponseStatus::Http(302).is_success());
        assert!(!ResponseStatus::Http(302).is_dependency_failure());
        assert!(!ResponseStatus::Http(302).should_fail_on_status());

        assert!(!ResponseStatus::Http(404).is_success());
        assert!(ResponseStatus::Http(404).is_dependency_failure());
        assert!(ResponseStatus::Http(404).should_fail_on_status());

        assert!(ResponseStatus::Http(503).is_dependency_failure());
        assert!(ResponseStatus::Http(503).should_fail_on_status());

        // gRPC semantics: OK is success; any non-OK is failure
        let ok = ResponseStatus::Grpc(GrpcCode::Ok);
        assert!(ok.is_success());
        assert!(!ok.is_dependency_failure());
        assert!(!ok.should_fail_on_status());
        assert_eq!(ok.numeric_code(), 0);
        assert_eq!(ok.display_name(), "gRPC OK (0)");

        let not_found = ResponseStatus::Grpc(GrpcCode::NotFound);
        assert!(!not_found.is_success());
        assert!(not_found.is_dependency_failure());
        assert!(not_found.should_fail_on_status());
        assert_eq!(not_found.numeric_code(), 5);
        assert_eq!(not_found.display_name(), "gRPC NOT_FOUND (5)");
        assert_eq!(not_found.http_code(), None);
        assert_eq!(not_found.grpc_code(), Some(GrpcCode::NotFound));
    }
}
