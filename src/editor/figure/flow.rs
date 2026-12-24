//! Flowcharts in the chat (docs/drawing-spec.md 3.19 to 3.21, 5): laying them out on another thread,
//! and painting a [`Layout`].
//!
//! Unlike a chart's, the height depends on the width: how much the drawing is made smaller, and
//! whether it is folded. So it is an element of its own, which the layout asks for its height at the
//! width it has in this very frame ([`flow_view::view`], cheap). The button that opens it is laid out
//! after that, when it is known whether there is one.

use std::cell::{Cell, OnceCell, RefCell};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Div, Element, ElementId, EntityId, FillOptions, FillRule,
    Font, GlobalElementId, InspectorElementId, IntoElement, LayoutId, PathBuilder, PathStyle, Pixels, Point,
    ShapedLine, Style, Window, div, fill, linear_color_stop, linear_gradient, point, prelude::*, px, relative, rgb,
    size,
};

use super::{SCROLL_ROOM, Scroll, Scrollbar, WISH};
use crate::drawing::flow::{Flow, Shape};
use crate::drawing::flow_layout::{self, Block, CORNER, Layout, Point as At, Texts};
use crate::drawing::flow_view::{self, View};
use crate::editor::theme::{CODE_BG, FAINT, FS_BODY_SM, FS_META, MUTED, RAISED, TEXT, alpha};

/// Of all texts in a flowchart, which are `FS_BODY_SM` high, before it is made smaller.
const LINE_HEIGHT: f32 = 17.;
/// Under a folded drawing, or an opened one: the button.
const BUTTON_ROW: f32 = 32.;
/// How much of a folded drawing's lower end goes over into the background.
const FADE: f32 = 40.;
/// An arrow head's length and width.
const HEAD: (f32, f32) = (8., 7.);
/// A dash and the gap after it.
const DASHES: [f32; 2] = [4., 3.];
/// How round a node's corners are. A round one's edges end where its side is still straight, or
/// nearly.
const RECT_ROUND: f32 = 4.;
const ROUND: f32 = CORNER + 2.;
/// A layout that takes no longer comes without "그림 준비 중…" having flashed up.
const SLOW: Duration = Duration::from_millis(200);

thread_local! {
    /// One for the app, as for the blocks read.
    static LAYOUTS: RefCell<Layouts> = RefCell::default();
}

/// What a layout depends on.
#[derive(Clone, PartialEq)]
struct Key {
    flow: Arc<Flow>,
    font: Font,
    /// The window's scale factor.
    scale: f32,
}

/// The layouts used last, also those that are still being made.
#[derive(Default)]
struct Layouts {
    /// The one used last is at the end.
    all: Vec<(Key, Rc<Slot>)>,
    made: u64,
}

impl Layouts {
    const MAX: usize = 256;

    fn get(&mut self, key: &Key) -> Rc<Slot> {
        let entry = match self.all.iter().position(|(k, _)| k == key) {
            Some(at) => self.all.remove(at),
            None => {
                if self.all.len() == Self::MAX {
                    self.all.remove(0);
                }
                self.made += 1;
                (key.clone(), Rc::new(Slot { id: self.made, ..Default::default() }))
            }
        };
        let slot = entry.1.clone();
        self.all.push(entry);
        slot
    }
}

/// The place for one key's layout, there before the layout is. The job puts it in here and nowhere
/// else, so one that ends late can't reach a block that shows something else by then: that block
/// looks in the place of another key.
#[derive(Default)]
struct Slot {
    /// No other place of this run has it.
    id: u64,
    layout: OnceCell<Arc<Layout>>,
    /// When the job was started. There is one, however many cards show the flowchart.
    since: Cell<Option<Instant>>,
    /// The views that wait for it.
    views: RefCell<Vec<EntityId>>,
}

impl Slot {
    /// The layout, or `None` until it is made; the first to ask starts that.
    fn layout(self: &Rc<Self>, key: &Key, window: &Window, cx: &mut App) -> Option<Arc<Layout>> {
        if let Some(layout) = self.layout.get() {
            return Some(layout.clone());
        }
        let view = window.current_view();
        if !self.views.borrow().contains(&view) {
            self.views.borrow_mut().push(view);
        }
        if self.start() {
            let (flow, texts) = (key.flow.clone(), measure(&key.flow, &key.font, window));
            let job =
                cx.background_executor().spawn(async move { flow_layout::lay_out(&flow, texts, &flow_layout::APP) });
            let this = self.clone();
            cx.spawn(async move |cx| {
                this.layout.set(job.await.into()).ok();
                cx.update(|cx| this.views.take().into_iter().for_each(|view| cx.notify(view)));
            })
            .detach();
            let this = self.clone();
            cx.spawn(async move |cx| {
                cx.background_executor().timer(SLOW).await;
                // None are left once the layout is there.
                cx.update(|cx| this.views.borrow().iter().for_each(|view| cx.notify(*view)));
            })
            .detach();
        }
        None
    }

