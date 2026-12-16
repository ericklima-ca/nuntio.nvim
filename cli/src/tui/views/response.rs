use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, Paragraph, Wrap};

use crate::app::execution::ExecutionPhase;
use crate::app::history::format_relative_timestamp;
use crate::app::sanitize::{sanitize_terminal_inline, sanitize_terminal_text};
use crate::tui::action::{InputPurpose, Panel, ResponseTab};
use crate::tui::app::{InspectedResponse, TuiApp};
use crate::tui::components::{fill_surface, modal_block, render_section_tabs, status_pill};
use crate::tui::json_view::highlight_json_lines;
use crate::tui::live_jq::LiveJqStatus;
use crate::tui::theme::Icons;
use crate::tui::views::{format_bytes, format_duration_clock, panel_block};

pub fn render_response_inspector(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    if app.is_showing_load_response() {
        crate::tui::views::load::render_load_benchmark_panel(frame, area, app);
        return;
    }
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    let focused = app.focused_panel == Panel::Response;
    fill_surface(frame, area, theme.canvas);

    if area.height < 3 || area.width < 12 {
        return;
    }

    let mut header_spans: Vec<Span<'static>> = vec![
        Span::styled(
            if focused { "▎ " } else { "  " },
            Style::default().fg(theme.accent).bg(theme.canvas),
        ),
        Span::styled(
            "RESPONSE",
            Style::default()
                .fg(if focused { theme.accent } else { theme.muted })
                .bg(theme.canvas)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    let has_events = if app.active_pre_send_error().is_some() {
        header_spans.push(Span::styled("   ", Style::default().bg(theme.canvas)));
        header_spans.push(status_pill("PRE-SEND ERROR", theme.error, theme));
        false
    } else {
        match &app.inspected_response {
            Some(InspectedResponse::Live(id)) => {
                if let Some(exec) = app.executions.get(id) {
                    let status_part = exec
                        .display_status()
                        .unwrap_or_else(|| exec.phase.label().to_string());
                    let pill_color = if exec.phase == ExecutionPhase::Streaming {
                        theme.streaming
                    } else if exec.phase == ExecutionPhase::Cancelled {
                        theme.warning
                    } else if matches!(exec.phase, ExecutionPhase::Error(_)) {
                        theme.error
                    } else if let Some(rs) = exec.response_status {
                        theme.response_status_color(rs)
                    } else if let Some(code) = exec.status {
                        theme.status_color(code)
                    } else {
                        theme.accent
                    };
                    let time_part = if exec.phase.is_active() {
                        format_duration_clock(exec.elapsed_ms())
                    } else {
                        format!("{} ms", exec.elapsed_ms())
                    };
                    header_spans.push(Span::styled("   ", Style::default().bg(theme.canvas)));
                    let pill_text = if exec.is_success_status() && !exec.phase.is_active() {
                        format!("{} {status_part}", icons.check)
                    } else {
                        status_part
                    };
                    header_spans.push(status_pill(pill_text, pill_color, theme));
                    header_spans.push(Span::styled(
                        format!("   {time_part}   {}", format_bytes(exec.received_bytes)),
                        Style::default()
                            .fg(theme.secondary_foreground)
                            .bg(theme.canvas),
                    ));
                    if exec.is_sse && exec.phase == ExecutionPhase::Streaming {
                        header_spans.push(Span::styled(
                            "   STREAMING",
                            Style::default()
                                .fg(theme.streaming)
                                .bg(theme.canvas)
                                .add_modifier(Modifier::BOLD),
                        ));
                    } else if exec.phase == ExecutionPhase::Cancelled {
                        header_spans.push(Span::styled(
                            "   CANCELLED",
                            Style::default()
                                .fg(theme.warning)
                                .bg(theme.canvas)
                                .add_modifier(Modifier::BOLD),
                        ));
                    } else if matches!(exec.phase, ExecutionPhase::Error(_)) {
                        header_spans.push(Span::styled(
                            "   ERROR",
                            Style::default()
                                .fg(theme.error)
                                .bg(theme.canvas)
                                .add_modifier(Modifier::BOLD),
                        ));
                    }
                    if let Some(a) = &exec.assertions {
                        if a.all_passed() {
                            header_spans.push(Span::styled(
                                format!("   {} PASS {}/{}", icons.check, a.passed, a.total),
                                Style::default()
                                    .fg(theme.success)
                                    .bg(theme.canvas)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        } else {
                            header_spans.push(Span::styled(
                                format!("   ! FAIL {}/{}", a.failed, a.total),
                                Style::default()
                                    .fg(theme.error)
                                    .bg(theme.canvas)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        }
                    }
                    exec.is_sse
                } else {
                    false
                }
            }
            Some(InspectedResponse::Historical(detail)) => {
                let rec = &detail.record;
                let (status_part, pill_color) = match rec.protocol {
                    crate::protocol::Protocol::Grpc => match rec.grpc_status {
                        Some(0) => (rec.display_status(), theme.success),
                        Some(_) => (rec.display_status(), theme.error),
                        None => (rec.completion_state.as_str().to_uppercase(), theme.error),
                    },
                    crate::protocol::Protocol::Http => match rec.status {
                        Some(code) => (code.to_string(), theme.status_color(code)),
                        None => (rec.completion_state.as_str().to_uppercase(), theme.error),
                    },
                };
                let dur = rec
                    .total_ms
                    .map(|m| format!("{m} ms"))
                    .unwrap_or_else(|| "-".into());
                header_spans.push(Span::styled(
                    " [HISTORY]   ",
                    Style::default()
                        .fg(theme.warning)
                        .bg(theme.canvas)
                        .add_modifier(Modifier::BOLD),
                ));
                header_spans.push(status_pill(status_part, pill_color, theme));
                header_spans.push(Span::styled(
                    format!("   {dur}   {}", format_bytes(rec.received_bytes)),
                    Style::default()
                        .fg(theme.secondary_foreground)
                        .bg(theme.canvas),
                ));
                if let Some(a) = &rec.assertions {
                    if a.all_passed() {
                        header_spans.push(Span::styled(
                            format!("   {} PASS {}/{}", icons.check, a.passed, a.total),
                            Style::default().fg(theme.success).bg(theme.canvas),
                        ));
                    } else {
                        header_spans.push(Span::styled(
                            format!("   ! FAIL {}/{}", a.failed, a.total),
                            Style::default().fg(theme.error).bg(theme.canvas),
                        ));
                    }
                }
                false
            }
            Some(InspectedResponse::LoadBenchmark(_)) | None => false,
        }
    };

    if app.zoomed_panel == Some(Panel::Response) {
        header_spans.push(Span::styled(
            "   [ZOOM · z restore]",
            Style::default().fg(theme.accent).bg(theme.canvas),
        ));
    }

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Row 0: Prominent Response Status Bar
            Constraint::Length(1), // Row 1: Borderless Response Tabs
            Constraint::Min(1),    // Row 2+: Body sub-toolbar & content
        ])
        .split(area);

    frame.render_widget(
        Paragraph::new(Line::from(header_spans)).style(Style::default().bg(theme.canvas)),
        layout[0],
    );

    let tabs_slice: &[ResponseTab] = if has_events {
        &ResponseTab::WITH_SSE
    } else {
        &ResponseTab::BASE
    };

    let resp_is_grpc = app.current_inspected_is_grpc();
    let header_count = app.current_response_metadata_rows().len();
    let tab_labels: Vec<String> = tabs_slice
        .iter()
        .map(|t| {
            if *t == ResponseTab::Tests
                && let Some(a) = app.current_inspected_assertions()
            {
                if a.all_passed() {
                    format!("Tests ({}/{})", a.passed, a.total)
                } else {
                    format!("Tests ({} FAIL)", a.failed)
                }
            } else if *t == ResponseTab::Headers && header_count > 0 {
                format!("{} {header_count}", t.title_for(resp_is_grpc))
            } else {
                t.title_for(resp_is_grpc).to_string()
            }
        })
        .collect();
    let sel_tab_idx = tabs_slice
        .iter()
        .position(|t| *t == app.response_tab)
        .unwrap_or(0);
    render_section_tabs(
        frame,
        layout[1],
        &tab_labels,
        sel_tab_idx,
        focused,
        theme.canvas,
        theme,
    );

    let body_area = layout[2];
    match app.response_tab {
        ResponseTab::Body => render_response_body_tab(frame, body_area, app),
        ResponseTab::Headers => render_response_headers_tab(frame, body_area, app),
        ResponseTab::Stats => render_response_stats_tab(frame, body_area, app),
        ResponseTab::Tests => render_response_tests_tab(frame, body_area, app),
        ResponseTab::History => render_response_history_tab(frame, body_area, app),
        ResponseTab::Events => render_response_events_tab(frame, body_area, app),
    }
}

fn render_response_body_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;

    if let Some(err_msg) = app.active_pre_send_error() {
        let mut lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  Cannot send request:",
                Style::default()
                    .fg(theme.error)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!("  {}", sanitize_terminal_inline(err_msg)),
                Style::default().fg(theme.foreground),
            )),
            Line::from(""),
        ];
        if err_msg.contains("unresolved variable") || err_msg.contains("{{") {
            lines.push(Line::from(Span::styled(
                "  Tip: Replace {{variable}} placeholders in Headers / Auth / Params / URL, or define them in Environments (E).",
                Style::default().fg(theme.muted),
            )));
        } else {
            lines.push(Line::from(Span::styled(
                "  Fix the request definition above and press `r` or click `Send` to retry.",
                Style::default().fg(theme.muted),
            )));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .style(Style::default().bg(theme.canvas)),
            area,
        );
        return;
    }

    let Some(inspected) = &app.inspected_response else {
        let p = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No response yet.",
                Style::default().fg(theme.foreground),
            )),
            Line::from(Span::styled(
                "  Press `r` or click `Send` to execute the selected request explicitly, or inspect History.",
                Style::default().fg(theme.muted),
            )),
        ])
        .style(Style::default().bg(theme.canvas));
        frame.render_widget(p, area);
        return;
    };

    // Handle active connecting / pre-header error clearly
    if let InspectedResponse::Live(id) = inspected
        && let Some(exec) = app.executions.get(id)
    {
        if exec.phase == ExecutionPhase::Connecting {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(""),
                    Line::from(Span::styled(
                        format!(
                            "  Connecting to {} ({})…",
                            sanitize_terminal_inline(&exec.snapshot.sanitized_url),
                            format_duration_clock(exec.elapsed_ms())
                        ),
                        Style::default()
                            .fg(theme.streaming)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        "  Press `c` to cancel.",
                        Style::default().fg(theme.muted),
                    )),
                ])
                .style(Style::default().bg(theme.canvas)),
                area,
            );
            return;
        }
        if let ExecutionPhase::Error(err_msg) = &exec.phase
            && exec.retained_body.is_empty()
        {
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(Span::styled(
                        format!(
                            "  Transport error ({})",
                            exec.error_category.as_deref().unwrap_or("error")
                        ),
                        Style::default()
                            .fg(theme.error)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(""),
                    Line::from(Span::styled(
                        format!("  {}", sanitize_terminal_inline(err_msg)),
                        Style::default().fg(theme.foreground),
                    )),
                ])
                .style(Style::default().bg(theme.canvas))
                .wrap(Wrap { trim: false }),
                area,
            );
            return;
        }
    }

    // Check if historical payload was not retained / pruned
    if let Some(reason) = app.inspected_payload_missing_reason() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    format!(
                        "  {}",
                        app.inspected_capture_state_label()
                            .unwrap_or("Payload unavailable")
                    ),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    format!("  {reason}"),
                    Style::default().fg(theme.muted),
                )),
            ])
            .style(Style::default().bg(theme.canvas))
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    // Compact Body Sub-Toolbar (`Pretty  Raw  Tree  Table   jq  Search  Copy`)
    let mut banners: Vec<Line<'_>> = Vec::new();
    let mode_style = |active: bool| {
        if active {
            Style::default()
                .fg(theme.accent)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted).bg(theme.surface)
        }
    };
    let is_pretty = !app.response_tree_mode && !app.response_table_mode && app.response_pretty;
    let is_raw = !app.response_tree_mode && !app.response_table_mode && !app.response_pretty;
    banners.push(Line::from(vec![
        Span::styled("  Pretty", mode_style(is_pretty)),
        Span::styled("   ", Style::default().bg(theme.surface)),
        Span::styled("Raw", mode_style(is_raw)),
        Span::styled("   ", Style::default().bg(theme.surface)),
        Span::styled("Tree", mode_style(app.response_tree_mode)),
        Span::styled("   ", Style::default().bg(theme.surface)),
        Span::styled("Table", mode_style(app.response_table_mode)),
        Span::styled(
            "      jq (f)   Search (/)   Copy (y)   Export (x)",
            Style::default().fg(theme.muted).bg(theme.surface),
        ),
    ]));

    let searching = matches!(app.active_input, Some((InputPurpose::ResponseSearch, _)));
    if let InspectedResponse::Live(id) = inspected
        && let Some(exec) = app.executions.get(id)
        && let Some(code) = exec.grpc_code()
    {
        let msg_opt = exec
            .grpc_message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        if code != crate::protocol::GrpcCode::Ok || msg_opt.is_some() {
            let status_color =
                theme.response_status_color(crate::protocol::ResponseStatus::Grpc(code));
            let mut spans = vec![Span::styled(
                format!(
                    " {} ",
                    crate::protocol::ResponseStatus::Grpc(code).display_name()
                ),
                Style::default()
                    .fg(status_color)
                    .add_modifier(Modifier::BOLD),
            )];
            if let Some(msg) = msg_opt {
                spans.push(Span::styled(
                    format!("— {}", sanitize_terminal_inline(msg)),
                    Style::default().fg(theme.foreground),
                ));
            }
            banners.push(Line::from(spans));
        }
    }
    if searching {
        banners.push(Line::from(vec![
            Span::styled(
                " Search: ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}_", sanitize_terminal_inline(&app.response_search)),
                Style::default().fg(theme.foreground),
            ),
        ]));
    } else if !app.response_search.is_empty() {
        banners.push(Line::from(vec![
            Span::styled(" Search: ", Style::default().fg(theme.accent)),
            Span::styled(
                sanitize_terminal_inline(&app.response_search),
                Style::default().fg(theme.foreground),
            ),
        ]));
    }
    if let Some(jq) = &app.live_jq {
        if let Some(save_name) = &jq.saving_name {
            banners.push(Line::from(vec![
                Span::styled(
                    " Save jq filter as: ",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{}_", sanitize_terminal_inline(save_name)),
                    Style::default().fg(theme.foreground),
                ),
                Span::styled(
                    "   (Enter save · Esc back to jq>)",
                    Style::default().fg(theme.muted),
                ),
            ]));
            banners.push(Line::from(vec![
                Span::styled(" Expression: ", Style::default().fg(theme.muted)),
                Span::styled(
                    sanitize_terminal_inline(&jq.expression),
                    Style::default().fg(theme.streaming),
                ),
            ]));
        } else {
            let safe_expr = sanitize_terminal_inline(&jq.expression);
            let chars: Vec<char> = safe_expr.chars().collect();
            let col = jq.cursor_col.min(chars.len());
            let before: String = chars[..col].iter().collect();
            let cursor_ch = chars.get(col).copied().unwrap_or(' ');
            let after: String = if col < chars.len() {
                chars[col + 1..].iter().collect()
            } else {
                String::new()
            };

            let (status_text, status_color) = match &jq.status {
                LiveJqStatus::Idle => (" [Live]".to_string(), theme.muted),
                LiveJqStatus::Running => (" [Filtering…]".to_string(), theme.streaming),
                LiveJqStatus::Ok { bytes, truncated } => {
                    let tr = if *truncated { " · TRUNC" } else { "" };
                    (
                        format!(" [✓ {}{tr}]", format_bytes(*bytes as u64)),
                        theme.success,
                    )
                }
                LiveJqStatus::Error(err) => {
                    let short: String = sanitize_terminal_inline(err).chars().take(48).collect();
                    (format!(" [⚠ {short}]"), theme.warning)
                }
            };

            banners.push(Line::from(vec![
                Span::styled(
                    " jq> ",
                    Style::default()
                        .fg(theme.streaming)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(before, Style::default().fg(theme.foreground)),
                Span::styled(
                    cursor_ch.to_string(),
                    Style::default()
                        .bg(theme.accent)
                        .fg(theme.on_accent_fg())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(after, Style::default().fg(theme.foreground)),
                Span::styled(status_text, Style::default().fg(status_color)),
                Span::styled(
                    if jq.has_visible_popup() {
                        "  (↑/↓ browse · Tab/Enter insert · Alt-↑/↓ history · Ctrl-s save · Esc cancel)"
                    } else {
                        "  (PgUp/Dn scroll · ↑/↓ history · Ctrl-s save · Enter keep · Esc cancel)"
                    },
                    Style::default().fg(theme.muted),
                ),
            ]));
        }
    } else if let Some(filter) = &app.applied_filter {
        let trunc = if filter.truncated { " [TRUNCATED]" } else { "" };
        banners.push(Line::from(vec![
            Span::styled(
                " jq filter: ",
                Style::default()
                    .fg(theme.streaming)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}{trunc}", sanitize_terminal_inline(&filter.expression)),
                Style::default().fg(theme.foreground),
            ),
            Span::styled("  (f edit · X clear)", Style::default().fg(theme.muted)),
        ]));
    }
    if let Some(label) = app.inspected_capture_state_label()
        && label == "Payload truncated"
    {
        banners.push(Line::from(Span::styled(
            " ! Retained body was truncated at configured capture limit.",
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        )));
    }
    if app.response_tree_mode
        && let Some(path) = app.json_tree.as_ref().and_then(|t| t.selected_path())
    {
        banners.push(Line::from(vec![
            Span::styled(
                " JSONPath: ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                sanitize_terminal_inline(&path),
                Style::default().fg(theme.foreground),
            ),
            Span::styled(
                "  (h/l fold  y copy val  Y copy path  t text)",
                Style::default().fg(theme.muted),
            ),
        ]));
    }

    if app.response_table_mode
        && let Some(table) = &app.json_table
    {
        let trunc = if table.truncated_rows || table.truncated_cols {
            " [TRUNCATED]"
        } else {
            ""
        };
        banners.push(Line::from(vec![
            Span::styled(
                " JSON Table: ",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "{} · {} row(s) · {} col(s){trunc}",
                    table.source_path,
                    table.total_rows,
                    table.columns.len()
                ),
                Style::default().fg(theme.foreground),
            ),
            Span::styled("  (j/k scroll  b text)", Style::default().fg(theme.muted)),
        ]));
    }

    let content_area = if !banners.is_empty() && area.height > banners.len() as u16 + 1 {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(banners.len() as u16), Constraint::Min(1)])
            .split(area);
        frame.render_widget(
            Paragraph::new(banners).style(Style::default().bg(theme.canvas)),
            split[0],
        );
        split[1]
    } else {
        area
    };

    render_response_body_content(frame, content_area, app);
    render_live_jq_completion_popup(frame, content_area, app);
}

