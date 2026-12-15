use std::fmt;
use std::net::Ipv6Addr;

use crate::protocol::{GrpcSecurity, GrpcTarget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcTargetError {
    pub message: String,
}

impl GrpcTargetError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for GrpcTargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GrpcTargetError {}

pub fn is_valid_proto_ident(ident: &str) -> bool {
    let bytes = ident.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn is_valid_proto_service(service: &str) -> bool {
    if service.is_empty() {
        return false;
    }
    service.split('.').all(is_valid_proto_ident)
}

pub fn is_valid_proto_method(method: &str) -> bool {
    is_valid_proto_ident(method)
}

fn is_valid_hostname_or_ipv4(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host.starts_with('.') || host.contains("..") {
        return false;
    }
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    if trimmed.is_empty() {
        return false;
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

fn parse_port(port_str: &str) -> Result<u16, GrpcTargetError> {
    if port_str.is_empty() || !port_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(GrpcTargetError::new(format!(
            "invalid port '{port_str}' in gRPC target"
        )));
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| GrpcTargetError::new(format!("invalid port '{port_str}' in gRPC target")))?;
    if port == 0 {
        return Err(GrpcTargetError::new(
            "port 0 is not valid in a gRPC target".to_string(),
        ));
    }
    Ok(port)
}

fn parse_authority(
    raw_authority: &str,
    default_port: Option<u16>,
) -> Result<String, GrpcTargetError> {
    if raw_authority.is_empty() {
        return Err(GrpcTargetError::new("gRPC target is missing an authority"));
    }
    if raw_authority.contains('@') {
        return Err(GrpcTargetError::new(
            "embedded URL credentials are not allowed in gRPC targets",
        ));
    }

    if let Some(after_open) = raw_authority.strip_prefix('[') {
        let Some(close_idx) = after_open.find(']') else {
            return Err(GrpcTargetError::new(
                "unclosed IPv6 bracket '[' in gRPC target authority",
            ));
        };
        let ipv6_str = &after_open[..close_idx];
        let ipv6: Ipv6Addr = ipv6_str.parse().map_err(|_| {
            GrpcTargetError::new(format!(
                "invalid IPv6 address '[{ipv6_str}]' in gRPC target"
            ))
        })?;
        let remainder = &after_open[close_idx + 1..];
        let port = if remainder.is_empty() {
            default_port.ok_or_else(|| {
                GrpcTargetError::new(
                    "scheme-less gRPC target requires an explicit port (e.g. [::1]:50051/pkg.Service/Method)",
                )
            })?
        } else if let Some(port_str) = remainder.strip_prefix(':') {
            parse_port(port_str)?
        } else {
            return Err(GrpcTargetError::new(
                "unexpected characters after IPv6 address in gRPC target authority",
            ));
        };
        return Ok(format!("[{ipv6}]:{port}"));
    }

    if raw_authority.contains(']') {
        return Err(GrpcTargetError::new(
            "unexpected ']' in gRPC target authority",
        ));
    }

    let colon_count = raw_authority.bytes().filter(|&b| b == b':').count();
    if colon_count > 1 {
        return Err(GrpcTargetError::new(
            "IPv6 addresses in gRPC targets must be enclosed in brackets (e.g. [::1]:50051)",
        ));
    }

    let (host, port) = if let Some((h, p)) = raw_authority.split_once(':') {
        if h.is_empty() {
            return Err(GrpcTargetError::new(
                "gRPC target authority is missing a host",
            ));
        }
        (h, parse_port(p)?)
    } else {
        let port = default_port.ok_or_else(|| {
            GrpcTargetError::new(
                "scheme-less gRPC target requires an explicit port (e.g. localhost:50051/pkg.Service/Method)",
            )
        })?;
        (raw_authority, port)
    };

    if !is_valid_hostname_or_ipv4(host) {
        return Err(GrpcTargetError::new(format!(
            "invalid host '{host}' in gRPC target"
        )));
    }

    Ok(format!("{}:{port}", host.to_ascii_lowercase()))
}

/// Parse a gRPC endpoint (authority + security), optionally followed by `/...` path segments.
///
/// Accepts `localhost:50051`, `[::1]:50051`, `grpc://localhost:50051`, `grpcs://api.example.com`,
/// as well as partial or full targets like `localhost:50051/pkg.Service/Method` or `localhost:50051/`.
pub fn parse_grpc_endpoint(raw: &str) -> Result<(String, GrpcSecurity), GrpcTargetError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GrpcTargetError::new("gRPC target cannot be empty"));
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(GrpcTargetError::new(
            "gRPC target must not contain whitespace or control characters",
        ));
    }
    if trimmed.contains('?') {
        return Err(GrpcTargetError::new(
            "query strings are not allowed in gRPC targets",
        ));
    }
    if trimmed.contains('#') {
        return Err(GrpcTargetError::new(
            "URL fragments are not allowed in gRPC targets",
        ));
    }

    let (security, default_port, rest) = if let Some(scheme_idx) = trimmed.find("://") {
        let scheme = &trimmed[..scheme_idx];
        let after_scheme = &trimmed[scheme_idx + 3..];
        match scheme.to_ascii_lowercase().as_str() {
            "grpc" => (
                GrpcSecurity::Plaintext,
                Some(GrpcSecurity::Plaintext.default_port()),
                after_scheme,
            ),
            "grpcs" => (
                GrpcSecurity::Tls,
                Some(GrpcSecurity::Tls.default_port()),
                after_scheme,
            ),
            "" => {
                return Err(GrpcTargetError::new(
                    "missing scheme before '://' in gRPC target (expected grpc:// or grpcs://)",
                ));
            }
            other => {
                return Err(GrpcTargetError::new(format!(
                    "unsupported scheme '{other}' in gRPC target (expected grpc://, grpcs://, or scheme-less host:port)"
                )));
            }
        }
    } else {
        (GrpcSecurity::Plaintext, None, trimmed)
    };

    if rest.starts_with('/') {
        return Err(GrpcTargetError::new("gRPC target is missing an authority"));
    }
    let raw_authority = match rest.find('/') {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    let authority = parse_authority(raw_authority, default_port)?;
    Ok((authority, security))
}

/// Parse and strictly validate a fully resolved gRPC target string.
///
/// Supported forms:
/// - `host:port/package.Service/Method` (plaintext HTTP/2, explicit port required)
/// - `[::1]:port/Service/Method` (plaintext HTTP/2, explicit port required)
/// - `grpc://host[:port]/package.Service/Method` (plaintext HTTP/2, default port 80)
/// - `grpcs://host[:port]/package.Service/Method` (TLS over HTTP/2, default port 443)
pub fn parse_grpc_target(raw: &str) -> Result<GrpcTarget, GrpcTargetError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GrpcTargetError::new("gRPC target cannot be empty"));
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err(GrpcTargetError::new(
            "gRPC target must not contain whitespace or control characters",
        ));
    }
    if trimmed.contains('?') {
        return Err(GrpcTargetError::new(
            "query strings are not allowed in gRPC targets",
        ));
    }
    if trimmed.contains('#') {
        return Err(GrpcTargetError::new(
            "URL fragments are not allowed in gRPC targets",
        ));
    }

    let (security, default_port, rest) = if let Some(scheme_idx) = trimmed.find("://") {
        let scheme = &trimmed[..scheme_idx];
        let after_scheme = &trimmed[scheme_idx + 3..];
        match scheme.to_ascii_lowercase().as_str() {
            "grpc" => (
                GrpcSecurity::Plaintext,
                Some(GrpcSecurity::Plaintext.default_port()),
                after_scheme,
            ),
            "grpcs" => (
                GrpcSecurity::Tls,
                Some(GrpcSecurity::Tls.default_port()),
                after_scheme,
            ),
            "" => {
                return Err(GrpcTargetError::new(
                    "missing scheme before '://' in gRPC target (expected grpc:// or grpcs://)",
                ));
            }
            other => {
                return Err(GrpcTargetError::new(format!(
                    "unsupported scheme '{other}' in gRPC target (expected grpc://, grpcs://, or scheme-less host:port)"
                )));
            }
        }
    } else {
        (GrpcSecurity::Plaintext, None, trimmed)
    };

    if rest.starts_with('/') {
        return Err(GrpcTargetError::new("gRPC target is missing an authority"));
    }

    let Some(slash_idx) = rest.find('/') else {
        // Validate authority first so bad credentials/ports still report accurately.
        let _ = parse_authority(rest, default_port)?;
        return Err(GrpcTargetError::new(
            "gRPC target is missing service and method path (expected /<service>/<method>)",
        ));
    };

    let raw_authority = &rest[..slash_idx];
    let path = &rest[slash_idx..];

    let authority = parse_authority(raw_authority, default_port)?;

    if path.ends_with('/') {
        if path == "/" {
            return Err(GrpcTargetError::new(
                "gRPC target is missing service and method names",
            ));
        }
        let segments: Vec<&str> = path[1..].split('/').collect();
        if segments.len() == 2 && segments[1].is_empty() {
            return Err(GrpcTargetError::new(
                "gRPC target is missing a method name (trailing slash)",
            ));
        }
        return Err(GrpcTargetError::new(
            "trailing slash is not allowed in gRPC target path",
        ));
    }

    let segments: Vec<&str> = path[1..].split('/').collect();
    match segments.as_slice() {
        [service, method] => {
            if service.is_empty() {
                return Err(GrpcTargetError::new(
                    "gRPC target is missing a service name",
                ));
            }
            if method.is_empty() {
                return Err(GrpcTargetError::new("gRPC target is missing a method name"));
            }
            if !is_valid_proto_service(service) {
                return Err(GrpcTargetError::new(format!(
                    "malformed protobuf service name '{service}'"
                )));
            }
            if !is_valid_proto_method(method) {
                return Err(GrpcTargetError::new(format!(
                    "malformed protobuf method name '{method}'"
                )));
            }
            Ok(GrpcTarget {
                authority,
                security,
                service: (*service).to_string(),
                method: (*method).to_string(),
            })
        }
        [_only_service] => Err(GrpcTargetError::new(
            "gRPC target is missing a method name (expected /<service>/<method>)",
        )),
        _ => Err(GrpcTargetError::new(
            "unexpected path segments in gRPC target (expected exactly /<service>/<method>)",
        )),
    }
}

