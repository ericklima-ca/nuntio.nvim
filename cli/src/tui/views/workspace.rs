use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, Paragraph, Wrap};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::app::workspace::RequestValidationState;
use crate::load::{LoadTarget, directive_load_overrides, format_duration_short};
use crate::redact::{is_sensitive_name, redact_header_value};
use crate::tui::action::{InputPurpose, LoadOptionField, Panel, RequestTab};
use crate::tui::app::{TreeRow, TuiApp};
use crate::tui::components::{
    clip_chars, fill_surface, modal_block, render_h_divider, render_section_tabs,
    short_method_label, single_line_input_spans,
};
use crate::tui::composer::{AuthSchemeKind, RequestLifecycleState};
use crate::tui::file_picker::{
    MultipartFieldKind, detect_standalone_body_include, guess_mime_type,
    is_simplified_multipart_block, parse_simplified_multipart_fields, resolve_upload_file_info,
};
use crate::tui::glyphs::Glyph;
use crate::tui::syntax::{detect_body_syntax, highlight_body_lines, highlight_http_source_lines};
use crate::tui::theme::Icons;
use crate::tui::views::format_bytes;

/// Guide level and row range of the node the cursor is in: the children of the selected folder or
/// file, or the siblings of the selected request.
fn enclosing_tree_block(rows: &[TreeRow], cursor: usize) -> Option<(usize, Range<usize>)> {
    let selected = rows.get(cursor)?;
    let level = match selected {
        TreeRow::Request { depth, .. } => depth.checked_sub(1)?,
        other => other.depth(),
    };
    let parent = rows[..=cursor].iter().rposition(|r| r.depth() == level)?;
    let len = rows[parent + 1..]
        .iter()
        .take_while(|r| r.depth() > level)
        .count();
    Some((level, parent + 1..parent + 1 + len))
}

