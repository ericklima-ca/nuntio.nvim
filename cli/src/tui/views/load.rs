//! Embedded load benchmark view rendered inside the Response panel for `# @load` /
//! `# @scenario` blocks (replaces the old covering modal so the request stays visible).

use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::app::sanitize::sanitize_terminal_inline;
use crate::load::{LatencyDistribution, LoadProgressUpdate, LoadRunState, LoadTarget};
use crate::tui::action::{LoadResponseTab, Panel};
use crate::tui::app::TuiApp;
use crate::tui::components::{fill_surface, render_section_tabs};
use crate::tui::theme::Theme;
use crate::tui::views::format_duration_clock;

pub fn render_load_benchmark_panel(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let focused = app.focused_panel == Panel::Response;
    let run = app.current_load_run();
    fill_surface(frame, area, theme.canvas);

    let mut title = match run.map(|r| &r.latest) {
        None => "LOAD BENCHMARK \u{b7} READY".to_string(),
        Some(u) => {
            let state = match u.state {
                LoadRunState::Running => "RUNNING",
                LoadRunState::Done if u.report.failed == 0 => "DONE \u{b7} PASS",
                LoadRunState::Done => "DONE \u{b7} FAILURES",
                LoadRunState::Cancelled => "CANCELLED",
            };
            format!(
                "LOAD BENCHMARK \u{b7} {state} \u{b7} {} req \u{b7} {:.1} req/s \u{b7} {}",
                u.report.total,
                u.report.rps,
                format_duration_clock(u.report.elapsed_ms as u64)
            )
        }
    };
    if app.zoomed_panel == Some(Panel::Response) {
        title.push_str(" [ZOOM \u{b7} z restore]");
    }

    let layout = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(area);

    let bar = if focused { "▎ " } else { "  " };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(bar, Style::default().fg(theme.accent).bg(theme.canvas)),
            Span::styled(
                title,
                Style::default()
                    .fg(if focused {
                        theme.accent
                    } else {
                        theme.streaming
                    })
                    .bg(theme.canvas)
                    .add_modifier(Modifier::BOLD),
            ),
        ]))
        .style(Style::default().bg(theme.canvas)),
        layout[0],
    );

    let has_scenarios = app.current_load_has_scenarios();
    let tabs_slice: &[LoadResponseTab] = if has_scenarios {
        &LoadResponseTab::WITH_SCENARIOS
    } else {
        &LoadResponseTab::BASE
    };
    let tab_labels: Vec<String> = tabs_slice
        .iter()
        .map(|t| {
            if *t == LoadResponseTab::Errors
                && let Some(r) = run
                && r.latest.report.failed > 0
            {
                format!("Errors ({})", r.latest.report.failed)
            } else {
                t.title().to_string()
            }
        })
        .collect();
    let active = if tabs_slice.contains(&app.load_response_tab) {
        app.load_response_tab
    } else {
        LoadResponseTab::Summary
    };
    let sel = tabs_slice.iter().position(|t| *t == active).unwrap_or(0);
    render_section_tabs(
        frame,
        layout[1],
        &tab_labels,
        sel,
        focused,
        theme.canvas,
        theme,
    );

    let body = layout[2];
    let Some(run) = run else {
        render_ready(frame, body, app);
        return;
    };
    let width = body.width as usize;
    let lines = match active {
        LoadResponseTab::Summary => summary_lines(&run.latest, theme, width),
        LoadResponseTab::Scenarios => scenario_lines(&run.latest, &run.last_prepared.target, theme),
        LoadResponseTab::Errors => error_lines(&run.latest, theme),
    };
    frame.render_widget(
        Paragraph::new(lines)
            .scroll((app.load_resp_scroll.min(u16::MAX as usize) as u16, 0))
            .wrap(Wrap { trim: false }),
        body,
    );
}

