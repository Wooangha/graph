//! Reading a `mermaid` code block (`docs/drawing-spec.md` 3): the part of Mermaid's flowcharts the
//! app draws, checked, as nodes and edges in the order they were written. What Mermaid could read
//! in another way is refused. Nothing here lays out or draws.
//!
//! ```ignore
//! match flow::read(code, source_bytes) {
//!     // `flow.nodes`, `flow.edges` (which name their nodes by index), `flow.direction`.
//!     // `flow.ignored`: say "일부 설정은 적용하지 않았어요" with the drawing.
//!     Ok(flow) => {}
//!     // As for a chart: `to_string()` for the screen, `without_source()` for the agent.
//!     Err(problem) => {}
//! }
//! ```

// The backend shows no drawing, but lays flowcharts out for phones.
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

use std::collections::HashMap;

use unicode_segmentation::UnicodeSegmentation;

pub use super::chart::Problem;
use super::chart::{check_size, is_hidden};

pub const MAX_NODES: usize = 40;
pub const MAX_EDGES: usize = 80;
const ID_CHARS: usize = 40;
const TEXT_CHARS: usize = 200;

/// A flowchart that can be drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    pub direction: Direction,
    /// In the order their ids first come up.
    pub nodes: Vec<Node>,
    /// In the order they are written, each one drawn, also when two are alike.
    pub edges: Vec<Edge>,
    /// It has styles, links or settings, which are left out.
    pub ignored: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// `TD`, `TB`.
    Down,
    /// `LR`.
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub id: String,
    /// Not empty; it can have line breaks.
    pub text: String,
    pub shape: Shape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// `a["글"]`
    Rect,
    /// `a("글")`
    Round,
    /// `a{"글"}`
    Diamond,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    /// Its nodes, by their place in [`Flow::nodes`]. They can be the same one.
    pub from: usize,
    pub to: usize,
    pub kind: EdgeKind,
    /// Like a node's text.
    pub text: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeKind {
    /// `-->`
    Arrow,
    /// `-.->`
    Dotted,
    /// `---`
    Plain,
    /// `<-->`
    Both,
}

impl EdgeKind {
    pub fn is_dotted(self) -> bool {
        self == Self::Dotted
    }

    /// An arrow head where it ends.
    pub fn points_to(self) -> bool {
        self != Self::Plain
    }

    /// An arrow head where it starts.
    pub fn points_from(self) -> bool {
        self == Self::Both
    }
}

/// Reads a closed block. `code`: what is between its fences. `source_bytes`: how long that was
/// before its indentation was taken off.
pub fn read(code: &str, source_bytes: usize) -> Result<Flow, Problem> {
    check_size(source_bytes)?;
    let mut reader = Reader::default();
    for (i, line) in code.split('\n').enumerate() {
        // Mermaid breaks lines at a lone CR too.
        for line in line.split('\r') {
            reader.line(line).map_err(|p| Problem { line: Some(i + 1), ..p })?;
        }
        reader.note_limits(i + 1);
    }
    reader.finish()
}

/// What a block's first statement says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// `flowchart` or `graph`, in any case, so also one that [`read`] refuses.
    Flowchart,
    /// Something else: another of Mermaid's diagrams, or nothing it knows.
    Other,
    /// There is none yet, or its end isn't there: `flowch` can still become either.
    Unknown,
}

/// How a block starts, of which only the first part may be there. `code` as for [`read`], which
/// takes the same statement for the head.
pub fn opening(code: &str) -> Opening {
    let mut lines = code.split(['\n', '\r']).peekable();
    while let Some(line) = lines.next() {
        let (text, ended) = match parts(line).find(|part| *part != Part::Setting) {
            Some(Part::Statement { text, ended }) => (text, ended),
            Some(Part::BrokenSetting(text)) => (text, false),
            Some(Part::Setting) | None => continue,
        };
        return if is_head(first_word(text)) {
            Opening::Flowchart
        } else if ended || lines.peek().is_some() {
            Opening::Other
        } else {
            Opening::Unknown
        };
    }
    Opening::Unknown
}