    /// Whether the job is still to be started, which it is by then.
    fn start(&self) -> bool {
        self.since.replace(self.since.get().or(Some(Instant::now()))).is_none()
    }

    fn is_slow(&self) -> bool {
        self.since.get().is_some_and(|since| since.elapsed() >= SLOW)
    }
}

fn measure(flow: &Flow, font: &Font, window: &Window) -> Texts {
    let width = |text: &str| f32::from(shape(text, font, FS_BODY_SM, MUTED, window).width);
    let font = flow_layout::Font { width: &width, line_height: LINE_HEIGHT };
    flow_layout::measure(flow, &font, &font, &flow_layout::APP)
}

fn shape(text: &str, font: &Font, size: f32, color: u32, window: &Window) -> ShapedLine {
    let style = window.text_style();
    let run = gpui::TextRun { color: rgb(color).into(), font: font.clone(), ..style.to_run(text.len()) };
    window.text_system().shape_line(text.to_string().into(), px(size), &[run], None)
}

/// What a flowchart in a card keeps between frames.
#[derive(Default)]
pub struct FlowPlot {
    pub scroll: Rc<Scroll>,
    /// The feed row it is in (`RowId::num`).
    row: Cell<u64>,
    now: RefCell<Option<(Key, Rc<Slot>)>>,
    /// It was drawn before it had its layout, which then changes the row's height.
    waited: Cell<bool>,
    /// How much of its height folding hides.
    hidden: Cell<f32>,
}

impl FlowPlot {
    pub fn row(&self) -> u64 {
        self.row.get()
    }

    pub fn set_row(&self, row: u64) {
        self.row.set(row);
    }

    /// How much lower it gets when it is folded.
    pub fn hidden(&self) -> f32 {
        self.hidden.get()
    }

    /// The layout that came after the row was measured, as a number; 0 when there is none. It has to
    /// be another one than for the layout before, as nobody may have looked while there was none.
    pub fn sig(&self) -> u64 {
        let now = self.now.borrow();
        let Some((_, slot)) = now.as_ref().filter(|(_, slot)| self.waited.get() && slot.layout.get().is_some()) else {
            return 0;
        };
        let mut h = std::collections::hash_map::DefaultHasher::new();
        // The block too: a card can show one flowchart twice.
        (slot.id, std::ptr::from_ref(self) as usize).hash(&mut h);
        h.finish()
    }

    /// Where the layout for `key` is or will be.
    fn slot(&self, key: &Key) -> Rc<Slot> {
        let mut now = self.now.borrow_mut();
        if let Some((k, slot)) = &*now
            && k == key
        {
            return slot.clone();
        }
        // Another flowchart came to this block: it is seen from its own start.
        if now.as_ref().is_some_and(|(k, _)| k.flow != key.flow) {
            self.scroll.moved.set(None);
        }
        let slot = LAYOUTS.with_borrow_mut(|layouts| layouts.get(key));
        self.waited.set(false);
        *now = Some((key.clone(), slot.clone()));
        slot
    }
}

/// The flowchart itself, with `button` under it when it is too high to be shown whole, and a note
/// when some of its source has no effect. `open`: it shows its whole height.
pub fn flow_drawing(flow: &Arc<Flow>, plot: Rc<FlowPlot>, open: bool, button: impl IntoElement) -> Div {
    let button = div()
        .w_full()
        .h(px(BUTTON_ROW))
        .pb_2()
        .flex()
        .items_center()
        .justify_center()
        // A press on it is no press on the drawing.
        .child(div().on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(button));
    let drawing = Drawing { flow: flow.clone(), plot, open, button: button.into_any_element() };
    div().w_full().min_w_0().px_3().pt_2p5().text_size(px(FS_BODY_SM)).child(drawing).when(flow.ignored, |d| {
        d.child(
            div()
                .w_full()
                .min_w_0()
                .pb_2()
                .text_size(px(FS_META))
                .line_height(relative(1.45))
                .text_color(rgb(MUTED))
                .child("일부 설정은 적용하지 않았어요"),
        )
    })
}

struct Drawing {
    flow: Arc<Flow>,
    plot: Rc<FlowPlot>,
    open: bool,
    button: AnyElement,
}

/// How a laid-out drawing stands in its place.
struct Ready {
    layout: Arc<Layout>,
    view: View,
    /// The drawing's place, with the room for the scrollbar.
    place: Bounds<Pixels>,
    bar: Scrollbar,
}

/// How high a drawing is `width` wide, with its scrollbar and its button.
fn height(flow: &Flow, layout: Option<&Layout>, width: f32, open: bool) -> f32 {
    let drawing = layout.map_or_else(
        || flow_view::estimated_height(flow),
        |layout| {
            let view = flow_view::view(layout, width, BUTTON_ROW);
            view.shown_height(open) + if view.folds { BUTTON_ROW } else { 0. }
        },
    );
    drawing + SCROLL_ROOM
}

