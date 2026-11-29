//! Groups the process table into agents: each top-level `claude` or `codex`
//! process plus all of its descendants. An agent started by another agent
//! (a nested CLI or helper) counts toward its parent's row.

use std::collections::HashMap;
use std::path::Path;

use crate::sample::Proc;
use crate::t3::{ThreadInfo, ThreadStatus};

const AGENT_NAMES: [&str; 2] = ["claude", "codex"];

/// Identifies a row across refreshes. T3 starts a new `claude` process for
/// each turn, so a T3 agent is keyed by its thread, not by its root PID.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AgentKey {
    Thread(String),
    /// A second live root process for a thread that already has a row.
    ThreadPid(String, u32),
    Pid(u32),
}

impl AgentKey {
    pub fn thread_id(&self) -> Option<&str> {
        match self {
            Self::Thread(id) | Self::ThreadPid(id, _) => Some(id),
            Self::Pid(_) => None,
        }
    }
}

pub struct Member {
    pub pid: u32,
    /// Lets a later signal check that the PID still names this process.
    pub start_time: u64,
    pub depth: usize,
    pub name: String,
    /// Full command line, arguments joined by spaces.
    pub cmd: String,
    pub cpu: f32,
    pub mem: u64,
}

pub struct Agent {
    pub key: AgentKey,
    pub kind: &'static str,
    pub title: String,
    pub project: String,
    pub model: String,
    /// T3 threads this one was delegated from, nearest first: its parent,
    /// then its root when that differs. Empty for top-level threads.
    pub parent_threads: Vec<String>,
    /// Live T3 state, filled in by the caller after grouping.
    pub status: Option<ThreadStatus>,
    /// Seconds since the Unix epoch: the thread's creation time when T3 knows
    /// the thread, otherwise the root process start time.
    pub since: u64,
    pub cpu: f32,
    pub mem: u64,
    /// Root first, then descendants in depth-first order.
    pub members: Vec<Member>,
}

fn agent_kind(process: &Proc) -> Option<&'static str> {
    AGENT_NAMES.into_iter().find(|kind| *kind == process.name)
}

fn has_agent_ancestor(processes: &HashMap<u32, &Proc>, process: &Proc) -> bool {
    let mut parent = process.parent;
    while let Some(pid) = parent {
        let Some(ancestor) = processes.get(&pid) else {
            return false;
        };
        if agent_kind(ancestor).is_some() {
            return true;
        }
        parent = ancestor.parent;
    }
    false
}