pub fn render_workspace_sidebar(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    let focused = app.focused_panel == Panel::Workspace;
    fill_surface(frame, area, theme.sidebar);

    if area.height < 3 || area.width < 8 {
        return;
    }

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Header row
            Constraint::Length(1), // Search field
            Constraint::Min(1),    // Collections tree
            Constraint::Length(1), // Compact footer
        ])
        .split(area);

    // 1. Borderless sidebar header with centralized workspace glyph & focus indicator
    let mut header_spans = vec![Span::styled(
        if focused { "▎ " } else { "  " },
        Style::default().fg(theme.accent).bg(theme.sidebar),
    )];
    if let Some(g) = Glyph::Workspaces.prefix_span(app.icon_mode, theme, theme.sidebar) {
        header_spans.push(g);
    }
    header_spans.push(Span::styled(
        "WORKSPACE",
        Style::default()
            .fg(if focused { theme.accent } else { theme.muted })
            .bg(theme.sidebar)
            .add_modifier(Modifier::BOLD),
    ));
    if app.workspace_loading {
        header_spans.push(Span::styled(
            " [INDEXING…]",
            Style::default().fg(theme.accent).bg(theme.sidebar),
        ));
    }
    if app.favorites_only {
        header_spans.push(Span::styled(
            " [FAVS]",
            Style::default().fg(theme.warning).bg(theme.sidebar),
        ));
    }
    if app.zoomed_panel == Some(Panel::Workspace) {
        header_spans.push(Span::styled(
            " [ZOOM · z restore]",
            Style::default().fg(theme.accent).bg(theme.sidebar),
        ));
    }

    let hdr_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(3)])
        .split(layout[0]);
    frame.render_widget(
        Paragraph::new(Line::from(header_spans)).style(Style::default().bg(theme.sidebar)),
        hdr_cols[0],
    );
    frame.render_widget(
        Paragraph::new(Span::styled(
            " + ",
            Style::default()
                .fg(theme.accent)
                .bg(theme.sidebar)
                .add_modifier(Modifier::BOLD),
        )),
        hdr_cols[1],
    );

    // 2. Persistent subtle search field
    let searching = matches!(app.active_input, Some((InputPurpose::WorkspaceSearch, _)));
    let search_box = Rect::new(
        layout[1].x + 1,
        layout[1].y,
        layout[1].width.saturating_sub(2),
        1,
    );
    let search_inner_w = search_box.width.saturating_sub(3) as usize;
    let search_line = if searching {
        Line::from(vec![
            Span::styled(
                "/",
                Style::default()
                    .fg(theme.accent)
                    .bg(theme.input_background)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "{}_",
                    clip_chars(
                        &sanitize_terminal_inline(&app.workspace_search),
                        search_inner_w
                    )
                ),
                Style::default()
                    .fg(theme.foreground)
                    .bg(theme.input_background),
            ),
        ])
    } else if !app.workspace_search.is_empty() {
        Line::from(vec![
            Span::styled(
                format!(" {} ", icons.search),
                Style::default().fg(theme.accent).bg(theme.input_background),
            ),
            Span::styled(
                clip_chars(
                    &sanitize_terminal_inline(&app.workspace_search),
                    search_inner_w,
                ),
                Style::default()
                    .fg(theme.foreground)
                    .bg(theme.input_background),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                format!(" {} ", icons.search),
                Style::default().fg(theme.muted).bg(theme.input_background),
            ),
            Span::styled(
                clip_chars("Find requests...", search_inner_w),
                Style::default().fg(theme.muted).bg(theme.input_background),
            ),
        ])
    };
    frame.render_widget(
        Paragraph::new(search_line).style(Style::default().bg(theme.input_background)),
        search_box,
    );

    // 3. Collections tree (or actionable empty state)
    let list_area = layout[2];
    if app.tree_rows.is_empty() {
        let msg = if app.workspace_loading {
            "  Indexing workspace files…"
        } else if !app.workspace_search.is_empty() {
            "  No requests match filter."
        } else if app.favorites_only {
            "  No favorite requests yet.\n  Press * on a request to star it."
        } else {
            "  No .http / .rest files yet.\n\n  Press Ctrl+N for a new request\n  or N to import cURL."
        };
        frame.render_widget(
            Paragraph::new(msg)
                .style(Style::default().fg(theme.muted).bg(theme.sidebar))
                .wrap(Wrap { trim: false }),
            list_area,
        );
    } else {
        let visible_height = list_area.height as usize;
        let scroll_offset = if visible_height > 0 && app.tree_selected >= visible_height {
            app.tree_selected - visible_height + 1
        } else {
            0
        };
        let avail_w = list_area.width as usize;
        // Narrow sidebars trade indentation for label space
        let indent_w = if avail_w >= 30 { 2 } else { 1 };
        let cursor_block = enclosing_tree_block(&app.tree_rows, app.tree_selected);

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
                    theme.sidebar
                };
                let bar = if is_cursor && focused { "▎" } else { " " };

                // Focus bar, then one guide per ancestor. The guide of the node that holds the
                // cursor is brighter, so it is clear which file or folder the cursor is in.
                let depth = row.depth();
                let mut prefix = vec![
                    Span::styled(bar, Style::default().fg(theme.accent).bg(row_bg)),
                    Span::styled(" ", Style::default().bg(row_bg)),
                ];
                for level in 0..depth {
                    let holds_cursor = cursor_block
                        .as_ref()
                        .is_some_and(|(l, rows)| *l == level && rows.contains(&idx));
                    let color = if holds_cursor {
                        theme.accent
                    } else {
                        theme.border
                    };
                    prefix.push(Span::styled(
                        format!("{:<indent_w$}", icons.indent_guide),
                        Style::default().fg(color).bg(row_bg),
                    ));
                }
                let prefix_w = 2 + depth * indent_w;

                let line = match row {
                    TreeRow::Directory {
                        rel_path,
                        expanded,
                        doc_count,
                    } => {
                        let is_scratch = rel_path == "[Scratchpad]";
                        let caret = if *expanded {
                            icons.caret_open
                        } else {
                            icons.caret_closed
                        };
                        let folder_glyph = if is_scratch {
                            Glyph::Scratchpad
                        } else if *expanded {
                            Glyph::FolderOpen
                        } else {
                            Glyph::FolderClosed
                        };
                        // The trailing slash tells folders apart from request files
                        let label_text = if is_scratch {
                            "Scratchpad".to_string()
                        } else {
                            format!("{rel_path}/")
                        };
                        let right_text = if is_scratch {
                            format!("{doc_count} draft")
                        } else if *doc_count == 1 {
                            "1 file".to_string()
                        } else {
                            format!("{doc_count} files")
                        };
                        let mut spans = prefix;
                        spans.push(Span::styled(
                            format!("{caret} "),
                            Style::default().fg(theme.muted).bg(row_bg),
                        ));
                        let mut used = prefix_w + 2;
                        if (is_scratch || app.icon_mode == crate::tui::glyphs::IconMode::Nerd)
                            && let Some(fg_span) =
                                folder_glyph.prefix_span(app.icon_mode, theme, row_bg)
                        {
                            used += fg_span.content.chars().count();
                            spans.push(fg_span);
                        }
                        let right_w = right_text.chars().count() + 2;
                        let name = clip_chars(
                            &sanitize_terminal_inline(&label_text),
                            avail_w.saturating_sub(used + right_w),
                        );
                        used += name.chars().count();
                        spans.push(Span::styled(
                            name,
                            Style::default()
                                .fg(if is_cursor {
                                    theme.selection_foreground
                                } else {
                                    theme.muted
                                })
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ));
                        let pad = avail_w.saturating_sub(used + right_w).max(1);
                        spans.push(Span::styled(" ".repeat(pad), Style::default().bg(row_bg)));
                        spans.push(Span::styled(
                            format!("{right_text} "),
                            Style::default().fg(theme.dimmed).bg(row_bg),
                        ));
                        Line::from(spans)
                    }
                    TreeRow::Document {
                        display_name,
                        expanded,
                        request_count,
                        has_error,
                        ..
                    } => {
                        let is_scratch = display_name == "[Scratchpad]";
                        let caret = if *expanded {
                            icons.caret_open
                        } else {
                            icons.caret_closed
                        };
                        let folder_glyph = if is_scratch {
                            Glyph::Scratchpad
                        } else if *expanded {
                            Glyph::FolderOpen
                        } else {
                            Glyph::FolderClosed
                        };
                        let clean_name = if is_scratch {
                            "Scratchpad"
                        } else {
                            display_name
                                .strip_suffix(".http")
                                .or_else(|| display_name.strip_suffix(".rest"))
                                .unwrap_or(display_name)
                        };
                        let err_tag = if *has_error { " !" } else { "" };
                        let right_text = if is_scratch {
                            format!(
                                "{request_count} {}",
                                if *request_count == 1 {
                                    "draft"
                                } else {
                                    "drafts"
                                }
                            )
                        } else {
                            format!("{request_count}{err_tag}")
                        };
                        let mut spans = prefix;
                        spans.push(Span::styled(
                            format!("{caret} "),
                            Style::default().fg(theme.muted).bg(row_bg),
                        ));
                        let mut used = prefix_w + 2;
                        if (is_scratch || app.icon_mode == crate::tui::glyphs::IconMode::Nerd)
                            && let Some(fg_span) =
                                folder_glyph.prefix_span(app.icon_mode, theme, row_bg)
                        {
                            used += fg_span.content.chars().count();
                            spans.push(fg_span);
                        }
                        let right_w = right_text.chars().count() + 2;
                        let clipped = clip_chars(
                            &sanitize_terminal_inline(clean_name),
                            avail_w.saturating_sub(used + right_w),
                        );
                        used += clipped.chars().count();
                        spans.push(Span::styled(
                            clipped,
                            Style::default()
                                .fg(if is_cursor {
                                    theme.selection_foreground
                                } else {
                                    theme.foreground
                                })
                                .bg(row_bg)
                                .add_modifier(Modifier::BOLD),
                        ));
                        let pad = avail_w.saturating_sub(used + right_w).max(1);
                        spans.push(Span::styled(" ".repeat(pad), Style::default().bg(row_bg)));
                        spans.push(Span::styled(
                            format!("{right_text} "),
                            Style::default()
                                .fg(if *has_error {
                                    theme.danger
                                } else {
                                    theme.dimmed
                                })
                                .bg(row_bg),
                        ));
                        Line::from(spans)
                    }
                    TreeRow::Request { stable_id, .. } => {
                        let is_active_req = app.selected_request_id.as_deref() == Some(stable_id);
                        let is_fav = app.favorite_request_ids.contains(stable_id);
                        let latest_exec = app
                            .request_latest_exec
                            .get(stable_id)
                            .and_then(|eid| app.executions.get(eid));
                        let is_running = latest_exec.is_some_and(|e| e.phase.is_active())
                            || (app.active_load_cancel.is_some()
                                && app.active_load_request_id.as_deref() == Some(stable_id));
                        let state = app.request_lifecycle_state_for(stable_id);
                        let req_entry = app
                            .workspace
                            .as_ref()
                            .and_then(|w| w.find_request(stable_id));
                        let validation = req_entry.map(|(_, r)| &r.validation);
                        let has_auth_hdr = req_entry.is_some_and(|(_, r)| {
                            r.block.headers.iter().any(|h| {
                                h.name.eq_ignore_ascii_case("authorization")
                                    || h.name.eq_ignore_ascii_case("x-api-key")
                            })
                        });

                        // Build right-aligned receding metadata + semantic state glyph
                        let mut right_spans: Vec<Span<'static>> = Vec::new();
                        let mut right_w = 0usize;

                        if is_fav {
                            let star = Glyph::Favorite.str(app.icon_mode);
                            if !star.is_empty() {
                                right_spans.push(Span::styled(
                                    format!("{star} "),
                                    Style::default().fg(theme.warning).bg(row_bg),
                                ));
                                right_w += star.chars().count() + 1;
                            }
                        }

                        if is_running {
                            let g = Glyph::Streaming.str(app.icon_mode);
                            let txt = if g.is_empty() {
                                "Live ".to_string()
                            } else {
                                format!("{g} Live ")
                            };
                            right_w += txt.chars().count();
                            right_spans.push(Span::styled(
                                txt,
                                Style::default()
                                    .fg(theme.streaming)
                                    .bg(row_bg)
                                    .add_modifier(Modifier::BOLD),
                            ));
                        } else if state == RequestLifecycleState::Conflict {
                            let g = Glyph::Conflict.str(app.icon_mode);
                            let txt = if g.is_empty() {
                                "! ".to_string()
                            } else {
                                format!("{g} ")
                            };
                            right_w += txt.chars().count();
                            right_spans.push(Span::styled(
                                txt,
                                Style::default().fg(theme.danger).bg(row_bg),
                            ));
                        } else if state == RequestLifecycleState::Modified {
                            let g = Glyph::Modified.str(app.icon_mode);
                            let txt = if g.is_empty() {
                                "* ".to_string()
                            } else {
                                format!("{g} ")
                            };
                            right_w += txt.chars().count();
                            right_spans.push(Span::styled(
                                txt,
                                Style::default().fg(theme.warning).bg(row_bg),
                            ));
                        } else if matches!(
                            validation,
                            Some(RequestValidationState::Unsupported { .. })
                        ) {
                            right_w += 2;
                            right_spans.push(Span::styled(
                                "! ",
                                Style::default().fg(theme.warning).bg(row_bg),
                            ));
                        } else if let Some(exec) = latest_exec {
                            let is_ok = exec.is_success_status();
                            let code_label = exec
                                .status
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| exec.compact_status_badge());
                            let state_glyph = if is_ok {
                                Glyph::Completed.str(app.icon_mode)
                            } else {
                                Glyph::Failed.str(app.icon_mode)
                            };
                            let status_color = if is_ok { theme.success } else { theme.danger };
                            let txt = if state_glyph.is_empty() {
                                format!("{code_label} ")
                            } else {
                                format!("{state_glyph} {code_label} ")
                            };
                            right_w += txt.chars().count();
                            right_spans.push(Span::styled(
                                txt,
                                Style::default().fg(status_color).bg(row_bg),
                            ));
                        } else if has_auth_hdr {
                            let lock = Glyph::Protected.str(app.icon_mode);
                            if !lock.is_empty() {
                                right_w += lock.chars().count() + 1;
                                right_spans.push(Span::styled(
                                    format!("{lock} "),
                                    Style::default().fg(theme.dimmed).bg(row_bg),
                                ));
                            }
                        }

                        let (eff_method, eff_label) = app.tab_display_meta(stable_id);
                        let padded_method = short_method_label(&eff_method);
                        let label_fg = if is_cursor {
                            theme.selection_foreground
                        } else if is_active_req {
                            theme.foreground
                        } else {
                            theme.secondary_foreground
                        };
                        let label_mod = if is_active_req || is_cursor {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        };
                        let prefix_w = prefix_w + 5; // method(4) + " "(1)
                        let label_budget = avail_w.saturating_sub(prefix_w + right_w + 1);
                        let clipped_label =
                            clip_chars(&sanitize_terminal_inline(&eff_label), label_budget);
                        let label_w = clipped_label.chars().count();

                        let mut spans = prefix;
                        spans.extend([
                            Span::styled(
                                format!("{padded_method} "),
                                Style::default()
                                    .fg(theme.method_color(&eff_method))
                                    .bg(row_bg)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                clipped_label,
                                Style::default()
                                    .fg(label_fg)
                                    .bg(row_bg)
                                    .add_modifier(label_mod),
                            ),
                        ]);
                        if !right_spans.is_empty() {
                            let pad = avail_w.saturating_sub(prefix_w + label_w + right_w).max(1);
                            spans.push(Span::styled(" ".repeat(pad), Style::default().bg(row_bg)));
                            spans.extend(right_spans);
                        }
                        Line::from(spans)
                    }
                };
                // Highlight the whole row, including any space after its text
                ListItem::new(line).style(Style::default().bg(row_bg))
            })
            .collect();

        frame.render_widget(
            List::new(items).style(Style::default().bg(theme.sidebar)),
            list_area,
        );
    }

    // 4. Compact collection footer
    let (docs, reqs) = app.workspace_collection_stats();
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!(
                "  {docs} {} · {reqs} {}",
                if docs == 1 { "file" } else { "files" },
                if reqs == 1 { "request" } else { "requests" }
            ),
            Style::default().fg(theme.muted).bg(theme.sidebar),
        ))
        .style(Style::default().bg(theme.sidebar)),
        layout[3],
    );
}

