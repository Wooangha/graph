//! Undo/redo for canvas edits (E1). Each user edit (layout, move, add on the canvas, connect, edge delete,
//! duplicate, paste, delete) is kept as a (before, after) diff of only the nodes, edges and groups it
//! touched. Undo applies the inverse on top of the current graph, so agents an agent created in
//! the meantime stay. A restored agent starts fresh: its session and the backend's log are not
//! brought back.

use std::collections::{BTreeSet, HashMap};

use gpui::{Context, Window};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::machines::MachineId;
use crate::model::{AgentNode, Edge, Graph, Group};

use super::canvas::PendingDelete;
use super::clip::NudgeRun;
use super::toast::Severity;
use super::{GraphEditor, Redo, Undo};

/// How many edits of one graph can be undone.
pub const MAX_UNDO: usize = 50;

fn json<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// `cur` with every top-level field that differs between `from` and `to` set to its `to` value;
/// fields nobody touched keep their current value.
fn patch<T: Serialize + DeserializeOwned>(cur: &mut T, from: &T, to: &T) {
    let (Value::Object(from), Value::Object(to), Value::Object(mut out)) = (json(from), json(to), json(cur)) else {
        return;
    };
    for (k, v) in to {
        if from.get(&k) != Some(&v) {
            out.insert(k, v);
        }
    }
    if let Ok(next) = serde_json::from_value(Value::Object(out)) {
        *cur = next;
    }
}

/// `None` when `name` is free in `g`; otherwise the first free `name-2`, `name-3`, ….
pub(super) fn free_name(g: &Graph, name: &str) -> Option<String> {
    if g.validate_name(name, None).is_ok() {
        return None;
    }
    let base = name.trim();
    let base = if base.is_empty() { "agent" } else { base };
    (2..).map(|i| format!("{base}-{i}")).find(|c| g.validate_name(c, None).is_ok())
}

/// What applying a diff did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApplyReport {
    /// Agents and groups that came back.
    pub restored: usize,
    /// (old name, new name) for those whose name had been taken in the meantime.
    pub renamed: Vec<(String, String)>,
    /// Edges that could not be added (an end is gone, or they would form a cycle now).
    pub skipped_edges: usize,
    /// Changed agents or groups that have disappeared since, so were left alone.
    pub missing: usize,
}

impl ApplyReport {
    /// The toast text after an undo (`redo == false`) or a redo.
    pub fn message(&self, label: &str, redo: bool) -> String {
        let mut t = format!("{label} {}", if redo { "다시 실행했어요." } else { "되돌렸어요." });
        if self.restored > 0 {
            t.push_str(&format!(" 되살린 {}개는 세션과 로그를 새로 시작해요.", self.restored));
        }
        for (old, new) in &self.renamed {
            t.push_str(&format!(" 이름이 겹쳐서 '{old}'을(를) '{new}'(으)로 바꿔 복원했어요."));
        }
        if self.skipped_edges > 0 {
            t.push_str(&format!(" 연결 {}개는 복원하지 못했어요(순환이거나 끝점이 없어요).", self.skipped_edges));
        }
        if self.missing > 0 {
            t.push_str(&format!(" 그 사이 사라진 항목 {}개는 건너뛰었어요.", self.missing));
        }
        t
    }
}

/// The nodes, groups and edges one edit changed: (id, before, after), `None` meaning absent.
#[derive(Clone, Debug, Default)]
pub struct GraphDiff {
    nodes: Vec<(u64, Option<AgentNode>, Option<AgentNode>)>,
    groups: Vec<(u64, Option<Group>, Option<Group>)>,
    /// (edge, there before, there after).
    edges: Vec<(Edge, bool, bool)>,
}

