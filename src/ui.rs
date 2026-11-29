//! Drawing: summary, gauges, agent table, process tree and sparklines.

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::prelude::*;
use ratatui::widgets::{Block, Cell, Gauge, Paragraph, Row, Sparkline, Table};

use crate::agents::AgentKey;
use crate::app::App;

fn fmt_mem(bytes: u64) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib >= 1024.0 {
        format!("{:.1}G", mib / 1024.0)
    } else {
        format!("{mib:.0}M")
    }
}

fn fmt_duration(secs: u64) -> String {
    let (days, hours, mins) = (secs / 86_400, secs / 3_600 % 24, secs / 60 % 60);
    if days > 0 {
        format!("{days}d{hours:02}h")
    } else if hours > 0 {
        format!("{hours}h{mins:02}m")
    } else {
        format!("{mins}m")
    }
}

fn cpu_style(cpu: f32) -> Style {
    if cpu >= 100.0 {
        Style::new().red().bold()
    } else if cpu >= 25.0 {
        Style::new().yellow()
    } else {
        Style::new()
    }
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let [
        summary_area,
        gauges_area,
        table_area,
        detail_area,
        footer_area,
    ] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Percentage(40),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let cores = app.sys.cpus().len().max(1);
    let agent_cpu: f32 = app.agents.iter().map(|agent| agent.cpu).sum();
    let agent_mem: u64 = app.agents.iter().map(|agent| agent.mem).sum();
    let agent_procs: usize = app.agents.iter().map(|agent| agent.members.len()).sum();
    let total_mem = app.sys.total_memory().max(1);
    let mut summary = vec![
        Span::styled(" agent-top ", Style::new().black().on_cyan().bold()),
        Span::raw(format!(
            "  {} agents · {agent_procs} processes · agents use {:.0}% of {cores} cores and {} ({:.0}% of RAM)",
            app.agents
                .iter()
                .filter(|agent| agent.key != AgentKey::Orphans)
                .count(),
            agent_cpu / cores as f32,
            fmt_mem(agent_mem),
            agent_mem as f64 * 100.0 / total_mem as f64,
        )),
    ];
    if !app.titles.available() {
        summary.push(Span::styled(
            "  (T3 state DB not found, no thread titles)",
            Style::new().yellow(),
        ));
    } else if let Some(error) = app.titles.last_error() {
        summary.push(Span::styled(
            format!("  (T3 title lookup failed: {error})"),
            Style::new().yellow(),
        ));
    }
    frame.render_widget(Line::from(summary), summary_area);

    let [cpu_area, mem_area] =
        Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .spacing(2)
            .areas(gauges_area);
    let global_cpu = app.sys.global_cpu_usage();
    frame.render_widget(
        Gauge::default()
            .gauge_style(Style::new().green())
            .ratio((global_cpu as f64 / 100.0).clamp(0.0, 1.0))
            .label(format!("system CPU {global_cpu:.0}%")),
        cpu_area,
    );
    let used_mem = app.sys.used_memory();
    frame.render_widget(
        Gauge::default()
            .gauge_style(Style::new().blue())
            .ratio((used_mem as f64 / total_mem as f64).clamp(0.0, 1.0))
            .label(format!(
                "memory {} / {}",
                fmt_mem(used_mem),
                fmt_mem(total_mem)
            )),
        mem_area,
    );

    let header = Row::new([
        "Thread", "Project", "Agent", "Procs", "CPU%", "Memory", "Age",
    ])
    .style(Style::new().bold().underlined());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let rows = app.agents.iter().map(|agent| {
        let model = agent.model.trim_start_matches("claude-");
        Row::new(vec![
            Cell::from(agent.title.clone()),
            Cell::from(agent.project.clone()),
            Cell::from(if model.is_empty() {
                agent.kind.to_owned()
            } else {
                format!("{} {model}", agent.kind)
            }),
            Cell::from(Text::from(agent.members.len().to_string()).right_aligned()),
            Cell::from(Text::from(format!("{:.1}", agent.cpu)).right_aligned())
                .style(cpu_style(agent.cpu)),
            Cell::from(Text::from(fmt_mem(agent.mem)).right_aligned()),
            Cell::from(Text::from(fmt_duration(now.saturating_sub(agent.since))).right_aligned()),
        ])
    });
    let table = Table::new(
        rows,
        [
            Constraint::Fill(3),
            Constraint::Fill(1),
            Constraint::Length(20),
            Constraint::Length(5),
            Constraint::Length(7),
            Constraint::Length(8),
            Constraint::Length(7),
        ],
    )
    .header(header)
    .row_highlight_style(Style::new().reversed())
    .block(Block::bordered().title(format!(" Agents · sorted by {} ", app.sort.label())));
    frame.render_stateful_widget(table, table_area, &mut app.table);

    draw_detail(frame, app, detail_area);

    let footer = if app.confirm_kill {
        let (title, count) = app
            .selected_agent()
            .map(|agent| (agent.title.clone(), agent.members.len()))
            .unwrap_or_default();
        Line::styled(
            format!(
                " Terminate “{title}” and its {count} processes with SIGTERM? y = yes, any other key = no"
            ),
            Style::new().white().on_red().bold(),
        )
    } else {
        Line::from(vec![
            Span::styled(" ↑↓/jk", Style::new().cyan()),
            Span::raw(" select  "),
            Span::styled("s", Style::new().cyan()),
            Span::raw(" sort  "),
            Span::styled("x", Style::new().cyan()),
            Span::raw(" terminate agent  "),
            Span::styled("q", Style::new().cyan()),
            Span::raw(" quit   "),
            Span::styled(app.status.clone(), Style::new().yellow()),
        ])
    };
    frame.render_widget(footer, footer_area);
}

