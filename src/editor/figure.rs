//! Drawings in the chat (docs/drawing-spec.md 2, 5): the box a drawing is in, its scrollbar, and the
//! painting of a chart's [`Layout`]; flowcharts are painted in `flow`. What a code block shows is
//! decided in `crate::drawing::figure`, and `markdown.rs` puts the result among a message's other
//! blocks.
//!
//! The plot is one canvas. How high it is doesn't depend on its width, so it can ask for its height
//! before the width is known; it is laid out for real where the canvas gets its bounds, in the same
//! frame. A chart wider than that is painted moved to the side, with a scrollbar under it.

mod flow;

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, ContentMask, Div, Entity, Font, FontWeight, Hitbox, HitboxBehavior, Hsla, LineJoin,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, PathStyle, Pixels, Point, ScrollEvent,
    ShapedLine, StrokeOptions, Window, canvas, div, fill, point, prelude::*, px, relative, rgb, size,
};

use crate::drawing::chart::{Chart, Kind, NO_DATA, NO_VALUES};
use crate::drawing::chart_layout::{self, Bar, Layout, LegendEntry, MARKER, Rect, Role};
use crate::drawing::figure::{self, Cache, Lang, Read};
use crate::text_input::TextInput;
use crate::text_input::select::TextGroup;

pub use self::flow::{FlowPlot, flow_drawing};
use super::components::OneLine;
use super::theme::{
    ACCENT, AMBER, BLUE, BORDER, BORDER_STRONG, CODE_BG, CODE_HEADER_BG, FAINT, FS_BODY_SM, FS_META, GREEN, MUTED,
    PURPLE, TEXT, alpha,
};

/// Of the texts in a plot, which are `FS_META` high.
const LINE_HEIGHT: f32 = 16.;
/// Under every plot, so that the box is as high with a scrollbar as without.
const SCROLL_ROOM: f32 = 14.;
const SCROLLBAR: f32 = 6.;
const MIN_THUMB: f32 = 24.;
/// How wide a drawing would like to be, for a bubble that is only as wide as what is in it.
const WISH: f32 = 480.;
/// The colors of the series, in their order.
const SERIES: [u32; crate::drawing::chart::MAX_SERIES] = [ACCENT, BLUE, GREEN, PURPLE];

thread_local! {
    /// One for the app: whatever draws messages does it on the main thread.
    static FIGURES: RefCell<Cache> = RefCell::default();
}

/// Reads a drawing's block, once however often it is shown.
pub fn read(lang: Lang, code: &str, source_bytes: usize) -> Read {
    FIGURES.with_borrow_mut(|figures| figures.read(lang, code, source_bytes))
}

/// `text` with each drawing as its name and title, for a message shown folded.
pub fn fold_figures(text: &str) -> Cow<'_, str> {
    FIGURES.with_borrow_mut(|figures| figure::fold_figures(text, figures))
}

/// What the user opened: the drawings that show their source instead, by their block's key in the
/// message cache, and the long flowcharts that show their whole height, by another key. Each belongs
/// to one block of one card: the same drawing elsewhere stays as it is.
#[derive(Default)]
pub struct Sources {
    opened: HashMap<String, Source>,
    folded: Option<Folded>,
}

/// A flowchart was just folded: its row, and how much lower it is now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Folded {
    pub row: u64,
    pub by: f32,
}

struct Source {
    /// The feed row it is in (`RowId::num`).
    row: u64,
    /// What was opened. Another drawing can come to the same key, as in the next draft: it is drawn.
    written: String,
}

impl Sources {
    pub fn shows(&self, key: &str, written: &str) -> bool {
        self.opened.get(key).is_some_and(|source| source.written == written)
    }

    pub fn toggle(&mut self, key: &str, row: u64, written: &str) {
        if self.shows(key, written) {
            self.opened.remove(key);
        } else {
            self.opened.insert(key.into(), Source { row, written: written.into() });
        }
    }

    /// The next frame scrolls by it, so that the button that was pressed stays in view.
    pub fn folded(&mut self, row: u64, by: f32) {
        self.folded = Some(Folded { row, by });
    }

    pub fn take_folded(&mut self) -> Option<Folded> {
        self.folded.take()
    }

    /// A number for what is open in `row`, which its height depends on; 0 for nothing.
    pub fn sig(&self, row: u64) -> u64 {
        let open = self.opened.iter().filter(|(_, source)| source.row == row);
        // In any order.
        open.fold(0, |sig, (key, source)| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (key, &source.written).hash(&mut h);
            sig ^ h.finish()
        })
    }
}

/// What a plot keeps between frames.
#[derive(Default)]
pub struct Plot {
    pub scroll: Rc<Scroll>,
    laid: RefCell<Option<Laid>>,
}

