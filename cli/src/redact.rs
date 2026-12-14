use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use url::Url;

const SENSITIVE_SUBSTRINGS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "passphrase",
    "apikey",
    "privatekey",
    "accesskey",
    "clientsecret",
    "authorization",
    "authheader",
    "cookie",
    "session",
    "jwt",
    "bearer",
    "credential",
    "signature",
    "csrf",
    "xsrf",
];

const SENSITIVE_WORDS: &[&str] = &["pwd", "pin", "otp", "sid", "auth", "key", "sig"];

const AUTH_SCHEMES: &[&str] = &[
    "bearer",
    "basic",
    "digest",
    "token",
    "apikey",
    "negotiate",
    "hoba",
    "mutual",
    "aws4-hmac-sha256",
];

/// Decode `%XX` escapes (and `+` as space) so encoded names cannot bypass detection.
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Whether a key, header, query parameter, or variable name looks sensitive.
/// Mirrors `lua/nuntio/sensitive.lua`.
pub fn is_sensitive_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let decoded = percent_decode(name);
    let mut spaced = String::with_capacity(decoded.len() + 8);
    let mut prev_lower = false;
    for ch in decoded.chars() {
        if prev_lower && ch.is_ascii_uppercase() {
            spaced.push(' ');
        }
        spaced.push(ch);
        prev_lower = ch.is_ascii_lowercase();
    }
    let lower = spaced.to_ascii_lowercase();
    let compact: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();

    if SENSITIVE_SUBSTRINGS
        .iter()
        .any(|needle| compact.contains(needle))
    {
        return true;
    }

    for word in lower.split(|c: char| !c.is_ascii_alphanumeric()) {
        if !word.is_empty() && SENSITIVE_WORDS.contains(&word) {
            return true;
        }
    }
    false
}

/// Whether a literal value looks like a JWT or `<auth-scheme> <secret>`.
pub fn looks_like_credential(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    if contains_jwt(trimmed) {
        return true;
    }
    if let Some((scheme, rest)) = split_scheme_and_rest(trimmed)
        && AUTH_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str())
        && !rest.is_empty()
        && !rest.contains("{{")
    {
        return true;
    }
    false
}

fn split_scheme_and_rest(s: &str) -> Option<(&str, &str)> {
    let mut parts = s.splitn(2, |c: char| c.is_ascii_whitespace());
    let first = parts.next()?;
    let rest = parts.next()?.trim();
    if first.is_empty()
        || !first.as_bytes()[0].is_ascii_alphabetic()
        || !first
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    Some((first, rest))
}

fn is_jwt_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn contains_jwt(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut start = 0;
    while let Some(pos) = s[start..].find("eyJ") {
        let abs = start + pos;
        if jwt_end_at(bytes, abs).is_some() {
            return true;
        }
        start = abs + 3;
    }
    false
}

fn jwt_end_at(bytes: &[u8], start: usize) -> Option<usize> {
    if !bytes[start..].starts_with(b"eyJ") {
        return None;
    }
    let mut i = start + 3;
    let p1_start = i;
    while i < bytes.len() && is_jwt_char(bytes[i]) {
        i += 1;
    }
    if i == p1_start || i >= bytes.len() || bytes[i] != b'.' {
        return None;
    }
    i += 1;
    let p2_start = i;
    while i < bytes.len() && is_jwt_char(bytes[i]) {
        i += 1;
    }
    if i == p2_start || i >= bytes.len() || bytes[i] != b'.' {
        return None;
    }
    i += 1;
    let p3_start = i;
    while i < bytes.len() && is_jwt_char(bytes[i]) {
        i += 1;
    }
    if i == p3_start {
        return None;
    }
    Some(i)
}

