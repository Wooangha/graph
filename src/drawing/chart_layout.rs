//! Where everything of a chart goes (docs/drawing-spec.md 2, 5): numbers in, numbers out. The
//! screen measures the texts and paints what comes back; nothing here knows of a window.
//!
//! The title and the legend are not in the [`Layout`]'s size: they stay in sight while a wide plot
//! scrolls. The screen puts [`Layout::legend`] in a wrapping row, which also shortens long names.
//! The unit is laid out here: over the value axis of `bar` and `line`, under that of `hbar`.

use unicode_segmentation::UnicodeSegmentation;

use super::chart::{Axis, Chart, Kind, Tick, number_text};

/// The height between the lowest and the highest tick of `bar` and `line`.
pub const PLOT_HEIGHT: f32 = 220.;
/// How far a line's marker reaches from its middle, at most.
pub const MARKER: f32 = 4.;
/// The least room between the first and the last tick of `hbar`, and across for the others.
const MIN_PLOT: f32 = 120.;
const MIN_BAR: f32 = 6.;
const MIN_HBAR: f32 = 10.;
/// A few bars in a wide panel get no thicker.
const MAX_BAR: f32 = 48.;
const GROUP_GAP: f32 = 8.;
const POINT_STEP: f32 = 4.;
/// All points have markers from this far apart; closer, one about every `SPARSE_MARKERS`.
const MARKER_STEP: f32 = 10.;
const SPARSE_MARKERS: f32 = 40.;
/// Between two labels in a row, and between the labels beside the plot and the plot.
const LABEL_GAP: f32 = 6.;
/// Between a bar or a marker and its value, and over a row of labels.
const TEXT_GAP: f32 = 3.;
/// The most of the panel's width one name of `x` takes, unless its own place is wider.
const LABEL_SHARE: f32 = 0.4;
/// No name is cut to less than this, however narrow the panel.
const MIN_LABEL: f32 = 40.;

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

impl Rect {
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Touching is not overlapping.
    fn overlaps(&self, other: &Self) -> bool {
        const TOUCH: f32 = 0.01;
        self.x + TOUCH < other.right()
            && other.x + TOUCH < self.right()
            && self.y + TOUCH < other.bottom()
            && other.y + TOUCH < self.bottom()
    }
}

/// The font of all texts in a chart.
#[derive(Clone, Copy)]
pub struct Font<'a> {
    pub width: &'a dyn Fn(&str) -> f32,
    pub line_height: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    /// At least the available width; when it is more, the plot scrolls sideways.
    pub width: f32,
    pub height: f32,
    /// A line across the plot at each tick.
    pub grid: Vec<GridLine>,
    pub bars: Vec<Bar>,
    /// Each unbroken part of a line, of two points or more.
    pub lines: Vec<Line>,
    pub markers: Vec<Marker>,
    pub texts: Vec<Text>,
    /// Empty when the chart has no legend.
    pub legend: Vec<LegendEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridLine {
    pub from: Point,
    pub to: Point,
    /// At 0, where bars stand.
    pub zero: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    pub series: usize,
    pub area: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub series: usize,
    pub points: Vec<Point>,
}

/// A point of a line to mark in the shape of its series. A value without neighbours always is one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Marker {
    pub series: usize,
    pub at: Point,
}

