use ratatui::layout::{Constraint, Direction, Layout, Rect};

use crate::app::config::LayoutPreference;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMode {
    Wide,
    Medium,
    Narrow,
}

/// User-selectable orientation for the Request and Response panels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayoutOrientation {
    /// Request stacked above Response (classic API workflow).
    #[default]
    Stacked,
    /// Request and Response side by side (ideal for wide terminals).
    SideBySide,
}

impl LayoutOrientation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stacked => "stacked",
            Self::SideBySide => "side-by-side",
        }
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stacked" | "vertical" => Some(Self::Stacked),
            "side-by-side" | "side_by_side" | "horizontal" => Some(Self::SideBySide),
            _ => None,
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Stacked => Self::SideBySide,
            Self::SideBySide => Self::Stacked,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WorkbenchLayoutOptions {
    pub pref: LayoutPreference,
    pub orientation: LayoutOrientation,
    pub sidebar_visible: bool,
    pub rail_visible: bool,
    pub sidebar_width: u16,
    pub request_ratio_percent: u16,
}

impl Default for WorkbenchLayoutOptions {
    fn default() -> Self {
        Self {
            pref: LayoutPreference::Adaptive,
            orientation: LayoutOrientation::Stacked,
            sidebar_visible: true,
            rail_visible: true,
            sidebar_width: 30,
            request_ratio_percent: 44,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct WorkspaceLayout {
    pub mode: LayoutMode,
    pub orientation: LayoutOrientation,
    pub header: Rect,
    pub nav_rail: Option<Rect>,
    pub narrow_tabs: Option<Rect>,
    pub sidebar: Option<Rect>,
    pub sidebar_divider: Option<Rect>,
    pub request_tabs: Option<Rect>,
    pub request: Option<Rect>,
    pub split_divider: Option<Rect>,
    pub response: Option<Rect>,
    pub status_bar: Rect,
}

pub const WIDE_MIN_WIDTH: u16 = 110;
pub const MEDIUM_MIN_WIDTH: u16 = 74;
pub const SIDE_BY_SIDE_MIN_MAIN_WIDTH: u16 = 84;
pub const NAV_RAIL_WIDTH: u16 = 4;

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

/// Backward-compatible wrapper computing the default workbench layout.
pub fn compute_workspace_layout(
    area: Rect,
    pref: LayoutPreference,
    sidebar_width: u16,
    request_ratio_percent: u16,
) -> WorkspaceLayout {
    compute_workbench_layout(
        area,
        WorkbenchLayoutOptions {
            pref,
            orientation: LayoutOrientation::Stacked,
            sidebar_visible: true,
            rail_visible: true,
            sidebar_width,
            request_ratio_percent,
        },
    )
}

/// Compute responsive rectangles for the TUI 2.0 workbench without clipping or zero-width panels.
/// Supports Stacked, Side-by-side, Distraction-free (hidden sidebar), and Narrow single-panel layouts.
pub fn compute_workbench_layout(area: Rect, opts: WorkbenchLayoutOptions) -> WorkspaceLayout {
    let mode = resolve_layout_mode(area.width, opts.pref);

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
                .constraints([Constraint::Length(1), Constraint::Min(3)])
                .split(body);
            WorkspaceLayout {
                mode,
                orientation: LayoutOrientation::Stacked,
                header,
                nav_rail: None,
                narrow_tabs: Some(chunks[0]),
                sidebar: Some(chunks[1]),
                sidebar_divider: None,
                request_tabs: None,
                request: Some(chunks[1]),
                split_divider: None,
                response: Some(chunks[1]),
                status_bar,
            }
        }
        LayoutMode::Medium | LayoutMode::Wide => {
            let show_rail = opts.rail_visible && body.width >= 80;
            let (nav_rail, after_rail) = if show_rail {
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Length(NAV_RAIL_WIDTH), Constraint::Min(30)])
                    .split(body);
                (Some(cols[0]), cols[1])
            } else {
                (None, body)
            };

            let (sidebar, sidebar_divider, main_area) = if opts.sidebar_visible {
                let max_sidebar = (after_rail.width / 2).max(20);
                let min_sidebar = if mode == LayoutMode::Wide { 24 } else { 20 };
                let target_sidebar = if mode == LayoutMode::Wide {
                    opts.sidebar_width.clamp(min_sidebar, max_sidebar)
                } else {
                    opts.sidebar_width.min(24).clamp(min_sidebar, max_sidebar)
                };
                let cols = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Length(target_sidebar),
                        Constraint::Length(1),
                        Constraint::Min(30),
                    ])
                    .split(after_rail);
                (Some(cols[0]), Some(cols[1]), cols[2])
            } else {
                (None, None, after_rail)
            };

            // Top row of the main workbench area holds open request tabs (when height allows)
            let (request_tabs, panes_area) = if main_area.height >= 8 {
                let rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Length(1), Constraint::Min(5)])
                    .split(main_area);
                (Some(rows[0]), rows[1])
            } else {
                (None, main_area)
            };

            let effective_orientation = if opts.orientation == LayoutOrientation::SideBySide
                && panes_area.width >= SIDE_BY_SIDE_MIN_MAIN_WIDTH
            {
                LayoutOrientation::SideBySide
            } else {
                LayoutOrientation::Stacked
            };

            let req_pct = opts.request_ratio_percent.clamp(25, 70);
            let (request, split_divider, response) = match effective_orientation {
                LayoutOrientation::Stacked => {
                    let usable_h = panes_area.height.saturating_sub(1);
                    let req_h = ((usable_h as u32 * req_pct as u32) / 100)
                        .clamp(4, usable_h.saturating_sub(4).max(4) as u32)
                        as u16;
                    let rows = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([
                            Constraint::Length(req_h),
                            Constraint::Length(1),
                            Constraint::Min(3),
                        ])
                        .split(panes_area);
                    (Some(rows[0]), Some(rows[1]), Some(rows[2]))
                }
                LayoutOrientation::SideBySide => {
                    let usable_w = panes_area.width.saturating_sub(1);
                    let req_w = ((usable_w as u32 * req_pct as u32) / 100)
                        .clamp(36, usable_w.saturating_sub(36).max(36) as u32)
                        as u16;
                    let cols = Layout::default()
                        .direction(Direction::Horizontal)
                        .constraints([
                            Constraint::Length(req_w),
                            Constraint::Length(1),
                            Constraint::Min(30),
                        ])
                        .split(panes_area);
                    (Some(cols[0]), Some(cols[1]), Some(cols[2]))
                }
            };

            WorkspaceLayout {
                mode,
                orientation: effective_orientation,
                header,
                nav_rail,
                narrow_tabs: None,
                sidebar,
                sidebar_divider,
                request_tabs,
                request,
                split_divider,
                response,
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
    fn computes_wide_medium_narrow_side_by_side_and_distraction_free_layouts() {
        let wide =
            compute_workspace_layout(Rect::new(0, 0, 140, 40), LayoutPreference::Adaptive, 30, 44);
        assert_eq!(wide.mode, LayoutMode::Wide);
        assert_eq!(wide.orientation, LayoutOrientation::Stacked);
        assert!(wide.nav_rail.is_some());
        assert!(wide.request_tabs.is_some());
        assert!(wide.narrow_tabs.is_none());
        assert_eq!(wide.sidebar.unwrap().width, 30);
        assert!(wide.request.unwrap().width >= 100);

        let side_by_side = compute_workbench_layout(
            Rect::new(0, 0, 160, 50),
            WorkbenchLayoutOptions {
                orientation: LayoutOrientation::SideBySide,
                ..Default::default()
            },
        );
        assert_eq!(side_by_side.orientation, LayoutOrientation::SideBySide);
        assert_eq!(
            side_by_side.request.unwrap().y,
            side_by_side.response.unwrap().y
        );
        assert!(side_by_side.response.unwrap().x > side_by_side.request.unwrap().x);

        let distraction_free = compute_workbench_layout(
            Rect::new(0, 0, 120, 40),
            WorkbenchLayoutOptions {
                sidebar_visible: false,
                ..Default::default()
            },
        );
        assert!(distraction_free.sidebar.is_none());
        assert!(distraction_free.request.unwrap().width >= 112);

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
