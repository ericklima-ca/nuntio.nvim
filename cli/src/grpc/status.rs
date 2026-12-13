use std::fmt;

pub use crate::protocol::GrpcCode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcStatusParseError {
    pub message: String,
}

impl fmt::Display for GrpcStatusParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GrpcStatusParseError {}

/// Parse a gRPC status assertion literal, accepting either a canonical gRPC status name
/// (e.g. `OK`, `NOT_FOUND`) or a canonical numeric code (`0`..=`16`).
/// Returns `(code, is_symbolic)`.
pub fn parse_grpc_status_assertion_literal(
    raw: &str,
) -> Result<(GrpcCode, bool), GrpcStatusParseError> {
    let trimmed = raw.trim().trim_matches('"').trim_matches('\'');
    if trimmed.is_empty() {
        return Err(GrpcStatusParseError {
            message: "empty gRPC status value".to_string(),
        });
    }

    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let num = trimmed.parse::<u16>().map_err(|_| GrpcStatusParseError {
            message: format!("invalid numeric gRPC status code '{trimmed}' (expected 0..=16)"),
        })?;
        let code = GrpcCode::from_u16(num).ok_or_else(|| GrpcStatusParseError {
            message: format!("unknown numeric gRPC status code {num} (expected 0..=16)"),
        })?;
        return Ok((code, false));
    }

    if let Some(code) = GrpcCode::from_name(trimmed) {
        return Ok((code, true));
    }

    Err(GrpcStatusParseError {
        message: format!(
            "invalid gRPC status '{trimmed}' (expected canonical status name like OK or NOT_FOUND, or numeric code 0..=16)"
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_names_and_numeric_codes() {
        assert_eq!(
            parse_grpc_status_assertion_literal("OK").unwrap(),
            (GrpcCode::Ok, true)
        );
        assert_eq!(
            parse_grpc_status_assertion_literal("NOT_FOUND").unwrap(),
            (GrpcCode::NotFound, true)
        );
        assert_eq!(
            parse_grpc_status_assertion_literal("0").unwrap(),
            (GrpcCode::Ok, false)
        );
        assert_eq!(
            parse_grpc_status_assertion_literal("16").unwrap(),
            (GrpcCode::Unauthenticated, false)
        );
        assert!(parse_grpc_status_assertion_literal("ok").is_err());
        assert!(parse_grpc_status_assertion_literal("17").is_err());
        assert!(parse_grpc_status_assertion_literal("200").is_err());
        assert!(parse_grpc_status_assertion_literal("NOT_A_CODE").is_err());
    }
}
