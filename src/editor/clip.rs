//! Canvas selection and clipboard (E3): shift-click and select all, copy/paste/duplicate of the
//! selected agents and groups as JSON, and arrow-key moves.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui::{ClipboardItem, Context, Window, point};
use serde::{Deserialize, Serialize};

use crate::machines::MachineId;
use crate::model::{AgentNode, AgentStandin, Edge, Graph, Group, GroupKind, Runtime};

use super::toast::Severity;
use super::undo::{GraphKey, free_name};
use super::{CopySelected, Drag, DuplicateSelected, GraphEditor, PasteClip, SelectAllNodes};

/// Marks clipboard text as a canvas copy; raised when an older app could no longer read it.
const CLIP_VERSION: u32 = 1;

/// How far one arrow key press moves the selection.
pub(super) const NUDGE: f32 = 10.0;

/// Arrow-key moves of the same selection closer together than this are one undo entry.
const NUDGE_COALESCE: Duration = Duration::from_millis(500);

/// What paste and duplicate add to the positions when there is nothing better to go by.
const PASTE_STEP: f32 = 40.0;

/// Copied agents, the groups copied whole, and the edges between them. Ids only tie these
/// together; a paste gives everything new ones.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Clip {
    ai_graph_clip: u32,
    nodes: Vec<ClipNode>,
    #[serde(default)]
    groups: Vec<ClipGroup>,
    #[serde(default)]
    edges: Vec<Edge>,
}

/// An agent's setup. Its session, whether it was archived, who spawned it and whether it may
/// edit the graph stay behind.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ClipNode {
    id: u64,
    name: String,
    description: String,
    system_prompt: String,
    runtime: Runtime,
    model: String,
    effort: String,
    workdir: String,
    allow_shell: bool,
    allow_web: bool,
    allow_spawn: bool,
    max_turns: u32,
    timeout_min: u32,
    max_turn_wall_min: u32,
    wait_all_replies: bool,
    x: f32,
    y: f32,
    /// Which CLI may stand in for it (quota-routing spec 5.1); missing in an older clip.
    #[serde(default)]
    standin: AgentStandin,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ClipGroup {
    id: u64,
    kind: GroupKind,
    name: String,
    description: String,
    /// `ClipNode::id`s, the leader first.
    members: Vec<u64>,
    max_members: u32,
    max_turns: u32,
}

impl ClipNode {
    fn of(n: &AgentNode) -> Self {
        // Every field is named, so a new one has to be decided on here.
        let AgentNode {
            id,
            name,
            description,
            system_prompt,
            runtime,
            model,
            effort,
            workdir,
            allow_shell,
            allow_web,
            allow_spawn,
            archived: _,
            spawned_by: _,
            spawn_depth: _,
            group: _,
            max_turns,
            max_turns_before: _,
            timeout_min,
            timeout_min_before: _,
            max_turn_wall_min,
            wait_all_replies,
            x,
            y,
            session_id: _,
            // Not copied: a pasted agent can't edit the graph until the user allows it, as an
            // agent `edit_graph` adds can't (docs/graph-edit-mcp-spec.md 2).
            allow_edit_graph: _,
            // Not copied either: only the user turns it on, for an agent they chose
            // (docs/security-gaps-spec.md 8).
            no_sandbox: _,
            standin,
        } = n.clone();
        Self {
            id,
            name,
            description,
            system_prompt,
            runtime,
            model,
            effort,
            workdir,
            allow_shell,
            allow_web,
            allow_spawn,
            max_turns,
            timeout_min,
            max_turn_wall_min,
            wait_all_replies,
            x,
            y,
            standin,
        }
    }

    fn into_node(self, id: u64, name: String, dx: f32, dy: f32) -> AgentNode {
        AgentNode {
            id,
            name,
            description: self.description,
            system_prompt: self.system_prompt,
            runtime: self.runtime,
            model: self.model,
            effort: self.effort,
            workdir: self.workdir,
            allow_shell: self.allow_shell,
            allow_web: self.allow_web,
            allow_spawn: self.allow_spawn,
            archived: false,
            spawned_by: None,
            spawn_depth: 0,
            group: None,
            // The same ranges the settings fields accept.
            max_turns: super::limits_ui::pasted_cap(self.max_turns, 1_000),
            timeout_min: super::limits_ui::pasted_cap(self.timeout_min, 1_440),
            max_turn_wall_min: self.max_turn_wall_min,
            wait_all_replies: self.wait_all_replies,
            x: (self.x + dx).round(),
            y: (self.y + dy).round(),
            session_id: None,
            standin: self.standin,
            ..Default::default()
        }
    }
}

