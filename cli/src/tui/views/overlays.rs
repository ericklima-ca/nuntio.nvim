use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, Paragraph, Wrap};

use crate::app::paths::display_compact_path;
use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::action::{Overlay, OverrideEditTarget};
use crate::tui::app::TuiApp;
use crate::tui::components::{clip_chars, fill_surface, modal_block, render_h_divider};
use crate::tui::diff::DiffLineKind;
use crate::tui::glyphs::Glyph;
use crate::tui::layout::{centered_rect, fixed_modal_rect};
use crate::tui::registry::{
    PaletteDisplayRow, build_palette_display_rows, help_sections, palette_categories,
    resolve_palette_actions,
};
use crate::tui::switcher::{DraftChoice, WorkspaceTarget};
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

        Overlay::ConfirmDeleteWorkspace {
            slug: _,
            name,
            saved_requests,
            draft_count,
            confirm_focused,
        } => {
            let modal = fixed_modal_rect(72, 11, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("DELETE WORKSPACE", true, theme);
            let inner = block.inner(modal).inner(Margin::new(2, 0));
            frame.render_widget(block, modal);

            let restores_drafts = app.effective_config.restore_drafts.value;
            let count =
                |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
            let mut moved = Vec::new();
            match saved_requests {
                Some(0) => {}
                Some(n) => moved.push(count(*n, "saved request")),
                None => moved.push("all its saved requests".to_string()),
            }
            if *draft_count > 0 && restores_drafts {
                moved.push(count(*draft_count, "draft"));
            }
            let mut contents = Vec::new();
            if !moved.is_empty() {
                contents.push(format!("Moves {} to the trash.", moved.join(" and ")));
            }
            if *draft_count > 0 && !restores_drafts {
                contents.push(format!(
                    "{} will be lost (restore_drafts is off).",
                    count(*draft_count, "draft")
                ));
            }
            let (contents, contents_color) = if contents.is_empty() {
                (
                    "It has no saved requests or drafts.".to_string(),
                    theme.secondary_foreground,
                )
            } else {
                (contents.join(" "), theme.warning)
            };

            let muted = Style::default().fg(theme.muted);
            let cancel_style = if *confirm_focused {
                muted
            } else {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.selection_background)
                    .add_modifier(Modifier::BOLD)
            };
            let delete_style = if *confirm_focused {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.error)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.error)
            };
            let lines = vec![
                Line::from(Span::styled(
                    format!("Delete '{}'?", sanitize_terminal_inline(name)),
                    Style::default()
                        .fg(theme.foreground)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(contents, Style::default().fg(contents_color))),
                Line::from(""),
                Line::from(Span::styled(
                    "Its cookies are deleted. Execution history is kept.",
                    muted,
                )),
                Line::from(Span::styled(
                    format!(
                        "Trash: {}",
                        display_compact_path(&app.ctx.paths.trash_dir())
                    ),
                    muted,
                )),
            ];
            // The buttons have their own row, so long paths can never push them out of view
            let [text_area, buttons_area] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), text_area);
            let buttons = Line::from(vec![
                Span::raw("  "),
                Span::styled(" [ Cancel ] ", cancel_style),
                Span::raw("              "),
                Span::styled(" [ Delete ] ", delete_style),
            ]);
            frame.render_widget(Paragraph::new(buttons), buttons_area);
        }

        Overlay::RenameWorkspace {
            target,
            name,
            error,
        } => {
            let modal = fixed_modal_rect(64, 7, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("RENAME WORKSPACE", true, theme);
            let inner = block.inner(modal).inner(Margin::new(2, 0));
            frame.render_widget(block, modal);

            let unchanged = match target {
                WorkspaceTarget::Local { slug, .. } => {
                    format!("Its folder and `--workspace {slug}` stay the same.")
                }
                _ => "Its alias and folder stay the same.".to_string(),
            };
            let footer = match error {
                Some(e) => Span::styled(
                    sanitize_terminal_inline(e),
                    Style::default().fg(theme.error),
                ),
                None => Span::styled(
                    "Enter rename · Ctrl+U clear · Esc cancel",
                    Style::default().fg(theme.muted),
                ),
            };
            let lines = vec![
                Line::from(vec![
                    Span::styled("Name: ", Style::default().fg(theme.accent)),
                    Span::styled(
                        format!("{}_", sanitize_terminal_inline(name)),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(""),
                Line::from(Span::styled(unchanged, Style::default().fg(theme.muted))),
                Line::from(footer),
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
                            theme.elevated_surface
                        };
                        let phase_color = if exec.phase.is_active() {
                            theme.streaming
                        } else if let Some(resp_status) = exec.response_status {
                            theme.response_status_color(resp_status)
                        } else if exec.is_success_status() {
                            theme.success
                        } else {
                            theme.error
                        };
                        let status_or_phase = exec.compact_status_badge();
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
                        .style(Style::default().bg(bg))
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
            scope_label,
            legacy_jar_exists,
            jar,
            selected,
            reveal_values,
            filter,
            filtering,
        } => {
            let modal = centered_rect(86, 76, area);
            frame.render_widget(Clear, modal);
            let title = format!(
                "COOKIE JAR · {} ({} cookie(s)) · values {}",
                sanitize_terminal_inline(scope_label),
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
                    Constraint::Length(if *legacy_jar_exists { 3 } else { 2 }),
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
            let mut top_lines = vec![Line::from(Span::styled(
                format!(
                    " Isolated jar: {} (0600 local file — isolated by workspace & environment)",
                    sanitize_terminal_inline(&path.display().to_string())
                ),
                Style::default().fg(theme.muted),
            ))];
            if *legacy_jar_exists {
                top_lines.push(Line::from(Span::styled(
                    " Note: legacy global nuntio_cookies.jar detected and isolated from workspaces.",
                    Style::default().fg(theme.warning),
                )));
            }
            top_lines.push(filter_line);
            frame.render_widget(Paragraph::new(top_lines), split[0]);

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
                            theme.elevated_surface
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
                        .style(Style::default().bg(bg))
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

            let source_display = {
                let raw_src = spec.source_path.to_string_lossy();
                if crate::openapi::is_http_url(&raw_src) {
                    raw_src.into_owned()
                } else {
                    spec.source_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                }
            };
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
                        format!("   [{}]", sanitize_terminal_inline(&source_display)),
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
                            theme.elevated_surface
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
                        .style(Style::default().bg(bg))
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
                    " ↑/↓ Select · Enter Open · Ctrl-y Copy · Ctrl-r Refresh · Ctrl-l Load · Esc Close",
                    Style::default().fg(theme.muted),
                ))),
                vsplit[2],
            );
        }

        Overlay::OpenApiImport {
            input,
            loading,
            error,
        } => {
            let modal = fixed_modal_rect(80, 15, area);
            frame.render_widget(Clear, modal);
            fill_surface(frame, modal, theme.elevated_surface);
            let icon = Glyph::ApiCatalog.str(app.icon_mode);
            let title = if icon.is_empty() {
                "IMPORT OPENAPI / SWAGGER SPEC".to_string()
            } else {
                format!("{icon} IMPORT OPENAPI / SWAGGER SPEC")
            };
            let block = modal_block(title, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);
            fill_surface(frame, inner, theme.elevated_surface);

            let rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1), // Subtitle
                    Constraint::Length(1), // Spacer
                    Constraint::Length(1), // Input box
                    Constraint::Length(1), // Spacer
                    Constraint::Length(4), // Examples / Status
                    Constraint::Min(2),    // Error or hints
                    Constraint::Length(1), // Footer
                ])
                .split(inner);

            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    " Enter a local .yaml/.json file path or an http(s):// OpenAPI/Swagger URL:",
                    Style::default().fg(theme.secondary_foreground),
                )))
                .style(Style::default().bg(theme.elevated_surface)),
                rows[0],
            );

            // Input field with subtle horizontal scroll for long URLs
            let input_w = rows[2].width.saturating_sub(6) as usize;
            let clean_in = sanitize_terminal_inline(input);
            let visible_in: String = {
                let chars: Vec<char> = clean_in.chars().collect();
                if chars.len() > input_w && input_w > 1 {
                    let start = chars.len() - (input_w - 1);
                    let mut s = String::from("...");
                    s.extend(&chars[start.saturating_add(2)..]);
                    s
                } else {
                    clean_in
                }
            };
            let input_line = if *loading {
                let spin = Glyph::Streaming.str(app.icon_mode);
                let prefix = if spin.is_empty() {
                    " * ".to_string()
                } else {
                    format!(" {spin} ")
                };
                Line::from(vec![
                    Span::styled(
                        prefix,
                        Style::default()
                            .fg(theme.streaming)
                            .bg(theme.input_background)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        visible_in,
                        Style::default()
                            .fg(theme.foreground)
                            .bg(theme.input_background),
                    ),
                ])
            } else {
                Line::from(vec![
                    Span::styled(
                        " > ",
                        Style::default()
                            .fg(theme.accent)
                            .bg(theme.input_background)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        visible_in,
                        Style::default()
                            .fg(theme.foreground)
                            .bg(theme.input_background),
                    ),
                    Span::styled(
                        "_",
                        Style::default()
                            .fg(theme.accent)
                            .bg(theme.input_background)
                            .add_modifier(Modifier::BOLD),
                    ),
                ])
            };
            frame.render_widget(
                Paragraph::new(input_line).style(Style::default().bg(theme.input_background)),
                rows[2],
            );

            let info_lines = if *loading {
                vec![
                    Line::from(Span::styled(
                        " Fetching remote specification (timeout 15s, max 10 MiB)...",
                        Style::default()
                            .fg(theme.streaming)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        " Relative server URLs are automatically resolved against the spec host.",
                        Style::default().fg(theme.muted),
                    )),
                ]
            } else {
                vec![
                    Line::from(Span::styled(
                        " Examples:",
                        Style::default()
                            .fg(theme.muted)
                            .add_modifier(Modifier::BOLD),
                    )),
                    Line::from(Span::styled(
                        "   https://httpbin.org/spec.json",
                        Style::default().fg(theme.secondary_foreground),
                    )),
                    Line::from(Span::styled(
                        "   https://petstore3.swagger.io/api/v3/openapi.json",
                        Style::default().fg(theme.secondary_foreground),
                    )),
                    Line::from(Span::styled(
                        "   ./openapi.yaml  or  /path/to/swagger.json",
                        Style::default().fg(theme.secondary_foreground),
                    )),
                ]
            };
            frame.render_widget(
                Paragraph::new(info_lines).style(Style::default().bg(theme.elevated_surface)),
                rows[4],
            );

            if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            " Error: ",
                            Style::default()
                                .fg(theme.error)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            sanitize_terminal_inline(err),
                            Style::default().fg(theme.error),
                        ),
                    ]))
                    .wrap(Wrap { trim: false })
                    .style(Style::default().bg(theme.elevated_surface)),
                    rows[5],
                );
            } else {
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        " Tip: You can also set `[openapi] spec = \"...\"` in nuntio.toml.",
                        Style::default().fg(theme.muted),
                    )))
                    .style(Style::default().bg(theme.elevated_surface)),
                    rows[5],
                );
            }

            let footer = if *loading {
                " Fetching... · Esc Close"
            } else {
                " Enter Load spec · Ctrl-u Clear · Ctrl-w Delete word · Esc Cancel"
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    footer,
                    Style::default().fg(theme.muted),
                )))
                .style(Style::default().bg(theme.elevated_surface)),
                rows[6],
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
                    Span::styled(
                        if query.is_empty() {
                            "   (type > for commands)"
                        } else {
                            ""
                        },
                        Style::default().fg(theme.muted),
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
                        theme.elevated_surface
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
                    .style(Style::default().bg(bg))
                })
                .collect();
            frame.render_widget(List::new(items), split[1]);
        }

        Overlay::CommandPalette {
            query,
            selected,
            category_index,
            shortcuts_only,
            context,
        } => {
            let cats = palette_categories(app, context, *shortcuts_only);
            let cat_filter = (*category_index)
                .checked_sub(1)
                .and_then(|i| cats.get(i).copied());
            let items_resolved =
                resolve_palette_actions(app, context, query, cat_filter, *shortcuts_only);
            let modal = centered_rect(74, 74, area);
            frame.render_widget(Clear, modal);
            fill_surface(frame, modal, theme.elevated_surface);

            let actions_glyph = Glyph::Actions.str(app.icon_mode);
            let heading = if *shortcuts_only {
                "Keyboard Shortcuts"
            } else {
                "Nuntio Commands"
            };
            let pane_label = context.pane_label();
            let header_title = if actions_glyph.is_empty() {
                format!("{heading} · {pane_label}")
            } else {
                format!("{actions_glyph} {heading} · {pane_label}")
            };
            let block = modal_block(header_title, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);
            fill_surface(frame, inner, theme.elevated_surface);

            if inner.height < 7 || inner.width < 24 {
                return;
            }

            let split = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1), // Row 0: Search prompt (zero inline suggestions)
                    Constraint::Length(1), // Row 1: Category filter pills + live count
                    Constraint::Length(1), // Row 2: Top rule
                    Constraint::Min(1),    // Row 3: Grouped browse / flat ranked search list
                    Constraint::Length(1), // Row 4: Bottom rule
                    Constraint::Length(1), // Row 5: Description OR warning unavailability reason
                    Constraint::Length(1), // Row 6: Key hints footer
                ])
                .split(inner);

            // Row 0: Clean search prompt (no inline autocomplete suggestions while typing)
            let mut search_spans = vec![Span::styled(
                " ",
                Style::default().bg(theme.input_background),
            )];
            if let Some(g) = Glyph::Search.prefix_span(app.icon_mode, theme, theme.input_background)
            {
                search_spans.push(g);
            }
            if query.is_empty() {
                search_spans.push(Span::styled(
                    if *shortcuts_only {
                        "Search shortcuts..."
                    } else {
                        "Search commands..."
                    },
                    Style::default().fg(theme.muted).bg(theme.input_background),
                ));
            } else {
                search_spans.push(Span::styled(
                    format!("{}_", sanitize_terminal_inline(query)),
                    Style::default()
                        .fg(theme.foreground)
                        .bg(theme.input_background)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            frame.render_widget(
                Paragraph::new(Line::from(search_spans))
                    .style(Style::default().bg(theme.input_background)),
                split[0],
            );

            // Row 1: Category filter strip (` All  Request  Response ... `) + right-aligned count
            let count_label = if query.trim().is_empty() {
                if *shortcuts_only {
                    format!("{} shortcuts ", items_resolved.len())
                } else {
                    format!("{} commands ", items_resolved.len())
                }
            } else {
                format!("{} matches ", items_resolved.len())
            };
            let count_w = count_label.chars().count();
            let tabs_budget = (split[1].width as usize).saturating_sub(count_w + 2);
            let mut cat_spans = vec![Span::styled(
                " ",
                Style::default().bg(theme.elevated_surface),
            )];
            let mut used_cat_w = 1usize;

            let push_pill =
                |spans: &mut Vec<Span<'static>>, used: &mut usize, label: &str, active: bool| {
                    let text = format!(" {label} ");
                    let w = text.chars().count();
                    if *used + w + 1 > tabs_budget {
                        return;
                    }
                    let style = if active {
                        Style::default()
                            .fg(theme.accent)
                            .bg(theme.selection_background)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.muted).bg(theme.elevated_surface)
                    };
                    spans.push(Span::styled(text, style));
                    spans.push(Span::styled(
                        " ",
                        Style::default().bg(theme.elevated_surface),
                    ));
                    *used += w + 1;
                };
            let total_tabs = cats.len() + 1;
            let active_tab = (*category_index) % total_tabs;
            for offset in 0..total_tabs {
                let idx = (active_tab + offset) % total_tabs;
                let label = if idx == 0 {
                    "All"
                } else {
                    cats[idx - 1].label()
                };
                push_pill(&mut cat_spans, &mut used_cat_w, label, offset == 0);
            }
            let cat_pad = (split[1].width as usize)
                .saturating_sub(used_cat_w + count_w)
                .max(1);
            cat_spans.push(Span::styled(
                " ".repeat(cat_pad),
                Style::default().bg(theme.elevated_surface),
            ));
            cat_spans.push(Span::styled(
                count_label,
                Style::default().fg(theme.muted).bg(theme.elevated_surface),
            ));
            frame.render_widget(
                Paragraph::new(Line::from(cat_spans))
                    .style(Style::default().bg(theme.elevated_surface)),
                split[1],
            );

            // Row 2: Hairline divider
            render_h_divider(frame, split[2], theme.border, theme.elevated_surface);

            // Row 3: Command list (grouped when browsing All with empty query; flat ranked when typing)
            let sel = (*selected).min(items_resolved.len().saturating_sub(1));
            let (rows, selected_visual_row) =
                build_palette_display_rows(&items_resolved, query, cat_filter, sel);

            if rows.is_empty() {
                frame.render_widget(
                    Paragraph::new("  No matching commands. Press Backspace or Ctrl-u to clear.")
                        .style(Style::default().fg(theme.muted).bg(theme.elevated_surface)),
                    split[3],
                );
            } else {
                let vh = split[3].height as usize;
                let scroll = if vh > 0 && selected_visual_row >= vh {
                    selected_visual_row - vh + 1
                } else {
                    0
                };
                let avail_w = split[3].width as usize;
                let list_items: Vec<ListItem<'_>> = rows
                    .iter()
                    .skip(scroll)
                    .take(vh.max(1))
                    .map(|row| match row {
                        PaletteDisplayRow::Header(title) => {
                            let is_preferred = *title == context.preferred_category().header();
                            ListItem::new(Line::from(vec![Span::styled(
                                format!("  {title}"),
                                Style::default()
                                    .fg(if is_preferred {
                                        theme.accent
                                    } else {
                                        theme.dimmed
                                    })
                                    .bg(theme.elevated_surface)
                                    .add_modifier(Modifier::BOLD),
                            )]))
                        }
                        PaletteDisplayRow::Action { action_index, item } => {
                            let is_sel = *action_index == sel;
                            let bg = if is_sel {
                                theme.selection_background
                            } else {
                                theme.elevated_surface
                            };
                            let bar_fg = if !item.available {
                                theme.dimmed
                            } else {
                                theme.accent
                            };
                            let mut spans = vec![Span::styled(
                                if is_sel { "▎ " } else { "  " },
                                Style::default().fg(bar_fg).bg(bg),
                            )];
                            let mut used_w = 2usize;
                            if item.available {
                                if let Some(g) =
                                    item.spec.glyph.prefix_span(app.icon_mode, theme, bg)
                                {
                                    used_w += g.width();
                                    spans.push(g);
                                }
                            } else if let Some(g) =
                                item.spec
                                    .glyph
                                    .prefix_span_colored(app.icon_mode, theme.dimmed, bg)
                            {
                                used_w += g.width();
                                spans.push(g);
                            }

                            let shortcut = item.shortcut.as_str();
                            let shortcut_w = if shortcut.is_empty() {
                                0
                            } else {
                                Span::raw(shortcut).width() + 2
                            };
                            let title_budget = avail_w
                                .saturating_sub(used_w)
                                .saturating_sub(shortcut_w)
                                .saturating_sub(2);
                            let clipped_title = clip_chars(item.spec.title, title_budget);
                            let title_w = Span::raw(clipped_title.as_str()).width();
                            let title_fg = if !item.available {
                                theme.dimmed
                            } else if is_sel {
                                theme.selection_foreground
                            } else {
                                theme.foreground
                            };
                            spans.push(Span::styled(
                                clipped_title,
                                Style::default().fg(title_fg).bg(bg).add_modifier(
                                    if is_sel && item.available {
                                        Modifier::BOLD
                                    } else {
                                        Modifier::empty()
                                    },
                                ),
                            ));
                            if !shortcut.is_empty() {
                                let pad =
                                    avail_w.saturating_sub(used_w + title_w + shortcut_w).max(1);
                                spans.push(Span::styled(" ".repeat(pad), Style::default().bg(bg)));
                                let key_fg = if !item.available {
                                    theme.dimmed
                                } else if is_sel {
                                    theme.accent
                                } else {
                                    theme.secondary_foreground
                                };
                                spans.push(Span::styled(
                                    format!("{shortcut}  "),
                                    Style::default().fg(key_fg).bg(bg).add_modifier(
                                        if item.available {
                                            Modifier::BOLD
                                        } else {
                                            Modifier::empty()
                                        },
                                    ),
                                ));
                            }
                            ListItem::new(Line::from(spans))
                        }
                    })
                    .collect();
                frame.render_widget(
                    List::new(list_items).style(Style::default().bg(theme.elevated_surface)),
                    split[3],
                );
            }

            // Row 4: Bottom rule
            render_h_divider(frame, split[4], theme.border, theme.elevated_surface);

            // Row 5: Contextual description OR warning unavailability reason
            let (desc_text, desc_fg) = match items_resolved.get(sel) {
                Some(item) if !item.available => {
                    let warn_glyph = Glyph::Conflict.str(app.icon_mode);
                    let prefix = if warn_glyph.is_empty() {
                        "  Unavailable: ".to_string()
                    } else {
                        format!("  {warn_glyph} ")
                    };
                    (
                        format!(
                            "{prefix}{}",
                            item.unavailable_reason
                                .unwrap_or("Unavailable in this context")
                        ),
                        theme.warning,
                    )
                }
                Some(item) => {
                    let confirm = if item.spec.requires_confirmation {
                        " · confirmation required"
                    } else {
                        ""
                    };
                    (
                        format!("  {}{confirm}", item.spec.description),
                        theme.secondary_foreground,
                    )
                }
                None => (String::new(), theme.muted),
            };
            frame.render_widget(
                Paragraph::new(Span::styled(
                    clip_chars(&desc_text, split[5].width as usize),
                    Style::default().fg(desc_fg).bg(theme.elevated_surface),
                ))
                .style(Style::default().bg(theme.elevated_surface)),
                split[5],
            );

            // Row 6: Compact footer hints
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        "  ↑↓/Tab Navigate · Enter Execute · Ctrl-g Category · Esc Close",
                        Style::default().fg(theme.muted).bg(theme.elevated_surface),
                    ),
                    Span::styled(
                        format!("   [icons: {}]", app.icon_mode.as_str()),
                        Style::default().fg(theme.dimmed).bg(theme.elevated_surface),
                    ),
                ]))
                .style(Style::default().bg(theme.elevated_surface)),
                split[6],
            );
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
                        theme.elevated_surface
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
                    .style(Style::default().bg(bg))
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
                OverrideEditTarget::QueryParam { .. } => "EDIT QUERY PARAMETER",
                OverrideEditTarget::Header { .. } => "EDIT REQUEST HEADER",
                OverrideEditTarget::Body => "EDIT REQUEST BODY",
                OverrideEditTarget::SessionVar { .. } => "TEMPORARY SESSION VARIABLE",
                OverrideEditTarget::LoadOption(_) => "TEMPORARY LOAD TEST OPTION",
                OverrideEditTarget::Assertion { .. } => "EDIT # @assert CHECK",
                OverrideEditTarget::Auth { .. } => "CONFIGURE AUTHENTICATION",
                OverrideEditTarget::RequestName => "RENAME REQUEST",
            };
            let value_only = matches!(
                target,
                OverrideEditTarget::LoadOption(_)
                    | OverrideEditTarget::Assertion { .. }
                    | OverrideEditTarget::Auth { .. }
                    | OverrideEditTarget::RequestName
            );
            let modal = fixed_modal_rect(72, 10, area);
            frame.render_widget(Clear, modal);
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let mut lines = Vec::new();
            if value_only {
                let label = match target {
                    OverrideEditTarget::LoadOption(_) => "  Option: ",
                    OverrideEditTarget::Assertion { .. } => "  Target: ",
                    OverrideEditTarget::Auth { .. } => "  Scheme: ",
                    OverrideEditTarget::RequestName => "  Field:  ",
                    _ => "  Option: ",
                };
                lines.push(Line::from(vec![
                    Span::styled(label, Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        sanitize_terminal_inline(key),
                        Style::default()
                            .fg(theme.foreground)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
            } else if *target != OverrideEditTarget::Body {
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
            let scope_note = match target {
                OverrideEditTarget::SessionVar { .. } | OverrideEditTarget::LoadOption(_) => {
                    "  Temporary in-memory session override — source .http files are unchanged."
                }
                _ => {
                    "  In-memory draft edit — executes without saving; press Ctrl+S to save to .http."
                }
            };
            lines.push(Line::from(Span::styled(
                scope_note,
                Style::default().fg(theme.warning),
            )));
            let hint_line = match target {
                OverrideEditTarget::LoadOption(_) => {
                    "  e.g. 50 · 10s · 500ms   Empty = use # @load/default   Enter apply   Esc cancel"
                }
                OverrideEditTarget::Assertion { .. } => {
                    "  e.g. status == 200 · body $.ok == true   Empty = remove   Enter apply   Esc cancel"
                }
                OverrideEditTarget::Auth { .. } => {
                    "  Prefer {{API_TOKEN}} references over literal secrets   Enter apply   Esc cancel"
                }
                OverrideEditTarget::RequestName => {
                    "  Request display name (stored in ### heading)   Enter apply   Esc cancel"
                }
                _ => "  Tab switch field   Enter apply   Esc cancel",
            };
            lines.push(Line::from(Span::styled(
                hint_line,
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
                            theme.elevated_surface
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
                            .style(Style::default().bg(bg))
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
                            .style(Style::default().bg(bg))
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
            preset_idx,
            bearer_auth,
            url,
            name,
            curl_input,
            focused_field,
            error,
        } => {
            let methods = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
            let preset = preset_idx
                .checked_sub(1)
                .and_then(|index| crate::tui::request_presets::request_presets().get(index));
            let modal = fixed_modal_rect(78, 14, area);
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
                let method = if preset.is_some() {
                    "POST"
                } else {
                    methods[*method_idx]
                };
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
                    Span::styled(
                        if preset.is_some() {
                            ""
                        } else {
                            "  (Left/Right to change)"
                        },
                        Style::default().fg(theme.muted),
                    ),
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
                lines.push(Line::from(vec![
                    Span::styled(
                        if *focused_field == 3 { "> " } else { "  " },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled("Preset: ", Style::default().fg(theme.syntax_key)),
                    Span::raw(format!(
                        "< {} >",
                        preset.map_or("Blank", |preset| &preset.label)
                    )),
                    Span::styled("  (Left/Right to change)", Style::default().fg(theme.muted)),
                ]));
                if preset.is_some() {
                    lines.push(Line::from(vec![
                        Span::styled(
                            if *focused_field == 4 { "> " } else { "  " },
                            Style::default().fg(theme.accent),
                        ),
                        Span::styled("Bearer auth: ", Style::default().fg(theme.syntax_key)),
                        Span::raw(if *bearer_auth {
                            "On · {{openaiToken}}"
                        } else {
                            "Off"
                        }),
                        Span::styled("  (Space to toggle)", Style::default().fg(theme.muted)),
                    ]));
                }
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
            let modal = centered_rect(78, 80, area);
            frame.render_widget(Clear, modal);
            fill_surface(frame, modal, theme.elevated_surface);
            let block = modal_block(
                "NUNTIO CONTEXTUAL HELP · Registry & Keybindings (j/k scroll · Esc/? close)",
                theme,
            );
            let inner = block.inner(modal);
            frame.render_widget(block, modal);
            fill_surface(frame, inner, theme.elevated_surface);

            let bg = theme.elevated_surface;
            let mut lines: Vec<Line<'_>> = vec![
                Line::from(vec![
                    Span::styled(
                        "  Modes: ",
                        Style::default()
                            .fg(theme.accent)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "NORMAL (navigate/run) · INSERT (Ctrl+L URL, text forms) · JUMP (Ctrl+O focus hints)",
                        Style::default().fg(theme.secondary_foreground).bg(bg),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        "  Palette & Icons: ",
                        Style::default()
                            .fg(theme.accent)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            "Press `:` or `Ctrl+P >` for contextual Nuntio Actions · [tui.icons] mode = \"{}\"",
                            app.icon_mode.as_str()
                        ),
                        Style::default().fg(theme.secondary_foreground).bg(bg),
                    ),
                ]),
                Line::from(""),
            ];

            for (section_name, entries) in help_sections(app) {
                lines.push(Line::from(Span::styled(
                    format!("  {section_name}"),
                    Style::default()
                        .fg(theme.accent)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                )));
                for (spec, key_label) in entries {
                    let mut spans = vec![Span::styled("    ", Style::default().bg(bg))];
                    if let Some(g) = spec.glyph.prefix_span(app.icon_mode, theme, bg) {
                        spans.push(g);
                    }
                    let key_col = if key_label.is_empty() {
                        "palette".to_string()
                    } else {
                        key_label
                    };
                    spans.push(Span::styled(
                        format!("{:<10} ", key_col),
                        Style::default()
                            .fg(if key_col == "palette" {
                                theme.dimmed
                            } else {
                                theme.syntax_key
                            })
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ));
                    spans.push(Span::styled(
                        format!("{:<32} ", spec.title),
                        Style::default().fg(theme.foreground).bg(bg),
                    ));
                    spans.push(Span::styled(
                        spec.description,
                        Style::default().fg(theme.secondary_foreground).bg(bg),
                    ));
                    lines.push(Line::from(spans));
                }
                lines.push(Line::from(""));
            }

            frame.render_widget(
                Paragraph::new(lines)
                    .style(Style::default().bg(bg))
                    .scroll(((*scroll).min(u16::MAX as usize) as u16, 0)),
                inner,
            );
        }

        Overlay::MethodPicker { selected } => {
            let methods = crate::tui::composer::COMPOSER_METHODS;
            let modal = fixed_modal_rect(34, (methods.len() as u16) + 4, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("SELECT METHOD", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let items: Vec<ListItem<'_>> = methods
                .iter()
                .enumerate()
                .map(|(i, &m)| {
                    let is_sel = i == *selected;
                    let bg = if is_sel {
                        theme.selection_background
                    } else {
                        theme.elevated_surface
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            if is_sel { " ▸ " } else { "   " },
                            Style::default().fg(theme.accent).bg(bg),
                        ),
                        Span::styled(
                            format!("{m:<8}"),
                            Style::default()
                                .fg(theme.method_color(m))
                                .bg(bg)
                                .add_modifier(Modifier::BOLD),
                        ),
                    ]))
                    .style(Style::default().bg(bg))
                })
                .collect();
            frame.render_widget(List::new(items), inner);
        }

        Overlay::SaveRequestAs {
            name,
            file_name,
            save_to_personal,
            focused_field,
            error,
        } => {
            let modal = fixed_modal_rect(72, 13, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("SAVE REQUEST TO .HTTP FILE", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let target_label = if *save_to_personal {
                "Personal local workspace (~/.local/share/nuntio/workspaces/personal/)"
            } else {
                "Active workspace directory"
            };
            let mut lines = vec![
                Line::from(vec![
                    Span::styled(
                        if *focused_field == 0 {
                            " ▸ Name:      "
                        } else {
                            "   Name:      "
                        },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(name),
                            if *focused_field == 0 { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        if *focused_field == 1 {
                            " ▸ File:      "
                        } else {
                            "   File:      "
                        },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        format!(
                            "{}{}",
                            sanitize_terminal_inline(file_name),
                            if *focused_field == 1 { "_" } else { "" }
                        ),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(
                        if *focused_field == 2 {
                            " ▸ Workspace: "
                        } else {
                            "   Workspace: "
                        },
                        Style::default().fg(theme.accent),
                    ),
                    Span::styled(
                        format!("[ {target_label} ]"),
                        Style::default().fg(theme.success),
                    ),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "   Requests are persisted as standard, portable .http files. Saving never executes.",
                    Style::default().fg(theme.muted),
                )),
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    format!("   Error: {}", sanitize_terminal_inline(err)),
                    Style::default().fg(theme.error),
                )));
            } else {
                lines.push(Line::from(Span::styled(
                    "   Tab switch field · Space toggle workspace · Enter save · Esc cancel",
                    Style::default().fg(theme.muted),
                )));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::SaveConflict {
            file_path,
            reason,
            disk_excerpt,
            local_excerpt,
            selected_choice,
            ..
        } => {
            let modal = fixed_modal_rect(78, 17, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("EXTERNAL EDIT CONFLICT DETECTED", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let btn_style = |idx: usize, danger: bool| {
                if *selected_choice == idx {
                    Style::default()
                        .fg(theme.on_accent_fg())
                        .bg(if danger { theme.warning } else { theme.accent })
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.muted)
                }
            };

            let mut lines = vec![
                Line::from(Span::styled(
                    format!(
                        "  {} — refusing silent overwrite.",
                        sanitize_terminal_inline(reason)
                    ),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    format!(
                        "  File: {}",
                        sanitize_terminal_inline(&file_path.display().to_string())
                    ),
                    Style::default().fg(theme.muted),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "  On disk:",
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                )),
            ];
            for l in disk_excerpt.lines().take(3) {
                lines.push(Line::from(Span::styled(
                    format!("    {}", sanitize_terminal_inline(l)),
                    Style::default().fg(theme.secondary_foreground),
                )));
            }
            lines.push(Line::from(Span::styled(
                "  Local draft changes:",
                Style::default()
                    .fg(theme.warning)
                    .add_modifier(Modifier::BOLD),
            )));
            for l in local_excerpt.lines().take(3) {
                lines.push(Line::from(Span::styled(
                    format!("    {}", sanitize_terminal_inline(l)),
                    Style::default().fg(theme.foreground),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(" [ Cancel ] ", btn_style(0, false)),
                Span::raw("   "),
                Span::styled(" [ Reload Source ] ", btn_style(1, true)),
                Span::raw("   "),
                Span::styled(" [ Save as New Request ] ", btn_style(2, false)),
            ]));
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }

        Overlay::ConfirmCloseTab {
            request_title,
            selected_choice,
            ..
        } => {
            let modal = fixed_modal_rect(70, 10, area);
            frame.render_widget(Clear, modal);
            let block = panel_block("UNSAVED CHANGES IN TAB", true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let btn_style = |idx: usize, danger: bool| {
                if *selected_choice == idx {
                    Style::default()
                        .fg(theme.on_accent_fg())
                        .bg(if danger { theme.error } else { theme.accent })
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.muted)
                }
            };

            let lines = vec![
                Line::from(Span::styled(
                    format!(
                        "  '{}' has unsaved edits.",
                        sanitize_terminal_inline(request_title)
                    ),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled(" [ Cancel ] ", btn_style(0, false)),
                    Span::raw("   "),
                    Span::styled(" [ Save & Close ] ", btn_style(1, false)),
                    Span::raw("   "),
                    Span::styled(" [ Discard & Close ] ", btn_style(2, true)),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  Left/Right/Tab choose · Enter confirm · Esc cancel",
                    Style::default().fg(theme.muted),
                )),
            ];
            frame.render_widget(Paragraph::new(lines), inner);
        }

        Overlay::ConfirmSwitchWorkspace {
            target,
            draft_count,
            choices,
            selected,
        } => {
            let from = app
                .active_project
                .as_ref()
                .map(|p| sanitize_terminal_inline(&p.name))
                .unwrap_or_default();
            let to = sanitize_terminal_inline(&target.name());
            let them = if *draft_count == 1 { "it" } else { "them" };
            let restores_drafts = app.effective_config.restore_drafts.value;
            let describe = |choice: DraftChoice| match choice {
                DraftChoice::Keep if restores_drafts => (
                    format!("Keep {them} in {from}"),
                    format!(
                        "Opens {to} separately. Return to {from} to pick up where you left off."
                    ),
                ),
                DraftChoice::Keep => (
                    format!("Keep {them} in {from}"),
                    format!("Opens {to} separately. Kept until you quit (restore_drafts is off)."),
                ),
                DraftChoice::Bring => (
                    format!("Bring {them} to {to}"),
                    format!("Moves {them} out of {from}. Still unsaved until you press Ctrl+S."),
                ),
                DraftChoice::NewWorkspace => (
                    format!("Put {them} in a new workspace…"),
                    format!("You name the workspace, then {to} opens."),
                ),
                DraftChoice::Cancel => ("Cancel".to_string(), format!("Stay in {from}.")),
            };

            // Borders, heading, blank, choices, blank, two-line description, footer
            let modal = fixed_modal_rect(76, choices.len() as u16 + 8, area);
            frame.render_widget(Clear, modal);
            let block = panel_block(format!("OPEN {to}"), true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let mut lines = vec![
                Line::from(Span::styled(
                    format!(
                        "  {from} has {}.",
                        if *draft_count == 1 {
                            "1 unsaved draft".to_string()
                        } else {
                            format!("{draft_count} unsaved drafts")
                        }
                    ),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
            ];
            for (idx, choice) in choices.iter().enumerate() {
                let (marker, style) = if idx == *selected {
                    (
                        "▸",
                        Style::default()
                            .fg(theme.selection_foreground)
                            .bg(theme.selection_background)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    (" ", Style::default().fg(theme.foreground))
                };
                lines.push(Line::from(Span::styled(
                    format!(" {marker} {} ", describe(*choice).0),
                    style,
                )));
            }
            lines.push(Line::from(""));
            let [list_area, description_area, footer_area] = Layout::vertical([
                Constraint::Length(lines.len() as u16),
                Constraint::Length(2),
                Constraint::Length(1),
            ])
            .areas(inner);
            frame.render_widget(Paragraph::new(lines), list_area);
            if let Some(choice) = choices.get(*selected) {
                frame.render_widget(
                    Paragraph::new(describe(*choice).1)
                        .style(Style::default().fg(theme.secondary_foreground))
                        .wrap(Wrap { trim: true }),
                    description_area.inner(Margin::new(2, 0)),
                );
            }
            frame.render_widget(
                Paragraph::new("  ↑/↓ choose · Enter confirm · Esc cancel")
                    .style(Style::default().fg(theme.muted)),
                footer_area,
            );
        }

        Overlay::CreatePersonalWorkspace {
            name,
            error,
            then_open,
        } => {
            let modal = fixed_modal_rect(64, 9, area);
            frame.render_widget(Clear, modal);
            let title = if then_open.is_some() {
                "NEW WORKSPACE FOR YOUR DRAFTS"
            } else {
                "NEW PERSONAL LOCAL WORKSPACE"
            };
            let block = panel_block(title, true, theme);
            let inner = block.inner(modal);
            frame.render_widget(block, modal);

            let mut lines = vec![
                Line::from(vec![
                    Span::styled("  Name: ", Style::default().fg(theme.accent)),
                    Span::styled(
                        format!("{}_", sanitize_terminal_inline(name)),
                        Style::default().fg(theme.foreground),
                    ),
                ]),
                Line::from(""),
                Line::from(Span::styled(
                    "  Stored as portable .http files under ~/.local/share/nuntio/workspaces/",
                    Style::default().fg(theme.muted),
                )),
            ];
            if let Some(err) = error {
                lines.push(Line::from(Span::styled(
                    format!("  Error: {}", sanitize_terminal_inline(err)),
                    Style::default().fg(theme.error),
                )));
            } else {
                let hint = match then_open {
                    Some(target) => format!(
                        "  Enter move drafts & open {} · Esc back",
                        sanitize_terminal_inline(&target.name())
                    ),
                    None => "  Enter create & open · Esc cancel".to_string(),
                };
                lines.push(Line::from(Span::styled(
                    hint,
                    Style::default().fg(theme.muted),
                )));
            }
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
        }
    }
}