impl Element for Drawing {
    type RequestLayoutState = Option<Arc<Layout>>;
    type PrepaintState = Option<Ready>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Option<Arc<Layout>>) {
        let key = Key { flow: self.flow.clone(), font: window.text_style().font(), scale: window.scale_factor() };
        let layout = self.plot.slot(&key).layout(&key, window, cx);
        if layout.is_none() {
            self.plot.waited.set(true);
        }
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        let (flow, shown, open) = (self.flow.clone(), layout.clone(), self.open);
        let id = window.request_measured_layout(style, move |known, available, _, _| {
            let width = known.width.map(f32::from).unwrap_or(match available.width {
                AvailableSpace::Definite(w) => f32::from(w),
                AvailableSpace::MinContent => 0.,
                AvailableSpace::MaxContent => WISH,
            });
            size(px(width), px(height(&flow, shown.as_deref(), width, open)))
        });
        (id, layout)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        layout: &mut Option<Arc<Layout>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Ready> {
        let layout = layout.take()?;
        let width = f32::from(bounds.size.width);
        let view = flow_view::view(&layout, width, BUTTON_ROW);
        self.plot.hidden.set(view.height - view.shown_height(false));
        let place = Bounds::new(bounds.origin, size(bounds.size.width, px(view.shown_height(self.open) + SCROLL_ROOM)));
        let bar = self.plot.scroll.prepaint(width + view.max_offset, view.first_offset, place, window);
        if view.folds {
            let row = size(bounds.size.width, px(BUTTON_ROW));
            self.button.layout_as_root(row.map(AvailableSpace::Definite), window, cx);
            self.button.prepaint_at(place.bottom_left(), window, cx);
        }
        Some(Ready { layout, view, place, bar })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Option<Arc<Layout>>,
        ready: &mut Option<Ready>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let font = window.text_style().font();
        let Some(Ready { layout, view, place, bar }) = ready.take() else {
            let now = self.plot.now.borrow();
            if now.as_ref().is_some_and(|(_, slot)| slot.is_slow()) {
                let line = shape("그림 준비 중…", &font, FS_BODY_SM, MUTED, window);
                let at = bounds.center() - point(line.width / 2., px(LINE_HEIGHT / 2.));
                line.paint(at, px(LINE_HEIGHT), gpui::TextAlign::Left, None, window, cx).ok();
            }
            return;
        };
        let drawing = Bounds::from_corners(place.origin, place.bottom_right() - point(px(0.), px(SCROLL_ROOM)));
        window.with_content_mask(Some(ContentMask { bounds: drawing }), |window| {
            let left = view.left - self.plot.scroll.offset.get();
            // On a whole pixel, so that nothing moves against the rest while the chat scrolls.
            let origin = window.pixel_snap_point(place.origin + point(px(left), px(0.)));
            let pen = Pen { origin, scale: view.scale, screen: window.scale_factor(), font };
            pen.paint(&self.flow, &layout, window, cx);
            if view.folds && !self.open {
                let end =
                    Bounds::from_corners(point(drawing.left(), drawing.bottom() - px(FADE)), drawing.bottom_right());
                let (from, to) = (linear_color_stop(alpha(CODE_BG, 0), 0.), linear_color_stop(rgb(CODE_BG), 1.));
                window.paint_quad(fill(end, linear_gradient(180., from, to)));
            }
        });
        window.with_content_mask(Some(ContentMask { bounds: place }), |window| {
            self.plot.scroll.paint(bar, place, window);
        });
        if view.folds {
            self.button.paint(window, cx);
        }
    }
}

/// Paints a layout's numbers on the screen.
struct Pen {
    origin: Point<Pixels>,
    scale: f32,
    /// Screen pixels per pixel.
    screen: f32,
    font: Font,
}

