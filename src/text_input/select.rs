//! Selecting across read-only texts. Every paragraph, list item, code block and table cell of the
//! log is its own [`TextInput`]; a [`TextGroup`] lets a drag run from one into the next, and copies
//! what it covers as one text.

use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Instant};

use gpui::{AnyElement, EntityId, WeakEntity, canvas, prelude::*};

use super::{
    App, Bounds, ClipboardItem, Copy, DispatchPhase, Entity, FocusHandle, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, SelectAll, TextInput, Window, div, px,
};

/// What a text is in its document: decides how it is joined to its neighbours when copied, and
/// whether part of it can be selected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Piece {
    /// A paragraph, heading or code block.
    #[default]
    Block,
    /// A list item, with its indent and marker.
    Item(String),
    /// A table cell in this row of the table.
    Cell(usize),
    /// A drawing. Its text is the source it was written as and is never painted, so a selection
    /// that touches the drawing has all of it. Whoever paints it reports it with
    /// [`TextGroup::painted`] and starts a selection with [`TextGroup::press_figure`].
    Figure,
}

struct Member {
    view: WeakEntity<TextInput>,
    row: u64,
    nth: usize,
    piece: Piece,
}

/// A byte offset in one of the texts.
type Spot = (EntityId, usize);

#[derive(Clone, Copy)]
pub(super) struct LinkDrag {
    origin: Point<Pixels>,
    pub exceeded: bool,
}

impl LinkDrag {
    pub fn new(origin: Point<Pixels>) -> Self {
        Self { origin, exceeded: false }
    }

    pub fn advance(&mut self, at: Point<Pixels>) -> bool {
        self.exceeded |= (at - self.origin).magnitude() > 4.;
        self.exceeded
    }
}

fn drag_can_select(drag: &mut Option<LinkDrag>, at: Point<Pixels>) -> bool {
    drag.as_mut().is_none_or(|drag| drag.advance(at))
}

#[derive(Default)]
struct State {
    /// Holds the keyboard focus for the whole group, so Ctrl+C works even after the text the drag
    /// started in has scrolled away.
    focus: Option<FocusHandle>,
    /// The rows in reading order, by the id the owner gives them.
    rows: HashMap<u64, usize>,
    /// Where the next text goes: its row and how many texts that row has so far.
    row: u64,
    nth: usize,
    members: HashMap<EntityId, Member>,
    /// What is on screen this frame.
    painted: Vec<(EntityId, Bounds<Pixels>)>,
    anchor: Option<Spot>,
    head: Option<Spot>,
    dragging: bool,
    link_drag: Option<LinkDrag>,
    press_owner: Option<EntityId>,
    /// When the drag last scrolled the texts by itself.
    scrolled_at: Option<Instant>,
}

impl State {
    fn order(&self, id: EntityId) -> Option<(usize, usize)> {
        let m = self.members.get(&id)?;
        Some((if self.rows.is_empty() { 0 } else { *self.rows.get(&m.row)? }, m.nth))
    }

    /// The live texts in reading order.
    fn ordered(&self) -> Vec<((usize, usize), EntityId, Entity<TextInput>)> {
        let mut all: Vec<_> =
            self.members.iter().filter_map(|(id, m)| Some((self.order(*id)?, *id, m.view.upgrade()?))).collect();
        all.sort_by_key(|(order, ..)| *order);
        all
    }
}

#[derive(Clone, Default)]
pub struct TextGroup(Rc<RefCell<State>>);

impl TextGroup {
    /// Forgets the texts and the selection: something else is shown now.
    pub fn reset(&self) {
        let mut s = self.0.borrow_mut();
        let focus = s.focus.take();
        *s = State { focus, ..State::default() };
    }

    pub fn begin_frame(&self) {
        let mut s = self.0.borrow_mut();
        s.painted.clear();
        s.rows.clear();
        (s.row, s.nth) = (0, 0);
        if s.members.len() > 4000 {
            s.members.retain(|_, m| m.view.upgrade().is_some());
        }
    }

    /// The rows of a lazily drawn list, top to bottom.
    pub fn set_rows(&self, rows: impl Iterator<Item = u64>) {
        self.0.borrow_mut().rows = rows.enumerate().map(|(i, id)| (id, i)).collect();
    }