/// Reads `--flag=value` or `--flag value` from the command line.
fn arg_value(cmd: &[String], flag: &str) -> Option<String> {
    let mut args = cmd.iter();
    while let Some(arg) = args.next() {
        if arg == flag {
            return args.next().cloned();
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

/// Builds one row per top-level agent. `lookup` resolves a T3 thread id to
/// its titles and creation time.
pub fn collect(procs: &[Proc], mut lookup: impl FnMut(&str) -> Option<ThreadInfo>) -> Vec<Agent> {
    let processes: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in procs {
        if let Some(parent) = process.parent {
            children.entry(parent).or_default().push(process.pid);
        }
    }
    for list in children.values_mut() {
        list.sort();
    }

    let mut roots: Vec<&Proc> = procs
        .iter()
        .filter(|p| agent_kind(p).is_some() && !has_agent_ancestor(&processes, p))
        .collect();
    // Oldest first, so the oldest root of a thread keeps the plain thread key.
    roots.sort_by_key(|p| (p.start_time, p.pid));

    let mut agents: Vec<Agent> = Vec::new();
    for process in roots {
        let kind = agent_kind(process).unwrap_or_default();

        let mut members = Vec::new();
        let mut stack = vec![(process.pid, 0usize)];
        while let Some((member_pid, depth)) = stack.pop() {
            let Some(member) = processes.get(&member_pid) else {
                continue;
            };
            members.push(Member {
                pid: member_pid,
                start_time: member.start_time,
                depth,
                name: member.name.clone(),
                cmd: member.cmd.join(" "),
                cpu: member.cpu,
                mem: member.mem,
            });
            if let Some(kids) = children.get(&member_pid) {
                stack.extend(kids.iter().rev().map(|kid| (*kid, depth + 1)));
            }
        }

        let cmd = &process.cmd;
        let workdir = arg_value(cmd, "--add-dir")
            .or_else(|| process.cwd.clone())
            .unwrap_or_default();
        let thread = process.thread_id.as_deref().and_then(&mut lookup);
        let folder = match basename(&workdir).as_str() {
            "" | "/" => "—".to_owned(),
            name => name.to_owned(),
        };
        let since = thread
            .as_ref()
            .and_then(|info| info.created_at)
            .unwrap_or(process.start_time);
        let parent_threads = thread
            .as_ref()
            .map(|info| info.parent_threads())
            .unwrap_or_default();
        let (title, project) = match thread {
            Some(info) => (info.title, info.project),
            None => {
                let launcher = cmd.first().map(String::as_str).unwrap_or_default();
                let source = if launcher.contains("ChatGPT.app") {
                    "ChatGPT app"
                } else {
                    "outside T3"
                };
                (format!("({source}) {folder}"), String::new())
            }
        };

        let key = match &process.thread_id {
            Some(id) if agents.iter().any(|a| a.key == AgentKey::Thread(id.clone())) => {
                AgentKey::ThreadPid(id.clone(), process.pid)
            }
            Some(id) => AgentKey::Thread(id.clone()),
            None => AgentKey::Pid(process.pid),
        };

        agents.push(Agent {
            key,
            kind,
            title,
            project: if project.is_empty() { folder } else { project },
            model: arg_value(cmd, "--model")
                .or_else(|| arg_value(cmd, "-m"))
                .unwrap_or_default(),
            parent_threads,
            status: None,
            since,
            cpu: members.iter().map(|m| m.cpu).sum(),
            mem: members.iter().map(|m| m.mem).sum(),
            members,
        });
    }
    agents
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(pid: u32, parent: Option<u32>, name: &str) -> Proc {
        Proc {
            pid,
            parent,
            name: name.to_owned(),
            cmd: vec![format!("/usr/local/bin/{name}")],
            cwd: Some("/Users/me/code/app".to_owned()),
            cpu: 1.0,
            mem: 100,
            start_time: 1_000 + u64::from(pid),
            ..Proc::default()
        }
    }

    fn no_titles(_: &str) -> Option<ThreadInfo> {
        None
    }

    fn with_args(mut p: Proc, args: &[&str]) -> Proc {
        p.cmd.extend(args.iter().map(|a| (*a).to_owned()));
        p
    }

    fn one(procs: &[Proc]) -> Agent {
        let mut agents = collect(procs, no_titles);
        assert_eq!(agents.len(), 1);
        agents.remove(0)
    }

    #[test]
    fn descendants_in_depth_first_order() {
        let procs = [
            proc(1, None, "launchd"),
            proc(10, Some(1), "claude"),
            proc(30, Some(10), "zsh"),
            proc(20, Some(10), "node"),
            proc(21, Some(20), "rg"),
            proc(40, Some(30), "cargo"),
            proc(99, Some(1), "other"),
        ];
        let agent = one(&procs);
        let order: Vec<(u32, usize)> = agent.members.iter().map(|m| (m.pid, m.depth)).collect();
        assert_eq!(order, [(10, 0), (20, 1), (21, 2), (30, 1), (40, 2)]);
        assert_eq!(agent.key, AgentKey::Pid(10));
        assert_eq!(agent.kind, "claude");
        assert_eq!(agent.cpu, 5.0);
        assert_eq!(agent.mem, 500);
        assert_eq!(agent.since, 1_010);
    }

    #[test]
    fn nested_agent_counts_toward_outer() {
        let procs = [
            proc(10, None, "codex"),
            proc(11, Some(10), "zsh"),
            proc(12, Some(11), "claude"),
            proc(13, Some(12), "node"),
        ];
        let agent = one(&procs);
        assert_eq!(agent.kind, "codex");
        assert_eq!(agent.members.len(), 4);
        assert_eq!(agent.members[2].depth, 2);
    }

    #[test]
    fn independent_agents_get_own_rows() {
        let procs = [
            proc(10, None, "claude"),
            proc(11, Some(10), "node"),
            proc(20, None, "codex"),
        ];
        let agents = collect(&procs, no_titles);
        let keys: Vec<(&AgentKey, usize)> =
            agents.iter().map(|a| (&a.key, a.members.len())).collect();
        assert_eq!(keys, [(&AgentKey::Pid(10), 2), (&AgentKey::Pid(20), 1)]);
    }

    #[test]
    fn model_flag_forms() {
        for (args, model) in [
            (&["--model", "opus"][..], "opus"),
            (&["--model=sonnet"][..], "sonnet"),
            (&["-m", "gpt-5"][..], "gpt-5"),
            (&[][..], ""),
        ] {
            let agent = one(&[with_args(proc(10, None, "claude"), args)]);
            assert_eq!(agent.model, model, "args {args:?}");
        }
    }

    #[test]
    fn add_dir_beats_cwd() {
        let agent = one(&[with_args(
            proc(10, None, "claude"),
            &["--add-dir", "/Users/me/code/other"],
        )]);
        assert_eq!(agent.project, "other");
        assert_eq!(agent.title, "(outside T3) other");
    }

    #[test]
    fn folder_basename_and_root_dash() {
        assert_eq!(one(&[proc(10, None, "claude")]).project, "app");

        let mut root = proc(10, None, "claude");
        root.cwd = Some("/".to_owned());
        assert_eq!(one(&[root]).project, "—");

        let mut unknown = proc(10, None, "claude");
        unknown.cwd = None;
        assert_eq!(one(&[unknown]).project, "—");
    }

    #[test]
    fn launcher_labels() {
        let mut app = proc(10, None, "codex");
        app.cmd = vec!["/Applications/ChatGPT.app/Contents/Resources/codex".to_owned()];
        assert_eq!(one(&[app]).title, "(ChatGPT app) app");
        assert_eq!(one(&[proc(10, None, "codex")]).title, "(outside T3) app");
    }

    #[test]
    fn t3_thread_titles_and_age() {
        let mut p = proc(10, None, "claude");
        p.thread_id = Some("mcp:launch:abc".to_owned());
        let agents = collect(&[p], |id| {
            (id == "mcp:launch:abc").then(|| ThreadInfo {
                title: "Fix login".to_owned(),
                project: "web".to_owned(),
                created_at: Some(500),
                ..ThreadInfo::default()
            })
        });
        let agent = &agents[0];
        assert_eq!(agent.title, "Fix login");
        assert_eq!(agent.project, "web");
        assert_eq!(agent.since, 500);
        assert_eq!(agent.key, AgentKey::Thread("mcp:launch:abc".to_owned()));
    }

    #[test]
    fn unknown_thread_falls_back_to_process() {
        let mut p = proc(10, None, "claude");
        p.thread_id = Some("mcp:gone".to_owned());
        let agent = one(&[p]);
        assert_eq!(agent.title, "(outside T3) app");
        assert_eq!(agent.since, 1_010);
        assert_eq!(agent.key, AgentKey::Thread("mcp:gone".to_owned()));
    }

    #[test]
    fn shared_thread_keeps_rows_unique() {
        let mut older = proc(20, None, "claude");
        older.start_time = 1;
        older.thread_id = Some("t".to_owned());
        let mut newer = proc(10, None, "claude");
        newer.start_time = 2;
        newer.thread_id = Some("t".to_owned());
        let agents = collect(&[newer, older], no_titles);
        let keys: Vec<&AgentKey> = agents.iter().map(|a| &a.key).collect();
        assert_eq!(
            keys,
            [
                &AgentKey::Thread("t".to_owned()),
                &AgentKey::ThreadPid("t".to_owned(), 10)
            ]
        );
    }
}