/// How far a drawing wider than its place is scrolled, and the scrollbar for it.
#[derive(Default)]
pub struct Scroll {
    /// How far to the right the last frame showed it.
    offset: Cell<f32>,
    /// Where the user moved it. Until then it is where the drawing starts.
    moved: Cell<Option<f32>>,
    /// While the scrollbar is dragged: where on its thumb the mouse holds it.
    grab: Cell<Option<f32>>,
    /// Whether the last frame painted its scrollbar, and so follows the mouse.
    painted: Cell<bool>,
}

/// A drawing's scrollbar, ready to paint.
struct Scrollbar {
    /// How wide the drawing is.
    content: f32,
    drawing: Hitbox,
    /// Where the scrollbar can be pressed, when the drawing is wider than its place.
    track: Option<Hitbox>,
}

/// A layout and what it was made for.
struct Laid {
    chart: Rc<Chart>,
    width: f32,
    font: Font,
    layout: Rc<Layout>,
}

/// The box around a code block or a drawing: a header and what is under it.
pub fn code_box(title: impl IntoElement, buttons: impl IntoElement) -> Div {
    div()
        .w_full()
        .min_w_0()
        .rounded_lg()
        .overflow_hidden()
        .bg(rgb(CODE_BG))
        .border_1()
        .border_color(rgb(BORDER))
        .flex()
        .flex_col()
        .child(
            div()
                .px_3()
                .py_1()
                .bg(rgb(CODE_HEADER_BG))
                .border_b_1()
                .border_color(rgb(BORDER))
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(title)
                .child(buttons),
        )
}

/// A drawing's name in its box's header, and in its place there whether the search has a hit in the
/// source.
pub fn figure_title(lang: Lang, found: bool) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .text_size(px(FS_META))
        .text_color(rgb(MUTED))
        .child(div().flex_none().child(lang.name()))
        .when(found, |d| {
            d.child(
                div().flex_none().px_1().rounded_sm().bg(alpha(AMBER, 0x66)).text_color(rgb(TEXT)).child("검색어 포함"),
            )
        })
}

/// The buttons in a drawing's header. A press on them is no press on the drawing.
pub fn buttons(source: impl IntoElement, copy: impl IntoElement) -> Div {
    div()
        .flex_none()
        .flex()
        .gap_1()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(source)
        .child(copy)
}

/// Why a chart isn't drawn, over its code.
pub fn reason(why: String) -> Div {
    div()
        .w_full()
        .min_w_0()
        .px_3()
        .pt_2()
        .text_size(px(FS_BODY_SM))
        .line_height(relative(1.45))
        .text_color(rgb(MUTED))
        .child(why)
}

/// In place of a drawing whose block is still being written.
pub fn writing(lang: Lang) -> Div {
    let note = div().px_3().py_1p5().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child("그림 작성 중…");
    code_box(figure_title(lang, false), div()).child(note)
}

/// Makes the figure in `body` one piece of the messages' selection. `source` holds what is copied;
/// it is never painted.
pub fn selectable(body: impl IntoElement, source: Entity<TextInput>, group: &TextGroup) -> AnyElement {
    let (press, group, id) = (group.clone(), group.clone(), source.entity_id());
    let frame = canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| {
            group.painted(id, bounds.intersect(&window.content_mask().bounds));
            if group.has_selected(&source, window, cx) {
                // Over the box's own border, which is as wide.
                let round = window.rem_size() * 0.5;
                window.paint_quad(gpui::outline(bounds, rgb(ACCENT), Default::default()).corner_radii(round));
            }
        },
    );
    div()
        .relative()
        .w_full()
        .min_w_0()
        .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, window, cx| press.press_figure(id, e, window, cx))
        .child(body)
        .child(frame.absolute().top_0().left_0().size_full())
        .into_any_element()
}

/// The chart itself: title, legend and plot. Nothing in it can be clicked but the scrollbar.
pub fn drawing(chart: &Rc<Chart>, plot: Rc<Plot>) -> Div {
    let title = div()
        .w_full()
        .min_w_0()
        .text_size(px(FS_BODY_SM))
        .line_height(relative(1.45))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(TEXT))
        .child(chart.title.clone());
    let body = div().w_full().min_w_0().px_3().pt_2p5().flex().flex_col().gap_2().child(title);
    // Only for its height and the legend, which are the same at any width.
    let any = chart_layout::Font { width: &|_| 0., line_height: LINE_HEIGHT };
    let Some(Layout { height, legend, .. }) = chart_layout::layout(chart, 0., any) else {
        return body.pb_2p5().child(div().text_size(px(FS_BODY_SM)).text_color(rgb(MUTED)).child(NO_VALUES));
    };
    body.when(!legend.is_empty(), |d| {
        d.child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_x_3()
                .gap_y_1()
                .children(legend.into_iter().map(|entry| legend_entry(entry, chart.kind))),
        )
    })
    .child(div().w_full().min_w_0().child(div().w(px(WISH)).max_w_full()).child(plot_canvas(
        chart.clone(),
        plot,
        height,
    )))
}

