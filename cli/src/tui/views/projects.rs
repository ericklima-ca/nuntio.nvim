use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph};

use crate::app::paths::display_compact_path;
use crate::app::projects::ProjectStatus;
use crate::app::sanitize::sanitize_terminal_inline;
use crate::tui::action::InputPurpose;
use crate::tui::app::TuiApp;
use crate::tui::components::{clip_chars, fill_surface};
use crate::tui::glyphs::{Glyph, IconMode};
use crate::tui::theme::Icons;

/// First-launch Welcome & Workspaces Hub: lets users start building immediately
/// without configuring a project, while preserving full registered-project management.
pub fn render_project_selector(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    fill_surface(frame, area, theme.canvas);

    // Center content comfortably on wide monitors
    let content_w = area.width.min(96);
    let pad_x = area.width.saturating_sub(content_w) / 2;
    let centered = Rect::new(area.x + pad_x, area.y, content_w, area.height);

    let searching = matches!(app.active_input, Some((InputPurpose::ProjectSearch, _)));
    let show_cards = centered.height >= 20 && !searching && app.project_search.is_empty();

    let sections = if show_cards {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(4), // Hero headline
                Constraint::Length(8), // 2x2 quick action cards
                Constraint::Length(2), // Search strip
                Constraint::Min(5),    // Workspaces & Projects list
            ])
            .split(centered)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2),
                Constraint::Length(0),
                Constraint::Length(2),
                Constraint::Min(5),
            ])
            .split(centered)
    };

    // 1. Hero header
    let hero_lines = if show_cards {
        vec![
            Line::from(""),
            Line::from(Span::styled(
                "  Start building.",
                Style::default()
                    .fg(theme.foreground)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                "  Explore, test, and debug APIs — no project required.",
                Style::default().fg(theme.muted),
            )),
        ]
    } else {
        vec![Line::from(vec![
            Span::styled(
                format!(" {} ", icons.brand),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "WORKSPACES & PROJECTS",
                Style::default()
                    .fg(theme.foreground)
                    .add_modifier(Modifier::BOLD),
            ),
        ])]
    };
    frame.render_widget(
        Paragraph::new(hero_lines).style(Style::default().bg(theme.canvas)),
        sections[0],
    );

    // 2. Quick-action cards (2x2 on wide terminals, 4 compact rows on narrow)
    if show_cards && sections[1].height >= 8 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(4), Constraint::Length(4)])
            .split(sections[1]);

        let top_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[0]);
        let bot_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(rows[1]);

        render_action_card(
            frame,
            top_cols[0],
            Glyph::NewRequest,
            "New request",
            "Start with any endpoint",
            "Ctrl+N",
            app.icon_mode,
            theme,
        );
        render_action_card(
            frame,
            top_cols[1],
            Glyph::ImportCurl,
            "Import cURL",
            "Paste an existing command",
            "c",
            app.icon_mode,
            theme,
        );
        render_action_card(
            frame,
            bot_cols[0],
            Glyph::Workspaces,
            "Personal workspace",
            "Nuntio-managed local .http files",
            "P / Enter",
            app.icon_mode,
            theme,
        );
        render_action_card(
            frame,
            bot_cols[1],
            Glyph::FolderOpen,
            "Open workspace",
            "Register project (a) or open CWD (.)",
            "a / .",
            app.icon_mode,
            theme,
        );
    }

    // 3. Inline search bar
    let search_text = if searching {
        format!("{}_", sanitize_terminal_inline(&app.project_search))
    } else if app.project_search.is_empty() {
        "Press / to search projects, P for Personal workspace, a to register, . for CWD".to_string()
    } else {
        sanitize_terminal_inline(&app.project_search)
    };
    let search_bar = Paragraph::new(Line::from(vec![
        Span::styled(
            format!(" {} ", icons.search),
            Style::default()
                .fg(theme.accent)
                .bg(theme.input_background)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            clip_chars(&search_text, sections[2].width.saturating_sub(5) as usize),
            Style::default()
                .fg(if searching || !app.project_search.is_empty() {
                    theme.foreground
                } else {
                    theme.muted
                })
                .bg(theme.input_background),
        ),
    ]))
    .style(Style::default().bg(theme.input_background));
    frame.render_widget(
        search_bar,
        Rect::new(
            sections[2].x + 1,
            sections[2].y,
            sections[2].width.saturating_sub(2),
            1,
        ),
    );

    // 4. Workspaces & Registered Projects list
    let list_area = Rect::new(
        sections[3].x + 1,
        sections[3].y,
        sections[3].width.saturating_sub(2),
        sections[3].height,
    );

    let personal_list = app.personal_workspaces();
    let projects = app.filtered_projects();

    let mut items: Vec<ListItem<'_>> = Vec::new();
    items.push(ListItem::new(Line::from(Span::styled(
        "RECENT & LOCAL WORKSPACES",
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::BOLD),
    ))));

    for ws in &personal_list {
        let is_default_focus = projects.is_empty() && ws.slug == "personal";
        let bg = if is_default_focus {
            theme.selection_background
        } else {
            theme.canvas
        };
        items.push(ListItem::new(Line::from(vec![
            Span::styled(
                if is_default_focus { "▸ " } else { "  " },
                Style::default().fg(theme.accent).bg(bg),
            ),
            Span::styled(
                sanitize_terminal_inline(&ws.name),
                Style::default()
                    .fg(if is_default_focus {
                        theme.selection_foreground
                    } else {
                        theme.foreground
                    })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "  Local workspace",
                Style::default().fg(theme.accent).bg(bg),
            ),
            Span::styled(
                if ws.slug == "personal" { "  [P]" } else { "" },
                Style::default().fg(theme.muted).bg(bg),
            ),
        ])));
    }

    items.push(ListItem::new(Line::from("")));
    items.push(ListItem::new(Line::from(Span::styled(
        format!("REGISTERED PROJECTS ({})", projects.len()),
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::BOLD),
    ))));

    if projects.is_empty() {
        items.push(ListItem::new(Line::from(Span::styled(
            "  No registered projects yet — press `a` to register a repo or `Enter` to open Personal.",
            Style::default().fg(theme.muted),
        ))));
    } else {
        for (idx, (alias, entry)) in projects.iter().enumerate() {
            let selected = idx == app.project_selected;
            let status = entry.status();
            let bg = if selected {
                theme.selection_background
            } else {
                theme.canvas
            };
            let marker = if selected { "▸ " } else { "  " };
            let fav = if entry.favorite {
                format!("{} ", icons.star)
            } else {
                String::new()
            };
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

            let name_fg = if selected {
                theme.selection_foreground
            } else if status != ProjectStatus::Available {
                theme.muted
            } else {
                theme.foreground
            };

            let compact = display_compact_path(Path::new(&entry.path));
            items.push(ListItem::new(vec![
                Line::from(vec![
                    Span::styled(marker, Style::default().fg(theme.accent).bg(bg)),
                    Span::styled(fav, Style::default().fg(theme.warning).bg(bg)),
                    Span::styled(
                        sanitize_terminal_inline(&entry.name),
                        Style::default()
                            .fg(name_fg)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("  ({})", sanitize_terminal_inline(alias)),
                        Style::default().fg(theme.muted).bg(bg),
                    ),
                    Span::styled(
                        format!("  [{env_badge}]"),
                        Style::default().fg(theme.accent).bg(bg),
                    ),
                    Span::styled(
                        status_tag,
                        Style::default()
                            .fg(status_color)
                            .bg(bg)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("    ", Style::default().bg(bg)),
                    Span::styled(
                        sanitize_terminal_inline(&compact),
                        Style::default().fg(theme.muted).bg(bg),
                    ),
                ]),
            ]));
        }
    }

    frame.render_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        list_area,
    );
}

