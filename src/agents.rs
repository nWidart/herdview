//! Groups the process table into agents: each top-level `claude` or `codex`
//! process plus all of its descendants. An agent started by another agent
//! (a nested CLI or helper) counts toward its parent's row. Helpers that
//! outlived their agent are gathered into one extra orphans row.

use std::collections::HashMap;
use std::path::Path;

use sysinfo::Uid;

use crate::ledger;
use crate::sample::Proc;
use crate::sessions::SessionFile;
use crate::t3::{ThreadInfo, ThreadStatus};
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
    /// The T3 thread named by `T3CODE_THREAD_ID`.
    pub thread: Option<ThreadInfo>,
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
    /// The root's `T3CODE_THREAD_ID`.
    pub thread_id: Option<String>,
    /// The root's Claude session id, from its session file.
    pub session_id: Option<String>,
    /// `busy` or `idle`, from the session file.
    pub session_status: Option<String>,
    /// ai-ledger's figures for the session.
    pub ledger: Option<ledger::Session>,
    /// T3 threads this one was delegated from, nearest first: its parent,
    /// then its root when that differs. Empty for top-level threads.
    pub parent_threads: Vec<String>,
    /// Live T3 state, filled in by the caller after grouping.
    pub status: Option<ThreadStatus>,
    /// Seconds since the Unix epoch: when the session or thread started,
    /// otherwise the root process start time.
    pub since: u64,
    pub cpu: f32,
    pub mem: u64,
    /// Root first, then descendants in depth-first order.
    pub members: Vec<Member>,
}

impl Agent {
    /// What the agent is doing: ai-ledger's transcript state, else the
    /// session file's busy or idle, else the T3 status.
    pub fn state(&self) -> Option<String> {
        self.ledger
            .as_ref()
            .and_then(ledger::Session::state_label)
            .or_else(|| self.session_status.clone())
            .or_else(|| self.status.map(|status| status.label().to_owned()))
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
        thread_id: None,
        session_id: None,
        session_status: None,
        ledger: None,
        parent_threads: Vec::new(),
        status: None,
    })
}