pub fn render_request_inspector(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    let focused = app.focused_panel == Panel::Request;
    fill_surface(frame, area, theme.canvas);

    if area.height < 3 || area.width < 12 {
        return;
    }

    let Some((doc, req)) = app.selected_request() else {
        let empty = Paragraph::new(vec![
            Line::from(Span::styled(
                "  REQUEST",
                Style::default()
                    .fg(if focused { theme.accent } else { theme.muted })
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Select a request in the Workspace sidebar or press Ctrl+N to start building.",
                Style::default().fg(theme.muted),
            )),
            Line::from(Span::styled(
                "  Browsing never sends HTTP or gRPC requests.",
                Style::default().fg(theme.muted),
            )),
        ])
        .style(Style::default().bg(theme.canvas))
        .wrap(Wrap { trim: false });
        frame.render_widget(empty, area);
        return;
    };

    let eff_block = app
        .effective_selected_block()
        .unwrap_or_else(|| req.block.clone());
    let lifecycle = app.current_request_lifecycle_state();

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // Row 0: Breadcrumb + Lifecycle state + [Save]
            Constraint::Length(1), // Row 1: Persistent Interactive Composer Bar (`[GET ▾] URL [Send ▸]`)
            Constraint::Length(1), // Row 2: Section Tabs with counts
            Constraint::Length(1), // Row 3: Subtle hairline divider
            Constraint::Min(1),    // Row 4+: Tab content
        ])
        .split(area);

    // Row 0: Breadcrumb + explicit lifecycle state + Save button
    let collection_label = doc
        .rel_path
        .strip_suffix(".http")
        .or_else(|| doc.rel_path.strip_suffix(".rest"))
        .unwrap_or(&doc.rel_path);
    let req_display_name = eff_block.name.as_deref().unwrap_or(req.label.as_str());

    let (state_text, state_color) = match lifecycle {
        RequestLifecycleState::Saved => ("Saved".to_string(), theme.muted),
        RequestLifecycleState::Modified => (format!("{} Modified", icons.modified), theme.warning),
        RequestLifecycleState::Temporary => ("Temporary".to_string(), theme.streaming),
        RequestLifecycleState::Conflict => ("! Conflict".to_string(), theme.error),
        RequestLifecycleState::Missing => ("! Missing".to_string(), theme.error),
    };

    let save_action_active = matches!(
        lifecycle,
        RequestLifecycleState::Modified
            | RequestLifecycleState::Temporary
            | RequestLifecycleState::Conflict
    );
    let top_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(16), Constraint::Length(11)])
        .split(layout[0]);

    let clean_coll = sanitize_terminal_inline(collection_label);
    let clean_name = sanitize_terminal_inline(req_display_name);
    let badge_str = format!("  [{state_text}]");
    let zoom_str = if app.zoomed_panel == Some(Panel::Request) {
        "  [ZOOM · z restore]"
    } else {
        ""
    };
    let fixed_w = 2usize // "▎ " / "  "
        + "REQUEST".len()
        + 3 // " · "
        + clean_coll.chars().count()
        + 3 // " / "
        + badge_str.chars().count()
        + zoom_str.chars().count()
        + 1; // breathing space before Save ^S
    let name_budget = (top_cols[0].width as usize).saturating_sub(fixed_w).max(8);
    let clipped_name = clip_chars(&clean_name, name_budget);

    let mut crumb_spans = vec![
        Span::styled(
            if focused { "▎ " } else { "  " },
            Style::default().fg(theme.accent).bg(theme.canvas),
        ),
        Span::styled(
            "REQUEST",
            Style::default()
                .fg(if focused { theme.accent } else { theme.muted })
                .bg(theme.canvas)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" · ", Style::default().fg(theme.muted).bg(theme.canvas)),
        Span::styled(
            clean_coll,
            Style::default().fg(theme.muted).bg(theme.canvas),
        ),
        Span::styled(" / ", Style::default().fg(theme.border).bg(theme.canvas)),
        Span::styled(
            clipped_name,
            Style::default()
                .fg(theme.foreground)
                .bg(theme.canvas)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            badge_str,
            Style::default()
                .fg(state_color)
                .bg(theme.canvas)
                .add_modifier(if lifecycle != RequestLifecycleState::Saved {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ),
    ];
    if !zoom_str.is_empty() {
        crumb_spans.push(Span::styled(
            zoom_str,
            Style::default().fg(theme.accent).bg(theme.canvas),
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(crumb_spans)).style(Style::default().bg(theme.canvas)),
        top_cols[0],
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            " Save ^S ",
            Style::default()
                .fg(if save_action_active {
                    theme.accent
                } else {
                    theme.muted
                })
                .bg(if save_action_active {
                    theme.surface
                } else {
                    theme.canvas
                })
                .add_modifier(if save_action_active {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        )]))
        .style(Style::default().bg(theme.canvas)),
        top_cols[1],
    );

    // Row 1: Persistent Interactive Request Composer Bar (`[ GET ▾ ]  {{BASE_URL}}/path   [ Send ▸ ]`)
    if req.block.is_plan {
        let bar_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(12), Constraint::Length(10)])
            .split(layout[1]);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ", Style::default().bg(theme.canvas)),
                Span::styled(
                    format!(" LOAD {} ", sanitize_terminal_inline(&req.label)),
                    Style::default()
                        .fg(theme.streaming)
                        .bg(theme.surface)
                        .add_modifier(Modifier::BOLD),
                ),
            ]))
            .style(Style::default().bg(theme.canvas)),
            bar_cols[0],
        );
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ", Style::default().bg(theme.canvas)),
                Span::styled(
                    format!(" Run {}  ", icons.send),
                    Style::default()
                        .fg(theme.on_accent_fg())
                        .bg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            ]))
            .style(Style::default().bg(theme.canvas)),
            bar_cols[1],
        );
    } else {
        let composer_method = eff_block.method.clone();
        let composer_method_color = theme.method_color(&eff_block.method);
        let composer_target = eff_block.url.clone();
        let bar_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(10), // Method selector pill
                Constraint::Min(10),    // Editable URL bar
                Constraint::Length(10), // Prominent Send button
            ])
            .split(layout[1]);

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ", Style::default().bg(theme.canvas)),
                Span::styled(
                    format!(
                        " {:<4} {} ",
                        short_method_label(&composer_method).trim(),
                        icons.dropdown
                    ),
                    Style::default()
                        .fg(composer_method_color)
                        .bg(theme.surface)
                        .add_modifier(Modifier::BOLD),
                ),
            ]))
            .style(Style::default().bg(theme.canvas)),
            bar_cols[0],
        );

        let url_editing = app.url_editor.is_some();
        let url_w = bar_cols[1].width.saturating_sub(2) as usize;
        let url_spans = if let Some(ed) = &app.url_editor {
            single_line_input_spans(
                &ed.text,
                ed.cursor_col,
                url_w,
                true,
                "Enter URL or paste cURL...",
                theme,
            )
        } else {
            single_line_input_spans(
                &composer_target,
                0,
                url_w,
                false,
                "Press Ctrl+L or click to enter URL...",
                theme,
            )
        };
        let mut url_line_spans = vec![Span::styled(
            " ",
            Style::default().bg(theme.input_background),
        )];
        url_line_spans.extend(url_spans);
        frame.render_widget(
            Paragraph::new(Line::from(url_line_spans)).style(
                Style::default()
                    .bg(theme.input_background)
                    .add_modifier(if url_editing {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
            bar_cols[1],
        );

        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" ", Style::default().bg(theme.canvas)),
                Span::styled(
                    format!(" Send {} ", icons.send),
                    Style::default()
                        .fg(theme.on_accent_fg())
                        .bg(theme.accent)
                        .add_modifier(Modifier::BOLD),
                ),
            ]))
            .style(Style::default().bg(theme.canvas)),
            bar_cols[2],
        );
    }

    // Row 2: Borderless Section Tabs with meaningful counts
    let tabs_slice = app.request_tabs_for_selected();
    let req_is_grpc = app.selected_request_is_grpc();
    let active_tab = app.effective_request_tab();
    let tab_labels: Vec<String> = tabs_slice
        .iter()
        .map(|&t| app.request_tab_display_label(t, req_is_grpc))
        .collect();
    let selected_tab_idx = tabs_slice
        .iter()
        .position(|t| *t == active_tab)
        .unwrap_or(0);
    render_section_tabs(
        frame,
        layout[2],
        &tab_labels,
        selected_tab_idx,
        focused,
        theme.canvas,
        theme,
    );

    // Row 3: Subtle hairline divider
    render_h_divider(frame, layout[3], theme.border, theme.canvas);

    let content_area = layout[4];

    // Static validation warning/unsupported banner when present
    let body_area = match &req.validation {
        RequestValidationState::Unsupported {
            line,
            feature,
            detail,
        } if content_area.height >= 4 => {
            let needs_transport_switch =
                detail.contains("--transport curl") || detail.contains("native transport");
            let action_hint = if needs_transport_switch {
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
            .style(Style::default().bg(theme.surface))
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
                ]))
                .style(Style::default().bg(theme.surface)),
                split[0],
            );
            split[1]
        }
        _ => content_area,
    };

    match active_tab {
        RequestTab::Load => render_load_tab(frame, body_area, app, req),
        RequestTab::Params => render_params_tab(frame, body_area, app),
        RequestTab::Auth => render_auth_tab(frame, body_area, app),
        RequestTab::Headers => render_headers_tab(frame, body_area, app),
        RequestTab::Body => render_body_tab(frame, body_area, app, doc, &eff_block),
        RequestTab::Tests => render_tests_tab(frame, body_area, app),
        RequestTab::Variables => render_variables_tab(frame, body_area, app),
        RequestTab::Preview => render_preview_tab(frame, body_area, app),
        RequestTab::Source => render_source_tab(frame, body_area, app, doc, req),
    }

    // Floating variable autocomplete popup anchored below the URL bar during inline editing
    render_url_var_completion_popup(frame, content_area, app);
}

