//! Drawing: a header with the clock and machine meters, the agent table,
//! the selected agent's process tree and its CPU and memory graphs.

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::prelude::*;
use ratatui::widgets::{
    Block, BorderType, Cell, HighlightSpacing, Paragraph, Row, Table, TableState,
};

use crate::agents::{AgentKey, Member};
use crate::app::App;
use crate::{filter, theme, time};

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
    } else if secs >= 60 {
        format!("{mins}m")
    } else {
        format!("{secs}s")
    }
}

fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

/// CPU load as a heat ratio: full red at one whole core.
fn cpu_heat(cpu: f32) -> f64 {
    f64::from(cpu) / 100.0
}

/// A glyph and color for a state from ai-ledger or the session file,
/// chosen by its first word.
fn state_look(state: &str) -> (&'static str, Style) {
    match state.split(' ').next().unwrap_or_default() {
        // ai-ledger's `wait` is a likely approval wait.
        "wait" => ("◆ ", fg(theme::wait()).bold()),
        "tool" => ("▶ ", fg(theme::good())),
        "thinking" | "busy" => ("● ", fg(theme::good())),
        // ai-ledger's `you` is the user's turn.
        "idle" | "you" | "ended" => ("○ ", fg(theme::dim())),
        "" => ("", Style::new()),
        _ => ("· ", fg(theme::title())),
    }
}

/// A rounded panel with its title in the top border.
fn panel<'a>(title: impl Into<Line<'a>>) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(theme::border()))
        .title_top(title)
}

fn heading(text: impl Into<String>) -> Span<'static> {
    Span::styled(format!(" {} ", text.into()), fg(theme::title()).bold())
}

/// A border label whose first part is a key: ` s ort: cpu `.
fn hint(key: &str, rest: impl Into<String>, on: bool) -> Line<'static> {
    Line::from(vec![
        Span::raw(" "),
        Span::styled(key.to_owned(), fg(theme::hotkey()).bold()),
        Span::styled(
            rest.into(),
            if on {
                fg(theme::accent()).bold()
            } else {
                fg(theme::dim())
            },
        ),
        Span::raw(" "),
    ])
}

/// `▰▰▰▱▱` filled by `ratio`, each segment colored by its own height.
fn segments(cells: usize, ratio: f64, on: &str, off: &str, stale: bool) -> Vec<Span<'static>> {
    let filled = (ratio.clamp(0.0, 1.0) * cells as f64).round() as usize;
    (0..cells)
        .map(|i| {
            if i < filled {
                let color = if stale {
                    theme::dim()
                } else {
                    theme::heat((i + 1) as f64 / cells as f64)
                };
                Span::styled(on.to_owned(), fg(color))
            } else {
                Span::styled(off.to_owned(), fg(theme::border()))
            }
        })
        .collect()
}

/// A five-segment CPU meter and the figure, eleven columns wide.
fn cpu_cell(cpu: f32) -> Line<'static> {
    let mut spans = segments(5, cpu_heat(cpu), "▰", "▱", false);
    let mut style = fg(theme::heat(cpu_heat(cpu)));
    if cpu >= 100.0 {
        style = style.bold();
    }
    spans.push(Span::styled(format!(" {cpu:>5.1}"), style));
    Line::from(spans)
}

/// A machine meter: the agents' share bright, the rest of the machine's
/// use dim, free space as dots.
fn split_meter(
    width: usize,
    agents: f64,
    used: f64,
    color: fn(f64) -> Color,
) -> Vec<Span<'static>> {
    let cells = |ratio: f64| (ratio.clamp(0.0, 1.0) * width as f64).round() as usize;
    let (mine, all) = (cells(agents), cells(used.max(agents)));
    (0..width)
        .map(|i| {
            if i < mine {
                Span::styled("█", fg(color((i + 1) as f64 / width as f64)))
            } else if i < all {
                Span::styled("▒", fg(theme::dim()))
            } else {
                Span::styled("·", fg(theme::border()))
            }
        })
        .collect()
}

