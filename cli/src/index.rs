use std::collections::BTreeMap;
use std::path::Path;

use crate::document::{ParsedDocument, RequestBlock};
use crate::error::NuntioError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestCandidate {
    pub name: String,
    pub explicit: bool,
    pub line: usize,
    pub request_index: usize,
    pub block_index: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameResolution {
    Resolved(RequestCandidate),
    Undefined,
    Ambiguous(Vec<RequestCandidate>),
}

#[derive(Debug, Clone, Default)]
pub struct RequestIndex {
    names: BTreeMap<String, Vec<RequestCandidate>>,
    declarations: BTreeMap<String, Vec<RequestCandidate>>,
}

impl RequestIndex {
    /// Build a document-scoped index of request names and heading aliases.
    /// Mirrors `lua/nuntio/parser/request_index.lua`.
    pub fn build(doc: &ParsedDocument) -> Self {
        let mut index = Self::default();
        let mut request_index = 0usize;

        for (block_index, block) in doc.blocks.iter().enumerate() {
            if !block.is_executable() {
                continue;
            }
            request_index += 1;

            if let Some(explicit_name) = &block.explicit_name
                && !explicit_name.is_empty()
            {
                let cand = RequestCandidate {
                    name: explicit_name.clone(),
                    explicit: true,
                    line: block.explicit_name_line.unwrap_or(block.start_line),
                    request_index,
                    block_index,
                };
                index
                    .declarations
                    .entry(explicit_name.clone())
                    .or_default()
                    .push(cand.clone());
                index.add_candidate(explicit_name, cand);
            }

            if let Some(heading) = &block.heading
                && !heading.is_empty()
            {
                let cand = RequestCandidate {
                    name: heading.clone(),
                    explicit: false,
                    line: block.heading_line.unwrap_or(block.start_line),
                    request_index,
                    block_index,
                };
                index.add_candidate(heading, cand);
            } else if block.explicit_name.is_none()
                && let Some(name) = &block.name
                && !name.is_empty()
            {
                let cand = RequestCandidate {
                    name: name.clone(),
                    explicit: false,
                    line: block.start_line,
                    request_index,
                    block_index,
                };
                index.add_candidate(name, cand);
            }
        }

        index
    }

    fn add_candidate(&mut self, name: &str, candidate: RequestCandidate) {
        if name.is_empty() {
            return;
        }
        let list = self.names.entry(name.to_string()).or_default();
        if list.iter().any(|c| c.block_index == candidate.block_index) {
            return;
        }
        list.push(candidate);
    }

    /// Resolve a name without selecting an arbitrary declaration.
    /// Exact, case-sensitive match.
    pub fn resolve(&self, name: &str) -> NameResolution {
        match self.names.get(name) {
            None => NameResolution::Undefined,
            Some(cands) if cands.is_empty() => NameResolution::Undefined,
            Some(cands) if cands.len() == 1 => NameResolution::Resolved(cands[0].clone()),
            Some(cands) => NameResolution::Ambiguous(cands.clone()),
        }
    }

    pub fn duplicates(&self) -> Vec<(&str, &[RequestCandidate])> {
        self.declarations
            .iter()
            .filter(|(_, list)| list.len() > 1)
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestSelector {
    Single,
    Name(String),
    Index(usize),
    Line(usize),
    /// Positional shorthand: `#<n>` selects by 1-based index; an exact name or
    /// heading match wins for all other inputs, falling back to 1-based index
    /// for bare positive integers when no request is literally named that number.
    Positional(String),
}

fn select_by_index<'a>(
    executable: &[(usize, &'a RequestBlock)],
    req_index: usize,
    source_path: &Path,
) -> Result<&'a RequestBlock, NuntioError> {
    if req_index == 0 {
        return Err(NuntioError::Selection {
            path: source_path.to_path_buf(),
            line: None,
            message: "request index must be >= 1 (one-based)".to_string(),
        });
    }
    executable
        .get(req_index - 1)
        .map(|(_, b)| *b)
        .ok_or_else(|| NuntioError::Selection {
            path: source_path.to_path_buf(),
            line: None,
            message: format!(
                "request index {req_index} is out of range (file has {} executable requests; run `nuntio list` to inspect)",
                executable.len()
            ),
        })
}

fn select_by_name<'a>(
    doc: &'a ParsedDocument,
    name: &str,
    source_path: &Path,
) -> Result<&'a RequestBlock, NuntioError> {
    let index = RequestIndex::build(doc);
    match index.resolve(name) {
        NameResolution::Resolved(cand) => Ok(&doc.blocks[cand.block_index]),
        NameResolution::Ambiguous(mut cands) => {
            cands.sort_by_key(|c| c.line);
            let locations = cands
                .iter()
                .map(|c| format!("#{} (line {})", c.request_index, c.line))
                .collect::<Vec<_>>()
                .join(", ");
            Err(NuntioError::Selection {
                path: source_path.to_path_buf(),
                line: None,
                message: format!(
                    "ambiguous request name '{name}'; matching candidates at {locations} (use --index <n> or <file>:<line> to disambiguate)"
                ),
            })
        }
        NameResolution::Undefined => {
            if (name.eq_ignore_ascii_case("shared") || name.eq_ignore_ascii_case("shared each"))
                && doc.shared_block().is_some()
            {
                return Err(NuntioError::Selection {
                    path: source_path.to_path_buf(),
                    line: doc.shared_block().map(|b| b.start_line),
                    message: format!(
                        "'{name}' is a shared defaults block and cannot be executed directly"
                    ),
                });
            }
            Err(NuntioError::Selection {
                path: source_path.to_path_buf(),
                line: None,
                message: format!("request '{name}' not found"),
            })
        }
    }
}

pub fn select_request<'a>(
    doc: &'a ParsedDocument,
    selector: &RequestSelector,
    source_path: &Path,
) -> Result<&'a RequestBlock, NuntioError> {
    let executable = doc.executable_blocks();
    if executable.is_empty() {
        return Err(NuntioError::Selection {
            path: source_path.to_path_buf(),
            line: None,
            message: "no executable requests found in file".to_string(),
        });
    }

    match selector {
        RequestSelector::Single => {
            if executable.len() == 1 {
                Ok(executable[0].1)
            } else {
                Err(NuntioError::Selection {
                    path: source_path.to_path_buf(),
                    line: None,
                    message: format!(
                        "file contains {} executable requests; pass a request name or index (e.g. `nuntio run <file> <name|index>`), or run `nuntio list` to inspect requests",
                        executable.len()
                    ),
                })
            }
        }
        RequestSelector::Name(name) => select_by_name(doc, name, source_path),
        RequestSelector::Index(idx) => select_by_index(&executable, *idx, source_path),
        RequestSelector::Positional(raw) => {
            // Explicit `#<n>` index shorthand
            if let Some(digits) = raw.strip_prefix('#')
                && !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
            {
                let parsed = digits
                    .parse::<usize>()
                    .map_err(|_| NuntioError::Selection {
                        path: source_path.to_path_buf(),
                        line: None,
                        message: format!("invalid request index '{raw}'"),
                    })?;
                return select_by_index(&executable, parsed, source_path);
            }

            // Exact name or heading match always takes precedence over bare numeric index.
            let index = RequestIndex::build(doc);
            if !matches!(index.resolve(raw), NameResolution::Undefined) {
                return select_by_name(doc, raw, source_path);
            }

            // Bare digits (e.g. `nuntio run demo.http 4`) select by 1-based request index.
            if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
                let parsed = raw.parse::<usize>().map_err(|_| NuntioError::Selection {
                    path: source_path.to_path_buf(),
                    line: None,
                    message: format!("invalid request index '{raw}'"),
                })?;
                return select_by_index(&executable, parsed, source_path);
            }

            select_by_name(doc, raw, source_path)
        }
        RequestSelector::Line(line) => {
            let line = *line;
            if line == 0 {
                return Err(NuntioError::Selection {
                    path: source_path.to_path_buf(),
                    line: None,
                    message: "line number must be >= 1".to_string(),
                });
            }
            if line > doc.total_lines {
                return Err(NuntioError::Selection {
                    path: source_path.to_path_buf(),
                    line: Some(line),
                    message: format!(
                        "line {line} is out of range (file has {} lines)",
                        doc.total_lines
                    ),
                });
            }

            if let Some((_, block)) = executable
                .iter()
                .find(|(_, b)| line >= b.start_line && line <= b.end_line)
            {
                return Ok(*block);
            }

            if let Some(shared) = doc
                .blocks
                .iter()
                .find(|b| b.is_shared && line >= b.start_line && line <= b.end_line)
            {
                return Err(NuntioError::Selection {
                    path: source_path.to_path_buf(),
                    line: Some(line),
                    message: format!(
                        "line {line} is inside '### {}' defaults block (lines {}-{}), which is not runnable",
                        shared.heading.as_deref().unwrap_or("Shared"),
                        shared.start_line,
                        shared.end_line
                    ),
                });
            }

            if let Some(plan) = doc
                .plans
                .iter()
                .find(|p| line >= p.start_line && line <= p.end_line)
            {
                return Err(NuntioError::Selection {
                    path: source_path.to_path_buf(),
                    line: Some(line),
                    message: format!(
                        "line {line} is inside a non-executable load plan block (lines {}-{})",
                        plan.start_line, plan.end_line
                    ),
                });
            }

            Err(NuntioError::Selection {
                path: source_path.to_path_buf(),
                line: Some(line),
                message: format!("no executable request found at line {line}"),
            })
        }
    }
}
