//! Application state: the sampled process table, agent rows, their history,
//! filtering, nesting, sorting, selection and termination.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::Duration;

use ratatui::layout::{Position, Rect};
use ratatui::widgets::TableState;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};

use crate::agents::{self, Agent, AgentKey, HostedThread, Identity};
use crate::codex;
use crate::filter::{AgentMatch, Query};
use crate::ledger::{Ledger, Snapshot};
use crate::sample;
use crate::sessions;
use crate::tree::{self, ViewRow};

const HISTORY: usize = 300;

#[derive(Clone, Copy)]
pub enum SortBy {
    Cpu,
    Mem,
    Procs,
    Title,
}

impl SortBy {
    pub fn next(self) -> Self {
        match self {
            Self::Cpu => Self::Mem,
            Self::Mem => Self::Procs,
            Self::Procs => Self::Title,
            Self::Title => Self::Cpu,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Mem => "memory",
            Self::Procs => "processes",
            Self::Title => "title",
        }
    }
}

/// Whole-machine figures from the last refresh, for the summary and gauges.
#[derive(Clone, Copy, Default)]
pub struct Machine {
    pub cores: usize,
    /// Percent of all cores.
    pub cpu: f32,
    pub used_mem: u64,
    pub total_mem: u64,
}

#[derive(Default)]
pub struct History {
    pub cpu: VecDeque<u64>,
    pub mem_mib: VecDeque<u64>,
}

pub struct App {
    pub sys: System,
    pub machine: Machine,
    /// Where Claude Code writes its session files.
    sessions_dir: Option<PathBuf>,
    /// Codex's thread names, models and folders.
    codex: codex::Store,
    /// `None` with `--no-ledger`.
    ledger: Option<Ledger>,
    /// ai-ledger's latest answer, read at each refresh.
    pub ledger_state: Snapshot,
    /// The `/api/live` fallback was reported in the status line.
    noted_live_fallback: bool,
    pub agents: Vec<Agent>,
    pub history: HashMap<AgentKey, History>,
    pub table: TableState,
    pub selected: Option<AgentKey>,
    pub sort: SortBy,
    /// Set by `x`, cleared by the next key. Signalled only after `y`.
    pub kill: Option<KillTarget>,
    pub status: String,
    /// Search text as typed. Filters live, also while editing.
    pub search: String,
    /// The footer search prompt has focus.
    pub editing_search: bool,
    /// Show only one project's agents.
    pub project: Option<String>,
    /// Parents whose child threads are folded into their row.
    pub collapsed: HashSet<AgentKey>,
    /// The process tree shows only matches and their ancestors.
    pub matches_only: bool,
    /// Keeps the selection on the first row, the top consumer.
    pub follow_top: bool,
    /// Per agent, parallel to `agents`: `Some` when it passes both filters.
    pub matches: Vec<Option<AgentMatch>>,
    /// The visible table rows, in display order.
    pub view: Vec<ViewRow>,
    /// Where the last draw put the agent table, for mouse clicks and scrolls.
    pub table_area: Rect,
    /// Where the last draw put the process tree.
    pub tree_area: Rect,
    /// The process tree's first shown row, and the agent it belongs to, so
    /// selecting another agent starts at the top.
    pub tree_scroll: (Option<AgentKey>, usize),
}

fn refresh_kind() -> ProcessRefreshKind {
    ProcessRefreshKind::nothing()
        .with_cpu()
        .with_memory()
        .with_cmd(UpdateKind::OnlyIfNotSet)
        .with_environ(UpdateKind::OnlyIfNotSet)
        .with_cwd(UpdateKind::OnlyIfNotSet)
        .with_user(UpdateKind::OnlyIfNotSet)
}