impl Marker {
    /// As much room as any shape takes.
    fn area(&self) -> Rect {
        Rect { x: self.at.x - MARKER, y: self.at.y - MARKER, w: 2. * MARKER, h: 2. * MARKER }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Tick,
    /// A name of `x`.
    Label,
    Value,
    /// "–" for a bar that was not measured.
    Null,
    Unit,
}

/// One line of text, as wide as it was measured.
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    pub text: String,
    pub role: Role,
    pub area: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LegendEntry {
    pub series: usize,
    pub name: String,
    /// Nothing was measured: `chart::NO_DATA` goes with the name.
    pub empty: bool,
}

/// Lays `chart` out in a panel `available` wide. `None` when nothing was measured: then there are
/// only the title and `chart::NO_VALUES`.
pub fn layout(chart: &Chart, available: f32, font: Font) -> Option<Layout> {
    let axis = chart.axis()?;
    let available = if available.is_finite() { available.max(0.) } else { 0. };
    let mut out = match chart.kind {
        Kind::HBar => lying(chart, &axis, available, font),
        Kind::Bar | Kind::Line => upright(chart, &axis, available, font),
    };
    if chart.has_legend() {
        let entries = chart.series.iter().enumerate();
        out.legend =
            entries.map(|(series, s)| LegendEntry { series, name: s.name.clone(), empty: s.is_empty() }).collect();
    }
    Some(out)
}

/// `bar` and `line`: the values go up.
fn upright(chart: &Chart, axis: &Axis, available: f32, font: Font) -> Layout {
    let line = chart.kind == Kind::Line;
    let (items, series) = (chart.x.len() as f32, chart.series.len() as f32);
    let notes = notes(chart, font);
    let row = font.line_height;

    let left = widest(axis.ticks.iter().map(|t| (font.width)(&t.label))) + LABEL_GAP;
    let needed = if line { 2. * MARKER + (items - 1.) * POINT_STEP } else { items * (series * MIN_BAR + GROUP_GAP) };
    let room = (available - left).max(needed).max(MIN_PLOT).max(widest(notes.iter().map(|n| n.width)));
    let width = left + room;
    // Each item's part of the plot; the points of a line start and end at its edges.
    let slot = match line {
        true if items > 1. => (room - 2. * MARKER) / (items - 1.),
        _ => room / items,
    };
    let middle = |x: usize| match line {
        true if items > 1. => left + MARKER + x as f32 * slot,
        _ => left + (x as f32 + 0.5) * slot,
    };
    let thick = if line { 0. } else { ((slot - GROUP_GAP.max(slot / 4.)) / series).clamp(MIN_BAR, MAX_BAR) };
    let bar_middle = |s: usize, x: usize| middle(x) + (s as f32 + 0.5 - series / 2.) * thick;

    // Room for the values past the highest and the lowest tick, so that they meet no other text.
    let reach = if line { MARKER + TEXT_GAP } else { TEXT_GAP };
    let above = if notes.is_empty() { MARKER } else { row + reach };
    let below = if !line && notes.iter().any(|n| n.value < 0.) { row + TEXT_GAP } else { MARKER };
    let top = if chart.unit.is_some() { row } else { 0. } + above.max(row / 2.);
    let bottom = top + PLOT_HEIGHT;
    let labels_top = bottom + below.max(row / 2.) + TEXT_GAP;
    let y = |value: f64| bottom - axis.place(value) as f32 * PLOT_HEIGHT;

    let mut out = Layout { width, height: labels_top + row, ..Layout::default() };
    if let Some(unit) = &chart.unit {
        out.text(Role::Unit, cut(unit, width, font), 0., 0., font);
    }
    let ticks = axis.ticks.iter().map(|t| (bottom - y(t.value), row)).collect::<Vec<_>>();
    let step = step_apart(&ticks, zero_tick(axis), 0.);
    for (i, tick) in axis.ticks.iter().enumerate() {
        let y = y(tick.value);
        let (from, to) = (Point { x: left, y }, Point { x: width, y });
        out.grid.push(GridLine { from, to, zero: tick.value == 0. });
        if shown(i, step, zero_tick(axis)) {
            let w = (font.width)(&tick.label);
            out.text(Role::Tick, tick.label.clone(), left - LABEL_GAP - w, y - row / 2., font);
        }
    }

    for (s, series) in chart.series.iter().enumerate() {
        if !line {
            for (x, value) in series.values.iter().enumerate().filter_map(|(x, v)| Some((x, (*v)?))) {
                let (end, zero) = (y(value), y(0.));
                let area = Rect { x: bar_middle(s, x) - thick / 2., y: end.min(zero), w: thick, h: (end - zero).abs() };
                out.bars.push(Bar { series: s, area });
            }
            continue;
        }
        let every = if slot >= MARKER_STEP { 1 } else { (SPARSE_MARKERS / slot).ceil() as usize };
        for run in series.runs() {
            let at = |x: usize| Some(Point { x: middle(x), y: y(series.values[x]?) });
            let points: Vec<Point> = run.filter_map(at).collect();
            // From the start of each part, so that none is without one.
            out.markers.extend(points.iter().step_by(every).map(|at| Marker { series: s, at: *at }));
            if points.len() > 1 {
                out.lines.push(Line { series: s, points });
            }
        }
    }

    out.notes(&notes, font, |note| Point {
        x: within(bar_middle(note.series, note.x) - note.width / 2., note.width, left, width),
        y: match note.role {
            Role::Null => y(0.) - row,
            _ if note.value < 0. && !line => y(note.value) + TEXT_GAP,
            _ => y(note.value) - reach - row,
        },
    });

    let most = (available * LABEL_SHARE).max(if items > 1. { slot - LABEL_GAP } else { room }).max(MIN_LABEL);
    let labels: Vec<String> = chart.x.iter().map(|x| cut(x, most, font)).collect();
    let centred = |(x, label): (usize, &String)| centred(middle(x), (font.width)(label), width);
    let places: Vec<(f32, f32)> = labels.iter().enumerate().map(centred).collect();
    let step = step_apart(&places, 0, LABEL_GAP);
    for (label, (x, _)) in labels.into_iter().zip(places).step_by(step) {
        out.text(Role::Label, label, x, labels_top, font);
    }
    out
}

/// `hbar`: the values go right, the items down.
fn lying(chart: &Chart, axis: &Axis, available: f32, font: Font) -> Layout {
    let (items, series) = (chart.x.len() as f32, chart.series.len() as f32);
    let notes = notes(chart, font);
    let row = font.line_height;

    let most = (available * LABEL_SHARE).max(MIN_LABEL);
    let labels: Vec<String> = chart.x.iter().map(|x| cut(x, most, font)).collect();
    let beside = widest(labels.iter().map(|l| (font.width)(l))) + LABEL_GAP;
    let least = widest(notes.iter().map(|n| n.width)).max(MIN_PLOT);
    let room = (available - beside).max(least);
    // How far past the plot, to the left and the right, the texts reach when it is `plot` wide.
    let over = |plot: f32| {
        let half = |tick: usize| (font.width)(&axis.ticks[tick].label) / 2.;
        let (mut left, mut right) = ((half(0) - beside).max(0.), half(axis.ticks.len() - 1));
        for note in &notes {
            let (to, reach) = (axis.place(note.value) as f32 * plot, note.width + TEXT_GAP);
            if note.value < 0. { left = left.max(reach - to) } else { right = right.max(reach - (plot - to)) }
        }
        (left, right)
    };
    // First as if every bar went to the edge: the plot only gets wider from there. Where there is
    // not enough room, a value moves over its bar rather than have the plot scroll.
    let (l, r) = over(0.);
    let (l, r) = over((room - l - r).max(least));
    let fits = ((room - least) / (l + r).max(1.)).min(1.);
    let (l, r) = (l * fits, r * fits);
    let (left, plot) = (beside + l, room - l - r);
    let width = beside + room;
    let x = |value: f64| left + axis.place(value) as f32 * plot;

    // Thick enough that the texts of neighbours don't meet: values everywhere, or a "–" at the edge.
    let thick = (if chart.writes_values() { row } else { row - GROUP_GAP }).max(MIN_HBAR);
    let slot = (series * thick).max(row) + GROUP_GAP;
    let middle = |x: usize| (x as f32 + 0.5) * slot;
    let bar_middle = |s: usize, x: usize| middle(x) + (s as f32 + 0.5 - series / 2.) * thick;
    let bottom = items * slot;
    let ticks_top = bottom + TEXT_GAP;
    let height = ticks_top + if chart.unit.is_some() { 2. * row } else { row };

    let mut out = Layout { width, height, ..Layout::default() };
    let centred = |tick: &Tick| centred(x(tick.value), (font.width)(&tick.label), width);
    let places: Vec<(f32, f32)> = axis.ticks.iter().map(centred).collect();
    let step = step_apart(&places, zero_tick(axis), LABEL_GAP);
    for (i, (tick, (label_x, _))) in axis.ticks.iter().zip(places).enumerate() {
        let x = x(tick.value);
        out.grid.push(GridLine { from: Point { x, y: 0. }, to: Point { x, y: bottom }, zero: tick.value == 0. });
        if shown(i, step, zero_tick(axis)) {
            out.text(Role::Tick, tick.label.clone(), label_x, ticks_top, font);
        }
    }
    if let Some(unit) = &chart.unit {
        let unit = cut(unit, width, font);
        let w = (font.width)(&unit);
        out.text(Role::Unit, unit, width - w, ticks_top + row, font);
    }

    for (s, series) in chart.series.iter().enumerate() {
        for (i, value) in series.values.iter().enumerate().filter_map(|(i, v)| Some((i, (*v)?))) {
            let (end, zero) = (x(value), x(0.));
            let area = Rect { x: end.min(zero), y: bar_middle(s, i) - thick / 2., w: (end - zero).abs(), h: thick };
            out.bars.push(Bar { series: s, area });
        }
    }
    out.notes(&notes, font, |note| {
        let end = x(note.value);
        let at = if note.value < 0. { end - TEXT_GAP - note.width } else { end + TEXT_GAP };
        Point { x: within(at, note.width, beside, width), y: bar_middle(note.series, note.x) - row / 2. }
    });
    for (i, label) in labels.into_iter().enumerate() {
        let w = (font.width)(&label);
        out.text(Role::Label, label, beside - LABEL_GAP - w, middle(i) - row / 2., font);
    }
    out
}

/// A text at a value: the value itself, or "–" on 0.
struct Note {
    role: Role,
    text: String,
    width: f32,
    series: usize,
    x: usize,
    value: f64,
}

/// The "–"s of bars, which are always there, then the values in the order they are placed.
fn notes(chart: &Chart, font: Font) -> Vec<Note> {
    let mut notes = Vec::new();
    let mut add = |role, text: String, series, x, value| {
        notes.push(Note { role, width: (font.width)(&text), text, series, x, value });
    };
    let values =
        || chart.series.iter().enumerate().flat_map(|(s, y)| y.values.iter().enumerate().map(move |(x, v)| (s, x, *v)));
    if chart.kind != Kind::Line {
        for (s, x, _) in values().filter(|(.., v)| v.is_none()) {
            add(Role::Null, "–".into(), s, x, 0.);
        }
    }
    if chart.writes_values() {
        for (s, x, value) in values().filter_map(|(s, x, v)| Some((s, x, v?))) {
            add(Role::Value, number_text(value), s, x, value);
        }
    }
    notes
}

impl Layout {
    fn text(&mut self, role: Role, text: String, x: f32, y: f32, font: Font) {
        let area = Rect { x, y, w: (font.width)(&text), h: font.line_height };
        self.texts.push(Text { text, role, area });
    }

