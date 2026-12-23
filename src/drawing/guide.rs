//! What agents are told about drawings (docs/drawing-spec.md 6, 7), and which of the blocks they
//! wrote the chat could not draw. Nothing here has a word of a block: it goes into a prompt.

use super::figure::{Figures, Lang, Place, Shown};
use super::{fence, flow};

/// Which [`HINT`] this is: that of the first apps, 1 and 2, was the whole [`guide`].
pub const VERSION: u32 = 3;

/// Whether a session that was given `version` can do without [`hint_note`]: 2 told it all the
/// tool does now. 1 had no flowcharts, and a later app's may have what this one doesn't draw.
pub fn is_enough(version: u32) -> bool {
    (2..=VERSION).contains(&version)
}

/// What every agent's system prompt has (spec 7, [지시문]). How to write one is in the tool, so
/// that a turn without a drawing doesn't pay for it.
pub const HINT: &str = "- The app draws charts (bar, horizontal bar, line) and flowcharts in the chat. Use one only when it is clearer than text or a table. Before you write one, call the tool `drawing_guide` for the format.";

/// Spec 7, [공통].
const COMMON: &str = "Drawing: the app shows the code blocks below as pictures in the chat. Use one only when it is clearer than text or a table, and also state the main point in words. Always close the fence. At most 10 per message. To show such code without drawing it, put the whole block inside a ````text fence.";

/// Spec 7, [순서도].
const FLOW: &str = r#"- Flowchart: ```mermaid with `flowchart TD` (or LR). Shapes a["글"], a("글"), a{"글"}; edges -->, -.->, ---, <--> with a space on both sides, and text as -->|"글"|. Ids: letters, digits, _ or - only, and none of these words: end, graph, flowchart, subgraph, direction, class, classDef, style, linkStyle, click. Put every label in double quotes; inside one write #quot; for a quote (not \") and <br/> for a line break. One statement per line; comments on their own line. No subgraph, ==>, &, styles, links or other HTML. Aim for 20 nodes or fewer (limit 40)."#;

/// Spec 7, [차트].
const CHART: &str = r#"- Chart: ```chart with one JSON object: {"type":"bar","title":"월별 처리","unit":"건","x":["1월","2월"],"series":[{"name":"완료","values":[42,null]}]}. type is bar, hbar (horizontal, good for long names) or line. Only unit is optional; no other fields. One plain number per x item, or null if not measured (never 0 for missing). At most 4 series, and 60 bars (x items × series)."#;

/// What an agent has to know to draw: the answer of the tool `drawing_guide`.
pub fn guide() -> String {
    format!("{COMMON}\n{FLOW}\n{CHART}")
}

/// The hint for a session that read its system prompt before there was one (spec 6.1).
pub fn hint_note(nonce: &str) -> String {
    format!("[drawing guide] what the app draws in the chat now · #{nonce}\n{HINT}\n--- end #{nonce}")
}

/// Tells an agent that a block of its last turn wasn't drawn (spec 6.2), with how to write
/// that kind alone.
pub fn problem_note(Problem { lang, reason }: &Problem, nonce: &str) -> String {
    let (fence, how) = match lang {
        Lang::Chart => ("chart", CHART),
        Lang::Mermaid => ("mermaid", FLOW),
    };
    format!(
        "[drawing failed] in your last turn · #{nonce}\n\
         The app could not draw a ```{fence} block you wrote, so it shows the code: {reason}\n\
         {how}\n\
         If it was code only to be shown, ignore this, and next time put it inside a ````text fence. This needs no answer.\n\
         --- end #{nonce}"
    )
}

/// Tells an agent, once, that Mermaid's other diagrams stay code (spec 6.2). It may have meant
/// that, so it is asked for nothing.
pub fn other_note(nonce: &str) -> String {
    format!(
        "[drawing note] in your last turn · #{nonce}\n\
         Of mermaid, the app draws only flowcharts, which start with `flowchart TD` (or LR). The other ```mermaid block you wrote is shown as code. That is fine, and this needs no answer. You are told this once.\n\
         --- end #{nonce}"
    )
}

