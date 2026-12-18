//! Where the canvas looks (E5): the one place that converts between graph coordinates and pixels.
//! The painter, the cards and every hit test go through it, so they can't disagree.

use gpui::{Pixels, Point, Size, point, px};

use super::theme::{add, sub};

pub(super) const MIN_ZOOM: f32 = 0.25;
pub(super) const MAX_ZOOM: f32 = 2.0;

/// Below this, cards show only a name and a status.
const DETAIL_ZOOM: f32 = 0.6;

/// What the zoom keys step through.
const STEPS: [f32; 11] = [0.25, 0.33, 0.5, 0.67, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 2.0];

/// Space kept free around the graph when fitting it, per side.
const FIT_MARGIN: f32 = 40.0;

/// Zoom per wheel pixel: one notch of a usual mouse is about a fifth.
const WHEEL_RATE: f32 = 0.003;

/// "Screen" here is pixels from the canvas's top-left corner; `pan` is where graph (0, 0) is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Viewport {
    pub pan: Point<Pixels>,
    zoom: f32,
}

impl Default for Viewport {
    fn default() -> Self {
        Self { pan: point(px(60.), px(60.)), zoom: 1.0 }
    }
}

impl Viewport {
    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Too far out to read a whole card.
    pub fn is_overview(&self) -> bool {
        self.zoom < DETAIL_ZOOM
    }

    /// A graph length in pixels.
    pub fn scale(&self, v: f32) -> Pixels {
        px(v * self.zoom)
    }

    pub fn to_screen(self, x: f32, y: f32) -> Point<Pixels> {
        add(point(self.scale(x), self.scale(y)), self.pan)
    }

    /// The graph point at `screen`, as a `Point` whose pixels are graph units.
    pub fn to_graph(self, screen: Point<Pixels>) -> Point<Pixels> {
        let p = sub(screen, self.pan);
        point(p.x / self.zoom, p.y / self.zoom)
    }

    /// The graph-space rectangle (x, y, w, h) between two screen points, in any order.
    pub fn graph_rect(self, a: Point<Pixels>, b: Point<Pixels>) -> (f32, f32, f32, f32) {
        let (p, q) = (self.to_graph(a), self.to_graph(b));
        let (x0, x1) = (f32::from(p.x).min(f32::from(q.x)), f32::from(p.x).max(f32::from(q.x)));
        let (y0, y1) = (f32::from(p.y).min(f32::from(q.y)), f32::from(p.y).max(f32::from(q.y)));
        (x0, y0, x1 - x0, y1 - y0)
    }

    /// The same view at another zoom, with what is at `anchor` staying there.
    pub fn zoomed(self, zoom: f32, anchor: Point<Pixels>) -> Self {
        let zoom = if zoom.is_nan() { self.zoom } else { zoom.clamp(MIN_ZOOM, MAX_ZOOM) };
        let at = self.to_graph(anchor);
        let pan = sub(anchor, point(at.x * zoom, at.y * zoom));
        Self { pan, zoom }
    }

    /// Zoomed by a wheel movement of `dy` pixels (up is in).
    pub fn wheeled(self, dy: f32, anchor: Point<Pixels>) -> Self {
        self.zoomed(self.zoom * (dy * WHEEL_RATE).exp(), anchor)
    }

    /// Zoomed by a pinch `factor` around `anchor`. At either end it stays exactly as it is, so
    /// pinching on does not shift the view.
    pub fn pinched(self, factor: f32, anchor: Point<Pixels>) -> Self {
        let next = self.zoomed(self.zoom * factor, anchor);
        if next.zoom == self.zoom { self } else { next }
    }

    /// The next zoom level in (or out), around `anchor`.
    pub fn stepped(self, closer: bool, anchor: Point<Pixels>) -> Self {
        const EPS: f32 = 0.005;
        let next = if closer {
            STEPS.iter().copied().find(|s| *s > self.zoom + EPS)
        } else {
            STEPS.iter().rev().copied().find(|s| *s < self.zoom - EPS)
        };
        self.zoomed(next.unwrap_or(self.zoom), anchor)
    }