fn render_ready(frame: &mut Frame<'_>, area: Rect, app: &TuiApp) {
    let theme = &app.theme;
    let mut lines = vec![Line::from("")];
    match app.selected_load_plan_preview() {
        Some(Ok(prep)) => {
            lines.push(Line::from(vec![
                Span::styled(
                    "  Ready: ",
                    Style::default()
                        .fg(theme.streaming)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    sanitize_terminal_inline(prep.target.title()),
                    Style::default()
                        .fg(theme.foreground)
                        .add_modifier(Modifier::BOLD),
                ),
            ]));
            lines.push(Line::from(vec![
                Span::styled("  Plan:  ", Style::default().fg(theme.syntax_key)),
                Span::styled(
                    prep.options.plan_summary(),
                    Style::default().fg(theme.accent),
                ),
            ]));
            if let Some(feeder) = &prep.data_feeder {
                lines.push(Line::from(vec![
                    Span::styled("  Data:  ", Style::default().fg(theme.syntax_key)),
                    Span::styled(
                        sanitize_terminal_inline(&feeder.summary()),
                        Style::default().fg(theme.syntax_string),
                    ),
                ]));
            }
        }
        Some(Err(err)) => {
            lines.push(Line::from(Span::styled(
                format!("  ! {}", sanitize_terminal_inline(&err)),
                Style::default().fg(theme.error),
            )));
        }
        None => {}
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  Press `r` or `L` to start the benchmark (confirmation required).",
        Style::default().fg(theme.foreground),
    )));
    lines.push(Line::from(Span::styled(
        "  Tune iterations / concurrency / duration / timeout in the Request `Load` tab.",
        Style::default().fg(theme.muted),
    )));
    lines.push(Line::from(Span::styled(
        "  Live metrics, latency percentiles and a histogram will stream here.",
        Style::default().fg(theme.muted),
    )));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn status_color(code: &str, theme: &Theme) -> Color {
    match code.chars().next() {
        Some('2') => theme.success,
        Some('3') => theme.accent,
        Some('4') => theme.warning,
        Some('5') => theme.error,
        _ => theme.error,
    }
}

fn progress_bar(fraction: f64, width: usize) -> String {
    let w = width.clamp(10, 60);
    let filled = ((fraction.clamp(0.0, 1.0)) * w as f64).round() as usize;
    format!(
        "{}{}",
        "\u{2588}".repeat(filled),
        "\u{2591}".repeat(w - filled)
    )
}

fn section(title: &str, theme: &Theme) -> Line<'static> {
    Line::from(Span::styled(
        format!(" {title}"),
        Style::default()
            .fg(theme.syntax_key)
            .add_modifier(Modifier::BOLD),
    ))
}

fn kv(label: &str, value: String, color: Color, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("   {label:<12}"), Style::default().fg(theme.muted)),
        Span::styled(
            value,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
    ])
}

