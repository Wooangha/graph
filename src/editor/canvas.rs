//! Graph canvas: dot grid, bezier edges, group frames, agent node cards, marquee selection,
//! panning, node dragging, and DAG auto-layout.

use std::collections::{HashMap, HashSet};

use gpui::{
    AnyElement, ClickEvent, Context, CursorStyle, FontWeight, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, Pixels, Point, ScrollEvent, SharedString, Window, canvas, div, point, prelude::*, px,
    relative, rgb,
};

use crate::model::{AgentNode, Edge, GROUP_GAP, Graph, Group, GroupKind, MEMBER_H, MEMBER_STEP, NODE_H, NODE_W};
use crate::runtime::{LogEntry, LogKind, Party, Request, Status, format_duration_ms};

use super::clip::move_endpoints;
use super::components::{OneLine, dot, ghost, port_dot, status_icon, status_pill_at, status_word, tip};
use super::palette::pretty_key;
use super::picker_cards::NewNodeSpot;
use super::pinch::{TargetKind, pinch_target};
use super::theme::{
    ACCENT, AMBER, BG, BLUE, BORDER, BORDER_STRONG, FAINT, FS_BODY, FS_BODY_SM, FS_META, GROUP_HEAD, GROUP_PAD, MUTED,
    PORT, PURPLE, RAISED, RED, SURFACE, TEXT, add, alpha, preview, status_color, sub,
};
use super::toast::ToastAction;
use super::viewport::Viewport;
use super::{Drag, FitView, GraphEditor, NudgeDown, NudgeLeft, NudgeRight, NudgeUp, ZoomIn, ZoomOut};

/// Target awaiting a two-step delete confirmation in the navigator or on the canvas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PendingDelete {
    Graph(crate::machines::MachineId, String),
    Canvas(Vec<u64>),
    /// An undo (or redo) that would delete live agents `ids`: confirmed in the same bar.
    Undo {
        redo: bool,
        entry: u64,
        ids: Vec<u64>,
    },
}

impl PendingDelete {
    /// Asked in the canvas confirm bar (dismissed by clicking elsewhere on the canvas).
    pub(crate) fn on_canvas(&self) -> bool {
        matches!(self, Self::Canvas(_) | Self::Undo { .. })
    }
}

/// Hover and selection state for canvas edges, so `×` delete buttons only appear when targeted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EdgeUi {
    pub hovered: Option<Edge>,
    pub selected: Option<Edge>,
}

const EDGE_HIT_RADIUS: f32 = 12.0;

/// A connection let go this close to a card just missed it (or never left): nothing is added.
const DROP_MARGIN: f32 = 14.0;

/// Whether `(x, y)` is more than `margin` away from every rectangle.
fn clear_of(rects: &[(f32, f32, f32, f32)], (x, y): (f32, f32), margin: f32) -> bool {
    !rects
        .iter()
        .any(|(rx, ry, rw, rh)| x >= rx - margin && x <= rx + rw + margin && y >= ry - margin && y <= ry + rh + margin)
}

/// One agent's runtime state as its card shows it.
struct CardLive {
    status: Status,
    queued: usize,
    /// Running/waiting/error telemetry: (text, right-aligned text, color).
    live_line: Option<(String, Option<String>, u32)>,
    idle_warn: bool,
    /// Waits for the user's answer to a question of its own: `질문 대기` (ask-user spec 4.1).
    asks: bool,
}

/// The runtime state one canvas frame needs, read under a single lock (`canvas_live`).
#[derive(Default)]
struct CanvasLive {
    cards: HashMap<u64, CardLive>,
    group_turns: HashMap<u64, u32>,
    active_edges: HashSet<(u64, u64)>,
    paused: bool,
    queued_total: usize,
    open_requests: usize,
}

impl GraphEditor {
    // ---- geometry & layout ----

    pub(super) fn graph_point(&self, window_pos: Point<Pixels>) -> Point<Pixels> {
        self.viewport.to_graph(sub(window_pos, self.canvas_origin.get()))
    }

    fn is_endpoint_hidden(&self, id: u64) -> bool {
        if !self.hide_archived {
            return false;
        }
        if let Some(g) = self.graph.group(id) {
            return g.members.iter().filter_map(|m| self.graph.node(*m)).all(|n| n.archived);
        }
        self.graph.node(id).is_some_and(|n| n.archived)
    }

