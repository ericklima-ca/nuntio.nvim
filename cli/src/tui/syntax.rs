use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::theme::Theme;

const HTTP_METHODS: &[&str] = &[
    "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT", "GRPC",
];

/// Detected body syntax for highlighting both read-only views and the inline Body Editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodySyntax {
    Json,
    XmlHtml,
    GraphQl,
    Multipart,
    FormUrlEncoded,
    Plain,
}

impl BodySyntax {
    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::XmlHtml => "XML/HTML",
            Self::GraphQl => "GraphQL",
            Self::Multipart => "Multipart",
            Self::FormUrlEncoded => "Form",
            Self::Plain => "Text",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Json => Self::XmlHtml,
            Self::XmlHtml => Self::GraphQl,
            Self::GraphQl => Self::Multipart,
            Self::Multipart => Self::FormUrlEncoded,
            Self::FormUrlEncoded => Self::Plain,
            Self::Plain => Self::Json,
        }
    }
}

/// Detect the most appropriate body syntax from an optional `Content-Type` header and body content.
pub fn detect_body_syntax(content_type: Option<&str>, body: &str) -> BodySyntax {
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        if lower.contains("json") {
            return BodySyntax::Json;
        }
        if lower.contains("multipart/form-data") {
            return BodySyntax::Multipart;
        }
        if lower.contains("application/x-www-form-urlencoded") {
            return BodySyntax::FormUrlEncoded;
        }
        if lower.contains("xml") || lower.contains("html") || lower.contains("svg") {
            return BodySyntax::XmlHtml;
        }
        if lower.contains("graphql") {
            return BodySyntax::GraphQl;
        }
    }

    let trimmed = body.trim();
    if trimmed.is_empty() {
        return BodySyntax::Plain;
    }
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return BodySyntax::Json;
    }
    if trimmed.starts_with('<') && !trimmed.starts_with("< ") && !trimmed.starts_with("<@") {
        return BodySyntax::XmlHtml;
    }
    if trimmed.starts_with("query ")
        || trimmed.starts_with("mutation ")
        || trimmed.starts_with("subscription ")
        || trimmed.starts_with("fragment ")
    {
        return BodySyntax::GraphQl;
    }
    if trimmed.starts_with("--") && trimmed.contains("Content-Disposition") {
        return BodySyntax::Multipart;
    }
    BodySyntax::Plain
}

/// Split text into styled spans while highlighting `{{...}}` template interpolations.
pub fn push_template_aware_spans(
    spans: &mut Vec<Span<'static>>,
    text: &str,
    base_style: Style,
    theme: &Theme,
) {
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        if open > 0 {
            spans.push(Span::styled(rest[..open].to_string(), base_style));
        }
        let after_open = &rest[open + 2..];
        if let Some(close) = after_open.find("}}") {
            let token = &rest[open..open + 2 + close + 2];
            let inner = after_open[..close].trim();
            let var_style = if inner.starts_with('$') {
                Style::default()
                    .fg(theme.streaming)
                    .add_modifier(Modifier::BOLD)
            } else if inner.contains(".response.") || inner.contains(".request.") {
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            };
            spans.push(Span::styled(token.to_string(), var_style));
            rest = &after_open[close + 2..];
        } else {
            spans.push(Span::styled(rest[open..].to_string(), base_style));
            return;
        }
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_string(), base_style));
    }
}

/// Highlight a single body line according to `syntax`.
/// The input line is sanitized against terminal escape sequences before tokenizing.
pub fn highlight_body_line(raw_line: &str, syntax: BodySyntax, theme: &Theme) -> Line<'static> {
    let line = sanitize_terminal_inline(raw_line);
    let spans = tokenize_body_line(&line, syntax, theme);
    Line::from(spans)
}

/// Highlight a multi-line body string into styled Ratatui lines.
pub fn highlight_body_lines(body: &str, syntax: BodySyntax, theme: &Theme) -> Vec<Line<'static>> {
    body.lines()
        .map(|l| highlight_body_line(l, syntax, theme))
        .collect()
}

