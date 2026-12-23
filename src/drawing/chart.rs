//! Reading a `chart` code block (`docs/drawing-spec.md` 2): JSON in, a checked chart out, with its
//! axis. Nothing here draws or measures text.
//!
//! ```ignore
//! match chart::read(code, source_bytes) {
//!     Ok(chart) => match chart.axis() {
//!         Some(axis) => {
//!             // `axis.ticks`: where the lines go and what is written there.
//!             // `axis.place(v)`: 0 at the axis' start, 1 at its end; for bars also `place(0.0)`.
//!             // `series.runs()`: a line's unbroken parts; one value long is a lone dot.
//!             // `number_text(v)`: a value as it is written, where `chart.writes_values()`.
//!         }
//!         None => {} // Nothing was measured: the title and `NO_VALUES` only.
//!     },
//!     // Shown over the code: "3번째 줄: 모르는 필드예요 (color)".
//!     Err(problem) => problem.to_string(),
//! }
//! ```

// Nothing calls it yet: the screen (D2) and the notes to agents (D3) come next. Remove this then.
#![allow(dead_code)]

use std::fmt;
use std::ops::Range;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use unicode_segmentation::UnicodeSegmentation;

/// The longest block, in bytes, without its fences and before its indentation is taken off.
pub const MAX_SOURCE_BYTES: usize = 16_384;
/// The most bars, `x` × series, with those not measured.
pub const MAX_BARS: usize = 60;
/// The most values of a line chart, with those not measured.
pub const MAX_LINE_VALUES: usize = 400;
pub const MAX_SERIES: usize = 4;
const MAX_VALUE: f64 = 1e15;
const TITLE_CHARS: usize = 100;
const UNIT_CHARS: usize = 20;
const X_CHARS: usize = 60;
const NAME_CHARS: usize = 40;
/// The values are written next to their bars and points up to this many.
const WRITTEN_VALUES: usize = 12;

/// Under the title of a chart with no value at all.
pub const NO_VALUES: &str = "측정값 없음";
/// In the legend, for a series with no value.
pub const NO_DATA: &str = "데이터 없음";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Upright bars.
    Bar,
    /// Lying bars, from the top down in the order of `x`.
    HBar,
    Line,
}

/// A chart that can be drawn. Its texts are cleaned and one line each.
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub kind: Kind,
    pub title: String,
    /// Of the value axis.
    pub unit: Option<String>,
    pub x: Vec<String>,
    pub series: Vec<Series>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub name: String,
    /// One per `x`; `None`: not measured.
    pub values: Vec<Option<f64>>,
}

impl Series {
    pub fn is_empty(&self) -> bool {
        self.values.iter().all(Option::is_none)
    }

    /// The parts of a line between the gaps. A part of one value is drawn as a dot.
    pub fn runs(&self) -> Vec<Range<usize>> {
        let mut runs: Vec<Range<usize>> = Vec::new();
        for (i, _) in self.values.iter().enumerate().filter(|(_, v)| v.is_some()) {
            match runs.last_mut() {
                Some(run) if run.end == i => run.end = i + 1,
                _ => runs.push(i..i + 1),
            }
        }
        runs
    }
}

impl Chart {
    fn measured(&self) -> impl Iterator<Item = f64> + '_ {
        self.series.iter().flat_map(|s| &s.values).flatten().copied()
    }

    pub fn has_legend(&self) -> bool {
        self.series.len() > 1 && self.measured().next().is_some()
    }

    /// Few enough values to write each one.
    pub fn writes_values(&self) -> bool {
        self.measured().count() <= WRITTEN_VALUES
    }

    /// The value axis; `None` when nothing was measured.
    pub fn axis(&self) -> Option<Axis> {
        let lo = self.measured().reduce(f64::min)?;
        let hi = self.measured().reduce(f64::max)?;
        let (lo, hi) = match self.kind {
            Kind::Bar | Kind::HBar if lo == 0. && hi == 0. => (0., 1.),
            Kind::Bar | Kind::HBar => (lo.min(0.), hi.max(0.)),
            // The same value all along: in the middle, with some room.
            Kind::Line if hi - lo <= hi.abs().max(lo.abs()) * 1e-12 => {
                let middle = lo + (hi - lo) / 2.;
                let room = match middle.abs() * 0.1 {
                    0. => 1.,
                    room => room,
                };
                (middle - room, middle + room)
            }
            Kind::Line => (lo, hi),
        };
        // Less than a few of the smallest steps `f64` has: no 3 ticks fit, so it gets some room,
        // on the side away from 0.
        const ROOM: f64 = 1e-322;
        Axis::over(lo, hi).or_else(|| if hi <= 0. { Axis::over(lo - ROOM, hi) } else { Axis::over(lo, hi + ROOM) })
    }
}