fn render_live_jq_completion_popup(frame: &mut Frame<'_>, content_area: Rect, app: &TuiApp) {
    let Some(jq) = &app.live_jq else {
        return;
    };
    if !jq.has_visible_popup() || content_area.height < 4 || content_area.width < 28 {
        return;
    }

    let theme = &app.theme;
    let total = jq.suggestions.len();
    let max_visible = (content_area.height.saturating_sub(2) as usize).clamp(1, 6);
    let visible_rows = total.min(max_visible);
    let popup_h = (visible_rows as u16) + 2;
    let popup_w = content_area.width.saturating_sub(2).clamp(28, 64);

    let desired_x = content_area
        .x
        .saturating_add(4 + (jq.cursor_col.min(24) as u16));
    let max_x = content_area
        .x
        .saturating_add(content_area.width.saturating_sub(popup_w));
    let popup_x = desired_x.min(max_x);
    let popup_rect = Rect::new(popup_x, content_area.y, popup_w, popup_h);

    frame.render_widget(Clear, popup_rect);
    let sel = jq.suggestion_idx.min(total.saturating_sub(1));
    let title = format!("KEYS ({}/{total}) · ↑/↓ browse · Tab/Enter insert", sel + 1);
    let block = modal_block(title, theme);
    let inner = block.inner(popup_rect);
    frame.render_widget(block, popup_rect);

    let scroll = if sel >= visible_rows {
        sel - visible_rows + 1
    } else {
        0
    };
    let items: Vec<ListItem<'_>> = jq
        .suggestions
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_rows)
        .map(|(i, item)| {
            let is_sel = i == sel;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.elevated_surface
            };
            let label_fg = if is_sel {
                theme.selection_foreground
            } else {
                theme.syntax_key
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▸ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<18} ", sanitize_terminal_inline(&item.label)),
                    Style::default()
                        .fg(label_fg)
                        .bg(bg)
                        .add_modifier(if is_sel {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(
                    format!("{:<8} ", sanitize_terminal_inline(&item.type_badge)),
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    sanitize_terminal_inline(&item.preview),
                    Style::default().fg(theme.muted).bg(bg),
                ),
            ]))
        })
        .collect();
    frame.render_widget(List::new(items), inner);
}

