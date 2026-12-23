//! What a message shows for each of its code blocks (docs/drawing-spec.md 1.6, 5): a drawing, code
//! with the reason it isn't drawn, or plain code; and the short text that stands for a drawing
//! where the message is folded.

// The backend folds replies, but shows no message.
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

use std::borrow::Cow;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;

use super::chart::{self, Chart, Problem};
use super::fence::{self, Block};
use super::flow::{self, Flow, Opening};

/// The most drawings in a message; the blocks that fail count too.
pub(super) const MAX_FIGURES: usize = 10;

/// A language whose blocks are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Chart,
    /// Of its diagrams, only flowcharts.
    Mermaid,
}

impl Lang {
    /// `None` for all other code, and for a block on a list item's line, which is never drawn.
    pub fn of(lang: &str, in_item: bool) -> Option<Self> {
        let all = [("chart", Self::Chart), ("mermaid", Self::Mermaid)];
        all.into_iter().find(|(name, _)| !in_item && lang.eq_ignore_ascii_case(name)).map(|(_, lang)| lang)
    }

    /// What its drawings are called on the screen.
    pub fn name(self) -> &'static str {
        match self {
            Self::Chart => "차트",
            Self::Mermaid => "순서도",
        }
    }

    pub(super) fn read(self, code: &str, source_bytes: usize) -> Read {
        Ok(match self {
            Self::Chart => Figure::Chart(Rc::new(chart::read(code, source_bytes)?)),
            Self::Mermaid => Figure::Flow(Arc::new(flow::read(code, source_bytes)?)),
        })
    }
}

/// Where a message is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Nothing is drawn here: thinking, tool output, the texts between an agent's steps.
    Nowhere,
    /// The message is whole, also when its turn was stopped.
    Finished,
    /// It is still being written.
    Draft,
    /// Only its first part was received.
    Partial,
}

/// What stands in a code block's place.
#[derive(Clone, Debug, PartialEq)]
pub enum Shown {
    /// Code, as any other block.
    Plain,
    Figure(Figure),
    /// Code, with why it isn't drawn.
    Code(String),
    /// "그림 작성 중…", under the language's name.
    Writing(Lang),
}

/// What is drawn for a block.
#[derive(Clone, Debug, PartialEq)]
pub enum Figure {
    Chart(Rc<Chart>),
    /// It is laid out on another thread.
    Flow(Arc<Flow>),
}

impl Figure {
    pub fn lang(&self) -> Lang {
        match self {
            Self::Chart(_) => Lang::Chart,
            Self::Flow(_) => Lang::Mermaid,
        }
    }
}

/// A block as [`Cache`] keeps it.
pub type Read = Result<Figure, Problem>;

/// Goes through one message's code blocks from the top, as the limit counts them.
pub struct Figures {
    place: Place,
    seen: usize,
}

impl Figures {
    pub fn new(place: Place) -> Self {
        Self { place, seen: 0 }
    }

    /// What the message's next code block shows. Every one has to come by, also those that are
    /// not drawn. `read` reads `code`; it is called only when the block may be drawn.
    pub fn next(
        &mut self,
        lang: &str,
        code: &str,
        closed: bool,
        in_item: bool,
        read: impl FnOnce(Lang) -> Read,
    ) -> Shown {
        let Some(lang) = Lang::of(lang, in_item).filter(|_| self.place != Place::Nowhere) else {
            return Shown::Plain;
        };
        if !closed {
            return match self.place {
                // No drawing comes of another diagram. The reason waits until the block is closed.
                Place::Draft if lang == Lang::Mermaid && flow::opening(code) == Opening::Other => Shown::Plain,
                Place::Draft => Shown::Writing(lang),
                Place::Partial => Shown::Code("앞부분만 받아서 그리지 않았어요".into()),
                _ => Shown::Code("그림이 완성되지 않았어요".into()),
            };
        }
        self.seen += 1;
        if self.seen > MAX_FIGURES {
            return Shown::Code(format!("한 메시지에 {MAX_FIGURES}개까지 그려요"));
        }
        match read(lang) {
            Ok(figure) => Shown::Figure(figure),
            Err(problem) => Shown::Code(problem.to_string()),
        }
    }
}