/// Whether a whole block is another of Mermaid's diagrams, or nothing that says it is a flowchart:
/// what [`read`] says of it is no help in writing it again. A flowchart under a head it can't have,
/// between `---` or in a setting of several lines, is still meant as one.
pub fn is_other_diagram(code: &str) -> bool {
    let mut texts = code.split(['\n', '\r']).flat_map(parts).filter_map(|part| match part {
        Part::Statement { text, .. } | Part::BrokenSetting(text) => Some(text),
        Part::Setting => None,
    });
    // Further down only with its direction: `Graph` is a name as good as any in other diagrams.
    let starts_one = |text: &str| {
        let mut words = text.split_whitespace();
        let is_direction = |word: &str| ["TD", "TB", "LR", "BT", "RL"].iter().any(|d| word.eq_ignore_ascii_case(d));
        words.next().is_some_and(is_head) && words.next().is_some_and(is_direction)
    };
    texts.next().is_some_and(|first| !is_head(first_word(first))) && !texts.any(starts_one)
}

/// `;` in these goes on with the statement when a style's `name:` follows.
const STYLES: [&str; 3] = ["style", "classDef", "linkStyle"];
/// Statements that are left out.
const LEFT_OUT: [&str; 5] = ["style", "classDef", "class", "linkStyle", "click"];
pub(super) const RESERVED: [&str; 10] =
    ["end", "subgraph", "direction", "style", "classDef", "class", "linkStyle", "click", "graph", "flowchart"];

const QUOTE_IT: &str = "글을 큰따옴표로 감싸 주세요";
const COMMENT: &str = "주석은 따로 한 줄에 써 주세요";
const EDGES: &str = "그릴 수 있는 선은 -->, -.->, ---, <--> 네 가지예요";
const EDGE_TEXT: &str = "선의 글은 -->|\"글\"|처럼 선 뒤에 써 주세요";
const SHAPES: &str = "그릴 수 있는 모양은 a[\"글\"], a(\"글\"), a{\"글\"} 세 가지예요";
const ID: &str = "id에는 영문, 숫자, _와 그 사이의 -만 쓸 수 있어요. 한글 같은 글은 a[\"글\"]처럼 써 주세요";

fn problem(reason: &str, found: &str) -> Problem {
    Problem::new(reason).with_found(found)
}

#[derive(Default)]
struct Reader {
    direction: Option<Direction>,
    nodes: Vec<Draft>,
    by_id: HashMap<String, usize>,
    edges: Vec<Edge>,
    ignored: bool,
    /// The line with the first node, the first edge, over the limit.
    nodes_over: Option<usize>,
    edges_over: Option<usize>,
}

/// A node, with its text and shape once they are known.
struct Draft {
    id: String,
    set: Option<(String, Shape)>,
}

impl Reader {
    fn note_limits(&mut self, line: usize) {
        if self.nodes.len() > MAX_NODES {
            self.nodes_over.get_or_insert(line);
        }
        if self.edges.len() > MAX_EDGES {
            self.edges_over.get_or_insert(line);
        }
    }

    fn finish(self) -> Result<Flow, Problem> {
        let Some(direction) = self.direction else {
            return Err(Problem::new("순서도 내용이 비어 있어요. flowchart TD로 시작해 주세요"));
        };
        if self.nodes.is_empty() {
            return Err(Problem::new("그릴 노드가 없어요"));
        }
        let over = |line, what: &str, most: usize, now: usize| {
            Err(Problem { line, ..Problem::new(format!("{what} {most}개까지예요 (지금 {now}개)")) })
        };
        if self.nodes_over.is_some() {
            return over(self.nodes_over, "노드는", MAX_NODES, self.nodes.len());
        }
        if self.edges_over.is_some() {
            return over(self.edges_over, "선은", MAX_EDGES, self.edges.len());
        }
        let nodes = self.nodes.into_iter().map(|Draft { id, set }| {
            let (text, shape) = set.unwrap_or_else(|| (id.clone(), Shape::Rect));
            Node { id, text, shape }
        });
        Ok(Flow { direction, nodes: nodes.collect(), edges: self.edges, ignored: self.ignored })
    }