fn render_url_var_completion_popup(frame: &mut Frame<'_>, content_area: Rect, app: &TuiApp) {
    let Some(ed) = &app.url_editor else {
        return;
    };
    if !ed.has_visible_popup() || content_area.height < 4 || content_area.width < 28 {
        return;
    }
    let theme = &app.theme;
    let total = ed.suggestions.len();
    let visible = total.min((content_area.height.saturating_sub(2) as usize).clamp(1, 6));
    let popup_h = (visible as u16) + 2;
    let popup_w = content_area.width.saturating_sub(4).clamp(28, 66);
    let popup_rect = Rect::new(
        content_area.x.saturating_add(2),
        content_area.y,
        popup_w,
        popup_h,
    );

    frame.render_widget(Clear, popup_rect);
    let block = modal_block(
        format!(
            "VARIABLES ({}/{total}) · Tab/Enter insert",
            ed.suggestion_idx + 1
        ),
        theme,
    );
    let inner = block.inner(popup_rect);
    frame.render_widget(block, popup_rect);

    let sel = ed.suggestion_idx.min(total.saturating_sub(1));
    let scroll = if sel >= visible { sel - visible + 1 } else { 0 };
    let items: Vec<ListItem<'_>> = ed
        .suggestions
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible)
        .map(|(i, item)| {
            let is_sel = i == sel;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.elevated_surface
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▸ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<18} ", sanitize_terminal_inline(&item.name)),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else {
                            theme.variable
                        })
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<22} ", sanitize_terminal_inline(&item.preview)),
                    Style::default()
                        .fg(if item.sensitive {
                            theme.warning
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
                Span::styled(
                    sanitize_terminal_inline(&item.source_label),
                    Style::default().fg(theme.muted).bg(bg),
                ),
            ]))
        })
        .collect();
    frame.render_widget(List::new(items), inner);
}

