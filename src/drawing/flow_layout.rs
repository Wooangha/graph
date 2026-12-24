//! Where a flowchart's nodes, edges and texts go (`docs/drawing-spec.md` 3.19 to 3.21). Pure: the
//! same chart with the same text widths always gives the same picture, and nothing here draws.
//!
//! ```ignore
//! // On the screen's thread, where text can be measured. Short.
//! let texts = flow_layout::measure(&flow, &node_font, &edge_font, &flow_layout::APP);
//! // On any thread.
//! let layout = flow_layout::lay_out(&flow, texts, &flow_layout::APP);
//! // `layout.nodes[i]` is `flow.nodes[i]`, `layout.edges[i]` is `flow.edges[i]`. Draw the edges
//! // first, but leave out what is behind their own texts: an edge runs straight through its text.
//! ```
//!
//! How: the nodes go in layers, so that edges lead from one layer to a later one (one edge of each
//! cycle is taken backwards for this). An edge that passes a layer has a place of its own in it, and
//! so has its text. The order in the layers is sought with few crossings, then each layer's things
//! get their places with as many straight edges as possible. Between two layers the edges turn, each
//! on a track of its own. So no edge runs over a node or a text that isn't its own.
//!
//! All of this is thought of as going down. `across` is the way along a layer, `along` the way from
//! layer to layer; a chart that goes to the right swaps the two at the end.

use unicode_segmentation::UnicodeSegmentation;

use super::flow::{Direction, Flow, Shape};

/// How wide things may get.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    /// The widest line of a node's text, and of an edge's.
    pub node_text: f32,
    pub edge_text: f32,
    /// The parts of a chart that no edge joins stand side by side up to this width.
    pub row: f32,
}

/// The app's (3.21). A phone's are in `flow_text`.
#[cfg(any(feature = "gui", test))]
pub const APP: Room = Room { node_text: 240., edge_text: 160., row: 480. };
/// Edges reach a node at least this far from its corners, so that they can be rounded.
pub const CORNER: f32 = 10.;
/// The straight end of an edge at a node, at least: room for the arrow head.
pub const ARROW_ROOM: f32 = 12.;

/// Around the whole picture, for the lines' own width.
const MARGIN: f32 = 4.;
/// Between a node's text and its border.
const PAD: (f32, f32) = (14., 9.);
/// Between the parts of a chart that no edge joins.
const PART_GAP: f32 = 32.;
/// Between two neighbors of a layer.
const NODE_GAP: f32 = 28.;
const EDGE_GAP: f32 = 16.;
/// Between two edges on the same side of a node, and between tracks.
const PORT_GAP: f32 = 14.;
const TRACK_GAP: f32 = 10.;
/// An edge that goes aside by less than this looks like a mistake. It is made straight where the
/// things next to it can be this much nearer than their gaps say.
const JOG: f32 = 8.;
/// Upright pieces nearer than this to each other look like one.
const NEAR: f32 = 6.;
/// Between two layers with nothing but straight edges.
const LAYER_GAP: f32 = 36.;
const TEXT_LAYER_GAP: f32 = 18.;
/// How often the order in the layers is improved.
const SWEEPS: usize = 12;

/// An edge's text keeps this much off what is around it, both sides together.
pub const EDGE_TEXT_ROOM: (f32, f32) = (8., 4.);

/// How a text will look.
pub struct Font<'a> {
    /// The width of one line.
    pub width: &'a dyn Fn(&str) -> f32,
    pub line_height: f32,
}

/// The texts of a chart, broken into lines.
#[derive(Clone, Debug, PartialEq)]
pub struct Texts {
    nodes: Vec<Text>,
    edges: Vec<Option<Text>>,
}

#[derive(Clone, Debug, PartialEq)]
struct Text {
    lines: Vec<String>,
    size: Size,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Size {
    w: f32,
    h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// The whole picture: everything is between (0, 0) and (`width`, `height`).
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub width: f32,
    pub height: f32,
    pub nodes: Vec<Block>,
    pub edges: Vec<Route>,
}

/// A node, or an edge's text. The lines are centered in it both ways. A diamond's corners are in
/// the middle of the sides.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub rect: Rect,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    /// From the border of the edge's first node to that of its last: level and upright pieces in
    /// turn, 2 points or more.
    pub points: Vec<Point>,
    pub text: Option<Block>,
}

/// Breaks the chart's texts into lines, for [`lay_out`].
pub fn measure(flow: &Flow, node: &Font, edge: &Font, room: &Room) -> Texts {
    Texts {
        nodes: flow.nodes.iter().map(|n| wrap(&n.text, room.node_text, node)).collect(),
        edges: flow.edges.iter().map(|e| e.text.as_ref().map(|t| wrap(t, room.edge_text, edge))).collect(),
    }
}

/// At spaces, and inside of a word only when it alone is too wide.
fn wrap(text: &str, most: f32, font: &Font) -> Text {
    let width = |line: &str| (font.width)(line.trim_end()).max(0.);
    let mut lines = Vec::new();
    for part in text.split('\n') {
        let mut line = String::new();
        for word in part.split_inclusive(|c: char| c.is_whitespace() && c != '\u{a0}') {
            if width(&format!("{line}{word}")) <= most {
                line.push_str(word);
            } else if width(word) <= most {
                lines.push(std::mem::replace(&mut line, word.to_string()));
            } else {
                for letter in word.graphemes(true) {
                    if !line.is_empty() && width(&format!("{line}{letter}")) > most {
                        lines.push(std::mem::take(&mut line));
                    }
                    line.push_str(letter);
                }
            }
        }
        lines.push(line);
    }
    lines.iter_mut().for_each(|l| l.truncate(l.trim_end().len()));
    let w = lines.iter().map(|l| width(l)).fold(0., f32::max).ceil();
    let h = (lines.len() as f32 * font.line_height).ceil();
    Text { lines, size: Size { w, h } }
}

