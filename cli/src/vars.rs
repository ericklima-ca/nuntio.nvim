use std::collections::BTreeMap;

use chrono::{Local, Utc};
use rand::Rng;
use serde_json::Value;
use uuid::Uuid;

use crate::chain::ChainResolveError;

pub const DEFAULT_MAX_DEPTH: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VarIssue {
    UnsupportedRequestReference {
        expression: String,
        request_name: String,
    },
    ChainError {
        expression: String,
        error: ChainResolveError,
    },
    UnsupportedDynamic {
        expression: String,
        reason: String,
    },
    Unresolved {
        name: String,
    },
    NonScalar {
        name: String,
    },
    RecursionLimit {
        expression: String,
    },
}

/// Check if an expression is a request/response chaining reference such as
/// `auth.response.body.$.token` or `login.request.url`.
pub fn parse_request_reference(expr: &str) -> Option<(String, &'static str)> {
    let bytes = expr.as_bytes();
    let mut name_end = 0;
    while name_end < bytes.len()
        && (bytes[name_end].is_ascii_alphanumeric()
            || bytes[name_end] == b'_'
            || bytes[name_end] == b'-')
    {
        name_end += 1;
    }
    if name_end == 0 {
        return None;
    }
    let rest = &expr[name_end..];
    if rest.starts_with(".response.") {
        Some((expr[..name_end].to_string(), "response"))
    } else if rest.starts_with(".request.") {
        Some((expr[..name_end].to_string(), "request"))
    } else {
        None
    }
}

fn eval_dynamic(expr: &str, preview_mode: bool) -> Result<String, VarIssue> {
    let trimmed = expr.trim();
    let mut parts = trimmed.splitn(2, |c: char| c.is_ascii_whitespace());
    let first = parts.next().unwrap_or(trimmed);
    let args = parts.next().map(str::trim).unwrap_or("");

    match first {
        "$uuid" => {
            if !args.is_empty() {
                return Err(VarIssue::UnsupportedDynamic {
                    expression: trimmed.to_string(),
                    reason: "$uuid does not accept arguments".to_string(),
                });
            }
            if preview_mode {
                return Ok("<dynamic: $uuid>".to_string());
            }
            Ok(Uuid::new_v4().to_string())
        }
        "$isoTimestamp" => {
            if !args.is_empty() {
                return Err(VarIssue::UnsupportedDynamic {
                    expression: trimmed.to_string(),
                    reason: "$isoTimestamp does not accept arguments".to_string(),
                });
            }
            if preview_mode {
                return Ok("<dynamic: $isoTimestamp>".to_string());
            }
            Ok(Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string())
        }
        "$date" => {
            if !args.is_empty() {
                return Err(VarIssue::UnsupportedDynamic {
                    expression: trimmed.to_string(),
                    reason: "$date does not accept arguments".to_string(),
                });
            }
            if preview_mode {
                return Ok("<dynamic: $date>".to_string());
            }
            Ok(Local::now().format("%Y-%m-%d").to_string())
        }
        "$timestamp" => {
            if !args.is_empty() && parse_timestamp_offset(args).is_none() {
                return Err(VarIssue::UnsupportedDynamic {
                    expression: trimmed.to_string(),
                    reason: "invalid $timestamp offset (expected e.g. '+10m', '-1d', or '30s')"
                        .to_string(),
                });
            }
            if preview_mode {
                return Ok(format!("<dynamic: {trimmed}>"));
            }
            let now = Utc::now().timestamp();
            if args.is_empty() {
                return Ok(now.to_string());
            }
            let offset_secs = parse_timestamp_offset(args).unwrap();
            Ok(now.saturating_add(offset_secs).to_string())
        }
        "$randomInt" => {
            if args.is_empty() {
                if preview_mode {
                    return Ok("<dynamic: $randomInt>".to_string());
                }
                let mut rng = rand::rng();
                return Ok(rng.random_range(0..=999_999u64).to_string());
            }
            let mut arg_parts = args.split_whitespace();
            let (Some(min_s), Some(max_s), None) =
                (arg_parts.next(), arg_parts.next(), arg_parts.next())
            else {
                return Err(VarIssue::UnsupportedDynamic {
                    expression: trimmed.to_string(),
                    reason: "invalid $randomInt arguments (expected '<min> <max>')".to_string(),
                });
            };
            let (Ok(min_n), Ok(max_n)) = (min_s.parse::<u64>(), max_s.parse::<u64>()) else {
                return Err(VarIssue::UnsupportedDynamic {
                    expression: trimmed.to_string(),
                    reason: "invalid $randomInt bounds (expected non-negative integers)"
                        .to_string(),
                });
            };
            if min_n > max_n {
                return Err(VarIssue::UnsupportedDynamic {
                    expression: trimmed.to_string(),
                    reason: "$randomInt min must be <= max".to_string(),
                });
            }
            if preview_mode {
                return Ok(format!("<dynamic: {trimmed}>"));
            }
            let mut rng = rand::rng();
            Ok(rng.random_range(min_n..=max_n).to_string())
        }
        "$iteration" | "$vu" | "$vuIteration" => Err(VarIssue::UnsupportedDynamic {
            expression: trimmed.to_string(),
            reason: "load-testing dynamic variables are not available in single-request runs"
                .to_string(),
        }),
        _ => Err(VarIssue::UnsupportedDynamic {
            expression: trimmed.to_string(),
            reason: format!("unknown dynamic variable '{first}'"),
        }),
    }
}

