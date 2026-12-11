//! Graph canvas: dot grid, bezier edges, group frames, agent node cards, marquee selection,
//! panning, node dragging, and DAG auto-layout.

use std::collections::HashSet;

use gpui::{
    AnyElement, ClickEvent, Context, CursorStyle, FontWeight, Hsla, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, PathBuilder, Pixels, Point, ScrollWheelEvent, Window, canvas,
    div, point, prelude::*, px, rgb,
};

use crate::model::{GroupKind, NODE_H, NODE_W};
use crate::runtime::{LogEntry, LogKind, Party, Status, format_duration_ms};

use super::components::{dot, ghost, port_dot, status_pill};
use super::theme::{
    ACCENT, BG, BLUE, BORDER, BORDER_STRONG, FAINT, GROUP_HEAD, GROUP_PAD, MUTED, PURPLE, RAISED,
    RED, SURFACE, TEXT, add, alpha, preview, status_color, sub,
};
use super::{Drag, FitView, GraphEditor};

impl GraphEditor {
    // ---- geometry & layout ----

    pub(super) fn graph_point(&self, window_pos: Point<Pixels>) -> Point<Pixels> {
        sub(sub(window_pos, self.canvas_origin.get()), self.pan)
    }

    fn is_endpoint_hidden(&self, id: u64) -> bool {
        if !self.hide_archived {
            return false;
        }
        if let Some(g) = self.graph.group(id) {
            return g
                .members
                .iter()
                .filter_map(|m| self.graph.node(*m))
                .all(|n| n.archived);
        }
        self.graph.node(id).is_some_and(|n| n.archived)
    }

    /// An edge endpoint's box in graph coordinates: an agent card or a group frame.
    /// Returns `None` for nodes/groups hidden by `hide_archived`.
    pub(super) fn endpoint_rect(&self, id: u64) -> Option<(f32, f32, f32, f32)> {
        if let Some(g) = self.graph.group(id) {
            let ms: Vec<_> = g
                .members
                .iter()
                .filter_map(|m| self.graph.node(*m))
                .filter(|n| !(self.hide_archived && n.archived))
                .collect();
            if ms.is_empty() {
                return None;
            }
            let x0 = ms.iter().map(|n| n.x).fold(f32::MAX, f32::min);
            let y0 = ms.iter().map(|n| n.y).fold(f32::MAX, f32::min);
            let x1 = ms.iter().map(|n| n.x + NODE_W).fold(f32::MIN, f32::max);
            let y1 = ms.iter().map(|n| n.y + NODE_H).fold(f32::MIN, f32::max);
            return Some((
                x0 - GROUP_PAD,
                y0 - GROUP_HEAD,
                x1 - x0 + GROUP_PAD * 2.,
                y1 - y0 + GROUP_HEAD + GROUP_PAD,
            ));
        }
        self.graph
            .node(id)
            .filter(|n| !(self.hide_archived && n.archived))
            .map(|n| (n.x, n.y, NODE_W, NODE_H))
    }

    fn in_port(&self, id: u64) -> Option<Point<Pixels>> {
        let (x, y, _, h) = self.endpoint_rect(id)?;
        Some(add(point(px(x), px(y + h / 2.)), self.pan))
    }

