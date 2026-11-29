//! agent-top: live CPU and memory per coding agent, grouped by T3 thread.

mod agents;
mod t3;

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Cell, Gauge, Paragraph, Row, Sparkline, Table, TableState};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};

use agents::Agent;
use t3::Titles;

const REFRESH: Duration = Duration::from_secs(2);
const HISTORY: usize = 300;

#[derive(Clone, Copy)]
enum SortBy {
    Cpu,
    Mem,
    Procs,
    Title,
}

impl SortBy {
    fn next(self) -> Self {
        match self {
            Self::Cpu => Self::Mem,
            Self::Mem => Self::Procs,
            Self::Procs => Self::Title,
            Self::Title => Self::Cpu,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Mem => "memory",
            Self::Procs => "processes",
            Self::Title => "title",
        }
    }
}

#[derive(Default)]
struct History {
    cpu: VecDeque<u64>,
    mem_mib: VecDeque<u64>,
}

struct App {
    sys: System,
    titles: Titles,
    agents: Vec<Agent>,
    history: HashMap<Pid, History>,
    table: TableState,
    selected: Option<Pid>,
    sort: SortBy,
    confirm_kill: bool,
    status: String,
}

fn refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_cpu()
        .with_memory()
        .with_cmd(UpdateKind::OnlyIfNotSet)
        .with_environ(UpdateKind::OnlyIfNotSet)
        .with_cwd(UpdateKind::OnlyIfNotSet)
}

impl App {
    fn new() -> anyhow::Result<Self> {
        let mut sys = System::new()?;
        // CPU usage is a delta, so take a baseline sample first.
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
        sys.refresh_cpu_usage();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(500)));
        let mut app = Self {
            sys,
            titles: Titles::open(),
            agents: Vec::new(),
            history: HashMap::new(),
            table: TableState::default(),
            selected: None,
            sort: SortBy::Cpu,
            confirm_kill: false,
            status: String::new(),
        };
        app.refresh();
        Ok(app)
    }

    fn refresh(&mut self) {
        self.sys
            .refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.agents = agents::collect(&self.sys, &mut self.titles);

        let live: Vec<Pid> = self.agents.iter().map(|agent| agent.pid).collect();
        self.history.retain(|pid, _| live.contains(pid));
        for agent in &self.agents {
            let history = self.history.entry(agent.pid).or_default();
            history.cpu.push_back(agent.cpu.round() as u64);
            history.mem_mib.push_back(agent.mem / (1024 * 1024));
            if history.cpu.len() > HISTORY {
                history.cpu.pop_front();
                history.mem_mib.pop_front();
            }
        }
        self.sort_agents();
    }

    fn sort_agents(&mut self) {
        match self.sort {
            SortBy::Cpu => self.agents.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
            SortBy::Mem => self.agents.sort_by_key(|a| Reverse(a.mem)),
            SortBy::Procs => self.agents.sort_by_key(|a| Reverse(a.members.len())),
            SortBy::Title => self.agents.sort_by_key(|a| a.title.to_lowercase()),
        }
        // Keep the same agent selected after re-sorting.
        let index = self
            .selected
            .and_then(|pid| self.agents.iter().position(|agent| agent.pid == pid))
            .or(if self.agents.is_empty() {
                None
            } else {
                Some(0)
            });
        self.table.select(index);
        self.selected = index.map(|i| self.agents[i].pid);
    }

    fn move_selection(&mut self, delta: isize) {
        if self.agents.is_empty() {
            return;
        }
        let current = self.table.selected().unwrap_or(0) as isize;
        let index = (current + delta).clamp(0, self.agents.len() as isize - 1) as usize;
        self.table.select(Some(index));
        self.selected = Some(self.agents[index].pid);
    }

    fn selected_agent(&self) -> Option<&Agent> {
        self.selected
            .and_then(|pid| self.agents.iter().find(|agent| agent.pid == pid))
    }

    /// Sends SIGTERM to the agent's processes, children before parents.
    fn terminate_selected(&mut self) {
        let Some(agent) = self.selected_agent() else {
            return;
        };
        let mut sent = 0;
        for member in agent.members.iter().rev() {
            if let Some(process) = self.sys.process(member.pid)
                && process.kill_with(Signal::Term) == Some(true)
            {
                sent += 1;
            }
        }
        self.status = format!(
            "Sent SIGTERM to {sent} of {} processes of “{}”",
            agent.members.len(),
            agent.title
        );
    }
}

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

fn draw(frame: &mut Frame, app: &mut App) {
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
            "  {} agents · {agent_procs} processes · agents use {:.0}% of {cores} cores and {}",
            app.agents.len(),
            agent_cpu / cores as f32,
            fmt_mem(agent_mem),
        )),
    ];
    if !app.titles.available() {
        summary.push(Span::styled(
            "  (T3 state DB not found, no thread titles)",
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
        "Thread", "Project", "Agent", "Procs", "CPU%", "Memory", "Up",
    ])
    .style(Style::new().bold().underlined());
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
            Cell::from(Text::from(fmt_duration(agent.uptime)).right_aligned()),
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
    let Some(history) = app.history.get(&agent.pid) else {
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

fn main() -> anyhow::Result<()> {
    let mut app = App::new()?;
    ratatui::run(|terminal| -> anyhow::Result<()> {
        let mut last_refresh = Instant::now();
        loop {
            terminal.draw(|frame| draw(frame, &mut app))?;
            if event::poll(REFRESH.saturating_sub(last_refresh.elapsed()))?
                && let Event::Key(key) = event::read()?
            {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if app.confirm_kill {
                    app.confirm_kill = false;
                    if key.code == KeyCode::Char('y') {
                        app.terminate_selected();
                    }
                    continue;
                }
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(());
                    }
                    KeyCode::Down | KeyCode::Char('j') => app.move_selection(1),
                    KeyCode::Up | KeyCode::Char('k') => app.move_selection(-1),
                    KeyCode::Char('s') => {
                        app.sort = app.sort.next();
                        app.sort_agents();
                    }
                    KeyCode::Char('x') if app.selected.is_some() => app.confirm_kill = true,
                    _ => {}
                }
            }
            if last_refresh.elapsed() >= REFRESH {
                app.refresh();
                last_refresh = Instant::now();
            }
        }
    })
}