    /// Everything a selection can hold: the loose agents and groups shown on the canvas.
    pub(super) fn visible_endpoints(&self) -> impl Iterator<Item = u64> + '_ {
        let loose = self.graph.nodes.iter().filter(|n| n.group.is_none()).map(|n| n.id);
        loose.chain(self.graph.groups.iter().map(|g| g.id)).filter(|id| !self.is_endpoint_hidden(*id))
    }

    /// A group's visible members in order (the leader first).
    fn visible_members<'a>(&'a self, g: &'a Group) -> impl Iterator<Item = &'a AgentNode> + 'a {
        g.members.iter().filter_map(|m| self.graph.node(*m)).filter(|n| !(self.hide_archived && n.archived))
    }

    /// Top-left of a group's first member row: the smallest stored member position. Members are
    /// drawn as rows stacked from here in member order, whatever their own stored positions say,
    /// so graphs laid out with the older, taller cards come out compact without being rewritten.
    fn member_origin(&self, g: &Group) -> Option<(f32, f32)> {
        let mut it = self.visible_members(g).peekable();
        it.peek()?;
        Some(it.fold((f32::MAX, f32::MAX), |(x, y), n| (x.min(n.x), y.min(n.y))))
    }

    /// A visible agent's box in graph coordinates: a card, or a compact row inside its group.
    pub(super) fn card_rect(&self, id: u64) -> Option<(f32, f32, f32, f32)> {
        let n = self.graph.node(id).filter(|n| !(self.hide_archived && n.archived))?;
        let row = n.group.and_then(|gid| self.graph.group(gid)).and_then(|g| {
            let (x, y) = self.member_origin(g)?;
            let i = self.visible_members(g).position(|m| m.id == id)?;
            Some((x, y + i as f32 * MEMBER_STEP, NODE_W, MEMBER_H))
        });
        Some(row.unwrap_or((n.x, n.y, NODE_W, if n.group.is_some() { MEMBER_H } else { NODE_H })))
    }

    /// An edge endpoint's box in graph coordinates: an agent card or a group frame.
    /// Returns `None` for nodes/groups hidden by `hide_archived`.
    pub(super) fn endpoint_rect(&self, id: u64) -> Option<(f32, f32, f32, f32)> {
        if let Some(g) = self.graph.group(id) {
            let (x0, y0) = self.member_origin(g)?;
            let rows = self.visible_members(g).count() as f32;
            let h = rows * MEMBER_H + (rows - 1.) * GROUP_GAP;
            return Some((x0 - GROUP_PAD, y0 - GROUP_HEAD, NODE_W + GROUP_PAD * 2., h + GROUP_HEAD + GROUP_PAD));
        }
        self.graph.node(id).filter(|n| n.group.is_none()).and_then(|_| self.card_rect(id))
    }

    fn in_port(&self, id: u64) -> Option<Point<Pixels>> {
        let (x, y, _, h) = self.endpoint_rect(id)?;
        Some(self.viewport.to_screen(x, y + h / 2.))
    }

    fn out_port(&self, id: u64) -> Option<Point<Pixels>> {
        let (x, y, w, h) = self.endpoint_rect(id)?;
        Some(self.viewport.to_screen(x + w, y + h / 2.))
    }

    /// Top-left of the first empty w×h area in view (graph coords), scanning down then right.
    pub(super) fn free_spot(&self, w: f32, h: f32) -> (f32, f32) {
        const MARGIN: f32 = 28.0;
        let taken: Vec<(f32, f32, f32, f32)> = self
            .graph
            .nodes
            .iter()
            .filter(|n| n.group.is_none())
            .map(|n| n.id)
            .chain(self.graph.groups.iter().map(|g| g.id))
            .filter_map(|id| self.endpoint_rect(id))
            .collect();
        let corner = self.viewport.to_graph(point(px(40.), px(40.)));
        let (x0, y0) = (f32::from(corner.x), f32::from(corner.y));
        for c in 0..8 {
            for r in 0..16 {
                let (x, y) = (x0 + c as f32 * (NODE_W + 60.0), y0 + r as f32 * 40.0);
                let clear = taken.iter().all(|(tx, ty, tw, th)| {
                    x + w + MARGIN <= *tx || *tx + tw + MARGIN <= x || y + h + MARGIN <= *ty || *ty + th + MARGIN <= y
                });
                if clear {
                    return (x, y);
                }
            }
        }
        (x0, y0)
    }

    pub(super) fn fit_view(&mut self, cx: &mut Context<Self>) {
        let rects: Vec<(f32, f32, f32, f32)> = self
            .graph
            .nodes
            .iter()
            .filter(|n| n.group.is_none())
            .map(|n| n.id)
            .chain(self.graph.groups.iter().map(|g| g.id))
            .filter_map(|id| self.endpoint_rect(id))
            .collect();
        if rects.is_empty() {
            self.viewport = Viewport::default();
            cx.notify();
            return;
        }
        let min_x = rects.iter().map(|r| r.0).fold(f32::MAX, f32::min);
        let min_y = rects.iter().map(|r| r.1).fold(f32::MAX, f32::min);
        let max_x = rects.iter().map(|r| r.0 + r.2).fold(f32::MIN, f32::max);
        let max_y = rects.iter().map(|r| r.1 + r.3).fold(f32::MIN, f32::max);
        self.viewport = Viewport::fitting((min_x, min_y), (max_x, max_y), self.canvas_size.get());
        cx.notify();
    }

    pub(super) fn fit_view_action(&mut self, _: &FitView, _: &mut Window, cx: &mut Context<Self>) {
        self.fit_view(cx);
    }

    pub(super) fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        self.set_viewport(self.viewport.stepped(true, self.canvas_center()), cx);
    }

    pub(super) fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        self.set_viewport(self.viewport.stepped(false, self.canvas_center()), cx);
    }

    fn canvas_center(&self) -> Point<Pixels> {
        let size = self.canvas_size.get();
        point(size.width / 2., size.height / 2.)
    }

    /// Zooms, unless the view is being dragged (that would jump back to where the drag began).
    fn set_viewport(&mut self, viewport: Viewport, cx: &mut Context<Self>) {
        if !matches!(self.drag, Drag::Pan { .. }) {
            self.viewport = viewport;
            cx.notify();
        }
    }

    /// A touchpad pinch zooms around the pointer, as Ctrl+wheel does.
    pub(super) fn pinch_canvas(&mut self, factor: f32, position: Point<Pixels>, cx: &mut Context<Self>) {
        let next = self.viewport.pinched(factor, sub(position, self.canvas_origin.get()));
        if next != self.viewport {
            self.set_viewport(next, cx);
        }
    }

    /// The wheel scrolls the canvas; with Ctrl (Cmd) it zooms around the pointer.
    fn canvas_wheel(&mut self, e: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let delta = e.delta.pixel_delta(window.line_height());
        if e.modifiers.control || e.modifiers.platform {
            let at = sub(e.position, self.canvas_origin.get());
            self.set_viewport(self.viewport.wheeled(f32::from(delta.y), at), cx);
            return;
        }
        self.viewport.pan = add(self.viewport.pan, delta);
        cx.notify();
    }

    pub(super) fn auto_layout(&mut self, cx: &mut Context<Self>) {
        let before = self.begin_edit(cx);
        self.graph.auto_layout();
        self.commit_edit(before, "자동 정렬을");
        self.fit_view(cx);
        self.notice("그래프를 DAG 순서대로 정렬했어요.");
        cx.notify();
    }

    pub(super) fn toggle_hide_archived(&mut self, cx: &mut Context<Self>) {
        self.hide_archived = !self.hide_archived;
        if self.hide_archived {
            if self.selected.is_some_and(|id| self.is_endpoint_hidden(id)) {
                self.select(None, cx);
            }
            let hidden: Vec<u64> = self.multi.iter().copied().filter(|id| self.is_endpoint_hidden(*id)).collect();
            for id in hidden {
                self.multi.remove(&id);
            }
        }
        cx.notify();
    }

    pub(super) fn delete_archived_nodes(&mut self, cx: &mut Context<Self>) {
        let archived_ids: Vec<u64> = self.graph.nodes.iter().filter(|n| n.archived).map(|n| n.id).collect();
        if archived_ids.is_empty() {
            return;
        }
        // Deleting happens only after the canvas confirm bar is accepted.
        self.pending_delete = Some(PendingDelete::Canvas(archived_ids));
        cx.notify();
    }

    /// Starts two-step delete confirmation for the current canvas selection (node, group, or multi),
    /// or deletes a selected edge directly.
    pub(super) fn request_delete_selected(&mut self, cx: &mut Context<Self>) {
        let mut ids: Vec<u64> = self.selection().into_iter().collect();
        if ids.is_empty() {
            let Some(edge) = self.edge_ui.selected.take() else { return };
            if self.edge_ui.hovered == Some(edge) {
                self.edge_ui.hovered = None;
            }
            self.delete_edge(edge, cx);
            cx.notify();
            return;
        }
        ids.sort_unstable();
        ids.retain(|id| self.graph.node(*id).is_some() || self.graph.group(*id).is_some());
        if ids.is_empty() {
            return;
        }
        self.pending_delete = Some(PendingDelete::Canvas(ids));
        cx.notify();
    }

    fn is_point_on_node(&self, local: Point<Pixels>) -> bool {
        let p = self.viewport.to_graph(local);
        let (x, y) = (f32::from(p.x), f32::from(p.y));
        self.graph
            .nodes
            .iter()
            .filter_map(|n| self.card_rect(n.id))
            .any(|(rx, ry, rw, rh)| x >= rx && x <= rx + rw && y >= ry && y <= ry + rh)
    }

    /// Whether any edge goes into / comes out of endpoint `id`.
    fn connected_sides(&self, id: u64) -> (bool, bool) {
        let edges = &self.graph.edges;
        (edges.iter().any(|e| e.to == id), edges.iter().any(|e| e.from == id))
    }

    /// Closest visible edge within `EDGE_HIT_RADIUS` of `local` (canvas-local coords).
    fn edge_at(&self, local: Point<Pixels>) -> Option<Edge> {
        if self.is_point_on_node(local) {
            return None;
        }
        let mut best: Option<(f32, Edge)> = None;
        for &e in &self.graph.edges {
            let (Some(a), Some(b)) = (self.out_port(e.from), self.in_port(e.to)) else { continue };
            let zoom = self.viewport.zoom();
            let (a, b) = edge_span(a, b, zoom);
            let dist = distance_to_bezier(local, a, b, zoom);
            if dist <= EDGE_HIT_RADIUS && best.is_none_or(|(d, _)| dist < d) {
                best = Some((dist, e));
            }
        }
        best.map(|(_, e)| e)
    }

    /// Removes an edge (its `×` button or Delete on a selected edge).
    fn delete_edge(&mut self, edge: Edge, cx: &mut Context<Self>) {
        let before = self.begin_edit(cx);
        self.graph.edges.retain(|x| *x != edge);
        self.commit_edit(before, "연결 삭제를");
    }

    pub(super) fn confirm_canvas_delete(&mut self, cx: &mut Context<Self>) {
        let ids = match self.pending_delete.take() {
            Some(PendingDelete::Canvas(ids)) => ids,
            Some(PendingDelete::Undo { redo, entry, .. }) => {
                self.history_step(redo, Some(entry), cx);
                return;
            }
            other => {
                self.pending_delete = other;
                return;
            }
        };
        let before = self.begin_edit(cx);
        if self.selected.is_some_and(|s| ids.contains(&s)) {
            self.select(None, cx);
        }
        for id in &ids {
            self.multi.remove(id);
        }
        for id in ids {
            self.graph.remove_node(id);
        }
        if self.selected.is_some_and(|s| self.graph.node(s).is_none() && self.graph.group(s).is_none()) {
            self.select(None, cx);
        }
        let label = delete_label(&before, &self.graph);
        if let Some(entry) = self.commit_edit(before, "삭제를") {
            self.notice_action(
                format!("{label} · {}로 되돌릴 수 있어요", pretty_key("secondary-z")),
                "되돌리기",
                ToastAction::Undo(entry),
            );
        }
        cx.notify();
    }

    // ---- canvas input ----

    /// Left click/drag on empty canvas: select an edge if clicked on one, else rubber-band selection.
    fn canvas_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.pending_delete.as_ref().is_some_and(PendingDelete::on_canvas) {
            self.pending_delete = None;
        }
        self.select(None, cx);
        self.multi.clear();
        self.mouse = e.position;
        let local = sub(e.position, self.canvas_origin.get());
        if let Some(edge) = self.edge_at(local) {
            self.edge_ui.selected = Some(edge);
            self.edge_ui.hovered = Some(edge);
            self.drag = Drag::None;
            cx.notify();
            return;
        }
        self.edge_ui.selected = None;
        if e.click_count == 2 {
            self.drag = Drag::None;
            let spot = NewNodeSpot::at(self.graph_point(e.position), e.position);
            self.open_node_picker(spot, window, cx);
            return;
        }
        self.drag = Drag::Marquee { start: e.position };
        cx.notify();
    }

    /// Right or middle drag anywhere on the canvas: pan.
    fn canvas_pan_down(&mut self, e: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag = Drag::Pan { start: e.position, pan0: self.viewport.pan };
    }

    /// Starts a move: of the whole rubber-band selection if `id` is in it, else returns false.
    fn start_multi_move(&mut self, id: u64, pos: Point<Pixels>) -> bool {
        if self.multi.len() > 1 && self.multi.contains(&self.graph.endpoint_of(id)) {
            self.drag = Drag::Multi { last: self.graph_point(pos) };
            return true;
        }
        self.multi.clear();
        false
    }

    /// Graph-space rectangle between two window points.
    fn marquee_rect(&self, a: Point<Pixels>, b: Point<Pixels>) -> (f32, f32, f32, f32) {
        let origin = self.canvas_origin.get();
        self.viewport.graph_rect(sub(a, origin), sub(b, origin))
    }

    fn canvas_mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.mouse = e.position;
        match self.drag {
            Drag::None => {
                let local = sub(e.position, self.canvas_origin.get());
                let hit = self.edge_at(local);
                if hit != self.edge_ui.hovered {
                    self.edge_ui.hovered = hit;
                    cx.notify();
                }
                return;
            }
            Drag::ResizeSidebar { .. } | Drag::ResizeTerminal { .. } => return,
            Drag::Pan { start, pan0 } => {
                self.edge_ui.hovered = None;
                self.viewport.pan = add(pan0, sub(e.position, start));
            }
            Drag::Node { id, grab } => {
                self.edge_ui.hovered = None;
                let p = sub(self.graph_point(e.position), grab);
                if let Some(n) = self.graph.node_mut(id) {
                    n.x = f32::from(p.x).round();
                    n.y = f32::from(p.y).round();
                }
            }
            Drag::Group { id, last } => {
                self.edge_ui.hovered = None;
                let p = self.graph_point(e.position);
                let (dx, dy) = (f32::from(p.x - last.x), f32::from(p.y - last.y));
                let members = self.graph.group(id).map(|g| g.members.clone()).unwrap_or_default();
                for m in members {
                    if let Some(n) = self.graph.node_mut(m) {
                        n.x += dx;
                        n.y += dy;
                    }
                }
                self.drag = Drag::Group { id, last: p };
            }
            Drag::Multi { last } => {
                self.edge_ui.hovered = None;
                let p = self.graph_point(e.position);
                let (dx, dy) = (f32::from(p.x - last.x), f32::from(p.y - last.y));
                let ends: Vec<u64> = self.multi.iter().copied().collect();
                move_endpoints(&mut self.graph, &ends, dx, dy);
                self.drag = Drag::Multi { last: p };
            }
            Drag::Marquee { .. } | Drag::Connect { .. } => {
                self.edge_ui.hovered = None;
            }
        }
        cx.notify();
    }

    /// Whether a connection dropped at `pos` landed on empty canvas, clear of every card, frame
    /// and port.
    fn is_drop_on_empty(&self, pos: Point<Pixels>) -> bool {
        if !gpui::Bounds::new(self.canvas_origin.get(), self.canvas_size.get()).contains(&pos) {
            return false;
        }
        let p = self.graph_point(pos);
        let rects: Vec<_> = self.visible_endpoints().filter_map(|id| self.endpoint_rect(id)).collect();
        clear_of(&rects, (f32::from(p.x), f32::from(p.y)), DROP_MARGIN / self.viewport.zoom())
    }

    fn canvas_mouse_up(&mut self, e: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.drag, Drag::ResizeSidebar { .. } | Drag::ResizeTerminal { .. }) {
            return;
        }
        if let Drag::Connect { from } = self.drag
            && e.button == MouseButton::Left
            && self.is_drop_on_empty(e.position)
        {
            self.drag = Drag::None;
            let spot = NewNodeSpot::connected(from, self.graph_point(e.position), e.position);
            self.open_node_picker(spot, window, cx);
            cx.notify();
            return;
        }
        if let Drag::Marquee { start } = self.drag {
            let (x, y, w, h) = self.marquee_rect(start, self.mouse);
            if w > 4. || h > 4. {
                self.multi = self
                    .visible_endpoints()
                    .filter(|id| {
                        self.endpoint_rect(*id)
                            .is_some_and(|(rx, ry, rw, rh)| rx < x + w && x < rx + rw && ry < y + h && y < ry + rh)
                    })
                    .collect();
                if self.multi.len() == 1 {
                    let only = self.multi.drain().next();
                    self.select(only, cx);
                }
            }
        }
        if matches!(self.drag, Drag::Node { .. } | Drag::Group { .. } | Drag::Multi { .. }) {
            for n in &mut self.graph.nodes {
                n.x = n.x.round();
                n.y = n.y.round();
            }
            // One undo entry for the whole drag, from where it started.
            match self.drag_before.take() {
                Some(before) => {
                    self.commit_edit(before, "이동을");
                }
                None => {
                    self.sync();
                }
            }
        }
        if !matches!(self.drag, Drag::None) {
            self.drag = Drag::None;
            cx.notify();
        }
    }

    fn finish_connect(&mut self, to: u64, cx: &mut Context<Self>) {
        if let Drag::Connect { from } = std::mem::replace(&mut self.drag, Drag::None) {
            let before = self.begin_edit(cx);
            match self.graph.add_edge(from, to) {
                Ok(()) => {
                    self.commit_edit(before, "연결을");
                }
                Err(e) => self.notice(e),
            }
        }
        cx.notify();
    }

    // ---- rendering ----

    fn render_group(&self, gid: u64, live: &CanvasLive, cx: &mut Context<Self>) -> Option<AnyElement> {
        let g = self.graph.group(gid)?;
        let (x, y, w, h) = self.endpoint_rect(gid)?;
        let used = live.group_turns.get(&gid).copied().unwrap_or(0);
        let selected = self.selected == Some(gid) || self.multi.contains(&gid);
        // Turns only matter near the cap (or when the user is looking at this group).
        let show_turns = super::limits_ui::group_badge_visible(used, g.max_turns, selected);
        let turns_color = if !g.turns_unlimited() && used >= g.max_turns {
            RED
        } else if super::limits_ui::near_cap(u64::from(used), g.max_turns) {
            AMBER
        } else {
            FAINT
        };
        let name = g.name.clone();
        let max_turns = g.max_turns;
        let border = if selected {
            rgb(ACCENT)
        } else {
            // The running member shows itself; orange around the whole group would read as "selected".
            alpha(PURPLE, 0x66)
        };
        let kind = match g.kind {
            GroupKind::Array => format!("{}명", g.members.len()),
            GroupKind::Vector => format!("{}/{}명", g.members.len(), g.max_members),
        };
        let hover_group: SharedString = format!("group-{gid}").into();
        let connecting = matches!(self.drag, Drag::Connect { .. });
        let (has_in, has_out) = self.connected_sides(gid);
        let view = self.viewport;
        let (at, s) = (view.to_screen(x, y), |v: f32| view.scale(v));
        let overview = view.is_overview();
        let port = |pid: &'static str, px_x: f32, connected: bool| {
            port_dot((pid, gid), s(px_x), s(h / 2.), port_size(view.zoom())).when(!connecting, |d| {
                // Lines only start from "out": a ring on "in" would just cover the arrowhead there.
                let d = d.opacity(idle_port_opacity(connected));
                if pid.ends_with("in") && connected { d } else { d.group_hover(hover_group.clone(), |s| s.opacity(1.)) }
            })
        };
        Some(
            div()
                .id(("group", gid))
                .group(hover_group.clone())
                .absolute()
                .left(at.x)
                .top(at.y)
                .w(s(w))
                .h(s(h))
                .rounded(s(18.))
                .bg(alpha(PURPLE, 0x10))
                .when(selected, |d| d.border_2())
                .when(!selected, |d| d.border_1())
                .border_color(border)
                .cursor(CursorStyle::OpenHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus, cx);
                        if e.modifiers.shift {
                            this.toggle_selected(gid, cx);
                            return;
                        }
                        this.drag_before = Some(this.begin_edit(cx));
                        if this.start_multi_move(gid, e.position) {
                            return;
                        }
                        this.select(Some(gid), cx);
                        this.drag = Drag::Group { id: gid, last: this.graph_point(e.position) };
                    }),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(s(GROUP_HEAD))
                        .px(s(12.))
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            div()
                                .min_w_0()
                                .one_line()
                                .text_size(if overview {
                                    overview_text(GROUP_HEAD * view.zoom(), FS_BODY_SM)
                                } else {
                                    s(FS_BODY_SM)
                                })
                                .when(overview, |d| d.line_height(relative(1.3)))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(TEXT))
                                .child(name),
                        )
                        .when(!overview, |d| {
                            d.child(div().flex_none().text_size(s(FS_META)).text_color(rgb(PURPLE)).child(kind))
                        })
                        .child(div().flex_1())
                        .when(show_turns && !overview, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(s(FS_META))
                                    .text_color(rgb(turns_color))
                                    .child(super::limits_ui::cap_text("턴", u64::from(used), max_turns)),
                            )
                        }),
                )
                .child(
                    port("gin", 0., has_in)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseUpEvent, _, cx| this.finish_connect(gid, cx)),
                        ),
                )
                .child(port("gout", w, has_out).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.mouse = e.position;
                        this.drag = Drag::Connect { from: gid };
                        cx.notify();
                    }),
                ))
                .into_any_element(),
        )
    }

    /// Everything the canvas reads from the runtime this frame, under one lock and with one pass
    /// over the requests (cards used to lock and scan per node).
    fn canvas_live(&self) -> CanvasLive {
        let now_ms = chrono::Local::now().timestamp_millis();
        let blocks = self.machine(&self.active_machine).map_or(&[][..], |m| m.blocks.as_slice());
        let s = self.runtime.lock();
        let mut live = CanvasLive { paused: s.paused, group_turns: s.group_turns.clone(), ..Default::default() };
        // Per target: summed pending child replies and the newest open request's creation time.
        let mut pending: HashMap<u64, usize> = HashMap::new();
        // Questions each agent waits for the user to answer.
        let mut asked: HashMap<u64, Vec<&Request>> = HashMap::new();
        let mut newest_open: HashMap<u64, i64> = HashMap::new();
        for r in s.requests.values().filter(|r| r.open) {
            live.open_requests += 1;
            if r.is_user_question() {
                if let (true, Party::Node(f)) = (r.is_blocking_question(), r.from) {
                    asked.entry(f).or_default().push(r);
                }
                continue;
            }
            *pending.entry(r.to).or_default() += r.pending;
            let t = newest_open.entry(r.to).or_insert(r.created_ms);
            *t = (*t).max(r.created_ms);
            if let Party::Node(f) = r.from {
                live.active_edges.insert((self.graph.endpoint_of(f), self.graph.endpoint_of(r.to)));
            }
        }
        for (&id, st) in &s.nodes {
            live.queued_total += st.queued();
            let Some(n) = self.graph.node(id) else { continue };
            // One judgment for the count and what the card says it does (pending-messages spec 4.1, 8.4).
            let waiting = self.waiting_at(&s, id);
            let (live_line, idle_warn) = match st.status {
                Status::Running => {
                    // From when it started, not when it was sent (pending-messages spec 4.3).
                    let active_created_ms = st
                        .active
                        .and_then(|rid| s.requests.get(&rid))
                        .map(|r| super::activity::waiting::clock_start(r.created_ms, r.started_ms))
                        .or_else(|| newest_open.get(&id).copied());
                    let (left, right, color, warn) = running_card_telemetry(
                        &st.log,
                        &waiting.user_requests,
                        active_created_ms,
                        now_ms,
                        st.idle_ms(),
                        n.timeout_min,
                    );
                    (Some((left, right, color)), warn)
                }
                Status::Waiting => {
                    let pending = pending.get(&id).copied().unwrap_or(0);
                    let line = waiting_line(pending, asked.get(&id).into_iter().flatten().copied());
                    (Some((line, None, BLUE)), false)
                }
                Status::Error => match st.quota_retry_at_ms {
                    Some(at_ms) => {
                        let family = crate::runtime::model_family(&self.graph, n, self.node_cli_defaults(n));
                        let block = super::attention::block_for(blocks, &self.active_graph_id, id, n.runtime, family);
                        let long = crate::runtime::waits_long(st, now_ms);
                        let text =
                            super::attention::quota_card_text(at_ms, long, st.quota_known, n.runtime, block, now_ms);
                        (Some((text, None, AMBER)), false)
                    }
                    None => (Some((error_telemetry_text(&st.log), None, RED)), false),
                },
                _ => (None, false),
            };
            // Another CLI runs it through a long limit (quota-routing spec 2.4): `↪ Claude로 대신`.
            let live_line = match &st.standin {
                Some(run) => {
                    Some(super::standin_ui::card_line(run.runtime, live_line.filter(|_| st.status == Status::Running)))
                }
                None => live_line,
            };
            let asks = asked.contains_key(&id);
            // The same count as the log's `대기 N ↓` and the overview (pending-messages spec 4.1).
            live.cards.insert(id, CardLive { status: st.status, queued: waiting.count, live_line, idle_warn, asks });
        }
        live
    }

    pub(super) fn render_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let live = self.canvas_live();
        // Edges with an open request on them are highlighted.
        let active_edges = &live.active_edges;
        let mut edges: Vec<(Point<Pixels>, Point<Pixels>, f32, Hsla)> = Vec::new();
        let mut edge_buttons = Vec::new();
        let zoom = self.viewport.zoom();
        for (i, e) in self.graph.edges.iter().enumerate() {
            let (Some(a), Some(b)) = (self.out_port(e.from), self.in_port(e.to)) else { continue };
            let is_selected = self.edge_ui.selected == Some(*e);
            let is_hovered = self.edge_ui.hovered == Some(*e);
            let color = if is_selected || active_edges.contains(&(e.from, e.to)) {
                rgb(ACCENT)
            } else if is_hovered {
                rgb(MUTED)
            } else {
                rgb(EDGE)
            };
            let (a, b) = edge_span(a, b, zoom);
            let width = if is_selected || is_hovered { 2.0 } else { 1.5 } * line_scale(zoom);
            edges.push((a, b, width, color.into()));
            if is_hovered || is_selected {
                let mid = bezier_mid(a, b, zoom);
                let edge = *e;
                edge_buttons.push(
                    div()
                        .id(("edge-del", i))
                        .absolute()
                        .left(mid.x - px(9.))
                        .top(mid.y - px(9.))
                        .size(px(18.))
                        .rounded_full()
                        .bg(rgb(BG))
                        .border_1()
                        .border_color(if is_selected { rgb(ACCENT) } else { rgb(BORDER_STRONG) })
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(RED)).border_color(rgb(RED)).text_color(rgb(0xffffff)))
                        .child("×")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if this.edge_ui.selected == Some(edge) {
                                    this.edge_ui.selected = None;
                                }
                                if this.edge_ui.hovered == Some(edge) {
                                    this.edge_ui.hovered = None;
                                }
                                this.delete_edge(edge, cx);
                                cx.notify();
                            }),
                        ),
                );
            }
        }
        // Active and selected lines go on top where edges share a port.
        edges.sort_by_key(|e| e.3 == rgb(ACCENT).into());
        let pending = match self.drag {
            Drag::Connect { from } => self.out_port(from).map(|a| (a, sub(self.mouse, self.canvas_origin.get()))),
            // The dropped line stays until an agent is picked for its other end.
            _ => self.node_picker.and_then(|s| {
                let end = self.viewport.to_screen(s.x, s.y + NODE_H / 2.);
                Some((self.out_port(s.from?)?, end))
            }),
        };

        let origin_cell = self.canvas_origin.clone();
        let size_cell = self.canvas_size.clone();
        let pan = self.viewport.pan;
        let painter = canvas(
            move |bounds, _, _| {
                origin_cell.set(bounds.origin);
                size_cell.set(bounds.size);
            },
            move |bounds, _, window, _| {
                // Zoomed out, only every 2nd (4th, …) dot is drawn.
                let mut step = 22.0 * zoom;
                while step < 14.0 {
                    step *= 2.0;
                }
                let ox = f32::from(pan.x).rem_euclid(step);
                let oy = f32::from(pan.y).rem_euclid(step);
                let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let mut y = oy;
                while y < h {
                    let mut x = ox;
                    while x < w {
                        window.paint_quad(gpui::fill(
                            gpui::Bounds::new(add(bounds.origin, point(px(x), px(y))), gpui::size(px(1.), px(1.))),
                            rgb(0x32302d),
                        ));
                        x += step;
                    }
                    y += step;
                }
                for (a, b, width, color) in edges {
                    let (a, b) = (add(bounds.origin, a), add(bounds.origin, b));
                    paint_bezier(window, a, b, zoom, width, color);
                    paint_arrow(window, b, zoom, color);
                }
                if let Some((a, b)) = pending {
                    paint_bezier(window, add(bounds.origin, a), add(bounds.origin, b), zoom, 1.5, rgb(ACCENT).into());
                }
            },
        )
        .absolute()
        .size_full();

        // The selected node is drawn last so it sits on top.
        let mut order: Vec<u64> = self
            .graph
            .nodes
            .iter()
            .filter(|n| !(self.hide_archived && n.archived))
            .map(|n| n.id)
            .filter(|id| Some(*id) != self.selected)
            .collect();
        order.extend(
            self.selected.filter(|id| self.graph.node(*id).is_some_and(|n| !(self.hide_archived && n.archived))),
        );
        let nodes: Vec<_> = order.into_iter().filter_map(|id| self.render_node(id, &live, cx)).collect();
        let gids: Vec<u64> = self.graph.groups.iter().map(|g| g.id).collect();
        let groups: Vec<AnyElement> = gids.into_iter().filter_map(|g| self.render_group(g, &live, cx)).collect();

        // Toast stack (info closes on its own, errors stay).
        let notice = self.render_toasts(cx);

        // Backend state the user must see: restored work waiting for a decision, or a lost link.
        let (paused, queued_after_restart) = (live.paused, live.queued_total + live.open_requests);
        let link_error = self
            .runtime
            .binding()
            .filter(|b| !b.is_connected())
            .map(|b| b.last_error().unwrap_or_else(|| "백엔드에 연결 중…".to_string()));
        let banner = if let Some(err) = link_error {
            Some(
                div()
                    .absolute()
                    .bottom(px(52.))
                    .left_3()
                    .right_3()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .max_w(px(620.))
                            .px_3p5()
                            .py_2()
                            .rounded_lg()
                            .bg(rgb(SURFACE))
                            .border_1()
                            .border_color(alpha(RED, 0x88))
                            .text_sm()
                            .text_color(rgb(TEXT))
                            .child(format!("⚠ {err} — 다시 연결하는 중이에요. 에이전트는 백엔드에서 계속 실행돼요.")),
                    )
                    .into_any_element(),
            )
        } else if paused {
            Some(
                div()
                    .absolute()
                    .bottom(px(52.))
                    .left_3()
                    .right_3()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .id("paused-banner")
                            .max_w(px(680.))
                            .flex()
                            .items_center()
                            .gap_3()
                            .px_3p5()
                            .py_2()
                            .rounded_lg()
                            .bg(rgb(SURFACE))
                            .border_1()
                            .border_color(alpha(ACCENT, 0xaa))
                            .shadow_md()
                            .text_sm()
                            .text_color(rgb(TEXT))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(div().flex_1().min_w_0().child(format!(
                                "종료 전에 하던 작업이 멈춰 있어요 (남은 요청·대기 {queued_after_restart}개). 이어서 진행할까요?"
                            )))
                            .child(
                                ghost("paused-continue")
                                    .bg(alpha(ACCENT, 0x30))
                                    .text_color(rgb(TEXT))
                                    .child("이어서 진행")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.continue_paused(cx))),
                            )
                            .child(
                                ghost("paused-discard")
                                    .border_1()
                                    .border_color(rgb(BORDER))
                                    .child("버리기")
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.discard_paused(cx))),
                            ),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };
        let banner_shown = banner.is_some();

        let delete_confirm = match &self.pending_delete {
            Some(pending @ (PendingDelete::Canvas(ids) | PendingDelete::Undo { ids, .. })) => {
                let running_ids: HashSet<u64> =
                    live.cards.iter().filter_map(|(&id, c)| (c.status == Status::Running).then_some(id)).collect();
                let msg = match pending {
                    PendingDelete::Undo { redo, .. } => format!(
                        "{} 실행 중이거나 세션이 있는 에이전트가 삭제돼요. {}",
                        if *redo { "다시 실행하면" } else { "되돌리면" },
                        canvas_delete_confirm_text(&self.graph, &running_ids, ids)
                    ),
                    _ => canvas_delete_confirm_text(&self.graph, &running_ids, ids),
                };
                Some(
                    div()
                        .absolute()
                        // Above the restore/connection banner when one is shown.
                        .bottom(px(if banner_shown { 112. } else { 52. }))
                        .left_3()
                        .right_3()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id("canvas-delete-confirm")
                                .max_w(px(680.))
                                .flex()
                                .items_center()
                                .gap_3()
                                .px_3p5()
                                .py_2()
                                .rounded_lg()
                                .bg(rgb(SURFACE))
                                .border_1()
                                .border_color(alpha(RED, 0xaa))
                                .shadow_md()
                                .text_sm()
                                .text_color(rgb(TEXT))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(div().flex_1().min_w_0().child(msg))
                                .child(
                                    ghost("canvas-delete-ok")
                                        .flex_none()
                                        .bg(alpha(RED, 0x2a))
                                        .border_1()
                                        .border_color(alpha(RED, 0x88))
                                        .text_color(rgb(RED))
                                        .child("삭제")
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.confirm_canvas_delete(cx);
                                        })),
                                )
                                .child(
                                    ghost("canvas-delete-cancel")
                                        .flex_none()
                                        .border_1()
                                        .border_color(rgb(BORDER))
                                        .child("취소")
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                            this.pending_delete = None;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            }
            _ => None,
        };

        let marquee = match self.drag {
            Drag::Marquee { start } => {
                let (x, y, w, h) = self.marquee_rect(start, self.mouse);
                let at = self.viewport.to_screen(x, y);
                Some(
                    div()
                        .absolute()
                        .left(at.x)
                        .top(at.y)
                        .w(self.viewport.scale(w))
                        .h(self.viewport.scale(h))
                        .rounded_sm()
                        .bg(alpha(ACCENT, 0x18))
                        .border_1()
                        .border_color(alpha(ACCENT, 0xaa)),
                )
            }
            _ => None,
        };

        // The budget, once it matters: a quiet reminder at 80 %, a red flag when it is spent.
        let budget_badge = {
            let level = self.budget_level();
            let fraction = self.runtime.lock().budget_fraction();
            let pct = fraction.map_or(String::new(), |f| format!(" {:.0}%", f * 100.0));
            let spent = level == super::budget_ui::BudgetLevel::Spent;
            let can_reset_usage = self.can_reset_usage();
            let shown = match level {
                super::budget_ui::BudgetLevel::Spent => Some((RED, format!("예산 소진{pct}"))),
                super::budget_ui::BudgetLevel::Warning => Some((AMBER, format!("예산{pct} 사용"))),
                super::budget_ui::BudgetLevel::Fine => None,
            };
            shown.map(|(color, text)| {
                div()
                    .id("canvas-budget-badge")
                    .absolute()
                    .top_3()
                    .right_3()
                    .max_w(px(340.))
                    .min_w_0()
                    .px_2p5()
                    .py_1()
                    .rounded_full()
                    .bg(alpha(color, 0x22))
                    .border_1()
                    .border_color(alpha(color, 0x99))
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(color))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(text)
                    .when(spent, |d| {
                        d.flex()
                            .flex_col()
                            .gap_1p5()
                            .py_2()
                            .rounded_lg()
                            .child(
                                div()
                                    .font_weight(FontWeight::NORMAL)
                                    .text_color(rgb(MUTED))
                                    .child("새 턴이 시작되지 않아요. 예산을 늘리거나 사용량을 초기화해 계속하세요."),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1p5()
                                    .child(
                                        ghost("canvas-budget-open")
                                            .flex_none()
                                            .text_xs()
                                            .border_1()
                                            .border_color(rgb(BORDER_STRONG))
                                            .text_color(rgb(TEXT))
                                            .child("예산 늘리기")
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.open_budget_settings(cx);
                                            })),
                                    )
                                    .child(
                                        ghost("canvas-budget-reset")
                                            .flex_none()
                                            .text_xs()
                                            .border_1()
                                            .border_color(rgb(BORDER_STRONG))
                                            .when(!can_reset_usage, |d| {
                                                d.cursor(CursorStyle::Arrow)
                                                    .opacity(0.5)
                                                    .text_color(rgb(FAINT))
                                                    .hover(|s| s.bg(gpui::transparent_black()).text_color(rgb(FAINT)))
                                            })
                                            .child("사용량 초기화")
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                if this.can_reset_usage() {
                                                    this.request_reset_usage(cx);
                                                }
                                            })),
                                    ),
                            )
                    })
            })
        };

        let empty_hint =
            (self.graph.nodes.is_empty() && self.view == super::machines_ui::ViewState::Ready).then(|| {
                div().absolute().size_full().flex().items_center().justify_center().p_6().child(
                    self.render_template_cards(
                        super::picker_cards::PickerOpts {
                            mode: super::picker_cards::PickerMode::EmptyCanvas,
                            only_installed: false,
                            show_runtimes: true,
                            id_prefix: "empty-canvas",
                        },
                        cx,
                    ),
                )
            });

        let show_hint = !self.graph.nodes.is_empty() && self.graph.edges.is_empty() && self.graph.nodes.len() < 4;

        div()
            .id("canvas")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(rgb(BG))
            .track_focus(&self.focus)
            .key_context("GraphCanvas")
            .on_action(cx.listener(Self::delete_selected))
            .on_action(cx.listener(Self::duplicate_selected))
            .on_action(cx.listener(Self::select_all_nodes))
            .on_action(cx.listener(Self::copy_selected))
            .on_action(cx.listener(Self::paste_clip))
            .on_action(cx.listener(|this, _: &NudgeLeft, _, cx| this.nudge(-1., 0., cx)))
            .on_action(cx.listener(|this, _: &NudgeRight, _, cx| this.nudge(1., 0., cx)))
            .on_action(cx.listener(|this, _: &NudgeUp, _, cx| this.nudge(0., -1., cx)))
            .on_action(cx.listener(|this, _: &NudgeDown, _, cx| this.nudge(0., 1., cx)))
            .on_action(cx.listener(Self::clear_selection))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::canvas_mouse_down))
            .on_mouse_move(cx.listener(Self::canvas_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::canvas_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::canvas_mouse_up))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::canvas_pan_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::canvas_pan_down))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::canvas_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::canvas_mouse_up))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::canvas_mouse_up))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::canvas_mouse_up))
            .on_scroll(cx.listener(Self::canvas_wheel))
            .child(painter)
            // Behind the cards, so a pinch on a card zooms too.
            .child(pinch_target(TargetKind::Canvas, cx.entity().downgrade(), self.pinch_targets.clone()))
            .children(empty_hint)
            .children(groups)
            .children(edge_buttons)
            .children(nodes)
            .children(marquee)
            .children(notice)
            .children(banner)
            .children(budget_badge)
            .children(delete_confirm)
            .children(self.render_node_picker(cx))
            .child(
                // One bottom row: the hint gives up width (clipped) before it can collide with
                // the floating layout bar.
                div()
                    .absolute()
                    .bottom_3()
                    .left_3()
                    .right_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        // How to connect and pan, only while the graph is still small and unwired;
                        // after that the "?" button keeps the shortcuts one click away.
                        div().flex_1().min_w_0().flex().when(show_hint, |d| {
                            d.child(
                                div()
                                    .min_w_0()
                                    .one_line()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(alpha(BG, 0xcc))
                                    .text_size(px(FS_META))
                                    .text_color(rgb(FAINT))
                                    .child("더블클릭으로 추가 · 오른쪽 점 → 왼쪽 점으로 연결 · 우클릭 드래그로 이동 · ? 단축키"),
                            )
                        }),
                    )
                    .child(self.render_canvas_controls(cx)),
            )
    }

    /// Floating `[보관 숨김/표시 | 보관 삭제 |] 자동 정렬 | 화면 맞추기` bar; never shrinks,
    /// so the hint beside it yields instead.
    fn render_canvas_controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let archived_count = self.graph.nodes.iter().filter(|n| n.archived).count();
        let hide_archived = self.hide_archived;
        let sep = || div().flex_none().w(px(1.)).h(px(14.)).bg(rgb(BORDER));
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .p_1()
            .rounded_lg()
            .bg(rgb(SURFACE))
            .border_1()
            .border_color(rgb(BORDER))
            .shadow_md()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(archived_count > 0, |d| {
                d.child(
                    ghost("canvas-toggle-archived")
                        .flex_none()
                        .whitespace_nowrap()
                        .px_2()
                        .py_0p5()
                        .text_xs()
                        .when(hide_archived, |b| b.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                        .child(if hide_archived {
                            format!("보관 표시 ({archived_count})")
                        } else {
                            format!("보관 숨김 ({archived_count})")
                        })
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_hide_archived(cx))),
                )
                .child(
                    ghost("canvas-delete-archived")
                        .flex_none()
                        .whitespace_nowrap()
                        .px_2()
                        .py_0p5()
                        .text_xs()
                        .text_color(rgb(RED))
                        .child("보관 삭제")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.delete_archived_nodes(cx))),
                )
                .child(sep())
            })
            .child(
                ghost("canvas-layout")
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .text_size(px(FS_BODY_SM))
                    .child("⊞")
                    .tooltip(tip("자동 정렬"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.auto_layout(cx))),
            )
            // The zoom is shown only when it isn't 100 %; a click goes back there.
            .when((self.viewport.zoom() - 1.0).abs() >= 0.005, |d| {
                d.child(
                    ghost("canvas-zoom")
                        .flex_none()
                        .px_2()
                        .py_0p5()
                        .text_size(px(FS_META))
                        .child(format!("{:.0}%", self.viewport.zoom() * 100.))
                        .tooltip(tip("100%로 보기"))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.set_viewport(this.viewport.zoomed(1.0, this.canvas_center()), cx)
                        })),
                )
            })
            .child(
                ghost("canvas-fit")
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .text_size(px(FS_BODY_SM))
                    .child("⛶")
                    .tooltip(tip(format!("화면 맞추기 ({})", pretty_key("secondary-0"))))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.fit_view(cx))),
            )
            .child(
                ghost("canvas-help")
                    .flex_none()
                    .px_2()
                    .py_0p5()
                    .text_size(px(FS_BODY_SM))
                    .child("?")
                    .tooltip(tip("단축키 (F1)"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.show_shortcuts(&super::ShowShortcuts, window, cx)
                    })),
            )
    }

    /// An agent on the canvas: a two-row card, or a one-line row inside its group frame. Idle and
    /// empty values stay off the card; the model and full description are in its tooltip.
    fn render_node(&self, id: u64, live: &CanvasLive, cx: &mut Context<Self>) -> Option<AnyElement> {
        let n = self.graph.node(id)?;
        let (x, y, w, h) = self.card_rect(id)?;
        let card = live.cards.get(&id);
        let status = card.map_or(Status::Idle, |c| c.status);
        let queued = card.map_or(0, |c| c.queued);
        let idle_warn = card.is_some_and(|c| c.idle_warn);
        let asks = card.is_some_and(|c| c.asks);
        let live_line = card.and_then(|c| c.live_line.clone());
        let member = n.group.is_some();
        let gid = n.group;
        let selected = self.selected == Some(id) || self.multi.contains(&id);
        let border = if selected {
            rgb(ACCENT)
        } else if idle_warn {
            alpha(AMBER, 0xcc)
        } else if status == Status::Idle {
            rgb(BORDER_STRONG)
        } else {
            alpha(status_color(status), 0xbb)
        };
        // What it runs with, by its list name; `(기본값)` only in the tooltip (runtime-defaults 3.5).
        let project_model = self.graph.default_models.get(&n.runtime).map_or("", |m| m.as_str());
        let shown = super::defaults_ui::shown_default(
            super::defaults_ui::Scope::Agent,
            n.runtime,
            &n.model,
            project_model,
            self.node_cli_defaults(n),
            super::defaults_ui::Field::Model,
            &self.model_names(n.runtime),
        );
        let (model, model_tip) = super::defaults_ui::canvas_model_text(n.runtime, &shown);
        let description = n.description.trim();
        let parent = n.spawned_by.and_then(|p| self.graph.node(p));
        let mut tooltip = match &live_line {
            Some((text, _, _)) if member => format!("{text}\n{model_tip}"),
            _ if description.is_empty() => model_tip,
            _ => format!("{model_tip}\n{}", preview(description, 240)),
        };
        let leader = self.graph.is_leader(id);
        let is_unread = self.unread.is_node_unread(&self.active_graph_id, id);
        if let Some(p) = parent {
            tooltip.push_str(&format!("\n↳ {}이(가) 만듦", p.name));
        }
        // The arrow from the parent already says this; spell it out only when there is none.
        let spawned_by = parent
            .filter(|p| !self.graph.edges.contains(&Edge { from: self.graph.endpoint_of(p.id), to: id }))
            .map(|p| p.name.clone());
        // Second row: what it is doing now, else its role, else (faintly) its model.
        let (desc_text, desc_right, desc_color) = match live_line {
            Some((text, right, color)) => (text, right, color),
            None if !description.is_empty() => (preview(description, 40), None, MUTED),
            None => (model, None, FAINT),
        };
        let view = self.viewport;
        let (at, s) = (view.to_screen(x, y), |v: f32| view.scale(v));
        let overview = view.is_overview();
        if overview && status != Status::Idle {
            // The card has only the status's icon then.
            tooltip = format!("{} · {tooltip}", status_word(status, asks));
        }
        let hover_group: SharedString = format!("node-{id}").into();
        let connecting = matches!(self.drag, Drag::Connect { .. });
        let runtime_color = n.runtime.color();
        let name = n.name.clone();
        let archived = n.archived;

        let el = div()
            .id(("node", id))
            .group(hover_group.clone())
            .when(archived, |d| d.opacity(0.45))
            .absolute()
            .left(at.x)
            .top(at.y)
            .w(s(w))
            .h(s(h))
            .bg(if selected { rgb(0x302e2a) } else { rgb(SURFACE) })
            .when(selected, |d| d.border_2())
            .when(!selected, |d| d.border_1())
            .border_color(border)
            .cursor(CursorStyle::OpenHand)
            .tooltip(tip(tooltip))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus, cx);
                    if e.modifiers.shift {
                        this.toggle_selected(id, cx);
                        return;
                    }
                    this.drag_before = Some(this.begin_edit(cx));
                    if this.start_multi_move(id, e.position) {
                        return;
                    }
                    this.select(Some(id), cx);
                    // Member rows are laid out by the group: dragging one moves the group.
                    if let Some(gid) = gid {
                        this.drag = Drag::Group { id: gid, last: this.graph_point(e.position) };
                    } else if let Some(n) = this.graph.node(id) {
                        let grab = sub(this.graph_point(e.position), point(px(n.x), px(n.y)));
                        this.drag = Drag::Node { id, grab };
                    }
                }),
            )
            .when(is_unread, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(-4.))
                        .right(px(-4.))
                        .size(px(10.))
                        .rounded_full()
                        .bg(rgb(if status == Status::Error { RED } else { ACCENT }))
                        .border_2()
                        .border_color(rgb(BG)),
                )
            });
        let name_el = div()
            .min_w_0()
            .one_line()
            .text_size(if overview {
                overview_text(h * view.zoom(), FS_BODY)
            } else {
                s(if member { FS_BODY_SM } else { FS_BODY })
            })
            .when(overview, |d| d.line_height(relative(1.3)))
            .font_weight(if member { FontWeight::SEMIBOLD } else { FontWeight::BOLD })
            .text_color(rgb(TEXT))
            .child(name);
        let star = leader.then(|| div().flex_none().text_size(s(FS_META)).text_color(rgb(PURPLE)).child("★"));
        let queued_el = (queued > 0).then(|| {
            div()
                .flex_none()
                .text_size(s(FS_META))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(BLUE))
                .child(format!("대기 {queued}"))
        });
        // Idle is the normal state: only other states get a pill.
        let pill = (status != Status::Idle).then(|| status_pill_at(status, asks, view.zoom()));

        let (has_in, has_out) = self.connected_sides(id);
        let port = |pid: &'static str, px_x: f32, connected: bool| {
            port_dot((pid, id), s(px_x), s(NODE_H / 2.), port_size(view.zoom())).when(!connecting, |d| {
                // Lines only start from "out": a ring on "in" would just cover the arrowhead there.
                let d = d.opacity(idle_port_opacity(connected));
                if pid.ends_with("in") && connected { d } else { d.group_hover(hover_group.clone(), |s| s.opacity(1.)) }
            })
        };
        let ports = (!member).then(|| {
            let input =
                port("in", 0., has_in).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseUpEvent, _, cx| this.finish_connect(id, cx)),
                );
            let output = port("out", NODE_W, has_out).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.mouse = e.position;
                    this.drag = Drag::Connect { from: id };
                    cx.notify();
                }),
            );
            [input, output]
        });

        if overview {
            // Too small for two rows: the name, and the status unless it is idle.
            let icon = if idle_warn {
                Some(("⚠", AMBER))
            } else if asks && status == Status::Waiting {
                Some(("?", AMBER))
            } else {
                (status != Status::Idle).then(|| (status_icon(status), status_color(status)))
            };
            return Some(
                el.px(s(10.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded(s(if member { 8. } else { 12. }))
                    .child(name_el)
                    .child(div().flex_1())
                    .when_some(icon, |d, (icon, color)| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(overview_text(h * view.zoom(), FS_BODY))
                                .line_height(relative(1.3))
                                .text_color(rgb(color))
                                .child(icon),
                        )
                    })
                    .children(ports.into_iter().flatten())
                    .into_any_element(),
            );
        }

        if member {
            // One line: dot · name · ★ … queue · status. What it is doing is in the tooltip.
            return Some(
                el.px(s(10.))
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .rounded(s(8.))
                    .child(dot(runtime_color, 7. * view.zoom()))
                    .child(name_el)
                    .children(star)
                    .child(div().flex_1())
                    .children(queued_el)
                    // The amber border in words: what exactly is in the tooltip.
                    .when(idle_warn, |d| {
                        d.child(div().flex_none().text_size(s(FS_META)).text_color(rgb(AMBER)).child("⚠"))
                    })
                    .children(pill)
                    .into_any_element(),
            );
        }

        Some(
            el.px(s(12.))
                .py(s(8.))
                .flex()
                .flex_col()
                .justify_between()
                .rounded(s(12.))
                .shadow_md()
                // Name row: dot · name · ★ … status (not when idle)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .child(dot(runtime_color, 8. * view.zoom()))
                        .child(name_el)
                        .children(star)
                        .child(div().flex_1())
                        .children(pill),
                )
                // Live telemetry / role / model, with the parent and queue on the right
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(6.))
                        .text_size(s(FS_META))
                        .child(div().flex_1().min_w_0().one_line().text_color(rgb(desc_color)).child(desc_text))
                        .when_some(desc_right, |d, right| {
                            d.child(div().flex_none().whitespace_nowrap().text_color(rgb(desc_color)).child(right))
                        })
                        .when_some(spawned_by, |d, p| {
                            d.child(div().flex_none().text_color(rgb(PURPLE)).child(format!("↳ {}", preview(&p, 9))))
                        })
                        .children(queued_el),
                )
                .children(ports.into_iter().flatten())
                .into_any_element(),
        )
    }
}

