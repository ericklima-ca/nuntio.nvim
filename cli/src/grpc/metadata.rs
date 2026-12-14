use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};

const RESERVED_METADATA_KEYS: &[&str] = &[
    "content-type",
    "te",
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "proxy-connection",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrpcMetadataError {
    pub key: String,
    pub message: String,
}

impl GrpcMetadataError {
    fn new(key: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for GrpcMetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GrpcMetadataError {}

/// Validated, normalized gRPC request metadata entry.
#[derive(Clone, PartialEq, Eq)]
pub enum GrpcMetadataEntry {
    Ascii {
        key: String,
        value: String,
    },
    Binary {
        key: String,
        raw_bytes: Vec<u8>,
        canonical_base64: String,
    },
}

impl GrpcMetadataEntry {
    pub fn key(&self) -> &str {
        match self {
            Self::Ascii { key, .. } | Self::Binary { key, .. } => key.as_str(),
        }
    }

    pub fn is_binary(&self) -> bool {
        matches!(self, Self::Binary { .. })
    }

    pub fn canonical_text(&self) -> &str {
        match self {
            Self::Ascii { value, .. } => value.as_str(),
            Self::Binary {
                canonical_base64, ..
            } => canonical_base64.as_str(),
        }
    }
}

impl fmt::Debug for GrpcMetadataEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ascii { key, .. } => f
                .debug_struct("Ascii")
                .field("key", key)
                .field("value", &"<omitted>")
                .finish(),
            Self::Binary { key, raw_bytes, .. } => f
                .debug_struct("Binary")
                .field("key", key)
                .field("len", &raw_bytes.len())
                .finish(),
        }
    }
}

/// Normalize and validate a gRPC metadata key per the gRPC over HTTP/2 specification.
pub fn validate_metadata_key(raw_key: &str) -> Result<String, GrpcMetadataError> {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return Err(GrpcMetadataError::new(
            "",
            "gRPC metadata key cannot be empty",
        ));
    }

    let normalized = trimmed.to_ascii_lowercase();

    if normalized.starts_with(':') {
        return Err(GrpcMetadataError::new(
            normalized.clone(),
            format!("reserved HTTP/2 pseudo-header '{normalized}' cannot be set in gRPC metadata"),
        ));
    }

    if normalized.starts_with("grpc-") || RESERVED_METADATA_KEYS.contains(&normalized.as_str()) {
        return Err(GrpcMetadataError::new(
            normalized.clone(),
            format!("reserved transport-managed metadata key '{normalized}' cannot be overridden"),
        ));
    }

    if !normalized
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(GrpcMetadataError::new(
            normalized.clone(),
            format!(
                "invalid gRPC metadata key '{normalized}' (allowed characters: a-z, 0-9, '-', '_', '.')"
            ),
        ));
    }

    if normalized == "-bin" {
        return Err(GrpcMetadataError::new(
            normalized,
            "binary gRPC metadata key '-bin' requires a name prefix before '-bin'",
        ));
    }

    Ok(normalized)
}

/// Validate a single gRPC metadata `(key, value)` pair without echoing sensitive values on error.
pub fn validate_metadata_entry(
    raw_key: &str,
    raw_value: &str,
) -> Result<GrpcMetadataEntry, GrpcMetadataError> {
    let key = validate_metadata_key(raw_key)?;

    if key.ends_with("-bin") {
        let trimmed = raw_value.trim();
        let decoded = decode_strict_base64(trimmed).map_err(|_| {
            GrpcMetadataError::new(
                key.clone(),
                format!("binary metadata '{key}' must contain valid base64 data"),
            )
        })?;
        let canonical_base64 = STANDARD.encode(&decoded);
        Ok(GrpcMetadataEntry::Binary {
            key,
            raw_bytes: decoded,
            canonical_base64,
        })
    } else {
        // gRPC HTTP/2 ASCII metadata allows visible ASCII characters and spaces (0x20..=0x7E).
        if !raw_value.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
            return Err(GrpcMetadataError::new(
                key.clone(),
                format!(
                    "ASCII metadata '{key}' contains invalid non-ASCII or control characters (use a '-bin' key with base64 for binary values)"
                ),
            ));
        }
        Ok(GrpcMetadataEntry::Ascii {
            key,
            value: raw_value.to_string(),
        })
    }
}

