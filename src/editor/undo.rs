//! Undo for deleting nodes and groups (#28, phase 1): restores the agents, groups, edges, group
//! membership and spawn links that a delete removed. A restored agent starts fresh: its session
//! process and the backend's log are not brought back.

use gpui::{Context, Window};

use crate::model::{AgentNode, Edge, Graph, Group};

use super::toast::ToastAction;
use super::{GraphEditor, UndoDelete};

/// How many deletes can be undone.
const MAX_UNDO: usize = 10;

/// What `DeleteUndo::restore` did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RestoreReport {
    /// Agents and groups that came back.
    pub restored: usize,
    /// (old name, new name) for those whose name had been taken in the meantime.
    pub renamed: Vec<(String, String)>,
    /// Edges that could not be restored (an end is gone, or they would form a cycle now).
    pub skipped_edges: usize,
}

impl RestoreReport {
    /// The toast text.
    pub fn message(&self) -> String {
        let mut t = format!("{}개를 되돌렸어요. 세션과 로그는 새로 시작해요.", self.restored);
        for (old, new) in &self.renamed {
            t.push_str(&format!(" 이름이 겹쳐서 '{old}'을(를) '{new}'(으)로 바꿔 복원했어요."));
        }
        if self.skipped_edges > 0 {
            t.push_str(&format!(" 연결 {}개는 복원하지 못했어요(순환이거나 끝점이 없어요).", self.skipped_edges));
        }
        t
    }
}

/// `None` when `name` is free in `g`; otherwise the first free `name-2`, `name-3`, ….
fn free_name(g: &Graph, name: &str) -> Option<String> {
    if g.validate_name(name, None).is_ok() {
        return None;
    }
    let base = name.trim();
    let base = if base.is_empty() { "agent" } else { base };
    (2..).map(|i| format!("{base}-{i}")).find(|c| g.validate_name(c, None).is_ok())
}

/// What one delete took out of the graph.
#[derive(Clone, Debug)]
pub struct DeleteUndo {
    nodes: Vec<AgentNode>,
    groups: Vec<Group>,
    edges: Vec<Edge>,
    /// Surviving nodes that lost their `spawned_by` parent: (node, parent).
    spawn_links: Vec<(u64, u64)>,
    /// Surviving groups that lost members: (group id, its member order before).
    member_order: Vec<(u64, Vec<u64>)>,
}

impl DeleteUndo {
    /// Compares the graph before and after a delete. `None` when nothing was removed.
    pub fn between(before: &Graph, after: &Graph) -> Option<Self> {
        let nodes: Vec<AgentNode> = before.nodes.iter().filter(|n| after.node(n.id).is_none()).cloned().collect();
        let groups: Vec<Group> = before.groups.iter().filter(|g| after.group(g.id).is_none()).cloned().collect();
        if nodes.is_empty() && groups.is_empty() {
            return None;
        }
        let edges = before.edges.iter().filter(|e| !after.edges.contains(e)).copied().collect();
        let spawn_links = before
            .nodes
            .iter()
            .filter_map(|n| {
                let now = after.node(n.id)?;
                (n.spawned_by.is_some() && now.spawned_by != n.spawned_by).then(|| (n.id, n.spawned_by.unwrap()))
            })
            .collect();
        let member_order = before
            .groups
            .iter()
            .filter_map(|g| {
                let now = after.group(g.id)?;
                (now.members != g.members).then(|| (g.id, g.members.clone()))
            })
            .collect();
        Some(Self { nodes, groups, edges, spawn_links, member_order })
    }