    fn line(&mut self, line: &str) -> Result<(), Problem> {
        for part in parts(line) {
            match part {
                Part::Statement { text, .. } => self.statement(text)?,
                Part::Setting => self.ignored = true,
                Part::BrokenSetting(text) => {
                    return Err(problem("%%{ }%% 설정은 한 줄에 하나만 써 주세요", text));
                }
            }
        }
        Ok(())
    }

    fn statement(&mut self, text: &str) -> Result<(), Problem> {
        if text.starts_with("%%") {
            return Err(problem(COMMENT, text));
        }
        let word = first_word(text);
        if self.direction.is_none() {
            self.direction = Some(head(text)?);
            return Ok(());
        }
        // Also what is left out: a quote that is open would hide the statements after it.
        if text.matches('"').count() % 2 == 1 {
            return Err(problem("큰따옴표가 이 줄에서 닫히지 않았어요", text));
        }
        if LEFT_OUT.contains(&word) {
            self.ignored = true;
            return Ok(());
        }
        match word {
            "subgraph" => return Err(problem("subgraph는 아직 그릴 수 없어요", text)),
            "direction" => return Err(problem("방향은 첫 줄에만 쓸 수 있어요", text)),
            "graph" | "flowchart" => return Err(problem("순서도 하나에 첫 줄은 하나만 쓸 수 있어요", text)),
            _ => {}
        }

        let mut rest = text;
        let mut from = self.node(&mut rest)?;
        loop {
            rest = rest.trim_start();
            if rest.is_empty() {
                return Ok(());
            }
            let kind = edge(&mut rest)?;
            rest = rest.trim_start();
            let text = match rest.strip_prefix('|') {
                Some(inside) => {
                    rest = inside;
                    Some(label(&mut rest, '|')?)
                }
                None => None,
            };
            rest = rest.trim_start();
            if rest.is_empty() {
                return Err(Problem::new("선 뒤에 이어질 노드가 없어요. 문장은 한 줄에 끝나야 해요"));
            }
            let to = self.node(&mut rest)?;
            self.edges.push(Edge { from, to, kind, text });
            from = to;
        }
    }

    /// Takes a node from the start of `rest`: its place in `nodes`.
    fn node(&mut self, rest: &mut &str) -> Result<usize, Problem> {
        let start = *rest;
        let id = take_id(rest);
        if id.is_empty() {
            return Err(match start {
                s if s.starts_with("%%") => problem(COMMENT, s),
                s if starts_edge(s) => problem("선 앞에 노드가 없어요", s),
                s => problem(ID, first_word(s)),
            });
        }
        if id.len() > ID_CHARS {
            return Err(problem(&format!("id는 {ID_CHARS}자까지예요"), id));
        }
        // It goes on with something an id can't have, and nothing else starts with.
        if rest.starts_with(|c: char| !c.is_whitespace() && !"[](){}<>|&%:;@\"=~-".contains(c))
            || (rest.starts_with('-') && !starts_edge(rest))
        {
            return Err(problem(ID, first_word(start)));
        }
        // Mermaid takes the letter for the edge's start, a circle or a cross, and any number before
        // it for the id.
        if rest.starts_with('-') && matches!(id.trim_start_matches(|c: char| c.is_ascii_digit()), "o" | "x") {
            return Err(problem(
                "o나 x로 끝나는 id와 선이 붙으면 다른 선이 돼요. 선 양옆을 띄워 주세요",
                first_word(start),
            ));
        }
        if RESERVED.contains(&id) {
            return Err(problem("id로 쓸 수 없는 이름이에요. 다른 이름을 써 주세요", id));
        }
        let at = match self.by_id.get(id) {
            Some(at) => *at,
            None => {
                self.nodes.push(Draft { id: id.to_string(), set: None });
                self.by_id.insert(id.to_string(), self.nodes.len() - 1);
                self.nodes.len() - 1
            }
        };
        if let Some(set) = shape(rest)? {
            match &self.nodes[at].set {
                Some(before) if *before != set => {
                    return Err(problem("같은 id의 노드를 다른 글이나 모양으로 다시 썼어요", id));
                }
                _ => self.nodes[at].set = Some(set),
            }
        }
        if let Some(name) = rest.strip_prefix(":::") {
            *rest = name;
            let class = take_id(rest);
            if class.is_empty() || class.len() > ID_CHARS {
                return Err(problem("::: 뒤에는 id처럼 쓴 이름이 와야 해요", first_word(name)));
            }
            self.ignored = true;
        }
        Ok(at)
    }
}