/// Tokenize an already-sanitized single line of body text into styled spans.
pub fn tokenize_body_line(line: &str, syntax: BodySyntax, theme: &Theme) -> Vec<Span<'static>> {
    let trimmed = line.trim_start();
    // Standalone file include directive line inside body (`< ./file` or `<@ ./file`)
    if trimmed.starts_with("<@") || trimmed.starts_with("< ") {
        return tokenize_file_include_line(line, theme);
    }

    match syntax {
        BodySyntax::Json => tokenize_json_line(line, theme),
        BodySyntax::XmlHtml => tokenize_xml_line(line, theme),
        BodySyntax::GraphQl => tokenize_graphql_line(line, theme),
        BodySyntax::Multipart => tokenize_multipart_line(line, theme),
        BodySyntax::FormUrlEncoded => tokenize_form_line(line, theme),
        BodySyntax::Plain => {
            let mut spans = Vec::new();
            push_template_aware_spans(
                &mut spans,
                line,
                Style::default().fg(theme.foreground),
                theme,
            );
            spans
        }
    }
}

fn tokenize_file_include_line(line: &str, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let leading_len = line.len() - line.trim_start().len();
    if leading_len > 0 {
        spans.push(Span::raw(line[..leading_len].to_string()));
    }
    let rest = &line[leading_len..];
    let (sigil, after) = if let Some(a) = rest.strip_prefix("<@") {
        ("<@", a)
    } else if let Some(a) = rest.strip_prefix('<') {
        ("<", a)
    } else {
        ("", rest)
    };
    if !sigil.is_empty() {
        spans.push(Span::styled(
            sigil.to_string(),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }
    push_template_aware_spans(
        &mut spans,
        after,
        Style::default().fg(theme.syntax_string),
        theme,
    );
    spans
}

fn tokenize_json_line(line: &str, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if line[i..].starts_with("{{")
            && let Some(end_rel) = line[i + 2..].find("}}")
        {
            let end = i + 2 + end_rel + 2;
            push_template_aware_spans(
                &mut spans,
                &line[i..end],
                Style::default().fg(theme.accent),
                theme,
            );
            i = end;
            continue;
        }

        let ch = line[i..].chars().next().unwrap();
        if ch == '"' {
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < bytes.len() {
                let c = line[i..].chars().next().unwrap();
                i += c.len_utf8();
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    break;
                }
            }
            let token = &line[start..i];
            let is_key = line[i..].trim_start().starts_with(':');
            let base = if is_key {
                Style::default().fg(theme.syntax_key)
            } else {
                Style::default().fg(theme.syntax_string)
            };
            push_template_aware_spans(&mut spans, token, base, theme);
        } else if ch == '-' || ch.is_ascii_digit() {
            let start = i;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+' | b'e' | b'E') {
                    i += 1;
                } else {
                    break;
                }
            }
            spans.push(Span::styled(
                line[start..i].to_string(),
                Style::default().fg(theme.syntax_number),
            ));
        } else if line[i..].starts_with("true") && is_word_boundary(line, i + 4) {
            spans.push(Span::styled(
                "true".to_string(),
                Style::default().fg(theme.syntax_boolean),
            ));
            i += 4;
        } else if line[i..].starts_with("false") && is_word_boundary(line, i + 5) {
            spans.push(Span::styled(
                "false".to_string(),
                Style::default().fg(theme.syntax_boolean),
            ));
            i += 5;
        } else if line[i..].starts_with("null") && is_word_boundary(line, i + 4) {
            spans.push(Span::styled(
                "null".to_string(),
                Style::default().fg(theme.syntax_null),
            ));
            i += 4;
        } else if matches!(ch, '{' | '}' | '[' | ']' | ':' | ',') {
            let start = i;
            i += 1;
            spans.push(Span::styled(
                line[start..i].to_string(),
                Style::default().fg(theme.muted),
            ));
        } else {
            let start = i;
            i += ch.len_utf8();
            spans.push(Span::styled(
                line[start..i].to_string(),
                Style::default().fg(theme.foreground),
            ));
        }
    }

    spans
}