// ---- edges ----

/// A quiet line; the active, hovered and selected ones stand out against it.
const EDGE: u32 = 0x6d6860;
const ARROW_LEN: f32 = 9.0;
const ARROW_HALF: f32 = 4.5;
/// Tightest bend of a line where it leaves or enters a card.
const EDGE_BEND: f32 = 44.0;

/// How visible a port is until its card is hovered or a connection is being dragged: where a line
/// already meets the card, a ring on top of it is only clutter.
fn idle_port_opacity(connected: bool) -> f32 {
    if connected { 0. } else { 0.4 }
}

/// How much thinner or thicker lines and arrowheads get with the zoom: less than the cards, so
/// they stay visible far out.
fn line_scale(zoom: f32) -> f32 {
    zoom.clamp(0.6, 1.5)
}

/// Ports stay large enough to grab far out.
fn port_size(zoom: f32) -> f32 {
    PORT * zoom.clamp(0.6, 1.5)
}

/// Text on an overview card `height` pixels high: as large as fits, up to `max`.
fn overview_text(height: f32, max: f32) -> Pixels {
    px((height * 0.7).min(max))
}

/// The curve of an edge between two ports: it stops at the base of the arrowhead, whose rounded
/// tip then just touches the target's border.
fn edge_span(out: Point<Pixels>, input: Point<Pixels>, zoom: f32) -> (Point<Pixels>, Point<Pixels>) {
    (out, point(input.x - px(ARROW_LEN * line_scale(zoom) - 1.), input.y))
}

