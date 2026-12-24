use std::time::{Duration, Instant};

use super::super::flow::read;
use super::super::flow_layout::tests::{chain, full_charts, samples};
use super::*;

fn flow(code: &str) -> Flow {
    read(code, code.len()).unwrap_or_else(|e| panic!("{code}: {e}"))
}

const SHOP: &str = "flowchart TD\n a(\"결제하기\") --> b[\"창고에 남은 물건 확인\"]\n b --> c{\"남아 있나요?\"}\n \
c -->|\"예\"| d[\"포장하기\"]\n c -->|\"아니요\"| e[\"손님께 알리기\"]\n e -.-> f[\"들어오면 다시 알리기\"]\n d --> g(\"보내기\")\n";

fn in_a_row() -> String {
    let texts = ["주문 받기", "재고 확인", "결제 확인", "포장", "송장 붙이기", "택배 넘기기", "배송 알림", "후기 부탁"];
    let rows = texts.iter().enumerate().map(|(i, text)| format!("n{i}[\"{text}\"] --> n{}\n", i + 1));
    format!("flowchart LR\n{}", rows.collect::<String>())
}

fn seven_ways() -> String {
    let ways = (0..7).map(|i| format!("a --> w{i}[\"담당 {i}: 자료 모으기\"]\nw{i} --> z[\"정리\"]\n"));
    format!("flowchart TD\na[\"총괄\"]\n{}", ways.collect::<String>())
}

fn largest() -> String {
    let nodes: String = (0..40).map(|i| format!("n{i}[\"맡은 일 {i} 정리하고 넘기기\"]\n")).collect();
    let edge = |i: usize| (i % 39, (i % 39 + 1 + i / 39 * 3).min(39));
    let edges = (0..80).map(|i| format!("n{} -->|\"조건 {i}\"| n{}\n", edge(i).0, edge(i).1));
    format!("flowchart TD\n{nodes}{}", edges.collect::<String>())
}

/// 12.6, 2: the table of 12.2.
#[test]
fn a_chart_takes_the_way_that_fits_a_phone() {
    for (name, code, turned, width, height) in [
        ("shop", SHOP.to_string(), false, 273, 380),
        ("in a row", in_a_row(), true, 108, 620),
        ("seven ways", seven_ways(), true, 356, 428),
        ("largest", largest(), false, 1658, 4664),
    ] {
        let told = picture(flow(&code), 334.);
        assert_eq!(told.get("turned").is_some(), turned, "{name}");
        // The table is of a guess that measured letter by letter, not by what is one on the screen.
        assert_eq!((&told["width"], &told["height"]), (&json!(width), &json!(height)), "{name}");
        assert!(told.to_string().len() <= 16 * 1024, "{name}: {}", told.to_string().len());
    }
    // On a wide card the row stays one.
    let wide = picture(flow(&in_a_row()), 1200.);
    assert!(wide.get("turned").is_none() && wide["width"].as_i64().unwrap() <= 1200, "{wide}");
    // Parts that no edge joins stand side by side as far as the card is wide.
    let parts = format!("flowchart TD\n{}", (0..12).map(|i| format!("n{i}[\"할 일 {i}\"]\n")).collect::<String>());
    let of = |width: f32| picture(flow(&parts), width)["width"].as_i64().unwrap();
    assert!(of(200.) <= 208 && (300..=342).contains(&of(334.)) && of(1200.) > 700);
}

/// The names of the fields, and when they are there (12.1).
#[test]
fn a_picture_has_places_and_words_and_nothing_else() {
    let code = "flowchart LR\na(\"둥근 글\") -->|\"예\"| b{\"물음\"}\nb -.-> c[\"첫 줄<br/>둘째 줄\"]\nc --- a\na <--> c\nstyle a fill:#f00\nclick a \"https://example.com\"";
    let told = picture(flow(code), 1000.);
    let keys = |v: &Value| {
        let mut keys: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys.join(" ")
    };
    assert_eq!(keys(&told), "edges height nodes width");
    let list = |key: &str| told[key].as_array().unwrap().clone();
    assert_eq!(
        list("nodes").iter().map(keys).collect::<Vec<_>>(),
        ["h lines shape w x y", "h lines shape w x y", "h lines w x y"]
    );
    assert_eq!((&told["nodes"][0]["shape"], &told["nodes"][1]["shape"]), (&json!("round"), &json!("diamond")));
    assert_eq!(told["nodes"][2]["lines"], json!(["첫 줄", "둘째 줄"]));
    assert_eq!(
        list("edges").iter().map(keys).collect::<Vec<_>>(),
        ["points text", "kind points", "kind points", "kind points"]
    );
    let kinds: Vec<_> = list("edges").iter().filter_map(|e| e["kind"].as_str().map(str::to_string)).collect();
    assert_eq!(kinds, ["dotted", "plain", "both"]);
    let text = &told["edges"][0]["text"];
    assert_eq!(keys(text), "h lines w x y");
    // The place of a text has an even width.
    assert_eq!((&text["w"], &text["h"], &text["lines"]), (&json!(14), &json!(16), &json!(["예"])));
    assert!(!told.to_string().contains("example") && !told.to_string().contains("f00"));
    // Turned, it says so; that is all.
    assert_eq!(keys(&picture(flow(&in_a_row()), 334.)), "edges height nodes turned width");
}