impl Clip {
    /// The agents and groups in `ids` with the edges that have both ends among them. A group
    /// brings its members; a member picked on its own is copied as a loose agent.
    pub fn capture(g: &Graph, ids: &HashSet<u64>) -> Option<Self> {
        let groups: Vec<ClipGroup> = g
            .groups
            .iter()
            .filter(|x| ids.contains(&x.id))
            .map(|x| ClipGroup {
                id: x.id,
                kind: x.kind,
                name: x.name.clone(),
                description: x.description.clone(),
                members: x.members.clone(),
                max_members: x.max_members,
                max_turns: x.max_turns,
            })
            .collect();
        let nodes: Vec<ClipNode> = g
            .nodes
            .iter()
            .filter(|n| ids.contains(&n.id) || n.group.is_some_and(|gid| ids.contains(&gid)))
            .map(ClipNode::of)
            .collect();
        let edges = g.edges.iter().filter(|e| ids.contains(&e.from) && ids.contains(&e.to)).copied().collect();
        (!nodes.is_empty()).then_some(Self { ai_graph_clip: CLIP_VERSION, nodes, groups, edges })
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// `None` for anything that is not a canvas copy this version can read.
    pub fn parse(text: &str) -> Option<Self> {
        let clip: Self = serde_json::from_str(text).ok()?;
        let readable = clip.ai_graph_clip == CLIP_VERSION
            && !clip.nodes.is_empty()
            && clip.nodes.iter().all(|n| n.x.is_finite() && n.y.is_finite());
        readable.then_some(clip)
    }

    /// Top-left of the copied agents.
    fn origin(&self) -> (f32, f32) {
        self.nodes.iter().fold((f32::MAX, f32::MAX), |(x, y), n| (x.min(n.x), y.min(n.y)))
    }

    /// The move that puts the copy at `cursor`, or a step away from the original without one.
    /// Goes on in steps while another agent sits exactly there, so repeated pastes don't hide
    /// one another.
    fn offset(&self, g: &Graph, cursor: Option<(f32, f32)>) -> (f32, f32) {
        let (ox, oy) = self.origin();
        let (mut dx, mut dy) = cursor.map_or((PASTE_STEP, PASTE_STEP), |(x, y)| (x - ox, y - oy));
        let taken =
            |dx: f32, dy: f32| g.nodes.iter().any(|n| (n.x - ox - dx).abs() < 1.0 && (n.y - oy - dy).abs() < 1.0);
        while taken(dx, dy) {
            dx += PASTE_STEP;
            dy += PASTE_STEP;
        }
        (dx, dy)
    }

    /// Adds the copy to `g`, moved by (dx, dy), with new ids and with names made from `base`.
    /// Returns the new selection: loose agents and groups.
    fn insert(self, g: &mut Graph, (dx, dy): (f32, f32), base: impl Fn(&str) -> String) -> HashSet<u64> {
        let pick = |g: &Graph, name: &str| {
            let name = base(name.trim());
            free_name(g, &name).unwrap_or(name)
        };
        let fresh = |g: &mut Graph| {
            let id = g.next_id();
            g.use_id(id);
            id
        };
        let mut new_ids: HashMap<u64, u64> = HashMap::new();
        for n in self.nodes {
            let (old, id, name) = (n.id, fresh(g), pick(g, &n.name));
            g.nodes.push(n.into_node(id, name, dx, dy));
            new_ids.insert(old, id);
        }
        let mut added: HashSet<u64> = new_ids.values().copied().collect();
        for x in self.groups {
            let members: Vec<u64> = x
                .members
                .iter()
                .filter_map(|m| new_ids.get(m).copied())
                .filter(|m| g.node(*m).is_some_and(|n| n.group.is_none()))
                .collect();
            if members.is_empty() {
                continue;
            }
            let (id, name) = (fresh(g), pick(g, &x.name));
            for m in &members {
                added.remove(m);
                if let Some(n) = g.node_mut(*m) {
                    n.group = Some(id);
                }
            }
            g.groups.push(Group {
                id,
                kind: x.kind,
                name,
                description: x.description,
                max_members: x.max_members.clamp(1, 64).max(members.len() as u32),
                max_turns: super::limits_ui::pasted_cap(x.max_turns, 1_000),
                members,
                ..Default::default()
            });
            new_ids.insert(x.id, id);
            added.insert(id);
        }
        for e in self.edges {
            if let (Some(from), Some(to)) = (new_ids.get(&e.from), new_ids.get(&e.to)) {
                // The usual rules hold; a hand-edited clip may break them.
                let _ = g.add_edge(*from, *to);
            }
        }
        added
    }

    /// The working folders set on the copied agents.
    fn workdirs(&self) -> Vec<String> {
        let mut dirs: Vec<String> =
            self.nodes.iter().map(|n| n.workdir.trim().to_string()).filter(|d| !d.is_empty()).collect();
        dirs.sort();
        dirs.dedup();
        dirs
    }
}

/// The last arrow-key move, for joining the next one to its undo entry.
pub(super) struct NudgeRun {
    key: GraphKey,
    ids: Vec<u64>,
    at: Instant,
    pub(super) entry: u64,
}

impl NudgeRun {
    pub(super) fn new(key: GraphKey, ids: Vec<u64>, at: Instant, entry: u64) -> Self {
        Self { key, ids, at, entry }
    }