fn render_auth_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    let detected = app.detected_auth();
    let focused = app.focused_panel == Panel::Request;
    let selected = app
        .req_row_selected
        .min(AuthSchemeKind::ALL.len().saturating_sub(1));

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);

    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            format!("  {:<20} {:<28} {}", "SCHEME", "CREDENTIAL", "SOURCE"),
            Style::default()
                .fg(theme.muted)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        )]))
        .style(Style::default().bg(theme.surface)),
        split[0],
    );

    let mut items: Vec<ListItem<'_>> = AuthSchemeKind::ALL
        .iter()
        .enumerate()
        .map(|(i, &scheme)| {
            let is_sel = focused && i == selected;
            let is_active = detected.kind == scheme;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            let dot = if is_active {
                icons.modified
            } else {
                icons.unchecked
            };
            let cred_display = if !is_active || scheme == AuthSchemeKind::None {
                "—".to_string()
            } else if app.req_reveal_secrets || detected.value.starts_with("{{") {
                sanitize_terminal_inline(&detected.value)
            } else {
                "•••••••••• (v reveal)".to_string()
            };
            let source_display = if is_active { detected.origin } else { "" };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{dot} "),
                    Style::default()
                        .fg(if is_active {
                            theme.success
                        } else {
                            theme.muted
                        })
                        .bg(bg),
                ),
                Span::styled(
                    format!("{:<18} ", scheme.label()),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else if is_active {
                            theme.foreground
                        } else {
                            theme.secondary_foreground
                        })
                        .bg(bg)
                        .add_modifier(if is_active || is_sel {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(
                    format!("{:<28} ", clip_chars(&cred_display, 26)),
                    Style::default()
                        .fg(if detected.value.starts_with("{{") && is_active {
                            theme.variable
                        } else {
                            theme.muted
                        })
                        .bg(bg),
                ),
                Span::styled(source_display, Style::default().fg(theme.accent).bg(bg)),
            ]))
        })
        .collect();

    items.push(ListItem::new(Line::from("")));
    items.push(ListItem::new(Line::from(Span::styled(
        "  Enter configure scheme · v reveal · Projects directly into standard Authorization / API-Key headers.",
        Style::default().fg(theme.muted).bg(theme.canvas),
    ))));

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        split[1],
    );
}

fn render_tests_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let assertions = app.display_assertions();
    let focused = app.focused_panel == Panel::Request;

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "  ASSERTIONS (# @assert)   ·   a add · Enter edit · d remove · Ctrl+S save",
            Style::default()
                .fg(theme.muted)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.surface)),
        split[0],
    );

    if assertions.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  No `# @assert` checks defined for this request yet.",
                    Style::default().fg(theme.muted),
                )),
                Line::from(Span::styled(
                    "  Press `a` to add an assertion (e.g. `status == 200` or `body $.ok == true`).",
                    Style::default().fg(theme.accent),
                )),
            ])
            .style(Style::default().bg(theme.canvas)),
            split[1],
        );
        return;
    }

    let selected = app.req_row_selected.min(assertions.len().saturating_sub(1));
    let mut items: Vec<ListItem<'_>> = assertions
        .iter()
        .enumerate()
        .map(|(i, expr)| {
            let is_sel = focused && i == selected;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:>2}. ", i + 1),
                    Style::default().fg(theme.muted).bg(bg),
                ),
                Span::styled(
                    sanitize_terminal_inline(expr),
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
    items.push(ListItem::new(Line::from(Span::styled(
        "  + Add assertion (a)",
        Style::default().fg(theme.muted).bg(theme.canvas),
    ))));

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        split[1],
    );
}

