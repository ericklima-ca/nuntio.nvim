/// Neutralize untrusted terminal control sequences before rendering text in a TUI.
///
/// Strips ANSI CSI (`ESC [`), OSC (`ESC ] ... BEL/ST`), DCS/SOS/PM/APC (`ESC P/X/^/_ ... ST`),
/// 2-byte ESC sequences, C0 controls (except `\n` and `\t`), C1 controls (`U+0080..=U+009F`),
/// and Unicode bidirectional override characters that can spoof displayed paths or URLs.
///
/// Original bytes must always be preserved separately for explicit exports, filtering, or copy.
pub fn sanitize_terminal_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => {
                // Consume ANSI escape sequences safely
                match chars.peek().copied() {
                    Some('[') => {
                        // CSI: ESC [ <param bytes 0x30-0x3F>* <intermediate 0x20-0x2F>* <final 0x40-0x7E>
                        chars.next();
                        for c in chars.by_ref() {
                            if ('@'..='~').contains(&c) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        // OSC: ESC ] ... (BEL | ESC \)
                        chars.next();
                        while let Some(c) = chars.next() {
                            if c == '\x07' {
                                break;
                            }
                            if c == '\x1b' && chars.peek() == Some(&'\\') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    Some('P' | 'X' | '^' | '_') => {
                        // DCS / SOS / PM / APC: terminated by ST (ESC \)
                        chars.next();
                        while let Some(c) = chars.next() {
                            if c == '\x1b' && chars.peek() == Some(&'\\') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    Some(next_c) if (' '..='/').contains(&next_c) => {
                        // nF escape sequence: intermediates followed by final 0x30..=0x7E
                        chars.next();
                        for c in chars.by_ref() {
                            if ('0'..='~').contains(&c) {
                                break;
                            }
                        }
                    }
                    Some(_) => {
                        // Single-character ESC sequence (e.g. ESC c, ESC 7, ESC 8)
                        chars.next();
                    }
                    None => {}
                }
            }
            '\u{9B}' => {
                // Single-character C1 CSI
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            '\u{9D}' => {
                // Single-character C1 OSC
                for c in chars.by_ref() {
                    if c == '\x07' || c == '\u{9C}' {
                        break;
                    }
                }
            }
            '\r' => {
                // Normalize CR / CRLF; omit bare CR so server cannot overwrite line start
                if chars.peek() != Some(&'\n') {
                    out.push(' ');
                }
            }
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if is_unsafe_control(c) => {}
            c => out.push(c),
        }
    }

    out
}

/// Sanitize a single-line label (replaces newlines with spaces in addition to stripping escapes).
pub fn sanitize_terminal_inline(input: &str) -> String {
    sanitize_terminal_text(input).replace('\n', " ")
}

fn is_unsafe_control(c: char) -> bool {
    let code = c as u32;
    // C0 controls (other than \n, \t already handled) + DEL
    if code < 0x20 || code == 0x7f {
        return true;
    }
    // C1 controls
    if (0x80..=0x9f).contains(&code) {
        return true;
    }
    // Unicode bidi embedding/override/isolate controls (Trojan Source / visual spoofing)
    matches!(
        code,
        0x202A..=0x202E | 0x2066..=0x2069 | 0x200E | 0x200F | 0x061C
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_csi_osc_clipboard_title_and_control_sequences() {
        let malicious = concat!(
            "\x1b]52;c;cHduZWQ=\x07",         // OSC 52 clipboard hijack
            "\x1b]0;Fake Window Title\x1b\\", // OSC 0 title injection
            "\x1b[31mRed\x1b[0m",             // CSI color codes
            " normal\r\nline2\tcol\x07\x08",  // CRLF, tab, BEL, BS
            "\u{202E}spoof"                   // RLO bidi override
        );
        let safe = sanitize_terminal_text(malicious);
        assert_eq!(safe, "Red normal\nline2    colspoof");
        assert!(!safe.contains('\x1b'));
        assert!(!safe.contains('\x07'));
        assert!(!safe.contains('\r'));
        assert!(!safe.contains('\u{202E}'));
    }

    #[test]
    fn strips_c1_csi_and_osc() {
        let input = "hello\u{009B}2Jworld\u{009D}0;evil\u{009C}!";
        assert_eq!(sanitize_terminal_text(input), "helloworld!");
    }

    #[test]
    fn preserves_utf8_and_flattens_inline() {
        assert_eq!(sanitize_terminal_inline("Café\nLine 2"), "Café Line 2");
    }
}