    fn out_port(&self, id: u64) -> Option<Point<Pixels>> {
        let (x, y, w, h) = self.endpoint_rect(id)?;
        Some(add(point(px(x + w), px(y + h / 2.)), self.pan))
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
        let (x0, y0) = (f32::from(-self.pan.x) + 40.0, f32::from(-self.pan.y) + 40.0);
        for c in 0..8 {
            for r in 0..16 {
                let (x, y) = (x0 + c as f32 * (NODE_W + 60.0), y0 + r as f32 * 40.0);
                let clear = taken.iter().all(|(tx, ty, tw, th)| {
                    x + w + MARGIN <= *tx
                        || *tx + tw + MARGIN <= x
                        || y + h + MARGIN <= *ty
                        || *ty + th + MARGIN <= y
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
            self.pan = point(px(60.), px(60.));
            cx.notify();
            return;
        }
        let min_x = rects.iter().map(|r| r.0).fold(f32::MAX, f32::min);
        let min_y = rects.iter().map(|r| r.1).fold(f32::MAX, f32::min);
        let max_x = rects.iter().map(|r| r.0 + r.2).fold(f32::MIN, f32::max);
        let max_y = rects.iter().map(|r| r.1 + r.3).fold(f32::MIN, f32::max);
        let view = self.canvas_size.get();
        let vw = f32::from(view.width).max(320.0);
        let vh = f32::from(view.height).max(240.0);
        let gw = max_x - min_x;
        let gh = max_y - min_y;
        let px_x = if gw + 80.0 <= vw { (vw - gw) / 2.0 - min_x } else { 40.0 - min_x };
        let px_y = if gh + 80.0 <= vh { (vh - gh) / 2.0 - min_y } else { 40.0 - min_y };
        self.pan = point(px(px_x.round()), px(px_y.round()));
        cx.notify();
    }

    pub(super) fn fit_view_action(&mut self, _: &FitView, _: &mut Window, cx: &mut Context<Self>) {
        self.fit_view(cx);
    }

    pub(super) fn auto_layout(&mut self, cx: &mut Context<Self>) {
        self.pull_runtime_graph(cx);
        self.graph.auto_layout();
        self.sync();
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
            let hidden: Vec<u64> = self
                .multi
                .iter()
                .copied()
                .filter(|id| self.is_endpoint_hidden(*id))
                .collect();
            for id in hidden {
                self.multi.remove(&id);
            }
        }
        cx.notify();
    }

    pub(super) fn delete_archived_nodes(&mut self, cx: &mut Context<Self>) {
        let archived_ids: Vec<u64> = self
            .graph
            .nodes
            .iter()
            .filter(|n| n.archived)
            .map(|n| n.id)
            .collect();
        let count = archived_ids.len();
        if count == 0 {
            return;
        }
        if self.selected.is_some_and(|id| archived_ids.contains(&id)) {
            self.select(None, cx);
        }
        for id in &archived_ids {
            self.multi.remove(id);
        }
        for id in archived_ids {
            self.graph.remove_node(id);
        }
        if self
            .selected
            .is_some_and(|id| self.graph.node(id).is_none() && self.graph.group(id).is_none())
        {
            self.select(None, cx);
        }
        self.sync();
        self.notice(format!("보관된 에이전트 {count}개를 삭제했어요"));
        cx.notify();
    }

    // ---- canvas input ----

    /// Left drag on empty canvas: rubber-band selection.
    fn canvas_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        self.select(None, cx);
        self.multi.clear();
        self.mouse = e.position;
        self.drag = Drag::Marquee { start: e.position };
        cx.notify();
    }

    /// Right or middle drag anywhere on the canvas: pan.
    fn canvas_pan_down(&mut self, e: &MouseDownEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag = Drag::Pan { start: e.position, pan0: self.pan };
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
        let (p, q) = (self.graph_point(a), self.graph_point(b));
        let (x0, x1) = (f32::from(p.x).min(f32::from(q.x)), f32::from(p.x).max(f32::from(q.x)));
        let (y0, y1) = (f32::from(p.y).min(f32::from(q.y)), f32::from(p.y).max(f32::from(q.y)));
        (x0, y0, x1 - x0, y1 - y0)
    }

    fn canvas_mouse_move(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.mouse = e.position;
        match self.drag {
            Drag::None | Drag::ResizeSidebar { .. } | Drag::ResizeTerminal { .. } => return,
            Drag::Pan { start, pan0 } => self.pan = add(pan0, sub(e.position, start)),
            Drag::Node { id, grab } => {
                let p = sub(self.graph_point(e.position), grab);
                if let Some(n) = self.graph.node_mut(id) {
                    n.x = f32::from(p.x).round();
                    n.y = f32::from(p.y).round();
                }
            }
            Drag::Group { id, last } => {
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
                let p = self.graph_point(e.position);
                let (dx, dy) = (f32::from(p.x - last.x), f32::from(p.y - last.y));
                let mut ids: Vec<u64> = Vec::new();
                for id in &self.multi {
                    match self.graph.group(*id) {
                        Some(g) => ids.extend(g.members.iter().copied()),
                        None => ids.push(*id),
                    }
                }
                for m in ids {
                    if let Some(n) = self.graph.node_mut(m) {
                        n.x += dx;
                        n.y += dy;
                    }
                }
                self.drag = Drag::Multi { last: p };
            }
            Drag::Marquee { .. } | Drag::Connect { .. } => {}
        }
        cx.notify();
    }

    fn canvas_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.drag, Drag::ResizeSidebar { .. } | Drag::ResizeTerminal { .. }) {
            return;
        }
        if let Drag::Marquee { start } = self.drag {
            let (x, y, w, h) = self.marquee_rect(start, self.mouse);
            if w > 4. || h > 4. {
                let ids: Vec<u64> = self
                    .graph
                    .nodes
                    .iter()
                    .filter(|n| n.group.is_none())
                    .map(|n| n.id)
                    .chain(self.graph.groups.iter().map(|g| g.id))
                    .collect();
                self.multi = ids
                    .into_iter()
                    .filter(|id| {
                        self.endpoint_rect(*id).is_some_and(|(rx, ry, rw, rh)| {
                            rx < x + w && x < rx + rw && ry < y + h && y < ry + rh
                        })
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
            self.sync();
        }
        if !matches!(self.drag, Drag::None) {
            self.drag = Drag::None;
            cx.notify();
        }
    }

    fn finish_connect(&mut self, to: u64, cx: &mut Context<Self>) {
        if let Drag::Connect { from } = self.drag {
            match self.graph.add_edge(from, to) {
                Ok(()) => self.sync(),
                Err(e) => self.notice(e),
            }
        }
        self.drag = Drag::None;
        cx.notify();
    }

    // ---- rendering ----

    fn render_group(&self, gid: u64, cx: &mut Context<Self>) -> Option<AnyElement> {
        let g = self.graph.group(gid)?.clone();
        let (x, y, w, h) = self.endpoint_rect(gid)?;
        let (running, used) = {
            let s = self.runtime.lock();
            let running = g
                .members
                .iter()
                .any(|m| s.nodes.get(m).is_some_and(|n| n.status == Status::Running));
            (running, s.group_turns.get(&gid).copied().unwrap_or(0))
        };
        let selected = self.selected == Some(gid) || self.multi.contains(&gid);
        let border = if selected {
            rgb(ACCENT)
        } else if running {
            alpha(ACCENT, 0xaa)
        } else {
            alpha(PURPLE, 0x66)
        };
        let kind = match g.kind {
            GroupKind::Array => format!("array · {}", g.members.len()),
            GroupKind::Vector => format!("vector · {}/{}", g.members.len(), g.max_members),
        };
        Some(
            div()
                .id(("group", gid))
                .absolute()
                .left(px(x) + self.pan.x)
                .top(px(y) + self.pan.y)
                .w(px(w))
                .h(px(h))
                .rounded(px(18.))
                .bg(alpha(PURPLE, 0x10))
                .when(selected, |d| d.border_2())
                .when(!selected, |d| d.border_1())
                .border_color(border)
                .cursor(CursorStyle::OpenHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.focus(&this.focus);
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
                        .h(px(GROUP_HEAD))
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(TEXT))
                                .child(g.name.clone()),
                        )
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_md()
                                .bg(alpha(PURPLE, 0x28))
                                .text_size(px(11.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(PURPLE))
                                .child(kind),
                        )
                        .child(div().flex_1())
                        .when(used > 0, |d| {
                            d.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgb(MUTED))
                                    .child(format!("턴 {used}/{}", g.max_turns)),
                            )
                        }),
                )
                .child(
                    port_dot(("gin", gid), 0., h / 2.)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseUpEvent, _, cx| this.finish_connect(gid, cx)),
                        ),
                )
                .child(port_dot(("gout", gid), w, h / 2.).on_mouse_down(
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

    pub(super) fn render_canvas(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        // Edges with an open request on them are highlighted.
        let active_edges: HashSet<(u64, u64)> = {
            let s = self.runtime.lock();
            s.requests
                .values()
                .filter(|r| r.open)
                .filter_map(|r| match r.from {
                    Party::Node(f) => Some((self.graph.endpoint_of(f), self.graph.endpoint_of(r.to))),
                    Party::User => None,
                })
                .collect()
        };
        let mut edges: Vec<(Point<Pixels>, Point<Pixels>, Hsla)> = Vec::new();
        let mut edge_buttons = Vec::new();
        for (i, e) in self.graph.edges.iter().enumerate() {
            let (Some(a), Some(b)) = (self.out_port(e.from), self.in_port(e.to)) else { continue };
            let color = if active_edges.contains(&(e.from, e.to)) {
                rgb(ACCENT)
            } else {
                rgb(0x6d6860)
            };
            edges.push((a, b, color.into()));
            let mid = bezier_mid(a, b);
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
                    .border_color(rgb(BORDER_STRONG))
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
                            this.graph.edges.retain(|x| *x != edge);
                            this.sync();
                            cx.notify();
                        }),
                    ),
            );
        }
        let pending = match self.drag {
            Drag::Connect { from } => {
                self.out_port(from).map(|a| (a, sub(self.mouse, self.canvas_origin.get())))
            }
            _ => None,
        };

        let origin_cell = self.canvas_origin.clone();
        let size_cell = self.canvas_size.clone();
        let pan = self.pan;
        let painter = canvas(
            move |bounds, _, _| {
                origin_cell.set(bounds.origin);
                size_cell.set(bounds.size);
            },
            move |bounds, _, window, _| {
                let step = 22.0;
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
                for (a, b, color) in edges {
                    let (a, b) = (add(bounds.origin, a), add(bounds.origin, b));
                    paint_bezier(window, a, b, color);
                    paint_arrow(window, b, color);
                }
                if let Some((a, b)) = pending {
                    paint_bezier(window, add(bounds.origin, a), add(bounds.origin, b), rgb(ACCENT).into());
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
            self.selected
                .filter(|id| self.graph.node(*id).is_some_and(|n| !(self.hide_archived && n.archived))),
        );
        let nodes: Vec<_> = order.into_iter().map(|id| self.render_node(id, cx)).collect();
        let gids: Vec<u64> = self.graph.groups.iter().map(|g| g.id).collect();
        let groups: Vec<AnyElement> = gids.into_iter().filter_map(|g| self.render_group(g, cx)).collect();

        // The outer row is bounded on both sides so long messages wrap inside the card instead
        // of pushing the close button off the canvas.
        let notice = self.notice.clone().map(|n| {
            div().absolute().top_3().left_3().right_3().flex().child(
                div()
                    .max_w(px(560.))
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap_3()
                    .px_3p5()
                    .py_2()
                    .rounded_lg()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER_STRONG))
                    .shadow_md()
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .child(div().flex_1().min_w_0().overflow_hidden().child(n))
                    .child(
                        div()
                            .id("notice-x")
                            .flex_none()
                            .cursor_pointer()
                            .text_color(rgb(MUTED))
                            .hover(|s| s.text_color(rgb(TEXT)))
                            .child("×")
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.notice = None;
                                cx.notify();
                            })),
                    ),
            )
        });

        // Backend state the user must see: restored work waiting for a decision, or a lost link.
        let (paused, queued_after_restart) = {
            let s = self.runtime.lock();
            (s.paused, s.nodes.values().map(|n| n.queued()).sum::<usize>() + s.requests.values().filter(|r| r.open).count())
        };
        let link_error = self.runtime.binding().filter(|b| !b.is_connected()).map(|b| {
            b.last_error().unwrap_or_else(|| "백엔드에 연결 중…".to_string())
        });
        let banner = if let Some(err) = link_error {
            Some(
                div()
                    .absolute()
                    .bottom_3()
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
                    .bottom_3()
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

        let marquee = match self.drag {
            Drag::Marquee { start } => {
                let (x, y, w, h) = self.marquee_rect(start, self.mouse);
                Some(
                    div()
                        .absolute()
                        .left(px(x) + self.pan.x)
                        .top(px(y) + self.pan.y)
                        .w(px(w))
                        .h(px(h))
                        .rounded_sm()
                        .bg(alpha(ACCENT, 0x18))
                        .border_1()
                        .border_color(alpha(ACCENT, 0xaa)),
                )
            }
            _ => None,
        };

        let empty_hint = self.graph.nodes.is_empty().then(|| {
            div()
                .absolute()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(rgb(MUTED))
                .child("위의 \"추가\" 버튼으로 에이전트를 만들어 보세요")
        });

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
            .on_scroll_wheel(cx.listener(|this, e: &ScrollWheelEvent, window, cx| {
                this.pan = add(this.pan, e.delta.pixel_delta(window.line_height()));
                cx.notify();
            }))
            .child(painter)
            .children(empty_hint)
            .children(groups)
            .children(edge_buttons)
            .children(nodes)
            .children(marquee)
            .children(notice)
            .children(banner)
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
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(alpha(BG, 0xcc))
                                    .text_xs()
                                    .text_color(rgb(FAINT))
                                    .child("빈 곳 드래그: 범위 선택 · 우클릭/휠: 이동 · 오른쪽 점 → 왼쪽 점: 연결 · Delete: 삭제"),
                            ),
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
                    .whitespace_nowrap()
                    .px_2()
                    .py_0p5()
                    .text_xs()
                    .child("자동 정렬")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.auto_layout(cx))),
            )
            .child(sep())
            .child(
                ghost("canvas-fit")
                    .flex_none()
                    .whitespace_nowrap()
                    .px_2()
                    .py_0p5()
                    .text_xs()
                    .child("화면 맞추기")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.fit_view(cx))),
            )
    }

    fn render_node(&self, id: u64, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let n = self.graph.node(id).expect("node exists").clone();
        let now_ms = chrono::Local::now().timestamp_millis();
        let (status, queued, turns, live_line) = {
            let s = self.runtime.lock();
            match s.nodes.get(&id) {
                Some(st) => {
                    let live_line = match st.status {
                        Status::Running => {
                            let active_created_ms = st
                                .active
                                .and_then(|rid| s.requests.get(&rid).map(|r| r.created_ms))
                                .or_else(|| {
                                    s.requests
                                        .values()
                                        .filter(|r| r.to == id && r.open)
                                        .map(|r| r.created_ms)
                                        .max()
                                });
                            Some((running_telemetry_text(&st.log, active_created_ms, now_ms), ACCENT))
                        }
                        Status::Waiting => {
                            let pending: usize = s
                                .requests
                                .values()
                                .filter(|r| r.to == id && r.open && r.pending > 0)
                                .map(|r| r.pending)
                                .sum();
                            Some((waiting_telemetry_text(pending), BLUE))
                        }
                        _ => None,
                    };
                    (st.status, st.queued(), st.turns, live_line)
                }
                None => (Status::Idle, 0, 0, None),
            }
        };
        let selected = self.selected == Some(id) || self.multi.contains(&id);
        let border = if selected {
            rgb(ACCENT)
        } else if status == Status::Idle {
            rgb(BORDER_STRONG)
        } else {
            alpha(status_color(status), 0xbb)
        };
        let effective = self.graph.model_for(&n);
        let model = if effective.is_empty() {
            n.runtime.label().to_string()
        } else {
            format!("{} · {}", n.runtime.label(), effective)
        };
        let ports = n.group.is_none();
        let leader = self.graph.is_leader(id);
        let spawned_by = n.spawned_by.and_then(|p| self.graph.node(p)).map(|p| p.name.clone());
        let (desc_text, desc_color) = match live_line {
            Some((text, color)) => (text, color),
            None => {
                let has_desc = !n.description.trim().is_empty();
                if has_desc {
                    (preview(&n.description, 32), MUTED)
                } else {
                    ("역할 설명 없음".to_string(), FAINT)
                }
            }
        };

        div()
            .id(("node", id))
            .when(n.archived, |d| d.opacity(0.45))
            .absolute()
            .left(px(n.x) + self.pan.x)
            .top(px(n.y) + self.pan.y)
            .w(px(NODE_W))
            .h(px(NODE_H))
            .px_3()
            .pt_2p5()
            .pb_2()
            .flex()
            .flex_col()
            .justify_between()
            .rounded_xl()
            .bg(if selected { rgb(0x302e2a) } else { rgb(SURFACE) })
            .when(selected, |d| d.border_2())
            .when(!selected, |d| d.border_1())
            .border_color(border)
            .shadow_md()
            .cursor(CursorStyle::OpenHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    window.focus(&this.focus);
                    if this.start_multi_move(id, e.position) {
                        return;
                    }
                    this.select(Some(id), cx);
                    if let Some(n) = this.graph.node(id) {
                        let grab = sub(this.graph_point(e.position), point(px(n.x), px(n.y)));
                        this.drag = Drag::Node { id, grab };
                    }
                }),
            )
            // Subtle top runtime color accent bar (positioned away from side ports)
            .child(
                div()
                    .absolute()
                    .top(px(0.))
                    .left(px(18.))
                    .right(px(18.))
                    .h(px(2.5))
                    .rounded_b_full()
                    .bg(alpha(n.runtime.color(), if selected { 0xff } else { 0xcc })),
            )
            // Header row: runtime dot + name + leader + status pill
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(dot(n.runtime.color(), 8.))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(TEXT))
                            .child(n.name.clone()),
                    )
                    .when(leader, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded_sm()
                                .bg(alpha(PURPLE, 0x26))
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(PURPLE))
                                .child("★"),
                        )
                    })
                    .child(div().flex_1())
                    .child(status_pill(status)),
            )
            // Role description / live telemetry row
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(desc_color))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .h(px(17.))
                    .child(desc_text),
            )
            // Metadata footer row: model pill, parent badge, queue/turn counts
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_size(px(11.))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .px_1p5()
                            .py_0p5()
                            .rounded_md()
                            .bg(rgb(BG))
                            .text_color(rgb(MUTED))
                            .child(preview(&model, 20)),
                    )
                    .when_some(spawned_by, |d, p| {
                        d.child(
                            div()
                                .flex_none()
                                .text_color(rgb(PURPLE))
                                .child(format!("↳ {}", preview(&p, 9))),
                        )
                    })
                    .child(div().flex_1())
                    .when(queued > 0, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(BLUE))
                                .child(format!("대기 {queued}")),
                        )
                    })
                    .when(turns > 0, |d| {
                        d.child(div().flex_none().text_color(rgb(FAINT)).child(format!("턴 {turns}")))
                    }),
            )
            .when(ports, |d| {
                d.child(
                    port_dot(("in", id), 0., NODE_H / 2.)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseUpEvent, _, cx| this.finish_connect(id, cx)),
                        ),
                )
                .child(port_dot(("out", id), NODE_W, NODE_H / 2.).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.mouse = e.position;
                        this.drag = Drag::Connect { from: id };
                        cx.notify();
                    }),
                ))
            })
    }
}

