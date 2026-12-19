//! Groups the process table into agents: each top-level `claude` or `codex`
//! process plus all of its descendants. An agent started by another agent
//! (a nested CLI or helper) counts toward its parent's row. A Codex
//! app-server that hosts several threads gets one more row per thread, nested
//! under its own. Helpers that outlived their agent are gathered into one
//! extra orphans row.

use std::collections::HashMap;
use std::path::Path;

use sysinfo::Uid;

use crate::codex;
use crate::ledger;
use crate::sample::Proc;
use crate::sessions::SessionFile;
use crate::time::parse_iso8601;

const AGENT_NAMES: [&str; 2] = ["claude", "codex"];

/// PID of launchd, which adopts a process whose parent exits.
const LAUNCHD: u32 = 1;
/// Interpreters and launchers that MCP servers run under.
const TOOL_RUNTIMES: [&str; 9] = [
    "node", "npx", "npm", "bun", "bunx", "deno", "uv", "uvx", "python",
];
/// Command-line fragments that mark an MCP server.
const MCP_MARKERS: [&str; 2] = ["mcp", "@modelcontextprotocol"];
/// Command-line fragments that mark a file or package owned by an agent.
const AGENT_PATHS: [&str; 5] = [
    "@anthropic-ai/claude-code",
    "@openai/codex",
    "/.claude/",
    "/.codex/",
    "/.t3/worktrees/",
];
/// Command-line fragments of app bundles and system daemons.
const SYSTEM_MARKERS: [&str; 8] = [
    ".app/Contents/",
    ".xpc/",
    "/System/",
    "/usr/libexec/",
    "/usr/sbin/",
    "/Library/LaunchAgents/",
    "/Library/LaunchDaemons/",
    "--daemon",
];

/// Identifies a row across refreshes. T3 starts a new `claude` process for
/// each turn, so an agent is keyed by its Claude session id when its root
/// has a session file, else by its T3 thread, and only then by its root PID.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AgentKey {
    Session(String),
    Thread(String),
    /// A second live root process for a thread that already has a row.
    ThreadPid(String, u32),
    Pid(u32),
    /// All orphaned helper processes, in one row.
    Orphans,
}

/// What is known about an agent's root process from outside the process
/// table. Each source is optional; `collect` merges them by precedence.
#[derive(Clone, Debug, Default)]
pub struct Identity {
    /// The root's Claude Code session file.
    pub session: Option<SessionFile>,
    /// ai-ledger's view of that session.
    pub ledger: Option<ledger::Session>,
    /// The Codex threads the root hosts, when it is an app-server.
    pub threads: Vec<HostedThread>,
}

/// A Codex thread running inside an app-server process.
#[derive(Clone, Debug, Default)]
pub struct HostedThread {
    pub thread: codex::Thread,
    /// ai-ledger's view of the thread, keyed by its id.
    pub ledger: Option<ledger::Session>,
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
    /// The root's Claude session id, from its session file, or the Codex
    /// thread id of a hosted thread.
    pub session_id: Option<String>,
    /// `busy` or `idle`, from the session file.
    pub session_status: Option<String>,
    /// ai-ledger's figures for the session.
    pub ledger: Option<ledger::Session>,
    /// Seconds since the Unix epoch: when the session started, otherwise
    /// the root process start time.
    pub since: u64,
    pub cpu: f32,
    pub mem: u64,
    /// Root first, then descendants in depth-first order. A hosted thread
    /// has no root of its own: its members are the app-server's children
    /// that run in its folder, each at depth 0.
    pub members: Vec<Member>,
    /// For a hosted Codex thread, the row of its app-server.
    pub host: Option<AgentKey>,
}

impl Agent {
    /// What the agent is doing: ai-ledger's transcript state, else the
    /// session file's busy or idle.
    pub fn state(&self) -> Option<String> {
        self.ledger
            .as_ref()
            .and_then(ledger::Session::state_label)
            .or_else(|| self.session_status.clone())
    }

