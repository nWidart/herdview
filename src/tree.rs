//! Nests delegated T3 threads under the row of the thread that started them
//! and flattens the result into the visible table rows.

use std::collections::{HashMap, HashSet};

use crate::agents::{Agent, AgentKey};

/// One visible table row. Indexes point into the agent list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRow {
    pub agent: usize,
    pub depth: usize,
    /// Shown only because a descendant passes the filter.
    pub context: bool,
    /// Has at least one child row that passes the filter.
    pub has_children: bool,
    pub collapsed: bool,
    /// Descendants hidden by collapsing, whose totals this row includes.
    pub hidden: Vec<usize>,
}

/// For each agent, the index of the agent it nests under. An agent nests
/// under the nearest of its `parent_threads` that has a row of its own.
/// Links that would form a cycle are dropped.
fn parents(agents: &[Agent]) -> Vec<Option<usize>> {
    let by_thread: HashMap<&str, usize> = agents
        .iter()
        .enumerate()
        .filter_map(|(index, agent)| match &agent.key {
            AgentKey::Thread(id) => Some((id.as_str(), index)),
            _ => None,
        })
        .collect();
    let mut parent: Vec<Option<usize>> = agents
        .iter()
        .enumerate()
        .map(|(index, agent)| {
            agent
                .parent_threads
                .iter()
                .filter_map(|id| by_thread.get(id.as_str()).copied())
                .find(|&found| found != index)
        })
        .collect();
    for start in 0..agents.len() {
        let mut current = parent[start];
        let mut steps = 0;
        while let Some(index) = current {
            if index == start || steps > agents.len() {
                parent[start] = None;
                break;
            }
            current = parent[index];
            steps += 1;
        }
    }
    parent
}

/// Builds the visible rows. Siblings keep the order of `agents`, so sorting
/// the agent list sorts each level. `shown[i]` says whether agent `i` passes
/// the filter; an agent that does not is still shown, as context, when one
/// of its descendants does.
pub fn build(agents: &[Agent], shown: &[bool], collapsed: &HashSet<AgentKey>) -> Vec<ViewRow> {
    let parent = parents(agents);
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); agents.len()];
    let mut roots = Vec::new();
    for (index, link) in parent.iter().enumerate() {
        match link {
            Some(up) => children[*up].push(index),
            None => roots.push(index),
        }
    }

    // An agent is visible when it or any descendant passes the filter.
    fn visible(
        index: usize,
        children: &[Vec<usize>],
        shown: &[bool],
        memo: &mut [Option<bool>],
    ) -> bool {
        if let Some(known) = memo[index] {
            return known;
        }
        let mut any = shown[index];
        for &child in &children[index] {
            any |= visible(child, children, shown, memo);
        }
        memo[index] = Some(any);
        any
    }
    let mut memo = vec![None; agents.len()];
    for index in 0..agents.len() {
        visible(index, &children, shown, &mut memo);
    }
    let visible = |index: usize| memo[index] == Some(true);

    fn descendants(
        index: usize,
        children: &[Vec<usize>],
        keep: &dyn Fn(usize) -> bool,
        out: &mut Vec<usize>,
    ) {
        for &child in &children[index] {
            if keep(child) {
                out.push(child);
                descendants(child, children, keep, out);
            }
        }
    }

    let mut rows = Vec::new();
    let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&root| (root, 0)).collect();
    while let Some((index, depth)) = stack.pop() {
        if !visible(index) {
            continue;
        }
        let kids: Vec<usize> = children[index]
            .iter()
            .copied()
            .filter(|&kid| visible(kid))
            .collect();
        let is_collapsed = !kids.is_empty() && collapsed.contains(&agents[index].key);
        let mut hidden = Vec::new();
        if is_collapsed {
            descendants(index, &children, &visible, &mut hidden);
        } else {
            stack.extend(kids.iter().rev().map(|&kid| (kid, depth + 1)));
        }
        rows.push(ViewRow {
            agent: index,
            depth,
            context: !shown[index],
            has_children: !kids.is_empty(),
            collapsed: is_collapsed,
            hidden,
        });
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, parents: &[&str]) -> Agent {
        Agent {
            key: AgentKey::Thread(id.to_owned()),
            kind: "claude",
            title: id.to_owned(),
            project: String::new(),
            model: String::new(),
            parent_threads: parents.iter().map(|p| (*p).to_owned()).collect(),
            status: None,
            since: 0,
            cpu: 0.0,
            mem: 0,
            members: Vec::new(),
        }
    }

    fn layout(rows: &[ViewRow], agents: &[Agent]) -> Vec<(String, usize)> {
        rows.iter()
            .map(|row| (agents[row.agent].title.clone(), row.depth))
            .collect()
    }

    fn pairs(items: &[(&str, usize)]) -> Vec<(String, usize)> {
        items.iter().map(|(t, d)| ((*t).to_owned(), *d)).collect()
    }

    #[test]
    fn nests_children_in_agent_order() {
        let agents = [
            agent("b1", &["b"]),
            agent("a", &[]),
            agent("b", &[]),
            agent("a1", &["a"]),
            agent("a1x", &["a1", "a"]),
            agent("b2", &["b"]),
        ];
        let rows = build(&agents, &[true; 6], &HashSet::new());
        assert_eq!(
            layout(&rows, &agents),
            pairs(&[
                ("a", 0),
                ("a1", 1),
                ("a1x", 2),
                ("b", 0),
                ("b1", 1),
                ("b2", 1)
            ])
        );
        assert!(rows[0].has_children && !rows[2].has_children);
    }

    #[test]
    fn missing_parent_falls_back_to_root_then_top_level() {
        let agents = [
            agent("root", &[]),
            agent("grandchild", &["gone", "root"]),
            agent("orphan", &["gone"]),
        ];
        let rows = build(&agents, &[true; 3], &HashSet::new());
        assert_eq!(
            layout(&rows, &agents),
            pairs(&[("root", 0), ("grandchild", 1), ("orphan", 0)])
        );
    }

    #[test]
    fn cycles_do_not_hang_or_vanish() {
        let agents = [agent("a", &["b"]), agent("b", &["a"])];
        let rows = build(&agents, &[true; 2], &HashSet::new());
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn collapsed_parent_hides_and_counts_descendants() {
        let agents = [
            agent("a", &[]),
            agent("a1", &["a"]),
            agent("a1x", &["a1"]),
            agent("z", &[]),
        ];
        let collapsed = HashSet::from([AgentKey::Thread("a".to_owned())]);
        let rows = build(&agents, &[true; 4], &collapsed);
        assert_eq!(layout(&rows, &agents), pairs(&[("a", 0), ("z", 0)]));
        assert!(rows[0].collapsed);
        assert_eq!(rows[0].hidden, [1, 2]);
        // Collapsing a row without children is a no-op.
        let collapsed = HashSet::from([AgentKey::Thread("z".to_owned())]);
        assert!(!build(&agents, &[true; 4], &collapsed)[3].collapsed);
    }

    #[test]
    fn filtered_child_keeps_parent_as_context() {
        let agents = [agent("a", &[]), agent("a1", &["a"]), agent("b", &[])];
        let rows = build(&agents, &[false, true, false], &HashSet::new());
        assert_eq!(layout(&rows, &agents), pairs(&[("a", 0), ("a1", 1)]));
        assert!(rows[0].context && !rows[1].context);
    }
}