/// Why a block is not drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// Of the block, its first line being 1.
    pub line: Option<usize>,
    /// In that line, in characters from 1. Only where the JSON itself is broken.
    pub column: Option<usize>,
    /// In words fixed here: nothing of the block, so it can go into a note to the agent.
    pub reason: String,
    /// What the block has there, cleaned and cut short. For the screen only.
    pub found: Option<String>,
}

impl Problem {
    pub(super) fn new(reason: impl Into<String>) -> Self {
        Self { line: None, column: None, reason: reason.into(), found: None }
    }

    /// With `text`, which the block has there.
    pub(super) fn with_found(self, text: &str) -> Self {
        const FOUND_CHARS: usize = 40;
        // Bounded first, so that a letter with thousands of marks is cut too.
        let text = clean(&text.replace(['\n', '\r'], " ").chars().take(FOUND_CHARS * 4).collect::<String>());
        let mut found: String = text.graphemes(true).take(FOUND_CHARS).collect();
        if found.len() < text.len() {
            found.push('…');
        }
        Self { found: Some(found).filter(|f| !f.is_empty()), ..self }
    }

    /// Where, and why, without anything of the block.
    pub fn without_source(&self) -> String {
        match (self.line, self.column) {
            (Some(line), Some(column)) => format!("{line}번째 줄 {column}번째 글자: {}", self.reason),
            (Some(line), None) => format!("{line}번째 줄: {}", self.reason),
            _ => self.reason.clone(),
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.without_source())?;
        match &self.found {
            Some(found) => write!(f, " ({found})"),
            None => Ok(()),
        }
    }
}

/// Whether a drawing leaves `c` out of its texts and reasons (spec 8): control characters and
/// ones that turn the writing direction or are not seen. U+200D stays, as it joins emoji.
/// `inbox::hidden` has another list, by the inbox's own spec.
pub fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{061C}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
        )
}

/// A text as a drawing shows it: tabs are spaces, hidden characters and outer spaces are gone.
pub fn clean(text: &str) -> String {
    let shown: String = text.chars().map(|c| if c == '\t' { ' ' } else { c }).filter(|c| !is_hidden(*c)).collect();
    shown.trim().to_string()
}

/// Any drawing's block, before it is read (spec 4).
pub(super) fn check_size(source_bytes: usize) -> Result<(), Problem> {
    if source_bytes > MAX_SOURCE_BYTES {
        return Err(Problem::new(format!("그림 원문은 {}바이트까지예요", number_text(MAX_SOURCE_BYTES as f64))));
    }
    Ok(())
}

/// Reads a closed block. `code`: what is between its fences. `source_bytes`: how long that was
/// before its indentation was taken off (`code` can be the longer one: a tab taken off in part
/// leaves spaces).
pub fn read(code: &str, source_bytes: usize) -> Result<Chart, Problem> {
    check_size(source_bytes)?;
    // Checks all of the JSON. What is taken out of it below are pieces of `code`, so each one
    // tells its line.
    let whole: &RawValue = serde_json::from_str(code).map_err(|e| syntax_problem(code, &e))?;
    Reader { code }.chart(whole)
}

fn syntax_problem(code: &str, e: &serde_json::Error) -> Problem {
    use serde_json::error::Category;
    // The parser counts bytes, and 0 is the line break before the line: what is wrong ends there.
    let start: usize = code.split_inclusive('\n').take(e.line().saturating_sub(1)).map(str::len).sum();
    let end = code.floor_char_boundary(start + e.column());
    let said = e.to_string();
    // It stops before a control character, and after anything else that is wrong.
    let control = said.starts_with("control character");
    let column = code[start.min(end)..end].chars().count() + usize::from(control);
    let reason = match e.classify() {
        Category::Eof if code.trim().is_empty() => return Problem::new("차트 내용이 비어 있어요"),
        Category::Eof => "JSON이 끝나지 않았어요. 닫는 괄호나 따옴표가 빠졌는지 봐 주세요",
        _ if said.starts_with("trailing characters") => "JSON이 끝난 뒤에 다른 내용이 있어요",
        _ if control => "글 안에 줄바꿈, 탭 같은 제어 문자를 그대로 쓸 수 없어요",
        _ if code[..end].strip_suffix(['}', ']']).is_some_and(|c| c.trim_end().ends_with(',')) => {
            "마지막 항목 뒤에 쉼표가 있어요"
        }
        _ => "JSON 문법이 맞지 않아요",
    };
    match column {
        0 => Problem { line: Some(e.line().saturating_sub(1).max(1)), ..Problem::new(reason) },
        _ => Problem { line: Some(e.line()), column: Some(column), ..Problem::new(reason) },
    }
}

