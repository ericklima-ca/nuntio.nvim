//! Terminal-native Jump Mode (inspired by Vimium / EasyMotion / Posting).
//! Dynamically assigns unique, strictly prefix-free keyboard hints over visible interactive
//! regions derived from the current `WorkspaceLayout`. Jumping focuses components and NEVER
//! implicitly executes HTTP/gRPC requests or destructive actions.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Clear, Paragraph};

use crate::tui::action::{Panel, RequestTab, ResponseTab};
use crate::tui::layout::{LayoutMode, WorkspaceLayout};
use crate::tui::theme::Theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpTarget {
    WorkspaceTree,
    WorkspaceSearch,
    UrlBar,
    MethodSelector,
    RequestTab(RequestTab),
    ResponsePanel,
    ResponseTab(ResponseTab),
    EnvironmentSwitcher,
    NewRequestTab,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpHint {
    pub code: String,
    pub x: u16,
    pub y: u16,
    pub target: JumpTarget,
}

#[derive(Debug, Clone)]
pub struct JumpState {
    pub hints: Vec<JumpHint>,
    pub typed: String,
    pub previous_panel: Panel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpStep {
    Pending,
    Matched(JumpTarget),
    Cancelled,
}

impl JumpState {
    /// Compute unique, prefix-free jump hints for currently visible workspace regions.
    pub fn build(
        layout: WorkspaceLayout,
        focused_panel: Panel,
        zoomed_panel: Option<Panel>,
        request_tabs: &[RequestTab],
        req_is_grpc: bool,
        has_events_tab: bool,
        is_load_response: bool,
    ) -> Self {
        let mut hints: Vec<JumpHint> = Vec::new();
        let mut used: Vec<String> = Vec::new();

        let mut push_hint = |preferred: &str, x: u16, y: u16, target: JumpTarget| {
            let code = allocate_prefix_free_code(preferred, &used);
            used.push(code.clone());
            hints.push(JumpHint { code, x, y, target });
        };

        // Environment badge in header (near right edge)
        let env_x = layout
            .header
            .x
            .saturating_add(layout.header.width.saturating_sub(16));
        push_hint("e", env_x, layout.header.y, JumpTarget::EnvironmentSwitcher);

        // Open Request Tabs (`+` button)
        if let Some(tabs_r) = layout.request_tabs {
            push_hint(
                "n",
                tabs_r.x.saturating_add(tabs_r.width.saturating_sub(3)),
                tabs_r.y,
                JumpTarget::NewRequestTab,
            );
        }

        let show_sidebar = match zoomed_panel {
            Some(Panel::Workspace) => true,
            Some(_) => false,
            None if layout.mode == LayoutMode::Narrow => focused_panel == Panel::Workspace,
            None => layout.sidebar.is_some(),
        };
        let show_request = match zoomed_panel {
            Some(Panel::Request) => true,
            Some(_) => false,
            None if layout.mode == LayoutMode::Narrow => focused_panel == Panel::Request,
            None => layout.request.is_some(),
        };
        let show_response = match zoomed_panel {
            Some(Panel::Response) => true,
            Some(_) => false,
            None if layout.mode == LayoutMode::Narrow => focused_panel == Panel::Response,
            None => layout.response.is_some(),
        };

        if show_sidebar && let Some(sb) = layout.sidebar {
            push_hint("w", sb.x.saturating_add(1), sb.y, JumpTarget::WorkspaceTree);
            if sb.height >= 3 {
                push_hint(
                    "f",
                    sb.x.saturating_add(1),
                    sb.y.saturating_add(1),
                    JumpTarget::WorkspaceSearch,
                );
            }
        }

        if show_request && let Some(req) = layout.request {
            if req.height >= 2 {
                push_hint(
                    "m",
                    req.x.saturating_add(1),
                    req.y.saturating_add(1),
                    JumpTarget::MethodSelector,
                );
                push_hint(
                    "u",
                    req.x.saturating_add(10.min(req.width.saturating_sub(2))),
                    req.y.saturating_add(1),
                    JumpTarget::UrlBar,
                );
            }
            if req.height >= 3 {
                let tabs_y = req.y.saturating_add(2);
                let mut cursor_x = req.x.saturating_add(1);
                for &tab in request_tabs {
                    let preferred = match tab {
                        RequestTab::Load => "l",
                        RequestTab::Params => "p",
                        RequestTab::Auth => "a",
                        RequestTab::Headers => "h",
                        RequestTab::Body => "b",
                        RequestTab::Tests => "t",
                        RequestTab::Variables => "v",
                        RequestTab::Preview => "q",
                        RequestTab::Source => "s",
                    };
                    if cursor_x < req.x.saturating_add(req.width.saturating_sub(2)) {
                        push_hint(preferred, cursor_x, tabs_y, JumpTarget::RequestTab(tab));
                    }
                    let title_w = tab.title_for(req_is_grpc).len() as u16;
                    cursor_x = cursor_x.saturating_add(title_w + 3);
                }
            }
        }

        if show_response && let Some(resp) = layout.response {
            push_hint(
                "r",
                resp.x.saturating_add(1),
                resp.y,
                JumpTarget::ResponsePanel,
            );
            if !is_load_response && resp.height >= 2 {
                let tabs_y = resp.y.saturating_add(1);
                let resp_tabs: &[ResponseTab] = if has_events_tab {
                    &ResponseTab::WITH_SSE
                } else {
                    &ResponseTab::BASE
                };
                let mut cursor_x = resp.x.saturating_add(1);
                for &tab in resp_tabs {
                    let preferred = match tab {
                        ResponseTab::Body => "o",
                        ResponseTab::Headers => "d",
                        ResponseTab::Stats => "i",
                        ResponseTab::Tests => "k",
                        ResponseTab::History => "y",
                        ResponseTab::Events => "x",
                    };
                    if cursor_x < resp.x.saturating_add(resp.width.saturating_sub(2)) {
                        push_hint(preferred, cursor_x, tabs_y, JumpTarget::ResponseTab(tab));
                    }
                    let title_w = tab.title().len() as u16;
                    cursor_x = cursor_x.saturating_add(title_w + 3);
                }
            }
        }

        Self {
            hints,
            typed: String::new(),
            previous_panel: focused_panel,
        }
    }

    pub fn push_char(&mut self, ch: char) -> JumpStep {
        let lower = ch.to_ascii_lowercase();
        if !lower.is_ascii_alphanumeric() {
            return JumpStep::Cancelled;
        }
        self.typed.push(lower);
        if let Some(exact) = self.hints.iter().find(|h| h.code == self.typed) {
            return JumpStep::Matched(exact.target);
        }
        if self.hints.iter().any(|h| h.code.starts_with(&self.typed)) {
            JumpStep::Pending
        } else {
            JumpStep::Cancelled
        }
    }
}

fn allocate_prefix_free_code(preferred: &str, used: &[String]) -> String {
    let is_safe = |cand: &str| -> bool {
        !used
            .iter()
            .any(|u| u == cand || u.starts_with(cand) || cand.starts_with(u.as_str()))
    };
    if is_safe(preferred) {
        return preferred.to_string();
    }
    const FALLBACK: &[u8] = b"abcdefghijklmnopqrstuvwxyz1234567890";
    for &b in FALLBACK {
        let cand = (b as char).to_string();
        if is_safe(&cand) {
            return cand;
        }
    }
    // Two-character prefix-free fallback using first unused leading char if needed
    for &a in FALLBACK {
        let lead = (a as char).to_string();
        if used.iter().any(|u| u == &lead) {
            continue;
        }
        for &b in FALLBACK {
            let cand = format!("{}{}", a as char, b as char);
            if is_safe(&cand) {
                return cand;
            }
        }
    }
    preferred.to_string()
}

/// Overlay high-contrast amber jump badges directly over interactive targets.
pub fn render_jump_overlay(frame: &mut Frame<'_>, area: Rect, jump: &JumpState, theme: &Theme) {
    let badge_style = Style::default()
        .fg(theme.on_accent_fg())
        .bg(theme.warning)
        .add_modifier(Modifier::BOLD);
    let dim_style = Style::default()
        .fg(theme.muted)
        .bg(theme.surface)
        .add_modifier(Modifier::DIM);

    for hint in &jump.hints {
        let matches = jump.typed.is_empty() || hint.code.starts_with(&jump.typed);
        let label = format!(" {} ", hint.code);
        let w = (label.len() as u16).min(area.width.saturating_sub(hint.x));
        if w == 0 || hint.y >= area.y.saturating_add(area.height) {
            continue;
        }
        let rect = Rect::new(hint.x, hint.y, w, 1);
        frame.render_widget(Clear, rect);
        frame.render_widget(
            Paragraph::new(label).style(if matches { badge_style } else { dim_style }),
            rect,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::config::LayoutPreference;
    use crate::tui::layout::compute_workspace_layout;

    #[test]
    fn generates_unique_prefix_free_hints_for_visible_targets() {
        let layout =
            compute_workspace_layout(Rect::new(0, 0, 140, 40), LayoutPreference::Adaptive, 30, 44);
        let state = JumpState::build(
            layout,
            Panel::Workspace,
            None,
            &RequestTab::ALL,
            false,
            true,
            false,
        );
        assert!(!state.hints.is_empty());

        for (i, a) in state.hints.iter().enumerate() {
            for (j, b) in state.hints.iter().enumerate() {
                if i == j {
                    continue;
                }
                assert_ne!(a.code, b.code, "duplicate hint code {}", a.code);
                assert!(
                    !a.code.starts_with(&b.code),
                    "ambiguous prefix hint: {} vs {}",
                    a.code,
                    b.code
                );
            }
        }

        // Pressing 'u' resolves directly to UrlBar
        let mut s = state.clone();
        assert_eq!(s.push_char('u'), JumpStep::Matched(JumpTarget::UrlBar));
    }
}