/// Validate and normalize a list of `(key, value)` pairs, preserving repeated keys in order.
pub fn normalize_and_validate_metadata<I, K, V>(
    entries: I,
) -> Result<Vec<GrpcMetadataEntry>, GrpcMetadataError>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut out = Vec::new();
    for (k, v) in entries {
        out.push(validate_metadata_entry(k.as_ref(), v.as_ref())?);
    }
    Ok(out)
}

/// Decode a wire `-bin` response metadata header value into one or more raw byte payloads.
///
/// Per RFC 7540 / RFC 9110 and the gRPC over HTTP/2 specification, intermediaries may coalesce
/// repeated `-bin` headers into a single comma-separated header field (e.g., `AQID, BAUG`).
/// Accepts standard base64 with or without `=` padding on each segment; returns `None` if the
/// header is non-UTF-8 or any segment contains invalid base64.
pub fn decode_wire_binary_metadata_values(raw: &[u8]) -> Option<Vec<Vec<u8>>> {
    let text = std::str::from_utf8(raw).ok()?;
    let mut out = Vec::new();
    for segment in text.split(',') {
        let trimmed = segment.trim();
        let decoded = decode_strict_base64(trimmed).ok()?;
        out.push(decoded);
    }
    Some(out)
}

fn decode_strict_base64(input: &str) -> Result<Vec<u8>, base64::DecodeError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    if input.contains('=') {
        STANDARD.decode(input)
    } else {
        STANDARD_NO_PAD.decode(input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_normalizes_ascii_repeated_and_binary_metadata() {
        let entries = normalize_and_validate_metadata([
            ("Authorization", "Bearer tok"),
            ("X-Tag", "one"),
            ("x-tag", "two"),
            ("X-Trace.Id_1", "abc"),
            ("X-Payload-Bin", "AQID"),
            ("x-unpadded-bin", "aGVsbG8"),
        ])
        .unwrap();

        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0].key(), "authorization");
        assert_eq!(entries[1].key(), "x-tag");
        assert_eq!(entries[1].canonical_text(), "one");
        assert_eq!(entries[2].key(), "x-tag");
        assert_eq!(entries[2].canonical_text(), "two");
        assert_eq!(entries[3].key(), "x-trace.id_1");
        assert!(entries[4].is_binary());
        assert_eq!(entries[4].canonical_text(), "AQID");
        assert!(entries[5].is_binary());
        assert_eq!(entries[5].canonical_text(), "aGVsbG8=");
    }

    #[test]
    fn rejects_reserved_invalid_and_malformed_metadata_without_echoing_values() {
        for reserved in [
            "content-type",
            "Content-Type",
            "te",
            "TE",
            "grpc-timeout",
            "grpc-encoding",
            "grpc-status",
            ":authority",
            ":path",
            ":method",
            "host",
            "transfer-encoding",
        ] {
            assert!(
                validate_metadata_entry(reserved, "val").is_err(),
                "expected reserved key to fail: {reserved}"
            );
        }

        assert!(validate_metadata_entry("bad key", "val").is_err());
        assert!(validate_metadata_entry("x/bad", "val").is_err());
        assert!(validate_metadata_entry("-bin", "AQID").is_err());

        let ascii_err = validate_metadata_entry("x-auth", "sentinel-bad-\n-val").unwrap_err();
        assert!(!ascii_err.to_string().contains("sentinel-bad"));

        let bin_err =
            validate_metadata_entry("x-secret-bin", "!!!sentinel-not-b64!!!").unwrap_err();
        assert!(!bin_err.to_string().contains("sentinel-not-b64"));
    }

    #[test]
    fn decodes_single_and_comma_coalesced_wire_binary_metadata() {
        assert_eq!(
            decode_wire_binary_metadata_values(b"AQID"),
            Some(vec![vec![1, 2, 3]])
        );
        assert_eq!(decode_wire_binary_metadata_values(b""), Some(vec![vec![]]));
        assert_eq!(
            decode_wire_binary_metadata_values(b"AQID, BAUG"),
            Some(vec![vec![1, 2, 3], vec![4, 5, 6]])
        );
        assert_eq!(
            decode_wire_binary_metadata_values(b"aGVsbG8=,d29ybGQ"),
            Some(vec![b"hello".to_vec(), b"world".to_vec()])
        );
        assert_eq!(
            decode_wire_binary_metadata_values(b", AQID"),
            Some(vec![vec![], vec![1, 2, 3]])
        );
        // Any malformed segment invalidates the coalesced header decode.
        assert_eq!(decode_wire_binary_metadata_values(b"AQID, !!!bad!!!"), None);
        assert_eq!(decode_wire_binary_metadata_values(&[0xff, 0xfe]), None);
    }
}