fn render_load_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &TuiApp,
    req: &crate::app::workspace::WorkspaceRequest,
) {
    let theme = &app.theme;
    let focused = app.focused_panel == Panel::Request;
    let overrides = app.selected_load_override();
    let declared = directive_load_overrides(&req.block);
    let preview = app.selected_load_plan_preview();
    let prepared = preview.as_ref().and_then(|p| p.as_ref().ok());

    let kind_label = if req.block.is_plan {
        "Scenario plan"
    } else {
        "Single request"
    };
    let mut lines: Vec<Line<'_>> = vec![Line::from(vec![
        Span::styled(
            format!(" Load Test · {kind_label} "),
            Style::default()
                .fg(theme.streaming)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if overrides.is_empty() {
                "· Enter edit · u reset · r/L run".to_string()
            } else {
                format!(
                    "· {} temp override(s) · Enter edit · u reset · r/L run",
                    overrides.count()
                )
            },
            Style::default().fg(theme.muted),
        ),
    ])];

    let selected = app
        .req_row_selected
        .min(LoadOptionField::ALL.len().saturating_sub(1));
    for (i, field) in LoadOptionField::ALL.iter().enumerate() {
        let (value, is_override, is_declared) = match field {
            LoadOptionField::Requests => (
                prepared
                    .and_then(|p| p.options.requests)
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "— (until duration)".to_string()),
                overrides.requests.is_some(),
                declared.requests.is_some(),
            ),
            LoadOptionField::Concurrency => (
                prepared
                    .map(|p| format!("{} VU", p.options.concurrency))
                    .unwrap_or_else(|| "—".to_string()),
                overrides.concurrency.is_some(),
                declared.concurrency.is_some(),
            ),
            LoadOptionField::Duration => (
                prepared
                    .and_then(|p| p.options.duration_ms)
                    .map(format_duration_short)
                    .unwrap_or_else(|| "—".to_string()),
                overrides.duration_ms.is_some(),
                declared.duration_ms.is_some(),
            ),
            LoadOptionField::Timeout => (
                prepared
                    .map(|p| format_duration_short(p.options.timeout_ms))
                    .unwrap_or_else(|| "—".to_string()),
                overrides.timeout_ms.is_some(),
                declared.timeout_ms.is_some(),
            ),
        };
        let is_sel = focused && i == selected;
        let bg = if is_sel {
            theme.selection_background
        } else {
            theme.canvas
        };
        let (origin, origin_color) = if is_override {
            ("[override]", theme.warning)
        } else if is_declared {
            ("[# @load]", theme.accent)
        } else {
            ("[default]", theme.muted)
        };
        lines.push(Line::from(vec![
            Span::styled(
                if is_sel { "▎ " } else { "  " },
                Style::default().fg(theme.accent).bg(bg),
            ),
            Span::styled(
                format!("{:<13}", field.label()),
                Style::default().fg(theme.syntax_key).bg(bg),
            ),
            Span::styled(
                format!("{value:<20}"),
                Style::default()
                    .fg(if is_sel {
                        theme.selection_foreground
                    } else {
                        theme.foreground
                    })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(origin, Style::default().fg(origin_color).bg(bg)),
        ]));
    }
    lines.push(Line::from(""));

    match &preview {
        Some(Err(err)) => {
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
        Some(Ok(prep)) => {
            match &prep.target {
                LoadTarget::SingleRequest { .. } => {
                    lines.push(Line::from(vec![
                        Span::styled(" Target    ", Style::default().fg(theme.syntax_key)),
                        Span::styled(
                            format!("{} ", req.block.method),
                            Style::default()
                                .fg(theme.method_color(&req.block.method))
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            sanitize_terminal_inline(&req.block.url),
                            Style::default().fg(theme.foreground),
                        ),
                    ]));
                }
                LoadTarget::ScenarioPlan {
                    scenarios,
                    total_weight,
                    ..
                } => {
                    lines.push(Line::from(Span::styled(
                        format!(" Scenarios ({})", scenarios.len()),
                        Style::default()
                            .fg(theme.syntax_key)
                            .add_modifier(Modifier::BOLD),
                    )));
                    for sc in scenarios {
                        let pct = if *total_weight > 0 {
                            sc.weight as f64 * 100.0 / *total_weight as f64
                        } else {
                            100.0
                        };
                        let mut spans = vec![
                            Span::styled(
                                format!("  ▸ {} ", sanitize_terminal_inline(&sc.name)),
                                Style::default()
                                    .fg(theme.foreground)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                format!("weight {} ({pct:.0}%)", sc.weight),
                                Style::default().fg(theme.muted),
                            ),
                        ];
                        if let Some(think) = sc.think {
                            spans.push(Span::styled(
                                if think.min_ms == think.max_ms {
                                    format!(" · think {}", format_duration_short(think.min_ms))
                                } else {
                                    format!(
                                        " · think {}..{}",
                                        format_duration_short(think.min_ms),
                                        format_duration_short(think.max_ms)
                                    )
                                },
                                Style::default().fg(theme.muted),
                            ));
                        }
                        lines.push(Line::from(spans));
                        let steps = sc
                            .step_names
                            .iter()
                            .map(|n| sanitize_terminal_inline(n))
                            .collect::<Vec<_>>()
                            .join(" → ");
                        lines.push(Line::from(vec![
                            Span::styled("    steps: ", Style::default().fg(theme.muted)),
                            Span::styled(steps, Style::default().fg(theme.accent)),
                        ]));
                    }
                }
            }
            if let Some(feeder) = &prep.data_feeder {
                lines.push(Line::from(vec![
                    Span::styled(" Data      ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        sanitize_terminal_inline(&feeder.summary()),
                        Style::default().fg(theme.syntax_string),
                    ),
                ]));
                let cols = feeder.columns();
                if !cols.is_empty() {
                    lines.push(Line::from(vec![
                        Span::styled("   vars    ", Style::default().fg(theme.muted)),
                        Span::styled(
                            sanitize_terminal_inline(
                                &cols
                                    .iter()
                                    .map(|c| format!("{{{{data.{c}}}}}"))
                                    .collect::<Vec<_>>()
                                    .join(" "),
                            ),
                            Style::default().fg(theme.variable),
                        ),
                    ]));
                }
                if let Some(row) = feeder.first_row() {
                    let sample = row
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    lines.push(Line::from(vec![
                        Span::styled("   row #1  ", Style::default().fg(theme.muted)),
                        Span::styled(
                            sanitize_terminal_inline(&sample),
                            Style::default().fg(theme.foreground),
                        ),
                    ]));
                }
            }
            let assert_count = req.block.metadata.get("assert").map_or(0, Vec::len);
            if assert_count > 0 {
                lines.push(Line::from(vec![
                    Span::styled(" Checks    ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        format!("{assert_count} # @assert per iteration"),
                        Style::default().fg(theme.foreground),
                    ),
                ]));
            }
            lines.push(Line::from(vec![
                Span::styled(" Env       ", Style::default().fg(theme.syntax_key)),
                Span::styled(
                    format!(
                        "{} · {} transport",
                        sanitize_terminal_inline(&app.active_env),
                        match app.effective_config.transport.value {
                            crate::transport::TransportMode::Native => "Native",
                            crate::transport::TransportMode::Curl => "Curl",
                        }
                    ),
                    Style::default().fg(theme.foreground),
                ),
            ]));
        }
        None => {}
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Overrides are temporary (in-memory only). Starting a run always asks for confirmation.",
        Style::default().fg(theme.muted),
    )));

    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.canvas))
            .scroll((app.req_preview_scroll.min(u16::MAX as usize) as u16, 0))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn render_params_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    let params = app.display_query_params();

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("       {:<19} {}", "KEY", "VALUE"),
            Style::default()
                .fg(theme.muted)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.surface)),
        split[0],
    );

    if params.is_empty() {
        frame.render_widget(
            Paragraph::new("  + Add parameter (press `a`)")
                .style(Style::default().fg(theme.muted).bg(theme.canvas)),
            split[1],
        );
        return;
    }

    let focused = app.focused_panel == Panel::Request;
    let selected = app.req_row_selected.min(params.len().saturating_sub(1));
    let mut items: Vec<ListItem<'_>> = params
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let is_sel = focused && i == selected;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            let display_val = if (is_sensitive_name(&p.key)
                || crate::redact::looks_like_credential(&p.value))
                && !app.req_reveal_secrets
            {
                "••••••••".to_string()
            } else {
                sanitize_terminal_inline(&p.value)
            };
            let check = if p.enabled {
                format!("[{}]", icons.check)
            } else {
                "[ ]".to_string()
            };
            let key_fg = if !p.enabled {
                theme.muted
            } else {
                theme.syntax_key
            };
            let val_fg = if is_sel {
                theme.selection_foreground
            } else if !p.enabled {
                theme.muted
            } else if display_val.contains("{{") {
                theme.variable
            } else {
                theme.foreground
            };
            let badge = if !p.enabled {
                "  [Disabled]"
            } else if p.modified {
                "  [Modified]"
            } else {
                ""
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{check}  "),
                    Style::default()
                        .fg(if p.enabled {
                            theme.success
                        } else {
                            theme.muted
                        })
                        .bg(bg),
                ),
                Span::styled(
                    format!("{:<19}", sanitize_terminal_inline(&p.key)),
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
    items.push(ListItem::new(Line::from(Span::styled(
        "  +  Add parameter (a)",
        Style::default().fg(theme.muted).bg(theme.canvas),
    ))));

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        split[1],
    );
}