    /// The view that shows the graph area from `min` to `max` in the middle of `size`, zoomed out
    /// as far as needed but never in. What is still too large starts at the top left.
    pub fn fitting(min: (f32, f32), max: (f32, f32), size: Size<Pixels>) -> Self {
        let (vw, vh) = (f32::from(size.width).max(320.0), f32::from(size.height).max(240.0));
        let (gw, gh) = ((max.0 - min.0).max(1.0), (max.1 - min.1).max(1.0));
        let room = |view: f32| view - FIT_MARGIN * 2.0;
        let zoom = (room(vw) / gw).min(room(vh) / gh).clamp(MIN_ZOOM, 1.0);
        let axis = |view: f32, len: f32, start: f32| {
            let lead = if len * zoom <= room(view) + 0.5 { (view - len * zoom) / 2.0 } else { FIT_MARGIN };
            px((lead - start * zoom).round())
        };
        Self { pan: point(axis(vw, gw, min.0), axis(vh, gh, min.1)), zoom }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::size;

    fn p(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    fn close(a: Point<Pixels>, b: Point<Pixels>) -> bool {
        (f32::from(a.x) - f32::from(b.x)).abs() < 0.01 && (f32::from(a.y) - f32::from(b.y)).abs() < 0.01
    }

    fn view(pan: (f32, f32), zoom: f32) -> Viewport {
        Viewport { pan: p(pan.0, pan.1), zoom }
    }

    #[test]
    fn graph_points_and_screen_points_are_inverse_at_any_zoom() {
        assert!(close(view((10., 20.), 0.5).to_graph(p(110., 70.)), p(200., 100.)));
        assert!(close(view((10., 20.), 2.0).to_screen(50., 5.), p(110., 30.)));
        for zoom in [0.25, 0.5, 1.0, 1.7, 2.0] {
            let v = view((-37., 81.), zoom);
            let g = v.to_graph(p(333., -12.));
            assert!(close(v.to_screen(g.x.into(), g.y.into()), p(333., -12.)), "{zoom}");
        }
    }

    #[test]
    fn a_marquee_covers_the_graph_area_under_it() {
        let v = view((100., 0.), 0.5);
        assert_eq!(v.graph_rect(p(100., 0.), p(200., 50.)), (0., 0., 200., 100.));
        assert_eq!(v.graph_rect(p(200., 50.), p(100., 0.)), (0., 0., 200., 100.), "dragged up and left");
        assert_eq!(view((0., 0.), 2.0).graph_rect(p(20., 20.), p(60., 100.)), (10., 10., 20., 40.));
    }

    #[test]
    fn zooming_keeps_the_point_under_the_cursor_and_stays_in_range() {
        let v = view((13., -7.), 1.0);
        let cursor = p(400., 300.);
        for zoom in [0.3, 0.75, 1.9] {
            assert!(close(v.zoomed(zoom, cursor).to_graph(cursor), v.to_graph(cursor)), "{zoom}");
        }
        assert_eq!(v.zoomed(9.0, cursor).zoom(), MAX_ZOOM);
        assert_eq!(v.zoomed(0.0, cursor).zoom(), MIN_ZOOM);
        assert_eq!(v.zoomed(f32::NAN, cursor).zoom(), 1.0);
        assert!(v.wheeled(60., cursor).zoom() > 1.1 && v.wheeled(-60., cursor).zoom() < 0.9);
        assert_eq!(v.wheeled(1e9, cursor).zoom(), MAX_ZOOM);
    }

    #[test]
    fn zoom_keys_pass_through_100_percent_and_stop_at_the_ends() {
        let at = p(0., 0.);
        let mut v = view((0., 0.), 0.83);
        v = v.stepped(true, at).stepped(true, at);
        assert_eq!(v.zoom(), 1.0);
        for _ in 0..20 {
            v = v.stepped(false, at);
        }
        assert_eq!(v.zoom(), MIN_ZOOM);
        for _ in 0..20 {
            v = v.stepped(true, at);
        }
        assert_eq!(v.zoom(), MAX_ZOOM);
    }

    #[test]
    fn fitting_centers_small_graphs_and_zooms_out_for_large_ones() {
        let window = size(px(1000.), px(600.));
        let small = Viewport::fitting((100., 100.), (300., 200.), window);
        assert_eq!(small.zoom(), 1.0, "never zooms in");
        assert!(close(small.to_screen(200., 150.), p(500., 300.)));
        let large = Viewport::fitting((-500., 0.), (1340., 400.), window);
        assert!((large.zoom() - 0.5).abs() < 0.001);
        assert!(close(large.to_screen(-500., 200.), p(40., 300.)));
        let huge = Viewport::fitting((0., 0.), (10_000., 80.), window);
        assert_eq!(huge.zoom(), MIN_ZOOM);
        assert!(close(huge.to_screen(0., 40.), p(40., 300.)), "starts at the left edge");
    }

    #[test]
    fn far_out_is_an_overview() {
        assert!(view((0., 0.), 0.59).is_overview());
        assert!(!view((0., 0.), 0.6).is_overview());
    }
}
