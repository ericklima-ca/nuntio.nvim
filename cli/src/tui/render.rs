use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Tabs};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::app::workspaces::WorkspaceKind;
use crate::transport::TransportMode;
use crate::tui::action::{InputMode, NavDestination, Panel, RequestTab, ResponseTab, Screen};
use crate::tui::app::TuiApp;
use crate::tui::components::{
    clip_chars, fill_surface, mode_badge, render_h_divider, render_v_divider, short_method_label,
};
use crate::tui::composer::RequestLifecycleState;
use crate::tui::glyphs::Glyph;
use crate::tui::jump::render_jump_overlay;
use crate::tui::layout::{LayoutMode, LayoutOrientation};
use crate::tui::theme::Icons;
use crate::tui::views::overlays::render_overlay;
use crate::tui::views::projects::render_project_selector;
use crate::tui::views::response::render_response_inspector;
use crate::tui::views::screens::{
    render_environments_screen, render_history_screen, render_settings_screen,
};
use crate::tui::views::workspace::{render_request_inspector, render_workspace_sidebar};

/// Pure read-only rendering entry point over `&TuiApp`.
/// Never initiates network requests, SQLite writes, or filesystem I/O.
pub fn render_app(frame: &mut Frame<'_>, app: &TuiApp) {
    let area = frame.area();
    if area.width < 12 || area.height < 6 {
        let tiny = Paragraph::new("Terminal too small for Nuntio TUI");
        frame.render_widget(tiny, area);
        return;
    }

    fill_surface(frame, area, app.theme.canvas);
    let layout = app.compute_layout_for(area);

    render_header(frame, layout.header, app);

    let full_body = Rect::new(
        area.x,
        layout.header.y + layout.header.height,
        area.width,
        area.height.saturating_sub(2),
    );

    // Render collapsible primary navigation rail on wide/medium non-zoomed views
    let content_body = if app.zoomed_panel.is_none()
        && let Some(rail_rect) = layout.nav_rail
    {
        render_nav_rail(frame, rail_rect, app);
        Rect::new(
            rail_rect.x + rail_rect.width,
            full_body.y,
            full_body.width.saturating_sub(rail_rect.width),
            full_body.height,
        )
    } else {
        full_body
    };

    match app.screen {
        Screen::ProjectSelector => render_project_selector(frame, content_body, app),
        Screen::Environments => render_environments_screen(frame, content_body, app),
        Screen::History => render_history_screen(frame, content_body, app),
        Screen::Settings => render_settings_screen(frame, content_body, app),
        Screen::Workspace => {
            if let Some(zoomed) = app.zoomed_panel {
                match zoomed {
                    Panel::Workspace => render_workspace_sidebar(frame, full_body, app),
                    Panel::Request => render_request_inspector(frame, full_body, app),
                    Panel::Response => render_response_inspector(frame, full_body, app),
                }
            } else if layout.mode == LayoutMode::Narrow {
                if let Some(tab_rect) = layout.narrow_tabs {
                    render_narrow_panel_tabs(frame, tab_rect, app);
                }
                match app.focused_panel {
                    Panel::Workspace => {
                        if let Some(r) = layout.sidebar {
                            render_workspace_sidebar(frame, r, app);
                        }
                    }
                    Panel::Request => {
                        if let Some(r) = layout.request {
                            render_request_inspector(frame, r, app);
                        }
                    }
                    Panel::Response => {
                        if let Some(r) = layout.response {
                            render_response_inspector(frame, r, app);
                        }
                    }
                }
            } else {
                if let Some(r) = layout.sidebar {
                    render_workspace_sidebar(frame, r, app);
                }
                if let Some(div) = layout.sidebar_divider {
                    render_v_divider(frame, div, app.theme.border, app.theme.canvas);
                }
                if let Some(tabs_r) = layout.request_tabs {
                    render_open_request_tabs(frame, tabs_r, app);
                }
                if let Some(r) = layout.request {
                    render_request_inspector(frame, r, app);
                }
                if let Some(div) = layout.split_divider {
                    match layout.orientation {
                        LayoutOrientation::Stacked => {
                            render_h_divider(frame, div, app.theme.border, app.theme.canvas);
                        }
                        LayoutOrientation::SideBySide => {
                            render_v_divider(frame, div, app.theme.border, app.theme.canvas);
                        }
                    }
                }
                if let Some(r) = layout.response {
                    render_response_inspector(frame, r, app);
                }
            }
        }
    }

    render_status_bar(frame, layout.status_bar, app);

    if let Some(jump) = &app.jump_state {
        render_jump_overlay(frame, area, jump, &app.theme);
    }

    if let Some(overlay) = &app.overlay {
        render_overlay(frame, area, app, overlay);
    }
}