    /// Puts back what the delete took, skipping anything that conflicts with edits made since
    /// (an id that exists again, an edge whose end is gone or that would now close a cycle). A
    /// name that was taken in the meantime is replaced by a free one.
    pub fn restore(&self, g: &mut Graph) -> RestoreReport {
        let mut report = RestoreReport::default();
        for n in &self.nodes {
            if g.node(n.id).is_none() && g.group(n.id).is_none() {
                let mut n = n.clone();
                if let Some(new) = free_name(g, &n.name) {
                    report.renamed.push((n.name.clone(), new.clone()));
                    n.name = new;
                }
                g.nodes.push(n);
                report.restored += 1;
            }
        }
        for grp in &self.groups {
            if g.group(grp.id).is_none() && g.node(grp.id).is_none() {
                let mut grp = grp.clone();
                grp.members.retain(|m| g.node(*m).is_some());
                if let Some(new) = free_name(g, &grp.name) {
                    report.renamed.push((grp.name.clone(), new.clone()));
                    grp.name = new;
                }
                g.groups.push(grp);
                report.restored += 1;
            }
        }
        for (gid, order) in &self.member_order {
            let nodes_exist: Vec<u64> = order.iter().copied().filter(|m| g.node(*m).is_some()).collect();
            if let Some(grp) = g.group_mut(*gid) {
                let extra: Vec<u64> = grp.members.iter().copied().filter(|m| !nodes_exist.contains(m)).collect();
                grp.members = nodes_exist.into_iter().chain(extra).collect();
            }
        }
        for (id, parent) in &self.spawn_links {
            if g.node(*parent).is_some()
                && let Some(n) = g.node_mut(*id)
                && n.spawned_by.is_none()
            {
                n.spawned_by = Some(*parent);
            }
        }
        for e in &self.edges {
            if g.edges.contains(e) {
                continue;
            }
            // Same rules as drawing the edge by hand (endpoints only, no cycles).
            if g.add_edge(e.from, e.to).is_err() {
                report.skipped_edges += 1;
            }
        }
        report
    }

    fn label(&self) -> String {
        let (n, gr) = (self.nodes.len(), self.groups.len());
        match (n, gr) {
            (_, 0) if n == 1 => format!("'{}'을(를) 삭제했어요", self.nodes[0].name),
            (_, 0) => format!("에이전트 {n}개를 삭제했어요"),
            _ => format!("그룹 {gr}개와 에이전트 {n}개를 삭제했어요"),
        }
    }
}

impl GraphEditor {
    /// Remembers a delete (`before` is the graph just before it) and offers "되돌리기".
    pub(super) fn record_delete(&mut self, before: &Graph) {
        let Some(undo) = DeleteUndo::between(before, &self.graph) else { return };
        let msg = undo.label();
        self.undo_deletes.push(undo);
        if self.undo_deletes.len() > MAX_UNDO {
            self.undo_deletes.remove(0);
        }
        self.notice_action(format!("{msg} · Ctrl+Z로 되돌릴 수 있어요"), "되돌리기", ToastAction::UndoDelete);
    }

    /// Brings back the most recent delete (toast button or Ctrl+Z on the canvas).
    pub(super) fn undo_last_delete(&mut self, cx: &mut Context<Self>) {
        let Some(undo) = self.undo_deletes.pop() else {
            self.notice("되돌릴 삭제가 없어요.");
            cx.notify();
            return;
        };
        self.pull_runtime_graph(cx);
        let report = undo.restore(&mut self.graph);
        self.sync();
        self.toasts.clear_action(&ToastAction::UndoDelete);
        self.notice(report.message());
        cx.notify();
    }