    /// Texts added from here on belong to row `id`.
    pub fn enter_row(&self, id: u64) {
        let mut s = self.0.borrow_mut();
        (s.row, s.nth) = (id, 0);
    }

    /// Puts `view` next in the current row.
    pub fn add(&self, view: &Entity<TextInput>, piece: Piece) {
        let mut s = self.0.borrow_mut();
        let (row, nth) = (s.row, s.nth);
        s.nth += 1;
        s.members.insert(view.entity_id(), Member { view: view.downgrade(), row, nth, piece });
    }

    fn focus_handle(&self, cx: &mut App) -> FocusHandle {
        self.0.borrow_mut().focus.get_or_insert_with(|| cx.focus_handle()).clone()
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle(cx), cx);
    }

    pub(super) fn is_focused(&self, window: &Window) -> bool {
        self.0.borrow().focus.as_ref().is_some_and(|f| f.is_focused(window))
    }

    /// The row the texts are being added to.
    pub(crate) fn row(&self) -> u64 {
        self.0.borrow().row
    }

    pub(crate) fn painted(&self, id: EntityId, visible: Bounds<Pixels>) {
        if visible.size.width > px(0.) && visible.size.height > px(0.) {
            self.0.borrow_mut().painted.push((id, visible));
        }
    }

    /// The mouse went down in `id` at offset `ix`; with Shift it moves the end of the selection.
    pub(super) fn press(&self, id: EntityId, ix: usize, shift: bool, link_origin: Option<Point<Pixels>>, cx: &mut App) {
        {
            let mut s = self.0.borrow_mut();
            if !(shift && s.anchor.is_some_and(|(a, _)| s.order(a).is_some())) {
                s.anchor = Some((id, ix));
            }
            s.head = Some((id, ix));
            s.dragging = true;
            s.link_drag = link_origin.map(LinkDrag::new);
            s.press_owner = Some(id);
        }
        self.apply(cx);
        // Redraw even if nothing got selected yet: the drag is followed from the next frame on.
        cx.notify(id);
    }

    /// The mouse went down on the drawing `id` stands for. A click selects nothing: the drawing is
    /// taken once the mouse has moved a little, as with a link.
    pub(crate) fn press_figure(&self, id: EntityId, event: &MouseDownEvent, window: &mut Window, cx: &mut App) {
        self.focus(window, cx);
        // With Shift another place than a plain press, so that the two make a selection.
        let (shift, at) = (event.modifiers.shift, event.position);
        let group = self.clone();
        cx.defer(move |cx| group.press(id, usize::from(shift), shift, Some(at), cx));
        cx.stop_propagation();
    }

    /// Whether the drawing `view` stands for is selected, as far as that shows.
    pub(crate) fn has_selected(&self, view: &Entity<TextInput>, window: &Window, cx: &App) -> bool {
        self.is_focused(window) && !view.read(cx).selected_range.is_empty()
    }

    fn drag_to(&self, at: Point<Pixels>, cx: &mut App) {
        let target = {
            let mut s = self.0.borrow_mut();
            if !drag_can_select(&mut s.link_drag, at) {
                return;
            }
            let id = if s.dragging { nearest(&s.painted, at) } else { None };
            id.and_then(|id| s.members.get(&id).and_then(|m| Some((id, m.view.upgrade()?, m.piece == Piece::Figure))))
        };
        let Some((id, view, figure)) = target else { return };
        let head = Some((id, if figure { usize::MAX } else { view.read(cx).index_for_position(at) }));
        if self.0.borrow().head != head {
            self.0.borrow_mut().head = head;
            self.apply(cx);
        }
    }

    pub(super) fn link_drag_exceeded(&self) -> bool {
        self.0.borrow().link_drag.is_some_and(|drag| drag.exceeded)
    }

    pub(super) fn is_dragging(&self) -> bool {
        self.0.borrow().dragging
    }

    fn release_link(&self, cx: &mut App) {
        let owner = {
            let mut s = self.0.borrow_mut();
            s.link_drag = None;
            s.press_owner.take().and_then(|id| s.members.get(&id)?.view.upgrade())
        };
        if let Some(owner) = owner {
            owner.update(cx, |input, cx| input.clear_link_press(cx));
        }
    }

    fn clear(&self, cx: &mut App) {
        let texts = {
            let mut s = self.0.borrow_mut();
            (s.anchor, s.head) = (None, None);
            s.ordered()
        };
        for (_, _, view) in texts {
            view.update(cx, |t, cx| t.select_range(0..0, cx));
        }
    }

    /// Selects the whole row the selection started in.
    fn select_row(&self, cx: &mut App) {
        {
            let mut s = self.0.borrow_mut();
            let Some(row) = s.anchor.and_then(|(id, _)| s.order(id)).map(|o| o.0) else { return };
            let texts: Vec<EntityId> =
                s.ordered().into_iter().filter(|(o, ..)| o.0 == row).map(|(_, id, _)| id).collect();
            s.anchor = texts.first().map(|id| (*id, 0));
            s.head = texts.last().map(|id| (*id, usize::MAX));
        }
        self.apply(cx);
    }

    /// Gives every text its part of the selection.
    fn apply(&self, cx: &mut App) {
        let (texts, lo, hi) = {
            let s = self.0.borrow();
            let place = |spot: Option<Spot>| spot.and_then(|(id, ix)| Some((s.order(id)?, ix)));
            let (Some(a), Some(b)) = (place(s.anchor), place(s.head)) else { return };
            (s.ordered(), a.min(b), a.max(b))
        };
        for (order, id, view) in texts {
            let whole = self.0.borrow().members.get(&id).is_some_and(|m| m.piece == Piece::Figure);
            let range = part_of(order, lo, hi, whole);
            view.update(cx, |t, cx| t.select_range(range, cx));
        }
    }

    /// The selected text, if the selection shows (it is only drawn while the group has the focus).
    pub(crate) fn visible_selection(&self, window: &Window, cx: &mut App) -> Option<String> {
        self.is_focused(window).then(|| self.selected_text(cx)).filter(|t| !t.is_empty())
    }

    fn selected_text(&self, cx: &mut App) -> String {
        // A text may have been drawn, or have grown, since the last mouse move.
        self.apply(cx);
        let s = self.0.borrow();
        let parts: Vec<(usize, Piece, String)> = s
            .ordered()
            .into_iter()
            .filter_map(|(order, id, view)| {
                let t = view.read(cx);
                let part = t.content.get(t.selected_range.clone()).filter(|p| !p.is_empty())?;
                let piece = match s.members[&id].piece.clone() {
                    // The marker belongs to the start of the item.
                    Piece::Item(_) if t.selected_range.start > 0 => Piece::Item(String::new()),
                    piece => piece,
                };
                Some((order.0, piece, part.to_string()))
            })
            .collect();
        join(&parts)
    }
}