fn render_response_body_content(frame: &mut Frame<'_>, content_area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    // JSON Table mode for arrays of objects
    if app.response_table_mode
        && let Some(table) = &app.json_table
    {
        let mut lines: Vec<Line<'static>> = Vec::new();
        let header_cells: Vec<String> = table
            .columns
            .iter()
            .enumerate()
            .map(|(i, col)| format!("{:<width$}", col, width = table.col_widths[i]))
            .collect();
        let sep_cells: Vec<String> = table.col_widths.iter().map(|w| "─".repeat(*w)).collect();
        lines.push(Line::from(Span::styled(
            format!(" {}", header_cells.join(" │ ")),
            Style::default()
                .fg(theme.syntax_key)
                .add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(Span::styled(
            format!(" {}", sep_cells.join("─┼─")),
            Style::default().fg(theme.muted),
        )));
        for row in table.rows.iter().skip(app.response_scroll) {
            let cells: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(i, cell)| format!("{:<width$}", cell, width = table.col_widths[i]))
                .collect();
            lines.push(Line::from(Span::styled(
                format!(" {}", cells.join(" │ ")),
                Style::default().fg(theme.foreground),
            )));
        }
        let para = Paragraph::new(lines)
            .style(Style::default().bg(theme.canvas))
            .scroll((0, app.response_hscroll.min(u16::MAX as usize) as u16));
        frame.render_widget(para, content_area);
        return;
    }

    // Interactive JSON Tree mode
    if app.response_tree_mode
        && let Some(tree) = &app.json_tree
    {
        let rows = tree.visible_rows();
        let vh = content_area.height as usize;
        let scroll = if vh > 0 && tree.selected >= vh {
            tree.selected - vh + 1
        } else {
            0
        };
        let items: Vec<ListItem<'_>> = rows
            .iter()
            .enumerate()
            .skip(scroll)
            .take(vh.max(1))
            .map(|(i, r)| {
                let is_sel = i == tree.selected;
                let bg = if is_sel {
                    theme.selection_background
                } else {
                    theme.canvas
                };
                let indent = "  ".repeat(r.depth);
                let caret = if r.is_container {
                    if r.is_expanded { "▾ " } else { "▸ " }
                } else {
                    "  "
                };
                let mut spans = vec![
                    Span::styled(
                        format!("{indent}{caret}{}", r.key_label),
                        Style::default()
                            .fg(if is_sel {
                                theme.selection_foreground
                            } else {
                                theme.syntax_key
                            })
                            .bg(bg)
                            .add_modifier(if is_sel {
                                Modifier::BOLD
                            } else {
                                Modifier::empty()
                            }),
                    ),
                    Span::styled("  ", Style::default().bg(bg)),
                ];
                if !r.value_preview.is_empty() {
                    spans.push(Span::styled(
                        r.value_preview.clone(),
                        Style::default()
                            .fg(if is_sel {
                                theme.selection_foreground
                            } else {
                                theme.syntax_string
                            })
                            .bg(bg),
                    ));
                    spans.push(Span::styled("  ", Style::default().bg(bg)));
                }
                spans.push(Span::styled(
                    r.type_label.clone(),
                    Style::default().fg(theme.muted).bg(bg),
                ));
                ListItem::new(Line::from(spans))
            })
            .collect();
        frame.render_widget(
            List::new(items).style(Style::default().bg(theme.canvas)),
            content_area,
        );
        return;
    }

    // Filtered text or raw/pretty body bytes
    let raw_bytes: &[u8] = if let Some(filter) = &app.applied_filter {
        filter.output.as_bytes()
    } else {
        app.current_inspected_bytes().unwrap_or(&[])
    };

    if raw_bytes.is_empty() {
        let msg = if let Some(exec) = app.current_inspected_live() {
            if exec.is_sse && exec.phase == ExecutionPhase::Streaming {
                "  Connected to SSE stream — waiting for events…".to_string()
            } else if let Some(code) = exec.grpc_code()
                && code != crate::protocol::GrpcCode::Ok
            {
                format!(
                    "  (empty response body — {})",
                    crate::protocol::ResponseStatus::Grpc(code).display_name()
                )
            } else {
                "  (empty response body)".to_string()
            }
        } else {
            "  (empty response body)".to_string()
        };
        frame.render_widget(
            Paragraph::new(msg).style(Style::default().fg(theme.muted).bg(theme.canvas)),
            content_area,
        );
        return;
    }

    let search_opt = if app.response_search.is_empty() {
        None
    } else {
        Some(app.response_search.as_str())
    };

    let lines: Vec<Line<'static>> = if let Some(highlighted) =
        highlight_json_lines(raw_bytes, app.response_pretty, theme, search_opt)
    {
        highlighted
            .into_iter()
            .enumerate()
            .map(|(i, mut line)| {
                line.spans.insert(
                    0,
                    Span::styled(format!("{:>4}  ", i + 1), Style::default().fg(theme.muted)),
                );
                line
            })
            .collect()
    } else if let Ok(text) = std::str::from_utf8(raw_bytes) {
        let safe = sanitize_terminal_text(text);
        safe.lines()
            .enumerate()
            .map(|(i, l)| {
                Line::from(vec![
                    Span::styled(format!("{:>4}  ", i + 1), Style::default().fg(theme.muted)),
                    Span::styled(l.to_string(), Style::default().fg(theme.foreground)),
                ])
            })
            .collect()
    } else {
        render_binary_preview_lines(raw_bytes, theme)
    };

    let mut paragraph = Paragraph::new(lines)
        .style(Style::default().bg(theme.canvas))
        .scroll((
            app.response_scroll.min(u16::MAX as usize) as u16,
            app.response_hscroll.min(u16::MAX as usize) as u16,
        ));
    if app.response_wrap {
        paragraph = paragraph.wrap(Wrap { trim: false });
    }
    frame.render_widget(paragraph, content_area);
}

fn render_binary_preview_lines(
    bytes: &[u8],
    theme: &crate::tui::theme::Theme,
) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled(
            format!(
                "Binary response payload ({}) — press `x` to export raw bytes to a file.",
                format_bytes(bytes.len() as u64)
            ),
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    let max_preview = bytes.len().min(512);
    for (row_idx, chunk) in bytes[..max_preview].chunks(16).enumerate() {
        let offset = row_idx * 16;
        let hex: String = chunk
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let ascii: String = chunk
            .iter()
            .map(|&b| {
                if (0x20..=0x7e).contains(&b) {
                    b as char
                } else {
                    '.'
                }
            })
            .collect();
        lines.push(Line::from(vec![
            Span::styled(format!("{offset:08x}  "), Style::default().fg(theme.muted)),
            Span::styled(
                format!("{hex:<47}  "),
                Style::default().fg(theme.syntax_number),
            ),
            Span::styled(ascii, Style::default().fg(theme.foreground)),
        ]));
    }
    if bytes.len() > max_preview {
        lines.push(Line::from(Span::styled(
            format!(
                "… ({} additional bytes omitted from preview)",
                bytes.len() - max_preview
            ),
            Style::default().fg(theme.muted),
        )));
    }
    lines
}

fn render_response_headers_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let rows = app.current_response_metadata_rows();
    if rows.is_empty() {
        let is_grpc = app.current_inspected_is_grpc();
        let msg = match &app.inspected_response {
            Some(InspectedResponse::Historical(d)) if !d.record.headers_retained => {
                if is_grpc {
                    "  Response metadata was not retained (history.store_headers = false by default)."
                } else {
                    "  Response headers were not retained (history.store_headers = false by default)."
                }
            }
            _ => {
                if is_grpc {
                    "  No response metadata or trailers available."
                } else {
                    "  No response headers available."
                }
            }
        };
        frame.render_widget(
            Paragraph::new(msg).style(Style::default().fg(theme.muted).bg(theme.canvas)),
            area,
        );
        return;
    }

    let focused = app.focused_panel == Panel::Response;
    let sel = app
        .response_header_selected
        .min(rows.len().saturating_sub(1));
    let vh = area.height as usize;
    let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };

    let items: Vec<ListItem<'_>> = rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(vh.max(1))
        .map(|(i, row)| {
            let is_sel = focused && i == sel;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            if row.is_section_header {
                return ListItem::new(Line::from(Span::styled(
                    format!(" {}", sanitize_terminal_inline(&row.name)),
                    Style::default()
                        .fg(theme.accent)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                )));
            }
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<24}", sanitize_terminal_inline(&row.name)),
                    Style::default().fg(theme.syntax_key).bg(bg),
                ),
                Span::styled(
                    sanitize_terminal_inline(&row.value),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
            ]))
        })
        .collect();
    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        area,
    );
}

