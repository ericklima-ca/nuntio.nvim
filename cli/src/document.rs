use std::collections::BTreeMap;

use crate::protocol::Protocol;

const HTTP_METHODS: &[&str] = &[
    "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataEntry {
    pub value: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderEntry {
    pub name: String,
    pub value: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VariableEntry {
    pub name: String,
    pub value: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectSpec {
    pub file: String,
    pub overwrite: bool,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyFileSpec {
    pub raw: bool,
    pub path: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyLine {
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestBlock {
    pub start_line: usize,
    pub end_line: usize,
    pub icon_line: usize,
    pub name: Option<String>,
    pub heading: Option<String>,
    pub heading_line: Option<usize>,
    pub explicit_name: Option<String>,
    pub explicit_name_line: Option<usize>,
    pub protocol: Protocol,
    pub method: String,
    pub url: String,
    pub url_lines: Vec<usize>,
    pub http_version: Option<String>,
    pub headers: Vec<HeaderEntry>,
    /// Unmerged, non-deduplicated header/metadata entries preserving repeated keys
    /// (used for gRPC metadata inheritance from `### Shared` and gRPC blocks).
    pub raw_headers: Vec<HeaderEntry>,
    pub body: String,
    pub body_lines: Vec<BodyLine>,
    pub body_file: Option<BodyFileSpec>,
    pub variables: Vec<VariableEntry>,
    pub metadata: BTreeMap<String, Vec<MetadataEntry>>,
    pub redirect: Option<RedirectSpec>,
    pub is_shared: bool,
    pub is_shared_each: bool,
    pub is_plan: bool,
}

impl RequestBlock {
    fn new(start_line: usize) -> Self {
        Self {
            start_line,
            end_line: start_line,
            icon_line: start_line,
            name: None,
            heading: None,
            heading_line: None,
            explicit_name: None,
            explicit_name_line: None,
            protocol: Protocol::Http,
            method: "GET".to_string(),
            url: String::new(),
            url_lines: Vec::new(),
            http_version: None,
            headers: Vec::new(),
            raw_headers: Vec::new(),
            body: String::new(),
            body_lines: Vec::new(),
            body_file: None,
            variables: Vec::new(),
            metadata: BTreeMap::new(),
            redirect: None,
            is_shared: false,
            is_shared_each: false,
            is_plan: false,
        }
    }

    pub fn is_executable(&self) -> bool {
        !self.is_shared && !self.url.is_empty()
    }

    /// 1-based line number best representing this request in `list` output.
    /// Always falls within `start_line..=end_line`.
    pub fn display_line(&self) -> usize {
        self.heading_line
            .or(self.explicit_name_line)
            .unwrap_or(self.icon_line)
    }

    /// Case-insensitive header lookup (for tests and helpers).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedDocument {
    pub blocks: Vec<RequestBlock>,
    pub doc_variables: Vec<VariableEntry>,
    pub plans: Vec<RequestBlock>,
    pub total_lines: usize,
}

impl ParsedDocument {
    /// Returns the `### Shared` block applied when running requests (the last one wins,
    /// matching `Document.find_shared_block` in Lua).
    pub fn shared_block(&self) -> Option<&RequestBlock> {
        self.blocks.iter().rev().find(|b| b.is_shared)
    }

    pub fn executable_blocks(&self) -> Vec<(usize, &RequestBlock)> {
        self.blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.is_executable())
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    PreRequest,
    Headers,
    Body,
}

/// Split text into lines preserving empty lines and normalizing CRLF/CR to LF.
/// Mirrors `Utils.split_lines` in Lua.
pub fn split_lines(input: &str) -> Vec<String> {
    if input.is_empty() {
        return Vec::new();
    }
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    normalized.split('\n').map(|s| s.to_string()).collect()
}

fn is_http_method(word: &str) -> bool {
    HTTP_METHODS.iter().any(|m| m.eq_ignore_ascii_case(word))
}

fn is_grpc_method(word: &str) -> bool {
    word.eq_ignore_ascii_case("GRPC")
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_header_key_char(b: u8) -> bool {
    is_ident_char(b) || b == b'.'
}

fn parse_metadata_line(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix('#')?.trim_start();
    let rest = rest.strip_prefix('@')?;
    let bytes = rest.as_bytes();
    let mut key_end = 0;
    while key_end < bytes.len() && is_ident_char(bytes[key_end]) {
        key_end += 1;
    }
    if key_end == 0 {
        return None;
    }
    let key = rest[..key_end].to_string();
    let val = rest[key_end..].trim().to_string();
    Some((key, val))
}

fn parse_variable_line(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix('@')?;
    let bytes = rest.as_bytes();
    let mut name_end = 0;
    while name_end < bytes.len() && is_ident_char(bytes[name_end]) {
        name_end += 1;
    }
    if name_end == 0 {
        return None;
    }
    let after_name = rest[name_end..].trim_start();
    let val = after_name.strip_prefix('=')?.trim();
    Some((rest[..name_end].to_string(), val.to_string()))
}

fn parse_header_line(trimmed: &str) -> Option<(String, String)> {
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    let mut has_token = false;
    while i < bytes.len() {
        if is_header_key_char(bytes[i]) {
            has_token = true;
            i += 1;
        } else if bytes[i..].starts_with(b"{{") {
            let rel_end = trimmed[i + 2..].find("}}")?;
            has_token = true;
            i = i + 2 + rel_end + 2;
        } else {
            break;
        }
    }
    if !has_token {
        return None;
    }
    let key = &trimmed[..i];
    let after_key = trimmed[i..].trim_start();
    let val = after_key.strip_prefix(':')?.trim();
    Some((key.to_string(), val.to_string()))
}

/// Parse a metadata line in a gRPC request's headers section, capturing standard keys,
/// dotted keys, template keys, malformed keys, and reserved `:pseudo-header` lines so
/// the validator can report explicit errors instead of silently ignoring them.
fn parse_grpc_metadata_line(trimmed: &str) -> Option<(String, String)> {
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.starts_with('{')
        || trimmed.starts_with('[')
        || trimmed.starts_with('<')
        || trimmed.starts_with(">>")
    {
        return None;
    }
    let colon = if let Some(rest) = trimmed.strip_prefix(':') {
        let rel = rest.find(':')?;
        1 + rel
    } else {
        trimmed.find(':')?
    };
    let key = trimmed[..colon].trim();
    if key.is_empty() {
        return None;
    }
    let val = trimmed[colon + 1..].trim();
    Some((key.to_string(), val.to_string()))
}

fn is_plain_header_prefix(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && is_ident_char(bytes[i]) {
        i += 1;
    }
    if i == 0 {
        return false;
    }
    trimmed[i..].trim_start().starts_with(':')
}

fn starts_with_host_like(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && is_ident_char(bytes[i]) {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b'.' {
        return false;
    }
    i += 1;
    let second_start = i;
    while i < bytes.len() && is_ident_char(bytes[i]) {
        i += 1;
    }
    i > second_start
}

fn is_request_line(trimmed: &str) -> bool {
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.starts_with('@')
    {
        return false;
    }

    if let Some((first_word, rest)) = split_first_word(trimmed)
        && !rest.is_empty()
        && first_word.bytes().all(|b| b.is_ascii_alphabetic())
        && (is_http_method(first_word) || is_grpc_method(first_word))
    {
        return true;
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return true;
    }
    if trimmed.starts_with('/') {
        return true;
    }
    if starts_with_host_like(trimmed) && !is_plain_header_prefix(trimmed) {
        return true;
    }
    false
}

fn split_first_word(s: &str) -> Option<(&str, &str)> {
    let ws_idx = s.find(|c: char| c.is_ascii_whitespace())?;
    let first = &s[..ws_idx];
    let rest = s[ws_idx..].trim_start();
    Some((first, rest))
}

fn split_trailing_http_version(s: &str) -> (String, Option<String>) {
    let trimmed = s.trim();
    if let Some(pos) = trimmed.rfind("HTTP/") {
        let before = &trimmed[..pos];
        let version_part = &trimmed[pos + 5..];
        if !before.is_empty()
            && before.ends_with(|c: char| c.is_ascii_whitespace())
            && !version_part.is_empty()
            && version_part
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.')
        {
            return (
                before.trim().to_string(),
                Some(format!("HTTP/{version_part}")),
            );
        }
    }
    (trimmed.to_string(), None)
}

fn parse_request_line(trimmed: &str) -> (Protocol, String, String, Option<String>) {
    if let Some((first_word, rest)) = split_first_word(trimmed)
        && !rest.is_empty()
        && first_word.bytes().all(|b| b.is_ascii_alphabetic())
    {
        if is_grpc_method(first_word) {
            let (target, ver) = split_trailing_http_version(rest);
            return (Protocol::Grpc, "GRPC".to_string(), target, ver);
        }
        if is_http_method(first_word) {
            let (url, ver) = split_trailing_http_version(rest);
            return (Protocol::Http, first_word.to_ascii_uppercase(), url, ver);
        }
    }
    let (url, ver) = split_trailing_http_version(trimmed);
    (Protocol::Http, "GET".to_string(), url, ver)
}

fn parse_redirect_line(trimmed: &str) -> Option<(String, bool)> {
    if let Some(rest) = trimmed.strip_prefix(">>!") {
        if rest.starts_with(|c: char| c.is_ascii_whitespace()) {
            return Some((rest.trim().to_string(), true));
        }
    } else if let Some(rest) = trimmed.strip_prefix(">>")
        && rest.starts_with(|c: char| c.is_ascii_whitespace())
    {
        return Some((rest.trim().to_string(), false));
    }
    None
}

fn parse_body_file_line(trimmed: &str) -> Option<(bool, String)> {
    let rest = trimmed.strip_prefix('<')?;
    let (raw, after) = if let Some(r) = rest.strip_prefix('@') {
        (true, r)
    } else {
        (false, rest)
    };
    if !after.starts_with(|c: char| c.is_ascii_whitespace()) {
        return None;
    }
    let path = after.trim();
    if path.is_empty() {
        return None;
    }
    Some((raw, path.to_string()))
}

/// Parse an `.http` / `.rest` document into blocks, document variables, and plans.
/// Mirrors `lua/nuntio/parser/document.lua`.
pub fn parse_document(content: &str) -> ParsedDocument {
    let lines = split_lines(content);
    let total_lines = lines.len();
    let mut blocks = Vec::new();
    let mut doc_variables = Vec::new();
    let mut plans = Vec::new();

    let mut current = RequestBlock::new(1);
    let mut section = Section::PreRequest;

    let finish_block = |mut block: RequestBlock,
                        end_line: usize,
                        blocks: &mut Vec<RequestBlock>,
                        plans: &mut Vec<RequestBlock>| {
        if !block.url.is_empty() || block.is_shared {
            block.end_line = end_line;
            block.body = block.body.trim().to_string();
            blocks.push(block);
        } else if block.metadata.contains_key("scenario") || block.metadata.contains_key("load-mix")
        {
            block.end_line = end_line;
            block.is_plan = true;
            plans.push(block);
        }
    };

    for (idx, line) in lines.iter().enumerate() {
        let lnum = idx + 1;
        let trimmed = line.trim();

        // 1. Block separator ###
        if let Some(after_sep) = trimmed.strip_prefix("###") {
            finish_block(current, lnum.saturating_sub(1), &mut blocks, &mut plans);
            current = RequestBlock::new(lnum);
            section = Section::PreRequest;

            let sep_name = after_sep.trim();
            if !sep_name.is_empty() {
                current.heading = Some(sep_name.to_string());
                current.heading_line = Some(lnum);
                current.name = Some(sep_name.to_string());
                if sep_name.eq_ignore_ascii_case("shared") {
                    current.is_shared = true;
                    section = Section::Headers;
                } else if sep_name.eq_ignore_ascii_case("shared each") {
                    current.is_shared = true;
                    current.is_shared_each = true;
                    section = Section::Headers;
                }
            }
            continue;
        }

        // 2. Metadata comments (# @...)
        if let Some((meta_key, meta_val)) = parse_metadata_line(trimmed) {
            if meta_key == "name" && !meta_val.is_empty() {
                current.explicit_name = Some(meta_val.clone());
                current.explicit_name_line = Some(lnum);
                current.name = Some(meta_val);
            } else {
                current
                    .metadata
                    .entry(meta_key)
                    .or_default()
                    .push(MetadataEntry {
                        value: meta_val,
                        line: lnum,
                    });
            }
            continue;
        }

        // Plain comment
        if trimmed.starts_with('#') || trimmed.starts_with("//") {
            continue;
        }

        // 3. Document / Block variable declaration: @var = value
        if let Some((vname, vval)) = parse_variable_line(trimmed) {
            let entry = VariableEntry {
                name: vname,
                value: vval,
                line: lnum,
            };
            current.variables.push(entry.clone());
            doc_variables.push(entry);
            continue;
        }

        // 4. Request line
        if section == Section::PreRequest && is_request_line(trimmed) {
            let (protocol, method, url, ver) = parse_request_line(trimmed);
            current.protocol = protocol;
            current.method = method;
            current.url = url;
            current.url_lines.push(lnum);
            current.http_version = ver;
            current.icon_line = lnum;
            section = Section::Headers;
            continue;
        }

        // 5. Multi-line URL parts or query params before headers (HTTP only)
        if section == Section::Headers
            && current.protocol == Protocol::Http
            && current.headers.is_empty()
            && (trimmed.starts_with('/') || trimmed.starts_with('?') || trimmed.starts_with('&'))
        {
            current.url.push_str(trimmed);
            current.url_lines.push(lnum);
            continue;
        }

        // 6. Headers / gRPC metadata (Key: Value)
        if section == Section::Headers && current.protocol == Protocol::Grpc {
            if let Some((hkey, hval)) = parse_grpc_metadata_line(trimmed) {
                let entry = HeaderEntry {
                    name: hkey,
                    value: hval,
                    line: lnum,
                };
                current.raw_headers.push(entry.clone());
                current.headers.push(entry);
                continue;
            }
        } else if (section == Section::Headers || current.is_shared)
            && let Some((hkey, mut hval)) = parse_header_line(trimmed)
        {
            current.raw_headers.push(HeaderEntry {
                name: hkey.clone(),
                value: hval.clone(),
                line: lnum,
            });
            if hkey.eq_ignore_ascii_case("cookie") {
                if let Some(existing) = current
                    .headers
                    .iter_mut()
                    .find(|h| h.name.eq_ignore_ascii_case("cookie"))
                {
                    if !existing.value.is_empty() {
                        hval = format!("{}; {}", existing.value, hval);
                    }
                    existing.name = hkey;
                    existing.value = hval;
                    existing.line = lnum;
                    continue;
                }
            } else if let Some(existing) = current
                .headers
                .iter_mut()
                .find(|h| h.name.eq_ignore_ascii_case(&hkey))
            {
                existing.name = hkey;
                existing.value = hval;
                existing.line = lnum;
                continue;
            }
            current.headers.push(HeaderEntry {
                name: hkey,
                value: hval,
                line: lnum,
            });
            continue;
        }

        // 7. Blank line after headers transitions to body
        if section == Section::Headers && trimmed.is_empty() {
            section = Section::Body;
            continue;
        }

        // 8. Response redirect: >> file or >>! file
        if let Some((dest, overwrite)) = parse_redirect_line(trimmed) {
            current.redirect = Some(RedirectSpec {
                file: dest,
                overwrite,
                line: lnum,
            });
            continue;
        }

        // 9. Included body file: < ./file.json or <@ ./file.bin
        if (section == Section::Body || section == Section::Headers)
            && let Some((raw, target_file)) = parse_body_file_line(trimmed)
        {
            current.body_file = Some(BodyFileSpec {
                raw,
                path: target_file,
                line: lnum,
            });
            section = Section::Body;
            continue;
        }

        // 10. Body lines
        if section == Section::Body {
            if !current.body.is_empty() {
                current.body.push('\n');
            }
            current.body.push_str(line);
            current.body_lines.push(BodyLine {
                line: lnum,
                text: line.clone(),
            });
        }
    }

    finish_block(current, total_lines, &mut blocks, &mut plans);

    ParsedDocument {
        blocks,
        doc_variables,
        plans,
        total_lines,
    }
}
