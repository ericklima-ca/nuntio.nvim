use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph, Wrap};

use crate::app::config::ConfigDiagnosticLevel;
use crate::app::history::format_relative_timestamp;
use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::action::InputPurpose;
use crate::tui::app::TuiApp;
use crate::tui::views::{format_bytes, panel_block};

pub fn render_environments_screen(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let cols = if area.width >= 76 {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(28), Constraint::Min(30)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(8), Constraint::Min(6)])
            .split(area)
    };

    // Left panel: discovered environments
    let prof_block = panel_block("ENVIRONMENTS", !app.env_focus_vars, theme);
    let prof_inner = prof_block.inner(cols[0]);
    frame.render_widget(prof_block, cols[0]);

    let prof_items: Vec<ListItem<'_>> = app
        .discovered_profiles
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let is_sel = !app.env_focus_vars && i == app.env_profile_selected;
            let is_active = p.name == app.active_env;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.elevated_surface
            };
            let marker = if is_active { "> " } else { "  " };
            let mut spans = vec![
                Span::styled(marker, Style::default().fg(theme.accent).bg(bg)),
                Span::styled(
                    format!("{:<14}", sanitize_terminal_inline(&p.name)),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else if is_active {
                            theme.accent
                        } else {
                            theme.foreground
                        })
                        .bg(bg)
                        .add_modifier(if is_active || is_sel {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
            ];
            if is_active {
                spans.push(Span::styled(
                    " Active",
                    Style::default().fg(theme.success).bg(bg),
                ));
            }
            if p.protected {
                spans.push(Span::styled(
                    " Protected",
                    Style::default()
                        .fg(theme.warning)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            ListItem::new(Line::from(spans)).style(Style::default().bg(bg))
        })
        .collect();
    frame.render_widget(List::new(prof_items), prof_inner);

    // Right panel: resolved variables with provenance + selected variable shadow details
    let right_split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(6)])
        .split(cols[1]);

    let vars = app.visible_env_vars();
    let var_title = format!(
        "RESOLVED VARIABLES ({}) · {} {}",
        vars.len(),
        sanitize_terminal_inline(&app.active_env),
        if app.env_reveal_secrets {
            "[REVEALED]"
        } else {
            "[MASKED]"
        }
    );
    let var_block = panel_block(var_title, app.env_focus_vars, theme);
    let var_inner = var_block.inner(right_split[0]);
    frame.render_widget(var_block, right_split[0]);

    if vars.is_empty() {
        frame.render_widget(
            Paragraph::new("No project/file variables defined for this profile.\nPress `a` to add a temporary session override or `o` to toggle OS env vars.")
                .style(Style::default().fg(theme.muted))
                .wrap(Wrap { trim: false }),
            var_inner,
        );
    } else {
        let sel = app.env_var_selected.min(vars.len().saturating_sub(1));
        let vh = var_inner.height as usize;
        let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };
        let items: Vec<ListItem<'_>> = vars
            .iter()
            .enumerate()
            .skip(scroll)
            .take(vh.max(1))
            .map(|(i, v)| {
                let is_sel = app.env_focus_vars && i == sel;
                let bg = if is_sel {
                    theme.selection_background
                } else {
                    theme.elevated_surface
                };
                let val_str = sanitize_terminal_inline(&v.display_value(app.env_reveal_secrets));
                let shadow = if v.overridden.is_empty() {
                    String::new()
                } else {
                    format!(" (+{} shadowed)", v.overridden.len())
                };
                ListItem::new(Line::from(vec![
                    Span::styled(
                        if is_sel { "> " } else { "  " },
                        Style::default().fg(theme.accent).bg(bg),
                    ),
                    Span::styled(
                        format!("{:<20}", sanitize_terminal_inline(&v.name)),
                        Style::default()
                            .fg(theme.syntax_key)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:<30}", val_str),
                        Style::default()
                            .fg(if is_sel {
                                theme.selection_foreground
                            } else if v.sensitive && !app.env_reveal_secrets {
                                theme.warning
                            } else {
                                theme.foreground
                            })
                            .bg(bg),
                    ),
                    Span::styled(
                        format!(" {}{shadow}", v.source.short_label()),
                        Style::default().fg(theme.muted).bg(bg),
                    ),
                ]))
                .style(Style::default().bg(bg))
            })
            .collect();
        frame.render_widget(List::new(items), var_inner);
    }

    // Bottom detail box: exact provenance & shadowed chain for selected variable
    let prov_block = panel_block("PROVENANCE & OVERRIDDEN DEFINITIONS", false, theme);
    let prov_inner = prov_block.inner(right_split[1]);
    frame.render_widget(prov_block, right_split[1]);

    if let Some(v) = vars.get(app.env_var_selected.min(vars.len().saturating_sub(1))) {
        let mut lines = vec![Line::from(vec![
            Span::styled(
                " Winner: ",
                Style::default()
                    .fg(theme.success)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                sanitize_terminal_inline(&v.source.detail_label()),
                Style::default().fg(theme.foreground),
            ),
        ])];
        for prev in v.overridden.iter().rev().take(3) {
            lines.push(Line::from(vec![
                Span::styled(" Shadowed: ", Style::default().fg(theme.muted)),
                Span::styled(
                    sanitize_terminal_inline(&prev.source.detail_label()),
                    Style::default().fg(theme.muted),
                ),
            ]));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), prov_inner);
    } else if !app.inspected_env.warnings.is_empty() {
        let lines: Vec<Line<'_>> = app
            .inspected_env
            .warnings
            .iter()
            .map(|w| {
                Line::from(Span::styled(
                    sanitize_terminal_inline(w),
                    Style::default().fg(theme.warning),
                ))
            })
            .collect();
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), prov_inner);
    }
}