/// Phase-1 (document-level) validation for gRPC targets that may still contain `{{...}}`
/// variable expressions. Rejects unambiguous literal errors while accepting syntactically
/// valid variable templates for phase-2 post-resolution validation.
pub fn validate_grpc_target_template(raw: &str) -> Result<(), GrpcTargetError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GrpcTargetError::new("gRPC target cannot be empty"));
    }

    if !trimmed.contains("{{") {
        parse_grpc_target(trimmed).map(|_| ())
    } else {
        if trimmed.contains('?') {
            return Err(GrpcTargetError::new(
                "query strings are not allowed in gRPC targets",
            ));
        }
        if trimmed.contains('#') {
            return Err(GrpcTargetError::new(
                "URL fragments are not allowed in gRPC targets",
            ));
        }
        if trimmed.ends_with('/') {
            return Err(GrpcTargetError::new(
                "trailing slash is not allowed in gRPC target path",
            ));
        }
        if let Some(scheme_idx) = trimmed.find("://") {
            let scheme = &trimmed[..scheme_idx];
            if !scheme.contains("{{") {
                match scheme.to_ascii_lowercase().as_str() {
                    "grpc" | "grpcs" => {}
                    "" => {
                        return Err(GrpcTargetError::new(
                            "missing scheme before '://' in gRPC target (expected grpc:// or grpcs://)",
                        ));
                    }
                    other => {
                        return Err(GrpcTargetError::new(format!(
                            "unsupported scheme '{other}' in gRPC target (expected grpc://, grpcs://, or scheme-less host:port)"
                        )));
                    }
                }
            }
            let after_scheme = &trimmed[scheme_idx + 3..];
            let auth_end = after_scheme.find('/').unwrap_or(after_scheme.len());
            if after_scheme[..auth_end].contains('@') {
                return Err(GrpcTargetError::new(
                    "embedded URL credentials are not allowed in gRPC targets",
                ));
            }
        } else {
            let auth_end = trimmed.find('/').unwrap_or(trimmed.len());
            if trimmed[..auth_end].contains('@') {
                return Err(GrpcTargetError::new(
                    "embedded URL credentials are not allowed in gRPC targets",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_supported_target_forms() {
        assert_eq!(
            parse_grpc_target("localhost:50051/helloworld.Greeter/SayHello").unwrap(),
            GrpcTarget {
                authority: "localhost:50051".into(),
                security: GrpcSecurity::Plaintext,
                service: "helloworld.Greeter".into(),
                method: "SayHello".into(),
            }
        );

        assert_eq!(
            parse_grpc_target("grpc://LOCALHOST/helloworld.Greeter/SayHello").unwrap(),
            GrpcTarget {
                authority: "localhost:80".into(),
                security: GrpcSecurity::Plaintext,
                service: "helloworld.Greeter".into(),
                method: "SayHello".into(),
            }
        );

        assert_eq!(
            parse_grpc_target("grpcs://api.Example.com/helloworld.Greeter/SayHello").unwrap(),
            GrpcTarget {
                authority: "api.example.com:443".into(),
                security: GrpcSecurity::Tls,
                service: "helloworld.Greeter".into(),
                method: "SayHello".into(),
            }
        );

        assert_eq!(
            parse_grpc_target("grpcs://api.example.com:8443/Greeter/SayHello").unwrap(),
            GrpcTarget {
                authority: "api.example.com:8443".into(),
                security: GrpcSecurity::Tls,
                service: "Greeter".into(),
                method: "SayHello".into(),
            }
        );

        assert_eq!(
            parse_grpc_target("[::1]:50051/helloworld.Greeter/SayHello").unwrap(),
            GrpcTarget {
                authority: "[::1]:50051".into(),
                security: GrpcSecurity::Plaintext,
                service: "helloworld.Greeter".into(),
                method: "SayHello".into(),
            }
        );

        assert_eq!(
            parse_grpc_target("grpcs://[2001:0db8::1]/Greeter/SayHello").unwrap(),
            GrpcTarget {
                authority: "[2001:db8::1]:443".into(),
                security: GrpcSecurity::Tls,
                service: "Greeter".into(),
                method: "SayHello".into(),
            }
        );
    }

    #[test]
    fn rejects_invalid_targets_without_leaking_credentials() {
        let invalid_cases = [
            "",
            "/helloworld.Greeter/SayHello",
            "grpc:///helloworld.Greeter/SayHello",
            ":50051/helloworld.Greeter/SayHello",
            "localhost/helloworld.Greeter/SayHello",
            "[::1]/helloworld.Greeter/SayHello",
            "localhost:0/helloworld.Greeter/SayHello",
            "localhost:70000/helloworld.Greeter/SayHello",
            "localhost:abc/helloworld.Greeter/SayHello",
            "localhost:/helloworld.Greeter/SayHello",
            "localhost:+80/helloworld.Greeter/SayHello",
            "http://localhost:50051/helloworld.Greeter/SayHello",
            "https://localhost:443/helloworld.Greeter/SayHello",
            "://localhost:50051/helloworld.Greeter/SayHello",
            "localhost:50051",
            "localhost:50051/",
            "localhost:50051/helloworld.Greeter",
            "localhost:50051/helloworld.Greeter/",
            "localhost:50051//SayHello",
            "localhost:50051/helloworld.Greeter/SayHello/",
            "localhost:50051/helloworld.Greeter/SayHello/extra",
            "localhost:50051/helloworld.Greeter/SayHello?foo=bar",
            "localhost:50051/helloworld.Greeter/SayHello#frag",
            "localhost:50051/123.Greeter/SayHello",
            "localhost:50051/pkg..Greeter/SayHello",
            "localhost:50051/.Greeter/SayHello",
            "localhost:50051/Greeter./SayHello",
            "localhost:50051/my-pkg.Greeter/SayHello",
            "localhost:50051/helloworld.Greeter/Say-Hello",
            "localhost:50051/helloworld.Greeter/pkg.SayHello",
            "localhost:50051/helloworld.Greeter/123SayHello",
            "[::1/helloworld.Greeter/SayHello",
            "[not-an-ipv6]:50051/helloworld.Greeter/SayHello",
            "::1:50051/helloworld.Greeter/SayHello",
            "localhost:50051/helloworld.Greeter/SayHello HTTP/2",
        ];

        for case in invalid_cases {
            assert!(
                parse_grpc_target(case).is_err(),
                "expected target to be rejected: {case}"
            );
        }

        let cred_err =
            parse_grpc_target("grpcs://alice:sentinel-pass-99@api.example.com/pkg.Svc/Call")
                .unwrap_err();
        assert!(!cred_err.to_string().contains("alice"));
        assert!(!cred_err.to_string().contains("sentinel-pass-99"));
        assert!(cred_err.to_string().contains("credentials"));
    }

    #[test]
    fn phase_one_template_validation_allows_variables_and_rejects_literal_errors() {
        assert!(validate_grpc_target_template("{{endpoint}}/{{service}}/{{method}}").is_ok());
        assert!(validate_grpc_target_template("{{grpc_host}}/helloworld.Greeter/SayHello").is_ok());
        assert!(validate_grpc_target_template("grpcs://{{host}}/pkg.Svc/Call").is_ok());
        assert!(validate_grpc_target_template("http://{{host}}/pkg.Svc/Call").is_err());
        assert!(validate_grpc_target_template("{{host}}/pkg.Svc/Call?x=1").is_err());
        assert!(validate_grpc_target_template("{{host}}/pkg.Svc/Call#f").is_err());
        assert!(validate_grpc_target_template("{{host}}/pkg.Svc/Call/").is_err());
        assert!(validate_grpc_target_template("user:pass@{{host}}/pkg.Svc/Call").is_err());
    }
}
