use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph, Tabs, Wrap};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::app::workspace::RequestValidationState;
use crate::redact::{is_sensitive_name, redact_header_value};
use crate::tui::action::{InputPurpose, Panel, RequestTab};
use crate::tui::app::{TreeRow, TuiApp};
use crate::tui::file_picker::{
    MultipartFieldKind, detect_standalone_body_include, guess_mime_type,
    is_simplified_multipart_block, parse_simplified_multipart_fields, resolve_upload_file_info,
};
use crate::tui::syntax::{detect_body_syntax, highlight_body_lines, highlight_http_source_lines};
use crate::tui::views::{format_bytes, panel_block};

pub fn render_workspace_sidebar(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let focused = app.focused_panel == Panel::Workspace;

    let mut title = String::from("WORKSPACE");
    if app.workspace_loading {
        title.push_str(" [INDEXING…]");
    }
    if app.favorites_only {
        title.push_str(" [FAVS]");
    }
    if app.zoomed_panel == Some(Panel::Workspace) {
        title.push_str(" [ZOOM · z restore]");
    }
    if !app.workspace_search.is_empty() {
        title.push_str(&format!(
            " /{}",
            sanitize_terminal_inline(&app.workspace_search)
        ));
    }

    let block = panel_block(title, focused, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let searching = matches!(app.active_input, Some((InputPurpose::WorkspaceSearch, _)));
    let list_area = if searching && inner.height > 2 {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(1)])
            .split(inner);
        let search_line = Line::from(vec![
            Span::styled(
                "/",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{}_", sanitize_terminal_inline(&app.workspace_search)),
                Style::default().fg(theme.foreground),
            ),
        ]);
        frame.render_widget(Paragraph::new(search_line), split[0]);
        split[1]
    } else {
        inner
    };

    if app.tree_rows.is_empty() {
        let msg = if app.workspace_loading {
            "Indexing workspace files…"
        } else if !app.workspace_search.is_empty() {
            "No requests match filter."
        } else if app.favorites_only {
            "No favorite requests yet.\nPress * on a request to star it."
        } else {
            "No .http / .rest files\nin this workspace."
        };
        frame.render_widget(
            Paragraph::new(msg)
                .style(Style::default().fg(theme.muted))
                .wrap(Wrap { trim: false }),
            list_area,
        );
        return;
    }

    let visible_height = list_area.height as usize;
    let scroll_offset = if visible_height > 0 && app.tree_selected >= visible_height {
        app.tree_selected - visible_height + 1
    } else {
        0
    };

    let items: Vec<ListItem<'_>> = app
        .tree_rows
        .iter()
        .enumerate()
        .skip(scroll_offset)
        .take(visible_height.max(1))
        .map(|(idx, row)| {
            let is_cursor = idx == app.tree_selected;
            let row_bg = if is_cursor {
                theme.selection_background
            } else {
                theme.background
            };
            let marker = if is_cursor { ">" } else { " " };

            match row {
                TreeRow::Directory {
                    rel_path,
                    expanded,
                    doc_count,
                } => {
                    let caret = if *expanded { "v" } else { ">" };
                    Line::from(vec![
                        Span::styled(
                            format!("{marker}{caret} {}/ ", sanitize_terminal_inline(rel_path)),
                            Style::default()
                                .fg(if is_cursor {
                                    theme.selection_foreground
                                } else {
                                    theme.accent
                                })
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("({doc_count})"),
                            Style::default().fg(theme.muted).bg(row_bg),
                        ),
                    ])
                }
                TreeRow::Document {
                    display_name,
                    expanded,
                    request_count,
                    has_error,
                    ..
                } => {
                    let caret = if *expanded { "v" } else { ">" };
                    let err_tag = if *has_error { " !" } else { "" };
                    Line::from(vec![
                        Span::styled(
                            format!(
                                "{marker} {caret} {}",
                                sanitize_terminal_inline(display_name)
                            ),
                            Style::default()
                                .fg(if is_cursor {
                                    theme.selection_foreground
                                } else {
                                    theme.foreground
                                })
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(" ({request_count}){err_tag}"),
                            Style::default()
                                .fg(if *has_error { theme.error } else { theme.muted })
                                .bg(row_bg),
                        ),
                    ])
                }
                TreeRow::Request {
                    stable_id,
                    method,
                    label,
                    ..
                } => {
                    let is_active_req = app.selected_request_id.as_deref() == Some(stable_id);
                    let is_fav = app.favorite_request_ids.contains(stable_id);
                    let is_running = app
                        .request_latest_exec
                        .get(stable_id)
                        .and_then(|eid| app.executions.get(eid))
                        .is_some_and(|e| e.phase.is_active());
                    let validation = app
                        .workspace
                        .as_ref()
                        .and_then(|w| w.find_request(stable_id))
                        .map(|(_, r)| &r.validation);
                    let status_sigil = if is_running {
                        ("~", theme.streaming)
                    } else if matches!(validation, Some(RequestValidationState::Unsupported { .. }))
                    {
                        ("!", theme.warning)
                    } else if is_fav {
                        ("*", theme.warning)
                    } else {
                        (" ", theme.muted)
                    };

                    let short_method = match method.as_str() {
                        "DELETE" => "DEL ",
                        "OPTIONS" => "OPT ",
                        "PATCH" => "PTCH",
                        other => other,
                    };
                    let padded_method = format!("{short_method:<4}");
                    let label_fg = if is_cursor {
                        theme.selection_foreground
                    } else if is_active_req {
                        theme.accent
                    } else {
                        theme.foreground
                    };
                    let label_mod = if is_active_req || is_cursor {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    };

                    Line::from(vec![
                        Span::styled(
                            format!("{marker} "),
                            Style::default().fg(theme.accent).bg(row_bg),
                        ),
                        Span::styled(
                            status_sigil.0,
                            Style::default().fg(status_sigil.1).bg(row_bg),
                        ),
                        Span::styled(
                            format!(" {padded_method} "),
                            Style::default()
                                .fg(theme.method_color(method))
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            sanitize_terminal_inline(label),
                            Style::default()
                                .fg(label_fg)
                                .bg(row_bg)
                                .add_modifier(label_mod),
                        ),
                    ])
                }
            }
        })
        .map(ListItem::new)
        .collect();

    frame.render_widget(List::new(items), list_area);
}