fn parse_timestamp_offset(args: &str) -> Option<i64> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    if bytes[i] == b'+' || bytes[i] == b'-' {
        i += 1;
    }
    let num_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == num_start {
        return None;
    }
    let num: i64 = trimmed[..i].parse().ok()?;
    let unit = trimmed[i..].trim().to_ascii_lowercase();
    let multiplier: i64 = match unit.as_str() {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 604_800,
        "y" => 31_536_000,
        _ => return None,
    };
    num.checked_mul(multiplier)
}

fn get_nested_env<'a>(env_vars: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a Value> {
    if let Some(val) = env_vars.get(key) {
        return Some(val);
    }
    let mut segments = key.split('.');
    let first = segments.next()?;
    let mut curr = env_vars.get(first)?;
    for part in segments {
        if part.is_empty() {
            return None;
        }
        curr = curr.as_object()?.get(part)?;
    }
    Some(curr)
}

fn value_to_scalar(name: &str, value: &Value) -> Result<String, VarIssue> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Null => Err(VarIssue::Unresolved {
            name: name.to_string(),
        }),
        Value::Object(_) | Value::Array(_) => Err(VarIssue::NonScalar {
            name: name.to_string(),
        }),
    }
}

type ChainResolverFn<'a> = &'a dyn Fn(&str) -> Result<String, ChainResolveError>;

fn resolve_one(
    raw_expr: &str,
    in_file_vars: &BTreeMap<String, String>,
    env_vars: &BTreeMap<String, Value>,
    chain_resolver: Option<ChainResolverFn<'_>>,
    preview_mode: bool,
) -> Result<String, VarIssue> {
    let expr = raw_expr.trim();
    if expr.is_empty() {
        return Err(VarIssue::Unresolved {
            name: String::new(),
        });
    }

    // 1. Request variable chaining
    if let Some((req_name, _part)) = parse_request_reference(expr) {
        if let Some(resolver) = chain_resolver {
            return match resolver(expr) {
                Ok(val) => Ok(val),
                Err(ChainResolveError::PrerequisiteNotExecuted(name)) if preview_mode => {
                    Ok(format!("<chain: {name} (not yet run)>"))
                }
                Err(err) => Err(VarIssue::ChainError {
                    expression: expr.to_string(),
                    error: err,
                }),
            };
        }
        return Err(VarIssue::UnsupportedRequestReference {
            expression: expr.to_string(),
            request_name: req_name,
        });
    }

    // 2. Dynamic variables ($...)
    if expr.starts_with('$') {
        if expr == "$vu" || expr == "$iteration" {
            if let Some(val) = in_file_vars.get(expr) {
                return Ok(val.clone());
            }
            if let Some(val) = get_nested_env(env_vars, expr) {
                return value_to_scalar(expr, val);
            }
            if preview_mode {
                return Ok(format!("<dynamic: {expr}>"));
            }
            return Ok("1".to_string());
        }
        return eval_dynamic(expr, preview_mode);
    }

    // 3. In-file variables (doc -> shared -> block)
    if let Some(val) = in_file_vars.get(expr) {
        return Ok(val.clone());
    }

    // 4. Environment variables (exact match, then nested dot lookup)
    if let Some(val) = get_nested_env(env_vars, expr) {
        return value_to_scalar(expr, val);
    }

    Err(VarIssue::Unresolved {
        name: expr.to_string(),
    })
}

/// Find the first `{{ ... }}` expression inside `text`, returning its trimmed inner text.
pub fn find_first_placeholder(text: &str) -> Option<&str> {
    let start = text.find("{{")?;
    let after = &text[start + 2..];
    let end = after.find("}}")?;
    Some(after[..end].trim())
}

/// Interpolate all `{{var}}` occurrences recursively up to `max_depth` passes.
pub fn interpolate_strict(
    text: &str,
    in_file_vars: &BTreeMap<String, String>,
    env_vars: &BTreeMap<String, Value>,
    max_depth: usize,
) -> Result<String, VarIssue> {
    interpolate_with_resolver(text, in_file_vars, env_vars, None, false, max_depth)
}