fn controls(a: Point<Pixels>, b: Point<Pixels>, zoom: f32) -> (Point<Pixels>, Point<Pixels>) {
    // Reach further when the target is far above or below. A curve bends at its ends with radius
    // 1.5 * dx² / h; a tighter bend than `EDGE_BEND` would meet the arrowhead almost at a right angle.
    let (w, h) = (f32::from(b.x - a.x).abs(), f32::from(b.y - a.y).abs());
    let bend = (h * EDGE_BEND * zoom / 1.5).sqrt();
    let dx = (w * 0.5 + (h * 0.1).min(w * 0.25)).max(40.0 * zoom).max(bend);
    (point(a.x + px(dx), a.y), point(b.x - px(dx), b.y))
}

fn bezier_mid(a: Point<Pixels>, b: Point<Pixels>, zoom: f32) -> Point<Pixels> {
    let (c1, c2) = controls(a, b, zoom);
    point((a.x + c1.x * 3. + c2.x * 3. + b.x) / 8., (a.y + c1.y * 3. + c2.y * 3. + b.y) / 8.)
}

fn bezier_point(a: Point<Pixels>, b: Point<Pixels>, zoom: f32, t: f32) -> (f32, f32) {
    let (c1, c2) = controls(a, b, zoom);
    let u = 1.0 - t;
    let uu = u * u;
    let tt = t * t;
    let uuu = uu * u;
    let ttt = tt * t;
    let x =
        uuu * f32::from(a.x) + 3.0 * uu * t * f32::from(c1.x) + 3.0 * u * tt * f32::from(c2.x) + ttt * f32::from(b.x);
    let y =
        uuu * f32::from(a.y) + 3.0 * uu * t * f32::from(c1.y) + 3.0 * u * tt * f32::from(c2.y) + ttt * f32::from(b.y);
    (x, y)
}

