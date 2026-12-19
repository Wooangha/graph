//! Shared, serializable graph changes, applied only to the fields an edit touched.

use crate::model::{AgentNode, Edge, Graph, Group};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

fn json<T: Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// `cur` with every top-level field that differs between `from` and `to` set to its `to` value;
/// fields nobody touched keep their current value.
fn patch<T: Serialize + DeserializeOwned>(cur: &mut T, from: &T, to: &T) {
    let (Value::Object(from), Value::Object(to), Value::Object(mut out)) = (json(from), json(to), json(cur)) else {
        return;
    };
    for key in from.keys().chain(to.keys()).collect::<BTreeSet<_>>() {
        if from.get(key) != to.get(key) {
            if let Some(value) = to.get(key) {
                out.insert(key.clone(), value.clone());
            } else {
                out.remove(key);
            }
        }
    }
    if let Ok(next) = serde_json::from_value(Value::Object(out)) {
        *cur = next;
    }
}

/// Joining a later diff `before2` → `after2` onto an earlier `before1` → `after1`: a field the
/// later one changed that the earlier one didn't touch (it is the same on both sides there, and
/// only a default when [`changed_fields_only`] left it out) was `before2`'s value before the
/// earlier diff too.
fn keep_earlier_values<T: Serialize + DeserializeOwned>(before1: &mut T, after1: &T, before2: &T, after2: &T) {
    let (Value::Object(mut b1), Value::Object(a1), Value::Object(b2), Value::Object(a2)) =
        (json(before1), json(after1), json(before2), json(after2))
    else {
        return;
    };
    for key in b2.keys().chain(a2.keys()).collect::<BTreeSet<_>>() {
        if b2.get(key) != a2.get(key) && b1.get(key) == a1.get(key) {
            match b2.get(key) {
                Some(value) => b1.insert(key.clone(), value.clone()),
                None => b1.remove(key),
            };
        }
    }
    if let Ok(next) = serde_json::from_value(Value::Object(b1)) {
        *before1 = next;
    }
}

/// `None` when `name` is free in `g`; otherwise the first free `name-2`, `name-3`, ….
pub(crate) fn free_name(g: &Graph, name: &str) -> Option<String> {
    if g.validate_name(name, None).is_ok() {
        return None;
    }
    // A name from before names were checked (ask-user spec 5.2) is made one first: else no
    // number would ever make it free.
    let clean = crate::inbox::clean_name(name, crate::inbox::NAME_CHARS - 4);
    if clean != name.trim() && g.validate_name(&clean, None).is_ok() {
        return Some(clean);
    }
    let base = if clean.is_empty() { "agent" } else { clean.as_str() };
    (2..).map(|i| format!("{base}-{i}")).find(|c| g.validate_name(c, None).is_ok())
}

/// What applying a diff did.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApplyReport {
    /// Agents and groups that came back.
    pub restored: usize,
    /// (old name, new name) for those whose name had been taken in the meantime.
    pub renamed: Vec<(String, String)>,
    /// Edges that could not be added (an end is gone, or they would form a cycle now).
    pub skipped_edges: usize,
    /// Changed agents or groups that have disappeared since, so were left alone.
    pub missing: usize,
    /// New agents or groups left out because their number is something else's now.
    #[serde(default)]
    pub clashed: usize,
}

impl ApplyReport {
    /// The toast text after an undo (`redo == false`) or a redo.
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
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
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphDiff {
    nodes: Vec<(u64, Option<AgentNode>, Option<AgentNode>)>,
    groups: Vec<(u64, Option<Group>, Option<Group>)>,
    /// (edge, there before, there after).
    edges: Vec<(Edge, bool, bool)>,
    workspace: Option<(String, String)>,
    limits: Fields,
    default_models: Fields,
    default_efforts: Fields,
    next_id_hint: u64,
}

type Fields = BTreeMap<String, (Option<Value>, Option<Value>)>;

fn fields<T: Serialize>(before: &T, after: &T) -> Fields {
    let (Value::Object(before), Value::Object(after)) = (json(before), json(after)) else { return Fields::new() };
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|key| before.get(*key) != after.get(*key))
        .map(|key| (key.clone(), (before.get(key).cloned(), after.get(key).cloned())))
        .collect()
}

