use super::super::flow;
use super::super::flow_layout::tests::{placed, samples};
use super::super::flow_layout::{Block, Rect};
use super::*;

/// The height of the row with the button.
const BUTTON: f32 = 30.;

/// A picture of this size whose first node is 100 wide, from `x` on.
fn picture(width: f32, height: f32, x: f32) -> Layout {
    let node = Block { rect: Rect { x, y: 4., w: 100., h: 40. }, lines: vec!["글".into()] };
    Layout { width, height, nodes: vec![node], edges: Vec::new() }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn a_picture_is_shrunk_a_little_then_scrolls() {
    for (width, panel, scale, left, max_offset) in [
        // It fits: as large as it is, in the middle.
        (400., 700., 1., 150., 0.),
        (400., 400., 1., 0., 0.),
        // Shrunk to the panel's width.
        (400., 360., 0.9, 0., 0.),
        (400., 320., 0.8, 0., 0.),
        // As small as it gets, and it scrolls over the rest.
        (400., 300., 0.8, 0., 20.),
        (2000., 380., 0.8, 0., 1220.),
    ] {
        // However high it is.
        for height in [100., 5000.] {
            let v = view(&picture(width, height, 0.), panel, BUTTON);
            assert!(near(v.scale, scale) && near(v.left, left) && near(v.max_offset, max_offset), "{width} {v:?}");
            assert!(near(v.height, height * scale));
        }
    }
    // Shrunk to fit, it never scrolls by a rounding error.
    for panel in 330..400 {
        assert_eq!(view(&picture(411.3, 100., 0.), panel as f32, BUTTON).max_offset, 0., "{panel}");
    }
}

#[test]
fn a_scrolled_picture_starts_at_its_first_node() {
    // 1600 wide once it is shrunk, in a panel of 400.
    for (x, offset) in [(0., 0.), (180., 0.), (200., 0.), (950., 600.), (1700., 1200.), (1900., 1200.)] {
        let v = view(&picture(2000., 100., x), 400., BUTTON);
        assert!(near(v.first_offset, offset), "{x}: {v:?}");
    }
    // The real one: a wide layer under the first node.
    let (_, code) = samples().into_iter().find(|(name, _)| *name == "5-forty").unwrap();
    let l = placed(&flow::read(&code, code.len()).unwrap());
    let first = l.nodes[0].rect;
    for panel in [300., 380., 700.] {
        let v = view(&l, panel, BUTTON);
        let left = first.x * v.scale - v.first_offset;
        assert!(v.max_offset > 0. && left >= 0. && left + first.w * v.scale <= panel, "{panel}: {v:?}");
    }
}

#[test]
fn only_what_is_much_too_high_folds() {
    for (height, folds) in [(300., false), (800., false), (830., false), (831., true), (4000., true)] {
        let v = view(&picture(400., height, 0.), 400., BUTTON);
        assert_eq!(v.folds, folds, "{height}");
        assert_eq!((v.shown_height(false), v.shown_height(true)), (if folds { 800. } else { height }, height));
    }
    // It depends on the scale, and so on the panel.
    let l = picture(400., 1000., 0.);
    let folded = [400., 360., 330., 320., 100.].map(|panel| view(&l, panel, BUTTON).folds);
    assert_eq!(folded, [true, true, false, false, false]);
}

#[test]
fn any_panel_gives_something_to_show() {
    for l in [picture(400., 300., 0.), picture(1e5, 1e6, 9e4), picture(8., 8., 0.), picture(0., 0., 0.)] {
        for panel in [0., 0.001, 1., 380., 1e9, -5., f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let v = view(&l, panel, BUTTON);
            let all = [v.scale, v.height, v.left, v.max_offset, v.first_offset];
            assert!(all.iter().all(|n| n.is_finite() && *n >= 0.), "{panel}: {v:?}");
            assert!((MIN_SCALE..=1.).contains(&v.scale) && v.first_offset <= v.max_offset, "{panel}: {v:?}");
        }
    }
    let l = picture(400., 300., 0.);
    assert_eq!(view(&l, f32::NAN, BUTTON), view(&l, 0., BUTTON));
}

#[test]
fn the_estimate_is_about_what_the_layout_gives() {
    let mut guesses = 0;
    for (name, code) in samples() {
        let mut flow = flow::read(&code, code.len()).unwrap();
        for direction in [Direction::Down, Direction::Right] {
            flow.direction = direction;
            let (guess, real) = (estimated_height(&flow), placed(&flow).height.min(MAX_HEIGHT));
            assert!(guess > 0. && guess <= MAX_HEIGHT);
            // As agents write them; the others are odd on purpose.
            if ["1-login", "2-taught", "3-decisions", "4-cycle", "6-long", "7-services"].contains(&name) {
                assert!((0.6..=1.4).contains(&(guess / real)), "{name} {direction:?}: {guess} for {real}");
                guesses += 1;
            }
        }
    }
    assert_eq!(guesses, 12);
}
