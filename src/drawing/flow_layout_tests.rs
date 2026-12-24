use super::super::flow::tests::{Rng, random_source};
use super::super::flow::{MAX_EDGES, MAX_NODES, read};
use super::*;

/// About what the app's font has: Korean and emoji wide, the rest narrow.
fn width(text: &str) -> f32 {
    text.chars()
        .map(|c| {
            if c >= '\u{1100}' {
                13.
            } else if is_mark(c) {
                0.
            } else {
                7.2
            }
        })
        .sum()
}

fn is_mark(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}' | '\u{200d}')
}

fn flow(code: &str) -> Flow {
    read(code, code.len()).unwrap_or_else(|e| panic!("{code}: {e}"))
}

pub fn placed(flow: &Flow) -> Layout {
    let texts =
        measure(flow, &Font { width: &width, line_height: 20. }, &Font { width: &width, line_height: 18. }, &APP);
    lay_out(flow, texts, &APP)
}

fn overlap(a: &Rect, b: &Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// The rectangle of a piece of an edge, which has no width.
fn piece(p: &[Point]) -> Rect {
    let (a, b) = (p[0], p[1]);
    Rect { x: a.x.min(b.x), y: a.y.min(b.y), w: (a.x - b.x).abs(), h: (a.y - b.y).abs() }
}

/// Whether `p` is on the border of node `i`.
fn on_border(flow: &Flow, layout: &Layout, i: usize, p: Point) -> bool {
    let r = layout.nodes[i].rect;
    let (dx, dy) = ((p.x - r.x - r.w / 2.).abs() / (r.w / 2.), (p.y - r.y - r.h / 2.).abs() / (r.h / 2.));
    let off = if flow.nodes[i].shape == Shape::Diamond { dx + dy } else { dx.max(dy) };
    (off - 1.).abs() < 0.01
}

/// Whether a level or upright piece gets inside of the diamond in `r`.
fn is_in_diamond(r: &Rect, piece: &Rect) -> bool {
    let (cx, cy) = (r.x + r.w / 2., r.y + r.h / 2.);
    // The piece's point nearest to the middle is the farthest inside.
    let (x, y) = (cx.clamp(piece.x, piece.x + piece.w), cy.clamp(piece.y, piece.y + piece.h));
    (x - cx).abs() / (r.w / 2.) + (y - cy).abs() / (r.h / 2.) < 0.99
}

/// M4: what holds for every picture. Returns how many pairs of edges run on top of each other for
/// a stretch.
fn check(flow: &Flow, layout: &Layout) -> usize {
    let whole = Rect { x: 0., y: 0., w: layout.width, h: layout.height };
    let inside = |r: &Rect| r.x >= 0. && r.y >= 0. && r.x + r.w <= whole.w && r.y + r.h <= whole.h;
    assert!((layout.nodes.len(), layout.edges.len()) == (flow.nodes.len(), flow.edges.len()));
    let texts: Vec<(usize, &Block)> =
        layout.edges.iter().enumerate().filter_map(|(i, e)| e.text.as_ref().map(|t| (i, t))).collect();
    let blocks: Vec<&Block> = layout.nodes.iter().chain(texts.iter().map(|t| t.1)).collect();
    for (i, a) in blocks.iter().enumerate() {
        assert!(inside(&a.rect), "{:?} is outside of {whole:?}", a.rect);
        for b in &blocks[i + 1..] {
            assert!(!overlap(&a.rect, &b.rect), "{:?} and {:?} overlap", a.lines, b.lines);
        }
    }
    let letters = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    for (n, b) in flow.nodes.iter().zip(&layout.nodes) {
        assert_eq!(letters(&n.text), letters(&b.lines.concat()));
    }
    for (i, (e, route)) in flow.edges.iter().zip(&layout.edges).enumerate() {
        assert_eq!(e.text.as_deref().map(letters), route.text.as_ref().map(|t| letters(&t.lines.concat())));
        let p = &route.points;
        let name = format!("{} to {}: {p:?}", flow.nodes[e.from].id, flow.nodes[e.to].id);
        assert!(p.len() >= 2 && on_border(flow, layout, e.from, p[0]), "{name}");
        assert!(on_border(flow, layout, e.to, p[p.len() - 1]), "{name}");
        for piece in p.windows(2).map(piece) {
            assert!(inside(&piece) && (piece.w == 0.) != (piece.h == 0.), "{name}");
            for (n, node) in layout.nodes.iter().enumerate() {
                let over = if flow.nodes[n].shape == Shape::Diamond {
                    is_in_diamond(&node.rect, &piece)
                } else {
                    overlap(&piece, &node.rect)
                };
                assert!(!over, "{name} runs over {}", flow.nodes[n].id);
                // Others' diamonds also have the room around them to themselves.
                assert!(n == e.from || n == e.to || !overlap(&piece, &node.rect), "{name} is at {}", flow.nodes[n].id);
            }
            for (of, text) in &texts {
                assert!(*of == i || !overlap(&piece, &text.rect), "{name} runs over {:?}", text.lines);
            }
        }
        if let Some(text) = &route.text {
            let middle =
                Rect { x: text.rect.x + text.rect.w / 2. - 1., y: text.rect.y + text.rect.h / 2. - 1., w: 2., h: 2. };
            assert!(p.windows(2).any(|w| overlap(&piece(w), &middle)), "{name} has its text elsewhere");
        }
        // The straight end has room for an arrow head.
        for end in [&p[..2], &p[p.len() - 2..]] {
            let end = piece(end);
            assert!(end.w + end.h >= ARROW_ROOM, "{name}");
        }
    }
    // Where edges reach a node, each has its own place.
    let ends = |n: usize| -> Vec<Point> {
        let of = flow.edges.iter().zip(&layout.edges);
        of.flat_map(|(e, r)| [(e.from, r.points[0]), (e.to, r.points[r.points.len() - 1])])
            .filter(|(node, _)| *node == n)
            .map(|(_, p)| p)
            .collect()
    };
    for (n, node) in flow.nodes.iter().enumerate() {
        let ends = ends(n);
        for (i, a) in ends.iter().enumerate() {
            let near = ends[i + 1..].iter().find(|b| (a.x - b.x).abs() + (a.y - b.y).abs() < 8.);
            assert!(near.is_none(), "{}: {a:?} and {near:?}", node.id);
        }
    }
    let mut on_top = 0;
    for (i, a) in layout.edges.iter().enumerate() {
        for b in &layout.edges[i + 1..] {
            assert!(a.points != b.points && !a.points.iter().rev().eq(b.points.iter()), "two edges are one");
            // Side by side and nearer than two lines can be told apart.
            let shared = |a: Rect, b: Rect| {
                let w = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
                let h = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
                let upright = a.w == 0. && b.w == 0. && w > -NEAR && h > 4.;
                upright || (a.h == 0. && b.h == 0. && h > -NEAR && w > 4.)
            };
            let any = a.points.windows(2).any(|a| b.points.windows(2).any(|b| shared(piece(a), piece(b))));
            on_top += usize::from(any);
        }
    }
    on_top
}

/// Turns that go aside by less than a gap: they look like a mistake.
fn jogs(flow: &Flow, layout: &Layout, show: bool) -> usize {
    let mut count = 0;
    for (e, r) in flow.edges.iter().zip(&layout.edges) {
        for (at, w) in r.points.windows(2).enumerate().skip(1) {
            let p = piece(w);
            if at + 2 < r.points.len() && p.w + p.h < 8. {
                count += 1;
                if show {
                    println!("  {} to {}: {}", flow.nodes[e.from].id, flow.nodes[e.to].id, p.w + p.h);
                }
            }
        }
    }
    count
}

/// The picture as an SVG, for eyes. The app draws its own.
fn svg(flow: &Flow, layout: &Layout) -> String {
    let esc = |t: &str| t.replace('&', "&amp;").replace('<', "&lt;");
    let text = |b: &Block, size: f32, line: f32| {
        let (x, middle) = (b.rect.x + b.rect.w / 2., b.rect.y + b.rect.h / 2.);
        let top = middle - line * b.lines.len() as f32 / 2.;
        let at = |i: usize| top + line * i as f32 + line / 2. + size * 0.36;
        b.lines
            .iter()
            .enumerate()
            .map(|(i, l)| format!(r##"<text x="{x}" y="{}" font-size="{size}">{}</text>"##, at(i), esc(l)))
            .collect::<String>()
    };
    let (w, h) = (layout.width, layout.height);
    let mut out = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" font-family="Noto Sans CJK KR" fill="#eceae4" text-anchor="middle"><rect width="{w}" height="{h}" fill="#1f1e1c"/>"##
    );
    let head = |from: Point, to: Point| {
        let far = (to.x - from.x).abs() + (to.y - from.y).abs();
        let (dx, dy) = ((to.x - from.x) / far, (to.y - from.y) / far);
        let base = (to.x - dx * 8., to.y - dy * 8.);
        format!(
            r##"<path d="M{} {}L{} {}L{} {}Z" fill="#a8a49a"/>"##,
            to.x,
            to.y,
            base.0 - dy * 4.,
            base.1 + dx * 4.,
            base.0 + dy * 4.,
            base.1 - dx * 4.
        )
    };
    for (e, r) in flow.edges.iter().zip(&layout.edges) {
        let p = &r.points;
        let mut d = format!("M{} {}", p[0].x, p[0].y);
        for w in p.windows(3) {
            // Rounded where it turns.
            let near = |to: Point| {
                let far = (to.x - w[1].x).abs() + (to.y - w[1].y).abs();
                let by = (far / 2.).min(6.) / far;
                (w[1].x + (to.x - w[1].x) * by, w[1].y + (to.y - w[1].y) * by)
            };
            let (a, b) = (near(w[0]), near(w[2]));
            d += &format!("L{} {}Q{} {} {} {}", a.0, a.1, w[1].x, w[1].y, b.0, b.1);
        }
        d += &format!("L{} {}", p[p.len() - 1].x, p[p.len() - 1].y);
        let dash = if e.kind.is_dotted() { r##" stroke-dasharray="4 4""## } else { "" };
        out += &format!(r##"<path d="{d}" fill="none" stroke="#a8a49a" stroke-width="1.4"{dash}/>"##);
        if e.kind.points_to() {
            out += &head(p[p.len() - 2], p[p.len() - 1]);
        }
        if e.kind.points_from() {
            out += &head(p[1], p[0]);
        }
    }
    for t in layout.edges.iter().filter_map(|e| e.text.as_ref()) {
        let r = t.rect;
        out += &format!(r##"<rect x="{}" y="{}" width="{}" height="{}" fill="#1f1e1c"/>"##, r.x, r.y, r.w, r.h);
        out += &text(t, 12., 18.);
    }
    for (n, b) in flow.nodes.iter().zip(&layout.nodes) {
        let r = b.rect;
        let look = r##"fill="#2b2a27" stroke="#d97757" stroke-width="1.2""##;
        out += &match n.shape {
            Shape::Diamond => {
                let (cx, cy) = (r.x + r.w / 2., r.y + r.h / 2.);
                format!("<path d=\"M{cx} {}L{} {cy}L{cx} {}L{} {cy}Z\" {look}/>", r.y, r.x + r.w, r.y + r.h, r.x)
            }
            shape => {
                let round = if shape == Shape::Round { CORNER } else { 2. };
                let Rect { x, y, w, h } = r;
                format!("<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"{round}\" {look}/>")
            }
        };
        out += &text(b, 13., 20.);
    }
    out + "</svg>"
}

const LOGIN: &str = r#"flowchart TD
    start("로그인 시도") --> check{"성공?"}
    check -->|"예"| done["접속 허용"]
    check -->|"아니요"| count{"재시도 3회 미만?"}
    count -.->|"예"| start
    count -->|"아니요"| lock["계정 잠금"]
    api["API"] <-->|"동기화"| db["저장소"]
"#;
const TAUGHT: &str = r#"flowchart TD
a["글"] --> b("글")
b -.-> c{"글"}
c --- a
a <--> c
a -->|"글"| c
"#;
const DECISIONS: &str = r#"flowchart TD
    req["요청 받음"] --> auth{"로그인했나?"}
    auth -->|"아니요"| login["로그인 화면"]
    auth -->|"예"| quota{"사용 한도가 남았나?"}
    login --> auth
    quota -->|"아니요"| wait["한도가 풀릴 때까지 기다림"]
    quota -->|"예"| kind{"요청 종류"}
    kind -->|"읽기"| cache["캐시에서 찾기"]
    kind -->|"쓰기"| db[("x")]
"#;
const CYCLE: &str = r#"flowchart TD
    plan["계획"] --> build["구현"]
    build --> review{"검토 통과?"}
    review -->|"고칠 것 있음"| build
    review -->|"통과"| ci["CI"]
    ci -->|"실패"| build
    ci --> ci
    ci -->|"다시 시도"| ci
    ci -->|"성공"| merge["main에 합침"]
    merge -.->|"다음 일"| plan
"#;
const LONG: &str = r#"flowchart TD
    a["백엔드가 저장을 마친 직후에 받은 말은 다시 켠 뒤에도 꼭 남아야 해요. 저장할 수 없으면 503으로 거절하고, 앱은 쓴 글을 입력창에 남겨요."] -->|"저장이 끝나기 전에 도착한 요청만 받아서 처리해요"| b("띄어쓰기없이아주길게이어진한국어낱말도상자안에서줄이바뀌어야해요그리고잘리면안돼요")
    a --> c{"앱이 503을 받았을 때 사용자가 쓴 글이 입력창에 그대로 남아 있나?"}
    c -->|"예"| d["끝"]
    c -->|"아니요"| b
"#;

fn forty() -> String {
    // The build of a small app: some layers, some edges that pass them.
    let mut code = String::from("flowchart TD\n");
    for i in 1..40 {
        code += &format!("n{} --> n{i}[\"작업 {i}\"]\n", (i - 1) / 2 - usize::from(i % 7 == 3 && i > 10));
    }
    for (a, b) in [(3, 20), (5, 31), (12, 38), (30, 2), (17, 18), (1, 39)] {
        code += &format!("n{a} -->|\"{a}\"| n{b}\n");
    }
    code
}

pub fn chain() -> String {
    let mut code = String::from("flowchart TD\n");
    (1..40).for_each(|i| code += &format!("n{} --> n{i}\n", i - 1));
    (0..41).for_each(|i| code += &format!("n{} -->|\"{i}\"| n{}\n", i * 13 % 40, i * 29 % 40));
    code
}

/// A chart of up to the most nodes and edges, of any kind.
fn random_chart(rng: &mut Rng) -> String {
    let most = if rng.below(4) == 0 { MAX_NODES } else { 9 };
    let nodes = rng.below(most) + 1;
    let mut code = String::from(rng.pick(&["flowchart TD\n", "flowchart LR\n"]));
    for i in 0..nodes {
        let text = [
            "짧음",
            "x",
            "조금 더 긴 글이 들어 있는 노드",
            "두 줄<br/>글",
            "띄어쓰기없이길게이어지는한국어낱말도있어요하나둘셋",
        ][rng.below(5)];
        code += &match rng.below(4) {
            0 => format!("n{i}{{\"{text}\"}}\n"),
            1 => format!("n{i}(\"{text}\")\n"),
            _ => format!("n{i}[\"{text}\"]\n"),
        };
    }
    // Some charts are mostly about a few nodes.
    let few = if rng.below(3) == 0 { 2 } else { nodes };
    for _ in 0..rng.below(MAX_EDGES.min(nodes * 3) + 1) {
        let mark = rng.pick(&["-->", "---", "-.->", "<-->"]);
        let text = rng.pick(&["", "", "|\"예\"|", "|\"저장이 끝나기 전에 도착한 요청만 받아서 처리해요\"|"]);
        code += &format!("n{} {mark}{text} n{}\n", rng.below(few), rng.below(nodes));
    }
    code
}

/// Two or three rows of nodes with many edges from row to row: here edges are the closest.
fn random_rows(rng: &mut Rng) -> String {
    let rows: Vec<usize> = (0..rng.below(2) + 2).map(|_| rng.below(4) + 1).collect();
    let mut code = String::from("flowchart TD\n");
    for l in 1..rows.len() {
        for a in 0..rows[l - 1] {
            for b in (0..rows[l]).filter(|_| rng.below(3) > 0) {
                code += &format!("r{}n{a} --> r{l}n{b}\n", l - 1);
            }
        }
    }
    code + "r0n0\n"
}

/// M3, M4 for one chart, as it is written and in the other direction.
fn holds(code: &str) -> (usize, usize) {
    let mut f = flow(code);
    let mut bad = (0, 0);
    for direction in [Direction::Down, Direction::Right] {
        f.direction = direction;
        let l = placed(&f);
        assert_eq!(l, placed(&f), "the same chart has the same picture");
        bad.0 += check(&f, &l);
        bad.1 += jogs(&f, &l, false);
    }
    bad
}

/// M4 (3.19, 3.20).
#[test]
fn nothing_overlaps_and_nothing_is_missing() {
    for code in [LOGIN, TAUGHT, CYCLE, LONG, &decisions(), &forty()] {
        assert_eq!(holds(code), (0, 0), "{code}");
    }
    for code in [
        "a",
        "a\nb\nc",
        "a --> b",
        // A cycle of two, of one, of three, and one that nothing leads into.
        "a --> b\nb --> a",
        "a --> a",
        "a --- a\na -->|\"글\"| a\na <-->|\"다시\"| a",
        "a{\"글\"} --> a\na -->|\"글\"| a",
        "a --> b --> c --> a",
        "a --> b --> c --> d --> b",
        // Several edges between the same two nodes, both ways, with and without texts.
        "a --> b\na --> b\na --- b\nb --> a\nb -.-> a",
        "a -->|\"하나\"| b\na -->|\"둘\"| b\nb -->|\"셋\"| a\na --> b",
        "a{\"글\"} --> b{\"글\"}\na --> b\na --> b\na --> b\nb --> a",
        // An edge past a layer, next to those that stop in it.
        "a --> b --> c\na --> c\na -->|\"글\"| c\nc --> a",
        "a --> b\na --> c\nb --> d\nc --> d\nd --> a\nd --> d",
        // Two that change places: both straight down would look like edges that aren't there.
        "a --> c\na --> d\nb --> d\nb --> d\nb --> d\nb --> c\na <--> c",
        "a --> b\nc --> d\nc -->|\"글\"| c\ne",
        // One edge ends above where another one starts, and has to turn below it (review 462).
        "a0 --> b0\na0 --> b1\na0 --> b2\na1 --> b0\na1 --> b1\na2 --> b1\na3 --> b0\na3 --> b1\na3 --> b2\na3 --> b3",
    ] {
        assert_eq!(holds(&format!("flowchart TD\n{code}")).0, 0, "{code}");
    }
}

/// Every chart of four nodes, and every one of three nodes and three others.
#[test]
fn small_charts_hold() {
    let ways = |from: &[usize], to: &[usize]| -> Vec<(usize, usize)> {
        from.iter().flat_map(|a| to.iter().filter(move |b| *b != a).map(move |b| (*a, *b))).collect()
    };
    let (mut charts, mut on_top) = (0, 0);
    for edges in [ways(&[0, 1, 2, 3], &[0, 1, 2, 3]), ways(&[0, 1, 2], &[3, 4, 5])] {
        for some in 1..1usize << edges.len() {
            let mut code = String::from("flowchart TD\n");
            for (_, (a, b)) in edges.iter().enumerate().filter(|(i, _)| some >> i & 1 == 1) {
                code += &format!("n{a} --> n{b}\n");
            }
            on_top += holds(&code).0;
            charts += 1;
        }
    }
    assert_eq!((charts, on_top), (4095 + 511, 0));
}

/// The most edges at one place, and the most of everything.
#[test]
fn a_full_chart_holds() {
    for (what, code) in full_charts() {
        let f = flow(&code);
        assert_eq!(f.edges.len(), MAX_EDGES, "{what}");
        holds(&code);
    }
}

/// Charts with as many edges as there can be.
pub fn full_charts() -> Vec<(&'static str, String)> {
    let chart = |edge: &dyn Fn(usize) -> String| {
        let nodes: String = (0..MAX_NODES).map(|i| format!("n{i}[\"{}\"]\n", "가".repeat(60))).collect();
        format!("flowchart TD\n{nodes}{}", (0..MAX_EDGES).map(edge).collect::<String>())
    };
    let text = "나".repeat(14);
    vec![
        ("tangle", chart(&|i| format!("n{} -->|\"{text}\"| n{}\n", i % 40, (i * 7 + i / 40 + 1) % 40))),
        (
            "far",
            chart(&|i| {
                if i < 39 {
                    format!("n{i} --> n{}\n", i + 1)
                } else {
                    format!("n{} -->|\"{text}\"| n{}\n", i % 20, 39 - i % 20)
                }
            }),
        ),
        ("star", chart(&|i| format!("n0 -->|\"{text}\"| n{}\n", i % 39 + 1))),
        ("one pair", chart(&|i| format!("n{} -->|\"{text}\"| n{}\n", i % 2, 1 - i % 2))),
        ("loops", chart(&|_| format!("n0 -->|\"{text}\"| n0\n"))),
        ("two sides", chart(&|i| format!("n{} --> n{}\n", i % 20, 20 + (i * 7 + i / 20) % 20))),
    ]
}

fn random_charts_hold(seed: u64, times: usize) {
    let mut rng = Rng(seed);
    let (mut drawn, mut bad) = (0, (0, 0));
    for i in 0..times {
        // One third are those of the reader's own test.
        let code = match i % 3 {
            0 => random_source(&mut rng),
            1 => random_chart(&mut rng),
            _ => random_rows(&mut rng),
        };
        if read(&code, code.len()).is_ok() {
            drawn += 1;
            let found = holds(&code);
            bad = (bad.0 + found.0, bad.1 + found.1);
        }
    }
    println!("{drawn} of {times} drawn, {} edges on top of each other, {} small turns", bad.0, bad.1);
    assert!(drawn > times / 2, "{drawn}");
    // Where many edges are between few nodes there may be no room to go aside.
    assert!(bad.0 <= drawn / 1000, "{}", bad.0);
}

/// M3, M4.
#[test]
fn random_charts_hold_in_ci() {
    random_charts_hold(7, 600);
}

/// Before a release (spec 8).
#[test]
#[ignore]
fn twenty_thousand_random_charts_hold() {
    random_charts_hold(8, 20_000);
}

/// M5: a chart as full as the limits allow has its places in 50 ms.
#[test]
#[ignore]
fn the_fullest_chart_is_placed_in_time() {
    for (what, code) in full_charts() {
        let f = flow(&code);
        let mut times: Vec<_> = (0..40)
            .map(|_| {
                let start = std::time::Instant::now();
                std::hint::black_box(placed(&f));
                start.elapsed()
            })
            .collect();
        times.sort();
        println!("{what}: {:?} in the middle, {:?} at worst", times[20], times[39]);
        assert!(times[20] < std::time::Duration::from_millis(50), "{what}: {:?}", times[20]);
    }
}

/// 3.21.
#[test]
fn texts_break_at_spaces_first_and_are_never_cut() {
    let ten = |t: &str| t.graphemes(true).count() as f32 * 10.;
    let lines = |text: &str| wrap(text, 100., &Font { width: &ten, line_height: 15.5 }).lines;
    for (text, broken) in [
        ("가나다", vec!["가나다"]),
        ("0123456789", vec!["0123456789"]),
        // The space at the end of a line takes no room.
        ("01234 6789 abc", vec!["01234 6789", "abc"]),
        ("01234 67890 abc", vec!["01234", "67890 abc"]),
        // Only a word that is too wide by itself is broken, from where the line is.
        ("01 0123456789ab c", vec!["01 0123456", "789ab c"]),
        ("a\n\nb", vec!["a", "", "b"]),
        ("01234\u{a0}6789a", vec!["01234\u{a0}6789", "a"]),
        ("", vec![""]),
    ] {
        assert_eq!(lines(text), broken, "{text:?}");
    }
    // What is one letter on the screen stays one.
    let family = "👩\u{200d}👩\u{200d}👧";
    assert_eq!(lines(&family.repeat(11)), [family.repeat(10), family.to_string()]);
    assert_eq!(lines(&"e\u{301}".repeat(11)), ["e\u{301}".repeat(10), "e\u{301}".to_string()]);
    // Also with a font that has only its parts, where half of one would still fit.
    let parts = |t: &str| t.chars().count() as f32 * 10.;
    let halves = wrap(&family.repeat(2), 70., &Font { width: &parts, line_height: 10. });
    assert_eq!(halves.lines, [family, family]);
    let size = wrap("01234 67890 abc", 100., &Font { width: &ten, line_height: 15.5 }).size;
    assert_eq!(size, Size { w: 90., h: 31. });
    // A letter wider than the line is there all the same.
    assert_eq!(wrap("가나", 5., &Font { width: &ten, line_height: 10. }).lines, ["가", "나"]);

    let f = flow(&format!("flowchart TD\na[\"{0}\"] -->|\"{0}\"| b", "가 나다 ".repeat(9).trim_end()));
    let l = placed(&f);
    let widest = |b: &Block| b.lines.iter().map(|l| width(l)).fold(0., f32::max);
    let (node, edge) = (widest(&l.nodes[0]), widest(l.edges[0].text.as_ref().unwrap()));
    assert!((200. ..=APP.node_text).contains(&node) && (120. ..=APP.edge_text).contains(&edge), "{node}, {edge}");
}

/// Edges lead down (or to the right), those that close a cycle back, and the arrows are where they
/// are written.
#[test]
fn edges_run_their_own_way() {
    for (code, right) in [("flowchart TD\n", false), ("flowchart LR\n", true)] {
        let f = flow(&format!("{code}a --> b --> c --> a\nb --> b"));
        let l = placed(&f);
        let at = |p: Point| if right { p.x } else { p.y };
        let goes = |e: usize| at(l.edges[e].points[l.edges[e].points.len() - 1]) - at(l.edges[e].points[0]);
        assert!(goes(0) > 0. && goes(1) > 0. && goes(2) < 0., "{l:?}");
        assert!(l.nodes.iter().map(|n| if right { n.rect.x } else { n.rect.y }).is_sorted());
        assert_eq!(l.edges[3].points.len(), 4);
    }
}

/// Parts that no edge joins are side by side, then in rows.
#[test]
fn parts_stand_in_rows() {
    let l = placed(&flow("flowchart TD\na\nb\nc --> d"));
    let y = |i: usize| l.nodes[i].rect.y;
    assert!(y(0) == y(1) && y(1) == y(2) && y(3) > y(2));
    let many: String = (0..MAX_NODES).map(|i| format!("n{i}[\"할 일 {i}\"]\n")).collect();
    let l = placed(&flow(&format!("flowchart TD\n{many}")));
    assert!(l.width <= APP.row + 2. * MARGIN && l.height > 300., "{} x {}", l.width, l.height);
}

fn decisions() -> String {
    DECISIONS.replace("db[(\"x\")]", "db[\"저장소에 쓰기\"]") + "cache --> done(\"응답\")\ndb --> done\nwait --> done\n"
}

/// Charts as agents write them, and some that are full or odd, all going down.
pub fn samples() -> Vec<(&'static str, String)> {
    let decisions = decisions();
    let services =
        "flowchart TD\napp[\"앱\"] <--> gw[\"게이트웨이\"]\ngw --> auth\ngw --> chat\ngw --> files\nauth --> db[(x)]"
            .replace("[(x)]", "[\"DB\"]")
            + "\nchat --> db\nchat --> queue[\"작업 줄\"]\nqueue -.-> worker1\nqueue -.-> worker2\nworker1 --> files\nworker2 --> files\nfiles --> db\n";
    let alone = "flowchart TD\n".to_string() + &(1..12).map(|i| format!("n{i}[\"할 일 {i}\"]\n")).collect::<String>();
    let code = forty();
    let tangle = chain();
    let samples = [
        ("1-login", LOGIN),
        ("2-taught", TAUGHT),
        ("3-decisions", &decisions),
        ("4-cycle", CYCLE),
        ("5-forty", &code),
        ("6-long", LONG),
        ("7-services", &services),
        ("8-alone", &alone),
        ("9-tangle", &tangle),
        (
            "10-swaps",
            "flowchart TD\na --> c\na --> d\nb --> c\nb --> d\ne --> h\ne --> i\ne --> j\nf --> h\nf --> i\nf --> j\ng --> h\ng --> i\ng --> j",
        ),
    ];
    samples.map(|(name, code)| (name, code.to_string())).into()
}

/// The app's pictures are the ones of before the phone had widths of its own, to the last point.
#[test]
fn the_apps_pictures_are_as_they_were() {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for (_, code) in samples() {
        for code in [code.to_string(), code.replace("flowchart TD", "flowchart LR")] {
            for b in format!("{:?}", placed(&flow(&code))).bytes() {
                hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    assert_eq!(hash, 0x86aa_8aed_1ab5_7db5, "{hash:#x}");
}

/// Pictures to look at: `WOVI_FLOW_SHOTS=<folder> cargo test flow_layout -- --ignored pictures`.
#[test]
#[ignore]
fn pictures() {
    let Ok(folder) = std::env::var("WOVI_FLOW_SHOTS") else { return };
    for (name, code) in samples() {
        for (way, code) in [("td", code.to_string()), ("lr", code.replace("flowchart TD", "flowchart LR"))] {
            let f = flow(&code);
            let l = placed(&f);
            std::fs::write(format!("{folder}/{name}-{way}.svg"), svg(&f, &l)).unwrap();
            println!(
                "{name}-{way}: {} x {}, {} on top, {} small turns",
                l.width,
                l.height,
                check(&f, &l),
                jogs(&f, &l, true)
            );
        }
    }
}
