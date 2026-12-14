use std::collections::BTreeMap;

use crate::app::sanitize::sanitize_terminal_text;
use crate::protocol::{GrpcCode, Protocol, ResponseStatus};
use crate::redact::redact_metadata_value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLineKind {
    Header,
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct ResponseDiffSnapshot {
    pub label: String,
    pub protocol: Protocol,
    pub status: Option<u16>,
    pub grpc_status: Option<u16>,
    pub total_ms: Option<u64>,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl ResponseDiffSnapshot {
    fn status_display(&self) -> String {
        match self.protocol {
            Protocol::Grpc => self
                .grpc_status
                .map(|c| {
                    ResponseStatus::Grpc(GrpcCode::from_u16(c).unwrap_or(GrpcCode::Unknown))
                        .display_name()
                })
                .unwrap_or_else(|| "-".into()),
            Protocol::Http => self
                .status
                .map(|s| s.to_string())
                .unwrap_or_else(|| "-".into()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResponseDiff {
    pub left_label: String,
    pub right_label: String,
    pub lines: Vec<DiffLine>,
    pub added_count: usize,
    pub removed_count: usize,
}

/// Compare two response snapshots (metadata, sanitized headers, and bounded pretty body diff).
pub fn compute_response_diff(
    left: &ResponseDiffSnapshot,
    right: &ResponseDiffSnapshot,
) -> ResponseDiff {
    let mut lines = Vec::new();
    let mut added_count = 0usize;
    let mut removed_count = 0usize;

    lines.push(DiffLine {
        kind: DiffLineKind::Header,
        text: format!("--- {} (base)", sanitize_terminal_text(&left.label)),
    });
    lines.push(DiffLine {
        kind: DiffLineKind::Header,
        text: format!("+++ {} (current)", sanitize_terminal_text(&right.label)),
    });

    // Status comparison (protocol-aware for HTTP and gRPC)
    let left_status = left.status_display();
    let right_status = right.status_display();
    if left_status != right_status {
        lines.push(DiffLine {
            kind: DiffLineKind::Removed,
            text: format!("- Status: {left_status}"),
        });
        lines.push(DiffLine {
            kind: DiffLineKind::Added,
            text: format!("+ Status: {right_status}"),
        });
        removed_count += 1;
        added_count += 1;
    } else {
        lines.push(DiffLine {
            kind: DiffLineKind::Context,
            text: format!("  Status: {right_status} (unchanged)"),
        });
    }

    // Timing summary
    lines.push(DiffLine {
        kind: DiffLineKind::Context,
        text: format!(
            "  Timing: base={}ms -> current={}ms",
            left.total_ms
                .map(|m| m.to_string())
                .unwrap_or_else(|| "-".into()),
            right
                .total_ms
                .map(|m| m.to_string())
                .unwrap_or_else(|| "-".into()),
        ),
    });

    // Sanitized header / metadata comparison
    let is_grpc = left.protocol == Protocol::Grpc || right.protocol == Protocol::Grpc;
    lines.push(DiffLine {
        kind: DiffLineKind::Header,
        text: if is_grpc {
            "== Metadata & Trailers (sanitized) ==".to_string()
        } else {
            "== Headers (sanitized) ==".to_string()
        },
    });
    let mut left_hdrs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (k, v) in &left.headers {
        left_hdrs
            .entry(k.to_ascii_lowercase())
            .or_default()
            .push(sanitize_terminal_text(&redact_metadata_value(k, v, None)));
    }
    let mut right_hdrs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (k, v) in &right.headers {
        right_hdrs
            .entry(k.to_ascii_lowercase())
            .or_default()
            .push(sanitize_terminal_text(&redact_metadata_value(k, v, None)));
    }

    let mut all_keys: Vec<String> = left_hdrs.keys().chain(right_hdrs.keys()).cloned().collect();
    all_keys.sort();
    all_keys.dedup();

    let mut header_diffs = 0usize;
    for k in all_keys {
        let lv = left_hdrs.get(&k);
        let rv = right_hdrs.get(&k);
        if lv != rv {
            header_diffs += 1;
            if let Some(vals) = lv {
                for v in vals {
                    lines.push(DiffLine {
                        kind: DiffLineKind::Removed,
                        text: format!("- {k}: {v}"),
                    });
                    removed_count += 1;
                }
            }
            if let Some(vals) = rv {
                for v in vals {
                    lines.push(DiffLine {
                        kind: DiffLineKind::Added,
                        text: format!("+ {k}: {v}"),
                    });
                    added_count += 1;
                }
            }
        }
    }
    if header_diffs == 0 {
        lines.push(DiffLine {
            kind: DiffLineKind::Context,
            text: "  (headers identical or unavailable)".to_string(),
        });
    }

    // Body comparison
    lines.push(DiffLine {
        kind: DiffLineKind::Header,
        text: "== Body ==".to_string(),
    });
    match (&left.body, &right.body) {
        (Some(lb), Some(rb)) => {
            let l_lines = format_body_lines_for_diff(lb);
            let r_lines = format_body_lines_for_diff(rb);
            if l_lines == r_lines {
                lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    text: "  (bodies identical)".to_string(),
                });
            } else {
                // Bounded LCS diff (up to 600 lines each to keep rendering instant)
                let max_lines = 600;
                let l_slice = &l_lines[..l_lines.len().min(max_lines)];
                let r_slice = &r_lines[..r_lines.len().min(max_lines)];
                let body_diff = lcs_line_diff(l_slice, r_slice);
                for dl in body_diff {
                    match dl.kind {
                        DiffLineKind::Added => added_count += 1,
                        DiffLineKind::Removed => removed_count += 1,
                        _ => {}
                    }
                    lines.push(dl);
                }
                if l_lines.len() > max_lines || r_lines.len() > max_lines {
                    lines.push(DiffLine {
                        kind: DiffLineKind::Header,
                        text: format!("  [diff truncated to first {max_lines} lines per side]"),
                    });
                }
            }
        }
        (None, _) => {
            lines.push(DiffLine {
                kind: DiffLineKind::Context,
                text: "  Base historical response payload was not retained.".to_string(),
            });
        }
        (_, None) => {
            lines.push(DiffLine {
                kind: DiffLineKind::Context,
                text: "  Current response payload is unavailable.".to_string(),
            });
        }
    }

    ResponseDiff {
        left_label: left.label.clone(),
        right_label: right.label.clone(),
        lines,
        added_count,
        removed_count,
    }
}

fn format_body_lines_for_diff(bytes: &[u8]) -> Vec<String> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(text.trim())
            && let Ok(pretty) = serde_json::to_string_pretty(&val)
        {
            return sanitize_terminal_text(&pretty)
                .lines()
                .map(str::to_string)
                .collect();
        }
        return sanitize_terminal_text(text)
            .lines()
            .map(str::to_string)
            .collect();
    }
    vec![format!("<binary payload: {} bytes>", bytes.len())]
}

fn lcs_line_diff(a: &[String], b: &[String]) -> Vec<DiffLine> {
    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0u32; m + 1]; n + 1];

    for i in (0..n).rev() {
        for j in (0..m).rev() {
            if a[i] == b[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut out = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            out.push(DiffLine {
                kind: DiffLineKind::Context,
                text: format!("  {}", a[i]),
            });
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(DiffLine {
                kind: DiffLineKind::Removed,
                text: format!("- {}", a[i]),
            });
            i += 1;
        } else {
            out.push(DiffLine {
                kind: DiffLineKind::Added,
                text: format!("+ {}", b[j]),
            });
            j += 1;
        }
    }
    while i < n {
        out.push(DiffLine {
            kind: DiffLineKind::Removed,
            text: format!("- {}", a[i]),
        });
        i += 1;
    }
    while j < m {
        out.push(DiffLine {
            kind: DiffLineKind::Added,
            text: format!("+ {}", b[j]),
        });
        j += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_status_redacted_headers_and_json_body() {
        let base = ResponseDiffSnapshot {
            label: "exec-1".into(),
            protocol: Protocol::Http,
            status: Some(200),
            grpc_status: None,
            total_ms: Some(50),
            headers: vec![
                ("Authorization".into(), "Bearer secret-1".into()),
                ("X-Version".into(), "1".into()),
            ],
            body: Some(br#"{"count":1,"name":"old"}"#.to_vec()),
        };
        let curr = ResponseDiffSnapshot {
            label: "exec-2".into(),
            protocol: Protocol::Http,
            status: Some(201),
            grpc_status: None,
            total_ms: Some(40),
            headers: vec![
                ("Authorization".into(), "Bearer secret-2".into()),
                ("X-Version".into(), "2".into()),
            ],
            body: Some(br#"{"count":2,"name":"old"}"#.to_vec()),
        };

        let diff = compute_response_diff(&base, &curr);
        assert!(diff.added_count > 0);
        assert!(diff.removed_count > 0);
        let all: String = diff
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!all.contains("secret-1"));
        assert!(!all.contains("secret-2"));
        assert!(all.contains("- x-version: 1"));
        assert!(all.contains("+ x-version: 2"));
        assert!(all.contains("\"count\": 1"));
        assert!(all.contains("\"count\": 2"));
    }

    #[test]
    fn diffs_grpc_status_and_redacted_metadata_without_http_status_confusion() {
        let base = ResponseDiffSnapshot {
            label: "grpc-1".into(),
            protocol: Protocol::Grpc,
            status: Some(200),
            grpc_status: Some(0),
            total_ms: Some(12),
            headers: vec![
                ("authorization".into(), "Bearer secret-grpc-token".into()),
                ("x-trailer".into(), "alpha".into()),
            ],
            body: Some(br#"{"message":"Hello"}"#.to_vec()),
        };
        let curr = ResponseDiffSnapshot {
            label: "grpc-2".into(),
            protocol: Protocol::Grpc,
            status: Some(200),
            grpc_status: Some(5),
            total_ms: Some(15),
            headers: vec![
                ("authorization".into(), "Bearer secret-grpc-token-2".into()),
                ("x-trailer".into(), "beta".into()),
            ],
            body: Some(Vec::new()),
        };

        let diff = compute_response_diff(&base, &curr);
        let all: String = diff
            .lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("- Status: gRPC OK (0)"), "{all}");
        assert!(all.contains("+ Status: gRPC NOT_FOUND (5)"), "{all}");
        assert!(all.contains("Metadata & Trailers"), "{all}");
        assert!(!all.contains("secret-grpc-token"), "{all}");
        assert!(all.contains("- x-trailer: alpha"), "{all}");
        assert!(all.contains("+ x-trailer: beta"), "{all}");
    }
}
