use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Tabs};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::transport::TransportMode;
use crate::tui::action::{Panel, RequestTab, ResponseTab, Screen};
use crate::tui::app::TuiApp;
use crate::tui::layout::LayoutMode;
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

    let layout = app.compute_layout_for(area);

    render_header(frame, layout.header, app);

    let main_body = Rect::new(
        area.x,
        layout.header.y + layout.header.height,
        area.width,
        area.height.saturating_sub(2),
    );

    match app.screen {
        Screen::ProjectSelector => render_project_selector(frame, main_body, app),
        Screen::Environments => render_environments_screen(frame, main_body, app),
        Screen::History => render_history_screen(frame, main_body, app),
        Screen::Settings => render_settings_screen(frame, main_body, app),
        Screen::Workspace => {
            if let Some(zoomed) = app.zoomed_panel {
                match zoomed {
                    Panel::Workspace => render_workspace_sidebar(frame, main_body, app),
                    Panel::Request => render_request_inspector(frame, main_body, app),
                    Panel::Response => render_response_inspector(frame, main_body, app),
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
                if let Some(r) = layout.request {
                    render_request_inspector(frame, r, app);
                }
                if let Some(r) = layout.response {
                    render_response_inspector(frame, r, app);
                }
            }
        }
    }

    render_status_bar(frame, layout.status_bar, app);

    if let Some(overlay) = &app.overlay {
        render_overlay(frame, area, app, overlay);
    }
}

fn render_header(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let project_label = app
        .active_project
        .as_ref()
        .map(|p| sanitize_terminal_inline(&p.name))
        .unwrap_or_else(|| "Select Project".to_string());

    let protected = app
        .effective_config
        .is_environment_protected(&app.active_env);
    let env_style = if protected {
        Style::default()
            .fg(theme.warning)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    };

    let transport_label = match app.effective_config.transport.value {
        TransportMode::Native => "Native",
        TransportMode::Curl => "Curl",
    };

    let active_count = app.active_execution_count();
    let mut left_spans = vec![
        Span::styled(
            " NUNTIO ",
            Style::default()
                .fg(theme.selection_foreground)
                .bg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " BETA ",
            Style::default()
                .fg(theme.warning)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {project_label}  "),
            Style::default()
                .fg(theme.foreground)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    if app.active_project.is_some() {
        let env_text = if protected {
            format!("[{} · PROTECTED]", app.active_env.to_ascii_uppercase())
        } else {
            format!("[{}]", app.active_env.to_ascii_uppercase())
        };
        left_spans.push(Span::styled(env_text, env_style));
        left_spans.push(Span::styled(
            format!("  {transport_label}"),
            Style::default().fg(theme.muted),
        ));
    }

    if app.workspace_loading {
        left_spans.push(Span::styled(
            "  [INDEXING…]",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if active_count > 0 {
        left_spans.push(Span::styled(
            format!("  ~ {active_count} active (A)"),
            Style::default()
                .fg(theme.streaming)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if app.history.is_none() {
        left_spans.push(Span::styled(
            "  [MEMORY-ONLY]",
            Style::default().fg(theme.warning),
        ));
    }

    let line = Line::from(left_spans);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(theme.surface)),
        area,
    );
}

fn render_narrow_panel_tabs(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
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
        .style(Style::default().fg(theme.muted))
        .highlight_style(
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )
        .divider(" | ");
    frame.render_widget(tabs, area);
}

fn render_status_bar(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;

    let hints = if app.active_input.is_some() {
        "Type to filter  Enter confirm  Esc clear"
    } else {
        match app.screen {
            Screen::ProjectSelector => {
                "Enter Open  . Open CWD  a Add  d Remove  * Star  / Search  ? Help  q Quit"
            }
            Screen::Environments => {
                "Tab Switch Pane  Enter Select/Edit  a Add Override  v Reveal  X Clear  Esc Back"
            }
            Screen::History => "Enter Inspect  / Search  a Scope  n/N Page  Esc Back",
            Screen::Settings => "j/k Scroll  T Cycle Theme  Esc Back",
            Screen::Workspace => match app.focused_panel {
                Panel::Workspace => {
                    "r Run  e Edit  / Find  Ctrl-P Fuzzy  * Fav  F Favs  R Refresh  E Env  H Hist  ? Help  q Quit"
                }
                Panel::Request if app.effective_request_tab() == RequestTab::Load => {
                    "h/l Tab  j/k Select  Enter Edit option  u Reset  U Reset all  r/L Run load test  ? Help"
                }
                Panel::Request => {
                    "h/l Tab  Space Toggle  Enter Edit  a Add  C cURL  Ctrl-E Body  u/U Reset  r Run  v Reveal  ? Help"
                }
                Panel::Response if app.is_showing_load_response() => {
                    "h/l Tab  j/k Scroll  r Run/Rerun  c Cancel  y Copy report  x Export JSON  ? Help"
                }
                Panel::Response => match app.response_tab {
                    ResponseTab::Events => {
                        "h/l Tab  c Cancel  F Follow  Space Pause Display  A Active  / Filter  y Copy  ? Help"
                    }
                    ResponseTab::History => {
                        "h/l Tab  Enter Inspect  D Diff  A Active  r Run  ? Help"
                    }
                    ResponseTab::Tests => "h/l Tab  j/k Select  r Re-run  A Active  ? Help",
                    ResponseTab::Body => {
                        "h/l Tab  P Raw/Pretty  t Tree  b Table  w Wrap  f jq  A Active  / Search  y Copy  x Export  ? Help"
                    }
                    _ => "h/l Tab  v Reveal  y Copy  A Active  r Run  c Cancel  ? Help",
                },
            },
        }
    };

    let split = if let Some((msg, _)) = &app.status_message
        && area.width > 50
        && !msg.is_empty()
    {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(100), Constraint::Length(0)])
            .split(area)
    };

    frame.render_widget(
        Paragraph::new(format!(" {hints}"))
            .style(Style::default().fg(theme.muted).bg(theme.surface)),
        split[0],
    );

    if split[1].width > 0
        && let Some((msg, is_err)) = &app.status_message
    {
        let color = if *is_err { theme.error } else { theme.accent };
        frame.render_widget(
            Paragraph::new(format!(" {msg}")).style(Style::default().fg(color).bg(theme.surface)),
            split[1],
        );
    }
}