/// An object's fields in their order, each as it is written. The derived readers would also take
/// an array for an object, and could not say on which line a field is.
struct Fields<'a>(Vec<(&'a RawValue, &'a RawValue)>);

impl<'de> Deserialize<'de> for Fields<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Pairs;
        impl<'de> Visitor<'de> for Pairs {
            type Value = Fields<'de>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut fields = Vec::new();
                while let Some(field) = map.next_entry()? {
                    fields.push(field);
                }
                Ok(Fields(fields))
            }
        }
        d.deserialize_map(Pairs)
    }
}

struct Reader<'a> {
    code: &'a str,
}

impl<'a> Reader<'a> {
    /// `reason` on the line where `at` (a piece of the block) starts.
    fn problem(&self, at: &RawValue, reason: impl Into<String>) -> Problem {
        let start = (at.get().as_ptr() as usize).saturating_sub(self.code.as_ptr() as usize);
        let before = self.code.as_bytes().iter().take(start);
        Problem { line: Some(before.filter(|b| **b == b'\n').count() + 1), ..Problem::new(reason) }
    }

    /// The same, with what is written there.
    fn problem_with(&self, at: &RawValue, reason: impl Into<String>) -> Problem {
        let text = serde_json::from_str::<String>(at.get()).unwrap_or_else(|_| at.get().to_string());
        self.problem(at, reason).with_found(&text)
    }

    /// The fields of `at`, in the order of `known`. `what`: the object, for the reasons.
    fn fields<const N: usize>(
        &self,
        at: &'a RawValue,
        what: &str,
        known: [&str; N],
    ) -> Result<[Option<&'a RawValue>; N], Problem> {
        if !at.get().starts_with('{') {
            return Err(self.problem(at, format!("{what} JSON 객체({{ }})여야 해요")));
        }
        let Fields(fields) = serde_json::from_str(at.get()).map_err(|_| self.unreadable(at))?;
        let mut out = [None; N];
        for (key, value) in fields {
            let name: String = serde_json::from_str(key.get()).map_err(|_| self.unreadable(key))?;
            let Some(i) = known.iter().position(|k| *k == name) else {
                return Err(self.problem_with(key, "모르는 필드예요"));
            };
            if out[i].replace(value).is_some() {
                return Err(self.problem(key, format!("{} 필드가 두 번 있어요", known[i])));
            }
        }
        Ok(out)
    }

    /// What passed as JSON and still can't be read: half of a `\u` pair.
    fn unreadable(&self, at: &RawValue) -> Problem {
        self.problem(at, "읽을 수 없는 글자가 있어요")
    }

