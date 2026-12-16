pub mod load;
pub mod overlays;
pub mod projects;
pub mod response;
pub mod screens;
pub mod workspace;

use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders};

use crate::tui::theme::Theme;

pub fn panel_block<'a>(title: impl Into<String>, focused: bool, theme: &Theme) -> Block<'a> {
    let border_color = if focused {
        theme.focused_border
    } else {
        theme.border
    };
    let title_style = if focused {
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.muted)
    };
    Block::default()
        .title(format!(" {} ", title.into()))
        .title_style(title_style)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(theme.elevated_surface))
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1_024 {
        format!("{bytes} B")
    } else if bytes < 1_024 * 1_024 {
        format!("{:.1} KB", bytes as f64 / 1_024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1_024.0 * 1_024.0))
    }
}

pub fn format_duration_clock(ms: u64) -> String {
    let secs = ms / 1_000;
    let mins = (secs / 60) % 60;
    let hours = secs / 3600;
    let rem_secs = secs % 60;
    format!("{hours:02}:{mins:02}:{rem_secs:02}")
}
