//! Reusable TUI 2.0 visual primitives consuming semantic `Theme` tokens.
//! Keeps surface contrast, typography, dividers, badges, inputs, and tab strips consistent
//! across all workbench screens without drawing heavy borders around every panel.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::theme::Theme;

/// Fill a rectangular area with a semantic background surface color.
pub fn fill_surface(frame: &mut Frame<'_>, area: Rect, bg: Color) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    frame.render_widget(Block::default().style(Style::default().bg(bg)), area);
}

/// Render a subtle 1-row horizontal hairline divider (`─`).
pub fn render_h_divider(frame: &mut Frame<'_>, area: Rect, fg: Color, bg: Color) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let line = "─".repeat(area.width as usize);
    frame.render_widget(
        Paragraph::new(Span::styled(line, Style::default().fg(fg).bg(bg)))
            .style(Style::default().bg(bg)),
        Rect::new(area.x, area.y, area.width, 1),
    );
}

/// Render a subtle 1-column vertical hairline divider (`│`).
pub fn render_v_divider(frame: &mut Frame<'_>, area: Rect, fg: Color, bg: Color) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let lines: Vec<Line<'static>> = (0..area.height)
        .map(|_| Line::from(Span::styled("│", Style::default().fg(fg).bg(bg))))
        .collect();
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(bg)),
        Rect::new(area.x, area.y, 1, area.height),
    );
}

/// Compact fixed-width HTTP/protocol method label styled semantically.
pub fn short_method_label(method: &str) -> String {
    let short = match method {
        "DELETE" => "DEL",
        "OPTIONS" => "OPT",
        "PATCH" => "PTCH",
        other => other,
    };
    format!("{short:<4}")
}

/// Styled pill for prominent response status badges (e.g. ` ✓ 200 OK `).
pub fn status_pill(label: impl Into<String>, pill_bg: Color, theme: &Theme) -> Span<'static> {
    Span::styled(
        format!(" {} ", label.into()),
        Style::default()
            .fg(theme.on_accent_fg())
            .bg(pill_bg)
            .add_modifier(Modifier::BOLD),
    )
}

/// Styled mode badge for the contextual status bar (` NORMAL `, ` INSERT `, ` JUMP `).
pub fn mode_badge(label: &str, pill_bg: Color, theme: &Theme) -> Span<'static> {
    Span::styled(
        format!(" {label} "),
        Style::default()
            .fg(theme.on_accent_fg())
            .bg(pill_bg)
            .add_modifier(Modifier::BOLD),
    )
}

/// Styled modal container using the elevated surface token and subtle focused frame.
pub fn modal_block<'a>(title: impl Into<String>, theme: &Theme) -> Block<'a> {
    Block::default()
        .title(format!(" {} ", title.into()))
        .title_style(
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.focused_border))
        .style(Style::default().bg(theme.elevated_surface))
}

/// Highlight `{{variable}}` references inside a URL or field string using `theme.variable`.
pub fn highlight_template_spans(
    raw: &str,
    base_style: Style,
    var_style: Style,
) -> Vec<Span<'static>> {
    let safe = sanitize_terminal_inline(raw);
    let mut spans = Vec::new();
    let mut rest = safe.as_str();
    while let Some(start) = rest.find("{{") {
        if start > 0 {
            spans.push(Span::styled(rest[..start].to_string(), base_style));
        }
        let after_open = &rest[start..];
        if let Some(rel_end) = after_open.find("}}") {
            let end = rel_end + 2;
            spans.push(Span::styled(after_open[..end].to_string(), var_style));
            rest = &after_open[end..];
        } else {
            spans.push(Span::styled(after_open.to_string(), base_style));
            rest = "";
            break;
        }
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_string(), base_style));
    }
    spans
}