/// Why a block isn't drawn: words fixed here, in [`super::chart`] and in [`flow`], and its line.
/// None of the block's.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub lang: Lang,
    pub reason: String,
}

/// How a message's drawings went.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Checked {
    pub drawn: bool,
    /// Of the first one that isn't drawn.
    pub problem: Option<Problem>,
    /// It has a `mermaid` block that is no flowchart, which is no problem.
    pub other: bool,
}

/// What the chat shows of a whole message ([`Figures`]). Those over the limit are no problem to
/// tell of (6.2).
pub fn check(text: &str) -> Checked {
    let mut found = Checked::default();
    let lines: Vec<&str> = text.lines().collect();
    let mut figures = Figures::new(Place::Finished);
    let mut at = 0;
    while at < lines.len() {
        let Some(block) = fence::block(&lines, at, false) else {
            at += 1;
            continue;
        };
        at = block.next;
        let code = block.code.join("\n");
        let in_item = block.item.is_some();
        let mut reason = None;
        let shown = figures.next(block.lang, &code, block.closed, in_item, |lang| {
            let read = lang.read(&code, block.source_bytes);
            // The words on the screen may have some of the block's.
            reason = read.as_ref().err().map(|p| p.without_source());
            read
        });
        match shown {
            Shown::Figure(_) => found.drawn = true,
            Shown::Code(_) if !block.closed => reason = Some("닫는 줄이 없어서 그림이 완성되지 않았어요".into()),
            _ => {}
        }
        let (Some(lang), Some(reason)) = (Lang::of(block.lang, in_item), reason) else { continue };
        if lang == Lang::Mermaid && flow::is_other_diagram(&code) {
            found.other = true;
        } else {
            found.problem.get_or_insert(Problem { lang, reason });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::super::chart;
    use super::super::figure::MAX_FIGURES;
    use super::*;

    const GOOD: &str = "```chart\n{\"type\":\"bar\",\"title\":\"제목\",\"x\":[\"a\"],\"series\":[{\"name\":\"s\",\"values\":[1]}]}\n```";

    /// The spec has the words that were agreed on.
    #[test]
    fn the_guide_is_the_spec_s() {
        let spec = include_str!("../../docs/drawing-spec.md").replace("\r\n", "\n");
        let words = |name: &str| {
            let after = spec.split_once(&format!("\n[{name}]\n")).unwrap().1;
            let (fence, rest) = after.split_once("text\n").unwrap();
            rest.split_once(&format!("\n{fence}\n")).unwrap().0.to_string()
        };
        assert_eq!(guide(), format!("{}\n{}\n{}", words("공통"), words("순서도"), words("차트")));
        assert_eq!(HINT, words("지시문"));
    }

    fn read_flow(code: &str) -> Result<flow::Flow, flow::Problem> {
        flow::read(code, code.len())
    }

    /// What the guide says of flowcharts holds for the reader: each thing it shows is drawn, and
    /// each it warns of is not.
    #[test]
    fn flowcharts_are_read_as_the_guide_says() {
        use flow::{EdgeKind, Shape};
        let between = |from: &str, to: &str| FLOW.split_once(from).unwrap().1.split_once(to).unwrap().0;
        let heads = [between("with `", "`"), &format!("flowchart {}", between("(or ", ")"))];
        assert_eq!(heads, ["flowchart TD", "flowchart LR"]);
        let shapes: Vec<&str> = between("Shapes ", ";").split(", ").collect();
        let edges: Vec<&str> = between("edges ", " with a space").split(", ").collect();
        let text = between("text as ", ". Ids");
        assert_eq!((shapes.len(), edges.len()), (3, 4));
        for head in heads {
            for (shape, is) in shapes.iter().zip([Shape::Rect, Shape::Round, Shape::Diamond]) {
                let flow = read_flow(&format!("{head}\n{shape}")).unwrap();
                assert_eq!((flow.nodes[0].text.as_str(), flow.nodes[0].shape), ("글", is), "{shape}");
            }
            for (edge, is) in edges.iter().zip([EdgeKind::Arrow, EdgeKind::Dotted, EdgeKind::Plain, EdgeKind::Both]) {
                let flow = read_flow(&format!("{head}\na_1 {edge} b-2")).unwrap();
                assert_eq!((flow.edges[0].kind, &flow.edges[0].text), (is, &None), "{edge}");
                let flow = read_flow(&format!("{head}\na_1 {} b-2", text.replace("-->", edge))).unwrap();
                assert_eq!(flow.edges[0].text.as_deref(), Some("글"), "{edge}");
            }
        }
        let drawn = r#"a["말 #quot;글#quot;<br/>둘째 줄"]"#;
        assert_eq!(read_flow(&format!("flowchart TD\n%% 주석\n{drawn}")).unwrap().nodes[0].text, "말 \"글\"\n둘째 줄");
        // Left out with a word to the user, or shown as it is written.
        assert!(FLOW.contains("No subgraph, ==>, &, styles, links or other HTML."));
        for line in ["style a fill:#f9f", "click a \"https://example.com\""] {
            assert!(read_flow(&format!("flowchart TD\na --> b\n{line}")).unwrap().ignored, "{line}");
        }
        assert_eq!(read_flow("flowchart TD\na[\"<b>글</b>\"]").unwrap().nodes[0].text, "<b>글</b>");
        for refused in [
            "subgraph 묶음\na --> b\nend",
            "a ==> b",
            "a & b --> c",
            "가 --> 나",
            r#"a["말 \"글\""]"#,
            "a --> b c --> d",
            "a --> b %% 주석",
            "direction LR",
        ] {
            assert!(read_flow(&format!("flowchart TD\n{refused}")).is_err(), "{refused}");
        }
        let words: Vec<&str> = between("none of these words: ", ". Put").split(", ").collect();
        assert!(words.len() == flow::RESERVED.len() && flow::RESERVED.iter().all(|word| words.contains(word)));
        for word in words {
            // Refused, or taken for a setting and left out.
            let flow = read_flow(&format!("flowchart TD\na --> b\n{word} --> c"));
            assert!(flow.is_err() || flow.is_ok_and(|flow| flow.edges.len() == 1 && flow.ignored), "{word}");
        }
        assert!(FLOW.contains(&format!("(limit {})", flow::MAX_NODES)));
        let nodes = |n: usize| (0..n).fold("flowchart TD".to_string(), |code, i| code + &format!("\nn{i}"));
        assert!(read_flow(&nodes(flow::MAX_NODES)).is_ok() && read_flow(&nodes(flow::MAX_NODES + 1)).is_err());
    }

    #[test]
    fn charts_are_read_as_the_guide_says() {
        let from = CHART.find('{').unwrap();
        let example = &CHART[from..CHART.find(". type is").unwrap()];
        let is_read = |code: &str| chart::read(code, code.len()).is_ok();
        for kind in ["bar", "hbar", "line"] {
            assert!(CHART.contains(kind) && is_read(&example.replace("bar", kind)), "{kind}");
        }
        assert!(is_read(&example.replace("\"unit\":\"건\",", "")), "only unit is optional");
        for (from, to) in [
            ("\"title\":\"월별 처리\",", ""),
            ("\"unit\"", "\"color\""),
            ("42,null", "42"),
            ("42", "\"42\""),
            ("\"bar\"", "\"pie\""),
        ] {
            assert!(example.contains(from) && !is_read(&example.replace(from, to)), "{from} {to}");
        }
        assert!(CHART.contains(&format!("At most {} series, and {} bars", chart::MAX_SERIES, chart::MAX_BARS)));
        assert!(COMMON.contains(&format!("At most {MAX_FIGURES} per message")));
        // Quoted by an agent, a note or the guide opens no block that is read.
        let failed = |lang| problem_note(&Problem { lang, reason: "이유".into() }, "abc123");
        for text in [guide(), hint_note("abc123"), failed(Lang::Chart), failed(Lang::Mermaid), other_note("abc123")] {
            assert_eq!(check(&text), Checked::default(), "{text}");
        }
    }

    #[test]
    fn a_message_is_checked_as_the_chat_draws_it() {
        let bad = "```chart\n{\"type\":\"pie\"}\n```";
        let not_json = "```chart\n{\n  비밀\n}\n```";
        let open = "글\n```chart\n{\"type\":";
        let flow = "```mermaid\nflowchart TD\na --> b\n```";
        let sequence = "```mermaid\nsequenceDiagram\na->>b: 글\n```";
        let none = |drawn| Checked { drawn, ..Checked::default() };
        let other = |drawn| Checked { other: true, ..none(drawn) };
        for (text, checked) in [
            ("글뿐".to_string(), none(false)),
            (GOOD.into(), none(true)),
            (GOOD.replace("chart", "CHART 제목"), none(true)),
            (GOOD.replace("```", "~~~~"), none(true)),
            // Not drawn, and nobody's mistake.
            (format!("- {bad}"), none(false)),
            (format!("````text\n{bad}\n````"), none(false)),
            (bad.lines().map(|l| format!("> {l}\n")).collect(), none(false)),
            (bad.replace("chart", "json"), none(false)),
            (format!("{GOOD}\n").repeat(10) + bad, none(true)),
            (flow.into(), none(true)),
            (format!("- {}", flow.replace("-->", "==>")), none(false)),
            // Both kinds count for the limit.
            (format!("{flow}\n").repeat(10) + bad, none(true)),
            (format!("{GOOD}\n").repeat(10) + sequence, none(true)),
            // Another diagram: no problem, however it ends or starts.
            (sequence.into(), other(false)),
            (format!("{sequence}\n{GOOD}\n{sequence}"), other(true)),
            (sequence.trim_end_matches("\n```").into(), other(false)),
            (sequence.replace("sequence", "---\ntitle: 글\n---\nsequence"), other(false)),
            ("```mermaid\na --> b\n```".into(), other(false)),
            (sequence.replace("sequence", "%%{init: {\n}}%%\nsequence"), other(false)),
        ] {
            assert_eq!(check(&text), checked, "{text}");
        }
        // Also with something in it that is called Graph.
        for code in [
            "classDiagram\n  Graph --> Node",
            "---\ntitle: 글\n---\nclassDiagram\nGraph --> Node",
            "sequenceDiagram\nGraph ->> App: 글",
            "stateDiagram-v2\nGraph --> [*]",
            "erDiagram\nGRAPH ||--o{ NODE : has",
            "mindmap\n  root\n    Graph",
            "gantt\nGraph 만들기 :a1, 2026-01-01, 3d",
            "journey\nFlowchart 열기: 5: 나",
        ] {
            assert_eq!(check(&format!("```mermaid\n{code}\n```")), other(false), "{code}");
        }
        use Lang::{Chart, Mermaid};
        let wrong = flow.replace("-->", "==>");
        for (text, drawn, lang, said) in [
            (bad.to_string(), false, Chart, "title 필드가 없어요"),
            (format!("{GOOD}\n{bad}\n{not_json}"), true, Chart, "title 필드가 없어요"),
            (format!("{not_json}\n{bad}"), false, Chart, "2번째 줄"),
            (format!("{bad}\n{flow}"), true, Chart, "title 필드가 없어요"),
            (open.into(), false, Chart, "닫는 줄이 없어서"),
            (wrong.clone(), false, Mermaid, "2번째 줄: ==>는"),
            (format!("{sequence}\n{wrong}\n{bad}"), false, Mermaid, "2번째 줄: ==>는"),
            (flow.replace("TD", "RL"), false, Mermaid, "BT와 RL"),
            (flow.replace("flowchart", "Graph"), false, Mermaid, "소문자로"),
            (flow.replace("flowchart", "---\ntitle: 글\n---\nflowchart"), false, Mermaid, "머리말은"),
            (flow.replace("flowchart", "%%{init: {\n}}%%\nflowchart"), false, Mermaid, "한 줄에 하나만"),
            ("```mermaid\n```".into(), false, Mermaid, "비어 있어요"),
            (flow.trim_end_matches("\n```").into(), false, Mermaid, "닫는 줄이 없어서"),
            (format!("{open}\n{GOOD}").replacen("```chart", "~~~chart", 1), false, Chart, "닫는 줄이 없어서"),
            (format!("```chart\n{}\n```", " ".repeat(20_000)), false, Chart, "16,384바이트"),
        ] {
            let checked = check(&text);
            let Problem { lang: of, reason: problem } = checked.problem.unwrap_or_else(|| panic!("no problem: {text}"));
            assert!((checked.drawn, of) == (drawn, lang) && problem.contains(said), "{problem}: {text}");
            assert!(!problem.contains("pie") && !problem.contains("비밀"), "{problem}");
        }
    }

    /// G5's other half: whatever is in a block, the reason has none of it.
    #[test]
    fn a_reason_has_nothing_of_the_block() {
        let marked = GOOD.lines().nth(1).unwrap();
        for (from, to) in [
            ("\"type\"", "\"MARK\""),
            ("\"bar\"", "\"MARK\""),
            ("\"제목\"", "[\"MARK\"]"),
            ("[1]", "[\"MARK\"]"),
            ("[1]", "[1e999]"),
            ("[1]", "[MARK]"),
            ("{\"type\"", "{\"MARK\":1,\"type\""),
            ("{\"name\"", "{\"MARK\":1,\"name\""),
            ("[\"a\"]", "[\"MARK\",\"MARK\"]"),
            ("[\"a\"]", "\"MARK\""),
        ] {
            let text = format!("```chart\n{}\n```", marked.replacen(from, to, 1));
            let problem = check(&text).problem.unwrap_or_else(|| panic!("drawn: {text}")).reason;
            assert!(!problem.contains("MARK") && !problem.contains("999"), "{problem}");
        }
        // Each of the ways the flowchart's reader refuses a line, with something of the line's own.
        for code in [
            "flowchart MARK\na",
            "flowchart TD MARK\na",
            "flowchart BT %%MARK\na",
            "GRAPH TD %%MARK",
            "%%{MARK\nflowchart TD\na",
            "flowchart TD\nsubgraph MARK",
            "flowchart TD\ndirection MARK",
            "flowchart TD\ngraph MARK",
            "flowchart TD\nMARK[\"MARK",
            "flowchart TD\nMARK[\"MARK\"MARK]",
            "flowchart TD\nMARK[MARK(MARK]",
            "flowchart TD\nMARK[/MARK/]",
            "flowchart TD\nMARK[[MARK]]",
            "flowchart TD\nMARK(-MARK-)",
            "flowchart TD\nMARK[`MARK`]",
            "flowchart TD\nMARK[MARK]\nMARK(MARK)",
            "flowchart TD\nMARK가",
            "flowchart TD\nMARK MARK",
            "flowchart TD\nMARK ==> MARK",
            "flowchart TD\nMARK & MARK",
            "flowchart TD\nMARK -- MARK --> MARK",
            "flowchart TD\nMARK ----> MARK",
            "flowchart TD\nMARK ---oMARK",
            "flowchart TD\nMARK -->|MARK MARK",
            "flowchart TD\nMARK -->",
            "flowchart TD\nMARK --> MARK %%MARK",
            "flowchart TD\nMARK:::가MARK",
            "flowchart TD\nMARK@{MARK}",
            "flowchart TD\nend[MARK]",
        ] {
            let problem = check(&format!("```mermaid\n{code}\n```")).problem.unwrap_or_else(|| panic!("drawn: {code}"));
            assert!(problem.lang == Lang::Mermaid && !problem.reason.contains("MARK"), "{problem:?}");
        }
        for long in [format!("a{}", "9".repeat(60)), format!("a[\"{}\"]", "9".repeat(300))] {
            let problem = check(&format!("```mermaid\nflowchart TD\n{long}\n```")).problem.unwrap();
            assert!(!problem.reason.contains("999"), "{problem:?}");
        }
    }
}
