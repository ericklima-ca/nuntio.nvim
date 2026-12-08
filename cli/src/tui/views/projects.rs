use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph};

use crate::app::paths::display_compact_path;
use crate::app::projects::ProjectStatus;
use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::action::InputPurpose;
use crate::tui::app::TuiApp;
use crate::tui::views::panel_block;

pub fn render_project_selector(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(5)])
        .split(area);

    // Search bar
    let searching = matches!(app.active_input, Some((InputPurpose::ProjectSearch, _)));
    let search_text = if searching {
        format!("{}_", sanitize_terminal_inline(&app.project_search))
    } else if app.project_search.is_empty() {
        "Press / to search projects, . to open current directory, a to register".to_string()
    } else {
        sanitize_terminal_inline(&app.project_search)
    };
    let search_style = if searching || !app.project_search.is_empty() {
        Style::default().fg(theme.foreground)
    } else {
        Style::default().fg(theme.muted)
    };
    let search_widget = Paragraph::new(Line::from(vec![
        Span::styled(
            " Search: ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(search_text, search_style),
    ]))
    .block(panel_block("PROJECTS", searching, theme));
    frame.render_widget(search_widget, sections[0]);

    // Project list
    let projects = app.filtered_projects();
    if projects.is_empty() {
        let empty_lines = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No registered projects yet.",
                Style::default()
                    .fg(theme.foreground)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "  Press `a` to register a directory or .http file.",
                Style::default().fg(theme.muted),
            )),
            Line::from(Span::styled(
                "  Press `.` to open the current working directory without registering.",
                Style::default().fg(theme.muted),
            )),
        ];
        let p = Paragraph::new(empty_lines).block(panel_block("RECENT PROJECTS", true, theme));
        frame.render_widget(p, sections[1]);
        return;
    }

    let items: Vec<ListItem<'_>> = projects
        .iter()
        .enumerate()
        .map(|(idx, (alias, entry))| {
            let selected = idx == app.project_selected;
            let status = entry.status();
            let marker = if selected { "> " } else { "  " };
            let fav = if entry.favorite { "* " } else { "" };
            let env_badge = entry
                .default_environment
                .as_deref()
                .unwrap_or(&app.ctx.global_config.general.default_environment)
                .to_ascii_uppercase();

            let (status_tag, status_color) = match status {
                ProjectStatus::Available => ("", theme.success),
                ProjectStatus::Missing => (" [MISSING PATH]", theme.error),
                ProjectStatus::InvalidPath => (" [INVALID PATH]", theme.warning),
            };

            let name_style = if selected {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.selection_background)
                    .add_modifier(Modifier::BOLD)
            } else if status != ProjectStatus::Available {
                Style::default().fg(theme.muted)
            } else {
                Style::default()
                    .fg(theme.foreground)
                    .add_modifier(Modifier::BOLD)
            };

            let path_line_style = if selected {
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(theme.selection_background)
            } else {
                Style::default().fg(theme.muted)
            };

            let line1 = Line::from(vec![
                Span::styled(marker, name_style),
                Span::styled(fav, Style::default().fg(theme.warning)),
                Span::styled(sanitize_terminal_inline(&entry.name), name_style),
                Span::styled(
                    format!("  ({})", sanitize_terminal_inline(alias)),
                    Style::default().fg(theme.muted),
                ),
                Span::styled(
                    format!("  [{env_badge}]"),
                    Style::default().fg(theme.accent),
                ),
                Span::styled(
                    status_tag,
                    Style::default()
                        .fg(status_color)
                        .add_modifier(Modifier::BOLD),
                ),
            ]);
            let compact = display_compact_path(Path::new(&entry.path));
            let line2 = Line::from(vec![
                Span::styled("    ", path_line_style),
                Span::styled(sanitize_terminal_inline(&compact), path_line_style),
            ]);
            ListItem::new(vec![line1, line2])
        })
        .collect();

    let list = List::new(items).block(panel_block(
        format!("REGISTERED PROJECTS ({})", projects.len()),
        true,
        theme,
    ));
    frame.render_widget(list, sections[1]);
}