fn tokenize_xml_line(line: &str, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut i = 0;
    let len = line.len();

    while i < len {
        if line[i..].starts_with("<!--") {
            let end = line[i..].find("-->").map(|rel| i + rel + 3).unwrap_or(len);
            spans.push(Span::styled(
                line[i..end].to_string(),
                Style::default().fg(theme.muted),
            ));
            i = end;
            continue;
        }

        if line.as_bytes()[i] == b'<' {
            // Find matching '>'
            let close = line[i..].find('>').map(|rel| i + rel + 1).unwrap_or(len);
            let tag_str = &line[i..close];
            tokenize_xml_tag(tag_str, &mut spans, theme);
            i = close;
            continue;
        }

        let next_lt = line[i..].find('<').map(|rel| i + rel).unwrap_or(len);
        push_template_aware_spans(
            &mut spans,
            &line[i..next_lt],
            Style::default().fg(theme.foreground),
            theme,
        );
        i = next_lt;
    }

    spans
}

fn tokenize_xml_tag(tag: &str, spans: &mut Vec<Span<'static>>, theme: &Theme) {
    let bytes = tag.as_bytes();

    // Opening `<`, `</`, `<?`, or `<!`
    let open_end = if tag.starts_with("</") || tag.starts_with("<?") || tag.starts_with("<!") {
        2.min(tag.len())
    } else {
        1.min(tag.len())
    };
    spans.push(Span::styled(
        tag[..open_end].to_string(),
        Style::default().fg(theme.muted),
    ));
    let mut i = open_end;

    // Tag name
    let name_start = i;
    while i < bytes.len()
        && !bytes[i].is_ascii_whitespace()
        && bytes[i] != b'>'
        && bytes[i] != b'/'
        && bytes[i] != b'?'
    {
        i += 1;
    }
    if i > name_start {
        spans.push(Span::styled(
            tag[name_start..i].to_string(),
            Style::default()
                .fg(theme.syntax_key)
                .add_modifier(Modifier::BOLD),
        ));
    }

    // Attributes & closing punctuation
    while i < bytes.len() {
        let ch = tag[i..].chars().next().unwrap();
        if ch == '"' || ch == '\'' {
            let quote = ch;
            let start = i;
            i += 1;
            while i < bytes.len() {
                let c = tag[i..].chars().next().unwrap();
                i += c.len_utf8();
                if c == quote {
                    break;
                }
            }
            push_template_aware_spans(
                spans,
                &tag[start..i],
                Style::default().fg(theme.syntax_string),
                theme,
            );
        } else if matches!(ch, '/' | '>' | '?' | '=') {
            let start = i;
            i += 1;
            spans.push(Span::styled(
                tag[start..i].to_string(),
                Style::default().fg(theme.muted),
            ));
        } else if ch.is_ascii_whitespace() {
            let start = i;
            i += ch.len_utf8();
            spans.push(Span::raw(tag[start..i].to_string()));
        } else {
            let start = i;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_whitespace() || matches!(b, b'=' | b'>' | b'/' | b'?' | b'"' | b'\'')
                {
                    break;
                }
                i += 1;
            }
            spans.push(Span::styled(
                tag[start..i].to_string(),
                Style::default().fg(theme.syntax_number),
            ));
        }
    }
}