    /// The session that delegated to this one, per ai-ledger.
    pub fn parent_session(&self) -> Option<&str> {
        self.ledger.as_ref()?.parent_session.as_deref()
    }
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

/// The folder name that stands for the agent's project. Inside a worktree
/// that is the repository, not the worktree's generated folder name:
/// `~/.t3/worktrees/<repo>/<id>/…` and `<repo>/.claude/worktrees/<name>/…`.
fn project_folder(path: &str) -> String {
    if let Some((_, rest)) = path.split_once("/.t3/worktrees/")
        && let Some(repo) = rest.split('/').next().filter(|repo| !repo.is_empty())
    {
        return repo.to_owned();
    }
    if let Some((repo_path, _)) = path.split_once("/.claude/worktrees/") {
        return basename(repo_path);
    }
    basename(path)
}

fn basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}

fn children_of(procs: &[Proc]) -> HashMap<u32, Vec<u32>> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for process in procs {
        if let Some(parent) = process.parent {
            children.entry(parent).or_default().push(process.pid);
        }
    }
    for list in children.values_mut() {
        list.sort();
    }
    children
}

/// Appends `root` and the descendants that `include` accepts, depth first.
/// A rejected process hides its whole subtree.
fn push_subtree(
    members: &mut Vec<Member>,
    processes: &HashMap<u32, &Proc>,
    children: &HashMap<u32, Vec<u32>>,
    root: u32,
    include: impl Fn(&Proc) -> bool,
) {
    let mut stack = vec![(root, 0usize)];
    while let Some((member_pid, depth)) = stack.pop() {
        let Some(member) = processes.get(&member_pid) else {
            continue;
        };
        if depth > 0 && !include(member) {
            continue;
        }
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
}

/// Whether `process` looks like a helper an agent started and then left
/// behind. Every launchd-started app and daemon also has PPID 1, so the
/// test is narrow: adopted by launchd, owned by `user`, an MCP server or
/// agent helper by name or command line, and not an app bundle or daemon.
/// Agent processes themselves are excluded because they get their own row.
pub fn is_orphaned_helper(process: &Proc, user: &Uid) -> bool {
    if process.parent != Some(LAUNCHD)
        || process.user.as_ref() != Some(user)
        || agent_kind(process).is_some()
    {
        return false;
    }
    // An unreadable command line gives no evidence, so never flag it.
    if process.cmd.is_empty() {
        return false;
    }
    let cmd = process.cmd.join(" ");
    if SYSTEM_MARKERS.iter().any(|marker| cmd.contains(marker)) {
        return false;
    }
    // Case-sensitive, so the `Claude` desktop app never counts.
    let agent_helper = AGENT_NAMES
        .iter()
        .any(|agent| process.name.starts_with(agent))
        || AGENT_PATHS.iter().any(|path| cmd.contains(path));
    let name = process.name.to_lowercase();
    let runtime = TOOL_RUNTIMES
        .iter()
        .any(|runtime| name == *runtime || (*runtime == "python" && name.starts_with(runtime)));
    let lower = cmd.to_lowercase();
    let mcp_server = runtime && MCP_MARKERS.iter().any(|marker| lower.contains(marker));
    agent_helper || mcp_server
}

/// Gathers orphaned helpers of `user` and their descendants into one row,
/// or `None` when there are none.
pub fn orphans(procs: &[Proc], user: Option<&Uid>) -> Option<Agent> {
    let user = user?;
    let processes: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let children = children_of(procs);
    let mut roots: Vec<&Proc> = procs
        .iter()
        .filter(|p| is_orphaned_helper(p, user))
        .collect();
    if roots.is_empty() {
        return None;
    }
    roots.sort_by_key(|p| (p.start_time, p.pid));

    let mut members = Vec::new();
    for root in &roots {
        // An agent below an orphan already has its own row.
        push_subtree(&mut members, &processes, &children, root.pid, |p| {
            agent_kind(p).is_none()
        });
    }
    Some(Agent {
        key: AgentKey::Orphans,
        kind: "orphans",
        title: format!("(orphaned) {} processes", members.len()),
        project: "—".to_owned(),
        model: String::new(),
        since: roots[0].start_time,
        cpu: members.iter().map(|m| m.cpu).sum(),
        mem: members.iter().map(|m| m.mem).sum(),
        members,
        session_id: None,
        session_status: None,
        ledger: None,
        host: None,
    })
}

/// Builds one row per top-level agent. `lookup` gives what the session
/// file and ai-ledger know about a root process.
///
/// Title: session name, then ai-ledger title, then a label from the folder
/// that says where the agent runs. Project: ai-ledger, then the folder. Age:
/// ai-ledger's first transcript line, then the session start, then the
/// process start.
pub fn collect(procs: &[Proc], mut lookup: impl FnMut(&Proc) -> Identity) -> Vec<Agent> {
    let processes: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let children = children_of(procs);

    let mut roots: Vec<&Proc> = procs
        .iter()
        .filter(|p| agent_kind(p).is_some() && !has_agent_ancestor(&processes, p))
        .collect();
    // Oldest first, so the oldest root of a session or thread keeps the
    // plain key.
    roots.sort_by_key(|p| (p.start_time, p.pid));

    let mut agents: Vec<Agent> = Vec::new();
    for process in roots {
        let kind = agent_kind(process).unwrap_or_default();

        let Identity {
            session,
            ledger,
            threads,
        } = lookup(process);

        // Each child of an app-server goes to the thread it runs for.
        let owned: Vec<(u32, usize)> = children
            .get(&process.pid)
            .into_iter()
            .flatten()
            .filter_map(|kid| {
                let cwd = processes.get(kid)?.cwd.as_deref()?;
                Some((*kid, thread_for(&threads, cwd)?))
            })
            .collect();
        let mut members = Vec::new();
        push_subtree(&mut members, &processes, &children, process.pid, |p| {
            !owned.iter().any(|(kid, _)| *kid == p.pid)
        });

        let cmd = &process.cmd;
        let workdir = arg_value(cmd, "--add-dir")
            .or_else(|| process.cwd.clone())
            .unwrap_or_default();
        let folder = folder_label(&workdir);

        let title = session
            .as_ref()
            .and_then(|s| s.name.clone())
            .or_else(|| ledger.as_ref().and_then(|l| nonempty(&l.title)))
            .unwrap_or_else(|| {
                if !threads.is_empty() {
                    let plural = if threads.len() == 1 { "" } else { "s" };
                    return format!("(app-server) {} thread{plural}", threads.len());
                }
                let launcher = cmd.first().map(String::as_str).unwrap_or_default();
                let source = if process.thread_id.is_some() {
                    "T3"
                } else if launcher.contains("ChatGPT.app") {
                    "ChatGPT app"
                } else {
                    "outside T3"
                };
                format!("({source}) {folder}")
            });
        let project = ledger
            .as_ref()
            .and_then(|l| nonempty(&l.project))
            .unwrap_or_else(|| folder.clone());
        let since = ledger
            .as_ref()
            .and_then(|l| l.first_ts.as_deref())
            .and_then(parse_iso8601)
            .or_else(|| session.as_ref().and_then(|s| s.started_at))
            .unwrap_or(process.start_time);

        let taken = |key: &AgentKey| agents.iter().any(|a| a.key == *key);
        let thread_key = match &process.thread_id {
            Some(id) if taken(&AgentKey::Thread(id.clone())) => {
                AgentKey::ThreadPid(id.clone(), process.pid)
            }
            Some(id) => AgentKey::Thread(id.clone()),
            None => AgentKey::Pid(process.pid),
        };
        let key = match &session {
            Some(file) if !taken(&AgentKey::Session(file.session_id.clone())) => {
                AgentKey::Session(file.session_id.clone())
            }
            _ => thread_key,
        };

        let host = key.clone();
        agents.push(Agent {
            key,
            kind,
            title,
            project,
            model: arg_value(cmd, "--model")
                .or_else(|| arg_value(cmd, "-m"))
                .unwrap_or_default(),
            session_id: session.as_ref().map(|s| s.session_id.clone()),
            session_status: session.and_then(|s| s.status),
            ledger,
            since,
            cpu: members.iter().map(|m| m.cpu).sum(),
            mem: members.iter().map(|m| m.mem).sum(),
            members,
            host: None,
        });

        for (index, hosted) in threads.into_iter().enumerate() {
            let mut members = Vec::new();
            for (kid, _) in owned.iter().filter(|(_, thread)| *thread == index) {
                push_subtree(&mut members, &processes, &children, *kid, |_| true);
            }
            let row = thread_agent(hosted, &host, process, members, &agents);
            agents.push(row);
        }
    }
    agents
}

fn nonempty(text: &Option<String>) -> Option<String> {
    text.clone().filter(|t| !t.is_empty())
}

/// The project folder of `path`, or a dash for none or the filesystem root.
fn folder_label(path: &str) -> String {
    match project_folder(path).as_str() {
        "" | "/" => "—".to_owned(),
        name => name.to_owned(),
    }
}

/// The thread whose folder holds `cwd`: the deepest such folder, and none
/// when two threads share it, as nothing then tells them apart.
fn thread_for(threads: &[HostedThread], cwd: &str) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    let mut tied = false;
    for (index, hosted) in threads.iter().enumerate() {
        let Some(dir) = hosted
            .thread
            .cwd
            .as_deref()
            .map(|d| d.trim_end_matches('/'))
        else {
            continue;
        };
        let inside = cwd == dir
            || cwd
                .strip_prefix(dir)
                .is_some_and(|rest| rest.starts_with('/'));
        if !inside {
            continue;
        }
        match best {
            Some((depth, _)) if depth > dir.len() => {}
            Some((depth, _)) if depth == dir.len() => tied = true,
            _ => {
                best = Some((dir.len(), index));
                tied = false;
            }
        }
    }
    best.filter(|_| !tied).map(|(_, index)| index)
}

