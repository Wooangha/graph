//! Touchpad pinch on the canvas and the large picture (docs/pinch-zoom-spec.md).
//!
//! Every pinch event is seen first in the capture phase, wherever the pointer is
//! ([`GraphEditor::pinch_capture`]): it keeps the running scale and decides which place owns the
//! pinch. The canvas and the picture then apply the factor in the bubble phase, only when they
//! own it. Like the wheel, "over it" is `Hitbox::should_handle_scroll`: `on_pinch` would look at
//! `is_hovered`, which is false right after a key press.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, Bounds, DispatchPhase, HitboxBehavior, HitboxId, PinchEvent, Pixels, TouchPhase, WeakEntity, Window, canvas,
    prelude::*,
};

use super::GraphEditor;

/// What a pinch event's `delta` means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PinchOs {
    /// The change of the scale since the pinch began (which starts at 1).
    Linux,
    /// The change since the last event: the factor is `1 + delta`.
    WindowsOrMac,
}

impl PinchOs {
    pub fn current() -> Self {
        if cfg!(any(target_os = "linux", target_os = "freebsd")) { Self::Linux } else { Self::WindowsOrMac }
    }
}

/// The factor one event zooms by and the running scale after it, from the running scale `s`.
/// `None`: the event changes nothing (no change, or not a finite positive factor).
pub(super) fn pinch_factor(os: PinchOs, s: f32, delta: f32) -> Option<(f32, f32)> {
    if delta == 0. {
        return None;
    }
    let (factor, next) = match os {
        PinchOs::Linux => ((s + delta) / s, s + delta),
        PinchOs::WindowsOrMac => (1. + delta, s * (1. + delta)),
    };
    let good = |v: f32| v.is_finite() && v > 0.;
    (good(factor) && good(next)).then_some((factor, next))
}

/// The place a pinch was started on; only it zooms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PinchOwner {
    #[default]
    None,
    Canvas,
    Picture,
}

/// Which places would take a pinch where the pointer is now.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PinchUnder {
    pub canvas: bool,
    pub picture: bool,
}

impl PinchUnder {
    fn takes(self, owner: PinchOwner) -> bool {
        match owner {
            PinchOwner::None => false,
            PinchOwner::Canvas => self.canvas,
            PinchOwner::Picture => self.picture,
        }
    }
}

/// The one pinch the editor follows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pinch {
    /// Running scale since `Started` (used on Linux).
    pub s: f32,
    pub owner: PinchOwner,
    /// A `Started` was seen: events before any are ignored.
    started: bool,
}

impl Default for Pinch {
    fn default() -> Self {
        Self { s: 1., owner: PinchOwner::None, started: false }
    }
}

impl Pinch {
    /// Follows one event, whoever gets it later. Returns who zooms by how much (`None`: no one).
    pub fn see(&mut self, os: PinchOs, phase: TouchPhase, delta: f32, under: PinchUnder) -> Option<(PinchOwner, f32)> {
        let start = phase == TouchPhase::Started;
        if start {
            *self = Self { started: true, ..Self::default() };
        }
        if !self.started {
            return None;
        }
        let factor = pinch_factor(os, self.s, delta).map(|(factor, s)| {
            self.s = s;
            factor
        });
        // Covered or left: this pinch is over for it, even if it shows again.
        if !under.takes(self.owner) {
            self.owner = PinchOwner::None;
        }
        if start {
            self.owner = if under.picture {
                PinchOwner::Picture
            } else if under.canvas {
                PinchOwner::Canvas
            } else {
                PinchOwner::None
            };
        }
        let factor = factor?;
        (self.owner != PinchOwner::None).then_some((self.owner, factor))
    }
}

/// The hitboxes of this frame a pinch can land on.
#[derive(Default)]
pub(super) struct PinchTargets {
    pub canvas: Option<HitboxId>,
    pub picture: Option<HitboxId>,
    /// Places where a pinch does nothing although the canvas is behind (a toast's details).
    pub swallow: Vec<HitboxId>,
}

pub(super) type SharedTargets = Rc<RefCell<PinchTargets>>;

impl PinchTargets {
    fn under(&self, window: &Window) -> PinchUnder {
        let hit = |id: Option<HitboxId>| id.is_some_and(|id| id.should_handle_scroll(window));
        let swallowed = self.swallow.iter().any(|id| id.should_handle_scroll(window));
        PinchUnder { canvas: !swallowed && hit(self.canvas), picture: !swallowed && hit(self.picture) }
    }
}

/// Where a pinch target sits: a `canvas` element filling its parent with a normal hitbox.
#[derive(Clone, Copy)]
pub(super) enum TargetKind {
    Canvas,
    Picture,
    Swallow,
}