impl Pen {
    fn paint(&self, flow: &Flow, layout: &Layout, window: &mut Window, cx: &mut App) {
        let width = px(self.line_width());
        // Many lines in one path cost less than one path each.
        let mut lines = PathBuilder::stroke(width);
        let mut dotted = PathBuilder::stroke(width).dash_array(&DASHES.map(|d| px(d * self.scale)));
        let filled = FillOptions { fill_rule: FillRule::NonZero };
        let mut heads = PathBuilder::fill().with_style(PathStyle::Fill(filled));
        let long = HEAD.0 * self.scale;
        for (edge, route) in flow.edges.iter().zip(&layout.edges) {
            let points: Vec<At> = route.points.iter().map(|p| self.on_line(*p)).collect();
            let ends = [edge.kind.points_from(), edge.kind.points_to()];
            // Into the head, so that no gap is seen.
            let cut = ends.map(|head| if head { long - 1. } else { 0. });
            let parts = around(&points, route.text.as_ref().map(|text| self.area(text, window)));
            let path = if edge.kind.is_dotted() { &mut dotted } else { &mut lines };
            for (i, part) in parts.iter().enumerate() {
                let last = i + 1 == parts.len();
                let cut = [if i == 0 { cut[0] } else { 0. }, if last { cut[1] } else { 0. }];
                let (start, steps) = line(part, cut, CORNER * self.scale);
                path.move_to(pixels(start));
                for step in steps {
                    match step {
                        Step::Straight(to) => path.line_to(pixels(to)),
                        Step::Bend { corner, to } => path.curve_to(pixels(to), pixels(corner)),
                    }
                }
            }
            for head in arrow_heads(&points, ends, (long, HEAD.1 * self.scale)) {
                heads.add_polygon(&head.map(pixels), true);
            }
        }
        for path in [lines, dotted, heads] {
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(FAINT));
            }
        }
        for text in layout.edges.iter().filter_map(|route| route.text.as_ref()) {
            self.texts(text, MUTED, window, cx);
        }
        for (node, block) in flow.nodes.iter().zip(&layout.nodes) {
            let area = self.area(block, window);
            match node.shape {
                Shape::Diamond => self.diamond(area, window),
                shape => {
                    let round = if shape == Shape::Round { ROUND } else { RECT_ROUND };
                    let quad = fill(area, rgb(RAISED)).corner_radii(px(round * self.scale));
                    window.paint_quad(quad.border_widths(px(1.)).border_color(rgb(FAINT)));
                }
            }
            self.texts(block, TEXT, window, cx);
        }
    }

    fn diamond(&self, area: Bounds<Pixels>, window: &mut Window) {
        // The border is inside, as a rectangle's.
        let area = area.inset(px(self.line_width() / 2.));
        let middle = area.center();
        let corners = [
            point(middle.x, area.top()),
            point(area.right(), middle.y),
            point(middle.x, area.bottom()),
            point(area.left(), middle.y),
        ];
        for (mut path, color) in [(PathBuilder::fill(), RAISED), (PathBuilder::stroke(px(self.line_width())), FAINT)] {
            path.add_polygon(&corners, true);
            if let Ok(path) = path.build() {
                window.paint_path(path, rgb(color));
            }
        }
    }

    /// A block's lines, in its middle.
    fn texts(&self, block: &Block, color: u32, window: &mut Window, cx: &mut App) {
        let area = self.area(block, window);
        if !area.intersects(&window.content_mask().bounds) {
            return;
        }
        let height = px(LINE_HEIGHT * self.scale);
        let mut top = area.center().y - height * (block.lines.len() as f32 / 2.);
        for text in &block.lines {
            let line = shape(text, &self.font, FS_BODY_SM * self.scale, color, window);
            let at = point(area.center().x - line.width / 2., top);
            line.paint(at, height, gpui::TextAlign::Left, None, window, cx).ok();
            top += height;
        }
    }

    /// On whole screen pixels, as gpui paints a rectangle.
    fn area(&self, block: &Block, window: &Window) -> Bounds<Pixels> {
        let r = block.rect;
        let at = |x: f32, y: f32| window.pixel_snap_point(self.origin + point(px(x * self.scale), px(y * self.scale)));
        Bounds::from_corners(at(r.x, r.y), at(r.x + r.w, r.y + r.h))
    }

    /// One pixel, as whole screen pixels: as wide as a node's border.
    fn line_width(&self) -> f32 {
        (self.screen - 0.5).ceil().max(1.) / self.screen
    }

    /// A point of a line, moved so that level and upright lines fill whole screen pixels.
    fn on_line(&self, p: At) -> At {
        let half = self.line_width() * self.screen / 2.;
        let on = |origin: Pixels, v: f32| {
            (((f32::from(origin) + v * self.scale) * self.screen - half).round() + half) / self.screen
        };
        At { x: on(self.origin.x, p.x), y: on(self.origin.y, p.y) }
    }
}

fn pixels(p: At) -> Point<Pixels> {
    point(px(p.x), px(p.y))
}

/// A step along an edge's line.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Straight(At),
    Bend { corner: At, to: At },
}

fn distance(a: At, b: At) -> f32 {
    (b.x - a.x).hypot(b.y - a.y)
}

/// `by` from `a` on the way to `b`, and not past it.
fn towards(a: At, b: At, by: f32) -> At {
    let part = by / distance(a, b);
    // Not when they are the same point either.
    if part < 1. { At { x: a.x + (b.x - a.x) * part, y: a.y + (b.y - a.y) * part } } else { b }
}

/// An edge's points without what is behind its text: the parts before and after it. A box in the
/// background's color over the line would do, but not in a card that is drawn half transparent.
fn around(points: &[At], text: Option<Bounds<Pixels>>) -> Vec<Vec<At>> {
    let Some(text) = text else { return vec![points.to_vec()] };
    let (left, right) = (f32::from(text.left()), f32::from(text.right()));
    let (top, bottom) = (f32::from(text.top()), f32::from(text.bottom()));
    let inside = |p: At| p.x > left && p.x < right && p.y > top && p.y < bottom;
    let nearest = |p: At| At { x: p.x.clamp(left, right), y: p.y.clamp(top, bottom) };
    let mut parts = vec![vec![points[0]]];
    for ends in points.windows(2) {
        let (a, b) = (ends[0], ends[1]);
        // Where the piece, which is level or upright, goes in and comes out.
        let (enter, leave) = (nearest(a), nearest(b));
        if inside(At { x: (enter.x + leave.x) / 2., y: (enter.y + leave.y) / 2. }) {
            parts.last_mut().unwrap().push(enter);
            parts.push(vec![leave]);
        }
        parts.last_mut().unwrap().push(b);
    }
    parts
}