    pub(super) fn continues(&self, key: &GraphKey, ids: &[u64], now: Instant) -> bool {
        self.key == *key && self.ids == ids && now.saturating_duration_since(self.at) < NUDGE_COALESCE
    }
}

/// `set` with `id` taken out if it was in, else added.
fn toggled(mut set: HashSet<u64>, id: u64) -> HashSet<u64> {
    if !set.remove(&id) {
        set.insert(id);
    }
    set
}

impl GraphEditor {
    /// The selected agents and groups.
    pub(super) fn selection(&self) -> HashSet<u64> {
        if self.multi.is_empty() { self.selected.into_iter().collect() } else { self.multi.clone() }
    }

    /// Selects exactly `ids` (endpoints): one opens its panel, more are handled together.
    fn set_selection(&mut self, ids: HashSet<u64>, cx: &mut Context<Self>) {
        self.edge_ui.selected = None;
        self.multi.clear();
        let one = if ids.len() == 1 { ids.iter().next().copied() } else { None };
        self.select(one, cx);
        if one.is_none() {
            self.multi = ids;
        }
        cx.notify();
    }

    /// Shift-click: adds an agent or group to the selection, or takes it out. A member stands
    /// for its group, as with the rubber band.
    pub(super) fn toggle_selected(&mut self, id: u64, cx: &mut Context<Self>) {
        let now = self.selection().into_iter().map(|x| self.graph.endpoint_of(x)).collect();
        self.set_selection(toggled(now, self.graph.endpoint_of(id)), cx);
    }

    pub(super) fn select_all_nodes(&mut self, _: &SelectAllNodes, _: &mut Window, cx: &mut Context<Self>) {
        let ids: HashSet<u64> = self.visible_endpoints().collect();
        if !ids.is_empty() {
            self.set_selection(ids, cx);
        }
    }

    pub(super) fn copy_selected(&mut self, _: &CopySelected, _: &mut Window, cx: &mut Context<Self>) {
        let Some(clip) = Clip::capture(&self.graph, &self.selection()) else {
            cx.propagate();
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(clip.to_json()));
        self.notice(format!("에이전트 {}개를 복사했어요.", clip.nodes.len()));
        cx.notify();
    }

    pub(super) fn paste_clip(&mut self, _: &PasteClip, window: &mut Window, cx: &mut Context<Self>) {
        let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text()).and_then(|t| Clip::parse(&t)) else {
            return;
        };
        if !matches!(self.drag, Drag::None) || !self.guard_edit(cx) {
            return;
        }
        let cursor = self.canvas_cursor(window.mouse_position());
        let dirs = clip.workdirs();
        let before = self.begin_edit(cx);
        let offset = clip.offset(&self.graph, cursor);
        let added = clip.insert(&mut self.graph, offset, str::to_string);
        self.commit_edit(before, "붙여넣기를");
        self.set_selection(added, cx);
        self.warn_missing_workdirs(dirs, cx);
    }

    /// The pointer in graph coordinates while it is over the canvas.
    fn canvas_cursor(&self, window_pos: gpui::Point<gpui::Pixels>) -> Option<(f32, f32)> {
        let bounds = gpui::Bounds::new(self.canvas_origin.get(), self.canvas_size.get());
        bounds.contains(&window_pos).then(|| {
            let p = self.graph_point(point(window_pos.x, window_pos.y));
            (f32::from(p.x), f32::from(p.y))
        })
    }

