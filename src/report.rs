//! Non-interactive output for scripting: a serializable view of the agent
//! rows, printed as JSON or as a plain-text table.

use std::fmt::Write as _;

use serde::Serialize;

use crate::agents::{Agent, AgentKey, Member};
use crate::t3::ThreadStatus;

/// Stable text form of a row key, shared by the JSON output and the history log.
pub fn key_string(key: &AgentKey) -> String {
    match key {
        AgentKey::Session(id) => format!("session:{id}"),
        AgentKey::Thread(id) => format!("thread:{id}"),
        AgentKey::ThreadPid(id, pid) => format!("thread:{id}:{pid}"),
        AgentKey::Pid(pid) => format!("pid:{pid}"),
        AgentKey::Orphans => "orphans".to_owned(),
    }
}

/// The agent's key as text. A `pid:` key adds the root's start time, so a
/// reused PID over a long log window does not merge two agents.
pub fn agent_key(agent: &Agent) -> String {
    match (&agent.key, agent.members.first()) {
        (AgentKey::Pid(pid), Some(root)) => format!("pid:{pid}@{}", root.start_time),
        (key, _) => key_string(key),
    }
}

#[derive(Serialize)]
pub struct AgentView<'a> {
    pub key: String,
    pub kind: &'a str,
    pub title: &'a str,
    pub project: &'a str,
    pub model: &'a str,
    /// Claude session id from the session file, `null` without one.
    pub session_id: Option<&'a str>,
    /// T3 thread state, `null` outside T3.
    pub status: Option<&'static str>,
    /// ai-ledger state, else the session file's busy or idle, else `status`.
    pub state: Option<String>,
    /// Cost so far in US dollars, from ai-ledger.
    pub cost: Option<f64>,
    /// Tokens in context, from ai-ledger.
    pub context: Option<u64>,
    /// Context window in tokens, from ai-ledger.
    pub window: Option<u64>,
    /// Parent thread id, then the root thread id when it differs.
    pub parent_threads: &'a [String],
    /// Seconds since the Unix epoch.
    pub since: u64,
    /// Percent of one core, summed over members.
    pub cpu: f32,
    /// Memory footprint in bytes, summed over members.
    pub mem: u64,
    pub members: Vec<MemberView<'a>>,
}

#[derive(Serialize)]
pub struct MemberView<'a> {
    pub pid: u32,
    /// Parent PID within the agent tree; `null` for the root.
    pub parent: Option<u32>,
    pub depth: usize,
    pub name: &'a str,
    pub cmd: &'a str,
    pub cpu: f32,
    pub mem: u64,
}

/// Members come root first in depth-first pre-order, so each member's parent
/// is the closest earlier member one level up.
fn member_views(members: &[Member]) -> Vec<MemberView<'_>> {
    let mut path: Vec<u32> = Vec::new();
    members
        .iter()
        .map(|member| {
            path.truncate(member.depth);
            let parent = path.last().copied();
            path.push(member.pid);
            MemberView {
                pid: member.pid,
                parent,
                depth: member.depth,
                name: &member.name,
                cmd: &member.cmd,
                cpu: member.cpu,
                mem: member.mem,
            }
        })
        .collect()
}

pub fn views(agents: &[Agent]) -> Vec<AgentView<'_>> {
    agents
        .iter()
        .map(|agent| AgentView {
            key: agent_key(agent),
            kind: agent.kind,
            title: &agent.title,
            session_id: agent.session_id.as_deref(),
            status: agent.status.map(ThreadStatus::label),
            state: agent.state(),
            cost: agent.ledger.as_ref().and_then(|l| l.cost),
            context: agent.ledger.as_ref().and_then(|l| l.context),
            window: agent.ledger.as_ref().and_then(|l| l.window),
            parent_threads: &agent.parent_threads,
            project: &agent.project,
            model: &agent.model,
            since: agent.since,
            cpu: agent.cpu,
            mem: agent.mem,
            members: member_views(&agent.members),
        })
        .collect()
}

pub fn json(agents: &[Agent]) -> serde_json::Result<String> {
    serde_json::to_string_pretty(&views(agents))
}

pub fn fmt_mem(bytes: u64) -> String {
    let mib = bytes as f64 / (1024.0 * 1024.0);
    if mib >= 1024.0 {
        format!("{:.1} GiB", mib / 1024.0)
    } else {
        format!("{mib:.0} MiB")
    }
}

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_owned()
    } else {
        let mut cut: String = text.chars().take(width - 1).collect();
        cut.push('…');
        cut
    }
}

