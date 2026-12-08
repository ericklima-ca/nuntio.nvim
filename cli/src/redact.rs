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
    if is_sensitive_name(name) || looks_like_credential(value) {
        "<redacted>".to_string()
    } else {
        redact_jwts_in_str(value)
    }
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
}