fn tokenize_graphql_line(line: &str, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        spans.push(Span::styled(
            line.to_string(),
            Style::default().fg(theme.muted),
        ));
        return spans;
    }

    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if line[i..].starts_with("{{")
            && let Some(end_rel) = line[i + 2..].find("}}")
        {
            let end = i + 2 + end_rel + 2;
            push_template_aware_spans(
                &mut spans,
                &line[i..end],
                Style::default().fg(theme.accent),
                theme,
            );
            i = end;
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        if ch == '#' {
            spans.push(Span::styled(
                line[i..].to_string(),
                Style::default().fg(theme.muted),
            ));
            break;
        } else if ch == '"' {
            let start = i;
            i += 1;
            let mut esc = false;
            while i < bytes.len() {
                let c = line[i..].chars().next().unwrap();
                i += c.len_utf8();
                if esc {
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    break;
                }
            }
            push_template_aware_spans(
                &mut spans,
                &line[start..i],
                Style::default().fg(theme.syntax_string),
                theme,
            );
        } else if ch == '$' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_string(),
                Style::default().fg(theme.streaming),
            ));
        } else if ch.is_ascii_digit()
            || (ch == '-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            spans.push(Span::styled(
                line[start..i].to_string(),
                Style::default().fg(theme.syntax_number),
            ));
        } else if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let style = match word {
                "query" | "mutation" | "subscription" | "fragment" | "on" | "true" | "false"
                | "null" => Style::default()
                    .fg(theme.syntax_boolean)
                    .add_modifier(Modifier::BOLD),
                _ if line[i..].trim_start().starts_with(':') => {
                    Style::default().fg(theme.syntax_key)
                }
                _ => Style::default().fg(theme.foreground),
            };
            spans.push(Span::styled(word.to_string(), style));
        } else if matches!(
            ch,
            '{' | '}' | '(' | ')' | '[' | ']' | ':' | ',' | '!' | '@'
        ) {
            let start = i;
            i += 1;
            spans.push(Span::styled(
                line[start..i].to_string(),
                Style::default().fg(theme.muted),
            ));
        } else {
            let start = i;
            i += ch.len_utf8();
            spans.push(Span::raw(line[start..i].to_string()));
        }
    }
    spans
}

fn tokenize_multipart_line(line: &str, theme: &Theme) -> Vec<Span<'static>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return vec![Span::raw(line.to_string())];
    }
    if trimmed.starts_with('#') || trimmed.starts_with("//") {
        return vec![Span::styled(
            line.to_string(),
            Style::default().fg(theme.muted),
        )];
    }
    if trimmed.starts_with("--") {
        let mut spans = Vec::new();
        push_template_aware_spans(
            &mut spans,
            line,
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
            theme,
        );
        return spans;
    }

    // Raw RFC 7578 part headers
    if let Some((k, v)) = trimmed.split_once(':')
        && (k.eq_ignore_ascii_case("content-disposition")
            || k.eq_ignore_ascii_case("content-type")
            || k.eq_ignore_ascii_case("content-transfer-encoding"))
    {
        let mut spans = Vec::new();
        let leading = line.len() - line.trim_start().len();
        if leading > 0 {
            spans.push(Span::raw(line[..leading].to_string()));
        }
        spans.push(Span::styled(
            k.to_string(),
            Style::default().fg(theme.syntax_key),
        ));
        spans.push(Span::styled(
            ":".to_string(),
            Style::default().fg(theme.muted),
        ));
        push_template_aware_spans(
            &mut spans,
            v,
            Style::default().fg(theme.syntax_string),
            theme,
        );
        return spans;
    }

    // Simplified multipart: `field = < ./path; type=mime` or `field = value`
    if let Some(eq_idx) = line.find('=') {
        let name = &line[..eq_idx];
        let val = &line[eq_idx + 1..];
        let mut spans = vec![
            Span::styled(
                name.to_string(),
                Style::default()
                    .fg(theme.syntax_key)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("=".to_string(), Style::default().fg(theme.muted)),
        ];
        let val_trimmed = val.trim_start();
        let ws_len = val.len() - val_trimmed.len();
        if ws_len > 0 {
            spans.push(Span::raw(val[..ws_len].to_string()));
        }
        if val_trimmed.starts_with("<@") || val_trimmed.starts_with('<') {
            let (sigil, after_sigil) = if let Some(rest) = val_trimmed.strip_prefix("<@") {
                ("<@", rest)
            } else {
                ("<", &val_trimmed[1..])
            };
            spans.push(Span::styled(
                sigil.to_string(),
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            ));
            if let Some((path_part, meta_part)) = after_sigil.split_once(';') {
                push_template_aware_spans(
                    &mut spans,
                    path_part,
                    Style::default().fg(theme.syntax_string),
                    theme,
                );
                spans.push(Span::styled(
                    ";".to_string(),
                    Style::default().fg(theme.muted),
                ));
                push_template_aware_spans(
                    &mut spans,
                    meta_part,
                    Style::default().fg(theme.accent),
                    theme,
                );
            } else {
                push_template_aware_spans(
                    &mut spans,
                    after_sigil,
                    Style::default().fg(theme.syntax_string),
                    theme,
                );
            }
        } else {
            push_template_aware_spans(
                &mut spans,
                val_trimmed,
                Style::default().fg(theme.syntax_string),
                theme,
            );
        }
        return spans;
    }

    let mut spans = Vec::new();
    push_template_aware_spans(
        &mut spans,
        line,
        Style::default().fg(theme.foreground),
        theme,
    );
    spans
}

