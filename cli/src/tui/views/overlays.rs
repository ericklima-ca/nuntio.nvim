use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, Paragraph, Wrap};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::action::{Overlay, OverrideEditTarget};
use crate::tui::app::TuiApp;
use crate::tui::diff::DiffLineKind;
use crate::tui::layout::{centered_rect, fixed_modal_rect};
use crate::tui::views::{format_bytes, format_duration_clock, panel_block};

pub fn render_overlay(frame: &mut Frame<'_>, area: Rect, app: &TuiApp, overlay: &Overlay) {
    let theme = &app.theme;

    match overlay {
        Overlay::ConfirmExecute {
            reason,
            method,
            sanitized_url,
            environment,
            transport,
            source,
            execute_focused,
            ..
        } => {
            let modal = fixed_modal_rect(72, 13, area);
            frame.render_widget(Clear, modal);
            let block = panel_block(
                format!("CONFIRM EXECUTION · {}", environment.to_ascii_uppercase()),
                true,
                theme,
            );
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let cancel_style = if !*execute_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.selection_background)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.muted)
            };
            let exec_style = if *execute_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.error)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.warning)
            };

            let lines = vec![
                Line::from(Span::styled(
                    format!("  Execute against {}?", environment.to_ascii_uppercase()),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::styled(
                        format!("  {method} "),
                        Style::default()
                            .fg(theme.method_color(method))
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        sanitize_terminal_inline(sanitized_url),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(Span::styled(
                    format!("  Reason: {reason}"),
                    Style::default().fg(theme.muted),
                )),
                Line::from(Span::styled(
                    format!(
                        "  Source: {}   Transport: {transport}",
                        sanitize_terminal_inline(source)
                    ),
                    Style::default().fg(theme.muted),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::raw("    "),
                    Span::styled(" [ Cancel ] ", cancel_style),
                    Span::raw("              "),
                    Span::styled(" [ Execute ] ", exec_style),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  Use Left/Right/Tab to choose, Enter to confirm, Esc to cancel.",
                    Style::default().fg(theme.muted),
                )),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::ConfirmRemoveProject {
            alias,
            name,
            path,
            confirm_focused,
        } => {
            let modal = fixed_modal_rect(68, 11, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("REMOVE PROJECT REGISTRATION", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let cancel_style = if !*confirm_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.selection_background)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.muted)
            };
            let remove_style = if *confirm_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.error)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.error)
            };

            let lines = vec![
                Line::from(Span::styled(
                    format!(
                        "  Unregister '{}' ({})?",
                        sanitize_terminal_inline(name),
                        sanitize_terminal_inline(alias)
                    ),
                    Style::default()
                        .fg(theme.foreground)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    format!("  Path: {}", sanitize_terminal_inline(path)),
                    Style::default().fg(theme.muted),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  Source files on disk and execution history will NOT be deleted.",
                    Style::default().fg(theme.success),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::raw("    "),
                    Span::styled(" [ Cancel ] ", cancel_style),
                    Span::raw("              "),
                    Span::styled(" [ Remove ] ", remove_style),
                ]),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::ConfirmQuitActive {
            active_count,
            confirm_focused,
        } => {
            let modal = fixed_modal_rect(60, 9, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("ACTIVE REQUESTS RUNNING", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let stay_style = if !*confirm_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.selection_background)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.muted)
            };
            let quit_style = if *confirm_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.error)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.warning)
            };

            let lines = vec![
                Line::from(Span::styled(
                    format!("  {active_count} active HTTP request(s)/stream(s) are still running."),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::raw("    "),
                    Span::styled(" [ Stay ] ", stay_style),
                    Span::raw("           "),
                    Span::styled(" [ Cancel & Quit ] ", quit_style),
                ]),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }

        Overlay::ConfirmChain {
            prereq_labels,
            target_label,
            execute_focused,
            ..
        } => {
            let height = (10 + prereq_labels.len().min(6)) as u16;
            let modal = fixed_modal_rect(74, height, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("CONFIRM CHAINED EXECUTION", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let cancel_style = if !*execute_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.selection_background)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.muted)
            };
            let exec_style = if *execute_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.warning)
            };

            let mut lines = vec![
                Line::from(Span::styled(
                    format!(
                        "  {} requires {} prerequisite request(s) to run first:",
                        sanitize_terminal_inline(target_label),
                        prereq_labels.len()
                    ),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
            ];
            for (idx, label) in prereq_labels.iter().take(6).enumerate() {
                lines.push(Line::from(Span::styled(
                    format!("    {}. {}", idx + 1, sanitize_terminal_inline(label)),
                    Style::default().fg(theme.foreground),
                )));
            }
            if prereq_labels.len() > 6 {
                lines.push(Line::from(Span::styled(
                    format!("    … (+{} more)", prereq_labels.len() - 6),
                    Style::default().fg(theme.muted),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::styled(" [ Cancel ] ", cancel_style),
                Span::raw("            "),
                Span::styled(" [ Run Chain ] ", exec_style),
            ]));
            lines.push(Line::from(Span::styled(
                "  Left/Right/Tab choose · Enter confirm · Esc cancel (never runs silently)",
                Style::default().fg(theme.muted),
            )));
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::PromptVariables {
            specs,
            values,
            focused,
            error,
        } => {
            let height = (7 + specs.len().min(8)) as u16;
            let modal = fixed_modal_rect(72, height, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("PROMPT VARIABLES (in-memory only)", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let mut lines: Vec<Line<'_>> = Vec::new();
            for (i, spec) in specs.iter().enumerate() {
                let is_active = i == *focused;
                let raw_val = values.get(i).map(String::as_str).unwrap_or("");
                let displayed = if spec.is_secret {
                    "•".repeat(raw_val.chars().count())
                } else {
                    sanitize_terminal_inline(raw_val)
                };
                let secret_tag = if spec.is_secret { " [secret]" } else { "" };
                lines.push(Line::from(vec![
                    Span::styled(
                        if is_active { "> " } else { "  " },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        format!("{}{secret_tag}: ", sanitize_terminal_inline(&spec.label)),
                        Style::default().fg(theme.syntax_key),
                    ),
                    Span::styled(
                        format!("{displayed}{}", if is_active { "_" } else { "" }),
                        Style::default().fg(if is_active {
                            theme.accent
                        } else {
                            theme.foreground
                        }),
                    ),
                ]));
            }
            lines.push(Line::from(""));
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    format!("  Error: {}", sanitize_terminal_inline(err)),
                    Style::default().fg(theme.error),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    "  Tab/Up/Down switch field · Enter submit · Esc cancel",
                    Style::default().fg(theme.muted),
                )));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::ActiveExecutions { selected } => {
            let modal = centered_rect(82, 65, area);
            frame.render_widget(Clear, modal);
            let active_n = app.active_execution_count();
            let block = panel_block(
                format!("ACTIVE & RECENT REQUESTS ({active_n} running)"),
                true,
                theme,
            );
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .split(inner);

            let list = app.ordered_session_executions();
            if list.is_empty() {
                frame.render_widget(
                    Paragraph::new("  No requests executed in this session yet.")
                        .style(Style::default().fg(theme.muted)),
                    split[0],
                );
            } else {
                let sel = (*selected).min(list.len().saturating_sub(1));
                let vh = split[0].height as usize;
                let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };
                let items: Vec<ListItem<'_>> = list
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(vh.max(1))
                    .map(|(i, exec)| {
                        let is_sel = i == sel;
                        let bg = if is_sel {
                            theme.selection_background
                        } else {
                            theme.background
                        };
                        let phase_color = if exec.phase.is_active() {
                            theme.streaming
                        } else if exec.status.is_some_and(|s| s < 400) {
                            theme.success
                        } else {
                            theme.error
                        };
                        let status_or_phase = match exec.status {
                            Some(code) if !exec.phase.is_active() => format!("{code:<9}"),
                            _ => format!("{:<9}", exec.phase.label()),
                        };
                        let dur = if exec.phase.is_active() {
                            format_duration_clock(exec.elapsed_ms())
                        } else {
                            format!("{}ms", exec.elapsed_ms())
                        };
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                if is_sel { "> " } else { "  " },
                                Style::default().fg(theme.accent).bg(bg),
                            ),
                            Span::styled(
                                format!("{status_or_phase} "),
                                Style::default()
                                    .fg(phase_color)
                                    .bg(bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("{:<6} ", exec.snapshot.method),
                                Style::default()
                                    .fg(theme.method_color(&exec.snapshot.method))
                                    .bg(bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("{dur:>7}  {:>8}  ", format_bytes(exec.received_bytes)),
                                Style::default().fg(theme.muted).bg(bg),
                            ),
                            Span::styled(
                                sanitize_terminal_inline(&exec.snapshot.sanitized_url),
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
                frame.render_widget(List::new(items), split[0]);
            }

            frame.render_widget(
                Paragraph::new(Span::styled(
                    "  Enter Inspect · c Cancel selected · C Cancel all active · Esc/A Close",
                    Style::default().fg(theme.muted),
                )),
                split[1],
            );
        }

        Overlay::AddProject {
            alias,
            path,
            name,
            env,
            focused_field,
            error,
        } => {
            let modal = fixed_modal_rect(72, 13, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("REGISTER PROJECT", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let fields = [
                ("Alias (required):", alias.as_str()),
                ("Path (dir/file): ", path.as_str()),
                ("Display name:    ", name.as_str()),
                ("Default env:     ", env.as_str()),
            ];
            let mut lines: Vec<Line<'_>> = Vec::new();
            for (i, (label, val)) in fields.iter().enumerate() {
                let active = i == *focused_field;
                lines.push(Line::from(vec![
                    Span::styled(
                        if active { "> " } else { "  " },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(*label, Style::default().fg(theme.muted)),
                    Span::styled(
                        format!(
                            " {}{}",
                            sanitize_terminal_inline(val),
                            if active { "_" } else { "" }
                        ),
                        Style::default().fg(if active {
                            theme.accent
                        } else {
                            theme.foreground
                        }),
                    ),
                ]));
            }
            lines.push(Line::from(""));
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    format!("  Error: {}", sanitize_terminal_inline(err)),
                    Style::default().fg(theme.error),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    "  Tab/Up/Down move fields  Enter save  Esc cancel",
                    Style::default().fg(theme.muted),
                )));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::FuzzyFinder { query, selected } => {
            let modal = centered_rect(76, 70, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("FIND REQUEST", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(1)])
                .split(inner);

            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        " > ",
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{}_", sanitize_terminal_inline(query)),
                        Style::default().fg(theme.foreground),
                    ),
                ])),
                split[0],
            );

            let matches = app.fuzzy_matches(query);
            let vh = split[1].height as usize;
            let sel = (*selected).min(matches.len().saturating_sub(1));
            let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };
            let items: Vec<ListItem<'_>> = matches
                .iter()
                .enumerate()
                .skip(scroll)
                .take(vh.max(1))
                .map(|(i, req)| {
                    let is_sel = i == sel;
                    let bg = if is_sel {
                        theme.selection_background
                    } else {
                        theme.background
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            if is_sel { "> " } else { "  " },
                            Style::default().fg(theme.accent).bg(bg),
                        ),
                        Span::styled(
                            format!("{:<6} ", req.method),
                            Style::default()
                                .fg(theme.method_color(&req.method))
                                .bg(bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            sanitize_terminal_inline(&req.label),
                            Style::default()
                                .fg(if is_sel {
                                    theme.selection_foreground
                                } else {
                                    theme.foreground
                                })
                                .bg(bg),
                        ),
                        Span::styled(
                            format!(
                                "  {}",
                                sanitize_terminal_inline(&req.identity.source_rel_path)
                            ),
                            Style::default().fg(theme.muted).bg(bg),
                        ),
                    ]))
                })
                .collect();
            frame.render_widget(List::new(items), split[1]);
        }

        Overlay::CommandPalette { query, selected } => {
            let modal = centered_rect(68, 65, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("COMMAND PALETTE", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(1)])
                .split(inner);

            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        " : ",
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{}_", sanitize_terminal_inline(query)),
                        Style::default().fg(theme.foreground),
                    ),
                ])),
                split[0],
            );

            let cmds = app.filtered_palette_commands(query);
            let sel = (*selected).min(cmds.len().saturating_sub(1));
            let vh = split[1].height as usize;
            let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };
            let items: Vec<ListItem<'_>> = cmds
                .iter()
                .enumerate()
                .skip(scroll)
                .take(vh.max(1))
                .map(|(i, cmd)| {
                    let is_sel = i == sel;
                    let bg = if is_sel {
                        theme.selection_background
                    } else {
                        theme.background
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            if is_sel { "> " } else { "  " },
                            Style::default().fg(theme.accent).bg(bg),
                        ),
                        Span::styled(
                            format!("{:<40}", cmd.name),
                            Style::default()
                                .fg(if is_sel {
                                    theme.selection_foreground
                                } else {
                                    theme.foreground
                                })
                                .bg(bg),
                        ),
                        Span::styled(
                            format!("[{}]", cmd.shortcut),
                            Style::default().fg(theme.accent).bg(bg),
                        ),
                    ]))
                })
                .collect();
            frame.render_widget(List::new(items), split[1]);
        }

        Overlay::FilterEditor {
            expression,
            save_name,
            editing_save_name,
            saved_selected,
            focus_saved_list,
            error,
        } => {
            let modal = centered_rect(74, 60, area);
            frame.render_widget(Clear, modal);
            let block = panel_block(
                "JQ RESPONSE FILTER (never re-executes request)",
                true,
                theme,
            );
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(5),
                    Constraint::Min(3),
                    Constraint::Length(2),
                ])
                .split(inner);

            let expr_active = !*editing_save_name && !*focus_saved_list;
            let top_lines = vec![
                Line::from(vec![
                    Span::styled(
                        if expr_active {
                            "> Expression: "
                        } else {
                            "  Expression: "
                        },
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(expression),
                            if expr_active { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        if *editing_save_name {
                            "> Save as:    "
                        } else {
                            "  Save as:    "
                        },
                        Style::default().fg(theme.muted),
                    ),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(save_name),
                            if *editing_save_name { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(Span::styled(
                    "  (Optional name saves filter to SQLite; Tab cycles fields/saved list)",
                    Style::default().fg(theme.muted),
                )),
            ];
            frame.render_widget(Paragraph::new(top_lines), split[0]);

            let saved_items: Vec<ListItem<'_>> = app
                .saved_filters
                .iter()
                .enumerate()
                .map(|(i, sf)| {
                    let is_sel = *focus_saved_list && i == *saved_selected;
                    let bg = if is_sel {
                        theme.selection_background
                    } else {
                        theme.background
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            if is_sel { "> " } else { "  " },
                            Style::default().fg(theme.accent).bg(bg),
                        ),
                        Span::styled(
                            format!("{:<18} ", sanitize_terminal_inline(&sf.name)),
                            Style::default().fg(theme.syntax_key).bg(bg),
                        ),
                        Span::styled(
                            sanitize_terminal_inline(&sf.expression),
                            Style::default().fg(theme.foreground).bg(bg),
                        ),
                    ]))
                })
                .collect();
            let saved_block = panel_block("SAVED FILTERS", *focus_saved_list, theme);
            frame.render_widget(List::new(saved_items).block(saved_block), split[1]);

            let footer = if let Some(err) = error {
                Line::from(Span::styled(
                    format!("  {}", sanitize_terminal_inline(err)),
                    Style::default().fg(theme.warning),
                ))
            } else {
                Line::from(Span::styled(
                    "  Enter apply filter   Tab switch field   Esc close",
                    Style::default().fg(theme.muted),
                ))
            };
            frame.render_widget(Paragraph::new(footer), split[2]);
        }

        Overlay::OverrideEditor {
            target,
            key,
            value,
            editing_value,
        } => {
            let title = match target {
                OverrideEditTarget::QueryParam { .. } => "TEMPORARY QUERY PARAM OVERRIDE",
                OverrideEditTarget::Header { .. } => "TEMPORARY HEADER OVERRIDE",
                OverrideEditTarget::Body => "TEMPORARY BODY OVERRIDE",
                OverrideEditTarget::SessionVar { .. } => "TEMPORARY SESSION VARIABLE",
            };
            let modal = fixed_modal_rect(70, 10, area);
            frame.render_widget(Clear, modal);
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let mut lines = Vec::new();
            if *target != OverrideEditTarget::Body {
                lines.push(Line::from(vec![
                    Span::styled(
                        if !*editing_value {
                            "> Name:  "
                        } else {
                            "  Name:  "
                        },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(key),
                            if !*editing_value { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]));
            }
            lines.push(Line::from(vec![
                Span::styled(
                    if *editing_value {
                        "> Value: "
                    } else {
                        "  Value: "
                    },
                    Style::default().fg(theme.accent),
                ),
                Span::styled(
                    format!(
                        "{}{}",
                        sanitize_terminal_inline(value),
                        if *editing_value { "_" } else { "" }
                    ),
                    Style::default().fg(theme.foreground),
                ),
            ]));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "  Temporary in-memory override only — source .http files are NEVER modified.",
                Style::default().fg(theme.warning),
            )));
            lines.push(Line::from(Span::styled(
                "  Tab switch field   Enter apply   Esc cancel",
                Style::default().fg(theme.muted),
            )));
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::ExportResponse { path, error } => {
            let modal = fixed_modal_rect(68, 9, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("EXPORT RAW RESPONSE BODY", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let mut lines = vec![
                Line::from(vec![
                    Span::styled("  Output path: ", Style::default().fg(theme.accent)),
                    Span::styled(
                        format!("{}_", sanitize_terminal_inline(path)),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  Writes exact original captured bytes without terminal sanitization.",
                    Style::default().fg(theme.muted),
                )),
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    format!("  Error: {}", sanitize_terminal_inline(err)),
                    Style::default().fg(theme.error),
                )));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::DiffViewer { diff, scroll } => {
            let modal = centered_rect(88, 82, area);
            frame.render_widget(Clear, modal);
            let block = panel_block(
                format!(
                    "RESPONSE DIFF (+{} / -{}) · j/k scroll · Esc close",
                    diff.added_count, diff.removed_count
                ),
                true,
                theme,
            );
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let lines: Vec<Line<'_>> = diff
                .lines
                .iter()
                .skip(*scroll)
                .map(|dl| {
                    let style = match dl.kind {
                        DiffLineKind::Header => Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                        DiffLineKind::Added => Style::default().fg(theme.success),
                        DiffLineKind::Removed => Style::default().fg(theme.error),
                        DiffLineKind::Context => Style::default().fg(theme.foreground),
                    };
                    Line::from(Span::styled(dl.text.clone(), style))
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), inner);
        }

        Overlay::Help { scroll } => {
            let modal = centered_rect(74, 78, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("KEYBINDINGS & HELP (j/k scroll · Esc/? close)", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let mut lines = vec![Line::from(Span::styled(
                "  Navigation & Core Actions",
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ))];
            for (keys, desc) in app.keymap.help_entries() {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {keys:<16} "),
                        Style::default()
                            .fg(theme.syntax_key)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(desc, Style::default().fg(theme.foreground)),
                ]));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "  Additional Shortcuts: 1/2/3 Focus Panel · [/] Resize Sidebar · : Palette · a Add Override/Project",
                Style::default().fg(theme.muted),
            )));
            frame.render_widget(
                Paragraph::new(lines).scroll(((*scroll).min(u16::MAX as usize) as u16, 0)),
                inner,
            );
        }
    }
}