/// Places the chart. `texts`: this chart's, from [`measure`] with the same `room`.
pub fn lay_out(flow: &Flow, texts: Texts, room: &Room) -> Layout {
    let sideways = flow.direction == Direction::Right;
    let mut nodes: Vec<Rect> = vec![Rect { x: 0., y: 0., w: 0., h: 0. }; flow.nodes.len()];
    let mut routes: Vec<(Vec<Point>, Option<Rect>)> = vec![(Vec::new(), None); flow.edges.len()];
    // The parts in rows, in the order they are written.
    let parts: Vec<Placed> = parts(flow).iter().map(|part| part.place(flow, &texts, sideways)).collect();
    let row_width = parts.iter().map(|p| p.size.w).fold(room.row, f32::max);
    let (mut x, mut y, mut row_height, mut width) = (0., 0., 0f32, 0f32);
    for part in parts {
        if x > 0. && x + part.size.w > row_width {
            (x, y, row_height) = (0., y + row_height + PART_GAP, 0.);
        }
        let (dx, dy) = (x + MARGIN, y + MARGIN);
        let moved = |r: Rect| Rect { x: r.x + dx, y: r.y + dy, ..r };
        for (i, rect) in part.nodes {
            nodes[i] = moved(rect);
        }
        for (i, points, text) in part.edges {
            let points = points.into_iter().map(|p| Point { x: p.x + dx, y: p.y + dy }).collect();
            routes[i] = (points, text.map(moved));
        }
        width = width.max(x + part.size.w);
        row_height = row_height.max(part.size.h);
        x += part.size.w + PART_GAP;
    }
    Layout {
        width: width + 2. * MARGIN,
        height: y + row_height + 2. * MARGIN,
        nodes: nodes.into_iter().zip(texts.nodes).map(|(rect, text)| Block { rect, lines: text.lines }).collect(),
        edges: routes
            .into_iter()
            .zip(texts.edges)
            .map(|((points, rect), text)| Route {
                points,
                text: rect.zip(text).map(|(rect, text)| Block { rect, lines: text.lines }),
            })
            .collect(),
    }
}

/// Nodes that edges join, and those edges, by their places in the chart.
struct Part {
    nodes: Vec<usize>,
    edges: Vec<usize>,
}

/// A part on its own, from (0, 0) on.
struct Placed {
    size: Size,
    nodes: Vec<(usize, Rect)>,
    edges: Vec<(usize, Vec<Point>, Option<Rect>)>,
}

fn parts(flow: &Flow) -> Vec<Part> {
    // Each node's part, named by its first node.
    let mut of: Vec<usize> = (0..flow.nodes.len()).collect();
    for e in &flow.edges {
        let (a, b) = (of[e.from].min(of[e.to]), of[e.from].max(of[e.to]));
        of.iter_mut().filter(|p| **p == b).for_each(|p| *p = a);
    }
    let first = (0..of.len()).filter(|i| of[*i] == *i);
    first
        .map(|part| Part {
            nodes: (0..of.len()).filter(|i| of[*i] == part).collect(),
            edges: (0..flow.edges.len()).filter(|e| of[flow.edges[*e].from] == part).collect(),
        })
        .collect()
}

/// Something with a place in a layer.
#[derive(Clone, Copy, Debug)]
struct Item {
    layer: usize,
    what: What,
    /// How far it reaches from its middle, across: a node's loops are on its right.
    left: f32,
    right: f32,
    /// Half of its size along; for a node, that of its border, and across likewise.
    along: f32,
    half: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Node(Shape),
    /// Where an edge passes the layer.
    Bend,
    /// The same, with the edge's text.
    Text,
}

/// The piece of an edge from one layer to the next.
#[derive(Clone, Copy, Debug)]
struct Link {
    upper: usize,
    lower: usize,
    /// Where it leaves the one and reaches the other, across.
    from: f32,
    to: f32,
}

/// An edge between two nodes: its links from the upper node down.
struct Chain {
    edge: usize,
    /// It leads up: the picture takes it backwards.
    up: bool,
    links: std::ops::Range<usize>,
    text: Option<usize>,
}

/// An edge from a node to itself, on the node's right.
struct Loop {
    edge: usize,
    node: usize,
    /// How far from the node's middle its two legs are, along, and its far side, across.
    leg: f32,
    reach: f32,
    text: Option<Size>,
}