    /// Puts `notes` where `place` says. A value is left out where it would cover part of another
    /// note, or of another series' marker, which has to be there already: it would seem to belong
    /// to that one.
    fn notes(&mut self, notes: &[Note], font: Font, place: impl Fn(&Note) -> Point) {
        let mut placed: Vec<Rect> = Vec::new();
        for note in notes {
            let Point { x, y } = place(note);
            let area = Rect { x, y, w: note.width, h: font.line_height };
            let others = self.markers.iter().filter(|m| m.series != note.series).map(Marker::area);
            if note.role == Role::Null || !placed.iter().copied().chain(others).any(|p| p.overlaps(&area)) {
                placed.push(area);
                self.texts.push(Text { text: note.text.clone(), role: note.role, area });
            }
        }
    }
}

fn widest(widths: impl Iterator<Item = f32>) -> f32 {
    widths.fold(0., f32::max)
}

/// Where something `size` long starts so that it stays between `low` and `high`.
fn within(start: f32, size: f32, low: f32, high: f32) -> f32 {
    start.min(high - size).max(low)
}

/// A label `size` wide with its middle at `middle`, as far as it stays in the layout: its start
/// and its size.
fn centred(middle: f32, size: f32, width: f32) -> (f32, f32) {
    (within(middle - size / 2., size, 0., width), size)
}

/// The tick that keeps its label when not all have room.
fn zero_tick(axis: &Axis) -> usize {
    axis.ticks.iter().position(|t| t.value == 0.).unwrap_or(0)
}

/// Whether item `i` is among every `step`th, counted from `from` both ways.
fn shown(i: usize, step: usize, from: usize) -> bool {
    i.abs_diff(from).is_multiple_of(step)
}

/// The least step, counted from item `from`, at which the items stay `gap` apart. `places`: where
/// each starts and how long it is.
fn step_apart(places: &[(f32, f32)], from: usize, gap: f32) -> usize {
    let fits = |step: &usize| {
        let mut free = f32::NEG_INFINITY;
        places.iter().enumerate().filter(|(i, _)| shown(*i, *step, from)).all(|(_, (start, size))| {
            let fits = *start >= free;
            free = start + size + gap;
            fits
        })
    };
    (1..places.len()).find(fits).unwrap_or(places.len().max(1))
}

/// `text`, or as much of it as fits in `most` with "…".
fn cut(text: &str, most: f32, font: Font) -> String {
    if (font.width)(text) <= most {
        return text.into();
    }
    let with_mark = |end: usize| format!("{}…", text[..end].trim_end());
    let ends: Vec<usize> = text.grapheme_indices(true).map(|(at, _)| at).collect();
    let fitting = ends.partition_point(|end| (font.width)(&with_mark(*end)) <= most);
    with_mark(ends[fitting.saturating_sub(1)])
}

#[cfg(test)]
#[path = "chart_layout_tests.rs"]
mod tests;
