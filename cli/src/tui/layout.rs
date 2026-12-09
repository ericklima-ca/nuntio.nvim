use ratatui::layout::{Constraint, Direction, Layout, Rect};

use crate::app::config::LayoutPreference;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    Wide,
    Medium,
    Narrow,
}

#[derive(Debug, Clone, Copy)]
pub struct WorkspaceLayout {
    pub mode: LayoutMode,
    pub header: Rect,
    pub narrow_tabs: Option<Rect>,
    pub sidebar: Option<Rect>,
    pub request: Option<Rect>,
    pub response: Option<Rect>,
    pub status_bar: Rect,
}

pub const WIDE_MIN_WIDTH: u16 = 110;
pub const MEDIUM_MIN_WIDTH: u16 = 74;

pub fn resolve_layout_mode(width: u16, pref: LayoutPreference) -> LayoutMode {
    match pref {
        LayoutPreference::Wide if width >= MEDIUM_MIN_WIDTH => LayoutMode::Wide,
        LayoutPreference::Medium if width >= MEDIUM_MIN_WIDTH => LayoutMode::Medium,
        LayoutPreference::Narrow => LayoutMode::Narrow,
        _ => {
            if width >= WIDE_MIN_WIDTH {
                LayoutMode::Wide
            } else if width >= MEDIUM_MIN_WIDTH {
                LayoutMode::Medium
            } else {
                LayoutMode::Narrow
            }
        }
    }
}

/// Compute responsive rectangles for the main workspace without clipping or zero-width panels.
pub fn compute_workspace_layout(
    area: Rect,
    pref: LayoutPreference,
    sidebar_width: u16,
    request_ratio_percent: u16,
) -> WorkspaceLayout {
    let mode = resolve_layout_mode(area.width, pref);

    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(area);

    let header = outer[0];
    let body = outer[1];
    let status_bar = outer[2];

    match mode {
        LayoutMode::Narrow => {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(3)])
                .split(body);
            WorkspaceLayout {
                mode,
                header,
                narrow_tabs: Some(chunks[0]),
                sidebar: Some(chunks[1]),
                request: Some(chunks[1]),
                response: Some(chunks[1]),
                status_bar,
            }
        }
        LayoutMode::Medium | LayoutMode::Wide => {
            let max_sidebar = (body.width / 2).max(20);
            let min_sidebar = if mode == LayoutMode::Wide { 24 } else { 20 };
            let target_sidebar = if mode == LayoutMode::Wide {
                sidebar_width.clamp(min_sidebar, max_sidebar)
            } else {
                sidebar_width.min(24).clamp(min_sidebar, max_sidebar)
            };

            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(target_sidebar), Constraint::Min(30)])
                .split(body);

            let req_pct = request_ratio_percent.clamp(25, 70);
            let right_rows = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Percentage(req_pct),
                    Constraint::Percentage(100 - req_pct),
                ])
                .split(cols[1]);

            WorkspaceLayout {
                mode,
                header,
                narrow_tabs: None,
                sidebar: Some(cols[0]),
                request: Some(right_rows[0]),
                response: Some(right_rows[1]),
                status_bar,
            }
        }
    }
}

pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let popup_v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(popup_v[1])[1]
}

pub fn fixed_modal_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width
        .min(area.width.saturating_sub(2))
        .max(20.min(area.width));
    let h = height
        .min(area.height.saturating_sub(2))
        .max(6.min(area.height));
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_wide_medium_and_narrow_layouts_cleanly() {
        let wide =
            compute_workspace_layout(Rect::new(0, 0, 140, 40), LayoutPreference::Adaptive, 30, 44);
        assert_eq!(wide.mode, LayoutMode::Wide);
        assert!(wide.narrow_tabs.is_none());
        assert_eq!(wide.sidebar.unwrap().width, 30);
        assert!(wide.request.unwrap().width >= 100);

        let med =
            compute_workspace_layout(Rect::new(0, 0, 88, 28), LayoutPreference::Adaptive, 34, 44);
        assert_eq!(med.mode, LayoutMode::Medium);
        assert!(med.sidebar.unwrap().width <= 24);

        let narrow =
            compute_workspace_layout(Rect::new(0, 0, 60, 20), LayoutPreference::Adaptive, 30, 44);
        assert_eq!(narrow.mode, LayoutMode::Narrow);
        assert!(narrow.narrow_tabs.is_some());
        assert_eq!(narrow.request.unwrap().width, 60);
    }
}