fn render_response_stats_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let rows: Vec<(&str, String)> = match &app.inspected_response {
        Some(InspectedResponse::Live(id)) => {
            let Some(exec) = app.executions.get(id) else {
                return;
            };
            let mut list = vec![
                ("Execution ID", exec.snapshot.id.clone()),
                (
                    "Protocol",
                    if exec.is_grpc() {
                        "gRPC".to_string()
                    } else {
                        "HTTP".to_string()
                    },
                ),
                (
                    "Endpoint",
                    format!("{} {}", exec.snapshot.method, exec.snapshot.sanitized_url),
                ),
                ("Environment", exec.snapshot.environment.clone()),
                ("Transport", format!("{:?}", exec.snapshot.transport)),
                ("State", exec.phase.label().to_string()),
            ];
            if exec.is_grpc() {
                list.push((
                    "gRPC Status",
                    exec.display_status().unwrap_or_else(|| "-".into()),
                ));
                if let Some(msg) = exec
                    .grpc_message
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                {
                    list.push(("gRPC Message", msg.to_string()));
                }
                if let Some(http_code) = exec.status {
                    list.push(("HTTP Transport", http_code.to_string()));
                }
                list.push((
                    "Metadata / Trailers",
                    format!(
                        "{} initial, {} trailers",
                        exec.response_headers.len(),
                        exec.response_trailers.len()
                    ),
                ));
            } else {
                list.push((
                    "HTTP Status",
                    exec.status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "-".into()),
                ));
            }
            list.extend([
                (
                    "HTTP Version",
                    exec.http_version.clone().unwrap_or_else(|| "-".into()),
                ),
                (
                    "Time to headers",
                    exec.headers_ms
                        .map(|m| format!("{m} ms"))
                        .unwrap_or_else(|| "-".into()),
                ),
                ("Total duration", format!("{} ms", exec.elapsed_ms())),
                (
                    "Bytes received",
                    format!(
                        "{} ({} B)",
                        format_bytes(exec.received_bytes),
                        exec.received_bytes
                    ),
                ),
                (
                    "Bytes retained",
                    format!(
                        "{} ({} B){}",
                        format_bytes(exec.retained_body.len() as u64),
                        exec.retained_body.len(),
                        if exec.body_truncated {
                            " [TRUNCATED]"
                        } else {
                            ""
                        }
                    ),
                ),
            ]);
            if !exec.is_grpc() {
                list.push((
                    "SSE stream",
                    if exec.is_sse {
                        format!(
                            "yes ({} events retained, {} dropped)",
                            exec.sse_events.len(),
                            exec.sse_dropped_events
                        )
                    } else {
                        "no".into()
                    },
                ));
            }
            list.extend([
                (
                    "Temporary overrides",
                    if exec.snapshot.had_overrides {
                        "yes (in-memory only)".into()
                    } else {
                        "no".into()
                    },
                ),
                (
                    "History persisted",
                    if exec.persisted {
                        "yes".into()
                    } else if let Some(w) = &exec.persistence_warning {
                        format!("no ({w})")
                    } else {
                        "pending / disabled".into()
                    },
                ),
            ]);
            list
        }
        Some(InspectedResponse::Historical(detail)) => {
            let rec = &detail.record;
            vec![
                ("Execution ID", rec.id.clone()),
                ("Endpoint", format!("{} {}", rec.method, rec.sanitized_url)),
                ("Source", rec.source_path.clone()),
                ("Environment", rec.environment.clone()),
                ("Transport", rec.transport.clone()),
                ("Started", rec.started_at.clone()),
                (
                    "Completed",
                    rec.completed_at.clone().unwrap_or_else(|| "-".into()),
                ),
                ("State", rec.completion_state.as_str().to_string()),
                (
                    if rec.protocol == crate::protocol::Protocol::Grpc {
                        "gRPC Status"
                    } else {
                        "HTTP Status"
                    },
                    rec.display_status(),
                ),
                (
                    "HTTP Version",
                    rec.http_version.clone().unwrap_or_else(|| "-".into()),
                ),
                (
                    "Time to headers",
                    rec.headers_ms
                        .map(|m| format!("{m} ms"))
                        .unwrap_or_else(|| "-".into()),
                ),
                (
                    "Total duration",
                    rec.total_ms
                        .map(|m| format!("{m} ms"))
                        .unwrap_or_else(|| "-".into()),
                ),
                (
                    "Bytes received",
                    format!(
                        "{} ({} B)",
                        format_bytes(rec.received_bytes),
                        rec.received_bytes
                    ),
                ),
                (
                    "Request body",
                    rec.request_body_state.display_label().to_string(),
                ),
                (
                    "Response body",
                    rec.response_body_state.display_label().to_string(),
                ),
            ]
        }
        Some(InspectedResponse::LoadBenchmark(_)) | None => {
            frame.render_widget(
                Paragraph::new("  No execution statistics to display.")
                    .style(Style::default().fg(theme.muted).bg(theme.canvas)),
                area,
            );
            return;
        }
    };

    let lines: Vec<Line<'_>> = rows
        .into_iter()
        .skip(app.response_scroll)
        .map(|(k, v)| {
            Line::from(vec![
                Span::styled(format!("  {k:<20} "), Style::default().fg(theme.muted)),
                Span::styled(
                    sanitize_terminal_inline(&v),
                    Style::default().fg(theme.foreground),
                ),
            ])
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.canvas)),
        area,
    );
}