fn redact_jwts_in_str(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"eyJ")
            && let Some(end) = jwt_end_at(bytes, i)
        {
            out.push_str("<redacted>");
            i = end;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_query_string(query: &str) -> String {
    query
        .split('&')
        .map(|pair| {
            if let Some((k, v)) = pair.split_once('=') {
                if is_sensitive_name(k) || looks_like_credential(&percent_decode(v)) {
                    format!("{k}=<redacted>")
                } else {
                    format!("{k}={}", redact_jwts_in_str(v))
                }
            } else if looks_like_credential(&percent_decode(pair)) {
                "<redacted>".to_string()
            } else {
                redact_jwts_in_str(pair)
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Redact credentials (userinfo, sensitive query params, JWTs) in URLs for diagnostics.
pub fn redact_url(raw: &str) -> String {
    if let Ok(parsed) = Url::parse(raw) {
        let mut out = String::new();
        out.push_str(parsed.scheme());
        out.push_str("://");

        if !parsed.username().is_empty() || parsed.password().is_some() {
            out.push_str("<redacted>@");
        }

        if let Some(host) = parsed.host_str() {
            out.push_str(host);
        }
        if let Some(port) = parsed.port() {
            out.push(':');
            out.push_str(&port.to_string());
        }

        let path = parsed
            .path()
            .split('/')
            .map(|seg| {
                if looks_like_credential(&percent_decode(seg)) {
                    "<redacted>".to_string()
                } else {
                    redact_jwts_in_str(seg)
                }
            })
            .collect::<Vec<_>>()
            .join("/");
        out.push_str(&path);

        if let Some(query) = parsed.query() {
            out.push('?');
            out.push_str(&redact_query_string(query));
        }

        if let Some(fragment) = parsed.fragment() {
            out.push('#');
            if fragment.contains('=') {
                out.push_str(&redact_query_string(fragment));
            } else if looks_like_credential(&percent_decode(fragment)) {
                out.push_str("<redacted>");
            } else {
                out.push_str(&redact_jwts_in_str(fragment));
            }
        }
        return out;
    }

    // Fallback for malformed URLs: strip scheme://userinfo@ and redact query/JWTs.
    let mut sanitized = raw.to_string();
    if let Some(scheme_end) = sanitized.find("://") {
        let authority_start = scheme_end + 3;
        let authority_end = sanitized[authority_start..]
            .find(['/', '?', '#'])
            .map(|offset| authority_start + offset)
            .unwrap_or(sanitized.len());
        if let Some(at_rel) = sanitized[authority_start..authority_end].rfind('@') {
            let at_abs = authority_start + at_rel;
            sanitized = format!(
                "{}<redacted>{}",
                &sanitized[..authority_start],
                &sanitized[at_abs..]
            );
        }
    }

    if let Some(q_idx) = sanitized.find('?') {
        let (before_q, after_q) = sanitized.split_at(q_idx + 1);
        if let Some(f_idx) = after_q.find('#') {
            let (q_part, f_part) = after_q.split_at(f_idx);
            let f_body = &f_part[1..];
            let redacted_f = if f_body.contains('=') {
                redact_query_string(f_body)
            } else {
                redact_jwts_in_str(f_body)
            };
            format!(
                "{}{}#{}",
                redact_jwts_in_str(before_q),
                redact_query_string(q_part),
                redacted_f
            )
        } else {
            format!(
                "{}{}",
                redact_jwts_in_str(before_q),
                redact_query_string(after_q)
            )
        }
    } else {
        redact_jwts_in_str(&sanitized)
    }
}

/// Redact a header value if either its header name or its value looks sensitive.
pub fn redact_header_value(name: &str, value: &str) -> String {
    redact_metadata_value(name, value, None)
}

/// Whether any path segment in a JSONPath or dot-delimited expression looks sensitive.
pub fn is_sensitive_path(path: &str) -> bool {
    path.split(['.', '[', ']', '$', '\'', '"', '/'])
        .any(|seg| !seg.is_empty() && is_sensitive_name(seg))
}

/// Request-scoped scrubber for known sensitive values (prompted secrets, sensitive
/// variable values, sensitive request headers/metadata, and encoded/decoded binary
/// metadata representations).
///
/// `Debug` intentionally omits stored secret values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretScrubber {
    needles: Vec<String>,
}

impl fmt::Debug for SecretScrubber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretScrubber")
            .field("count", &self.needles.len())
            .finish()
    }
}

impl SecretScrubber {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_secrets<I, S>(secrets: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut scrubber = Self::new();
        for secret in secrets {
            scrubber.add_secret(secret.as_ref());
        }
        scrubber
    }

    pub fn is_empty(&self) -> bool {
        self.needles.is_empty()
    }

    /// Register a known sensitive value and its common wire encodings (trimmed form,
    /// scheme-stripped token, and base64 encodings).
    pub fn add_secret(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.len() < 3 {
            return;
        }
        self.insert_needle(trimmed.to_string());

        if let Some((scheme, rest)) = split_scheme_and_rest(trimmed)
            && AUTH_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str())
            && rest.len() >= 3
        {
            self.insert_needle(rest.to_string());
            self.add_base64_variants(rest.as_bytes());
        }

        self.add_base64_variants(trimmed.as_bytes());
    }

    /// Register a sensitive binary metadata value (represented as base64 text or raw bytes),
    /// ensuring both encoded and decoded UTF-8 representations are scrubbed.
    pub fn add_binary_secret(&mut self, base64_or_text: &str) {
        let trimmed = base64_or_text.trim();
        if trimmed.len() >= 3 {
            self.insert_needle(trimmed.to_string());
        }
        if let Some(decoded) = decode_base64_loose(trimmed) {
            self.add_base64_variants(&decoded);
            if let Ok(utf8) = std::str::from_utf8(&decoded) {
                let decoded_trimmed = utf8.trim();
                if decoded_trimmed.len() >= 3 {
                    self.insert_needle(decoded_trimmed.to_string());
                    if let Some((scheme, rest)) = split_scheme_and_rest(decoded_trimmed)
                        && AUTH_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str())
                        && rest.len() >= 3
                    {
                        self.insert_needle(rest.to_string());
                    }
                }
            }
        }
    }

    fn add_base64_variants(&mut self, raw_bytes: &[u8]) {
        if raw_bytes.len() < 3 {
            return;
        }
        let std_b64 = STANDARD.encode(raw_bytes);
        let no_pad = STANDARD_NO_PAD.encode(raw_bytes);
        self.insert_needle(std_b64);
        self.insert_needle(no_pad);
    }

    fn insert_needle(&mut self, needle: String) {
        if needle.len() < 3 || self.needles.contains(&needle) {
            return;
        }
        self.needles.push(needle);
        // Longest first so shorter substrings do not leave fragments behind.
        self.needles
            .sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    }

    /// Whether `text` contains any registered secret value.
    pub fn contains_secret(&self, text: &str) -> bool {
        if text.is_empty() || self.needles.is_empty() {
            return false;
        }
        self.needles.iter().any(|needle| text.contains(needle))
    }

    /// Scrub JWTs and every registered sensitive value from `text`.
    pub fn scrub(&self, text: &str) -> String {
        let mut out = redact_jwts_in_str(text);
        for needle in &self.needles {
            if out.contains(needle) {
                out = out.replace(needle, "<redacted>");
            }
        }
        out
    }
}