    fn list(&self, at: &'a RawValue, what: &str) -> Result<Vec<&'a RawValue>, Problem> {
        if !at.get().starts_with('[') {
            return Err(self.problem(at, format!("{what} 배열([ ])이어야 해요")));
        }
        serde_json::from_str(at.get()).map_err(|_| self.unreadable(at))
    }

    fn string(&self, at: &RawValue, what: &str) -> Result<String, Problem> {
        if !at.get().starts_with('"') {
            return Err(self.problem(at, format!("{what} 큰따옴표로 감싼 글이어야 해요")));
        }
        serde_json::from_str(at.get()).map_err(|_| self.unreadable(at))
    }

    /// A text that is shown: one line of 1 to `max` characters as people count them.
    fn text(&self, at: &RawValue, what: &str, max: usize) -> Result<String, Problem> {
        let text = self.string(at, what)?;
        if text.contains(['\n', '\r']) {
            return Err(self.problem(at, format!("{what} 줄을 바꿀 수 없어요")));
        }
        let text = clean(&text);
        if text.is_empty() {
            return Err(self.problem(at, format!("{what} 비어 있으면 안 돼요")));
        }
        // Also in code points: one letter can carry any number of marks.
        if text.chars().count() > max * 4 || text.graphemes(true).count() > max {
            return Err(self.problem(at, format!("{what} {max}자까지예요")));
        }
        Ok(text)
    }

    fn value(&self, at: &RawValue) -> Result<Option<f64>, Problem> {
        let written = at.get();
        if written == "null" {
            return Ok(None);
        }
        if !written.starts_with(|c: char| c == '-' || c.is_ascii_digit()) {
            return Err(self.problem_with(at, "values에는 숫자나 null만 쓸 수 있어요"));
        }
        let value: f64 = written.parse().map_err(|_| self.unreadable(at))?;
        if value.abs() > MAX_VALUE {
            return Err(self.problem_with(at, "값의 크기는 1,000,000,000,000,000(1e15)까지예요"));
        }
        let digits = written.split(['e', 'E']).next().unwrap_or_default();
        if value == 0. && digits.contains(|c: char| ('1'..='9').contains(&c)) {
            return Err(self.problem_with(at, "0에 너무 가까워서 나타낼 수 없는 값이에요"));
        }
        // Not -0.
        Ok(Some(if value == 0. { 0. } else { value }))
    }

    fn chart(&self, whole: &'a RawValue) -> Result<Chart, Problem> {
        let [kind, title, unit, x, series] = self.fields(whole, "차트는", ["type", "title", "unit", "x", "series"])?;
        let needed = |field: Option<&'a RawValue>, name: &str| {
            field.ok_or_else(|| Problem::new(format!("{name} 필드가 없어요")))
        };
        let (kind, title) = (needed(kind, "type")?, needed(title, "title")?);
        let (x, series) = (needed(x, "x")?, needed(series, "series")?);

        let kind = match self.string(kind, "type은")?.as_str() {
            "bar" => Kind::Bar,
            "hbar" => Kind::HBar,
            "line" => Kind::Line,
            _ => return Err(self.problem_with(kind, "type은 bar, hbar, line 중 하나여야 해요")),
        };
        let title = self.text(title, "title은", TITLE_CHARS)?;
        let unit = match unit {
            Some(at) if at.get() == "null" => {
                return Err(self.problem(at, "unit이 없으면 null을 쓰지 말고 필드를 빼 주세요"));
            }
            Some(at) => Some(self.text(at, "unit은", UNIT_CHARS)?),
            None => None,
        };

        let names = self.list(x, "x는")?;
        if names.is_empty() {
            return Err(self.problem(x, "x에 항목이 하나 이상 있어야 해요"));
        }
        let all = self.list(series, "series는")?;
        if !(1..=MAX_SERIES).contains(&all.len()) {
            let reason = format!("series는 1개에서 {MAX_SERIES}개까지예요 (지금 {}개)", all.len());
            return Err(self.problem(series, reason));
        }
        let (places, limit, what) = match kind {
            Kind::Bar | Kind::HBar => (names.len() * all.len(), MAX_BARS, "막대는"),
            Kind::Line => (names.len() * all.len(), MAX_LINE_VALUES, "선의 값은"),
        };
        if places > limit {
            let reason = format!("{what} x 수 × series 수로 {limit}개까지예요 (지금 {places}개)");
            return Err(self.problem(x, reason));
        }
        let names = names.iter().map(|at| self.text(at, "x의 이름은", X_CHARS)).collect::<Result<Vec<_>, _>>()?;

        let mut read: Vec<Series> = Vec::new();
        for at in all {
            let [name, values] = self.fields(at, "series의 항목은", ["name", "values"])?;
            let needed = |field: Option<&'a RawValue>, name: &str| {
                field.ok_or_else(|| self.problem(at, format!("series의 항목에 {name} 필드가 없어요")))
            };
            let (name_at, values_at) = (needed(name, "name")?, needed(values, "values")?);
            let name = self.text(name_at, "series의 name은", NAME_CHARS)?;
            if read.iter().any(|s| s.name == name) {
                return Err(self.problem_with(name_at, "series의 name이 겹쳐요"));
            }
            let values = self.list(values_at, "values는")?;
            if values.len() != names.len() {
                let reason = format!("values가 {}개인데 x는 {}개예요", values.len(), names.len());
                return Err(self.problem(values_at, reason));
            }
            let values = values.into_iter().map(|at| self.value(at)).collect::<Result<Vec<_>, _>>()?;
            read.push(Series { name, values });
        }
        Ok(Chart { kind, title, unit, x: names, series: read })
    }
}

/// The value axis. It starts and ends at a tick, and every value is on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Axis {
    pub ticks: Vec<Tick>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
    pub value: f64,
    pub label: String,
}

impl Axis {
    pub fn start(&self) -> f64 {
        self.ticks.first().map_or(0., |t| t.value)
    }

    pub fn end(&self) -> f64 {
        self.ticks.last().map_or(1., |t| t.value)
    }

    /// Where `value` is: 0 at the axis' start, 1 at its end.
    pub fn place(&self, value: f64) -> f64 {
        ((value - self.start()) / (self.end() - self.start())).clamp(0., 1.)
    }