/// The part of the text at `order` that lies between the places `lo` and `hi`; `whole`: all of it
/// or nothing.
fn part_of(
    order: (usize, usize),
    lo: ((usize, usize), usize),
    hi: ((usize, usize), usize),
    whole: bool,
) -> std::ops::Range<usize> {
    if order < lo.0 || order > hi.0 || (whole && lo == hi) {
        return 0..0;
    }
    if whole {
        return 0..usize::MAX;
    }
    (if order == lo.0 { lo.1 } else { 0 })..(if order == hi.0 { hi.1 } else { usize::MAX })
}

/// The text under `at`, else the closest one: first by height, so a drag beside or between
/// paragraphs picks the line it is level with.
fn nearest<T: std::marker::Copy>(texts: &[(T, Bounds<Pixels>)], at: Point<Pixels>) -> Option<T> {
    let outside = |v: Pixels, lo: Pixels, hi: Pixels| f32::from((lo - v).max(v - hi).max(px(0.)));
    let distance = |b: &Bounds<Pixels>| (outside(at.y, b.top(), b.bottom()), outside(at.x, b.left(), b.right()));
    texts
        .iter()
        .min_by(|a, b| distance(&a.1).partial_cmp(&distance(&b.1)).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(id, _)| *id)
}

/// The selected parts (row, piece, text) as one text, spaced the way they look. A selection inside
/// a single text is copied as is.
fn join(parts: &[(usize, Piece, String)]) -> String {
    let mut out = String::new();
    for (i, (row, piece, text)) in parts.iter().enumerate() {
        if let Some((last_row, last, _)) = i.checked_sub(1).map(|i| &parts[i]) {
            out.push_str(match (last, piece) {
                _ if last_row != row => "\n\n",
                (Piece::Item(_), Piece::Item(_)) => "\n",
                (Piece::Cell(a), Piece::Cell(b)) if a == b => "\t",
                (Piece::Cell(a), Piece::Cell(b)) if a < b => "\n",
                _ => "\n\n",
            });
        }
        if let Piece::Item(marker) = piece
            && parts.len() > 1
        {
            out.push_str(marker);
        }
        out.push_str(text);
    }
    out
}

