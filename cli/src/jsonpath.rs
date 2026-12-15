use serde_json::Value;

/// Parse a UTF-8 body as either a single JSON value or (for server-streaming NDJSON responses)
/// a sequence of newline-delimited JSON values represented as a `Value::Array`.
pub fn parse_json_or_ndjson(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(single) = serde_json::from_str::<Value>(trimmed) {
        return Some(single);
    }
    let mut items = Vec::new();
    for line in trimmed.lines() {
        let lt = line.trim();
        if lt.is_empty() {
            continue;
        }
        let val = serde_json::from_str::<Value>(lt).ok()?;
        items.push(val);
    }
    if items.len() >= 2 {
        Some(Value::Array(items))
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathToken {
    Key(String),
    Index(usize),
    Wildcard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathParseError {
    Incomplete,
    Invalid,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq)]
pub enum JsonPathOutcome {
    Matched(Value),
    NoMatches,
    Incomplete,
    Invalid,
    Unsupported,
}

impl JsonPathOutcome {
    pub fn into_value(self) -> Option<Value> {
        match self {
            Self::Matched(v) => Some(v),
            _ => None,
        }
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn find_bracket_end(path: &str, start: usize) -> Option<usize> {
    let bytes = path.as_bytes();
    let mut i = start + 1;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'\'' || b == b'"' {
            quote = Some(b);
        } else if b == b']' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Parse a JSONPath expression mirroring `lua/nuntio/parser/jsonpath.lua`.
///
/// Supports `$`, `$.a.b`, `.a.b`, `a.b`, zero-based array indices (`[0]`),
/// wildcards (`[*]`), and quoted bracket keys (`['a.b']`, `["a\"b"]`).
pub fn parse_path(raw: &str) -> Result<Vec<PathToken>, PathParseError> {
    let path = raw.trim();
    if path.is_empty() || path == "$" {
        return Ok(Vec::new());
    }

    let bytes = path.as_bytes();
    let mut pos = 0usize;

    if bytes[0] == b'$' {
        pos = 1;
        if pos < bytes.len() && bytes[pos] == b'.' {
            if pos + 1 < bytes.len() && bytes[pos + 1] == b'.' {
                return Err(PathParseError::Unsupported);
            }
            pos += 1;
            if pos >= bytes.len() {
                return Err(PathParseError::Incomplete);
            }
        } else if pos < bytes.len() && bytes[pos] != b'[' {
            return Err(PathParseError::Invalid);
        }
    } else if bytes[0] == b'.' {
        if bytes.len() > 1 && bytes[1] == b'.' {
            return Err(PathParseError::Unsupported);
        }
        pos = 1;
        if pos >= bytes.len() {
            return Err(PathParseError::Incomplete);
        }
    }

    let mut tokens = Vec::new();
    while pos < bytes.len() {
        match bytes[pos] {
            b'.' => {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'.' {
                    return Err(PathParseError::Unsupported);
                }
                pos += 1;
                if pos >= bytes.len() {
                    return Err(PathParseError::Incomplete);
                }
                let start = pos;
                while pos < bytes.len() && is_ident_char(bytes[pos]) {
                    pos += 1;
                }
                if pos == start {
                    return Err(PathParseError::Invalid);
                }
                tokens.push(PathToken::Key(path[start..pos].to_string()));
            }
            b'[' => {
                if pos + 1 >= bytes.len() {
                    return Err(PathParseError::Incomplete);
                }
                let next_b = bytes[pos + 1];
                if next_b == b'\'' || next_b == b'"' {
                    let quote = next_b;
                    let mut cursor = pos + 2;
                    let mut key = String::new();
                    let mut closed = false;
                    while cursor < bytes.len() {
                        let ch = path[cursor..].chars().next().unwrap();
                        if ch == '\\' {
                            cursor += 1;
                            if cursor >= bytes.len() {
                                return Err(PathParseError::Incomplete);
                            }
                            let esc = path[cursor..].chars().next().unwrap();
                            if esc == (quote as char) || matches!(esc, '\\' | '\'' | '"') {
                                key.push(esc);
                            } else {
                                key.push('\\');
                                key.push(esc);
                            }
                            cursor += esc.len_utf8();
                        } else if ch == (quote as char) {
                            closed = true;
                            cursor += 1;
                            break;
                        } else {
                            key.push(ch);
                            cursor += ch.len_utf8();
                        }
                    }
                    if !closed {
                        return Err(PathParseError::Incomplete);
                    }
                    if cursor >= bytes.len() {
                        return Err(PathParseError::Incomplete);
                    }
                    if bytes[cursor] != b']' {
                        return Err(PathParseError::Invalid);
                    }
                    tokens.push(PathToken::Key(key));
                    pos = cursor + 1;
                } else {
                    let Some(close) = find_bracket_end(path, pos) else {
                        return Err(PathParseError::Incomplete);
                    };
                    let content = &path[pos + 1..close];
                    if content == "*" {
                        tokens.push(PathToken::Wildcard);
                    } else if !content.is_empty() && content.bytes().all(|b| b.is_ascii_digit()) {
                        let idx: usize = content.parse().map_err(|_| PathParseError::Invalid)?;
                        tokens.push(PathToken::Index(idx));
                    } else if content.is_empty() {
                        return Err(PathParseError::Incomplete);
                    } else if content.contains('?') || content.contains(':') {
                        return Err(PathParseError::Unsupported);
                    } else {
                        return Err(PathParseError::Invalid);
                    }
                    pos = close + 1;
                }
            }
            _ => {
                let start = pos;
                while pos < bytes.len() && is_ident_char(bytes[pos]) {
                    pos += 1;
                }
                if pos == start {
                    return Err(PathParseError::Invalid);
                }
                tokens.push(PathToken::Key(path[start..pos].to_string()));
            }
        }
    }

    Ok(tokens)
}

/// Evaluate a JSONPath expression against a decoded `serde_json::Value`.
/// Wildcards project results into an array in source order (or sorted key order for objects).
pub fn evaluate_value(target: &Value, path: &str) -> JsonPathOutcome {
    let tokens = match parse_path(path) {
        Ok(t) => t,
        Err(PathParseError::Incomplete) => return JsonPathOutcome::Incomplete,
        Err(PathParseError::Invalid) => return JsonPathOutcome::Invalid,
        Err(PathParseError::Unsupported) => return JsonPathOutcome::Unsupported,
    };

    let mut values: Vec<&Value> = vec![target];
    let mut projected = false;

    for token in tokens {
        let mut next_values: Vec<&Value> = Vec::new();
        if matches!(token, PathToken::Wildcard) {
            projected = true;
        }
        for val in values {
            match (&token, val) {
                (PathToken::Key(k), Value::Object(map)) => {
                    if let Some(child) = map.get(k) {
                        next_values.push(child);
                    }
                }
                (PathToken::Index(idx), Value::Array(arr)) => {
                    if let Some(child) = arr.get(*idx) {
                        next_values.push(child);
                    }
                }
                (PathToken::Wildcard, Value::Array(arr)) => {
                    for child in arr {
                        next_values.push(child);
                    }
                }
                (PathToken::Wildcard, Value::Object(map)) => {
                    let mut keys: Vec<&String> = map.keys().collect();
                    keys.sort();
                    for k in keys {
                        next_values.push(&map[k]);
                    }
                }
                _ => {}
            }
        }
        if next_values.is_empty() {
            return JsonPathOutcome::NoMatches;
        }
        values = next_values;
    }

    if projected {
        JsonPathOutcome::Matched(Value::Array(values.into_iter().cloned().collect()))
    } else {
        JsonPathOutcome::Matched(values[0].clone())
    }
}

pub fn extract_value(target: &Value, path: &str) -> Option<Value> {
    evaluate_value(target, path).into_value()
}

pub fn extract_from_bytes(bytes: &[u8], path: &str) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    let val: Value = serde_json::from_str(text.trim()).ok()?;
    extract_value(&val, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn evaluates_nested_zero_based_indices_escaped_keys_wildcards_and_nulls() {
        let data = json!({
            "user": { "name": "Alice", "empty": null },
            "items": [
                { "id": 10, "tags": ["a", "b"] },
                { "id": 20, "tags": ["c"] }
            ],
            "special.key": { "x\"y": 99 }
        });

        assert_eq!(extract_value(&data, "$.user.name"), Some(json!("Alice")));
        assert_eq!(extract_value(&data, "user.name"), Some(json!("Alice")));
        assert_eq!(extract_value(&data, "$.user.empty"), Some(Value::Null));
        assert_eq!(extract_value(&data, "$.items[0].id"), Some(json!(10)));
        assert_eq!(extract_value(&data, "$.items[1].tags[0]"), Some(json!("c")));
        assert_eq!(extract_value(&data, "$.items[*].id"), Some(json!([10, 20])));
        assert_eq!(
            extract_value(&data, "$['special.key'][\"x\\\"y\"]"),
            Some(json!(99))
        );
        assert_eq!(
            evaluate_value(&data, "$.missing"),
            JsonPathOutcome::NoMatches
        );
        assert_eq!(evaluate_value(&data, "$..id"), JsonPathOutcome::Unsupported);
        assert_eq!(
            evaluate_value(&data, "$.items[?(@.id > 1)]"),
            JsonPathOutcome::Unsupported
        );
        assert_eq!(
            evaluate_value(&data, "$.items["),
            JsonPathOutcome::Incomplete
        );
    }
}
