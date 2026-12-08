use base64::Engine;

use crate::document::{HeaderEntry, RequestBlock};

/// Parsed representation of an imported `curl` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedCurlRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    pub warnings: Vec<String>,
}

impl ImportedCurlRequest {
    /// Convert into a formatted `.http` request snippet.
    pub fn to_http_snippet(&self, title: Option<&str>) -> String {
        let mut lines = Vec::new();
        if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
            lines.push(format!("### {}", t.trim()));
        }
        lines.push(format!("{} {} HTTP/1.1", self.method, self.url));
        for (k, v) in &self.headers {
            lines.push(format!("{k}: {v}"));
        }
        if !self.body.is_empty() {
            lines.push(String::new());
            lines.push(self.body.clone());
        }
        lines.join("\n")
    }

    /// Convert into an executable in-memory `RequestBlock` for the TUI scratchpad.
    pub fn to_request_block(&self, name: Option<String>) -> RequestBlock {
        let snippet = self.to_http_snippet(name.as_deref());
        let parsed = crate::document::parse_document(&snippet);
        if let Some(mut block) = parsed.blocks.into_iter().next() {
            if block.name.is_none() {
                block.name = name;
            }
            return block;
        }
        let mut block =
            crate::document::parse_document("GET https://example.com").blocks[0].clone();
        block.name = name;
        block.method = self.method.clone();
        block.url = self.url.clone();
        block.headers = self
            .headers
            .iter()
            .enumerate()
            .map(|(i, (k, v))| HeaderEntry {
                name: k.clone(),
                value: v.clone(),
                line: i + 2,
            })
            .collect();
        block.body = self.body.clone();
        block
    }
}

/// Tokenize a shell command string (POSIX-style single/double quoting & backslash escapes,
/// including `\` + newline line continuations).
pub fn shlex_split(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut has_token = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            if ch == '"' {
                in_double = false;
            } else if ch == '\\' {
                if let Some(&next) = chars.peek() {
                    if next == '\n' {
                        chars.next();
                    } else if matches!(next, '"' | '\\' | '$' | '`') {
                        current.push(chars.next().unwrap());
                    } else {
                        current.push('\\');
                    }
                }
            } else {
                current.push(ch);
            }
            continue;
        }

        match ch {
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    if next == '\n' || next == '\r' {
                        if next == '\r' && chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    } else {
                        current.push(next);
                        has_token = true;
                    }
                }
            }
            c if c.is_whitespace() => {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            other => {
                current.push(other);
                has_token = true;
            }
        }
    }

    if has_token {
        tokens.push(current);
    }
    tokens
}