fn decode_base64_loose(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .ok()
}

/// Redact a header or gRPC metadata value using name sensitivity, credential heuristics,
/// binary `-bin` decoded inspection, and an optional request-scoped `SecretScrubber`.
pub fn redact_metadata_value(name: &str, value: &str, scrubber: Option<&SecretScrubber>) -> String {
    if is_sensitive_name(name) || looks_like_credential(value) {
        return "<redacted>".to_string();
    }
    if let Some(s) = scrubber
        && s.contains_secret(value)
    {
        return "<redacted>".to_string();
    }
    if name.to_ascii_lowercase().ends_with("-bin") {
        for segment in value.split(',') {
            if let Some(decoded) = decode_base64_loose(segment)
                && let Ok(text) = std::str::from_utf8(&decoded)
                && (looks_like_credential(text)
                    || scrubber.is_some_and(|s| s.contains_secret(text)))
            {
                return "<redacted>".to_string();
            }
        }
    }
    match scrubber {
        Some(s) => s.scrub(value),
        None => redact_jwts_in_str(value),
    }
}

/// Sanitize a server-provided gRPC status message for human-readable output and diagnostics.
/// Strips ANSI escape sequences and control characters, redacts JWTs, and scrubs
/// any known request-scoped secrets.
pub fn sanitize_grpc_message(raw: &str, scrubber: Option<&SecretScrubber>) -> String {
    const MAX_LEN: usize = 4096;
    let scrubbed = match scrubber {
        Some(s) => s.scrub(raw),
        None => redact_jwts_in_str(raw),
    };
    let mut cleaned = String::with_capacity(scrubbed.len().min(MAX_LEN));
    let mut chars_written = 0usize;
    let mut last_was_space = false;
    let mut iter = scrubbed.chars().peekable();

    while let Some(ch) = iter.next() {
        if ch == '\x1b' {
            match iter.peek() {
                // CSI sequence: ESC [ ... final byte 0x40..=0x7E
                Some(&'[') => {
                    iter.next();
                    while let Some(&c) = iter.peek() {
                        iter.next();
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC sequence: ESC ] ... terminated by BEL (\x07) or ST (ESC \)
                Some(&']') => {
                    iter.next();
                    while let Some(c) = iter.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && iter.peek() == Some(&'\\') {
                            iter.next();
                            break;
                        }
                    }
                }
                // Other two-byte ESC sequences (e.g., Fe/Fs/Fp)
                Some(&c) if ('\x40'..='\x7e').contains(&c) => {
                    iter.next();
                }
                _ => {}
            }
            continue;
        }
        let mapped = match ch {
            '\r' | '\n' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        };
        let Some(c) = mapped else {
            continue;
        };
        if c == ' ' {
            if last_was_space || chars_written == 0 {
                continue;
            }
            last_was_space = true;
        } else {
            last_was_space = false;
        }
        if chars_written >= MAX_LEN {
            cleaned.push_str("...");
            break;
        }
        cleaned.push(c);
        chars_written += 1;
    }

    let trimmed = cleaned.trim_end();
    if looks_like_credential(trimmed) {
        "<redacted>".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Redact a URL or gRPC target string, handling scheme-less `user:pass@host:port/Service/Method`
/// targets as well as standard URLs.
pub fn redact_target(raw: &str, scrubber: Option<&SecretScrubber>) -> String {
    let mut out = if raw.contains("://") {
        redact_url(raw)
    } else {
        let authority_end = raw.find(['/', '?', '#']).unwrap_or(raw.len());
        let mut sanitized = raw.to_string();
        if let Some(at_rel) = raw[..authority_end].rfind('@') {
            sanitized = format!("<redacted>{}", &raw[at_rel..]);
        }
        redact_url(&sanitized)
    };
    if let Some(s) = scrubber {
        out = s.scrub(&out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_url_userinfo_and_sensitive_query_params() {
        let url = "https://alice:supersecret@api.example.com/v1/items?page=2&api_key=sk_live_123&accessToken=xyz";
        let redacted = redact_url(url);
        assert_eq!(
            redacted,
            "https://<redacted>@api.example.com/v1/items?page=2&api_key=<redacted>&accessToken=<redacted>"
        );
        assert!(!redacted.contains("supersecret"));
        assert!(!redacted.contains("sk_live_123"));
        assert!(!redacted.contains("xyz"));
    }

    #[test]
    fn redacts_malformed_url_credentials() {
        let url = "https://user:pass@bad host:99999/path?token=abc123";
        let redacted = redact_url(url);
        assert!(!redacted.contains("user:pass"));
        assert!(!redacted.contains("abc123"));
        assert!(redacted.contains("<redacted>"));
    }

    #[test]
    fn redacts_sensitive_headers_and_jwts() {
        assert_eq!(
            redact_header_value("Authorization", "Bearer my-secret"),
            "<redacted>"
        );
        assert_eq!(redact_header_value("X-Api-Key", "abc"), "<redacted>");
        assert_eq!(
            redact_header_value("X-Trace", "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig123"),
            "<redacted>"
        );
        assert_eq!(
            redact_header_value("Accept", "application/json"),
            "application/json"
        );
    }

    #[test]
    fn distinguishes_word_vs_substring_sensitivity() {
        assert!(is_sensitive_name("pin"));
        assert!(!is_sensitive_name("shipping"));
        assert!(is_sensitive_name("api%5Fkey"));
        assert!(is_sensitive_name("apiKey"));
    }

    #[test]
    fn scrubber_redacts_non_jwt_sentinels_and_binary_encodings() {
        let sentinel = "nuntio-sentinel-9f41c8";
        let b64 = STANDARD.encode(sentinel);
        let mut scrubber = SecretScrubber::new();
        scrubber.add_secret(&format!("Bearer {sentinel}"));

        let diag = format!("auth failed for token {sentinel} (b64={b64})");
        let scrubbed = scrubber.scrub(&diag);
        assert!(!scrubbed.contains(sentinel));
        assert!(!scrubbed.contains(&b64));
        assert!(scrubbed.contains("<redacted>"));

        // Binary metadata carrying a base64-encoded sentinel must be redacted even under a neutral key.
        assert_eq!(
            redact_metadata_value("x-custom-bin", &b64, Some(&scrubber)),
            "<redacted>"
        );

        // Debug representation must never leak registered secrets.
        let dbg = format!("{scrubber:?}");
        assert!(!dbg.contains(sentinel));
        assert!(!dbg.contains(&b64));
    }

    #[test]
    fn scrubber_redacts_decoded_binary_metadata_secrets() {
        let raw_secret = "opaque-bin-secret-7731";
        let encoded = STANDARD.encode(raw_secret);
        let mut scrubber = SecretScrubber::new();
        scrubber.add_binary_secret(&encoded);

        let msg = format!("upstream rejected {raw_secret} / {encoded}");
        let scrubbed = sanitize_grpc_message(&msg, Some(&scrubber));
        assert!(!scrubbed.contains(raw_secret));
        assert!(!scrubbed.contains(&encoded));
    }

    #[test]
    fn sanitize_grpc_message_strips_control_chars_and_preserves_safe_text() {
        let raw = "user\x1b[31m not\nfound\tfor id 42\x07";
        let cleaned = sanitize_grpc_message(raw, None);
        assert_eq!(cleaned, "user not found for id 42");
        assert!(!cleaned.contains('\x1b'));
        assert!(!cleaned.contains('\n'));
        assert!(!cleaned.contains('\x07'));

        // OSC sequences (BEL-terminated and ST-terminated) must be completely stripped
        let osc =
            "bad \x1b]0;evil-title\x07header \x1b]8;;https://evil.example\x1b\\link\x1b]8;;\x1b\\";
        let osc_cleaned = sanitize_grpc_message(osc, None);
        assert_eq!(osc_cleaned, "bad header link");
        assert!(!osc_cleaned.contains("evil-title"));
        assert!(!osc_cleaned.contains("https://evil.example"));
    }

    #[test]
    fn redact_metadata_value_catches_secrets_in_comma_coalesced_binary_metadata() {
        let secret = "sentinel-coalesced-secret-88";
        let b64_secret = STANDARD.encode(secret);
        let scrubber = SecretScrubber::from_secrets([secret]);
        let coalesced = format!("AQID, {b64_secret}");
        assert_eq!(
            redact_metadata_value("x-custom-bin", &coalesced, Some(&scrubber)),
            "<redacted>"
        );
        // Even without scrubber, a base64-encoded Bearer credential inside a coalesced segment is redacted
        let coalesced_cred = format!("AQID, {}", STANDARD.encode("Bearer token-abc-123"));
        assert_eq!(
            redact_metadata_value("x-custom-bin", &coalesced_cred, None),
            "<redacted>"
        );
    }

    #[test]
    fn redact_target_strips_schemeless_userinfo() {
        let target = "alice:sentinel-pass@localhost:50051/pkg.Svc/Call";
        let redacted = redact_target(target, None);
        assert!(!redacted.contains("alice"));
        assert!(!redacted.contains("sentinel-pass"));
        assert!(redacted.contains("localhost:50051/pkg.Svc/Call"));
    }

    #[test]
    fn sensitive_path_detection() {
        assert!(is_sensitive_path("$.auth.access_token"));
        assert!(is_sensitive_path("$.users[0].password"));
        assert!(!is_sensitive_path("$.user.name"));
    }
}
