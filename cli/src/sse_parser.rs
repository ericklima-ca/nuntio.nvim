use chrono::{DateTime, Utc};

/// A single parsed Server-Sent Event dispatched on a blank-line boundary (or marked
/// incomplete if the stream ended mid-event).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub sequence: u64,
    pub received_at: DateTime<Utc>,
    pub elapsed_ms: u64,
    pub event_type: String,
    pub id: Option<String>,
    pub retry_ms: Option<u64>,
    pub data: String,
    pub comments: Vec<String>,
    pub incomplete: bool,
}

/// Incremental WHATWG-compliant SSE stream parser operating over arbitrary transport chunks.
///
/// Correctly handles:
/// - Fragmented UTF-8 sequences split across chunks
/// - Fragmented lines split across chunks
/// - CRLF (`\r\n`), LF (`\n`), and CR (`\r`) line endings
/// - Multiline `data:` fields joined with `\n`
/// - `event:`, `id:` (rejecting NUL), `retry:` (ASCII digits), and `:` comment lines
/// - Blank-line event boundaries and incomplete trailing events on stream end
#[derive(Debug, Default)]
pub struct SseParser {
    utf8_pending: Vec<u8>,
    line_buf: String,
    pending_cr: bool,
    saw_bom: bool,
    started: bool,

    // Current in-progress event fields
    event_type: Option<String>,
    data_lines: Vec<String>,
    comments: Vec<String>,
    has_data: bool,
    has_fields: bool,
    last_event_id: Option<String>,
    event_id_set_in_block: bool,
    retry_ms: Option<u64>,
    sequence: u64,
}