/// Builds one row per top-level agent. `lookup` gives what the session
/// file, ai-ledger and T3 know about a root process.
///
/// Title: session name, then ai-ledger title, then T3 thread title, then a
/// label from the folder. Project: ai-ledger, then T3, then the folder. Age:
/// ai-ledger's first transcript line, then the T3 thread, then the session
/// start, then the process start.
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

        let mut members = Vec::new();
        push_subtree(&mut members, &processes, &children, process.pid, |_| true);

        let cmd = &process.cmd;
        let workdir = arg_value(cmd, "--add-dir")
            .or_else(|| process.cwd.clone())
            .unwrap_or_default();
        let folder = match basename(&workdir).as_str() {
            "" | "/" => "—".to_owned(),
            name => name.to_owned(),
        };
        let Identity {
            session,
            ledger,
            thread,
        } = lookup(process);
        let nonempty = |text: &Option<String>| text.clone().filter(|t| !t.is_empty());

        let title = session
            .as_ref()
            .and_then(|s| s.name.clone())
            .or_else(|| ledger.as_ref().and_then(|l| nonempty(&l.title)))
            .or_else(|| thread.as_ref().map(|t| t.title.clone()))
            .unwrap_or_else(|| {
                let launcher = cmd.first().map(String::as_str).unwrap_or_default();
                let source = if launcher.contains("ChatGPT.app") {
                    "ChatGPT app"
                } else {
                    "outside T3"
                };
                format!("({source}) {folder}")
            });
        let project = ledger
            .as_ref()
            .and_then(|l| nonempty(&l.project))
            .or_else(|| {
                thread
                    .as_ref()
                    .map(|t| t.project.clone())
                    .filter(|p| !p.is_empty())
            })
            .unwrap_or_else(|| folder.clone());
        let since = ledger
            .as_ref()
            .and_then(|l| l.first_ts.as_deref())
            .and_then(parse_iso8601)
            .or_else(|| thread.as_ref().and_then(|t| t.created_at))
            .or_else(|| session.as_ref().and_then(|s| s.started_at))
            .unwrap_or(process.start_time);
        let parent_threads = thread
            .as_ref()
            .map(ThreadInfo::parent_threads)
            .unwrap_or_default();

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

        agents.push(Agent {
            key,
            kind,
            title,
            project,
            model: arg_value(cmd, "--model")
                .or_else(|| arg_value(cmd, "-m"))
                .unwrap_or_default(),
            thread_id: process.thread_id.clone(),
            session_id: session.as_ref().map(|s| s.session_id.clone()),
            session_status: session.and_then(|s| s.status),
            ledger,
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
        let agents = collect(&[p], |p| Identity {
            thread: (p.thread_id.as_deref() == Some("mcp:launch:abc")).then(|| ThreadInfo {
                title: "Fix login".to_owned(),
                project: "web".to_owned(),
                created_at: Some(500),
                ..ThreadInfo::default()
            }),
            ..Identity::default()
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

    fn session(id: &str, name: Option<&str>) -> SessionFile {
        SessionFile {
            session_id: id.to_owned(),
            name: name.map(str::to_owned),
            status: Some("busy".to_owned()),
            started_at: Some(700),
            ..SessionFile::default()
        }
    }

    fn thread(title: &str) -> ThreadInfo {
        ThreadInfo {
            title: title.to_owned(),
            project: "t3-project".to_owned(),
            created_at: Some(600),
            ..ThreadInfo::default()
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
        // All three sources: session name, ledger project, ledger age.
        let agent = titled(Identity {
            session: Some(session("s", Some("Session name"))),
            ledger: Some(ledger_session("s")),
            thread: Some(thread("T3 title")),
        });
        assert_eq!(agent.key, AgentKey::Session("s".to_owned()));
        assert_eq!(agent.session_id.as_deref(), Some("s"));
        assert_eq!(agent.thread_id.as_deref(), Some("t"));
        assert_eq!(
            (agent.title.as_str(), agent.project.as_str(), agent.since),
            ("Session name", "ledger-project", 500)
        );

        // No session name: the ledger title wins over T3.
        let agent = titled(Identity {
            session: Some(session("s", None)),
            ledger: Some(ledger_session("s")),
            thread: Some(thread("T3 title")),
        });
        assert_eq!(agent.title, "Ledger title");

        // No ledger: T3 title, project and age, still keyed by session.
        let agent = titled(Identity {
            session: Some(session("s", None)),
            ledger: None,
            thread: Some(thread("T3 title")),
        });
        assert_eq!(
            (agent.title.as_str(), agent.project.as_str(), agent.since),
            ("T3 title", "t3-project", 600)
        );
        assert_eq!(agent.key, AgentKey::Session("s".to_owned()));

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

        // Nothing: the thread key, folder label and process start.
        let agent = titled(Identity::default());
        assert_eq!(agent.key, AgentKey::Thread("t".to_owned()));
        assert_eq!(
            (agent.title.as_str(), agent.project.as_str(), agent.since),
            ("(outside T3) app", "app", 1_010)
        );
    }

    #[test]
    fn ledger_state_beats_session_and_t3_status() {
        let mut agent = titled(Identity {
            session: Some(session("s", None)),
            ledger: Some(ledger::Session {
                state: Some(ledger::State {
                    kind: Some("tool".to_owned()),
                    tool: Some("Bash".to_owned()),
                }),
                ..ledger_session("s")
            }),
            thread: None,
        });
        agent.status = Some(ThreadStatus::Working);
        assert_eq!(agent.state().as_deref(), Some("tool Bash"));
        agent.ledger = None;
        assert_eq!(agent.state().as_deref(), Some("busy"));
        agent.session_status = None;
        assert_eq!(agent.state().as_deref(), Some("working"));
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
