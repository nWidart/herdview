//! Groups the process table into agents: each top-level `claude` or `codex`
//! process plus all of its descendants. An agent started by another agent
//! (a nested CLI or helper) counts toward its parent's row.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;

use sysinfo::{Pid, Process, System};

use crate::t3::Titles;

const AGENT_NAMES: [&str; 2] = ["claude", "codex"];

pub struct Member {
    pub pid: Pid,
    pub depth: usize,
    pub name: String,
    pub cpu: f32,
    pub mem: u64,
}

pub struct Agent {
    pub pid: Pid,
    pub kind: &'static str,
    pub title: String,
    pub project: String,
    pub model: String,
    pub uptime: u64,
    pub cpu: f32,
    pub mem: u64,
    /// Root first, then descendants in depth-first order.
    pub members: Vec<Member>,
}

fn agent_kind(process: &Process) -> Option<&'static str> {
    let name = process.name().to_str()?;
    AGENT_NAMES.into_iter().find(|kind| *kind == name)
}

fn has_agent_ancestor(processes: &HashMap<Pid, Process>, process: &Process) -> bool {
    let mut parent = process.parent();
    while let Some(pid) = parent {
        let Some(ancestor) = processes.get(&pid) else {
            return false;
        };
        if agent_kind(ancestor).is_some() {
            return true;
        }
        parent = ancestor.parent();
    }
    false
}

fn env_value(environ: &[OsString], key: &str) -> Option<String> {
    environ.iter().find_map(|entry| {
        let entry = entry.to_str()?;
        entry
            .strip_prefix(key)?
            .strip_prefix('=')
            .map(str::to_owned)
    })
}

/// Reads `--flag=value` or `--flag value` from the command line.
fn arg_value(cmd: &[OsString], flag: &str) -> Option<String> {
    let mut args = cmd.iter().filter_map(|arg| arg.to_str());
    while let Some(arg) = args.next() {
        if arg == flag {
            return args.next().map(str::to_owned);
        }
        if let Some(value) = arg
            .strip_prefix(flag)
            .and_then(|rest| rest.strip_prefix('='))
        {
            return Some(value.to_owned());
        }
    }
    None
}

fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}

pub fn collect(sys: &System, titles: &mut Titles) -> Vec<Agent> {
    let processes = sys.processes();
    let mut children: HashMap<Pid, Vec<Pid>> = HashMap::new();
    for (pid, process) in processes {
        if let Some(parent) = process.parent() {
            children.entry(parent).or_default().push(*pid);
        }
    }
    for list in children.values_mut() {
        list.sort();
    }

    let mut agents = Vec::new();
    for (pid, process) in processes {
        let Some(kind) = agent_kind(process) else {
            continue;
        };
        if has_agent_ancestor(processes, process) {
            continue;
        }

        let mut members = Vec::new();
        let mut stack = vec![(*pid, 0usize)];
        while let Some((member_pid, depth)) = stack.pop() {
            let Some(member) = processes.get(&member_pid) else {
                continue;
            };
            members.push(Member {
                pid: member_pid,
                depth,
                name: member.name().to_string_lossy().into_owned(),
                cpu: member.cpu_usage(),
                mem: member.memory(),
            });
            if let Some(kids) = children.get(&member_pid) {
                stack.extend(kids.iter().rev().map(|kid| (*kid, depth + 1)));
            }
        }

        let cmd = process.cmd();
        let workdir = arg_value(cmd, "--add-dir")
            .or_else(|| process.cwd().map(|cwd| cwd.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let thread =
            env_value(process.environ(), "T3CODE_THREAD_ID").and_then(|id| titles.lookup(&id));
        let folder = match basename(&workdir).as_str() {
            "" | "/" => "—".to_owned(),
            name => name.to_owned(),
        };
        let (title, project) = match thread {
            Some(info) => (info.title, info.project),
            None => {
                let launcher = cmd.first().and_then(|exe| exe.to_str()).unwrap_or_default();
                let source = if launcher.contains("ChatGPT.app") {
                    "ChatGPT app"
                } else {
                    "outside T3"
                };
                (format!("({source}) {folder}"), String::new())
            }
        };

        agents.push(Agent {
            pid: *pid,
            kind,
            title,
            project: if project.is_empty() { folder } else { project },
            model: arg_value(cmd, "--model")
                .or_else(|| arg_value(cmd, "-m"))
                .unwrap_or_default(),
            uptime: process.run_time(),
            cpu: members.iter().map(|m| m.cpu).sum(),
            mem: members.iter().map(|m| m.mem).sum(),
            members,
        });
    }
    agents
}