impl App {
    pub fn new(ledger: Option<Ledger>) -> anyhow::Result<Self> {
        let mut sys = System::new()?;
        // CPU usage is a delta, so take a baseline sample first.
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
        sys.refresh_cpu_usage();
        std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(500)));
        let mut app = Self::blank(sys, ledger);
        app.refresh();
        Ok(app)
    }

    /// An app with fixed agents and no live sampling, for rendering tests.
    #[cfg(test)]
    pub fn fixed(
        agents: Vec<Agent>,
        history: HashMap<AgentKey, History>,
        machine: Machine,
    ) -> Self {
        let mut app = Self::blank(System::new().expect("sysinfo"), None);
        app.agents = agents;
        app.history = history;
        app.machine = machine;
        app.sort_agents();
        app
    }

    fn blank(sys: System, ledger: Option<Ledger>) -> Self {
        Self {
            sys,
            machine: Machine::default(),
            sessions_dir: sessions::default_dir(),
            codex: codex::Store::default(),
            ledger,
            ledger_state: Snapshot::default(),
            noted_live_fallback: false,
            agents: Vec::new(),
            history: HashMap::new(),
            table: TableState::default(),
            selected: None,
            sort: SortBy::Cpu,
            kill: None,
            status: String::new(),
            search: String::new(),
            editing_search: false,
            project: None,
            collapsed: HashSet::new(),
            matches_only: false,
            follow_top: false,
            matches: Vec::new(),
            view: Vec::new(),
            table_area: Rect::default(),
            tree_area: Rect::default(),
            tree_scroll: (None, 0),
        }
    }

    pub fn refresh(&mut self) {
        self.sys
            .refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        self.machine = Machine {
            cores: self.sys.cpus().len(),
            cpu: self.sys.global_cpu_usage(),
            used_mem: self.sys.used_memory(),
            total_mem: self.sys.total_memory(),
        };
        let procs = sample::snapshot(&self.sys);
        let start_times: HashMap<u32, u64> = procs.iter().map(|p| (p.pid, p.start_time)).collect();
        let session_files = self
            .sessions_dir
            .as_deref()
            .map(|dir| sessions::read(dir, |pid| start_times.get(&pid).copied()))
            .unwrap_or_default();
        // Codex app-servers host many threads in one process.
        let hosted: HashMap<u32, Vec<String>> = procs
            .iter()
            .filter(|p| p.name == "codex")
            .map(|p| (p.pid, codex::live_thread_ids(p.pid)))
            .filter(|(_, ids)| !ids.is_empty())
            .collect();
        let thread_ids: Vec<String> = hosted.values().flatten().cloned().collect();
        let codex_threads = self.codex.threads(&thread_ids);
        if let Some(ledger) = self.ledger.as_mut() {
            let mut ids: Vec<String> = session_files
                .values()
                .map(|file| file.session_id.clone())
                .chain(thread_ids.iter().cloned())
                .collect();
            ids.sort();
            ids.dedup();
            // A worker answers by the next refresh; an inline poll at once.
            ledger.request(ids);
            self.ledger_state = ledger.snapshot();
            if self.ledger_state.live_fallback && !self.noted_live_fallback {
                self.noted_live_fallback = true;
                self.status = "ai-ledger has no /api/agents, using /api/live".to_owned();
            }
        }

        let ledger_sessions = &self.ledger_state.sessions;
        self.agents = agents::collect(&procs, |process| {
            let session = session_files.get(&process.pid).cloned();
            let threads = hosted
                .get(&process.pid)
                .into_iter()
                .flatten()
                .map(|id| HostedThread {
                    thread: codex_threads
                        .get(id)
                        .cloned()
                        .unwrap_or_else(|| codex::Thread {
                            id: id.clone(),
                            ..codex::Thread::default()
                        }),
                    ledger: ledger_sessions.get(id).cloned(),
                })
                .collect();
            Identity {
                ledger: session
                    .as_ref()
                    .and_then(|file| ledger_sessions.get(&file.session_id).cloned()),
                session,
                threads,
            }
        });
        let user = sample::current_user(&self.sys);
        self.agents.extend(agents::orphans(&procs, user.as_ref()));

        self.history
            .retain(|key, _| self.agents.iter().any(|agent| agent.key == *key));
        self.collapsed
            .retain(|key| self.agents.iter().any(|agent| agent.key == *key));
        for agent in &self.agents {
            let history = self.history.entry(agent.key.clone()).or_default();
            history.cpu.push_back(agent.cpu.round() as u64);
            history.mem_mib.push_back(agent.mem / (1024 * 1024));
            if history.cpu.len() > HISTORY {
                history.cpu.pop_front();
                history.mem_mib.pop_front();
            }
        }
        self.sort_agents();
    }

    pub fn sort_agents(&mut self) {
        match self.sort {
            SortBy::Cpu => self.agents.sort_by(|a, b| b.cpu.total_cmp(&a.cpu)),
            SortBy::Mem => self.agents.sort_by_key(|a| Reverse(a.mem)),
            SortBy::Procs => self.agents.sort_by_key(|a| Reverse(a.members.len())),
            SortBy::Title => self.agents.sort_by_key(|a| a.title.to_lowercase()),
        }
        self.rebuild_view();
    }

    pub fn query(&self) -> Query {
        Query::new(&self.search)
    }

    /// Recomputes matches and visible rows after any change to the agents,
    /// their order, the filters or the collapsed set.
    pub fn rebuild_view(&mut self) {
        let query = self.query();
        self.matches = self
            .agents
            .iter()
            .map(|agent| {
                let in_project = self
                    .project
                    .as_ref()
                    .is_none_or(|project| agent.project == *project);
                in_project.then(|| query.match_agent(agent)).flatten()
            })
            .collect();
        let shown: Vec<bool> = self.matches.iter().map(Option::is_some).collect();
        self.view = tree::build(&self.agents, &shown, &self.collapsed);

        let kept = self.selected.as_ref().and_then(|key| {
            self.view
                .iter()
                .position(|row| self.agents[row.agent].key == *key)
        });
        // Follow the top row, except while a kill waits for confirmation.
        // Otherwise keep the same agent selected. When the filter hides it,
        // stay at the same position, clamped to the visible rows.
        let index = if self.follow_top && self.kill.is_none() && !self.view.is_empty() {
            Some(0)
        } else {
            kept.or_else(|| {
                let last = self.view.len().checked_sub(1)?;
                Some(self.table.selected().unwrap_or(0).min(last))
            })
        };
        self.table.select(index);
        self.selected = index.map(|i| self.agents[self.view[i].agent].key.clone());
    }

    pub fn move_selection(&mut self, delta: isize) {
        self.follow_top = false;
        if self.view.is_empty() {
            return;
        }
        let current = self.table.selected().unwrap_or(0) as isize;
        let index = (current + delta).clamp(0, self.view.len() as isize - 1) as usize;
        self.table.select(Some(index));
        self.selected = Some(self.agents[self.view[index].agent].key.clone());
    }

    /// The wheel moves the selection over the agent table and scrolls the
    /// process tree over the tree. The draw clamps the tree's scroll.
    pub fn scroll(&mut self, column: u16, row: u16, lines: isize) {
        let at = Position::new(column, row);
        if self.table_area.contains(at) {
            self.move_selection(lines.signum());
        } else if self.tree_area.contains(at) {
            self.tree_scroll.1 = self.tree_scroll.1.saturating_add_signed(lines * 3);
        }
    }

    /// A click on an agent row selects it. A click on its `▸` or `▾`
    /// also folds or unfolds its child threads.
    pub fn click(&mut self, column: u16, row: u16) {
        let area = self.table_area;
        // Rows start below the top border and the header, and end above
        // the bottom border.
        if !area.contains(Position::new(column, row)) || row + 1 >= area.bottom() {
            return;
        }
        let Some(line) = row.checked_sub(area.y + 2) else {
            return;
        };
        let index = self.table.offset() + usize::from(line);
        let Some(clicked) = self.view.get(index) else {
            return;
        };
        // The marker follows the border, the selection bar and the indent.
        let marker = area.x + 2 + 2 * clicked.depth as u16;
        let on_marker = clicked.has_children && (marker..marker + 2).contains(&column);
        let current = self.table.selected().unwrap_or(0) as isize;
        self.move_selection(index as isize - current);
        if on_marker {
            self.toggle_collapsed();
        }
    }

    pub fn toggle_follow_top(&mut self) {
        self.follow_top = !self.follow_top;
        self.rebuild_view();
    }

    pub fn selected_row(&self) -> Option<&ViewRow> {
        self.view.get(self.table.selected()?)
    }

    /// Folds or unfolds the selected row's child threads.
    pub fn toggle_collapsed(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        if !row.has_children {
            return;
        }
        let key = self.agents[row.agent].key.clone();
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
        self.rebuild_view();
    }

    /// Projects present now, sorted.
    pub fn projects(&self) -> Vec<String> {
        let mut projects: Vec<String> = self
            .agents
            .iter()
            .map(|agent| agent.project.clone())
            .collect();
        projects.sort_by_key(|project| project.to_lowercase());
        projects.dedup();
        projects
    }

    /// Cycles all, then each project present, then all again.
    pub fn next_project(&mut self) {
        let projects = self.projects();
        self.project = match &self.project {
            None => projects.first().cloned(),
            Some(current) => projects
                .iter()
                .position(|project| project == current)
                .and_then(|index| projects.get(index + 1).cloned()),
        };
        self.rebuild_view();
    }

    pub fn clear_project(&mut self) {
        self.project = None;
        self.rebuild_view();
    }

    pub fn set_search(&mut self, text: String) {
        self.search = text;
        self.rebuild_view();
    }

    /// Number of agents that pass the filters, not counting context rows.
    pub fn match_count(&self) -> usize {
        self.matches.iter().filter(|found| found.is_some()).count()
    }

    pub fn selected_agent(&self) -> Option<&Agent> {
        let key = self.selected.as_ref()?;
        self.agents.iter().find(|agent| agent.key == *key)
    }

    /// Fixes the processes to terminate when `x` is pressed, so a refresh
    /// before `y` cannot move the signal to another agent or process.
    pub fn arm_kill(&mut self) {
        let Some(agent) = self.selected_agent() else {
            return;
        };
        let hidden_threads = self.selected_row().map_or(0, |row| row.hidden.len());
        let names = if agent.key == AgentKey::Orphans {
            let mut names: Vec<&str> = agent.members.iter().map(|m| m.name.as_str()).collect();
            names.dedup();
            Some(names.join(", "))
        } else {
            None
        };
        self.kill = Some(KillTarget {
            title: agent.title.clone(),
            members: agent
                .members
                .iter()
                .map(|member| (Pid::from_u32(member.pid), member.start_time))
                .collect(),
            hidden_threads,
            names,
        });
    }

    /// Sends SIGTERM to the armed processes, children before parents. Each
    /// PID is re-read first and signalled only if it still names the same
    /// process.
    pub fn terminate(&mut self, target: KillTarget) {
        let pids: Vec<Pid> = target.members.iter().map(|(pid, _)| *pid).collect();
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing(),
        );
        let (mut sent, mut skipped) = (0, 0);
        for &(pid, start_time) in target.members.iter().rev() {
            match self.sys.process(pid) {
                Some(process) if process.start_time() == start_time => {
                    if process.kill_with(Signal::Term) == Some(true) {
                        sent += 1;
                    }
                }
                _ => skipped += 1,
            }
        }
        self.status = format!(
            "Sent SIGTERM to {sent} of {} processes of “{}”",
            target.members.len(),
            target.title
        );
        if skipped > 0 {
            self.status
                .push_str(&format!(", skipped {skipped} (exited or PID reused)"));
        }
    }
}

/// Processes chosen for termination, each with its start time.
pub struct KillTarget {
    pub title: String,
    pub members: Vec<(Pid, u64)>,
    /// Collapsed child threads shown in the row but not terminated.
    pub hidden_threads: usize,
    /// Member names, listed in the prompt for the orphans row.
    pub names: Option<String>,
}