pub fn render_request_inspector(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let focused = app.focused_panel == Panel::Request;

    let mut title = match app.selected_override() {
        Some(ov) if !ov.is_empty() => {
            if app.selected_override_is_stale() {
                format!("REQUEST [{} OVERRIDE(S) · STALE]", ov.override_count())
            } else {
                format!("REQUEST [{} TEMP OVERRIDE(S)]", ov.override_count())
            }
        }
        _ => "REQUEST".to_string(),
    };
    if app.zoomed_panel == Some(Panel::Request) {
        title.push_str(" [ZOOM · z restore]");
    }

    let block = panel_block(title, focused, theme);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some((doc, req)) = app.selected_request() else {
        let empty = Paragraph::new("Select a request in the Workspace panel to inspect it.\nBrowsing never sends HTTP requests.")
            .style(Style::default().fg(theme.muted))
            .wrap(Wrap { trim: false });
        frame.render_widget(empty, inner);
        return;
    };

    let eff_block = app
        .effective_selected_block()
        .unwrap_or_else(|| req.block.clone());

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    // Request summary line: METHOD URL (template) + source loc
    let summary_line = Line::from(vec![
        Span::styled(
            format!(" {} ", eff_block.method),
            Style::default()
                .fg(theme.method_color(&eff_block.method))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            sanitize_terminal_inline(&eff_block.url),
            Style::default()
                .fg(theme.foreground)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  ({}:{})",
                sanitize_terminal_inline(&doc.rel_path),
                req.identity.source_line
            ),
            Style::default().fg(theme.muted),
        ),
    ]);
    frame.render_widget(Paragraph::new(summary_line), layout[0]);

    // Tabs row
    let tab_titles: Vec<Line<'_>> = RequestTab::ALL
        .iter()
        .map(|t| Line::from(t.title()))
        .collect();
    let selected_tab_idx = RequestTab::ALL
        .iter()
        .position(|t| *t == app.request_tab)
        .unwrap_or(0);
    let tabs = Tabs::new(tab_titles)
        .select(selected_tab_idx)
        .style(Style::default().fg(theme.muted))
        .highlight_style(
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )
        .divider(" | ");
    frame.render_widget(tabs, layout[1]);

    let content_area = layout[2];

    // If static validation found an unsupported feature, show clear actionable banner on top
    let body_area = match &req.validation {
        RequestValidationState::Unsupported {
            line,
            feature,
            detail,
        } if content_area.height >= 4 => {
            let needs_curl = detail.contains("--transport curl");
            let action_hint = if needs_curl {
                "switch transport: `:` -> Switch transport (or `S` then `t`)"
            } else {
                "press `e` to edit externally"
            };
            let banner_h = if content_area.width < 90 { 3 } else { 2 };
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(banner_h), Constraint::Min(1)])
                .split(content_area);
            let warn = Paragraph::new(vec![
                Line::from(vec![
                    Span::styled(
                        " ! UNSUPPORTED: ",
                        Style::default()
                            .fg(theme.warning)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            "{}:{line} {}",
                            sanitize_terminal_inline(&doc.rel_path),
                            sanitize_terminal_inline(feature)
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(Span::styled(
                    format!("   {} ({action_hint})", sanitize_terminal_inline(detail)),
                    Style::default().fg(theme.muted),
                )),
            ])
            .wrap(Wrap { trim: false });
            frame.render_widget(warn, split[0]);
            split[1]
        }
        RequestValidationState::Warning { message } if content_area.height >= 3 => {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(content_area);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        " ! WARNING: ",
                        Style::default()
                            .fg(theme.warning)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        sanitize_terminal_inline(message),
                        Style::default().fg(theme.muted),
                    ),
                ])),
                split[0],
            );
            split[1]
        }
        _ => content_area,
    };

    match app.request_tab {
        RequestTab::Params => render_params_tab(frame, body_area, app),
        RequestTab::Headers => render_headers_tab(frame, body_area, app),
        RequestTab::Body => render_body_tab(frame, body_area, app, doc, &eff_block),
        RequestTab::Variables => render_variables_tab(frame, body_area, app),
        RequestTab::Preview => render_preview_tab(frame, body_area, app),
        RequestTab::Source => render_source_tab(frame, body_area, app, doc, req),
    }
}