fn legend_entry(entry: LegendEntry, kind: Kind) -> Div {
    let LegendEntry { series, name, empty } = entry;
    let swatch = canvas(
        |_, _, _| (),
        move |b, (), window, _| match kind {
            Kind::Line => {
                let bar = Bounds::new(point(b.left(), b.center().y - px(1.)), size(b.size.width, px(2.)));
                window.paint_quad(fill(bar, color(series)));
                paint_shape(window, series, b.center(), MARKER, color(series));
            }
            _ => {
                let square = Bounds::centered_at(b.center(), size(px(9.), px(9.)));
                window.paint_quad(fill(square, color(series)).corner_radii(px(2.)));
            }
        },
    );
    div()
        .max_w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap_1p5()
        .text_size(px(FS_META))
        .text_color(rgb(MUTED))
        .child(div().flex_none().child(swatch.w(px(if kind == Kind::Line { 18. } else { 9. })).h(px(12.))))
        .child(div().min_w_0().one_line().child(name))
        .when(empty, |d| d.child(div().flex_none().text_color(rgb(FAINT)).child(NO_DATA)))
}

fn color(series: usize) -> Hsla {
    rgb(SERIES[series % SERIES.len()]).into()
}

/// The plot, ready to paint.
struct Ready {
    layout: Rc<Layout>,
    texts: Vec<ShapedLine>,
    bar: Scrollbar,
}

fn plot_canvas(chart: Rc<Chart>, plot: Rc<Plot>, height: f32) -> impl IntoElement {
    let kind = chart.kind;
    let painted = plot.scroll.clone();
    let el = canvas(
        move |bounds, window, _| {
            let layout = plot.lay_out(&chart, f32::from(bounds.size.width), window);
            let texts = layout.texts.iter().map(|text| shape(&text.text, text_color(text.role), window)).collect();
            let bar = plot.scroll.prepaint(layout.width, 0., bounds, window);
            Ready { layout, texts, bar }
        },
        move |bounds, ready, window, cx| {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                let origin = bounds.origin - point(px(painted.offset.get()), px(0.));
                paint_layout(&ready.layout, kind, origin, window);
                for (text, line) in ready.layout.texts.iter().zip(&ready.texts) {
                    let at = origin + point(px(text.area.x), px(text.area.y));
                    line.paint(at, px(LINE_HEIGHT), gpui::TextAlign::Left, None, window, cx).ok();
                }
                painted.paint(ready.bar, bounds, window);
            });
        },
    );
    el.w_full().h(px(height + SCROLL_ROOM)).text_size(px(FS_META))
}

fn text_color(role: Role) -> Hsla {
    rgb(if role == Role::Value { TEXT } else { MUTED }).into()
}

/// `text` as a plot has it, in the font around the plot.
fn shape(text: &str, color: Hsla, window: &Window) -> ShapedLine {
    let run = gpui::TextRun { color, ..window.text_style().to_run(text.len()) };
    window.text_system().shape_line(text.to_string().into(), px(FS_META), &[run], None)
}

impl Plot {
    /// The layout for a place `width` wide, made anew only when something it depends on changed.
    fn lay_out(&self, chart: &Rc<Chart>, width: f32, window: &Window) -> Rc<Layout> {
        let font = window.text_style().font();
        let mut laid = self.laid.borrow_mut();
        if let Some(laid) = &*laid
            && Rc::ptr_eq(&laid.chart, chart)
            && laid.width == width
            && laid.font == font
        {
            return laid.layout.clone();
        }
        let measure = |text: &str| f32::from(shape(text, gpui::black(), window).width);
        let how = chart_layout::Font { width: &measure, line_height: LINE_HEIGHT };
        let layout = Rc::new(chart_layout::layout(chart, width, how).unwrap_or_default());
        *laid = Some(Laid { chart: chart.clone(), width, font, layout: layout.clone() });
        layout
    }
}

impl Scroll {
    /// Before each frame. A scrollbar that the last one did not paint (scrolled out of view) could
    /// miss the mouse up: still held, it would take a later drag, as of a text selection.
    pub fn begin_frame(&self) {
        if !self.painted.replace(false) {
            self.grab.set(None);
        }
    }