/// One line: `name ███▒▒····· value`, the meter filling what is left.
fn meter_line(
    name: &str,
    width: u16,
    agents: f64,
    used: f64,
    color: fn(f64) -> Color,
    label: Vec<Span<'static>>,
) -> Line<'static> {
    let label_width: usize = label.iter().map(Span::width).sum();
    let bar = (width as usize).saturating_sub(name.len() + 2 + label_width);
    let mut spans = vec![Span::styled(format!("{name} "), fg(theme::title()).bold())];
    spans.extend(split_meter(bar, agents, used, color));
    spans.push(Span::raw(" "));
    spans.extend(label);
    Line::from(spans)
}

/// Braille dot bits for 0 to 4 filled dots from the bottom, left column
/// then right column.
const LEFT_DOTS: [u8; 5] = [0, 0x40, 0x44, 0x46, 0x47];
const RIGHT_DOTS: [u8; 5] = [0, 0x80, 0xa0, 0xb0, 0xb8];

/// Dots filled for `value` out of `dots`, at least one when above zero.
fn dot_level(value: u64, max: u64, dots: usize) -> usize {
    if value == 0 {
        return 0;
    }
    ((value as f64 / max.max(1) as f64 * dots as f64).round() as usize).clamp(1, dots)
}

/// The braille cell for two samples' dot levels, within the 4-dot band
/// that starts `base` dots up.
fn braille(left: usize, right: usize, base: usize) -> Option<char> {
    let band = |level: usize| level.saturating_sub(base).min(4);
    let bits = LEFT_DOTS[band(left)] | RIGHT_DOTS[band(right)];
    (bits != 0).then(|| char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' '))
}

/// The newest samples, two per column, newest at the right.
fn tail(values: &VecDeque<u64>, columns: usize) -> Vec<u64> {
    values
        .iter()
        .skip(values.len().saturating_sub(columns * 2))
        .copied()
        .collect()
}

/// A one-row braille graph of recent CPU, `columns` cells wide.
fn trend(values: &VecDeque<u64>, columns: usize, cpu: f32) -> Line<'static> {
    let samples = tail(values, columns);
    let max = samples.iter().max().copied().unwrap_or(0).max(100);
    let pad = columns * 2 - samples.len();
    let color = if cpu > 0.0 {
        theme::heat(cpu_heat(cpu))
    } else {
        theme::dim()
    };
    let level = |i: usize| {
        i.checked_sub(pad)
            .map_or(0, |i| dot_level(samples[i], max, 4))
    };
    let text: String = (0..columns)
        .map(|column| braille(level(column * 2), level(column * 2 + 1), 0).unwrap_or('⣀'))
        .collect();
    Line::styled(text, fg(color))
}

/// A braille area graph filling `area`, each row colored by its height.
fn graph(buf: &mut Buffer, area: Rect, samples: &[u64], max: u64, color: fn(f64) -> Color) {
    let (width, height) = (area.width as usize, area.height as usize);
    if width == 0 || height == 0 {
        return;
    }
    let samples = &samples[samples.len().saturating_sub(width * 2)..];
    let pad = width * 2 - samples.len();
    let level = |i: usize| {
        i.checked_sub(pad)
            .map_or(0, |i| dot_level(samples[i], max, height * 4))
    };
    for row in 0..height {
        let style = fg(color((row as f64 + 0.5) / height as f64));
        let y = area.bottom() - 1 - row as u16;
        for column in 0..width {
            if let Some(dots) = braille(level(column * 2), level(column * 2 + 1), row * 4) {
                buf[(area.x + column as u16, y)]
                    .set_char(dots)
                    .set_style(style);
            }
        }
    }
}

/// Tree guides for each member, in display order: `├─`, `└─` and `│`
/// under ancestors that have later siblings.
fn guides(members: &[&Member]) -> Vec<String> {
    (0..members.len())
        .map(|i| {
            let depth = members[i].depth;
            // A later member at `level` before any shallower one means the
            // branch at `level` continues below this row.
            let continues = |level: usize| {
                members[i + 1..]
                    .iter()
                    .take_while(|later| later.depth >= level)
                    .any(|later| later.depth == level)
            };
            let mut guide = String::new();
            for level in 1..depth {
                guide.push_str(if continues(level) { "│ " } else { "  " });
            }
            if depth > 0 {
                guide.push_str(if continues(depth) { "├─" } else { "└─" });
            }
            guide
        })
        .collect()
}