fn render_params_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let params = app.display_query_params();
    if params.is_empty() {
        frame.render_widget(
            Paragraph::new("No query parameters. Press `a` to add a temporary parameter override.")
                .style(Style::default().fg(theme.muted)),
            area,
        );
        return;
    }

    let focused = app.focused_panel == Panel::Request;
    let selected = app.req_row_selected.min(params.len().saturating_sub(1));
    let items: Vec<ListItem<'_>> = params
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let is_sel = focused && i == selected;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.background
            };
            let display_val = if (is_sensitive_name(&p.key)
                || crate::redact::looks_like_credential(&p.value))
                && !app.req_reveal_secrets
            {
                "••••••••".to_string()
            } else {
                sanitize_terminal_inline(&p.value)
            };
            let toggle_box = if p.enabled { "[x] " } else { "[ ] " };
            let key_fg = if !p.enabled {
                theme.muted
            } else {
                theme.syntax_key
            };
            let val_fg = if is_sel {
                theme.selection_foreground
            } else if !p.enabled {
                theme.muted
            } else {
                theme.foreground
            };
            let badge = if !p.enabled {
                " [Disabled]"
            } else if p.modified {
                " [Modified]"
            } else {
                ""
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "> " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    toggle_box,
                    Style::default()
                        .fg(if p.enabled {
                            theme.success
                        } else {
                            theme.muted
                        })
                        .bg(bg),
                ),
                Span::styled(
                    format!("{:<18}", sanitize_terminal_inline(&p.key)),
                    Style::default()
                        .fg(key_fg)
                        .bg(bg)
                        .add_modifier(if p.enabled {
                            Modifier::BOLD
                        } else {
                            Modifier::CROSSED_OUT
                        }),
                ),
                Span::styled(" ", Style::default().bg(bg)),
                Span::styled(display_val, Style::default().fg(val_fg).bg(bg)),
                Span::styled(badge, Style::default().fg(theme.warning).bg(bg)),
            ]))
        })
        .collect();

    frame.render_widget(List::new(items), area);
}