/// An edge's line: where it starts, and its steps. Its bends are `radius` round, less where a piece
/// is short: two bends share it. `cut`: what is left out at the start and at the end.
fn line(points: &[At], cut: [f32; 2], radius: f32) -> (At, Vec<Step>) {
    let mut points = points.to_vec();
    let last = points.len() - 1;
    // A line of one piece can be cut at both ends.
    let both = last == 1 && cut[1] > 0.;
    let most = distance(points[0], points[1]) / if both { 2. } else { 1. };
    points[0] = towards(points[0], points[1], cut[0].min(most));
    points[last] = towards(points[last], points[last - 1], cut[1].min(distance(points[last], points[last - 1])));
    let room = |piece: usize| {
        let whole = distance(points[piece], points[piece + 1]);
        if piece == 0 || piece + 1 == last { whole } else { whole / 2. }
    };
    let mut steps = Vec::new();
    for i in 1..last {
        let r = radius.min(room(i - 1)).min(room(i));
        steps.push(Step::Straight(towards(points[i], points[i - 1], r)));
        steps.push(Step::Bend { corner: points[i], to: towards(points[i], points[i + 1], r) });
    }
    steps.push(Step::Straight(points[last]));
    (points[0], steps)
}

/// The arrow heads at an edge's start and end, for those `ends` has. Their tips are on the nodes;
/// one is smaller where the last piece is shorter than it.
fn arrow_heads(points: &[At], ends: [bool; 2], (long, wide): (f32, f32)) -> impl Iterator<Item = [At; 3]> {
    let last = points.len() - 1;
    let share = if last == 1 && ends == [true, true] { 0.5 } else { 1. };
    let at = [(points[0], points[1]), (points[last], points[last - 1])];
    at.into_iter().zip(ends).filter(|(_, there)| *there).filter_map(move |((tip, from), _)| {
        let piece = distance(tip, from);
        let long_here = long.min(piece * share);
        if long_here < 1. {
            return None;
        }
        let base = towards(tip, from, long_here);
        let half = wide / 2. * long_here / long;
        // Across the piece.
        let (x, y) = ((tip.y - from.y) / piece * half, (from.x - tip.x) / piece * half);
        Some([tip, At { x: base.x + x, y: base.y + y }, At { x: base.x - x, y: base.y - y }])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drawing::flow;

    fn read(code: &str) -> Arc<Flow> {
        Arc::new(flow::read(code, code.len()).unwrap())
    }

    fn key(code: &str) -> Key {
        Key { flow: read(code), font: gpui::font("Sans"), scale: 1. }
    }

    fn laid_out(flow: &Flow) -> Layout {
        let width = |text: &str| 8. * text.chars().count() as f32;
        let font = flow_layout::Font { width: &width, line_height: LINE_HEIGHT };
        flow_layout::lay_out(flow, flow_layout::measure(flow, &font, &font, &flow_layout::APP), &flow_layout::APP)
    }

    /// The job of `slot` ends.
    fn finish(slot: &Slot, key: &Key) {
        slot.layout.set(laid_out(&key.flow).into()).unwrap();
    }

    /// M6.
    #[test]
    fn a_layout_that_comes_late_is_seen_only_by_its_own_flowchart() {
        let (a, b) = (key("flowchart TD\na --> b"), key("flowchart TD\na --> b\nb --> c"));
        let (plot, other_card) = (FlowPlot::default(), FlowPlot::default());
        let slot = plot.slot(&a);
        assert!(slot.start(), "the first to ask starts the job");
        // Another card shows it too, read anew: it waits for the same job.
        let again = other_card.slot(&key("flowchart TD\na --> b"));
        assert!(Rc::ptr_eq(&slot, &again) && !again.start());
        // The block changes while the job runs: the next draft, another font, another screen.
        let changed = [b, Key { font: gpui::font("Serif"), ..a.clone() }, Key { scale: 2., ..a.clone() }];
        for (i, key) in changed.iter().enumerate() {
            let next = plot.slot(key);
            assert!(!Rc::ptr_eq(&next, &slot) && next.start(), "{i}");
            if i == 0 {
                finish(&slot, &a);
            }
            assert!(next.layout.get().is_none(), "{i}");
        }
        assert!(other_card.slot(&a).layout.get().is_some());
        // Back to it: it is there, and there is nothing to start.
        assert!(plot.slot(&a).layout.get().is_some() && !plot.slot(&a).start());
    }

    #[test]
    fn the_layouts_used_last_are_kept_and_one_on_the_screen_always() {
        let mut layouts = Layouts::default();
        let keys: Vec<Key> = (0..=Layouts::MAX).map(|i| key(&format!("flowchart TD\nn{i}"))).collect();
        let slots: Vec<Rc<Slot>> = keys.iter().map(|key| layouts.get(key)).collect();
        assert_eq!(layouts.all.len(), Layouts::MAX);
        // The second is used again, so the third goes before it.
        assert!(Rc::ptr_eq(&layouts.get(&keys[1]), &slots[1]));
        assert!(!Rc::ptr_eq(&layouts.get(&keys[0]), &slots[0]));
        assert!(Rc::ptr_eq(&layouts.get(&keys[1]), &slots[1]) && !Rc::ptr_eq(&layouts.get(&keys[2]), &slots[2]));
        // A card on the screen holds its own.
        let plot = FlowPlot::default();
        finish(&plot.slot(&keys[0]), &keys[0]);
        LAYOUTS.with_borrow_mut(|layouts| keys[1..].iter().for_each(|key| drop(layouts.get(key))));
        assert!(plot.slot(&keys[0]).layout.get().is_some());
    }

    /// M7: also when the job ends before anyone looked at the row again.
    #[test]
    fn a_layout_that_comes_changes_the_sig() {
        let (a, b) = (key("flowchart TD\na"), key("flowchart TD\nb"));
        let plot = FlowPlot::default();
        assert_eq!(plot.sig(), 0);
        // Drawn while the job runs.
        let first = plot.slot(&a);
        plot.waited.set(true);
        assert_eq!(plot.sig(), 0);
        finish(&first, &a);
        let sig = plot.sig();
        assert!(sig != 0 && sig == plot.sig());
        // Another flowchart: drawn without its layout, which is there when the next frame looks.
        let second = plot.slot(&b);
        plot.waited.set(true);
        finish(&second, &b);
        assert!(![0, sig].contains(&plot.sig()));
        // One that was there from the start measures the row right at once.
        let other = FlowPlot::default();
        other.slot(&a);
        assert_eq!(other.sig(), 0);
    }

    #[test]
    fn another_flowchart_in_the_same_block_starts_at_its_own_start() {
        let (a, b) = (key("flowchart TD\na"), key("flowchart TD\nb"));
        let plot = FlowPlot::default();
        plot.slot(&a);
        plot.scroll.moved.set(Some(70.));
        // The same one in another font stays where the user moved it.
        plot.slot(&Key { scale: 2., ..a });
        assert_eq!(plot.scroll.moved.get(), Some(70.));
        plot.slot(&b);
        assert_eq!(plot.scroll.moved.get(), None);
    }

    fn at(x: f32, y: f32) -> At {
        At { x, y }
    }

    #[test]
    fn a_line_is_rounded_as_far_as_its_pieces_go() {
        // 40 down, 100 to the right, 30 down.
        let points = [at(0., 0.), at(0., 40.), at(100., 40.), at(100., 70.)];
        let (start, steps) = line(&points, [0., 7.], 10.);
        assert_eq!(start, at(0., 0.));
        let bend = |corner, to| Step::Bend { corner, to };
        let expected = [
            Step::Straight(at(0., 30.)),
            bend(at(0., 40.), at(10., 40.)),
            Step::Straight(at(90., 40.)),
            bend(at(100., 40.), at(100., 50.)),
            // Up to the arrow head.
            Step::Straight(at(100., 63.)),
        ];
        assert_eq!(steps, expected);
        // Two bends share a short piece.
        let (_, steps) = line(&[at(0., 0.), at(0., 40.), at(6., 40.), at(6., 80.)], [0., 0.], 10.);
        assert_eq!(steps[1], bend(at(0., 40.), at(3., 40.)));
        assert_eq!(steps[3], bend(at(6., 40.), at(6., 43.)));
    }

    #[test]
    fn a_line_leaves_out_what_is_behind_its_text() {
        let points = [at(0., 0.), at(0., 100.), at(50., 100.)];
        let text = |x: f32, y: f32| Some(Bounds::new(point(px(x), px(y)), size(px(20.), px(30.))));
        assert_eq!(around(&points, None), [points.to_vec()]);
        let parts = around(&points, text(-10., 40.));
        assert_eq!(parts, [vec![at(0., 0.), at(0., 40.)], vec![at(0., 70.), at(0., 100.), at(50., 100.)]]);
        let parts = around(&points, text(20., 85.));
        assert_eq!(parts, [vec![at(0., 0.), at(0., 100.), at(20., 100.)], vec![at(40., 100.), at(50., 100.)]]);
        // Beside it, or only touching it.
        assert_eq!(around(&points, text(-60., 40.)).len(), 1);
        assert_eq!(around(&points, text(0., 40.)).len(), 1);
    }

    #[test]
    fn heads_stand_before_the_node_and_point_at_it() {
        let points = [at(0., 0.), at(0., 40.), at(60., 40.)];
        let heads: Vec<_> = arrow_heads(&points, [true, true], (8., 7.)).collect();
        assert_eq!(heads[0][0], at(0., 0.));
        assert!(heads[0][1..].iter().all(|p| p.y == 8. && p.x.abs() == 3.5), "{heads:?}");
        assert_eq!(heads[1][0], at(60., 40.));
        assert!(heads[1][1..].iter().all(|p| p.x == 52. && (p.y - 40.).abs() == 3.5), "{heads:?}");
        assert_eq!(arrow_heads(&points, [false, true], (8., 7.)).count(), 1);
        assert_eq!(arrow_heads(&points, [false, false], (8., 7.)).count(), 0);
    }

    #[test]
    fn short_pieces_stay_within_the_edge() {
        let lengths = [0., 0.01, 0.6, 1., 3., 8., 12., 40.];
        let inside = |p: At, w: f32, h: f32| {
            // An arrow head is wider than its line, by half of its width.
            assert!(p.x.is_finite() && p.y.is_finite(), "{p:?}");
            assert!((-3.6..=w + 3.6).contains(&p.x) && (-3.6..=h + 3.6).contains(&p.y), "{p:?} in {w} {h}");
        };
        for (a, b, c) in lengths.iter().flat_map(|a| lengths.iter().flat_map(move |b| lengths.map(|c| (*a, *b, c)))) {
            let all = [at(0., 0.), at(0., a), at(b, a), at(b, a + c)];
            for points in [&all[..], &all[..3], &all[..2]] {
                for ends in [[false, false], [false, true], [true, true]] {
                    let (start, steps) = line(points, ends.map(|head| if head { 7. } else { 0. }), 10.);
                    inside(start, b, a + c);
                    for step in steps {
                        let (Step::Straight(to) | Step::Bend { to, .. }) = step;
                        inside(to, b, a + c);
                    }
                    arrow_heads(points, ends, (8., 7.)).flatten().for_each(|p| inside(p, b, a + c));
                }
            }
        }
    }

    /// In a real gpui layout (as `a_figure_fits_the_narrowest_panel`), frame by frame.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_flowchart_is_as_high_as_its_width_makes_it_in_the_same_frame() {
        use std::collections::HashMap;

        use gpui::{Context, Render, WindowBounds, WindowOptions};

        use crate::drawing::flow_layout::tests::samples;
        use crate::editor::components::header_button;
        use crate::editor::figure::{Lang, code_box, figure_title};
        use crate::editor::markdown::MarkdownTextCache;

        type Seen = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;
        fn probe(seen: &Seen, key: String) -> impl IntoElement {
            let seen = seen.clone();
            let el = gpui::canvas(
                move |b, _, _| {
                    seen.borrow_mut().insert(key, b);
                },
                |_, _, _, _| {},
            );
            el.absolute().top_0().left_0().size_full()
        }
        struct Chat {
            width: f32,
            open: bool,
            flows: Vec<(&'static str, Arc<Flow>)>,
            texts: Rc<MarkdownTextCache>,
            seen: Seen,
        }
        impl Render for Chat {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.seen.borrow_mut().clear();
                self.texts.begin_frame("chat".into());
                let rows = self.flows.iter().enumerate().map(|(i, (name, flow))| {
                    self.texts.group.enter_row(i as u64);
                    let plot = self.texts.flow(name);
                    let button = header_button(*name, "전체 펼치기 ▾", false);
                    let button = button.relative().child(probe(&self.seen, format!("{name}/button")));
                    let drawing = flow_drawing(flow, plot, self.open, button);
                    let el = code_box(figure_title(Lang::Mermaid, false), div()).child(drawing);
                    div().relative().w_full().min_w_0().child(el).child(probe(&self.seen, format!("{name}/box")))
                });
                let chat = div().w(px(self.width)).flex().flex_col().gap_2().children(rows.collect::<Vec<_>>());
                let bubble = div().max_w(relative(0.88)).px_3().child(
                    div().relative().w_full().min_w_0().child(probe(&self.seen, "bubble".into())).child(flow_drawing(
                        &self.flows[0].1,
                        self.texts.flow("bubble"),
                        false,
                        div(),
                    )),
                );
                let bubble = div().w(px(760.)).flex().flex_col().items_end().child(bubble);
                let font = crate::editor::theme::UI_FONT;
                div().flex().flex_col().items_start().font_family(font).child(chat).child(bubble)
            }
        }

        let flows: Vec<_> = samples().into_iter().map(|(name, code)| (name, read(&code))).collect();
        let count = flows.len();
        let done: Rc<Cell<bool>> = Rc::default();
        let app = gpui::Application::with_platform(gpui_platform::current_platform(true));
        let ended = done.clone();
        app.run(move |cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1400.), px(9000.)));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: false,
                show: false,
                ..Default::default()
            };
            let (texts, seen): (Rc<MarkdownTextCache>, Seen) = Default::default();
            let chat =
                Chat { width: 340., open: false, flows: flows.clone(), texts: texts.clone(), seen: seen.clone() };
            let window = cx.open_window(options, |_, cx| cx.new(|_| chat));
            cx.spawn(async move |cx| {
                let window = window.await.unwrap();
                let layouts = |i: usize| {
                    texts.group.enter_row(i as u64);
                    let plot = texts.flow(flows[i].0);
                    let now = plot.now.borrow();
                    now.as_ref().unwrap().1.layout.get().cloned()
                };
                let height_of = |key: &str| f32::from(seen.borrow()[key].size.height);
                // Everything around the drawing: the header, the paddings, the borders and the note.
                let around = |i: usize| {
                    let (name, flow) = &flows[i];
                    height_of(&format!("{name}/box")) - height(flow, layouts(i).as_deref(), 340. - 26., false)
                };
                // The first frame came before the jobs could end: their places are there.
                assert!((0..count).all(|i| layouts(i).is_none()));
                let before: Vec<f32> = (0..count).map(around).collect();
                let sigs: Vec<u64> = (0..count).map(|i| texts.figures_sig(i as u64)).collect();
                assert!(sigs.iter().all(|sig| *sig == 0) && texts.drawn_sig() == 0);
                for _ in 0..500 {
                    if (0..count).all(|i| layouts(i).is_some()) {
                        break;
                    }
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                }
                // M7: the rows are to be measured again, before they are drawn again.
                let drawn = texts.drawn_sig();
                assert!((0..count).all(|i| texts.figures_sig(i as u64) != 0) && drawn != 0);
                // One job for the flowchart that is also in the bubble.
                assert_eq!(LAYOUTS.with_borrow(|layouts| layouts.made), count as u64);

                let mut heights = Vec::new();
                for (width, open) in [(340., false), (1200., false), (340., true), (340., false)] {
                    window
                        .update(cx, |chat, _, cx| {
                            (chat.width, chat.open) = (width, open);
                            cx.notify();
                        })
                        .unwrap();
                    // Exactly one frame.
                    cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx)).unwrap();
                    let mut folded = 0;
                    for (i, (name, flow)) in flows.iter().enumerate() {
                        let layout = layouts(i).unwrap();
                        let whole = seen.borrow()[&format!("{name}/box")];
                        // As wide as the panel, however wide the flowchart is.
                        assert_eq!(whole.size.width, px(width), "{name}");
                        // The box has 12 at both sides, and its border.
                        let view = flow_view::view(&layout, width - 26., BUTTON_ROW);
                        let drawing = height(flow, Some(&layout), width - 26., open);
                        assert!((f32::from(whole.size.height) - drawing - before[i]).abs() < 1.5, "{name} {width}");
                        let button = seen.borrow().get(&format!("{name}/button")).copied();
                        assert_eq!(button.is_some(), view.folds, "{name} {width}");
                        if let Some(button) = button {
                            folded += 1;
                            assert!(whole.contains(&button.origin) && whole.contains(&button.bottom_right()));
                            assert!((button.center().x - whole.center().x).abs() < px(1.), "in the middle");
                            let above = f32::from(button.top() - whole.top());
                            assert!(above > view.shown_height(open) + SCROLL_ROOM, "{name}: under the drawing");
                            assert_eq!(drawing, view.shown_height(open) + SCROLL_ROOM + BUTTON_ROW);
                            assert_eq!(view.shown_height(false), flow_view::MAX_HEIGHT);
                        }
                    }
                    assert!(folded > 0 && folded < count, "{width}: {folded}");
                    heights.push((0..count).map(|i| height_of(&format!("{}/box", flows[i].0))).collect::<Vec<_>>());
                }
                assert!(heights[0] != heights[1] && heights[0] != heights[2] && heights[0] == heights[3]);
                assert_eq!(texts.drawn_sig(), drawn, "nothing came since");
                let bubble = f32::from(seen.borrow()["bubble"].size.width);
                assert!((WISH..=760. * 0.88).contains(&bubble), "{bubble}");

                // At every size a text is in its node, as measured at the full one.
                window
                    .update(cx, |_, window, _| {
                        let font = gpui::font(crate::editor::theme::UI_FONT);
                        for (i, (name, _)) in flows.iter().enumerate() {
                            let layout = layouts(i).unwrap();
                            let texts = layout.edges.iter().filter_map(|e| e.text.as_ref()).chain(&layout.nodes);
                            for (block, scale) in texts.flat_map(|block| [1., 0.93, 0.8].map(|scale| (block, scale))) {
                                for text in &block.lines {
                                    let line = shape(text, &font, FS_BODY_SM * scale, TEXT, window);
                                    let room = block.rect.w * scale;
                                    assert!(f32::from(line.width) <= room, "{name} {scale}: {text} {room}");
                                }
                            }
                        }
                    })
                    .unwrap();
                ended.set(true);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert!(done.get(), "all of it ran");
    }
}