impl Part {
    fn place(&self, flow: &Flow, texts: &Texts, sideways: bool) -> Placed {
        // A text's size across and along.
        let turned = |s: Size| if sideways { Size { w: s.h, h: s.w } } else { s };
        let local = |node: usize| self.nodes.binary_search(&node).unwrap_or_default();
        let ends = |e: usize| (local(flow.edges[e].from), local(flow.edges[e].to));
        let (own, between): (Vec<usize>, Vec<usize>) = self.edges.iter().partition(|e| ends(**e).0 == ends(**e).1);
        let pairs: Vec<(usize, usize)> = between.iter().map(|e| ends(*e)).collect();
        let up = backwards(self.nodes.len(), &pairs);
        // From the upper node to the lower one.
        let down: Vec<(usize, usize)> =
            pairs.iter().zip(&up).map(|((a, b), up)| if *up { (*b, *a) } else { (*a, *b) }).collect();
        let mut layer = layers(self.nodes.len(), &down);

        // An edge's text is next to the node the edge comes from, in a layer between those of nodes.
        let text_after: Vec<Option<usize>> = (0..between.len())
            .map(|i| {
                texts.edges[between[i]].as_ref()?;
                Some(if up[i] { layer[down[i].1] - 1 } else { layer[down[i].0] })
            })
            .collect();
        let shift = |l: usize| l + (0..l).filter(|l| text_after.contains(&Some(*l))).count();
        let text_layer: Vec<Option<usize>> = text_after.iter().map(|l| l.map(|l| shift(l) + 1)).collect();
        layer = layer.into_iter().map(shift).collect();

        // The nodes, big enough for their texts and for the edges that reach them.
        let mut loops: Vec<Loop> = Vec::new();
        let mut items: Vec<Item> = Vec::new();
        for (i, node) in self.nodes.iter().enumerate() {
            let shape = flow.nodes[*node].shape;
            let size = turned(border(texts.nodes[*node].size, shape));
            let sides = [down.iter().filter(|d| d.0 == i).count(), down.iter().filter(|d| d.1 == i).count()];
            let ports = sides[0].max(sides[1]).saturating_sub(1) as f32 * PORT_GAP;
            let half = even((size.w / 2.).max(ports / 2. / port_share(shape) + CORNER));
            let (mut along, mut right) = (size.h / 2., half);
            let (mut leg, mut text_before) = (0f32, 0f32);
            for edge in own.iter().filter(|e| ends(**e).0 == i) {
                let text = texts.edges[*edge].as_ref().map(|t| turned(with_room(t.size)));
                let of = text.unwrap_or_default();
                leg = even((leg + TRACK_GAP).max(text_before + 4.).max(of.h / 2. + 4.));
                let reach = right + EDGE_GAP + even(of.w / 2.);
                loops.push(Loop { edge: *edge, node: i, leg, reach, text });
                (right, text_before) = (reach + even(of.w / 2.), of.h / 2.);
                // On a diamond, off the part of its sides that the other edges reach.
                along = along.max(leg / port_share(shape) + CORNER);
            }
            items.push(Item { layer: layer[i], what: What::Node(shape), left: half, right, along: even(along), half });
        }

        // The edges, with an item in each layer they pass.
        let mut links: Vec<Link> = Vec::new();
        let mut chains: Vec<Chain> = Vec::new();
        for (i, (upper, lower)) in down.iter().enumerate() {
            let start = links.len();
            let (mut at, mut text) = (*upper, None);
            for l in layer[*upper] + 1..layer[*lower] {
                let size = texts.edges[between[i]].as_ref().filter(|_| text_layer[i] == Some(l));
                let size = size.map(|t| turned(with_room(t.size)));
                let what = if size.is_some() { What::Text } else { What::Bend };
                let Size { w, h } = size.unwrap_or_default();
                let half = even(w / 2.);
                items.push(Item { layer: l, what, left: half, right: half, along: even(h / 2.), half });
                let passed = items.len() - 1;
                if size.is_some() {
                    text = Some(passed);
                }
                links.push(Link { upper: at, lower: passed, from: 0., to: 0. });
                at = passed;
            }
            links.push(Link { upper: at, lower: *lower, from: 0., to: 0. });
            chains.push(Chain { edge: between[i], up: up[i], links: start..links.len(), text });
        }

        let near = Near::new(items.len(), &links);
        let rows = order(&items, &near);
        let mut x = across(&items, &near, &rows);
        attach(&items, &x, &rows, &near, &mut links);
        let mut place = vec![0; items.len()];
        rows.iter().for_each(|row| row.iter().enumerate().for_each(|(at, i)| place[*i] = at));
        let mut slide =
            Slide { items: &items, rows: &rows, place, near: &near, chains: &chains, x: &mut x, links: &mut links };
        slide.straighten();
        slide.part_swaps();
        let (y, tracks) = along(&items, &rows, &mut links);

        // Into the picture's own way, from 0 on.
        let left = (0..items.len()).map(|i| x[i] - items[i].left).fold(f32::MAX, f32::min);
        let right = (0..items.len()).map(|i| x[i] + items[i].right).fold(f32::MIN, f32::max);
        let bottom = (0..items.len()).map(|i| y[i] + items[i].along).fold(0., f32::max);
        let size = turned(Size { w: right - left, h: bottom });
        let point = |across: f32, along: f32| {
            let across = across - left;
            if sideways { Point { x: along, y: across } } else { Point { x: across, y: along } }
        };
        let rect = |across: f32, along: f32, half: f32, half_along: f32| {
            let Point { x, y } = point(across - half, along - half_along);
            let Size { w, h } = turned(Size { w: half * 2., h: half_along * 2. });
            Rect { x, y, w, h }
        };
        let block = |i: usize| rect(x[i], y[i], items[i].half, items[i].along);

        let mut edges = Vec::new();
        for chain in &chains {
            let mut points: Vec<(f32, f32)> = Vec::new();
            for i in chain.links.clone() {
                let l = &links[i];
                // Where its border is: a diamond's slants away from its corner.
                points.push((l.from, y[l.upper] + items[l.upper].edge_at(l.from - x[l.upper])));
                if let Some(track) = tracks[i] {
                    points.extend([(l.from, track), (l.to, track)]);
                }
                points.push((l.to, y[l.lower] - items[l.lower].edge_at(l.to - x[l.lower])));
            }
            // Only where it turns.
            let mut turns: Vec<(f32, f32)> = Vec::new();
            for p in points {
                if let [.., a, b] = turns[..]
                    && ((a.0 == b.0 && b.0 == p.0) || (a.1 == b.1 && b.1 == p.1))
                {
                    turns.pop();
                }
                if turns.last() != Some(&p) {
                    turns.push(p);
                }
            }
            if chain.up {
                turns.reverse();
            }
            edges.push((chain.edge, turns.iter().map(|p| point(p.0, p.1)).collect(), chain.text.map(block)));
        }
        for l in &loops {
            let (x, y, item) = (x[l.node], y[l.node], &items[l.node]);
            let near = x + item.side_at(l.leg);
            let points = [(near, y - l.leg), (x + l.reach, y - l.leg), (x + l.reach, y + l.leg), (near, y + l.leg)];
            let text = l.text.map(|t| rect(x + l.reach, y, even(t.w / 2.), even(t.h / 2.)));
            edges.push((l.edge, points.iter().map(|p| point(p.0, p.1)).collect(), text));
        }
        let nodes = self.nodes.iter().enumerate().map(|(i, node)| (*node, block(i))).collect();
        Placed { size, nodes, edges }
    }
}