fn draw_detail(frame: &mut Frame, app: &App, area: Rect) {
    let Some(agent) = app.selected_agent() else {
        frame.render_widget(
            Paragraph::new(" No claude or codex processes running.").block(Block::bordered()),
            area,
        );
        return;
    };
    let [tree_area, charts_area] =
        Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(area);

    let rows = agent.members.iter().map(|member| {
        let indent = if member.depth == 0 {
            String::new()
        } else {
            format!("{}└ ", "  ".repeat(member.depth - 1))
        };
        Row::new(vec![
            Cell::from(format!("{indent}{}", member.name)),
            Cell::from(Text::from(member.pid.to_string()).right_aligned()),
            Cell::from(Text::from(format!("{:.1}", member.cpu)).right_aligned())
                .style(cpu_style(member.cpu)),
            Cell::from(Text::from(fmt_mem(member.mem)).right_aligned()),
        ])
    });
    let tree = Table::new(
        rows,
        [
            Constraint::Fill(1),
            Constraint::Length(7),
            Constraint::Length(6),
            Constraint::Length(7),
        ],
    )
    .header(Row::new(["Process", "PID", "CPU%", "Memory"]).style(Style::new().bold()))
    .block(Block::bordered().title(format!(" Processes · {} ", agent.title)));
    frame.render_widget(tree, tree_area);

    let [cpu_area, mem_area] =
        Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
            .areas(charts_area);
    let Some(history) = app.history.get(&agent.key) else {
        return;
    };
    let window = charts_area.width.saturating_sub(2) as usize;
    let tail = |values: &VecDeque<u64>| -> Vec<u64> {
        values
            .iter()
            .skip(values.len().saturating_sub(window))
            .copied()
            .collect()
    };
    let cpu = tail(&history.cpu);
    let mem = tail(&history.mem_mib);
    let cpu_peak = cpu.iter().max().copied().unwrap_or(0);
    let mem_peak = mem.iter().max().copied().unwrap_or(0);
    frame.render_widget(
        Sparkline::default()
            .data(&cpu)
            .max(cpu_peak.max(100))
            .style(Style::new().green())
            .block(Block::bordered().title(format!(" CPU {:.0}% · peak {cpu_peak}% ", agent.cpu))),
        cpu_area,
    );
    frame.render_widget(
        Sparkline::default()
            .data(&mem)
            .max(mem_peak.max(1))
            .style(Style::new().blue())
            .block(Block::bordered().title(format!(
                " Memory {} · peak {} ",
                fmt_mem(agent.mem),
                fmt_mem(mem_peak * 1024 * 1024)
            ))),
        mem_area,
    );
}