    /// A pasted agent keeps its working folder even if this PC has no such folder: say so. A
    /// remote machine's folders are reported by its own health check.
    fn warn_missing_workdirs(&mut self, dirs: Vec<String>, cx: &mut Context<Self>) {
        if dirs.is_empty() || self.active_machine != MachineId::Local {
            return;
        }
        // Off the UI thread: a folder on an unreachable network drive takes long to answer.
        cx.spawn(async move |this, cx| {
            let missing: Vec<String> = cx
                .background_executor()
                .spawn(async move { dirs.into_iter().filter(|d| !std::path::Path::new(d).is_dir()).collect() })
                .await;
            if missing.is_empty() {
                return;
            }
            this.update(cx, |this, cx| {
                this.notice_with(
                    Severity::Warn,
                    format!("붙여넣은 에이전트의 작업 폴더가 없어요: {}", missing.join(", ")),
                );
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Ctrl+D: a copy of the selection next to it.
    pub(super) fn duplicate_selected(&mut self, _: &DuplicateSelected, _: &mut Window, cx: &mut Context<Self>) {
        let ids = self.selection();
        if ids.is_empty() || !matches!(self.drag, Drag::None) || !self.guard_edit(cx) {
            return;
        }
        let before = self.begin_edit(cx);
        let Some(clip) = Clip::capture(&self.graph, &ids) else { return };
        let offset = clip.offset(&self.graph, None);
        let added = clip.insert(&mut self.graph, offset, |name| format!("{name}-copy"));
        self.commit_edit(before, "복제를");
        self.set_selection(added, cx);
    }

    /// Arrow keys: moves the selection by (dx, dy) steps of `NUDGE`.
    pub(super) fn nudge(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        if self.selection().is_empty() || !matches!(self.drag, Drag::None) || !self.guard_edit(cx) {
            return;
        }
        let before = self.begin_edit(cx);
        // A member moves with its group, as when dragged.
        let mut ends: Vec<u64> = self.selection().into_iter().map(|id| self.graph.endpoint_of(id)).collect();
        ends.sort_unstable();
        ends.dedup();
        move_endpoints(&mut self.graph, &ends, dx * NUDGE, dy * NUDGE);
        self.commit_nudge(before, ends, Instant::now());
        cx.notify();
    }
}

/// Moves loose agents and whole groups by (dx, dy).
pub(super) fn move_endpoints(g: &mut Graph, ends: &[u64], dx: f32, dy: f32) {
    for n in &mut g.nodes {
        if ends.contains(&n.group.unwrap_or(n.id)) {
            n.x += dx;
            n.y += dy;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(g: &mut Graph, name: &str, x: f32, y: f32) -> u64 {
        let id = g.add_agent(Runtime::ClaudeCli, x, y);
        g.node_mut(id).unwrap().name = name.into();
        id
    }

    /// a → b, b → team(two members), team → c
    fn sample() -> (Graph, u64, u64, u64, u64) {
        let mut g = Graph::default();
        let a = named(&mut g, "a", 0., 0.);
        let b = named(&mut g, "b", 300., 10.);
        let team = g.add_group(GroupKind::Vector, 2, Runtime::CodexCli, 600., 20.);
        let c = named(&mut g, "c", 900., 30.);
        for (x, y) in [(a, b), (b, team), (team, c)] {
            g.add_edge(x, y).unwrap();
        }
        (g, a, b, team, c)
    }

    fn paste(g: &mut Graph, clip: Clip, cursor: Option<(f32, f32)>) -> HashSet<u64> {
        let offset = clip.offset(g, cursor);
        clip.insert(g, offset, str::to_string)
    }

    #[test]
    fn pasted_unlimited_turns_keep_caps_but_not_restore_values() {
        let (mut graph, a, _, team, _) = sample();
        let node = graph.node_mut(a).unwrap();
        node.max_turns = 47;
        node.set_turns_unlimited(true);
        let group = graph.group_mut(team).unwrap();
        group.max_turns = 87;
        group.set_turns_unlimited(true);
        let clip = Clip::capture(&graph, &HashSet::from([a, team])).unwrap();
        let mut target = Graph::default();
        paste(&mut target, clip, None);
        let node = target.nodes.iter_mut().find(|n| n.turns_unlimited()).unwrap();
        assert_eq!(node.turns_restore_value(), 30);
        node.set_turns_unlimited(false);
        assert_eq!(node.max_turns, 30);
        let group = target.groups.iter_mut().find(|g| g.turns_unlimited()).unwrap();
        assert_eq!(group.turns_restore_value(), 60);
        group.set_turns_unlimited(false);
        assert_eq!(group.max_turns, 60);
    }

    #[test]
    fn a_copy_holds_only_the_selection_and_edges_inside_it() {
        let (g, a, b, team, _) = sample();
        let clip = Clip::capture(&g, &HashSet::from([b, team])).unwrap();
        assert_eq!(clip.nodes.len(), 3, "b and the two members");
        assert_eq!(clip.groups.len(), 1);
        assert_eq!(clip.edges, vec![Edge { from: b, to: team }]);
        assert!(Clip::capture(&g, &HashSet::new()).is_none());
        assert!(Clip::capture(&g, &HashSet::from([u64::MAX])).is_none());
        assert!(clip.nodes.iter().all(|n| n.id != a));
    }

    #[test]
    fn a_pasted_agent_may_not_edit_the_graph() {
        let (mut g, a, ..) = sample();
        g.node_mut(a).unwrap().allow_edit_graph = true;
        let text = Clip::capture(&g, &HashSet::from([a])).unwrap().to_json();
        assert!(!text.contains("allow_edit_graph"), "{text}");
        let added = paste(&mut g, Clip::parse(&text).unwrap(), None);
        assert_eq!(added.len(), 1);
        assert!(!g.node(*added.iter().next().unwrap()).unwrap().allow_edit_graph);
        assert!(g.node(a).unwrap().allow_edit_graph, "the original keeps it");
    }

    #[test]
    fn a_pasted_agent_runs_in_the_sandbox() {
        let (mut g, a, ..) = sample();
        g.node_mut(a).unwrap().no_sandbox = true;
        let text = Clip::capture(&g, &HashSet::from([a])).unwrap().to_json();
        assert!(!text.contains("no_sandbox"), "{text}");
        // Not even from a clip someone wrote by hand.
        let forged = text.replacen("\"allow_shell\"", "\"no_sandbox\":true,\"allow_shell\"", 1);
        assert_ne!(forged, text);
        for clip in [text, forged] {
            let added = paste(&mut g, Clip::parse(&clip).unwrap(), None);
            assert!(!g.node(*added.iter().next().unwrap()).unwrap().no_sandbox);
        }
        assert!(g.node(a).unwrap().no_sandbox, "the original keeps it");
    }

    #[test]
    fn a_copy_leaves_session_archive_and_spawn_links_behind_but_keeps_the_folder() {
        let (mut g, a, b, ..) = sample();
        let n = g.node_mut(b).unwrap();
        n.session_id = Some("secret-session".into());
        n.archived = true;
        n.spawned_by = Some(a);
        n.spawn_depth = 3;
        n.workdir = "D:/work".into();
        n.allow_web = false;
        n.wait_all_replies = true;
        let text = Clip::capture(&g, &HashSet::from([b])).unwrap().to_json();
        for absent in ["session", "archived", "spawned_by", "spawn_depth"] {
            assert!(!text.contains(absent), "{absent} must not be copied: {text}");
        }
        let added = paste(&mut g, Clip::parse(&text).unwrap(), None);
        let copy = g.node(*added.iter().next().unwrap()).unwrap();
        assert!(copy.session_id.is_none() && !copy.archived && copy.spawned_by.is_none());
        assert_eq!(copy.spawn_depth, 0);
        assert_eq!(copy.workdir, "D:/work");
        assert!(!copy.allow_web && copy.wait_all_replies);
    }

    #[test]
    fn a_paste_gets_new_ids_free_names_and_its_own_group() {
        let (mut g, _, b, team, _) = sample();
        let old_ids: HashSet<u64> = g.nodes.iter().map(|n| n.id).chain([team]).collect();
        let edges = g.edges.len();
        let clip = Clip::capture(&g, &HashSet::from([b, team])).unwrap();
        let added = paste(&mut g, clip, Some((1000., 500.)));
        assert_eq!(added.len(), 2, "the loose agent and the group");
        assert!(added.is_disjoint(&old_ids));
        g.validate_names().unwrap();
        let copy = g.nodes.iter().find(|n| n.name == "b-2").expect("free_name's numbering");
        assert_eq!((copy.x, copy.y), (1000., 500.), "the top-left agent lands on the cursor");
        let new_team = g.groups.iter().find(|x| x.id != team).unwrap();
        assert_eq!(new_team.members.len(), 2);
        assert!(new_team.members.iter().all(|m| g.node(*m).unwrap().group == Some(new_team.id)));
        assert_eq!(g.edges.len(), edges + 1);
        assert!(g.edges.contains(&Edge { from: copy.id, to: new_team.id }));
    }

    #[test]
    fn a_member_copied_without_its_group_is_a_loose_agent() {
        let (mut g, _, _, team, _) = sample();
        let member = g.group(team).unwrap().members[1];
        let clip = Clip::capture(&g, &HashSet::from([member])).unwrap();
        let added = paste(&mut g, clip, None);
        assert!(g.node(*added.iter().next().unwrap()).unwrap().group.is_none());
        assert_eq!(g.group(team).unwrap().members.len(), 2);
    }

    #[test]
    fn repeated_pastes_without_a_cursor_do_not_cover_each_other() {
        let (mut g, a, ..) = sample();
        let clip = Clip::capture(&g, &HashSet::from([a])).unwrap();
        for expected in [40., 80., 120.] {
            let added = paste(&mut g, clip.clone(), None);
            let n = g.node(*added.iter().next().unwrap()).unwrap();
            assert_eq!((n.x, n.y), (expected, expected));
        }
    }

    #[test]
    fn anything_that_is_not_a_copy_is_ignored() {
        let (g, a, ..) = sample();
        let good = Clip::capture(&g, &HashSet::from([a])).unwrap().to_json();
        assert!(Clip::parse(&good).is_some());
        let newer = good.replace("\"ai_graph_clip\": 1", "\"ai_graph_clip\": 2");
        assert_ne!(newer, good);
        for bad in ["", "hello", "{}", "[1,2]", "{\"ai_graph_clip\":1,\"nodes\":[]}", newer.as_str()] {
            assert!(Clip::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_hand_edited_copy_cannot_break_the_graph() {
        let (mut g, a, b, team, _) = sample();
        let mut clip = Clip::capture(&g, &HashSet::from([a, b, team])).unwrap();
        clip.edges.extend([Edge { from: b, to: a }, Edge { from: a, to: a }, Edge { from: a, to: 999 }]);
        clip.groups[0].members.push(999);
        clip.groups[0].max_members = 0;
        clip.nodes[0].name = " user ".into();
        clip.nodes[0].max_turns = 0;
        let before = g.edges.len();
        paste(&mut g, clip, None);
        g.validate_names().unwrap();
        assert_eq!(g.edges.len(), before + 2, "only a → b and b → team");
        assert!(g.nodes.iter().all(|n| n.max_turns > 0 && !crate::model::is_reserved(&n.name)));
        assert!(g.groups.iter().all(|x| x.max_members as usize >= x.members.len()));
    }

    #[test]
    fn shift_click_adds_and_removes() {
        let one = toggled(HashSet::new(), 1);
        let two = toggled(one, 2);
        assert_eq!(two, HashSet::from([1, 2]));
        assert_eq!(toggled(two, 1), HashSet::from([2]));
    }

    #[test]
    fn moving_a_group_moves_its_members_and_nothing_else() {
        let (mut g, a, b, team, _) = sample();
        let before = g.clone();
        move_endpoints(&mut g, &[a, team], 10., -10.);
        for n in &g.nodes {
            let old = before.node(n.id).unwrap();
            let moved = n.id == a || n.group == Some(team);
            let d = if moved { (10., -10.) } else { (0., 0.) };
            assert_eq!((n.x - old.x, n.y - old.y), d, "{}", n.name);
        }
        assert_eq!(g.node(b).unwrap().x, 300.);
    }

    #[test]
    fn only_quick_moves_of_the_same_selection_join() {
        let key: GraphKey = (MachineId::Local, "g".into());
        let t = Instant::now();
        let run = NudgeRun::new(key.clone(), vec![1, 2], t, 7);
        assert!(run.continues(&key, &[1, 2], t + Duration::from_millis(499)));
        assert!(!run.continues(&key, &[1, 2], t + Duration::from_millis(500)));
        assert!(!run.continues(&key, &[1], t + Duration::from_millis(10)));
        assert!(!run.continues(&(MachineId::Local, "h".into()), &[1, 2], t));
    }
}