/// Interpolate variables with optional request-chaining resolver and optional non-mutating preview mode.
pub fn interpolate_with_resolver(
    text: &str,
    in_file_vars: &BTreeMap<String, String>,
    env_vars: &BTreeMap<String, Value>,
    chain_resolver: Option<ChainResolverFn<'_>>,
    preview_mode: bool,
    max_depth: usize,
) -> Result<String, VarIssue> {
    if text.is_empty() || !text.contains("{{") {
        return Ok(text.to_string());
    }

    let mut result = text.to_string();
    let mut depth = 0;

    while depth < max_depth {
        let mut next = String::with_capacity(result.len());
        let mut cursor = 0;
        let mut had_replacement = false;

        while let Some(rel_start) = result[cursor..].find("{{") {
            let abs_start = cursor + rel_start;
            let after_open = abs_start + 2;
            let Some(rel_end) = result[after_open..].find("}}") else {
                break;
            };
            let abs_end = after_open + rel_end;

            next.push_str(&result[cursor..abs_start]);
            let inner = &result[after_open..abs_end];
            let resolved =
                resolve_one(inner, in_file_vars, env_vars, chain_resolver, preview_mode)?;
            next.push_str(&resolved);
            had_replacement = true;
            cursor = abs_end + 2;
        }

        next.push_str(&result[cursor..]);
        result = next;

        if !had_replacement || !result.contains("{{") {
            break;
        }
        depth += 1;
    }

    if let Some(remaining) = find_first_placeholder(&result) {
        match resolve_one(
            remaining,
            in_file_vars,
            env_vars,
            chain_resolver,
            preview_mode,
        ) {
            Ok(_) => {
                return Err(VarIssue::RecursionLimit {
                    expression: remaining.to_string(),
                });
            }
            Err(issue) => return Err(issue),
        }
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_nested_and_recursive_vars() {
        let mut in_file = BTreeMap::new();
        in_file.insert("base".into(), "http://{{host}}:{{port}}".into());
        in_file.insert("endpoint".into(), "{{base}}/v1/{{db.user}}".into());

        let mut env = BTreeMap::new();
        env.insert("host".into(), Value::String("localhost".into()));
        env.insert("port".into(), serde_json::json!(8080));
        env.insert("db".into(), serde_json::json!({ "user": "postgres" }));

        let res = interpolate_strict("{{endpoint}}", &in_file, &env, DEFAULT_MAX_DEPTH).unwrap();
        assert_eq!(res, "http://localhost:8080/v1/postgres");
    }

    #[test]
    fn interpolates_dynamic_variables_and_preview_placeholders() {
        let in_file = BTreeMap::new();
        let env = BTreeMap::new();
        let res = interpolate_strict(
            "{{$uuid}}|{{$timestamp}}|{{$timestamp +10m}}|{{$isoTimestamp}}|{{$date}}|{{$randomInt 10 20}}",
            &in_file,
            &env,
            DEFAULT_MAX_DEPTH,
        )
        .unwrap();
        let parts: Vec<&str> = res.split('|').collect();
        assert_eq!(parts.len(), 6);
        assert_eq!(parts[0].len(), 36);
        assert!(parts[1].parse::<i64>().is_ok());
        assert!(parts[2].parse::<i64>().unwrap() >= parts[1].parse::<i64>().unwrap() + 590);
        assert!(parts[3].ends_with('Z'));
        assert_eq!(parts[4].len(), 10);
        let r: u64 = parts[5].parse().unwrap();
        assert!((10..=20).contains(&r));

        // Preview mode must never generate random/time-varying values
        let p1 = interpolate_with_resolver(
            "{{$uuid}}|{{$randomInt 1 10}}",
            &in_file,
            &env,
            None,
            true,
            DEFAULT_MAX_DEPTH,
        )
        .unwrap();
        let p2 = interpolate_with_resolver(
            "{{$uuid}}|{{$randomInt 1 10}}",
            &in_file,
            &env,
            None,
            true,
            DEFAULT_MAX_DEPTH,
        )
        .unwrap();
        assert_eq!(p1, "<dynamic: $uuid>|<dynamic: $randomInt 1 10>");
        assert_eq!(p1, p2);
    }

    #[test]
    fn rejects_unresolved_and_chaining_and_cycles() {
        let env = BTreeMap::new();
        let empty = BTreeMap::new();
        assert!(matches!(
            interpolate_strict("{{missing}}", &empty, &env, DEFAULT_MAX_DEPTH),
            Err(VarIssue::Unresolved { name }) if name == "missing"
        ));
        assert!(matches!(
            interpolate_strict(
                "{{auth.response.body.$.token}}",
                &empty,
                &env,
                DEFAULT_MAX_DEPTH
            ),
            Err(VarIssue::UnsupportedRequestReference { request_name, .. }) if request_name == "auth"
        ));

        let mut cycle = BTreeMap::new();
        cycle.insert("a".into(), "{{b}}".into());
        cycle.insert("b".into(), "{{a}}".into());
        assert!(matches!(
            interpolate_strict("{{a}}", &cycle, &env, DEFAULT_MAX_DEPTH),
            Err(VarIssue::RecursionLimit { .. })
        ));
    }
}