/// Whole pixels, so that lines are sharp.
fn even(half: f32) -> f32 {
    half.ceil()
}

/// An edge's text keeps a little off what is around it.
fn with_room(text: Size) -> Size {
    Size { w: text.w + EDGE_TEXT_ROOM.0, h: text.h + EDGE_TEXT_ROOM.1 }
}

/// The size of a node with a text of this size.
fn border(text: Size, shape: Shape) -> Size {
    match shape {
        Shape::Rect | Shape::Round => Size { w: (text.w + 2. * PAD.0).max(44.), h: text.h + 2. * PAD.1 },
        // The text's corners are on the diamond's sides when w/W + h/H = 1. Of those, a wide and
        // low one.
        Shape::Diamond => {
            let (w, h) = (text.w.max(20.) + 12., text.h + 6.);
            let share = (2. * h).sqrt() / (w.sqrt() + (2. * h).sqrt());
            Size { w: w / (1. - share), h: h / share }
        }
    }
}

/// How much of a node's side edges can reach: a diamond's ends are its corners.
fn port_share(shape: Shape) -> f32 {
    if shape == Shape::Diamond { 0.5 } else { 1. }
}

impl Item {
    /// How far its border is from its middle, along, at `across` from its middle.
    fn edge_at(&self, across: f32) -> f32 {
        match self.what {
            What::Node(Shape::Diamond) => self.along * (1. - across.abs() / self.half).max(0.),
            _ => self.along,
        }
    }

    /// The same the other way around.
    fn side_at(&self, along: f32) -> f32 {
        match self.what {
            What::Node(Shape::Diamond) => self.half * (1. - along.abs() / self.along).max(0.),
            _ => self.half,
        }
    }

    /// How far from its middle edges can reach it, across.
    fn ports(&self) -> f32 {
        match self.what {
            What::Node(shape) => (self.half - CORNER) * port_share(shape),
            _ => 0.,
        }
    }
}

/// Which edges to take backwards, so that no cycle is left: those that lead back to a node on the
/// way that was gone to get to them, from the nodes nothing leads to on.
fn backwards(nodes: usize, edges: &[(usize, usize)]) -> Vec<bool> {
    fn go(at: usize, edges: &[(usize, usize)], state: &mut [u8], up: &mut [bool]) {
        state[at] = 1;
        for (i, (_, to)) in edges.iter().enumerate().filter(|(_, e)| e.0 == at) {
            match state[*to] {
                0 => go(*to, edges, state, up),
                1 => up[i] = true,
                _ => {}
            }
        }
        state[at] = 2;
    }
    let mut state = vec![0; nodes];
    let mut up = vec![false; edges.len()];
    let led_to = |n: &usize| edges.iter().any(|e| e.1 == *n);
    for start in (0..nodes).filter(|n| !led_to(n)).chain((0..nodes).filter(led_to)) {
        if state[start] == 0 {
            go(start, edges, &mut state, &mut up);
        }
    }
    up
}

/// The layer of each node, every edge leading to a later one.
fn layers(nodes: usize, edges: &[(usize, usize)]) -> Vec<usize> {
    let mut layer = vec![0; nodes];
    for _ in 0..nodes {
        for (a, b) in edges {
            layer[*b] = layer[*b].max(layer[*a] + 1);
        }
    }
    // Nearer to what they lead to, where that makes more edges shorter than longer.
    let mut last_first: Vec<usize> = (0..nodes).collect();
    last_first.sort_by_key(|n| std::cmp::Reverse(layer[*n]));
    for n in last_first {
        let next = edges.iter().filter(|e| e.0 == n).map(|e| layer[e.1]).min();
        let (out, into) = (edges.iter().filter(|e| e.0 == n).count(), edges.iter().filter(|e| e.1 == n).count());
        if let Some(next) = next.filter(|_| out > into) {
            layer[n] = next - 1;
        }
    }
    layer
}

/// The links of each item, to the layer above and to the one below.
struct Near {
    above: Vec<Vec<usize>>,
    below: Vec<Vec<usize>>,
    /// The upper and the lower item of each link.
    links: Vec<(usize, usize)>,
}

impl Near {
    fn new(items: usize, links: &[Link]) -> Self {
        let mut near = Self {
            above: vec![Vec::new(); items],
            below: vec![Vec::new(); items],
            links: links.iter().map(|l| (l.upper, l.lower)).collect(),
        };
        for (i, l) in links.iter().enumerate() {
            near.below[l.upper].push(i);
            near.above[l.lower].push(i);
        }
        near
    }

    fn uppers(&self, item: usize) -> impl Iterator<Item = usize> + '_ {
        self.above[item].iter().map(|l| self.links[*l].0)
    }

    fn lowers(&self, item: usize) -> impl Iterator<Item = usize> + '_ {
        self.below[item].iter().map(|l| self.links[*l].1)
    }
}