fn render_header(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    fill_surface(frame, area, theme.sidebar);

    let ws_label = match &app.active_project {
        Some(p) if p.kind == WorkspaceKind::Personal => {
            format!("{} workspace", sanitize_terminal_inline(&p.name))
        }
        Some(p) => sanitize_terminal_inline(&p.name),
        None => "Workspaces".to_string(),
    };

    let protected = app
        .effective_config
        .is_environment_protected(&app.active_env);

    let transport_label = match app.effective_config.transport.value {
        TransportMode::Native => "Native",
        TransportMode::Curl => "Curl",
    };

    let active_count = app.active_execution_count();

    let mut left_spans = vec![Span::styled(" ", Style::default().bg(theme.sidebar))];
    if let Some(brand) = Glyph::Brand.prefix_span(app.icon_mode, theme, theme.sidebar) {
        left_spans.push(brand);
    }
    let dropdown_suffix = if icons.dropdown.is_empty() {
        String::new()
    } else {
        format!(" {}", icons.dropdown)
    };
    left_spans.extend([
        Span::styled(
            "NUNTIO",
            Style::default()
                .fg(theme.accent)
                .bg(theme.sidebar)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ", Style::default().bg(theme.sidebar)),
        Span::styled(
            " beta ",
            Style::default()
                .fg(theme.warning)
                .bg(theme.surface)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("   {ws_label}{dropdown_suffix} "),
            Style::default()
                .fg(theme.foreground)
                .bg(theme.sidebar)
                .add_modifier(Modifier::BOLD),
        ),
    ]);

    if app.workspace_loading {
        left_spans.push(Span::styled(
            " [INDEXING…] ",
            Style::default()
                .fg(theme.accent)
                .bg(theme.sidebar)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if active_count > 0 {
        left_spans.push(Span::styled(
            format!(" ~ {active_count} active (A) "),
            Style::default()
                .fg(theme.streaming)
                .bg(theme.sidebar)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if app.history.is_none() {
        left_spans.push(Span::styled(
            " [MEMORY-ONLY] ",
            Style::default().fg(theme.warning).bg(theme.sidebar),
        ));
    }

    let mut right_spans: Vec<Span<'static>> = Vec::new();
    if app.active_project.is_some() {
        let env_upper = app.active_env.to_ascii_uppercase();
        if protected {
            let lock = Glyph::Protected.str(app.icon_mode);
            let lock_prefix = if lock.is_empty() {
                String::new()
            } else {
                format!("{lock} ")
            };
            right_spans.push(Span::styled(
                format!(" {lock_prefix}{env_upper} · PROTECTED{dropdown_suffix} "),
                Style::default()
                    .fg(theme.on_accent_fg())
                    .bg(theme.danger)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            right_spans.push(Span::styled(
                format!(" {env_upper}{dropdown_suffix} "),
                Style::default()
                    .fg(theme.success)
                    .bg(theme.surface)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        right_spans.push(Span::styled(
            format!("  {transport_label} "),
            Style::default().fg(theme.muted).bg(theme.sidebar),
        ));
    } else {
        right_spans.push(Span::styled(
            " Local-first API Workbench ",
            Style::default().fg(theme.muted).bg(theme.sidebar),
        ));
    }

    let right_w: u16 = right_spans
        .iter()
        .map(|s| s.content.chars().count() as u16)
        .sum();
    let show_search_cue = area.width >= 110 && right_w + 64 < area.width;

    let cols = if show_search_cue {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(38),
                Constraint::Length(24),
                Constraint::Length(right_w.min(area.width / 2)),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Min(10),
                Constraint::Length(0),
                Constraint::Length(right_w.min(area.width)),
            ])
            .split(area)
    };

    frame.render_widget(
        Paragraph::new(Line::from(left_spans)).style(Style::default().bg(theme.sidebar)),
        cols[0],
    );

    if show_search_cue && cols[1].width > 0 {
        let search_prefix = if icons.search.is_empty() {
            String::new()
        } else {
            format!("{} ", icons.search)
        };
        let cue = Paragraph::new(Line::from(vec![Span::styled(
            format!(" {search_prefix}Commands (:) "),
            Style::default().fg(theme.muted).bg(theme.surface),
        )]))
        .style(Style::default().bg(theme.sidebar));
        frame.render_widget(cue, cols[1]);
    }

    frame.render_widget(
        Paragraph::new(Line::from(right_spans)).style(Style::default().bg(theme.sidebar)),
        cols[2],
    );
}

fn render_nav_rail(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    fill_surface(frame, area, theme.sidebar);

    let active_dest = if matches!(
        app.overlay,
        Some(crate::tui::action::Overlay::CookieJar { .. })
    ) {
        NavDestination::Sessions
    } else if matches!(
        app.overlay,
        Some(
            crate::tui::action::Overlay::OpenApiExplorer { .. }
                | crate::tui::action::Overlay::OpenApiImport { .. }
        )
    ) {
        NavDestination::Catalog
    } else {
        match app.screen {
            Screen::Workspace | Screen::ProjectSelector => NavDestination::Workspaces,
            Screen::Environments => NavDestination::Environments,
            Screen::History => NavDestination::History,
            Screen::Settings => NavDestination::Settings,
        }
    };

    let rail_content_w = area.width.saturating_sub(1);
    let items = [
        (NavDestination::Workspaces, icons.nav_workspace),
        (NavDestination::Environments, icons.nav_environments),
        (NavDestination::History, icons.nav_history),
        (NavDestination::Catalog, icons.nav_catalog),
        (NavDestination::Sessions, icons.nav_sessions),
        (NavDestination::Settings, icons.nav_settings),
    ];

    for (i, (dest, glyph)) in items.iter().enumerate() {
        let y = area.y + 1 + (i as u16) * 2;
        if y >= area.y + area.height {
            break;
        }
        let is_active = *dest == active_dest;
        let bg = if is_active {
            theme.selection_background
        } else {
            theme.sidebar
        };
        let fg = if is_active { theme.accent } else { theme.muted };
        let prefix = if is_active { "▎" } else { " " };
        let line = Line::from(vec![
            Span::styled(prefix, Style::default().fg(theme.accent).bg(bg)),
            Span::styled(
                format!("{glyph} "),
                Style::default().fg(fg).bg(bg).add_modifier(if is_active {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(bg)),
            Rect::new(area.x, y, rail_content_w, 1),
        );
    }

    // Subtle right rail separator
    if area.width >= 2 {
        render_v_divider(
            frame,
            Rect::new(area.x + area.width - 1, area.y, 1, area.height),
            theme.border,
            theme.sidebar,
        );
    }
}

fn render_open_request_tabs(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    fill_surface(frame, area, theme.sidebar);

    let mut spans: Vec<Span<'static>> = Vec::new();
    for (idx, tab) in app.tab_bar.tabs.iter().enumerate() {
        let is_active = idx == app.tab_bar.active_index;
        let (method, raw_label) = app.tab_display_meta(&tab.request_id);
        let state = app.request_lifecycle_state_for(&tab.request_id);
        let modified = matches!(
            state,
            RequestLifecycleState::Modified | RequestLifecycleState::Conflict
        );
        let label = clip_chars(&sanitize_terminal_inline(&raw_label), 18);
        let bg = if is_active {
            theme.canvas
        } else {
            theme.sidebar
        };
        let label_fg = if is_active {
            theme.foreground
        } else {
            theme.muted
        };

        spans.push(Span::styled(
            format!(" {} ", short_method_label(&method).trim()),
            Style::default()
                .fg(theme.method_color(&method))
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            label,
            Style::default()
                .fg(label_fg)
                .bg(bg)
                .add_modifier(if is_active {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ));
        if modified {
            spans.push(Span::styled(
                format!(" {}", icons.modified),
                Style::default().fg(theme.warning).bg(bg),
            ));
        }
        spans.push(Span::styled(
            format!(" {} ", icons.close),
            Style::default().fg(theme.muted).bg(bg),
        ));
        spans.push(Span::styled(
            "│",
            Style::default().fg(theme.border).bg(theme.sidebar),
        ));
    }

    spans.push(Span::styled(
        " + ",
        Style::default()
            .fg(theme.accent)
            .bg(theme.sidebar)
            .add_modifier(Modifier::BOLD),
    ));

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.sidebar)),
        area,
    );
}

fn render_narrow_panel_tabs(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    fill_surface(frame, area, theme.sidebar);
    let titles = vec![
        Line::from("1:Workspace"),
        Line::from("2:Request"),
        Line::from("3:Response"),
    ];
    let idx = match app.focused_panel {
        Panel::Workspace => 0,
        Panel::Request => 1,
        Panel::Response => 2,
    };
    let tabs = Tabs::new(titles)
        .select(idx)
        .style(Style::default().fg(theme.muted).bg(theme.sidebar))
        .highlight_style(
            Style::default()
                .fg(theme.accent)
                .bg(theme.sidebar)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )
        .divider("  ");
    frame.render_widget(tabs, area);
}

fn render_status_bar(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let icons = Icons::for_mode(app.icon_mode);
    fill_surface(frame, area, theme.sidebar);

    let mode = app.input_mode();
    let mode_bg = match mode {
        InputMode::Normal => theme.accent,
        InputMode::Insert => theme.warning,
        InputMode::Jump => theme.warning,
    };

    let hints = match mode {
        InputMode::Jump => "Type a hint to jump  Esc cancel",
        InputMode::Insert if app.url_editor.is_some() => {
            "Type URL or paste cURL  {{var}} complete  Enter apply  Esc cancel"
        }
        InputMode::Insert => "Type to edit  Enter confirm  Esc cancel",
        InputMode::Normal => match app.screen {
            Screen::ProjectSelector => {
                "j/k Move  Enter Open  Ctrl+N New request  a Register  . Current folder  ? Help"
            }
            Screen::Environments => "Tab Pane  Enter Edit/Switch  a Add  v Reveal  Esc Back",
            Screen::History => "Enter Inspect  / Search  a Scope  n/N Page  Esc Back",
            Screen::Settings => "j/k Scroll  T Theme  t Transport  Esc Back",
            Screen::Workspace => match app.focused_panel {
                Panel::Workspace => {
                    "Ctrl+P Search  Ctrl+O Jump  Ctrl+N New  r Run  Ctrl+B Sidebar  ? Help"
                }
                Panel::Request if app.effective_request_tab() == RequestTab::Load => {
                    "h/l Tab  Enter Edit  u Reset  r/L Run load  Ctrl+O Jump  ? Help"
                }
                Panel::Request => "Ctrl+L URL  m Method  Ctrl+S Save  r Send  Ctrl+O Jump  ? Help",
                Panel::Response if app.is_showing_load_response() => {
                    "h/l Tab  r Rerun  c Cancel  y Copy  x Export  ? Help"
                }
                Panel::Response => match app.response_tab {
                    ResponseTab::Events => "c Cancel  F Follow  Space Pause  / Filter  ? Help",
                    ResponseTab::History => "Enter Inspect  D Diff  r Run  ? Help",
                    ResponseTab::Body => "P Pretty/Raw  t Tree  b Table  f jq  / Search  y Copy",
                    _ => "h/l Tab  v Reveal  y Copy  r Run  ? Help",
                },
            },
        },
    };

    let dot_prefix = if icons.ready_dot.is_empty() {
        String::new()
    } else {
        format!("{} ", icons.ready_dot)
    };
    let (right_text, right_color) = if let Some(prompt) = &app.quit_prompt {
        (format!(" {} ", prompt.text), theme.warning)
    } else if let Some((msg, is_err)) = &app.status_message
        && !msg.is_empty()
    {
        (
            format!(" {msg} "),
            if *is_err { theme.danger } else { theme.accent },
        )
    } else if app.active_execution_count() > 0 {
        (
            format!(" {dot_prefix}Running ({}) ", app.active_execution_count()),
            theme.streaming,
        )
    } else if matches!(
        app.current_request_lifecycle_state(),
        RequestLifecycleState::Modified | RequestLifecycleState::Conflict
    ) && app.screen == Screen::Workspace
    {
        (format!(" {} Modified ", icons.modified), theme.warning)
    } else {
        (format!(" {dot_prefix}Ready "), theme.success)
    };

    let is_active_err = matches!(&app.status_message, Some((m, true)) if !m.is_empty());
    let max_right = if is_active_err || app.quit_prompt.is_some() {
        area.width.saturating_sub(12)
    } else {
        area.width / 2
    };
    let right_w = (right_text.chars().count() as u16).min(max_right);
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(right_w)])
        .split(area);

    let left_line = Line::from(vec![
        mode_badge(mode.label(), mode_bg, theme),
        Span::styled(
            format!("  {hints}"),
            Style::default().fg(theme.muted).bg(theme.sidebar),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(left_line).style(Style::default().bg(theme.sidebar)),
        cols[0],
    );

    if cols[1].width > 0 {
        frame.render_widget(
            Paragraph::new(Span::styled(
                right_text,
                Style::default().fg(right_color).bg(theme.sidebar),
            ))
            .style(Style::default().bg(theme.sidebar)),
            cols[1],
        );
    }
}
