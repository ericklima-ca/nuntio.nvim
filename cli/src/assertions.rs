use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::jsonpath::extract_value;
use crate::protocol::{GrpcCode, Protocol, ResponseStatus};
use crate::transport::ResponseHeader;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssertionSubject {
    Status,
    Duration,
    Header(String),
    Body(Option<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssertionOp {
    Eq,
    Ne,
    Gt,
    Lt,
    Ge,
    Le,
    Contains,
    NotContains,
    Matches,
    Exists,
    NotExists,
}

impl AssertionOp {
    fn from_token(tok: &str) -> Option<Self> {
        match tok {
            "==" => Some(Self::Eq),
            "!=" => Some(Self::Ne),
            ">" => Some(Self::Gt),
            "<" => Some(Self::Lt),
            ">=" => Some(Self::Ge),
            "<=" => Some(Self::Le),
            "contains" => Some(Self::Contains),
            "!contains" => Some(Self::NotContains),
            "matches" => Some(Self::Matches),
            "exists" => Some(Self::Exists),
            "!exists" => Some(Self::NotExists),
            _ => None,
        }
    }

    fn is_unary(self) -> bool {
        matches!(self, Self::Exists | Self::NotExists)
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Gt => ">",
            Self::Lt => "<",
            Self::Ge => ">=",
            Self::Le => "<=",
            Self::Contains => "contains",
            Self::NotContains => "!contains",
            Self::Matches => "matches",
            Self::Exists => "exists",
            Self::NotExists => "!exists",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AssertionLiteral {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
}

impl AssertionLiteral {
    fn display(&self) -> String {
        match self {
            Self::Null => "null".to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Number(n) => format_number(*n),
            Self::String(s) => format!("{s:?}"),
        }
    }

    fn as_text(&self) -> String {
        match self {
            Self::Null => "null".to_string(),
            Self::Bool(b) => b.to_string(),
            Self::Number(n) => format_number(*n),
            Self::String(s) => s.clone(),
        }
    }

    fn as_number(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            Self::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedAssertion {
    pub raw: String,
    pub subject: AssertionSubject,
    pub op: AssertionOp,
    pub expected: Option<AssertionLiteral>,
    pub expected_raw: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssertionResult {
    pub expr: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssertionSummary {
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub results: Vec<AssertionResult>,
}

impl AssertionSummary {
    pub fn all_passed(&self) -> bool {
        self.failed == 0
    }
}

/// Snapshot of a completed response passed into assertion evaluation.
pub struct AssertionTarget<'a> {
    pub status: ResponseStatus,
    pub duration_ms: u64,
    pub headers: &'a [ResponseHeader],
    pub trailers: &'a [ResponseHeader],
    pub body: &'a [u8],
}

/// Split next whitespace-delimited token honoring single/double quotes (and `\"` escapes).
fn next_token(s: &str, mut pos: usize) -> Option<(&str, usize)> {
    let bytes = s.as_bytes();
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }
    let start = pos;
    let first = bytes[pos];
    if first == b'"' || first == b'\'' {
        pos += 1;
        let mut escaped = false;
        while pos < bytes.len() {
            let b = bytes[pos];
            if escaped {
                escaped = false;
                pos += 1;
                continue;
            }
            if first == b'"' && b == b'\\' {
                escaped = true;
                pos += 1;
                continue;
            }
            if b == first {
                pos += 1;
                return Some((&s[start..pos], pos));
            }
            pos += 1;
        }
        return Some((&s[start..], bytes.len()));
    }
    while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    Some((&s[start..pos], pos))
}

fn parse_literal(raw: &str) -> AssertionLiteral {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        if let Ok(Value::String(decoded)) = serde_json::from_str::<Value>(trimmed) {
            return AssertionLiteral::String(decoded);
        }
        return AssertionLiteral::String(trimmed[1..trimmed.len() - 1].to_string());
    }
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        return AssertionLiteral::String(trimmed[1..trimmed.len() - 1].to_string());
    }
    if trimmed == "true" {
        return AssertionLiteral::Bool(true);
    }
    if trimmed == "false" {
        return AssertionLiteral::Bool(false);
    }
    if trimmed == "null" {
        return AssertionLiteral::Null;
    }
    if let Ok(n) = trimmed.parse::<f64>()
        && n.is_finite()
    {
        return AssertionLiteral::Number(n);
    }
    AssertionLiteral::String(trimmed.to_string())
}

/// Parse a `# @assert` expression (mirroring `lua/nuntio/assertions.lua`).
pub fn parse_assertion(raw: &str) -> Result<ParsedAssertion, String> {
    let expr = raw.trim();
    if expr.is_empty() {
        return Err("empty assertion".to_string());
    }

    let (subj_tok, mut pos) = next_token(expr, 0).ok_or_else(|| "empty assertion".to_string())?;
    let subj_lower = subj_tok.to_ascii_lowercase();

    let subject = match subj_lower.as_str() {
        "status" => AssertionSubject::Status,
        "duration" => AssertionSubject::Duration,
        "header" => {
            let Some((arg_tok, next_pos)) = next_token(expr, pos) else {
                return Err(
                    "missing header name (e.g. `header Content-Type contains json`)".to_string(),
                );
            };
            if AssertionOp::from_token(arg_tok).is_some() {
                return Err(
                    "missing header name (e.g. `header Content-Type contains json`)".to_string(),
                );
            }
            pos = next_pos;
            AssertionSubject::Header(arg_tok.to_string())
        }
        "body" => {
            if let Some((tok, next_pos)) = next_token(expr, pos)
                && AssertionOp::from_token(tok).is_none()
            {
                pos = next_pos;
                AssertionSubject::Body(Some(tok.to_string()))
            } else {
                AssertionSubject::Body(None)
            }
        }
        other => {
            return Err(format!(
                "unknown subject '{other}' (expected status, header, body or duration)"
            ));
        }
    };

    let Some((op_tok, after_op)) = next_token(expr, pos) else {
        return Err(
            "missing operator (==, !=, >=, <=, >, <, contains, !contains, matches, exists, !exists)"
                .to_string(),
        );
    };
    let op = AssertionOp::from_token(op_tok).ok_or_else(|| {
        format!(
            "unknown operator '{op_tok}' (expected ==, !=, >=, <=, >, <, contains, !contains, matches, exists, !exists)"
        )
    })?;

    let rest = expr[after_op..].trim();
    if op.is_unary() {
        if !rest.is_empty() {
            return Err(format!("operator '{}' takes no value", op.as_str()));
        }
        return Ok(ParsedAssertion {
            raw: expr.to_string(),
            subject,
            op,
            expected: None,
            expected_raw: None,
        });
    }

    if rest.is_empty() {
        return Err(format!("missing expected value after '{}'", op.as_str()));
    }

    let expected = if matches!(
        op,
        AssertionOp::Contains | AssertionOp::NotContains | AssertionOp::Matches
    ) {
        match parse_literal(rest) {
            AssertionLiteral::String(s) => AssertionLiteral::String(s),
            _ => AssertionLiteral::String(rest.to_string()),
        }
    } else {
        parse_literal(rest)
    };

    if op == AssertionOp::Matches {
        let pat = expected.as_text();
        if let Err(err) = Regex::new(&pat) {
            return Err(format!("invalid pattern '{pat}': {err}"));
        }
    }

    Ok(ParsedAssertion {
        raw: expr.to_string(),
        subject,
        op,
        expected: Some(expected),
        expected_raw: Some(rest.to_string()),
    })
}

/// Parse and validate a `# @assert` expression with protocol-aware rules.
/// Preserves HTTP assertion syntax unchanged while validating gRPC status assertions
/// (canonical names on `==`/`!=`, numeric codes only on ordering comparisons).
pub fn parse_assertion_for_protocol(
    raw: &str,
    protocol: Protocol,
) -> Result<ParsedAssertion, String> {
    let parsed = parse_assertion(raw)?;
    if protocol == Protocol::Grpc && parsed.subject == AssertionSubject::Status {
        match parsed.op {
            AssertionOp::Gt | AssertionOp::Lt | AssertionOp::Ge | AssertionOp::Le => {
                match &parsed.expected {
                    Some(AssertionLiteral::Number(n)) if n.fract() == 0.0 && *n >= 0.0 => {}
                    Some(AssertionLiteral::String(s)) => {
                        return Err(format!(
                            "ordering comparison '{}' on gRPC status cannot use symbolic name '{s}'; use a numeric code (0..=16)",
                            parsed.op.as_str()
                        ));
                    }
                    _ => {
                        return Err(format!(
                            "ordering comparison '{}' on gRPC status requires a numeric code (0..=16)",
                            parsed.op.as_str()
                        ));
                    }
                }
            }
            AssertionOp::Eq | AssertionOp::Ne => match &parsed.expected {
                Some(AssertionLiteral::Number(n)) if n.fract() == 0.0 && *n >= 0.0 => {}
                Some(AssertionLiteral::String(s)) => {
                    if GrpcCode::from_name(s).is_none() {
                        return Err(format!(
                            "invalid gRPC status name '{s}' (expected canonical name such as OK or NOT_FOUND, or a numeric code 0..=16)"
                        ));
                    }
                }
                _ => {
                    return Err(
                        "gRPC status assertion requires a canonical status name (e.g. OK) or numeric code (0..=16)"
                            .to_string(),
                    );
                }
            },
            AssertionOp::Exists
            | AssertionOp::NotExists
            | AssertionOp::Contains
            | AssertionOp::NotContains
            | AssertionOp::Matches => {}
        }
    }
    Ok(parsed)
}

#[derive(Debug, Clone)]
enum ActualValue {
    Missing,
    Json(Value),
    Text(String),
    Number(f64),
}

impl ActualValue {
    fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    fn display(&self) -> String {
        match self {
            Self::Missing => "<missing>".to_string(),
            Self::Number(n) => format_number(*n),
            Self::Text(s) => format!("{s:?}"),
            Self::Json(v) => match v {
                Value::Null => "null".to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                Value::String(s) => format!("{s:?}"),
                other => other.to_string(),
            },
        }
    }

    fn as_text(&self) -> Option<String> {
        match self {
            Self::Missing => None,
            Self::Number(n) => Some(format_number(*n)),
            Self::Text(s) => Some(s.clone()),
            Self::Json(v) => Some(match v {
                Value::Null => "null".to_string(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }),
        }
    }

    fn as_number(&self) -> Option<f64> {
        match self {
            Self::Missing => None,
            Self::Number(n) => Some(*n),
            Self::Text(s) => s.trim().parse::<f64>().ok(),
            Self::Json(v) => match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            },
        }
    }
}

fn format_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < (1i64 << 53) as f64 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

fn values_equal(actual: &ActualValue, expected: &AssertionLiteral) -> bool {
    match expected {
        AssertionLiteral::Null => matches!(actual, ActualValue::Json(Value::Null)),
        AssertionLiteral::Bool(eb) => match actual {
            ActualValue::Json(Value::Bool(ab)) => ab == eb,
            _ => false,
        },
        AssertionLiteral::Number(en) => actual.as_number().is_some_and(|an| (an - en).abs() == 0.0),
        AssertionLiteral::String(es) => actual.as_text().is_some_and(|at| &at == es),
    }
}

fn resolve_actual(
    assertion: &ParsedAssertion,
    target: &AssertionTarget<'_>,
    parsed_json: Option<&Value>,
) -> ActualValue {
    match &assertion.subject {
        AssertionSubject::Status => ActualValue::Number(f64::from(target.status.numeric_code())),
        AssertionSubject::Duration => ActualValue::Number(target.duration_ms as f64),
        AssertionSubject::Header(name) => {
            let values: Vec<String> = target
                .headers
                .iter()
                .filter(|h| h.name.eq_ignore_ascii_case(name))
                .map(|h| String::from_utf8_lossy(&h.value).into_owned())
                .collect();
            if values.is_empty() {
                ActualValue::Missing
            } else {
                ActualValue::Text(values.join(", "))
            }
        }
        AssertionSubject::Body(None) => {
            ActualValue::Text(String::from_utf8_lossy(target.body).into_owned())
        }
        AssertionSubject::Body(Some(path)) => match parsed_json {
            Some(json) => match extract_value(json, path) {
                Some(v) => ActualValue::Json(v),
                None => ActualValue::Missing,
            },
            None => ActualValue::Missing,
        },
    }
}

/// Evaluate a parsed assertion against an HTTP response.
pub fn evaluate_one(
    assertion: &ParsedAssertion,
    target: &AssertionTarget<'_>,
    parsed_json: Option<&Value>,
) -> AssertionResult {
    let actual = resolve_actual(assertion, target, parsed_json);
    let expected_disp = assertion.expected.as_ref().map(AssertionLiteral::display);

    if assertion.op == AssertionOp::Exists {
        let ok = !actual.is_missing();
        return AssertionResult {
            expr: assertion.raw.clone(),
            ok,
            actual: Some(actual.display()),
            expected: None,
            message: if ok {
                None
            } else {
                Some("value does not exist".to_string())
            },
        };
    }

    if assertion.op == AssertionOp::NotExists {
        let ok = actual.is_missing();
        return AssertionResult {
            expr: assertion.raw.clone(),
            ok,
            actual: Some(actual.display()),
            expected: None,
            message: if ok {
                None
            } else {
                Some("value exists".to_string())
            },
        };
    }

    if actual.is_missing() {
        return AssertionResult {
            expr: assertion.raw.clone(),
            ok: false,
            actual: Some(actual.display()),
            expected: expected_disp,
            message: Some("value does not exist".to_string()),
        };
    }

    let expected = assertion.expected.as_ref().expect("binary op has expected");

    let (ok, message) = match assertion.op {
        AssertionOp::Eq => (values_equal(&actual, expected), None),
        AssertionOp::Ne => (!values_equal(&actual, expected), None),
        AssertionOp::Gt | AssertionOp::Lt | AssertionOp::Ge | AssertionOp::Le => {
            match (actual.as_number(), expected.as_number()) {
                (Some(x), Some(y)) => {
                    let pass = match assertion.op {
                        AssertionOp::Gt => x > y,
                        AssertionOp::Lt => x < y,
                        AssertionOp::Ge => x >= y,
                        AssertionOp::Le => x <= y,
                        _ => unreachable!(),
                    };
                    (pass, None)
                }
                _ => (false, Some("operands are not numeric".to_string())),
            }
        }
        AssertionOp::Contains | AssertionOp::NotContains => {
            let found = match &actual {
                ActualValue::Json(Value::Array(items)) => {
                    let elem_expected = assertion
                        .expected_raw
                        .as_deref()
                        .map(parse_literal)
                        .unwrap_or_else(|| expected.clone());
                    items
                        .iter()
                        .any(|item| values_equal(&ActualValue::Json(item.clone()), &elem_expected))
                }
                _ => actual
                    .as_text()
                    .is_some_and(|t| t.contains(&expected.as_text())),
            };
            let pass = if assertion.op == AssertionOp::Contains {
                found
            } else {
                !found
            };
            (pass, None)
        }
        AssertionOp::Matches => {
            let pat = expected.as_text();
            match Regex::new(&pat) {
                Ok(re) => {
                    let text = actual.as_text().unwrap_or_default();
                    (re.is_match(&text), None)
                }
                Err(err) => (false, Some(format!("invalid pattern: {err}"))),
            }
        }
        AssertionOp::Exists | AssertionOp::NotExists => unreachable!(),
    };

    AssertionResult {
        expr: assertion.raw.clone(),
        ok,
        actual: Some(actual.display()),
        expected: expected_disp,
        message,
    }
}

/// Evaluate all assertion expressions against a response.
pub fn run_assertions(exprs: &[String], target: &AssertionTarget<'_>) -> AssertionSummary {
    let parsed_json: Option<Value> = std::str::from_utf8(target.body)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(s.trim()).ok());

    let mut summary = AssertionSummary::default();
    for raw in exprs {
        let result = match parse_assertion(raw) {
            Ok(parsed) => evaluate_one(&parsed, target, parsed_json.as_ref()),
            Err(err) => AssertionResult {
                expr: raw.trim().to_string(),
                ok: false,
                actual: None,
                expected: None,
                message: Some(format!("syntax error: {err}")),
            },
        };
        summary.total += 1;
        if result.ok {
            summary.passed += 1;
        } else {
            summary.failed += 1;
        }
        summary.results.push(result);
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_status_header_jsonpath_array_contains_regex_and_duration() {
        let headers = vec![
            ResponseHeader::text("Content-Type", b"application/json; charset=utf-8".to_vec()),
            ResponseHeader::text("X-Custom", b"shopper-42".to_vec()),
        ];
        let body =
            br#"{"id":42,"name":"Alex","active":true,"deleted":null,"tags":["admin","ops"]}"#;
        let target = AssertionTarget {
            status: ResponseStatus::Http(201),
            duration_ms: 120,
            headers: &headers,
            trailers: &[],
            body,
        };

        let exprs = vec![
            "status == 201".into(),
            "status != 500".into(),
            "header Content-Type contains application/json".into(),
            "header X-Custom matches ^shopper-[0-9]+$".into(),
            "header X-Missing !exists".into(),
            "body $.id == 42".into(),
            "body $.name == \"Alex\"".into(),
            "body $.active == true".into(),
            "body $.deleted == null".into(),
            "body $.tags contains admin".into(),
            "body $.tags !contains guest".into(),
            "body $.id exists".into(),
            "duration < 500".into(),
        ];

        let summary = run_assertions(&exprs, &target);
        assert_eq!(summary.total, exprs.len());
        assert_eq!(summary.passed, exprs.len());
        assert_eq!(summary.failed, 0);

        let failing = run_assertions(
            &["status == 200".into(), "body $.missing exists".into()],
            &target,
        );
        assert_eq!(failing.failed, 2);
        assert_eq!(failing.passed, 0);
    }
}
