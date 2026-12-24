//! A flowchart for a phone (`docs/phone-screens-spec.md` 12): laid out by the backend, which has no
//! font and so guesses how wide the texts will be, and told as plain numbers. The page draws what
//! it gets and corrects a text that turns out wider.

use serde_json::{Value, json};
use unicode_segmentation::UnicodeSegmentation;

use super::flow::{Direction, EdgeKind, Flow, Shape};
use super::flow_layout::{Block, EDGE_TEXT_ROOM, Font, Layout, Rect, Room, lay_out, measure};

/// The page's text sizes and lines, of a node and of an edge.
const NODE_FONT: (f32, f32) = (13.5, 18.);
const EDGE_FONT: (f32, f32) = (12.5, 16.);
/// The widest texts of a node and of an edge, and those that are tried when that is too wide.
const TEXT_WIDTHS: [(f32, f32); 2] = [(150., 96.), (110., 72.)];
/// The page makes a picture this much smaller before it has to be pushed sideways.
const SMALLEST: f32 = 0.8;

/// About how wide a line is at a text size of 1. A little too wide rather than too narrow: that
/// only leaves a box some room.
fn em(line: &str) -> f32 {
    // What is one letter on the screen is as wide as the widest thing in it.
    line.graphemes(true).map(|letter| letter.chars().map(char_em).fold(0., f32::max)).sum()
}

fn char_em(c: char) -> f32 {
    match c {
        // Marks on the letter before, and what has no width.
        '\u{300}'..='\u{36f}' | '\u{20d0}'..='\u{20ff}' | '\u{200b}'..='\u{200f}' | '\u{fe00}'..='\u{fe0f}' => 0.,
        // Emoji, also the older ones.
        '\u{1f000}'..='\u{1ffff}' | '\u{2600}'..='\u{27bf}' | '\u{2b00}'..='\u{2bff}' => 1.3,
        // Hangul, Han, kana and what is as wide; arrows, circled numbers and shapes.
        '\u{1100}'..='\u{11ff}'
        | '\u{2190}'..='\u{25ff}'
        | '\u{2e80}'..='\u{a4cf}'
        | '\u{ac00}'..='\u{d7ff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{ff00}'..='\u{ff60}'
        | '\u{ffe0}'..='\u{ffe6}'
        | '\u{20000}'..='\u{3ffff}'
        | '—'
        | '…' => 1.,
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 0.95,
        'i' | 'j' | 'l' | 'I' | '.' | ',' | '\'' | ':' | ';' | '|' | '!' | ' ' => 0.32,
        'f' | 't' | 'r' | '(' | ')' | '[' | ']' | '-' | '/' | '"' => 0.42,
        'A'..='Z' => 0.72,
        _ => 0.6,
    }
}

/// The chart as it fits into `width` best, and whether that is not the way it was written.
fn fit(mut flow: Flow, width: f32) -> (Flow, Layout, bool) {
    let written = flow.direction;
    let other = if written == Direction::Down { Direction::Right } else { Direction::Down };
    let node_width = |line: &str| em(line) * NODE_FONT.0;
    let edge_width = |line: &str| em(line) * EDGE_FONT.0;
    let node = Font { width: &node_width, line_height: NODE_FONT.1 };
    let edge = Font { width: &edge_width, line_height: EDGE_FONT.1 };
    let mut best: Option<(Direction, Layout)> = None;
    'tries: for (node_text, edge_text) in TEXT_WIDTHS {
        let room = Room { node_text, edge_text, row: width };
        let texts = measure(&flow, &node, &edge, &room);
        for direction in [written, other] {
            flow.direction = direction;
            let layout = lay_out(&flow, texts.clone(), &room);
            let fits = layout.width <= width / SMALLEST;
            if fits || best.as_ref().is_none_or(|(_, b)| layout.width < b.width) {
                best = Some((direction, layout));
            }
            if fits {
                break 'tries;
            }
        }
    }
    let (direction, layout) = best.expect("the first is always there");
    flow.direction = direction;
    (flow, layout, direction != written)
}

/// The picture for a phone's card of this width: whole numbers and the texts, nothing else.
pub fn picture(flow: Flow, width: f32) -> Value {
    let (flow, layout, turned) = fit(flow, width);
    let nodes: Vec<Value> = flow
        .nodes
        .iter()
        .zip(&layout.nodes)
        .map(|(node, block)| {
            let mut told = place(&block.rect, &block.lines);
            match node.shape {
                Shape::Rect => {}
                Shape::Round => told["shape"] = "round".into(),
                Shape::Diamond => told["shape"] = "diamond".into(),
            }
            told
        })
        .collect();
    let edges: Vec<Value> = flow
        .edges
        .iter()
        .zip(&layout.edges)
        .map(|(edge, route)| {
            let points: Vec<_> = route.points.iter().map(|p| (whole(p.x), whole(p.y))).collect();
            let mut told = json!({ "points": points });
            match edge.kind {
                EdgeKind::Arrow => {}
                EdgeKind::Dotted => told["kind"] = "dotted".into(),
                EdgeKind::Plain => told["kind"] = "plain".into(),
                EdgeKind::Both => told["kind"] = "both".into(),
            }
            if let Some(text) = &route.text {
                told["text"] = place(&without_room(text), &text.lines);
            }
            told
        })
        .collect();
    let mut told = json!({
        "width": layout.width.ceil() as i64,
        "height": layout.height.ceil() as i64,
        "nodes": nodes,
        "edges": edges,
    });
    if turned {
        told["turned"] = true.into();
    }
    told
}

fn whole(v: f32) -> i64 {
    v.round() as i64
}

/// Its sides are rounded, not its size, so that an edge still ends on them.
fn place(rect: &Rect, lines: &[String]) -> Value {
    let (x, y) = (whole(rect.x), whole(rect.y));
    json!({ "x": x, "y": y, "w": whole(rect.x + rect.w) - x, "h": whole(rect.y + rect.h) - y, "lines": lines })
}

/// An edge's text itself, without the room around it.
fn without_room(text: &Block) -> Rect {
    let (w, h) = EDGE_TEXT_ROOM;
    let r = &text.rect;
    Rect { x: r.x + w / 2., y: r.y + h / 2., w: r.w - w, h: r.h - h }
}

#[cfg(test)]
#[path = "flow_text_tests.rs"]
mod tests;