fn tokenize_form_line(line: &str, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (idx, pair) in line.split('&').enumerate() {
        if idx > 0 {
            spans.push(Span::styled(
                "&".to_string(),
                Style::default().fg(theme.muted),
            ));
        }
        if let Some((k, v)) = pair.split_once('=') {
            push_template_aware_spans(&mut spans, k, Style::default().fg(theme.syntax_key), theme);
            spans.push(Span::styled(
                "=".to_string(),
                Style::default().fg(theme.muted),
            ));
            push_template_aware_spans(
                &mut spans,
                v,
                Style::default().fg(theme.syntax_string),
                theme,
            );
        } else {
            push_template_aware_spans(
                &mut spans,
                pair,
                Style::default().fg(theme.syntax_key),
                theme,
            );
        }
    }
    spans
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HttpSection {
    PreRequest,
    Headers,
    Body,
}

/// Syntax-highlight a `.http` / `.rest` request block slice with line numbers.
pub fn highlight_http_source_lines(
    snippet: &[&str],
    start_line_one_based: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut section = HttpSection::PreRequest;
    let mut content_type: Option<String> = None;
    let mut saw_headers = false;
    let mut out = Vec::with_capacity(snippet.len());

    // Pre-scan body text if any so BodySyntax detection works even without Content-Type
    let mut body_preview = String::new();
    {
        let mut scan_sec = HttpSection::PreRequest;
        let mut scan_headers = false;
        for raw in snippet {
            let trimmed = raw.trim();
            if trimmed.starts_with("###") {
                scan_sec = HttpSection::PreRequest;
                scan_headers = false;
                continue;
            }
            if scan_sec == HttpSection::PreRequest && is_http_request_line(trimmed) {
                scan_sec = HttpSection::Headers;
                continue;
            }
            if scan_sec == HttpSection::Headers {
                if trimmed.is_empty() {
                    scan_sec = HttpSection::Body;
                    continue;
                }
                if !scan_headers
                    && (trimmed.starts_with('/')
                        || trimmed.starts_with('?')
                        || trimmed.starts_with('&'))
                {
                    continue;
                }
                if let Some((k, v)) = split_http_header(trimmed) {
                    scan_headers = true;
                    if k.eq_ignore_ascii_case("content-type") {
                        content_type = Some(v.to_string());
                    }
                }
                continue;
            }
            if scan_sec == HttpSection::Body && body_preview.len() < 256 {
                body_preview.push_str(raw);
                body_preview.push('\n');
            }
        }
    }

    let body_syntax = detect_body_syntax(content_type.as_deref(), &body_preview);

    for (offset, raw) in snippet.iter().enumerate() {
        let lnum = start_line_one_based + offset;
        let line = sanitize_terminal_inline(raw);
        let trimmed = line.trim();

        let mut spans = vec![Span::styled(
            format!("{lnum:>4} | "),
            Style::default().fg(theme.muted),
        )];

        // 1. Block separator `###`
        if trimmed.starts_with("###") {
            section = HttpSection::PreRequest;
            saw_headers = false;
            spans.push(Span::styled(
                line,
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ));
            out.push(Line::from(spans));
            continue;
        }

        // 2. Metadata directives `# @...` / `// @...` (valid before body, or comments anywhere before body)
        if section != HttpSection::Body {
            if let Some((prefix, directive, rest)) = parse_directive_parts(&line) {
                spans.push(Span::styled(
                    prefix.to_string(),
                    Style::default().fg(theme.muted),
                ));
                spans.push(Span::styled(
                    directive.to_string(),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                ));
                push_template_aware_spans(
                    &mut spans,
                    rest,
                    Style::default().fg(theme.foreground),
                    theme,
                );
                out.push(Line::from(spans));
                continue;
            }

            if trimmed.starts_with('#') || trimmed.starts_with("//") {
                spans.push(Span::styled(line, Style::default().fg(theme.muted)));
                out.push(Line::from(spans));
                continue;
            }

            // 3. Variable declaration `@var = value`
            if let Some((lead, var_name, eq_part, val_part)) = parse_var_decl_parts(&line) {
                if !lead.is_empty() {
                    spans.push(Span::raw(lead.to_string()));
                }
                spans.push(Span::styled(
                    var_name.to_string(),
                    Style::default()
                        .fg(theme.syntax_key)
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    eq_part.to_string(),
                    Style::default().fg(theme.muted),
                ));
                push_template_aware_spans(
                    &mut spans,
                    val_part,
                    Style::default().fg(theme.syntax_string),
                    theme,
                );
                out.push(Line::from(spans));
                continue;
            }
        }

        // 4. Request line
        if section == HttpSection::PreRequest && is_http_request_line(trimmed) {
            section = HttpSection::Headers;
            tokenize_request_line(&line, &mut spans, theme);
            out.push(Line::from(spans));
            continue;
        }

        // 5. Response redirect `>>` / `>>!`
        if let Some((lead, sigil, dest)) = parse_redirect_parts(&line) {
            if !lead.is_empty() {
                spans.push(Span::raw(lead.to_string()));
            }
            spans.push(Span::styled(
                sigil.to_string(),
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            ));
            push_template_aware_spans(
                &mut spans,
                dest,
                Style::default().fg(theme.syntax_string),
                theme,
            );
            out.push(Line::from(spans));
            continue;
        }

        // 6. Headers section
        if section == HttpSection::Headers {
            if trimmed.is_empty() {
                section = HttpSection::Body;
                out.push(Line::from(spans));
                continue;
            }

            if !saw_headers
                && (trimmed.starts_with('/')
                    || trimmed.starts_with('?')
                    || trimmed.starts_with('&'))
            {
                tokenize_url_with_query(&line, &mut spans, theme);
                out.push(Line::from(spans));
                continue;
            }

            if trimmed.starts_with("<@") || trimmed.starts_with("< ") {
                section = HttpSection::Body;
                spans.extend(tokenize_file_include_line(&line, theme));
                out.push(Line::from(spans));
                continue;
            }

            if let Some(colon) = line.find(':') {
                let name = &line[..colon];
                let after = &line[colon + 1..];
                if !name.trim().is_empty() && !name.contains(' ') {
                    saw_headers = true;
                    spans.push(Span::styled(
                        name.to_string(),
                        Style::default().fg(theme.syntax_key),
                    ));
                    spans.push(Span::styled(
                        ":".to_string(),
                        Style::default().fg(theme.muted),
                    ));
                    push_template_aware_spans(
                        &mut spans,
                        after,
                        Style::default().fg(theme.foreground),
                        theme,
                    );
                    out.push(Line::from(spans));
                    continue;
                }
            }
        }

        // 7. Body section (or fallback line)
        if section == HttpSection::Body {
            spans.extend(tokenize_body_line(&line, body_syntax, theme));
        } else {
            push_template_aware_spans(
                &mut spans,
                &line,
                Style::default().fg(theme.foreground),
                theme,
            );
        }
        out.push(Line::from(spans));
    }

    out
}

fn is_word_boundary(line: &str, idx: usize) -> bool {
    line.as_bytes()
        .get(idx)
        .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_')
}

fn is_http_request_line(trimmed: &str) -> bool {
    let Some(first) = trimmed.split_whitespace().next() else {
        return false;
    };
    HTTP_METHODS.iter().any(|m| m.eq_ignore_ascii_case(first))
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
}

fn split_http_header(trimmed: &str) -> Option<(&str, &str)> {
    let (k, v) = trimmed.split_once(':')?;
    let k = k.trim();
    if k.is_empty() || k.contains(' ') {
        return None;
    }
    Some((k, v.trim()))
}

fn parse_directive_parts(line: &str) -> Option<(&str, &str, &str)> {
    let trimmed = line.trim_start();
    let lead_len = line.len() - trimmed.len();
    let (comment_sigil, after_comment) = if let Some(r) = trimmed.strip_prefix('#') {
        ("#", r)
    } else {
        let r = trimmed.strip_prefix("//")?;
        ("//", r)
    };
    let ws_after = after_comment.len() - after_comment.trim_start().len();
    let body = &after_comment[ws_after..];
    if !body.starts_with('@') {
        return None;
    }
    let dir_end = body
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(body.len());
    let prefix_end = lead_len + comment_sigil.len() + ws_after;
    Some((
        &line[..prefix_end],
        &line[prefix_end..prefix_end + dir_end],
        &line[prefix_end + dir_end..],
    ))
}

fn parse_var_decl_parts(line: &str) -> Option<(&str, &str, &str, &str)> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('@') {
        return None;
    }
    let lead_len = line.len() - trimmed.len();
    let eq_rel = trimmed.find('=')?;
    let name_part = trimmed[..eq_rel].trim_end();
    if name_part.len() <= 1 || name_part.contains(char::is_whitespace) {
        return None;
    }
    let name_end = lead_len + name_part.len();
    let eq_abs = lead_len + eq_rel;
    Some((
        &line[..lead_len],
        &line[lead_len..name_end],
        &line[name_end..eq_abs + 1],
        &line[eq_abs + 1..],
    ))
}