fn apply_fields<T: Serialize + DeserializeOwned>(current: &mut T, fields: &Fields) {
    let Value::Object(mut value) = json(current) else { return };
    for (key, (_, after)) in fields {
        if let Some(after) = after {
            value.insert(key.clone(), after.clone());
        } else {
            value.remove(key);
        }
    }
    if let Ok(next) = serde_json::from_value(Value::Object(value)) {
        *current = next;
    }
}

fn inverse_fields(fields: &Fields) -> Fields {
    fields.iter().map(|(key, (before, after))| (key.clone(), (after.clone(), before.clone()))).collect()
}

/// When an agent or group exists on both sides, only the fields that differ are kept in the
/// pair: the others are left at their default on both sides, which [`patch`] reads as "not
/// touched". A diff then costs what was edited, not the size of the agent (its instructions can
/// be megabytes). A new or a deleted agent or group is kept whole.
fn changed_fields_only<T: Serialize + DeserializeOwned>(before: Option<T>, after: Option<T>) -> (Option<T>, Option<T>) {
    let (Some(b), Some(a)) = (&before, &after) else { return (before, after) };
    let (Value::Object(mut vb), Value::Object(mut va)) = (json(b), json(a)) else { return (before, after) };
    let same: Vec<String> = vb.iter().filter(|(k, v)| va.get(*k) == Some(*v)).map(|(k, _)| k.clone()).collect();
    for key in &same {
        vb.remove(key);
        va.remove(key);
    }
    match (serde_json::from_value(Value::Object(vb)), serde_json::from_value(Value::Object(va))) {
        (Ok(b), Ok(a)) => (Some(b), Some(a)),
        _ => (before, after),
    }
}