/// What a line has in it, but for comments and empty statements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part<'a> {
    /// `ended`: by a `;`, not by the line's end.
    Statement { text: &'a str, ended: bool },
    /// `%%{…}%%`
    Setting,
    /// The whole line, which only starts like one.
    BrokenSetting(&'a str),
}

/// One line: a comment, a setting, or statements (3.1, 3.3).
fn parts(line: &str) -> impl Iterator<Item = Part<'_>> {
    let line = line.trim();
    let setting = line.starts_with("%%{").then(|| match line.find("}%%") {
        Some(end) if end + 3 == line.len() => Part::Setting,
        _ => Part::BrokenSetting(line),
    });
    let mut rest = if line.starts_with("%%") { "" } else { line };
    let statements = std::iter::from_fn(move || {
        while !rest.is_empty() {
            let end = statement_end(rest);
            let text = rest[..end.unwrap_or(rest.len())].trim();
            // Past its `;`.
            rest = end.map_or("", |end| &rest[end + 1..]);
            if !text.is_empty() {
                return Some(Part::Statement { text, ended: end.is_some() });
            }
        }
        None
    });
    setting.into_iter().chain(statements)
}

/// Whether the word is meant to start a flowchart: `head` takes it only in small letters.
fn is_head(word: &str) -> bool {
    ["flowchart", "graph"].iter().any(|head| word.eq_ignore_ascii_case(head))
}

/// `flowchart TD` (3.2).
fn head(text: &str) -> Result<Direction, Problem> {
    let mut words = text.split_whitespace();
    let (word, direction, more) = (words.next().unwrap_or_default(), words.next(), words.next());
    if text.starts_with("---") {
        return Err(Problem::new("---로 감싼 머리말은 지원하지 않아요"));
    }
    if !matches!(word, "flowchart" | "graph") {
        return Err(if is_head(word) {
            problem("flowchart와 graph는 소문자로 써 주세요", word)
        } else {
            problem("순서도만 그릴 수 있어요. 첫 줄은 flowchart TD나 flowchart LR이어야 해요", word)
        });
    }
    let direction = match direction {
        None => return Ok(Direction::Down),
        Some("TD" | "TB") => Direction::Down,
        Some("LR") => Direction::Right,
        Some(d @ ("BT" | "RL")) => return Err(problem("BT와 RL 방향은 아직 그릴 수 없어요", d)),
        Some(d) if d.starts_with("%%") => return Err(problem(COMMENT, d)),
        Some(d) => return Err(problem("방향은 TD, TB, LR 중 하나를 대문자로 써 주세요", d)),
    };
    match more {
        None => Ok(direction),
        Some(more) if more.starts_with("%%") => Err(problem(COMMENT, more)),
        Some(more) => Err(problem("방향 뒤에서 줄을 바꿔 주세요", more)),
    }
}

fn first_word(text: &str) -> &str {
    text.split_whitespace().next().unwrap_or_default()
}

/// Where the `;` is that ends the first statement of `text` (3.3, 3.4).
fn statement_end(text: &str) -> Option<usize> {
    let mut quoted = false;
    for (at, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                let goes_on = STYLES.contains(&first_word(&text[..at])) && starts_property(&text[at + 1..]);
                if !goes_on {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}

/// `stroke:#333`, and not `a:::name`.
fn starts_property(text: &str) -> bool {
    let text = text.trim_start();
    let value = text.trim_start_matches(|c: char| c.is_ascii_alphabetic() || c == '-');
    value.len() < text.len() && value.starts_with(':') && !value.starts_with("::")
}

/// Takes `[A-Za-z0-9_]+(-[A-Za-z0-9_]+)*` from the start of `rest`.
fn take_id<'a>(rest: &mut &'a str) -> &'a str {
    let in_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let text = *rest;
    let mut end = 0;
    for part in text.split_inclusive('-') {
        // How far this part goes on as a word, and whether the `-` after it joins another one.
        let word = part.find(|c| !in_word(c)).unwrap_or(part.len());
        if word == 0 {
            break;
        }
        end += word;
        if !(part[word..] == *"-" && text[end + 1..].starts_with(in_word)) {
            break;
        }
        end += 1;
    }
    *rest = &text[end..];
    &text[..end]
}

