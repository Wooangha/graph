//! What a message shows for each of its code blocks (docs/drawing-spec.md 1.6, 5): a drawing, code
//! with the reason it isn't drawn, or plain code; and the short text that stands for a chart where
//! the message is folded.

// The backend folds replies, but shows no message.
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

use std::borrow::Cow;
use std::fmt;
use std::rc::Rc;

use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde_json::value::RawValue;

use super::chart::{self, Chart, Problem};
use super::fence::{self, Block};

/// The most drawings in a message; the blocks that fail count too.
pub(super) const MAX_FIGURES: usize = 10;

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
    Figure(Rc<Chart>),
    /// Code, with why it isn't drawn.
    Code(String),
    /// "그림 작성 중…"
    Writing,
}

/// A chart as [`Cache`] keeps it.
pub type Read = Result<Rc<Chart>, Problem>;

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
    /// not drawn. `read` reads the block; it is called only when the block may be drawn.
    pub fn next(&mut self, lang: &str, closed: bool, in_item: bool, read: impl FnOnce() -> Read) -> Shown {
        if self.place == Place::Nowhere || !is_chart(lang, in_item) {
            return Shown::Plain;
        }
        if !closed {
            return match self.place {
                Place::Draft => Shown::Writing,
                Place::Partial => Shown::Code("앞부분만 받아서 그리지 않았어요".into()),
                _ => Shown::Code("그림이 완성되지 않았어요".into()),
            };
        }
        self.seen += 1;
        if self.seen > MAX_FIGURES {
            return Shown::Code(format!("한 메시지에 {MAX_FIGURES}개까지 그려요"));
        }
        match read() {
            Ok(chart) => Shown::Figure(chart),
            Err(problem) => Shown::Code(problem.to_string()),
        }
    }
}

/// `mermaid` is code like any other until flowcharts are drawn (spec 0, 1-2).
pub fn is_chart(lang: &str, in_item: bool) -> bool {
    !in_item && lang.eq_ignore_ascii_case("chart")
}

/// The charts read last, with those that failed, so that a frame reads none again. One for the
/// app: the same block in two messages is read once. Of the key the spec gives (5), the language
/// is always `chart` here and what the app supports never changes while it runs.
#[derive(Default)]
pub struct Cache {
    /// The one used last is at the end.
    entries: Vec<Entry>,
}

struct Entry {
    code: String,
    source_bytes: usize,
    read: Read,
}

impl Cache {
    const MAX: usize = 256;

    /// [`chart::read`], once per block.
    pub fn read(&mut self, code: &str, source_bytes: usize) -> Read {
        // Refused by its size alone: nothing to gain, and its text could be of any length.
        if source_bytes > chart::MAX_SOURCE_BYTES {
            return chart::read(code, source_bytes).map(Rc::new);
        }
        let entry = match self.entries.iter().position(|e| e.source_bytes == source_bytes && e.code == code) {
            Some(at) => self.entries.remove(at),
            None => {
                if self.entries.len() == Self::MAX {
                    self.entries.remove(0);
                }
                Entry { code: code.into(), source_bytes, read: chart::read(code, source_bytes).map(Rc::new) }
            }
        };
        let read = entry.read.clone();
        self.entries.push(entry);
        read
    }
}

/// What stands for a block where its message is folded: `(차트: 제목)`, or `(차트)` when the block
/// can't be read. One that isn't closed (a preview is cut anywhere) still has its title if that
/// came whole. `None` for any other code. The title is plain text, not markdown.
pub fn summary(block: &Block) -> Option<String> {
    summary_by(block, |code, source_bytes| Some(chart::read(code, source_bytes).ok()?.title))
}