fn render_response_tests_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let Some(summary) = app.current_inspected_assertions() else {
        let example_assert = if app.current_inspected_is_grpc() {
            "# @assert status == OK"
        } else {
            "# @assert status == 200"
        };
        frame.render_widget(
            Paragraph::new(format!(
                "  No `# @assert` assertions evaluated for this response.\n  Add `{example_assert}` in the Request `Tests` tab or .http file."
            ))
            .style(Style::default().fg(theme.muted).bg(theme.canvas))
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    };

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(1)])
        .split(area);

    let overall_color = if summary.all_passed() {
        theme.success
    } else {
        theme.error
    };
    let overall_label = if summary.all_passed() {
        format!(
            "  PASS  {}/{} assertions passed",
            summary.passed, summary.total
        )
    } else {
        format!(
            "  FAIL  {}/{} passed, {} failed",
            summary.passed, summary.total, summary.failed
        )
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            overall_label,
            Style::default()
                .fg(overall_color)
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.canvas)),
        split[0],
    );

    let focused = app.focused_panel == Panel::Response;
    let sel = app
        .response_tests_selected
        .min(summary.results.len().saturating_sub(1));
    let vh = split[1].height as usize;
    let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };

    let items: Vec<ListItem<'_>> = summary
        .results
        .iter()
        .enumerate()
        .skip(scroll)
        .take(vh.max(1))
        .map(|(i, res)| {
            let is_sel = focused && i == sel;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            let (badge, badge_color) = if res.ok {
                ("[PASS]", theme.success)
            } else {
                ("[FAIL]", theme.error)
            };
            let mut spans = vec![
                Span::styled(
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{badge} "),
                    Style::default()
                        .fg(badge_color)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    sanitize_terminal_inline(&res.expr),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
            ];
            if !res.ok {
                let detail = res.message.clone().unwrap_or_else(|| {
                    format!("got {}", res.actual.as_deref().unwrap_or("<missing>"))
                });
                spans.push(Span::styled(
                    format!("  — {}", sanitize_terminal_inline(&detail)),
                    Style::default().fg(theme.warning).bg(bg),
                ));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        split[1],
    );
}

fn render_response_history_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    if app.request_history_rows.is_empty() {
        frame.render_widget(
            Paragraph::new("  No persisted execution history for this request yet.")
                .style(Style::default().fg(theme.muted).bg(theme.canvas)),
            area,
        );
        return;
    }

    let focused = app.focused_panel == Panel::Response;
    let sel = app
        .request_history_selected
        .min(app.request_history_rows.len().saturating_sub(1));
    let vh = area.height as usize;
    let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };

    let items: Vec<ListItem<'_>> = app
        .request_history_rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(vh.max(1))
        .map(|(i, rec)| {
            let is_sel = focused && i == sel;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            let (status_str, status_color) = match rec.protocol {
                crate::protocol::Protocol::Grpc => match rec.grpc_status {
                    Some(0) => ("OK ".to_string(), theme.success),
                    Some(c) => (format!("g{c:<2}"), theme.error),
                    None => ("---".to_string(), theme.error),
                },
                crate::protocol::Protocol::Http => (
                    rec.status
                        .map(|s| format!("{s:<3}"))
                        .unwrap_or_else(|| "---".into()),
                    rec.status
                        .map(|s| theme.status_color(s))
                        .unwrap_or(theme.error),
                ),
            };
            let dur = rec
                .total_ms
                .map(|m| format!("{m:>5}ms"))
                .unwrap_or_else(|| "    - ".into());
            let rel_time = format_relative_timestamp(&rec.started_at);
            let body_tag = rec.response_body_state.as_str();
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{status_str} "),
                    Style::default()
                        .fg(status_color)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{dur}  "),
                    Style::default().fg(theme.foreground).bg(bg),
                ),
                Span::styled(
                    format!("{:<10} ", sanitize_terminal_inline(&rec.environment)),
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<11} ", rec.completion_state.as_str()),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(
                    format!("{rel_time:<10} "),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(
                    format!("[{body_tag}]"),
                    Style::default().fg(theme.muted).bg(bg),
                ),
            ]))
        })
        .collect();

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        area,
    );
}