fn render_headers_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let rows = app.display_headers();

    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new("No headers declared. Press `a` to add a temporary header override.")
                .style(Style::default().fg(theme.muted)),
            area,
        );
        return;
    }

    let focused = app.focused_panel == Panel::Request;
    let selected = app.req_row_selected.min(rows.len().saturating_sub(1));
    let items: Vec<ListItem<'_>> = rows
        .iter()
        .enumerate()
        .map(|(i, (name, val, origin, enabled))| {
            let is_sel = focused && i == selected;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.background
            };
            let display_val = if app.req_reveal_secrets {
                sanitize_terminal_inline(val)
            } else {
                sanitize_terminal_inline(&redact_header_value(name, val))
            };
            let toggle_box = if *enabled { "[x] " } else { "[ ] " };
            let origin_color = if !*enabled {
                theme.warning
            } else {
                match *origin {
                    "override" => theme.warning,
                    "env" | "shared" => theme.muted,
                    _ => theme.accent,
                }
            };
            let tag = if *enabled {
                format!("  [{origin}]")
            } else {
                format!("  [{origin} · Disabled]")
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "> " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    toggle_box,
                    Style::default()
                        .fg(if *enabled { theme.success } else { theme.muted })
                        .bg(bg),
                ),
                Span::styled(
                    format!("{:<20}", sanitize_terminal_inline(name)),
                    Style::default()
                        .fg(if *enabled {
                            theme.syntax_key
                        } else {
                            theme.muted
                        })
                        .bg(bg)
                        .add_modifier(if *enabled {
                            Modifier::empty()
                        } else {
                            Modifier::CROSSED_OUT
                        }),
                ),
                Span::styled(
                    display_val,
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else if !*enabled {
                            theme.muted
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
                Span::styled(tag, Style::default().fg(origin_color).bg(bg)),
            ]))
        })
        .collect();

    frame.render_widget(List::new(items), area);
}

