use std::path::Path;

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};

use crate::app::paths::display_compact_path;
use crate::app::projects::ProjectStatus;
use crate::app::sanitize::sanitize_terminal_inline;
use crate::app::workspaces::DEFAULT_PERSONAL_SLUG;
use crate::tui::action::InputPurpose;
use crate::tui::app::TuiApp;
use crate::tui::components::{clip_chars, fill_surface};
use crate::tui::glyphs::{Glyph, IconMode};
use crate::tui::switcher::{HubEntry, draft_count_label};
use crate::tui::theme::{Icons, Theme};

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
            "P",
            app.icon_mode,
            theme,
        );
        render_action_card(
            frame,
            bot_cols[1],
            Glyph::FolderOpen,
            "Open workspace",
            "Register (a) or open current folder (.)",
            "a / .",
            app.icon_mode,
            theme,
        );
    }

    // 3. Inline search bar
    let search_text = if searching {
        format!("{}_", sanitize_terminal_inline(&app.project_search))
    } else if app.project_search.is_empty() {
        "Press / to search, Enter to open, P for Personal, a to register, . for current folder"
            .to_string()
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

    let entries = app.hub_entries();
    let project_count = entries
        .iter()
        .filter(|e| matches!(e, HubEntry::Project { .. }))
        .count();

    let mut items: Vec<ListItem<'_>> = Vec::new();
    let mut selected_item = None;
    let mut current_heading = None;
    for (idx, entry) in entries.iter().enumerate() {
        let heading = match entry {
            HubEntry::Local(_) => "LOCAL WORKSPACES".to_string(),
            HubEntry::Opened(_) => "OPENED THIS SESSION".to_string(),
            HubEntry::Project { .. } => format!("REGISTERED PROJECTS ({project_count})"),
        };
        if current_heading.as_ref() != Some(&heading) {
            push_hub_heading(&mut items, &heading, theme);
            current_heading = Some(heading);
        }
        let selected = idx == app.project_selected;
        if selected {
            selected_item = Some(items.len());
        }
        items.push(hub_entry_item(app, entry, selected));
    }

    if project_count == 0 {
        push_hub_heading(&mut items, "REGISTERED PROJECTS (0)", theme);
        let hint = if app.project_search.trim().is_empty() {
            "  No registered projects yet — press `a` to register a folder."
        } else {
            "  No registered projects match."
        };
        items.push(ListItem::new(Line::from(Span::styled(
            hint,
            Style::default().fg(theme.muted),
        ))));
    }

    // The list scrolls just far enough to keep the highlighted entry visible
    let mut list_state = ListState::default().with_selected(selected_item);
    frame.render_stateful_widget(
        List::new(items).style(Style::default().bg(theme.canvas)),
        list_area,
        &mut list_state,
    );
}

fn push_hub_heading(items: &mut Vec<ListItem<'_>>, heading: &str, theme: &Theme) {
    if !items.is_empty() {
        items.push(ListItem::new(Line::from("")));
    }
    items.push(ListItem::new(Line::from(Span::styled(
        heading.to_string(),
        Style::default()
            .fg(theme.muted)
            .add_modifier(Modifier::BOLD),
    ))));
}

fn hub_entry_item(app: &TuiApp, entry: &HubEntry, selected: bool) -> ListItem<'static> {
    let theme = &app.theme;
    let bg = if selected {
        theme.selection_background
    } else {
        theme.canvas
    };
    let paint = |fg: Color| Style::default().fg(fg).bg(bg);
    let name_span = |name: &str, usable: bool| {
        let fg = if selected {
            theme.selection_foreground
        } else if usable {
            theme.foreground
        } else {
            theme.muted
        };
        Span::styled(
            sanitize_terminal_inline(name),
            paint(fg).add_modifier(Modifier::BOLD),
        )
    };

    let mut spans = vec![Span::styled(
        if selected { "▸ " } else { "  " },
        paint(theme.accent),
    )];
    let mut path = None;
    match entry {
        HubEntry::Local(info) => {
            spans.push(name_span(&info.name, true));
            spans.push(Span::styled("  Local workspace", paint(theme.accent)));
            if info.slug == DEFAULT_PERSONAL_SLUG {
                spans.push(Span::styled("  [P]", paint(theme.muted)));
            }
        }
        HubEntry::Opened(opened) => {
            spans.push(name_span(&opened.name, opened.path.exists()));
            spans.push(Span::styled("  Not registered", paint(theme.muted)));
            path = Some(display_compact_path(&opened.path));
        }
        HubEntry::Project { alias, entry } => {
            let status = entry.status();
            if entry.favorite {
                let icons = Icons::for_mode(app.icon_mode);
                spans.push(Span::styled(
                    format!("{} ", icons.star),
                    paint(theme.warning),
                ));
            }
            spans.push(name_span(&entry.name, status == ProjectStatus::Available));
            spans.push(Span::styled(
                format!("  ({})", sanitize_terminal_inline(alias)),
                paint(theme.muted),
            ));
            let env = entry
                .default_environment
                .as_deref()
                .unwrap_or(&app.ctx.global_config.general.default_environment)
                .to_ascii_uppercase();
            spans.push(Span::styled(format!("  [{env}]"), paint(theme.accent)));
            let problem = match status {
                ProjectStatus::Available => None,
                ProjectStatus::Missing => Some((" [MISSING PATH]", theme.error)),
                ProjectStatus::InvalidPath => Some((" [INVALID PATH]", theme.warning)),
            };
            if let Some((tag, color)) = problem {
                spans.push(Span::styled(tag, paint(color).add_modifier(Modifier::BOLD)));
            }
            path = Some(display_compact_path(Path::new(&entry.path)));
        }
    }

    let drafts = app.draft_count_for(entry.workspace_id());
    if drafts > 0 {
        spans.push(Span::styled(
            format!("  {}", draft_count_label(drafts)),
            paint(theme.warning),
        ));
    }
    if app.is_active_workspace(entry.workspace_id()) {
        spans.push(Span::styled("  current", paint(theme.success)));
    }

    let mut lines = vec![Line::from(spans)];
    if let Some(path) = path {
        lines.push(Line::from(Span::styled(
            format!("    {}", sanitize_terminal_inline(&path)),
            paint(theme.muted),
        )));
    }
    ListItem::new(lines).style(Style::default().bg(bg))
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
    theme: &Theme,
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