fn render_headers_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    let rows = app.display_headers();

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!("       {:<20} {:<26} {}", "HEADER", "VALUE", "SOURCE"),
            Style::default()
                .fg(theme.muted)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        )))
        .style(Style::default().bg(theme.surface)),
        split[0],
    );

    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new("  + Add header (press `a`)")
                .style(Style::default().fg(theme.muted).bg(theme.canvas)),
            split[1],
        );
        return;
    }

    let focused = app.focused_panel == Panel::Request;
    let selected = app.req_row_selected.min(rows.len().saturating_sub(1));
    let mut items: Vec<ListItem<'_>> = rows
        .iter()
        .enumerate()
        .map(|(i, (name, val, origin, enabled))| {
            let is_sel = focused && i == selected;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            let display_val = if app.req_reveal_secrets {
                sanitize_terminal_inline(val)
            } else {
                sanitize_terminal_inline(&redact_header_value(name, val))
            };
            let check = if *enabled {
                format!("[{}]", icons.check)
            } else {
                "[ ]".to_string()
            };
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
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{check}  "),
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
                Span::styled(" ", Style::default().bg(bg)),
                Span::styled(
                    format!("{:<25}", clip_chars(&display_val, 24)),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else if !*enabled {
                            theme.muted
                        } else if display_val.contains("{{") {
                            theme.variable
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
                Span::styled(tag, Style::default().fg(origin_color).bg(bg)),
            ]))
        })
        .collect();
    items.push(ListItem::new(Line::from(Span::styled(
        "  +  Add header (a)",
        Style::default().fg(theme.muted).bg(theme.canvas),
    ))));

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        split[1],
    );
}