fn render_preview_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let Some(preview) = app.resolved_preview_for_selected() else {
        frame.render_widget(
            Paragraph::new("Select a request to preview its resolved parameters.")
                .style(Style::default().fg(theme.muted)),
            area,
        );
        return;
    };

    let mut lines: Vec<Line<'_>> = Vec::new();
    let secret_badge = if app.req_reveal_secrets {
        "REVEALED"
    } else {
        "MASKED (v reveal)"
    };
    lines.push(Line::from(vec![
        Span::styled(
            " Resolved Preview ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("· non-mutating · secrets {secret_badge} · C copy cURL"),
            Style::default().fg(theme.muted),
        ),
    ]));

    if let Some(err) = &preview.error {
        lines.push(Line::from(vec![
            Span::styled(
                " ! ",
                Style::default()
                    .fg(theme.error)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                sanitize_terminal_inline(err),
                Style::default().fg(theme.error),
            ),
        ]));
    }
    if !preview.pending_prereqs.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(
                " Chain prereqs: ",
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                sanitize_terminal_inline(&preview.pending_prereqs.join(" -> ")),
                Style::default().fg(theme.foreground),
            ),
        ]));
    }
    if !preview.prompt_vars.is_empty() {
        let names = preview
            .prompt_vars
            .iter()
            .map(|p| {
                if p.is_secret {
                    format!("{} (secret)", p.var_name)
                } else {
                    p.var_name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(Line::from(vec![
            Span::styled(" Prompts: ", Style::default().fg(theme.accent)),
            Span::styled(
                sanitize_terminal_inline(&names),
                Style::default().fg(theme.muted),
            ),
        ]));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled(
            format!(" {} ", preview.method),
            Style::default()
                .fg(theme.method_color(&preview.method))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            sanitize_terminal_inline(&preview.url),
            Style::default()
                .fg(theme.foreground)
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    if !preview.headers.is_empty() {
        lines.push(Line::from(""));
        for (k, v) in &preview.headers {
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {}: ", sanitize_terminal_inline(k)),
                    Style::default().fg(theme.syntax_key),
                ),
                Span::styled(
                    sanitize_terminal_inline(v),
                    Style::default().fg(theme.foreground),
                ),
            ]));
        }
    }

    if !preview.assertions.is_empty() || preview.redirect.is_some() || preview.jq_filter.is_some() {
        lines.push(Line::from(""));
        if !preview.assertions.is_empty() {
            lines.push(Line::from(Span::styled(
                format!(" Assertions: {} configured", preview.assertions.len()),
                Style::default().fg(theme.accent),
            )));
        }
        if let Some(r) = &preview.redirect {
            lines.push(Line::from(Span::styled(
                format!(" Export: {}", sanitize_terminal_inline(r)),
                Style::default().fg(theme.accent),
            )));
        }
        if let Some(jq) = &preview.jq_filter {
            lines.push(Line::from(Span::styled(
                format!(" Post jq: {}", sanitize_terminal_inline(jq)),
                Style::default().fg(theme.accent),
            )));
        }
    }

    if preview.body_bytes > 0 {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            format!(" Body ({} bytes):", preview.body_bytes),
            Style::default().fg(theme.muted),
        )));
        let ct = preview
            .headers
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .map(|(_, v)| v.as_str());
        let syntax = detect_body_syntax(ct, &preview.body_preview);
        for mut hl in highlight_body_lines(&preview.body_preview, syntax, theme) {
            hl.spans.insert(0, Span::raw(" "));
            lines.push(hl);
        }
    }

    let para = Paragraph::new(lines)
        .scroll((app.req_preview_scroll.min(u16::MAX as usize) as u16, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(para, area);
}

fn render_body_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &TuiApp,
    doc: &crate::app::workspace::WorkspaceDocument,
    eff_block: &crate::document::RequestBlock,
) {
    let theme = &app.theme;
    let base_dir = doc
        .abs_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    // 1. Structured Multipart Form-Data view for ergonomic upload inspection & file picking
    if is_simplified_multipart_block(eff_block) {
        let fields = parse_simplified_multipart_fields(&eff_block.body);
        if !fields.is_empty() {
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(area);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        format!(" [Multipart · {} field(s)] ", fields.len()),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "Enter/f: pick upload file · a: add file · i/Ctrl-e: raw body editor",
                        Style::default().fg(theme.muted),
                    ),
                ])),
                split[0],
            );

            let focused = app.focused_panel == Panel::Request;
            let selected = app.req_row_selected.min(fields.len().saturating_sub(1));
            let items: Vec<ListItem<'_>> = fields
                .iter()
                .enumerate()
                .map(|(i, row)| {
                    let is_sel = focused && i == selected;
                    let bg = if is_sel {
                        theme.selection_background
                    } else {
                        theme.background
                    };
                    let marker = if is_sel { "> " } else { "  " };
                    match &row.kind {
                        MultipartFieldKind::Text { value } => ListItem::new(Line::from(vec![
                            Span::styled(marker, Style::default().fg(theme.accent).bg(bg)),
                            Span::styled("[TEXT] ", Style::default().fg(theme.muted).bg(bg)),
                            Span::styled(
                                format!("{:<16}", sanitize_terminal_inline(&row.name)),
                                Style::default()
                                    .fg(theme.syntax_key)
                                    .bg(bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(" = ", Style::default().fg(theme.muted).bg(bg)),
                            Span::styled(
                                sanitize_terminal_inline(value),
                                Style::default()
                                    .fg(if is_sel {
                                        theme.selection_foreground
                                    } else {
                                        theme.syntax_string
                                    })
                                    .bg(bg),
                            ),
                        ])),
                        MultipartFieldKind::File { raw, path, mime } => {
                            let (resolved, size_opt) = resolve_upload_file_info(&base_dir, path);
                            let detected_mime = mime
                                .as_deref()
                                .unwrap_or_else(|| guess_mime_type(&resolved));
                            let (status_badge, status_color) = match size_opt {
                                Some(sz) => (format!("  ✓ {}", format_bytes(sz)), theme.success),
                                None if path.contains("{{") => {
                                    ("  [template]".to_string(), theme.accent)
                                }
                                None => ("  ✗ missing".to_string(), theme.error),
                            };
                            let kind_tag = if *raw { "[BIN ] " } else { "[FILE] " };
                            ListItem::new(Line::from(vec![
                                Span::styled(marker, Style::default().fg(theme.accent).bg(bg)),
                                Span::styled(
                                    kind_tag,
                                    Style::default()
                                        .fg(theme.warning)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    format!("{:<16}", sanitize_terminal_inline(&row.name)),
                                    Style::default()
                                        .fg(theme.syntax_key)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(" < ", Style::default().fg(theme.warning).bg(bg)),
                                Span::styled(
                                    sanitize_terminal_inline(path),
                                    Style::default()
                                        .fg(if is_sel {
                                            theme.selection_foreground
                                        } else {
                                            theme.syntax_string
                                        })
                                        .bg(bg),
                                ),
                                Span::styled(
                                    format!("  ({detected_mime})"),
                                    Style::default().fg(theme.muted).bg(bg),
                                ),
                                Span::styled(
                                    status_badge,
                                    Style::default().fg(status_color).bg(bg),
                                ),
                            ]))
                        }
                    }
                })
                .collect();
            frame.render_widget(List::new(items), split[1]);
            return;
        }
    }

    // 2. Standalone file include view (`< ./payload.json` or `<@ ./file.bin`)
    if let Some((raw, path)) = detect_standalone_body_include(eff_block) {
        let (resolved, size_opt) = resolve_upload_file_info(&base_dir, &path);
        let mime = guess_mime_type(&resolved);
        let mut lines: Vec<Line<'_>> = vec![
            Line::from(vec![
                Span::styled(
                    if raw {
                        " [RAW FILE INCLUDE <@] "
                    } else {
                        " [FILE INCLUDE <] "
                    },
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    "Enter/f: pick another file · i/Ctrl-e: in-TUI editor · u: reset",
                    Style::default().fg(theme.muted),
                ),
            ]),
            Line::from(vec![
                Span::styled("  Path: ", Style::default().fg(theme.syntax_key)),
                Span::styled(
                    sanitize_terminal_inline(&path),
                    Style::default()
                        .fg(theme.syntax_string)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("  ({mime})"), Style::default().fg(theme.muted)),
                match size_opt {
                    Some(sz) => Span::styled(
                        format!("  ✓ {}", format_bytes(sz)),
                        Style::default().fg(theme.success),
                    ),
                    None if path.contains("{{") => {
                        Span::styled("  [template path]", Style::default().fg(theme.accent))
                    }
                    None => Span::styled("  ✗ file not found", Style::default().fg(theme.error)),
                },
            ]),
        ];

        // Preview small UTF-8 included files with syntax highlighting
        if !raw
            && size_opt.is_some_and(|sz| sz <= 64 * 1024)
            && let Ok(contents) = std::fs::read_to_string(&resolved)
        {
            lines.push(Line::from(Span::styled(
                "  ─── File Preview ───",
                Style::default().fg(theme.muted),
            )));
            let syntax = detect_body_syntax(Some(mime), &contents);
            for (idx, mut hl) in highlight_body_lines(&contents, syntax, theme)
                .into_iter()
                .enumerate()
                .skip(app.req_body_scroll)
                .take(40)
            {
                hl.spans.insert(
                    0,
                    Span::styled(
                        format!("{:>4} | ", idx + 1),
                        Style::default().fg(theme.muted),
                    ),
                );
                lines.push(hl);
            }
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
        return;
    }

    // 3. Empty body prompt
    if eff_block.body.trim().is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "Empty request body.",
                    Style::default().fg(theme.muted),
                )),
                Line::from(Span::styled(
                    "Press Enter / Ctrl-e to open the in-TUI Body Editor, or `f` / Ctrl-o to attach a file.",
                    Style::default().fg(theme.muted),
                )),
            ])
            .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    // 4. Syntax-highlighted inline text body
    let syntax = detect_body_syntax(eff_block.header("content-type"), &eff_block.body);
    let mut lines: Vec<Line<'_>> = vec![Line::from(vec![
        Span::styled(
            format!(" [{}] ", syntax.label()),
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "Enter/Ctrl-e: in-TUI editor · f: attach file · u: reset override",
            Style::default().fg(theme.muted),
        ),
    ])];
    let highlighted = highlight_body_lines(&eff_block.body, syntax, theme);
    for (idx, mut hl) in highlighted
        .into_iter()
        .enumerate()
        .skip(app.req_body_scroll)
    {
        hl.spans.insert(
            0,
            Span::styled(
                format!("{:>4} | ", idx + 1),
                Style::default().fg(theme.muted),
            ),
        );
        lines.push(hl);
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn render_variables_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let vars = app.inspected_env.non_os_variables();
    if vars.is_empty() {
        frame.render_widget(
            Paragraph::new(format!(
                "No project/document variables for env '{}'. Press `E` to manage environments.",
                sanitize_terminal_inline(&app.active_env)
            ))
            .style(Style::default().fg(theme.muted)),
            area,
        );
        return;
    }

    let focused = app.focused_panel == Panel::Request;
    let selected = app.req_row_selected.min(vars.len().saturating_sub(1));
    let items: Vec<ListItem<'_>> = vars
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let is_sel = focused && i == selected;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.background
            };
            let val = sanitize_terminal_inline(&v.display_value(app.req_reveal_secrets));
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "> " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<20}", sanitize_terminal_inline(&v.name)),
                    Style::default().fg(theme.syntax_key).bg(bg),
                ),
                Span::styled(
                    format!("{:<28}", val),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
                Span::styled(
                    format!(" [{}]", v.source.short_label()),
                    Style::default().fg(theme.muted).bg(bg),
                ),
            ]))
        })
        .collect();
    frame.render_widget(List::new(items), area);
}

fn render_source_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &TuiApp,
    doc: &crate::app::workspace::WorkspaceDocument,
    req: &crate::app::workspace::WorkspaceRequest,
) {
    let theme = &app.theme;
    let start = req.block.start_line.saturating_sub(1);
    let end = req.block.end_line;
    let raw_lines: Vec<&str> = doc.raw_content.lines().collect();
    let snippet = raw_lines
        .get(start..end.min(raw_lines.len()))
        .unwrap_or(&[]);

    let all_lines = highlight_http_source_lines(snippet, start + 1, theme);
    let lines: Vec<Line<'_>> = all_lines.into_iter().skip(app.req_source_scroll).collect();

    frame.render_widget(Paragraph::new(lines), area);
}