fn draw_header(frame: &mut Frame, app: &App, area: Rect, now: u64) {
    let cores = app.machine.cores.max(1);
    let agent_cpu: f32 = app.agents.iter().map(|agent| agent.cpu).sum();
    let agent_mem: u64 = app.agents.iter().map(|agent| agent.mem).sum();
    let agent_procs: usize = app.agents.iter().map(|agent| agent.members.len()).sum();
    let total_mem = app.machine.total_mem.max(1);
    let agent_count = app
        .agents
        .iter()
        .filter(|agent| agent.key != AgentKey::Orphans)
        .count();
    let number = |text: String| Span::styled(text, fg(theme::title()).bold());
    let text = |text: &str| Span::styled(text.to_owned(), fg(theme::dim()));
    let cpu_share = f64::from(agent_cpu) / cores as f64;
    let mem_share = agent_mem as f64 * 100.0 / total_mem as f64;
    let summary = Line::from(vec![
        Span::raw(" "),
        number(agent_count.to_string()),
        text(" agents · "),
        number(agent_procs.to_string()),
        text(" processes · agents use "),
        Span::styled(
            format!("{cpu_share:.0}%"),
            fg(theme::heat(cpu_share / 100.0)).bold(),
        ),
        text(" of "),
        number(cores.to_string()),
        text(" cores and "),
        Span::styled(
            fmt_mem(agent_mem),
            fg(theme::cool(mem_share / 100.0)).bold(),
        ),
        text(format!(" ({mem_share:.0}% of RAM)").as_str()),
    ]);
    let ledger = if app.ledger_state.unreachable() {
        Span::styled("○ ai-ledger not running ", fg(theme::dim()))
    } else if app.ledger_state.stale() {
        Span::styled("◌ ai-ledger stale ", fg(theme::warn()))
    } else if app.ledger_state.answered {
        Span::styled("● ai-ledger live ", fg(theme::good()))
    } else {
        Span::raw("")
    };

    let block = panel(heading("herdview").fg(theme::accent()))
        .title_top(
            Line::styled(format!(" {} ", time::clock(now)), fg(theme::title()).bold()).centered(),
        )
        .title_top(
            Line::styled(
                format!(" {}ms ", crate::REFRESH.as_millis()),
                fg(theme::dim()),
            )
            .right_aligned(),
        );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [summary_area, meters_area] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(inner);
    let [summary_left, summary_right] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(ledger.width() as u16),
    ])
    .areas(summary_area);
    frame.render_widget(summary, summary_left);
    frame.render_widget(ledger, summary_right);

    let [cpu_area, mem_area] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
        .spacing(3)
        .areas(meters_area);
    let used_mem = app.machine.used_mem;
    let machine_cpu = f64::from(app.machine.cpu);
    frame.render_widget(
        meter_line(
            " CPU",
            cpu_area.width,
            cpu_share / 100.0,
            machine_cpu / 100.0,
            theme::heat,
            vec![
                Span::styled(format!("{machine_cpu:>3.0}%"), fg(theme::title()).bold()),
                Span::styled(format!("  agents {cpu_share:.0}%"), fg(theme::dim())),
            ],
        ),
        cpu_area,
    );
    frame.render_widget(
        meter_line(
            "MEM",
            mem_area.width,
            mem_share / 100.0,
            used_mem as f64 / total_mem as f64,
            theme::cool,
            vec![
                Span::styled(
                    format!("{}/{}", fmt_mem(used_mem), fmt_mem(total_mem)),
                    fg(theme::title()).bold(),
                ),
                Span::styled(
                    format!("  agents {} ", fmt_mem(agent_mem)),
                    fg(theme::dim()),
                ),
            ],
        ),
        mem_area,
    );
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let prompt = app.kill.is_some() || app.editing_search;
    let [header_area, table_area, detail_area, footer_area] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Fill(1),
        Constraint::Percentage(40),
        Constraint::Length(u16::from(prompt)),
    ])
    .areas(frame.area());

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    draw_header(frame, app, header_area, now);

    let query = app.query();
    // Ctx shows only when ai-ledger knows at least one agent.
    let ledger_columns = app.agents.iter().any(|agent| agent.ledger.is_some());
    let mut header = vec![
        "Thread", "State", "Project", "Agent", "Procs", "CPU%", "Trend", "Memory",
    ];
    let mut widths = vec![
        Constraint::Fill(3),
        Constraint::Length(14),
        Constraint::Fill(1),
        Constraint::Length(20),
        Constraint::Length(5),
        Constraint::Length(11),
        Constraint::Length(8),
        Constraint::Length(7),
    ];
    if ledger_columns {
        header.push("Ctx");
        widths.push(Constraint::Length(10));
    }
    header.push("Age");
    widths.push(Constraint::Length(6));
    let stale = app.ledger_state.stale();
    if !query.is_empty() {
        header.push("Matches");
        widths.push(Constraint::Fill(2));
    }
    let header = Row::new(header).style(fg(theme::title()).bold());
    let no_history = VecDeque::new();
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
        // Rows shown only for a matching descendant stay gray.
        let paint = |color: Color| {
            if row.context {
                fg(theme::dim())
            } else {
                fg(color)
            }
        };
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
        let mut title = vec![
            Span::styled(indent, fg(theme::dim())),
            Span::styled(marker, fg(theme::accent())),
            Span::styled(agent.title.clone(), paint(theme::title())),
        ];
        if row.collapsed {
            title.push(Span::styled(
                format!(" (+{})", row.hidden.len()),
                fg(theme::dim()),
            ));
        }
        let model = agent.model.trim_start_matches("claude-");
        let state = agent.state().unwrap_or_default();
        let (glyph, state_style) = state_look(&state);
        let state_style = if row.context {
            paint(theme::dim())
        } else {
            state_style
        };
        let mut cells = vec![
            Cell::from(Line::from(title)),
            Cell::from(format!("{glyph}{state}")).style(state_style),
            Cell::from(agent.project.clone()).style(paint(theme::project(&agent.project))),
            Cell::from(Line::from(vec![
                Span::styled(agent.kind, paint(theme::kind(agent.kind)).bold()),
                Span::styled(
                    if model.is_empty() {
                        String::new()
                    } else {
                        format!(" {model}")
                    },
                    paint(theme::title()),
                ),
            ])),
            Cell::from(Text::from(procs.to_string()).right_aligned()).style(fg(theme::dim())),
            Cell::from(cpu_cell(cpu)),
            Cell::from(trend(
                app.history.get(&agent.key).map_or(&no_history, |h| &h.cpu),
                8,
                cpu,
            )),
            Cell::from(Text::from(fmt_mem(mem)).right_aligned()).style(paint(theme::title())),
        ];
        if ledger_columns {
            let ctx = agent.ledger.as_ref().and_then(|l| l.context_percent());
            cells.push(Cell::from(ctx.map_or_else(Line::default, |percent| {
                let mut spans = segments(5, percent as f64 / 100.0, "■", "·", stale);
                let color = if stale {
                    theme::dim()
                } else {
                    theme::heat(percent as f64 / 100.0)
                };
                spans.push(Span::styled(format!(" {percent:>3}%"), fg(color)));
                Line::from(spans)
            })));
        }
        cells.push(
            Cell::from(Text::from(fmt_duration(now.saturating_sub(agent.since))).right_aligned())
                .style(fg(theme::dim())),
        );
        if !query.is_empty() {
            cells.push(Cell::from(filter::summarize(hits)).style(fg(theme::warn())));
        }
        Row::new(cells)
    });

    let mut block = panel(heading("agents"))
        .title_top(hint("/", " search", !query.is_empty()).right_aligned())
        .title_top(
            hint(
                "p",
                format!("roject: {}", app.project.as_deref().unwrap_or("all")),
                app.project.is_some(),
            )
            .right_aligned(),
        )
        .title_top(hint("s", format!("ort: {}", app.sort.label()), true).right_aligned())
        .title_top(hint("f", "ollow", app.follow_top).right_aligned());
    if !query.is_empty() {
        block = block.title_top(Line::styled(
            format!(
                " filter \"{}\": {} of {} ",
                app.search.trim(),
                app.match_count(),
                app.agents.len()
            ),
            fg(theme::warn()).bold(),
        ));
    }
    let mut keys = vec![hint("↑↓", " select", false), hint("↵", " fold", false)];
    if !query.is_empty() {
        keys.push(hint("m", " matches only", app.matches_only));
    }
    if !query.is_empty() || app.project.is_some() {
        keys.push(hint("Esc", " clear", false));
    }
    keys.extend([hint("x", " terminate", false), hint("q", " quit", false)]);
    for key in keys {
        block = block.title_bottom(key);
    }
    let mut position = vec![];
    if !app.status.is_empty() {
        position.push(Span::styled(format!(" {} ", app.status), fg(theme::warn())));
    }
    if let Some(selected) = app.table.selected().filter(|_| !app.view.is_empty()) {
        position.push(Span::styled(
            format!(" {}/{} ", selected + 1, app.view.len()),
            fg(theme::title()),
        ));
    }
    block = block.title_bottom(Line::from(position).right_aligned());

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(theme::selected())
        .highlight_symbol(Span::styled("▌", fg(theme::accent())))
        .highlight_spacing(HighlightSpacing::Always)
        .block(block);
    frame.render_stateful_widget(table, table_area, &mut app.table);
    app.table_area = table_area;

    // Another agent's process tree starts at its top.
    if app.tree_scroll.0 != app.selected {
        app.tree_scroll = (app.selected.clone(), 0);
    }
    let (tree_area, scroll) = draw_detail(frame, app, detail_area, app.tree_scroll.1);
    app.tree_area = tree_area;
    app.tree_scroll.1 = scroll;

    if let Some(target) = &app.kill {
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
        frame.render_widget(
            Line::styled(prompt, Style::new().white().on_red().bold()),
            footer_area,
        );
    } else if app.editing_search {
        let mut line = vec![
            Span::styled(" /", fg(theme::hotkey()).bold()),
            Span::styled(app.search.clone(), fg(theme::title())),
            Span::styled("█", fg(theme::accent())),
            Span::raw("  "),
        ];
        line.extend(hint("Enter", " keep filter", false).spans);
        line.extend(hint("Esc", " clear", false).spans);
        frame.render_widget(Line::from(line), footer_area);
    }
}

