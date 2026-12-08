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

        Overlay::CookieJar {
            path,
            jar,
            selected,
            reveal_values,
            filter,
            filtering,
        } => {
            let modal = centered_rect(86, 76, area);
            frame.render_widget(Clear, modal);
            let title = format!(
                "COOKIE JAR ({} cookie(s)) · values {}",
                jar.cookies.len(),
                if *reveal_values {
                    "REVEALED"
                } else {
                    "MASKED (v reveal)"
                }
            );
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Min(1),
                    Constraint::Length(1),
                ])
                .split(inner);

            let filter_line = if *filtering || !filter.is_empty() {
                Line::from(vec![
                    Span::styled(" Filter: /", Style::default().fg(theme.accent)),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(filter),
                            if *filtering { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ])
            } else {
                Line::from(Span::styled(
                    format!(
                        " {:<22} {:<10} {:<10} {:<10} {:<16} {}",
                        "DOMAIN", "PATH", "FLAGS", "EXPIRES", "NAME", "VALUE"
                    ),
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ))
            };
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(Span::styled(
                        format!(
                            " Jar: {}",
                            sanitize_terminal_inline(&path.display().to_string())
                        ),
                        Style::default().fg(theme.muted),
                    )),
                    filter_line,
                ]),
                split[0],
            );

            let q = filter.trim().to_ascii_lowercase();
            let matching: Vec<(usize, &crate::cookies::StoredCookie)> = jar
                .cookies
                .iter()
                .enumerate()
                .filter(|(_, c)| {
                    q.is_empty()
                        || c.domain.to_ascii_lowercase().contains(&q)
                        || c.name.to_ascii_lowercase().contains(&q)
                        || c.path.to_ascii_lowercase().contains(&q)
                })
                .collect();

            if matching.is_empty() {
                frame.render_widget(
                    Paragraph::new(if jar.cookies.is_empty() {
                        "  (Cookie jar is empty. Responses with Set-Cookie persist here automatically unless # @no-cookie-jar is set.)"
                    } else {
                        "  (No cookies match current filter)"
                    })
                    .style(Style::default().fg(theme.muted))
                    .wrap(Wrap { trim: false }),
                    split[1],
                );
            } else {
                let sel = (*selected).min(matching.len().saturating_sub(1));
                let vh = split[1].height as usize;
                let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };
                let items: Vec<ListItem<'_>> = matching
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(vh.max(1))
                    .map(|(i, (_, c))| {
                        let is_sel = i == sel;
                        let bg = if is_sel {
                            theme.selection_background
                        } else {
                            theme.background
                        };
                        let flags = match (c.secure, c.http_only) {
                            (true, true) => "Sec,Http",
                            (true, false) => "Secure",
                            (false, true) => "HttpOnly",
                            (false, false) => "-",
                        };
                        let display_val = if *reveal_values {
                            sanitize_terminal_inline(&c.value)
                        } else {
                            "••••••••".to_string()
                        };
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                if is_sel { "> " } else { "  " },
                                Style::default().fg(theme.accent).bg(bg),
                            ),
                            Span::styled(
                                format!("{:<22} ", sanitize_terminal_inline(&c.domain)),
                                Style::default().fg(theme.foreground).bg(bg),
                            ),
                            Span::styled(
                                format!("{:<10} ", sanitize_terminal_inline(&c.path)),
                                Style::default().fg(theme.muted).bg(bg),
                            ),
                            Span::styled(
                                format!("{:<10} ", flags),
                                Style::default().fg(theme.warning).bg(bg),
                            ),
                            Span::styled(
                                format!("{:<10} ", c.formatted_expiry()),
                                Style::default().fg(theme.muted).bg(bg),
                            ),
                            Span::styled(
                                format!("{:<16} ", sanitize_terminal_inline(&c.name)),
                                Style::default()
                                    .fg(theme.syntax_key)
                                    .bg(bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                display_val,
                                Style::default()
                                    .fg(if is_sel {
                                        theme.selection_foreground
                                    } else {
                                        theme.syntax_string
                                    })
                                    .bg(bg),
                            ),
                        ]))
                    })
                    .collect();
                frame.render_widget(List::new(items), split[1]);
            }

            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    " j/k Navigate · v Reveal/Mask · / Filter · d Delete · D Clear All · r Reload · Esc Close",
                    Style::default().fg(theme.muted),
                ))),
                split[2],
            );
        }

        Overlay::ConfirmLoadTest {
            title,
            plan_summary,
            data_summary,
            environment,
            execute_focused,
            ..
        } => {
            let modal = fixed_modal_rect(76, 12, area);
            frame.render_widget(Clear, modal);
            let block = panel_block(
                format!("CONFIRM LOAD TEST · {}", environment.to_ascii_uppercase()),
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
                    .bg(theme.warning)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.warning)
            };

            let mut lines = vec![
                Line::from(vec![
                    Span::styled("  Target: ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        sanitize_terminal_inline(title),
                        Style::default()
                            .fg(theme.foreground)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("  Plan:   ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        sanitize_terminal_inline(plan_summary),
                        Style::default().fg(theme.accent),
                    ),
                ]),
            ];
            if let Some(ds) = data_summary {
                lines.push(Line::from(vec![
                    Span::styled("  Data:   ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        sanitize_terminal_inline(ds),
                        Style::default().fg(theme.syntax_string),
                    ),
                ]));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "  Concurrent HTTP traffic will be sent to the target environment.",
                Style::default().fg(theme.warning),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::styled(" [ Cancel ] ", cancel_style),
                Span::raw("            "),
                Span::styled(" [ Start Load Test ] ", exec_style),
            ]));
            lines.push(Line::from(Span::styled(
                "  Left/Right/Tab choose · Enter confirm · Esc cancel",
                Style::default().fg(theme.muted),
            )));
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::LoadRunner { latest, scroll, .. } => {
            let modal = centered_rect(88, 82, area);
            frame.render_widget(Clear, modal);
            let state_badge = match latest.state {
                crate::load::LoadRunState::Running => "RUNNING",
                crate::load::LoadRunState::Done if latest.report.failed == 0 => "DONE · PASS",
                crate::load::LoadRunState::Done => "DONE · FAILURES",
                crate::load::LoadRunState::Cancelled => "CANCELLED",
            };
            let title = format!(
                "LOAD BENCHMARK · {state_badge} · {}",
                sanitize_terminal_inline(&latest.title)
            );
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .split(inner);

            let report_text = crate::load::format_load_report(latest);
            let lines: Vec<Line<'_>> = report_text
                .lines()
                .skip(*scroll)
                .map(|l| {
                    let style = if l.contains("✔") || l.starts_with("  Throughput") {
                        Style::default()
                            .fg(theme.success)
                            .add_modifier(Modifier::BOLD)
                    } else if l.contains("✘")
                        || l.contains("Failed Assertions")
                        || l.contains("Transport Errors")
                    {
                        Style::default()
                            .fg(theme.error)
                            .add_modifier(Modifier::BOLD)
                    } else if l.contains("… running") {
                        Style::default()
                            .fg(theme.streaming)
                            .add_modifier(Modifier::BOLD)
                    } else if l.contains('█') {
                        Style::default().fg(theme.accent)
                    } else if l.starts_with("  Latency")
                        || l.starts_with("  Histogram")
                        || l.starts_with("  Scenario")
                        || l.starts_with("  Step ")
                    {
                        Style::default()
                            .fg(theme.syntax_key)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.foreground)
                    };
                    Line::from(Span::styled(sanitize_terminal_inline(l), style))
                })
                .collect();
            frame.render_widget(Paragraph::new(lines), split[0]);

            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    " c Cancel · r Rerun · j/k Scroll · Esc/q Close",
                    Style::default().fg(theme.muted),
                ))),
                split[1],
            );
        }

        Overlay::OpenApiExplorer {
            spec,
            query,
            selected,
            detail_scroll,
        } => {
            let modal = centered_rect(90, 84, area);
            frame.render_widget(Clear, modal);
            let title = format!(
                "OPENAPI EXPLORER · {} {} ({} endpoint(s))",
                sanitize_terminal_inline(&spec.title),
                sanitize_terminal_inline(&spec.version),
                spec.endpoints.len()
            );
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let vsplit = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1),
                    Constraint::Min(1),
                    Constraint::Length(1),
                ])
                .split(inner);

            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        " Filter: ",
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{}_", sanitize_terminal_inline(query)),
                        Style::default().fg(theme.foreground),
                    ),
                    Span::styled(
                        format!(
                            "   [{}]",
                            sanitize_terminal_inline(
                                &spec
                                    .source_path
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                            )
                        ),
                        Style::default().fg(theme.muted),
                    ),
                ])),
                vsplit[0],
            );

            let q = query.trim().to_ascii_lowercase();
            let matching: Vec<&crate::openapi::OpenApiEndpoint> = spec
                .endpoints
                .iter()
                .filter(|ep| {
                    q.is_empty()
                        || ep.method.to_ascii_lowercase().contains(&q)
                        || ep.path.to_ascii_lowercase().contains(&q)
                        || ep.summary.to_ascii_lowercase().contains(&q)
                        || ep
                            .operation_id
                            .as_deref()
                            .is_some_and(|op| op.to_ascii_lowercase().contains(&q))
                        || ep.tags.iter().any(|t| t.to_ascii_lowercase().contains(&q))
                })
                .collect();

            let panes = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
                .split(vsplit[1]);

            if matching.is_empty() {
                frame.render_widget(
                    Paragraph::new(" (no endpoints match filter)")
                        .style(Style::default().fg(theme.muted)),
                    panes[0],
                );
            } else {
                let sel = (*selected).min(matching.len().saturating_sub(1));
                let vh = panes[0].height as usize;
                let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };
                let items: Vec<ListItem<'_>> = matching
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(vh.max(1))
                    .map(|(i, ep)| {
                        let is_sel = i == sel;
                        let bg = if is_sel {
                            theme.selection_background
                        } else {
                            theme.background
                        };
                        let dep_tag = if ep.deprecated { " [DEP]" } else { "" };
                        ListItem::new(Line::from(vec![
                            Span::styled(
                                if is_sel { "> " } else { "  " },
                                Style::default().fg(theme.accent).bg(bg),
                            ),
                            Span::styled(
                                format!("{:<6} ", ep.method),
                                Style::default()
                                    .fg(theme.method_color(&ep.method))
                                    .bg(bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                sanitize_terminal_inline(&ep.path),
                                Style::default()
                                    .fg(if is_sel {
                                        theme.selection_foreground
                                    } else {
                                        theme.foreground
                                    })
                                    .bg(bg),
                            ),
                            Span::styled(dep_tag, Style::default().fg(theme.warning).bg(bg)),
                        ]))
                    })
                    .collect();
                frame.render_widget(List::new(items), panes[0]);

                if let Some(ep) = matching.get(sel) {
                    let mut dlines: Vec<Line<'_>> = vec![Line::from(vec![
                        Span::styled(
                            format!(" {} ", ep.method),
                            Style::default()
                                .fg(theme.method_color(&ep.method))
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            sanitize_terminal_inline(&ep.path),
                            Style::default()
                                .fg(theme.foreground)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ])];
                    if !ep.summary.is_empty() {
                        dlines.push(Line::from(Span::styled(
                            format!(" {}", sanitize_terminal_inline(&ep.summary)),
                            Style::default().fg(theme.accent),
                        )));
                    }
                    if !ep.tags.is_empty() {
                        dlines.push(Line::from(Span::styled(
                            format!(" Tags: {}", sanitize_terminal_inline(&ep.tags.join(", "))),
                            Style::default().fg(theme.muted),
                        )));
                    }
                    if ep.requires_auth {
                        dlines.push(Line::from(Span::styled(
                            " Auth: required (Bearer / security scheme)",
                            Style::default().fg(theme.warning),
                        )));
                    }
                    if !ep.parameters.is_empty() {
                        dlines.push(Line::from(""));
                        dlines.push(Line::from(Span::styled(
                            " Parameters:",
                            Style::default()
                                .fg(theme.syntax_key)
                                .add_modifier(Modifier::BOLD),
                        )));
                        for p in &ep.parameters {
                            let req_mark = if p.required { "*" } else { " " };
                            dlines.push(Line::from(vec![
                                Span::styled(
                                    format!(
                                        "  {req_mark} {:<14} ",
                                        sanitize_terminal_inline(&p.name)
                                    ),
                                    Style::default().fg(theme.syntax_key),
                                ),
                                Span::styled(
                                    format!("[{}:{}] ", p.location, p.schema_type),
                                    Style::default().fg(theme.muted),
                                ),
                                Span::styled(
                                    sanitize_terminal_inline(&p.description),
                                    Style::default().fg(theme.foreground),
                                ),
                            ]));
                        }
                    }
                    if let Some(rb) = &ep.request_body {
                        dlines.push(Line::from(""));
                        dlines.push(Line::from(Span::styled(
                            format!(
                                " Request Body ({}):",
                                sanitize_terminal_inline(&rb.content_type)
                            ),
                            Style::default()
                                .fg(theme.syntax_key)
                                .add_modifier(Modifier::BOLD),
                        )));
                        if let Some(ex) = &rb.example_json {
                            let syntax =
                                crate::tui::syntax::detect_body_syntax(Some(&rb.content_type), ex);
                            for mut hl in
                                crate::tui::syntax::highlight_body_lines(ex, syntax, theme)
                            {
                                hl.spans.insert(0, Span::raw("  "));
                                dlines.push(hl);
                            }
                        }
                    }
                    if !ep.responses.is_empty() {
                        dlines.push(Line::from(""));
                        dlines.push(Line::from(Span::styled(
                            " Responses:",
                            Style::default()
                                .fg(theme.syntax_key)
                                .add_modifier(Modifier::BOLD),
                        )));
                        for r in &ep.responses {
                            dlines.push(Line::from(vec![
                                Span::styled(
                                    format!("  {}  ", sanitize_terminal_inline(&r.status)),
                                    Style::default().fg(theme.success),
                                ),
                                Span::styled(
                                    sanitize_terminal_inline(&r.description),
                                    Style::default().fg(theme.foreground),
                                ),
                            ]));
                        }
                    }
                    let detail_block = panel_block("ENDPOINT DETAILS", false, theme);
                    let detail_inner = detail_block.inner(panes[1]);
                    frame.render_widget(detail_block, panes[1]);
                    frame.render_widget(
                        Paragraph::new(dlines)
                            .scroll(((*detail_scroll).min(u16::MAX as usize) as u16, 0))
                            .wrap(Wrap { trim: false }),
                        detail_inner,
                    );
                }
            }

            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    " Type to filter · Up/Down Select · PgUp/PgDn Scroll details · Enter Open in [Scratchpad] · Ctrl-y Copy .http · Esc Close",
                    Style::default().fg(theme.muted),
                ))),
                vsplit[2],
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

        Overlay::BodyEditor(editor) => {
            let modal = centered_rect(88, 82, area);
            frame.render_widget(Clear, modal);
            let dirty_mark = if editor.dirty { " *" } else { "" };
            let title = format!(
                "BODY EDITOR [{}]{dirty_mark} · TEMP OVERRIDE · Ln {}, Col {} ({} lines)",
                editor.syntax.label(),
                editor.cursor_row + 1,
                editor.cursor_col + 1,
                editor.lines.len()
            );
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(2)])
                .split(inner);

            let view_h = split[0].height as usize;
            let view_w = split[0].width as usize;
            let rendered = editor.render_lines(view_h.max(1), view_w.max(8), theme);
            frame.render_widget(Paragraph::new(rendered), split[0]);

            let status_line = if let Some((msg, is_err)) = &editor.status {
                Line::from(Span::styled(
                    format!(" {}", sanitize_terminal_inline(msg)),
                    Style::default().fg(if *is_err { theme.error } else { theme.success }),
                ))
            } else {
                Line::from(Span::styled(
                    " Temporary in-memory override only (.http source file is never modified)",
                    Style::default().fg(theme.muted),
                ))
            };
            let help_line = Line::from(Span::styled(
                " Ctrl-s Apply · Esc Cancel · Ctrl-f Format JSON · Ctrl-o Pick File · Ctrl-z/y Undo/Redo · F2/Alt-s Syntax",
                Style::default().fg(theme.accent),
            ));
            frame.render_widget(Paragraph::new(vec![status_line, help_line]), split[1]);
        }

        Overlay::FilePicker(picker) => {
            let modal = centered_rect(82, 76, area);
            frame.render_widget(Clear, modal);
            let mode_badge = if picker.recursive {
                "WORKSPACE FUZZY"
            } else {
                "FOLDER BROWSE"
            };
            let title = format!("{} · [{mode_badge}]", picker.title());
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Min(1),
                    Constraint::Length(2),
                ])
                .split(inner);

            let dir_display = if picker.recursive {
                format!(
                    " Root: {}",
                    sanitize_terminal_inline(&picker.workspace_root.display().to_string())
                )
            } else {
                format!(
                    " Dir:  {}",
                    sanitize_terminal_inline(&picker.current_dir.display().to_string())
                )
            };
            let header_lines = vec![
                Line::from(Span::styled(dir_display, Style::default().fg(theme.muted))),
                Line::from(vec![
                    Span::styled(
                        " Filter: ",
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{}_", sanitize_terminal_inline(&picker.query)),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
            ];
            frame.render_widget(Paragraph::new(header_lines), split[0]);

            let indices = picker.filtered_indices();
            if let Some(err) = &picker.error {
                frame.render_widget(
                    Paragraph::new(format!(" {}", sanitize_terminal_inline(err)))
                        .style(Style::default().fg(theme.error)),
                    split[1],
                );
            } else if indices.is_empty() {
                frame.render_widget(
                    Paragraph::new(" (no matching files)").style(Style::default().fg(theme.muted)),
                    split[1],
                );
            } else {
                let sel = picker.selected.min(indices.len().saturating_sub(1));
                let vh = split[1].height as usize;
                let scroll = if vh > 0 && sel >= vh { sel - vh + 1 } else { 0 };
                let items: Vec<ListItem<'_>> = indices
                    .iter()
                    .enumerate()
                    .skip(scroll)
                    .take(vh.max(1))
                    .map(|(row_i, &entry_idx)| {
                        let entry = &picker.entries[entry_idx];
                        let is_sel = row_i == sel;
                        let bg = if is_sel {
                            theme.selection_background
                        } else {
                            theme.background
                        };
                        let marker = if is_sel { "> " } else { "  " };
                        if entry.is_dir {
                            let label = if entry.is_parent {
                                "../".to_string()
                            } else {
                                format!("{}/", sanitize_terminal_inline(&entry.display_rel))
                            };
                            ListItem::new(Line::from(vec![
                                Span::styled(marker, Style::default().fg(theme.accent).bg(bg)),
                                Span::styled(
                                    "[DIR ] ",
                                    Style::default()
                                        .fg(theme.accent)
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    label,
                                    Style::default()
                                        .fg(if is_sel {
                                            theme.selection_foreground
                                        } else {
                                            theme.accent
                                        })
                                        .bg(bg)
                                        .add_modifier(Modifier::BOLD),
                                ),
                            ]))
                        } else {
                            let size_str = entry
                                .size
                                .map(format_bytes)
                                .unwrap_or_else(|| "-".to_string());
                            ListItem::new(Line::from(vec![
                                Span::styled(marker, Style::default().fg(theme.accent).bg(bg)),
                                Span::styled(
                                    format!("{:>8}  ", size_str),
                                    Style::default().fg(theme.muted).bg(bg),
                                ),
                                Span::styled(
                                    format!(
                                        "{:<34}  ",
                                        sanitize_terminal_inline(&entry.display_rel)
                                    ),
                                    Style::default()
                                        .fg(if is_sel {
                                            theme.selection_foreground
                                        } else {
                                            theme.foreground
                                        })
                                        .bg(bg),
                                ),
                                Span::styled(
                                    entry.mime,
                                    Style::default().fg(theme.syntax_string).bg(bg),
                                ),
                            ]))
                        }
                    })
                    .collect();
                frame.render_widget(List::new(items), split[1]);
            }

            let preview_rel = picker
                .selected_entry()
                .filter(|e| !e.is_dir)
                .map(|e| {
                    let rel = crate::tui::file_picker::format_relative_upload_path(
                        &picker.base_dir,
                        &e.path,
                    );
                    format!(" Will attach: {rel}  ({})", e.mime)
                })
                .unwrap_or_else(|| " Select a file to attach as a temporary override".to_string());
            let footer = vec![
                Line::from(Span::styled(
                    sanitize_terminal_inline(&preview_rel),
                    Style::default().fg(theme.success),
                )),
                Line::from(Span::styled(
                    " Enter Open/Attach · Tab Folder/Workspace Search · Bksp Parent · Ctrl-h Hidden · Esc Cancel",
                    Style::default().fg(theme.muted),
                )),
            ];
            frame.render_widget(Paragraph::new(footer), split[2]);
        }

        Overlay::NewRequest {
            curl_mode,
            method_idx,
            url,
            name,
            curl_input,
            focused_field,
            error,
        } => {
            let methods = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
            let modal = fixed_modal_rect(78, if *curl_mode { 14 } else { 13 }, area);
            frame.render_widget(Clear, modal);
            let title = if *curl_mode {
                "NEW SCRATCHPAD REQUEST · [Paste cURL] (in-memory only)"
            } else {
                "NEW SCRATCHPAD REQUEST · [Quick Builder] (in-memory only)"
            };
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let mode_bar = Line::from(vec![
                Span::raw("  Mode: "),
                Span::styled(
                    " Quick Builder ",
                    if !*curl_mode {
                        Style::default()
                            .fg(theme.selection_foreground)
                            .bg(theme.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.muted)
                    },
                ),
                Span::raw("  "),
                Span::styled(
                    " Paste cURL ",
                    if *curl_mode {
                        Style::default()
                            .fg(theme.selection_foreground)
                            .bg(theme.accent)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.muted)
                    },
                ),
                Span::styled("   (Ctrl-t switch mode)", Style::default().fg(theme.muted)),
            ]);

            let mut lines = vec![mode_bar, Line::from("")];
            if *curl_mode {
                lines.push(Line::from(vec![
                    Span::styled(
                        if *focused_field == 0 { "> " } else { "  " },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled("cURL: ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(curl_input),
                            if *focused_field == 0 { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]));
                lines.push(Line::from(vec![
                    Span::styled(
                        if *focused_field == 1 { "> " } else { "  " },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled("Name: ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(name),
                            if *focused_field == 1 { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]));
                if !curl_input.trim().is_empty() {
                    lines.push(Line::from(""));
                    match crate::curl_import::parse_curl_command(curl_input) {
                        Ok(parsed) => {
                            lines.push(Line::from(vec![
                                Span::styled("  Parsed: ", Style::default().fg(theme.success)),
                                Span::styled(
                                    format!("{} ", parsed.method),
                                    Style::default()
                                        .fg(theme.method_color(&parsed.method))
                                        .add_modifier(Modifier::BOLD),
                                ),
                                Span::styled(
                                    sanitize_terminal_inline(&parsed.url),
                                    Style::default().fg(theme.foreground),
                                ),
                                Span::styled(
                                    format!(
                                        "  ({} header(s), {}B body)",
                                        parsed.headers.len(),
                                        parsed.body.len()
                                    ),
                                    Style::default().fg(theme.muted),
                                ),
                            ]));
                        }
                        Err(e) => {
                            lines.push(Line::from(Span::styled(
                                format!("  Preview: {}", sanitize_terminal_inline(&e)),
                                Style::default().fg(theme.muted),
                            )));
                        }
                    }
                }
            } else {
                let method = methods[*method_idx % methods.len()];
                lines.push(Line::from(vec![
                    Span::styled(
                        if *focused_field == 0 { "> " } else { "  " },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled("Method: ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        format!("< {method} >"),
                        Style::default()
                            .fg(theme.method_color(method))
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("  (Left/Right to change)", Style::default().fg(theme.muted)),
                ]));
                lines.push(Line::from(vec![
                    Span::styled(
                        if *focused_field == 1 { "> " } else { "  " },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled("URL:    ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(url),
                            if *focused_field == 1 { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]));
                lines.push(Line::from(vec![
                    Span::styled(
                        if *focused_field == 2 { "> " } else { "  " },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled("Name:   ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(name),
                            if *focused_field == 2 { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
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
                    "  Tab next field · Ctrl-t Quick/cURL mode · Enter create in [Scratchpad] · Esc cancel",
                    Style::default().fg(theme.muted),
                )));
            }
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
                "  Layout & Extras: 1/2/3 Focus · z Zoom · [/] Sidebar · {/} Split · N Scratchpad/cURL · J Cookies · L Load · O OpenAPI · Ctrl-e Body Editor · Ctrl-o/f Pick File",
                Style::default().fg(theme.muted),
            )));
            frame.render_widget(
                Paragraph::new(lines).scroll(((*scroll).min(u16::MAX as usize) as u16, 0)),
                inner,
            );
        }
    }
}
