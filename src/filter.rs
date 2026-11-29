//! Search matching: which agents and processes a query hits, and how to
//! name the hits in one short line.

use crate::agents::{Agent, Member};

/// A case-insensitive substring query. An empty query matches everything.
#[derive(Clone, Debug, Default)]
pub struct Query {
    needle: String,
}

/// Why an agent matched. `members` holds indexes into `Agent::members`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentMatch {
    pub members: Vec<usize>,
}

impl Query {
    pub fn new(text: &str) -> Self {
        Self {
            needle: text.trim().to_lowercase(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.needle.is_empty()
    }

    fn hits(&self, text: &str) -> bool {
        text.to_lowercase().contains(&self.needle)
    }

    pub fn matches_member(&self, member: &Member) -> bool {
        !self.is_empty() && (self.hits(&member.name) || self.hits(&member.cmd))
    }

    /// Returns `None` when the agent does not match. An agent matches when
    /// any member's name or command line, its title or its project contains
    /// the query.
    pub fn match_agent(&self, agent: &Agent) -> Option<AgentMatch> {
        if self.is_empty() {
            return Some(AgentMatch::default());
        }
        let members: Vec<usize> = agent
            .members
            .iter()
            .enumerate()
            .filter(|(_, member)| self.matches_member(member))
            .map(|(index, _)| index)
            .collect();
        (!members.is_empty() || self.hits(&agent.title) || self.hits(&agent.project))
            .then_some(AgentMatch { members })
    }
}

/// Names the matched processes, most frequent first, ties in order of first
/// appearance: `cargo ×2, rustc`.
pub fn summarize<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for name in names {
        match counts.iter_mut().find(|(seen, _)| *seen == name) {
            Some((_, count)) => *count += 1,
            None => counts.push((name, 1)),
        }
    }
    // Stable sort keeps first-appearance order among equal counts.
    counts.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    counts
        .iter()
        .map(|(name, count)| match count {
            1 => (*name).to_owned(),
            _ => format!("{name} ×{count}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Indexes of the matched members plus all their ancestors, in tree order.
/// `members` is in depth-first order, so a member's parent is the nearest
/// earlier member with a smaller depth.
pub fn with_ancestors(members: &[Member], matched: &[usize]) -> Vec<usize> {
    let mut keep = vec![false; members.len()];
    for &index in matched {
        if index >= members.len() || keep[index] {
            continue;
        }
        keep[index] = true;
        let mut depth = members[index].depth;
        for ancestor in (0..index).rev() {
            if depth == 0 {
                break;
            }
            if members[ancestor].depth < depth {
                depth = members[ancestor].depth;
                keep[ancestor] = true;
            }
        }
    }
    (0..members.len()).filter(|&index| keep[index]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::AgentKey;

    fn member(depth: usize, name: &str, cmd: &str) -> Member {
        Member {
            pid: 0,
            start_time: 0,
            depth,
            name: name.to_owned(),
            cmd: cmd.to_owned(),
            cpu: 0.0,
            mem: 0,
        }
    }

    fn agent(title: &str, project: &str, members: Vec<Member>) -> Agent {
        Agent {
            key: AgentKey::Pid(1),
            kind: "claude",
            title: title.to_owned(),
            project: project.to_owned(),
            model: String::new(),
            thread_id: None,
            session_id: None,
            session_status: None,
            ledger: None,
            parent_threads: Vec::new(),
            status: None,
            since: 0,
            cpu: 0.0,
            mem: 0,
            members,
        }
    }

    fn tree() -> Vec<Member> {
        vec![
            member(0, "claude", "claude --model opus"),
            member(1, "zsh", "/bin/zsh -c cargo test"),
            member(2, "cargo", "cargo test"),
            member(3, "rustc", "rustc --crate-name app"),
            member(1, "node", "node mcp-server.js"),
            member(2, "Cargo", "cargo build"),
        ]
    }

    #[test]
    fn matches_name_and_command_line_case_insensitively() {
        let found = Query::new("CARGO").match_agent(&agent("t", "p", tree()));
        assert_eq!(found.unwrap().members, [1, 2, 5]);

        let found = Query::new("crate-name").match_agent(&agent("t", "p", tree()));
        assert_eq!(found.unwrap().members, [3]);
    }

    #[test]
    fn matches_title_or_project_without_members() {
        let agent = agent("Fix Login", "web-app", tree());
        assert_eq!(
            Query::new("login").match_agent(&agent),
            Some(AgentMatch::default())
        );
        assert_eq!(
            Query::new("WEB").match_agent(&agent),
            Some(AgentMatch::default())
        );
        assert_eq!(Query::new("python").match_agent(&agent), None);
    }

    #[test]
    fn empty_query_matches_everything_without_member_hits() {
        let query = Query::new("  ");
        assert!(query.is_empty());
        assert_eq!(
            query.match_agent(&agent("t", "p", tree())),
            Some(AgentMatch::default())
        );
        assert!(!query.matches_member(&tree()[0]));
    }

    #[test]
    fn summary_counts_and_orders() {
        assert_eq!(
            summarize(["rustc", "cargo", "cargo", "zsh"]),
            "cargo ×2, rustc, zsh"
        );
        assert_eq!(summarize([]), "");
    }

    #[test]
    fn ancestors_are_kept_in_tree_order() {
        let members = tree();
        assert_eq!(with_ancestors(&members, &[3]), [0, 1, 2, 3]);
        assert_eq!(with_ancestors(&members, &[5]), [0, 4, 5]);
        assert_eq!(with_ancestors(&members, &[5, 2]), [0, 1, 2, 4, 5]);
        assert_eq!(with_ancestors(&members, &[0]), [0]);
        assert!(with_ancestors(&members, &[]).is_empty());
    }
}
