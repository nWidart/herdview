//! Drawing: summary, gauges, agent table, process tree, sparklines and the
//! footer with key help or the search prompt.

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::prelude::*;
use ratatui::widgets::{Block, Cell, Gauge, Paragraph, Row, Sparkline, Table};

use crate::agents::AgentKey;
use crate::app::App;
use crate::filter;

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

/// Styles a state from ai-ledger, the session file or T3 by its first word.
fn state_style(state: &str) -> Style {
    match state.split(' ').next().unwrap_or_default() {
        // ai-ledger's `wait` is a likely approval wait.
        "approval" | "input" | "wait" => Style::new().magenta().bold(),
        "thinking" | "tool" | "busy" | "working" | "starting" => Style::new().green(),
        "waiting" => Style::new().yellow(),
        "failed" | "error" => Style::new().red(),
        // ai-ledger's `you` is the user's turn.
        "idle" | "you" | "ended" | "settled" | "archived" => Style::new().dark_gray(),
        _ => Style::new(),
    }
}

fn key_help(keys: &[(&'static str, &'static str)]) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (key, action) in keys {
        spans.push(Span::styled(format!(" {key}"), Style::new().cyan()));
        spans.push(Span::raw(format!(" {action} ")));
    }
    spans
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
            format!("  (T3 query failed: {error})"),
            Style::new().yellow(),
        ));
    }
    if app.ledger_state.unreachable() {
        summary.push(Span::styled(
            "  (ai-ledger not running)",
            Style::new().dark_gray(),
        ));
    }
    let query = app.query();
    if !query.is_empty() {
        summary.push(Span::styled(
            format!(
                "  filter \"{}\": {} of {} rows",
                app.search.trim(),
                app.match_count(),
                app.agents.len()
            ),
            Style::new().cyan().bold(),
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

    // Cost and Ctx show only when ai-ledger knows at least one agent.
    let ledger_columns = app.agents.iter().any(|agent| agent.ledger.is_some());
    let mut header = vec![
        "Thread", "State", "Project", "Agent", "Procs", "CPU%", "Memory",
    ];
    let mut widths = vec![
        Constraint::Fill(3),
        Constraint::Length(14),
        Constraint::Fill(1),
        Constraint::Length(20),
        Constraint::Length(5),
        Constraint::Length(7),
        Constraint::Length(8),
    ];
    if ledger_columns {
        header.extend(["   Cost", " Ctx"]);
        widths.extend([Constraint::Length(8), Constraint::Length(4)]);
    }
    header.push("Age");
    widths.push(Constraint::Length(7));
    let ledger_style = if app.ledger_state.stale() {
        Style::new().dark_gray()
    } else {
        Style::new()
    };
    if !query.is_empty() {
        header.push("Matches");
        widths.push(Constraint::Fill(2));
    }
    let header = Row::new(header).style(Style::new().bold().underlined());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let rows = app.view.iter().map(|row| {
        let agent = &app.agents[row.agent];
        // A collapsed row stands for itself and its hidden child threads.
        let folded = std::iter::once(row.agent).chain(row.hidden.iter().copied());
        let (mut procs, mut cpu, mut mem) = (0, 0.0, 0);
        let mut hits: Vec<&str> = Vec::new();
        for index in folded {
            let member_agent = &app.agents[index];
            procs += member_agent.members.len();
            cpu += member_agent.cpu;
            mem += member_agent.mem;
            if let Some(found) = &app.matches[index] {
                hits.extend(
                    found
                        .members
                        .iter()
                        .map(|&m| member_agent.members[m].name.as_str()),
                );
            }
        }
        let marker = match (row.has_children, row.collapsed) {
            (true, true) => "▸ ",
            (true, false) => "▾ ",
            _ => "",
        };
        let indent = if row.depth == 0 {
            String::new()
        } else {
            format!("{}└ ", "  ".repeat(row.depth - 1))
        };
        let title = if row.collapsed {
            format!("{indent}{marker}{} (+{})", agent.title, row.hidden.len())
        } else {
            format!("{indent}{marker}{}", agent.title)
        };
        let model = agent.model.trim_start_matches("claude-");
        let state = agent.state().unwrap_or_default();
        let state_style = state_style(&state);
        let mut cells = vec![
            Cell::from(title),
            Cell::from(state).style(state_style),
            Cell::from(agent.project.clone()),
            Cell::from(if model.is_empty() {
                agent.kind.to_owned()
            } else {
                format!("{} {model}", agent.kind)
            }),
            Cell::from(Text::from(procs.to_string()).right_aligned()),
            Cell::from(Text::from(format!("{cpu:.1}")).right_aligned()).style(cpu_style(cpu)),
            Cell::from(Text::from(fmt_mem(mem)).right_aligned()),
        ];
        if ledger_columns {
            let ledger = agent.ledger.as_ref();
            let cost = ledger
                .and_then(|l| l.cost)
                .map_or_else(String::new, |cost| format!("${cost:.2}"));
            let ctx = ledger
                .and_then(|l| l.context_percent())
                .map_or_else(String::new, |percent| format!("{percent}%"));
            cells.push(Cell::from(Text::from(cost).right_aligned()).style(ledger_style));
            cells.push(Cell::from(Text::from(ctx).right_aligned()).style(ledger_style));
        }
        cells.push(Cell::from(
            Text::from(fmt_duration(now.saturating_sub(agent.since))).right_aligned(),
        ));
        if !query.is_empty() {
            cells.push(Cell::from(filter::summarize(hits)).style(Style::new().yellow()));
        }
        let row_widget = Row::new(cells);
        if row.context {
            row_widget.style(Style::new().dark_gray())
        } else {
            row_widget
        }
    });
    let mut title = format!(" Agents · sorted by {} ", app.sort.label());
    if let Some(project) = &app.project {
        title.push_str(&format!("· project {project} "));
    }
    if app.follow_top {
        title.push_str("· following top ");
    }
    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(Style::new().reversed())
        .block(Block::bordered().title(title));
    frame.render_stateful_widget(table, table_area, &mut app.table);

    draw_detail(frame, app, detail_area);

    let footer = if let Some(target) = &app.kill {
        let mut prompt = format!(
            " Terminate “{}” and its {} processes",
            target.title,
            target.members.len()
        );
        if let Some(names) = &target.names {
            prompt.push_str(&format!(" ({names})"));
        }
        if target.hidden_threads > 0 {
            prompt.push_str(&format!(
                ", not its {} collapsed child threads,",
                target.hidden_threads
            ));
        }
        prompt.push_str(" with SIGTERM? y = yes, any other key = no");
        Line::styled(prompt, Style::new().white().on_red().bold())
    } else if app.editing_search {
        let mut line = vec![
            Span::styled(" /", Style::new().cyan().bold()),
            Span::raw(app.search.clone()),
            Span::styled("█", Style::new().cyan()),
            Span::raw("   "),
        ];
        line.extend(key_help(&[("Enter", "keep filter"), ("Esc", "clear")]));
        Line::from(line)
    } else {
        let mut keys = vec![
            ("↑↓/jk", "select"),
            ("Enter/Space", "fold"),
            ("/", "search"),
            ("p", "project"),
        ];
        if !query.is_empty() {
            keys.push(("m", "matches only"));
            keys.push(("Esc", "clear filter"));
        }
        keys.extend([
            ("s", "sort"),
            ("f", "follow top"),
            ("x", "terminate agent"),
            ("q", "quit"),
        ]);
        let mut line = key_help(&keys);
        line.push(Span::styled(
            format!("  {}", app.status),
            Style::new().yellow(),
        ));
        Line::from(line)
    };
    frame.render_widget(footer, footer_area);
}

/// ai-ledger's figures for the detail pane: requests, errors, cache reads
/// and the current tool.
fn ledger_summary(ledger: &crate::ledger::Session) -> Line<'static> {
    let mut parts = Vec::new();
    if let Some(requests) = ledger.requests {
        parts.push(format!("{requests} requests"));
    }
    if let Some(errors) = ledger.errors {
        parts.push(format!("{errors} errors"));
    }
    if let Some(ratio) = ledger.cache_read {
        parts.push(format!("cache read {:.0}%", ratio * 100.0));
    }
    parts.push(format!("tool {}", ledger.tool().unwrap_or("—")));
    Line::from(format!(" {} ", parts.join(" · ")))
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

    let query = app.query();
    let index = app.agents.iter().position(|a| a.key == agent.key);
    let matched: &[usize] = index
        .and_then(|i| app.matches[i].as_ref())
        .map_or(&[], |found| found.members.as_slice());
    let only = app.matches_only && !query.is_empty();
    let shown: Vec<usize> = if only {
        filter::with_ancestors(&agent.members, matched)
    } else {
        (0..agent.members.len()).collect()
    };
    let rows = shown.iter().map(|&i| {
        let member = &agent.members[i];
        let name_style = if matched.contains(&i) {
            Style::new().yellow().bold()
        } else {
            Style::new()
        };
        let indent = if member.depth == 0 {
            String::new()
        } else {
            format!("{}└ ", "  ".repeat(member.depth - 1))
        };
        Row::new(vec![
            Cell::from(format!("{indent}{}", member.name)).style(name_style),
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
    .block({
        let block = Block::bordered().title(format!(
            " Processes · {}{} ",
            agent.title,
            if only { " · matches only" } else { "" }
        ));
        match agent.ledger.as_ref().map(ledger_summary) {
            Some(summary) => block.title_bottom(summary),
            None => block,
        }
    });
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