pub fn render_history_screen(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(5)])
        .split(area);

    let searching = matches!(app.active_input, Some((InputPurpose::HistorySearch, _)));
    let scope_tag = if app.global_history_project_only {
        "Current Project"
    } else {
        "All Projects"
    };
    let search_bar = Paragraph::new(Line::from(vec![
        Span::styled(
            " Scope: ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("[{scope_tag}]  "),
            Style::default().fg(theme.foreground),
        ),
        Span::styled("Search: ", Style::default().fg(theme.accent)),
        Span::styled(
            if searching {
                format!("{}_", sanitize_terminal_inline(&app.global_history_search))
            } else if app.global_history_search.is_empty() {
                "Press / to filter history, `a` to toggle scope, Enter to inspect".to_string()
            } else {
                sanitize_terminal_inline(&app.global_history_search)
            },
            Style::default().fg(if searching || !app.global_history_search.is_empty() {
                theme.foreground
            } else {
                theme.muted
            }),
        ),
    ]))
    .block(panel_block(
        format!("EXECUTION HISTORY · Page {}", app.global_history_page + 1),
        searching,
        theme,
    ));
    frame.render_widget(search_bar, sections[0]);

    let list_block = panel_block(
        format!("RECORDS ({})", app.global_history_rows.len()),
        !searching,
        theme,
    );
    let inner = list_block.inner(sections[1]);
    frame.render_widget(list_block, sections[1]);

    if app.global_history_rows.is_empty() {
        frame.render_widget(
            Paragraph::new("No matching execution history records.\nSelecting historical records never re-executes HTTP requests.")
                .style(Style::default().fg(theme.muted)),
            inner,
        );
        return;
    }

    let sel = app
        .global_history_selected
        .min(app.global_history_rows.len().saturating_sub(1));
    let vh = inner.height as usize;
    let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };

    let items: Vec<ListItem<'_>> = app
        .global_history_rows
        .iter()
        .enumerate()
        .skip(scroll)
        .take(vh.max(1))
        .map(|(i, rec)| {
            let is_sel = i == sel;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.elevated_surface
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
            let rel = format_relative_timestamp(&rec.started_at);
            let short_id = &rec.id[..rec.id.len().min(8)];

            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "> " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{short_id} "),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(
                    format!("{:<6} ", rec.method),
                    Style::default()
                        .fg(theme.method_color(&rec.method))
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{status_str} "),
                    Style::default()
                        .fg(status_color)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{dur} "),
                    Style::default().fg(theme.foreground).bg(bg),
                ),
                Span::styled(
                    format!("{:<9} ", sanitize_terminal_inline(&rec.environment)),
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<8} ", format_bytes(rec.received_bytes)),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(
                    format!("{rel:<9} "),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(
                    sanitize_terminal_inline(&rec.sanitized_url),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
            ]))
            .style(Style::default().bg(bg))
        })
        .collect();
    frame.render_widget(List::new(items), inner);
}

pub fn render_settings_screen(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let transport_name = match app.effective_config.transport.value {
        crate::transport::TransportMode::Native => "Native",
        crate::transport::TransportMode::Curl => "Curl",
    };
    let block = panel_block(
        format!(
            "SETTINGS & PROVENANCE (Theme: {} · T cycle | Transport: {transport_name} · t switch)",
            app.theme.name
        ),
        true,
        theme,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line<'_>> = vec![
        Line::from(vec![
            Span::styled("  Config file: ", Style::default().fg(theme.muted)),
            Span::styled(
                sanitize_terminal_inline(&app.ctx.paths.config_file().display().to_string()),
                Style::default().fg(theme.foreground),
            ),
            Span::styled(
                if app.ctx.global_config_present {
                    " (loaded)"
                } else {
                    " (built-in defaults)"
                },
                Style::default().fg(theme.accent),
            ),
        ]),
        Line::from(vec![
            Span::styled("  History DB:  ", Style::default().fg(theme.muted)),
            Span::styled(
                sanitize_terminal_inline(&app.ctx.paths.history_db().display().to_string()),
                Style::default().fg(theme.foreground),
            ),
            Span::styled(
                if app.history.is_some() {
                    " (connected)"
                } else {
                    " (memory-only mode)"
                },
                Style::default().fg(if app.history.is_some() {
                    theme.success
                } else {
                    theme.warning
                }),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "  EFFECTIVE SETTINGS",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        )),
    ];

    for (key, val, src) in app.effective_config.summary_rows() {
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {key:<38} "),
                Style::default().fg(theme.syntax_key),
            ),
            Span::styled(
                format!("{:<22} ", sanitize_terminal_inline(&val)),
                Style::default().fg(theme.foreground),
            ),
            Span::styled(
                format!("[{}]", src.label()),
                Style::default().fg(theme.muted),
            ),
        ]));
    }

    if !app.effective_config.diagnostics.is_empty() || !app.startup_warnings.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "  DIAGNOSTICS",
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        )));
        for d in &app.effective_config.diagnostics {
            let color = match d.level {
                ConfigDiagnosticLevel::Error => theme.error,
                ConfigDiagnosticLevel::Warning => theme.warning,
            };
            lines.push(Line::from(Span::styled(
                format!("  ! {}: {}", d.field, sanitize_terminal_inline(&d.message)),
                Style::default().fg(color),
            )));
        }
        for w in &app.startup_warnings {
            lines.push(Line::from(Span::styled(
                format!("  ! {}", sanitize_terminal_inline(w)),
                Style::default().fg(theme.warning),
            )));
        }
    }

    let p = Paragraph::new(lines)
        .scroll((app.settings_scroll.min(u16::MAX as usize) as u16, 0))
        .wrap(Wrap { trim: false });
    frame.render_widget(p, inner);
}