fn render_preview_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let Some(preview) = app.resolved_preview_for_selected() else {
        frame.render_widget(
            Paragraph::new("Select a request to preview its resolved parameters.")
                .style(Style::default().fg(theme.muted).bg(theme.canvas)),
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

    if let Some(banner) = &preview.load_banner {
        lines.push(Line::from(vec![
            Span::styled(
                " LOAD ",
                Style::default()
                    .fg(theme.on_accent_fg())
                    .bg(theme.streaming)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {}", sanitize_terminal_inline(banner)),
                Style::default().fg(theme.streaming),
            ),
        ]));
        lines.push(Line::from(Span::styled(
            " Sample iteration #1 shown ({{data.*}} = first data row, {{$vu}}/{{$iteration}} vary per iteration)",
            Style::default().fg(theme.muted),
        )));
    }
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

    if preview.protocol == crate::protocol::Protocol::Grpc {
        lines.push(Line::from(""));
        if let Some(schema) = &preview.grpc_schema
            && schema.has_local_schema()
        {
            for p in &schema.proto_files {
                lines.push(Line::from(Span::styled(
                    format!(
                        " Schema (.proto): {}",
                        sanitize_terminal_inline(&p.display().to_string())
                    ),
                    Style::default().fg(theme.accent),
                )));
            }
            for p in &schema.import_paths {
                lines.push(Line::from(Span::styled(
                    format!(
                        " Import dir:      {}",
                        sanitize_terminal_inline(&p.display().to_string())
                    ),
                    Style::default().fg(theme.muted),
                )));
            }
            for p in &schema.protoset_files {
                lines.push(Line::from(Span::styled(
                    format!(
                        " Schema (pb):     {}",
                        sanitize_terminal_inline(&p.display().to_string())
                    ),
                    Style::default().fg(theme.accent),
                )));
            }
        } else {
            lines.push(Line::from(Span::styled(
                " Schema: Server reflection",
                Style::default().fg(theme.muted),
            )));
        }
    }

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
        let ct = if preview.protocol == crate::protocol::Protocol::Grpc {
            Some("application/json")
        } else {
            preview
                .headers
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .map(|(_, v)| v.as_str())
        };
        let syntax = detect_body_syntax(ct, &preview.body_preview);
        for mut hl in highlight_body_lines(&preview.body_preview, syntax, theme) {
            hl.spans.insert(0, Span::raw(" "));
            lines.push(hl);
        }
    }

    let para = Paragraph::new(lines)
        .style(Style::default().bg(theme.canvas))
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

    // 1. Structured Multipart Form-Data view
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
                            .bg(theme.surface)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "Enter/f: pick upload file · a: add file · i/Ctrl-e: raw body editor",
                        Style::default().fg(theme.muted).bg(theme.surface),
                    ),
                ]))
                .style(Style::default().bg(theme.surface)),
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
                        theme.canvas
                    };
                    let marker = if is_sel { "▎ " } else { "  " };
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
            frame.render_widget(
                List::new(items).style(Style::default().bg(theme.canvas)),
                split[1],
            );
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
                        format!("{:>4} │ ", idx + 1),
                        Style::default().fg(theme.muted),
                    ),
                );
                lines.push(hl);
            }
        }
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::default().bg(theme.canvas))
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    // 3. Empty body prompt
    if eff_block.body.trim().is_empty() {
        let mut lines = vec![
            Line::from(Span::styled(
                "  Empty request body.",
                Style::default().fg(theme.muted),
            )),
            Line::from(Span::styled(
                "  Press Enter / i / Ctrl-e to open the in-TUI Body Editor, or `f` to attach a file.",
                Style::default().fg(theme.muted),
            )),
        ];
        if let Some(preset) = crate::tui::request_presets::body_preset(eff_block) {
            lines.push(Line::from(Span::styled(
                format!("  B Fill body from preset ({})", preset.label),
                Style::default().fg(theme.accent),
            )));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::default().bg(theme.canvas))
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    // 4. Syntax-highlighted inline text body
    let ct = if eff_block.protocol == crate::protocol::Protocol::Grpc {
        Some("application/json")
    } else {
        eff_block.header("content-type")
    };
    let syntax = detect_body_syntax(ct, &eff_block.body);
    let mut lines: Vec<Line<'_>> = vec![Line::from(vec![
        Span::styled(
            format!(" [{}] ", syntax.label()),
            Style::default()
                .fg(theme.accent)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " Enter/i/Ctrl-e: in-TUI editor · f: attach file · u: reset · Ctrl+S: save ",
            Style::default().fg(theme.muted).bg(theme.surface),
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
                format!("{:>4} │ ", idx + 1),
                Style::default().fg(theme.muted),
            ),
        );
        lines.push(hl);
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.canvas))
            .wrap(Wrap { trim: false }),
        area,
    );
}

fn render_variables_tab(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let focused = app.focused_panel == Panel::Request;
    let vars = app.inspected_env.non_os_variables();

    let split = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(area);

    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            format!("  {:<20} {:<28} {}", "VARIABLE", "VALUE", "SOURCE"),
            Style::default()
                .fg(theme.muted)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        )]))
        .style(Style::default().bg(theme.surface)),
        split[0],
    );

    let selected = if vars.is_empty() {
        0
    } else {
        app.req_row_selected.min(vars.len().saturating_sub(1))
    };
    let mut items: Vec<ListItem<'_>> = vars
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let is_sel = focused && i == selected;
            let bg = if is_sel {
                theme.selection_background
            } else {
                theme.canvas
            };
            let val = sanitize_terminal_inline(&v.display_value(app.req_reveal_secrets));
            ListItem::new(Line::from(vec![
                Span::styled(
                    if is_sel { "▎ " } else { "  " },
                    Style::default().fg(theme.accent).bg(bg),
                ),
                Span::styled(
                    format!("{:<20} ", sanitize_terminal_inline(&v.name)),
                    Style::default().fg(theme.variable).bg(bg),
                ),
                Span::styled(
                    format!("{:<28} ", clip_chars(&val, 26)),
                    Style::default()
                        .fg(if is_sel {
                            theme.selection_foreground
                        } else if v.sensitive && !app.req_reveal_secrets {
                            theme.warning
                        } else {
                            theme.foreground
                        })
                        .bg(bg),
                ),
                Span::styled(
                    format!("[{}]", v.source.short_label()),
                    Style::default().fg(theme.muted).bg(bg),
                ),
            ]))
            .style(Style::default().bg(bg))
        })
        .collect();

    items.push(
        ListItem::new(Line::from(Span::styled(
            "  + Add variable (press `a`)",
            Style::default().fg(theme.muted).bg(theme.canvas),
        )))
        .style(Style::default().bg(theme.canvas)),
    );
    items.push(ListItem::new(Line::from("")).style(Style::default().bg(theme.canvas)));
    items.push(
        ListItem::new(Line::from(Span::styled(
            "  Enter edit value · a add · v reveal/mask · u reset · E manage environments",
            Style::default().fg(theme.muted).bg(theme.canvas),
        )))
        .style(Style::default().bg(theme.canvas)),
    );

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        split[1],
    );
}

fn render_source_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &TuiApp,
    doc: &crate::app::workspace::WorkspaceDocument,
    req: &crate::app::workspace::WorkspaceRequest,
) {
    let theme = &app.theme;
    let draft_owned: String;
    let (snippet, first_line): (Vec<&str>, usize) = if doc.rel_path == "[Scratchpad]"
        && let Some(eff) = app.effective_selected_block()
    {
        let heading = eff
            .name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(&req.label);
        let headers: Vec<(String, String)> = eff
            .headers
            .iter()
            .map(|h| (h.name.clone(), h.value.clone()))
            .collect();
        let assertions: Vec<String> = eff
            .metadata
            .get("assert")
            .map(|list| list.iter().map(|e| e.value.clone()).collect())
            .unwrap_or_default();
        draft_owned = crate::app::source_edit::format_new_http_block(
            heading,
            &eff.method,
            &eff.url,
            &headers,
            &eff.body,
            &assertions,
        );
        (draft_owned.lines().collect(), 1)
    } else {
        let start = req.block.start_line.saturating_sub(1);
        let end = req.block.end_line;
        let raw_lines: Vec<&str> = doc.raw_content.lines().collect();
        let slice = raw_lines
            .get(start..end.min(raw_lines.len()))
            .unwrap_or(&[])
            .to_vec();
        (slice, start + 1)
    };

    let all_lines = highlight_http_source_lines(&snippet, first_line, theme);
    let lines: Vec<Line<'_>> = all_lines.into_iter().skip(app.req_source_scroll).collect();

    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.canvas)),
        area,
    );
}