/// Painted first in the window: clears last frame's targets and follows every pinch event in the
/// capture phase, before anything can stop it.
pub(super) fn pinch_root(editor: WeakEntity<GraphEditor>, targets: SharedTargets) -> impl IntoElement {
    let reset = targets.clone();
    canvas(
        move |_, _, _| *reset.borrow_mut() = PinchTargets::default(),
        move |_, _, window, _| {
            window.on_mouse_event(move |e: &PinchEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let under = targets.borrow().under(window);
                editor.update(cx, |this, _| this.pinch_capture(e, under)).ok();
            });
        },
    )
    .absolute()
    .size_0()
}

/// A pinch target filling its parent (put it first, so it is behind the parent's content).
pub(super) fn pinch_target(
    kind: TargetKind,
    editor: WeakEntity<GraphEditor>,
    targets: SharedTargets,
) -> impl IntoElement {
    canvas(
        move |bounds: Bounds<Pixels>, window, _| {
            let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
            let mut t = targets.borrow_mut();
            match kind {
                TargetKind::Canvas => t.canvas = Some(hitbox.id),
                TargetKind::Picture => t.picture = Some(hitbox.id),
                TargetKind::Swallow => t.swallow.push(hitbox.id),
            }
            hitbox
        },
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |e: &PinchEvent, phase, window, cx: &mut App| {
                if phase != DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                    return;
                }
                cx.stop_propagation();
                let owner = match kind {
                    TargetKind::Canvas => PinchOwner::Canvas,
                    TargetKind::Picture => PinchOwner::Picture,
                    TargetKind::Swallow => return,
                };
                editor.update(cx, |this, cx| this.pinch_apply(owner, e, window, cx)).ok();
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

impl GraphEditor {
    fn pinch_capture(&mut self, e: &PinchEvent, under: PinchUnder) {
        self.pinch_now = self.pinch.see(PinchOs::current(), e.phase, e.delta, under);
    }

    /// Zooms `owner` by this event's factor if the capture phase gave it one.
    fn pinch_apply(&mut self, owner: PinchOwner, e: &PinchEvent, window: &Window, cx: &mut gpui::Context<Self>) {
        let Some((_, factor)) = self.pinch_now.take_if(|(o, _)| *o == owner) else { return };
        match owner {
            PinchOwner::Canvas => self.pinch_canvas(factor, e.position, cx),
            PinchOwner::Picture => self.pinch_picture(factor, e.position, window, cx),
            PinchOwner::None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::viewport::{MAX_ZOOM, MIN_ZOOM, Viewport};
    use gpui::{point, px};

    const CANVAS: PinchUnder = PinchUnder { canvas: true, picture: false };
    const PICTURE: PinchUnder = PinchUnder { canvas: false, picture: true };
    const NOTHING: PinchUnder = PinchUnder { canvas: false, picture: false };

    fn product(os: PinchOs, deltas: &[f32]) -> f32 {
        let mut s = 1.;
        let mut total = 1.;
        for &d in deltas {
            let (factor, next) = pinch_factor(os, s, d).expect("a normal event");
            total *= factor;
            s = next;
        }
        total
    }

    #[test]
    fn pinch_a1_linux_follows_the_fingers() {
        let total = product(PinchOs::Linux, &[0.1; 10]);
        assert!((total - 2.0).abs() <= 0.01, "fingers twice as far: {total}");
        let total = product(PinchOs::Linux, &[-0.05; 10]);
        assert!((total - 0.5).abs() <= 0.01, "fingers half as far: {total}");
    }

    #[test]
    fn pinch_a2_windows_and_macos_multiply_by_one_plus_delta() {
        let os = PinchOs::WindowsOrMac;
        assert!((pinch_factor(os, 1., 0.1).unwrap().0 - 1.1).abs() < 1e-6);
        assert!((pinch_factor(os, 1., -0.1).unwrap().0 - 0.9).abs() < 1e-6);
        // The running scale does not change what an event means there.
        assert!((pinch_factor(os, 3., 0.1).unwrap().0 - 1.1).abs() < 1e-6);
    }

    #[test]
    fn pinch_a3_odd_events_change_nothing_and_the_next_one_applies() {
        let mut p = Pinch::default();
        // Before any `Started`.
        assert_eq!(p.see(PinchOs::Linux, TouchPhase::Moved, 0.3, CANVAS), None);
        assert_eq!(p, Pinch::default());
        assert_eq!(p.see(PinchOs::Linux, TouchPhase::Started, 0., CANVAS), None);
        assert_eq!(p.owner, PinchOwner::Canvas);
        for delta in [0., f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1., -2.] {
            let before = p;
            assert_eq!(p.see(PinchOs::Linux, TouchPhase::Moved, delta, CANVAS), None, "{delta}");
            assert_eq!(p, before, "{delta} must leave s alone");
        }
        let (owner, factor) = p.see(PinchOs::Linux, TouchPhase::Moved, 0.1, CANVAS).unwrap();
        assert_eq!(owner, PinchOwner::Canvas);
        assert!((factor - 1.1).abs() < 1e-6);
        for delta in [0., f32::NAN, f32::INFINITY, -1.] {
            assert_eq!(pinch_factor(PinchOs::WindowsOrMac, 1., delta), None, "{delta}");
        }
        // A normal shrink from far out.
        let (factor, s) = pinch_factor(PinchOs::Linux, 2.5, -1.0).unwrap();
        assert!((factor - 0.6).abs() < 1e-6 && (s - 1.5).abs() < 1e-6);
    }

    #[test]
    fn pinch_a4_the_canvas_stops_at_its_ends_and_turns_back_at_once() {
        let at = point(px(420.), px(130.));
        for (end, out, back) in [(MAX_ZOOM, 1.2, 0.9), (MIN_ZOOM, 0.8, 1.1)] {
            let view = Viewport::default().zoomed(end, at);
            assert_eq!(view.zoom(), end);
            let mut pushed = view;
            for _ in 0..5 {
                pushed = pushed.pinched(out, point(px(17.), px(640.)));
            }
            assert_eq!(pushed, view, "at {end} nothing moves");
            let turned = pushed.pinched(back, at);
            assert!((turned.zoom() - end * back).abs() < 1e-5, "the first turn back counts");
        }
    }

    #[test]
    fn pinch_a6_a_covered_pinch_does_not_come_back() {
        let os = PinchOs::WindowsOrMac;
        let mut p = Pinch::default();
        p.see(os, TouchPhase::Started, 0., CANVAS);
        assert_eq!(p.see(os, TouchPhase::Moved, 0.1, CANVAS).map(|a| a.0), Some(PinchOwner::Canvas));
        // The palette opens over the canvas; its `Ended` is not seen.
        assert_eq!(p.see(os, TouchPhase::Moved, 0.1, NOTHING), None);
        assert_eq!(p.see(os, TouchPhase::Started, 0., NOTHING), None);
        assert_eq!(p.see(os, TouchPhase::Moved, 0.1, NOTHING), None);
        // It closes: the rest of that pinch does not reach the canvas.
        for _ in 0..3 {
            assert_eq!(p.see(os, TouchPhase::Moved, 0.1, CANVAS), None);
        }
        assert_eq!(p.owner, PinchOwner::None);
        // A pinch started on the picture stays there; closing it does not hand it to the canvas.
        p.see(os, TouchPhase::Started, 0.05, PICTURE);
        assert_eq!(p.owner, PinchOwner::Picture);
        assert_eq!(p.see(os, TouchPhase::Moved, 0.1, CANVAS), None);
        // A `Started` that carries a change (macOS) zooms with it.
        assert_eq!(p.see(os, TouchPhase::Started, 0.1, CANVAS).map(|a| a.0), Some(PinchOwner::Canvas));
    }

    #[test]
    fn pinch_a7_linux_keeps_count_while_covered_or_panning() {
        let os = PinchOs::Linux;
        let mut p = Pinch::default();
        p.see(os, TouchPhase::Started, 0., NOTHING);
        // Covered: the scale goes 1 -> 3 -> 1 and is followed all the way.
        for _ in 0..20 {
            assert_eq!(p.see(os, TouchPhase::Moved, 0.1, NOTHING), None);
        }
        assert!((p.s - 3.).abs() < 1e-4);
        for _ in 0..20 {
            p.see(os, TouchPhase::Moved, -0.1, CANVAS);
        }
        assert!((p.s - 1.).abs() < 1e-4, "{}", p.s);
        // The next pinch counts from 1 again.
        p.see(os, TouchPhase::Started, 0., CANVAS);
        let (owner, factor) = p.see(os, TouchPhase::Moved, 0.1, CANVAS).unwrap();
        assert_eq!(owner, PinchOwner::Canvas);
        assert!((factor - 1.1).abs() < 1e-6);
        // Panning: the owner keeps the pinch (the canvas just doesn't move) and `s` follows.
        let before = p.s;
        assert!(p.see(os, TouchPhase::Moved, 0.2, CANVAS).is_some());
        assert!((p.s - before - 0.2).abs() < 1e-6);
    }
}