/// The items of each layer in an order with few crossings.
fn order(items: &[Item], near: &Near) -> Vec<Vec<usize>> {
    let layers = items.iter().map(|i| i.layer + 1).max().unwrap_or(0);
    let mut rows: Vec<Vec<usize>> = vec![Vec::new(); layers];
    // First as they come, following the edges down.
    let mut starts: Vec<usize> = (0..items.len()).collect();
    starts.sort_by_key(|i| items[*i].layer);
    let mut seen = vec![false; items.len()];
    for start in starts {
        let mut open = vec![start];
        while let Some(i) = open.pop() {
            if !std::mem::replace(&mut seen[i], true) {
                rows[items[i].layer].push(i);
                let before = open.len();
                open.extend(near.lowers(i));
                open[before..].reverse();
            }
        }
    }
    let mut place = vec![0; items.len()];
    let note = |row: &[usize], place: &mut [usize]| row.iter().enumerate().for_each(|(at, i)| place[*i] = at);
    rows.iter().for_each(|row| note(row, &mut place));
    let mut best = (crossings(near, &rows, &place), rows.clone());
    for sweep in 0..SWEEPS {
        if best.0 == 0 {
            break;
        }
        // Down, then up: each item to the middle of what it is linked to in the layer before.
        let going_down = sweep % 2 == 0;
        for step in 1..layers {
            let l = if going_down { step } else { layers - 1 - step };
            let middle = |i: usize| {
                let to: Vec<usize> = if going_down { near.uppers(i).collect() } else { near.lowers(i).collect() };
                (!to.is_empty()).then(|| to.iter().map(|t| place[*t] as f32).sum::<f32>() / to.len() as f32)
            };
            // Those linked to nothing there keep their places.
            let middles: Vec<Option<f32>> = rows[l].iter().map(|i| middle(*i)).collect();
            let mut linked: Vec<(f32, usize)> =
                rows[l].iter().zip(&middles).filter_map(|(i, m)| m.map(|m| (m, *i))).collect();
            linked.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut linked = linked.into_iter();
            for (slot, m) in rows[l].iter_mut().zip(&middles) {
                if m.is_some()
                    && let Some((_, i)) = linked.next()
                {
                    *slot = i;
                }
            }
            note(&rows[l], &mut place);
        }
        // Then neighbors change places while that helps.
        for _ in 0..4 {
            let mut helped = false;
            for row in &mut rows {
                for at in 1..row.len() {
                    let (a, b) = (row[at - 1], row[at]);
                    let count = |a: usize, b: usize| {
                        let pairs = |a: &[usize], b: &[usize]| -> usize {
                            a.iter().map(|x| b.iter().filter(|y| place[*x] > place[**y]).count()).sum()
                        };
                        let up = |i| near.uppers(i).collect::<Vec<_>>();
                        let low = |i| near.lowers(i).collect::<Vec<_>>();
                        pairs(&up(a), &up(b)) + pairs(&low(a), &low(b))
                    };
                    if count(b, a) < count(a, b) {
                        row.swap(at - 1, at);
                        (place[a], place[b]) = (at, at - 1);
                        helped = true;
                    }
                }
            }
            if !helped {
                break;
            }
        }
        let now = crossings(near, &rows, &place);
        if now < best.0 {
            best = (now, rows.clone());
        }
    }
    best.1
}

/// The links from `row` down, from left to right: by where they start, then where they end.
fn links_below(near: &Near, row: &[usize], place: &[usize]) -> Vec<usize> {
    let mut out: Vec<usize> = Vec::new();
    for i in row {
        let start = out.len();
        out.extend(&near.below[*i]);
        // The sort is stable: edges between the same two nodes stay in their order.
        out[start..].sort_by_key(|l| place[near.links[*l].1]);
    }
    out
}

fn crossings(near: &Near, rows: &[Vec<usize>], place: &[usize]) -> usize {
    let between = |row: &Vec<usize>| {
        let ends: Vec<usize> = links_below(near, row, place).iter().map(|l| place[near.links[*l].1]).collect();
        (0..ends.len()).map(|i| ends[i + 1..].iter().filter(|e| **e < ends[i]).count()).sum::<usize>()
    };
    rows.iter().map(between).sum()
}

/// The least distance of the middles of two neighbors of a layer.
fn apart(a: &Item, b: &Item) -> f32 {
    let nodes = matches!((a.what, b.what), (What::Node(_), What::Node(_)));
    a.right + b.left + if nodes { NODE_GAP } else { EDGE_GAP }
}