impl SseParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_event_id(&self) -> Option<&str> {
        self.last_event_id.as_deref()
    }

    /// Feed a raw transport chunk and return any complete SSE events dispatched by it.
    pub fn push_chunk(&mut self, chunk: &[u8], elapsed_ms: u64) -> Vec<SseEvent> {
        if chunk.is_empty() {
            return Vec::new();
        }

        let mut combined = Vec::with_capacity(self.utf8_pending.len() + chunk.len());
        combined.extend_from_slice(&self.utf8_pending);
        combined.extend_from_slice(chunk);
        self.utf8_pending.clear();

        let decoded = self.decode_utf8_streaming(&combined);
        let mut slice = decoded.as_str();

        // Strip optional UTF-8 BOM at very beginning of stream
        if !self.started {
            self.started = true;
            if let Some(stripped) = slice.strip_prefix('\u{FEFF}') {
                self.saw_bom = true;
                slice = stripped;
            }
        }

        let mut events = Vec::new();
        for ch in slice.chars() {
            if self.pending_cr {
                self.pending_cr = false;
                if ch == '\n' {
                    // Already dispatched the CR line ending; ignore the trailing LF of CRLF
                    continue;
                }
            }

            match ch {
                '\r' => {
                    self.pending_cr = true;
                    let line = std::mem::take(&mut self.line_buf);
                    if let Some(ev) = self.process_line(&line, elapsed_ms) {
                        events.push(ev);
                    }
                }
                '\n' => {
                    let line = std::mem::take(&mut self.line_buf);
                    if let Some(ev) = self.process_line(&line, elapsed_ms) {
                        events.push(ev);
                    }
                }
                _ => {
                    self.line_buf.push(ch);
                }
            }
        }

        events
    }

    /// Flush any incomplete final event when the stream ends or is cancelled.
    /// Incomplete events are explicitly tagged `incomplete = true` so the UI can distinguish them.
    pub fn finish(&mut self, elapsed_ms: u64) -> Option<SseEvent> {
        if !self.utf8_pending.is_empty() {
            let leftover = String::from_utf8_lossy(&self.utf8_pending).into_owned();
            self.utf8_pending.clear();
            self.line_buf.push_str(&leftover);
        }
        if !self.line_buf.is_empty() {
            let line = std::mem::take(&mut self.line_buf);
            // Process trailing unterminated line as a field without dispatching as complete
            self.parse_field_line(&line);
        }
        if self.has_data || self.has_fields || !self.comments.is_empty() {
            Some(self.dispatch_event(elapsed_ms, true))
        } else {
            None
        }
    }

    fn decode_utf8_streaming(&mut self, bytes: &[u8]) -> String {
        let mut out = String::new();
        let mut rest = bytes;
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(valid) => {
                    out.push_str(valid);
                    break;
                }
                Err(err) => {
                    let valid_len = err.valid_up_to();
                    if valid_len > 0 {
                        // SAFETY: validated by `from_utf8`
                        out.push_str(&String::from_utf8_lossy(&rest[..valid_len]));
                    }
                    match err.error_len() {
                        Some(invalid_len) => {
                            out.push('\u{FFFD}');
                            rest = &rest[valid_len + invalid_len..];
                        }
                        None => {
                            // Incomplete multi-byte UTF-8 character at end of chunk: buffer until next chunk
                            self.utf8_pending.extend_from_slice(&rest[valid_len..]);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    fn process_line(&mut self, line: &str, elapsed_ms: u64) -> Option<SseEvent> {
        if line.is_empty() {
            if self.has_data || !self.comments.is_empty() || self.retry_ms.is_some() {
                return Some(self.dispatch_event(elapsed_ms, false));
            }
            // Blank line with no data resets partial non-data fields per spec
            self.reset_block();
            return None;
        }
        self.parse_field_line(line);
        None
    }

    fn parse_field_line(&mut self, line: &str) {
        if let Some(comment) = line.strip_prefix(':') {
            let comment = comment.strip_prefix(' ').unwrap_or(comment);
            self.comments.push(comment.to_string());
            return;
        }

        let (field, raw_val) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };

        self.has_fields = true;
        match field {
            "event" => {
                self.event_type = Some(raw_val.to_string());
            }
            "data" => {
                self.has_data = true;
                self.data_lines.push(raw_val.to_string());
            }
            "id" => {
                if !raw_val.contains('\0') {
                    self.last_event_id = Some(raw_val.to_string());
                    self.event_id_set_in_block = true;
                }
            }
            "retry" => {
                if !raw_val.is_empty()
                    && raw_val.bytes().all(|b| b.is_ascii_digit())
                    && let Ok(ms) = raw_val.parse::<u64>()
                {
                    self.retry_ms = Some(ms);
                }
            }
            _ => {}
        }
    }

    fn dispatch_event(&mut self, elapsed_ms: u64, incomplete: bool) -> SseEvent {
        self.sequence += 1;
        let event_type = self
            .event_type
            .take()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if !self.has_data && !self.comments.is_empty() {
                    "comment".to_string()
                } else {
                    "message".to_string()
                }
            });
        let data = self.data_lines.join("\n");
        let comments = std::mem::take(&mut self.comments);
        let id = if self.event_id_set_in_block || self.has_data {
            self.last_event_id.clone()
        } else {
            None
        };
        let retry_ms = self.retry_ms.take();

        self.reset_block();

        SseEvent {
            sequence: self.sequence,
            received_at: Utc::now(),
            elapsed_ms,
            event_type,
            id,
            retry_ms,
            data,
            comments,
            incomplete,
        }
    }

    fn reset_block(&mut self) {
        self.event_type = None;
        self.data_lines.clear();
        self.comments.clear();
        self.has_data = false;
        self.has_fields = false;
        self.event_id_set_in_block = false;
        self.retry_ms = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fragmented_utf8_crlf_multiline_data_comments_and_incomplete_tail() {
        let mut parser = SseParser::new();

        // Split a multi-byte emoji ("🚀" = F0 9F 9A 80) and CRLF across chunks!
        let part1 = b"\xEF\xBB\xBF: heartbeat\r\n\r\nevent: order.created\r\nid: 1042\r\nretry: 3000\r\ndata: {\"msg\":\"hi \xF0\x9F";
        let part2 = b"\x9A\x80\"}\r\ndata: line2\r\n\r\nevent: partial\ndata: unfinished";

        let ev1 = parser.push_chunk(part1, 100);
        assert_eq!(ev1.len(), 1);
        assert_eq!(ev1[0].event_type, "comment");
        assert_eq!(ev1[0].comments, vec!["heartbeat"]);

        let ev2 = parser.push_chunk(part2, 250);
        assert_eq!(ev2.len(), 1);
        assert_eq!(ev2[0].event_type, "order.created");
        assert_eq!(ev2[0].id.as_deref(), Some("1042"));
        assert_eq!(ev2[0].retry_ms, Some(3000));
        assert_eq!(ev2[0].data, "{\"msg\":\"hi 🚀\"}\nline2");
        assert!(!ev2[0].incomplete);

        // Stream terminates mid-event -> surfaced as incomplete
        let tail = parser.finish(400).unwrap();
        assert_eq!(tail.event_type, "partial");
        assert_eq!(tail.data, "unfinished");
        assert!(tail.incomplete);
    }
}