/// Lies over the texts of `group` (inside a `relative` parent) and runs their drags: it follows the
/// mouse outside the text the drag began in, calls `scroll` (positive = down) while the mouse is
/// past the top or bottom edge, and handles Ctrl+C and Ctrl+A. It never blocks the mouse.
pub fn selection_layer(group: &TextGroup, scroll: impl Fn(Pixels) + 'static, cx: &mut App) -> AnyElement {
    let (g, copy, all) = (group.clone(), group.clone(), group.clone());
    let follow = canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let on_down = g.clone();
            window.on_mouse_event(move |e: &MouseDownEvent, phase, _, cx| {
                // Runs before the text under the mouse starts a new selection.
                let here = phase == DispatchPhase::Bubble && bounds.contains(&e.position);
                if here && e.button == MouseButton::Left && !e.modifiers.shift {
                    on_down.clear(cx);
                }
            });
            let following = g.0.borrow().dragging;
            let on_move = g.clone();
            window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                let s = on_move.0.borrow();
                let active = s.dragging && (following || s.link_drag.is_some());
                drop(s);
                if phase != DispatchPhase::Capture || !active {
                    return;
                }
                if e.pressed_button == Some(MouseButton::Left) {
                    on_move.drag_to(e.position, cx);
                    cx.stop_propagation();
                } else {
                    // Released outside the window.
                    on_move.0.borrow_mut().dragging = false;
                    on_move.release_link(cx);
                }
            });
            let on_up = g.clone();
            window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && e.button == MouseButton::Left {
                    let mut s = on_up.0.borrow_mut();
                    let active = following || s.link_drag.is_some();
                    let exceeded = s.link_drag.is_some_and(|drag| drag.exceeded);
                    // The end of a drag is not a click on whatever is under it.
                    let stop = active && std::mem::take(&mut s.dragging) && (s.anchor != s.head || exceeded);
                    drop(s);
                    let group = on_up.clone();
                    cx.defer(move |cx| group.release_link(cx));
                    if stop {
                        cx.stop_propagation();
                    }
                }
            });

            if !following {
                return;
            }
            let mouse = window.mouse_position();
            let past = (mouse.y - bounds.bottom()).max(px(0.)) + (mouse.y - bounds.top()).min(px(0.));
            if past != px(0.) {
                // Faster the further out the mouse is, at the same speed on any display.
                let now = Instant::now();
                let last = g.0.borrow_mut().scrolled_at.replace(now);
                let secs = last.map_or(0., |t| (now - t).as_secs_f32().min(0.05));
                scroll((past * 12.).clamp(px(-1400.), px(1400.)) * secs);
                let g = g.clone();
                cx.defer(move |cx| g.drag_to(mouse, cx));
                window.request_animation_frame();
            } else {
                g.0.borrow_mut().scrolled_at = None;
            }
        },
    )
    .size_full();
    div()
        .absolute()
        .inset_0()
        .child(
            div()
                .size_0()
                .track_focus(&group.focus_handle(cx))
                .key_context("TextInput")
                .on_action(move |_: &Copy, _, cx| {
                    let text = copy.selected_text(cx);
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                })
                .on_action(move |_: &SelectAll, _, cx| all.select_row(cx)),
        )
        .child(follow)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{LinkDrag, Piece, drag_can_select, join, nearest, part_of};
    use gpui::{Bounds, point, px, size};

    #[test]
    fn only_link_drags_wait_for_four_pixels_and_remember_crossing() {
        let at = |x| point(px(x), px(0.));
        let mut plain = None;
        assert!(drag_can_select(&mut plain, at(0.)));
        assert!(drag_can_select(&mut plain, at(3.)));
        let mut link = Some(LinkDrag::new(at(0.)));
        assert!(!drag_can_select(&mut link, at(3.)));
        assert!(!drag_can_select(&mut link, at(4.)));
        assert!(drag_can_select(&mut link, at(5.)));
        assert!(drag_can_select(&mut link, at(0.)));
        assert!(link.unwrap().exceeded);
    }

    #[test]
    fn a_selection_takes_the_ends_partly_and_everything_between_whole() {
        let (lo, hi) = (((0, 1), 4), ((2, 0), 3));
        let part = |order, lo, hi| part_of(order, lo, hi, false);
        assert_eq!(part((0, 0), lo, hi), 0..0);
        assert_eq!(part((0, 1), lo, hi), 4..usize::MAX);
        assert_eq!(part((1, 7), lo, hi), 0..usize::MAX);
        assert_eq!(part((2, 0), lo, hi), 0..3);
        assert_eq!(part((2, 1), lo, hi), 0..0);
        assert_eq!(part((5, 5), ((5, 5), 2), ((5, 5), 6)), 2..6);
    }

    #[test]
    fn a_selection_that_touches_a_drawing_has_all_of_it() {
        let all = 0..usize::MAX;
        for (lo, hi, part) in [
            // Dragged past it, into it from above and from below, and only on it.
            (((0, 0), 4), ((0, 2), 3), all.clone()),
            (((0, 0), 4), ((0, 1), usize::MAX), all.clone()),
            (((0, 1), 0), ((0, 2), 3), all.clone()),
            (((0, 1), 0), ((0, 1), usize::MAX), all.clone()),
            // Pressed there and in it again with Shift.
            (((0, 1), 0), ((0, 1), 1), all),
            // Only pressed, and dragged elsewhere.
            (((0, 1), 0), ((0, 1), 0), 0..0),
            (((0, 0), 4), ((0, 0), 9), 0..0),
            (((0, 2), 0), ((1, 0), 9), 0..0),
        ] {
            assert_eq!(part_of((0, 1), lo, hi, true), part, "{lo:?} {hi:?}");
        }
    }

    #[test]
    fn a_drag_between_or_beside_texts_picks_the_closest() {
        let at = |x, y, w, h| Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
        // A paragraph, then two table cells side by side.
        let texts = [("p", at(0., 0., 200., 20.)), ("left", at(0., 40., 90., 20.)), ("right", at(110., 40., 90., 20.))];
        let pick = |x, y| nearest(&texts, point(px(x), px(y)));
        assert_eq!(pick(50., 10.), Some("p"));
        assert_eq!(pick(50., 24.), Some("p"));
        assert_eq!(pick(150., 38.), Some("right"));
        assert_eq!(pick(300., 50.), Some("right"));
        assert_eq!(pick(20., 900.), Some("left"));
        assert_eq!(nearest::<u8>(&[], point(px(0.), px(0.))), None);
    }

    #[test]
    fn copied_parts_are_spaced_like_the_message() {
        let item = |m: &str| Piece::Item(m.into());
        let part = |row, piece, text: &str| (row, piece, text.to_string());
        assert_eq!(join(&[part(0, item("- "), "only this")]), "only this");
        assert_eq!(
            join(&[
                part(0, Piece::Block, "Intro"),
                part(0, item("- "), "one"),
                part(0, item("1. "), "two"),
                part(0, Piece::Cell(0), "a"),
                part(0, Piece::Cell(0), "b"),
                part(0, Piece::Cell(1), "c"),
                part(1, Piece::Block, "Next card"),
            ]),
            "Intro\n\n- one\n1. two\n\na\tb\nc\n\nNext card"
        );
        // A drawing is its source as written, with a blank line on both sides.
        let source = "  ```chart\n  {}\n  ```";
        assert_eq!(join(&[part(0, Piece::Figure, source)]), source);
        assert_eq!(
            join(&[
                part(0, item("- "), "one"),
                part(0, Piece::Figure, source),
                part(0, Piece::Figure, "~~~chart\n{}\n~~~"),
                part(0, Piece::Block, "after"),
                part(1, Piece::Figure, "```chart\n[]\n```"),
            ]),
            format!("- one\n\n{source}\n\n~~~chart\n{{}}\n~~~\n\nafter\n\n```chart\n[]\n```")
        );
    }
}