/// ai-ledger's figures for the process panel's bottom border.
fn ledger_strip(ledger: &crate::ledger::Session) -> Vec<Line<'static>> {
    let label = |spans: Vec<Span<'static>>| {
        let mut line = vec![Span::raw(" ")];
        line.extend(spans);
        line.push(Span::raw(" "));
        Line::from(line)
    };
    let mut strip = Vec::new();
    if let Some(requests) = ledger.requests {
        strip.push(label(vec![
            Span::styled(requests.to_string(), fg(theme::title()).bold()),
            Span::styled(" reqs", fg(theme::dim())),
        ]));
    }
    if let Some(cost) = ledger.cost {
        strip.push(label(vec![Span::styled(
            format!("${cost:.2}"),
            fg(theme::warn()).bold(),
        )]));
    }
    if let Some(errors) = ledger.errors {
        let color = if errors > 0 {
            theme::bad()
        } else {
            theme::dim()
        };
        strip.push(label(vec![Span::styled(
            format!("{errors} errors"),
            fg(color).bold(),
        )]));
    }
    if let Some(ratio) = ledger.cache_read {
        strip.push(label(vec![
            Span::styled("cache ", fg(theme::dim())),
            Span::styled(format!("{:.0}%", ratio * 100.0), fg(theme::cool(ratio))),
        ]));
    }
    strip.push(label(vec![
        Span::styled("tool ", fg(theme::dim())),
        Span::styled(ledger.tool().unwrap_or("—").to_owned(), fg(theme::accent())),
    ]));
    strip
}