/// The middle of each item across, after Brandes and Köpf, "Fast and Simple Horizontal Coordinate
/// Assignment": items are lined up with the middle one of those they are linked to, once with the
/// layer above and once with the one below, once from the left and once from the right. The picture
/// is between these four. Edges that pass layers come first, so they are straight there.
fn across(items: &[Item], near: &Near, rows: &[Vec<usize>]) -> Vec<f32> {
    let mut place = vec![0; items.len()];
    rows.iter().for_each(|row| row.iter().enumerate().for_each(|(at, i)| place[*i] = at));
    let passes = |l: usize| {
        let (a, b) = near.links[l];
        !matches!(items[a].what, What::Node(_)) && !matches!(items[b].what, What::Node(_))
    };
    // Links that cross one between two bends: they are not lined up.
    let mut gives_way = vec![false; near.links.len()];
    for row in rows {
        let links = links_below(near, row, &place);
        for (at, a) in links.iter().enumerate() {
            for b in &links[at + 1..] {
                let (from, to) = (near.links[*a], near.links[*b]);
                if place[to.1] < place[from.1] && from.0 != to.0 && passes(*a) != passes(*b) {
                    gives_way[if passes(*a) { *b } else { *a }] = true;
                }
            }
        }
    }
    let mut found: Vec<(bool, Vec<f32>)> = Vec::new();
    for from_above in [true, false] {
        for from_left in [true, false] {
            let mut rows: Vec<Vec<usize>> = rows.to_vec();
            if !from_above {
                rows.reverse();
            }
            if !from_left {
                rows.iter_mut().for_each(|row| row.reverse());
            }
            let mut place = vec![0; items.len()];
            rows.iter().for_each(|row| row.iter().enumerate().for_each(|(at, i)| place[*i] = at));
            // The first item of the line each one is in.
            let mut line: Vec<usize> = (0..items.len()).collect();
            let mut taken = vec![false; items.len()];
            for row in &rows {
                // One past the last place in the row before that has something lined up to it.
                let mut free = 0;
                for i in row {
                    let mut to: Vec<(usize, usize)> = if from_above { &near.above[*i] } else { &near.below[*i] }
                        .iter()
                        .map(|l| (if from_above { near.links[*l].0 } else { near.links[*l].1 }, *l))
                        .collect();
                    to.sort_by_key(|(t, _)| place[*t]);
                    if to.is_empty() {
                        continue;
                    }
                    for m in [(to.len() - 1) / 2, to.len() / 2] {
                        let (t, link) = to[m];
                        if line[*i] == *i && place[t] >= free && !taken[t] && !gives_way[link] {
                            line[*i] = line[t];
                            taken[t] = true;
                            free = place[t] + 1;
                        }
                    }
                }
            }
            let mut x = pack(items, &rows, &line, from_left);
            if !from_left {
                x.iter_mut().for_each(|x| *x = -*x);
            }
            found.push((from_left, x));
        }
    }
    // Moved to the edges of the narrowest one, then the middle of the inner two.
    let ends = |x: &[f32]| {
        let left = (0..x.len()).map(|i| x[i] - items[i].left).fold(f32::MAX, f32::min);
        let right = (0..x.len()).map(|i| x[i] + items[i].right).fold(f32::MIN, f32::max);
        (left, right)
    };
    let width = |x: &[f32]| ends(x).1 - ends(x).0;
    let (left, right) =
        found.iter().map(|(_, x)| x).min_by(|a, b| width(a).total_cmp(&width(b))).map_or((0., 0.), |x| ends(x));
    for (from_left, x) in &mut found {
        let by = if *from_left { left - ends(x).0 } else { right - ends(x).1 };
        x.iter_mut().for_each(|x| *x += by);
    }
    (0..items.len())
        .map(|i| {
            let mut x: Vec<f32> = found.iter().map(|(_, x)| x[i]).collect();
            x.sort_by(f32::total_cmp);
            ((x[1] + x[2]) / 2.).round()
        })
        .collect()
}

/// Puts the lines of items as far left as they go, then those that can back to what is on their
/// right.
fn pack(items: &[Item], rows: &[Vec<usize>], line: &[usize], from_left: bool) -> Vec<f32> {
    let far = |a: usize, b: usize| {
        if from_left { apart(&items[a], &items[b]) } else { apart(&items[b], &items[a]) }
    };
    // Which line is right of which, and how far.
    let mut right_of: Vec<Vec<(usize, f32)>> = vec![Vec::new(); items.len()];
    let mut waits = vec![0; items.len()];
    for w in rows.iter().flat_map(|row| row.windows(2)) {
        right_of[line[w[0]]].push((line[w[1]], far(w[0], w[1])));
        waits[line[w[1]]] += 1;
    }
    // Lines don't cross, so there is always one with nothing left of it.
    let mut sorted: Vec<usize> = (0..items.len()).filter(|i| line[*i] == *i && waits[*i] == 0).collect();
    let mut x = vec![0f32; items.len()];
    let mut at = 0;
    while at < sorted.len() {
        let a = sorted[at];
        at += 1;
        for (b, far) in &right_of[a] {
            x[*b] = x[*b].max(x[a] + far);
            waits[*b] -= 1;
            if waits[*b] == 0 {
                sorted.push(*b);
            }
        }
    }
    for a in sorted.iter().rev() {
        if let Some(room) = right_of[*a].iter().map(|(b, far)| x[*b] - far).min_by(f32::total_cmp) {
            x[*a] = x[*a].max(room);
        }
    }
    (0..items.len()).map(|i| x[line[i]]).collect()
}

/// Where the edges reach their nodes: straight from the other end where they can, else near the
/// middle, and always apart from each other.
fn attach(items: &[Item], x: &[f32], rows: &[Vec<usize>], near: &Near, links: &mut [Link]) {
    let mut place = vec![0; items.len()];
    rows.iter().for_each(|row| row.iter().enumerate().for_each(|(at, i)| place[*i] = at));
    for l in links.iter_mut() {
        (l.from, l.to) = (x[l.upper], x[l.lower]);
    }
    for round in 0..4 {
        for i in 0..items.len() {
            let below = round % 2 == 0;
            let mut side: Vec<usize> = if below { &near.below[i] } else { &near.above[i] }.clone();
            // From left to right by their other ends.
            side.sort_by_key(|l| place[if below { links[*l].lower } else { links[*l].upper }]);
            let reach = items[i].ports();
            let wanted: Vec<(f32, f32)> = side
                .iter()
                .map(|l| {
                    let other = if below { links[*l].to } else { links[*l].from };
                    if (other - x[i]).abs() <= reach { (other, 1000.) } else { (x[i], 1.) }
                })
                .collect();
            for (l, at) in side.iter().zip(spread(&wanted, x[i] - reach, x[i] + reach)) {
                *(if below { &mut links[*l].from } else { &mut links[*l].to }) = at.round();
            }
        }
    }
}

/// Moves the straight pieces of edges a little aside, where there is room for that.
struct Slide<'a> {
    items: &'a [Item],
    rows: &'a [Vec<usize>],
    place: Vec<usize>,
    near: &'a Near,
    chains: &'a [Chain],
    x: &'a mut [f32],
    links: &'a mut [Link],
}

/// The edge goes aside by so little that it looks like a mistake.
fn is_jog(a: f32, b: f32) -> bool {
    a != b && (a - b).abs() < JOG
}

