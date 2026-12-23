//! What agents are told about drawings (docs/drawing-spec.md 6, 7), and which of the blocks they
//! wrote the chat could not draw. Nothing here has a word of a block: it goes into a prompt.

use super::fence;
use super::figure::{Figures, Lang, Place, Shown};

/// Which guide [`guide`] is. A session that was given another one is given this one, once.
pub const VERSION: u32 = 1;

/// Spec 7, [공통].
const COMMON: &str = "Drawing: the app shows the code blocks below as pictures in the chat. Use one only when it is clearer than text or a table, and also state the main point in words. Always close the fence. At most 10 per message. To show such code without drawing it, put the whole block inside a ````text fence.";

/// Spec 7, [차트].
const CHART: &str = r#"- Chart: ```chart with one JSON object: {"type":"bar","title":"월별 처리","unit":"건","x":["1월","2월"],"series":[{"name":"완료","values":[42,null]}]}. type is bar, hbar (horizontal, good for long names) or line. Only unit is optional; no other fields. One plain number per x item, or null if not measured (never 0 for missing). At most 4 series, and 60 bars (x items × series)."#;

/// What an agent has to know to draw, as its system prompt has it.
pub fn guide() -> String {
    format!("{COMMON}\n{CHART}")
}

/// The guide for a session that read its system prompt before this version (spec 6.1).
pub fn guide_note(nonce: &str) -> String {
    format!("[drawing guide] what the app draws in the chat now · #{nonce}\n{}\n--- end #{nonce}", guide())
}

/// Tells an agent that a block of its last turn wasn't drawn (spec 6.2). `reason`: [`Checked`]'s.
pub fn problem_note(reason: &str, nonce: &str) -> String {
    format!(
        "[drawing failed] in your last turn · #{nonce}\n\
         The app could not draw a ```chart block you wrote, so it shows the code: {reason}\n\
         {CHART}\n\
         If it was code only to be shown, ignore this, and next time put it inside a ````text fence. This needs no answer.\n\
         --- end #{nonce}"
    )
}

/// How a message's drawings went.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Checked {
    pub drawn: bool,
    /// Why the first one that isn't drawn isn't, with its line. Words fixed here and in
    /// [`super::chart`], none of the block's.
    pub problem: Option<String>,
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
        let mut problem = None;
        let shown = figures.next(block.lang, &code, block.closed, in_item, |lang| {
            let read = lang.read(&code, block.source_bytes);
            // The words on the screen may have some of the block's.
            problem = read.as_ref().err().map(|p| p.without_source());
            read
        });
        // Guide 1 tells of charts alone: until guide 2, a flowchart only counts for the limit.
        if Lang::of(block.lang, in_item) != Some(Lang::Chart) {
            continue;
        }
        match shown {
            Shown::Figure(_) => found.drawn = true,
            Shown::Code(_) if !block.closed => problem = Some("닫는 줄이 없어서 그림이 완성되지 않았어요".into()),
            _ => {}
        }
        found.problem = found.problem.or(problem);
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
        assert_eq!(guide(), format!("{}\n{}", words("공통"), words("차트")));
    }

    #[test]
    fn the_guide_s_own_example_is_drawn() {
        let from = CHART.find('{').unwrap();
        let example = &CHART[from..CHART.find(". type is").unwrap()];
        assert!(chart::read(example, example.len()).is_ok(), "{example}");
        assert!(CHART.contains(&format!("At most {} series, and {} bars", chart::MAX_SERIES, chart::MAX_BARS)));
        assert!(COMMON.contains(&format!("At most {MAX_FIGURES} per message")));
        // Quoted by an agent, a note or the guide opens no block that is read.
        for text in [guide(), guide_note("abc123"), problem_note("이유", "abc123")] {
            assert_eq!(check(&text), Checked::default(), "{text}");
        }
    }

    #[test]
    fn a_message_is_checked_as_the_chat_draws_it() {
        let bad = "```chart\n{\"type\":\"pie\"}\n```";
        let not_json = "```chart\n{\n  비밀\n}\n```";
        let open = "글\n```chart\n{\"type\":";
        let flow = "```mermaid\nflowchart TD\na --> b\n```";
        let none = |drawn| Checked { drawn, problem: None };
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
            // Flowcharts, which no guide tells of yet: drawn, wrong, another diagram, not closed.
            (flow.into(), none(false)),
            (flow.replace("-->", "==>"), none(false)),
            ("```mermaid\nsequenceDiagram\na->>b: 글\n```".into(), none(false)),
            (flow.trim_end_matches("\n```").into(), none(false)),
            // They count for the limit.
            (format!("{flow}\n").repeat(10) + bad, none(false)),
        ] {
            assert_eq!(check(&text), checked, "{text}");
        }
        for (text, drawn, said) in [
            (bad.to_string(), false, "title 필드가 없어요"),
            (format!("{GOOD}\n{bad}\n{not_json}"), true, "title 필드가 없어요"),
            (format!("{not_json}\n{bad}"), false, "2번째 줄"),
            (format!("{bad}\n{flow}"), false, "title 필드가 없어요"),
            (open.into(), false, "닫는 줄이 없어서"),
            (format!("{open}\n{GOOD}").replacen("```chart", "~~~chart", 1), false, "닫는 줄이 없어서"),
            (format!("```chart\n{}\n```", " ".repeat(20_000)), false, "16,384바이트"),
        ] {
            let checked = check(&text);
            let problem = checked.problem.unwrap_or_else(|| panic!("no problem: {text}"));
            assert!(checked.drawn == drawn && problem.contains(said), "{problem}: {text}");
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
            let problem = check(&text).problem.unwrap_or_else(|| panic!("drawn: {text}"));
            assert!(!problem.contains("MARK") && !problem.contains("999"), "{problem}");
        }
    }
}
