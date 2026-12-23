use super::*;
use crate::drawing::chart::Series;

const ROW: f32 = 16.;

fn measure(text: &str) -> f32 {
    text.chars().map(|c| if c.is_ascii() { 6. } else { 11. }).sum()
}

fn lay(chart: &Chart, available: f32) -> Layout {
    layout(chart, available, Font { width: &measure, line_height: ROW }).unwrap_or_else(|| panic!("no axis: {chart:?}"))
}

fn chart(kind: Kind, x: &[&str], series: &[&[Option<f64>]]) -> Chart {
    let series = series.iter().enumerate().map(|(i, values)| Series { name: format!("s{i}"), values: values.to_vec() });
    let x = x.iter().map(|x| x.to_string()).collect();
    Chart { kind, title: "t".into(), unit: None, x, series: series.collect() }
}

/// `count` items named by their number, with these values over and over.
fn many(kind: Kind, count: usize, values: &[Option<f64>]) -> Chart {
    let x: Vec<String> = (0..count).map(|i| i.to_string()).collect();
    let values: Vec<_> = values.iter().copied().cycle().take(count).collect();
    chart(kind, &x.iter().map(String::as_str).collect::<Vec<_>>(), &[&values])
}

fn texts(layout: &Layout, role: Role) -> Vec<&Text> {
    layout.texts.iter().filter(|t| t.role == role).collect()
}