    /// The axis for values from `lo` to `hi`, wider to its ticks: 3 to 7 of them, 1, 2 or 5 × 10ⁿ
    /// apart. Of those the one nearest to 5 ticks, then the shortest, then the finest.
    fn over(lo: f64, hi: f64) -> Option<Self> {
        let size = (hi - lo).log10().floor() as i32;
        let mut best: Option<(usize, f64, Vec<Step>)> = None;
        // From the finest, so that among equals the first one stays.
        for power in size - 2..=size + 1 {
            for unit in [1, 2, 5] {
                let Some(ticks) = Step { count: 0, unit, power }.around(lo, hi) else { continue };
                let off = ticks.len().abs_diff(5);
                let length = ticks[ticks.len() - 1].value() - ticks[0].value();
                if best.as_ref().is_none_or(|(o, l, _)| (off, length) < (*o, *l)) {
                    best = Some((off, length, ticks));
                }
            }
        }
        let (.., ticks) = best?;
        Some(Self { ticks: ticks.iter().map(|t| Tick { value: t.value(), label: t.label() }).collect() })
    }
}

/// `count` × `unit` × 10^`power`: a tick in whole numbers, so that neither its place nor its label
/// gathers rounding errors.
#[derive(Clone, Copy, Debug)]
struct Step {
    count: i64,
    unit: i64,
    power: i32,
}

impl Step {
    /// The nearest `f64`.
    fn value(self) -> f64 {
        format!("{}e{}", self.count * self.unit, self.power).parse().unwrap_or(0.)
    }

    /// The ticks from the last one up to `lo` to the first one from `hi` on, if they are 3 to 7
    /// and `f64` tells them apart.
    fn around(self, lo: f64, hi: f64) -> Option<Vec<Self>> {
        let at = |count: i64| Self { count, ..self };
        let step = at(1).value();
        // More than an i64 counts: far too fine.
        if step == 0. || lo.abs().max(hi.abs()) / step > 1e17 {
            return None;
        }
        // Halving, not dividing: near the smallest numbers `step` itself is off by up to a third,
        // and a quotient would be far from the tick.
        let (mut first, mut above) = (0, (lo.abs() / step * 2.) as i64 + 8);
        if lo < 0. {
            (first, above) = (-above, 1);
        }
        while above - first > 1 {
            let middle = first + (above - first) / 2;
            if at(middle).value() <= lo { first = middle } else { above = middle }
        }
        let ticks: Vec<Self> = (first..first + 8).map(at).collect();
        let last = ticks.iter().position(|t| t.value() >= hi)?;
        let ticks = &ticks[..=last];
        let apart = ticks.windows(2).all(|w| w[0].value() < w[1].value());
        ((3..=7).contains(&ticks.len()) && apart).then(|| ticks.to_vec())
    }

    /// With as many decimals as the step has, so all labels of an axis look alike; 0 is "0".
    fn label(self) -> String {
        let number = self.count * self.unit;
        if number == 0 {
            return "0".into();
        }
        if self.value().abs() < TINY {
            // 120e-9 is 1.2e-7.
            let digits = number.unsigned_abs().to_string();
            let power = self.power + digits.len() as i32 - 1;
            let (first, rest) = digits.split_at(1);
            let rest = rest.trim_end_matches('0');
            let sign = if number < 0 { "-" } else { "" };
            let dot = if rest.is_empty() { "" } else { "." };
            return format!("{sign}{first}{dot}{rest}e{power}");
        }
        let sign = if number < 0 { "-" } else { "" };
        let digits = number.unsigned_abs().to_string();
        if self.power >= 0 {
            return with_commas(&format!("{sign}{digits}{}", "0".repeat(self.power as usize)));
        }
        let decimals = self.power.unsigned_abs() as usize;
        let digits = format!("{digits:0>width$}", width = decimals + 1);
        let (whole, part) = digits.split_at(digits.len() - decimals);
        with_commas(&format!("{sign}{whole}.{part}"))
    }
}

/// Smaller than this (and not 0), a number is written with an exponent.
const TINY: f64 = 1e-6;

/// The shortest number that reads back as `value`, with commas between the thousands.
pub fn number_text(value: f64) -> String {
    if value == 0. {
        return "0".into();
    }
    if value.abs() < TINY {
        return format!("{value:e}");
    }
    with_commas(&value.to_string())
}

/// `number`: digits, perhaps with a sign before and decimals after.
fn with_commas(number: &str) -> String {
    let (sign, number) = number.strip_prefix('-').map_or(("", number), |n| ("-", n));
    let whole = number.find('.').unwrap_or(number.len());
    let mut out = String::from(sign);
    for (i, c) in number.chars().enumerate() {
        if i > 0 && i < whole && (whole - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
#[path = "chart_tests.rs"]
mod tests;