impl Slide<'_> {
    /// The edge's places across: where it leaves its upper node, what it passes, where it ends.
    fn way(&self, chain: &Chain) -> Vec<f32> {
        let mut way = vec![self.links[chain.links.start].from];
        way.extend(self.links[chain.links.clone()].iter().map(|l| l.to));
        way
    }

    /// The places before and after `at` that are straight above and below it, and itself.
    fn piece(way: &[f32], at: usize) -> (usize, usize) {
        let same = |i: &usize| way[*i] == way[at];
        ((0..at).rev().take_while(same).last().unwrap_or(at), (at + 1..way.len()).take_while(same).last().unwrap_or(at))
    }

    /// Whether place `at` of the edge's way can be at `to`, `gap` from the next edges at a node.
    fn is_free(&self, chain: &Chain, at: usize, to: f32, gap: f32) -> bool {
        let (first, count) = (chain.links.start, chain.links.len());
        if at == 0 || at == count {
            let link = if at == 0 { first } else { first + count - 1 };
            let Link { upper, lower, .. } = self.links[link];
            let (node, side) =
                if at == 0 { (upper, &self.near.below[upper]) } else { (lower, &self.near.above[lower]) };
            let of = |l: usize| if at == 0 { self.links[l].from } else { self.links[l].to };
            return (to - self.x[node]).abs() <= self.items[node].ports()
                && side.iter().filter(|l| **l != link).all(|l| {
                    let far = of(*l) - to;
                    far.abs() >= gap && (far > 0.) == (of(*l) > of(link))
                });
        }
        let item = self.links[first + at].upper;
        let row = &self.rows[self.items[item].layer];
        let left = self.place[item].checked_sub(1).map(|p| row[p]);
        let right = row.get(self.place[item] + 1).copied();
        left.is_none_or(|l| to - self.x[l] >= apart(&self.items[l], &self.items[item]) - JOG)
            && right.is_none_or(|r| self.x[r] - to >= apart(&self.items[item], &self.items[r]) - JOG)
    }

    fn put(&mut self, chain: &Chain, (start, end): (usize, usize), to: f32) {
        let (first, count) = (chain.links.start, chain.links.len());
        for i in start..=end {
            if i > 0 {
                self.links[first + i - 1].to = to;
            }
            if i < count {
                self.links[first + i].from = to;
            }
            if i > 0 && i < count {
                self.x[self.links[first + i].upper] = to;
            }
        }
    }

    /// Takes the smallest turns out: the straight piece on one side of such a turn moves over to
    /// the other one, or both to the middle.
    fn straighten(&mut self) {
        for chain in self.chains {
            for at in 0..chain.links.len() {
                let way = self.way(chain);
                let (a, b) = (way[at], way[at + 1]);
                if !is_jog(a, b) {
                    continue;
                }
                let (start, end) = (Self::piece(&way, at).0, Self::piece(&way, at + 1).1);
                // Not if that makes such a turn at the other end.
                let upper = |to: f32| {
                    (start == 0 || !is_jog(way[start - 1], to))
                        && (start..=at).all(|i| self.is_free(chain, i, to, PORT_GAP - JOG / 2.))
                };
                let lower = |to: f32| {
                    way.get(end + 1).is_none_or(|after| !is_jog(*after, to))
                        && (at + 1..=end).all(|i| self.is_free(chain, i, to, PORT_GAP - JOG / 2.))
                };
                let middle = ((a + b) / 2.).round();
                if lower(a) {
                    self.put(chain, (at + 1, end), a);
                } else if upper(b) {
                    self.put(chain, (start, at), b);
                } else if upper(middle) && lower(middle) {
                    self.put(chain, (start, end), middle);
                }
            }
        }
    }

    /// Two edges that change places between two layers would run on top of each other there, and
    /// look like an edge that isn't there. One of them moves aside.
    fn part_swaps(&mut self) {
        // Each layer's links, with the chain and the place in it that each one starts from.
        let mut below: Vec<Vec<(usize, usize, usize)>> = vec![Vec::new(); self.rows.len()];
        for (c, chain) in self.chains.iter().enumerate() {
            for (at, link) in chain.links.clone().enumerate() {
                below[self.items[self.links[link].upper].layer].push((link, c, at));
            }
        }
        // What moves away from one edge can come upon another.
        for _ in 0..4 {
            let mut moved = false;
            for (a, b) in below.iter().flat_map(|row| row.iter().flat_map(move |a| row.iter().map(move |b| (*a, *b)))) {
                let (one, two) = (self.links[a.0], self.links[b.0]);
                if one.from < one.to && is_swap((one.from, one.to), (two.from, two.to)) {
                    // Each of the four ends can go away from the other edge's: enough on one side.
                    moved |= [PORT_GAP - JOG / 2., PORT_GAP - NEAR].into_iter().any(|gap| {
                        self.go_aside((a.1, a.2), two.to, gap)
                            || self.go_aside((a.1, a.2 + 1), two.from, gap)
                            || self.go_aside((b.1, b.2), one.to, gap)
                            || self.go_aside((b.1, b.2 + 1), one.from, gap)
                    });
                }
            }
            if !moved {
                break;
            }
        }
    }

    /// Moves the straight piece at place `at` of a chain away from `other`, if it can.
    fn go_aside(&mut self, (chain, at): (usize, usize), other: f32, gap: f32) -> bool {
        let chain = &self.chains[chain];
        let way = self.way(chain);
        let (start, end) = Self::piece(&way, at);
        let beyond = [start.checked_sub(1), Some(end + 1)].map(|i| i.and_then(|i| way.get(i).copied()));
        let to = [NEAR, -NEAR, JOG, -JOG, 2. * NEAR, -2. * NEAR].into_iter().map(|by| other + by).find(|to| {
            beyond.iter().flatten().all(|x| !is_jog(*x, *to) && x != to)
                && (start..=end).all(|i| self.is_free(chain, i, *to, gap))
        });
        if let Some(to) = to {
            self.put(chain, (start, end), to);
        }
        to.is_some()
    }
}