fn words(layout: &Layout, role: Role) -> Vec<&str> {
    texts(layout, role).iter().map(|t| t.text.as_str()).collect()
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

#[test]
fn upright_bars_stand_on_zero_and_fill_the_width() {
    let mut c = chart(Kind::Bar, &["가", "나"], &[&[Some(40.), Some(-20.)], &[None, Some(0.)]]);
    c.unit = Some("건".into());
    let l = lay(&c, 340.);
    assert_eq!(l.width, 340.);
    let zero = l.grid.iter().find(|g| g.zero).unwrap().from.y;
    assert_eq!(l.grid.iter().filter(|g| g.zero).count(), 1);
    let [up, down, none] = l.bars[..] else { panic!("{:?}", l.bars) };
    assert_eq!((up.series, down.series, none.series), (0, 0, 1));
    assert!(near(up.area.bottom(), zero) && near(down.area.y, zero) && none.area.h == 0.);
    assert!(near(up.area.h, down.area.h * 2.));
    // Two series side by side, in the middle of their half.
    let left = l.grid[0].from.x;
    let half = (340. - left) / 2.;
    assert!(near(up.area.right(), left + half / 2.) && near(none.area.x, left + half * 1.5));
    assert!(near(none.area.x, down.area.right()));

    // Over the upper ones, under the lower one, and "–" only where nothing was measured.
    assert_eq!(words(&l, Role::Value), ["40", "-20", "0"]);
    let values = texts(&l, Role::Value);
    assert!(values[0].area.bottom() < up.area.y && values[1].area.y > down.area.bottom());
    let [dash] = texts(&l, Role::Null)[..] else { panic!("{:?}", l.texts) };
    assert!(near(dash.area.bottom(), zero) && near(dash.area.x + dash.area.w / 2., up.area.right() + up.area.w / 2.));

    assert_eq!(words(&l, Role::Label), ["가", "나"]);
    assert_eq!(words(&l, Role::Unit), ["건"]);
    assert_eq!(l.legend.iter().map(|e| (e.series, e.empty)).collect::<Vec<_>>(), [(0, false), (1, false)]);
}

#[test]
fn lying_bars_go_down_in_order_and_right_from_zero() {
    let mut c = chart(Kind::HBar, &["인증", "파서"], &[&[Some(40.), Some(-20.)], &[None, Some(0.)]]);
    c.unit = Some("ms".into());
    let l = lay(&c, 340.);
    assert_eq!(l.width, 340.);
    let zero = l.grid.iter().find(|g| g.zero).unwrap().from.x;
    let [right, left, none] = l.bars[..] else { panic!("{:?}", l.bars) };
    assert!(near(right.area.x, zero) && near(left.area.right(), zero) && none.area.w == 0.);
    assert!(right.area.bottom() < left.area.y && near(left.area.bottom(), none.area.y));
    let values = texts(&l, Role::Value);
    assert_eq!(words(&l, Role::Value), ["40", "-20", "0"]);
    assert!(values[0].area.x > right.area.right() && values[1].area.right() < left.area.x);
    let [dash] = texts(&l, Role::Null)[..] else { panic!("{:?}", l.texts) };
    assert!(near(dash.area.x, zero + TEXT_GAP) && near(dash.area.y, right.area.bottom()));
    let labels = texts(&l, Role::Label);
    assert!(near(labels[0].area.right(), labels[1].area.right()) && labels[0].area.y < labels[1].area.y);
    // The unit is under the ticks, at the right.
    let unit = texts(&l, Role::Unit)[0];
    assert!(near(unit.area.right(), 340.) && near(unit.area.y, texts(&l, Role::Tick)[0].area.bottom()));
}

#[test]
fn bars_are_neither_too_thin_nor_too_thick() {
    // One bar in a wide panel, in the middle of the plot.
    let l = lay(&many(Kind::Bar, 1, &[Some(1.)]), 700.);
    let bar = l.bars[0].area;
    assert_eq!((l.width, bar.w), (700., MAX_BAR));
    assert!(near(bar.x + bar.w / 2., (l.grid[0].from.x + 700.) / 2.));

    // The most bars, 4 to an item: wider than the panel, and at their least.
    let some: Vec<Option<f64>> = vec![Some(1.); 15];
    let c = chart(Kind::Bar, &["x"; 15], &[&some, &some, &some, &some]);
    let l = lay(&c, 340.);
    assert!(near(l.width, l.grid[0].from.x + 15. * (4. * MIN_BAR + GROUP_GAP)), "{}", l.width);
    assert!(l.bars.iter().all(|b| near(b.area.w, MIN_BAR)));
    // The same lying down: only higher.
    let l = lay(&Chart { kind: Kind::HBar, ..c }, 340.);
    assert_eq!(l.width, 340.);
    assert!(l.bars.iter().all(|b| b.area.h >= MIN_HBAR));
}

#[test]
fn bars_that_were_not_measured_have_a_dash_however_many_values_there_are() {
    for kind in [Kind::Bar, Kind::HBar] {
        let l = lay(&many(kind, 40, &[Some(0.), None, Some(3.)]), 340.);
        assert_eq!(words(&l, Role::Null).len(), 13, "{kind:?}");
        assert!(words(&l, Role::Value).is_empty(), "{kind:?}: too many to write");
        assert_eq!(l.bars.len(), 27, "{kind:?}");
    }
    assert!(words(&lay(&many(Kind::Line, 40, &[Some(0.), None]), 340.), Role::Null).is_empty());
}

#[test]
fn a_line_breaks_where_nothing_was_measured() {
    let values = [Some(1.), None, Some(2.), Some(3.), None, None, Some(4.)];
    let l = lay(&many(Kind::Line, 7, &values), 340.);
    let [line] = &l.lines[..] else { panic!("{:?}", l.lines) };
    assert_eq!(line.points.len(), 2);
    // Every value has its marker here, the ones on their own too.
    assert_eq!(l.markers.len(), 4);
    assert_eq!(l.markers[1].at, line.points[0]);
    assert!(near(l.markers[0].at.x, l.grid[0].from.x + MARKER) && near(l.markers[3].at.x, 340. - MARKER));
    assert_eq!(words(&l, Role::Value), ["1", "2", "3", "4"]);
    for (value, marker) in texts(&l, Role::Value).iter().zip(&l.markers) {
        assert!(value.area.bottom() < marker.at.y - MARKER);
    }
}

#[test]
fn a_dense_line_has_fewer_markers_but_all_lone_ones() {
    let mut values: Vec<Option<f64>> = (0..100).map(|i| Some(i as f64)).collect();
    for gap in [50, 52] {
        values[gap] = None;
    }
    let l = lay(&many(Kind::Line, 100, &values), 340.);
    assert!(l.width > 340., "100 points, 4 apart");
    assert_eq!(l.lines.iter().map(|line| line.points.len()).collect::<Vec<_>>(), [50, 47]);
    // Every 10th of each part, and the lone one between them.
    assert_eq!(l.markers.len(), 5 + 1 + 5);
    let lone = l.markers[5].at.x;
    assert!(l.lines[0].points[49].x < lone && lone < l.lines[1].points[0].x);
    // Far enough apart: all of them.
    assert_eq!(lay(&many(Kind::Line, 30, &[Some(1.), Some(2.)]), 340.).markers.len(), 30);
}

#[test]
fn a_value_that_would_cover_another_is_left_out() {
    // The second series' are at the same places.
    let same = [Some(5.), Some(6.)];
    let l = lay(&chart(Kind::Line, &["a", "b"], &[&same, &same]), 340.);
    assert_eq!(words(&l, Role::Value), ["5", "6"]);
    // The first series' 50 would be on the marker of the 55 over it.
    let l = lay(&chart(Kind::Line, &["a", "b"], &[&[Some(50.), Some(0.)], &[Some(55.), Some(100.)]]), 340.);
    assert_eq!((words(&l, Role::Value), l.markers.len()), (vec!["0", "55", "100"], 4));
    // A marker of its own line is no reason: in this narrow one each value is on the next one's.
    let rising: Vec<_> = (0..12).map(|i| Some(if i < 11 { 500 + i * 9 } else { 600 } as f64)).collect();
    let l = lay(&many(Kind::Line, 12, &rising), 0.);
    let values = texts(&l, Role::Value);
    assert_eq!(values.len(), 12);
    assert!(values.iter().zip(&l.markers[1..]).all(|(value, next)| value.area.overlaps(&next.area())));
    // A "–" is there first: the 0 beside it is left out, not the "–".
    let zeros = [Some(1234567.), Some(0.0000001)];
    let c = chart(Kind::Bar, &["a", "b"], &[&zeros, &[None, None], &[None, None], &[None, None]]);
    let l = lay(&c, 0.);
    assert_eq!((words(&l, Role::Null).len(), words(&l, Role::Value)), (6, vec!["1,234,567"]));
}

#[test]
fn labels_that_do_not_fit_are_thinned_out_evenly() {
    let months: Vec<String> = (1..=24).map(|m| format!("{m:02}월")).collect();
    let months: Vec<&str> = months.iter().map(String::as_str).collect();
    let values = [Some(1.); 24];
    for (available, shown) in [(900., 24), (500., 12), (340., 8)]
    // each 23 wide, and 6 between them
    {
        let l = lay(&chart(Kind::Line, &months, &[&values]), available);
        let step = 24 / shown;
        let every: Vec<&str> = months.iter().copied().step_by(step).collect();
        assert_eq!(words(&l, Role::Label), every, "{available}");
    }
}

#[test]
fn long_labels_end_in_an_ellipsis() {
    let long = "긴 이름의 항목👨‍👩‍👧이 계속 이어져서 자리를 넘는다";
    for kind in [Kind::Bar, Kind::HBar, Kind::Line] {
        let l = lay(&chart(kind, &[long, "b", "c"], &[&[Some(1.), Some(2.), Some(3.)]]), 340.);
        let labels = texts(&l, Role::Label);
        // Upright, its own place is a little wider than that.
        let most = if kind == Kind::HBar { 340. * LABEL_SHARE } else { 150. };
        assert!(labels[0].text.ends_with('…') && labels[0].area.w <= most, "{kind:?}: {labels:?}");
        assert_eq!(l.width, 340.);
    }
    // The only one has the whole plot, not more.
    let l = lay(&chart(Kind::Bar, &[&long.repeat(3)], &[&[Some(1.)]]), 340.);
    let label = texts(&l, Role::Label)[0];
    assert!(label.text.ends_with('…') && label.area.w > 340. * 0.8 && label.area.right() <= 340.);

    let font = Font { width: &measure, line_height: ROW };
    for (text, most, cut_to) in [
        ("가나다", 33., "가나다"),
        ("가나다", 32., "가…"),
        ("가 나다", 32., "가…"),
        ("abcdef", 35., "abcd…"),
        // A family is one letter: all of it or nothing (it measures 55 here).
        ("👨‍👩‍👧abc", 72., "👨‍👩‍👧a…"),
        ("👨‍👩‍👧abc", 65., "…"),
        ("가나다", 0., "…"),
    ] {
        assert_eq!(cut(text, most, font), cut_to, "{text} in {most}");
    }
}

#[test]
fn a_chart_without_values_has_no_layout() {
    let font = Font { width: &measure, line_height: ROW };
    for kind in [Kind::Bar, Kind::HBar, Kind::Line] {
        assert_eq!(layout(&many(kind, 3, &[None]), 340., font), None);
    }
    let l = lay(&chart(Kind::Bar, &["a"], &[&[Some(1.)], &[None]]), 340.);
    assert_eq!(l.legend[1], LegendEntry { series: 1, name: "s1".into(), empty: true });
    assert!(lay(&many(Kind::Bar, 3, &[Some(1.)]), 340.).legend.is_empty(), "one series");
}

/// Any chart `chart::read` could give.
fn random_chart(next: &mut impl FnMut(usize) -> usize) -> Chart {
    const WORDS: [&str; 8] =
        ["a", "월", "처리 시간 ", "abc def ", "👨‍👩‍👧", "2026-12-23", "…", "아주긴이름이라서자리를넘는항목"];
    let kind = [Kind::Bar, Kind::HBar, Kind::Line][next(3)];
    let series = 1 + next(4);
    let most = (if kind == Kind::Line { 400 } else { 60 }) / series;
    let up_to = [3, 12, most][next(3)].min(most);
    let items = 1 + next(up_to);
    // The values of a chart are mostly of one size.
    let size = [1., 100., 1e6, 1e15, 1e-3, 1e-9, 1e-310, 12345.678][next(8)];
    let (sign, nulls) = (next(3), next(4));
    let mut value = || {
        if next(6) < nulls {
            return None;
        }
        let part = next(1_000_001) as f64 / 1e6;
        let value = [0., 1., part, part, part, part.round()][next(6)] * if next(12) == 0 { 1e15 } else { size };
        let value = if sign == 0 || (sign == 1 && next(2) == 0) { -value } else { value };
        Some(if value == 0. { 0. } else { value })
    };
    let values: Vec<Vec<Option<f64>>> = (0..series).map(|_| (0..items).map(|_| value()).collect()).collect();
    let mut name = |words: usize| (0..=next(words)).map(|_| WORDS[next(WORDS.len())]).collect::<String>();
    let x: Vec<String> = (0..items).map(|_| name(4)).collect();
    let unit = (name(3).len() % 2 == 0).then(|| name(2));
    let series = values.into_iter().enumerate().map(|(i, values)| Series { name: format!("s{i}"), values });
    Chart { kind, title: "t".into(), unit, x, series: series.collect() }
}

fn assert_apart(what: &str, texts: &[&Text]) {
    for (i, a) in texts.iter().enumerate() {
        for b in &texts[i + 1..] {
            assert!(!a.area.overlaps(&b.area), "{what}: {a:?} {b:?}");
        }
    }
}

fn check(c: &Chart, available: f32) {
    let l = lay(c, available);
    assert_eq!(l, lay(c, available), "the same each time");

    // Everything is inside.
    assert!(l.width.is_finite() && l.height.is_finite() && l.width >= available);
    // The screen asks for the height, and for the legend, before it knows the width and the font.
    let any = layout(c, 0., Font { width: &|_| 0., line_height: ROW }).unwrap();
    assert_eq!((any.height, &any.legend), (l.height, &l.legend), "{available}");
    let inside = |x: f32, y: f32| {
        assert!((-0.01..=l.width + 0.01).contains(&x) && (-0.01..=l.height + 0.01).contains(&y), "{x} {y}");
    };
    for area in l.bars.iter().map(|b| b.area).chain(l.texts.iter().map(|t| t.area)) {
        assert!(area.w >= 0. && area.h >= 0.);
        inside(area.x, area.y);
        inside(area.right(), area.bottom());
    }
    for at in l.markers.iter().map(|m| m.at) {
        inside(at.x - MARKER, at.y - MARKER);
        inside(at.x + MARKER, at.y + MARKER);
    }
    for at in l.lines.iter().flat_map(|line| &line.points).chain(l.grid.iter().flat_map(|g| [&g.from, &g.to])) {
        inside(at.x, at.y);
    }

    // Texts of a kind don't meet, nor do values and the labels around the plot.
    let all = |roles: &[Role]| l.texts.iter().filter(|t| roles.contains(&t.role)).collect::<Vec<_>>();
    assert_apart("around", &all(&[Role::Tick, Role::Label, Role::Unit]));
    assert_apart("values", &all(&[Role::Value]));
    for value in all(&[Role::Value, Role::Null]) {
        let around = all(&[Role::Tick, Role::Label, Role::Unit]);
        assert!(!around.iter().any(|t| t.area.overlaps(&value.area)), "{value:?} {around:?}");
    }
    for value in all(&[Role::Value]) {
        assert!(!all(&[Role::Null]).iter().any(|t| t.area.overlaps(&value.area)), "{value:?}");
    }
    assert!(!all(&[Role::Label]).is_empty() && !all(&[Role::Tick]).is_empty());

    let measured = c.series.iter().flat_map(|s| &s.values).flatten().count();
    let places = c.x.len() * c.series.len();
    if c.writes_values() {
        assert!(!all(&[Role::Value]).is_empty() || !all(&[Role::Null]).is_empty());
    } else {
        assert!(all(&[Role::Value]).is_empty());
    }
    if c.kind == Kind::Line {
        assert!(l.bars.is_empty() && all(&[Role::Null]).is_empty());
        for (s, series) in c.series.iter().enumerate() {
            let runs = series.runs();
            let lines: Vec<&Line> = l.lines.iter().filter(|line| line.series == s).collect();
            let sizes: Vec<usize> = lines.iter().map(|line| line.points.len()).collect();
            assert_eq!(sizes, runs.iter().map(|r| r.len()).filter(|n| *n > 1).collect::<Vec<_>>());
            for step in lines.iter().flat_map(|line| line.points.windows(2)) {
                assert!(step[1].x - step[0].x >= POINT_STEP - 0.01);
            }
            // Each part has one, so a lone value does.
            assert!(l.markers.iter().filter(|m| m.series == s).count() >= runs.len());
        }
        if c.writes_values() {
            // So few values all have their markers, in the same order.
            assert_eq!(l.markers.len(), measured);
            let values = c.series.iter().flat_map(|s| &s.values).flatten();
            // Where each value would be, but for those on another series' marker.
            let free: Vec<(String, Rect)> = values
                .zip(&l.markers)
                .map(|(value, own)| {
                    let text = number_text(*value);
                    let w = measure(&text);
                    let x = within(own.at.x - w / 2., w, l.grid[0].from.x, l.width);
                    (own.series, text, Rect { x, y: own.at.y - MARKER - TEXT_GAP - ROW, w, h: ROW })
                })
                .filter(|(s, _, area)| !l.markers.iter().any(|m| m.series != *s && m.area().overlaps(area)))
                .map(|(_, text, area)| (text, area))
                .collect();
            let shown = all(&[Role::Value]);
            for value in &shown {
                assert!(free.iter().any(|(text, area)| (text, area) == (&value.text, &value.area)), "{value:?}");
            }
            // And none is missing without a reason.
            for (text, area) in &free {
                assert!(shown.iter().any(|t| t.area.overlaps(area)), "{text} {area:?}");
            }
        }
        return;
    }
    assert!(l.lines.is_empty() && l.markers.is_empty());
    assert_eq!((l.bars.len(), all(&[Role::Null]).len()), (measured, places - measured));
    for (i, a) in l.bars.iter().enumerate() {
        let spare = if c.kind == Kind::HBar { a.area.h - MIN_HBAR } else { a.area.w - MIN_BAR };
        assert!(spare >= -0.01, "{a:?}");
        for b in &l.bars[i + 1..] {
            assert!(!a.area.overlaps(&b.area), "{a:?} {b:?}");
        }
    }
    if c.kind == Kind::HBar {
        let widest = widest(all(&[Role::Label]).iter().map(|t| t.area.w));
        assert!(widest <= (available * LABEL_SHARE).max(MIN_LABEL), "{widest}");
        assert_eq!(all(&[Role::Label]).len(), c.x.len());
        let least = l.texts.iter().filter(|t| t.role == Role::Value).map(|t| t.area.w).fold(MIN_PLOT, f32::max);
        // It scrolls only when the names and the least plot need it.
        assert!(l.width <= available.max(widest + LABEL_GAP + least) + 0.01, "{} in {available}", l.width);
    }
}

/// C5: any chart, at the widths of a chat and at ones it should never have.
#[test]
fn any_chart_is_laid_out_without_overlaps_and_inside_its_bounds() {
    let mut seed = 7u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let mut laid = 0;
    for i in 0..3_000 {
        let c = random_chart(&mut next);
        if c.axis().is_none() {
            continue;
        }
        laid += 1;
        for available in [300., 340., 700., [0., 1., 60., 5000.][i % 4]] {
            let run = std::panic::catch_unwind(|| check(&c, available));
            assert!(run.is_ok(), "{available}: {c:?}");
        }
    }
    assert!(laid > 2_500, "{laid}");
    for available in [f32::NAN, f32::INFINITY, -1.] {
        assert_eq!(
            lay(&many(Kind::Bar, 2, &[Some(1.)]), available).width,
            lay(&many(Kind::Bar, 2, &[Some(1.)]), 0.).width
        );
    }
}