fn starts_edge(text: &str) -> bool {
    ["--", "-.", "->", "==", "~~~", "<-", "<="].iter().any(|e| text.starts_with(e))
}

/// Takes an edge without its text from the start of `rest` (3.11, 3.14).
fn edge(rest: &mut &str) -> Result<EdgeKind, Problem> {
    let text = *rest;
    for (written, kind) in
        [("<-->", EdgeKind::Both), ("-->", EdgeKind::Arrow), ("-.->", EdgeKind::Dotted), ("---", EdgeKind::Plain)]
    {
        let Some(after) = text.strip_prefix(written) else { continue };
        if kind == EdgeKind::Plain && after.starts_with(['-', '>']) {
            return Err(problem("길게 늘인 선은 그릴 수 없어요. -->나 ---로 써 주세요", edge_mark(text)));
        }
        // Mermaid takes the letter for the edge's end: a circle or a cross.
        if kind == EdgeKind::Plain && after.starts_with(['o', 'x']) {
            return Err(problem("---와 o, x가 붙으면 다른 선이 돼요. 선 양옆을 띄워 주세요", first_word(text)));
        }
        *rest = after;
        return Ok(kind);
    }
    Err(match text {
        _ if text.starts_with('&') => problem("&로 묶은 노드는 그릴 수 없어요. 선을 하나씩 써 주세요", text),
        _ if text.starts_with("%%") => problem(COMMENT, text),
        _ if text.starts_with(":::") => problem(":::는 id나 모양 바로 뒤에 붙여 써 주세요", text),
        _ if text.starts_with("@{") || text.starts_with('>') => problem(SHAPES, text),
        _ if text.starts_with("==") => problem("==>는 아직 그릴 수 없어요", edge_mark(text)),
        // `-- 글 -->`, `-. 글 .->`
        // and `--ok-->`, which only starts like the edge `--o`.
        _ if [("--", "--"), ("-.", ".-")].iter().any(|(start, end)| {
            let apart = edge_mark(text) == *start && text[2..].contains(end);
            apart || (text.starts_with(start) && first_word(text)[2..].trim_start_matches(['.', '-']).contains(end))
        }) =>
        {
            problem(EDGE_TEXT, text)
        }
        _ if starts_edge(text) || ["o--", "x--", "o-.", "x-."].iter().any(|e| text.starts_with(e)) => {
            problem(EDGES, edge_mark(text))
        }
        _ => problem("노드 뒤에는 선(-->, -.->, ---, <-->)이 와야 해요. 문장은 한 줄에 하나씩 써 주세요", text),
    })
}

/// The marks of the edge `text` starts with.
fn edge_mark(text: &str) -> &str {
    &text[..text.find(|c| !"-=.~<>ox".contains(c)).unwrap_or(text.len())]
}

/// Takes a node's shape from the start of `rest`, if there is one (3.6).
fn shape(rest: &mut &str) -> Result<Option<(String, Shape)>, Problem> {
    let text = rest.trim_start();
    let (shape, close) = match text.chars().next() {
        Some('[') => (Shape::Rect, ']'),
        Some('(') => (Shape::Round, ')'),
        Some('{') => (Shape::Diamond, '}'),
        _ => return Ok(None),
    };
    let mut inside = &text[1..];
    if inside.trim_start().starts_with(['[', '(', '{']) {
        return Err(problem(SHAPES, text));
    }
    if shape == Shape::Round && inside.starts_with('-') {
        return Err(problem(&format!("(-로 시작하면 다른 모양이 돼요. {QUOTE_IT}"), text));
    }
    let label = label(&mut inside, close)?;
    *rest = inside;
    Ok(Some((label, shape)))
}