/// Draws the process tree from row `scroll` and the graphs. Returns the
/// tree's area and its scroll, kept within the rows.
fn draw_detail(frame: &mut Frame, app: &App, area: Rect, scroll: usize) -> (Rect, usize) {
    let Some(agent) = app.selected_agent() else {
        frame.render_widget(
            Paragraph::new(" No claude or codex processes running.")
                .style(fg(theme::dim()))
                .block(panel(heading("processes"))),
            area,
        );
        return (Rect::default(), 0);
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
    let members: Vec<&Member> = shown.iter().map(|&i| &agent.members[i]).collect();
    // Rows fit inside the borders, below the header.
    let visible = usize::from(tree_area.height.saturating_sub(3));
    let scroll = scroll.min(shown.len().saturating_sub(visible));
    let guides = guides(&members);
    let rows = shown.iter().zip(guides).map(|(&i, guide)| {
        let member = &agent.members[i];
        let name_style = if matched.contains(&i) {
            fg(theme::warn()).bold()
        } else if member.depth == 0 {
            fg(theme::kind(agent.kind)).bold()
        } else {
            fg(theme::title()).bold()
        };
        let args = member.cmd.split_once(' ').map_or("", |(_, args)| args);
        Row::new(vec![
            Cell::from(Line::from(vec![
                Span::styled(guide, fg(theme::dim())),
                Span::styled(member.name.clone(), name_style),
                Span::styled(format!(" {args}"), fg(theme::dim())),
            ])),
            Cell::from(Text::from(member.pid.to_string()).right_aligned()).style(fg(theme::dim())),
            Cell::from(cpu_cell(member.cpu)),
            Cell::from(Text::from(fmt_mem(member.mem)).right_aligned()).style(fg(theme::title())),
        ])
    });
    let mut block = panel(heading("processes")).title_top(Line::styled(
        format!(
            " {}{} ",
            agent.title,
            if only { " · matches only" } else { "" }
        ),
        fg(theme::dim()),
    ));
    if let Some(ledger) = &agent.ledger {
        for label in ledger_strip(ledger) {
            block = block.title_bottom(label);
        }
    }
    if shown.len() > visible {
        block = block.title_bottom(
            Line::styled(
                format!(
                    " {}-{}/{} ",
                    scroll + 1,
                    (scroll + visible).min(shown.len()),
                    shown.len()
                ),
                fg(theme::title()),
            )
            .right_aligned(),
        );
    }
    let tree = Table::new(
        rows,
        [
            Constraint::Fill(1),
            Constraint::Length(7),
            Constraint::Length(11),
            Constraint::Length(7),
        ],
    )
    .header(Row::new(["Process", "PID", "CPU%", "Memory"]).style(fg(theme::title()).bold()))
    .block(block);
    frame.render_stateful_widget(
        tree,
        tree_area,
        &mut TableState::default().with_offset(scroll),
    );

    let [cpu_area, mem_area] =
        Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
            .areas(charts_area);
    let Some(history) = app.history.get(&agent.key) else {
        return (tree_area, scroll);
    };
    let columns = charts_area.width.saturating_sub(2) as usize;
    let cpu = tail(&history.cpu, columns);
    let mem = tail(&history.mem_mib, columns);
    let cpu_peak = cpu.iter().max().copied().unwrap_or(0);
    let mem_peak = mem.iter().max().copied().unwrap_or(0);
    let cpu_avg = cpu.iter().sum::<u64>() / (cpu.len().max(1) as u64);
    let span = Span::styled(
        format!(
            "−{}",
            fmt_duration(cpu.len() as u64 * crate::REFRESH.as_secs())
        ),
        fg(theme::dim()),
    );
    let chart = |name: &str, value: Span<'static>, peak: String, middle: Line<'static>| {
        panel(Line::from(vec![heading(name), value, Span::raw(" ")]))
            .title_top(
                Line::from(vec![
                    Span::styled(" peak ", fg(theme::dim())),
                    Span::styled(peak, fg(theme::title()).bold()),
                    Span::raw(" "),
                ])
                .right_aligned(),
            )
            .title_bottom(Line::from(vec![
                Span::raw(" "),
                span.clone(),
                Span::raw(" "),
            ]))
            .title_bottom(middle.centered())
            .title_bottom(Line::styled(" now ", fg(theme::dim())).right_aligned())
    };

    let cpu_block = chart(
        "cpu",
        Span::styled(
            format!("{:.0}%", agent.cpu),
            fg(theme::heat(cpu_heat(agent.cpu))).bold(),
        ),
        format!("{cpu_peak}%"),
        Line::from(vec![
            Span::styled(" avg ", fg(theme::dim())),
            Span::styled(format!("{cpu_avg}% "), fg(theme::title())),
        ]),
    );
    let inner = cpu_block.inner(cpu_area);
    frame.render_widget(cpu_block, cpu_area);
    graph(
        frame.buffer_mut(),
        inner,
        &cpu,
        cpu_peak.max(100),
        theme::heat,
    );

    let mem_block = chart(
        "mem",
        Span::styled(fmt_mem(agent.mem), fg(theme::cool(1.0)).bold()),
        fmt_mem(mem_peak * 1024 * 1024),
        Line::default(),
    );
    let inner = mem_block.inner(mem_area);
    frame.render_widget(mem_block, mem_area);
    // Memory moves little, so the graph starts as far below the lowest
    // sample as that is below the peak, which keeps changes visible.
    let mem_low = mem.iter().min().copied().unwrap_or(0);
    let floor = mem_low.saturating_sub(mem_peak - mem_low);
    let mem: Vec<u64> = mem.iter().map(|value| value - floor).collect();
    graph(
        frame.buffer_mut(),
        inner,
        &mem,
        (mem_peak - floor).max(1),
        theme::cool,
    );
    (tree_area, scroll)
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
                threads: Vec::new(),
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

    fn hex(color: Color, fallback: &'static str) -> String {
        match color {
            Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            Color::Black => "#0d1117".to_owned(),
            Color::Red | Color::LightRed => "#ff7b72".to_owned(),
            Color::Green | Color::LightGreen => "#3fb950".to_owned(),
            Color::Yellow | Color::LightYellow => "#d29922".to_owned(),
            Color::Blue | Color::LightBlue => "#58a6ff".to_owned(),
            Color::Magenta | Color::LightMagenta => "#bc8cff".to_owned(),
            Color::Cyan | Color::LightCyan => "#39c5cf".to_owned(),
            Color::Gray => "#b1bac4".to_owned(),
            Color::DarkGray => "#6e7681".to_owned(),
            Color::White => "#f0f6fc".to_owned(),
            _ => fallback.to_owned(),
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

    #[test]
    fn draws_at_any_size() {
        let mut app = demo_app();
        for (width, height) in [(1, 1), (20, 6), (60, 12), (80, 24), (200, 60)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
            terminal.draw(|frame| draw(frame, &mut app)).expect("draw");
        }
    }

    fn find(buffer: &Buffer, symbol: &str) -> (u16, u16) {
        let area = buffer.area;
        (0..area.height)
            .flat_map(|y| (0..area.width).map(move |x| (x, y)))
            .find(|&(x, y)| buffer[(x, y)].symbol() == symbol)
            .expect("symbol on screen")
    }

    #[test]
    fn clicks_select_rows_and_fold_markers() {
        let mut app = demo_app();
        let mut terminal = Terminal::new(TestBackend::new(124, 26)).expect("terminal");
        terminal.draw(|frame| draw(frame, &mut app)).expect("draw");
        let (x, y) = find(terminal.backend().buffer(), "▾");

        app.click(x + 20, y + 1);
        assert_eq!(app.table.selected(), Some(1));
        assert!(app.collapsed.is_empty());

        app.click(x, y);
        assert_eq!(app.table.selected(), Some(0));
        assert_eq!(app.collapsed.len(), 1);
    }

    #[test]
    fn wheel_scrolls_the_panel_under_the_pointer() {
        let mut app = demo_app();
        let mut terminal = Terminal::new(TestBackend::new(124, 20)).expect("terminal");
        terminal.draw(|frame| draw(frame, &mut app)).expect("draw");
        let tree = app.tree_area;
        app.scroll(tree.x + 2, tree.y + 2, 10);
        terminal.draw(|frame| draw(frame, &mut app)).expect("draw");
        // The scroll stops once the last of the six processes shows.
        let visible = usize::from(tree.height - 3);
        assert!(visible < 6);
        assert_eq!(app.tree_scroll.1, 6 - visible);
        assert_eq!(app.table.selected(), Some(0));

        let table = app.table_area;
        app.scroll(table.x + 2, table.y + 2, 1);
        assert_eq!(app.table.selected(), Some(1));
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