fn parse_redirect_parts(line: &str) -> Option<(&str, &str, &str)> {
    let trimmed = line.trim_start();
    let lead_len = line.len() - trimmed.len();
    if let Some(after) = trimmed.strip_prefix(">>!") {
        Some((&line[..lead_len], ">>!", after))
    } else if let Some(after) = trimmed.strip_prefix(">>") {
        Some((&line[..lead_len], ">>", after))
    } else {
        None
    }
}

fn tokenize_request_line(line: &str, spans: &mut Vec<Span<'static>>, theme: &Theme) {
    let trimmed = line.trim_start();
    let lead_len = line.len() - trimmed.len();
    if lead_len > 0 {
        spans.push(Span::raw(line[..lead_len].to_string()));
    }

    let first_end = trimmed
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(trimmed.len());
    let first = &trimmed[..first_end];
    let rest = if HTTP_METHODS.iter().any(|m| m.eq_ignore_ascii_case(first)) {
        spans.push(Span::styled(
            first.to_string(),
            Style::default()
                .fg(theme.method_color(first))
                .add_modifier(Modifier::BOLD),
        ));
        &trimmed[first_end..]
    } else {
        trimmed
    };

    // Check trailing HTTP version token (`HTTP/1.1`, `HTTP/2`, `HTTP/3`)
    let (url_part, version_part) =
        if let Some(last_ws) = rest.rfind(|c: char| c.is_ascii_whitespace()) {
            let tail = &rest[last_ws + 1..];
            if tail.starts_with("HTTP/") {
                (&rest[..last_ws + 1], Some(tail))
            } else {
                (rest, None)
            }
        } else {
            (rest, None)
        };

    tokenize_url_with_query(url_part, spans, theme);

    if let Some(ver) = version_part {
        spans.push(Span::styled(
            ver.to_string(),
            Style::default()
                .fg(theme.muted)
                .add_modifier(Modifier::BOLD),
        ));
    }
}