fn comparable_node(node: Option<&AgentNode>) -> Option<AgentNode> {
    node.cloned().map(|mut node| {
        node.session_id = None;
        node
    })
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
impl GraphDiff {
    /// What changed from `before` to `after`; `None` when nothing did.
    pub fn between(before: &Graph, after: &Graph) -> Option<Self> {
        let ids = |g: &Graph| g.nodes.iter().map(|n| n.id).collect::<BTreeSet<u64>>();
        let nodes: Vec<_> = ids(before)
            .union(&ids(after))
            .filter_map(|&id| {
                let (b, a) = (comparable_node(before.node(id)), comparable_node(after.node(id)));
                (json(&b) != json(&a)).then(|| {
                    let (b, a) = changed_fields_only(b, a);
                    (id, b, a)
                })
            })
            .collect();
        let gids = |g: &Graph| g.groups.iter().map(|x| x.id).collect::<BTreeSet<u64>>();
        let groups: Vec<_> = gids(before)
            .union(&gids(after))
            .filter_map(|&id| {
                let (b, a) = (before.group(id), after.group(id));
                (json(&b) != json(&a)).then(|| {
                    let (b, a) = changed_fields_only(b.cloned(), a.cloned());
                    (id, b, a)
                })
            })
            .collect();
        let edges: Vec<_> = before
            .edges
            .iter()
            .filter(|e| !after.edges.contains(e))
            .map(|e| (*e, true, false))
            .chain(after.edges.iter().filter(|e| !before.edges.contains(e)).map(|e| (*e, false, true)))
            .collect();
        let diff = Self {
            nodes,
            groups,
            edges,
            workspace: (before.workspace != after.workspace)
                .then(|| (before.workspace.clone(), after.workspace.clone())),
            limits: fields(&before.limits, &after.limits),
            default_models: fields(&before.default_models, &after.default_models),
            default_efforts: fields(&before.default_efforts, &after.default_efforts),
            next_id_hint: before.next_id_hint.max(after.next_id_hint),
        };
        (!diff.is_empty()).then_some(diff)
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
            && self.groups.is_empty()
            && self.edges.is_empty()
            && self.workspace.is_none()
            && self.limits.is_empty()
            && self.default_models.is_empty()
            && self.default_efforts.is_empty()
    }

    pub fn is_movement(&self) -> bool {
        !self.nodes.is_empty()
            && self.groups.is_empty()
            && self.edges.is_empty()
            && self.workspace.is_none()
            && self.limits.is_empty()
            && self.default_models.is_empty()
            && self.default_efforts.is_empty()
            && self.nodes.iter().all(|(_, before, after)| match (before, after) {
                (Some(before), Some(after)) => {
                    let mut before = before.clone();
                    before.x = after.x;
                    before.y = after.y;
                    json(&before) == json(after)
                }
                _ => false,
            })
    }

    /// The diff that goes back.
    pub fn inverse(&self) -> Self {
        Self {
            nodes: self.nodes.iter().map(|(id, b, a)| (*id, a.clone(), b.clone())).collect(),
            groups: self.groups.iter().map(|(id, b, a)| (*id, a.clone(), b.clone())).collect(),
            edges: self.edges.iter().map(|(e, b, a)| (*e, *a, *b)).collect(),
            workspace: self.workspace.as_ref().map(|(before, after)| (after.clone(), before.clone())),
            limits: inverse_fields(&self.limits),
            default_models: inverse_fields(&self.default_models),
            default_efforts: inverse_fields(&self.default_efforts),
            next_id_hint: self.next_id_hint,
        }
    }

    /// Takes in a later edit that only changed agents (moves). `None` when the two cancel out.
    pub fn then(mut self, next: Self) -> Option<Self> {
        self.next_id_hint = self.next_id_hint.max(next.next_id_hint);
        for (id, b2, a2) in next.nodes {
            match self.nodes.iter_mut().find(|n| n.0 == id) {
                Some((_, b1, Some(a1))) => {
                    if let (Some(b2), Some(a2)) = (&b2, &a2) {
                        if let Some(b1) = b1.as_mut() {
                            keep_earlier_values(b1, a1, b2, a2);
                        }
                        patch(a1, b2, a2);
                    }
                }
                _ => self.nodes.push((id, b2, a2)),
            }
        }
        self.nodes.retain(|(_, b, a)| json(b) != json(a));
        (!self.is_empty()).then_some(self)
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

    /// The agents it changes: (id, before, after), `None` meaning absent.
    pub fn node_changes(&self) -> &[(u64, Option<AgentNode>, Option<AgentNode>)] {
        &self.nodes
    }

    /// The groups it changes: (id, before, after), `None` meaning absent.
    pub fn group_changes(&self) -> &[(u64, Option<Group>, Option<Group>)] {
        &self.groups
    }

    /// The edges it adds or removes: (edge, there before, there after).
    pub fn edge_changes(&self) -> &[(Edge, bool, bool)] {
        &self.edges
    }

    /// Whether it changes the agent or group `id` (not only its place), or an edge of it.
    pub fn touches(&self, id: u64) -> bool {
        let placed = |n: &AgentNode| {
            let mut n = n.clone();
            (n.x, n.y) = (0.0, 0.0);
            serde_json::to_value(n).ok()
        };
        self.nodes.iter().any(|(i, b, a)| *i == id && b.as_ref().and_then(placed) != a.as_ref().and_then(placed))
            || self.groups.iter().any(|(i, _, _)| *i == id)
            || self.edges.iter().any(|(e, _, _)| e.from == id || e.to == id)
    }

    /// Whether this diff creates the agent or group `id`.
    pub fn adds(&self, id: u64) -> bool {
        self.nodes.iter().any(|(i, b, a)| *i == id && b.is_none() && a.is_some())
            || self.groups.iter().any(|(i, b, a)| *i == id && b.is_none() && a.is_some())
    }

    /// The highest id or id watermark the diff mentions.
    pub fn max_id(&self) -> u64 {
        let nodes = self.nodes.iter().map(|n| n.0);
        let groups = self.groups.iter().map(|g| g.0);
        let members = self.groups.iter().flat_map(|(_, b, a)| b.iter().chain(a.iter()).flat_map(|g| g.members.clone()));
        let edges = self.edges.iter().flat_map(|(e, _, _)| [e.from, e.to]);
        nodes.chain(groups).chain(members).chain(edges).chain([self.next_id_hint]).max().unwrap_or(0)
    }

    /// When this diff only changes one text field of one agent: which. Typing in a text field
    /// makes a diff like this for every key.
    pub fn single_text_field(&self) -> Option<(u64, String)> {
        if self.nodes.len() != 1
            || !self.groups.is_empty()
            || !self.edges.is_empty()
            || self.workspace.is_some()
            || !self.limits.is_empty()
            || !self.default_models.is_empty()
            || !self.default_efforts.is_empty()
        {
            return None;
        }
        let (id, Some(b), Some(a)) = &self.nodes[0] else { return None };
        let (Value::Object(b), Value::Object(a)) = (json(b), json(a)) else { return None };
        let mut changed =
            b.keys().chain(a.keys()).collect::<BTreeSet<_>>().into_iter().filter(|k| b.get(*k) != a.get(*k));
        let key = changed.next()?;
        let text = |v: &serde_json::Map<String, Value>| v.get(key).is_some_and(Value::is_string);
        (changed.next().is_none() && text(&b) && text(&a)).then(|| (*id, key.clone()))
    }

    /// The ids of the agents and groups this diff creates.
    pub fn added_ids(&self) -> Vec<u64> {
        let nodes = self.nodes.iter().filter(|(_, b, a)| b.is_none() && a.is_some()).map(|n| n.0);
        let groups = self.groups.iter().filter(|(_, b, a)| b.is_none() && a.is_some()).map(|g| g.0);
        nodes.chain(groups).collect()
    }

    /// Leaves out what deletes something the editor that made this diff can't have known: the
    /// agents and groups `unknown` says so of, and the members and edges that go with them.
    pub fn forget_unknown(&mut self, unknown: impl Fn(u64) -> bool) {
        self.nodes.retain(|(id, b, a)| !(b.is_some() && a.is_none() && unknown(*id)));
        self.groups.retain(|(id, b, a)| !(b.is_some() && a.is_none() && unknown(*id)));
        self.edges.retain(|(e, b, a)| !(*b && !*a && (unknown(e.from) || unknown(e.to))));
        for (_, b, a) in &mut self.groups {
            if let (Some(b), Some(a)) = (b.as_ref(), a.as_mut()) {
                for (i, m) in b.members.iter().enumerate() {
                    if unknown(*m) && !a.members.contains(m) {
                        a.members.insert(i.min(a.members.len()), *m);
                    }
                }
            }
        }
        self.groups.retain(|(_, b, a)| json(b) != json(a));
    }

    /// Leaves out the deletion of the edges `made` says were made since the diff's editor last
    /// saw the graph: what it never had can't be what it removed.
    pub fn forget_edges(&mut self, made: impl Fn(&Edge) -> bool) {
        self.edges.retain(|(e, b, a)| !(*b && !*a && made(e)));
    }

    /// How many things it takes away: agents, groups, edges and group members.
    pub fn removals(&self) -> usize {
        let nodes = self.nodes.iter().filter(|(_, b, a)| b.is_some() && a.is_none()).count();
        let groups = self.groups.iter().filter(|(_, b, a)| b.is_some() && a.is_none()).count();
        let edges = self.edges.iter().filter(|(_, b, a)| *b && !*a).count();
        let members: usize = self
            .groups
            .iter()
            .map(|(_, b, a)| match (b, a) {
                (Some(b), Some(a)) => b.members.iter().filter(|m| !a.members.contains(m)).count(),
                _ => 0,
            })
            .sum();
        nodes + groups + edges + members
    }

    /// Leaves out everything that takes something away: deleted agents, groups, edges and
    /// members, and the keys of the limits and default models that were removed.
    pub fn drop_deletes(&mut self) {
        self.nodes.retain(|(_, b, a)| !(b.is_some() && a.is_none()));
        self.groups.retain(|(_, b, a)| !(b.is_some() && a.is_none()));
        self.edges.retain(|(_, b, a)| !*b || *a);
        for (_, b, a) in &mut self.groups {
            if let (Some(b), Some(a)) = (b.as_ref(), a.as_mut()) {
                for (i, m) in b.members.iter().enumerate() {
                    if !a.members.contains(m) {
                        a.members.insert(i.min(a.members.len()), *m);
                    }
                }
            }
        }
        self.groups.retain(|(_, b, a)| json(b) != json(a));
        for fields in [&mut self.limits, &mut self.default_models, &mut self.default_efforts] {
            fields.retain(|_, (_, after)| after.is_some());
        }
    }

    /// [`Self::apply`], refused when it would give an existing agent or group a name that is
    /// empty, reserved or taken, or the cost budget something that is not a number of 0 or more.
    /// `g` is only to be kept when this is `Ok`.
    pub fn apply_checked(&self, g: &mut Graph) -> Result<ApplyReport, String> {
        let before: BTreeMap<u64, String> = g
            .nodes
            .iter()
            .map(|n| (n.id, n.name.trim().to_string()))
            .chain(g.groups.iter().map(|x| (x.id, x.name.trim().to_string())))
            .collect();
        let report = self.apply(g);
        let names: Vec<(u64, String)> = g
            .nodes
            .iter()
            .map(|n| (n.id, n.name.clone()))
            .chain(g.groups.iter().map(|x| (x.id, x.name.clone())))
            .collect();
        for (id, name) in names {
            if before.get(&id).is_some_and(|old| old != name.trim()) {
                g.validate_name(&name, Some(id))?;
            }
        }
        if self.limits.contains_key("max_cost_usd")
            && !(g.limits.max_cost_usd.is_finite() && g.limits.max_cost_usd >= 0.0)
        {
            return Err("비용 예산은 0 이상의 숫자여야 해요".into());
        }
        Ok(report)
    }

    /// Moves `g` from this diff's before to its after, only where the diff touched it. Anything
    /// that conflicts with edits made since (an id that exists again, an edge whose end is gone or
    /// that would now close a cycle, a changed item that is gone) is skipped and reported.
    pub fn apply(&self, g: &mut Graph) -> ApplyReport {
        g.next_id_hint = g.next_id_hint.max(self.next_id_hint);
        if let Some((_, after)) = &self.workspace {
            g.workspace.clone_from(after);
        }
        apply_fields(&mut g.limits, &self.limits);
        apply_fields(&mut g.default_models, &self.default_models);
        apply_fields(&mut g.default_efforts, &self.default_efforts);
        let mut report = ApplyReport::default();
        for (e, b, a) in &self.edges {
            if *b && !*a {
                g.edges.retain(|x| x != e);
            }
        }
        // What is there is changed first, so a name freed by a rename can be taken by a new item.
        for (id, b, a) in &self.nodes {
            if let (Some(b), Some(a)) = (b, a) {
                match g.node_mut(*id) {
                    Some(cur) => patch(cur, b, a),
                    None => report.missing += 1,
                }
            }
        }
        for (id, b, a) in &self.groups {
            if let (Some(b), Some(a)) = (b, a) {
                match g.group_mut(*id) {
                    Some(cur) => patch_group(cur, b, a),
                    None => report.missing += 1,
                }
            }
        }
        for (id, b, a) in &self.nodes {
            if let (None, Some(_)) = (b, a)
                && (g.node(*id).is_some() || g.group(*id).is_some())
            {
                report.clashed += 1;
            }
            if let (None, Some(n)) = (b, a)
                && g.node(*id).is_none()
                && g.group(*id).is_none()
            {
                let mut n = n.clone();
                if let Some(new) = free_name(g, &n.name) {
                    report.renamed.push((n.name.clone(), new.clone()));
                    n.name = new;
                }
                g.nodes.push(n);
                report.restored += 1;
            }
        }
        for (id, b, a) in &self.groups {
            if let (None, Some(_)) = (b, a)
                && (g.group(*id).is_some() || g.node(*id).is_some())
            {
                report.clashed += 1;
            }
            if let (None, Some(grp)) = (b, a)
                && g.group(*id).is_none()
                && g.node(*id).is_none()
            {
                let mut grp = grp.clone();
                if let Some(new) = free_name(g, &grp.name) {
                    report.renamed.push((grp.name.clone(), new.clone()));
                    grp.name = new;
                }
                g.groups.push(grp);
                report.restored += 1;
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

/// `cur` with the changes `before` → `after` made to a group: its fields like [`patch`], its
/// members by the ones put in and taken out, so a member added meanwhile stays.
fn patch_group(cur: &mut Group, before: &Group, after: &Group) {
    let mut same_members = after.clone();
    same_members.members.clone_from(&before.members);
    patch(cur, before, &same_members);
    merge_members(&mut cur.members, &before.members, &after.members);
}

/// Takes the members `after` put in and `before` took out into `cur`; a new leader moves to the
/// front, and a list that was only reordered is reordered the same way.
fn merge_members(cur: &mut Vec<u64>, before: &[u64], after: &[u64]) {
    let removed: Vec<u64> = before.iter().copied().filter(|m| !after.contains(m)).collect();
    let added: Vec<u64> = after.iter().copied().filter(|m| !before.contains(m)).collect();
    cur.retain(|m| !removed.contains(m));
    for m in &added {
        if !cur.contains(m) {
            let at = after.iter().position(|x| x == m).unwrap_or(0).min(cur.len());
            cur.insert(at, *m);
        }
    }
    if added.is_empty() && removed.is_empty() && before != after {
        cur.sort_by_key(|m| after.iter().position(|x| x == m).unwrap_or(usize::MAX));
    } else if before.first() != after.first()
        && let Some(leader) = after.first()
        && let Some(at) = cur.iter().position(|m| m == leader)
    {
        let leader = cur.remove(at);
        cur.insert(0, leader);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{GroupKind, LimitKind, Runtime};

    fn nudged(base: &Graph, id: u64, x: f32, y: f32) -> Graph {
        let mut g = base.clone();
        let n = g.node_mut(id).unwrap();
        (n.x, n.y) = (x, y);
        g
    }

    #[test]
    fn joined_moves_remember_where_each_field_was_before_the_first() {
        let mut start = Graph::default();
        let id = start.add_agent(Runtime::ClaudeCli, 100., 200.);
        // Right, then down: two diffs that each name one field.
        let right = nudged(&start, id, 150., 200.);
        let down = nudged(&right, id, 150., 260.);
        let joined =
            GraphDiff::between(&start, &right).unwrap().then(GraphDiff::between(&right, &down).unwrap()).unwrap();
        assert!(joined.is_movement());
        let mut g = down.clone();
        joined.inverse().apply(&mut g);
        assert_eq!((g.node(id).unwrap().x, g.node(id).unwrap().y), (100., 200.));
        let mut g = start.clone();
        joined.apply(&mut g);
        assert_eq!((g.node(id).unwrap().x, g.node(id).unwrap().y), (150., 260.));
        // Right, down, left, up: back where it was, nothing to undo.
        let left = nudged(&down, id, 100., 260.);
        let up = nudged(&left, id, 100., 200.);
        let all = joined
            .then(GraphDiff::between(&down, &left).unwrap())
            .and_then(|d| d.then(GraphDiff::between(&left, &up).unwrap()));
        assert!(all.is_none(), "{all:?}");
        // A later field the first diff never touched, joined on.
        let renamed = {
            let mut g = right.clone();
            g.node_mut(id).unwrap().name = "other".into();
            g
        };
        let both =
            GraphDiff::between(&start, &right).unwrap().then(GraphDiff::between(&right, &renamed).unwrap()).unwrap();
        let mut g = renamed.clone();
        both.inverse().apply(&mut g);
        assert_eq!(g.node(id).unwrap().name, start.node(id).unwrap().name);
        assert_eq!(g.node(id).unwrap().x, 100.);
    }

    #[test]
    fn graph_fields_roundtrip_and_merge_independent_limit_and_runtime_keys() {
        let mut before = Graph { workspace: "before".into(), ..Default::default() };
        before.default_models.insert(Runtime::ClaudeCli, "old".into());
        before.limits.set_value(LimitKind::Nodes, 16);
        before.limits.set_unlimited(LimitKind::Children, true);
        before.limits.set_value(LimitKind::TotalTurns, 200);
        let mut after = before.clone();
        after.workspace = "after".into();
        after.limits.max_nodes = 34;
        after.limits.set_unlimited(LimitKind::Children, false);
        after.default_models.remove(&Runtime::ClaudeCli);
        after.default_efforts.insert(Runtime::CodexCli, "high".into());
        let diff = GraphDiff::between(&before, &after).unwrap();
        let diff: GraphDiff = serde_json::from_slice(&serde_json::to_vec(&diff).unwrap()).unwrap();
        let mut current = before.clone();
        current.limits.max_total_turns = 900;
        current.default_models.insert(Runtime::Agy, "new-agy".into());
        diff.apply(&mut current);
        assert_eq!(current.workspace, "after");
        assert_eq!((current.limits.max_nodes, current.limits.max_total_turns), (34, 900));
        assert_eq!((current.limits.max_children, current.limits.max_children_before), (4, None));
        assert!(!current.default_models.contains_key(&Runtime::ClaudeCli));
        assert_eq!(current.default_models[&Runtime::Agy], "new-agy");
        assert_eq!(current.default_efforts[&Runtime::CodexCli], "high");
        diff.inverse().apply(&mut current);
        assert_eq!(current.workspace, "before");
        assert_eq!((current.limits.max_nodes, current.limits.max_total_turns), (16, 900));
        assert!(current.limits.is_unlimited(LimitKind::Children));
        assert_eq!(current.default_models[&Runtime::ClaudeCli], "old");
        assert_eq!(current.default_models[&Runtime::Agy], "new-agy");
        assert!(!current.default_efforts.contains_key(&Runtime::CodexCli));
    }

    #[test]
    fn sessions_do_not_make_diffs_and_watermarks_only_increase() {
        let mut before = Graph::default();
        let id = before.add_agent(Runtime::ClaudeCli, 0., 0.);
        before.node_mut(id).unwrap().session_id = Some("live".into());
        before.next_id_hint = 100;
        let mut after = before.clone();
        after.node_mut(id).unwrap().session_id = Some("different".into());
        after.next_id_hint = 200;
        assert!(GraphDiff::between(&before, &after).is_none());
        after.node_mut(id).unwrap().x = 12.;
        let diff = GraphDiff::between(&before, &after).unwrap();
        assert!(diff.is_movement());
        diff.apply(&mut before);
        assert_eq!(before.node(id).unwrap().session_id.as_deref(), Some("live"));
        assert_eq!(before.next_id_hint, 200);
        before.next_id_hint = 300;
        diff.inverse().apply(&mut before);
        assert_eq!(before.next_id_hint, 300);
        assert_eq!(before.node(id).unwrap().x, 0.);
    }

    // Keep the shared diff's legacy undo cases runnable without GPUI.
    fn graph_with_group_and_loose_nodes() -> (Graph, u64, u64, u64) {
        let mut g = Graph::default();
        let loose = g.add_agent(Runtime::ClaudeCli, 0., 0.);
        let other = g.add_agent(Runtime::ClaudeCli, 300., 0.);
        let gid = g.add_group(GroupKind::Array, 2, Runtime::ClaudeCli, 600., 0.);
        g.edges.push(Edge { from: loose, to: other });
        g.edges.push(Edge { from: other, to: gid });
        (g, loose, other, gid)
    }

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