/// Whether each of two links starts about where the other one ends.
fn is_swap(a: (f32, f32), b: (f32, f32)) -> bool {
    (a.0 - b.1).abs() < NEAR && (a.1 - b.0).abs() < NEAR
}

/// Places from `lo` to `hi`, `PORT_GAP` apart, near the ones wanted (each with its weight).
fn spread(wanted: &[(f32, f32)], lo: f32, hi: f32) -> Vec<f32> {
    // Without the gaps, the places only must not go back: neighbors that would are put together at
    // their mean.
    let mut groups: Vec<(f32, f32, usize)> = Vec::new();
    for (i, (at, weight)) in wanted.iter().enumerate() {
        let mut group = (at - i as f32 * PORT_GAP, *weight, 1);
        while let Some(last) = groups.last().filter(|l| l.0 > group.0) {
            let weight = last.1 + group.1;
            group = ((last.0 * last.1 + group.0 * group.1) / weight, weight, last.2 + group.2);
            groups.pop();
        }
        groups.push(group);
    }
    let hi = (hi - wanted.len().saturating_sub(1) as f32 * PORT_GAP).max(lo);
    let places = groups.iter().flat_map(|(at, _, n)| std::iter::repeat_n(at.clamp(lo, hi), *n));
    places.enumerate().map(|(i, at)| at + i as f32 * PORT_GAP).collect()
}

/// The middle of each item along, and for each link that turns, where it does.
fn along(items: &[Item], rows: &[Vec<usize>], links: &mut [Link]) -> (Vec<f32>, Vec<Option<f32>>) {
    let mut middle = vec![0.; items.len()];
    let mut tracks = vec![None; links.len()];
    let mut y = 0.;
    for (l, row) in rows.iter().enumerate() {
        let half = row.iter().map(|i| items[*i].along).fold(0., f32::max);
        row.iter().for_each(|i| middle[*i] = y + half);
        y += half * 2.;
        let turning: Vec<usize> =
            (0..links.len()).filter(|i| items[links[*i].upper].layer == l && links[*i].from != links[*i].to).collect();
        let (track, count) = tracks_of(&turning.iter().map(|i| (links[*i].from, links[*i].to)).collect::<Vec<_>>());
        let has_text = |row: Option<&Vec<usize>>| row.is_some_and(|r| r.iter().any(|i| items[*i].what == What::Text));
        let least = if has_text(Some(row)) || has_text(rows.get(l + 1)) { TEXT_LAYER_GAP } else { LAYER_GAP };
        let used = count.saturating_sub(1) as f32 * TRACK_GAP;
        let gap = if count > 0 { least.max(used + 2. * ARROW_ROOM) } else { least };
        for (i, track) in turning.iter().zip(track) {
            tracks[*i] = Some((y + (gap - used) / 2.).round() + track as f32 * TRACK_GAP);
        }
        y += gap;
    }
    (middle, tracks)
}

/// A track for each link that goes over from one place to another, and how many there are. Two that
/// share a stretch have different ones, in the order that crosses least.
fn tracks_of(links: &[(f32, f32)]) -> (Vec<usize>, usize) {
    let range = |l: (f32, f32)| (l.0.min(l.1), l.0.max(l.1));
    let within = |at: f32, l: (f32, f32)| range(l).0 < at && at < range(l).1;
    // What it costs to have `a` over `b`: `a` comes down across `b`, `b` across `a`, or the two run
    // on top of each other.
    let cost = |a: (f32, f32), b: (f32, f32)| {
        let on_top = if (a.1 - b.0).abs() < NEAR { 10 } else { 0 };
        i32::from(within(a.1, b)) + i32::from(within(b.0, a)) + on_top
    };
    let extra = |a: usize, b: usize| cost(links[a], links[b]) - cost(links[b], links[a]);
    let mut left: Vec<usize> = (0..links.len()).collect();
    // What it costs more to have each one over all that are left than under them.
    let mut price: Vec<i32> = left.iter().map(|a| left.iter().map(|b| extra(*a, *b)).sum()).collect();
    // How many of those left have to be over each one, or the two run on top of each other. That
    // counts more than any crossings.
    let under = |a: usize, b: usize| usize::from((links[a].1 - links[b].0).abs() < NEAR);
    let mut waits: Vec<usize> =
        left.iter().map(|a| left.iter().filter(|b| *b != a).map(|b| under(*a, *b)).sum()).collect();
    let mut order = Vec::new();
    while !left.is_empty() {
        let at = (0..left.len()).min_by_key(|at| (waits[left[*at]], price[left[*at]])).unwrap_or_default();
        let next = left.remove(at);
        for a in &left {
            price[*a] -= extra(*a, next);
            waits[*a] -= under(*a, next);
        }
        order.push(next);
    }
    let mut track = vec![0; links.len()];
    for (at, a) in order.iter().enumerate() {
        let ((lo, hi), a_link) = (range(links[*a]), links[*a]);
        let over = order[..at].iter().filter(|b| {
            let (b_lo, b_hi) = range(links[**b]);
            (lo - NEAR <= b_hi && b_lo <= hi + NEAR) || cost(links[**b], a_link) != cost(a_link, links[**b])
        });
        track[*a] = over.map(|b| track[*b] + 1).max().unwrap_or(0);
    }
    let count = track.iter().map(|t| t + 1).max().unwrap_or(0);
    (track, count)
}

#[cfg(test)]
#[path = "flow_layout_tests.rs"]
pub(crate) mod tests;
