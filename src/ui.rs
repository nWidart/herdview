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

/// Styles a state from ai-ledger or the session file by its first word.
fn state_style(state: &str) -> Style {
    match state.split(' ').next().unwrap_or_default() {
        // ai-ledger's `wait` is a likely approval wait.
        "wait" => Style::new().magenta().bold(),
        "thinking" | "tool" | "busy" => Style::new().green(),
        // ai-ledger's `you` is the user's turn.
        "idle" | "you" | "ended" => Style::new().dark_gray(),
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

    let cores = app.machine.cores.max(1);
    let agent_cpu: f32 = app.agents.iter().map(|agent| agent.cpu).sum();
    let agent_mem: u64 = app.agents.iter().map(|agent| agent.mem).sum();
    let agent_procs: usize = app.agents.iter().map(|agent| agent.members.len()).sum();
    let total_mem = app.machine.total_mem.max(1);
    let mut summary = vec![
        Span::styled(" herdview ", Style::new().black().on_cyan().bold()),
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
    let global_cpu = app.machine.cpu;
    frame.render_widget(
        Gauge::default()
            .gauge_style(Style::new().green())
            .ratio((global_cpu as f64 / 100.0).clamp(0.0, 1.0))
            .label(format!("system CPU {global_cpu:.0}%")),
        cpu_area,
    );
    let used_mem = app.machine.used_mem;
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

    // Ctx shows only when ai-ledger knows at least one agent.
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
        header.push(" Ctx");
        widths.push(Constraint::Length(4));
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
            let ctx = agent
                .ledger
                .as_ref()
                .and_then(|l| l.context_percent())
                .map_or_else(String::new, |percent| format!("{percent}%"));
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
        title.push_str(&format!("· project {project} (p next, Esc all) "));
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
        }
        if !query.is_empty() || app.project.is_some() {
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fmt::Write as _;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    use super::*;
    use crate::agents::{self, Identity};
    use crate::app::{History, Machine};
    use crate::ledger::{Session, State};
    use crate::sample::Proc;
    use crate::sessions::SessionFile;

    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    }

    fn proc(pid: u32, parent: Option<u32>, cmd: &str, cpu: f32, mem: u64) -> Proc {
        let cmd: Vec<String> = cmd.split(' ').map(str::to_owned).collect();
        Proc {
            pid,
            parent,
            name: cmd[0].rsplit('/').next().unwrap_or_default().to_owned(),
            cmd,
            cwd: Some("/Users/me/code/orbit".to_owned()),
            cpu,
            mem,
            start_time: now() - 3_600,
            ..Proc::default()
        }
    }

    struct Fake {
        title: &'static str,
        project: &'static str,
        state: (&'static str, Option<&'static str>),
        context: u64,
        parent: Option<&'static str>,
        age_mins: u64,
    }

    /// Made-up agents: two projects, a delegated review, a busy build.
    fn demo_app() -> App {
        let procs = vec![
            proc(
                4101,
                Some(1),
                "claude --model claude-opus-5-5",
                6.2,
                412 * MIB,
            ),
            proc(4130, Some(4101), "node mcp-server-github", 0.4, 96 * MIB),
            proc(4188, Some(4101), "zsh -c cargo build", 0.0, 4 * MIB),
            proc(4190, Some(4188), "cargo build", 2.1, 88 * MIB),
            proc(
                4231,
                Some(4190),
                "rustc --crate-name orbit",
                182.4,
                1_310 * MIB,
            ),
            proc(
                4232,
                Some(4190),
                "rustc --crate-name orbit_api",
                97.8,
                760 * MIB,
            ),
            proc(
                5020,
                Some(1),
                "claude --model claude-sonnet-5-5",
                3.1,
                298 * MIB,
            ),
            proc(5044, Some(5020), "rg TODO src", 11.5, 22 * MIB),
            proc(
                6311,
                Some(1),
                "claude --model claude-opus-5-5",
                1.2,
                356 * MIB,
            ),
            proc(6340, Some(6311), "node vitest run", 64.0, 540 * MIB),
            proc(
                6342,
                Some(6311),
                "node mcp-server-playwright",
                0.8,
                120 * MIB,
            ),
            proc(7002, Some(1), "codex", 0.6, 64 * MIB),
            proc(
                7801,
                Some(1),
                "claude --model claude-haiku-5-5",
                0.1,
                180 * MIB,
            ),
        ];
        let fakes: HashMap<u32, (&str, Fake)> = HashMap::from([
            (
                4101,
                (
                    "s1",
                    Fake {
                        title: "Add rate limiting to the API",
                        project: "orbit",
                        state: ("tool", Some("Bash")),
                        context: 61,
                        parent: None,
                        age_mins: 95,
                    },
                ),
            ),
            (
                5020,
                (
                    "s2",
                    Fake {
                        title: "Review the rate limiter",
                        project: "orbit",
                        state: ("thinking", None),
                        context: 22,
                        parent: Some("s1"),
                        age_mins: 12,
                    },
                ),
            ),
            (
                6311,
                (
                    "s3",
                    Fake {
                        title: "Fix flaky checkout test",
                        project: "webshop",
                        state: ("wait", Some("Edit")),
                        context: 38,
                        parent: None,
                        age_mins: 41,
                    },
                ),
            ),
            (
                7801,
                (
                    "s4",
                    Fake {
                        title: "Draft release notes",
                        project: "docs-site",
                        state: ("you", None),
                        context: 9,
                        parent: None,
                        age_mins: 230,
                    },
                ),
            ),
        ]);
        let mut agents = agents::collect(&procs, |process| {
            let Some((id, fake)) = fakes.get(&process.pid) else {
                return Identity::default();
            };
            let started = now() - fake.age_mins * 60;
            Identity {
                session: Some(SessionFile {
                    session_id: (*id).to_owned(),
                    name: Some(fake.title.to_owned()),
                    started_at: Some(started),
                    ..SessionFile::default()
                }),
                ledger: Some(Session {
                    session_id: (*id).to_owned(),
                    project: Some(fake.project.to_owned()),
                    state: Some(State {
                        kind: Some(fake.state.0.to_owned()),
                        tool: fake.state.1.map(str::to_owned),
                    }),
                    window: Some(200_000),
                    context: Some(fake.context * 2_000),
                    requests: Some(fake.age_mins * 3),
                    cache_read: Some(0.91),
                    errors: Some(0),
                    parent_session: fake.parent.map(str::to_owned),
                    ..Session::default()
                }),
            }
        });
        // The codex agent has no session file: it is named from its folder.
        for agent in &mut agents {
            if agent.kind == "codex" {
                agent.project = "webshop".to_owned();
                agent.title = "(outside T3) webshop".to_owned();
            }
        }

        let history = agents
            .iter()
            .map(|agent| {
                let mut history = History::default();
                for i in 0..300u64 {
                    let wave = ((i as f64) / 9.0).sin().abs() * 0.6 + 0.4;
                    let ramp = (i as f64 / 300.0).min(1.0);
                    history
                        .cpu
                        .push_back((f64::from(agent.cpu) * wave * ramp) as u64);
                    history.mem_mib.push_back(
                        ((agent.mem / MIB) as f64 * (0.5 + 0.35 * ramp + 0.15 * wave)) as u64,
                    );
                }
                (agent.key.clone(), history)
            })
            .collect();
        App::fixed(
            agents,
            history,
            Machine {
                cores: 12,
                cpu: 41.0,
                used_mem: 23 * GIB,
                total_mem: 36 * GIB,
            },
        )
    }

    fn hex(color: Color, fallback: &'static str) -> &'static str {
        match color {
            Color::Black => "#0d1117",
            Color::Red | Color::LightRed => "#ff7b72",
            Color::Green | Color::LightGreen => "#3fb950",
            Color::Yellow | Color::LightYellow => "#d29922",
            Color::Blue | Color::LightBlue => "#58a6ff",
            Color::Magenta | Color::LightMagenta => "#bc8cff",
            Color::Cyan | Color::LightCyan => "#39c5cf",
            Color::Gray => "#b1bac4",
            Color::DarkGray => "#6e7681",
            Color::White => "#f0f6fc",
            _ => fallback,
        }
    }

    fn escape(text: &str) -> String {
        text.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    /// An open SVG element for a lower block (`▁` to `█`) or a vertical
    /// line, else `None`.
    fn shape(symbol: &str, left: f64, top: f64, w: f64, h: f64) -> Option<String> {
        let c = symbol.chars().next()?;
        if c == '│' {
            return Some(format!(
                "<rect x=\"{:.1}\" y=\"{top}\" width=\"1.2\" height=\"{h}\"",
                left + w / 2.0 - 0.6
            ));
        }
        let eighths = match c {
            '▁'..='█' => f64::from(c as u32 - '▁' as u32 + 1),
            _ => return None,
        };
        let height = h * eighths / 8.0;
        Some(format!(
            "<rect x=\"{left:.1}\" y=\"{:.1}\" width=\"{w}\" height=\"{height:.1}\"",
            top + h - height
        ))
    }

    /// Draws the buffer as an SVG: one background rect and one text run per
    /// stretch of cells with the same style.
    fn to_svg(buffer: &Buffer) -> String {
        const FG: &str = "#c9d1d9";
        const BG: &str = "#0d1117";
        const W: f64 = 8.4;
        const H: f64 = 18.0;
        let area = buffer.area;
        let mut svg = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\" \
             font-family=\"SFMono-Regular, Menlo, Consolas, 'DejaVu Sans Mono', monospace\" font-size=\"14\" text-rendering=\"geometricPrecision\">\n\
             <rect width=\"100%\" height=\"100%\" rx=\"8\" fill=\"{BG}\"/>\n",
            w = f64::from(area.width) * W + 24.0,
            h = f64::from(area.height) * H + 24.0,
        );
        for y in 0..area.height {
            let top = 12.0 + f64::from(y) * H;
            let mut x = 0;
            while x < area.width {
                let cell = &buffer[(x, y)];
                let (mut fg, mut bg) = (hex(cell.fg, FG), hex(cell.bg, BG));
                if cell.modifier.contains(Modifier::REVERSED) {
                    (fg, bg) = (bg, fg);
                }
                let left = 12.0 + f64::from(x) * W;
                // Block and vertical line glyphs leave gaps between lines in
                // most fonts, so draw them as shapes.
                if let Some(shape) = shape(cell.symbol(), left, top, W, H) {
                    if bg != BG {
                        let _ = writeln!(
                            svg,
                            "<rect x=\"{left:.1}\" y=\"{top}\" width=\"{W}\" height=\"{H}\" fill=\"{bg}\"/>"
                        );
                    }
                    let _ = writeln!(
                        svg,
                        "{shape} fill=\"{fg}\" shape-rendering=\"crispEdges\"/>"
                    );
                    x += 1;
                    continue;
                }
                let style = (cell.fg, cell.bg, cell.modifier);
                let start = x;
                let mut text = String::new();
                while x < area.width {
                    let next = &buffer[(x, y)];
                    if (next.fg, next.bg, next.modifier) != style
                        || shape(next.symbol(), 0.0, 0.0, W, H).is_some()
                    {
                        break;
                    }
                    text.push_str(next.symbol());
                    x += 1;
                }
                let width = f64::from(x - start) * W;
                if bg != BG {
                    let _ = writeln!(
                        svg,
                        "<rect x=\"{left:.1}\" y=\"{top}\" width=\"{width:.1}\" height=\"{H}\" fill=\"{bg}\"/>"
                    );
                }
                if text.trim().is_empty() {
                    continue;
                }
                let mut attrs = format!("fill=\"{fg}\"");
                if cell.modifier.contains(Modifier::BOLD) {
                    attrs.push_str(" font-weight=\"bold\"");
                }
                if cell.modifier.contains(Modifier::UNDERLINED) {
                    attrs.push_str(" text-decoration=\"underline\"");
                }
                let _ = writeln!(
                    svg,
                    "<text x=\"{left:.1}\" y=\"{:.1}\" textLength=\"{width:.1}\" lengthAdjust=\"spacingAndGlyphs\" xml:space=\"preserve\" {attrs}>{}</text>",
                    top + 13.5,
                    escape(&text)
                );
            }
        }
        svg.push_str("</svg>\n");
        svg
    }

    /// Writes `docs/screenshot.svg` from made-up agents, for the README.
    /// Run with `cargo test screenshot -- --ignored`.
    #[test]
    #[ignore]
    fn screenshot() {
        let mut app = demo_app();
        let mut terminal = Terminal::new(TestBackend::new(124, 26)).expect("terminal");
        terminal.draw(|frame| draw(frame, &mut app)).expect("draw");
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/screenshot.svg");
        std::fs::create_dir_all(std::path::Path::new(path).parent().expect("docs dir"))
            .expect("mkdir");
        std::fs::write(path, to_svg(terminal.backend().buffer())).expect("write");
    }
}