/// The blocks read last, with those that failed, so that a frame reads none again. One for the
/// app: the same block in two messages is read once. Of the key the spec gives (5), what the app
/// supports is left out: it never changes while the app runs.
#[derive(Default)]
pub struct Cache {
    /// The one used last is at the end.
    entries: Vec<Entry>,
}

struct Entry {
    lang: Lang,
    code: String,
    source_bytes: usize,
    read: Read,
}

impl Cache {
    const MAX: usize = 256;

    /// [`chart::read`] or [`flow::read`], once per block.
    pub fn read(&mut self, lang: Lang, code: &str, source_bytes: usize) -> Read {
        // Refused by its size alone: nothing to gain, and its text could be of any length.
        if source_bytes > chart::MAX_SOURCE_BYTES {
            return lang.read(code, source_bytes);
        }
        let is_it = |e: &Entry| (e.lang, e.source_bytes) == (lang, source_bytes) && e.code == code;
        let entry = match self.entries.iter().position(is_it) {
            Some(at) => self.entries.remove(at),
            None => {
                if self.entries.len() == Self::MAX {
                    self.entries.remove(0);
                }
                Entry { lang, code: code.into(), source_bytes, read: lang.read(code, source_bytes) }
            }
        };
        let read = entry.read.clone();
        self.entries.push(entry);
        read
    }
}

/// What stands for a block where its message is folded. `(차트: 제목)`, or `(차트)` when the block
/// can't be read; one that isn't closed (a preview is cut anywhere) still has its title if that
/// came whole. `(순서도)` for what is meant as a flowchart, also when it can't be drawn. `None` for
/// any other code. The title is plain text, not markdown.
pub fn summary(block: &Block) -> Option<String> {
    summary_by(block, |code, source_bytes| Some(chart::read(code, source_bytes).ok()?.title))
}

/// `title` reads that of a closed block.
fn summary_by(block: &Block, title: impl FnOnce(&str, usize) -> Option<String>) -> Option<String> {
    let lang = folds_as(block)?;
    let code = block.code.join("\n");
    let title = match lang {
        Lang::Mermaid => None,
        Lang::Chart if block.closed => title(&code, block.source_bytes),
        Lang::Chart => first_title(&code),
    };
    let name = lang.name();
    Some(title.map_or_else(|| format!("({name})"), |title| format!("({name}: {title})")))
}

/// The language of a block that has a [`summary`].
fn folds_as(block: &Block) -> Option<Lang> {
    let lang = Lang::of(block.lang, block.item.is_some())?;
    let is_drawing = lang == Lang::Chart || flow::opening(&block.code.join("\n")) == Opening::Flowchart;
    is_drawing.then_some(lang)
}

/// The title in the start of a chart's block.
fn first_title(code: &str) -> Option<String> {
    /// Keeps the title aside, as reading the object ends in an error where the text ends.
    struct Title<'a, 'de>(&'a mut Option<&'de RawValue>);

    impl<'de> Visitor<'de> for Title<'_, 'de> {
        type Value = ();

        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == "title" {
                    *self.0 = Some(map.next_value()?);
                    break;
                }
                map.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }
    }

    let mut title = None;
    let _ = serde_json::Deserializer::from_str(code).deserialize_map(Title(&mut title));
    // In the smallest chart there is, so that the rules for a title are `chart::read`'s.
    let whole = format!(r#"{{"type":"bar","title":{},"x":["x"],"series":[{{"name":"s","values":[0]}}]}}"#, title?);
    chart::read(&whole, whole.len()).ok().map(|chart| chart.title)
}

/// Whether [`fold_figures`] leaves a drawing out of `text`.
pub fn has_figure(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let mut at = 0;
    while at < lines.len() {
        match fence::block(&lines, at, false) {
            Some(block) if folds_as(&block).is_some() => return true,
            Some(block) => at = block.next,
            None => at += 1,
        }
    }
    false
}