impl GraphDiff {
    /// What changed from `before` to `after`; `None` when nothing did.
    pub fn between(before: &Graph, after: &Graph) -> Option<Self> {
        let ids = |g: &Graph| g.nodes.iter().map(|n| n.id).collect::<BTreeSet<u64>>();
        let nodes: Vec<_> = ids(before)
            .union(&ids(after))
            .filter_map(|&id| {
                let (b, a) = (before.node(id), after.node(id));
                (json(&b) != json(&a)).then(|| (id, b.cloned(), a.cloned()))
            })
            .collect();
        let gids = |g: &Graph| g.groups.iter().map(|x| x.id).collect::<BTreeSet<u64>>();
        let groups: Vec<_> = gids(before)
            .union(&gids(after))
            .filter_map(|&id| {
                let (b, a) = (before.group(id), after.group(id));
                (json(&b) != json(&a)).then(|| (id, b.cloned(), a.cloned()))
            })
            .collect();
        let edges: Vec<_> = before
            .edges
            .iter()
            .filter(|e| !after.edges.contains(e))
            .map(|e| (*e, true, false))
            .chain(after.edges.iter().filter(|e| !before.edges.contains(e)).map(|e| (*e, false, true)))
            .collect();
        (!nodes.is_empty() || !groups.is_empty() || !edges.is_empty()).then_some(Self { nodes, groups, edges })
    }

    /// The diff that goes back.
    pub fn inverse(&self) -> Self {
        Self {
            nodes: self.nodes.iter().map(|(id, b, a)| (*id, a.clone(), b.clone())).collect(),
            groups: self.groups.iter().map(|(id, b, a)| (*id, a.clone(), b.clone())).collect(),
            edges: self.edges.iter().map(|(e, b, a)| (*e, *a, *b)).collect(),
        }
    }

    /// Takes in a later edit that only changed agents (moves). `None` when the two cancel out.
    fn then(mut self, next: Self) -> Option<Self> {
        for (id, b2, a2) in next.nodes {
            match self.nodes.iter_mut().find(|n| n.0 == id) {
                Some((_, _, Some(a1))) => {
                    if let (Some(b2), Some(a2)) = (&b2, &a2) {
                        patch(a1, b2, a2);
                    }
                }
                _ => self.nodes.push((id, b2, a2)),
            }
        }
        self.nodes.retain(|(_, b, a)| json(b) != json(a));
        (!self.nodes.is_empty() || !self.groups.is_empty() || !self.edges.is_empty()).then_some(self)
    }

