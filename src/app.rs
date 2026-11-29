//! Application state: the sampled process table, agent rows, their history,
//! sorting, selection and termination.

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use ratatui::widgets::TableState;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, Signal, System, UpdateKind};

use crate::agents::{self, Agent, AgentKey};
use crate::sample;
use crate::t3::Titles;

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

#[derive(Default)]
pub struct History {
    pub cpu: VecDeque<u64>,
    pub mem_mib: VecDeque<u64>,
}

pub struct App {
    pub sys: System,
    pub titles: Titles,
    pub agents: Vec<Agent>,
    pub history: HashMap<AgentKey, History>,
    pub table: TableState,
    pub selected: Option<AgentKey>,
    pub sort: SortBy,
    pub confirm_kill: bool,
    pub status: String,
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
    pub fn new() -> anyhow::Result<Self> {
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

    pub fn refresh(&mut self) {
        self.sys
            .refresh_processes_specifics(ProcessesToUpdate::All, true, refresh_kind());
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        let procs = sample::snapshot(&self.sys);
        self.agents = agents::collect(&procs, |id| self.titles.lookup(id));
        let user = sample::current_user(&self.sys);
        self.agents.extend(agents::orphans(&procs, user.as_ref()));

        self.history
            .retain(|key, _| self.agents.iter().any(|agent| agent.key == *key));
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
        // Keep the same agent selected after re-sorting.
        let index = self
            .selected
            .as_ref()
            .and_then(|key| self.agents.iter().position(|agent| agent.key == *key))
            .or(if self.agents.is_empty() {
                None
            } else {
                Some(0)
            });
        self.table.select(index);
        self.selected = index.map(|i| self.agents[i].key.clone());
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.agents.is_empty() {
            return;
        }
        let current = self.table.selected().unwrap_or(0) as isize;
        let index = (current + delta).clamp(0, self.agents.len() as isize - 1) as usize;
        self.table.select(Some(index));
        self.selected = Some(self.agents[index].key.clone());
    }

    pub fn selected_agent(&self) -> Option<&Agent> {
        let key = self.selected.as_ref()?;
        self.agents.iter().find(|agent| agent.key == *key)
    }

    /// Sends SIGTERM to the agent's processes, children before parents.
    /// The member list can be up to one refresh old, so each PID is re-read
    /// first and signalled only if it still names the same process.
    pub fn terminate_selected(&mut self) {
        let Some(agent) = self.selected_agent() else {
            return;
        };
        let members: Vec<(Pid, u64)> = agent
            .members
            .iter()
            .map(|member| (Pid::from_u32(member.pid), member.start_time))
            .collect();
        let pids: Vec<Pid> = members.iter().map(|(pid, _)| *pid).collect();
        let total = members.len();
        let title = agent.title.clone();

        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing(),
        );
        let (mut sent, mut skipped) = (0, 0);
        for (pid, start_time) in members.into_iter().rev() {
            match self.sys.process(pid) {
                Some(process) if process.start_time() == start_time => {
                    if process.kill_with(Signal::Term) == Some(true) {
                        sent += 1;
                    }
                }
                _ => skipped += 1,
            }
        }
        self.status = format!("Sent SIGTERM to {sent} of {total} processes of “{title}”");
        if skipped > 0 {
            self.status
                .push_str(&format!(", skipped {skipped} (exited or PID reused)"));
        }
    }
}