    /// Goes to where the user moved it, or to `first` until then. `content`: how wide the drawing
    /// is; `bounds`: its place, with [`SCROLL_ROOM`] at the bottom.
    fn prepaint(&self, content: f32, first: f32, bounds: Bounds<Pixels>, window: &mut Window) -> Scrollbar {
        let max = content - f32::from(bounds.size.width);
        self.go_to(first, max);
        let drawing = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let track = (max > 0.5).then(|| {
            let top = bounds.bottom() - px(SCROLL_ROOM);
            let track = Bounds::from_corners(point(bounds.left(), top), bounds.bottom_right());
            window.insert_hitbox(track, HitboxBehavior::Normal)
        });
        Scrollbar { content, drawing, track }
    }

    fn go_to(&self, first: f32, max: f32) {
        self.offset.set(self.moved.get().unwrap_or(first).clamp(0., max.max(0.)));
    }

    /// Paints the scrollbar and follows it, Shift+wheel (which comes as a sideways one on every
    /// platform) and the sideways wheel. An up and down wheel is left to the chat.
    fn paint(self: &Rc<Self>, bar: Scrollbar, bounds: Bounds<Pixels>, window: &mut Window) {
        let Scrollbar { content, drawing, track: Some(track) } = bar else { return };
        self.painted.set(true);
        let view = f32::from(bounds.size.width);
        let (start, len) = thumb(view, content, self.offset.get());
        let top = bounds.bottom() - px((SCROLL_ROOM + SCROLLBAR) / 2.);
        let bar =
            |start: f32, len: f32| Bounds::new(point(bounds.left() + px(start), top), size(px(len), px(SCROLLBAR)));
        let round = px(SCROLLBAR / 2.);
        window.paint_quad(fill(bar(0., view), alpha(BORDER, 0x66)).corner_radii(round));
        let held = self.grab.get().is_some();
        window.paint_quad(fill(bar(start, len), rgb(if held { MUTED } else { BORDER_STRONG })).corner_radii(round));

        let this = self.clone();
        window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
            if !phase.bubble() || !drawing.should_handle_scroll(window) {
                return;
            }
            let delta = e.delta.pixel_delta(window.line_height());
            if sideways(delta) {
                this.scroll_to(this.offset.get() - f32::from(delta.x), content - view, window);
                // A list around it would take it for its own, at the end of the drawing too.
                cx.stop_propagation();
            }
        });
        let left = bounds.left();
        let this = self.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if !phase.bubble() || e.button != MouseButton::Left || !track.is_hovered(window) {
                return;
            }
            let at = f32::from(e.position.x - left);
            // Beside the thumb: its middle comes there.
            let grab = if (start..start + len).contains(&at) { at - start } else { len / 2. };
            this.grab.set(Some(grab));
            this.scroll_to(offset_at(view, content, at - grab), content - view, window);
            window.refresh();
            cx.stop_propagation();
        });
        // Registered whether it is held or not: a move can come before the next frame.
        let this = self.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            let Some(grab) = this.grab.get().filter(|_| phase.capture()) else { return };
            if e.pressed_button == Some(MouseButton::Left) {
                let at = f32::from(e.position.x - left);
                this.scroll_to(offset_at(view, content, at - grab), content - view, window);
                cx.stop_propagation();
            } else {
                // Released outside the window.
                this.grab.set(None);
                window.refresh();
            }
        });
        let this = self.clone();
        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, cx| {
            if phase.capture() && e.button == MouseButton::Left && this.grab.take().is_some() {
                window.refresh();
                cx.stop_propagation();
            }
        });
    }

    fn scroll_to(&self, offset: f32, max: f32, window: &mut Window) {
        let offset = offset.clamp(0., max.max(0.));
        self.moved.set(Some(offset));
        if self.offset.replace(offset) != offset {
            window.refresh();
        }
    }
}

/// Whether a wheel's step goes more to the side than up or down.
fn sideways(delta: Point<Pixels>) -> bool {
    delta.x.abs() > delta.y.abs()
}

/// Where the scrollbar's thumb starts and how long it is, in a `view` of a wider `content`.
fn thumb(view: f32, content: f32, offset: f32) -> (f32, f32) {
    let len = (view * view / content).max(MIN_THUMB).min(view);
    (offset / (content - view) * (view - len), len)
}

/// How far `content` is scrolled when its thumb starts at `start`; past the ends as it is.
fn offset_at(view: f32, content: f32, start: f32) -> f32 {
    let (_, len) = thumb(view, content, 0.);
    if view > len { start / (view - len) * (content - view) } else { 0. }
}