/// Build spans for a single-line interactive text input with horizontal scrolling and visible cursor.
pub fn single_line_input_spans(
    raw: &str,
    cursor_col: usize,
    width: usize,
    editing: bool,
    placeholder: &str,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let bg = theme.input_background;
    if raw.is_empty() && !editing {
        let clipped = clip_chars(placeholder, width.max(1));
        return vec![Span::styled(
            clipped,
            Style::default().fg(theme.muted).bg(bg),
        )];
    }

    let safe = sanitize_terminal_inline(raw);
    let chars: Vec<char> = safe.chars().collect();
    let w = width.max(1);

    if !editing {
        let visible: String = if chars.len() > w {
            let mut s: String = chars.iter().take(w.saturating_sub(1)).collect();
            s.push('…');
            s
        } else {
            chars.iter().collect()
        };
        return highlight_template_spans(
            &visible,
            Style::default().fg(theme.foreground).bg(bg),
            Style::default()
                .fg(theme.variable)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        );
    }

    let cur = cursor_col.min(chars.len());
    let scroll_x = if cur >= w { cur + 1 - w } else { 0 };
    let end = (scroll_x + w).min(chars.len());

    let before: String = chars[scroll_x..cur].iter().collect();
    let cursor_ch = chars.get(cur).copied().unwrap_or(' ');
    let after: String = if cur < end {
        chars[cur + 1..end].iter().collect()
    } else {
        String::new()
    };

    let mut spans = highlight_template_spans(
        &before,
        Style::default().fg(theme.foreground).bg(bg),
        Style::default()
            .fg(theme.variable)
            .bg(bg)
            .add_modifier(Modifier::BOLD),
    );
    spans.push(Span::styled(
        cursor_ch.to_string(),
        Style::default()
            .fg(theme.on_accent_fg())
            .bg(theme.accent)
            .add_modifier(Modifier::BOLD),
    ));
    if !after.is_empty() {
        spans.extend(highlight_template_spans(
            &after,
            Style::default().fg(theme.foreground).bg(bg),
            Style::default()
                .fg(theme.variable)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
    }
    spans
}

/// Tab hit-box metadata returned by `compute_section_tab_spans` for unified mouse + jump mode.
#[derive(Debug, Clone)]
pub struct SectionTabSpan {
    pub index: usize,
    pub label: String,
    pub start_x: u16,
    pub end_x: u16,
}

/// Render a clean horizontal tab strip (no boxy borders; active tab gets accent + underline)
/// and return column hit intervals relative to `area.x`.
pub fn render_section_tabs(
    frame: &mut Frame<'_>,
    area: Rect,
    labels: &[String],
    selected: usize,
    focused: bool,
    bg: Color,
    theme: &Theme,
) -> Vec<SectionTabSpan> {
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }
    let mut spans: Vec<Span<'static>> = vec![Span::styled(" ", Style::default().bg(bg))];
    let mut hits = Vec::with_capacity(labels.len());
    let mut x = area.x.saturating_add(1);

    for (idx, label) in labels.iter().enumerate() {
        let display = sanitize_terminal_inline(label);
        let char_w = display.chars().count() as u16;
        let is_sel = idx == selected;
        let style = if is_sel {
            Style::default()
                .fg(if focused {
                    theme.accent
                } else {
                    theme.foreground
                })
                .bg(bg)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
        } else {
            Style::default().fg(theme.muted).bg(bg)
        };
        let start_x = x;
        let end_x = x.saturating_add(char_w);
        hits.push(SectionTabSpan {
            index: idx,
            label: display.clone(),
            start_x,
            end_x,
        });
        spans.push(Span::styled(display, style));
        spans.push(Span::styled("   ", Style::default().bg(bg)));
        x = end_x.saturating_add(3);
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(bg)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    hits
}

/// Safely clip text to at most `max_chars` Unicode scalar values, appending `…` if truncated.
pub fn clip_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else if max_chars == 1 {
        "…".to_string()
    } else {
        let mut out: String = text.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_template_variables_and_clips_unicode_safely() {
        let base = Style::default().fg(Color::White);
        let var = Style::default().fg(Color::Magenta);
        let spans = highlight_template_spans("https://{{BASE_URL}}/v1/{{id}}", base, var);
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[1].content.as_ref(), "{{BASE_URL}}");
        assert_eq!(spans[1].style.fg, Some(Color::Magenta));
        assert_eq!(spans[3].content.as_ref(), "{{id}}");

        assert_eq!(clip_chars("café-latte", 5), "café…");
        assert_eq!(clip_chars("short", 10), "short");
    }
}