fn render_response_events_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let Some(exec) = app.current_inspected_live() else {
        frame.render_widget(
            Paragraph::new("  No active SSE stream selected.")
                .style(Style::default().fg(theme.muted).bg(theme.canvas)),
            area,
        );
        return;
    };

    let banner_line = {
        let mut parts = vec![
            Span::styled(
                format!(" {} ", exec.phase.label()),
                Style::default()
                    .fg(if exec.phase == ExecutionPhase::Streaming {
                        theme.streaming
                    } else if exec.phase == ExecutionPhase::Cancelled {
                        theme.warning
                    } else {
                        theme.success
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "· {} · {} · {} rx",
                    exec.http_version.as_deref().unwrap_or("HTTP"),
                    format_duration_clock(exec.elapsed_ms()),
                    format_bytes(exec.received_bytes)
                ),
                Style::default().fg(theme.foreground),
            ),
        ];
        if app.sse_display_paused {
            parts.push(Span::styled(
                " · [DISPLAY PAUSED — stream live]",
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            ));
        } else if app.sse_follow_tail {
            parts.push(Span::styled(
                " · [FOLLOW]",
                Style::default().fg(theme.streaming),
            ));
        }
        if exec.sse_dropped_events > 0 {
            parts.push(Span::styled(
                format!(" · {} older dropped", exec.sse_dropped_events),
                Style::default().fg(theme.warning),
            ));
        }
        Line::from(parts)
    };

    let events = app.filtered_sse_events();
    let searching = matches!(app.active_input, Some((InputPurpose::EventSearch, _)));

    let top_rows = if searching || !app.sse_event_search.is_empty() {
        2
    } else {
        1
    };

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top_rows),
            Constraint::Percentage(55),
            Constraint::Min(3),
        ])
        .split(area);

    let mut header_lines = vec![banner_line];
    if searching || !app.sse_event_search.is_empty() {
        header_lines.push(Line::from(vec![
            Span::styled(" Event filter: ", Style::default().fg(theme.accent)),
            Span::styled(
                format!(
                    "{}{}",
                    sanitize_terminal_inline(&app.sse_event_search),
                    if searching { "_" } else { "" }
                ),
                Style::default().fg(theme.foreground),
            ),
        ]));
    }
    frame.render_widget(
        Paragraph::new(header_lines).style(Style::default().bg(theme.canvas)),
        split[0],
    );

    if events.is_empty() {
        let msg = if exec.phase == ExecutionPhase::Streaming {
            "  Waiting for events… (connection established; press `c` to cancel)"
        } else if !app.sse_event_search.is_empty() {
            "  No SSE events match the current filter."
        } else {
            "  Stream closed with no events."
        };
        frame.render_widget(
            Paragraph::new(msg).style(Style::default().fg(theme.muted).bg(theme.canvas)),
            split[1],
        );
        return;
    }

    let sel = app.sse_event_selected.min(events.len().saturating_sub(1));
    let vh = split[1].height as usize;
    let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };

    let items: Vec<ListItem<'_>> = events
        .iter()
        .enumerate()
        .skip(scroll)
        .take(vh.max(1))
        .map(|(i, ev)| {
            let is_sel = i == sel;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            let clock = format_duration_clock(ev.elapsed_ms);
            let id_str = ev.id.as_deref().unwrap_or("-");
            let preview_raw = sanitize_terminal_inline(&ev.data);
            let preview: String = preview_raw.chars().take(60).collect();
            let inc_tag = if ev.incomplete { " [INCOMPLETE]" } else { "" };

            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{clock}  "),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(
                    format!("{:<18} ", sanitize_terminal_inline(&ev.event_type)),
                    Style::default()
                        .fg(theme.streaming)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<8} ", sanitize_terminal_inline(id_str)),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(
                    format!("{preview}{inc_tag}"),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
            ]))
        })
        .collect();
    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        split[1],
    );

    // Selected event detail pane
    if let Some(ev) = events.get(sel) {
        let detail_block = panel_block(
            format!(
                "SELECTED EVENT #{} · {} {}",
                ev.sequence,
                sanitize_terminal_inline(&ev.event_type),
                if ev.incomplete { "[INCOMPLETE]" } else { "" }
            ),
            false,
            theme,
        );
        let detail_inner = detail_block.inner(split[2]);
        frame.render_widget(detail_block, split[2]);

        let lines =
            if let Some(json_lines) = highlight_json_lines(ev.data.as_bytes(), true, theme, None) {
                json_lines
            } else {
                let safe = sanitize_terminal_text(&ev.data);
                safe.lines()
                    .map(|l| {
                        Line::from(Span::styled(
                            l.to_string(),
                            Style::default().fg(theme.foreground),
                        ))
                    })
                    .collect()
            };
        frame.render_widget(
            Paragraph::new(lines).wrap(Wrap { trim: false }),
            detail_inner,
        );
    }
}