/// All but the texts.
fn paint_layout(layout: &Layout, kind: Kind, origin: Point<Pixels>, window: &mut Window) {
    let at = |p: chart_layout::Point| origin + point(px(p.x), px(p.y));
    let area = |r: Rect| Bounds::new(origin + point(px(r.x), px(r.y)), size(px(r.w), px(r.h)));
    let grid = |window: &mut Window, zero: bool| {
        for line in layout.grid.iter().filter(|line| line.zero == zero) {
            let color = if zero { rgb(BORDER_STRONG) } else { alpha(BORDER, 0x99) };
            window.paint_quad(fill(
                Bounds::from_corners(at(line.from), at(line.to) + thickness(line.from, line.to)),
                color,
            ));
        }
    };
    grid(window, false);
    let zero = layout.grid.iter().find(|line| line.zero).map(|line| line.from);
    for bar in &layout.bars {
        let shape = bar_shape(bar, kind, zero, layout.bars.iter().any(|b| b.series > 0));
        window.paint_quad(fill(area(shape.area), color(bar.series)).corner_radii(shape.round.map(|r| px(*r))));
    }
    // Over the bars, which all stand on it.
    grid(window, true);
    for line in &layout.lines {
        let round = StrokeOptions { line_width: 2., line_join: LineJoin::Round, ..Default::default() };
        let mut path = PathBuilder::stroke(px(2.)).with_style(PathStyle::Stroke(round));
        path.move_to(at(line.points[0]));
        line.points[1..].iter().for_each(|p| path.line_to(at(*p)));
        if let Ok(path) = path.build() {
            window.paint_path(path, color(line.series));
        }
    }
    // A value can lie over a bar or a line of any color.
    for text in layout.texts.iter().filter(|text| text.role == Role::Value) {
        let Rect { x, y, w, h } = text.area;
        let back = area(Rect { x: x - 2., y: y + 1., w: w + 4., h: h - 2. });
        window.paint_quad(fill(back, alpha(CODE_BG, 0xc4)).corner_radii(px(3.)));
    }
    for marker in &layout.markers {
        paint_marker(window, marker.series, at(marker.at));
    }
}

/// One pixel across a grid line that goes from `from` to `to`.
fn thickness(from: chart_layout::Point, to: chart_layout::Point) -> Point<Pixels> {
    if from.y == to.y { point(px(0.), px(1.)) } else { point(px(1.), px(0.)) }
}

struct BarShape {
    area: Rect,
    round: gpui::Corners<f32>,
}

/// A bar as it is painted: apart from its neighbours in a group, seen however small its value, and
/// round only at the end that isn't on 0.
fn bar_shape(bar: &Bar, kind: Kind, zero: Option<chart_layout::Point>, grouped: bool) -> BarShape {
    let mut area = bar.area;
    let lying = kind == Kind::HBar;
    let thick = if lying { area.h } else { area.w };
    if grouped {
        let gap = if thick < 10. { 1. } else { 2. };
        if lying {
            (area.y, area.h) = (area.y + gap / 2., area.h - gap);
        } else {
            (area.x, area.w) = (area.x + gap / 2., area.w - gap);
        }
    }
    let zero = zero.unwrap_or(chart_layout::Point { x: 0., y: 0. });
    // Which side of 0 it is on.
    let positive = if lying { area.right() > zero.x + 0.01 } else { area.y < zero.y - 0.01 };
    let len = if lying { &mut area.w } else { &mut area.h };
    if *len > 0. && *len < 1. {
        let more = 1. - *len;
        *len = 1.;
        match (lying, positive) {
            (true, false) => area.x -= more,
            (false, true) => area.y -= more,
            _ => {}
        }
    }
    let r = 3f32.min(thick / 3.).min(if lying { area.w } else { area.h });
    let (near, far) = if positive { (0., r) } else { (r, 0.) };
    let round = match lying {
        true => gpui::Corners { top_left: near, bottom_left: near, top_right: far, bottom_right: far },
        false => gpui::Corners { top_left: far, top_right: far, bottom_left: near, bottom_right: near },
    };
    BarShape { area, round }
}

/// A point of a line, on a ring of the box's color that keeps it apart from lines behind it.
fn paint_marker(window: &mut Window, series: usize, at: Point<Pixels>) {
    paint_shape(window, series, at, MARKER + 1.5, rgb(CODE_BG).into());
    paint_shape(window, series, at, MARKER, color(series));
}