/// Everything is a whole number within the picture, and edges end on the borders of their boxes.
#[test]
fn edges_still_meet_their_boxes_in_whole_numbers() {
    let mut codes: Vec<String> = samples().into_iter().map(|s| s.1).collect();
    codes.extend([SHOP.to_string(), in_a_row(), seven_ways(), largest()]);
    for code in codes {
        for width in [200., 334., 1200.] {
            let chart = flow(&code);
            let ends: Vec<_> = chart.edges.iter().map(|e| (e.from, e.to)).collect();
            let told = picture(chart, width);
            let n = |v: &Value| v.as_i64().unwrap_or_else(|| panic!("{v}"));
            let rect = |v: &Value| (n(&v["x"]), n(&v["y"]), n(&v["x"]) + n(&v["w"]), n(&v["y"]) + n(&v["h"]));
            let (w, h) = (n(&told["width"]), n(&told["height"]));
            let nodes = told["nodes"].as_array().unwrap();
            for r in nodes.iter().chain(told["edges"].as_array().unwrap().iter().filter_map(|e| e.get("text"))) {
                let (x0, y0, x1, y1) = rect(r);
                assert!(x0 >= 0 && y0 >= 0 && x1 <= w && y1 <= h && x0 < x1 && y0 < y1, "{r}");
            }
            for (edge, (from, to)) in told["edges"].as_array().unwrap().iter().zip(ends) {
                let points = edge["points"].as_array().unwrap();
                for (end, node) in [(&points[0], from), (&points[points.len() - 1], to)] {
                    let node = &nodes[node];
                    if node.get("shape").is_some_and(|s| s == "diamond") {
                        continue;
                    }
                    let ((x, y), (x0, y0, x1, y1)) = ((n(&end[0]), n(&end[1])), rect(node));
                    let on = (x == x0 || x == x1) && (y0..=y1).contains(&y)
                        || (y == y0 || y == y1) && (x0..=x1).contains(&x);
                    assert!(on, "{end} is not on {node}");
                }
                for pair in points.windows(2) {
                    assert!(pair[0][0] == pair[1][0] || pair[0][1] == pair[1][1], "{edge}");
                }
            }
        }
    }
}

#[test]
fn widths_are_guessed_a_letter_at_a_time() {
    let about = |line: &str, width: f32| assert!((em(line) - width).abs() < 0.001, "{line}: {}", em(line));
    about("가나 다", 3.32);
    about("Wim", 0.95 + 0.32 + 0.95);
    about("A(1)", 0.72 + 0.42 + 0.6 + 0.42);
    about("漢字カ！", 4.);
    // One on the screen, however many characters: an accent, Hangul in its parts, a family.
    about("e\u{301}", 0.6);
    about("\u{1112}\u{1161}\u{11ab}", 1.);
    about("👩\u{200d}👩\u{200d}👧", 1.3);
    about("✅→①", 1.3 + 1. + 1.);
    about("", 0.);
}

/// 12.6, 4: the slowest, in a test build.
#[test]
fn the_worst_charts_are_done_soon() {
    // All of the 16 KB in the texts of edges that go far.
    let long = "긴 글이 들어 있는 선 ".repeat(9);
    let long: String = (0..41).map(|i| format!("n{} -->|\"{long}\"| n{}\n", i * 13 % 40, i * 29 % 40)).collect();
    let row: String = (1..40).map(|i| format!("n{} --> n{i}\n", i - 1)).collect();
    // Every edge with a text, and as many as there can be that go back.
    let on = (0..39).map(|i| format!("n{i} -->|\"x\"| n{}\n", i + 1));
    let back = (0..41).map(|i| format!("n{} -->|\"x\"| n{}\n", 39 - i % 8, i % 9));
    let back = format!("flowchart TD\n{}", on.chain(back).collect::<String>());
    let mut charts = vec![("back", back), ("chain", chain()), ("long texts", format!("flowchart TD\n{row}{long}"))];
    charts.extend(full_charts());
    for (name, code) in charts {
        let chart = flow(&code);
        let start = Instant::now();
        let told = picture(chart, 334.).to_string();
        println!("{name}: {} bytes in, {} out, {:?}", code.len(), told.len(), start.elapsed());
        assert!(start.elapsed() < Duration::from_secs(10), "{name}: {:?}", start.elapsed());
        assert!(told.len() <= 40 * 1024, "{name}: {}", told.len());
    }
}