/// Takes the text up to `close`, and `close`, from the start of `rest` (3.7 to 3.9, 3.12).
fn label(rest: &mut &str, close: char) -> Result<String, Problem> {
    let inside = rest.trim_start();
    let open = || match close {
        '|' => problem("선의 글을 |로 닫지 않았어요. 글에 ;가 있으면 큰따옴표로 감싸 주세요", inside),
        _ => problem("괄호가 닫히지 않았어요. 글에 ;가 있으면 큰따옴표로 감싸 주세요", inside),
    };
    let written = if let Some(quoted) = inside.strip_prefix('"') {
        let (written, after) = quoted.split_once('"').ok_or_else(open)?;
        let after = after.trim_start();
        *rest = match after.strip_prefix(close) {
            Some(after) => after,
            None if after.is_empty() => return Err(open()),
            None => {
                let reason = "닫는 큰따옴표 뒤에 다른 글이 있어요. 글 안의 큰따옴표는 #quot;로 써 주세요";
                return Err(problem(reason, after));
            }
        };
        written
    } else {
        let mut end = 0;
        loop {
            let Some(c) = inside[end..].chars().next() else { return Err(open()) };
            match c {
                _ if c == close => break,
                '<' if break_len(&inside[end..]) > 0 => end += break_len(&inside[end..]),
                '"' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '|' => {
                    let reason = format!("감싸지 않은 글에는 괄호, 큰따옴표, <, >, |를 쓸 수 없어요. {QUOTE_IT}");
                    return Err(problem(&reason, &inside[end..]));
                }
                _ => end += c.len_utf8(),
            }
        }
        let written = inside[..end].trim();
        // `[/글/]` and its like are other shapes.
        if close != '|' && (written.starts_with(['/', '\\']) || written.ends_with(['/', '\\'])) {
            return Err(problem(&format!("/나 \\로 시작하거나 끝나는 글은 다른 모양이 돼요. {QUOTE_IT}"), written));
        }
        *rest = &inside[end + close.len_utf8()..];
        written
    };
    if written.trim_start().starts_with('`') {
        return Err(problem("백틱(`)으로 시작하는 글은 그릴 수 없어요", written));
    }
    let shown = shown_text(written);
    if shown.is_empty() {
        return Err(Problem::new("글이 비어 있으면 안 돼요"));
    }
    if shown.chars().count() > TEXT_CHARS * 4 || shown.graphemes(true).count() > TEXT_CHARS {
        return Err(problem(&format!("글은 {TEXT_CHARS}자까지예요"), &shown));
    }
    Ok(shown)
}

/// How long the `<br>`, `<br/>` or `<br />` is that `text` starts with; 0 for none.
fn break_len(text: &str) -> usize {
    let is = |b: &&str| text.get(..b.len()).is_some_and(|t| t.eq_ignore_ascii_case(b));
    ["<br>", "<br/>", "<br />"].iter().find(|b| is(b)).map_or(0, |b| b.len())
}

/// A text as it is drawn: `#quot;` and `<br>` read, tabs as spaces, without hidden characters and
/// outer spaces. Its line breaks stay.
fn shown_text(written: &str) -> String {
    const QUOTE: &str = "#quot;";
    let mut out = String::new();
    let mut rest = written;
    while let Some(c) = rest.chars().next() {
        let (shown, len) = match c {
            '#' if rest.starts_with(QUOTE) => ('"', QUOTE.len()),
            '<' if break_len(rest) > 0 => ('\n', break_len(rest)),
            '\t' => (' ', 1),
            // Left out below.
            _ if is_hidden(c) => ('\0', c.len_utf8()),
            _ => (c, c.len_utf8()),
        };
        if shown != '\0' {
            out.push(shown);
        }
        rest = &rest[len..];
    }
    out.trim().to_string()
}

#[cfg(test)]
#[path = "flow_tests.rs"]
pub(super) mod tests;