pub fn table(agents: &[Agent]) -> String {
    let mut out = format!(
        "{:<44} {:<6} {:<20} {:>5} {:>7} {:>10}\n",
        "TITLE", "KIND", "PROJECT", "PROCS", "CPU%", "MEM"
    );
    for agent in agents {
        let _ = writeln!(
            out,
            "{:<44} {:<6} {:<20} {:>5} {:>7.1} {:>10}",
            truncate(&agent.title, 44),
            agent.kind,
            truncate(&agent.project, 20),
            agent.members.len(),
            agent.cpu,
            fmt_mem(agent.mem),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(pid: u32, depth: usize, name: &str) -> Member {
        Member {
            pid,
            start_time: 0,
            depth,
            name: name.to_owned(),
            cmd: name.to_owned(),
            cpu: 1.5,
            mem: 1024,
        }
    }

    fn agent() -> Agent {
        Agent {
            key: AgentKey::Thread("abc".to_owned()),
            kind: "claude",
            title: "Fix the build".to_owned(),
            project: "app".to_owned(),
            model: "opus".to_owned(),
            since: 1_700_000_000,
            cpu: 6.0,
            mem: 4096,
            members: vec![
                member(10, 0, "claude"),
                member(11, 1, "zsh"),
                member(12, 2, "cargo"),
                member(13, 1, "node"),
            ],
            thread_id: Some("abc".to_owned()),
            session_id: None,
            session_status: None,
            ledger: None,
            parent_threads: Vec::new(),
            status: None,
        }
    }

    #[test]
    fn key_strings_are_distinct() {
        assert_eq!(key_string(&AgentKey::Session("s".into())), "session:s");
        assert_eq!(key_string(&AgentKey::Thread("t".into())), "thread:t");
        assert_eq!(
            key_string(&AgentKey::ThreadPid("t".into(), 7)),
            "thread:t:7"
        );
        assert_eq!(key_string(&AgentKey::Pid(7)), "pid:7");
    }

    #[test]
    fn json_has_expected_shape() {
        let value: serde_json::Value = serde_json::from_str(&json(&[agent()]).unwrap()).unwrap();
        let row = &value[0];
        assert_eq!(row["key"], "thread:abc");
        assert_eq!(row["kind"], "claude");
        assert_eq!(row["title"], "Fix the build");
        assert_eq!(row["project"], "app");
        assert_eq!(row["model"], "opus");
        assert_eq!(row["since"], 1_700_000_000);
        assert_eq!(row["cpu"], 6.0);
        assert_eq!(row["mem"], 4096);
        assert!(row["session_id"].is_null() && row["cost"].is_null() && row["context"].is_null());
        let members = row["members"].as_array().unwrap();
        assert_eq!(members.len(), 4);
        assert_eq!(members[2]["name"], "cargo");
        assert_eq!(members[2]["depth"], 2);
        assert_eq!(members[2]["mem"], 1024);
        assert_eq!(members[2]["cpu"], 1.5);
    }

    #[test]
    fn json_carries_session_and_ledger_figures() {
        let mut agent = agent();
        agent.key = AgentKey::Session("s1".to_owned());
        agent.session_id = Some("s1".to_owned());
        agent.session_status = Some("idle".to_owned());
        agent.ledger = Some(crate::ledger::Session {
            session_id: "s1".to_owned(),
            cost: Some(3.2),
            context: Some(820),
            window: Some(1_000),
            ..Default::default()
        });
        let value: serde_json::Value = serde_json::from_str(&json(&[agent]).unwrap()).unwrap();
        let row = &value[0];
        assert_eq!(row["key"], "session:s1");
        assert_eq!(row["session_id"], "s1");
        assert_eq!(row["state"], "idle");
        assert_eq!(row["cost"], 3.2);
        assert_eq!(row["context"], 820);
        assert_eq!(row["window"], 1_000);
    }

    #[test]
    fn member_parents_follow_tree() {
        let agent = agent();
        let parents: Vec<Option<u32>> = member_views(&agent.members)
            .iter()
            .map(|m| m.parent)
            .collect();
        assert_eq!(parents, [None, Some(10), Some(11), Some(10)]);
    }

    #[test]
    fn table_lists_each_agent() {
        let out = table(&[agent()]);
        assert_eq!(out.lines().count(), 2);
        assert!(out.contains("Fix the build"));
        assert!(out.contains("0 MiB"));
    }
}