#[allow(clippy::too_many_arguments)]
fn render_action_card(
    frame: &mut Frame<'_>,
    area: Rect,
    glyph: Glyph,
    title: &str,
    subtitle: &str,
    shortcut: &str,
    icon_mode: IconMode,
    theme: &crate::tui::theme::Theme,
) {
    if area.width < 12 || area.height < 3 {
        return;
    }
    let card = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.sidebar));
    let inner = block.inner(card);
    frame.render_widget(block, card);

    let mut title_spans = vec![Span::styled(" ", Style::default().bg(theme.sidebar))];
    if let Some(g) = glyph.prefix_span(icon_mode, theme, theme.sidebar) {
        title_spans.push(g);
    }
    title_spans.push(Span::styled(
        format!("{title} "),
        Style::default()
            .fg(theme.foreground)
            .bg(theme.sidebar)
            .add_modifier(Modifier::BOLD),
    ));
    title_spans.push(Span::styled(
        format!(" {shortcut}"),
        Style::default()
            .fg(theme.accent)
            .bg(theme.sidebar)
            .add_modifier(Modifier::BOLD),
    ));
    let lines = vec![
        Line::from(title_spans),
        Line::from(Span::styled(
            format!(" {subtitle}"),
            Style::default().fg(theme.muted).bg(theme.sidebar),
        )),
    ];
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.sidebar)),
        inner,
    );
}