fn latency_table(label: &str, dist: &LatencyDistribution, theme: &Theme) -> Vec<Line<'static>> {
    let cols = [
        ("min", dist.min),
        ("p50", dist.p50),
        ("p90", dist.p90),
        ("p95", dist.p95),
        ("p99", dist.p99),
        ("max", dist.max),
        ("mean", dist.mean),
    ];
    let header: String = cols.iter().map(|(n, _)| format!("{n:>9}")).collect();
    let values: String = cols.iter().map(|(_, v)| format!("{:>7.1}ms", v)).collect();
    vec![
        Line::from(vec![
            Span::styled(format!("   {label:<8}"), Style::default().fg(theme.muted)),
            Span::styled(header, Style::default().fg(theme.muted)),
        ]),
        Line::from(vec![
            Span::raw("           "),
            Span::styled(
                values,
                Style::default()
                    .fg(theme.foreground)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
    ]
}

fn summary_lines(u: &LoadProgressUpdate, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let r = &u.report;
    let mut lines = Vec::new();

    // Progress
    let (fraction, progress_label) = if let Some(target) = u.target_iterations {
        let frac = if target > 0 {
            u.completed_iterations as f64 / target as f64
        } else {
            0.0
        };
        (
            frac,
            format!("{}/{} iterations", u.completed_iterations, target),
        )
    } else if let Some(dur) = u.duration_ms {
        let frac = if dur > 0 {
            r.elapsed_ms / dur as f64
        } else {
            0.0
        };
        (
            frac,
            format!(
                "{:.1}s / {:.1}s \u{b7} {} iterations",
                r.elapsed_ms / 1000.0,
                dur as f64 / 1000.0,
                u.completed_iterations
            ),
        )
    } else {
        (0.0, format!("{} iterations", u.completed_iterations))
    };
    let fraction = if u.state == LoadRunState::Done {
        1.0
    } else {
        fraction
    };
    let bar_color = match u.state {
        LoadRunState::Running => theme.streaming,
        LoadRunState::Done if r.failed == 0 => theme.success,
        LoadRunState::Done => theme.warning,
        LoadRunState::Cancelled => theme.muted,
    };
    lines.push(Line::from(vec![
        Span::raw(" "),
        Span::styled(
            progress_bar(fraction, width.saturating_sub(34)),
            Style::default().fg(bar_color),
        ),
        Span::styled(
            format!(" {:>3.0}% ", fraction.clamp(0.0, 1.0) * 100.0),
            Style::default().fg(bar_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(progress_label, Style::default().fg(theme.muted)),
    ]));
    lines.push(Line::from(Span::styled(
        format!(
            "   {} \u{b7} {}",
            sanitize_terminal_inline(&u.plan),
            u.data_summary
                .as_deref()
                .map(|d| format!("data {}", sanitize_terminal_inline(d)))
                .unwrap_or_else(|| "no # @data".to_string())
        ),
        Style::default().fg(theme.muted),
    )));
    lines.push(Line::from(""));

    // KPIs
    lines.push(section("Results", theme));
    let rate_color = if r.total == 0 {
        theme.muted
    } else if r.failed == 0 {
        theme.success
    } else if r.success_rate >= 95.0 {
        theme.warning
    } else {
        theme.error
    };
    lines.push(kv(
        "Requests",
        format!(
            "{} total \u{b7} {} ok \u{b7} {} failed{}",
            r.total,
            r.succeeded,
            r.failed,
            if r.assert_failed > 0 {
                format!(" ({} assertion)", r.assert_failed)
            } else {
                String::new()
            }
        ),
        theme.foreground,
        theme,
    ));
    lines.push(kv(
        "Success",
        format!("{:.1}%", r.success_rate),
        rate_color,
        theme,
    ));
    lines.push(kv(
        "Throughput",
        format!("{:.2} req/s", r.rps),
        theme.accent,
        theme,
    ));
    lines.push(kv(
        "Elapsed",
        format!("{:.2}s", r.elapsed_ms / 1000.0),
        theme.foreground,
        theme,
    ));

    if !r.statuses.is_empty() {
        let mut spans = vec![Span::styled(
            format!("   {:<12}", "Status"),
            Style::default().fg(theme.muted),
        )];
        for (code, count) in &r.statuses {
            spans.push(Span::styled(
                format!(" {} ", sanitize_terminal_inline(code)),
                Style::default()
                    .fg(theme.selection_foreground)
                    .bg(status_color(code, theme))
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!(" \u{d7}{count}  "),
                Style::default().fg(theme.foreground),
            ));
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::from(""));

    // Latency
    if let Some(lat) = &r.latency {
        lines.push(section("Latency", theme));
        lines.extend(latency_table("total", lat, theme));
        if let Some(ttfb) = &r.ttfb {
            lines.extend(latency_table("ttfb", ttfb, theme));
        }
        lines.push(Line::from(""));
    }

    // Histogram
    let total_hist: usize = r.histogram.iter().map(|b| b.count).sum();
    if total_hist > 0 {
        lines.push(section("Histogram", theme));
        let max_count = r
            .histogram
            .iter()
            .map(|b| b.count)
            .max()
            .unwrap_or(1)
            .max(1);
        let bar_w = width.saturating_sub(30).clamp(10, 50);
        for bucket in &r.histogram {
            let label = match bucket.le_ms {
                Some(le) if le.is_finite() => format!("\u{2264}{:>5.0}ms", le),
                _ => "   +Inf  ".to_string(),
            };
            let len = (bucket.count * bar_w).div_ceil(max_count);
            let len = if bucket.count > 0 { len.max(1) } else { 0 };
            let pct = bucket.count as f64 * 100.0 / total_hist as f64;
            lines.push(Line::from(vec![
                Span::styled(format!("   {label:<10}"), Style::default().fg(theme.muted)),
                Span::styled(
                    format!("{:<bar_w$}", "\u{2588}".repeat(len)),
                    Style::default().fg(theme.accent),
                ),
                Span::styled(
                    format!(" {:>5} ({pct:>4.1}%)", bucket.count),
                    Style::default().fg(theme.foreground),
                ),
            ]));
        }
    } else if u.state == LoadRunState::Running {
        lines.push(Line::from(Span::styled(
            "   \u{2026} waiting for first responses",
            Style::default().fg(theme.streaming),
        )));
    }
    lines
}

fn scenario_lines(
    u: &LoadProgressUpdate,
    target: &LoadTarget,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let Some(bd) = &u.report.breakdown else {
        if let LoadTarget::ScenarioPlan { scenarios, .. } = target {
            lines.push(section("Scenarios", theme));
            for sc in scenarios {
                lines.push(Line::from(Span::styled(
                    format!(
                        "   {} \u{b7} {}",
                        sanitize_terminal_inline(&sc.name),
                        sc.step_names.join(" \u{2192} ")
                    ),
                    Style::default().fg(theme.foreground),
                )));
            }
            lines.push(Line::from(Span::styled(
                "   \u{2026} breakdown appears once iterations complete",
                Style::default().fg(theme.muted),
            )));
        }
        return lines;
    };

    lines.push(section("Scenarios", theme));
    lines.push(Line::from(Span::styled(
        format!(
            "   {:<20}{:>8}{:>8}{:>8}{:>10}{:>10}",
            "name", "weight", "iters", "ok", "p50", "p95"
        ),
        Style::default().fg(theme.muted),
    )));
    for sc in &bd.scenarios {
        let (p50, p95) = sc
            .duration
            .as_ref()
            .map(|d| (format!("{:.0}ms", d.p50), format!("{:.0}ms", d.p95)))
            .unwrap_or_else(|| ("-".into(), "-".into()));
        let ok_color = if sc.ok == sc.iterations {
            theme.success
        } else {
            theme.warning
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("   {:<20}", sanitize_terminal_inline(&sc.name)),
                Style::default()
                    .fg(theme.foreground)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{:>8}{:>8}", sc.weight, sc.iterations),
                Style::default().fg(theme.foreground),
            ),
            Span::styled(format!("{:>8}", sc.ok), Style::default().fg(ok_color)),
            Span::styled(
                format!("{p50:>10}{p95:>10}"),
                Style::default().fg(theme.foreground),
            ),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(section("Steps", theme));
    lines.push(Line::from(Span::styled(
        format!(
            "   {:<20}{:>8}{:>8}{:>9}{:>10}{:>10}",
            "step", "total", "failed", "success", "p50", "p95"
        ),
        Style::default().fg(theme.muted),
    )));
    for st in &bd.steps {
        let r = &st.report;
        let (p50, p95) = r
            .latency
            .as_ref()
            .map(|d| (format!("{:.0}ms", d.p50), format!("{:.0}ms", d.p95)))
            .unwrap_or_else(|| ("-".into(), "-".into()));
        lines.push(Line::from(vec![
            Span::styled(
                format!("   {:<20}", sanitize_terminal_inline(&st.name)),
                Style::default().fg(theme.accent),
            ),
            Span::styled(
                format!("{:>8}", r.total),
                Style::default().fg(theme.foreground),
            ),
            Span::styled(
                format!("{:>8}", r.failed),
                Style::default().fg(if r.failed == 0 {
                    theme.muted
                } else {
                    theme.error
                }),
            ),
            Span::styled(
                format!("{:>8.1}%", r.success_rate),
                Style::default().fg(if r.failed == 0 {
                    theme.success
                } else {
                    theme.warning
                }),
            ),
            Span::styled(
                format!("{p50:>10}{p95:>10}"),
                Style::default().fg(theme.foreground),
            ),
        ]));
    }
    lines
}

fn error_lines(u: &LoadProgressUpdate, theme: &Theme) -> Vec<Line<'static>> {
    let r = &u.report;
    let mut lines = Vec::new();
    if r.errors.is_empty() && r.assert_errors.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            if r.total == 0 {
                "   No samples yet."
            } else {
                "   \u{2714} No transport errors or failed assertions."
            },
            Style::default().fg(if r.total == 0 {
                theme.muted
            } else {
                theme.success
            }),
        )));
        return lines;
    }
    let mut push_group = |title: &str, map: &std::collections::BTreeMap<String, usize>| {
        if map.is_empty() {
            return;
        }
        lines.push(Line::from(Span::styled(
            format!(" {title}"),
            Style::default()
                .fg(theme.error)
                .add_modifier(Modifier::BOLD),
        )));
        let mut items: Vec<(&String, &usize)> = map.iter().collect();
        items.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        for (msg, count) in items {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("   \u{d7}{count:<5} "),
                    Style::default()
                        .fg(theme.warning)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    sanitize_terminal_inline(msg),
                    Style::default().fg(theme.foreground),
                ),
            ]));
        }
        lines.push(Line::from(""));
    };
    push_group("Failed Assertions", &r.assert_errors);
    push_group("Transport Errors", &r.errors);
    lines
}