/// Parse a `curl` command line into an `ImportedCurlRequest`.
pub fn parse_curl_command(raw: &str) -> Result<ImportedCurlRequest, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("cURL command is empty".to_string());
    }
    let parts = shlex_split(trimmed);
    if parts.is_empty() {
        return Err("cURL command contains no arguments".to_string());
    }

    let mut i = 0;
    if parts[0] == "curl"
        || parts[0].ends_with("/curl")
        || parts[0].eq_ignore_ascii_case("curl.exe")
    {
        i = 1;
    }

    let mut method: Option<String> = None;
    let mut force_get = false;
    let mut url = String::new();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body_parts: Vec<String> = Vec::new();
    let mut form_fields: Vec<String> = Vec::new();
    let mut cookie = String::new();
    let mut warnings = Vec::new();

    while i < parts.len() {
        let p = parts[i].as_str();
        match p {
            "-X" | "--request" => {
                i += 1;
                if let Some(m) = parts.get(i) {
                    method = Some(m.trim().to_ascii_uppercase());
                }
            }
            "-G" | "--get" => {
                force_get = true;
            }
            "-I" | "--head" => {
                method = Some("HEAD".to_string());
            }
            "-H" | "--header" => {
                i += 1;
                if let Some(hline) = parts.get(i)
                    && let Some((k, v)) = hline.split_once(':')
                {
                    upsert_header(&mut headers, k.trim(), v.trim());
                }
            }
            "-A" | "--user-agent" => {
                i += 1;
                if let Some(ua) = parts.get(i) {
                    upsert_header(&mut headers, "User-Agent", ua);
                }
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-ascii"
            | "--data-urlencode" => {
                i += 1;
                if let Some(d) = parts.get(i) {
                    body_parts.push(d.clone());
                }
            }
            "--json" => {
                i += 1;
                if let Some(d) = parts.get(i) {
                    upsert_header(&mut headers, "Content-Type", "application/json");
                    upsert_header(&mut headers, "Accept", "application/json");
                    body_parts.push(d.clone());
                }
            }
            "-F" | "--form" => {
                i += 1;
                if let Some(f) = parts.get(i) {
                    if let Some((k, v)) = f.split_once('=') {
                        if let Some(path) = v.strip_prefix('@') {
                            form_fields.push(format!("{} = < {}", k.trim(), path.trim()));
                        } else {
                            form_fields.push(format!("{} = {}", k.trim(), v.trim()));
                        }
                    } else {
                        warnings.push(format!("Ignored malformed -F argument '{f}'"));
                    }
                }
            }
            "-b" | "--cookie" => {
                i += 1;
                if let Some(c) = parts.get(i) {
                    if !cookie.is_empty() {
                        cookie.push_str("; ");
                    }
                    cookie.push_str(c);
                }
            }
            "-u" | "--user" => {
                i += 1;
                if let Some(creds) = parts.get(i) {
                    let encoded =
                        base64::engine::general_purpose::STANDARD.encode(creds.as_bytes());
                    upsert_header(&mut headers, "Authorization", &format!("Basic {encoded}"));
                }
            }
            "--url" => {
                i += 1;
                if let Some(u) = parts.get(i) {
                    url = u.clone();
                }
            }
            // Common flags that take a single ignored value
            "-o" | "--output" | "--connect-timeout" | "-m" | "--max-time" | "--proxy" | "-x" => {
                i += 1;
                warnings.push(format!("Flag '{p}' was not imported into .http request"));
            }
            // Common boolean flags silently accepted
            "-s" | "--silent" | "-S" | "--show-error" | "-i" | "--include" | "-L"
            | "--location" | "-k" | "--insecure" | "-v" | "--verbose" | "--compressed" => {}
            other => {
                if let Some(val) = other.strip_prefix("--request=") {
                    method = Some(val.trim().to_ascii_uppercase());
                } else if let Some(val) = other.strip_prefix("--url=") {
                    url = val.to_string();
                } else if let Some(val) = other.strip_prefix("--data=") {
                    body_parts.push(val.to_string());
                } else if let Some(val) = other.strip_prefix("--data-raw=") {
                    body_parts.push(val.to_string());
                } else if (!other.starts_with('-') && url.is_empty())
                    || other.starts_with("http://")
                    || other.starts_with("https://")
                {
                    url = other.to_string();
                } else if other.starts_with('-') {
                    warnings.push(format!("Flag '{other}' was ignored"));
                }
            }
        }
        i += 1;
    }

    if url.is_empty() {
        return Err("No URL found in cURL command".to_string());
    }

    if !cookie.is_empty() {
        upsert_header(&mut headers, "Cookie", &cookie);
    }

    let body = if !form_fields.is_empty() {
        upsert_header(&mut headers, "Content-Type", "multipart/form-data");
        form_fields.join("\n")
    } else if force_get && !body_parts.is_empty() {
        let qs = body_parts.join("&");
        if url.contains('?') {
            url.push('&');
        } else {
            url.push('?');
        }
        url.push_str(&qs);
        String::new()
    } else {
        body_parts.join("&")
    };

    let final_method = if force_get {
        "GET".to_string()
    } else {
        method.unwrap_or_else(|| {
            if body.is_empty() {
                "GET".to_string()
            } else {
                "POST".to_string()
            }
        })
    };

    Ok(ImportedCurlRequest {
        method: final_method,
        url,
        headers,
        body,
        warnings,
    })
}

fn upsert_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    if let Some((_, v)) = headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
    {
        *v = value.to_string();
    } else {
        headers.push((name.to_string(), value.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_complex_curl_with_headers_json_and_line_continuations() {
        let cmd = r#"curl -X POST \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer tok_123" \
  --data-raw '{"name":"Alice","active":true}' \
  'https://api.example.com/users?dry=1'"#;
        let parsed = parse_curl_command(cmd).unwrap();
        assert_eq!(parsed.method, "POST");
        assert_eq!(parsed.url, "https://api.example.com/users?dry=1");
        assert_eq!(parsed.headers.len(), 2);
        assert_eq!(parsed.body, "{\"name\":\"Alice\",\"active\":true}");

        let block = parsed.to_request_block(Some("Create Alice".into()));
        assert_eq!(block.method, "POST");
        assert_eq!(block.url, "https://api.example.com/users?dry=1");
        assert_eq!(block.header("Content-Type"), Some("application/json"));
    }

    #[test]
    fn imports_curl_form_and_basic_auth() {
        let cmd = "curl -u admin:secret -F 'title=Demo' -F 'file=@./photo.png' https://api.example.com/upload";
        let parsed = parse_curl_command(cmd).unwrap();
        assert_eq!(parsed.method, "POST");
        assert!(parsed.body.contains("title = Demo"));
        assert!(parsed.body.contains("file = < ./photo.png"));
        assert!(
            parsed
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v.starts_with("Basic "))
        );
    }
}