fn tokenize_url_with_query(url_part: &str, spans: &mut Vec<Span<'static>>, theme: &Theme) {
    if let Some(q_idx) = url_part.find('?') {
        push_template_aware_spans(
            spans,
            &url_part[..q_idx],
            Style::default()
                .fg(theme.foreground)
                .add_modifier(Modifier::BOLD),
            theme,
        );
        spans.push(Span::styled(
            "?".to_string(),
            Style::default().fg(theme.muted),
        ));
        let query = &url_part[q_idx + 1..];
        spans.extend(tokenize_form_line(query, theme));
    } else if url_part.trim_start().starts_with('&') {
        spans.extend(tokenize_form_line(url_part, theme));
    } else {
        push_template_aware_spans(
            spans,
            url_part,
            Style::default()
                .fg(theme.foreground)
                .add_modifier(Modifier::BOLD),
            theme,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_http_source_with_directives_method_headers_and_json_body() {
        let theme = Theme::default_dark();
        let src = [
            "### 1. Create User",
            "@baseUrl = https://api.example.com",
            "# @assert status == 201",
            "POST {{baseUrl}}/users?role=admin HTTP/1.1",
            "Content-Type: application/json",
            "Authorization: Bearer {{TOKEN}}",
            "",
            "{",
            "  \"id\": \"{{$uuid}}\",",
            "  \"active\": true,",
            "  \"count\": 42",
            "}",
        ];
        let lines = highlight_http_source_lines(&src, 1, &theme);
        assert_eq!(lines.len(), src.len());

        // Method span has method_post color
        let req_line = &lines[3];
        assert!(
            req_line
                .spans
                .iter()
                .any(|s| s.content == "POST" && s.style.fg == Some(theme.method_post))
        );
        // {{baseUrl}} highlighted with accent
        assert!(
            req_line
                .spans
                .iter()
                .any(|s| s.content == "{{baseUrl}}" && s.style.fg == Some(theme.accent))
        );
        // Directive highlighted with warning
        let dir_line = &lines[2];
        assert!(
            dir_line
                .spans
                .iter()
                .any(|s| s.content == "@assert" && s.style.fg == Some(theme.warning))
        );
        // JSON boolean & number highlighted
        assert!(
            lines[9]
                .spans
                .iter()
                .any(|s| s.content == "true" && s.style.fg == Some(theme.syntax_boolean))
        );
        assert!(
            lines[10]
                .spans
                .iter()
                .any(|s| s.content == "42" && s.style.fg == Some(theme.syntax_number))
        );
        // Dynamic {{$uuid}} highlighted with streaming color
        assert!(
            lines[8]
                .spans
                .iter()
                .any(|s| s.content == "{{$uuid}}" && s.style.fg == Some(theme.streaming))
        );
    }

    #[test]
    fn highlights_simplified_multipart_and_sanitizes_escapes() {
        let theme = Theme::default_dark();
        let line = highlight_body_line(
            "file = < ./payload.json; type=application/json\x1b[31m",
            BodySyntax::Multipart,
            &theme,
        );
        let full: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!full.contains('\x1b'));
        assert!(
            line.spans
                .iter()
                .any(|s| s.content == "<" && s.style.fg == Some(theme.warning))
        );
    }
}