// ---- edges ----

fn controls(a: Point<Pixels>, b: Point<Pixels>) -> (Point<Pixels>, Point<Pixels>) {
    let dx = (f32::from(b.x - a.x).abs() / 2.0).max(50.0);
    (point(a.x + px(dx), a.y), point(b.x - px(dx), b.y))
}

fn bezier_mid(a: Point<Pixels>, b: Point<Pixels>) -> Point<Pixels> {
    let (c1, c2) = controls(a, b);
    point(
        (a.x + c1.x * 3. + c2.x * 3. + b.x) / 8.,
        (a.y + c1.y * 3. + c2.y * 3. + b.y) / 8.,
    )
}

fn paint_bezier(window: &mut Window, a: Point<Pixels>, b: Point<Pixels>, color: Hsla) {
    let (c1, c2) = controls(a, b);
    let mut builder = PathBuilder::stroke(px(1.75));
    builder.move_to(a);
    builder.cubic_bezier_to(b, c1, c2);
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Arrowhead pointing right, just left of the input port.
fn paint_arrow(window: &mut Window, tip: Point<Pixels>, color: Hsla) {
    let tip = point(tip.x - px(7.), tip.y);
    let mut builder = PathBuilder::fill();
    builder.move_to(tip);
    builder.line_to(point(tip.x - px(8.5), tip.y - px(4.8)));
    builder.line_to(point(tip.x - px(8.5), tip.y + px(4.8)));
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

// ---- live node telemetry ----

/// Summarizes the current turn's latest `Tool` / `Thinking` / `SendOut` activity and elapsed
/// request time for a running node card.
fn running_telemetry_text(log: &[LogEntry], active_created_ms: Option<i64>, now_ms: i64) -> String {
    let mut last_activity = None;
    for e in log.iter().rev() {
        match e.kind {
            LogKind::Tool | LogKind::SendOut => {
                let s = preview(&e.text, 24);
                if !s.is_empty() {
                    last_activity = Some(s);
                    break;
                }
            }
            LogKind::Thinking => {
                let s = preview(&e.text, 24);
                if !s.is_empty() {
                    last_activity = Some(format!("생각: {s}"));
                    break;
                }
            }
            LogKind::UserIn | LogKind::RequestIn | LogKind::ReplyIn => break,
            _ => {}
        }
    }
    let summary = last_activity.unwrap_or_else(|| "작업 중".to_string());
    match active_created_ms.filter(|&ms| ms > 0) {
        Some(ms) => format!("⚙ {summary} · {}", format_duration_ms((now_ms - ms).max(0))),
        None => format!("⚙ {summary}"),
    }
}

fn waiting_telemetry_text(pending_children: usize) -> String {
    format!("⏳ 자식 응답 {pending_children}건 대기")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: LogKind, text: &str) -> LogEntry {
        LogEntry { time: "12:00:00".into(), kind, text: text.into(), seq: 0 }
    }

    #[test]
    fn running_telemetry_uses_latest_turn_activity_and_duration() {
        let log = vec![
            entry(LogKind::Tool, "old_tool(prev.rs)"),
            entry(LogKind::UserIn, "new turn"),
        ];
        // Does not leak stale tool from the previous turn.
        assert_eq!(
            running_telemetry_text(&log, Some(10_000), 22_000),
            format!("⚙ 작업 중 · {}", format_duration_ms(12_000))
        );

        let log2 = vec![
            entry(LogKind::UserIn, "new turn"),
            entry(LogKind::Thinking, "analyzing"),
            entry(LogKind::Tool, "read_file(canvas.rs)"),
        ];
        assert_eq!(
            running_telemetry_text(&log2, Some(10_000), 34_000),
            format!("⚙ read_file(canvas.rs) · {}", format_duration_ms(24_000))
        );

        let log3 = vec![
            entry(LogKind::RequestIn, "req"),
            entry(LogKind::Thinking, "계획 세우는 중"),
        ];
        assert_eq!(
            running_telemetry_text(&log3, Some(1_000), 66_000),
            format!("⚙ 생각: 계획 세우는 중 · {}", format_duration_ms(65_000))
        );
    }

    #[test]
    fn waiting_telemetry_formats_pending_count() {
        assert_eq!(waiting_telemetry_text(3), "⏳ 자식 응답 3건 대기");
    }
}