/// `text` with each drawing's block as its [`summary`] on one line, and the rest as it is.
pub fn fold_figures<'a>(text: &'a str, cache: &mut Cache) -> Cow<'a, str> {
    let lines: Vec<&str> = text.lines().collect();
    let written: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = String::new();
    // Up to where `out` has the text.
    let mut done = 0;
    let mut at = 0;
    while at < lines.len() {
        let Some(block) = fence::block(&lines, at, false) else {
            at += 1;
            continue;
        };
        let title = |code: &str, source_bytes| match cache.read(Lang::Chart, code, source_bytes) {
            Ok(Figure::Chart(chart)) => Some(chart.title.clone()),
            _ => None,
        };
        if let Some(summary) = summary_by(&block, title) {
            out.extend(written[done..at].iter().copied());
            out.push_str(&summary);
            // The line break after the block stays.
            let last = block.next - 1;
            out.push_str(&written[last][lines[last].len()..]);
            done = block.next;
        }
        at = block.next;
    }
    if done == 0 {
        return text.into();
    }
    out.extend(written[done..].iter().copied());
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(title: &str) -> String {
        format!(r#"{{"type":"bar","title":"{title}","x":["a"],"series":[{{"name":"s","values":[1]}}]}}"#)
    }

    const FLOW: &str = "flowchart TD\na --> b";
    const SEQUENCE: &str = "sequenceDiagram\na->>b: 글";

    fn chart(code: &str) -> Read {
        Lang::Chart.read(code, code.len())
    }

    /// Whether both are one and the same reading.
    fn is_same(a: &Figure, b: &Figure) -> bool {
        match (a, b) {
            (Figure::Chart(a), Figure::Chart(b)) => Rc::ptr_eq(a, b),
            (Figure::Flow(a), Figure::Flow(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// C4: what each code block shows, by language, place, closing and errors.
    #[test]
    fn a_block_is_drawn_written_or_code_with_a_reason() {
        use Place::*;
        let good = source("제목");
        let drawn = || Shown::Figure(chart(&good).unwrap());
        let flow = |code: &str| Shown::Figure(Lang::Mermaid.read(code, code.len()).unwrap());
        let code = |why: &str| Shown::Code(why.into());
        let (unfinished, cut) = ("그림이 완성되지 않았어요", "앞부분만 받아서 그리지 않았어요");
        let other =
            "1번째 줄: 순서도만 그릴 수 있어요. 첫 줄은 flowchart TD나 flowchart LR이어야 해요 (sequenceDiagram)";
        for (lang, place, closed, in_item, source, shown) in [
            // The language, in any case.
            ("chart", Finished, true, false, &*good, drawn()),
            ("Chart", Finished, true, false, &good, drawn()),
            ("CHART", Draft, true, false, &good, drawn()),
            ("mermaid", Finished, true, false, FLOW, flow(FLOW)),
            ("Mermaid", Draft, true, false, FLOW, flow(FLOW)),
            ("", Finished, true, false, &good, Shown::Plain),
            ("json", Finished, true, false, &good, Shown::Plain),
            ("charts", Finished, true, false, &good, Shown::Plain),
            ("flowchart", Finished, true, false, FLOW, Shown::Plain),
            // Closed: drawn wherever drawings are.
            ("chart", Draft, true, false, &good, drawn()),
            ("chart", Partial, true, false, &good, drawn()),
            ("mermaid", Partial, true, false, FLOW, flow(FLOW)),
            // Not closed, however good it is.
            ("chart", Draft, false, false, &good, Shown::Writing(Lang::Chart)),
            ("chart", Finished, false, false, &good, code(unfinished)),
            ("chart", Partial, false, false, &good, code(cut)),
            ("mermaid", Draft, false, false, FLOW, Shown::Writing(Lang::Mermaid)),
            ("mermaid", Finished, false, false, FLOW, code(unfinished)),
            ("mermaid", Partial, false, false, FLOW, code(cut)),
            ("mermaid", Finished, false, false, SEQUENCE, code(unfinished)),
            // A draft of what won't be a flowchart is code as soon as that is known.
            ("mermaid", Draft, false, false, "", Shown::Writing(Lang::Mermaid)),
            ("mermaid", Draft, false, false, "flowch", Shown::Writing(Lang::Mermaid)),
            ("mermaid", Draft, false, false, "flowchart TD", Shown::Writing(Lang::Mermaid)),
            ("mermaid", Draft, false, false, "Flowchart TD\na", Shown::Writing(Lang::Mermaid)),
            ("mermaid", Draft, false, false, "%% 흐름\n%%{init: {}}%%\ngraph LR\na", Shown::Writing(Lang::Mermaid)),
            ("mermaid", Draft, false, false, "%% 흐름\n%%{init: {}}%%\n", Shown::Writing(Lang::Mermaid)),
            ("mermaid", Draft, false, false, "sequenceDiagram", Shown::Writing(Lang::Mermaid)),
            ("mermaid", Draft, false, false, "sequenceDiagram\n", Shown::Plain),
            ("mermaid", Draft, false, false, "%% 흐름\npie title 글\n", Shown::Plain),
            // On a list item's line.
            ("chart", Finished, true, true, &good, Shown::Plain),
            ("chart", Draft, false, true, &good, Shown::Plain),
            ("chart", Partial, false, true, &good, Shown::Plain),
            ("mermaid", Finished, true, true, FLOW, Shown::Plain),
            ("mermaid", Draft, false, true, FLOW, Shown::Plain),
            // Where nothing is drawn.
            ("chart", Nowhere, true, false, &good, Shown::Plain),
            ("chart", Nowhere, false, false, &good, Shown::Plain),
            ("chart", Nowhere, true, false, "{", Shown::Plain),
            ("mermaid", Nowhere, true, false, FLOW, Shown::Plain),
            ("mermaid", Nowhere, false, false, FLOW, Shown::Plain),
            // Errors, with what the block has there.
            ("chart", Finished, true, false, "", code("차트 내용이 비어 있어요")),
            ("chart", Draft, true, false, "{\n\"color\": 1}", code("2번째 줄: 모르는 필드예요 (color)")),
            ("chart", Partial, true, false, "[]", code("1번째 줄: 차트는 JSON 객체({ })여야 해요")),
            ("mermaid", Finished, true, false, SEQUENCE, code(other)),
            ("mermaid", Draft, true, false, SEQUENCE, code(other)),
            (
                "mermaid",
                Finished,
                true,
                false,
                "Flowchart TD\na",
                code("1번째 줄: flowchart와 graph는 소문자로 써 주세요 (Flowchart)"),
            ),
        ] {
            let next = Figures::new(place).next(lang, source, closed, in_item, |lang| lang.read(source, source.len()));
            assert_eq!(next, shown, "{lang:?} {place:?} closed {closed} in_item {in_item} {source:?}");
        }
    }

    #[test]
    fn a_message_has_ten_drawings_with_those_that_fail() {
        let good = source("제목");
        let blocks = [("chart", &*good), ("mermaid", SEQUENCE), ("mermaid", FLOW), ("chart", "{")];
        for place in [Place::Finished, Place::Draft, Place::Partial] {
            let mut figures = Figures::new(place);
            for i in 0..10 {
                // None of these count.
                assert_eq!(figures.next("rust", "", true, false, |_| unreachable!()), Shown::Plain);
                assert_eq!(figures.next("chart", &good, true, true, |_| unreachable!()), Shown::Plain);
                assert_eq!(figures.next("mermaid", FLOW, true, true, |_| unreachable!()), Shown::Plain);
                let (lang, code) = blocks[i % 4];
                let shown = figures.next(lang, code, true, false, |lang| lang.read(code, code.len()));
                assert_eq!(matches!(shown, Shown::Figure(_)), i % 2 == 0, "{i}: {shown:?}");
            }
            // Not even read. Whether it is closed comes first.
            let over = Shown::Code("한 메시지에 10개까지 그려요".into());
            for (lang, code) in blocks {
                assert_eq!(figures.next(lang, code, true, false, |_| unreachable!()), over);
                let open = figures.next(lang, code, false, false, |_| unreachable!());
                assert_eq!(open, Figures::new(place).next(lang, code, false, false, |_| unreachable!()));
            }
            assert_eq!(figures.next("rust", "", true, false, |_| unreachable!()), Shown::Plain);
        }
    }

    #[test]
    fn a_block_is_read_once_also_when_it_fails() {
        let mut cache = Cache::default();
        let good = source("제목");
        for (lang, code) in [(Lang::Chart, &*good), (Lang::Mermaid, FLOW)] {
            let mut cache = Cache::default();
            let first = cache.read(lang, code, code.len()).unwrap();
            assert!(is_same(&first, &cache.read(lang, code, code.len()).unwrap()), "{lang:?}");
            for _ in 0..2 {
                assert_eq!(cache.read(lang, "{", 1), lang.read("{", 1));
            }
            assert_eq!(cache.entries.len(), 2);
            // The same code, indented more in its message.
            assert!(!is_same(&first, &cache.read(lang, code, code.len() + 4).unwrap()), "{lang:?}");
            assert_eq!(cache.entries.len(), 3);
            // Too long: said, not kept.
            assert!(cache.read(lang, code, chart::MAX_SOURCE_BYTES + 1).is_err());
            assert_eq!(cache.entries.len(), 3);
        }
        // The same source in both languages.
        assert!(matches!(cache.read(Lang::Mermaid, FLOW, FLOW.len()), Ok(Figure::Flow(_))));
        for _ in 0..2 {
            assert_eq!(cache.read(Lang::Chart, FLOW, FLOW.len()), chart(FLOW));
            assert!(matches!(cache.read(Lang::Mermaid, FLOW, FLOW.len()), Ok(Figure::Flow(_))));
        }
        assert_eq!(cache.entries.len(), 2);
    }

    #[test]
    fn the_cache_drops_what_was_not_used_for_longest() {
        let mut cache = Cache::default();
        let good = source("제목");
        let good = |cache: &mut Cache| cache.read(Lang::Chart, &good, good.len()).unwrap();
        let first = good(&mut cache);
        // Both languages share the room.
        for i in 1..Cache::MAX {
            let _ = cache.read([Lang::Chart, Lang::Mermaid][i % 2], &i.to_string(), 1);
        }
        // Used again, so "1" goes before it.
        assert!(is_same(&first, &good(&mut cache)));
        let _ = cache.read(Lang::Chart, "new", 3);
        assert_eq!(cache.entries.len(), Cache::MAX);
        assert!(!cache.entries.iter().any(|e| e.code == "1"));
        assert!(cache.entries.iter().any(|e| e.code == "2"));
        assert!(is_same(&first, &good(&mut cache)));
    }

    #[test]
    fn a_folded_drawing_is_its_name_and_title() {
        let long = |n: usize| "가".repeat(n);
        let whole = |title: &str| format!("```chart\n{}\n```", source(title));
        let open = |code: &str| format!("```chart\n{code}");
        for (text, folded) in [
            (whole("응답 시간 비교"), Some("(차트: 응답 시간 비교)")),
            (whole("응답 시간 비교").replace("chart", "CHART x"), Some("(차트: 응답 시간 비교)")),
            (whole(r" \u202e*별*\t`a` [b](c) "), Some("(차트: *별* `a` [b](c))")),
            // Closed, and can't be read: the title in it is no help.
            (whole("제목").replace("bar", "pie"), Some("(차트)")),
            (whole(&long(101)), Some("(차트)")),
            (format!("```chart\n{}{}\n```", source("제목"), " ".repeat(chart::MAX_SOURCE_BYTES)), Some("(차트)")),
            ("```chart\n```".into(), Some("(차트)")),
            // Not closed.
            (open(&source("응답 시간")), Some("(차트: 응답 시간)")),
            (open(r#"{"type":"bar","title":"응답 시간","x":["a"#), Some("(차트: 응답 시간)")),
            (open(r#"{"title":"응답 시간""#), Some("(차트: 응답 시간)")),
            (open("{\n  \"x\": [{\"title\": \"안\"}, 1],\n  \"title\": \"밖\",\n"), Some("(차트: 밖)")),
            (open(r#"{"t\u0069tle":"\ud55c \"글\"\u200b ","#), Some("(차트: 한 \"글\")")),
            (open(r#"{"type":"bar","title":"응답 시"#), Some("(차트)")),
            (open(r#"{"type":"bar","title":"#), Some("(차트)")),
            (open(r#"{"type":"bar","x":[{"title":"안"}"#), Some("(차트)")),
            (open(r#"{"type":'bar',"title":"응답 시간","#), Some("(차트)")),
            (open(r#"{"title":12,"#), Some("(차트)")),
            (open(r#"{"title":"두\n줄","#), Some("(차트)")),
            (open(r#"{"title":" ","#), Some("(차트)")),
            (open(r#"{"title":"\ud800","#), Some("(차트)")),
            (open(r#"["title","#), Some("(차트)")),
            (open(""), Some("(차트)")),
            (open(&format!(r#"{{"title":"{}","#, long(101))), Some("(차트)")),
            // Not drawn when opened.
            (format!("- {}", whole("제목")), None),
            (whole("제목").replace("chart", "json"), None),
            // A flowchart, whether or not it can be drawn, closed or not.
            (format!("```mermaid\n{FLOW}\n```"), Some("(순서도)")),
            (format!("~~~Mermaid x\n{FLOW}"), Some("(순서도)")),
            ("```mermaid\nflowchart TD\n```".into(), Some("(순서도)")),
            ("```mermaid\nGraph BT\na ==> b\n```".into(), Some("(순서도)")),
            ("```mermaid\n%% 흐름\n\n%%{init: {}}%%\ngraph LR;a".into(), Some("(순서도)")),
            ("```mermaid\nflowchart".into(), Some("(순서도)")),
            // Other diagrams, or it can't be known.
            (format!("```mermaid\n{SEQUENCE}\n```"), None),
            (format!("```mermaid\n{SEQUENCE}"), None),
            ("```mermaid\nflowch".into(), None),
            ("```mermaid\n%% flowchart".into(), None),
            ("```mermaid\n```".into(), None),
            (format!("- ```mermaid\n  {}\n  ```", FLOW.replace('\n', "\n  ")), None),
        ] {
            let lines: Vec<&str> = text.lines().collect();
            let block = fence::block(&lines, 0, false).unwrap();
            assert_eq!(summary(&block).as_deref(), folded, "{text}");
        }
        let most = format!("(차트: {})", long(100));
        for text in [whole(&long(100)), open(&format!(r#"{{"title":"{}","#, long(100)))] {
            let lines: Vec<&str> = text.lines().collect();
            assert_eq!(summary(&fence::block(&lines, 0, false).unwrap()), Some(most.clone()));
        }
    }

    #[test]
    fn a_folded_text_has_its_drawings_on_one_line_and_the_rest_as_written() {
        let chart = format!("```chart\n{}\n```", source("응답 시간"));
        for (text, folded) in [
            (format!("앞\n\n{chart}\n\n뒤\n"), "앞\n\n(차트: 응답 시간)\n\n뒤\n"),
            (chart.clone(), "(차트: 응답 시간)"),
            (format!("{chart}\r\n뒤\r\n").replace("\n```", "\r\n```"), "(차트: 응답 시간)\r\n뒤\r\n"),
            (format!("{chart}\n{chart}\n"), "(차트: 응답 시간)\n(차트: 응답 시간)\n"),
            ("앞\n~~~chart\n{\"title\":\"열림\",\n".into(), "앞\n(차트: 열림)\n"),
            (format!("{chart}\n```mermaid\n{FLOW}\n```\n뒤"), "(차트: 응답 시간)\n(순서도)\n뒤"),
            (
                format!("```mermaid\n{SEQUENCE}\n```\n```mermaid\n{FLOW}"),
                "```mermaid\nsequenceDiagram\na->>b: 글\n```\n(순서도)",
            ),
            (format!("```rust\n  a\n```\n{chart}\n  끝  "), "```rust\n  a\n```\n(차트: 응답 시간)\n  끝  "),
        ] {
            assert_eq!(fold_figures(&text, &mut Cache::default()), folded, "{text:?}");
            assert!(has_figure(&text), "{text:?}");
        }
        // Nothing to fold.
        for text in [
            "",
            "\n",
            "  글\r\n\r\n끝",
            "```rust\n\ta\n```\n",
            &format!("```mermaid\n{SEQUENCE}\n```"),
            "앞\n```mermaid\nflowch",
            "- ```mermaid\n  flowchart TD\n  ```",
            &format!("- {chart}\n"),
            &format!("````text\n{chart}\n````"),
        ] {
            let folded = fold_figures(text, &mut Cache::default());
            assert!(matches!(folded, Cow::Borrowed(same) if same == text), "{text:?}");
            assert!(!has_figure(text), "{text:?}");
        }
    }
}
