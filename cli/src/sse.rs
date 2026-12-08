use crate::resolver::ResolvedHeader;
use crate::transport::ResponseHeader;

const EVENT_STREAM_MEDIA_TYPE: &str = "text/event-stream";

/// Extract the media type essence before any `;` parameters or whitespace.
fn media_type_essence(value: &str) -> &str {
    let trimmed = value.trim_start();
    let end = trimmed
        .find(|c: char| c == ';' || c.is_ascii_whitespace())
        .unwrap_or(trimmed.len());
    &trimmed[..end]
}

fn quality_is_zero(range: &str) -> bool {
    for param in range.split(';').skip(1) {
        if let Some((k, v)) = param.split_once('=')
            && k.trim().eq_ignore_ascii_case("q")
            && let Ok(q) = v.trim().parse::<f64>()
        {
            return q == 0.0;
        }
    }
    false
}

/// Whether request headers accept `text/event-stream` (case-insensitive, non-zero q-value).
/// Mirrors `lua/nuntio/transport/event_stream.lua`.
pub fn request_accepts_event_stream(headers: &[ResolvedHeader]) -> bool {
    for header in headers {
        if header.name.eq_ignore_ascii_case("accept") {
            for range in header.value.split(',') {
                if media_type_essence(range).eq_ignore_ascii_case(EVENT_STREAM_MEDIA_TYPE)
                    && !quality_is_zero(range)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether a response is a successful (2xx) `text/event-stream` response.
/// Matches media type case-insensitively and ignores parameters such as `charset=utf-8`.
pub fn is_sse_response(status: u16, headers: &[ResponseHeader]) -> bool {
    if !(200..300).contains(&status) {
        return false;
    }
    headers
        .iter()
        .rev()
        .find(|h| h.name.eq_ignore_ascii_case("content-type"))
        .and_then(|h| std::str::from_utf8(&h.value).ok())
        .is_some_and(|ct| media_type_essence(ct).eq_ignore_ascii_case(EVENT_STREAM_MEDIA_TYPE))
}

/// Detect an active SSE exchange: the request accepts `text/event-stream` AND the
/// response is 2xx with `Content-Type: text/event-stream` (ignoring parameters).
pub fn is_active_sse(
    req_headers: &[ResolvedHeader],
    status: u16,
    resp_headers: &[ResponseHeader],
) -> bool {
    request_accepts_event_stream(req_headers) && is_sse_response(status, resp_headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req_hdr(name: &str, value: &str) -> ResolvedHeader {
        ResolvedHeader {
            name: name.to_string(),
            value: value.to_string(),
        }
    }

    fn resp_hdr(name: &str, value: &str) -> ResponseHeader {
        ResponseHeader {
            name: name.to_string(),
            value: value.as_bytes().to_vec(),
        }
    }

    #[test]
    fn detects_sse_case_insensitively_with_params_and_quality() {
        assert!(request_accepts_event_stream(&[req_hdr(
            "accept",
            "application/json, Text/Event-Stream; charset=utf-8"
        )]));
        assert!(!request_accepts_event_stream(&[req_hdr(
            "Accept",
            "text/event-stream;q=0"
        )]));
        assert!(!request_accepts_event_stream(&[req_hdr(
            "Accept",
            "application/json"
        )]));

        assert!(is_sse_response(
            200,
            &[resp_hdr("Content-Type", "TEXT/EVENT-STREAM; charset=utf-8")]
        ));
        assert!(!is_sse_response(
            500,
            &[resp_hdr("Content-Type", "text/event-stream")]
        ));
        assert!(!is_sse_response(
            200,
            &[resp_hdr("Content-Type", "application/json")]
        ));
    }
}