    pub(super) fn undo_delete_action(&mut self, _: &UndoDelete, _: &mut Window, cx: &mut Context<Self>) {
        self.undo_last_delete(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GroupKind, Runtime};

    fn graph_with_group_and_loose_nodes() -> (Graph, u64, u64, u64) {
        let mut g = Graph::default();
        let loose = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let other = g.add_agent(Runtime::ClaudeCli, 300., 0.);
        let gid = g.add_group(GroupKind::Array, 2, Runtime::ClaudeCli, 600., 0.);
        g.edges.push(Edge { from: loose, to: other });
        g.edges.push(Edge { from: other, to: gid });
        (g, loose, other, gid)
    }

    #[test]
    fn restores_a_node_with_its_edges_and_spawn_links() {
        let (mut g, loose, other, _) = graph_with_group_and_loose_nodes();
        g.node_mut(other).unwrap().spawned_by = Some(loose);
        let before = g.clone();
        g.remove_node(loose);
        let undo = DeleteUndo::between(&before, &g).unwrap();
        assert_eq!(g.node(other).unwrap().spawned_by, None);
        assert_eq!(undo.restore(&mut g).restored, 1);
        assert!(g.node(loose).is_some());
        assert!(g.edges.contains(&Edge { from: loose, to: other }));
        assert_eq!(g.node(other).unwrap().spawned_by, Some(loose));
        assert_eq!(g.nodes.len(), before.nodes.len());
    }

    #[test]
    fn restores_a_group_with_members_and_its_edges() {
        let (mut g, _, _, gid) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        g.remove_node(gid);
        assert!(g.group(gid).is_none());
        let undo = DeleteUndo::between(&before, &g).unwrap();
        assert_eq!(undo.restore(&mut g).restored, 3); // two members + the group
        assert_eq!(g.group(gid).unwrap().members, before.group(gid).unwrap().members);
        assert_eq!(g.edges.len(), before.edges.len());
    }

    #[test]
    fn restores_a_group_member_at_its_old_position() {
        let (mut g, _, _, gid) = graph_with_group_and_loose_nodes();
        let leader = g.group(gid).unwrap().members[0];
        let before = g.clone();
        g.remove_node(leader);
        assert_eq!(g.group(gid).unwrap().members.len(), 1);
        let undo = DeleteUndo::between(&before, &g).unwrap();
        undo.restore(&mut g);
        assert_eq!(g.group(gid).unwrap().members, before.group(gid).unwrap().members);
        assert_eq!(g.node(leader).unwrap().group, Some(gid));
    }

    #[test]
    fn skips_edges_whose_ends_are_gone_and_nothing_removed_is_none() {
        let (mut g, loose, other, _) = graph_with_group_and_loose_nodes();
        assert!(DeleteUndo::between(&g, &g.clone()).is_none());
        let before = g.clone();
        g.remove_node(loose);
        let undo = DeleteUndo::between(&before, &g).unwrap();
        g.remove_node(other); // a later delete that the undo must not bring back
        undo.restore(&mut g);
        assert!(g.node(loose).is_some());
        assert!(g.node(other).is_none());
        assert!(!g.edges.contains(&Edge { from: loose, to: other }));
    }

    #[test]
    fn a_name_taken_after_the_delete_is_replaced_and_reported() {
        let (mut g, loose, _, _) = graph_with_group_and_loose_nodes();
        let old_name = g.node(loose).unwrap().name.clone();
        let before = g.clone();
        g.remove_node(loose);
        // A new agent grabs the freed name.
        let squatter = g.add_agent(Runtime::CodexCli, 0., 0.);
        g.node_mut(squatter).unwrap().name = old_name.clone();
        let undo = DeleteUndo::between(&before, &g).unwrap();
        let report = undo.restore(&mut g);
        assert_eq!(report.restored, 1);
        assert_eq!(report.renamed, vec![(old_name.clone(), format!("{old_name}-2"))]);
        assert_eq!(g.node(loose).unwrap().name, format!("{old_name}-2"));
        g.validate_names().unwrap();
        assert!(report.message().contains("바꿔 복원했어요"));
    }

    #[test]
    fn an_edge_that_would_close_a_cycle_is_skipped_and_counted() {
        let mut g = Graph::default();
        let a = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let b = g.add_agent(Runtime::ClaudeCli, 100., 0.);
        let c = g.add_agent(Runtime::ClaudeCli, 200., 0.);
        g.add_edge(a, b).unwrap();
        g.add_edge(b, c).unwrap();
        let before = g.clone();
        g.remove_node(b);
        // While b is gone the user draws c → a; bringing back a → b → c would now loop.
        g.add_edge(c, a).unwrap();
        let undo = DeleteUndo::between(&before, &g).unwrap();
        let report = undo.restore(&mut g);
        assert_eq!(report.restored, 1);
        assert_eq!(report.skipped_edges, 1);
        assert!(g.edges.contains(&Edge { from: a, to: b }));
        assert!(!g.edges.contains(&Edge { from: b, to: c }));
        assert!(report.message().contains("복원하지 못했어요"));
    }
}