/// `title` reads that of a closed block.
fn summary_by(block: &Block, title: impl FnOnce(&str, usize) -> Option<String>) -> Option<String> {
    if !is_chart(block.lang, block.item.is_some()) {
        return None;
    }
    let code = block.code.join("\n");
    let title = if block.closed { title(&code, block.source_bytes) } else { first_title(&code) };
    Some(title.map_or("(차트)".into(), |title| format!("(차트: {title})")))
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

/// Whether [`fold_charts`] leaves a chart out of `text`.
pub fn has_chart(text: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let mut at = 0;
    while at < lines.len() {
        match fence::block(&lines, at, false) {
            Some(block) if is_chart(block.lang, block.item.is_some()) => return true,
            Some(block) => at = block.next,
            None => at += 1,
        }
    }
    false
}

/// `text` with each chart block as its [`summary`] on one line, and the rest as it is.
pub fn fold_charts<'a>(text: &'a str, cache: &mut Cache) -> Cow<'a, str> {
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
        let title = |code: &str, source_bytes| Some(cache.read(code, source_bytes).ok()?.title.clone());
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

    fn read(code: &str) -> Read {
        chart::read(code, code.len()).map(Rc::new)
    }

    /// C4: what each code block shows, by language, place, closing and errors.
    #[test]
    fn a_block_is_drawn_written_or_code_with_a_reason() {
        use Place::*;
        let good = source("제목");
        let drawn = || Shown::Figure(read(&good).unwrap());
        let code = |why: &str| Shown::Code(why.into());
        let (unfinished, cut) = ("그림이 완성되지 않았어요", "앞부분만 받아서 그리지 않았어요");
        for (lang, place, closed, in_item, source, shown) in [
            // The language, in any case.
            ("chart", Finished, true, false, &*good, drawn()),
            ("Chart", Finished, true, false, &good, drawn()),
            ("CHART", Draft, true, false, &good, drawn()),
            ("", Finished, true, false, &good, Shown::Plain),
            ("json", Finished, true, false, &good, Shown::Plain),
            ("charts", Finished, true, false, &good, Shown::Plain),
            ("mermaid", Finished, true, false, "flowchart TD", Shown::Plain),
            ("mermaid", Draft, false, false, "flowchart TD", Shown::Plain),
            // Closed: drawn wherever drawings are.
            ("chart", Draft, true, false, &good, drawn()),
            ("chart", Partial, true, false, &good, drawn()),
            // Not closed, however good it is.
            ("chart", Draft, false, false, &good, Shown::Writing),
            ("chart", Finished, false, false, &good, code(unfinished)),
            ("chart", Partial, false, false, &good, code(cut)),
            // On a list item's line.
            ("chart", Finished, true, true, &good, Shown::Plain),
            ("chart", Draft, false, true, &good, Shown::Plain),
            ("chart", Partial, false, true, &good, Shown::Plain),
            // Where nothing is drawn.
            ("chart", Nowhere, true, false, &good, Shown::Plain),
            ("chart", Nowhere, false, false, &good, Shown::Plain),
            ("chart", Nowhere, true, false, "{", Shown::Plain),
            // Errors, with what the block has there.
            ("chart", Finished, true, false, "", code("차트 내용이 비어 있어요")),
            ("chart", Draft, true, false, "{\n\"color\": 1}", code("2번째 줄: 모르는 필드예요 (color)")),
            ("chart", Partial, true, false, "[]", code("1번째 줄: 차트는 JSON 객체({ })여야 해요")),
        ] {
            let next = Figures::new(place).next(lang, closed, in_item, || read(source));
            assert_eq!(next, shown, "{lang:?} {place:?} closed {closed} in_item {in_item} {source:?}");
        }
    }

    #[test]
    fn a_message_has_ten_drawings_with_those_that_fail() {
        let good = source("제목");
        for place in [Place::Finished, Place::Draft, Place::Partial] {
            let mut figures = Figures::new(place);
            for i in 0..10 {
                // None of these count.
                assert_eq!(figures.next("mermaid", true, false, || unreachable!()), Shown::Plain);
                assert_eq!(figures.next("rust", true, false, || unreachable!()), Shown::Plain);
                assert_eq!(figures.next("chart", true, true, || unreachable!()), Shown::Plain);
                let shown = figures.next("chart", true, false, || read(if i % 2 == 0 { &good } else { "{" }));
                assert_eq!(matches!(shown, Shown::Figure(_)), i % 2 == 0, "{i}: {shown:?}");
            }
            // Not even read. Whether it is closed comes first.
            let over = Shown::Code("한 메시지에 10개까지 그려요".into());
            for _ in 0..2 {
                assert_eq!(figures.next("chart", true, false, || unreachable!()), over);
            }
            let open = figures.next("chart", false, false, || unreachable!());
            assert_eq!(open, Figures::new(place).next("chart", false, false, || unreachable!()));
            assert_eq!(figures.next("rust", true, false, || unreachable!()), Shown::Plain);
        }
    }

    #[test]
    fn a_block_is_read_once_also_when_it_fails() {
        let mut cache = Cache::default();
        let good = source("제목");
        let first = cache.read(&good, good.len()).unwrap();
        assert!(Rc::ptr_eq(&first, &cache.read(&good, good.len()).unwrap()));
        assert_eq!(cache.read("{", 1), read("{"));
        assert_eq!(cache.read("{", 1), read("{"));
        assert_eq!(cache.entries.len(), 2);
        // The same code, indented more in its message.
        assert!(!Rc::ptr_eq(&first, &cache.read(&good, good.len() + 4).unwrap()));
        assert_eq!(cache.entries.len(), 3);
        // Too long: said, not kept.
        assert!(cache.read(&good, chart::MAX_SOURCE_BYTES + 1).is_err());
        assert_eq!(cache.entries.len(), 3);
    }

    #[test]
    fn the_cache_drops_what_was_not_used_for_longest() {
        let mut cache = Cache::default();
        let good = source("제목");
        let first = cache.read(&good, good.len()).unwrap();
        for i in 1..Cache::MAX {
            let _ = cache.read(&i.to_string(), 1);
        }
        // Used again, so "1" goes before it.
        assert!(Rc::ptr_eq(&first, &cache.read(&good, good.len()).unwrap()));
        let _ = cache.read("new", 3);
        assert_eq!(cache.entries.len(), Cache::MAX);
        assert!(!cache.entries.iter().any(|e| e.code == "1"));
        assert!(cache.entries.iter().any(|e| e.code == "2"));
        assert!(Rc::ptr_eq(&first, &cache.read(&good, good.len()).unwrap()));
    }

    #[test]
    fn a_folded_chart_is_its_title() {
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
            ("```mermaid\nflowchart TD\n```".into(), None),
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
    fn a_folded_text_has_its_charts_on_one_line_and_the_rest_as_written() {
        let chart = format!("```chart\n{}\n```", source("응답 시간"));
        for (text, folded) in [
            (format!("앞\n\n{chart}\n\n뒤\n"), "앞\n\n(차트: 응답 시간)\n\n뒤\n"),
            (chart.clone(), "(차트: 응답 시간)"),
            (format!("{chart}\r\n뒤\r\n").replace("\n```", "\r\n```"), "(차트: 응답 시간)\r\n뒤\r\n"),
            (format!("{chart}\n{chart}\n"), "(차트: 응답 시간)\n(차트: 응답 시간)\n"),
            ("앞\n~~~chart\n{\"title\":\"열림\",\n".into(), "앞\n(차트: 열림)\n"),
            (format!("```rust\n  a\n```\n{chart}\n  끝  "), "```rust\n  a\n```\n(차트: 응답 시간)\n  끝  "),
        ] {
            assert_eq!(fold_charts(&text, &mut Cache::default()), folded, "{text:?}");
            assert!(has_chart(&text), "{text:?}");
        }
        // Nothing to fold.
        for text in [
            "",
            "\n",
            "  글\r\n\r\n끝",
            "```rust\n\ta\n```\n",
            "```mermaid\nflowchart TD\n```",
            &format!("- {chart}\n"),
            &format!("````text\n{chart}\n````"),
        ] {
            let folded = fold_charts(text, &mut Cache::default());
            assert!(matches!(folded, Cow::Borrowed(same) if same == text), "{text:?}");
            assert!(!has_chart(text), "{text:?}");
        }
    }
}
