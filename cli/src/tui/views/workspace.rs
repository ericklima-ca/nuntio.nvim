use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph, Tabs, Wrap};

use crate::app::overrides::parse_url_query_params;
use crate::app::sanitize::{sanitize_terminal_inline, sanitize_terminal_text};
use crate::app::workspace::RequestValidationState;
use crate::redact::{is_sensitive_name, redact_header_value};
use crate::tui::action::{InputPurpose, Panel, RequestTab};
use crate::tui::app::{TreeRow, TuiApp};
use crate::tui::views::panel_block;

pub fn render_workspace_sidebar(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let focused = app.focused_panel == Panel::Workspace;

    let mut title = String::from("WORKSPACE");
    if app.favorites_only {
        title.push_str(" [FAVS]");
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
        let msg = if !app.workspace_search.is_empty() {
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

    let title = match app.selected_override() {
        Some(ov) if !ov.is_empty() => {
            if app.selected_override_is_stale() {
                format!("REQUEST [{} OVERRIDE(S) · STALE]", ov.override_count())
            } else {
                format!("REQUEST [{} TEMP OVERRIDE(S)]", ov.override_count())
            }
        }
        _ => "REQUEST".to_string(),
    };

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
            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(1)])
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
                    format!(
                        "   {} (press e to edit externally)",
                        sanitize_terminal_inline(detail)
                    ),
                    Style::default().fg(theme.muted),
                )),
            ]);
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
        RequestTab::Params => render_params_tab(frame, body_area, app, &eff_block.url),
        RequestTab::Headers => render_headers_tab(frame, body_area, app, doc, &eff_block),
        RequestTab::Body => render_body_tab(frame, body_area, app, &eff_block),
        RequestTab::Variables => render_variables_tab(frame, body_area, app),
        RequestTab::Source => render_source_tab(frame, body_area, app, doc, req),
    }
}

fn render_params_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp, url: &str) {
    let theme = &app.theme;
    let (_, params, _) = parse_url_query_params(url);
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
            let mod_badge = if p.modified { " [Modified]" } else { "" };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "> " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<20}", sanitize_terminal_inline(&p.key)),
                    Style::default()
                        .fg(theme.syntax_key)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ", Style::default().bg(bg)),
                Span::styled(
                    display_val,
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
                Span::styled(mod_badge, Style::default().fg(theme.warning).bg(bg)),
            ]))
        })
        .collect();

    frame.render_widget(List::new(items), area);
}

fn render_headers_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &TuiApp,
    doc: &crate::app::workspace::WorkspaceDocument,
    eff_block: &crate::document::RequestBlock,
) {
    let theme = &app.theme;
    // Combine inherited env default_headers + ### Shared headers + block headers with origin labels
    let mut rows: Vec<(String, String, &'static str)> = Vec::new();
    for h in &app.inspected_env.default_headers {
        rows.push((h.name.clone(), h.value.clone(), "env"));
    }
    if let Some(shared) = doc.parsed.shared_block() {
        for h in &shared.headers {
            rows.retain(|(k, _, _)| !k.eq_ignore_ascii_case(&h.name));
            rows.push((h.name.clone(), h.value.clone(), "shared"));
        }
    }
    let ov_headers = app.selected_override().map(|o| &o.header_overrides);
    for h in &eff_block.headers {
        let origin = if ov_headers.is_some_and(|m| m.contains_key(&h.name.to_ascii_lowercase())) {
            "override"
        } else {
            "block"
        };
        rows.retain(|(k, _, _)| !k.eq_ignore_ascii_case(&h.name));
        rows.push((h.name.clone(), h.value.clone(), origin));
    }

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
        .map(|(i, (name, val, origin))| {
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
            let origin_color = match *origin {
                "override" => theme.warning,
                "env" | "shared" => theme.muted,
                _ => theme.accent,
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "> " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<22}", sanitize_terminal_inline(name)),
                    Style::default().fg(theme.syntax_key).bg(bg),
                ),
                Span::styled(
                    display_val,
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
                Span::styled(
                    format!("  [{origin}]"),
                    Style::default().fg(origin_color).bg(bg),
                ),
            ]))
        })
        .collect();

    frame.render_widget(List::new(items), area);
}

fn render_body_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &TuiApp,
    eff_block: &crate::document::RequestBlock,
) {
    let theme = &app.theme;
    if eff_block.body.trim().is_empty() {
        frame.render_widget(
            Paragraph::new(
                "Empty request body. Press Enter or `a` to set a temporary body override.",
            )
            .style(Style::default().fg(theme.muted)),
            area,
        );
        return;
    }
    let safe = sanitize_terminal_text(&eff_block.body);
    let lines: Vec<Line<'_>> = safe
        .lines()
        .skip(app.req_body_scroll)
        .map(|l| {
            Line::from(Span::styled(
                l.to_string(),
                Style::default().fg(theme.foreground),
            ))
        })
        .collect();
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

    let lines: Vec<Line<'_>> = snippet
        .iter()
        .enumerate()
        .skip(app.req_source_scroll)
        .map(|(offset, text)| {
            let lnum = start + offset + 1;
            Line::from(vec![
                Span::styled(format!("{lnum:>4} | "), Style::default().fg(theme.muted)),
                Span::styled(
                    sanitize_terminal_inline(text),
                    Style::default().fg(theme.foreground),
                ),
            ])
        })
        .collect();

    frame.render_widget(Paragraph::new(lines), area);
}