/// The row of a Codex thread that `root` hosts, keyed by the thread id.
///
/// Title: thread name, then ai-ledger title, then the folder. Project:
/// ai-ledger, then the folder. Age: ai-ledger's first transcript line, then
/// the thread's creation, then the host's start.
fn thread_agent(
    hosted: HostedThread,
    host: &AgentKey,
    root: &Proc,
    members: Vec<Member>,
    agents: &[Agent],
) -> Agent {
    let HostedThread { thread, ledger } = hosted;
    let folder = folder_label(thread.cwd.as_deref().unwrap_or_default());
    let session = AgentKey::Session(thread.id.clone());
    let key = if agents.iter().any(|a| a.key == session) {
        AgentKey::ThreadPid(thread.id.clone(), root.pid)
    } else {
        session
    };
    Agent {
        key,
        kind: "codex",
        title: thread
            .name
            .or_else(|| ledger.as_ref().and_then(|l| nonempty(&l.title)))
            .unwrap_or_else(|| format!("(codex thread) {folder}")),
        project: ledger
            .as_ref()
            .and_then(|l| nonempty(&l.project))
            .unwrap_or(folder),
        model: thread.model.unwrap_or_default(),
        session_id: Some(thread.id),
        session_status: None,
        since: ledger
            .as_ref()
            .and_then(|l| l.first_ts.as_deref())
            .and_then(parse_iso8601)
            .or(thread.created_at)
            .unwrap_or(root.start_time),
        ledger,
        cpu: members.iter().map(|m| m.cpu).sum(),
        mem: members.iter().map(|m| m.mem).sum(),
        members,
        host: Some(host.clone()),
    }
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

    fn no_titles(_: &Proc) -> Identity {
        Identity::default()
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
    fn worktree_folders_name_their_repository() {
        let cases = [
            (
                "/Users/me/.t3/worktrees/ai-ledger/t3-77ca98c9-ef088ab1ad",
                "ai-ledger",
            ),
            (
                "/Users/me/.t3/worktrees/ai-ledger/t3-77ca98c9/web/src",
                "ai-ledger",
            ),
            (
                "/Users/me/Sites/mortise/.claude/worktrees/website",
                "mortise",
            ),
            (
                "/Users/me/Sites/mortise/.claude/worktrees/website/docs",
                "mortise",
            ),
            ("/Users/me/Sites/herdview", "herdview"),
            ("/Users/me/.t3/worktrees/", "worktrees"),
        ];
        for (cwd, project) in cases {
            let mut root = proc(10, None, "claude");
            root.cwd = Some(cwd.to_owned());
            assert_eq!(one(&[root]).project, project, "{cwd}");
        }
    }

    #[test]
    fn launcher_labels() {
        let mut app = proc(10, None, "codex");
        app.cmd = vec!["/Applications/ChatGPT.app/Contents/Resources/codex".to_owned()];
        assert_eq!(one(&[app]).title, "(ChatGPT app) app");
        assert_eq!(one(&[proc(10, None, "codex")]).title, "(outside T3) app");
    }

    #[test]
    fn t3_thread_without_title_is_labelled_t3() {
        let mut p = proc(10, None, "claude");
        p.thread_id = Some("mcp:launch:abc".to_owned());
        let agent = one(&[p]);
        assert_eq!(agent.title, "(T3) app");
        assert_eq!(agent.since, 1_010);
        assert_eq!(agent.key, AgentKey::Thread("mcp:launch:abc".to_owned()));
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

    fn session(id: &str, name: Option<&str>) -> SessionFile {
        SessionFile {
            session_id: id.to_owned(),
            name: name.map(str::to_owned),
            status: Some("busy".to_owned()),
            started_at: Some(700),
            ..SessionFile::default()
        }
    }

    fn ledger_session(id: &str) -> ledger::Session {
        ledger::Session {
            session_id: id.to_owned(),
            title: Some("Ledger title".to_owned()),
            project: Some("ledger-project".to_owned()),
            first_ts: Some("1970-01-01T00:08:20Z".to_owned()),
            ..ledger::Session::default()
        }
    }

    fn titled(identity: Identity) -> Agent {
        let mut p = proc(10, None, "claude");
        p.thread_id = Some("t".to_owned());
        let mut agents = collect(&[p], |_| identity.clone());
        agents.remove(0)
    }

    #[test]
    fn identity_precedence() {
        // Both sources: session name, ledger project, ledger age.
        let agent = titled(Identity {
            threads: Vec::new(),
            session: Some(session("s", Some("Session name"))),
            ledger: Some(ledger_session("s")),
        });
        assert_eq!(agent.key, AgentKey::Session("s".to_owned()));
        assert_eq!(agent.session_id.as_deref(), Some("s"));
        assert_eq!(
            (agent.title.as_str(), agent.project.as_str(), agent.since),
            ("Session name", "ledger-project", 500)
        );

        // No session name: the ledger title.
        let agent = titled(Identity {
            threads: Vec::new(),
            session: Some(session("s", None)),
            ledger: Some(ledger_session("s")),
        });
        assert_eq!(agent.title, "Ledger title");

        // A blank ledger title and project count as missing.
        let agent = titled(Identity {
            threads: Vec::new(),
            session: Some(session("s", None)),
            ledger: Some(ledger::Session {
                title: Some(String::new()),
                project: Some(String::new()),
                first_ts: None,
                ..ledger_session("s")
            }),
        });
        assert_eq!(
            (agent.title.as_str(), agent.project.as_str(), agent.since),
            ("(T3) app", "app", 700)
        );

        // Session file only: its name and start, the folder as project.
        let agent = titled(Identity {
            session: Some(session("s", Some("Session name"))),
            ..Identity::default()
        });
        assert_eq!(
            (agent.title.as_str(), agent.project.as_str(), agent.since),
            ("Session name", "app", 700)
        );
        assert_eq!(agent.state().as_deref(), Some("busy"));

        // Nothing: the thread key, T3 folder label and process start.
        let agent = titled(Identity::default());
        assert_eq!(agent.key, AgentKey::Thread("t".to_owned()));
        assert_eq!(
            (agent.title.as_str(), agent.project.as_str(), agent.since),
            ("(T3) app", "app", 1_010)
        );
    }

    #[test]
    fn ledger_state_beats_session_status() {
        let mut agent = titled(Identity {
            threads: Vec::new(),
            session: Some(session("s", None)),
            ledger: Some(ledger::Session {
                state: Some(ledger::State {
                    kind: Some("tool".to_owned()),
                    tool: Some("Bash".to_owned()),
                }),
                ..ledger_session("s")
            }),
        });
        assert_eq!(agent.state().as_deref(), Some("tool Bash"));
        agent.ledger = None;
        assert_eq!(agent.state().as_deref(), Some("busy"));
        agent.session_status = None;
        assert_eq!(agent.state(), None);
    }

    #[test]
    fn shared_session_keeps_rows_unique() {
        let mut older = proc(20, None, "claude");
        older.start_time = 1;
        let mut newer = proc(10, None, "claude");
        newer.start_time = 2;
        newer.thread_id = Some("t".to_owned());
        let agents = collect(&[newer, older], |_| Identity {
            session: Some(session("s", None)),
            ..Identity::default()
        });
        let keys: Vec<&AgentKey> = agents.iter().map(|a| &a.key).collect();
        assert_eq!(
            keys,
            [
                &AgentKey::Session("s".to_owned()),
                &AgentKey::Thread("t".to_owned())
            ]
        );
    }

    fn hosted(id: &str, cwd: &str, name: Option<&str>) -> HostedThread {
        HostedThread {
            thread: codex::Thread {
                id: id.to_owned(),
                name: name.map(str::to_owned),
                model: Some("gpt-6.3-astra".to_owned()),
                cwd: Some(cwd.to_owned()),
                created_at: Some(600),
            },
            ledger: None,
        }
    }

    fn in_dir(mut p: Proc, cwd: &str) -> Proc {
        p.cwd = Some(cwd.to_owned());
        p
    }

    #[test]
    fn app_server_threads_get_own_rows() {
        let procs = [
            in_dir(proc(10, None, "codex"), "/Users/me"),
            proc(11, Some(10), "codex-code-mode-host"),
            in_dir(proc(12, Some(10), "zsh"), "/w/roadwright/road-act"),
            proc(13, Some(12), "cargo"),
            in_dir(
                proc(14, Some(10), "caveman-mcp"),
                "/w/roadwright/highways/app",
            ),
            // Two threads share this folder, so its process stays on the host.
            in_dir(proc(15, Some(10), "node_repl"), "/w/php-hybrid"),
        ];
        let agents = collect(&procs, |_| Identity {
            threads: vec![
                hosted("a", "/w/roadwright/road-act", Some("Road act")),
                hosted("b", "/w/roadwright/highways/", None),
                hosted("c", "/w/php-hybrid", Some("Orchestration")),
                hosted("d", "/w/php-hybrid", None),
            ],
            ..Identity::default()
        });
        let rows: Vec<(&AgentKey, &str, Vec<u32>)> = agents
            .iter()
            .map(|a| {
                let pids = a.members.iter().map(|m| m.pid).collect();
                (&a.key, a.title.as_str(), pids)
            })
            .collect();
        let session = |id: &str| AgentKey::Session(id.to_owned());
        assert_eq!(
            rows,
            [
                (
                    &AgentKey::Pid(10),
                    "(app-server) 4 threads",
                    vec![10, 11, 15]
                ),
                (&session("a"), "Road act", vec![12, 13]),
                (&session("b"), "(codex thread) highways", vec![14]),
                (&session("c"), "Orchestration", vec![]),
                (&session("d"), "(codex thread) php-hybrid", vec![]),
            ]
        );
        let road = &agents[1];
        assert_eq!(road.host, Some(AgentKey::Pid(10)));
        assert_eq!((road.kind, road.model.as_str()), ("codex", "gpt-6.3-astra"));
        assert_eq!((road.project.as_str(), road.since), ("road-act", 600));
        assert_eq!(road.session_id.as_deref(), Some("a"));
        assert_eq!((road.cpu, road.mem), (2.0, 200));
        assert_eq!(road.members[1].depth, 1);
    }

    #[test]
    fn hosted_thread_prefers_ledger_over_folder() {
        let mut thread = hosted("s", "/w/app", None);
        thread.ledger = Some(ledger_session("s"));
        let agents = collect(&[proc(10, None, "codex")], |_| Identity {
            threads: vec![thread.clone()],
            ..Identity::default()
        });
        assert_eq!(
            (
                agents[1].title.as_str(),
                agents[1].project.as_str(),
                agents[1].since
            ),
            ("Ledger title", "ledger-project", 500)
        );
    }

    fn me() -> Uid {
        "501".parse().unwrap()
    }

    /// A process adopted by launchd and owned by `me()`.
    fn adopted(pid: u32, name: &str, cmd: &[&str]) -> Proc {
        Proc {
            parent: Some(LAUNCHD),
            cmd: cmd.iter().map(|a| (*a).to_owned()).collect(),
            user: Some(me()),
            ..proc(pid, Some(LAUNCHD), name)
        }
    }

    #[test]
    fn orphaned_helpers_are_flagged() {
        for p in [
            adopted(
                10,
                "node",
                &[
                    "node",
                    "/Users/me/.npm/_npx/x/node_modules/.bin/mcp-server-github",
                ],
            ),
            adopted(
                11,
                "npx",
                &[
                    "npx",
                    "-y",
                    "@modelcontextprotocol/server-filesystem",
                    "/tmp",
                ],
            ),
            adopted(12, "uvx", &["uvx", "mcp-server-fetch"]),
            adopted(13, "python3.12", &["python3", "-m", "serena_mcp"]),
            adopted(
                14,
                "node",
                &["node", "/Users/me/.claude/plugins/foo/server.js"],
            ),
            adopted(
                15,
                "node",
                &[
                    "node",
                    "/Users/me/code/.claude/worktrees/x/node_modules/.bin/astro",
                    "preview",
                ],
            ),
            adopted(16, "claude-helper", &["claude-helper"]),
        ] {
            assert!(is_orphaned_helper(&p, &me()), "{:?}", p.cmd);
        }
    }

    #[test]
    fn apps_daemons_and_others_are_not_orphans() {
        let mut foreign = adopted(20, "node", &["node", "mcp-server"]);
        foreign.user = Some("502".parse().unwrap());
        let mut parented = adopted(21, "node", &["node", "mcp-server"]);
        parented.parent = Some(300);
        for p in [
            foreign,
            parented,
            adopted(
                22,
                "node",
                &["/Applications/Foo.app/Contents/MacOS/node", "mcp"],
            ),
            adopted(
                23,
                "Claude Helper",
                &[
                    "/Applications/Claude.app/Contents/Frameworks/Claude Helper.app/Contents/MacOS/Claude Helper",
                ],
            ),
            adopted(24, "mcpd", &["/usr/libexec/mcpd"]),
            adopted(25, "cloudphotod", &["cloudphotod"]),
            adopted(
                26,
                "gpg-agent",
                &["gpg-agent", "--homedir", "/Users/me/.gnupg", "--daemon"],
            ),
            adopted(
                27,
                "node",
                &[
                    "node",
                    "/Users/me/site/node_modules/astro/bin/astro.mjs",
                    "preview",
                ],
            ),
            adopted(28, "python3", &["python3", "-m", "http.server"]),
            adopted(29, "ssh-agent", &["/usr/bin/ssh-agent", "-l"]),
            adopted(30, "claude", &["claude", "--model", "opus"]),
            // The desktop app, with an unreadable command line.
            adopted(31, "Claude", &[]),
            adopted(32, "claude-helper", &[]),
        ] {
            assert!(!is_orphaned_helper(&p, &me()), "{:?}", p.cmd);
        }
    }

    #[test]
    fn orphans_row_holds_helpers_and_descendants() {
        let procs = [
            proc(1, None, "launchd"),
            adopted(40, "node", &["node", "mcp-server-a"]),
            proc(41, Some(40), "node"),
            proc(42, Some(41), "rg"),
            adopted(30, "uvx", &["uvx", "mcp-server-fetch"]),
            proc(43, Some(40), "claude"),
            proc(44, Some(43), "zsh"),
            adopted(50, "cloudphotod", &["cloudphotod"]),
            proc(51, Some(50), "node"),
        ];
        let row = orphans(&procs, Some(&me())).unwrap();
        let order: Vec<(u32, usize)> = row.members.iter().map(|m| (m.pid, m.depth)).collect();
        assert_eq!(order, [(30, 0), (40, 0), (41, 1), (42, 2)]);
        assert_eq!(row.key, AgentKey::Orphans);
        assert_eq!(row.title, "(orphaned) 4 processes");
        assert_eq!(row.mem, 400);
        assert_eq!(row.since, 1_030);

        // The agent below the orphan keeps its own row.
        let agents = collect(&procs, no_titles);
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].key, AgentKey::Pid(43));
    }

    #[test]
    fn no_orphans_row_without_helpers_or_user() {
        let procs = [adopted(40, "node", &["node", "mcp-server-a"])];
        assert!(orphans(&procs, None).is_none());
        assert!(orphans(&[adopted(50, "cloudphotod", &[])], Some(&me())).is_none());
    }
}