fn dist_sq_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    let t = if len_sq <= f32::EPSILON { 0.0 } else { (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0) };
    let cx = ax + t * dx;
    let cy = ay + t * dy;
    (px - cx).powi(2) + (py - cy).powi(2)
}

/// Minimum distance (pixels) from `p` to the cubic bezier edge `a -> b`.
fn distance_to_bezier(p: Point<Pixels>, a: Point<Pixels>, b: Point<Pixels>, zoom: f32) -> f32 {
    const STEPS: usize = 16;
    let (px, py) = (f32::from(p.x), f32::from(p.y));
    let mut prev = bezier_point(a, b, zoom, 0.0);
    let mut best_sq = f32::MAX;
    for i in 1..=STEPS {
        let cur = bezier_point(a, b, zoom, i as f32 / STEPS as f32);
        best_sq = best_sq.min(dist_sq_to_segment(px, py, prev.0, prev.1, cur.0, cur.1));
        prev = cur;
    }
    best_sq.sqrt()
}

fn paint_bezier(window: &mut Window, a: Point<Pixels>, b: Point<Pixels>, zoom: f32, width: f32, color: Hsla) {
    let (c1, c2) = controls(a, b, zoom);
    let mut builder = PathBuilder::stroke(px(width));
    builder.move_to(a);
    builder.cubic_bezier_to(b, c1, c2);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Rounded arrowhead pointing right whose base is at `base`, where the line ends.
fn paint_arrow(window: &mut Window, base: Point<Pixels>, zoom: f32, color: Hsla) {
    let (len, half) = (ARROW_LEN * line_scale(zoom), ARROW_HALF * line_scale(zoom));
    let at = |x: f32, y: f32| point(base.x + px(x), base.y + px(y));
    // Clockwise; every corner is rounded with a curve from 1/4 before it to 1/4 after it.
    let corners = [(len, 0.), (0., half), (0., -half)];
    let toward = |a: (f32, f32), b: (f32, f32)| at(a.0 + (b.0 - a.0) * 0.25, a.1 + (b.1 - a.1) * 0.25);
    let mut builder = PathBuilder::fill();
    for i in 0..3 {
        let (prev, corner, next) = (corners[(i + 2) % 3], corners[i], corners[(i + 1) % 3]);
        let start = toward(corner, prev);
        if i == 0 {
            builder.move_to(start)
        } else {
            builder.line_to(start)
        }
        builder.curve_to(toward(corner, next), at(corner.0, corner.1));
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

// ---- live node telemetry ----

/// Returns true when a running node has been silent for at least 75% of its timeout.
fn is_idle_warning(idle_ms: u64, timeout_min: u32) -> bool {
    if crate::model::is_unlimited(timeout_min) {
        return false;
    }
    let limit_ms = u64::from(timeout_min.max(1)) * 60_000;
    idle_ms.saturating_mul(4) >= limit_ms.saturating_mul(3)
}

/// Compact silent duration for the card countdown ("45초", "12분").
fn format_idle_short(idle_ms: u64) -> String {
    let secs = idle_ms / 1000;
    if secs < 60 { format!("{secs}초") } else { format!("{}분", secs / 60) }
}

pub(super) fn latest_turn_activity(log: &[LogEntry], waiting: &HashSet<u64>) -> Option<String> {
    for e in log.iter().rev() {
        match e.kind {
            // A message that came in during the turn and waits: the turn goes on (spec 8.4).
            LogKind::UserIn if e.req_id.is_some_and(|id| waiting.contains(&id)) => {}
            LogKind::Tool | LogKind::SendOut => {
                let line = if e.kind == LogKind::Tool { super::activity::step_title(e).0 } else { e.text.clone() };
                let s = preview(&line, 24);
                if !s.is_empty() {
                    return Some(s);
                }
            }
            LogKind::Thinking => {
                let s = preview(&e.text, 24);
                if !s.is_empty() {
                    return Some(format!("생각: {s}"));
                }
            }
            LogKind::UserIn | LogKind::RequestIn | LogKind::ReplyIn => break,
            _ => {}
        }
    }
    None
}

/// Summarizes a running node card's middle row: `(left_text, elapsed_text, color, is_idle_warning)`.
/// Turns amber and highlights silent time once `idle_ms` reaches 75% of `timeout_min`.
fn running_card_telemetry(
    log: &[LogEntry],
    waiting: &HashSet<u64>,
    active_created_ms: Option<i64>,
    now_ms: i64,
    idle_ms: u64,
    timeout_min: u32,
) -> (String, Option<String>, u32, bool) {
    let warn = is_idle_warning(idle_ms, timeout_min);
    let elapsed = active_created_ms.filter(|&ms| ms > 0).map(|ms| format_duration_ms((now_ms - ms).max(0)));
    // No denominator without a timeout (docs/unlimited-limits-spec.md 3.3).
    let silent = if crate::model::is_unlimited(timeout_min) {
        format!("출력 없음 {}", format_idle_short(idle_ms))
    } else {
        format!("출력 없음 {} / {}분", format_idle_short(idle_ms), timeout_min.max(1))
    };
    if warn {
        return (format!("⚠ {silent}"), elapsed, AMBER, true);
    }
    if idle_ms >= 60_000 {
        return (format!("⚙ {silent}"), elapsed, ACCENT, false);
    }
    let summary = latest_turn_activity(log, waiting).unwrap_or_else(|| "작업 중".to_string());
    (format!("⚙ {summary}"), elapsed, ACCENT, false)
}

/// One-line summary of the last `LogKind::Error` entry for a node in `Status::Error`.
pub(super) fn error_telemetry_text(log: &[LogEntry]) -> String {
    for e in log.iter().rev() {
        if e.kind == LogKind::Error {
            let s = preview(&e.text, 30);
            if !s.is_empty() {
                return format!("⚠ {s}");
            }
        }
    }
    "⚠ 오류가 발생했어요".to_string()
}

/// A waiting agent's line from what its open requests wait for (`pending`, summed) and the
/// questions it asked the user that it waits for: a question asked for a request is one of that
/// request's `pending`, a separate question is part of none.
pub(super) fn waiting_line<'a>(pending: usize, asked: impl IntoIterator<Item = &'a Request>) -> String {
    let (mut questions, mut held) = (0, 0);
    for q in asked {
        questions += 1;
        held += usize::from(q.parent.is_some());
    }
    waiting_telemetry_text(pending.saturating_sub(held), questions)
}

/// What a waiting agent waits for: its children's replies, the user's answers (ask-user spec 2.1).
pub(super) fn waiting_telemetry_text(pending_children: usize, questions: usize) -> String {
    match (questions, pending_children) {
        (0, children) => format!("⏳ 자식 응답 {children}건 대기"),
        (q, 0) => format!("⏳ 사용자의 답 {q}건 대기"),
        (q, children) => format!("⏳ 사용자의 답 {q}건 · 자식 응답 {children}건 대기"),
    }
}

/// The delete toast's text: what left the graph between `before` and `after`.
fn delete_label(before: &Graph, after: &Graph) -> String {
    let nodes: Vec<&str> =
        before.nodes.iter().filter(|n| after.node(n.id).is_none()).map(|n| n.name.as_str()).collect();
    let groups = before.groups.iter().filter(|g| after.group(g.id).is_none()).count();
    match (nodes.as_slice(), groups) {
        ([one], 0) => format!("'{one}'을(를) 삭제했어요"),
        (_, 0) => format!("에이전트 {}개를 삭제했어요", nodes.len()),
        _ => format!("그룹 {groups}개와 에이전트 {}개를 삭제했어요", nodes.len()),
    }
}

/// Builds the confirmation message for deleting selected nodes/groups on the canvas,
/// listing any running agents that will be stopped.
fn canvas_delete_confirm_text(graph: &Graph, running_ids: &HashSet<u64>, ids: &[u64]) -> String {
    let mut affected_nodes = Vec::new();
    let mut seen = HashSet::new();
    for &id in ids {
        if let Some(g) = graph.group(id) {
            for &m in &g.members {
                if graph.node(m).is_some() && seen.insert(m) {
                    affected_nodes.push(m);
                }
            }
        } else if graph.node(id).is_some() && seen.insert(id) {
            affected_nodes.push(id);
        }
    }
    let running_names: Vec<String> = affected_nodes
        .iter()
        .filter(|id| running_ids.contains(id))
        .filter_map(|id| graph.node(*id).map(|n| n.name.clone()))
        .collect();

    let target = if ids.len() == 1 {
        if let Some(g) = graph.group(ids[0]) {
            format!("'{}' 그룹(멤버 {}명)을 정말 삭제할까요?", g.name, g.members.len())
        } else if let Some(n) = graph.node(ids[0]) {
            format!("'{}' 에이전트를 정말 삭제할까요?", n.name)
        } else {
            "선택한 항목을 정말 삭제할까요?".to_string()
        }
    } else {
        let group_count = ids.iter().filter(|id| graph.group(**id).is_some()).count();
        if group_count > 0 {
            format!("선택한 항목 {}개(에이전트 {}명)를 정말 삭제할까요?", ids.len(), affected_nodes.len())
        } else {
            format!("에이전트 {}명을 정말 삭제할까요?", affected_nodes.len())
        }
    };

    if !running_names.is_empty() {
        format!("{target} 실행 중인 에이전트({})가 중지되고 세션·로그가 삭제돼요.", running_names.join(", "))
    } else {
        format!("{target} 세션과 로그가 함께 삭제돼요.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drop_near_a_card_does_not_count_as_empty_canvas() {
        let cards = [(0., 0., 200., 60.)];
        assert!(!clear_of(&cards, (100., 30.), DROP_MARGIN), "on the card");
        assert!(!clear_of(&cards, (205., 30.), DROP_MARGIN), "still on its own port");
        assert!(clear_of(&cards, (240., 30.), DROP_MARGIN));
        assert!(clear_of(&[], (0., 0.), DROP_MARGIN));
    }

    fn entry(kind: LogKind, text: &str) -> LogEntry {
        LogEntry { time: "12:00:00".into(), ms: 0, kind, text: text.into(), seq: 0, ..Default::default() }
    }

    #[test]
    fn running_telemetry_uses_latest_turn_activity_and_duration() {
        let log = vec![entry(LogKind::Tool, "old_tool(prev.rs)"), entry(LogKind::UserIn, "new turn")];
        // Does not leak stale tool from the previous turn.
        assert_eq!(
            running_card_telemetry(&log, &HashSet::new(), Some(10_000), 22_000, 5_000, 30),
            ("⚙ 작업 중".into(), Some(format_duration_ms(12_000)), ACCENT, false)
        );
        // A message that came in during the turn and waits doesn't hide what the turn does
        // (pending-messages spec 8.4, U12).
        let mut waits = entry(LogKind::UserIn, "next, please");
        waits.req_id = Some(7);
        let during = vec![entry(LogKind::UserIn, "this turn"), entry(LogKind::Tool, "read_file(canvas.rs)"), waits];
        assert_eq!(latest_turn_activity(&during, &HashSet::from([7])).as_deref(), Some("read_file(canvas.rs)"));
        assert_eq!(latest_turn_activity(&during, &HashSet::new()), None);

        let log2 = vec![
            entry(LogKind::UserIn, "new turn"),
            entry(LogKind::Thinking, "analyzing"),
            entry(LogKind::Tool, "read_file(canvas.rs)"),
        ];
        assert_eq!(
            running_card_telemetry(&log2, &HashSet::new(), Some(10_000), 34_000, 10_000, 30),
            ("⚙ read_file(canvas.rs)".into(), Some(format_duration_ms(24_000)), ACCENT, false)
        );

        let log3 = vec![entry(LogKind::RequestIn, "req"), entry(LogKind::Thinking, "계획 세우는 중")];
        assert_eq!(
            running_card_telemetry(&log3, &HashSet::new(), Some(1_000), 66_000, 15_000, 30),
            ("⚙ 생각: 계획 세우는 중".into(), Some(format_duration_ms(65_000)), ACCENT, false)
        );
    }

    #[test]
    fn running_telemetry_shows_silent_countdown_and_turns_amber_at_75_percent() {
        // 12 min / 30 min (40%) -> silent countdown, still accent.
        let (left, right, color, warn) =
            running_card_telemetry(&[], &HashSet::new(), Some(0), 720_000, 12 * 60_000, 30);
        assert_eq!(left, "⚙ 출력 없음 12분 / 30분");
        assert_eq!(right, None);
        assert_eq!(color, ACCENT);
        assert!(!warn);

        // 22.5 min / 30 min (exact 75%) -> amber warning.
        assert!(!is_idle_warning(22 * 60_000 + 29_999, 30));
        assert!(is_idle_warning(22 * 60_000 + 30_000, 30));

        let (left, right, color, warn) =
            running_card_telemetry(&[], &HashSet::new(), Some(1_000), 1_000 + 23 * 60_000, 23 * 60_000, 30);
        assert_eq!(left, "⚠ 출력 없음 23분 / 30분");
        assert_eq!(right, Some(format_duration_ms(23 * 60_000)));
        assert_eq!(color, AMBER);
        assert!(warn);

        // 1-minute timeout (and timeout_min=0 clamped to 1) warns at 45 seconds.
        assert!(!is_idle_warning(44_999, 1));
        assert!(is_idle_warning(45_000, 1));
        assert!(is_idle_warning(45_000, 0));
        let (left, _, color, warn) = running_card_telemetry(&[], &HashSet::new(), Some(1_000), 46_000, 45_000, 1);
        assert_eq!(left, "⚠ 출력 없음 45초 / 1분");
        assert_eq!(color, AMBER);
        assert!(warn);

        // Without a timeout: the silent time alone, never amber.
        let unlimited = crate::model::UNLIMITED;
        assert!(!is_idle_warning(10_000 * 60_000, unlimited));
        let (left, _, color, warn) =
            running_card_telemetry(&[], &HashSet::new(), Some(1_000), 1_000 + 90 * 60_000, 90 * 60_000, unlimited);
        assert_eq!(left, "⚙ 출력 없음 90분");
        assert_eq!(color, ACCENT);
        assert!(!warn);
        assert!(!left.contains(&unlimited.to_string()));
    }

    #[test]
    fn error_telemetry_shows_last_error_line_or_fallback() {
        let log = vec![
            entry(LogKind::Error, "이전 오류"),
            entry(LogKind::System, "참고 메시지"),
            entry(LogKind::Error, "  실행 실패:\n  codex not found  "),
        ];
        assert_eq!(error_telemetry_text(&log), "⚠ 실행 실패: codex not found");
        assert_eq!(error_telemetry_text(&[]), "⚠ 오류가 발생했어요");
    }

    #[test]
    fn waiting_telemetry_formats_pending_count() {
        assert_eq!(waiting_telemetry_text(3, 0), "⏳ 자식 응답 3건 대기");
        assert_eq!(waiting_telemetry_text(0, 1), "⏳ 사용자의 답 1건 대기");
        assert_eq!(waiting_telemetry_text(2, 1), "⏳ 사용자의 답 1건 · 자식 응답 2건 대기");
    }

    /// A separate question to the user is in no request's `pending`: the children's count keeps
    /// what the request waits for besides its own questions (ask-user spec 2.1).
    #[test]
    fn a_separate_question_does_not_take_a_childs_reply_off_the_waiting_line() {
        let q = |parent| Request { parent, ..Default::default() };
        // The request waits for a child and a question of its own (pending 2); a separate question
        // from an older turn is open too.
        let (for_request, separate) = (q(Some(5)), q(None));
        assert_eq!(waiting_line(2, [&for_request, &separate]), "⏳ 사용자의 답 2건 · 자식 응답 1건 대기");
        assert_eq!(waiting_line(0, [&separate]), "⏳ 사용자의 답 1건 대기");
        assert_eq!(waiting_line(1, [&for_request]), "⏳ 사용자의 답 1건 대기");
        assert_eq!(waiting_line(3, []), "⏳ 자식 응답 3건 대기");
    }

    #[test]
    fn canvas_delete_confirm_lists_running_agents_for_nodes_groups_and_multi() {
        let mut g = Graph::default();
        let a = g.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        g.node_mut(a).unwrap().name = "researcher".into();
        let gid = g.add_group(GroupKind::Array, 2, crate::model::Runtime::CodexCli, 0., 100.);
        g.group_mut(gid).unwrap().name = "review-team".into();
        let members = g.group(gid).unwrap().members.clone();
        g.node_mut(members[0]).unwrap().name = "leader".into();
        g.node_mut(members[1]).unwrap().name = "worker".into();

        // Idle single node: mentions session and log loss, no running list.
        let empty = HashSet::new();
        let msg = canvas_delete_confirm_text(&g, &empty, &[a]);
        assert!(msg.contains("'researcher' 에이전트를 정말 삭제할까요?"));
        assert!(msg.contains("세션과 로그"));

        // Running single node: names the running agent.
        let running = HashSet::from([a]);
        let msg = canvas_delete_confirm_text(&g, &running, &[a]);
        assert!(msg.contains("실행 중인 에이전트(researcher)"));

        // Group with one running member: names that member.
        let running_grp = HashSet::from([members[1]]);
        let msg = canvas_delete_confirm_text(&g, &running_grp, &[gid]);
        assert!(msg.contains("'review-team' 그룹(멤버 2명)"));
        assert!(msg.contains("실행 중인 에이전트(worker)"));

        // Multi-selection spanning node + group: lists every running agent across both.
        let running_both = HashSet::from([a, members[0]]);
        let msg = canvas_delete_confirm_text(&g, &running_both, &[a, gid]);
        assert!(msg.contains("선택한 항목 2개(에이전트 3명)"));
        assert!(msg.contains("researcher, leader"));
    }

    #[test]
    fn a_steep_line_still_enters_its_arrowhead_flat() {
        for (zoom, w, h) in [(1.0, 20., 300.), (1.0, 60., 900.), (0.5, 30., 400.), (2.0, 80., -700.)] {
            let (a, b) = (point(px(0.), px(0.)), point(px(w), px(h)));
            // One arrowhead's length before the end, the line is still close to the arrow's axis.
            let len = ARROW_LEN * line_scale(zoom);
            let t = (0..1000).map(|i| 1. - i as f32 / 1000.).find(|t| bezier_point(a, b, zoom, *t).0 <= w - len);
            let off = (bezier_point(a, b, zoom, t.unwrap()).1 - h).abs();
            assert!(off <= ARROW_HALF * line_scale(zoom), "zoom {zoom}, {w}x{h}: {off}");
        }
    }

    #[test]
    fn bezier_hit_testing_matches_curve_and_rejects_far_points() {
        let a = point(px(100.), px(100.));
        let b = point(px(340.), px(220.));
        for zoom in [0.25, 1.0, 2.0] {
            let mid = bezier_mid(a, b, zoom);
            assert!(distance_to_bezier(mid, a, b, zoom) < 1.0);
            assert!(distance_to_bezier(a, a, b, zoom) < 0.01);
            assert!(distance_to_bezier(b, a, b, zoom) < 0.01);
        }
        let mid = bezier_mid(a, b, 1.0);
        // Point slightly offset from midpoint still hits within EDGE_HIT_RADIUS.
        assert!(distance_to_bezier(point(mid.x, mid.y + px(8.)), a, b, 1.0) <= EDGE_HIT_RADIUS);
        // Point far off the curve does not hit.
        assert!(distance_to_bezier(point(px(100.), px(300.)), a, b, 1.0) > EDGE_HIT_RADIUS);
    }
}