    /// Agents in `g` that applying this diff would delete (directly or with their group).
    pub fn deletes(&self, g: &Graph) -> Vec<u64> {
        let mut out: Vec<u64> = self
            .nodes
            .iter()
            .filter(|(id, b, a)| b.is_some() && a.is_none() && g.node(*id).is_some())
            .map(|n| n.0)
            .collect();
        for (gid, b, a) in &self.groups {
            if b.is_some()
                && a.is_none()
                && let Some(grp) = g.group(*gid)
            {
                out.extend(grp.members.iter().copied().filter(|m| g.node(*m).is_some()));
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Moves `g` from this diff's before to its after, only where the diff touched it. Anything
    /// that conflicts with edits made since (an id that exists again, an edge whose end is gone or
    /// that would now close a cycle, a changed item that is gone) is skipped and reported.
    pub fn apply(&self, g: &mut Graph) -> ApplyReport {
        let mut report = ApplyReport::default();
        for (e, b, a) in &self.edges {
            if *b && !*a {
                g.edges.retain(|x| x != e);
            }
        }
        for (id, b, a) in &self.nodes {
            match (b, a) {
                (None, Some(n)) if g.node(*id).is_none() && g.group(*id).is_none() => {
                    let mut n = n.clone();
                    if let Some(new) = free_name(g, &n.name) {
                        report.renamed.push((n.name.clone(), new.clone()));
                        n.name = new;
                    }
                    g.nodes.push(n);
                    report.restored += 1;
                }
                (Some(b), Some(a)) => match g.node_mut(*id) {
                    Some(cur) => patch(cur, b, a),
                    None => report.missing += 1,
                },
                _ => {}
            }
        }
        for (id, b, a) in &self.groups {
            match (b, a) {
                (None, Some(grp)) if g.group(*id).is_none() && g.node(*id).is_none() => {
                    let mut grp = grp.clone();
                    if let Some(new) = free_name(g, &grp.name) {
                        report.renamed.push((grp.name.clone(), new.clone()));
                        grp.name = new;
                    }
                    g.groups.push(grp);
                    report.restored += 1;
                }
                (Some(b), Some(a)) => match g.group_mut(*id) {
                    Some(cur) => patch(cur, b, a),
                    None => report.missing += 1,
                },
                _ => {}
            }
        }
        for (id, b, a) in &self.groups {
            if b.is_some() && a.is_none() && g.group(*id).is_some() {
                g.remove_node(*id);
            }
        }
        for (id, b, a) in &self.nodes {
            if b.is_some() && a.is_none() && g.node(*id).is_some() {
                g.remove_node(*id);
            }
        }
        for (e, b, a) in &self.edges {
            if !*b && *a && !g.edges.contains(e) {
                // Same rules as drawing the edge by hand (endpoints only, no cycles).
                if g.add_edge(e.from, e.to).is_err() {
                    report.skipped_edges += 1;
                }
            }
        }
        tidy(g);
        report
    }
}

/// Keeps group membership and spawn links consistent after a partial apply: members that are
/// gone leave their group, agents that point at a group join its member list, and spawn links to
/// agents that are gone are dropped.
fn tidy(g: &mut Graph) {
    let node_ids: BTreeSet<u64> = g.nodes.iter().map(|n| n.id).collect();
    let group_ids: BTreeSet<u64> = g.groups.iter().map(|x| x.id).collect();
    for grp in &mut g.groups {
        grp.members.retain(|m| node_ids.contains(m));
    }
    let mut joins: Vec<(u64, u64)> = Vec::new();
    for n in &mut g.nodes {
        if n.group.is_some_and(|gid| !group_ids.contains(&gid)) {
            n.group = None;
        }
        if let Some(gid) = n.group {
            joins.push((gid, n.id));
        }
        if n.spawned_by.is_some_and(|p| !node_ids.contains(&p)) {
            n.spawned_by = None;
        }
    }
    for (gid, id) in joins {
        if let Some(grp) = g.group_mut(gid)
            && !grp.members.contains(&id)
        {
            grp.members.push(id);
        }
    }
}

/// One recorded edit.
#[derive(Clone, Debug)]
pub struct UndoEntry {
    pub id: u64,
    pub label: String,
    diff: GraphDiff,
}

/// The undo and redo stacks of one graph.
#[derive(Clone, Debug, Default)]
pub struct History {
    undo: Vec<UndoEntry>,
    redo: Vec<UndoEntry>,
}

/// Which graph a history belongs to.
pub type GraphKey = (MachineId, String);

/// What `Histories::step` did.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Nothing to undo / redo, or the entry on top is not the one that was confirmed.
    Nothing,
    /// The step would delete these live agents: ask first (the entry stays on its stack).
    Confirm { entry: u64, ids: Vec<u64> },
    /// Applied (the entry moved to the other stack).
    Applied { label: String, report: ApplyReport },
}

/// Every graph's history, keyed by machine and graph.
#[derive(Debug, Default)]
pub struct Histories {
    by_graph: HashMap<GraphKey, History>,
    next_id: u64,
}

impl Histories {
    /// Records an edit from `before` to `after` if the editor accepted it (`sync()` said yes)
    /// and it changed something. A new edit clears the redo stack. Returns the entry's id.
    pub fn commit(
        &mut self,
        key: &GraphKey,
        accepted: bool,
        before: &Graph,
        after: &Graph,
        label: &str,
    ) -> Option<u64> {
        if !accepted {
            return None;
        }
        let diff = GraphDiff::between(before, after)?;
        self.next_id += 1;
        let id = self.next_id;
        let h = self.by_graph.entry(key.clone()).or_default();
        h.redo.clear();
        h.undo.push(UndoEntry { id, label: label.to_string(), diff });
        if h.undo.len() > MAX_UNDO {
            h.undo.remove(0);
        }
        Some(id)
    }

    /// Like `commit`, but joins the edit to `entry` when that is still the next one to undo.
    /// Returns the entry that holds the edit; `None` also when the two cancelled out and
    /// nothing is left to undo.
    pub fn commit_into(
        &mut self,
        key: &GraphKey,
        entry: Option<u64>,
        accepted: bool,
        before: &Graph,
        after: &Graph,
        label: &str,
    ) -> Option<u64> {
        if entry.is_none() || self.top(key) != entry {
            return self.commit(key, accepted, before, after, label);
        }
        if !accepted {
            return None;
        }
        let next = GraphDiff::between(before, after)?;
        let h = self.by_graph.get_mut(key)?;
        h.redo.clear();
        let mut top = h.undo.pop()?;
        top.diff = top.diff.then(next)?;
        h.undo.push(top);
        entry
    }

    /// The id of the entry the next undo would take back.
    pub fn top(&self, key: &GraphKey) -> Option<u64> {
        self.by_graph.get(key)?.undo.last().map(|e| e.id)
    }

    #[cfg(test)]
    pub fn can_undo(&self, key: &GraphKey) -> bool {
        self.by_graph.get(key).is_some_and(|h| !h.undo.is_empty())
    }

    #[cfg(test)]
    pub fn can_redo(&self, key: &GraphKey) -> bool {
        self.by_graph.get(key).is_some_and(|h| !h.redo.is_empty())
    }

    /// Forgets a graph's history. Returns whether there was any.
    pub fn clear(&mut self, key: &GraphKey) -> bool {
        self.by_graph.remove(key).is_some_and(|h| !h.undo.is_empty() || !h.redo.is_empty())
    }

    /// A graph push failed. The backend refusing it means the recorded diffs no longer match
    /// what it holds, so that graph's history goes; a transport failure is sent again and
    /// changes nothing. Returns whether a history was dropped.
    pub fn push_failed(&mut self, key: &GraphKey, transport: bool) -> bool {
        !transport && self.clear(key)
    }

    /// Undoes (or redoes) the top entry on `g`. If that would delete an agent for which `live`
    /// is true (running, or with a session), nothing happens until it is called again with
    /// `confirmed` set to that entry's id.
    pub fn step(
        &mut self,
        key: &GraphKey,
        redo: bool,
        g: &mut Graph,
        live: impl Fn(u64) -> bool,
        confirmed: Option<u64>,
    ) -> Step {
        let Some(h) = self.by_graph.get_mut(key) else { return Step::Nothing };
        let (from, to) = if redo { (&mut h.redo, &mut h.undo) } else { (&mut h.undo, &mut h.redo) };
        let Some(top) = from.last() else { return Step::Nothing };
        if confirmed.is_some_and(|id| id != top.id) {
            return Step::Nothing;
        }
        let diff = if redo { top.diff.clone() } else { top.diff.inverse() };
        let ids: Vec<u64> = diff.deletes(g).into_iter().filter(|id| live(*id)).collect();
        if !ids.is_empty() && confirmed != Some(top.id) {
            return Step::Confirm { entry: top.id, ids };
        }
        let entry = from.pop().expect("checked above");
        let report = diff.apply(g);
        let label = entry.label.clone();
        to.push(entry);
        Step::Applied { label, report }
    }
}

impl GraphEditor {
    fn undo_key(&self) -> GraphKey {
        (self.active_machine.clone(), self.active_graph_id.clone())
    }

    /// Starts a user edit: takes in what agents changed first, then remembers the graph.
    pub(super) fn begin_edit(&mut self, cx: &mut Context<Self>) -> Graph {
        self.pull_runtime_graph(cx);
        self.graph.clone()
    }

    /// Sends a user edit started with `begin_edit` and records it for undo when it went out.
    pub(super) fn commit_edit(&mut self, before: Graph, label: &str) -> Option<u64> {
        let accepted = self.sync();
        let key = self.undo_key();
        let id = self.histories.commit(&key, accepted, &before, &self.graph, label);
        self.prune_undo_toasts();
        id
    }

    /// `commit_edit` for an arrow-key move of `ids`: moves in quick succession are one entry.
    pub(super) fn commit_nudge(&mut self, before: Graph, ids: Vec<u64>, now: std::time::Instant) {
        let accepted = self.sync();
        let key = self.undo_key();
        let run = self.nudge_run.take().filter(|r| r.continues(&key, &ids, now)).map(|r| r.entry);
        let entry = self.histories.commit_into(&key, run, accepted, &before, &self.graph, "이동을");
        self.nudge_run = entry.map(|e| NudgeRun::new(key, ids, now, e));
        self.prune_undo_toasts();
    }

    /// A delete's "되돌리기" only works while that delete is the next thing to undo.
    fn prune_undo_toasts(&mut self) {
        let top = self.histories.top(&self.undo_key());
        self.toasts.retain_undo(top);
    }

    /// The backend refused a graph push: that graph's history no longer matches it.
    pub(super) fn watch_graph_rejections(&mut self) {
        let seen = self.runtime.binding().map_or(0, |b| b.graph_rejections());
        if seen == self.graph_rejections_seen {
            return;
        }
        self.graph_rejections_seen = seen;
        let key = self.undo_key();
        if self.histories.push_failed(&key, false) {
            self.prune_undo_toasts();
            self.notice_with(
                Severity::Warn,
                "백엔드가 그래프 변경을 받지 않아서 이 그래프의 되돌리기 기록을 비웠어요.",
            );
        }
    }

    /// Undo (`redo == false`) or redo, asking first when it would delete a live agent.
    /// `confirmed` is the entry the user accepted in the confirm bar.
    pub(super) fn history_step(&mut self, redo: bool, confirmed: Option<u64>, cx: &mut Context<Self>) {
        if !self.guard_edit(cx) {
            return;
        }
        self.pull_runtime_graph(cx);
        let key = self.undo_key();
        let live: std::collections::HashSet<u64> = {
            let s = self.runtime.lock();
            s.nodes
                .iter()
                .filter(|(_, n)| n.status == crate::runtime::Status::Running || n.session_id.is_some())
                .map(|(id, _)| *id)
                .collect()
        };
        let mut graph = self.graph.clone();
        match self.histories.step(&key, redo, &mut graph, |id| live.contains(&id), confirmed) {
            Step::Nothing if confirmed.is_some() => {
                self.notice("그 사이 다른 편집이 있어서 취소했어요. 다시 시도해 주세요.");
            }
            Step::Nothing => {
                self.notice(if redo {
                    "다시 실행할 편집이 없어요."
                } else {
                    "되돌릴 편집이 없어요."
                });
            }
            Step::Confirm { entry, ids } => {
                self.pending_delete = Some(PendingDelete::Undo { redo, entry, ids });
            }
            Step::Applied { label, report } => {
                self.graph = graph;
                self.sync();
                if self.selected.is_some_and(|s| self.graph.node(s).is_none() && self.graph.group(s).is_none()) {
                    self.select(None, cx);
                }
                self.multi.retain(|id| self.graph.node(*id).is_some() || self.graph.group(*id).is_some());
                self.prune_undo_toasts();
                self.notice(report.message(&label, redo));
            }
        }
        cx.notify();
    }

    /// The toast's "되돌리기": only while its entry is still the next undo.
    pub(super) fn undo_entry(&mut self, entry: u64, cx: &mut Context<Self>) {
        if self.histories.top(&self.undo_key()) != Some(entry) {
            self.prune_undo_toasts();
            cx.notify();
            return;
        }
        self.history_step(false, None, cx);
    }

    pub(super) fn undo_action(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        self.history_step(false, None, cx);
    }

    pub(super) fn redo_action(&mut self, _: &Redo, _: &mut Window, cx: &mut Context<Self>) {
        self.history_step(true, None, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GroupKind, Runtime};

    fn key() -> GraphKey {
        (MachineId::Local, "g".into())
    }

    fn graph_with_group_and_loose_nodes() -> (Graph, u64, u64, u64) {
        let mut g = Graph::default();
        let loose = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let other = g.add_agent(Runtime::ClaudeCli, 300., 0.);
        let gid = g.add_group(GroupKind::Array, 2, Runtime::ClaudeCli, 600., 0.);
        g.edges.push(Edge { from: loose, to: other });
        g.edges.push(Edge { from: other, to: gid });
        (g, loose, other, gid)
    }

    fn positions(g: &Graph) -> Vec<(u64, f32, f32)> {
        g.nodes.iter().map(|n| (n.id, n.x, n.y)).collect()
    }

    fn undo(h: &mut Histories, g: &mut Graph) -> Step {
        h.step(&key(), false, g, |_| false, None)
    }

    // (1)
    #[test]
    fn undoing_auto_layout_restores_every_coordinate_exactly() {
        let (mut g, ..) = graph_with_group_and_loose_nodes();
        for (i, n) in g.nodes.iter_mut().enumerate() {
            n.x = 13.5 + i as f32 * 71.25;
            n.y = -40.75 * i as f32;
        }
        let before = g.clone();
        g.auto_layout();
        assert_ne!(positions(&g), positions(&before), "the layout must move something");
        let mut h = Histories::default();
        h.commit(&key(), true, &before, &g, "자동 정렬").unwrap();
        assert!(matches!(undo(&mut h, &mut g), Step::Applied { .. }));
        assert_eq!(positions(&g), positions(&before));
    }

    // (2)
    #[test]
    fn an_agent_spawned_during_a_move_survives_undoing_the_move() {
        let (mut g, loose, ..) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        g.node_mut(loose).unwrap().x = 900.;
        let mut h = Histories::default();
        h.commit(&key(), true, &before, &g, "이동").unwrap();
        // The backend adds an agent the user never touched.
        let spawned = g.add_agent(Runtime::CodexCli, 50., 50.);
        g.node_mut(spawned).unwrap().spawned_by = Some(loose);
        undo(&mut h, &mut g);
        assert_eq!(g.node(loose).unwrap().x, 0.);
        assert_eq!(g.node(spawned).unwrap().spawned_by, Some(loose));
    }

    // (3)
    #[test]
    fn an_edge_delete_can_be_undone_and_redone() {
        let (mut g, loose, other, _) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        let edge = Edge { from: loose, to: other };
        g.edges.retain(|e| *e != edge);
        let mut h = Histories::default();
        h.commit(&key(), true, &before, &g, "연결 삭제").unwrap();
        undo(&mut h, &mut g);
        assert!(g.edges.contains(&edge));
        assert!(matches!(h.step(&key(), true, &mut g, |_| false, None), Step::Applied { .. }));
        assert!(!g.edges.contains(&edge));
    }

    // (4)
    #[test]
    fn a_whole_drag_is_one_entry() {
        let (mut g, loose, ..) = graph_with_group_and_loose_nodes();
        // Mouse down takes the snapshot; every move changes the graph; mouse up records once.
        let before = g.clone();
        for step in 1..=20 {
            g.node_mut(loose).unwrap().x = step as f32 * 5.;
        }
        let mut h = Histories::default();
        h.commit(&key(), true, &before, &g, "이동").unwrap();
        undo(&mut h, &mut g);
        assert_eq!(g.node(loose).unwrap().x, 0.);
        assert!(!h.can_undo(&key()));
    }

    #[test]
    fn quick_nudges_join_one_entry_and_leave_agents_made_meanwhile_alone() {
        let (mut g, loose, other, _) = graph_with_group_and_loose_nodes();
        let mut h = Histories::default();
        let nudge = |h: &mut Histories, g: &mut Graph, id: u64, entry| {
            let before = g.clone();
            g.node_mut(id).unwrap().x += 10.;
            h.commit_into(&key(), entry, true, &before, g, "이동")
        };
        let first = nudge(&mut h, &mut g, loose, None);
        let spawned = g.add_agent(Runtime::CodexCli, 50., 50.);
        assert_eq!(nudge(&mut h, &mut g, loose, first), first);
        // Not joined: a new entry.
        let second = nudge(&mut h, &mut g, other, None);
        assert_ne!(second, first);
        undo(&mut h, &mut g);
        assert_eq!((g.node(loose).unwrap().x, g.node(other).unwrap().x), (20., 300.));
        undo(&mut h, &mut g);
        assert_eq!(g.node(loose).unwrap().x, 0.);
        assert!(g.node(spawned).is_some());
        assert!(!h.can_undo(&key()));
        h.step(&key(), true, &mut g, |_| false, None);
        assert_eq!(g.node(loose).unwrap().x, 20., "redo brings back the whole run");
    }

    #[test]
    fn nudging_back_leaves_nothing_to_undo_and_an_undone_run_is_not_continued() {
        let (mut g, loose, ..) = graph_with_group_and_loose_nodes();
        let mut h = Histories::default();
        let nudge = |h: &mut Histories, g: &mut Graph, dx: f32, entry| {
            let before = g.clone();
            g.node_mut(loose).unwrap().x += dx;
            h.commit_into(&key(), entry, true, &before, g, "이동")
        };
        let first = nudge(&mut h, &mut g, 10., None);
        assert_eq!(nudge(&mut h, &mut g, -10., first), None);
        assert!(!h.can_undo(&key()));
        let run = nudge(&mut h, &mut g, 10., None);
        undo(&mut h, &mut g);
        assert_ne!(nudge(&mut h, &mut g, 10., run), run);
        assert!(h.can_undo(&key()) && !h.can_redo(&key()));
    }

    // (5)
    #[test]
    fn typing_in_the_sidebar_is_never_recorded() {
        let sidebar = include_str!("sidebar.rs");
        assert!(!sidebar.contains("begin_edit(") && !sidebar.contains("commit_edit("));
        // A text-only change is not an edit of the canvas either: nothing gets recorded for it.
        let mut h = Histories::default();
        let g = Graph::default();
        assert!(h.commit(&key(), true, &g, &g.clone(), "x").is_none());
    }

    // (6)
    #[test]
    fn a_new_edit_after_undo_clears_redo() {
        let (mut g, loose, other, _) = graph_with_group_and_loose_nodes();
        let mut h = Histories::default();
        let before = g.clone();
        g.node_mut(loose).unwrap().y = 10.;
        h.commit(&key(), true, &before, &g, "이동").unwrap();
        undo(&mut h, &mut g);
        assert!(h.can_redo(&key()));
        let before = g.clone();
        g.node_mut(other).unwrap().y = 20.;
        h.commit(&key(), true, &before, &g, "이동").unwrap();
        assert!(!h.can_redo(&key()));
    }

    // (7)
    #[test]
    fn undoing_a_duplicate_whose_copy_is_running_asks_first_and_keeps_it_until_accepted() {
        let (mut g, ..) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        let copy = g.add_agent(Runtime::ClaudeCli, 32., 32.);
        let mut h = Histories::default();
        let entry = h.commit(&key(), true, &before, &g, "복제").unwrap();
        // The copy starts working.
        let live = |id: u64| id == copy;
        let step = h.step(&key(), false, &mut g, live, None);
        assert_eq!(step, Step::Confirm { entry, ids: vec![copy] });
        assert!(g.node(copy).is_some(), "nothing is deleted before the confirm");
        assert_eq!(h.top(&key()), Some(entry));
        // A stale confirm for another entry does nothing.
        assert_eq!(h.step(&key(), false, &mut g, live, Some(entry + 1)), Step::Nothing);
        assert!(matches!(h.step(&key(), false, &mut g, live, Some(entry)), Step::Applied { .. }));
        assert!(g.node(copy).is_none());
        // Redo brings it back without asking (nothing is deleted).
        assert!(matches!(h.step(&key(), true, &mut g, live, None), Step::Applied { .. }));
        assert!(g.node(copy).is_some());
    }

    // (8)
    #[test]
    fn an_edit_sync_rejected_is_not_recorded() {
        let (mut g, loose, ..) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        g.node_mut(loose).unwrap().x = 77.;
        let mut h = Histories::default();
        assert!(h.commit(&key(), false, &before, &g, "이동").is_none());
        assert!(!h.can_undo(&key()));
    }

    // (9)
    #[test]
    fn only_a_refused_push_clears_the_history() {
        let (mut g, loose, ..) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        g.node_mut(loose).unwrap().x = 77.;
        let mut h = Histories::default();
        h.commit(&key(), true, &before, &g, "이동").unwrap();
        assert!(!h.push_failed(&key(), true), "a transport error is resent and changes nothing");
        assert!(h.can_undo(&key()));
        let other = (MachineId::Local, "other".to_string());
        assert!(!h.push_failed(&other, false), "another graph's refusal leaves this one alone");
        assert!(h.can_undo(&key()));
        assert!(h.push_failed(&key(), false));
        assert!(!h.can_undo(&key()));
    }

    #[test]
    fn keeps_at_most_fifty_entries() {
        let (mut g, loose, ..) = graph_with_group_and_loose_nodes();
        let mut h = Histories::default();
        for i in 0..60 {
            let before = g.clone();
            g.node_mut(loose).unwrap().x = i as f32 + 1.;
            h.commit(&key(), true, &before, &g, "이동").unwrap();
        }
        let mut n = 0;
        while matches!(undo(&mut h, &mut g), Step::Applied { .. }) {
            n += 1;
        }
        assert_eq!(n, MAX_UNDO);
        assert_eq!(g.node(loose).unwrap().x, 10.);
    }

    // Deletes (the former DeleteUndo) keep their restore rules.

    fn delete_and_undo(g: &mut Graph, ids: &[u64]) -> ApplyReport {
        let before = g.clone();
        for id in ids {
            g.remove_node(*id);
        }
        GraphDiff::between(&before, g).unwrap().inverse().apply(g)
    }

    #[test]
    fn restores_a_node_with_its_edges_and_spawn_links() {
        let (mut g, loose, other, _) = graph_with_group_and_loose_nodes();
        g.node_mut(other).unwrap().spawned_by = Some(loose);
        let before = g.clone();
        assert_eq!(delete_and_undo(&mut g, &[loose]).restored, 1);
        assert!(g.edges.contains(&Edge { from: loose, to: other }));
        assert_eq!(g.node(other).unwrap().spawned_by, Some(loose));
        assert_eq!(g.nodes.len(), before.nodes.len());
    }

    #[test]
    fn restores_a_group_with_members_and_its_edges() {
        let (mut g, _, _, gid) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        assert_eq!(delete_and_undo(&mut g, &[gid]).restored, 3); // two members + the group
        assert_eq!(g.group(gid).unwrap().members, before.group(gid).unwrap().members);
        assert_eq!(g.edges.len(), before.edges.len());
    }

    #[test]
    fn restores_a_group_member_at_its_old_position() {
        let (mut g, _, _, gid) = graph_with_group_and_loose_nodes();
        let leader = g.group(gid).unwrap().members[0];
        let before = g.clone();
        delete_and_undo(&mut g, &[leader]);
        assert_eq!(g.group(gid).unwrap().members, before.group(gid).unwrap().members);
        assert_eq!(g.node(leader).unwrap().group, Some(gid));
    }

    #[test]
    fn skips_edges_whose_ends_are_gone_and_nothing_changed_is_none() {
        let (mut g, loose, other, _) = graph_with_group_and_loose_nodes();
        assert!(GraphDiff::between(&g, &g.clone()).is_none());
        let before = g.clone();
        g.remove_node(loose);
        let diff = GraphDiff::between(&before, &g).unwrap();
        g.remove_node(other); // a later delete that the undo must not bring back
        let report = diff.inverse().apply(&mut g);
        assert!(g.node(loose).is_some());
        assert!(g.node(other).is_none());
        assert!(!g.edges.contains(&Edge { from: loose, to: other }));
        assert_eq!(report.skipped_edges, 1);
    }

    #[test]
    fn a_name_taken_after_the_delete_is_replaced_and_reported() {
        let (mut g, loose, _, _) = graph_with_group_and_loose_nodes();
        let old_name = g.node(loose).unwrap().name.clone();
        let before = g.clone();
        g.remove_node(loose);
        let diff = GraphDiff::between(&before, &g).unwrap();
        let squatter = g.add_agent(Runtime::CodexCli, 0., 0.);
        g.node_mut(squatter).unwrap().name = old_name.clone();
        let report = diff.inverse().apply(&mut g);
        assert_eq!(report.restored, 1);
        assert_eq!(report.renamed, vec![(old_name.clone(), format!("{old_name}-2"))]);
        assert_eq!(g.node(loose).unwrap().name, format!("{old_name}-2"));
        g.validate_names().unwrap();
        assert!(report.message("삭제를", false).contains("바꿔 복원했어요"));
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
        let diff = GraphDiff::between(&before, &g).unwrap();
        // While b is gone the user draws c → a; bringing back a → b → c would now loop.
        g.add_edge(c, a).unwrap();
        let report = diff.inverse().apply(&mut g);
        assert_eq!(report.restored, 1);
        assert_eq!(report.skipped_edges, 1);
        assert!(g.edges.contains(&Edge { from: a, to: b }));
        assert!(!g.edges.contains(&Edge { from: b, to: c }));
        assert!(report.message("삭제를", false).contains("복원하지 못했어요"));
    }

    #[test]
    fn a_change_to_an_agent_that_is_gone_is_skipped_and_reported() {
        let (mut g, loose, ..) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        g.node_mut(loose).unwrap().x = 500.;
        let diff = GraphDiff::between(&before, &g).unwrap();
        g.remove_node(loose);
        let report = diff.inverse().apply(&mut g);
        assert_eq!(report.missing, 1);
        assert!(g.node(loose).is_none());
        assert!(report.message("이동을", false).contains("건너뛰었어요"));
    }

    #[test]
    fn only_touched_fields_are_reverted() {
        let (mut g, loose, ..) = graph_with_group_and_loose_nodes();
        let before = g.clone();
        g.node_mut(loose).unwrap().x = 500.;
        let diff = GraphDiff::between(&before, &g).unwrap();
        // Meanwhile the prompt was edited (not part of the move).
        g.node_mut(loose).unwrap().system_prompt = "new prompt".into();
        diff.inverse().apply(&mut g);
        assert_eq!(g.node(loose).unwrap().x, 0.);
        assert_eq!(g.node(loose).unwrap().system_prompt, "new prompt");
    }
}