/// The shape of the points of `series`: a circle, a square, a triangle or a diamond.
fn paint_shape(window: &mut Window, series: usize, at: Point<Pixels>, r: f32, color: Hsla) {
    let corners: &[(f32, f32)] = match series % SERIES.len() {
        0 => {
            let circle = Bounds::centered_at(at, size(px(2. * r), px(2. * r)));
            return window.paint_quad(fill(circle, color).corner_radii(px(r)));
        }
        1 => {
            // As large to the eye as the circle.
            let side = px(2. * r - 1.);
            return window.paint_quad(fill(Bounds::centered_at(at, size(side, side)), color));
        }
        2 => &[(0., -1.), (1., 0.8), (-1., 0.8)],
        _ => &[(0., -1.1), (1.1, 0.), (0., 1.1), (-1.1, 0.)],
    };
    let points: Vec<_> = corners.iter().map(|(x, y)| at + point(px(x * r), px(y * r))).collect();
    let mut path = PathBuilder::fill();
    path.add_polygon(&points, true);
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::drawing::chart_layout::Point as At;

    #[test]
    fn a_source_is_open_in_one_card_and_for_one_chart() {
        let (chart, other) = ("```chart\n{}\n```", "```chart\n[]\n```");
        let mut sources = Sources::default();
        sources.toggle("msg-1-block-0", 1, chart);
        assert!(sources.shows("msg-1-block-0", chart));
        // The same chart in another card, and again in the same one.
        assert!(!sources.shows("msg-2-block-0", chart) && !sources.shows("msg-1-block-2", chart));
        assert_eq!((sources.sig(1) != 0, sources.sig(2)), (true, 0));
        // Another chart came to the same place, as in the next draft: drawn until it is opened.
        assert!(!sources.shows("msg-1-block-0", other));
        let before = sources.sig(1);
        sources.toggle("msg-1-block-0", 1, other);
        assert!(sources.shows("msg-1-block-0", other) && sources.sig(1) != before);
        sources.toggle("msg-1-block-0", 1, other);
        assert_eq!((sources.shows("msg-1-block-0", other), sources.sig(1)), (false, 0));
    }

    #[test]
    fn only_a_wheel_that_goes_to_the_side_moves_a_plot() {
        for (x, y, moves) in [(0., 30., false), (30., 0., true), (-30., 4., true), (4., -30., false), (0., 0., false)] {
            assert_eq!(sideways(point(px(x), px(y))), moves, "{x} {y}");
        }
    }

    #[test]
    fn a_drawing_is_at_its_start_until_it_is_moved_and_keeps_where_it_was_moved_to() {
        let scroll = Scroll::default();
        let at = |first: f32, max: f32| {
            scroll.go_to(first, max);
            scroll.offset.get()
        };
        // Another width of the panel has another start.
        assert_eq!([at(120., 400.), at(90., 300.), at(0., 0.), at(120., 400.)], [120., 90., 0., 120.]);
        scroll.moved.set(Some(250.));
        assert_eq!([at(120., 400.), at(90., 300.)], [250., 250.]);
        // Never past the end, also when all of it is there; and back again.
        assert_eq!([at(120., 200.), at(0., -80.), at(120., 400.)], [200., 0., 250.]);
        // Moved to the very start is moved too.
        scroll.moved.set(Some(0.));
        assert_eq!(at(120., 400.), 0.);
    }

    #[test]
    fn a_plot_out_of_view_is_not_held_any_more() {
        let plot = Scroll::default();
        plot.painted.set(true);
        plot.grab.set(Some(3.));
        // Each move of a drag paints it again.
        for _ in 0..3 {
            plot.begin_frame();
            assert_eq!(plot.grab.get(), Some(3.));
            plot.painted.set(true);
        }
        // This frame does not paint it, so the next one starts without the hold.
        plot.begin_frame();
        plot.begin_frame();
        assert_eq!(plot.grab.get(), None);
    }

    #[test]
    fn the_thumb_goes_from_end_to_end_and_can_always_be_held() {
        for (view, content) in [(300., 301.), (300., 600.), (300., 9000.), (20., 400.)] {
            let (start, len) = thumb(view, content, 0.);
            assert!(start == 0. && len >= MIN_THUMB.min(view) && len <= view, "{view} {content}: {len}");
            let (end, _) = thumb(view, content, content - view);
            assert!((end + len - view).abs() < 0.01, "{view} {content}");
            // Dragging it there scrolls there.
            for part in [0., 0.3, 1.] {
                let offset = (content - view) * part;
                let (start, len) = thumb(view, content, offset);
                let back = offset_at(view, content, start);
                assert!((back - offset).abs() < 0.1 || len == view, "{view} {content} {part}: {back}");
            }
        }
    }

    #[test]
    fn a_bar_is_seen_kept_apart_and_round_at_its_end() {
        let bar = |x, y, w, h| Bar { series: 0, area: Rect { x, y, w, h } };
        let zero = |x, y| Some(At { x, y });
        // Up, down, right, left; 0 is at 100.
        for (kind, bar, round) in [
            (Kind::Bar, bar(10., 40., 20., 60.), [true, true, false, false]),
            (Kind::Bar, bar(10., 100., 20., 60.), [false, false, true, true]),
            (Kind::HBar, bar(100., 10., 60., 20.), [false, true, true, false]),
            (Kind::HBar, bar(40., 10., 60., 20.), [true, false, false, true]),
        ] {
            let shape = bar_shape(&bar, kind, zero(100., 100.), false);
            let r = &shape.round;
            let found = [r.top_left, r.top_right, r.bottom_right, r.bottom_left].map(|r| r > 0.);
            assert_eq!((shape.area, found), (bar.area, round), "{bar:?}");
        }
        // Next to others it is thinner, at the same middle, and not longer.
        let shape = bar_shape(&bar(10., 40., 6., 60.), Kind::Bar, zero(0., 100.), true);
        assert_eq!(shape.area, Rect { x: 10.5, y: 40., w: 5., h: 60. });
        // A tiny value still shows, on its side of 0. One of 0 has no bar.
        let tiny = bar_shape(&bar(10., 99.9, 6., 0.1), Kind::Bar, zero(0., 100.), false).area;
        assert!(tiny.h == 1. && (tiny.bottom() - 100.).abs() < 0.001, "{tiny:?}");
        let tiny = bar_shape(&bar(99.9, 10., 0.1, 10.), Kind::HBar, zero(100., 0.), false).area;
        assert!(tiny.w == 1. && (tiny.right() - 100.).abs() < 0.001, "{tiny:?}");
        assert_eq!(bar_shape(&bar(10., 100., 6., 0.), Kind::Bar, zero(0., 100.), false).area.h, 0.);
    }

    /// In a real gpui layout (the headless platform, as `update_check.rs` does), in a chat of the
    /// narrowest panel: a drawing's header, a long reason and a plot too wide for it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_figure_fits_the_narrowest_panel() {
        use gpui::{Context, Render, SharedString, WindowBounds, WindowOptions};

        use crate::editor::components::{copy_button, header_button};
        use crate::text_input::select::Piece;

        type Seen = Rc<RefCell<HashMap<String, Bounds<Pixels>>>>;
        /// Records the bounds of the element it is put in (absolute, so it takes no room).
        fn probe(seen: &Seen, key: String) -> impl IntoElement {
            let seen = seen.clone();
            canvas(
                move |b, _, _| {
                    seen.borrow_mut().insert(key, b);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        }
        type Build = dyn Fn(&mut Context<Chat>) -> AnyElement;
        struct Chat(Box<Build>);
        impl Render for Chat {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                (self.0)(cx)
            }
        }

        let chart = |kind: &str, title: &str, x: usize, series: usize, value: &str, name: &str| {
            let x_names = (0..x).map(|i| format!("\"{i}월\"")).collect::<Vec<_>>().join(",");
            let values = vec![value; x].join(",");
            let series = (0..series).map(|s| format!(r#"{{"name":"{s}{name}","values":[{values}]}}"#));
            let series = series.collect::<Vec<_>>().join(",");
            let code = format!(r#"{{"type":"{kind}","title":"{title}","x":[{x_names}],"series":[{series}]}}"#);
            Rc::new(crate::drawing::chart::read(&code, code.len()).unwrap())
        };
        let charts = [
            ("small", chart("bar", "제목", 2, 2, "3", "")),
            ("wide", chart("bar", "제목", 15, 4, "3", "")),
            ("lying", chart("hbar", "제목", 3, 2, "3", "")),
            ("long", chart("line", &"가".repeat(100), 3, 4, "1e15", &"나".repeat(39))),
            ("empty", chart("line", "제목", 3, 2, "null", "")),
        ];
        const REASON: &str = "2번째 줄 81번째 글자: 이 패널보다 훨씬 긴 이유는 잘리지 않고 다음 줄로 넘어가야 \
                              끝까지 읽을 수 있어요 (colorOfTheBarsInThisVeryLongFieldName)";
        const WIDTH: f32 = 340.;
        let seen: Seen = Rc::default();
        let build = {
            let seen = seen.clone();
            move |cx: &mut Context<Chat>| {
                let group = TextGroup::default();
                let framed = |key: &str, chart: &Rc<Chart>, found: bool, cx: &mut Context<Chat>| {
                    let id = |part: &str| SharedString::from(format!("{key}-{part}"));
                    let title = figure_title(Lang::Chart, found).relative().child(probe(&seen, format!("{key}/title")));
                    let buttons = buttons(
                        header_button(id("source"), "원문 보기", false)
                            .relative()
                            .child(probe(&seen, format!("{key}/source"))),
                        header_button(id("copy"), "원문 복사", false)
                            .relative()
                            .child(probe(&seen, format!("{key}/copy"))),
                    );
                    let source = cx.new(|cx| TextInput::read_only_styled(cx, "source", Vec::new()).in_group(&group));
                    group.add(&source, Piece::Figure);
                    let drawn = drawing(chart, Rc::default()).relative().child(probe(&seen, format!("{key}/drawing")));
                    let el = selectable(code_box(title, buttons).child(drawn), source, &group);
                    div().relative().w_full().min_w_0().child(el).child(probe(&seen, format!("{key}/box")))
                };
                let mut rows = Vec::new();
                for (name, chart) in &charts {
                    for found in [false, true] {
                        rows.push(framed(&format!("{name}/{found}"), chart, found, cx));
                    }
                }
                for (key, why) in [("short", "짧은 이유"), ("reason", REASON)] {
                    let copy = copy_button(key, false).relative().child(probe(&seen, format!("{key}/copy")));
                    let why = reason(why.into()).relative().child(probe(&seen, format!("{key}/reason")));
                    let el = code_box("chart", copy).child(why).child("{}");
                    rows.push(div().relative().w_full().min_w_0().child(el).child(probe(&seen, format!("{key}/box"))));
                }
                rows.push(
                    div().relative().w_full().child(writing(Lang::Chart)).child(probe(&seen, "writing/box".into())),
                );
                let chat = div().w(px(WIDTH)).flex().flex_col().gap_2().children(rows);
                // A bubble as wide as what is in it, in a narrow and in a wide chat.
                let bubbles = [WIDTH, 760.].map(|w| {
                    let el = framed(&format!("bubble{w}"), &charts[0].1, false, cx);
                    let bubble = div().max_w(relative(0.88)).px_3().child(el);
                    div().w(px(w)).flex().flex_col().items_end().child(bubble)
                });
                let font = super::super::theme::UI_FONT;
                div().flex().flex_col().items_start().font_family(font).child(chat).children(bubbles).into_any_element()
            }
        };

        let opened: Rc<RefCell<Option<String>>> = Rc::default();
        let app = gpui::Application::with_platform(gpui_platform::current_platform(true));
        let result = opened.clone();
        app.run(move |cx| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1000.), px(8000.)));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                focus: false,
                show: false,
                ..Default::default()
            };
            // Opening draws the window once: the probes have their bounds by then.
            let task = cx.open_window(options, move |_, cx| cx.new(|_| Chat(Box::new(build))));
            cx.spawn(async move |cx| {
                *result.borrow_mut() = Some(match task.await {
                    Ok(_) => "opened".into(),
                    Err(e) => format!("{e:#}"),
                });
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
        assert_eq!(opened.borrow().as_deref(), Some("opened"));

        let seen = seen.borrow();
        let at = |key: &str| *seen.get(key).unwrap_or_else(|| panic!("no {key}"));
        let inside = |part: &str, whole: &str| {
            let (p, w) = (at(part), at(whole));
            assert!(p.left() >= w.left() && p.right() <= w.right(), "{part} {p:?} goes over {whole} {w:?}");
            assert!(p.top() >= w.top() && p.bottom() <= w.bottom(), "{part} {p:?} goes over {whole} {w:?}");
        };
        for name in ["small", "wide", "lying", "long", "empty"] {
            for key in [format!("{name}/false"), format!("{name}/true")] {
                let whole = format!("{key}/box");
                assert_eq!(at(&whole).size.width, px(WIDTH), "{key}");
                for part in ["title", "source", "copy", "drawing"] {
                    inside(&format!("{key}/{part}"), &whole);
                }
                assert!(at(&format!("{key}/title")).right() <= at(&format!("{key}/source")).left(), "{key}");
            }
            // The search's mark takes no height, and moves nothing.
            let part = |found: bool, part: &str| at(&format!("{name}/{found}/{part}")).size;
            assert_eq!(part(false, "box"), part(true, "box"), "{name}");
            assert_eq!(part(false, "drawing"), part(true, "drawing"), "{name}");
            assert!(part(false, "title").width < part(true, "title").width, "{name}");
        }
        let height = |key: &str| f32::from(at(key).size.height);
        // A title of 100 letters and four long names wrap: they make the box higher, not wider.
        assert!(height("long/false/drawing") > height("small/false/drawing") + 80.);
        assert!(height("empty/false/drawing") < 80.);
        inside("reason/reason", "reason/box");
        inside("reason/copy", "reason/box");
        assert_eq!(at("reason/box").size.width, px(WIDTH));
        assert!(height("reason/reason") > height("short/reason") * 2., "wraps");
        assert!(height("writing/box") < 70.);
        // Not squeezed to its buttons, nor wider than the bubble may be.
        let wide = |w: f32| f32::from(at(&format!("bubble{w}/box")).size.width);
        assert!(wide(WIDTH) > WIDTH * 0.88 - 30. && wide(WIDTH) <= WIDTH * 0.88, "{}", wide(WIDTH));
        assert!(wide(760.) >= WISH && wide(760.) <= 760. * 0.88, "{}", wide(760.));
    }
}
